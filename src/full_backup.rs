use std::path::Path;

use rusqlite::backup::{Backup, StepResult};

use crate::error::{BackupError, Result};
use crate::integrity;
use crate::manifest::{BackupEntry, BackupType, Manifest};
use crate::utils;

/// Execute a full backup using SQLite's online backup API
pub fn execute_full_backup(
    source_conn: &rusqlite::Connection,
    backup_dir: &Path,
    manifest: &Manifest,
) -> Result<BackupEntry> {
    let backup_id = manifest.next_id();
    let file_name = format!("full_{:04}.db", backup_id);
    let full_dir = backup_dir.join("full");
    utils::ensure_dir(&full_dir)?;

    let dest_path = full_dir.join(&file_name);
    log::info!("Creating full backup #{} -> {}", backup_id, dest_path.display());

    // Create destination database (needs mut for Backup API)
    let mut dest_conn = rusqlite::Connection::open(&dest_path)?;

    // Use SQLite's online backup API - thread-safe, handles WAL
    {
        let backup = Backup::new(source_conn, &mut dest_conn)?;

        // Step through in chunks to avoid long locks.
        loop {
            match backup.step(100) {
                Ok(StepResult::Done) => break,
                Ok(StepResult::More) | Ok(StepResult::Busy) | Ok(_) => {
                    std::thread::yield_now();
                    continue;
                }
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if err.code == rusqlite::ErrorCode::DatabaseBusy =>
                {
                    std::thread::yield_now();
                    continue;
                }
                Err(e) => return Err(BackupError::from(e)),
            }
        }
        // backup dropped here, releasing borrow on dest_conn
    }

    // Compute checksum and file size
    let checksum = utils::compute_blake3(&dest_path)?;
    let file_size = utils::file_size(&dest_path)?;
    let page_count = integrity::get_page_count(&dest_conn)?;

    log::info!(
        "Full backup #{} complete: {} bytes, {} pages, checksum={}",
        backup_id,
        file_size,
        page_count,
        checksum
    );

    Ok(BackupEntry {
        id: backup_id,
        backup_type: BackupType::Full,
        timestamp: chrono::Utc::now(),
        file_name: format!("full/{file_name}"),
        file_size_bytes: file_size,
        blake3_checksum: checksum.to_hex().to_string(),
        pages_changed: None,
        parent_id: None,
    })
}
