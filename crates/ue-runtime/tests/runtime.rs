use std::fs;
use std::io::Write;

use tempfile::tempdir;
use ue_core::event::EventKind;
use ue_core::hash::Hash;
use ue_core::limits::Limits;
use ue_core::manifest::{
    Extension, ExtensionKind, InitialStateRef, Material, WorldManifest, MANIFEST_SCHEMA_VERSION,
};
use ue_core::ruleset::{BoundaryMode, NumericMode, Ruleset};
use ue_core::state::{EntitySpec, InitialState};
use ue_core::agent::{AgentBudget, AgentProgram};
use ue_runtime::commands::{CreateWorldRequest, SubmitCommand, SubmitRequest};
use ue_runtime::{RuntimeOptions, WorldStore};
use ue_store::snapshot::SnapshotStore;

fn test_manifest(seed: u64) -> (WorldManifest, InitialState) {
    let mut ruleset = Ruleset::default();
    ruleset.dimensions = 2;
    ruleset.numeric_mode = NumericMode::Strict;
    ruleset.dt = 0.1;
    ruleset.field_acceleration = [0.0, -0.25, 0.0];
    ruleset.gravity_constant = 12.0;
    ruleset.coulomb_constant = 1.5;
    ruleset.softening = 0.2;
    ruleset.interaction_radius = 10.0;
    ruleset.drag = 0.01;
    ruleset.max_speed = 25.0;
    ruleset.boundary = BoundaryMode::Periodic;
    ruleset.bounds_min = [0.0, 0.0, 0.0];
    ruleset.bounds_max = [100.0, 100.0, 1.0];
    ruleset.threads = 2;
    ruleset.max_entities = 10_000;

    let mut entities = Vec::new();
    for i in 0..40u64 {
        let angle = i as f64 * 0.37;
        entities.push(EntitySpec {
            id: i + 1,
            position: [20.0 + (i as f64 * 1.7) % 60.0, 25.0 + (i as f64 * 2.3) % 50.0, 0.0],
            velocity: [angle.cos() * 2.0, angle.sin() * 2.0, 0.0],
            mass: 1.0 + (i % 5) as f64 * 0.3,
            radius: 0.5,
            charge: if i % 3 == 0 { 1.0 } else { -0.5 },
            material: 0,
        });
    }
    let initial = InitialState::new(entities);
    let limits = Limits {
        max_entities: 10_000,
        max_event_entities: 10_000,
        max_steps_per_event: 10_000,
        max_events_per_second: 1_000,
        max_history_events: 100_000,
        max_annotation_bytes: 4096,
        max_agents: 8,
        agent_instruction_budget: 10_000,
        agent_memory_bytes: 4096,
        agent_output_bytes: 4096,
        snapshot_every_steps: 3,
        keep_snapshots: 5,
        max_query_results: 1000,
        verification_max_entities: 10_000,
    };
    let manifest = WorldManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        name: "runtime-test".to_string(),
        description: "test world".to_string(),
        author: "tests".to_string(),
        seed,
        created_at_ms: 1_700_000_000_000,
        ruleset,
        materials: vec![Material {
            id: 0,
            name: "dust".to_string(),
            description: String::new(),
            color: "#aabbcc".to_string(),
            density: 1.0,
            default_radius: 0.5,
            default_charge: 0.0,
            restitution: 1.0,
        }],
        initial_state: InitialStateRef {
            file: "initial_state.json".to_string(),
            hash: initial.hash(),
            entity_count: initial.entities.len() as u64,
        },
        limits,
        extensions: vec![Extension {
            kind: ExtensionKind::Query,
            version: 1,
            capabilities: vec!["read-current-state".to_string()],
        }],
        tags: vec!["test".to_string()],
        metadata: Default::default(),
    };
    manifest.validate().unwrap();
    (manifest, initial)
}

fn create(store: &mut WorldStore) {
    let (manifest, initial) = test_manifest(42);
    store
        .create(CreateWorldRequest {
            world_id: Some("w1".to_string()),
            manifest,
            initial,
        })
        .unwrap();
}

fn step(store: &mut WorldStore, steps: u64, request_id: &str) -> ue_runtime::SubmitOutcome {
    store
        .world_mut("w1")
        .unwrap()
        .submit(
            "main",
            SubmitRequest {
                request_id: Some(request_id.to_string()),
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::Step { steps },
            },
        )
        .unwrap()
}

#[test]
fn initial_state_json_roundtrip_preserves_hash() {
    let (manifest, initial) = test_manifest(42);
    let bytes = serde_json::to_vec_pretty(&initial).unwrap();
    let parsed: InitialState = serde_json::from_slice(&bytes).unwrap();
    println!(
        "before={} roundtrip={} manifest={} equal_entities={}",
        initial.hash(),
        parsed.hash(),
        manifest.initial_state.hash,
        initial.entities == parsed.entities
    );
    for (a, b) in initial.entities.iter().zip(parsed.entities.iter()) {
        if a != b {
            println!("diff at id {}:\n{a:?}\n{b:?}", a.id);
            break;
        }
    }
    assert_eq!(initial.hash(), parsed.hash());
}

#[test]
fn create_step_reopen_and_verify() {
    let dir = tempdir().unwrap();
    {
        let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
        create(&mut store);
        for i in 0..5 {
            step(&mut store, 3, &format!("step-{i}"));
        }
        let world = store.world("w1").unwrap();
        let branch = world.branch("main").unwrap();
        assert_eq!(branch.meta.head_seq, 5);
        assert_eq!(branch.meta.step_index, 15);
        let hash = branch.meta.state_hash;
        let report = world.verify("main", Some(hash)).unwrap();
        assert_eq!(report.events_verified, 6);
        assert_eq!(report.steps_executed, 15);
        assert_eq!(report.final_state_hash, hash);
        assert!(report.hash_checkpoints_checked >= 5);
    }
    let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    let world = store.world("w1").unwrap();
    let branch = world.branch("main").unwrap();
    assert_eq!(branch.meta.head_seq, 5);
    assert_eq!(branch.meta.step_index, 15);
    let report = store
        .world("w1")
        .unwrap()
        .verify("main", Some(branch.meta.state_hash))
        .unwrap();
    assert_eq!(report.final_state_hash, branch.meta.state_hash);
}

#[test]
fn duplicate_request_is_idempotent_and_conflicts_are_detected() {
    let dir = tempdir().unwrap();
    let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    create(&mut store);
    let first = step(&mut store, 1, "same-request");
    let second = step(&mut store, 1, "same-request");
    assert!(!first.duplicate);
    assert!(second.duplicate);
    assert_eq!(first.seq, second.seq);
    let branch = store.world("w1").unwrap().branch("main").unwrap();
    assert_eq!(branch.meta.head_seq, 1);

    let err = store
        .world_mut("w1")
        .unwrap()
        .submit(
            "main",
            SubmitRequest {
                request_id: Some("same-request".to_string()),
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::Step { steps: 2 },
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("different command"), "{err}");
}

#[test]
fn torn_log_tail_is_recovered_without_losing_committed_events() {
    let dir = tempdir().unwrap();
    let log_path = {
        let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
        create(&mut store);
        step(&mut store, 2, "a");
        step(&mut store, 2, "b");
        let path = store
            .world("w1")
            .unwrap()
            .branch("main")
            .unwrap()
            .log
            .path()
            .to_path_buf();
        path
    };
    let valid_len = fs::metadata(&log_path).unwrap().len();
    let mut file = fs::OpenOptions::new().append(true).open(&log_path).unwrap();
    file.write_all(&[0xAA; 17]).unwrap();
    file.sync_all().unwrap();
    drop(file);

    let store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    let branch = store.world("w1").unwrap().branch("main").unwrap();
    assert_eq!(branch.meta.head_seq, 2);
    assert!(branch.recovery_warnings.iter().any(|w| w.contains("truncated")));
    assert_eq!(fs::metadata(&log_path).unwrap().len(), valid_len);
}

#[test]
fn corrupt_latest_snapshot_falls_back_to_older_snapshot() {
    let dir = tempdir().unwrap();
    let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    create(&mut store);
    step(&mut store, 3, "s1");
    step(&mut store, 3, "s2");
    step(&mut store, 3, "s3");
    let world = store.world("w1").unwrap();
    let hash = world.branch("main").unwrap().meta.state_hash;
    let seq = world.branch("main").unwrap().meta.head_seq;
    let snapshots = world.snapshots("main").unwrap();
    assert!(snapshots.len() >= 2, "automatic snapshots should exist");
    drop(store);

    let snap_dir = dir
        .path()
        .join("worlds/w1/branches/main/snapshots");
    let snapshot_store = SnapshotStore::new(&snap_dir).unwrap();
    let path = snapshot_store.path_for_seq(seq);
    let mut bytes = fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x55;
    fs::write(&path, bytes).unwrap();

    let store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    let branch = store.world("w1").unwrap().branch("main").unwrap();
    assert_eq!(branch.meta.state_hash, hash);
    assert!(
        branch
            .recovery_warnings
            .iter()
            .any(|w| w.contains("snapshot") && w.contains("invalid")),
        "{:?}",
        branch.recovery_warnings
    );
}

#[test]
fn fork_time_travel_and_fast_forward_merge() {
    let dir = tempdir().unwrap();
    let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    create(&mut store);
    step(&mut store, 4, "a");
    step(&mut store, 4, "b");
    let fork_seq = store.world("w1").unwrap().branch("main").unwrap().meta.head_seq;
    let fork_hash = store
        .world("w1")
        .unwrap()
        .state_at("main", fork_seq)
        .unwrap()
        .state_hash;

    let child = store
        .create_branch("w1", "main", fork_seq, "child", "child")
        .unwrap();
    assert_eq!(child.head_seq, fork_seq);
    assert_eq!(child.state_hash, fork_hash);
    assert_eq!(child.parent_branch.as_deref(), Some("main"));

    store
        .world_mut("w1")
        .unwrap()
        .submit(
            "child",
            SubmitRequest {
                request_id: Some("child-step".to_string()),
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::Step { steps: 2 },
            },
        )
        .unwrap();
    let child_head = store.world("w1").unwrap().branch("child").unwrap().meta.clone();
    let parent_head = store.world("w1").unwrap().branch("main").unwrap().meta.clone();
    assert_eq!(parent_head.head_seq, fork_seq);
    assert_eq!(child_head.head_seq, fork_seq + 1);
    assert_ne!(child_head.state_hash, parent_head.state_hash);

    // Historical reads on the child must reproduce its fork point.
    let historical = store.world("w1").unwrap().state_at("child", fork_seq).unwrap();
    assert_eq!(historical.state_hash, fork_hash);

    // Divergent merge is rejected.
    let err = store
        .merge("w1", "child", "main", "reverse merge")
        .unwrap_err();
    assert!(err.to_string().contains("fast-forward"), "{err}");

    // Parent is the ancestor of child, so child fast-forwards into parent.
    let merged = store.merge("w1", "main", "child", "promote child").unwrap();
    assert_eq!(merged.head_seq, child_head.head_seq + 1);
    assert_eq!(merged.state_hash, child_head.state_hash);
    assert!(merged.merged_from.contains(&"child".to_string()));
    let last = store.world("w1").unwrap().branch_events("main").unwrap().last().unwrap().clone();
    assert!(matches!(last.kind, EventKind::Merge { .. }));
}

#[test]
fn independent_verifier_rejects_bad_checkpoint_hash() {
    let dir = tempdir().unwrap();
    let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    create(&mut store);
    step(&mut store, 2, "a");
    let world = store.world("w1").unwrap();
    let mut events: Vec<_> = world.branch_events("main").unwrap().to_vec();
    let last = events.last_mut().unwrap();
    if let EventKind::Step {
        expected_state_hash,
        ..
    } = &mut last.kind
    {
        *expected_state_hash = Some(Hash([0xAB; 32]));
    }
    let err = ue_verifier::verify_history(
        &world.manifest,
        &world.initial,
        &events,
        None,
    )
    .unwrap_err();
    assert!(err.to_string().contains("state hash mismatch"), "{err}");
}

#[test]
fn set_owners_and_ghosts_drive_ownership_flags() {
    let dir = tempdir().unwrap();
    let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    create(&mut store);
    let world = store.world_mut("w1").unwrap();
    let outcome = world
        .submit(
            "main",
            SubmitRequest {
                request_id: Some("owners".to_string()),
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::SetOwners {
                    assignments: vec![(1, 7), (2, 7)],
                },
            },
        )
        .unwrap();
    assert_eq!(outcome.entity_count, 40);
    let stats = store.world("w1").unwrap().branch("main").unwrap().engine.stats().unwrap();
    assert_eq!(stats.owned_count, 40);
    assert_eq!(stats.ghost_count, 0);
    // Mark 1..=4 as ghosts, then re-own 1 and 2.
    let ghosts = store
        .world_mut("w1")
        .unwrap()
        .submit(
            "main",
            SubmitRequest {
                request_id: Some("ghosts".to_string()),
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::SetGhosts { ids: vec![1, 2, 3, 4] },
            },
        )
        .unwrap();
    assert_eq!(ghosts.entity_count, 40);
    let stats = store.world("w1").unwrap().branch("main").unwrap().engine.stats().unwrap();
    println!("after ghosts: owned={} ghost={}", stats.owned_count, stats.ghost_count);
    assert_eq!(stats.owned_count, 36);
    assert_eq!(stats.ghost_count, 4);
    let reown = store
        .world_mut("w1")
        .unwrap()
        .submit(
            "main",
            SubmitRequest {
                request_id: Some("reown".to_string()),
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::SetOwners {
                    assignments: vec![(1, 7), (2, 7)],
                },
            },
        )
        .unwrap();
    assert_eq!(reown.entity_count, 40);
    let stats = store.world("w1").unwrap().branch("main").unwrap().engine.stats().unwrap();
    assert_eq!(stats.owned_count, 38);
    assert_eq!(stats.ghost_count, 2);
    // SetGhosts rejects unknown entities.
    let err = store
        .world_mut("w1")
        .unwrap()
        .submit(
            "main",
            SubmitRequest {
                request_id: None,
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::SetGhosts { ids: vec![999_999] },
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("does not exist"));
    // Verifier accepts the history (ownership is canonical-state invariant).
    let branch = store.world("w1").unwrap().branch("main").unwrap();
    let report = store
        .world("w1")
        .unwrap()
        .verify("main", Some(branch.meta.state_hash))
        .unwrap_or_else(|e| panic!("verify failed: {e}"));
    assert_eq!(report.events_verified, 4);
}

#[test]
fn register_agent_run_agent_and_verify_roundtrip() {
    let dir = tempdir().unwrap();
    let mut store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    let (mut manifest, initial) = test_manifest(7);
    manifest.extensions.push(Extension {
        kind: ExtensionKind::AgentVm,
        version: 1,
        capabilities: vec![
            "read-state-summary".to_string(),
            "propose-actions".to_string(),
            "emit-message".to_string(),
        ],
    });
    store
        .create(CreateWorldRequest {
            world_id: Some("w1".to_string()),
            manifest,
            initial,
        })
        .unwrap();

    let program = AgentProgram {
        schema_version: 1,
        name: "pusher".to_string(),
        source: "set r2 1\nimpulse r2 r6 r7 r11\nhalt".to_string(),
        budget: AgentBudget {
            max_instructions: 100,
            max_memory_bytes: 1024,
            max_output_bytes: 1024,
        },
    };
    let world = store.world_mut("w1").unwrap();
    world
        .submit(
            "main",
            SubmitRequest {
                request_id: Some("reg".to_string()),
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::RegisterAgent {
                    agent_id: "a1".to_string(),
                    entity_id: 1,
                    program: program.clone(),
                },
            },
        )
        .unwrap();
    // Duplicate registration is a conflict.
    let dup = world
        .submit(
            "main",
            SubmitRequest {
                request_id: Some("reg2".to_string()),
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::RegisterAgent {
                    agent_id: "a1".to_string(),
                    entity_id: 2,
                    program: program.clone(),
                },
            },
        )
        .unwrap_err();
    assert!(dup.to_string().contains("already registered"), "{dup}");

    let run = world
        .submit(
            "main",
            SubmitRequest {
                request_id: Some("run1".to_string()),
                author: "test".to_string(),
                timestamp_ms: None,
                command: SubmitCommand::RunAgent {
                    agent_id: "a1".to_string(),
                },
            },
        )
        .unwrap();
    assert!(run.state_hash != Hash::ZERO);

    let world = store.world("w1").unwrap();
    let events = world.branch_events("main").unwrap();
    let last = events.last().unwrap();
    assert!(matches!(last.kind, EventKind::AgentActions { .. }));
    let report = world.verify("main", Some(run.state_hash)).unwrap();
    assert_eq!(report.agent_runs_replayed, 1);
    assert_eq!(report.agent_actions_applied, 1);

    // Reopen: the registration survives in history.
    drop(store);
    let store = WorldStore::open(dir.path(), RuntimeOptions::default()).unwrap();
    let world = store.world("w1").unwrap();
    let branch = world.branch("main").unwrap();
    assert!(branch.agents.contains_key("a1"));
    assert_eq!(branch.agents["a1"].0, 1);
}
