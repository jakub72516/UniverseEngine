//! Differential checks: the independently written Rust reference and the C++
//! engine must produce bit-identical canonical strict-mode states.

use ue_core::ruleset::{BoundaryMode, CollisionMode, NumericMode, Ruleset};
use ue_core::state::{EntitySpec, RuntimeState};
use ue_engine_ffi::EngineWorld;
use ue_verifier::ReferenceState;

fn rng(state: &mut u64) -> u64 {
    // xorshift64*, deterministic and dependency-free.
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

fn unit(state: &mut u64) -> f64 {
    (rng(state) >> 11) as f64 / (1u64 << 53) as f64
}

fn entities(count: usize, seed: u64, dims: u8, radius: bool) -> Vec<EntitySpec> {
    let mut s = seed | 1;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let id = i as u64 * 2 + 1;
        let z = if dims == 3 { unit(&mut s) * 80.0 } else { 0.0 };
        out.push(EntitySpec {
            id,
            position: [unit(&mut s) * 90.0 + 5.0, unit(&mut s) * 90.0 + 5.0, z],
            velocity: [
                (unit(&mut s) - 0.5) * 20.0,
                (unit(&mut s) - 0.5) * 20.0,
                if dims == 3 {
                    (unit(&mut s) - 0.5) * 20.0
                } else {
                    0.0
                },
            ],
            mass: 0.5 + unit(&mut s) * 4.0,
            radius: if radius { 0.5 + unit(&mut s) * 1.5 } else { 0.0 },
            charge: (unit(&mut s) - 0.5) * 2.0,
            material: (i % 3) as u32,
        });
    }
    out
}

fn particles_ruleset(dims: u8) -> Ruleset {
    let mut r = Ruleset::default();
    r.dimensions = dims;
    r.numeric_mode = NumericMode::Strict;
    r.dt = 1.0 / 30.0;
    r.field_acceleration = [0.25, -0.5, 0.125];
    r.gravity_constant = 35.0;
    r.coulomb_constant = 8.0;
    r.softening = 0.35;
    r.interaction_radius = 14.0;
    r.drag = 0.02;
    r.max_speed = 40.0;
    r.boundary = BoundaryMode::Periodic;
    r.bounds_min = [0.0, 0.0, 0.0];
    r.bounds_max = [100.0, 100.0, 100.0];
    r.threads = 4;
    r.max_entities = 10_000;
    r
}

fn engine(ruleset: &Ruleset, seed: u64, entities: &[EntitySpec]) -> EngineWorld {
    let mut world = EngineWorld::create(ruleset, seed).expect("create world");
    world.add_entities(entities).expect("add entities");
    world
}

fn compare(engine: &EngineWorld, reference: &ReferenceState, step: u64) {
    let eh = engine.state_hash().expect("engine hash");
    let rh = reference.state_hash();
    assert_eq!(eh, rh, "canonical state hash diverged at step {step}");
    let parsed = RuntimeState::parse(&engine.export_state().expect("export")).expect("parse");
    assert_eq!(
        parsed.entities,
        reference.runtime_state().entities,
        "entity state diverged at step {step}"
    );
}

#[test]
fn periodic_gravitational_2d_matches_reference() {
    let ruleset = particles_ruleset(2);
    ruleset.validate().unwrap();
    let initial = entities(180, 0x1234_5678, 2, false);
    let mut world = engine(&ruleset, 77, &initial);
    let mut reference = ReferenceState::from_entities(ruleset.clone(), 77, initial.clone()).unwrap();
    assert_eq!(reference.state_hash(), world.state_hash().unwrap());
    for step in 0..120 {
        world.step(1).unwrap();
        reference.step(1).unwrap();
        compare(&world, &reference, step);
    }
}

#[test]
fn three_dimensional_elastic_collisions_match_reference() {
    let mut ruleset = particles_ruleset(3);
    ruleset.dt = 0.05;
    ruleset.interaction_radius = 10.0;
    ruleset.gravity_constant = 8.0;
    ruleset.coulomb_constant = 0.0;
    ruleset.collisions = CollisionMode::Elastic;
    ruleset.restitution = 0.85;
    ruleset.boundary = BoundaryMode::Reflect;
    ruleset.wall_restitution = 0.9;
    ruleset.validate().unwrap();
    let initial = entities(140, 0xDEAD_BEEF, 3, true);
    let mut world = engine(&ruleset, 3, &initial);
    let mut reference = ReferenceState::from_entities(ruleset.clone(), 3, initial).unwrap();
    assert_eq!(reference.state_hash(), world.state_hash().unwrap());
    for step in 0..80 {
        world.step(1).unwrap();
        reference.step(1).unwrap();
        compare(&world, &reference, step);
    }
}

#[test]
fn open_boundary_removals_match_reference() {
    let mut ruleset = particles_ruleset(2);
    ruleset.boundary = BoundaryMode::Open;
    ruleset.gravity_constant = 0.0;
    ruleset.coulomb_constant = 0.0;
    ruleset.drag = 0.0;
    ruleset.max_speed = 0.0;
    ruleset.dt = 0.5;
    ruleset.bounds_max = [50.0, 50.0, 0.0];
    let mut initial = entities(100, 0x0BAD_F00D, 2, false);
    for e in &mut initial {
        e.position = [e.position[0] / 2.0, e.position[1] / 2.0, 0.0];
        e.velocity = [e.velocity[0] * 3.0, e.velocity[1] * 3.0, 0.0];
    }
    let mut world = engine(&ruleset, 11, &initial);
    let mut reference = ReferenceState::from_entities(ruleset, 11, initial).unwrap();
    let mut removed_observed = false;
    for step in 0..60 {
        world.step(1).unwrap();
        reference.step(1).unwrap();
        compare(&world, &reference, step);
        if reference.entity_count() < 100 {
            removed_observed = true;
        }
    }
    assert!(removed_observed, "test should exercise open-boundary removal");
}

#[test]
fn thread_count_and_insertion_order_do_not_change_strict_state() {
    let ruleset = particles_ruleset(3);
    let initial = entities(220, 0xFEED_BEEF, 3, true);
    let mut one_thread = ruleset.clone();
    one_thread.threads = 1;
    let mut many_threads = ruleset.clone();
    many_threads.threads = 8;
    many_threads.collisions = CollisionMode::None;

    let mut a = engine(&one_thread, 5, &initial);
    let mut b = engine(&many_threads, 5, &initial);

    let mut reversed = initial.clone();
    reversed.reverse();
    let mut c = engine(&many_threads, 5, &reversed);

    for step in 0..50 {
        a.step(1).unwrap();
        b.step(1).unwrap();
        c.step(1).unwrap();
        let hash = a.state_hash().unwrap();
        assert_eq!(hash, b.state_hash().unwrap(), "thread count changed state at {step}");
        assert_eq!(hash, c.state_hash().unwrap(), "insertion order changed state at {step}");
    }
}

#[test]
fn reference_rejects_fast_mode() {
    let mut ruleset = particles_ruleset(2);
    ruleset.numeric_mode = NumericMode::Fast;
    let mut reference = ReferenceState::from_entities(ruleset, 1, Vec::new()).unwrap();
    assert!(reference.step(1).is_err());
}
