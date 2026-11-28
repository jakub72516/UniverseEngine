use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ue_core::hash::Hash;
use ue_core::{now_ms, CoreError, CoreResult};

use crate::atomic;
use crate::crc32::crc32;

const MAGIC: &[u8; 8] = b"UESNAP\0\0";
const HEADER_LEN: usize = 224;
const HEADER_CHECKSUM_OFFSET: usize = 192;
const MAX_SNAPSHOT_STATE: u64 = 4 * 1024 * 1024 * 1024;
const HEADER_DOMAIN: &[u8] = b"UE-SNAPSHOT-HEADER-v1\0";
const STATE_DOMAIN: &[u8] = b"UE-STATE-v1\0";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotMeta {
    pub format_version: u32,
    pub seq: u64,
    pub step_index: u64,
    pub state_len: u64,
    pub created_at_ms: u64,
    pub engine_abi_version: u32,
    pub manifest_hash: Hash,
    pub ruleset_hash: Hash,
    pub initial_state_hash: Hash,
    /// SHA-256 of the canonical engine state, using the same domain as the
    /// engine and independent verifier.
    pub state_hash: Hash,
    #[serde(skip)]
    pub path: Option<PathBuf>,
}

impl SnapshotMeta {
    pub fn build(
        seq: u64,
        step_index: u64,
        engine_abi_version: u32,
        manifest_hash: Hash,
        ruleset_hash: Hash,
        initial_state_hash: Hash,
        state: &[u8],
    ) -> Self {
        Self {
            format_version: crate::SNAPSHOT_FORMAT_VERSION,
            seq,
            step_index,
            state_len: state.len() as u64,
            created_at_ms: now_ms(),
            engine_abi_version,
            manifest_hash,
            ruleset_hash,
            initial_state_hash,
            state_hash: snapshot_state_hash(state),
            path: None,
        }
    }

    pub fn validate(&self, state: Option<&[u8]>) -> CoreResult<()> {
        if self.format_version != crate::SNAPSHOT_FORMAT_VERSION {
            return Err(CoreError::unsupported(format!(
                "snapshot format {} is not supported",
                self.format_version
            )));
        }
        if self.state_len > MAX_SNAPSHOT_STATE {
            return Err(CoreError::capacity("snapshot state is too large"));
        }
        if self.manifest_hash.is_zero()
            || self.ruleset_hash.is_zero()
            || self.initial_state_hash.is_zero()
        {
            return Err(CoreError::integrity(
                "snapshot metadata contains a zero reference hash",
            ));
        }
        if let Some(bytes) = state {
            if bytes.len() as u64 != self.state_len {
                return Err(CoreError::integrity(
                    "snapshot state length does not match metadata",
                ));
            }
            let actual = snapshot_state_hash(bytes);
            if actual != self.state_hash {
                return Err(CoreError::integrity(
                    "snapshot state hash does not match its metadata",
                ));
            }
        }
        Ok(())
    }

    pub fn file_name(&self) -> String {
        format!("state-{:020}.uesnap", self.seq)
    }
}

#[derive(Debug, Clone)]
pub struct LoadedSnapshot {
    pub meta: SnapshotMeta,
    pub state: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct SnapshotEntry {
    pub path: PathBuf,
    pub result: Result<SnapshotMeta, String>,
}

pub struct SnapshotStore {
    dir: PathBuf,
}

impl SnapshotStore {
    pub fn new(dir: impl AsRef<Path>) -> CoreResult<Self> {
        let dir = dir.as_ref().to_path_buf();
        atomic::ensure_dir(&dir).map_err(|e| {
            CoreError::Internal(format!("create snapshot directory {}: {e}", dir.display()))
        })?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path_for_seq(&self, seq: u64) -> PathBuf {
        self.dir.join(format!("state-{seq:020}.uesnap"))
    }

    pub fn write(&self, meta: &SnapshotMeta, state: &[u8]) -> CoreResult<PathBuf> {
        meta.validate(Some(state))?;
        let path = self.path_for_seq(meta.seq);
        if path.exists() {
            return Err(CoreError::conflict(format!(
                "snapshot for sequence {} already exists",
                meta.seq
            )));
        }
        let bytes = encode_snapshot(meta, state)?;
        atomic::write_atomic(&path, &bytes)
            .map_err(|e| CoreError::Internal(format!("write snapshot: {e}")))?;
        Ok(path)
    }

    pub fn read(&self, seq: u64) -> CoreResult<LoadedSnapshot> {
        let path = self.path_for_seq(seq);
        load_snapshot_file(&path)
    }

    pub fn read_path(&self, path: &Path) -> CoreResult<LoadedSnapshot> {
        load_snapshot_file(path)
    }

    pub fn read_meta_path(path: &Path) -> CoreResult<SnapshotMeta> {
        let metadata = fs::metadata(path).map_err(|e| {
            CoreError::Internal(format!("snapshot metadata {}: {e}", path.display()))
        })?;
        if metadata.len() < HEADER_LEN as u64 {
            return Err(CoreError::integrity(format!(
                "snapshot {} is smaller than its header",
                path.display()
            )));
        }
        let mut file = fs::File::open(path).map_err(|e| {
            CoreError::Internal(format!("open snapshot {}: {e}", path.display()))
        })?;
        let mut header = [0u8; HEADER_LEN];
        use std::io::Read;
        file.read_exact(&mut header).map_err(|e| {
            CoreError::Internal(format!("read snapshot header {}: {e}", path.display()))
        })?;
        decode_header(&header, path)
    }

    pub fn list(&self) -> CoreResult<Vec<SnapshotMeta>> {
        let entries = self.scan();
        let mut metas = Vec::new();
        for entry in entries {
            match entry.result {
                Ok(meta) => metas.push(meta),
                Err(err) => {
                    return Err(CoreError::integrity(format!(
                        "corrupt snapshot {}: {err}",
                        entry.path.display()
                    )))
                }
            }
        }
        metas.sort_by_key(|m| m.seq);
        Ok(metas)
    }

    /// Enumerate snapshot files, reporting per-file errors instead of hiding
    /// corrupt artifacts. Callers should log and skip broken entries when
    /// choosing the newest usable snapshot.
    pub fn scan(&self) -> Vec<SnapshotEntry> {
        let mut entries = Vec::new();
        let Ok(read_dir) = fs::read_dir(&self.dir) else {
            return entries;
        };
        for item in read_dir.flatten() {
            let path = item.path();
            if path.extension().and_then(|s| s.to_str()) != Some("uesnap") {
                continue;
            }
            let result = Self::read_meta_path(&path)
                .map_err(|e| e.to_string())
                .and_then(|mut meta| {
                    meta.path = Some(path.clone());
                    Ok(meta)
                });
            entries.push(SnapshotEntry { path, result });
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        entries
    }

    pub fn latest_valid(&self) -> Vec<SnapshotEntry> {
        let mut entries: Vec<SnapshotEntry> = self
            .scan()
            .into_iter()
            .filter(|e| e.result.is_ok())
            .collect();
        entries.sort_by_key(|e| e.result.as_ref().map(|m| m.seq).unwrap_or(0));
        entries.reverse();
        entries
    }

    pub fn remove(&self, seq: u64) -> CoreResult<()> {
        let path = self.path_for_seq(seq);
        fs::remove_file(&path).map_err(|e| {
            CoreError::Internal(format!("remove snapshot {}: {e}", path.display()))
        })
    }

    pub fn retain_latest(&self, keep: u32) -> CoreResult<Vec<u64>> {
        let mut metas = self.list()?;
        metas.sort_by_key(|m| std::cmp::Reverse(m.seq));
        let mut removed = Vec::new();
        for meta in metas.into_iter().skip(keep as usize) {
            self.remove(meta.seq)?;
            removed.push(meta.seq);
        }
        Ok(removed)
    }
}

fn encode_snapshot(meta: &SnapshotMeta, state: &[u8]) -> CoreResult<Vec<u8>> {
    meta.validate(Some(state))?;
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(MAGIC);
    header.extend_from_slice(&(crate::SNAPSHOT_FORMAT_VERSION).to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes()); // flags
    header.extend_from_slice(&meta.seq.to_le_bytes());
    header.extend_from_slice(&meta.step_index.to_le_bytes());
    header.extend_from_slice(&meta.state_len.to_le_bytes());
    header.extend_from_slice(&meta.created_at_ms.to_le_bytes());
    header.extend_from_slice(&crc32(state).to_le_bytes());
    header.extend_from_slice(&meta.engine_abi_version.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes()); // reserved
    header.extend_from_slice(&0u32.to_le_bytes()); // reserved
    header.extend_from_slice(&meta.manifest_hash.0);
    header.extend_from_slice(&meta.ruleset_hash.0);
    header.extend_from_slice(&meta.initial_state_hash.0);
    header.extend_from_slice(&meta.state_hash.0);
    debug_assert_eq!(header.len(), HEADER_CHECKSUM_OFFSET);
    let checksum = header_checksum(&header);
    header.extend_from_slice(&checksum.0);
    debug_assert_eq!(header.len(), HEADER_LEN);

    let mut out = Vec::with_capacity(HEADER_LEN + state.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(state);
    Ok(out)
}

fn decode_header(header: &[u8; HEADER_LEN], path: &Path) -> CoreResult<SnapshotMeta> {
    if &header[0..8] != MAGIC {
        return Err(CoreError::integrity("bad snapshot magic"));
    }
    let format_version = u32::from_le_bytes(header[8..12].try_into().unwrap());
    if format_version != crate::SNAPSHOT_FORMAT_VERSION {
        return Err(CoreError::unsupported(format!(
            "snapshot format {format_version} is not supported"
        )));
    }
    let flags = u32::from_le_bytes(header[12..16].try_into().unwrap());
    if flags != 0 {
        return Err(CoreError::integrity("snapshot flags are non-zero"));
    }
    let seq = u64::from_le_bytes(header[16..24].try_into().unwrap());
    let step_index = u64::from_le_bytes(header[24..32].try_into().unwrap());
    let state_len = u64::from_le_bytes(header[32..40].try_into().unwrap());
    let created_at_ms = u64::from_le_bytes(header[40..48].try_into().unwrap());
    let _crc = u32::from_le_bytes(header[48..52].try_into().unwrap());
    let engine_abi_version = u32::from_le_bytes(header[52..56].try_into().unwrap());
    let reserved1 = u32::from_le_bytes(header[56..60].try_into().unwrap());
    let reserved2 = u32::from_le_bytes(header[60..64].try_into().unwrap());
    if reserved1 != 0 || reserved2 != 0 {
        return Err(CoreError::integrity("snapshot reserved fields are set"));
    }
    let mut manifest = [0u8; 32];
    manifest.copy_from_slice(&header[64..96]);
    let mut ruleset = [0u8; 32];
    ruleset.copy_from_slice(&header[96..128]);
    let mut initial = [0u8; 32];
    initial.copy_from_slice(&header[128..160]);
    let mut state_hash = [0u8; 32];
    state_hash.copy_from_slice(&header[160..192]);
    let mut checksum = [0u8; 32];
    checksum.copy_from_slice(&header[192..224]);
    if header_checksum(&header[..HEADER_CHECKSUM_OFFSET]) != Hash(checksum) {
        return Err(CoreError::integrity("snapshot header checksum mismatch"));
    }
    let meta = SnapshotMeta {
        format_version,
        seq,
        step_index,
        state_len,
        created_at_ms,
        engine_abi_version,
        manifest_hash: Hash(manifest),
        ruleset_hash: Hash(ruleset),
        initial_state_hash: Hash(initial),
        state_hash: Hash(state_hash),
        path: Some(path.to_path_buf()),
    };
    meta.validate(None)?;
    Ok(meta)
}

fn load_snapshot_file(path: &Path) -> CoreResult<LoadedSnapshot> {
    let bytes = atomic::read_file_bounded(path, MAX_SNAPSHOT_STATE + HEADER_LEN as u64 + 1)
        .map_err(|e| CoreError::integrity(format!("snapshot {}: {e}", path.display())))?;
    if bytes.len() < HEADER_LEN {
        return Err(CoreError::integrity("snapshot file is truncated"));
    }
    let mut header = [0u8; HEADER_LEN];
    header.copy_from_slice(&bytes[..HEADER_LEN]);
    let meta = decode_header(&header, path)?;
    let state = &bytes[HEADER_LEN..];
    if state.len() as u64 != meta.state_len {
        return Err(CoreError::integrity(
            "snapshot file length does not match header",
        ));
    }
    let stored_crc = u32::from_le_bytes(header[48..52].try_into().unwrap());
    if crc32(state) != stored_crc {
        return Err(CoreError::integrity("snapshot state CRC mismatch"));
    }
    meta.validate(Some(state))?;
    Ok(LoadedSnapshot {
        meta,
        state: state.to_vec(),
    })
}

pub fn snapshot_state_hash(state: &[u8]) -> Hash {
    let mut hasher = Sha256::new();
    hasher.update(STATE_DOMAIN);
    hasher.update(state);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Hash(out)
}

fn header_checksum(header_prefix: &[u8]) -> Hash {
    let mut hasher = Sha256::new();
    hasher.update(HEADER_DOMAIN);
    hasher.update(header_prefix);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Hash(out)
}
