use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

mod db;
mod doctor;
mod home;
mod ytdlp;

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
    /// Show video title, duration, available qualities, and approximate size
    Info {
        /// YouTube video URL
        url: String,
    },
    /// Download a single video (queued integration arrives in Step 3)
    Get {
        /// YouTube video URL
        url: String,
        /// Desired quality: 1080, 720, or audio
        #[arg(short = 'q', long = "quality")]
        quality: Option<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init { folder } => cmd_init(folder),
        Commands::Doctor => doctor::run_doctor(),
        Commands::Info { url } => cmd_info(&url),
        Commands::Get { url, quality } => cmd_get(&url, quality.as_deref()),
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

fn cmd_info(url: &str) -> Result<()> {
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;
    let ffmpeg = doctor::resolve_tool(&local_cfg.tools, "ffmpeg");

    let info = ytdlp::fetch_info(&yt_dlp, ffmpeg.as_deref(), url)?;
    println!("{}", ytdlp::format_info(&info));
    Ok(())
}

fn cmd_get(url: &str, quality_arg: Option<&str>) -> Result<()> {
    let h = home::load_home()?;
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;
    let ffmpeg = doctor::resolve_tool(&local_cfg.tools, "ffmpeg");

    let quality_str = quality_arg.unwrap_or(&h.config.default_quality);
    let quality = ytdlp::Quality::parse(quality_str)?;

    let interrupted = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&interrupted);
    ctrlc::set_handler(move || {
        flag.store(true, Ordering::SeqCst);
    })
    .context("failed to install Ctrl+C handler")?;

    let target_dir = h.downloads_dir();
    let partial_dir = h.partial_dir();
    std::fs::create_dir_all(&target_dir)
        .with_context(|| format!("failed to create {}", target_dir.display()))?;
    std::fs::create_dir_all(&partial_dir)
        .with_context(|| format!("failed to create {}", partial_dir.display()))?;

    println!(
        "Downloading ({}) to {}",
        quality.as_str(),
        target_dir.display()
    );
    let req = ytdlp::DownloadRequest {
        yt_dlp: &yt_dlp,
        ffmpeg: ffmpeg.as_deref(),
        url,
        quality,
        concurrent_fragments: h.config.concurrent_fragments,
        target_dir: &target_dir,
        partial_dir: &partial_dir,
    };

    match ytdlp::run_download(&req, &interrupted)? {
        ytdlp::DownloadOutcome::Done { filepath } => {
            let rel = home::to_relative_db_path(&h.root, &filepath)
                .unwrap_or_else(|_| filepath.display().to_string());
            println!("Done: {rel}");
            Ok(())
        }
        ytdlp::DownloadOutcome::Interrupted => {
            println!("Interrupted; exiting cleanly.");
            Ok(())
        }
        ytdlp::DownloadOutcome::Failed { stderr_tail, code } => {
            let exit_desc = code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".to_string());
            if stderr_tail.is_empty() {
                anyhow::bail!("yt-dlp failed (exit {exit_desc})");
            } else {
                anyhow::bail!("yt-dlp failed (exit {exit_desc}):\n{stderr_tail}");
            }
        }
    }
}
