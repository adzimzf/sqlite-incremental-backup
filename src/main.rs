use clap::Parser;
use sqlite_backup::cli::Cli;

fn main() {
    let cli = Cli::parse();

    // Setup logging based on verbosity
    let log_level = match cli.verbose {
        0 => log::LevelFilter::Warn,
        1 => log::LevelFilter::Info,
        2 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    env_logger::Builder::new()
        .filter_level(log_level)
        .init();

    if let Err(e) = run(&cli) {
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }
}

/// Resolve backup directory: use --from-dir if given, otherwise derive from db path
fn resolve_backup_dir(cli: &Cli, from_dir: Option<&std::path::PathBuf>) -> sqlite_backup::error::Result<std::path::PathBuf> {
    if let Some(dir) = from_dir {
        Ok(dir.clone())
    } else {
        let db_path = sqlite_backup::utils::absolute_path(&cli.database_path)?;
        Ok(sqlite_backup::utils::backup_dir_path(&db_path))
    }
}

fn run(cli: &Cli) -> sqlite_backup::error::Result<()> {
    match &cli.command {
        None | Some(sqlite_backup::cli::Commands::Backup) => {
            let result = sqlite_backup::backup_engine::run_backup(cli)?;
            if !result.file_name.is_empty() && result.backup_type != "none" {
                println!("\n{}", result);
            } else if result.backup_type == "none" {
                println!("No changes since last backup.");
            }
            Ok(())
        }
        Some(sqlite_backup::cli::Commands::Restore { target_id, output, from_dir }) => {
            let backup_dir = resolve_backup_dir(cli, from_dir.as_ref())?;
            let manifest = sqlite_backup::manifest::Manifest::load(&backup_dir)?
                .ok_or_else(|| sqlite_backup::error::BackupError::RestoreFailed(
                    format!("no backups found at {}", backup_dir.display())
                ))?;
            let restored = sqlite_backup::restore::restore(
                &backup_dir,
                &manifest,
                *target_id,
                output.clone(),
            )?;
            println!("\nRestored database: {}", restored.display());
            Ok(())
        }
        Some(sqlite_backup::cli::Commands::Status { verbose, from_dir }) => {
            let backup_dir = resolve_backup_dir(cli, from_dir.as_ref())?;
            let manifest = match sqlite_backup::manifest::Manifest::load(&backup_dir)? {
                Some(m) => m,
                None => {
                    println!("No backups found at {}", backup_dir.display());
                    return Ok(());
                }
            };
            sqlite_backup::restore::show_status(&backup_dir, &manifest, *verbose)
        }
        Some(sqlite_backup::cli::Commands::Verify { all, from_dir }) => {
            let backup_dir = resolve_backup_dir(cli, from_dir.as_ref())?;
            let manifest = sqlite_backup::manifest::Manifest::load(&backup_dir)?
                .ok_or_else(|| sqlite_backup::error::BackupError::RestoreFailed(
                    format!("no backups found at {}", backup_dir.display())
                ))?;
            sqlite_backup::restore::verify_backups(&backup_dir, &manifest, *all)
        }
    }
}
