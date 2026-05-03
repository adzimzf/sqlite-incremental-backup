use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{BackupError, Result};

/// Compute blake3 hash of a file
pub fn compute_blake3(path: &Path) -> Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    let mut file = fs::File::open(path)?;
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hasher.finalize())
}

/// Compute blake3 hash of bytes
pub fn compute_blake3_bytes(data: &[u8]) -> blake3::Hash {
    blake3::hash(data)
}

/// Get file size in bytes
pub fn file_size(path: &Path) -> Result<u64> {
    Ok(fs::metadata(path)?.len())
}

/// Write data to file atomically (write to .tmp, sync, rename)
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let temp_path = path.with_extension("tmp");
    fs::write(&temp_path, data)?;
    sync_file(&temp_path)?;
    fs::rename(&temp_path, path)?;
    Ok(())
}

/// Sync file to disk
pub fn sync_file(path: &Path) -> Result<()> {
    let file = fs::File::open(path)?;
    file.sync_all()?;
    Ok(())
}

/// Ensure directory exists, creating parents as needed
pub fn ensure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|_| BackupError::BackupDirCreationFailed(path.to_path_buf()))
}

/// Derive backup directory path from database file path
/// e.g. /path/to/data.db → /path/to/data.db-backup
pub fn backup_dir_path(db_path: &Path) -> PathBuf {
    let mut p = db_path.as_os_str().to_os_string();
    p.push("-backup");
    PathBuf::from(p)
}

/// Resolve to absolute path
pub fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir().map(|d| d.join(path)).map_err(From::from)
    }
}
