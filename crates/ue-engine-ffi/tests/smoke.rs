use ue_core::ruleset::{BoundaryMode, NumericMode, Ruleset};
use ue_core::state::{EntitySpec, RuntimeState};
use ue_engine_ffi::{engine_abi_version, EngineWorld};

fn ruleset() -> Ruleset {
    let mut r = Ruleset::default();
    r.dimensions = 2;
    r.dt = 0.5;
    r.boundary = BoundaryMode::Periodic;
    r.numeric_mode = NumericMode::Strict;
    r.max_entities = 1_000;
    r.bounds_min = [0.0, 0.0, 0.0];
    r.bounds_max = [100.0, 100.0, 1.0];
    r
}

#[test]
fn abi_is_available() {
    assert_eq!(engine_abi_version(), 1);
}

#[test]
fn cpp_and_rust_agree_on_state_hash() {
    let r = ruleset();
    let mut world = EngineWorld::create(&r, 42).expect("create engine world");
    let entity = EntitySpec {
        id: 1,
        position: [10.0, 20.0, 0.0],
        velocity: [1.0, -2.0, 0.0],
        mass: 3.0,
        radius: 0.5,
        charge: 0.0,
        material: 0,
    };
    world.add_entities(&[entity.clone()]).unwrap();
    world.step(1).unwrap();

    let mut expected = entity;
    expected.position = [10.5, 19.0, 0.0];
    let reference = RuntimeState::from_parts(&r, 1, 42, vec![expected]);
    assert_eq!(
        world.state_hash().unwrap(),
        reference.state_hash(),
        "C++ and Rust canonical state hashes must match"
    );

    let exported = world.export_state().unwrap();
    let parsed = RuntimeState::parse(&exported).unwrap();
    assert_eq!(parsed.state_hash(), reference.state_hash());
    assert_eq!(parsed.entities[0].position, [10.5, 19.0, 0.0]);
}

#[test]
fn get_entity_returns_copy_and_reports_missing() {
    let r = ruleset();
    let mut world = EngineWorld::create(&r, 42).expect("create engine world");
    let entity = EntitySpec {
        id: 77,
        position: [3.5, 4.25, 0.0],
        velocity: [0.5, -1.0, 0.0],
        mass: 2.0,
        radius: 0.4,
        charge: -3.0,
        material: 0,
    };
    world.add_entities(&[entity]).unwrap();
    let got = world.get_entity(77).unwrap();
    assert_eq!(got.id, 77);
    assert_eq!(got.position, [3.5, 4.25, 0.0]);
    assert_eq!(got.velocity, [0.5, -1.0, 0.0]);
    assert!(world.get_entity(78).is_err());
}

#[test]
fn state_roundtrip_through_engine() {
    let r = ruleset();
    let mut world = EngineWorld::create(&r, 7).unwrap();
    for id in 1..=10 {
        world
            .add_entities(&[EntitySpec {
                id,
                position: [id as f64 * 3.0, 10.0, 0.0],
                velocity: [0.0, 0.0, 0.0],
                mass: 1.0,
                radius: 0.2,
                charge: 0.0,
                material: 0,
            }])
            .unwrap();
    }
    let before = world.state_hash().unwrap();
    let bytes = world.export_state().unwrap();
    let imported = EngineWorld::import(&r, 7, &bytes).unwrap();
    assert_eq!(imported.state_hash().unwrap(), before);
}
