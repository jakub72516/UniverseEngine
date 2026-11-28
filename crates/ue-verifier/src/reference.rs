//! Independent reference simulation for the `particles` ruleset.
//!
//! This module deliberately does not call the C++ engine and shares no code
//! with it. It implements the published strict-mode semantics directly.
//!
//! Strict-mode guarantees:
//!  - binary64 arithmetic with no contraction or fast-math;
//!  - per-entity force contributions accumulated in ascending entity-id order;
//!  - collision pairs resolved in ascending `(id_a, id_b)` order.
//!
//! The reference currently models a single-owner world with no ghosts. That is
//! exactly the state a canonical engine snapshot contains. Verifying sharded
//! worlds that rely on ghost replicas additionally requires the ownership map,
//! which is intentionally not part of the canonical state.

use std::collections::HashMap;

use ue_core::hash::Hash;
use ue_core::ruleset::{BoundaryMode, CollisionMode, NumericMode, Ruleset};
use ue_core::state::{EntitySpec, Impulse, RuntimeState};

#[derive(Debug, Clone)]
pub struct ReferenceState {
    pub ruleset: Ruleset,
    pub seed: u64,
    pub step_index: u64,
    entities: Vec<EntitySpec>,
    /// Ids currently ghosted; ghost entities are excluded from canonical
    /// state, matching the engine's export.
    ghost_ids: std::collections::HashSet<u64>,
}

impl ReferenceState {
    pub fn new(ruleset: Ruleset, seed: u64) -> Self {
        Self {
            ruleset,
            seed,
            step_index: 0,
            entities: Vec::new(),
            ghost_ids: std::collections::HashSet::new(),
        }
    }

    /// Canonical entities: ghosts excluded (mirrors the engine export).
    pub fn canonical_entities(&self) -> Vec<EntitySpec> {
        self.entities
            .iter()
            .filter(|e| !self.ghost_ids.contains(&e.id))
            .cloned()
            .collect()
    }

    /// Mark entities owned (`owners == 0` marks the entity as a ghost).
    pub fn set_owners(&mut self, ids: &[u64], owners: &[u32]) -> Result<(), String> {
        if ids.len() != owners.len() {
            return Err("owner assignment length mismatch".to_string());
        }
        for (id, owner) in ids.iter().zip(owners.iter()) {
            if self.find(*id).is_none() {
                return Err(format!("entity id {id} not found"));
            }
            if *owner == 0 {
                self.ghost_ids.insert(*id);
            } else {
                self.ghost_ids.remove(id);
            }
        }
        Ok(())
    }

    /// Mark entities as ghosts; they are excluded from canonical state until
    /// re-owned.
    pub fn set_ghosts(&mut self, ids: &[u64]) -> Result<(), String> {
        for id in ids {
            if self.find(*id).is_none() {
                return Err(format!("entity id {id} not found"));
            }
            self.ghost_ids.insert(*id);
        }
        Ok(())
    }

    pub fn from_entities(
        ruleset: Ruleset,
        seed: u64,
        entities: Vec<EntitySpec>,
    ) -> Result<Self, String> {
        let mut state = Self::new(ruleset, seed);
        state.add_entities(entities)?;
        Ok(state)
    }

    pub fn entities(&self) -> &[EntitySpec] {
        &self.entities
    }

    pub fn entity_count(&self) -> usize {
        self.canonical_entities().len()
    }

    pub fn find(&self, id: u64) -> Option<usize> {
        self.entities.binary_search_by_key(&id, |e| e.id).ok()
    }

    pub fn add_entities(&mut self, mut new_entities: Vec<EntitySpec>) -> Result<(), String> {
        new_entities.sort_by_key(|e| e.id);
        for pair in new_entities.windows(2) {
            if pair[0].id == pair[1].id {
                return Err(format!("duplicate entity id {} in batch", pair[0].id));
            }
        }
        for entity in &new_entities {
            if entity.id == 0 {
                return Err("entity id 0 is reserved".to_string());
            }
            if self.find(entity.id).is_some() {
                return Err(format!("entity id {} already exists", entity.id));
            }
        }
        let old = std::mem::take(&mut self.entities);
        self.entities = merge_sorted(old, new_entities);
        Ok(())
    }

    pub fn remove_entities(&mut self, ids: &[u64]) -> Result<(), String> {
        for id in ids {
            if self.find(*id).is_none() {
                return Err(format!("entity id {id} not found"));
            }
        }
        let remove: std::collections::HashSet<u64> = ids.iter().copied().collect();
        self.entities.retain(|e| !remove.contains(&e.id));
        Ok(())
    }

    pub fn apply_impulses(&mut self, impulses: &[Impulse]) -> Result<(), String> {
        for impulse in impulses {
            if self.find(impulse.id).is_none() {
                return Err(format!("entity id {} not found", impulse.id));
            }
            for value in impulse.delta_velocity {
                if !value.is_finite() {
                    return Err("impulse is not finite".to_string());
                }
            }
        }
        for impulse in impulses {
            let idx = self.find(impulse.id).unwrap();
            for axis in 0..3 {
                self.entities[idx].velocity[axis] += impulse.delta_velocity[axis];
            }
        }
        Ok(())
    }

    pub fn step(&mut self, steps: u64) -> Result<(), String> {
        if self.ruleset.numeric_mode != NumericMode::Strict {
            return Err("the independent reference only replays strict numeric mode".to_string());
        }
        self.ruleset
            .validate()
            .map_err(|e| format!("ruleset is invalid: {e}"))?;
        for _ in 0..steps {
            self.step_once();
        }
        Ok(())
    }

    fn step_once(&mut self) {
        let axes = self.ruleset.dimensions as usize;
        let n = self.entities.len();
        if n == 0 {
            self.step_index += 1;
            return;
        }
        let mut accel = vec![[0.0f64; 3]; n];
        self.compute_forces(&mut accel, axes);
        let mut dead = vec![false; n];
        for i in 0..n {
            self.integrate(i, accel[i], axes, &mut dead);
        }
        if self.ruleset.collisions == CollisionMode::Elastic {
            self.resolve_collisions(axes, &dead);
        }
        if dead.iter().any(|d| *d) {
            let entities = std::mem::take(&mut self.entities);
            self.entities = entities
                .into_iter()
                .zip(dead.iter())
                .filter_map(|(e, dead)| if *dead { None } else { Some(e) })
                .collect();
        }
        self.step_index += 1;
    }

    fn compute_forces(&self, accel: &mut [[f64; 3]], axes: usize) {
        let n = self.entities.len();
        for i in 0..n {
            accel[i] = [
                self.ruleset.field_acceleration[0],
                self.ruleset.field_acceleration[1],
                if axes == 3 {
                    self.ruleset.field_acceleration[2]
                } else {
                    0.0
                },
            ];
        }
        if self.ruleset.interaction_radius <= 0.0
            || (self.ruleset.gravity_constant == 0.0 && self.ruleset.coulomb_constant == 0.0)
        {
            return;
        }
        let cutoff2 = self.ruleset.interaction_radius * self.ruleset.interaction_radius;
        let soft2 = self.ruleset.softening * self.ruleset.softening;
        let grid = self.build_grid(self.ruleset.interaction_radius);
        for i in 0..n {
            let mut candidates: Vec<usize> = grid.candidates(i);
            candidates.sort_by_key(|j| self.entities[*j].id);
            candidates.dedup();
            let mut sx = 0.0f64;
            let mut sy = 0.0f64;
            let mut sz = 0.0f64;
            let qi = self.entities[i].charge;
            for j in candidates {
                if i == j {
                    continue;
                }
                let (dx, dy, dz) = self.delta(i, j, axes);
                let raw2 = dx * dx + dy * dy + dz * dz;
                if !(raw2 > 0.0) || raw2 > cutoff2 {
                    continue;
                }
                let denom = raw2 + soft2;
                let inv = 1.0 / denom.sqrt();
                let inv3 = inv * inv * inv;
                let coeff = self.ruleset.gravity_constant * self.entities[j].mass
                    - self.ruleset.coulomb_constant * qi * self.entities[j].charge;
                if coeff == 0.0 {
                    continue;
                }
                sx += coeff * dx * inv3;
                sy += coeff * dy * inv3;
                if axes == 3 {
                    sz += coeff * dz * inv3;
                }
            }
            accel[i][0] += sx;
            accel[i][1] += sy;
            if axes == 3 {
                accel[i][2] += sz;
            }
        }
    }

    fn integrate(&mut self, i: usize, accel: [f64; 3], axes: usize, dead: &mut [bool]) {
        let dt = self.ruleset.dt;
        let e = &mut self.entities[i];
        let mut vx = e.velocity[0] + accel[0] * dt;
        let mut vy = e.velocity[1] + accel[1] * dt;
        let mut vz = e.velocity[2] + (if axes == 3 { accel[2] * dt } else { 0.0 });
        if self.ruleset.drag > 0.0 {
            let mut factor = 1.0 - self.ruleset.drag * dt;
            if factor < 0.0 {
                factor = 0.0;
            }
            vx *= factor;
            vy *= factor;
            if axes == 3 {
                vz *= factor;
            }
        }
        if self.ruleset.max_speed > 0.0 {
            let speed2 = vx * vx + vy * vy + if axes == 3 { vz * vz } else { 0.0 };
            let max2 = self.ruleset.max_speed * self.ruleset.max_speed;
            if speed2 > max2 && speed2 > 0.0 {
                let scale = self.ruleset.max_speed / speed2.sqrt();
                vx *= scale;
                vy *= scale;
                if axes == 3 {
                    vz *= scale;
                }
            }
        }
        let mut px = e.position[0] + vx * dt;
        let mut py = e.position[1] + vy * dt;
        let mut pz = e.position[2] + (if axes == 3 { vz * dt } else { 0.0 });

        match self.ruleset.boundary {
            BoundaryMode::Periodic => {
                px = wrap(
                    px,
                    self.ruleset.bounds_min[0],
                    self.ruleset.bounds_max[0],
                );
                py = wrap(
                    py,
                    self.ruleset.bounds_min[1],
                    self.ruleset.bounds_max[1],
                );
                if axes == 3 {
                    pz = wrap(
                        pz,
                        self.ruleset.bounds_min[2],
                        self.ruleset.bounds_max[2],
                    );
                }
            }
            BoundaryMode::Reflect => {
                let (npx, nvx) = reflect(
                    px,
                    vx,
                    self.ruleset.bounds_min[0],
                    self.ruleset.bounds_max[0],
                    self.ruleset.wall_restitution,
                );
                px = npx;
                vx = nvx;
                let (npy, nvy) = reflect(
                    py,
                    vy,
                    self.ruleset.bounds_min[1],
                    self.ruleset.bounds_max[1],
                    self.ruleset.wall_restitution,
                );
                py = npy;
                vy = nvy;
                if axes == 3 {
                    let (npz, nvz) = reflect(
                        pz,
                        vz,
                        self.ruleset.bounds_min[2],
                        self.ruleset.bounds_max[2],
                        self.ruleset.wall_restitution,
                    );
                    pz = npz;
                    vz = nvz;
                }
            }
            BoundaryMode::Open => {
                let mut outside = px < self.ruleset.bounds_min[0]
                    || px > self.ruleset.bounds_max[0]
                    || py < self.ruleset.bounds_min[1]
                    || py > self.ruleset.bounds_max[1];
                if axes == 3 {
                    outside = outside
                        || pz < self.ruleset.bounds_min[2]
                        || pz > self.ruleset.bounds_max[2];
                }
                dead[i] = outside;
            }
        }

        e.velocity[0] = vx;
        e.velocity[1] = vy;
        e.velocity[2] = vz;
        e.position[0] = px;
        e.position[1] = py;
        if axes == 3 {
            e.position[2] = pz;
        }
    }

    fn resolve_collisions(&mut self, axes: usize, dead: &[bool]) {
        let n = self.entities.len();
        if n < 2 {
            return;
        }
        let max_radius = self
            .entities
            .iter()
            .enumerate()
            .filter(|(i, _)| !dead[*i])
            .map(|(_, e)| e.radius)
            .fold(0.0f64, f64::max);
        if !(max_radius > 0.0) {
            return;
        }
        let cell = 2.0 * max_radius;
        let grid = self.build_grid_filtered(cell, Some(dead));
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        for i in 0..n {
            if dead[i] {
                continue;
            }
            let contact = self.entities[i].radius + max_radius;
            for j in grid.candidates(i) {
                if j == i || dead[j] {
                    continue;
                }
                if self.entities[i].id >= self.entities[j].id {
                    continue;
                }
                let (dx, dy, dz) = self.delta(i, j, axes);
                let dist2 = dx * dx + dy * dy + dz * dz;
                if dist2 <= 0.0 {
                    continue;
                }
                // The grid was built with a cell size that covers the largest
                // possible contact distance, so this test is exact.
                let contact2 = contact * contact;
                if dist2 <= contact2 {
                    pairs.push((i, j));
                }
            }
        }
        pairs.sort_by_key(|(i, j)| (self.entities[*i].id, self.entities[*j].id));
        pairs.dedup();
        for (i, j) in pairs {
            let (dx, dy, dz) = self.delta(i, j, axes);
            let dist2 = dx * dx + dy * dy + dz * dz;
            let rsum = self.entities[i].radius + self.entities[j].radius;
            if !(dist2 < rsum * rsum) || !(dist2 > 0.0) {
                continue;
            }
            let dist = dist2.sqrt();
            let nx = dx / dist;
            let ny = dy / dist;
            let nz = if axes == 3 { dz / dist } else { 0.0 };
            let vrel = (self.entities[j].velocity[0] - self.entities[i].velocity[0]) * nx
                + (self.entities[j].velocity[1] - self.entities[i].velocity[1]) * ny
                + if axes == 3 {
                    (self.entities[j].velocity[2] - self.entities[i].velocity[2]) * nz
                } else {
                    0.0
                };
            let inv_i = 1.0 / self.entities[i].mass;
            let inv_j = 1.0 / self.entities[j].mass;
            let inv_sum = inv_i + inv_j;
            if vrel < 0.0 {
                let jimp = -(1.0 + self.ruleset.restitution) * vrel / inv_sum;
                self.entities[i].velocity[0] -= jimp * nx * inv_i;
                self.entities[i].velocity[1] -= jimp * ny * inv_i;
                if axes == 3 {
                    self.entities[i].velocity[2] -= jimp * nz * inv_i;
                }
                self.entities[j].velocity[0] += jimp * nx * inv_j;
                self.entities[j].velocity[1] += jimp * ny * inv_j;
                if axes == 3 {
                    self.entities[j].velocity[2] += jimp * nz * inv_j;
                }
            }
            let overlap = rsum - dist;
            if overlap > 0.0 {
                let ci = overlap * (inv_i / inv_sum);
                let cj = overlap * (inv_j / inv_sum);
                self.entities[i].position[0] -= nx * ci;
                self.entities[i].position[1] -= ny * ci;
                if axes == 3 {
                    self.entities[i].position[2] -= nz * ci;
                }
                self.entities[j].position[0] += nx * cj;
                self.entities[j].position[1] += ny * cj;
                if axes == 3 {
                    self.entities[j].position[2] += nz * cj;
                }
            }
        }
    }

    fn delta(&self, i: usize, j: usize, axes: usize) -> (f64, f64, f64) {
        let mut dx = self.entities[j].position[0] - self.entities[i].position[0];
        let mut dy = self.entities[j].position[1] - self.entities[i].position[1];
        let mut dz = if axes == 3 {
            self.entities[j].position[2] - self.entities[i].position[2]
        } else {
            0.0
        };
        if self.ruleset.boundary == BoundaryMode::Periodic {
            dx = min_image(dx, self.ruleset.bounds_max[0] - self.ruleset.bounds_min[0]);
            dy = min_image(dy, self.ruleset.bounds_max[1] - self.ruleset.bounds_min[1]);
            if axes == 3 {
                dz = min_image(dz, self.ruleset.bounds_max[2] - self.ruleset.bounds_min[2]);
            }
        }
        (dx, dy, dz)
    }

    fn build_grid(&self, cell: f64) -> Grid {
        self.build_grid_filtered(cell, None)
    }

    fn build_grid_filtered(&self, cell: f64, dead: Option<&[bool]>) -> Grid {
        let axes = self.ruleset.dimensions as usize;
        let mut ext = [
            self.ruleset.bounds_max[0] - self.ruleset.bounds_min[0],
            self.ruleset.bounds_max[1] - self.ruleset.bounds_min[1],
            self.ruleset.bounds_max[2] - self.ruleset.bounds_min[2],
        ];
        if axes == 2 {
            ext[2] = 1.0;
        }
        let dims = [
            cell_dims(ext[0], cell),
            cell_dims(ext[1], cell),
            if axes == 3 { cell_dims(ext[2], cell) } else { 1 },
        ];
        let mut map: HashMap<(i64, i64, i64), Vec<usize>> = HashMap::new();
        for (i, e) in self.entities.iter().enumerate() {
            if dead.map(|d| d[i]).unwrap_or(false) {
                continue;
            }
            let key = cell_key(e.position, &self.ruleset, cell, dims, axes);
            map.entry(key).or_default().push(i);
        }
        Grid {
            map,
            dims,
            axes,
            periodic: self.ruleset.boundary == BoundaryMode::Periodic,
            cell,
            min: self.ruleset.bounds_min,
            positions: self.entities.iter().map(|e| e.position).collect(),
        }
    }

    pub fn runtime_state(&self) -> RuntimeState {
        RuntimeState::from_parts(
            &self.ruleset,
            self.step_index,
            self.seed,
            self.canonical_entities(),
        )
    }

    pub fn state_hash(&self) -> Hash {
        self.runtime_state().state_hash()
    }
}

fn cell_dims(extent: f64, cell: f64) -> i64 {
    let d = (extent / cell).ceil();
    if !(d >= 1.0) {
        return 1;
    }
    if d > 100_000.0 {
        return 100_000;
    }
    d as i64
}

fn cell_key(
    position: [f64; 3],
    ruleset: &Ruleset,
    cell: f64,
    dims: [i64; 3],
    axes: usize,
) -> (i64, i64, i64) {
    let mut key = [0i64; 3];
    for axis in 0..3 {
        let raw = if axis < axes {
            (position[axis] - ruleset.bounds_min[axis]) / cell
        } else {
            0.0
        };
        let mut coord = if raw <= 0.0 { 0 } else { raw.floor() as i64 };
        if coord >= dims[axis] {
            coord = dims[axis] - 1;
        }
        key[axis] = coord;
    }
    (key[0], key[1], key[2])
}

struct Grid {
    map: HashMap<(i64, i64, i64), Vec<usize>>,
    dims: [i64; 3],
    axes: usize,
    periodic: bool,
    cell: f64,
    min: [f64; 3],
    positions: Vec<[f64; 3]>,
}

impl Grid {
    fn candidates(&self, i: usize) -> Vec<usize> {
        let p = self.positions[i];
        let mut base = [0i64; 3];
        for axis in 0..3 {
            let raw = if axis < self.axes {
                (p[axis] - self.min[axis]) / self.cell
            } else {
                0.0
            };
            let mut coord = if raw <= 0.0 { 0 } else { raw.floor() as i64 };
            if coord >= self.dims[axis] {
                coord = self.dims[axis] - 1;
            }
            base[axis] = coord;
        }
        let mut out = Vec::new();
        let z_span = if self.axes == 3 { 3 } else { 1 };
        for dz in 0..z_span {
            for dy in 0..3 {
                for dx in 0..3 {
                    let mut cx = base[0] + dx - 1;
                    let mut cy = base[1] + dy - 1;
                    let mut cz = base[2] + if self.axes == 3 { dz - 1 } else { 0 };
                    if self.periodic {
                        cx = cx.rem_euclid(self.dims[0]);
                        cy = cy.rem_euclid(self.dims[1]);
                        cz = cz.rem_euclid(self.dims[2]);
                    } else if cx < 0
                        || cy < 0
                        || cz < 0
                        || cx >= self.dims[0]
                        || cy >= self.dims[1]
                        || cz >= self.dims[2]
                    {
                        continue;
                    }
                    if let Some(items) = self.map.get(&(cx, cy, cz)) {
                        out.extend_from_slice(items);
                    }
                }
            }
        }
        out
    }
}

fn merge_sorted(mut left: Vec<EntitySpec>, mut right: Vec<EntitySpec>) -> Vec<EntitySpec> {
    left.reserve(right.len());
    for entity in right.drain(..) {
        let idx = left
            .binary_search_by_key(&entity.id, |e| e.id)
            .unwrap_or_else(|idx| idx);
        left.insert(idx, entity);
    }
    left
}

fn min_image(d: f64, len: f64) -> f64 {
    if !(len > 0.0) {
        return d;
    }
    let half = 0.5 * len;
    let mut d = d;
    let mut guard = 0;
    while d > half && guard < 4 {
        d -= len;
        guard += 1;
    }
    while d < -half && guard < 4 {
        d += len;
        guard += 1;
    }
    d
}

fn wrap(p: f64, lo: f64, hi: f64) -> f64 {
    let span = hi - lo;
    lo + (p - lo - ((p - lo) / span).floor() * span)
}

fn reflect(mut p: f64, mut v: f64, lo: f64, hi: f64, restitution: f64) -> (f64, f64) {
    for _ in 0..8 {
        if p < lo {
            p = lo + (lo - p);
            v = -v * restitution;
        } else if p > hi {
            p = hi - (p - hi);
            v = -v * restitution;
        } else {
            return (p, v);
        }
    }
    if p < lo {
        p = lo;
    }
    if p > hi {
        p = hi;
    }
    (p, v)
}
