use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use ue_core::branch::{BranchMeta, BranchStatus, Lineage};
use ue_core::event::{Event, EventKind};
use ue_core::hash::{hash_parts, Hash};
use ue_core::manifest::WorldManifest;
use ue_core::state::InitialState;
use ue_core::{now_ms, validate_identifier, CoreError, CoreResult};
use ue_engine_ffi::{EngineWorld, ABI_VERSION};
use ue_store::atomic;
use ue_store::log::{EventLog, LogPolicy};
use ue_store::snapshot::{SnapshotMeta, SnapshotStore};
use ue_verifier::VerificationReport;

use crate::branch::{engine_error, BranchRuntime, Materialized};
use crate::commands::{
    BranchSummary, CreateWorldRequest, EntityQuery, StateView, SubmitOutcome, SubmitRequest,
    WorldSummary,
};
use crate::paths;

#[derive(Debug, Clone, Copy)]
pub struct RuntimeOptions {
    /// Replays every branch with the independent verifier during open. This is
    /// expensive and is intended for auditors and CI. Snapshot and engine
    /// hashes are always checked; full semantic verification is opt-in.
    pub verify_on_open: bool,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            verify_on_open: false,
        }
    }
}

pub struct World {
    pub id: String,
    pub dir: PathBuf,
    pub manifest: WorldManifest,
    pub initial: InitialState,
    pub lineage: Lineage,
    pub branches: BTreeMap<String, BranchRuntime>,
    pub warnings: Vec<String>,
}

impl World {
    pub fn open(dir: impl AsRef<Path>, options: RuntimeOptions) -> CoreResult<Self> {
        let dir = dir.as_ref().to_path_buf();
        let manifest: WorldManifest =
            serde_json::from_slice(&atomic::read_file_bounded(
                &paths::manifest_path(&dir),
                16 * 1024 * 1024,
            )?)
            .map_err(|e| CoreError::integrity(format!("invalid manifest.json: {e}")))?;
        manifest.validate()?;
        let initial: InitialState =
            serde_json::from_slice(&atomic::read_file_bounded(
                &paths::initial_state_path(&dir),
                2 * 1024 * 1024 * 1024,
            )?)
            .map_err(|e| CoreError::integrity(format!("invalid initial_state.json: {e}")))?;
        initial.validate(&manifest.ruleset)?;
        if initial.hash() != manifest.initial_state.hash {
            return Err(CoreError::integrity(format!(
                "initial_state.json hash {} does not match manifest.initial_state.hash {}",
                initial.hash(),
                manifest.initial_state.hash
            )));
        }
        if initial.entities.len() as u64 != manifest.initial_state.entity_count {
            return Err(CoreError::integrity(
                "initial_state.json entity count does not match manifest",
            ));
        }
        let lineage: Lineage =
            serde_json::from_slice(&atomic::read_file_bounded(
                &paths::lineage_path(&dir),
                16 * 1024 * 1024,
            )?)
            .map_err(|e| CoreError::integrity(format!("invalid lineage.json: {e}")))?;
        lineage.validate()?;
        if lineage.manifest_hash != manifest.hash()
            || lineage.ruleset_hash != manifest.ruleset.hash()
            || lineage.initial_state_hash != initial.hash()
        {
            return Err(CoreError::integrity(
                "lineage hashes do not match manifest/initial state",
            ));
        }

        let mut branches = BTreeMap::new();
        let mut warnings = Vec::new();
        let mut metas = BTreeMap::new();
        for (branch_id, meta) in lineage.branches.clone() {
            let runtime = match BranchRuntime::open(
                &dir,
                manifest.clone(),
                initial.clone(),
                meta,
            ) {
                Ok(runtime) => runtime,
                Err(err) => {
                    return Err(CoreError::integrity(format!(
                        "failed to open branch {branch_id}: {err}"
                    )))
                }
            };
            warnings.extend(
                runtime
                    .recovery_warnings
                    .iter()
                    .map(|w| format!("branch {branch_id}: {w}")),
            );
            metas.insert(branch_id.clone(), runtime.meta.clone());
            branches.insert(branch_id, runtime);
        }
        for meta in metas.values() {
            if meta.head_seq > 0 {
                let branch = branches.get(&meta.branch_id).unwrap();
                if branch.log.events().len() as u64 != meta.head_seq + 1 {
                    return Err(CoreError::integrity(
                        "branch log length and head sequence disagree",
                    ));
                }
            }
        }
        if options.verify_on_open {
            for (branch_id, branch) in &branches {
                if manifest.ruleset.numeric_mode != ue_core::ruleset::NumericMode::Strict {
                    return Err(CoreError::unsupported(
                        "verify_on_open requires strict numeric mode",
                    ));
                }
                let report = branch.verify(Some(branch.meta.state_hash))?;
                warnings.push(format!(
                    "branch {branch_id}: independently verified {} events, {} steps, final {}",
                    report.events_verified, report.steps_executed, report.final_state_hash
                ));
            }
        }

        let mut world = Self {
            id: lineage.world_id.clone(),
            dir,
            manifest,
            initial,
            lineage,
            branches,
            warnings,
        };
        for branch in world.branches.values() {
            world
                .lineage
                .branches
                .insert(branch.meta.branch_id.clone(), branch.meta.clone());
        }
        world.persist_lineage_best_effort();
        Ok(world)
    }

    pub fn summary(&self) -> CoreResult<WorldSummary> {
        let mut branches = Vec::new();
        for branch in self.branches.values() {
            branches.push(branch.summary()?);
        }
        branches.sort_by(|a, b| a.branch_id.cmp(&b.branch_id));
        Ok(WorldSummary {
            world_id: self.id.clone(),
            name: self.manifest.name.clone(),
            manifest_hash: self.manifest.hash(),
            ruleset_hash: self.manifest.ruleset.hash(),
            initial_state_hash: self.initial.hash(),
            created_at_ms: self.lineage.created_at_ms,
            branches,
        })
    }

    pub fn branch(&self, branch_id: &str) -> CoreResult<&BranchRuntime> {
        self.branches
            .get(branch_id)
            .ok_or_else(|| CoreError::not_found(format!("branch '{branch_id}' does not exist")))
    }

    pub fn branch_mut(&mut self, branch_id: &str) -> CoreResult<&mut BranchRuntime> {
        self.branches
            .get_mut(branch_id)
            .ok_or_else(|| CoreError::not_found(format!("branch '{branch_id}' does not exist")))
    }

    pub fn submit(&mut self, branch_id: &str, request: SubmitRequest) -> CoreResult<SubmitOutcome> {
        let outcome = {
            let branch = self.branch_mut(branch_id)?;
            let outcome = branch.submit(request)?;
            let meta = branch.meta.clone();
            (outcome, meta)
        };
        self.lineage
            .branches
            .insert(branch_id.to_string(), outcome.1);
        self.persist_lineage_best_effort();
        Ok(outcome.0)
    }

    pub fn state_at(&self, branch_id: &str, seq: u64) -> CoreResult<Materialized> {
        self.branch(branch_id)?.state_at(seq)
    }

    pub fn view(&self, branch_id: &str, query: EntityQuery) -> CoreResult<StateView> {
        self.branch(branch_id)?.state_view(query)
    }

    pub fn verify(
        &self,
        branch_id: &str,
        expected_final_hash: Option<Hash>,
    ) -> CoreResult<VerificationReport> {
        self.branch(branch_id)?.verify(expected_final_hash)
    }

    pub fn create_branch(
        &mut self,
        source_branch: &str,
        at_seq: u64,
        new_branch_id: &str,
        name: &str,
    ) -> CoreResult<BranchSummary> {
        validate_identifier("branch id", new_branch_id)?;
        if self.branches.contains_key(new_branch_id) {
            return Err(CoreError::conflict(format!(
                "branch '{new_branch_id}' already exists"
            )));
        }
        if name.trim().is_empty() || name.len() > 120 {
            return Err(CoreError::validation(
                "branch name must contain 1..=120 characters",
            ));
        }
        let source = self.branch(source_branch)?;
        if at_seq > source.head_seq() {
            return Err(CoreError::not_found(format!(
                "fork sequence {at_seq} is beyond source head {}",
                source.head_seq()
            )));
        }
        let materialized = source.state_at(at_seq)?;
        let prefix: Vec<Event> = source
            .log
            .events()
            .iter()
            .take_while(|e| e.seq <= at_seq)
            .cloned()
            .collect();
        if prefix.is_empty() {
            return Err(CoreError::integrity("fork prefix is empty"));
        }

        let branch_dir = paths::branch_dir(&self.dir, new_branch_id);
        if branch_dir.exists() {
            return Err(CoreError::conflict(format!(
                "branch directory for '{new_branch_id}' already exists"
            )));
        }
        atomic::ensure_dir(&branch_dir)
            .map_err(|e| CoreError::Internal(format!("create branch directory: {e}")))?;
        let log_path = paths::log_path(&self.dir, new_branch_id);
        let mut log = EventLog::create_or_open(
            &log_path,
            paths::stream_id(&self.id, new_branch_id),
            LogPolicy::Strict,
        )?;
        for event in &prefix {
            log.append(event)?;
        }
        log.sync()?;

        let created = now_ms();
        let meta = BranchMeta {
            schema_version: 1,
            world_id: self.id.clone(),
            branch_id: new_branch_id.to_string(),
            name: name.to_string(),
            parent_branch: Some(source_branch.to_string()),
            fork_seq: Some(at_seq),
            created_at_ms: created,
            head_seq: at_seq,
            step_index: materialized.step_index,
            state_hash: materialized.state_hash,
            status: BranchStatus::Active,
            merged_from: Vec::new(),
            common_ancestor: None,
        };
        meta.validate()?;
        let mut runtime = BranchRuntime::open(
            &self.dir,
            self.manifest.clone(),
            self.initial.clone(),
            meta,
        )?;
        if runtime.meta.state_hash != materialized.state_hash
            || runtime.meta.step_index != materialized.step_index
        {
            return Err(CoreError::integrity(
                "forked branch replay does not match source historical state",
            ));
        }
        runtime.snapshot_now()?;
        self.lineage
            .branches
            .insert(new_branch_id.to_string(), runtime.meta.clone());
        let summary = runtime.summary()?;
        self.branches.insert(new_branch_id.to_string(), runtime);
        self.persist_lineage_best_effort();
        Ok(summary)
    }

    /// Fast-forward merge only. When source is a strict descendant of target,
    /// the missing source suffix is appended and a Merge provenance event is
    /// recorded. Divergent branch states are rejected as a conflict: merging
    /// two different particle states has no generally correct semantics.
    pub fn merge_fast_forward(
        &mut self,
        target_branch: &str,
        source_branch: &str,
        note: &str,
    ) -> CoreResult<BranchSummary> {
        if target_branch == source_branch {
            return Err(CoreError::validation(
                "cannot merge a branch into itself",
            ));
        }
        let (ancestor, target_head, source_head) = {
            let target = self.branch(target_branch)?;
            let source = self.branch(source_branch)?;
            let ancestor = common_ancestor(target, source)?;
            (ancestor, target.head_seq(), source.head_seq())
        };
        if target_head != ancestor {
            return Err(CoreError::conflict(format!(
                "fast-forward merge requires target to be at the common ancestor; target head \
                 {target_head}, source head {source_head}, ancestor {ancestor}"
            )));
        }
        if source_head == ancestor {
            return self.branch(target_branch)?.summary();
        }
        let suffix: Vec<Event> = {
            let source = self.branch(source_branch)?;
            source
                .log
                .events()
                .iter()
                .filter(|e| e.seq > ancestor)
                .cloned()
                .collect()
        };
        let manifest = self.manifest.clone();
        let mut failure: Option<CoreError> = None;
        let target_meta: Option<BranchMeta>;
        {
            let target = self.branch_mut(target_branch)?;
            for event in &suffix {
                event.validate(&manifest)?;
                if event.seq != target.meta.head_seq + 1 {
                    let err = CoreError::integrity("merge suffix has a sequence gap");
                    let _ = target.reload();
                    failure = Some(err);
                    break;
                }
                // append_replayed_event validates preconditions and applies the
                // event. Any failure is rolled back by rebuilding from the log.
                if let Err(err) = target.append_replayed_event(event) {
                    let _ = target.reload();
                    failure = Some(err);
                    break;
                }
            }
            if failure.is_none() {
                let merge_event = Event {
                    seq: target.meta.head_seq + 1,
                    request_id: None,
                    timestamp_ms: now_ms(),
                    author: "merge".to_string(),
                    kind: EventKind::Merge {
                        source_branch: source_branch.to_string(),
                        ancestor_seq: ancestor,
                        note: note.chars().take(4096).collect(),
                    },
                };
                merge_event.validate(&manifest)?;
                if let Err(err) = target.append_replayed_event(&merge_event) {
                    let _ = target.reload();
                    failure = Some(err);
                } else {
                    target.meta.status = BranchStatus::Active;
                    target.meta.common_ancestor = Some(ancestor);
                    if !target.meta.merged_from.contains(&source_branch.to_string()) {
                        target.meta.merged_from.push(source_branch.to_string());
                    }
                    if let Err(err) = target.snapshot_now() {
                        target
                            .recovery_warnings
                            .push(format!("post-merge snapshot failed: {err}"));
                    }
                }
            }
            target_meta = Some(target.meta.clone());
        }
        if let Some(meta) = target_meta {
            self.lineage.branches.insert(target_branch.to_string(), meta);
        }
        if let Some(err) = failure {
            self.persist_lineage_best_effort();
            return Err(err);
        }
        let summary = self.branch(target_branch)?.summary()?;
        let meta = self.branch(target_branch)?.meta.clone();
        self.lineage
            .branches
            .insert(target_branch.to_string(), meta);
        self.persist_lineage_best_effort();
        Ok(summary)
    }

    pub fn history(
        &self,
        branch_id: &str,
        from_seq: u64,
        limit: usize,
    ) -> CoreResult<Vec<Event>> {
        let branch = self.branch(branch_id)?;
        if limit == 0 || limit > 10_000 {
            return Err(CoreError::capacity("history limit must be in [1, 10000]"));
        }
        let mut events: Vec<Event> = branch
            .log
            .events()
            .iter()
            .filter(|e| e.seq >= from_seq)
            .take(limit)
            .cloned()
            .collect();
        events.sort_by_key(|e| e.seq);
        Ok(events)
    }

    pub fn branch_events(&self, branch_id: &str) -> CoreResult<&[Event]> {
        Ok(self.branch(branch_id)?.log.events())
    }

    pub fn snapshots(
        &self,
        branch_id: &str,
    ) -> CoreResult<Vec<crate::commands::SnapshotSummary>> {
        self.branch(branch_id)?.snapshots()
    }

    fn persist_lineage_best_effort(&mut self) {
        let path = paths::lineage_path(&self.dir);
        match serde_json::to_vec_pretty(&self.lineage) {
            Ok(bytes) => {
                if let Err(err) = atomic::write_atomic(&path, &bytes) {
                    self.warnings.push(format!(
                        "failed to persist lineage metadata: {err}; durable event logs remain \
                         authoritative and will repair it on restart"
                    ));
                }
            }
            Err(err) => self
                .warnings
                .push(format!("failed to serialize lineage metadata: {err}")),
        }
    }
}

fn common_ancestor(target: &BranchRuntime, source: &BranchRuntime) -> CoreResult<u64> {
    let max = target.head_seq().min(source.head_seq());
    let mut common = 0u64;
    for seq in 0..=max {
        let a = target
            .event(seq)
            .ok_or_else(|| CoreError::integrity("target event is missing"))?;
        let b = source
            .event(seq)
            .ok_or_else(|| CoreError::integrity("source event is missing"))?;
        if a.hash() != b.hash() {
            break;
        }
        common = seq;
    }
    Ok(common)
}

pub struct WorldStore {
    root: PathBuf,
    pub worlds: BTreeMap<String, World>,
    pub failures: BTreeMap<String, String>,
    pub options: RuntimeOptions,
}

impl WorldStore {
    pub fn open(root: impl AsRef<Path>, options: RuntimeOptions) -> CoreResult<Self> {
        let root = root.as_ref().to_path_buf();
        atomic::ensure_dir(&paths::worlds_dir(&root))
            .map_err(|e| CoreError::Internal(format!("create data directory: {e}")))?;
        let mut store = Self {
            root,
            worlds: BTreeMap::new(),
            failures: BTreeMap::new(),
            options,
        };
        let dir = paths::worlds_dir(&store.root);
        for entry in fs::read_dir(&dir)
            .map_err(|e| CoreError::Internal(format!("read worlds directory: {e}")))?
            .flatten()
        {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            match World::open(&path, options) {
                Ok(world) => {
                    store.worlds.insert(world.id.clone(), world);
                }
                Err(err) => {
                    store.failures.insert(name.to_string(), err.to_string());
                }
            }
        }
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn create(&mut self, request: CreateWorldRequest) -> CoreResult<WorldSummary> {
        let manifest = request.manifest;
        let initial = request.initial;
        manifest.validate()?;
        initial.validate(&manifest.ruleset)?;
        if initial.hash() != manifest.initial_state.hash {
            return Err(CoreError::validation(
                "manifest.initial_state.hash must equal the canonical initial-state hash",
            ));
        }
        if initial.entities.len() as u64 != manifest.initial_state.entity_count {
            return Err(CoreError::validation(
                "manifest.initial_state.entity_count must equal the entity count",
            ));
        }
        let world_id = match request.world_id {
            Some(id) => {
                validate_identifier("world id", &id)?;
                id
            }
            None => {
                let digest = hash_parts(
                    b"UE-WORLD-ID-v1",
                    &[&manifest.hash().0, &initial.hash().0],
                );
                format!("w-{}", &digest.to_hex()[..20])
            }
        };
        let final_dir = paths::world_dir(&self.root, &world_id);
        if final_dir.exists() || self.worlds.contains_key(&world_id) {
            return Err(CoreError::conflict(format!(
                "world '{world_id}' already exists"
            )));
        }
        atomic::ensure_dir(&paths::worlds_dir(&self.root))
            .map_err(|e| CoreError::Internal(format!("create worlds directory: {e}")))?;
        let temp_name = format!(
            ".creating-{world_id}-{}",
            atomic::unique_suffix()
        );
        let temp_dir = paths::worlds_dir(&self.root).join(temp_name);
        atomic::ensure_dir(&temp_dir)
            .map_err(|e| CoreError::Internal(format!("create temporary world directory: {e}")))?;

        let result = Self::populate_world(&temp_dir, &world_id, &manifest, &initial);
        if let Err(err) = result {
            let _ = fs::remove_dir_all(&temp_dir);
            return Err(err);
        }
        if let Err(err) = fs::rename(&temp_dir, &final_dir) {
            let _ = fs::remove_dir_all(&temp_dir);
            return Err(CoreError::Internal(format!(
                "publish world directory: {err}"
            )));
        }
        let _ = atomic::sync_dir(&paths::worlds_dir(&self.root));

        let world = World::open(&final_dir, self.options)?;
        let summary = world.summary()?;
        self.worlds.insert(world_id, world);
        Ok(summary)
    }

    fn populate_world(
        dir: &Path,
        world_id: &str,
        manifest: &WorldManifest,
        initial: &InitialState,
    ) -> CoreResult<()> {
        atomic::write_atomic(
            &paths::manifest_path(dir),
            &serde_json::to_vec_pretty(manifest)?,
        )
        .map_err(|e| CoreError::Internal(format!("write manifest: {e}")))?;
        atomic::write_atomic(
            &paths::initial_state_path(dir),
            &serde_json::to_vec_pretty(initial)?,
        )
        .map_err(|e| CoreError::Internal(format!("write initial state: {e}")))?;
        atomic::ensure_dir(&paths::branch_dir(dir, "main"))
            .map_err(|e| CoreError::Internal(format!("create root branch: {e}")))?;

        let log = EventLog::create_or_open(
            paths::log_path(dir, "main"),
            paths::stream_id(world_id, "main"),
            LogPolicy::Strict,
        )?;
        let genesis = Event::genesis(
            manifest.hash(),
            initial.hash(),
            initial.entities.len() as u64,
            now_ms(),
        );
        let mut log = log;
        log.append(&genesis)?;
        log.sync()?;

        let mut engine =
            EngineWorld::create(&manifest.ruleset, manifest.seed).map_err(engine_error)?;
        engine
            .add_entities(&initial.entities)
            .map_err(engine_error)?;
        let state_hash = engine.state_hash().map_err(engine_error)?;
        let state = engine.export_state().map_err(engine_error)?;
        let snapshot_store = SnapshotStore::new(paths::snapshots_dir(dir, "main"))?;
        let snapshot = SnapshotMeta::build(
            0,
            0,
            ABI_VERSION,
            manifest.hash(),
            manifest.ruleset.hash(),
            initial.hash(),
            &state,
        );
        snapshot_store.write(&snapshot, &state)?;

        let created = now_ms();
        let meta = BranchMeta {
            schema_version: 1,
            world_id: world_id.to_string(),
            branch_id: "main".to_string(),
            name: "main".to_string(),
            parent_branch: None,
            fork_seq: None,
            created_at_ms: created,
            head_seq: 0,
            step_index: 0,
            state_hash,
            status: BranchStatus::Active,
            merged_from: Vec::new(),
            common_ancestor: None,
        };
        meta.validate()?;
        let mut branches = BTreeMap::new();
        branches.insert("main".to_string(), meta);
        let lineage = Lineage {
            schema_version: 1,
            world_id: world_id.to_string(),
            created_at_ms: created,
            manifest_hash: manifest.hash(),
            ruleset_hash: manifest.ruleset.hash(),
            initial_state_hash: initial.hash(),
            root_branch: "main".to_string(),
            branches,
        };
        lineage.validate()?;
        atomic::write_atomic(
            &paths::lineage_path(dir),
            &serde_json::to_vec_pretty(&lineage)?,
        )
        .map_err(|e| CoreError::Internal(format!("write lineage: {e}")))?;
        Ok(())
    }

    pub fn world(&self, world_id: &str) -> CoreResult<&World> {
        self.worlds
            .get(world_id)
            .ok_or_else(|| CoreError::not_found(format!("world '{world_id}' does not exist")))
    }

    pub fn world_mut(&mut self, world_id: &str) -> CoreResult<&mut World> {
        self.worlds
            .get_mut(world_id)
            .ok_or_else(|| CoreError::not_found(format!("world '{world_id}' does not exist")))
    }

    pub fn list(&self) -> Vec<String> {
        self.worlds.keys().cloned().collect()
    }

    pub fn snapshots(
        &self,
        world_id: &str,
        branch_id: &str,
    ) -> CoreResult<Vec<crate::commands::SnapshotSummary>> {
        self.world(world_id)?.snapshots(branch_id)
    }

    pub fn create_branch(
        &mut self,
        world_id: &str,
        source_branch: &str,
        at_seq: u64,
        branch_id: &str,
        name: &str,
    ) -> CoreResult<BranchSummary> {
        self.world_mut(world_id)?
            .create_branch(source_branch, at_seq, branch_id, name)
    }

    pub fn merge(
        &mut self,
        world_id: &str,
        target: &str,
        source: &str,
        note: &str,
    ) -> CoreResult<BranchSummary> {
        self.world_mut(world_id)?
            .merge_fast_forward(target, source, note)
    }
}

/// Deterministic top-level sort helper used by CLI and API listings.
pub fn sorted<T: Ord>(mut values: Vec<T>) -> Vec<T> {
    values.sort();
    values
}

#[derive(Serialize)]
struct _Unused;
