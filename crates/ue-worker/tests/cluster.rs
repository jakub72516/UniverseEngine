use ue_core::scenarios::demo_world;
use ue_runtime::commands::CreateWorldRequest;
use ue_runtime::paths::world_dir;
use ue_runtime::{RuntimeOptions, WorldStore};
use ue_worker::cluster::{cluster_step, LeaderLease, Role, LEASE_SCHEMA_VERSION};
use ue_worker::replication::sync_world;

fn create_world(root: &std::path::Path, world: &str) {
    let (manifest, initial) = demo_world(world, 42, 3);
    WorldStore::open(root, RuntimeOptions::default())
        .unwrap()
        .create(CreateWorldRequest {
            world_id: Some(world.into()),
            manifest,
            initial,
        })
        .unwrap();
}

#[test]
fn leader_renews_monotonic_lease() {
    let leader_root = tempfile::tempdir().unwrap();
    create_world(leader_root.path(), "w1");
    let (head, promoted) =
        cluster_step("w1", leader_root.path(), leader_root.path(), leader_root.path(), Role::Leader)
            .unwrap();
    assert_eq!(head, 0);
    assert!(!promoted);
    let first = LeaderLease::read(leader_root.path()).unwrap().unwrap();
    assert_eq!(first.epoch, 1);
    assert_eq!(first.node_id, "leader");
    assert!(first.is_live(ue_core::now_ms()));

    cluster_step("w1", leader_root.path(), leader_root.path(), leader_root.path(), Role::Leader)
        .unwrap();
    let second = LeaderLease::read(leader_root.path()).unwrap().unwrap();
    assert_eq!(second.epoch, 2);
}

#[test]
fn follower_waits_for_live_lease_then_promotes_after_expiry() {
    let leader_root = tempfile::tempdir().unwrap();
    let replica_root = tempfile::tempdir().unwrap();
    let follower_root = tempfile::tempdir().unwrap();
    create_world(leader_root.path(), "w1");
    sync_world(leader_root.path(), replica_root.path(), "w1").unwrap();
    let lease = LeaderLease {
        schema_version: LEASE_SCHEMA_VERSION,
        world_id: "w1".to_string(),
        node_id: "leader".to_string(),
        epoch: 3,
        expires_at_ms: ue_core::now_ms() + 60_000,
    };
    lease.write(leader_root.path()).unwrap();
    std::fs::remove_dir_all(world_dir(leader_root.path(), "w1")).unwrap();

    let (head, promoted) = cluster_step(
        "w1",
        leader_root.path(),
        follower_root.path(),
        replica_root.path(),
        Role::Follower,
    )
    .unwrap();
    assert!(!promoted, "a live lease must suppress promotion");
    assert_eq!(head, 0);
    assert!(WorldStore::open(follower_root.path(), RuntimeOptions::default())
        .unwrap()
        .list()
        .is_empty());

    // Expire the lease: the follower may now promote and fence with epoch+1.
    let expired = LeaderLease {
        expires_at_ms: 0,
        ..lease
    };
    expired.write(leader_root.path()).unwrap();
    let (head, promoted) = cluster_step(
        "w1",
        leader_root.path(),
        follower_root.path(),
        replica_root.path(),
        Role::Follower,
    )
    .unwrap();
    assert!(promoted);
    assert_eq!(head, 0);
    let promoted_lease = LeaderLease::read(follower_root.path()).unwrap().unwrap();
    assert_eq!(promoted_lease.epoch, 4);
}

#[test]
fn follower_promotes_when_leader_missing() {
    let leader_root = tempfile::tempdir().unwrap();
    let replica_root = tempfile::tempdir().unwrap();
    let follower_root = tempfile::tempdir().unwrap();
    let (manifest, initial) = demo_world("w1", 42, 3);
    WorldStore::open(leader_root.path(), RuntimeOptions::default())
        .unwrap()
        .create(CreateWorldRequest {
            world_id: Some("w1".into()),
            manifest,
            initial,
        })
        .unwrap();
    sync_world(leader_root.path(), replica_root.path(), "w1").unwrap();

    // Leader disappears: its world dir is removed.
    std::fs::remove_dir_all(world_dir(leader_root.path(), "w1")).unwrap();

    let (head, promoted) =
        cluster_step("w1", leader_root.path(), follower_root.path(), replica_root.path(), Role::Follower)
            .unwrap();
    assert!(promoted, "follower must promote when leader is missing");
    assert_eq!(head, 0);
    let store = WorldStore::open(follower_root.path(), RuntimeOptions::default()).unwrap();
    assert!(store.list().contains(&"w1".to_string()));
}

#[test]
fn follower_syncs_when_leader_present() {
    let leader_root = tempfile::tempdir().unwrap();
    let replica_root = tempfile::tempdir().unwrap();
    let follower_root = tempfile::tempdir().unwrap();
    let (manifest, initial) = demo_world("w2", 42, 3);
    WorldStore::open(leader_root.path(), RuntimeOptions::default())
        .unwrap()
        .create(CreateWorldRequest {
            world_id: Some("w2".into()),
            manifest,
            initial,
        })
        .unwrap();
    sync_world(leader_root.path(), replica_root.path(), "w2").unwrap();
    let (head, promoted) =
        cluster_step("w2", leader_root.path(), follower_root.path(), replica_root.path(), Role::Follower)
            .unwrap();
    assert!(!promoted);
    assert_eq!(head, 0);
}
