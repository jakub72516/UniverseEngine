//! Durable world runtime: manifests, event history, branches, snapshots,
//! engine execution and independent verification.

pub mod branch;
pub mod commands;
pub mod metrics;
pub mod paths;
pub mod world;

pub use commands::{
    BranchSummary, CreateWorldRequest, EntityQuery, EntityView, StateView, SubmitCommand,
    SubmitOutcome, SubmitRequest, WorldSummary,
};
pub use world::{RuntimeOptions, World, WorldStore};

/// Default directory for durable world data. Relative paths are resolved
/// against the current working directory by the caller.
pub const DEFAULT_DATA_DIR: &str = "data";
