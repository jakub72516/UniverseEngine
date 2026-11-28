use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};
use ue_core::event::Event;
use ue_core::hash::Hash;
use ue_core::{now_ms, CoreError, CoreResult};

use crate::atomic;
use crate::crc32::crc32;

const MAGIC: &[u8; 8] = b"UELOG\0\0\0";
const HEADER_LEN: usize = 64;
const FRAME_HEADER_LEN: usize = 40;
const MAX_PAYLOAD: u32 = 64 * 1024 * 1024;
const RECORD_HASH_DOMAIN: &[u8] = b"UE-LOGREC-v1\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogPolicy {
    /// Any truncated tail is an error.
    Strict,
    /// A structurally incomplete trailing frame is truncated after the last
    /// valid record. Corruption in a complete frame is never repaired here.
    RecoverTornTail,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RecoveryReport {
    pub truncated_bytes: u64,
    pub reinitialized_header: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogRecord {
    pub seq: u64,
    pub offset: u64,
    pub frame_len: u64,
    pub payload_len: u32,
    pub record_hash: Hash,
    pub event_hash: Hash,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogAppend {
    pub seq: u64,
    pub offset: u64,
    pub record_hash: Hash,
    pub event_hash: Hash,
}

struct Header {
    created_at_ms: u64,
    stream_id: Hash,
}

struct Scan {
    events: Vec<Event>,
    records: Vec<LogRecord>,
    last_hash: Hash,
    valid_end: u64,
    torn: bool,
}

#[derive(Debug)]
pub struct EventLog {
    path: PathBuf,    stream_id: Hash,
    created_at_ms: u64,
    file: File,
    file_len: u64,
    events: Vec<Event>,
    records: Vec<LogRecord>,
    last_hash: Hash,
    recovery: Option<RecoveryReport>,
}

impl EventLog {
    pub fn create_or_open(
        path: impl AsRef<Path>,
        stream_id: Hash,
        policy: LogPolicy,
    ) -> CoreResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            atomic::ensure_dir(parent).map_err(io_err)?;
        }
        let exists = path.exists();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&path)
            .map_err(|e| CoreError::Internal(format!("open log {}: {e}", path.display())))?;
        let mut file_len = file
            .metadata()
            .map_err(|e| CoreError::Internal(format!("log metadata: {e}")))?
            .len();
        let mut recovery = None;

        if !exists || file_len == 0 {
            write_header(&mut file, stream_id)?;
            file_len = HEADER_LEN as u64;
            sync_file(&file)?;
            atomic::sync_parent(&path).map_err(io_err)?;
            if exists {
                recovery = Some(RecoveryReport {
                    truncated_bytes: 0,
                    reinitialized_header: true,
                    warnings: vec!["log file was empty; wrote a fresh header".to_string()],
                });
            }
        } else if file_len < HEADER_LEN as u64 {
            match policy {
                LogPolicy::Strict => {
                    return Err(CoreError::Integrity(format!(
                        "event log {} has a truncated header ({file_len} bytes)",
                        path.display()
                    )))
                }
                LogPolicy::RecoverTornTail => {
                    file.set_len(0).map_err(io_err)?;
                    file.seek(SeekFrom::Start(0)).map_err(io_err)?;
                    write_header(&mut file, stream_id)?;
                    file_len = HEADER_LEN as u64;
                    file.sync_all().map_err(io_err)?;
                    recovery = Some(RecoveryReport {
                        truncated_bytes: 0,
                        reinitialized_header: true,
                        warnings: vec![format!(
                            "reinitialized truncated log header; {} bytes could not contain committed events",
                            file_len
                        )],
                    });
                }
            }
        }

        let header = read_header(&mut file, file_len)?;
        if header.stream_id != stream_id {
            return Err(CoreError::Integrity(
                "event log stream id does not match the requested world/branch".to_string(),
            ));
        }
        let scan = scan_records(&mut file, file_len, stream_id)?;
        if scan.torn {
            match policy {
                LogPolicy::Strict => {
                    return Err(CoreError::Integrity(format!(
                        "event log {} has an incomplete trailing frame ({} bytes after last record)",
                        path.display(),
                        file_len - scan.valid_end
                    )))
                }
                LogPolicy::RecoverTornTail => {
                    let truncated = file_len - scan.valid_end;
                    file.set_len(scan.valid_end).map_err(io_err)?;
                    file.sync_all().map_err(io_err)?;
                    file_len = scan.valid_end;
                    let report = recovery.get_or_insert_with(|| RecoveryReport {
                        truncated_bytes: 0,
                        reinitialized_header: false,
                        warnings: Vec::new(),
                    });
                    report.truncated_bytes = truncated;
                    report.warnings.push(format!(
                        "truncated {truncated} incomplete trailing bytes at offset {}",
                        scan.valid_end
                    ));
                }
            }
        }
        file.seek(SeekFrom::End(0)).map_err(io_err)?;

        Ok(Self {
            path,
            stream_id,
            created_at_ms: header.created_at_ms,
            file,
            file_len,
            events: scan.events,
            records: scan.records,
            last_hash: scan.last_hash,
            recovery,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn stream_id(&self) -> Hash {
        self.stream_id
    }

    pub fn created_at_ms(&self) -> u64 {
        self.created_at_ms
    }

    pub fn next_seq(&self) -> u64 {
        self.events.len() as u64
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn last_hash(&self) -> Hash {
        self.last_hash
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }

    pub fn records(&self) -> &[LogRecord] {
        &self.records
    }

    pub fn event(&self, seq: u64) -> Option<&Event> {
        self.events.get(seq as usize)
    }

    pub fn recovery(&self) -> Option<&RecoveryReport> {
        self.recovery.as_ref()
    }

    pub fn append(&mut self, event: &Event) -> CoreResult<LogAppend> {
        if event.seq != self.next_seq() {
            return Err(CoreError::Conflict(format!(
                "event sequence {} does not follow log head {}",
                event.seq,
                self.next_seq()
            )));
        }
        let payload = serde_json::to_vec(event)?;
        if payload.len() > MAX_PAYLOAD as usize {
            return Err(CoreError::Capacity("event payload is too large".to_string()));
        }
        let prev = self.last_hash;
        let crc = crc32(&payload);
        let len = payload.len() as u32;
        let record_hash = compute_record_hash(&self.stream_id, &prev, len, crc, &payload);
        let event_hash = event.hash();
        let offset = self.file_len;
        let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + payload.len() + 32);
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(&crc.to_le_bytes());
        frame.extend_from_slice(&prev.0);
        frame.extend_from_slice(&payload);
        frame.extend_from_slice(&record_hash.0);

        let previous_len = self.file_len;
        let write_result = (|| -> std::io::Result<()> {
            self.file.seek(SeekFrom::Start(previous_len))?;
            self.file.write_all(&frame)?;
            self.file.sync_data()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            // Try to leave the file at the last known-good boundary. If this
            // fails, reopening with RecoverTornTail will truncate the tail.
            let _ = self.file.set_len(previous_len);
            let _ = self.file.seek(SeekFrom::Start(previous_len));
            return Err(CoreError::Internal(format!(
                "failed to append log record: {err}"
            )));
        }

        self.file_len = offset + frame.len() as u64;
        self.last_hash = record_hash;
        self.events.push(event.clone());
        self.records.push(LogRecord {
            seq: event.seq,
            offset,
            frame_len: frame.len() as u64,
            payload_len: len,
            record_hash,
            event_hash,
        });
        Ok(LogAppend {
            seq: event.seq,
            offset,
            record_hash,
            event_hash,
        })
    }

    pub fn sync(&self) -> CoreResult<()> {
        self.file.sync_all().map_err(io_err)
    }

    /// Re-read the file from disk and validate every frame, hash-chain link and
    /// sequence number. Useful after external operations or for diagnostics.
    pub fn fsck(&self) -> CoreResult<()> {
        let inspection = inspect_file(&self.path, self.stream_id, LogPolicy::Strict)?;
        if inspection.events.len() != self.events.len() {
            return Err(CoreError::Integrity(
                "in-memory log length disagrees with durable log".to_string(),
            ));
        }
        if inspection.last_hash != self.last_hash {
            return Err(CoreError::Integrity(
                "in-memory log head hash disagrees with durable log".to_string(),
            ));
        }
        for (a, b) in inspection.events.iter().zip(self.events.iter()) {
            if a.seq != b.seq {
                return Err(CoreError::Integrity("log sequence divergence".to_string()));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LogInspection {
    pub events: Vec<Event>,
    pub records: Vec<LogRecord>,
    pub last_hash: Hash,
    pub created_at_ms: u64,
}

pub fn inspect_file(
    path: impl AsRef<Path>,
    expected_stream: Hash,
    policy: LogPolicy,
) -> CoreResult<LogInspection> {
    let path = path.as_ref();
    let mut file = File::open(path)
        .map_err(|e| CoreError::Internal(format!("open log {}: {e}", path.display())))?;
    let file_len = file.metadata().map_err(io_err)?.len();
    if file_len < HEADER_LEN as u64 {
        return Err(CoreError::integrity("log header is truncated"));
    }
    let header = read_header(&mut file, file_len)?;
    if header.stream_id != expected_stream {
        return Err(CoreError::integrity("log stream id mismatch"));
    }
    let scan = scan_records(&mut file, file_len, expected_stream)?;
    if scan.torn {
        match policy {
            LogPolicy::Strict => {
                return Err(CoreError::Integrity(
                    "log has an incomplete trailing frame".to_string(),
                ))
            }
            LogPolicy::RecoverTornTail => {}
        }
    }
    Ok(LogInspection {
        events: scan.events,
        records: scan.records,
        last_hash: scan.last_hash,
        created_at_ms: header.created_at_ms,
    })
}

fn write_header(file: &mut File, stream_id: Hash) -> CoreResult<()> {
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(MAGIC);
    header.extend_from_slice(&(crate::LOG_FORMAT_VERSION).to_le_bytes());
    header.extend_from_slice(&(HEADER_LEN as u32).to_le_bytes());
    header.extend_from_slice(&now_ms().to_le_bytes());
    header.extend_from_slice(&stream_id.0);
    header.extend_from_slice(&[0u8; 8]);
    debug_assert_eq!(header.len(), HEADER_LEN);
    file.seek(SeekFrom::Start(0)).map_err(io_err)?;
    file.write_all(&header).map_err(io_err)?;
    file.set_len(HEADER_LEN as u64).map_err(io_err)?;
    Ok(())
}

fn read_header(file: &mut File, file_len: u64) -> CoreResult<Header> {
    if file_len < HEADER_LEN as u64 {
        return Err(CoreError::integrity("log header is truncated"));
    }
    file.seek(SeekFrom::Start(0)).map_err(io_err)?;
    let mut header = [0u8; HEADER_LEN];
    file.read_exact(&mut header).map_err(io_err)?;
    if &header[0..8] != MAGIC {
        return Err(CoreError::integrity("bad event log magic"));
    }
    let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
    if version != crate::LOG_FORMAT_VERSION {
        return Err(CoreError::Unsupported(format!(
            "event log format {version} is not supported"
        )));
    }
    let header_len = u32::from_le_bytes(header[12..16].try_into().unwrap());
    if header_len != HEADER_LEN as u32 {
        return Err(CoreError::integrity("unexpected event log header length"));
    }
    let created_at_ms = u64::from_le_bytes(header[16..24].try_into().unwrap());
    let mut stream = [0u8; 32];
    stream.copy_from_slice(&header[24..56]);
    if header[56..64].iter().any(|b| *b != 0) {
        return Err(CoreError::integrity("event log reserved header bytes are set"));
    }
    Ok(Header {
        created_at_ms,
        stream_id: Hash(stream),
    })
}

fn scan_records(file: &mut File, file_len: u64, stream_id: Hash) -> CoreResult<Scan> {
    file.seek(SeekFrom::Start(HEADER_LEN as u64)).map_err(io_err)?;
    let mut offset = HEADER_LEN as u64;
    let mut prev = Hash::ZERO;
    let mut events = Vec::new();
    let mut records = Vec::new();
    let mut torn = false;

    while offset < file_len {
        let remaining = file_len - offset;
        if remaining < FRAME_HEADER_LEN as u64 {
            torn = true;
            break;
        }
        let mut frame_header = [0u8; FRAME_HEADER_LEN];
        file.read_exact(&mut frame_header).map_err(io_err)?;
        let len = u32::from_le_bytes(frame_header[0..4].try_into().unwrap());
        let crc = u32::from_le_bytes(frame_header[4..8].try_into().unwrap());
        let mut prev_hash = [0u8; 32];
        prev_hash.copy_from_slice(&frame_header[8..40]);
        if len == 0 || len > MAX_PAYLOAD {
            return Err(CoreError::Integrity(format!(
                "log frame at offset {offset} has invalid length {len}"
            )));
        }
        let frame_len = FRAME_HEADER_LEN as u64 + len as u64 + 32;
        if remaining < frame_len {
            torn = true;
            break;
        }
        let mut payload = vec![0u8; len as usize];
        file.read_exact(&mut payload).map_err(io_err)?;
        let mut stored_hash = [0u8; 32];
        file.read_exact(&mut stored_hash).map_err(io_err)?;
        if Hash(prev_hash) != prev {
            return Err(CoreError::Integrity(format!(
                "log hash chain break at offset {offset}"
            )));
        }
        let actual_crc = crc32(&payload);
        if actual_crc != crc {
            return Err(CoreError::Integrity(format!(
                "log payload CRC mismatch at offset {offset}"
            )));
        }
        let expected = compute_record_hash(&stream_id, &prev, len, crc, &payload);
        if Hash(stored_hash) != expected {
            return Err(CoreError::Integrity(format!(
                "log record hash mismatch at offset {offset}"
            )));
        }
        let event: Event = serde_json::from_slice(&payload).map_err(|e| {
            CoreError::Integrity(format!("invalid event JSON at offset {offset}: {e}"))
        })?;
        if event.seq != events.len() as u64 {
            return Err(CoreError::Integrity(format!(
                "event sequence {} at log position {} is not contiguous",
                event.seq,
                events.len()
            )));
        }
        let record_hash = Hash(stored_hash);
        records.push(LogRecord {
            seq: event.seq,
            offset,
            frame_len,
            payload_len: len,
            record_hash,
            event_hash: event.hash(),
        });
        events.push(event);
        prev = record_hash;
        offset += frame_len;
    }

    Ok(Scan {
        events,
        records,
        last_hash: prev,
        valid_end: offset,
        torn,
    })
}

fn compute_record_hash(
    stream_id: &Hash,
    prev: &Hash,
    len: u32,
    crc: u32,
    payload: &[u8],
) -> Hash {
    let mut hasher = Sha256::new();
    hasher.update(RECORD_HASH_DOMAIN);
    hasher.update(stream_id.0);
    hasher.update(prev.0);
    hasher.update(len.to_le_bytes());
    hasher.update(crc.to_le_bytes());
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Hash(out)
}

fn sync_file(file: &File) -> CoreResult<()> {
    file.sync_all().map_err(io_err)
}

fn io_err(err: std::io::Error) -> CoreError {
    CoreError::Internal(err.to_string())
}

/// Remove log files that are not referenced? Kept for operator tooling use.
pub fn log_path(dir: &Path, branch_id: &str) -> PathBuf {
    dir.join(format!("{branch_id}.uelog"))
}

pub fn _remove_unused(path: &Path) -> std::io::Result<()> {
    fs::remove_file(path)
}
