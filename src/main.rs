use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

mod cookies;
mod db;
mod disk;
mod doctor;
mod errors;
mod home;
mod queue;
mod telegram;
mod transcript;
mod update;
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
        /// Use imported local cookies.txt for this request
        #[arg(long)]
        cookies: bool,
    },
    /// Add a video, playlist, or file of URLs to the queue
    Add {
        /// YouTube video or playlist URL
        url: Option<String>,
        /// Text file containing one URL per line (# comments and blank lines ignored)
        #[arg(long)]
        file: Option<PathBuf>,
        /// Comma-separated outputs: video,audio,subs,transcript
        #[arg(long = "get", default_value = "video")]
        get_outputs: String,
        /// Video height: 1080 or 720 (ignored when video output is not requested)
        #[arg(short = 'q', long = "quality")]
        quality: Option<String>,
        /// Preferred subtitle/transcript language code
        #[arg(long)]
        lang: Option<String>,
        /// Keep SponsorBlock sponsor segments for this item
        #[arg(long)]
        keep_sponsors: bool,
        /// Use imported local cookies.txt for this item
        #[arg(long)]
        cookies: bool,
        /// Treat a URL containing both v= and list= as a playlist
        #[arg(long)]
        playlist: bool,
    },
    /// Process queued downloads one at a time
    Run {
        /// Ignore daily_quota from config.toml for this run
        #[arg(long)]
        ignore_quota: bool,
    },
    /// Add and immediately download just this link (ignores daily quota, counts toward it)
    Get {
        /// YouTube video URL
        url: String,
        /// Comma-separated outputs: video,audio,subs,transcript
        #[arg(long = "get", default_value = "video")]
        get_outputs: String,
        /// Video height: 1080 or 720
        #[arg(short = 'q', long = "quality")]
        quality: Option<String>,
        /// Preferred subtitle/transcript language code
        #[arg(long)]
        lang: Option<String>,
        /// Keep SponsorBlock sponsor segments for this item
        #[arg(long)]
        keep_sponsors: bool,
        /// Use imported local cookies.txt for this item
        #[arg(long)]
        cookies: bool,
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
        /// Enable imported local cookies.txt when retrying
        #[arg(long)]
        cookies: bool,
    },
    /// Remove a queue entry from the database (keeps downloaded files)
    Remove {
        /// Queue item ID to remove
        id: i64,
    },
    /// Update yt-dlp, Deno, and ytrs (or check versions / roll back yt-dlp)
    Update {
        /// Show installed and latest versions only
        #[arg(long)]
        check: bool,
        /// Restore the previous yt-dlp version (pauses auto-repair until next manual update)
        #[arg(long)]
        rollback: bool,
        /// yt-dlp update channel: stable or nightly
        #[arg(long)]
        channel: Option<String>,
    },
    /// Manage per-OS local youtube.com cookies
    Cookies {
        #[command(subcommand)]
        action: CookiesCommand,
    },
    /// Manage per-OS Telegram notifications
    Telegram {
        #[command(subcommand)]
        action: TelegramCommand,
    },
}

#[derive(Subcommand, Debug)]
enum CookiesCommand {
    /// Import and filter a Netscape cookies.txt export (keeps only youtube.com)
    Import {
        /// Path to exported cookies.txt file
        file: PathBuf,
    },
    /// Show whether local cookies are imported
    Status,
    /// Delete local cookies.txt
    Remove,
}

#[derive(Subcommand, Debug)]
enum TelegramCommand {
    /// Save bot token and chat ID into local config (0600 on Linux)
    Setup,
    /// Send a test Telegram notification
    Test,
    /// Disable Telegram notifications
    Off,
}

fn main() -> ExitCode {
    if let Err(err) = run() {
        if let Some(disk_err) = err.downcast_ref::<disk::DiskFullExit>() {
            eprintln!("Error: {disk_err}");
            return ExitCode::from(disk::DISK_FULL_EXIT_CODE as u8);
        }
        eprintln!("Error: {err:?}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init { folder } => cmd_init(folder),
        Commands::Doctor => doctor::run_doctor(),
        Commands::Info { url, cookies } => cmd_info(&url, cookies),
        Commands::Add {
            url,
            file,
            get_outputs,
            quality,
            lang,
            keep_sponsors,
            cookies,
            playlist,
        } => cmd_add(
            url.as_deref(),
            file.as_deref(),
            &get_outputs,
            quality.as_deref(),
            lang.as_deref(),
            keep_sponsors,
            cookies,
            playlist,
        ),
        Commands::Run { ignore_quota } => cmd_run(ignore_quota),
        Commands::Get {
            url,
            get_outputs,
            quality,
            lang,
            keep_sponsors,
            cookies,
        } => cmd_get(
            &url,
            &get_outputs,
            quality.as_deref(),
            lang.as_deref(),
            keep_sponsors,
            cookies,
        ),
        Commands::List { status } => cmd_list(status.as_deref()),
        Commands::Retry {
            id,
            failed,
            cookies,
        } => cmd_retry(id, failed, cookies),
        Commands::Remove { id } => cmd_remove(id),
        Commands::Update {
            check,
            rollback,
            channel,
        } => update::run_update(update::UpdateOptions {
            check_only: check,
            rollback,
            channel,
        }),
        Commands::Cookies { action } => match action {
            CookiesCommand::Import { file } => cookies::import_cookies(&file),
            CookiesCommand::Status => cookies::show_status(),
            CookiesCommand::Remove => cookies::remove_cookies(),
        },
        Commands::Telegram { action } => match action {
            TelegramCommand::Setup => telegram::setup(),
            TelegramCommand::Test => telegram::send_test(),
            TelegramCommand::Off => telegram::turn_off(),
        },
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

    let mut local = home::load_local_config().unwrap_or_default();
    local.home = Some(home.root.clone());
    let detected = doctor::populate_tool_overrides(&mut local.tools);
    let local_cfg = home::save_local_config(&local)?;

    println!("Home initialized: {}", home.root.display());
    println!("  config.toml : {}", home.config_path().display());
    println!("  ytrs.db     : {}", home.db_path().display());
    println!("  downloads/  : {}", home.downloads_dir().display());
    println!("  .partial/   : {}", home.partial_dir().display());
    println!("Local config  : {}", local_cfg.display());
    println!("Saved tool paths:");
    for (label, path_opt) in detected {
        match path_opt {
            Some(p) => println!("  {label:<8}: {}", p.display()),
            None => println!("  {label:<8}: not found"),
        }
    }
    Ok(())
}

fn cmd_info(url: &str, use_cookies: bool) -> Result<()> {
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;
    let ffmpeg = doctor::resolve_tool(&local_cfg.tools, "ffmpeg");
    let ck = if use_cookies {
        Some(cookies::require_cookies_path()?)
    } else {
        None
    };

    let info = ytdlp::fetch_info(&yt_dlp, ffmpeg.as_deref(), ck.as_deref(), url)?;
    println!("{}", ytdlp::format_info(&info));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_add(
    url: Option<&str>,
    file: Option<&std::path::Path>,
    get_outputs: &str,
    quality_arg: Option<&str>,
    lang: Option<&str>,
    keep_sponsors: bool,
    use_cookies: bool,
    playlist: bool,
) -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;
    let ffmpeg = doctor::resolve_tool(&local_cfg.tools, "ffmpeg");

    let outputs = ytdlp::OutputSet::parse(get_outputs)?;
    let quality = if outputs.video {
        let q_str = quality_arg.unwrap_or(&h.config.default_quality);
        ytdlp::parse_video_quality(q_str)?
    } else {
        0
    };

    let opts = queue::AddOptions {
        outputs: &outputs,
        quality,
        lang,
        keep_sponsors,
        use_cookies,
        playlist_flag: playlist,
    };

    match (url, file) {
        (Some(u), None) => {
            queue::add_url(&conn, &yt_dlp, ffmpeg.as_deref(), u, &opts)?;
            Ok(())
        }
        (None, Some(path)) => {
            let content = fs::read_to_string(path)
                .with_context(|| format!("failed to read URL file {}", path.display()))?;
            let mut ok_count = 0usize;
            let mut err_count = 0usize;
            for (idx, line) in content.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                match queue::add_url(&conn, &yt_dlp, ffmpeg.as_deref(), trimmed, &opts) {
                    Ok(_) => ok_count += 1,
                    Err(err) => {
                        err_count += 1;
                        eprintln!("Line {} failed ({trimmed}): {err}", idx + 1);
                    }
                }
            }
            println!("File import done: {ok_count} processed, {err_count} error(s).");
            Ok(())
        }
        (Some(_), Some(_)) => Err(anyhow!("specify either a URL or --file, not both")),
        (None, None) => Err(anyhow!("specify a URL or --file <links.txt>")),
    }
}

fn cmd_run(ignore_quota: bool) -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;
    let ffmpeg = doctor::resolve_tool(&local_cfg.tools, "ffmpeg");
    let interrupted = install_ctrlc_flag()?;

    queue::run_queue(
        &h,
        &conn,
        &yt_dlp,
        ffmpeg.as_deref(),
        local_cfg.telegram.as_ref(),
        ignore_quota,
        &interrupted,
    )
}

fn cmd_get(
    url: &str,
    get_outputs: &str,
    quality_arg: Option<&str>,
    lang: Option<&str>,
    keep_sponsors: bool,
    use_cookies: bool,
) -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;
    let local_cfg = home::load_local_config().unwrap_or_default();
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;
    let ffmpeg = doctor::resolve_tool(&local_cfg.tools, "ffmpeg");
    let interrupted = install_ctrlc_flag()?;

    let outputs = ytdlp::OutputSet::parse(get_outputs)?;
    let quality = if outputs.video {
        let q_str = quality_arg.unwrap_or(&h.config.default_quality);
        ytdlp::parse_video_quality(q_str)?
    } else {
        0
    };

    let opts = queue::AddOptions {
        outputs: &outputs,
        quality,
        lang,
        keep_sponsors,
        use_cookies,
        playlist_flag: false,
    };

    let ids = queue::add_url(&conn, &yt_dlp, ffmpeg.as_deref(), url, &opts)?;
    let item_id = ids
        .first()
        .copied()
        .ok_or_else(|| anyhow!("no downloadable video found for URL"))?;

    queue::run_single_item(
        &h,
        &conn,
        &yt_dlp,
        ffmpeg.as_deref(),
        local_cfg.telegram.as_ref(),
        item_id,
        &interrupted,
    )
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
    queue::print_items(&conn, &items)
}

fn cmd_retry(id: Option<i64>, failed: bool, use_cookies: bool) -> Result<()> {
    let h = home::load_home()?;
    let conn = db::init_db(&h.db_path())?;
    if use_cookies {
        let _ = cookies::require_cookies_path()?;
    }

    match (id, failed) {
        (Some(item_id), false) => {
            let item = db::get_item(&conn, item_id)?
                .ok_or_else(|| anyhow!("queue item #{item_id} not found"))?;
            if db::retry_item(&conn, item_id, use_cookies)? {
                let ck_note = if use_cookies {
                    " (cookies enabled)"
                } else {
                    ""
                };
                println!("Re-queued [#{item_id}] {}{ck_note}", item.title);
            } else {
                println!(
                    "Item [#{item_id}] is already '{}' — nothing to retry.",
                    item.status
                );
            }
            Ok(())
        }
        (None, true) => {
            let count = db::retry_all_failed(&conn, use_cookies)?;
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
        Some((item, files)) => {
            println!("Removed [#{id}] {} from queue.", item.title);
            for f in files {
                if f.path != queue::NO_CAPTIONS_MARKER {
                    println!("Kept file on disk ({}): {}", f.kind, f.path);
                }
            }
            Ok(())
        }
        None => Err(anyhow!("queue item #{id} not found")),
    }
}
