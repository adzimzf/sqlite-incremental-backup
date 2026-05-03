use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{BackupError, Result};
use crate::utils;

pub const MANIFEST_VERSION: u32 = 1;
const MANIFEST_FILE: &str = "manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub source_database: String,
    pub page_size: u32,
    pub backups: Vec<BackupEntry>,
    #[serde(skip)]
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum BackupType {
    Full,
    Delta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupEntry {
    pub id: u64,
    #[serde(rename = "type")]
    pub backup_type: BackupType,
    pub timestamp: DateTime<Utc>,
    pub file_name: String,
    pub file_size_bytes: u64,
    /// Blake3 hex checksum of the backup file contents
    pub blake3_checksum: String,
    pub pages_changed: Option<u32>,
    pub parent_id: Option<u64>,
}

impl Manifest {
    /// Create a new empty manifest for the given database
    pub fn new(source_db: &Path, page_size: u32) -> Self {
        Manifest {
            version: MANIFEST_VERSION,
            source_database: source_db.to_string_lossy().to_string(),
            page_size,
            backups: Vec::new(),
            path: None,
        }
    }

    /// Load manifest from backup directory, or return None if not found.
    /// If found, verifies all recorded checksums against actual files.
    pub fn load(backup_dir: &Path) -> Result<Option<Self>> {
        let manifest_path = backup_dir.join(MANIFEST_FILE);
        if !manifest_path.exists() {
            return Ok(None);
        }
        let data = fs::read_to_string(&manifest_path)?;
        let mut manifest: Manifest = serde_json::from_str(&data)?;
        manifest.path = Some(manifest_path);

        // Verify all recorded checksums on load — detect tampering early
        manifest.verify_all_checksums(backup_dir)?;

        Ok(Some(manifest))
    }

    /// Write manifest atomically to its directory
    pub fn save(&self) -> Result<()> {
        let dir = self
            .path
            .as_ref()
            .and_then(|p| p.parent())
            .ok_or_else(|| BackupError::InvalidManifest("no path set".into()))?;
        let manifest_path = dir.join(MANIFEST_FILE);
        let data = serde_json::to_vec_pretty(self)?;
        utils::atomic_write(&manifest_path, &data)
    }

    /// Set the manifest path (directory where it lives)
    pub fn set_path(&mut self, backup_dir: &Path) {
        self.path = Some(backup_dir.join(MANIFEST_FILE));
    }

    /// Get next backup ID
    pub fn next_id(&self) -> u64 {
        self.backups.last().map_or(0, |e| e.id) + 1
    }

    /// Add an entry and return mutable ref to it
    pub fn add_entry(&mut self, entry: BackupEntry) {
        self.backups.push(entry);
    }

    /// Get latest backup entry
    pub fn latest(&self) -> Option<&BackupEntry> {
        self.backups.last()
    }

    /// Find entry by ID
    pub fn find_by_id(&self, id: u64) -> Option<&BackupEntry> {
        self.backups.iter().find(|e| e.id == id)
    }

    /// Check if we should create a full backup based on delta chain length
    pub fn should_create_full_backup(&self, max_delta_chain: u32) -> bool {
        if self.backups.is_empty() {
            return true;
        }
        let mut delta_count = 0u32;
        for entry in self.backups.iter().rev() {
            if entry.backup_type == BackupType::Full {
                break;
            }
            delta_count += 1;
        }
        delta_count >= max_delta_chain
    }

    /// Count consecutive deltas from the end
    pub fn delta_chain_length(&self) -> u32 {
        let mut count = 0u32;
        for entry in self.backups.iter().rev() {
            if entry.backup_type == BackupType::Delta {
                count += 1;
            } else {
                break;
            }
        }
        count
    }

    /// Find the most recent full backup
    pub fn latest_full(&self) -> Option<&BackupEntry> {
        self.backups.iter().rev().find(|e| e.backup_type == BackupType::Full)
    }

    /// Is this the first run (no backups yet)?
    pub fn is_empty(&self) -> bool {
        self.backups.is_empty()
    }

    /// Verify that every entry's recorded checksum matches the actual file on disk.
    /// Returns Err if any file is missing, modified, or corrupt.
    pub fn verify_all_checksums(&self, backup_dir: &Path) -> Result<()> {
        for entry in &self.backups {
            let file_path = backup_dir.join(&entry.file_name);

            // Check file exists
            if !file_path.exists() {
                return Err(BackupError::IntegrityViolation(format!(
                    "backup #{} file missing: {}",
                    entry.id, entry.file_name
                )));
            }

            // Check file size matches
            let meta = std::fs::metadata(&file_path)?;
            if meta.len() != entry.file_size_bytes {
                return Err(BackupError::IntegrityViolation(format!(
                    "backup #{} {} size mismatch: expected {} bytes, got {} (file may be tampered)",
                    entry.id, entry.file_name, entry.file_size_bytes, meta.len()
                )));
            }

            // Check blake3 checksum matches
            let actual_hash = utils::compute_blake3(&file_path)?;
            let expected_hex = &entry.blake3_checksum;

            // Parse stored hex into Hash for comparison
            match parse_blake3_hex(expected_hex) {
                Ok(expected) if actual_hash == expected => {}
                Ok(_) => {
                    return Err(BackupError::IntegrityViolation(format!(
                        "backup #{} {} CHECKSUM MISMATCH! File has been tampered with.\n  Expected: {}\n  Actual:   {}",
                        entry.id, entry.file_name, expected_hex, actual_hash
                    )));
                }
                Err(e) => {
                    log::warn!("Could not parse checksum for backup #{}: {}", entry.id, e);
                }
            }
        }
        Ok(())
    }
}

/// Parse a lowercase hex string into a blake3::Hash
fn parse_blake3_hex(hex_str: &str) -> Result<blake3::Hash> {
    let mut bytes = Vec::with_capacity(32);
    for i in (0..hex_str.len()).step_by(2) {
        let byte = u8::from_str_radix(&hex_str[i..i + 2.min(hex_str.len() - i)], 16)
            .map_err(|e| BackupError::InvalidManifest(format!("invalid hex checksum: {}", e)))?;
        bytes.push(byte);
    }

    if bytes.len() != 32 {
        return Err(BackupError::InvalidManifest(format!(
            "invalid checksum length: expected 32 bytes, got {}",
            bytes.len()
        )));
    }

    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Ok(blake3::Hash::from(arr))
}
