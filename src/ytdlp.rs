use anyhow::{anyhow, Context, Result};
use indicatif::{ProgressBar, ProgressStyle};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub const PROGRESS_DL_TEMPLATE: &str =
    "download:DL|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s";
pub const PROGRESS_PP_TEMPLATE: &str = "postprocess:PP|%(progress.postprocessor)s";
pub const PRINT_DONE_TEMPLATE: &str = "after_move:DONE|%(filepath)s";
pub const OUTPUT_TEMPLATE: &str = "%(title).150B [%(id)s].%(ext)s";

const MAX_STDERR_LINES: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    P1080,
    P720,
    Audio,
}

impl Quality {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1080" | "1080p" => Ok(Self::P1080),
            "720" | "720p" => Ok(Self::P720),
            "audio" | "m4a" => Ok(Self::Audio),
            other => Err(anyhow!(
                "invalid quality '{other}'; expected 1080, 720, or audio"
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::P1080 => "1080",
            Self::P720 => "720",
            Self::Audio => "audio",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DownloadProgress {
    pub downloaded: Option<u64>,
    pub total: Option<u64>,
    pub speed: Option<f64>,
    pub eta: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum YtdlpEvent {
    Progress(DownloadProgress),
    PostProcess(String),
    Done(PathBuf),
}

#[derive(Debug, Clone)]
pub struct VideoInfo {
    pub id: String,
    pub title: String,
    pub uploader: Option<String>,
    pub duration_secs: Option<u64>,
    pub heights: Vec<u64>,
    pub size_1080: Option<u64>,
    pub size_720: Option<u64>,
    pub size_audio: Option<u64>,
}

pub struct DownloadRequest<'a> {
    pub yt_dlp: &'a Path,
    pub ffmpeg: Option<&'a Path>,
    pub url: &'a str,
    pub quality: Quality,
    pub concurrent_fragments: u32,
    pub target_dir: &'a Path,
    pub partial_dir: &'a Path,
}

#[derive(Debug)]
pub enum DownloadOutcome {
    Done {
        filepath: PathBuf,
    },
    Interrupted,
    Failed {
        stderr_tail: String,
        code: Option<i32>,
    },
}

/// Builds the full yt-dlp argument list for downloading a single video.
pub fn build_download_args(req: &DownloadRequest<'_>) -> Vec<String> {
    let mut args = vec![
        "--ignore-config".to_string(),
        "--no-playlist".to_string(),
        "--encoding".to_string(),
        "utf-8".to_string(),
        "--windows-filenames".to_string(),
        "--newline".to_string(),
        "--progress".to_string(),
        "-N".to_string(),
        req.concurrent_fragments.max(1).to_string(),
        "-P".to_string(),
        format!("home:{}", req.target_dir.display()),
        "-P".to_string(),
        format!("temp:{}", req.partial_dir.display()),
        "-o".to_string(),
        OUTPUT_TEMPLATE.to_string(),
    ];

    if let Some(ffmpeg) = req.ffmpeg {
        args.push("--ffmpeg-location".to_string());
        args.push(ffmpeg.display().to_string());
    }

    match req.quality {
        Quality::P1080 => {
            args.push("-S".to_string());
            args.push("res:1080,vcodec:h264,acodec:aac".to_string());
            args.push("--merge-output-format".to_string());
            args.push("mp4".to_string());
        }
        Quality::P720 => {
            args.push("-S".to_string());
            args.push("res:720,vcodec:h264,acodec:aac".to_string());
            args.push("--merge-output-format".to_string());
            args.push("mp4".to_string());
        }
        Quality::Audio => {
            args.push("-f".to_string());
            args.push("ba[ext=m4a]/ba".to_string());
            args.push("-x".to_string());
            args.push("--audio-format".to_string());
            args.push("m4a".to_string());
        }
    }

    args.push("--progress-template".to_string());
    args.push(PROGRESS_DL_TEMPLATE.to_string());
    args.push("--progress-template".to_string());
    args.push(PROGRESS_PP_TEMPLATE.to_string());
    args.push("--print".to_string());
    args.push(PRINT_DONE_TEMPLATE.to_string());
    args.push("--".to_string());
    args.push(req.url.to_string());

    args
}

/// Parses one stdout line emitted by yt-dlp with our progress/print templates.
pub fn parse_stdout_line(line: &str) -> Option<YtdlpEvent> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if let Some(rest) = trimmed.strip_prefix("DL|") {
        let mut parts = rest.splitn(5, '|');
        let downloaded = parse_opt_u64(parts.next()?);
        let total_exact = parse_opt_u64(parts.next()?);
        let total_est = parse_opt_u64(parts.next()?);
        let speed = parse_opt_f64(parts.next()?);
        let eta = parse_opt_u64(parts.next()?);
        return Some(YtdlpEvent::Progress(DownloadProgress {
            downloaded,
            total: total_exact.or(total_est),
            speed,
            eta,
        }));
    }
    if let Some(rest) = trimmed.strip_prefix("PP|") {
        let pp = rest.trim();
        let label = if pp.is_empty() || pp == "NA" || pp == "None" {
            "Post-processing".to_string()
        } else {
            pp.to_string()
        };
        return Some(YtdlpEvent::PostProcess(label));
    }
    if let Some(rest) = trimmed.strip_prefix("DONE|") {
        let path = rest.trim();
        if !path.is_empty() {
            return Some(YtdlpEvent::Done(PathBuf::from(path)));
        }
    }
    None
}

fn parse_opt_f64(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("na") || s.eq_ignore_ascii_case("none") {
        return None;
    }
    let val: f64 = s.parse().ok()?;
    if val.is_finite() && val >= 0.0 {
        Some(val)
    } else {
        None
    }
}

fn parse_opt_u64(raw: &str) -> Option<u64> {
    let val = parse_opt_f64(raw)?;
    Some(val.round() as u64)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatEntry {
    pub video_id: String,
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataResult {
    Single(FlatEntry),
    Playlist {
        title: String,
        entries: Vec<FlatEntry>,
        skipped_unavailable: usize,
    },
}

/// Determines whether a URL should be treated as a playlist.
/// A URL with both `v=` and `list=` means a single video unless `--playlist` is given.
pub fn should_treat_as_playlist(url: &str, playlist_flag: bool) -> bool {
    if playlist_flag {
        return true;
    }
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    let query = query.split('#').next().unwrap_or(query);
    let mut has_v = false;
    let mut has_list = false;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "v" && !v.is_empty() {
                has_v = true;
            }
            if k == "list" && !v.is_empty() {
                has_list = true;
            }
        }
    }
    if has_v && has_list {
        return false;
    }
    url.contains("/playlist") || has_list
}

/// Reads metadata using `yt-dlp -J --flat-playlist`.
pub fn fetch_flat_metadata(
    yt_dlp: &Path,
    ffmpeg: Option<&Path>,
    url: &str,
    playlist_flag: bool,
) -> Result<MetadataResult> {
    let as_playlist = should_treat_as_playlist(url, playlist_flag);
    let mut args = vec![
        "--ignore-config".to_string(),
        "--encoding".to_string(),
        "utf-8".to_string(),
        "-J".to_string(),
        "--flat-playlist".to_string(),
    ];
    if as_playlist {
        args.push("--yes-playlist".to_string());
    } else {
        args.push("--no-playlist".to_string());
    }
    if let Some(ff) = ffmpeg {
        args.push("--ffmpeg-location".to_string());
        args.push(ff.display().to_string());
    }
    args.push("--".to_string());
    args.push(url.to_string());

    let output = Command::new(yt_dlp)
        .args(&args)
        .output()
        .with_context(|| format!("failed to run {}", yt_dlp.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = last_lines(&stderr, MAX_STDERR_LINES);
        return Err(anyhow!("yt-dlp -J --flat-playlist failed:\n{tail}"));
    }

    let val: Value =
        serde_json::from_slice(&output.stdout).context("failed to parse yt-dlp metadata JSON")?;
    parse_flat_metadata(&val, url)
}

pub fn parse_flat_metadata(val: &Value, fallback_url: &str) -> Result<MetadataResult> {
    let is_playlist = val.get("_type").and_then(Value::as_str) == Some("playlist")
        || val.get("entries").and_then(Value::as_array).is_some();

    if is_playlist {
        let title = val
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("playlist")
            .to_string();
        let raw_entries = val
            .get("entries")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut entries = Vec::new();
        let mut skipped_unavailable = 0usize;
        for entry in raw_entries {
            if let Some(parsed) = parse_flat_entry(entry) {
                entries.push(parsed);
            } else {
                skipped_unavailable += 1;
            }
        }
        return Ok(MetadataResult::Playlist {
            title,
            entries,
            skipped_unavailable,
        });
    }

    let id = val
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("video metadata missing id"))?;
    let title = val
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("(untitled)")
        .to_string();
    let url = val
        .get("webpage_url")
        .or_else(|| val.get("original_url"))
        .and_then(Value::as_str)
        .unwrap_or(fallback_url)
        .to_string();

    Ok(MetadataResult::Single(FlatEntry {
        video_id: id.to_string(),
        url,
        title,
    }))
}

fn parse_flat_entry(entry: &Value) -> Option<FlatEntry> {
    if entry.is_null() {
        return None;
    }
    let availability = entry
        .get("availability")
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(availability, "private" | "needs_auth") {
        return None;
    }
    let title = entry.get("title").and_then(Value::as_str)?.trim();
    if is_unavailable_title(title) {
        return None;
    }
    let id = entry.get("id").and_then(Value::as_str)?.trim();
    if id.is_empty() {
        return None;
    }
    let url = entry
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("https://www.youtube.com/watch?v={id}"));

    Some(FlatEntry {
        video_id: id.to_string(),
        url,
        title: title.to_string(),
    })
}

fn is_unavailable_title(title: &str) -> bool {
    matches!(title, "[Private video]" | "[Deleted video]" | "")
}

/// Fetches metadata for a single video using `yt-dlp -J --no-playlist`.
pub fn fetch_info(yt_dlp: &Path, ffmpeg: Option<&Path>, url: &str) -> Result<VideoInfo> {
    let mut args = vec![
        "--ignore-config".to_string(),
        "--no-playlist".to_string(),
        "--encoding".to_string(),
        "utf-8".to_string(),
        "-J".to_string(),
    ];
    if let Some(ff) = ffmpeg {
        args.push("--ffmpeg-location".to_string());
        args.push(ff.display().to_string());
    }
    args.push("--".to_string());
    args.push(url.to_string());

    let output = Command::new(yt_dlp)
        .args(&args)
        .output()
        .with_context(|| format!("failed to run {}", yt_dlp.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = last_lines(&stderr, MAX_STDERR_LINES);
        return Err(anyhow!("yt-dlp -J failed:\n{tail}"));
    }

    let val: Value =
        serde_json::from_slice(&output.stdout).context("failed to parse yt-dlp JSON output")?;
    Ok(parse_video_info(&val))
}

fn parse_video_info(val: &Value) -> VideoInfo {
    let id = val
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let title = val
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("(untitled)")
        .to_string();
    let uploader = val
        .get("uploader")
        .or_else(|| val.get("channel"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let duration_secs = val
        .get("duration")
        .and_then(Value::as_f64)
        .map(|d| d.max(0.0).round() as u64);

    let formats = val
        .get("formats")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut heights: Vec<u64> = formats
        .iter()
        .filter(|f| has_video_codec(f))
        .filter_map(|f| f.get("height").and_then(Value::as_u64))
        .filter(|h| *h > 0)
        .collect();
    heights.sort_unstable();
    heights.dedup();

    let best_audio_bytes = estimate_best_audio_bytes(formats, duration_secs);
    let size_1080 = estimate_video_plus_audio(formats, 1080, best_audio_bytes, duration_secs);
    let size_720 = estimate_video_plus_audio(formats, 720, best_audio_bytes, duration_secs);

    VideoInfo {
        id,
        title,
        uploader,
        duration_secs,
        heights,
        size_1080,
        size_720,
        size_audio: best_audio_bytes,
    }
}

fn has_video_codec(fmt: &Value) -> bool {
    fmt.get("vcodec")
        .and_then(Value::as_str)
        .is_some_and(|v| v != "none")
}

fn has_audio_codec(fmt: &Value) -> bool {
    fmt.get("acodec")
        .and_then(Value::as_str)
        .is_some_and(|a| a != "none")
}

fn format_bytes(fmt: &Value, duration_secs: Option<u64>) -> Option<u64> {
    if let Some(b) = fmt.get("filesize").and_then(Value::as_u64) {
        return Some(b);
    }
    if let Some(b) = fmt.get("filesize_approx").and_then(Value::as_u64) {
        return Some(b);
    }
    if let (Some(tbr_kbps), Some(dur)) = (fmt.get("tbr").and_then(Value::as_f64), duration_secs) {
        if tbr_kbps > 0.0 && dur > 0 {
            return Some(((tbr_kbps * 1000.0 / 8.0) * dur as f64).round() as u64);
        }
    }
    None
}

fn estimate_best_audio_bytes(formats: &[Value], duration_secs: Option<u64>) -> Option<u64> {
    formats
        .iter()
        .filter(|f| !has_video_codec(f) && has_audio_codec(f))
        .max_by(|a, b| {
            let a_m4a = a.get("ext").and_then(Value::as_str) == Some("m4a");
            let b_m4a = b.get("ext").and_then(Value::as_str) == Some("m4a");
            let a_abr = a.get("abr").and_then(Value::as_f64).unwrap_or(0.0);
            let b_abr = b.get("abr").and_then(Value::as_f64).unwrap_or(0.0);
            a_m4a.cmp(&b_m4a).then_with(|| a_abr.total_cmp(&b_abr))
        })
        .and_then(|f| format_bytes(f, duration_secs))
}

fn estimate_video_plus_audio(
    formats: &[Value],
    max_height: u64,
    audio_bytes: Option<u64>,
    duration_secs: Option<u64>,
) -> Option<u64> {
    let best_video = formats
        .iter()
        .filter(|f| {
            has_video_codec(f)
                && f.get("height")
                    .and_then(Value::as_u64)
                    .is_some_and(|h| h > 0 && h <= max_height)
        })
        .max_by(|a, b| {
            let ah = a.get("height").and_then(Value::as_u64).unwrap_or(0);
            let bh = b.get("height").and_then(Value::as_u64).unwrap_or(0);
            let a_h264 = a
                .get("vcodec")
                .and_then(Value::as_str)
                .is_some_and(|v| v.starts_with("avc"));
            let b_h264 = b
                .get("vcodec")
                .and_then(Value::as_str)
                .is_some_and(|v| v.starts_with("avc"));
            let atbr = a.get("tbr").and_then(Value::as_f64).unwrap_or(0.0);
            let btbr = b.get("tbr").and_then(Value::as_f64).unwrap_or(0.0);
            ah.cmp(&bh)
                .then_with(|| a_h264.cmp(&b_h264))
                .then_with(|| atbr.total_cmp(&btbr))
        })?;

    let vbytes = format_bytes(best_video, duration_secs)?;
    if has_audio_codec(best_video) {
        Some(vbytes)
    } else {
        Some(vbytes + audio_bytes.unwrap_or(0))
    }
}

/// Formats `VideoInfo` into a concise human-readable summary.
pub fn format_info(info: &VideoInfo) -> String {
    let mut lines = vec![
        format!("Title    : {}", info.title),
        format!("ID       : {}", info.id),
    ];
    if let Some(uploader) = &info.uploader {
        lines.push(format!("Channel  : {uploader}"));
    }
    let dur = info
        .duration_secs
        .map(format_duration)
        .unwrap_or_else(|| "unknown".to_string());
    lines.push(format!("Duration : {dur}"));

    if info.heights.is_empty() {
        lines.push("Qualities: unknown".to_string());
    } else {
        let hs: Vec<String> = info.heights.iter().map(|h| format!("{h}p")).collect();
        lines.push(format!("Qualities: {}", hs.join(", ")));
    }

    lines.push(format!(
        "Approx size:\n  1080p  : {}\n   720p  : {}\n  audio  : {}",
        fmt_opt_size(info.size_1080),
        fmt_opt_size(info.size_720),
        fmt_opt_size(info.size_audio),
    ));

    lines.join("\n")
}

pub fn format_duration(total_secs: u64) -> String {
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_bytes_human(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn fmt_opt_size(size: Option<u64>) -> String {
    size.map(format_bytes_human)
        .unwrap_or_else(|| "unknown".to_string())
}

fn last_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

enum PipeMsg {
    Stdout(String),
    Stderr(String),
}

/// Runs yt-dlp, reading stdout and stderr concurrently, with Ctrl+C cancellation.
pub fn run_download(
    req: &DownloadRequest<'_>,
    interrupted: &AtomicBool,
) -> Result<DownloadOutcome> {
    let args = build_download_args(req);
    let mut cmd = Command::new(req.yt_dlp);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {}", req.yt_dlp.display()))?;

    let stdout = child.stdout.take().context("failed to capture stdout")?;
    let stderr = child.stderr.take().context("failed to capture stderr")?;

    let (tx, rx) = mpsc::channel();
    let tx_out = tx.clone();
    let out_handle = thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx_out.send(PipeMsg::Stdout(line)).is_err() {
                break;
            }
        }
    });
    let err_handle = thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if tx.send(PipeMsg::Stderr(line)).is_err() {
                break;
            }
        }
    });

    let pb = make_progress_bar();
    let mut stderr_tail: VecDeque<String> = VecDeque::with_capacity(MAX_STDERR_LINES);
    let mut done_path: Option<PathBuf> = None;
    let mut last_downloaded: u64 = 0;
    let mut was_interrupted = false;

    let exit_status = loop {
        while let Ok(msg) = rx.try_recv() {
            match msg {
                PipeMsg::Stdout(line) => {
                    if let Some(ev) = parse_stdout_line(&line) {
                        handle_event(ev, &pb, &mut last_downloaded, &mut done_path);
                    }
                }
                PipeMsg::Stderr(line) => {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if stderr_tail.len() == MAX_STDERR_LINES {
                            stderr_tail.pop_front();
                        }
                        stderr_tail.push_back(trimmed.to_string());
                    }
                }
            }
        }

        if interrupted.load(Ordering::SeqCst) {
            was_interrupted = true;
            terminate_child_tree(&mut child);
            break child.wait().ok();
        }

        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => thread::sleep(Duration::from_millis(80)),
            Err(err) => {
                pb.finish_and_clear();
                terminate_child_tree(&mut child);
                let _ = child.wait();
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(err).context("failed while waiting for yt-dlp");
            }
        }
    };

    let _ = out_handle.join();
    let _ = err_handle.join();

    // Drain any remaining lines emitted right before exit.
    while let Ok(msg) = rx.try_recv() {
        match msg {
            PipeMsg::Stdout(line) => {
                if let Some(ev) = parse_stdout_line(&line) {
                    handle_event(ev, &pb, &mut last_downloaded, &mut done_path);
                }
            }
            PipeMsg::Stderr(line) => {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    if stderr_tail.len() == MAX_STDERR_LINES {
                        stderr_tail.pop_front();
                    }
                    stderr_tail.push_back(trimmed.to_string());
                }
            }
        }
    }

    pb.finish_and_clear();

    if was_interrupted {
        return Ok(DownloadOutcome::Interrupted);
    }

    let status = exit_status.ok_or_else(|| anyhow!("lost exit status for yt-dlp"))?;
    let tail = stderr_tail.into_iter().collect::<Vec<_>>().join("\n");

    if status.success() {
        if let Some(path) = done_path {
            if path.exists() {
                return Ok(DownloadOutcome::Done { filepath: path });
            }
            return Ok(DownloadOutcome::Failed {
                stderr_tail: format!(
                    "yt-dlp exited 0 but output file was not found: {}",
                    path.display()
                ),
                code: status.code(),
            });
        }
        return Ok(DownloadOutcome::Failed {
            stderr_tail: "yt-dlp exited 0 but did not report final file path".to_string(),
            code: status.code(),
        });
    }

    Ok(DownloadOutcome::Failed {
        stderr_tail: tail,
        code: status.code(),
    })
}

fn make_progress_bar() -> ProgressBar {
    let pb = ProgressBar::new_spinner();
    let style = ProgressStyle::with_template(
        "{spinner:.cyan} [{bar:28.green/dim}] {bytes}/{total_bytes} {msg}",
    )
    .unwrap_or_else(|_| ProgressStyle::default_bar())
    .progress_chars("=>-");
    pb.set_style(style);
    pb.enable_steady_tick(Duration::from_millis(120));
    pb
}

fn handle_event(
    ev: YtdlpEvent,
    pb: &ProgressBar,
    last_downloaded: &mut u64,
    done_path: &mut Option<PathBuf>,
) {
    match ev {
        YtdlpEvent::Progress(p) => {
            if let Some(total) = p.total {
                if pb.length() != Some(total) {
                    pb.set_length(total);
                }
            }
            if let Some(dl) = p.downloaded {
                if dl < *last_downloaded {
                    pb.reset();
                    if let Some(total) = p.total {
                        pb.set_length(total);
                    }
                }
                pb.set_position(dl);
                *last_downloaded = dl;
            }
            let speed_txt = p
                .speed
                .map(|s| format!("{}/s", format_bytes_human(s.round() as u64)))
                .unwrap_or_else(|| "?".to_string());
            let eta_txt = p
                .eta
                .map(format_duration)
                .unwrap_or_else(|| "?".to_string());
            pb.set_message(format!("{speed_txt} ETA {eta_txt}"));
        }
        YtdlpEvent::PostProcess(name) => {
            pb.set_message(format!("Post-processing: {name}"));
        }
        YtdlpEvent::Done(path) => {
            *done_path = Some(path);
        }
    }
}

fn terminate_child_tree(child: &mut Child) {
    let pid = child.id();
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_video_720_args_correctly() {
        let req = DownloadRequest {
            yt_dlp: Path::new("yt-dlp"),
            ffmpeg: None,
            url: "https://youtu.be/abc",
            quality: Quality::P720,
            concurrent_fragments: 4,
            target_dir: Path::new("/home/user/downloads"),
            partial_dir: Path::new("/home/user/.partial"),
        };
        let args = build_download_args(&req);
        assert!(args.contains(&"--ignore-config".to_string()));
        assert!(args.contains(&"--no-playlist".to_string()));
        assert!(args.contains(&"--windows-filenames".to_string()));
        assert!(args.contains(&"res:720,vcodec:h264,acodec:aac".to_string()));
        assert!(args.contains(&"--merge-output-format".to_string()));
        assert!(args.contains(&"mp4".to_string()));
        assert!(args.contains(&PROGRESS_DL_TEMPLATE.to_string()));
        assert!(args.contains(&PRINT_DONE_TEMPLATE.to_string()));
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://youtu.be/abc")
        );
    }

    #[test]
    fn builds_audio_args_with_ffmpeg_override() {
        let req = DownloadRequest {
            yt_dlp: Path::new("yt-dlp"),
            ffmpeg: Some(Path::new("/custom/ffmpeg")),
            url: "https://youtu.be/xyz",
            quality: Quality::Audio,
            concurrent_fragments: 2,
            target_dir: Path::new("/dl"),
            partial_dir: Path::new("/tmp"),
        };
        let args = build_download_args(&req);
        assert!(args.contains(&"--ffmpeg-location".to_string()));
        assert!(args.contains(&"/custom/ffmpeg".to_string()));
        assert!(args.contains(&"ba[ext=m4a]/ba".to_string()));
        assert!(args.contains(&"m4a".to_string()));
    }

    #[test]
    fn parses_progress_with_na_and_estimate_fallback() {
        let line = "DL|1048576|NA|2097152|524288.5|12";
        assert_eq!(
            parse_stdout_line(line),
            Some(YtdlpEvent::Progress(DownloadProgress {
                downloaded: Some(1_048_576),
                total: Some(2_097_152),
                speed: Some(524_288.5),
                eta: Some(12),
            }))
        );
    }

    #[test]
    fn parses_progress_all_na() {
        let line = "DL|NA|NA|NA|NA|NA";
        assert_eq!(
            parse_stdout_line(line),
            Some(YtdlpEvent::Progress(DownloadProgress {
                downloaded: None,
                total: None,
                speed: None,
                eta: None,
            }))
        );
    }

    #[test]
    fn parses_postprocess_and_done() {
        assert_eq!(
            parse_stdout_line("PP|Merger"),
            Some(YtdlpEvent::PostProcess("Merger".to_string()))
        );
        assert_eq!(
            parse_stdout_line("DONE|/dl/My Video [abc].mp4"),
            Some(YtdlpEvent::Done(PathBuf::from("/dl/My Video [abc].mp4")))
        );
    }

    #[test]
    fn formats_duration_and_bytes() {
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_duration(3725), "1:02:05");
        assert_eq!(format_bytes_human(1536), "1.5 KiB");
        assert_eq!(format_bytes_human(10 * 1024 * 1024), "10.0 MiB");
    }

    #[test]
    fn playlist_url_detection_respects_v_and_flag() {
        let both = "https://www.youtube.com/watch?v=abc&list=PL123";
        let only_list = "https://www.youtube.com/playlist?list=PL123";
        let single = "https://www.youtube.com/watch?v=abc";

        assert!(!should_treat_as_playlist(both, false));
        assert!(should_treat_as_playlist(both, true));
        assert!(should_treat_as_playlist(only_list, false));
        assert!(!should_treat_as_playlist(single, false));
        assert!(should_treat_as_playlist(single, true));
    }

    #[test]
    fn flat_playlist_skips_private_and_deleted_entries() {
        let json = serde_json::json!({
            "_type": "playlist",
            "title": "My Playlist",
            "entries": [
                { "id": "ok1", "title": "Good Video" },
                { "id": "priv1", "title": "[Private video]" },
                { "id": "del1", "title": "[Deleted video]" },
                { "id": "auth1", "title": "Members", "availability": "private" },
                null,
                { "id": "ok2", "title": "Second", "url": "https://www.youtube.com/watch?v=ok2" }
            ]
        });
        match parse_flat_metadata(&json, "https://example.com").unwrap() {
            MetadataResult::Playlist {
                title,
                entries,
                skipped_unavailable,
            } => {
                assert_eq!(title, "My Playlist");
                assert_eq!(entries.len(), 2);
                assert_eq!(skipped_unavailable, 4);
                assert_eq!(entries[0].video_id, "ok1");
                assert_eq!(entries[0].url, "https://www.youtube.com/watch?v=ok1");
            }
            _ => panic!("expected playlist result"),
        }
    }
}
