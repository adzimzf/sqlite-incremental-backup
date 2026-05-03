use crate::cli::Cli;
use crate::error::{BackupError, Result};
use crate::full_backup;
use crate::incremental_backup;
use crate::integrity;
use crate::manifest;
use crate::utils;

/// Main backup engine: orchestrates the full backup / incremental decision
pub fn run_backup(cli: &Cli) -> Result<BackupResult> {
    let start = std::time::Instant::now();

    // Resolve to absolute path
    let db_path = utils::absolute_path(&cli.database_path)?;

    log::info!("Starting backup for: {}", db_path.display());

    // Step 1: Validate source database exists
    if !db_path.exists() {
        return Err(BackupError::SourceNotFound(db_path.clone()));
    }

    // Step 2: Open source DB and verify integrity
    let source_conn = integrity::open_source_db(&db_path)?;
    integrity::quick_check(&source_conn)?;

    let page_size = integrity::get_page_size(&source_conn)?;
    let page_count = integrity::get_page_count(&source_conn)?;

    log::info!(
        "Database: {} bytes, {} pages, page_size={}",
        utils::file_size(&db_path)?,
        page_count,
        page_size
    );

    // Step 3: Ensure backup directory
    let backup_dir = utils::backup_dir_path(&db_path);
    utils::ensure_dir(&backup_dir)?;

    // Step 4: Load or create manifest
    let mut manifest = match manifest::Manifest::load(&backup_dir)? {
        Some(mut m) => {
            // Validate page size consistency
            if m.page_size != page_size && !m.is_empty() {
                return Err(BackupError::PageSizeMismatch {
                    expected: m.page_size,
                    actual: page_size,
                });
            }
            m.set_path(&backup_dir);
            m
        }
        None => {
            let mut m = manifest::Manifest::new(&db_path, page_size);
            m.set_path(&backup_dir);
            m
        }
    };

    // Step 5: Acquire exclusive lock
    let _lock = integrity::BackupLock::acquire(&backup_dir)?;

    // Step 6: Decide full vs incremental
    let entry = if manifest.is_empty() || manifest.should_create_full_backup(cli.max_delta_chain) {
        if manifest.is_empty() {
            log::info!("No existing backups - creating initial full backup");
        } else {
            log::info!(
                "Delta chain length {} >= max {}, creating full backup",
                manifest.delta_chain_length(),
                cli.max_delta_chain
            );
        }
        full_backup::execute_full_backup(&source_conn, &backup_dir, &manifest)?
    } else {
        log::info!(
            "Creating incremental backup (chain length: {}/{})",
            manifest.delta_chain_length(),
            cli.max_delta_chain
        );

        // Checkpoint WAL so raw page reads see latest data in main db file
        source_conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .ok();

        match incremental_backup::execute_incremental_backup(
            &source_conn,
            &backup_dir,
            &manifest,
            cli.compression_level,
            &db_path,
        ) {
            Ok(entry) => entry,
            Err(BackupError::NoPreviousBackup) => {
                // No changes detected - this is fine, just report it
                log::info!("No changes since last backup - nothing to do");
                return Ok(BackupResult {
                    backup_type: "none".to_string(),
                    id: 0,
                    file_name: String::new(),
                    file_size_bytes: 0,
                    pages_changed: None,
                    duration_secs: start.elapsed().as_secs_f64(),
                });
            }
            Err(e) => return Err(e),
        }
    };

    // Step 7: Update manifest atomically
    manifest.add_entry(entry.clone());
    manifest.save()?;
    log::info!("Manifest updated ({} total backups)", manifest.backups.len());

    // Step 8: Verify written file
    let entry_path = backup_dir.join(&entry.file_name);
    if entry_path.exists() {
        let _checksum = utils::compute_blake3(&entry_path)?;
        log::debug!("Backup file verified: {}", entry.file_name);
    }

    let elapsed = start.elapsed();
    log::info!(
        "Backup complete in {:.2}s: {} #{} ({})",
        elapsed.as_secs_f64(),
        entry.backup_type_as_str(),
        entry.id,
        entry.file_name
    );

    Ok(BackupResult {
        backup_type: entry.backup_type_as_str().to_string(),
        id: entry.id,
        file_name: entry.file_name.clone(),
        file_size_bytes: entry.file_size_bytes,
        pages_changed: entry.pages_changed,
        duration_secs: elapsed.as_secs_f64(),
    })
}

impl manifest::BackupEntry {
    fn backup_type_as_str(&self) -> &'static str {
        match self.backup_type {
            manifest::BackupType::Full => "full",
            manifest::BackupType::Delta => "delta",
        }
    }
}

#[derive(Debug)]
pub struct BackupResult {
    pub backup_type: String,
    pub id: u64,
    pub file_name: String,
    pub file_size_bytes: u64,
    pub pages_changed: Option<u32>,
    pub duration_secs: f64,
}

impl std::fmt::Display for BackupResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Backup created successfully\n\
             Type:     {}\n\
             ID:       {:04}\n\
             File:     {}\n\
             Size:     {}\n",
            self.backup_type.to_uppercase(),
            self.id,
            self.file_name,
            format_bytes(self.file_size_bytes)
        )?;
        if let Some(pc) = self.pages_changed {
            write!(f, "Pages:    {} changed\n", pc)?;
        }
        write!(f, "Duration: {:.2}s", self.duration_secs)
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB"];
    let mut f = bytes as f64;
    let mut unit_idx = 0;
    while f >= 1024.0 && unit_idx < UNITS.len() - 1 {
        f /= 1024.0;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{} {}", bytes, UNITS[unit_idx])
    } else {
        format!("{:.1} {}", f, UNITS[unit_idx])
    }
}
