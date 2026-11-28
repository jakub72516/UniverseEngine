use ue_worker::replication::{promote, sync_world, world_signature};
use ue_core::scenarios::demo_world;
use ue_runtime::commands::CreateWorldRequest;
use ue_runtime::{RuntimeOptions, WorldStore};
use tempfile::tempdir;
use std::path::Path;

#[test]
fn sync_and_promote_replica() {
    let src = tempdir().unwrap();
    let dst = tempdir().unwrap();
    let (manifest, initial) = demo_world("w1", 42, 3);
    let mut store = WorldStore::open(src.path(), RuntimeOptions::default()).unwrap();
    store
        .create(CreateWorldRequest {
            world_id: Some("w1".into()),
            manifest,
            initial,
        })
        .unwrap();
    drop(store);

    let copied = sync_world(src.path(), dst.path(), "w1").unwrap();
    assert!(copied >= 1);
    let a = world_signature(src.path(), "w1");
    let b = world_signature(dst.path(), "w1");
    assert_eq!(a, b, "replica must be byte-identical to leader");

    // Idempotent second sync copies nothing new.
    let copied_again = sync_world(src.path(), dst.path(), "w1").unwrap();
    assert_eq!(copied_again, 0);

    let dst2 = tempdir().unwrap();
    promote(dst.path(), dst2.path(), "w1").unwrap();
    let store2 = WorldStore::open(dst2.path(), RuntimeOptions::default()).unwrap();
    let world = store2.world("w1").unwrap();
    let branch = world.branch("main").unwrap();
    assert_eq!(branch.meta.head_seq, 0);
    assert_eq!(branch.log.events().len() as u64, branch.meta.head_seq + 1);
    assert!(Path::new(&world.dir).exists());
}
