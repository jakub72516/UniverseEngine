use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::hash::{hash_parts, Hash};
use crate::manifest::WorldManifest;
use crate::ruleset::{push_str, push_u32, push_u64};
use crate::state::EntitySpec;

pub const AGENT_PROGRAM_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentBudget {
    pub max_instructions: u64,
    pub max_memory_bytes: u64,
    pub max_output_bytes: u64,
}

impl AgentBudget {
    pub fn within(&self, limits: &crate::limits::Limits) -> bool {
        self.max_instructions > 0
            && self.max_instructions <= limits.agent_instruction_budget
            && self.max_memory_bytes <= limits.agent_memory_bytes
            && self.max_output_bytes <= limits.agent_output_bytes
    }
}

/// A declarative agent program. Programs are interpreted in the sandboxed,
/// deterministic `ueasm` VM; this is not native code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentProgram {
    pub schema_version: u32,
    pub name: String,
    pub source: String,
    pub budget: AgentBudget,
}

impl AgentProgram {
    pub fn validate(&self, limits: &crate::limits::Limits) -> CoreResult<()> {
        if self.schema_version != AGENT_PROGRAM_SCHEMA_VERSION {
            return Err(CoreError::unsupported(format!(
                "agent program schema {} is not supported",
                self.schema_version
            )));
        }
        if self.name.trim().is_empty() || self.name.len() > 96 {
            return Err(CoreError::validation(
                "agent name must contain 1..=96 characters",
            ));
        }
        if self.source.len() > 1_000_000 {
            return Err(CoreError::capacity("agent source is too large"));
        }
        if !self.budget.within(limits) {
            return Err(CoreError::validation(
                "agent budget exceeds world limits",
            ));
        }
        Ok(())
    }

    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.source.len() + 128);
        out.extend_from_slice(b"UEAGENT");
        push_u32(&mut out, self.schema_version);
        push_str(&mut out, &self.name);
        push_str(&mut out, &self.source);
        push_u64(&mut out, self.budget.max_instructions);
        push_u64(&mut out, self.budget.max_memory_bytes);
        push_u64(&mut out, self.budget.max_output_bytes);
        out
    }

    pub fn hash(&self) -> Hash {
        hash_parts(b"UE-AGENT-v1", &[&self.canonical_bytes()])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentAction {
    Impulse {
        id: u64,
        delta_velocity: [f64; 3],
    },
    Spawn {
        entity: EntitySpec,
    },
    Remove {
        id: u64,
    },
    Message {
        text: String,
    },
}

impl AgentAction {
    pub fn validate(&self, manifest: &WorldManifest) -> CoreResult<()> {
        match self {
            AgentAction::Impulse { id, delta_velocity } => {
                if *id == 0 {
                    return Err(CoreError::validation("agent impulse id 0 is reserved"));
                }
                for (axis, value) in delta_velocity.iter().enumerate() {
                    if !value.is_finite() {
                        return Err(CoreError::validation(format!(
                            "agent impulse axis {axis} must be finite"
                        )));
                    }
                }
                let max = manifest.limits.agent_output_bytes as f64;
                for value in delta_velocity {
                    if value.abs() > 1_000_000.0_f64.min(max * 10.0) {
                        return Err(CoreError::validation(
                            "agent impulse magnitude exceeds policy",
                        ));
                    }
                }
            }
            AgentAction::Spawn { entity } => {
                entity.validate_physics(&manifest.ruleset)?;
                manifest.check_material(entity.material)?;
            }
            AgentAction::Remove { id } => {
                if *id == 0 {
                    return Err(CoreError::validation("agent remove id 0 is reserved"));
                }
            }
            AgentAction::Message { text } => {
                if text.len() > manifest.limits.max_annotation_bytes as usize {
                    return Err(CoreError::validation("agent message is too long"));
                }
            }
        }
        Ok(())
    }
}

/// Counters reported by the sandbox for one agent run. The coordinator
/// rejects runs that exceed the declared program or world budgets. The
/// independent verifier checks the counters against the program and limits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentUsage {
    pub instructions: u64,
    pub memory_bytes: u64,
    pub output_bytes: u64,
}
