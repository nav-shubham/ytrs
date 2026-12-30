use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

mod db;
mod doctor;
mod home;

#[derive(Parser, Debug)]
#[command(name = "ytrs", version, about = "CLI YouTube download queue manager")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Create or attach the shared home folder
    Init {
        /// Path to the shared home folder (e.g. on your shared NTFS drive)
        folder: PathBuf,
    },
    /// Check external tools, versions, and home folder writability
    Doctor,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init { folder } => cmd_init(folder),
        Commands::Doctor => doctor::run_doctor(),
    }
}

fn cmd_init(folder: PathBuf) -> Result<()> {
    let home = home::init_home(&folder)
        .with_context(|| format!("failed to initialize home at {}", folder.display()))?;
    let local_cfg = home::local_config_path()?;

    println!("Home initialized: {}", home.root.display());
    println!("  config.toml : {}", home.config_path().display());
    println!("  ytrs.db     : {}", home.db_path().display());
    println!("  downloads/  : {}", home.downloads_dir().display());
    println!("  .partial/   : {}", home.partial_dir().display());
    println!("Local pointer : {}", local_cfg.display());
    Ok(())
}
