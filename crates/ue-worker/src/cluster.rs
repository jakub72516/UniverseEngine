//! Cluster roles with lease-guarded failover.
//!
//! A leader publishes a short-lived lease next to its store. A follower syncs
//! while the leader world exists, and promotes its replica only when the world
//! is absent *and* the leader lease is absent or expired. The lease reduces
//! accidental double promotion; it is not a consensus protocol and cannot
//! prevent split brain when two nodes can both write while unable to see each
//! other. See `docs/operations.md`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use ue_core::{now_ms, CoreError, CoreResult};
use ue_runtime::paths::world_dir;
use ue_store::atomic;

use crate::identity::ClusterIdentity;
use crate::replication::{promote, sync_world};

pub const LEASE_FILE: &str = "cluster-leader.json";
pub const LEASE_TTL_MS: u64 = 10_000;
pub const LEASE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaderLease {
    pub schema_version: u32,
    pub world_id: String,
    pub node_id: String,
    pub epoch: u64,
    pub expires_at_ms: u64,
}

impl LeaderLease {
    pub fn path(root: &Path) -> PathBuf {
        root.join(LEASE_FILE)
    }

    pub fn read(root: &Path) -> CoreResult<Option<Self>> {
        let path = Self::path(root);
        if !path.exists() {
            return Ok(None);
        }
        let bytes = atomic::read_file_bounded(&path, 256 * 1024)?;
        let lease: Self = serde_json::from_slice(&bytes)
            .map_err(|e| CoreError::integrity(format!("invalid {LEASE_FILE}: {e}")))?;
        lease.validate()?;
        Ok(Some(lease))
    }

    pub fn write(&self, root: &Path) -> CoreResult<()> {
        self.validate()?;
        atomic::ensure_dir(root)
            .map_err(|e| CoreError::Internal(format!("create {}: {e}", root.display())))?;
        let bytes = serde_json::to_vec_pretty(self)?;
        atomic::write_atomic(&Self::path(root), &bytes)
            .map_err(|e| CoreError::Internal(format!("write leader lease: {e}")))?;
        Ok(())
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.schema_version != LEASE_SCHEMA_VERSION {
            return Err(CoreError::unsupported(format!(
                "leader lease schema {} is not supported",
                self.schema_version
            )));
        }
        if self.world_id.is_empty() || self.world_id.len() > 96 {
            return Err(CoreError::validation("lease world_id is invalid"));
        }
        if self.node_id.is_empty() || self.node_id.len() > 96 {
            return Err(CoreError::validation("lease node_id is invalid"));
        }
        if self.epoch == 0 {
            return Err(CoreError::validation("lease epoch must be positive"));
        }
        Ok(())
    }

    pub fn is_live(&self, now: u64) -> bool {
        self.expires_at_ms > now
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Leader,
    Follower,
}

fn node_id(root: &Path) -> String {
    ClusterIdentity::load(root)
        .ok()
        .flatten()
        .map(|identity| identity.node_id)
        .unwrap_or_else(|| "leader".to_string())
}

/// Renew the leader lease. The epoch increases monotonically as long as the
/// previous lease file is readable; this is diagnostic fencing information,
/// not a distributed lock.
pub fn renew_lease(world_id: &str, root: &Path, now: u64) -> CoreResult<LeaderLease> {
    let epoch = LeaderLease::read(root)?
        .map(|lease| lease.epoch.saturating_add(1))
        .unwrap_or(1);
    let lease = LeaderLease {
        schema_version: LEASE_SCHEMA_VERSION,
        world_id: world_id.to_string(),
        node_id: node_id(root),
        epoch,
        expires_at_ms: now.saturating_add(LEASE_TTL_MS),
    };
    lease.write(root)?;
    Ok(lease)
}

/// One cluster iteration for `world_id` from the follower's replica store.
/// Returns the new log head (seq) and whether we promoted.
pub fn cluster_step(
    world_id: &str,
    leader_root: &Path,
    follower_store_root: &Path,
    follower_replica_root: &Path,
    role: Role,
) -> CoreResult<(u64, bool)> {
    match role {
        Role::Leader => {
            let store = ue_runtime::WorldStore::open(leader_root, Default::default())?;
            let world = store.world(world_id)?;
            let head = world
                .branch("main")
                .map_err(|e| CoreError::Internal(e.to_string()))?
                .head_seq();
            let lease = renew_lease(world_id, leader_root, now_ms())?;
            tracing::debug!(
                world = world_id,
                head,
                epoch = lease.epoch,
                "leader lease renewed"
            );
            Ok((head, false))
        }
        Role::Follower => {
            let leader_world = world_dir(leader_root, world_id);
            if !leader_world.exists() {
                let now = now_ms();
                if let Some(lease) = LeaderLease::read(leader_root)? {
                    if lease.world_id == world_id && lease.is_live(now) {
                        tracing::warn!(
                            world = world_id,
                            leader = %lease.node_id,
                            epoch = lease.epoch,
                            "leader world missing but lease is live; waiting"
                        );
                        let head = replica_head(world_id, follower_store_root).unwrap_or(0);
                        return Ok((head, false));
                    }
                }
                // Leader gone and its lease is absent or expired: promote.
                tracing::warn!(world = world_id, "leader gone; promoting replica");
                promote(follower_replica_root, follower_store_root, world_id)?;
                let head = replica_head(world_id, follower_store_root)?;
                let previous_epoch = LeaderLease::read(leader_root)?
                    .map(|lease| lease.epoch)
                    .unwrap_or(0);
                let lease = LeaderLease {
                    schema_version: LEASE_SCHEMA_VERSION,
                    world_id: world_id.to_string(),
                    node_id: node_id(follower_store_root),
                    epoch: previous_epoch.saturating_add(1),
                    expires_at_ms: now.saturating_add(LEASE_TTL_MS),
                };
                lease.write(follower_store_root)?;
                Ok((head, true))
            } else {
                let copied = sync_world(leader_root, follower_store_root, world_id)?;
                tracing::debug!(world = world_id, copied, "replica synchronized");
                let head = replica_head(world_id, follower_store_root)?;
                Ok((head, false))
            }
        }
    }
}

fn replica_head(world_id: &str, store_root: &Path) -> CoreResult<u64> {
    let store = ue_runtime::WorldStore::open(store_root, Default::default())?;
    let world = store.world(world_id)?;
    Ok(world
        .branch("main")
        .map_err(|e| CoreError::Internal(e.to_string()))?
        .head_seq())
}

/// Bounding delay for cluster checks.
pub fn poll_interval() -> Duration {
    Duration::from_secs(5)
}
