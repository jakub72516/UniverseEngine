use serde::{Deserialize, Serialize};

use ue_core::agent::AgentProgram;
use ue_core::branch::BranchStatus;
use ue_core::hash::Hash;
use ue_core::manifest::WorldManifest;
use ue_core::state::{EntitySpec, Impulse, InitialState};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWorldRequest {
    /// Optional client-chosen id. A content-derived id is assigned otherwise.
    #[serde(default)]
    pub world_id: Option<String>,
    pub manifest: WorldManifest,
    pub initial: InitialState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SubmitCommand {
    Spawn { entities: Vec<EntitySpec> },
    Remove { ids: Vec<u64> },
    Impulse { impulses: Vec<Impulse> },
    Step { steps: u64 },
    Annotate { key: String, value: String },
    /// Registers a `ueasm` agent program bound to an existing entity id.
    RegisterAgent {
        agent_id: String,
        entity_id: u64,
        program: AgentProgram,
    },
    /// Appends the authoritative output of the agent's bounded VM to history.
    RunAgent { agent_id: String },
    /// Marks entities as owned by the named shard (via entity id -> owner
    /// mapping). Ownership is engine-level: only owned entities are
    /// integrated/exported.
    SetOwners { assignments: Vec<(u64, u32)> },
    /// Marks entities as ghosts (owned = 0) so they act as force sources.
    SetGhosts { ids: Vec<u64> },
}

impl SubmitCommand {
    pub fn kind_name(&self) -> &'static str {
        match self {
            SubmitCommand::Spawn { .. } => "spawn",
            SubmitCommand::Remove { .. } => "remove",
            SubmitCommand::Impulse { .. } => "impulse",
            SubmitCommand::Step { .. } => "step",
            SubmitCommand::Annotate { .. } => "annotate",
            SubmitCommand::RegisterAgent { .. } => "register_agent",
            SubmitCommand::RunAgent { .. } => "run_agent",
            SubmitCommand::SetOwners { .. } => "set_owners",
            SubmitCommand::SetGhosts { .. } => "set_ghosts",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default = "default_author")]
    pub author: String,
    #[serde(default)]
    pub timestamp_ms: Option<u64>,
    pub command: SubmitCommand,
}

fn default_author() -> String {
    "api".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitOutcome {
    pub branch_id: String,
    pub seq: u64,
    pub duplicate: bool,
    pub event_hash: Hash,
    pub state_hash: Hash,
    pub step_index: u64,
    pub entity_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityQuery {
    pub min: [f64; 3],
    pub max: [f64; 3],
    #[serde(default = "default_query_limit")]
    pub limit: u32,
    #[serde(default)]
    pub include_ghosts: bool,
}

fn default_query_limit() -> u32 {
    1000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityView {
    pub id: u64,
    pub material: u32,
    pub owned: bool,
    pub owner: u32,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub mass: f64,
    pub radius: f64,
    pub charge: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateView {
    pub world_id: String,
    pub branch_id: String,
    pub seq: u64,
    pub step_index: u64,
    pub state_hash: Hash,
    pub entity_count: u64,
    pub truncated: bool,
    pub entities: Vec<EntityView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchSummary {
    pub branch_id: String,
    pub name: String,
    pub status: BranchStatus,
    pub parent_branch: Option<String>,
    pub fork_seq: Option<u64>,
    pub head_seq: u64,
    pub step_index: u64,
    pub state_hash: Hash,
    pub entity_count: u64,
    pub log_bytes: u64,
    pub snapshot_count: usize,
    pub merged_from: Vec<String>,
    pub recovery_warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldSummary {
    pub world_id: String,
    pub name: String,
    pub manifest_hash: Hash,
    pub ruleset_hash: Hash,
    pub initial_state_hash: Hash,
    pub created_at_ms: u64,
    pub branches: Vec<BranchSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotSummary {
    pub seq: u64,
    pub step_index: u64,
    pub state_hash: Hash,
    pub state_len: u64,
    pub created_at_ms: u64,
}
