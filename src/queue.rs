use anyhow::{anyhow, Context, Result};
use rusqlite::Connection;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::db::{self, InsertResult, Item, NewItem};
use crate::home::{self, Home};
use crate::ytdlp::{self, DownloadOutcome, DownloadRequest, MetadataResult, Quality};

pub const LOCK_FILE: &str = ".ytrs.lock";
pub const MAX_ATTEMPTS: i64 = 3;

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

/// Adds a single video or playlist URL to the queue database.
/// Returns the IDs of items added or already present (for `ytrs get`).
pub fn add_url(
    conn: &Connection,
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    url: &str,
    quality: Quality,
    playlist_flag: bool,
) -> Result<Vec<i64>> {
    let meta = ytdlp::fetch_flat_metadata(yt_dlp, ffmpeg, url, playlist_flag)?;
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
                quality: quality.as_str(),
            };
            match db::insert_item(conn, &new_item)? {
                InsertResult::Added(id) => {
                    println!("Added [#{id}] ({}) {}", quality.as_str(), entry.title);
                    ids.push(id);
                }
                InsertResult::Duplicate { id, status } => {
                    println!(
                        "Skipped [#{id}] (already {status}, {}) {}",
                        quality.as_str(),
                        entry.title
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
                    quality: quality.as_str(),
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

/// Processes all queued items sequentially, one at a time, until empty or interrupted.
pub fn run_queue(
    home: &Home,
    conn: &Connection,
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    interrupted: &AtomicBool,
) -> Result<()> {
    let _lock = acquire_lock(home)?;
    recover_stale_downloads(conn)?;

    let mut processed = 0usize;
    let mut succeeded = 0usize;
    let mut failed = 0usize;

    while let Some(item) = db::next_queued_item(conn)? {
        if interrupted.load(Ordering::SeqCst) {
            println!("Interrupted; exiting cleanly.");
            break;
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
        match process_item_with_retries(home, conn, yt_dlp, ffmpeg, &item, interrupted)? {
            ItemRunResult::Done => succeeded += 1,
            ItemRunResult::Failed => failed += 1,
            ItemRunResult::Interrupted => {
                println!("Interrupted; item [#{}] returned to queued.", item.id);
                break;
            }
        }
    }

    if processed == 0 {
        println!("Queue is empty.");
    } else {
        println!("Queue finished: {succeeded} done, {failed} failed.");
    }
    Ok(())
}

/// Downloads a single specific item ID under the OS file lock.
pub fn run_single_item(
    home: &Home,
    conn: &Connection,
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    item_id: i64,
    interrupted: &AtomicBool,
) -> Result<()> {
    let _lock = acquire_lock(home)?;
    recover_stale_downloads(conn)?;

    let item =
        db::get_item(conn, item_id)?.ok_or_else(|| anyhow!("queue item #{item_id} not found"))?;

    if item.status == "done" {
        if let Some(fp) = &item.file_path {
            println!("Already downloaded [#{item_id}]: {fp}");
        } else {
            println!("Already downloaded [#{item_id}].");
        }
        return Ok(());
    }

    if item.status == "failed" {
        return Err(anyhow!(
            "item [#{item_id}] previously failed (run `ytrs retry {item_id}` to re-queue)"
        ));
    }

    match process_item_with_retries(home, conn, yt_dlp, ffmpeg, &item, interrupted)? {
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
    item: &Item,
    interrupted: &AtomicBool,
) -> Result<ItemRunResult> {
    let quality = Quality::parse(&item.quality)?;
    let target_dir = match &item.playlist {
        Some(folder) => home.downloads_dir().join(folder),
        None => home.downloads_dir(),
    };
    let partial_dir = home.partial_dir();
    fs::create_dir_all(&target_dir)
        .with_context(|| format!("failed to create {}", target_dir.display()))?;
    fs::create_dir_all(&partial_dir)
        .with_context(|| format!("failed to create {}", partial_dir.display()))?;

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
            return Ok(ItemRunResult::Failed);
        }

        db::mark_downloading(conn, item.id)?;
        current_attempts += 1;
        println!(
            "[#{id}] ({q}, attempt {attempt}/{MAX_ATTEMPTS}) {title}",
            id = item.id,
            q = quality.as_str(),
            attempt = current_attempts,
            title = item.title
        );

        let req = DownloadRequest {
            yt_dlp,
            ffmpeg,
            url: &item.url,
            quality,
            concurrent_fragments: home.config.concurrent_fragments,
            target_dir: &target_dir,
            partial_dir: &partial_dir,
        };

        match ytdlp::run_download(&req, interrupted)? {
            DownloadOutcome::Done { filepath } => {
                let rel = home::to_relative_db_path(&home.root, &filepath)
                    .unwrap_or_else(|_| filepath.display().to_string());
                db::mark_done(conn, item.id, &rel)?;
                println!("[DONE] [#{}] {rel}", item.id);
                return Ok(ItemRunResult::Done);
            }
            DownloadOutcome::Interrupted => {
                db::requeue_after_interrupt(conn, item.id)?;
                return Ok(ItemRunResult::Interrupted);
            }
            DownloadOutcome::Failed { stderr_tail, code } => {
                let err_summary = if stderr_tail.is_empty() {
                    format!(
                        "yt-dlp exited with code {}",
                        code.map(|c| c.to_string())
                            .unwrap_or_else(|| "unknown".to_string())
                    )
                } else {
                    stderr_tail
                };

                if current_attempts >= MAX_ATTEMPTS {
                    db::mark_failed(conn, item.id, &err_summary)?;
                    println!("[FAIL] [#{}] {}", item.id, item.title);
                    if let Some(last) = err_summary.lines().last() {
                        println!("       {last}");
                    }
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

/// Prints a compact formatted list of queue items.
pub fn print_items(items: &[Item]) {
    if items.is_empty() {
        println!("No matching items.");
        return;
    }

    for item in items {
        let pl = item
            .playlist
            .as_deref()
            .map(|p| format!(" [{p}]"))
            .unwrap_or_default();
        println!(
            "#{:<4} {:<11} {:<5} tries={}/{} {}{}",
            item.id, item.status, item.quality, item.attempts, MAX_ATTEMPTS, item.title, pl
        );
        if item.status == "done" {
            if let Some(fp) = &item.file_path {
                println!("      file: {fp}");
            }
        } else if item.status == "failed" {
            if let Some(err) = &item.error {
                if let Some(last) = err.lines().last() {
                    println!("      error: {last}");
                }
            }
        }
    }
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
