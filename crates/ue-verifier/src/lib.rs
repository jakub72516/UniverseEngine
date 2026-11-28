//! Independent verification for Universe Engine histories.
//!
//! `reference` is a from-scratch implementation of the strict particle rules.
//! `replay` applies authoritative events and checks recorded state hashes.
//! Neither module calls the C++ engine.

pub mod reference;
pub mod replay;
pub mod ueasm;

pub use reference::ReferenceState;
pub use replay::{verify_history, ReplayVerifier, VerificationReport};
