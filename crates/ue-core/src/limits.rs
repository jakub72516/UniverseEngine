use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

/// Per-world resource limits. These are part of the versioned world package
/// and are enforced by the runtime on every accepted event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub max_entities: u64,
    pub max_event_entities: u32,
    pub max_steps_per_event: u64,
    pub max_events_per_second: u32,
    pub max_history_events: u64,
    pub max_annotation_bytes: u32,
    pub max_agents: u32,
    pub agent_instruction_budget: u64,
    pub agent_memory_bytes: u64,
    pub agent_output_bytes: u64,
    pub snapshot_every_steps: u64,
    pub keep_snapshots: u32,
    pub max_query_results: u32,
    pub verification_max_entities: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entities: 100_000,
            max_event_entities: 10_000,
            max_steps_per_event: 10_000,
            max_events_per_second: 1_000,
            max_history_events: 10_000_000,
            max_annotation_bytes: 16_384,
            max_agents: 256,
            agent_instruction_budget: 100_000,
            agent_memory_bytes: 65_536,
            agent_output_bytes: 4_096,
            snapshot_every_steps: 500,
            keep_snapshots: 5,
            max_query_results: 100_000,
            verification_max_entities: 200_000,
        }
    }
}

impl Limits {
    pub fn validate(&self) -> CoreResult<()> {
        if self.max_entities == 0 {
            return Err(CoreError::validation("limits.max_entities must be > 0"));
        }
        if self.max_event_entities == 0 {
            return Err(CoreError::validation(
                "limits.max_event_entities must be > 0",
            ));
        }
        if self.max_steps_per_event == 0 {
            return Err(CoreError::validation(
                "limits.max_steps_per_event must be > 0",
            ));
        }
        if self.max_events_per_second == 0 {
            return Err(CoreError::validation(
                "limits.max_events_per_second must be > 0",
            ));
        }
        if self.max_history_events < 16 {
            return Err(CoreError::validation(
                "limits.max_history_events must be at least 16",
            ));
        }
        if self.max_annotation_bytes == 0 || self.max_annotation_bytes > 1_048_576 {
            return Err(CoreError::validation(
                "limits.max_annotation_bytes must be in [1, 1048576]",
            ));
        }
        if self.max_agents > 100_000 {
            return Err(CoreError::validation("limits.max_agents is too large"));
        }
        if self.agent_instruction_budget == 0 || self.agent_instruction_budget > 100_000_000 {
            return Err(CoreError::validation(
                "limits.agent_instruction_budget must be in [1, 100000000]",
            ));
        }
        if self.agent_memory_bytes < 256 || self.agent_memory_bytes > 64 * 1024 * 1024 {
            return Err(CoreError::validation(
                "limits.agent_memory_bytes must be in [256, 67108864]",
            ));
        }
        if self.agent_output_bytes == 0 || self.agent_output_bytes > 1_048_576 {
            return Err(CoreError::validation(
                "limits.agent_output_bytes must be in [1, 1048576]",
            ));
        }
        if self.snapshot_every_steps == 0 {
            return Err(CoreError::validation(
                "limits.snapshot_every_steps must be > 0",
            ));
        }
        if self.keep_snapshots == 0 || self.keep_snapshots > 1000 {
            return Err(CoreError::validation(
                "limits.keep_snapshots must be in [1, 1000]",
            ));
        }
        if self.max_query_results == 0 {
            return Err(CoreError::validation(
                "limits.max_query_results must be > 0",
            ));
        }
        if self.verification_max_entities == 0 {
            return Err(CoreError::validation(
                "limits.verification_max_entities must be > 0",
            ));
        }
        Ok(())
    }
}
