//! Versioned data model shared by the Universe Engine platform, verifier, CLI
//! and API.
//!
//! Canonical encodings in this crate are part of the world specification. A
//! change to field order, numeric representation or domain strings must be
//! accompanied by a format version bump.

pub mod agent;
pub mod branch;
pub mod error;
pub mod event;
pub mod hash;
pub mod limits;
pub mod manifest;
pub mod ruleset;
pub mod scenarios;
pub mod state;

pub use error::{CoreError, CoreResult};
pub use hash::{hash_parts, sha256, Hash};
pub use limits::Limits;
pub use manifest::{
    Extension, ExtensionKind, InitialStateRef, Material, WorldManifest,
    MANIFEST_SCHEMA_VERSION,
};
pub use ruleset::{
    BoundaryMode, CollisionMode, NumericMode, Ruleset, RULESET_SCHEMA_VERSION,
};
pub use state::{
    canonical_initial_state_hash, canonical_runtime_state, EntitySpec, Impulse, InitialState,
    RuntimeState, StateHeader, INITIAL_STATE_FORMAT_VERSION, STATE_FORMAT_VERSION,
};
pub use ueasm::AgentContext;
pub use event::{Event, EventKind, EVENT_SCHEMA_VERSION, GENESIS_SEQ};
pub use branch::{BranchMeta, BranchStatus, Lineage};
pub mod ueasm;

pub use agent::{AgentAction, AgentBudget, AgentProgram};

/// Format version reported by the Rust platform as a whole.
pub const PLATFORM_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Identifier rules for worlds, branches and agents. We keep identifiers
/// ASCII-only so they can be safely used in paths, URLs and logs.
pub fn validate_identifier(kind: &str, value: &str) -> CoreResult<()> {
    if value.is_empty() || value.len() > 96 {
        return Err(CoreError::validation(format!(
            "{kind} must contain 1..=96 characters"
        )));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(CoreError::validation(format!(
            "{kind} may only contain ASCII letters, digits, '-', '_' and '.'"
        )));
    }
    Ok(())
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
