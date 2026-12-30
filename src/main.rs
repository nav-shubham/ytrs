use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

mod db;
mod doctor;
mod home;
mod queue;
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
    /// Add a video or playlist to the queue
    Add {
        /// YouTube video or playlist URL
        url: String,
        /// Desired quality: 1080, 720, or audio
        #[arg(short = 'q', long = "quality")]
        quality: Option<String>,
        /// Treat a URL containing both v= and list= as a playlist
        #[arg(long)]
        playlist: bool,
    },
    /// Process queued downloads one at a time
    Run,
    /// Add and immediately download just this link
    Get {
        /// YouTube video URL
        url: String,
        /// Desired quality: 1080, 720, or audio
        #[arg(short = 'q', long = "quality")]
        quality: Option<String>,
    },
    /// List queue items
    List {
        /// Filter by status: queued, downloading, done, or failed
        #[arg(long)]
        status: Option<String>,
    },
    /// Re-queue a failed/interrupted item by id, or all failed items
    Retry {
        /// Queue item ID to retry
        id: Option<i64>,
        /// Re-queue all failed items
        #[arg(long)]
        failed: bool,
    },
    /// Remove a queue entry from the database (keeps any downloaded file)
    Remove {
        /// Queue item ID to remove
        id: i64,
    },
    /// Update yt-dlp using `yt-dlp -U` and print the new version
    Update,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init { folder } => cmd_init(folder),
        Commands::Doctor => doctor::run_doctor(),
        Commands::Info { url } => cmd_info(&url),
        Commands::Add {
            url,
            quality,
            playlist,
        } => cmd_add(&url, quality.as_deref(), playlist),
        Commands::Run => cmd_run(),
        Commands::Get { url, quality } => cmd_get(&url, quality.as_deref()),
        Commands::List { status } => cmd_list(status.as_deref()),
        Commands::Retry { id, failed } => cmd_retry(id, failed),
        Commands::Remove { id } => cmd_remove(id),
        Commands::Update => cmd_update(),
    }
}

fn install_ctrlc_flag() -> Result<Arc<AtomicBool>> {
    let interrupted = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&interrupted);
    ctrlc::set_handler(move || {
        flag.store(true, Ordering::SeqCst);
    })
    .context("failed to install Ctrl+C handler")?;
    Ok(interrupted)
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

fn cmd_add(url: &str, quality_arg: Option<&str>, playlist: bool) -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;
    let ffmpeg = doctor::resolve_tool(&local_cfg.tools, "ffmpeg");

    let quality_str = quality_arg.unwrap_or(&h.config.default_quality);
    let quality = ytdlp::Quality::parse(quality_str)?;

    queue::add_url(&conn, &yt_dlp, ffmpeg.as_deref(), url, quality, playlist)?;
    Ok(())
}

fn cmd_run() -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;
    let ffmpeg = doctor::resolve_tool(&local_cfg.tools, "ffmpeg");
    let interrupted = install_ctrlc_flag()?;

    queue::run_queue(&h, &conn, &yt_dlp, ffmpeg.as_deref(), &interrupted)
}

fn cmd_get(url: &str, quality_arg: Option<&str>) -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;
    let ffmpeg = doctor::resolve_tool(&local_cfg.tools, "ffmpeg");
    let interrupted = install_ctrlc_flag()?;

    let quality_str = quality_arg.unwrap_or(&h.config.default_quality);
    let quality = ytdlp::Quality::parse(quality_str)?;

    let ids = queue::add_url(&conn, &yt_dlp, ffmpeg.as_deref(), url, quality, false)?;
    let item_id = ids
        .first()
        .copied()
        .ok_or_else(|| anyhow!("no downloadable video found for URL"))?;

    queue::run_single_item(&h, &conn, &yt_dlp, ffmpeg.as_deref(), item_id, &interrupted)
}

fn cmd_list(status: Option<&str>) -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;
    if let Some(s) = status {
        if !matches!(s, "queued" | "downloading" | "done" | "failed") {
            anyhow::bail!("invalid status '{s}'; expected queued, downloading, done, or failed");
        }
    }
    let items = db::list_items(&conn, status)?;
    queue::print_items(&items);
    Ok(())
}

fn cmd_retry(id: Option<i64>, failed: bool) -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;

    match (id, failed) {
        (Some(item_id), false) => {
            let item = db::get_item(&conn, item_id)?
                .ok_or_else(|| anyhow!("queue item #{item_id} not found"))?;
            if db::retry_item(&conn, item_id)? {
                println!("Re-queued [#{item_id}] {}", item.title);
            } else {
                println!(
                    "Item [#{item_id}] is already '{}' — nothing to retry.",
                    item.status
                );
            }
            Ok(())
        }
        (None, true) => {
            let count = db::retry_all_failed(&conn)?;
            println!("Re-queued {count} failed item(s).");
            Ok(())
        }
        (Some(_), true) => Err(anyhow!("specify either an item ID or --failed, not both")),
        (None, false) => Err(anyhow!("specify an item ID or --failed")),
    }
}

fn cmd_remove(id: i64) -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;

    match db::remove_item(&conn, id)? {
        Some(item) => {
            println!("Removed [#{id}] {} from queue.", item.title);
            if let Some(fp) = item.file_path {
                println!("Kept file on disk: {fp}");
            }
            Ok(())
        }
        None => Err(anyhow!("queue item #{id} not found")),
    }
}

fn cmd_update() -> Result<()> {
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;

    if doctor::looks_like_system_ytdlp(&yt_dlp) {
        println!(
            "warn: {} looks like a system package; self-update requires the standalone binary.",
            yt_dlp.display()
        );
    }

    println!("Updating {} ...", yt_dlp.display());
    let status = Command::new(&yt_dlp)
        .arg("-U")
        .status()
        .with_context(|| format!("failed to run {} -U", yt_dlp.display()))?;

    if !status.success() {
        return Err(anyhow!("yt-dlp -U exited with {status}"));
    }

    let ver_out = Command::new(&yt_dlp)
        .arg("--version")
        .output()
        .with_context(|| format!("failed to query {} --version", yt_dlp.display()))?;
    let ver = String::from_utf8_lossy(&ver_out.stdout).trim().to_string();
    println!("yt-dlp version: {ver}");
    Ok(())
}
