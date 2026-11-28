//! Durable storage primitives for the Universe Engine.
//!
//! The event log is the authoritative record. Snapshots are validated caches
//! that can always be reconstructed by replaying the log.

pub mod atomic;
pub mod crc32;
pub mod log;
pub mod snapshot;

pub use log::{EventLog, LogAppend, LogPolicy, LogRecord, RecoveryReport};
pub use snapshot::{LoadedSnapshot, SnapshotMeta, SnapshotStore};

pub const LOG_FORMAT_VERSION: u32 = 1;
pub const SNAPSHOT_FORMAT_VERSION: u32 = 1;
