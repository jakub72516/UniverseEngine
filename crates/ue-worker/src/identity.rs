//! Cluster membership and shard assignment.
//!
//! A cluster is a set of named nodes that agree on a cluster id and an
//! immutable shard count. World ownership is derived deterministically from
//! the world id, so every node computes the same assignment without a
//! coordinator. This is a placement layer, not a consensus protocol: changing
//! membership/shard count is an explicit, offline reconfiguration.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use ue_core::{hash_parts, now_ms, validate_identifier, CoreError, CoreResult};
use ue_store::atomic;

pub const IDENTITY_SCHEMA_VERSION: u32 = 1;
pub const IDENTITY_FILE: &str = "cluster.json";
const MAX_NODES: usize = 64;
const MAX_SHARDS: u32 = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterIdentity {
    pub schema_version: u32,
    pub cluster_id: String,
    pub node_id: String,
    pub shard_count: u32,
    /// Sorted, unique node ids. Every node must persist the same list.
    pub nodes: Vec<String>,
    pub created_at_ms: u64,
}

impl ClusterIdentity {
    pub fn new(
        cluster_id: String,
        node_id: String,
        shard_count: u32,
        mut nodes: Vec<String>,
    ) -> CoreResult<Self> {
        nodes.sort();
        nodes.dedup();
        let identity = Self {
            schema_version: IDENTITY_SCHEMA_VERSION,
            cluster_id,
            node_id,
            shard_count,
            nodes,
            created_at_ms: now_ms(),
        };
        identity.validate()?;
        Ok(identity)
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.schema_version != IDENTITY_SCHEMA_VERSION {
            return Err(CoreError::unsupported(format!(
                "cluster identity schema {} is not supported",
                self.schema_version
            )));
        }
        validate_identifier("cluster id", &self.cluster_id)?;
        validate_identifier("node id", &self.node_id)?;
        if self.shard_count == 0 || self.shard_count > MAX_SHARDS {
            return Err(CoreError::validation(format!(
                "shard_count must be in 1..={MAX_SHARDS}"
            )));
        }
        if self.nodes.is_empty() || self.nodes.len() > MAX_NODES {
            return Err(CoreError::validation(format!(
                "cluster must have 1..={MAX_NODES} nodes"
            )));
        }
        for node in &self.nodes {
            validate_identifier("node id", node)?;
        }
        if !self.nodes.windows(2).all(|w| w[0] < w[1]) {
            return Err(CoreError::validation(
                "cluster nodes must be sorted and unique",
            ));
        }
        if !self.nodes.iter().any(|node| node == &self.node_id) {
            return Err(CoreError::validation(format!(
                "node '{}' is not a member of cluster '{}'",
                self.node_id, self.cluster_id
            )));
        }
        Ok(())
    }

    pub fn path(root: &Path) -> PathBuf {
        root.join(IDENTITY_FILE)
    }

    /// Load the identity from a store root, returning `Ok(None)` when the root
    /// has no cluster identity. A present-but-invalid identity is an error:
    /// sharding must not silently degrade to "every node owns everything".
    pub fn load(root: &Path) -> CoreResult<Option<Self>> {
        let path = Self::path(root);
        if !path.exists() {
            return Ok(None);
        }
        let bytes = atomic::read_file_bounded(&path, 1024 * 1024)?;
        let identity: Self = serde_json::from_slice(&bytes)
            .map_err(|e| CoreError::integrity(format!("invalid {IDENTITY_FILE}: {e}")))?;
        identity.validate()?;
        Ok(Some(identity))
    }

    pub fn save(&self, root: &Path) -> CoreResult<()> {
        self.validate()?;
        atomic::ensure_dir(root)
            .map_err(|e| CoreError::Internal(format!("create {}: {e}", root.display())))?;
        let bytes = serde_json::to_vec_pretty(self)?;
        atomic::write_atomic(&Self::path(root), &bytes)
            .map_err(|e| CoreError::Internal(format!("write cluster identity: {e}")))?;
        Ok(())
    }

    pub fn load_or_create(
        root: &Path,
        cluster_id: String,
        node_id: String,
        shard_count: u32,
        nodes: Vec<String>,
    ) -> CoreResult<Self> {
        match Self::load(root)? {
            Some(existing) => {
                if existing.cluster_id != cluster_id
                    || existing.node_id != node_id
                    || existing.shard_count != shard_count
                {
                    return Err(CoreError::conflict(format!(
                        "{} already identifies cluster '{}' node '{}' with {} shards",
                        Self::path(root).display(),
                        existing.cluster_id,
                        existing.node_id,
                        existing.shard_count
                    )));
                }
                Ok(existing)
            }
            None => {
                let identity = Self::new(cluster_id, node_id, shard_count, nodes)?;
                identity.save(root)?;
                Ok(identity)
            }
        }
    }

    /// Stable shard for a world. The hash binds the cluster id so moving a
    /// store between clusters cannot silently keep the old placement.
    pub fn shard_of(&self, world_id: &str) -> u32 {
        let digest = hash_parts(
            b"UE-SHARD-v1",
            &[self.cluster_id.as_bytes(), world_id.as_bytes()],
        );
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&digest.0[..8]);
        (u64::from_le_bytes(bytes) % self.shard_count as u64) as u32
    }

    pub fn node_for_shard(&self, shard: u32) -> &str {
        let index = (shard as usize) % self.nodes.len();
        &self.nodes[index]
    }

    pub fn owner_of(&self, world_id: &str) -> &str {
        self.node_for_shard(self.shard_of(world_id))
    }

    pub fn owns_world(&self, world_id: &str) -> bool {
        self.owner_of(world_id) == self.node_id
    }

    /// Node -> owned worlds, covering every supplied world exactly once.
    pub fn assignment(&self, worlds: &[String]) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = self
            .nodes
            .iter()
            .map(|node| (node.clone(), Vec::new()))
            .collect();
        for world in worlds {
            out.entry(self.owner_of(world).to_string())
                .or_default()
                .push(world.clone());
        }
        for worlds in out.values_mut() {
            worlds.sort();
        }
        out
    }

    /// One placement record per world, useful for `shard-map`.
    pub fn placement(&self, worlds: &[String]) -> Vec<WorldPlacement> {
        let mut sorted: Vec<&String> = worlds.iter().collect();
        sorted.sort();
        sorted
            .into_iter()
            .map(|world| WorldPlacement {
                world_id: world.clone(),
                shard: self.shard_of(world),
                owner: self.owner_of(world).to_string(),
                local: self.owns_world(world),
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldPlacement {
    pub world_id: String,
    pub shard: u32,
    pub owner: String,
    pub local: bool,
}

/// Parse `a,b,c` into sorted unique node ids.
pub fn parse_nodes(value: &str) -> CoreResult<Vec<String>> {
    let nodes: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|node| !node.is_empty())
        .map(ToString::to_string)
        .collect();
    if nodes.is_empty() {
        return Err(CoreError::validation("--nodes must name at least one node"));
    }
    Ok(nodes)
}
