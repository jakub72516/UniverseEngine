//! Safe, ownership-aware Rust wrapper around the versioned Universe Engine C
//! ABI. Only this crate contains `unsafe` FFI calls; all engine handles are
//! dropped exactly once and all buffers returned by the engine are released
//! by the engine's allocator.

use std::ffi::c_char;

use ue_core::agent::AgentAction;
use ue_core::event::{Event, EventKind};
use ue_core::hash::Hash;
use ue_core::ruleset::Ruleset;
use ue_core::state::{EntitySpec, Impulse};

pub const ABI_VERSION: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UeError {
    pub code: i32,
    pub reserved: u32,
    pub message: [u8; 192],
}

impl Default for UeError {
    fn default() -> Self {
        Self {
            code: 0,
            reserved: 0,
            message: [0; 192],
        }
    }
}

impl UeError {
    fn message(&self) -> String {
        let end = self
            .message
            .iter()
            .position(|b| *b == 0)
            .unwrap_or(self.message.len());
        String::from_utf8_lossy(&self.message[..end]).to_string()
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UeRuleset {
    pub struct_size: u32,
    pub abi_version: u32,
    pub dimensions: u32,
    pub numeric_mode: u32,
    pub boundary_mode: u32,
    pub collision_mode: u32,
    pub threads: u32,
    pub flags: u32,
    pub dt: f64,
    pub field_acceleration: [f64; 3],
    pub gravity_constant: f64,
    pub coulomb_constant: f64,
    pub softening: f64,
    pub interaction_radius: f64,
    pub drag: f64,
    pub max_speed: f64,
    pub restitution: f64,
    pub wall_restitution: f64,
    pub bounds_min: [f64; 3],
    pub bounds_max: [f64; 3],
    pub max_entities: u64,
    pub ruleset_hash: [u8; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UeEntity {
    pub id: u64,
    pub material: u32,
    pub flags: u32,
    pub owner: u32,
    pub reserved: u32,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub mass: f64,
    pub radius: f64,
    pub charge: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UeImpulse {
    pub id: u64,
    pub delta_velocity: [f64; 3],
}

#[repr(C)]
pub struct UeQuery {
    pub min: [f64; 3],
    pub max: [f64; 3],
    pub limit: u32,
    pub include_ghosts: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct UeWorldStats {
    pub step_index: u64,
    pub entity_count: u64,
    pub owned_count: u64,
    pub ghost_count: u64,
    pub interactions_last_step: u64,
    pub total_steps: u64,
    pub last_step_ms: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UeBuildInfo {
    pub abi_version: u32,
    pub compiler_major: u32,
    pub simd_level: u32,
    pub reserved: u32,
    pub version: [c_char; 32],
    pub compiler: [c_char; 64],
}

impl Default for UeBuildInfo {
    fn default() -> Self {
        Self {
            abi_version: 0,
            compiler_major: 0,
            simd_level: 0,
            reserved: 0,
            version: [0; 32],
            compiler: [0; 64],
        }
    }
}

#[repr(C)]
pub struct UeWorld {
    _private: [u8; 0],
}

extern "C" {
    fn ue_engine_abi_version() -> u32;
    fn ue_engine_build_info(out: *mut UeBuildInfo);
    fn ue_ruleset_defaults(out: *mut UeRuleset);
    fn ue_world_create(ruleset: *const UeRuleset, seed: u64, err: *mut UeError) -> *mut UeWorld;
    fn ue_world_destroy(world: *mut UeWorld);
    fn ue_world_import(
        ruleset: *const UeRuleset,
        seed: u64,
        state: *const u8,
        state_len: usize,
        err: *mut UeError,
    ) -> *mut UeWorld;
    fn ue_world_add_entities(
        world: *mut UeWorld,
        entities: *const UeEntity,
        count: usize,
        err: *mut UeError,
    ) -> i32;
    fn ue_world_remove_entities(
        world: *mut UeWorld,
        ids: *const u64,
        count: usize,
        err: *mut UeError,
    ) -> i32;
    fn ue_world_apply_impulses(
        world: *mut UeWorld,
        impulses: *const UeImpulse,
        count: usize,
        err: *mut UeError,
    ) -> i32;
    fn ue_world_step(world: *mut UeWorld, steps: u64, err: *mut UeError) -> i32;
    fn ue_world_step_owned(world: *mut UeWorld, steps: u64, err: *mut UeError) -> i32;
    fn ue_world_state_hash(world: *mut UeWorld, out: *mut u8, err: *mut UeError) -> i32;
    fn ue_world_state_export(
        world: *mut UeWorld,
        out: *mut *mut u8,
        out_len: *mut usize,
        err: *mut UeError,
    ) -> i32;
    fn ue_bytes_free(bytes: *mut u8, len: usize);
    fn ue_world_entity_count(world: *mut UeWorld, out: *mut u64, err: *mut UeError) -> i32;
    fn ue_world_entity_exists(
        world: *mut UeWorld,
        id: u64,
        out_exists: *mut u32,
        err: *mut UeError,
    ) -> i32;
    fn ue_world_get_entity(
        world: *mut UeWorld,
        id: u64,
        out: *mut UeEntity,
        err: *mut UeError,
    ) -> i32;
    fn ue_world_step_index(world: *mut UeWorld, out: *mut u64, err: *mut UeError) -> i32;
    fn ue_world_get_stats(
        world: *mut UeWorld,
        out: *mut UeWorldStats,
        err: *mut UeError,
    ) -> i32;
    fn ue_world_query_entities(
        world: *mut UeWorld,
        query: *const UeQuery,
        out: *mut *mut UeEntity,
        out_count: *mut usize,
        err: *mut UeError,
    ) -> i32;
    fn ue_entities_free(entities: *mut UeEntity, count: usize);
    fn ue_world_set_owners(
        world: *mut UeWorld,
        ids: *const u64,
        owners: *const u32,
        count: usize,
        err: *mut UeError,
    ) -> i32;
    fn ue_world_set_ghosts(
        world: *mut UeWorld,
        ids: *const u64,
        count: usize,
        err: *mut UeError,
    ) -> i32;
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("engine error {code}: {message}")]
pub struct EngineError {
    pub code: i32,
    pub message: String,
}

impl EngineError {
    pub fn is_invalid(&self) -> bool {
        self.code == 1
    }
}

fn check(code: i32, err: &UeError) -> Result<(), EngineError> {
    if code == 0 {
        return Ok(());
    }
    Err(EngineError {
        code: if err.code != 0 { err.code } else { code },
        message: if err.code != 0 {
            err.message()
        } else {
            "engine returned an error without a message".to_string()
        },
    })
}

pub fn engine_abi_version() -> u32 {
    unsafe { ue_engine_abi_version() }
}

#[derive(Debug, Clone)]
pub struct BuildInfo {
    pub abi_version: u32,
    pub compiler: String,
    pub version: String,
    pub simd_level: u32,
}

pub fn build_info() -> BuildInfo {
    let mut info = UeBuildInfo::default();
    unsafe { ue_engine_build_info(&mut info) };
    let read = |bytes: &[c_char]| {
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(
            &bytes[..end]
                .iter()
                .map(|b| *b as u8)
                .collect::<Vec<u8>>(),
        )
        .to_string()
    };
    BuildInfo {
        abi_version: info.abi_version,
        compiler: read(&info.compiler),
        version: read(&info.version),
        simd_level: info.simd_level,
    }
}

pub fn default_ruleset() -> UeRuleset {
    let mut out = UeRuleset {
        struct_size: std::mem::size_of::<UeRuleset>() as u32,
        abi_version: ABI_VERSION,
        dimensions: 3,
        numeric_mode: 0,
        boundary_mode: 0,
        collision_mode: 0,
        threads: 0,
        flags: 0,
        dt: 1.0 / 60.0,
        field_acceleration: [0.0; 3],
        gravity_constant: 0.0,
        coulomb_constant: 0.0,
        softening: 0.01,
        interaction_radius: 0.0,
        drag: 0.0,
        max_speed: 0.0,
        restitution: 1.0,
        wall_restitution: 1.0,
        bounds_min: [0.0; 3],
        bounds_max: [100.0; 3],
        max_entities: 10_000_000,
        ruleset_hash: [0; 32],
    };
    unsafe { ue_ruleset_defaults(&mut out) };
    out
}

fn to_ffi_ruleset(ruleset: &Ruleset) -> UeRuleset {
    let mut out = default_ruleset();
    out.struct_size = std::mem::size_of::<UeRuleset>() as u32;
    out.abi_version = ABI_VERSION;
    out.dimensions = ruleset.dimensions as u32;
    out.numeric_mode = ruleset.numeric_mode.as_abi();
    out.boundary_mode = ruleset.boundary.as_abi();
    out.collision_mode = ruleset.collisions.as_abi();
    out.threads = ruleset.threads;
    out.flags = 0;
    out.dt = ruleset.dt;
    out.field_acceleration = ruleset.field_acceleration;
    out.gravity_constant = ruleset.gravity_constant;
    out.coulomb_constant = ruleset.coulomb_constant;
    out.softening = ruleset.softening;
    out.interaction_radius = ruleset.interaction_radius;
    out.drag = ruleset.drag;
    out.max_speed = ruleset.max_speed;
    out.restitution = ruleset.restitution;
    out.wall_restitution = ruleset.wall_restitution;
    out.bounds_min = ruleset.bounds_min;
    out.bounds_max = ruleset.bounds_max;
    out.max_entities = ruleset.max_entities;
    out.ruleset_hash = ruleset.hash().0;
    out
}

fn to_ffi_entity(entity: &EntitySpec, ghost: bool) -> UeEntity {
    UeEntity {
        id: entity.id,
        material: entity.material,
        flags: if ghost { 2 } else { 1 },
        owner: 0,
        reserved: 0,
        position: entity.position,
        velocity: entity.velocity,
        mass: entity.mass,
        radius: entity.radius,
        charge: entity.charge,
    }
}

#[derive(Debug, Clone)]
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

/// Owned engine world handle. Not `Sync`; use a mutex for shared access.
pub struct EngineWorld {
    ptr: *mut UeWorld,
}

unsafe impl Send for EngineWorld {}

impl EngineWorld {
    pub fn create(ruleset: &Ruleset, seed: u64) -> Result<Self, EngineError> {
        let ffi = to_ffi_ruleset(ruleset);
        let mut err = UeError::default();
        let ptr = unsafe { ue_world_create(&ffi, seed, &mut err) };
        if ptr.is_null() {
            return Err(EngineError {
                code: if err.code != 0 { err.code } else { 7 },
                message: err.message(),
            });
        }
        Ok(Self { ptr })
    }

    pub fn import(ruleset: &Ruleset, seed: u64, bytes: &[u8]) -> Result<Self, EngineError> {
        let ffi = to_ffi_ruleset(ruleset);
        let mut err = UeError::default();
        let ptr = unsafe {
            ue_world_import(&ffi, seed, bytes.as_ptr(), bytes.len(), &mut err)
        };
        if ptr.is_null() {
            return Err(EngineError {
                code: if err.code != 0 { err.code } else { 7 },
                message: err.message(),
            });
        }
        Ok(Self { ptr })
    }

    pub fn add_entities(&mut self, entities: &[EntitySpec]) -> Result<(), EngineError> {
        self.add_entities_with_ghosts(entities, false)
    }

    pub fn add_ghost_entities(&mut self, entities: &[EntitySpec]) -> Result<(), EngineError> {
        self.add_entities_with_ghosts(entities, true)
    }

    fn add_entities_with_ghosts(
        &mut self,
        entities: &[EntitySpec],
        ghost: bool,
    ) -> Result<(), EngineError> {
        let ffi: Vec<UeEntity> = entities
            .iter()
            .map(|e| to_ffi_entity(e, ghost))
            .collect();
        let mut err = UeError::default();
        let code = unsafe {
            ue_world_add_entities(self.ptr, ffi.as_ptr(), ffi.len(), &mut err)
        };
        check(code, &err)
    }

    pub fn remove_entities(&mut self, ids: &[u64]) -> Result<(), EngineError> {
        let mut err = UeError::default();
        let code = unsafe { ue_world_remove_entities(self.ptr, ids.as_ptr(), ids.len(), &mut err) };
        check(code, &err)
    }

    pub fn apply_impulses(&mut self, impulses: &[Impulse]) -> Result<(), EngineError> {
        let ffi: Vec<UeImpulse> = impulses
            .iter()
            .map(|i| UeImpulse {
                id: i.id,
                delta_velocity: i.delta_velocity,
            })
            .collect();
        let mut err = UeError::default();
        let code = unsafe {
            ue_world_apply_impulses(self.ptr, ffi.as_ptr(), ffi.len(), &mut err)
        };
        check(code, &err)
    }

    pub fn step(&mut self, steps: u64) -> Result<(), EngineError> {
        let mut err = UeError::default();
        let code = unsafe { ue_world_step(self.ptr, steps, &mut err) };
        check(code, &err)
    }

    pub fn step_owned(&mut self, steps: u64) -> Result<(), EngineError> {
        let mut err = UeError::default();
        let code = unsafe { ue_world_step_owned(self.ptr, steps, &mut err) };
        check(code, &err)
    }

    pub fn state_hash(&self) -> Result<Hash, EngineError> {
        let mut out = [0u8; 32];
        let mut err = UeError::default();
        let code = unsafe { ue_world_state_hash(self.ptr, out.as_mut_ptr(), &mut err) };
        check(code, &err)?;
        Ok(Hash(out))
    }

    pub fn export_state(&self) -> Result<Vec<u8>, EngineError> {
        let mut bytes: *mut u8 = std::ptr::null_mut();
        let mut len: usize = 0;
        let mut err = UeError::default();
        let code = unsafe { ue_world_state_export(self.ptr, &mut bytes, &mut len, &mut err) };
        check(code, &err)?;
        if bytes.is_null() {
            return Err(EngineError {
                code: 7,
                message: "engine returned a null state buffer".to_string(),
            });
        }
        let out = unsafe { std::slice::from_raw_parts(bytes, len).to_vec() };
        unsafe { ue_bytes_free(bytes, len) };
        Ok(out)
    }

    pub fn entity_count(&self) -> Result<u64, EngineError> {
        let mut out = 0u64;
        let mut err = UeError::default();
        let code = unsafe { ue_world_entity_count(self.ptr, &mut out, &mut err) };
        check(code, &err)?;
        Ok(out)
    }

    pub fn entity_exists(&self, id: u64) -> Result<bool, EngineError> {
        let mut out = 0u32;
        let mut err = UeError::default();
        let code = unsafe { ue_world_entity_exists(self.ptr, id, &mut out, &mut err) };
        check(code, &err)?;
        Ok(out != 0)
    }

    pub fn get_entity(&self, id: u64) -> Result<EntityView, EngineError> {
        let mut out = UeEntity {
            id: 0,
            material: 0,
            flags: 0,
            owner: 0,
            reserved: 0,
            position: [0.0, 0.0, 0.0],
            velocity: [0.0, 0.0, 0.0],
            mass: 0.0,
            radius: 0.0,
            charge: 0.0,
        };
        let mut err = UeError::default();
        let code = unsafe { ue_world_get_entity(self.ptr, id, &mut out, &mut err) };
        check(code, &err)?;
        Ok(EntityView {
            id: out.id,
            material: out.material,
            owned: out.flags & 1 != 0,
            owner: out.owner,
            position: out.position,
            velocity: out.velocity,
            mass: out.mass,
            radius: out.radius,
            charge: out.charge,
        })
    }

    pub fn step_index(&self) -> Result<u64, EngineError> {
        let mut out = 0u64;
        let mut err = UeError::default();
        let code = unsafe { ue_world_step_index(self.ptr, &mut out, &mut err) };
        check(code, &err)?;
        Ok(out)
    }

    pub fn stats(&self) -> Result<UeWorldStats, EngineError> {
        let mut out = UeWorldStats::default();
        let mut err = UeError::default();
        let code = unsafe { ue_world_get_stats(self.ptr, &mut out, &mut err) };
        check(code, &err)?;
        Ok(out)
    }

    pub fn query_entities(
        &self,
        min: [f64; 3],
        max: [f64; 3],
        limit: u32,
        include_ghosts: bool,
    ) -> Result<Vec<EntityView>, EngineError> {
        let query = UeQuery {
            min,
            max,
            limit,
            include_ghosts: if include_ghosts { 1 } else { 0 },
        };
        let mut out: *mut UeEntity = std::ptr::null_mut();
        let mut count = 0usize;
        let mut err = UeError::default();
        let code = unsafe {
            ue_world_query_entities(self.ptr, &query, &mut out, &mut count, &mut err)
        };
        check(code, &err)?;
        if out.is_null() || count == 0 {
            return Ok(Vec::new());
        }
        let slice = unsafe { std::slice::from_raw_parts(out, count) };
        let entities = slice
            .iter()
            .map(|e| EntityView {
                id: e.id,
                material: e.material,
                owned: e.flags & 1 != 0,
                owner: e.owner,
                position: e.position,
                velocity: e.velocity,
                mass: e.mass,
                radius: e.radius,
                charge: e.charge,
            })
            .collect();
        unsafe { ue_entities_free(out, count) };
        Ok(entities)
    }

    pub fn set_owners(&mut self, ids: &[u64], owners: &[u32]) -> Result<(), EngineError> {
        let mut err = UeError::default();
        let code = unsafe {
            ue_world_set_owners(self.ptr, ids.as_ptr(), owners.as_ptr(), ids.len(), &mut err)
        };
        check(code, &err)
    }

    pub fn set_ghosts(&mut self, ids: &[u64]) -> Result<(), EngineError> {
        let mut err = UeError::default();
        let code = unsafe { ue_world_set_ghosts(self.ptr, ids.as_ptr(), ids.len(), &mut err) };
        check(code, &err)
    }

    /// Apply an authoritative event. Genesis and annotation events do not
    /// change engine state. AgentActions are applied action-by-action; callers
    /// must have validated them against current state first.
    pub fn apply_event(&mut self, event: &Event) -> Result<(), EngineError> {
        match &event.kind {
            EventKind::SetOwners { ids, owners } => self.set_owners(ids, owners),
            EventKind::SetGhosts { ids } => self.set_ghosts(ids),
            EventKind::Genesis { .. }
            | EventKind::Annotate { .. }
            | EventKind::Merge { .. }
            | EventKind::RegisterAgent { .. } => Ok(()),
            EventKind::Spawn { entities } => self.add_entities(entities),
            EventKind::Remove { ids } => self.remove_entities(ids),
            EventKind::Impulse { impulses } => self.apply_impulses(impulses),
            EventKind::Step { steps, .. } => self.step(*steps),
            EventKind::AgentActions { actions, .. } => {
                for action in actions {
                    match action {
                        AgentAction::Spawn { entity } => {
                            self.add_entities(std::slice::from_ref(entity))?;
                        }
                        AgentAction::Remove { id } => {
                            self.remove_entities(std::slice::from_ref(id))?;
                        }
                        AgentAction::Impulse { id, delta_velocity } => {
                            self.apply_impulses(&[Impulse {
                                id: *id,
                                delta_velocity: *delta_velocity,
                            }])?;
                        }
                        AgentAction::Message { .. } => {}
                    }
                }
                Ok(())
            }
        }
    }
}

impl Drop for EngineWorld {
    fn drop(&mut self) {
        unsafe { ue_world_destroy(self.ptr) };
    }
}
