use tempfile::tempdir;
use ue_core::scenarios::demo_world;
use ue_runtime::commands::CreateWorldRequest;
use ue_runtime::metrics::StoreMetrics;
use ue_runtime::{RuntimeOptions, WorldStore};

#[test]
fn store_metrics_track_authoritative_state() {
    let dir = tempdir().unwrap();
    let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    let (manifest, initial) = demo_world("metrics", 7, 12);
    store
        .create(CreateWorldRequest {
            world_id: Some("metrics".into()),
            manifest,
            initial,
        })
        .unwrap();

    let before = StoreMetrics::collect(&store).unwrap();
    assert_eq!(before.world_count, 1);
    assert_eq!(before.branch_count, 1);
    assert_eq!(before.entity_count_total, 12);
    assert_eq!(before.event_count_total, 1); // genesis
    assert_eq!(before.failed_world_count, 0);

    let outcome = store
        .world_mut("metrics")
        .unwrap()
        .submit(
            "main",
            ue_runtime::commands::SubmitRequest {
                request_id: Some("metrics-step".into()),
                author: "test".into(),
                timestamp_ms: None,
                command: ue_runtime::commands::SubmitCommand::Step { steps: 3 },
            },
        )
        .unwrap();
    assert_eq!(outcome.step_index, 3);

    let after = StoreMetrics::collect(&store).unwrap();
    assert_eq!(after.branch_count, 1);
    assert_eq!(after.worlds[0].branches[0].step_index, 3);
    assert_eq!(after.worlds[0].branches[0].head_seq, 1);
    assert_eq!(after.event_count_total, 2);

    let text = after.prometheus();
    assert!(text.contains("ue_worlds 1"));
    assert!(text.contains("ue_branches 1"));
    assert!(text.contains("ue_entities"));
    assert!(text.contains("branch=\"main\""));
    assert!(text.contains("step_index"));
}
