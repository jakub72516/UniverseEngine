use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ue_core::CoreResult;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn ensure_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)
}

fn temp_path(path: &Path) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let tmp = format!(".{name}.tmp-{pid}-{counter}");
    path.with_file_name(tmp)
}

/// Write a file and fsync it before making it visible via rename. The rename
/// is atomic on the same filesystem. On Windows, std::fs::rename replaces an
/// existing target.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = temp_path(path);
    {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    match fs::rename(&tmp, path) {
        Ok(()) => {
            sync_parent(path)?;
            Ok(())
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

pub fn read_file_bounded(path: &Path, max_bytes: u64) -> CoreResult<Vec<u8>> {
    let metadata = fs::metadata(path)
        .map_err(|e| ue_core::CoreError::Internal(format!("read metadata {}: {e}", path.display())))?;
    if metadata.len() > max_bytes {
        return Err(ue_core::CoreError::Capacity(format!(
            "file {} exceeds {max_bytes} bytes",
            path.display()
        )));
    }
    let mut file = File::open(path)
        .map_err(|e| ue_core::CoreError::Internal(format!("open {}: {e}", path.display())))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.read_to_end(&mut bytes)
        .map_err(|e| ue_core::CoreError::Internal(format!("read {}: {e}", path.display())))?;
    Ok(bytes)
}

pub fn sync_parent(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

#[cfg(unix)]
pub fn sync_dir(path: &Path) -> std::io::Result<()> {
    let dir = File::open(path)?;
    dir.sync_all()
}

#[cfg(not(unix))]
pub fn sync_dir(_path: &Path) -> std::io::Result<()> {
    // Windows does not expose directory fsync through std. File contents are
    // flushed with sync_all; rename ordering is handled by NTFS.
    Ok(())
}

pub fn unique_suffix() -> String {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}", std::process::id(), counter)
}
