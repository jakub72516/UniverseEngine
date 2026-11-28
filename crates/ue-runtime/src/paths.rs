use std::path::{Path, PathBuf};

use ue_core::hash::{hash_parts, Hash};

pub fn worlds_dir(root: &Path) -> PathBuf {
    root.join("worlds")
}

pub fn world_dir(root: &Path, world_id: &str) -> PathBuf {
    worlds_dir(root).join(world_id)
}

pub fn manifest_path(world_dir: &Path) -> PathBuf {
    world_dir.join("manifest.json")
}

pub fn initial_state_path(world_dir: &Path) -> PathBuf {
    world_dir.join("initial_state.json")
}

pub fn lineage_path(world_dir: &Path) -> PathBuf {
    world_dir.join("lineage.json")
}

pub fn branches_dir(world_dir: &Path) -> PathBuf {
    world_dir.join("branches")
}

pub fn branch_dir(world_dir: &Path, branch_id: &str) -> PathBuf {
    branches_dir(world_dir).join(branch_id)
}

pub fn log_path(world_dir: &Path, branch_id: &str) -> PathBuf {
    branch_dir(world_dir, branch_id).join("events.uelog")
}

pub fn snapshots_dir(world_dir: &Path, branch_id: &str) -> PathBuf {
    branch_dir(world_dir, branch_id).join("snapshots")
}

/// Each branch log is an independent hash chain. Binding the chain to both the
/// world and branch prevents copying a log from another branch without a
/// deliberate metadata rewrite.
pub fn stream_id(world_id: &str, branch_id: &str) -> Hash {
    hash_parts(
        b"UE-STREAM-v1",
        &[world_id.as_bytes(), branch_id.as_bytes()],
    )
}
