use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::agent::{AgentAction, AgentProgram, AgentUsage};
use crate::error::{CoreError, CoreResult};
use crate::hash::{hash_parts, Hash};
use crate::manifest::WorldManifest;
use crate::state::{EntitySpec, Impulse};

pub const EVENT_SCHEMA_VERSION: u32 = 1;
pub const GENESIS_SEQ: u64 = 0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub timestamp_ms: u64,
    pub author: String,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    Genesis {
        manifest_hash: Hash,
        initial_state_hash: Hash,
        initial_entities: u64,
    },
    Spawn {
        entities: Vec<EntitySpec>,
    },
    Remove {
        ids: Vec<u64>,
    },
    Impulse {
        impulses: Vec<Impulse>,
    },
    Step {
        steps: u64,
        /// State hash the producer observed after executing these steps. The
        /// independent verifier recomputes the state and rejects a mismatch.
        /// Absent for logs produced without engine checkpoints.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_state_hash: Option<Hash>,
    },
    Annotate {
        key: String,
        value: String,
    },
    /// Accepted output of one sandboxed agent run. The event is part of the
    /// authoritative history; the coordinator validated it before logging.
    AgentActions {
        agent_id: String,
        program_hash: Hash,
        usage: AgentUsage,
        actions: Vec<AgentAction>,
    },
    /// Registers an agent program with a bound entity id. The program is
    /// stored in history only; the VM program source is not part of canonical
    /// state.
    RegisterAgent {
        agent_id: String,
        entity_id: u64,
        program: AgentProgram,
    },
    /// Records a branch merge in the history. The merged suffix is validated
    /// by the merge planner before this event is accepted.
    Merge {
        source_branch: String,
        ancestor_seq: u64,
        note: String,
    },
    /// Shards set ownership for entities. Only owned entities are integrated
    /// and exported; ghosts are force sources. Canonical state unchanged.
    SetOwners { ids: Vec<u64>, owners: Vec<u32> },
    /// Shards mark entities as ghosts. Canonical state unchanged.
    SetGhosts { ids: Vec<u64> },
}

impl EventKind {
    pub fn as_name(&self) -> &'static str {
        match self {
            EventKind::Genesis { .. } => "genesis",
            EventKind::Spawn { .. } => "spawn",
            EventKind::Remove { .. } => "remove",
            EventKind::Impulse { .. } => "impulse",
            EventKind::Step { .. } => "step",
            EventKind::Annotate { .. } => "annotate",
            EventKind::AgentActions { .. } => "agent_actions",
            EventKind::RegisterAgent { .. } => "register_agent",
            EventKind::Merge { .. } => "merge",
            EventKind::SetOwners { .. } => "set_owners",
            EventKind::SetGhosts { .. } => "set_ghosts",
        }
    }
}

impl Event {
    pub fn genesis(
        manifest_hash: Hash,
        initial_state_hash: Hash,
        initial_entities: u64,
        timestamp_ms: u64,
    ) -> Self {
        Self {
            seq: GENESIS_SEQ,
            request_id: None,
            timestamp_ms,
            author: "system".to_string(),
            kind: EventKind::Genesis {
                manifest_hash,
                initial_state_hash,
                initial_entities,
            },
        }
    }

    pub fn hash(&self) -> Hash {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        hash_parts(b"UE-EVENT-v1", &[&bytes])
    }

    pub fn validate(&self, manifest: &WorldManifest) -> CoreResult<()> {
        if self.timestamp_ms == 0 && self.seq != GENESIS_SEQ {
            return Err(CoreError::validation("timestamp_ms must be positive"));
        }
        if self.author.is_empty() || self.author.len() > 160 {
            return Err(CoreError::validation(
                "event author must contain 1..=160 characters",
            ));
        }
        if let Some(request_id) = &self.request_id {
            if request_id.is_empty() || request_id.len() > 128 {
                return Err(CoreError::validation(
                    "request_id must contain 1..=128 characters",
                ));
            }
            if !request_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            {
                return Err(CoreError::validation(
                    "request_id contains unsupported characters",
                ));
            }
        }

        let limits = &manifest.limits;
        match &self.kind {
            EventKind::Genesis {
                manifest_hash,
                initial_state_hash,
                initial_entities,
            } => {
                if self.seq != GENESIS_SEQ {
                    return Err(CoreError::validation(
                        "genesis event must have sequence 0",
                    ));
                }
                if manifest_hash.is_zero() || initial_state_hash.is_zero() {
                    return Err(CoreError::validation(
                        "genesis hashes must be non-zero",
                    ));
                }
                if *initial_entities > limits.max_entities {
                    return Err(CoreError::validation(
                        "genesis initial entity count exceeds limit",
                    ));
                }
            }
            EventKind::Spawn { entities } => {
                if entities.is_empty()
                    || entities.len() > limits.max_event_entities as usize
                {
                    return Err(CoreError::validation(
                        "spawn batch must contain 1..=max_event_entities",
                    ));
                }
                let mut ids = HashSet::with_capacity(entities.len());
                for entity in entities {
                    entity.validate_physics(&manifest.ruleset)?;
                    manifest.check_material(entity.material)?;
                    if !ids.insert(entity.id) {
                        return Err(CoreError::validation(format!(
                            "duplicate entity id {} in spawn batch",
                            entity.id
                        )));
                    }
                }
            }
            EventKind::Remove { ids } => {
                if ids.is_empty() || ids.len() > limits.max_event_entities as usize {
                    return Err(CoreError::validation(
                        "remove batch must contain 1..=max_event_entities",
                    ));
                }
                let mut seen = HashSet::with_capacity(ids.len());
                for id in ids {
                    if *id == 0 {
                        return Err(CoreError::validation("entity id 0 is reserved"));
                    }
                    if !seen.insert(*id) {
                        return Err(CoreError::validation(format!(
                            "duplicate entity id {id} in remove batch"
                        )));
                    }
                }
            }
            EventKind::Impulse { impulses } => {
                if impulses.is_empty() || impulses.len() > limits.max_event_entities as usize {
                    return Err(CoreError::validation(
                        "impulse batch must contain 1..=max_event_entities",
                    ));
                }
                let mut seen = HashSet::with_capacity(impulses.len());
                for impulse in impulses {
                    impulse.validate()?;
                    if !seen.insert(impulse.id) {
                        return Err(CoreError::validation(format!(
                            "duplicate entity id {} in impulse batch",
                            impulse.id
                        )));
                    }
                }
            }
            EventKind::Step {
                steps,
                expected_state_hash,
            } => {
                if *steps == 0 || *steps > limits.max_steps_per_event {
                    return Err(CoreError::validation(
                        "step count must be in [1, max_steps_per_event]",
                    ));
                }
                if let Some(hash) = expected_state_hash {
                    if hash.is_zero() {
                        return Err(CoreError::validation(
                            "expected state hash must be non-zero",
                        ));
                    }
                }
            }
            EventKind::Annotate { key, value } => {
                if key.is_empty() || key.len() > 128 {
                    return Err(CoreError::validation(
                        "annotation key must contain 1..=128 characters",
                    ));
                }
                if !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
                {
                    return Err(CoreError::validation(
                        "annotation key contains unsupported characters",
                    ));
                }
                if value.len() > limits.max_annotation_bytes as usize {
                    return Err(CoreError::validation(
                        "annotation value exceeds max_annotation_bytes",
                    ));
                }
            }
            EventKind::AgentActions {
                agent_id,
                program_hash,
                usage,
                actions,
            } => {
                if !manifest.has_agents() {
                    return Err(CoreError::validation(
                        "world manifest does not permit the agent-vm extension",
                    ));
                }
                crate::validate_identifier("agent id", agent_id)?;
                if program_hash.is_zero() {
                    return Err(CoreError::validation(
                        "agent program hash must be non-zero",
                    ));
                }
                if usage.instructions > limits.agent_instruction_budget
                    || usage.memory_bytes > limits.agent_memory_bytes
                    || usage.output_bytes > limits.agent_output_bytes
                {
                    return Err(CoreError::capacity(
                        "agent usage exceeds world limits",
                    ));
                }
                if actions.len() > limits.max_event_entities as usize {
                    return Err(CoreError::validation(
                        "agent produced too many actions",
                    ));
                }
                for action in actions {
                    action.validate(manifest)?;
                }
            }
            EventKind::RegisterAgent {
                agent_id,
                entity_id,
                program,
            } => {
                if !manifest.has_agents() {
                    return Err(CoreError::validation(
                        "world manifest does not permit the agent-vm extension",
                    ));
                }
                crate::validate_identifier("agent id", agent_id)?;
                if *entity_id == 0 {
                    return Err(CoreError::validation(
                        "agent registration entity id 0 is reserved",
                    ));
                }
                program.validate(limits)?;
            }
            EventKind::Merge {
                source_branch,
                ancestor_seq,
                note,
            } => {
                crate::validate_identifier("source branch", source_branch)?;
                if *ancestor_seq == u64::MAX {
                    return Err(CoreError::validation("invalid merge ancestor"));
                }
                if note.len() > 4096 {
                    return Err(CoreError::validation("merge note is too long"));
                }
            }
            EventKind::SetOwners { ids, owners } => {
                if ids.is_empty()
                    || ids.len() != owners.len()
                    || ids.len() > limits.max_event_entities as usize
                {
                    return Err(CoreError::validation(
                        "owner assignment batch must contain 1..=max_event_entities entries",
                    ));
                }
            }
            EventKind::SetGhosts { ids } => {
                if ids.is_empty() || ids.len() > limits.max_event_entities as usize {
                    return Err(CoreError::validation(
                        "ghost batch must contain 1..=max_event_entities ids",
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn is_genesis(&self) -> bool {
        matches!(self.kind, EventKind::Genesis { .. })
    }

    pub fn is_step(&self) -> bool {
        matches!(self.kind, EventKind::Step { .. })
    }
}
