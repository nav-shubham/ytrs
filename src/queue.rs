use anyhow::{anyhow, Context, Result};
use rusqlite::Connection;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::cookies;
use crate::db::{self, InsertResult, Item, ItemFile, NewItem};
use crate::home::{self, Home, TelegramConfig};
use crate::telegram;
use crate::transcript;
use crate::ytdlp::{
    self, DownloadMode, DownloadOutcome, DownloadRequest, MetadataResult, OutputSet,
};

pub const LOCK_FILE: &str = ".ytrs.lock";
pub const MAX_ATTEMPTS: i64 = 3;
pub const NO_CAPTIONS_MARKER: &str = "no captions";

/// Holds the OS-level exclusive lock file so only one downloader runs at a time.
pub struct RunLock {
    _file: File,
}

pub fn acquire_lock(home: &Home) -> Result<RunLock> {
    let lock_path = home.root.join(LOCK_FILE);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("failed to open lock file {}", lock_path.display()))?;

    match file.try_lock() {
        Ok(()) => Ok(RunLock { _file: file }),
        Err(TryLockError::WouldBlock) => Err(anyhow!(
            "another ytrs download is already running (lock: {})",
            lock_path.display()
        )),
        Err(TryLockError::Error(err)) => Err(err).context("failed to acquire OS file lock"),
    }
}

pub struct AddOptions<'a> {
    pub outputs: &'a OutputSet,
    pub quality: i64,
    pub lang: Option<&'a str>,
    pub keep_sponsors: bool,
    pub use_cookies: bool,
    pub playlist_flag: bool,
}

/// Adds a single video or playlist URL to the queue database.
pub fn add_url(
    conn: &Connection,
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    url: &str,
    opts: &AddOptions<'_>,
) -> Result<Vec<i64>> {
    let cookies_path = if opts.use_cookies {
        Some(cookies::require_cookies_path()?)
    } else {
        None
    };

    let meta = ytdlp::fetch_flat_metadata(
        yt_dlp,
        ffmpeg,
        cookies_path.as_deref(),
        url,
        opts.playlist_flag,
    )?;
    let outputs_str = opts.outputs.to_canonical_string();
    let mut ids = Vec::new();
    let mut added = 0usize;
    let mut skipped_dup = 0usize;

    match meta {
        MetadataResult::Single(entry) => {
            let new_item = NewItem {
                video_id: &entry.video_id,
                url: &entry.url,
                title: &entry.title,
                playlist: None,
                outputs: &outputs_str,
                quality: opts.quality,
                lang: opts.lang,
                keep_sponsors: opts.keep_sponsors,
                use_cookies: opts.use_cookies,
            };
            match db::insert_item(conn, &new_item)? {
                InsertResult::Added(id) => {
                    println!(
                        "Added [#{id}] ({outputs_str}, q={}) {}",
                        opts.quality, entry.title
                    );
                    ids.push(id);
                }
                InsertResult::Duplicate { id, status } => {
                    println!(
                        "Skipped [#{id}] (already {status}, {outputs_str}, q={}) {}",
                        opts.quality, entry.title
                    );
                    ids.push(id);
                }
            }
        }
        MetadataResult::Playlist {
            title,
            entries,
            skipped_unavailable,
        } => {
            let folder_name = home::sanitize_folder_name(&title);
            println!("Playlist: {title} -> downloads/{folder_name}/");
            for entry in entries {
                let new_item = NewItem {
                    video_id: &entry.video_id,
                    url: &entry.url,
                    title: &entry.title,
                    playlist: Some(&folder_name),
                    outputs: &outputs_str,
                    quality: opts.quality,
                    lang: opts.lang,
                    keep_sponsors: opts.keep_sponsors,
                    use_cookies: opts.use_cookies,
                };
                match db::insert_item(conn, &new_item)? {
                    InsertResult::Added(id) => {
                        added += 1;
                        ids.push(id);
                    }
                    InsertResult::Duplicate { id, status } => {
                        skipped_dup += 1;
                        println!("  Skipped [#{id}] (already {status}) {}", entry.title);
                    }
                }
            }
            println!(
                "Summary: added {added}, skipped {skipped_dup} duplicate(s), \
                 skipped {skipped_unavailable} private/deleted."
            );
        }
    }

    Ok(ids)
}

/// Processes queued items sequentially, respecting `daily_quota` unless `ignore_quota` is true.
pub fn run_queue(
    home: &Home,
    conn: &Connection,
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    tg: Option<&TelegramConfig>,
    ignore_quota: bool,
    interrupted: &AtomicBool,
) -> Result<()> {
    let _lock = acquire_lock(home)?;
    recover_stale_downloads(conn)?;

    let mut processed = 0usize;
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut hit_quota = false;

    while let Some(item) = db::next_queued_item(conn)? {
        if interrupted.load(Ordering::SeqCst) {
            println!("Interrupted; exiting cleanly.");
            break;
        }

        if !ignore_quota && home.config.daily_quota > 0 {
            let done_today = db::count_done_today(conn)?;
            if done_today >= home.config.daily_quota {
                hit_quota = true;
                let msg = format!(
                    "ytrs: daily quota reached ({done_today}/{} videos today). Remaining queued.",
                    home.config.daily_quota
                );
                println!("{msg}");
                telegram::notify_best_effort(tg, &msg);
                break;
            }
        }

        if processed > 0 && home.config.delay_seconds > 0 {
            let secs = home.config.delay_seconds;
            println!("Waiting {secs}s before next video...");
            if sleep_interruptible(Duration::from_secs(secs), interrupted) {
                println!("Interrupted; exiting cleanly.");
                break;
            }
        }

        processed += 1;
        match process_item_with_retries(home, conn, yt_dlp, ffmpeg, tg, &item, interrupted)? {
            ItemRunResult::Done => succeeded += 1,
            ItemRunResult::Failed => failed += 1,
            ItemRunResult::Interrupted => {
                println!("Interrupted; item [#{}] returned to queued.", item.id);
                break;
            }
        }
    }

    let remaining = db::count_queued(conn)?;
    if processed == 0 && !hit_quota {
        println!("Queue is empty.");
    } else if processed > 0 {
        let summary = format!(
            "Queue finished: {succeeded} done, {failed} failed, {remaining} remaining."
        );
        println!("{summary}");
        telegram::notify_best_effort(tg, &format!("ytrs: {summary}"));
    }
    Ok(())
}

/// Downloads a single specific item ID under the OS file lock. Ignores quota, counts toward it.
pub fn run_single_item(
    home: &Home,
    conn: &Connection,
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    tg: Option<&TelegramConfig>,
    item_id: i64,
    interrupted: &AtomicBool,
) -> Result<()> {
    let _lock = acquire_lock(home)?;
    recover_stale_downloads(conn)?;

    let item =
        db::get_item(conn, item_id)?.ok_or_else(|| anyhow!("queue item #{item_id} not found"))?;

    if item.status == "done" {
        let files = db::list_files_for_item(conn, item_id)?;
        println!("Already downloaded [#{item_id}]:");
        for f in files {
            println!("  {}: {}", f.kind, f.path);
        }
        return Ok(());
    }

    if item.status == "failed" {
        return Err(anyhow!(
            "item [#{item_id}] previously failed (run `ytrs retry {item_id}` to re-queue)"
        ));
    }

    match process_item_with_retries(home, conn, yt_dlp, ffmpeg, tg, &item, interrupted)? {
        ItemRunResult::Done => Ok(()),
        ItemRunResult::Interrupted => {
            println!("Interrupted; item [#{item_id}] returned to queued.");
            Ok(())
        }
        ItemRunResult::Failed => Err(anyhow!("download failed for item [#{item_id}]")),
    }
}

fn recover_stale_downloads(conn: &Connection) -> Result<()> {
    let reset = db::reset_downloading_to_queued(conn)?;
    if reset > 0 {
        println!("Recovered {reset} interrupted download(s) back to queued.");
    }
    Ok(())
}

enum ItemRunResult {
    Done,
    Failed,
    Interrupted,
}

fn process_item_with_retries(
    home: &Home,
    conn: &Connection,
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    tg: Option<&TelegramConfig>,
    item: &Item,
    interrupted: &AtomicBool,
) -> Result<ItemRunResult> {
    let outputs = OutputSet::parse(&item.outputs)?;
    let target_dir = match &item.playlist {
        Some(folder) => home.downloads_dir().join(folder),
        None => home.downloads_dir(),
    };
    let partial_dir = home.partial_dir();
    fs::create_dir_all(&target_dir)
        .with_context(|| format!("failed to create {}", target_dir.display()))?;
    fs::create_dir_all(&partial_dir)
        .with_context(|| format!("failed to create {}", partial_dir.display()))?;

    let cookies_path = if item.use_cookies {
        Some(cookies::require_cookies_path()?)
    } else {
        None
    };

    let skip_sponsors = home.config.skip_sponsors && !item.keep_sponsors;
    let pref_lang = item
        .lang
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let s = home.config.sub_lang.trim();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        });

    let mut current_attempts = item.attempts;
    loop {
        if interrupted.load(Ordering::SeqCst) {
            return Ok(ItemRunResult::Interrupted);
        }

        if current_attempts >= MAX_ATTEMPTS {
            let err = item
                .error
                .as_deref()
                .unwrap_or("exceeded maximum retry attempts");
            db::mark_failed(conn, item.id, err)?;
            println!(
                "[FAIL] [#{}] {} (max attempts reached)",
                item.id, item.title
            );
            telegram::notify_best_effort(tg, &format!("ytrs FAIL [#{0}] {1}", item.id, item.title));
            return Ok(ItemRunResult::Failed);
        }

        db::mark_downloading(conn, item.id)?;
        current_attempts += 1;
        println!(
            "[#{id}] ({out}, attempt {attempt}/{MAX_ATTEMPTS}) {title}",
            id = item.id,
            out = item.outputs,
            attempt = current_attempts,
            title = item.title
        );

        match attempt_item_outputs(
            home,
            yt_dlp,
            ffmpeg,
            cookies_path.as_deref(),
            item,
            &outputs,
            pref_lang,
            skip_sponsors,
            &target_dir,
            &partial_dir,
            interrupted,
        ) {
            Ok(AttemptResult::Done(files)) => {
                db::mark_done(conn, item.id, &files)?;
                println!("[DONE] [#{}] {}", item.id, item.title);
                for f in &files {
                    println!("       {}: {}", f.kind, f.path);
                }
                if home.config.notify_each_video {
                    telegram::notify_best_effort(
                        tg,
                        &format!("ytrs DONE [#{}] {}", item.id, item.title),
                    );
                }
                return Ok(ItemRunResult::Done);
            }
            Ok(AttemptResult::Interrupted) => {
                db::requeue_after_interrupt(conn, item.id)?;
                return Ok(ItemRunResult::Interrupted);
            }
            Ok(AttemptResult::Failed(err_summary)) | Err(err_summary) => {
                if !item.use_cookies && ytdlp::needs_cookies_hint(&err_summary) {
                    println!(
                        "       hint: sign-in/age/members error detected — try: ytrs retry {} --cookies",
                        item.id
                    );
                }

                if current_attempts >= MAX_ATTEMPTS {
                    db::mark_failed(conn, item.id, &err_summary)?;
                    println!("[FAIL] [#{}] {}", item.id, item.title);
                    if let Some(last) = err_summary.lines().last() {
                        println!("       {last}");
                    }
                    telegram::notify_best_effort(
                        tg,
                        &format!(
                            "ytrs FAIL [#{}] {}: {}",
                            item.id,
                            item.title,
                            err_summary.lines().last().unwrap_or("error")
                        ),
                    );
                    return Ok(ItemRunResult::Failed);
                }

                db::requeue_with_error(conn, item.id, &err_summary)?;
                let backoff_secs = retry_backoff_secs(current_attempts);
                println!(
                    "[RETRY] [#{}] attempt {current_attempts}/{MAX_ATTEMPTS} failed; waiting {backoff_secs}s...",
                    item.id
                );
                if sleep_interruptible(Duration::from_secs(backoff_secs), interrupted) {
                    return Ok(ItemRunResult::Interrupted);
                }
            }
        }
    }
}

enum AttemptResult {
    Done(Vec<ItemFile>),
    Interrupted,
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
fn attempt_item_outputs(
    home: &Home,
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    cookies_path: Option<&Path>,
    item: &Item,
    outputs: &OutputSet,
    pref_lang: Option<&str>,
    skip_sponsors: bool,
    target_dir: &Path,
    partial_dir: &Path,
    interrupted: &AtomicBool,
) -> std::result::Result<AttemptResult, String> {
    let mut recorded: Vec<ItemFile> = Vec::new();

    // Resolve caption track once from `-J` metadata when subs or transcript are requested.
    let caption_choice = if outputs.subs || outputs.transcript {
        let info = ytdlp::fetch_info_json(yt_dlp, ffmpeg, cookies_path, &item.url)
            .map_err(|e| format!("{e:#}"))?;
        let choice = ytdlp::choose_caption_track(&info, pref_lang);
        if let Some(c) = &choice {
            println!("       captions: {} (auto={})", c.lang, c.is_auto);
        } else {
            println!("       captions: none found (marking as no captions)");
        }
        choice
    } else {
        None
    };

    // 1. Video (optionally embedding chosen subs)
    if outputs.video {
        let embed_subs_lang = if outputs.subs {
            caption_choice.as_ref().map(|c| c.lang.as_str())
        } else {
            None
        };
        let outcome = run_with_sponsorblock_fallback(
            yt_dlp,
            ffmpeg,
            cookies_path,
            &item.url,
            DownloadMode::Video {
                height: item.quality,
                embed_subs_lang,
            },
            skip_sponsors,
            home.config.concurrent_fragments,
            target_dir,
            partial_dir,
            interrupted,
        )?;
        match outcome {
            DownloadOutcome::Done { filepath: Some(fp) } => {
                let rel = rel_path(&home.root, &fp);
                recorded.push(ItemFile {
                    kind: "video".to_string(),
                    path: rel,
                });
            }
            DownloadOutcome::Interrupted => return Ok(AttemptResult::Interrupted),
            DownloadOutcome::Failed { stderr_tail, code } => {
                return Ok(AttemptResult::Failed(format_failure(stderr_tail, code)));
            }
            DownloadOutcome::Done { filepath: None } => {
                return Ok(AttemptResult::Failed(
                    "video download did not return a file path".to_string(),
                ));
            }
        }

        if outputs.subs {
            if let Some(c) = &caption_choice {
                let srts = ytdlp::find_files_by_video_id(target_dir, &item.video_id, "srt")
                    .map_err(|e| format!("{e:#}"))?;
                if let Some(srt) = srts.last() {
                    recorded.push(ItemFile {
                        kind: "subs".to_string(),
                        path: rel_path(&home.root, srt),
                    });
                } else {
                    return Ok(AttemptResult::Failed(format!(
                        "expected .srt subtitle for {} [{}]",
                        c.lang, item.video_id
                    )));
                }
            } else {
                recorded.push(ItemFile {
                    kind: "subs".to_string(),
                    path: NO_CAPTIONS_MARKER.to_string(),
                });
            }
        }
    }

    // 2. Standalone audio
    if outputs.audio {
        let outcome = run_with_sponsorblock_fallback(
            yt_dlp,
            ffmpeg,
            cookies_path,
            &item.url,
            DownloadMode::Audio,
            skip_sponsors,
            home.config.concurrent_fragments,
            target_dir,
            partial_dir,
            interrupted,
        )?;
        match outcome {
            DownloadOutcome::Done { filepath: Some(fp) } => {
                recorded.push(ItemFile {
                    kind: "audio".to_string(),
                    path: rel_path(&home.root, &fp),
                });
            }
            DownloadOutcome::Interrupted => return Ok(AttemptResult::Interrupted),
            DownloadOutcome::Failed { stderr_tail, code } => {
                return Ok(AttemptResult::Failed(format_failure(stderr_tail, code)));
            }
            DownloadOutcome::Done { filepath: None } => {
                return Ok(AttemptResult::Failed(
                    "audio download did not return a file path".to_string(),
                ));
            }
        }
    }

    // 3. Standalone subs (when video was NOT requested)
    if outputs.subs && !outputs.video {
        if let Some(c) = &caption_choice {
            let req = DownloadRequest {
                yt_dlp,
                ffmpeg,
                cookies: cookies_path,
                url: &item.url,
                mode: DownloadMode::SubsOnly { lang: &c.lang },
                skip_sponsors: false,
                concurrent_fragments: home.config.concurrent_fragments,
                target_dir,
                partial_dir,
            };
            match ytdlp::run_download(&req, interrupted).map_err(|e| format!("{e:#}"))? {
                DownloadOutcome::Done { .. } => {
                    let srts = ytdlp::find_files_by_video_id(target_dir, &item.video_id, "srt")
                        .map_err(|e| format!("{e:#}"))?;
                    if let Some(srt) = srts.last() {
                        recorded.push(ItemFile {
                            kind: "subs".to_string(),
                            path: rel_path(&home.root, srt),
                        });
                    } else {
                        return Ok(AttemptResult::Failed(format!(
                            "subtitle file not found after skip-download for [{}]",
                            item.video_id
                        )));
                    }
                }
                DownloadOutcome::Interrupted => return Ok(AttemptResult::Interrupted),
                DownloadOutcome::Failed { stderr_tail, code } => {
                    return Ok(AttemptResult::Failed(format_failure(stderr_tail, code)));
                }
            }
        } else {
            recorded.push(ItemFile {
                kind: "subs".to_string(),
                path: NO_CAPTIONS_MARKER.to_string(),
            });
        }
    }

    // 4. Transcript (separate skip-download json3 call -> .txt + .timestamped.txt -> delete json3)
    if outputs.transcript {
        if let Some(c) = &caption_choice {
            let req = DownloadRequest {
                yt_dlp,
                ffmpeg,
                cookies: cookies_path,
                url: &item.url,
                mode: DownloadMode::TranscriptOnly { lang: &c.lang },
                skip_sponsors: false,
                concurrent_fragments: home.config.concurrent_fragments,
                target_dir,
                partial_dir,
            };
            match ytdlp::run_download(&req, interrupted).map_err(|e| format!("{e:#}"))? {
                DownloadOutcome::Done { .. } => {
                    let json3s = ytdlp::find_files_by_video_id(target_dir, &item.video_id, "json3")
                        .map_err(|e| format!("{e:#}"))?;
                    let Some(json3_path) = json3s.last() else {
                        return Ok(AttemptResult::Failed(format!(
                            "json3 transcript not found for [{}]",
                            item.video_id
                        )));
                    };
                    let (txt_path, ts_path) = transcript::convert_json3_file(json3_path, &c.lang)
                        .map_err(|e| format!("{e:#}"))?;
                    recorded.push(ItemFile {
                        kind: "transcript".to_string(),
                        path: rel_path(&home.root, &txt_path),
                    });
                    recorded.push(ItemFile {
                        kind: "transcript_ts".to_string(),
                        path: rel_path(&home.root, &ts_path),
                    });
                }
                DownloadOutcome::Interrupted => return Ok(AttemptResult::Interrupted),
                DownloadOutcome::Failed { stderr_tail, code } => {
                    return Ok(AttemptResult::Failed(format_failure(stderr_tail, code)));
                }
            }
        } else {
            recorded.push(ItemFile {
                kind: "transcript".to_string(),
                path: NO_CAPTIONS_MARKER.to_string(),
            });
        }
    }

    Ok(AttemptResult::Done(recorded))
}

#[allow(clippy::too_many_arguments)]
fn run_with_sponsorblock_fallback(
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    cookies_path: Option<&Path>,
    url: &str,
    mode: DownloadMode<'_>,
    skip_sponsors: bool,
    concurrent_fragments: u32,
    target_dir: &Path,
    partial_dir: &Path,
    interrupted: &AtomicBool,
) -> std::result::Result<DownloadOutcome, String> {
    let req = DownloadRequest {
        yt_dlp,
        ffmpeg,
        cookies: cookies_path,
        url,
        mode,
        skip_sponsors,
        concurrent_fragments,
        target_dir,
        partial_dir,
    };
    let outcome = ytdlp::run_download(&req, interrupted).map_err(|e| format!("{e:#}"))?;
    if skip_sponsors {
        if let DownloadOutcome::Failed { stderr_tail, .. } = &outcome {
            if ytdlp::is_sponsorblock_error(stderr_tail) {
                eprintln!(
                    "warn: SponsorBlock unreachable; retrying without --sponsorblock-remove."
                );
                let retry_req = DownloadRequest {
                    skip_sponsors: false,
                    ..req
                };
                return ytdlp::run_download(&retry_req, interrupted).map_err(|e| format!("{e:#}"));
            }
        }
    }
    Ok(outcome)
}

fn rel_path(home_root: &Path, path: &Path) -> String {
    home::to_relative_db_path(home_root, path).unwrap_or_else(|_| path.display().to_string())
}

fn format_failure(stderr_tail: String, code: Option<i32>) -> String {
    if stderr_tail.is_empty() {
        format!(
            "yt-dlp exited with code {}",
            code.map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".to_string())
        )
    } else {
        stderr_tail
    }
}

fn retry_backoff_secs(attempt: i64) -> u64 {
    match attempt {
        1 => 5,
        2 => 15,
        _ => 30,
    }
}

fn sleep_interruptible(duration: Duration, interrupted: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if interrupted.load(Ordering::SeqCst) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(100)));
    }
    interrupted.load(Ordering::SeqCst)
}

/// Prints a compact formatted list of queue items and their output files.
pub fn print_items(conn: &Connection, items: &[Item]) -> Result<()> {
    if items.is_empty() {
        println!("No matching items.");
        return Ok(());
    }

    for item in items {
        let pl = item
            .playlist
            .as_deref()
            .map(|p| format!(" [{p}]"))
            .unwrap_or_default();
        let ck = if item.use_cookies { " [cookies]" } else { "" };
        println!(
            "#{:<4} {:<11} {:<16} q={:<4} tries={}/{} {}{}{}",
            item.id,
            item.status,
            item.outputs,
            item.quality,
            item.attempts,
            MAX_ATTEMPTS,
            item.title,
            pl,
            ck
        );
        if item.status == "done" {
            for f in db::list_files_for_item(conn, item.id)? {
                println!("      {}: {}", f.kind, f.path);
            }
        } else if item.status == "failed" {
            if let Some(err) = &item.error {
                if let Some(last) = err.lines().last() {
                    println!("      error: {last}");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_increases_with_attempts() {
        assert!(retry_backoff_secs(1) < retry_backoff_secs(2));
        assert!(retry_backoff_secs(2) < retry_backoff_secs(3));
    }
}
