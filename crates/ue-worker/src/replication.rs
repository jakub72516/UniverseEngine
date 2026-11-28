//! Replication fabric phase 1: hot replicas of durable world stores.
//!
//! A replica is a second `WorldStore` at the same layout, byte-synced from a
//! leader. Sync validates manifest hashes on both sides and re-opens the
//! replica so its log head matches the leader head. Promotion is explicit:
//! [`promote`] copies the replica world into a target store root and verifies
//! it opens and replays. There is no automatic failover in phase 1.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use ue_core::{CoreError, CoreResult};
use ue_runtime::paths::{log_path, world_dir};
use ue_runtime::{RuntimeOptions, World, WorldStore};

/// File name of each branch's authoritative event log.
pub fn branch_log_path(world_dir: &Path, branch_id: &str) -> PathBuf {
    log_path(world_dir, branch_id)
}

fn copy_missing_or_changed(src: &Path, dst: &Path) -> CoreResult<usize> {
    let mut copied = 0;
    fn walk(src: &Path, dst: &Path, copied: &mut usize) -> CoreResult<()> {
        if !src.exists() {
            return Ok(());
        }
        fs::create_dir_all(dst)
            .map_err(|e| CoreError::Internal(format!("create {}: {e}", dst.display())))?;
        for entry in fs::read_dir(src)
            .map_err(|e| CoreError::Internal(format!("read_dir {}: {e}", src.display())))?
        {
            let entry = entry.map_err(|e| CoreError::Internal(e.to_string()))?;
            let from = entry.path();
            let to = dst.join(entry.file_name());
            if from.is_dir() {
                walk(&from, &to, copied)?;
            } else {
                let needs_copy = match fs::metadata(&to) {
                    Ok(dst_m) => {
                        let src_m = fs::metadata(&from)
                            .map_err(|e| CoreError::Internal(e.to_string()))?;
                        dst_m.len() != src_m.len()
                    }
                    Err(_) => true,
                };
                if needs_copy {
                    fs::copy(&from, &to)
                        .map_err(|e| CoreError::Internal(format!("copy {}: {e}", from.display())))?;
                    *copied += 1;
                }
            }
        }
        Ok(())
    }
    walk(src, dst, &mut copied)?;
    // Remove entries that exist on dst but not in src (replica skew check).
    if dst.exists() {
        for entry in fs::read_dir(dst)
            .map_err(|e| CoreError::Internal(format!("read_dir {}: {e}", dst.display())))?
        {
            let entry = entry.map_err(|e| CoreError::Internal(e.to_string()))?;
            let to = entry.path();
            let from = src.join(entry.file_name());
            if !from.exists() {
                if to.is_dir() {
                    fs::remove_dir_all(&to).map_err(|e| CoreError::Internal(e.to_string()))?;
                } else {
                    fs::remove_file(&to).map_err(|e| CoreError::Internal(e.to_string()))?;
                }
            }
        }
    }
    Ok(copied)
}

/// Sync `world_id` from the leader store at `src_root` into the replica store
/// at `dst_root`. Returns the number of files copied.
pub fn sync_world(src_root: &Path, dst_root: &Path, world_id: &str) -> CoreResult<usize> {
    let src_world_dir = world_dir(src_root, world_id);
    let dst_world_dir = world_dir(dst_root, world_id);
    if !src_world_dir.exists() {
        return Err(CoreError::not_found(format!(
            "leader world {world_id} not found in {}",
            src_root.display()
        )));
    }
    if dst_world_dir.exists() && fs::read(&dst_world_dir.join("manifest.json")).is_ok() {
        // Preflight: manifests must agree if both exist.
        let src_manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(src_world_dir.join("manifest.json"))
                .map_err(|e| CoreError::Internal(e.to_string()))?,
        )
        .map_err(|e| CoreError::integrity(format!("parse leader manifest: {e}")))?;
        let dst_manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(dst_world_dir.join("manifest.json"))
                .map_err(|e| CoreError::Internal(e.to_string()))?,
        )
        .map_err(|e| CoreError::integrity(format!("parse replica manifest: {e}")))?;
        if src_manifest != dst_manifest {
            return Err(CoreError::conflict("replica manifest diverges from leader"));
        }
    }
    // Refuse sync when the replica is ahead of the leader.
    for branch in fs::read_dir(&src_world_dir)
        .map_err(|e| CoreError::Internal(e.to_string()))?
        .flatten()
    {
        if branch.file_type().map_err(|e| CoreError::Internal(e.to_string()))?.is_dir() {
            let src_log = branch_log_path(&src_world_dir, &branch.file_name().to_string_lossy());
            let dst_log = branch_log_path(&dst_world_dir, &branch.file_name().to_string_lossy());
            if let (Ok(src_bytes), Ok(dst_bytes)) = (fs::read(&src_log), fs::read(&dst_log)) {
                if dst_bytes.len() > src_bytes.len() {
                    return Err(CoreError::conflict(
                        "replica is ahead of leader; promotion instead of sync",
                    ));
                }
            }
        }
    }
    let copied = copy_missing_or_changed(&src_world_dir, &dst_world_dir)?;
    // Verify the replica opens and replays cleanly.
    let replica = World::open(&dst_world_dir, RuntimeOptions::default()).map_err(|e| {
        CoreError::integrity(format!("replica {world_id} does not open after sync: {e}"))
    })?;
    let leader = World::open(&src_world_dir, RuntimeOptions::default())
        .map_err(|e| CoreError::integrity(e.to_string()))?;
    for branch_id in leader.branches.keys() {
        let leader_head = leader.branch(branch_id).map_err(|e| CoreError::integrity(e.to_string()))?.head_seq();
        let replica_head = replica.branch(branch_id).map_err(|e| CoreError::integrity(e.to_string()))?.head_seq();
        if leader_head != replica_head {
            return Err(CoreError::conflict(format!(
                "replica branch {branch_id} head {replica_head} != leader head {leader_head}"
            )));
        }
    }
    Ok(copied)
}

/// Promote a replica world to a store root. Returns the world id.
pub fn promote(replica_root: &Path, dst_root: &Path, world_id: &str) -> CoreResult<()> {
    let src_dir = world_dir(replica_root, world_id);
    if !src_dir.exists() {
        return Err(CoreError::not_found(format!(
            "replica world {world_id} not found in {}",
            replica_root.display()
        )));
    }
    let dst_dir = world_dir(dst_root, world_id);
    if dst_dir.exists() {
        return Err(CoreError::conflict("target world already exists"));
    }
    copy_missing_or_changed(&src_dir, &dst_dir)?;
    let store = WorldStore::open(dst_root, RuntimeOptions::default())?;
    if !store.list().contains(&world_id.to_string()) {
        return Err(CoreError::integrity("promoted world failed to open"));
    }
    // Replay verification: every branch must open and replay to a nonzero
    // authoritative head when it has one.
    let world = store.world(world_id)?;
    for branch in world.branches.values() {
        if branch.head_seq() > 0 && branch.log.events().is_empty() {
            return Err(CoreError::integrity("promoted world has empty log"));
        }
    }
    Ok(())
}

/// Byte signature of a world directory for observability/tests: sorted
/// relative path -> file hash.
pub fn world_signature(root: &Path, world_id: &str) -> BTreeMap<String, String> {
    let dir = world_dir(root, world_id);
    let mut out = BTreeMap::new();
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(bytes) = fs::read(&p) {
                out.insert(
                    p.strip_prefix(root).unwrap_or(&p).to_string_lossy().into_owned(),
                    ue_core::sha256(&[&bytes[..]]).to_hex(),
                );
            }
        }
    }
    out
}
