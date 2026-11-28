use std::collections::BTreeMap;

use tempfile::tempdir;
use ue_core::scenarios::demo_world;
use ue_runtime::commands::CreateWorldRequest;
use ue_runtime::{RuntimeOptions, WorldStore};
use ue_worker::identity::{parse_nodes, ClusterIdentity};
use ue_worker::sharding::{distribute, ShardPlan};

fn identity(node: &str, shards: u32) -> ClusterIdentity {
    ClusterIdentity::new(
        "cluster-a".to_string(),
        node.to_string(),
        shards,
        parse_nodes("n0,n1,n2").unwrap(),
    )
    .unwrap()
}

#[test]
fn shard_assignment_is_stable_and_exhaustive() {
    let worlds: Vec<String> = (0..200).map(|i| format!("world-{i}")).collect();
    let a = identity("n0", 8);
    let b = identity("n0", 8);
    for world in &worlds {
        assert_eq!(a.shard_of(world), b.shard_of(world));
        assert_eq!(a.owner_of(world), b.owner_of(world));
    }

    // Every node is used when there are enough worlds.
    let plan = ShardPlan::build(a.clone(), &worlds);
    plan.check(&worlds).unwrap();
    assert_eq!(plan.total_worlds(), worlds.len());
    assert_eq!(plan.by_node.len(), 3);
    for assigned in plan.by_node.values() {
        assert!(!assigned.is_empty());
    }

    // A world belongs to exactly one owner.
    let mut owners = BTreeMap::new();
    for world in &worlds {
        let owner = a.owner_of(world).to_string();
        assert!(owners.insert(world.clone(), owner).is_none());
    }
    let local: Vec<&String> = owners
        .iter()
        .filter(|(_, owner)| owner.as_str() == "n0")
        .map(|(world, _)| world)
        .collect();
    assert_eq!(plan.local_worlds().len(), local.len());
}

#[test]
fn identity_round_trips_and_rejects_reconfiguration() {
    let dir = tempdir().unwrap();
    let created = ClusterIdentity::load_or_create(
        dir.path(),
        "cluster-a".to_string(),
        "n0".to_string(),
        8,
        parse_nodes("n2, n0, n1").unwrap(),
    )
    .unwrap();
    assert_eq!(created.nodes, vec!["n0", "n1", "n2"]);
    let loaded = ClusterIdentity::load(dir.path()).unwrap().unwrap();
    assert_eq!(created, loaded);

    // Same values are idempotent.
    let again = ClusterIdentity::load_or_create(
        dir.path(),
        "cluster-a".to_string(),
        "n0".to_string(),
        8,
        parse_nodes("n0,n1,n2").unwrap(),
    )
    .unwrap();
    assert_eq!(again, created);

    // Changing immutable placement parameters is a conflict, not a silent
    // reshard.
    let conflict = ClusterIdentity::load_or_create(
        dir.path(),
        "cluster-a".to_string(),
        "n0".to_string(),
        16,
        parse_nodes("n0,n1,n2").unwrap(),
    );
    assert!(conflict.is_err(), "reshard must be an explicit operation");
}

#[test]
fn identity_validation_rejects_bad_membership() {
    let bad_node = ClusterIdentity::new(
        "cluster-a".to_string(),
        "n9".to_string(),
        4,
        parse_nodes("n0,n1").unwrap(),
    );
    assert!(bad_node.is_err());
    let bad_shards = ClusterIdentity::new(
        "cluster-a".to_string(),
        "n0".to_string(),
        0,
        parse_nodes("n0").unwrap(),
    );
    assert!(bad_shards.is_err());
    let missing_file = tempdir().unwrap();
    assert!(ClusterIdentity::load(missing_file.path()).unwrap().is_none());
}

#[test]
fn distribute_moves_worlds_to_their_shard_owners() {
    let n0 = tempdir().unwrap();
    let n1 = tempdir().unwrap();
    let n2 = tempdir().unwrap();
    let source = n0.path();
    let identity = ClusterIdentity::new(
        "cluster-a".to_string(),
        "n0".to_string(),
        16,
        parse_nodes("n0,n1,n2").unwrap(),
    )
    .unwrap();
    identity.save(source).unwrap();

    let worlds: Vec<String> = (0..30).map(|i| format!("world-{i}")).collect();
    let mut store = WorldStore::open(source, RuntimeOptions::default()).unwrap();
    for (index, world) in worlds.iter().enumerate() {
        let (manifest, initial) = demo_world(world, 100 + index as u64, 4);
        store
            .create(CreateWorldRequest {
                world_id: Some(world.clone()),
                manifest,
                initial,
            })
            .unwrap();
    }
    drop(store);

    let mut targets = BTreeMap::new();
    targets.insert("n0".to_string(), source.to_path_buf());
    targets.insert("n1".to_string(), n1.path().to_path_buf());
    targets.insert("n2".to_string(), n2.path().to_path_buf());
    let report = distribute(source, &identity, &targets).unwrap();
    assert!(report.moved > 0);

    let plan = ShardPlan::build(identity.clone(), &worlds);
    for (node, path) in &targets {
        let store = WorldStore::open(path, RuntimeOptions::default()).unwrap();
        assert_eq!(
            store.list(),
            plan.by_node[node],
            "node {node} must hold exactly its assigned worlds"
        );
        let local = ClusterIdentity::load(path).unwrap().unwrap();
        assert_eq!(local.node_id, *node);
        for world in store.list() {
            assert!(local.owns_world(&world));
            let world = store.world(&world).unwrap();
            let branch = world.branch("main").unwrap();
            world
                .verify("main", Some(branch.meta.state_hash))
                .unwrap();
        }
    }

    // The source root itself kept only its own share.
    let source_store = WorldStore::open(source, RuntimeOptions::default()).unwrap();
    assert_eq!(source_store.list(), plan.by_node["n0"]);
    assert_eq!(
        source_store.list().len()
            + WorldStore::open(n1.path(), RuntimeOptions::default())
                .unwrap()
                .list()
                .len()
            + WorldStore::open(n2.path(), RuntimeOptions::default())
                .unwrap()
                .list()
                .len(),
        worlds.len()
    );
}

#[test]
fn distribute_rejects_incomplete_targets() {
    let source = tempdir().unwrap();
    let identity = ClusterIdentity::new(
        "cluster-a".to_string(),
        "n0".to_string(),
        4,
        parse_nodes("n0,n1").unwrap(),
    )
    .unwrap();
    identity.save(source.path()).unwrap();
    let mut targets = BTreeMap::new();
    targets.insert("n0".to_string(), source.path().to_path_buf());
    assert!(distribute(source.path(), &identity, &targets).is_err());
}

#[test]
fn distribute_rejects_nonempty_target_store() {
    let source = tempdir().unwrap();
    let n1 = tempdir().unwrap();
    let identity = ClusterIdentity::new(
        "cluster-a".to_string(),
        "n0".to_string(),
        4,
        parse_nodes("n0,n1").unwrap(),
    )
    .unwrap();
    identity.save(source.path()).unwrap();
    let (manifest, initial) = demo_world("stray", 1, 2);
    WorldStore::open(n1.path(), RuntimeOptions::default())
        .unwrap()
        .create(CreateWorldRequest {
            world_id: Some("stray".into()),
            manifest,
            initial,
        })
        .unwrap();
    let mut targets = BTreeMap::new();
    targets.insert("n0".to_string(), source.path().to_path_buf());
    targets.insert("n1".to_string(), n1.path().to_path_buf());
    let error = distribute(source.path(), &identity, &targets).unwrap_err();
    assert!(error.to_string().contains("not empty"));
}
