//! Cluster-level sharding helpers.
//!
//! Placement is pure: given a [`ClusterIdentity`] and a list of world ids,
//! every node computes the same shard map. No network call or lock service is
//! involved. See [`crate::identity`] for the invariants and limitations.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use ue_core::{CoreError, CoreResult};
use ue_runtime::paths::{world_dir, worlds_dir};
use ue_runtime::{RuntimeOptions, WorldStore};

use crate::identity::ClusterIdentity;

#[derive(Debug, Clone)]
pub struct ShardPlan {
    pub identity: ClusterIdentity,
    /// node id -> sorted world ids owned by that node.
    pub by_node: BTreeMap<String, Vec<String>>,
}

impl ShardPlan {
    pub fn build(identity: ClusterIdentity, worlds: &[String]) -> Self {
        let by_node = identity.assignment(worlds);
        Self { identity, by_node }
    }

    pub fn local_worlds(&self) -> Vec<String> {
        self.by_node
            .get(&self.identity.node_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn total_worlds(&self) -> usize {
        self.by_node.values().map(Vec::len).sum()
    }

    /// Verify the plan covers every world exactly once.
    pub fn check(&self, worlds: &[String]) -> CoreResult<()> {
        let mut seen = BTreeMap::new();
        for (node, assigned) in &self.by_node {
            for world in assigned {
                if !self.identity.nodes.contains(node) {
                    return Err(ue_core::CoreError::integrity(
                        "shard plan assigns a world to an unknown node",
                    ));
                }
                if let Some(previous) = seen.insert(world.clone(), node.clone()) {
                    return Err(ue_core::CoreError::integrity(format!(
                        "world '{world}' assigned to both '{previous}' and '{node}'"
                    )));
                }
            }
        }
        if seen.len() != worlds.len() {
            return Err(ue_core::CoreError::integrity(
                "shard plan does not cover every world",
            ));
        }
        Ok(())
    }
}

/// Build a plan for every world in a store.
pub fn plan_store(identity: ClusterIdentity, store: &WorldStore) -> CoreResult<ShardPlan> {
    let worlds = store.list();
    let plan = ShardPlan::build(identity, &worlds);
    plan.check(&worlds)?;
    Ok(plan)
}

#[derive(Debug, Clone)]
pub struct DistributionReport {
    pub targets: BTreeMap<String, PathBuf>,
    /// node -> world ids that are now stored at that node.
    pub placement: BTreeMap<String, Vec<String>>,
    /// number of world directories physically moved.
    pub moved: usize,
}

/// Move every world in `source_root` to the node store mandated by
/// `identity`. All nodes must be mapped in `targets`. Each target is then
/// reopened and checked to contain exactly its assigned worlds.
///
/// This is an offline operation: run it while no worker is advancing the
/// stores. It is a placement tool, not live migration.
pub fn distribute(
    source_root: &Path,
    identity: &ClusterIdentity,
    targets: &BTreeMap<String, PathBuf>,
) -> CoreResult<DistributionReport> {
    identity.validate()?;
    for node in &identity.nodes {
        if !targets.contains_key(node) {
            return Err(CoreError::validation(format!(
                "missing target store for node '{node}'"
            )));
        }
    }
    // Preflight: node identities and stores must be compatible before any
    // world is moved. This tool is offline placement, not live migration.
    for node in &identity.nodes {
        let target = &targets[node];
        if let Some(existing) = ClusterIdentity::load(target)? {
            if existing.cluster_id != identity.cluster_id
                || existing.shard_count != identity.shard_count
                || existing.nodes != identity.nodes
                || existing.node_id != *node
            {
                return Err(CoreError::conflict(format!(
                    "target store for '{node}' belongs to a different cluster identity"
                )));
            }
        }
        if !same_root(target, source_root) {
            let store = WorldStore::open(target, RuntimeOptions::default())?;
            if !store.list().is_empty() {
                return Err(CoreError::conflict(format!(
                    "target store for '{node}' is not empty; live migration is not supported"
                )));
            }
        }
    }

    let source_worlds = worlds_dir(source_root);
    let mut worlds: Vec<String> = Vec::new();
    if source_worlds.exists() {
        for entry in fs::read_dir(&source_worlds)
            .map_err(|e| CoreError::Internal(format!("read {}: {e}", source_worlds.display())))?
        {
            let entry = entry.map_err(|e| CoreError::Internal(e.to_string()))?;
            if !entry
                .file_type()
                .map_err(|e| CoreError::Internal(e.to_string()))?
                .is_dir()
            {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') {
                worlds.push(name);
            }
        }
    }
    worlds.sort();

    let mut moved = 0usize;
    for world in &worlds {
        let owner = identity.owner_of(world);
        let target = targets
            .get(owner)
            .ok_or_else(|| CoreError::Internal("validated target disappeared".to_string()))?;
        let src_dir = world_dir(source_root, world);
        if same_path(&src_dir, &world_dir(target, world)) {
            continue;
        }
        let dst_dir = world_dir(target, world);
        if dst_dir.exists() {
            return Err(CoreError::conflict(format!(
                "target store for '{owner}' already contains world '{world}'"
            )));
        }
        fs::create_dir_all(worlds_dir(target))
            .map_err(|e| CoreError::Internal(format!("create {}: {e}", worlds_dir(target).display())))?;
        match fs::rename(&src_dir, &dst_dir) {
            Ok(()) => {}
            Err(_) => {
                // Different volume: copy then remove the source directory.
                copy_dir_all(&src_dir, &dst_dir)?;
                fs::remove_dir_all(&src_dir)
                    .map_err(|e| CoreError::Internal(format!("remove {}: {e}", src_dir.display())))?;
            }
        }
        moved += 1;
    }

    // Persist each node's own identity, then prove every store opens exactly
    // the planned worlds.
    let plan = ShardPlan::build(identity.clone(), &worlds);
    let mut placement = BTreeMap::new();
    for node in &identity.nodes {
        let target = &targets[node];
        let mut local = identity.clone();
        local.node_id = node.clone();
        local.save(target)?;
        let store = WorldStore::open(target, RuntimeOptions::default())?;
        let expected = plan.by_node.get(node).cloned().unwrap_or_default();
        let actual = store.list();
        if actual != expected {
            return Err(CoreError::integrity(format!(
                "node '{node}' contains {:?} but shard plan requires {:?}",
                actual, expected
            )));
        }
        placement.insert(node.clone(), actual);
    }
    Ok(DistributionReport {
        targets: targets.clone(),
        placement,
        moved,
    })
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn same_root(a: &Path, b: &Path) -> bool {
    same_path(a, b)
}

fn copy_dir_all(src: &Path, dst: &Path) -> CoreResult<()> {
    fs::create_dir_all(dst)
        .map_err(|e| CoreError::Internal(format!("create {}: {e}", dst.display())))?;
    for entry in fs::read_dir(src)
        .map_err(|e| CoreError::Internal(format!("read {}: {e}", src.display())))?
    {
        let entry = entry.map_err(|e| CoreError::Internal(e.to_string()))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_all(&from, &to)?;
        } else {
            fs::copy(&from, &to)
                .map_err(|e| CoreError::Internal(format!("copy {}: {e}", from.display())))?;
        }
    }
    Ok(())
}
