use std::collections::{BTreeMap, HashMap};

use ue_core::agent::AgentProgram;
use ue_core::ueasm::AgentContext;
use std::path::Path;

use ue_core::branch::BranchMeta;
use ue_core::event::{Event, EventKind};
use ue_core::hash::{hash_parts, Hash};
use ue_core::manifest::WorldManifest;
use ue_core::state::{InitialState, RuntimeState};
use ue_core::{now_ms, CoreError, CoreResult};
use ue_engine_ffi::{EngineWorld, EngineError, ABI_VERSION};
use ue_store::log::{EventLog, LogPolicy};
use ue_store::snapshot::{SnapshotMeta, SnapshotStore};
use ue_verifier::verify_history;

use crate::commands::{
    BranchSummary, EntityQuery, EntityView, StateView, SubmitCommand, SubmitOutcome, SubmitRequest,
};
use crate::paths;

/// A durable branch: authoritative event log, derived reserved engine and
/// rebuildable snapshots.
pub struct BranchRuntime {
    pub meta: BranchMeta,
    pub log: EventLog,
    pub engine: EngineWorld,
    pub snapshots: SnapshotStore,
    pub last_snapshot_step: u64,
    pub recovery_warnings: Vec<String>,
    manifest: WorldManifest,
    initial: InitialState,
    requests: HashMap<String, (u64, Hash)>,
    pub agents: BTreeMap<String, (u64, AgentProgram)>,
    rate_window_start_ms: u64,
    rate_count: u32,
}

pub struct Materialized {
    pub seq: u64,
    pub step_index: u64,
    pub state_hash: Hash,
    pub entity_count: u64,
    pub state_bytes: Vec<u8>,
    pub state: RuntimeState,
}

impl BranchRuntime {
    pub fn open(
        world_dir: &Path,
        manifest: WorldManifest,
        initial: InitialState,
        mut meta: BranchMeta,
    ) -> CoreResult<Self> {
        meta.validate()?;
        let log_path = paths::log_path(world_dir, &meta.branch_id);
        let log = EventLog::create_or_open(
            &log_path,
            paths::stream_id(&meta.world_id, &meta.branch_id),
            LogPolicy::RecoverTornTail,
        )?;
        if log.is_empty() {
            return Err(CoreError::integrity(format!(
                "branch {} has an empty event log",
                meta.branch_id
            )));
        }
        let head_seq = log.next_seq() - 1;
        if meta.head_seq > head_seq {
            return Err(CoreError::integrity(format!(
                "branch {} metadata head {} is ahead of durable log head {head_seq}",
                meta.branch_id, meta.head_seq
            )));
        }
        for (index, event) in log.events().iter().enumerate() {
            if event.seq != index as u64 {
                return Err(CoreError::integrity(
                    "event log sequence is not contiguous",
                ));
            }
            event.validate(&manifest)?;
        }
        let genesis = &log.events()[0];
        if !genesis.is_genesis() {
            return Err(CoreError::integrity("branch log does not begin with genesis"));
        }
        if genesis.seq != 0 {
            return Err(CoreError::integrity("genesis sequence must be zero"));
        }
        if let EventKind::Genesis {
            manifest_hash,
            initial_state_hash,
            initial_entities,
        } = &genesis.kind
        {
            if *manifest_hash != manifest.hash()
                || *initial_state_hash != initial.hash()
                || *initial_entities != initial.entities.len() as u64
            {
                return Err(CoreError::integrity(
                    "genesis does not match manifest/initial state on disk",
                ));
            }
        } else {
            return Err(CoreError::integrity("first event is not genesis"));
        }

        let snapshot_store = SnapshotStore::new(paths::snapshots_dir(world_dir, &meta.branch_id))?;
        let (engine, last_snapshot_step, mut warnings) =
            build_engine_at(&manifest, &initial, &snapshot_store, log.events(), head_seq)?;
        let mut agents: BTreeMap<String, (u64, AgentProgram)> = BTreeMap::new();
        for event in log.events() {
            if let EventKind::RegisterAgent {
                agent_id,
                entity_id,
                program,
            } = &event.kind
            {
                agents.insert(agent_id.clone(), (*entity_id, program.clone()));
            }
        }
        if let Some(report) = log.recovery() {
            warnings.extend(report.warnings.clone());
        }

        if meta.head_seq < head_seq {
            warnings.push(format!(
                "lineage metadata lagged the durable log ({} < {}); repaired from log",
                meta.head_seq, head_seq
            ));
        } else if meta.head_seq == head_seq {
            let observed = engine.state_hash().map_err(engine_error)?;
            if !meta.state_hash.is_zero() && meta.state_hash != observed {
                return Err(CoreError::integrity(format!(
                    "lineage state hash {} does not match replayed state {observed}",
                    meta.state_hash
                )));
            }
            let observed_step = engine.step_index().map_err(engine_error)?;
            if meta.step_index != observed_step {
                return Err(CoreError::integrity(format!(
                    "lineage step {} does not match replayed step {observed_step}",
                    meta.step_index
                )));
            }
        }

        meta.head_seq = head_seq;
        meta.step_index = engine.step_index().map_err(engine_error)?;
        meta.state_hash = engine.state_hash().map_err(engine_error)?;

        let mut requests: HashMap<String, (u64, Hash)> = HashMap::new();
        for event in log.events() {
            if let Some(request_id) = &event.request_id {
                let fingerprint = event_kind_fingerprint(&event.kind);
                if let Some((first_seq, _)) = requests.insert(request_id.clone(), (event.seq, fingerprint))
                {
                    warnings.push(format!(
                        "request id '{request_id}' appears at sequences {first_seq} and {}",
                        event.seq
                    ));
                }
            }
        }

        Ok(Self {
            meta,
            log,
            engine,
            snapshots: snapshot_store,
            last_snapshot_step,
            recovery_warnings: warnings,
            manifest,
            initial,
            requests,
            agents,
            rate_window_start_ms: 0,
            rate_count: 0,
        })
    }

    pub fn head_seq(&self) -> u64 {
        self.meta.head_seq
    }

    pub fn summary(&self) -> CoreResult<BranchSummary> {
        let stats = self.engine.stats().map_err(engine_error)?;
        let log_bytes = std::fs::metadata(self.log.path())
            .map(|m| m.len())
            .unwrap_or(0);
        let snapshots = self.snapshots.list()?.len();
        Ok(BranchSummary {
            branch_id: self.meta.branch_id.clone(),
            name: self.meta.name.clone(),
            status: self.meta.status,
            parent_branch: self.meta.parent_branch.clone(),
            fork_seq: self.meta.fork_seq,
            head_seq: self.meta.head_seq,
            step_index: self.meta.step_index,
            state_hash: self.meta.state_hash,
            entity_count: stats.entity_count,
            log_bytes,
            snapshot_count: snapshots,
            merged_from: self.meta.merged_from.clone(),
            recovery_warnings: self.recovery_warnings.clone(),
        })
    }

    pub fn submit(&mut self, request: SubmitRequest) -> CoreResult<SubmitOutcome> {
        let timestamp_ms = request.timestamp_ms.unwrap_or_else(now_ms);
        let kind = self.kind_for_command(&request.command)?;
        let event = Event {
            seq: self.meta.head_seq.checked_add(1).ok_or_else(|| {
                CoreError::capacity("event sequence would overflow")
            })?,
            request_id: request.request_id.clone(),
            timestamp_ms,
            author: request.author.clone(),
            kind,
        };
        event.validate(&self.manifest)?;

        if let Some(request_id) = &event.request_id {
            if let Some((seq, fingerprint)) = self.requests.get(request_id) {
                let incoming = event_kind_fingerprint(&event.kind);
                if *fingerprint != incoming {
                    return Err(CoreError::conflict(format!(
                        "request id '{request_id}' was already used for a different command"
                    )));
                }
                let original = self.log.event(*seq).ok_or_else(|| {
                    CoreError::integrity("idempotency map references a missing event")
                })?;
                return Ok(SubmitOutcome {
                    branch_id: self.meta.branch_id.clone(),
                    seq: *seq,
                    duplicate: true,
                    event_hash: original.hash(),
                    state_hash: self.meta.state_hash,
                    step_index: self.meta.step_index,
                    entity_count: self.engine.entity_count().map_err(engine_error)?,
                });
            }
        }

        if self.log.len() as u64 >= self.manifest.limits.max_history_events {
            return Err(CoreError::capacity(
                "branch reached limits.max_history_events",
            ));
        }
        self.check_rate_limit()?;
        self.preflight(&event.kind)?;

        // Execute against the live derived engine. If the durable append fails,
        // rebuild the engine from the last committed log so memory never gets
        // ahead of history.
        self.engine.apply_event(&event).map_err(engine_error)?;
        let state_hash = self.engine.state_hash().map_err(engine_error)?;
        let mut event = event;
        if let EventKind::Step {
            expected_state_hash,
            ..
        } = &mut event.kind
        {
            *expected_state_hash = Some(state_hash);
        }

        if let Err(err) = self.log.append(&event) {
            let _ = self.recover_engine();
            return Err(err);
        }
        self.meta.head_seq = event.seq;
        self.meta.step_index = self.engine.step_index().map_err(engine_error)?;
        self.meta.state_hash = state_hash;
        if let Some(request_id) = &event.request_id {
            self.requests.insert(
                request_id.clone(),
                (event.seq, event_kind_fingerprint(&event.kind)),
            );
        }
        if let EventKind::RegisterAgent {
            agent_id,
            entity_id,
            program,
        } = &event.kind
        {
            self.agents
                .insert(agent_id.clone(), (*entity_id, program.clone()));
        }
        self.maybe_snapshot();

        Ok(SubmitOutcome {
            branch_id: self.meta.branch_id.clone(),
            seq: event.seq,
            duplicate: false,
            event_hash: event.hash(),
            state_hash,
            step_index: self.meta.step_index,
            entity_count: self.engine.entity_count().map_err(engine_error)?,
        })
    }

    /// Append an already-accepted event during branch fast-forward. The event
    /// sequence must exactly continue this branch.
    pub fn append_replayed_event(&mut self, event: &Event) -> CoreResult<()> {
        if event.seq != self.meta.head_seq + 1 {
            return Err(CoreError::conflict("replayed event sequence mismatch"));
        }
        event.validate(&self.manifest)?;
        self.preflight(&event.kind)?;
        match &event.kind {
            EventKind::RegisterAgent {
                agent_id,
                entity_id,
                program,
            } => {
                self.agents
                    .insert(agent_id.clone(), (*entity_id, program.clone()));
            }
            _ => {}
        }
        self.engine.apply_event(event).map_err(engine_error)?;
        self.log.append(event)?;
        self.meta.head_seq = event.seq;
        self.meta.step_index = self.engine.step_index().map_err(engine_error)?;
        self.meta.state_hash = self.engine.state_hash().map_err(engine_error)?;
        if let Some(request_id) = &event.request_id {
            self.requests.insert(
                request_id.clone(),
                (event.seq, event_kind_fingerprint(&event.kind)),
            );
        }
        Ok(())
    }

    fn check_rate_limit(&mut self) -> CoreResult<()> {
        let now = now_ms();
        if now.saturating_sub(self.rate_window_start_ms) >= 1000 {
            self.rate_window_start_ms = now;
            self.rate_count = 0;
        }
        if self.rate_count >= self.manifest.limits.max_events_per_second {
            return Err(CoreError::capacity(
                "branch exceeded limits.max_events_per_second",
            ));
        }
        self.rate_count += 1;
        Ok(())
    }

    fn kind_for_command(&mut self, command: &SubmitCommand) -> CoreResult<EventKind> {
        match command {
            SubmitCommand::RegisterAgent {
                agent_id,
                entity_id,
                program,
            } => Ok(EventKind::RegisterAgent {
                agent_id: agent_id.clone(),
                entity_id: *entity_id,
                program: program.clone(),
            }),
            SubmitCommand::RunAgent { agent_id } => {
                let Some((entity_id, program)) = self.agents.get(agent_id).cloned() else {
                    return Err(CoreError::conflict(format!(
                        "agent '{agent_id}' is not registered on this branch"
                    )));
                };
                if !self.engine.entity_exists(entity_id).map_err(engine_error)? {
                    return Err(CoreError::conflict(format!(
                        "agent '{agent_id}' bound entity {entity_id} does not exist"
                    )));
                }
                let context = self.agent_context(agent_id, entity_id, &program)?;
                let run = ue_core::ueasm::run_agent(&program, &context)?;
                run.actions
                    .iter()
                    .try_for_each(|action| action.validate(&self.manifest))?;
                Ok(EventKind::AgentActions {
                    agent_id: agent_id.clone(),
                    program_hash: program.hash(),
                    usage: run.usage,
                    actions: run.actions,
                })
            }
            other => command_to_kind(other),
        }
    }

    fn agent_context(
        &self,
        agent_id: &str,
        entity_id: u64,
        _program: &AgentProgram,
    ) -> CoreResult<AgentContext> {
        let entity = self
            .engine
            .get_entity(entity_id)
            .map_err(engine_error)?;
        Ok(AgentContext {
            agent_id: agent_id.to_string(),
            entity_id,
            step_index: self.engine.step_index().map_err(engine_error)?,
            entity_count: self.engine.entity_count().map_err(engine_error)?,
            position: entity.position,
            velocity: entity.velocity,
            mass: entity.mass,
            charge: entity.charge,
        })
    }

    fn preflight(&mut self, kind: &EventKind) -> CoreResult<()> {
        match kind {
            EventKind::Spawn { entities } => {
                let count = self.engine.entity_count().map_err(engine_error)?;
                if count + entities.len() as u64 > self.manifest.limits.max_entities {
                    return Err(CoreError::capacity(
                        "spawn would exceed limits.max_entities",
                    ));
                }
                for entity in entities {
                    if self.engine.entity_exists(entity.id).map_err(engine_error)? {
                        return Err(CoreError::conflict(format!(
                            "entity id {} already exists",
                            entity.id
                        )));
                    }
                }
            }
            EventKind::Remove { ids } => {
                for id in ids {
                    if !self.engine.entity_exists(*id).map_err(engine_error)? {
                        return Err(CoreError::conflict(format!(
                            "entity id {id} does not exist"
                        )));
                    }
                }
            }
            EventKind::Impulse { impulses } => {
                for impulse in impulses {
                    if !self
                        .engine
                        .entity_exists(impulse.id)
                        .map_err(engine_error)?
                    {
                        return Err(CoreError::conflict(format!(
                            "entity id {} does not exist",
                            impulse.id
                        )));
                    }
                }
            }
            EventKind::SetOwners { ids, .. } => {
                for id in ids {
                    if !self.engine.entity_exists(*id).map_err(engine_error)? {
                        return Err(CoreError::conflict(format!(
                            "entity id {id} does not exist"
                        )));
                    }
                }
            }
            EventKind::SetGhosts { ids } => {
                for id in ids {
                    if !self.engine.entity_exists(*id).map_err(engine_error)? {
                        return Err(CoreError::conflict(format!(
                            "entity id {id} does not exist"
                        )));
                    }
                }
            }
            EventKind::AgentActions { agent_id, program_hash, usage, actions } => {
                // RunAgent/RegisterAgent preflight: the action set must equal
                // the recorded VM output, and usage counters are enforced.
                let Some((entity_id, program)) = self.agents.get(agent_id).cloned() else {
                    return Err(CoreError::conflict(format!(
                        "agent '{agent_id}' is not registered on this branch"
                    )));
                };
                if program.hash() != *program_hash {
                    return Err(CoreError::conflict(format!(
                        "agent '{agent_id}' program hash mismatch"
                    )));
                }
                let context = self.agent_context(agent_id, entity_id, &program)?;
                let run = ue_core::ueasm::run_agent(&program, &context)?;
                if run.actions != *actions || run.usage != *usage {
                    return Err(CoreError::conflict(
                        "recorded agent actions do not match the bounded VM execution",
                    ));
                }
                for action in actions {
                    action.validate(&self.manifest)?;
                }
            }
            EventKind::Genesis { .. }
            | EventKind::Step { .. }
            | EventKind::Annotate { .. }
            | EventKind::Merge { .. } => {}
            EventKind::RegisterAgent {
                agent_id,
                entity_id,
                program,
            } => {
                if self.agents.contains_key(agent_id) {
                    return Err(CoreError::conflict(format!(
                        "agent '{agent_id}' is already registered on this branch"
                    )));
                }
                if self.manifest.limits.max_agents as usize
                    <= self.agents.len()
                {
                    return Err(CoreError::capacity(
                        "branch reached limits.max_agents",
                    ));
                }
                if !self.engine.entity_exists(*entity_id).map_err(engine_error)? {
                    return Err(CoreError::conflict(format!(
                        "agent '{agent_id}' bound entity {entity_id} does not exist"
                    )));
                }
                program.validate(&self.manifest.limits)?;
            }
        }
        Ok(())
    }

    pub fn snapshot_now(&mut self) -> CoreResult<Option<Hash>> {
        let seq = self.meta.head_seq;
        if self.snapshots.path_for_seq(seq).exists() {
            return Ok(None);
        }
        let state = self.engine.export_state().map_err(engine_error)?;
        let meta = SnapshotMeta::build(
            seq,
            self.meta.step_index,
            ABI_VERSION,
            self.manifest.hash(),
            self.manifest.ruleset.hash(),
            self.initial.hash(),
            &state,
        );
        let expected = meta.state_hash;
        self.snapshots.write(&meta, &state)?;
        self.last_snapshot_step = self.meta.step_index;
        let keep = self.manifest.limits.keep_snapshots;
        if let Err(err) = self.snapshots.retain_latest(keep) {
            self.recovery_warnings
                .push(format!("snapshot retention failed: {err}"));
        }
        Ok(Some(expected))
    }

    fn maybe_snapshot(&mut self) {
        let interval = self.manifest.limits.snapshot_every_steps;
        if self.meta.step_index.saturating_sub(self.last_snapshot_step) >= interval {
            if let Err(err) = self.snapshot_now() {
                self.recovery_warnings
                    .push(format!("automatic snapshot failed: {err}"));
            }
        }
    }

    fn recover_engine(&mut self) -> CoreResult<()> {
        let (engine, last_snapshot_step, warnings) = build_engine_at(
            &self.manifest,
            &self.initial,
            &self.snapshots,
            self.log.events(),
            self.meta.head_seq,
        )?;
        self.engine = engine;
        self.last_snapshot_step = last_snapshot_step;
        self.recovery_warnings.extend(warnings);
        Ok(())
    }

    /// Rebuild the engine to the durable log head, discarding uncommitted
    /// in-memory mutations.
    pub fn reload(&mut self) -> CoreResult<()> {
        let head = self.log.next_seq().saturating_sub(1);
        let (engine, last_snapshot_step, warnings) = build_engine_at(
            &self.manifest,
            &self.initial,
            &self.snapshots,
            self.log.events(),
            head,
        )?;
        self.engine = engine;
        self.meta.head_seq = head;
        self.meta.step_index = self.engine.step_index().map_err(engine_error)?;
        self.meta.state_hash = self.engine.state_hash().map_err(engine_error)?;
        self.last_snapshot_step = last_snapshot_step;
        self.recovery_warnings.extend(warnings);
        Ok(())
    }

    pub fn state_at(&self, seq: u64) -> CoreResult<Materialized> {
        if seq > self.meta.head_seq {
            return Err(CoreError::not_found(format!(
                "sequence {seq} is beyond branch head {}",
                self.meta.head_seq
            )));
        }
        if seq == self.meta.head_seq {
            let bytes = self.engine.export_state().map_err(engine_error)?;
            let state = RuntimeState::parse(&bytes)?;
            let hash = state.state_hash();
            let expected = self.engine.state_hash().map_err(engine_error)?;
            if hash != expected {
                return Err(CoreError::integrity(
                    "engine export hash disagrees with engine state hash",
                ));
            }
            return Ok(Materialized {
                seq,
                step_index: state.header.step_index,
                state_hash: hash,
                entity_count: state.entities.len() as u64,
                state_bytes: bytes,
                state,
            });
        }
        let (engine, _, _) = build_engine_at(
            &self.manifest,
            &self.initial,
            &self.snapshots,
            self.log.events(),
            seq,
        )?;
        let bytes = engine.export_state().map_err(engine_error)?;
        let state = RuntimeState::parse(&bytes)?;
        let hash = state.state_hash();
        if hash != engine.state_hash().map_err(engine_error)? {
            return Err(CoreError::integrity(
                "historical engine export hash mismatch",
            ));
        }
        Ok(Materialized {
            step_index: state.header.step_index,
            entity_count: state.entities.len() as u64,
            seq,
            state_hash: hash,
            state_bytes: bytes,
            state,
        })
    }

    pub fn state_view(&self, query: EntityQuery) -> CoreResult<StateView> {
        if query.limit == 0 || query.limit > self.manifest.limits.max_query_results {
            return Err(CoreError::capacity(
                "query limit is outside allowed range",
            ));
        }
        let entities = self
            .engine
            .query_entities(query.min, query.max, query.limit, query.include_ghosts)
            .map_err(engine_error)?;
        let state_hash = self.engine.state_hash().map_err(engine_error)?;
        let step_index = self.engine.step_index().map_err(engine_error)?;
        let total = self.engine.entity_count().map_err(engine_error)?;
        Ok(StateView {
            world_id: self.meta.world_id.clone(),
            branch_id: self.meta.branch_id.clone(),
            seq: self.meta.head_seq,
            step_index,
            state_hash,
            entity_count: total,
            truncated: entities.len() as u32 >= query.limit,
            entities: entities
                .into_iter()
                .map(|e| EntityView {
                    id: e.id,
                    material: e.material,
                    owned: e.owned,
                    owner: e.owner,
                    position: e.position,
                    velocity: e.velocity,
                    mass: e.mass,
                    radius: e.radius,
                    charge: e.charge,
                })
                .collect(),
        })
    }

    pub fn verify(&self, expected_final_hash: Option<Hash>) -> CoreResult<ue_verifier::VerificationReport> {
        if self.engine.entity_count().map_err(engine_error)? as u64
            > self.manifest.limits.verification_max_entities
        {
            return Err(CoreError::capacity(
                "entity count exceeds limits.verification_max_entities",
            ));
        }
        let expected = expected_final_hash.or(Some(
            self.engine.state_hash().map_err(engine_error)?,
        ));
        verify_history(&self.manifest, &self.initial, self.log.events(), expected)
    }

    pub fn snapshots(&self) -> CoreResult<Vec<crate::commands::SnapshotSummary>> {
        let mut out = Vec::new();
        for meta in self.snapshots.list()? {
            if meta.seq <= self.meta.head_seq {
                out.push(crate::commands::SnapshotSummary {
                    seq: meta.seq,
                    step_index: meta.step_index,
                    state_hash: meta.state_hash,
                    state_len: meta.state_len,
                    created_at_ms: meta.created_at_ms,
                });
            }
        }
        Ok(out)
    }

    pub fn events_since(&self, from_seq: u64, limit: usize) -> Vec<&Event> {
        self.log
            .events()
            .iter()
            .filter(|e| e.seq >= from_seq)
            .take(limit)
            .collect()
    }

    pub fn event(&self, seq: u64) -> Option<&Event> {
        self.log.event(seq)
    }
}

pub(crate) fn build_engine_at(
    manifest: &WorldManifest,
    initial: &InitialState,
    snapshots: &SnapshotStore,
    events: &[Event],
    target_seq: u64,
) -> CoreResult<(EngineWorld, u64, Vec<String>)> {
    let mut warnings = Vec::new();
    let mut entries = snapshots.scan();
    entries.retain(|entry| match &entry.result {
        Ok(meta) => meta.seq <= target_seq,
        Err(_) => true,
    });
    entries.sort_by_key(|entry| entry.result.as_ref().map(|m| m.seq).unwrap_or(0));
    entries.reverse();

    let mut chosen: Option<(SnapshotMeta, Vec<u8>)> = None;
    for entry in entries {
        let meta = match entry.result {
            Ok(meta) => meta,
            Err(err) => {
                warnings.push(format!(
                    "ignored unreadable snapshot {}: {err}",
                    entry.path.display()
                ));
                continue;
            }
        };
        if meta.manifest_hash != manifest.hash()
            || meta.ruleset_hash != manifest.ruleset.hash()
            || meta.initial_state_hash != initial.hash()
        {
            warnings.push(format!(
                "ignored snapshot at seq {} with stale world hashes",
                meta.seq
            ));
            continue;
        }
        match snapshots.read_path(&entry.path) {
            Ok(loaded) => {
                chosen = Some((loaded.meta, loaded.state));
                break;
            }
            Err(err) => warnings.push(format!(
                "ignored invalid snapshot {}: {err}",
                entry.path.display()
            )),
        }
    }

    let (mut engine, start_seq, last_snapshot_step) = if let Some((meta, state)) = chosen {
        let engine = EngineWorld::import(&manifest.ruleset, manifest.seed, &state)
            .map_err(engine_error)?;
        let actual = engine.state_hash().map_err(engine_error)?;
        if actual != meta.state_hash {
            return Err(CoreError::integrity(format!(
                "snapshot at seq {} imported with hash {actual}, expected {}",
                meta.seq, meta.state_hash
            )));
        }
        if engine.step_index().map_err(engine_error)? != meta.step_index {
            return Err(CoreError::integrity(
                "snapshot step index disagrees with imported engine",
            ));
        }
        let parsed = RuntimeState::parse(&state)?;
        if parsed.header.ruleset_hash != manifest.ruleset.hash()
            || parsed.header.seed != manifest.seed
        {
            return Err(CoreError::integrity(
                "snapshot state header does not match the world manifest",
            ));
        }
        (engine, meta.seq + 1, meta.step_index)
    } else {
        let mut engine =
            EngineWorld::create(&manifest.ruleset, manifest.seed).map_err(engine_error)?;
        engine
            .add_entities(&initial.entities)
            .map_err(engine_error)?;
        (engine, 0, 0)
    };

    for event in events.iter().filter(|e| e.seq >= start_seq) {
        if event.seq > target_seq {
            break;
        }
        engine.apply_event(event).map_err(engine_error)?;
        if let EventKind::Step {
            expected_state_hash: Some(expected),
            ..
        } = &event.kind
        {
            let actual = engine.state_hash().map_err(engine_error)?;
            if actual != *expected {
                return Err(CoreError::integrity(format!(
                    "engine diverged while replaying step event {}: expected {expected}, got {actual}",
                    event.seq
                )));
            }
        }
    }
    Ok((engine, last_snapshot_step, warnings))
}

fn command_to_kind(command: &SubmitCommand) -> CoreResult<EventKind> {
    Ok(match command {
        SubmitCommand::Spawn { entities } => EventKind::Spawn {
            entities: entities.clone(),
        },
        SubmitCommand::Remove { ids } => EventKind::Remove { ids: ids.clone() },
        SubmitCommand::Impulse { impulses } => EventKind::Impulse {
            impulses: impulses.clone(),
        },
        SubmitCommand::Step { steps } => EventKind::Step {
            steps: *steps,
            expected_state_hash: None,
        },
        SubmitCommand::Annotate { key, value } => EventKind::Annotate {
            key: key.clone(),
            value: value.clone(),
        },
        SubmitCommand::RegisterAgent {
            agent_id,
            entity_id,
            program,
        } => EventKind::RegisterAgent {
            agent_id: agent_id.clone(),
            entity_id: *entity_id,
            program: program.clone(),
        },
        SubmitCommand::RunAgent { .. } => {
            // Handled by `kind_for_command`, which executes the VM.
            return Err(CoreError::conflict(
                "RunAgent must go through BranchRuntime::kind_for_command",
            ));
        }
        SubmitCommand::SetOwners { assignments } => {
            let mut ids = Vec::with_capacity(assignments.len());
            let mut owners = Vec::with_capacity(assignments.len());
            for (id, owner) in assignments {
                ids.push(*id);
                owners.push(*owner);
            }
            EventKind::SetOwners { ids, owners }
        }
        SubmitCommand::SetGhosts { ids } => EventKind::SetGhosts { ids: ids.clone() },
    })
}

pub(crate) fn event_kind_fingerprint(kind: &EventKind) -> Hash {
    let normalized = match kind {
        EventKind::Step { steps, .. } => EventKind::Step {
            steps: *steps,
            expected_state_hash: None,
        },
        other => other.clone(),
    };
    let bytes = serde_json::to_vec(&normalized).unwrap_or_default();
    hash_parts(b"UE-REQUEST-v1", &[&bytes])
}

pub(crate) fn engine_error(err: EngineError) -> CoreError {
    match err.code {
        2 => CoreError::not_found(err.message),
        3 => CoreError::conflict(err.message),
        4 => CoreError::capacity(err.message),
        5 | 6 | 9 => CoreError::unsupported(err.message),
        1 => CoreError::validation(err.message),
        _ => CoreError::Internal(format!("engine error {}: {}", err.code, err.message)),
    }
}
