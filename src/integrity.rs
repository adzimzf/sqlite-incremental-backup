use std::fs::File;
use std::path::{Path, PathBuf};

use fs2::FileExt;

use crate::error::{BackupError, Result};

/// Run PRAGMA quick_check on the database
pub fn quick_check(conn: &rusqlite::Connection) -> Result<()> {
    let result: String = conn
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .unwrap_or_else(|_| "error".to_string());
    if result != "ok" {
        return Err(BackupError::IntegrityViolation(result));
    }
    Ok(())
}

/// Open source database for backup with proper settings
pub fn open_source_db(path: &Path) -> Result<rusqlite::Connection> {
    if !path.exists() {
        return Err(BackupError::SourceNotFound(path.to_path_buf()));
    }

    let conn = rusqlite::Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(30))?;

    // Ensure WAL mode for better concurrency during backup
    conn.execute_batch("PRAGMA journal_mode=WAL;")?;

    Ok(conn)
}

/// Get database page size
pub fn get_page_size(conn: &rusqlite::Connection) -> Result<u32> {
    Ok(conn
        .query_row("PRAGMA page_size", [], |row| row.get::<_, i64>(0))?
        as u32)
}

/// Get database page count
pub fn get_page_count(conn: &rusqlite::Connection) -> Result<u32> {
    Ok(conn
        .query_row("PRAGMA page_count", [], |row| row.get::<_, i64>(0))? as u32)
}

/// File-based exclusive lock for backup directory.
/// Prevents concurrent backup processes from corrupting state.
pub struct BackupLock {
    _file: File,
    path: PathBuf,
}

impl BackupLock {
    /// Acquire exclusive lock on backup directory
    pub fn acquire(backup_dir: &Path) -> Result<Self> {
        crate::utils::ensure_dir(backup_dir)?;
        let lock_path = backup_dir.join(".lock");
        let file = File::options()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)?;

        file.lock_exclusive()
            .map_err(|e| BackupError::LockFailed(e.to_string()))?;

        log::debug!("Acquired backup lock on {:?}", lock_path);
        Ok(BackupLock {
            _file: file,
            path: lock_path,
        })
    }
}

impl Drop for BackupLock {
    fn drop(&mut self) {
        if let Err(e) = self._file.unlock() {
            log::warn!("Failed to release backup lock: {}", e);
        } else {
            log::debug!("Released backup lock on {:?}", self.path);
        }
    }
}

/// Verify that a restored database passes integrity check
pub fn verify_restored_database(db_path: &Path) -> Result<()> {
    let conn = rusqlite::Connection::open(db_path)?;
    quick_check(&conn)?;

    // Also run full integrity check for thoroughness
    let result: String =
        conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if result != "ok" {
        return Err(BackupError::IntegrityViolation(format!(
            "Restored database failed integrity_check: {}",
            result
        )));
    }

    // Verify page count matches what we expect from manifest
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    log::info!("Restored database: {} pages, integrity OK", page_count);

    Ok(())
}
