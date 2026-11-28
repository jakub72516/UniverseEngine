use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::hash::Hash;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BranchStatus {
    #[default]
    Active,
    Paused,
    Archived,
    /// Merge produced conflicts and requires operator or user resolution.
    Conflicted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchMeta {
    pub schema_version: u32,
    pub world_id: String,
    pub branch_id: String,
    pub name: String,
    pub parent_branch: Option<String>,
    /// Parent event sequence after which the branch diverged. The branch log
    /// contains the copied prefix 0..=fork_seq followed by divergent events.
    pub fork_seq: Option<u64>,
    pub created_at_ms: u64,
    pub head_seq: u64,
    pub step_index: u64,
    pub state_hash: Hash,
    pub status: BranchStatus,
    /// Merge provenance, when this branch was created by a merge.
    #[serde(default)]
    pub merged_from: Vec<String>,
    #[serde(default)]
    pub common_ancestor: Option<u64>,
}

impl BranchMeta {
    pub fn validate(&self) -> CoreResult<()> {
        if self.schema_version != 1 {
            return Err(CoreError::unsupported(format!(
                "branch metadata schema {} is not supported",
                self.schema_version
            )));
        }
        crate::validate_identifier("world id", &self.world_id)?;
        crate::validate_identifier("branch id", &self.branch_id)?;
        if self.name.trim().is_empty() || self.name.len() > 120 {
            return Err(CoreError::validation(
                "branch name must contain 1..=120 characters",
            ));
        }
        if let Some(parent) = &self.parent_branch {
            crate::validate_identifier("parent branch", parent)?;
            if self.fork_seq.is_none() {
                return Err(CoreError::validation(
                    "fork_seq is required when parent_branch is set",
                ));
            }
            if self.fork_seq.unwrap() > self.head_seq {
                return Err(CoreError::validation(
                    "fork_seq must not exceed head_seq",
                ));
            }
        } else if self.fork_seq.is_some() {
            return Err(CoreError::validation(
                "fork_seq requires a parent_branch",
            ));
        }
        if self.head_seq > self.fork_seq.unwrap_or(0) && self.state_hash.is_zero() {
            return Err(CoreError::validation(
                "non-empty branch must have a non-zero state hash",
            ));
        }
        if self.status == BranchStatus::Conflicted && self.merged_from.is_empty() {
            return Err(CoreError::validation(
                "conflicted branch must record merge provenance",
            ));
        }
        Ok(())
    }
}

/// A world lineage groups branches that share one immutable manifest,
/// initial state and ruleset. Branches may have independent event histories.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lineage {
    pub schema_version: u32,
    pub world_id: String,
    pub created_at_ms: u64,
    pub manifest_hash: Hash,
    pub ruleset_hash: Hash,
    pub initial_state_hash: Hash,
    pub root_branch: String,
    pub branches: BTreeMap<String, BranchMeta>,
}

impl Lineage {
    pub fn validate(&self) -> CoreResult<()> {
        if self.schema_version != 1 {
            return Err(CoreError::unsupported(format!(
                "lineage schema {} is not supported",
                self.schema_version
            )));
        }
        crate::validate_identifier("world id", &self.world_id)?;
        crate::validate_identifier("root branch", &self.root_branch)?;
        if self.manifest_hash.is_zero()
            || self.ruleset_hash.is_zero()
            || self.initial_state_hash.is_zero()
        {
            return Err(CoreError::validation(
                "lineage hashes must be non-zero",
            ));
        }
        if self.branches.is_empty() {
            return Err(CoreError::validation("lineage must contain a root branch"));
        }
        if !self.branches.contains_key(&self.root_branch) {
            return Err(CoreError::validation(
                "root branch is missing from lineage",
            ));
        }
        for (key, branch) in &self.branches {
            branch.validate()?;
            if key != &branch.branch_id {
                return Err(CoreError::integrity(
                    "branch map key does not match branch_id",
                ));
            }
            if branch.world_id != self.world_id {
                return Err(CoreError::integrity(
                    "branch world_id does not match lineage",
                ));
            }
        }
        Ok(())
    }
}
