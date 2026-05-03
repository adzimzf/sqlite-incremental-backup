use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::delta::{self, DeltaPageEntry};
use crate::error::{BackupError, Result};
use crate::integrity;
use crate::manifest::{BackupEntry, BackupType, Manifest};
use crate::utils;

/// Execute an incremental (delta) backup by comparing pages between source and last backup
pub fn execute_incremental_backup(
    source_conn: &rusqlite::Connection,
    backup_dir: &Path,
    manifest: &Manifest,
    compression_level: u32,
    source_path: &Path,
) -> Result<BackupEntry> {
    let latest = manifest.latest().ok_or(BackupError::NoPreviousBackup)?;
    let backup_id = manifest.next_id();

    // Open the baseline database for comparison
    let baseline_path = get_baseline_path(backup_dir, manifest)?;
    let baseline_conn = rusqlite::Connection::open(&baseline_path)?;

    // Verify page sizes match
    let source_page_size = integrity::get_page_size(source_conn)?;
    let baseline_page_size = integrity::get_page_size(&baseline_conn)?;
    if source_page_size != baseline_page_size {
        return Err(BackupError::PageSizeMismatch {
            expected: manifest.page_size,
            actual: baseline_page_size,
        });
    }

    let source_page_count = integrity::get_page_count(source_conn)?;
    let baseline_page_count = integrity::get_page_count(&baseline_conn)?;

    log::debug!(
        "Comparing pages: source={} pages, baseline={} pages, page_size={}, source_file={}",
        source_page_count,
        baseline_page_count,
        source_page_size,
        source_path.display()
    );

    // Compare each page by reading raw bytes from both files
    let max_pages = std::cmp::max(source_page_count, baseline_page_count);
    let mut changed_pages: Vec<DeltaPageEntry> = Vec::new();

    let mut source_file = File::open(source_path).map_err(|e| {
        BackupError::Io(std::io::Error::new(
            e.kind(),
            format!("cannot open source database {}: {}", source_path.display(), e),
        ))
    })?;
    let mut baseline_file = File::open(&baseline_path)?;

    let mut read_errors = 0u64;
    for pgno in 1..=max_pages {
        let source_page = read_raw_page(&mut source_file, pgno, source_page_size);
        let baseline_page = read_raw_page(&mut baseline_file, pgno, source_page_size);

        match (source_page, baseline_page) {
            (Ok(sp), Ok(bp)) if sp != bp => {
                changed_pages.push(DeltaPageEntry {
                    page_number: pgno,
                    data: sp,
                });
            }
            (Ok(sp), Err(_)) => {
                // Page exists in source but not in baseline (new page)
                changed_pages.push(DeltaPageEntry {
                    page_number: pgno,
                    data: sp,
                });
            }
            (Err(e), _) => {
                read_errors += 1;
                if read_errors <= 3 {
                    log::warn!(
                        "Failed to read page {} from source {}: {}",
                        pgno,
                        source_path.display(),
                        e
                    );
                }
            }
            // Pages identical or baseline shorter — no change
            (Ok(_), Ok(_)) => {}
        }

        if changed_pages.len() % 1000 == 0 && !changed_pages.is_empty() {
            log::debug!(
                "Scanned {}/{} pages, {} changed so far",
                pgno,
                max_pages,
                changed_pages.len()
            );
        }
    }

    if read_errors > 0 {
        log::warn!("{} page read errors during comparison", read_errors);
    }

    if changed_pages.is_empty() {
        log::info!("No changes detected since last backup");
        return Err(BackupError::NoPreviousBackup);
    }

    log::info!(
        "Found {} changed pages out of {} ({:.1}%)",
        changed_pages.len(),
        source_page_count,
        (changed_pages.len() as f64 / source_page_count as f64) * 100.0
    );

    // Serialize and compress delta
    let delta_data = delta::serialize_delta(
        &changed_pages,
        source_page_count,
        source_page_size,
        latest.id,
        compression_level,
    )?;

    // Write delta file
    let file_name = format!("delta_{:04}.bin", backup_id);
    let delta_dir = backup_dir.join("delta");
    utils::ensure_dir(&delta_dir)?;
    let dest_path = delta_dir.join(&file_name);

    utils::atomic_write(&dest_path, &delta_data)?;

    let file_size = utils::file_size(&dest_path)?;
    let original_size = changed_pages.len() * (source_page_size as usize + 4);
    let checksum = utils::compute_blake3(&dest_path)?;

    log::info!(
        "Delta backup #{} complete: {} bytes compressed ({} uncompressed), {} pages, checksum={}",
        backup_id,
        file_size,
        original_size,
        changed_pages.len(),
        checksum
    );

    // Clean up temporary baseline file if it exists
    let _ = std::fs::remove_file(backup_dir.join(".baseline_tmp.db"));

    Ok(BackupEntry {
        id: backup_id,
        backup_type: BackupType::Delta,
        timestamp: chrono::Utc::now(),
        file_name: format!("delta/{file_name}"),
        file_size_bytes: file_size,
        blake3_checksum: checksum.to_hex().to_string(),
        pages_changed: Some(changed_pages.len() as u32),
        parent_id: Some(latest.id),
    })
}

/// Read a raw page from the database file at the given offset.
/// Page 1 starts at offset 0, each page is page_size bytes.
fn read_raw_page(file: &mut File, pgno: u32, page_size: u32) -> Result<Vec<u8>> {
    let offset = ((pgno - 1) as u64) * (page_size as u64);
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; page_size as usize];
    let n = file.read(&mut buf)?;
    if n == 0 || n != page_size as usize {
        return Err(BackupError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!(
                "short read at page {}: expected {} bytes, got {}",
                pgno, n, page_size
            ),
        )));
    }
    Ok(buf)
}

/// Get the path to the baseline database for comparison.
fn get_baseline_path(backup_dir: &Path, manifest: &Manifest) -> Result<std::path::PathBuf> {
    let latest = manifest.latest().unwrap(); // caller already checked

    match &latest.backup_type {
        BackupType::Full => Ok(backup_dir.join(&latest.file_name)),
        BackupType::Delta => {
            // Need to reconstruct: find base full backup, apply all deltas up to latest
            let temp_dir = tempfile::tempdir()
                .map_err(|e| BackupError::Io(e))?;
            let temp_db = temp_dir.path().join("baseline.db");

            let full_entry = manifest.latest_full().ok_or_else(|| {
                BackupError::InvalidManifest("no full backup found".into())
            })?;

            let full_path = backup_dir.join(&full_entry.file_name);
            std::fs::copy(&full_path, &temp_db)?;

            let start_from = full_entry.id;
            apply_deltas_chain(&temp_db, backup_dir, manifest, start_from, latest.id)?;

            // Copy out of temp dir so it persists
            let persistent = backup_dir.join(".baseline_tmp.db");
            std::fs::copy(&temp_db, &persistent)?;
            Ok(persistent)
        }
    }
}

/// Apply all deltas in chain from after `after_id` up to `up_to_id`
fn apply_deltas_chain(
    db_path: &Path,
    backup_dir: &Path,
    manifest: &Manifest,
    after_id: u64,
    up_to_id: u64,
) -> Result<()> {
    let deltas: Vec<&crate::manifest::BackupEntry> = manifest
        .backups
        .iter()
        .filter(|e| e.backup_type == BackupType::Delta && e.id > after_id && e.id <= up_to_id)
        .collect();

    for delta_entry in &deltas {
        let delta_path = backup_dir.join(&delta_entry.file_name);
        apply_delta_to_file(db_path, &delta_path)?;
    }

    Ok(())
}

/// Apply a delta file's pages directly to the database file at byte level
pub fn apply_delta_to_file(db_path: &Path, delta_path: &Path) -> Result<()> {
    let data = std::fs::read(delta_path).map_err(|e| BackupError::CorruptDelta {
        file: delta_path.display().to_string(),
        reason: format!("read error: {}", e),
    })?;

    let file_name = delta_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown");

    let (_header, pages) = delta::parse_delta(&data, file_name)?;

    if pages.is_empty() {
        return Ok(());
    }

    let page_size = pages[0].data.len();
    let mut db_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(db_path)?;

    use std::io::{Seek, Write};
    for page in &pages {
        let offset = ((page.page_number - 1) as u64) * (page_size as u64);
        db_file.seek(SeekFrom::Start(offset))?;
        db_file.write_all(&page.data)?;
    }

    db_file.sync_all()?;
    Ok(())
}
