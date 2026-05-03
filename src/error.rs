use thiserror::Error;

#[derive(Error, Debug)]
pub enum BackupError {
    #[error("Database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("Compression error: {0}")]
    Compression(String),

    #[error("Integrity check failed: {0}")]
    IntegrityViolation(String),

    #[error("Lock acquisition failed: {0}")]
    LockFailed(String),

    #[error("Invalid manifest: {0}")]
    InvalidManifest(String),

    #[error("Corrupt delta file: {file} - {reason}")]
    CorruptDelta { file: String, reason: String },

    #[error("No previous backup found - cannot create incremental")]
    NoPreviousBackup,

    #[error("Page size mismatch: expected {expected}, got {actual}")]
    PageSizeMismatch {
        expected: u32,
        actual: u32,
    },

    #[error("Source database not found: {0}")]
    SourceNotFound(std::path::PathBuf),

    #[error("Backup directory creation failed: {0}")]
    BackupDirCreationFailed(std::path::PathBuf),

    #[error("Restore failed: {0}")]
    RestoreFailed(String),
}

pub type Result<T> = std::result::Result<T, BackupError>;
