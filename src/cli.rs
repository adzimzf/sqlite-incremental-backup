use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(name = "sqlite-backup")]
#[command(about = "Production-ready SQLite incremental backup tool")]
pub struct Cli {
    /// Path to SQLite database file (or its -backup directory)
    #[arg(value_name = "SQLITE_FILE_OR_BACKUP_DIR")]
    pub database_path: std::path::PathBuf,

    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Verbose output (-v, -vv, -vvv)
    #[arg(short, long, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Maximum number of deltas between full backups (default: 10)
    #[arg(long, default_value = "10")]
    pub max_delta_chain: u32,

    /// Zstd compression level for deltas (1-21, default: 3)
    #[arg(long, default_value = "3")]
    pub compression_level: u32,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Create an incremental backup (default if no subcommand)
    Backup,

    /// Restore database from backups
    Restore {
        /// Restore to specific backup ID (latest if not specified)
        #[arg(long)]
        target_id: Option<u64>,

        /// Output path for restored database
        #[arg(short, long)]
        output: Option<std::path::PathBuf>,

        /// Use this path as the backup directory directly (instead of deriving from db file)
        #[arg(short, long)]
        from_dir: Option<std::path::PathBuf>,
    },

    /// Show backup history and status
    Status {
        /// Show detailed information
        #[arg(long)]
        verbose: bool,

        /// Use this path as the backup directory directly (instead of deriving from db file)
        #[arg(short, long)]
        from_dir: Option<std::path::PathBuf>,
    },

    /// Verify backup integrity
    Verify {
        /// Verify all backups, not just latest
        #[arg(long)]
        all: bool,

        /// Use this path as the backup directory directly (instead of deriving from db file)
        #[arg(short, long)]
        from_dir: Option<std::path::PathBuf>,
    },
}
