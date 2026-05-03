use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::incremental_backup;
use crate::integrity;
use crate::manifest::{BackupType, Manifest};

/// Restore database to a specific backup point
pub fn restore(
    backup_dir: &Path,
    manifest: &Manifest,
    target_id: Option<u64>,
    output_path: Option<PathBuf>,
) -> Result<PathBuf> {
    let target = match target_id {
        Some(id) => manifest
            .find_by_id(id)
            .ok_or_else(|| crate::error::BackupError::RestoreFailed(format!(
                "backup ID {} not found",
                id
            )))?,
        None => manifest
            .latest()
            .ok_or_else(|| {
                crate::error::BackupError::RestoreFailed("no backups found".into())
            })?,
    };

    // Determine output path
    let output = output_path.unwrap_or_else(|| {
        let source = Path::new(&manifest.source_database);
        let mut restored = source.as_os_str().to_os_string();
        restored.push("-restored");
        restored.push(".db");
        PathBuf::from(restored)
    });

    log::info!(
        "Restoring to backup #{} -> {}",
        target.id,
        output.display()
    );

    // Find the full backup that anchors this restore point
    let full_entry = find_base_full(manifest, target.id)?;

    // Copy full backup as starting point
    let full_path = backup_dir.join(&full_entry.file_name);
    std::fs::copy(&full_path, &output)?;
    log::debug!("Copied base full backup #{} to {}", full_entry.id, output.display());

    // Apply all deltas from after the full backup up to target
    apply_deltas_up_to(&output, backup_dir, manifest, full_entry.id, target.id)?;

    // Verify restored database integrity
    integrity::verify_restored_database(&output)?;

    log::info!(
        "Restore complete: {} (backup #{})",
        output.display(),
        target.id
    );

    Ok(output)
}

/// Find the most recent full backup at or before the given ID
fn find_base_full(manifest: &Manifest, up_to_id: u64) -> Result<&crate::manifest::BackupEntry> {
    manifest
        .backups
        .iter()
        .rev()
        .filter(|e| e.id <= up_to_id && e.backup_type == BackupType::Full)
        .next()
        .ok_or_else(|| crate::error::BackupError::RestoreFailed(format!("no full backup found before #{}", up_to_id)))
}

/// Apply deltas in chain from after `after_id` up to `up_to_id`
fn apply_deltas_up_to(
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

    if deltas.is_empty() {
        log::debug!("No deltas to apply");
        return Ok(());
    }

    for delta_entry in &deltas {
        let delta_path = backup_dir.join(&delta_entry.file_name);
        log::debug!("Applying delta #{} ({})", delta_entry.id, delta_entry.file_name);
        incremental_backup::apply_delta_to_file(db_path, &delta_path)?;
    }

    log::info!("Applied {} deltas", deltas.len());
    Ok(())
}

/// Show backup status
pub fn show_status(backup_dir: &Path, manifest: &Manifest, verbose: bool) -> Result<()> {
    println!("Backup Status for: {}", manifest.source_database);
    println!("{}", "=".repeat(50));
    println!("Directory:  {}", backup_dir.display());
    println!("Page size:  {} bytes", manifest.page_size);
    println!("Backups:    {}", manifest.backups.len());

    if manifest.backups.is_empty() {
        println!("\nNo backups yet.");
        return Ok(());
    }

    // Calculate total storage
    let mut total_size = 0u64;
    for entry in &manifest.backups {
        total_size += entry.file_size_bytes;
    }
    println!("Total size: {}", format_bytes(total_size));

    // Print column headers
    if verbose {
        println!(
            "\n{:<6} {:<8} {:<20} {:<30} {:>10}  {:<16}  {}",
            "ID", "Type", "Timestamp", "File", "Size", "Checksum (blake3)", "Pages"
        );
        println!("{}", "-".repeat(120));
    } else {
        println!(
            "\n{:<6} {:<8} {:<20} {:<30} {:>10}  {}",
            "ID", "Type", "Timestamp", "File", "Size", "Pages"
        );
        println!("{}", "-".repeat(95));
    }

    for entry in &manifest.backups {
        let is_latest = Some(entry.id) == manifest.latest().map(|l| l.id);
        let marker = if is_latest { " <=" } else { "" };
        let pages_str = match entry.pages_changed {
            Some(pc) => format!("{} changed", pc),
            None => String::new(),
        };

        if verbose {
            // Show truncated checksum (first 16 chars)
            let cksum_short = if entry.blake3_checksum.len() > 16 {
                format!("{}...", &entry.blake3_checksum[..16])
            } else {
                entry.blake3_checksum.clone()
            };
            println!(
                "{:<6} {:<8} {:<20} {:<30} {:>10}  {:<16}{}{}",
                format!("#{:04}", entry.id),
                format!("{:?}", entry.backup_type),
                entry.timestamp.format("%Y-%m-%d %H:%M:%S").to_string(),
                &entry.file_name,
                format_bytes(entry.file_size_bytes),
                cksum_short,
                marker,
                if !pages_str.is_empty() {
                    format!("  ({})", pages_str)
                } else {
                    String::new()
                }
            );
        } else {
            println!(
                "{:<6} {:<8} {:<20} {:<30} {:>10}{}{}",
                format!("#{:04}", entry.id),
                format!("{:?}", entry.backup_type),
                entry.timestamp.format("%Y-%m-%d %H:%M:%S").to_string(),
                &entry.file_name,
                format_bytes(entry.file_size_bytes),
                marker,
                if !pages_str.is_empty() {
                    format!("  ({})", pages_str)
                } else {
                    String::new()
                }
            );
        }
    }

    if verbose {
        println!("\nDelta chain length: {}", manifest.delta_chain_length());
        println!("Integrity: checksums verified on every load/operation");
    }

    Ok(())
}

/// Verify backup integrity — checks file existence, size, blake3 checksum, and format validity
pub fn verify_backups(backup_dir: &Path, manifest: &Manifest, verify_all: bool) -> Result<()> {
    let entries: Vec<&crate::manifest::BackupEntry> = if verify_all {
        manifest.backups.iter().collect()
    } else {
        manifest
            .latest()
            .map(|e| vec![e])
            .unwrap_or_default()
    };

    if entries.is_empty() {
        println!("No backups to verify.");
        return Ok(());
    }

    println!("Verifying {} backup(s)...", entries.len());

    // Step 1: Use manifest's built-in checksum verification (catches tampering)
    println!("  [1/2] Checking file integrity (size + blake3 checksum)...");
    if let Err(e) = manifest.verify_all_checksums(backup_dir) {
        println!("  FAILED: {}", e);
        return Err(e);
    }
    println!("  All checksums OK.");

    // Step 2: Check internal format validity (SQLite for full, delta parse for deltas)
    println!("  [2/2] Checking internal format validity...");
    let mut all_ok = true;

    for entry in &entries {
        let path = backup_dir.join(&entry.file_name);
        print!("  #{:04} {} ... ", entry.id, entry.file_name);

        if entry.backup_type == BackupType::Full {
            match rusqlite::Connection::open(&path) {
                Ok(conn) => {
                    match integrity::quick_check(&conn) {
                        Ok(()) => println!("OK (sqlite valid)"),
                        Err(e) => {
                            println!("INTEGRITY FAIL ({})", e);
                            all_ok = false;
                        }
                    }
                }
                Err(e) => {
                    println!("NOT VALID SQLITE ({})", e);
                    all_ok = false;
                }
            }
        } else {
            match std::fs::read(&path) {
                Ok(data) => {
                    let file_name = entry.file_name.as_str();
                    match crate::delta::parse_delta(&data, file_name) {
                        Ok((header, pages)) => {
                            if header.changed_page_count as usize != pages.len() {
                                println!("PAGE COUNT MISMATCH");
                                all_ok = false;
                            } else {
                                println!("OK ({} pages, checksum={})", pages.len(), &entry.blake3_checksum[..16]);
                            }
                        }
                        Err(e) => {
                            println!("CORRUPT ({})", e);
                            all_ok = false;
                        }
                    }
                }
                Err(e) => {
                    println!("READ ERROR ({})", e);
                    all_ok = false;
                }
            }
        }
    }

    if all_ok {
        println!("\nAll backups verified OK — no tampering detected.");
    } else {
        println!("\nSome backups have issues!");
        return Err(crate::error::BackupError::IntegrityViolation(
            "verification failed".into(),
        ));
    }

    Ok(())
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
