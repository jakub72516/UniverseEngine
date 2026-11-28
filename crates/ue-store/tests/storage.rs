use std::fs;
use std::io::Write;

use tempfile::tempdir;
use ue_core::event::{Event, EventKind};
use ue_core::hash::{hash_parts, Hash};
use ue_core::now_ms;
use ue_store::log::{inspect_file, EventLog, LogPolicy};
use ue_store::snapshot::{snapshot_state_hash, SnapshotMeta, SnapshotStore};

fn stream() -> Hash {
    hash_parts(b"UE-TEST-STREAM", &[b"world", b"branch"])
}

fn genesis() -> Event {
    Event::genesis(Hash([7u8; 32]), Hash([8u8; 32]), 10, now_ms())
}

fn step(seq: u64, steps: u64) -> Event {
    Event {
        seq,
        request_id: Some(format!("req-{seq}")),
        timestamp_ms: now_ms(),
        author: "tester".to_string(),
        kind: EventKind::Step { steps, expected_state_hash: None },
    }
}

fn fresh_log(dir: &std::path::Path) -> EventLog {
    EventLog::create_or_open(dir.join("events.uelog"), stream(), LogPolicy::Strict)
        .expect("create log")
}

#[test]
fn append_reopen_and_inspect() {
    let dir = tempdir().unwrap();
    let mut log = fresh_log(dir.path());
    assert_eq!(log.next_seq(), 0);
    log.append(&genesis()).unwrap();
    log.append(&step(1, 10)).unwrap();
    log.append(&step(2, 5)).unwrap();
    assert_eq!(log.len(), 3);
    let last_hash = log.last_hash();
    log.sync().unwrap();
    log.fsck().unwrap();
    drop(log);

    let reopened = EventLog::create_or_open(
        dir.path().join("events.uelog"),
        stream(),
        LogPolicy::Strict,
    )
    .unwrap();
    assert_eq!(reopened.len(), 3);
    assert_eq!(reopened.last_hash(), last_hash);
    assert_eq!(reopened.event(1).unwrap().seq, 1);
    assert!(reopened.recovery().is_none());

    let inspection = inspect_file(
        dir.path().join("events.uelog"),
        stream(),
        LogPolicy::Strict,
    )
    .unwrap();
    assert_eq!(inspection.events.len(), 3);
    assert_eq!(inspection.last_hash, last_hash);
}

#[test]
fn wrong_stream_id_is_rejected() {
    let dir = tempdir().unwrap();
    let mut log = fresh_log(dir.path());
    log.append(&genesis()).unwrap();
    drop(log);
    let err = EventLog::create_or_open(
        dir.path().join("events.uelog"),
        Hash([9u8; 32]),
        LogPolicy::Strict,
    )
    .unwrap_err();
    assert!(err.to_string().contains("stream id"));
}

#[test]
fn torn_tail_recovery_and_strict_mode() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.uelog");
    let mut log = fresh_log(dir.path());
    log.append(&genesis()).unwrap();
    log.append(&step(1, 1)).unwrap();
    let valid_len = fs::metadata(&path).unwrap().len();
    drop(log);
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&[1, 2, 3, 4, 5, 6, 7, 8, 9]).unwrap();
    file.sync_all().unwrap();
    drop(file);

    let strict = EventLog::create_or_open(&path, stream(), LogPolicy::Strict).unwrap_err();
    assert!(strict.to_string().contains("incomplete trailing frame"));

    let recovered =
        EventLog::create_or_open(&path, stream(), LogPolicy::RecoverTornTail).unwrap();
    assert_eq!(recovered.len(), 2);
    assert_eq!(
        recovered.recovery().unwrap().truncated_bytes,
        9,
        "only the incomplete bytes should be removed"
    );
    assert_eq!(fs::metadata(&path).unwrap().len(), valid_len);
}

#[test]
fn full_frame_corruption_is_not_repaired() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.uelog");
    let mut log = fresh_log(dir.path());
    log.append(&genesis()).unwrap();
    log.append(&step(1, 1)).unwrap();
    let records = log.records().to_vec();
    drop(log);

    // Flip one byte in the payload of the second record.
    let target = records[1].offset + 40 + 5;
    let mut bytes = fs::read(&path).unwrap();
    bytes[target as usize] ^= 0xFF;
    fs::write(&path, &bytes).unwrap();

    let err = EventLog::create_or_open(&path, stream(), LogPolicy::RecoverTornTail).unwrap_err();
    assert!(err.to_string().contains("CRC mismatch"), "{err}");
    // The corrupted file must remain in place, not silently truncated.
    assert_eq!(fs::metadata(&path).unwrap().len(), bytes.len() as u64);
}

#[test]
fn corrupted_record_hash_is_detected() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.uelog");
    let mut log = fresh_log(dir.path());
    log.append(&genesis()).unwrap();
    let record = log.records()[0].clone();
    drop(log);
    let mut bytes = fs::read(&path).unwrap();
    let hash_byte = record.offset + record.frame_len - 1;
    bytes[hash_byte as usize] ^= 0x01;
    fs::write(&path, &bytes).unwrap();
    let err = EventLog::create_or_open(&path, stream(), LogPolicy::RecoverTornTail).unwrap_err();
    assert!(err.to_string().contains("record hash mismatch"), "{err}");
}

#[test]
fn sequence_must_be_contiguous() {
    let dir = tempdir().unwrap();
    let mut log = fresh_log(dir.path());
    log.append(&genesis()).unwrap();
    let err = log.append(&step(2, 1)).unwrap_err();
    assert!(err.to_string().contains("does not follow"), "{err}");
    assert_eq!(log.len(), 1);
}

#[test]
fn snapshot_roundtrip_and_tamper_detection() {
    let dir = tempdir().unwrap();
    let store = SnapshotStore::new(dir.path().join("snapshots")).unwrap();
    let state = vec![42u8; 4096];
    let meta = SnapshotMeta::build(
        5,
        250,
        1,
        Hash([1u8; 32]),
        Hash([2u8; 32]),
        Hash([3u8; 32]),
        &state,
    );
    assert_eq!(meta.state_hash, snapshot_state_hash(&state));
    let path = store.write(&meta, &state).unwrap();
    assert!(path.exists());

    let loaded = store.read(5).unwrap();
    assert_eq!(loaded.state, state);
    assert_eq!(loaded.meta.seq, 5);
    assert_eq!(loaded.meta.state_hash, meta.state_hash);

    let metas = store.list().unwrap();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].seq, 5);

    // Immutable: writing the same sequence again is a conflict.
    assert!(store.write(&meta, &state).is_err());

    // Flip a state byte; the CRC and state hash must catch it.
    let mut bytes = fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x77;
    fs::write(&path, &bytes).unwrap();
    let err = store.read(5).unwrap_err();
    assert!(err.to_string().contains("CRC"), "{err}");
}

#[test]
fn snapshot_retention_and_header_tamper() {
    let dir = tempdir().unwrap();
    let store = SnapshotStore::new(dir.path()).unwrap();
    for seq in 1..=4u64 {
        let state = vec![seq as u8; 512];
        let meta = SnapshotMeta::build(
            seq,
            seq * 10,
            1,
            Hash([1u8; 32]),
            Hash([2u8; 32]),
            Hash([3u8; 32]),
            &state,
        );
        store.write(&meta, &state).unwrap();
    }
    assert_eq!(store.list().unwrap().len(), 4);
    // Header checksum covers metadata; flip the step index.
    let path = store.path_for_seq(4);
    let mut bytes = fs::read(&path).unwrap();
    bytes[24] ^= 0x01;
    fs::write(&path, &bytes).unwrap();
    assert!(SnapshotStore::read_meta_path(&path).is_err());
    // Remove the corrupt artifact so retention can proceed, then retain two.
    fs::remove_file(&path).unwrap();
    let removed = store.retain_latest(2).unwrap();
    assert_eq!(removed.len(), 1);
    assert_eq!(store.list().unwrap().len(), 2);
}
