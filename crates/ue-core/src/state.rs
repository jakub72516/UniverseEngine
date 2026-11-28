use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::hash::{hash_parts, sha256, Hash};
use crate::ruleset::{push_f64, push_u32, push_u64, Ruleset};

pub const INITIAL_STATE_FORMAT_VERSION: u32 = 1;
pub const STATE_FORMAT_VERSION: u32 = 1;
const STATE_MAGIC: &[u8; 8] = b"UESTATE\0";
const STATE_HASH_DOMAIN: &[u8] = b"UE-STATE-v1\0";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntitySpec {
    pub id: u64,
    pub position: [f64; 3],
    #[serde(default)]
    pub velocity: [f64; 3],
    pub mass: f64,
    #[serde(default)]
    pub radius: f64,
    #[serde(default)]
    pub charge: f64,
    #[serde(default)]
    pub material: u32,
}

impl EntitySpec {
    pub fn validate_physics(&self, ruleset: &Ruleset) -> CoreResult<()> {
        if self.id == 0 {
            return Err(CoreError::validation("entity id 0 is reserved"));
        }
        for (label, values) in [
            ("position", self.position),
            ("velocity", self.velocity),
        ] {
            for (axis, value) in values.iter().enumerate() {
                if !value.is_finite() {
                    return Err(CoreError::validation(format!(
                        "entity {} {label}[{axis}] must be finite",
                        self.id
                    )));
                }
            }
        }
        if !self.mass.is_finite() || self.mass < 0.0 {
            return Err(CoreError::validation(format!(
                "entity {} mass must be finite and non-negative",
                self.id
            )));
        }
        if !self.radius.is_finite() || self.radius < 0.0 {
            return Err(CoreError::validation(format!(
                "entity {} radius must be finite and non-negative",
                self.id
            )));
        }
        if !self.charge.is_finite() {
            return Err(CoreError::validation(format!(
                "entity {} charge must be finite",
                self.id
            )));
        }
        if ruleset.collisions == crate::ruleset::CollisionMode::Elastic && self.mass <= 0.0 {
            return Err(CoreError::validation(format!(
                "entity {} must have positive mass when collisions are enabled",
                self.id
            )));
        }
        for axis in 0..ruleset.dimensions as usize {
            if self.position[axis] < ruleset.bounds_min[axis]
                || self.position[axis] > ruleset.bounds_max[axis]
            {
                return Err(CoreError::validation(format!(
                    "entity {} position is outside world bounds on axis {axis}",
                    self.id
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Impulse {
    pub id: u64,
    pub delta_velocity: [f64; 3],
}

impl Impulse {
    pub fn validate(&self) -> CoreResult<()> {
        if self.id == 0 {
            return Err(CoreError::validation("impulse entity id 0 is reserved"));
        }
        for (axis, value) in self.delta_velocity.iter().enumerate() {
            if !value.is_finite() {
                return Err(CoreError::validation(format!(
                    "impulse[{axis}] must be finite"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialState {
    pub format_version: u32,
    pub entities: Vec<EntitySpec>,
}

impl InitialState {
    pub fn new(mut entities: Vec<EntitySpec>) -> Self {
        entities.sort_by_key(|e| e.id);
        Self {
            format_version: INITIAL_STATE_FORMAT_VERSION,
            entities,
        }
    }

    pub fn validate(&self, ruleset: &Ruleset) -> CoreResult<()> {
        if self.format_version != INITIAL_STATE_FORMAT_VERSION {
            return Err(CoreError::unsupported(format!(
                "initial state format {} is not supported",
                self.format_version
            )));
        }
        if self.entities.len() as u64 > ruleset.max_entities {
            return Err(CoreError::capacity(
                "initial state exceeds ruleset.max_entities",
            ));
        }
        let mut ids = std::collections::HashSet::with_capacity(self.entities.len());
        for entity in &self.entities {
            entity.validate_physics(ruleset)?;
            if !ids.insert(entity.id) {
                return Err(CoreError::validation(format!(
                    "duplicate entity id {} in initial state",
                    entity.id
                )));
            }
        }
        Ok(())
    }

    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut sorted: Vec<&EntitySpec> = self.entities.iter().collect();
        sorted.sort_by_key(|e| e.id);
        let mut out = Vec::with_capacity(16 + sorted.len() * 84);
        out.extend_from_slice(b"UEINITIAL");
        push_u32(&mut out, self.format_version);
        push_u64(&mut out, sorted.len() as u64);
        for entity in sorted {
            push_entity(&mut out, entity);
        }
        out
    }

    pub fn hash(&self) -> Hash {
        hash_parts(b"UE-INITIAL-v1", &[&self.canonical_bytes()])
    }
}

pub fn canonical_initial_state_hash(entities: &[EntitySpec]) -> Hash {
    InitialState::new(entities.to_vec()).hash()
}

fn push_entity(out: &mut Vec<u8>, entity: &EntitySpec) {
    push_u64(out, entity.id);
    push_u32(out, entity.material);
    for v in entity.position {
        push_f64(out, v);
    }
    for v in entity.velocity {
        push_f64(out, v);
    }
    push_f64(out, entity.mass);
    push_f64(out, entity.radius);
    push_f64(out, entity.charge);
}

/// Canonical header of a runtime state, matching the C++ engine encoding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateHeader {
    pub format_version: u32,
    pub dimensions: u8,
    pub numeric_mode: u32,
    pub boundary_mode: u32,
    pub collision_mode: u32,
    pub step_index: u64,
    pub seed: u64,
    pub ruleset_hash: Hash,
    pub entity_count: u64,
}

/// Physical runtime state independent of the engine implementation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeState {
    pub header: StateHeader,
    pub entities: Vec<EntitySpec>,
}

impl RuntimeState {
    pub fn from_parts(
        ruleset: &Ruleset,
        step_index: u64,
        seed: u64,
        mut entities: Vec<EntitySpec>,
    ) -> Self {
        entities.sort_by_key(|e| e.id);
        Self {
            header: StateHeader {
                format_version: STATE_FORMAT_VERSION,
                dimensions: ruleset.dimensions,
                numeric_mode: ruleset.numeric_mode.as_abi(),
                boundary_mode: ruleset.boundary.as_abi(),
                collision_mode: ruleset.collisions.as_abi(),
                step_index,
                seed,
                ruleset_hash: ruleset.hash(),
                entity_count: entities.len() as u64,
            },
            entities,
        }
    }

    /// Exact bytes hashed by the C++ engine and the independent verifier.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut sorted: Vec<&EntitySpec> = self.entities.iter().collect();
        sorted.sort_by_key(|e| e.id);
        let mut out = Vec::with_capacity(88 + sorted.len() * 84);
        out.extend_from_slice(STATE_MAGIC);
        push_u32(&mut out, self.header.format_version);
        push_u32(&mut out, self.header.dimensions as u32);
        push_u32(&mut out, self.header.numeric_mode);
        push_u32(&mut out, self.header.boundary_mode);
        push_u32(&mut out, self.header.collision_mode);
        push_u32(&mut out, 0);
        push_u64(&mut out, self.header.step_index);
        push_u64(&mut out, self.header.seed);
        out.extend_from_slice(&self.header.ruleset_hash.0);
        push_u64(&mut out, sorted.len() as u64);
        for entity in sorted {
            push_u64(&mut out, entity.id);
            push_u32(&mut out, entity.material);
            for v in entity.position {
                push_f64(&mut out, v);
            }
            for v in entity.velocity {
                push_f64(&mut out, v);
            }
            push_f64(&mut out, entity.mass);
            push_f64(&mut out, entity.radius);
            push_f64(&mut out, entity.charge);
        }
        out
    }

    pub fn state_hash(&self) -> Hash {
        // Must match the C++ engine exactly: domain (including the trailing
        // NUL) followed by the canonical state bytes, without length framing.
        sha256(&[STATE_HASH_DOMAIN, &self.canonical_bytes()])
    }

    pub fn parse(bytes: &[u8]) -> CoreResult<Self> {
        let mut reader = Reader::new(bytes);
        let magic = reader.bytes(8)?;
        if magic != STATE_MAGIC {
            return Err(CoreError::integrity("bad runtime state magic"));
        }
        let format_version = reader.u32()?;
        if format_version != STATE_FORMAT_VERSION {
            return Err(CoreError::unsupported(format!(
                "runtime state format {format_version} is not supported"
            )));
        }
        let dimensions = reader.u32()? as u8;
        let numeric_mode = reader.u32()?;
        let boundary_mode = reader.u32()?;
        let collision_mode = reader.u32()?;
        let reserved = reader.u32()?;
        if reserved != 0 {
            return Err(CoreError::integrity("runtime state reserved field is set"));
        }
        let step_index = reader.u64()?;
        let seed = reader.u64()?;
        let mut ruleset_bytes = [0u8; 32];
        ruleset_bytes.copy_from_slice(reader.bytes(32)?);
        let count = reader.u64()?;
        if count > 100_000_000 {
            return Err(CoreError::integrity("runtime state entity count is implausible"));
        }
        let mut entities = Vec::with_capacity(count.min(1_000_000) as usize);
        for _ in 0..count {
            let id = reader.u64()?;
            let material = reader.u32()?;
            let mut position = [0.0; 3];
            let mut velocity = [0.0; 3];
            for v in &mut position {
                *v = reader.f64()?;
            }
            for v in &mut velocity {
                *v = reader.f64()?;
            }
            let mass = reader.f64()?;
            let radius = reader.f64()?;
            let charge = reader.f64()?;
            entities.push(EntitySpec {
                id,
                position,
                velocity,
                mass,
                radius,
                charge,
                material,
            });
        }
        reader.finish()?;
        Ok(Self {
            header: StateHeader {
                format_version,
                dimensions,
                numeric_mode,
                boundary_mode,
                collision_mode,
                step_index,
                seed,
                ruleset_hash: Hash(ruleset_bytes),
                entity_count: count,
            },
            entities,
        })
    }
}

pub fn canonical_runtime_state(
    ruleset: &Ruleset,
    step_index: u64,
    seed: u64,
    entities: Vec<EntitySpec>,
) -> RuntimeState {
    RuntimeState::from_parts(ruleset, step_index, seed, entities)
}

struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }
    fn bytes(&mut self, len: usize) -> CoreResult<&'a [u8]> {
        if len > self.data.len().saturating_sub(self.offset) {
            return Err(CoreError::integrity("truncated runtime state"));
        }
        let out = &self.data[self.offset..self.offset + len];
        self.offset += len;
        Ok(out)
    }
    fn u32(&mut self) -> CoreResult<u32> {
        let b = self.bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> CoreResult<u64> {
        let b = self.bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
    fn f64(&mut self) -> CoreResult<f64> {
        Ok(f64::from_bits(self.u64()?))
    }
    fn finish(self) -> CoreResult<()> {
        if self.offset != self.data.len() {
            return Err(CoreError::integrity("trailing bytes in runtime state"));
        }
        Ok(())
    }
}
