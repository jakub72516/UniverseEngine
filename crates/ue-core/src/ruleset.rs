use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::hash::{hash_parts, Hash};

pub const RULESET_SCHEMA_VERSION: u32 = 1;
pub const RULESET_NAME: &str = "particles";

/// Numeric execution mode. See `docs/reproducibility.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NumericMode {
    /// Sorted per-entity neighbor summation, IEEE-754 binary64, no FMA
    /// contraction, no fast-math. Independent verifier replay is expected to
    /// produce bit-identical canonical state hashes.
    #[default]
    Strict,
    /// Implementation-order neighbor summation. Faster, but not promised to
    /// be bit-reproducible across CPUs, compilers, thread counts or layouts.
    Fast,
}

impl NumericMode {
    pub fn as_abi(self) -> u32 {
        match self {
            NumericMode::Strict => 0,
            NumericMode::Fast => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryMode {
    #[default]
    Periodic,
    Reflect,
    Open,
}

impl BoundaryMode {
    pub fn as_abi(self) -> u32 {
        match self {
            BoundaryMode::Periodic => 0,
            BoundaryMode::Reflect => 1,
            BoundaryMode::Open => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CollisionMode {
    #[default]
    None,
    Elastic,
}

impl CollisionMode {
    pub fn as_abi(self) -> u32 {
        match self {
            CollisionMode::None => 0,
            CollisionMode::Elastic => 1,
        }
    }
}

/// Declarative physics for the `particles` ruleset.
///
/// The engine implements exactly these fields; changing a field changes
/// simulation behaviour and therefore the ruleset hash. Unknown fields are
/// rejected so an accepted world cannot silently ignore author intent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ruleset {
    pub schema_version: u32,
    pub name: String,
    pub version: String,
    pub numeric_mode: NumericMode,
    pub dimensions: u8,
    pub dt: f64,
    pub field_acceleration: [f64; 3],
    pub gravity_constant: f64,
    pub coulomb_constant: f64,
    pub softening: f64,
    pub interaction_radius: f64,
    pub drag: f64,
    pub max_speed: f64,
    pub boundary: BoundaryMode,
    pub bounds_min: [f64; 3],
    pub bounds_max: [f64; 3],
    pub collisions: CollisionMode,
    pub restitution: f64,
    pub wall_restitution: f64,
    /// 0 lets the engine choose based on host hardware. Strict mode results
    /// are independent of this value. Thread count is an execution hint, not a
    /// physical rule, and is deliberately excluded from the ruleset hash.
    pub threads: u32,
    pub max_entities: u64,
}

impl Default for Ruleset {
    fn default() -> Self {
        Self {
            schema_version: RULESET_SCHEMA_VERSION,
            name: RULESET_NAME.to_string(),
            version: "1.0.0".to_string(),
            numeric_mode: NumericMode::Strict,
            dimensions: 2,
            dt: 1.0 / 60.0,
            field_acceleration: [0.0, 0.0, 0.0],
            gravity_constant: 0.0,
            coulomb_constant: 0.0,
            softening: 0.01,
            interaction_radius: 0.0,
            drag: 0.0,
            max_speed: 0.0,
            boundary: BoundaryMode::Periodic,
            bounds_min: [0.0, 0.0, 0.0],
            bounds_max: [100.0, 100.0, 100.0],
            collisions: CollisionMode::None,
            restitution: 1.0,
            wall_restitution: 1.0,
            threads: 0,
            max_entities: 1_000_000,
        }
    }
}

fn finite(value: f64, name: &str) -> CoreResult<()> {
    if !value.is_finite() {
        return Err(CoreError::validation(format!("{name} must be finite")));
    }
    Ok(())
}

impl Ruleset {
    pub fn validate(&self) -> CoreResult<()> {
        if self.schema_version != RULESET_SCHEMA_VERSION {
            return Err(CoreError::unsupported(format!(
                "ruleset schema {} is not supported (expected {})",
                self.schema_version, RULESET_SCHEMA_VERSION
            )));
        }
        if self.name != RULESET_NAME {
            return Err(CoreError::unsupported(format!(
                "ruleset '{}' is not supported by this build (only '{RULESET_NAME}')",
                self.name
            )));
        }
        if self.version.trim().is_empty() {
            return Err(CoreError::validation("ruleset version must not be empty"));
        }
        if self.dimensions != 2 && self.dimensions != 3 {
            return Err(CoreError::validation("dimensions must be 2 or 3"));
        }
        if !self.dt.is_finite() || self.dt <= 0.0 || self.dt > 1e9 {
            return Err(CoreError::validation("dt must be finite and positive"));
        }
        for (value, name) in [
            (self.gravity_constant, "gravity_constant"),
            (self.coulomb_constant, "coulomb_constant"),
            (self.softening, "softening"),
            (self.interaction_radius, "interaction_radius"),
            (self.drag, "drag"),
            (self.max_speed, "max_speed"),
            (self.restitution, "restitution"),
            (self.wall_restitution, "wall_restitution"),
        ] {
            finite(value, name)?;
        }
        for i in 0..3 {
            finite(self.field_acceleration[i], "field_acceleration")?;
            finite(self.bounds_min[i], "bounds_min")?;
            finite(self.bounds_max[i], "bounds_max")?;
        }
        if self.softening < 0.0 {
            return Err(CoreError::validation("softening must be >= 0"));
        }
        if self.interaction_radius < 0.0 {
            return Err(CoreError::validation("interaction_radius must be >= 0"));
        }
        if !(0.0..=1.0).contains(&self.restitution) {
            return Err(CoreError::validation("restitution must be in [0,1]"));
        }
        if !(0.0..=1.0).contains(&self.wall_restitution) {
            return Err(CoreError::validation("wall_restitution must be in [0,1]"));
        }
        if self.collisions == CollisionMode::Elastic && self.numeric_mode == NumericMode::Fast {
            return Err(CoreError::validation(
                "elastic collisions require strict numeric mode",
            ));
        }
        if self.threads > 64 {
            return Err(CoreError::validation("threads must be <= 64"));
        }
        if !(self.bounds_max[0] > self.bounds_min[0]) {
            return Err(CoreError::validation("x bounds must have positive extent"));
        }
        if !(self.bounds_max[1] > self.bounds_min[1]) {
            return Err(CoreError::validation("y bounds must have positive extent"));
        }
        if self.dimensions == 3 && !(self.bounds_max[2] > self.bounds_min[2]) {
            return Err(CoreError::validation(
                "z bounds must have positive extent in 3D",
            ));
        }
        if self.max_entities == 0 || self.max_entities > 100_000_000 {
            return Err(CoreError::validation(
                "max_entities must be in [1, 100000000]",
            ));
        }
        Ok(())
    }

    /// Canonical byte encoding for the ruleset hash.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(b"UERULESET");
        push_u32(&mut out, self.schema_version);
        push_str(&mut out, &self.name);
        push_str(&mut out, &self.version);
        push_u32(&mut out, self.numeric_mode.as_abi());
        push_u32(&mut out, self.dimensions as u32);
        push_f64(&mut out, self.dt);
        for v in self.field_acceleration {
            push_f64(&mut out, v);
        }
        for v in [
            self.gravity_constant,
            self.coulomb_constant,
            self.softening,
            self.interaction_radius,
            self.drag,
            self.max_speed,
        ] {
            push_f64(&mut out, v);
        }
        push_u32(&mut out, self.boundary.as_abi());
        for v in self.bounds_min {
            push_f64(&mut out, v);
        }
        for v in self.bounds_max {
            push_f64(&mut out, v);
        }
        push_u32(&mut out, self.collisions.as_abi());
        push_f64(&mut out, self.restitution);
        push_f64(&mut out, self.wall_restitution);
        // `threads` is an execution hint and intentionally not hashed; strict
        // output must not depend on it and fast mode is not reproducible.
        push_u64(&mut out, self.max_entities);
        out
    }

    pub fn hash(&self) -> Hash {
        hash_parts(b"UE-RULESET-v1", &[&self.canonical_bytes()])
    }
}

pub(crate) fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}
pub(crate) fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}
pub(crate) fn push_f64(out: &mut Vec<u8>, value: f64) {
    out.extend_from_slice(&value.to_bits().to_le_bytes());
}
pub(crate) fn push_str(out: &mut Vec<u8>, value: &str) {
    push_u32(out, value.len() as u32);
    out.extend_from_slice(value.as_bytes());
}
