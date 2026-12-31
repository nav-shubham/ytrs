use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::db;
use crate::doctor;
use crate::errors;
use crate::home::{self, Home, LocalConfig, TelegramConfig};
use crate::queue;
use crate::telegram;

const HTTP_TIMEOUT_SECS: u64 = 15;
const AUTO_UPDATE_COOLDOWN_HOURS: i64 = 24;
const USER_AGENT: &str = concat!("ytrs/", env!("CARGO_PKG_VERSION"));
const MAX_ASSET_BYTES: u64 = 100 * 1024 * 1024;

pub struct UpdateOptions {
    pub check_only: bool,
    pub rollback: bool,
    pub channel: Option<String>,
}

pub enum AutoRepairOutcome {
    Updated,
    Skipped(String),
    Failed(String),
}

/// Entrypoint for `ytrs update`.
pub fn run_update(opts: UpdateOptions) -> Result<()> {
    if opts.rollback && opts.check_only {
        return Err(anyhow!("cannot combine --rollback and --check"));
    }
    if opts.rollback && opts.channel.is_some() {
        return Err(anyhow!("cannot combine --rollback and --channel"));
    }

    let home_opt = home::load_home().ok();
    let _lock = if !opts.check_only {
        match &home_opt {
            Some(h) => Some(queue::acquire_lock(h)?),
            None => {
                return Err(anyhow!(
                    "ytrs home is not configured. Run `ytrs init <folder>` first (needed for downloader lock)."
                ));
            }
        }
    } else {
        None
    };

    let mut local_cfg = home::load_local_config().unwrap_or_default();

    if opts.rollback {
        return rollback_ytdlp(&mut local_cfg);
    }

    let raw_channel = opts
        .channel
        .as_deref()
        .or_else(|| home_opt.as_ref().map(|h| h.config.ytdlp_channel.as_str()))
        .unwrap_or("stable");
    let channel = home::validate_ytdlp_channel(raw_channel)?;

    if opts.check_only {
        return check_all_versions(&local_cfg, &channel);
    }

    // 1. yt-dlp
    if let Err(err) = update_ytdlp_manual(&mut local_cfg, &channel) {
        eprintln!("warn: yt-dlp update failed: {err:#}");
    }

    // 2. Deno
    println!();
    update_deno(&local_cfg);

    // 3. ffmpeg (report version only)
    println!();
    report_ffmpeg(&local_cfg);

    // 4. ytrs self-update
    println!();
    if let Err(err) = update_ytrs_self() {
        eprintln!("warn: ytrs self-update failed: {err:#}");
    }

    Ok(())
}

/// Runs automatic self-repair for yt-dlp (respects config, rollback pause, and 24h cooldown).
pub fn auto_repair_ytdlp(
    home: &Home,
    tg: Option<&TelegramConfig>,
    reason: &str,
) -> AutoRepairOutcome {
    if !home.config.auto_repair {
        return AutoRepairOutcome::Skipped("auto_repair is disabled in config.toml".to_string());
    }

    let mut local_cfg = home::load_local_config().unwrap_or_default();
    if local_cfg.state.auto_repair_paused {
        return AutoRepairOutcome::Skipped(
            "automatic updates are paused after rollback; run `ytrs update` to resume".to_string(),
        );
    }

    if is_within_cooldown(local_cfg.state.last_auto_update.as_deref()) {
        return AutoRepairOutcome::Skipped(
            "automatic yt-dlp update already ran within the last 24 hours on this OS".to_string(),
        );
    }

    let channel = match home::validate_ytdlp_channel(&home.config.ytdlp_channel) {
        Ok(c) => c,
        Err(err) => return AutoRepairOutcome::Failed(format!("{err:#}")),
    };

    println!("[REPAIR] Triggered by: {reason}");
    check_deno_for_repair(&local_cfg);

    let yt_dlp = match doctor::require_tool(&local_cfg.tools, "yt-dlp") {
        Ok(p) => p,
        Err(err) => return AutoRepairOutcome::Failed(format!("{err:#}")),
    };

    if doctor::looks_like_system_ytdlp(&yt_dlp) {
        println!(
            "         warn: {} looks like a system package; self-update may fail.",
            yt_dlp.display()
        );
    }

    let old_ver = query_ytdlp_version(&yt_dlp).unwrap_or_else(|| "unknown".to_string());
    let old_channel = local_cfg
        .state
        .ytdlp_channel
        .clone()
        .unwrap_or_else(|| infer_ytdlp_channel(&old_ver).to_string());

    println!("[REPAIR] Updating yt-dlp ({old_channel}@{old_ver} -> {channel})...");
    match run_ytdlp_update_to(&yt_dlp, &channel) {
        Ok(()) => {
            let new_ver = query_ytdlp_version(&yt_dlp).unwrap_or_else(|| "unknown".to_string());
            if old_ver != "unknown" && (old_ver != new_ver || old_channel != channel) {
                local_cfg.state.prev_ytdlp = Some(format!("{old_channel}@{old_ver}"));
            }
            local_cfg.state.ytdlp_channel = Some(channel.clone());
            local_cfg.state.last_auto_update = Some(db::now_utc_iso());
            if let Err(err) = home::save_local_config(&local_cfg) {
                eprintln!("warn: failed to save auto-update state: {err:#}");
            }

            let msg = format!(
                "ytrs: auto-updated yt-dlp ({channel}) from {old_ver} to {new_ver} after: {reason}"
            );
            println!("[REPAIR] yt-dlp updated: {old_ver} -> {new_ver}");
            telegram::notify_best_effort(tg, &msg);

            AutoRepairOutcome::Updated
        }
        Err(err) => AutoRepairOutcome::Failed(format!("{err:#}")),
    }
}

fn check_deno_for_repair(local_cfg: &LocalConfig) {
    match doctor::resolve_tool(&local_cfg.tools, "deno") {
        Some(deno) => {
            if let Some(ver_line) = doctor::query_tool_version(&deno, &["--version"]) {
                match doctor::parse_deno_major_minor(&ver_line) {
                    Some((major, minor)) if (major, minor) >= (2, 3) => {
                        println!("[REPAIR] Deno OK: {ver_line}");
                    }
                    Some((major, minor)) => {
                        println!(
                            "[REPAIR] warn: Deno {major}.{minor} is outdated (2.3+ recommended). {}",
                            deno_manual_upgrade_hint()
                        );
                    }
                    None => {
                        println!("[REPAIR] warn: could not parse Deno version: {ver_line}");
                    }
                }
            } else {
                println!("[REPAIR] warn: failed to query Deno version.");
            }
        }
        None => {
            println!(
                "[REPAIR] warn: Deno is not installed (required for YouTube JS challenges). {}",
                deno_manual_upgrade_hint()
            );
        }
    }
}

fn check_all_versions(local_cfg: &LocalConfig, channel: &str) -> Result<()> {
    let agent = build_http_agent();

    // yt-dlp
    let ytdlp_installed = doctor::resolve_tool(&local_cfg.tools, "yt-dlp")
        .and_then(|p| query_ytdlp_version(&p))
        .unwrap_or_else(|| "not installed".to_string());
    let ytdlp_repo = if channel == "nightly" {
        "yt-dlp/yt-dlp-nightly-builds"
    } else {
        "yt-dlp/yt-dlp"
    };
    let ytdlp_latest = match fetch_latest_github_release(&agent, ytdlp_repo) {
        Ok(rel) => rel.tag_name,
        Err(err) => {
            eprintln!("warn: could not check latest yt-dlp release: {err}");
            "(unreachable)".to_string()
        }
    };
    println!("yt-dlp ({channel}): installed={ytdlp_installed}, latest={ytdlp_latest}");

    // Deno
    let deno_installed = doctor::resolve_tool(&local_cfg.tools, "deno")
        .and_then(|p| doctor::query_tool_version(&p, &["--version"]))
        .map(|line| line.split_whitespace().nth(1).unwrap_or(&line).to_string())
        .unwrap_or_else(|| "not installed".to_string());
    let deno_latest = match fetch_latest_github_release(&agent, "denoland/deno") {
        Ok(rel) => rel.tag_name.trim_start_matches('v').to_string(),
        Err(err) => {
            eprintln!("warn: could not check latest Deno release: {err}");
            "(unreachable)".to_string()
        }
    };
    println!("deno: installed={deno_installed}, latest={deno_latest}");

    // ffmpeg (version only)
    report_ffmpeg(local_cfg);

    // ytrs
    let current_ytrs = env!("CARGO_PKG_VERSION");
    match parse_github_repo(env!("CARGO_PKG_REPOSITORY")) {
        Ok(repo) => match fetch_latest_github_release(&agent, &repo) {
            Ok(rel) => {
                let latest_str = rel.tag_name.trim_start_matches('v');
                let status = match is_newer_version(current_ytrs, &rel.tag_name) {
                    Ok(true) => " (update available)",
                    Ok(false) => " (up to date)",
                    Err(_) => "",
                };
                println!("ytrs: installed={current_ytrs}, latest={latest_str}{status}");
            }
            Err(err) => {
                eprintln!("warn: could not check latest ytrs release: {err}");
                println!("ytrs: installed={current_ytrs}, latest=(unreachable)");
            }
        },
        Err(err) => {
            eprintln!("warn: {err}");
            println!("ytrs: installed={current_ytrs}, latest=(unknown repo)");
        }
    }

    Ok(())
}

fn update_ytdlp_manual(local_cfg: &mut LocalConfig, channel: &str) -> Result<()> {
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;

    if doctor::looks_like_system_ytdlp(&yt_dlp) {
        println!(
            "warn: {} looks like a system package; self-update requires the standalone binary.",
            yt_dlp.display()
        );
    }

    let old_ver = query_ytdlp_version(&yt_dlp).unwrap_or_else(|| "unknown".to_string());
    let old_channel = local_cfg
        .state
        .ytdlp_channel
        .clone()
        .unwrap_or_else(|| infer_ytdlp_channel(&old_ver).to_string());

    println!(
        "Updating yt-dlp ({old_channel}@{old_ver} -> {channel}) via {} ...",
        yt_dlp.display()
    );

    match run_ytdlp_update_to(&yt_dlp, channel) {
        Ok(()) => {
            let new_ver = query_ytdlp_version(&yt_dlp).unwrap_or_else(|| "unknown".to_string());
            if old_ver != "unknown" && (old_ver != new_ver || old_channel != channel) {
                local_cfg.state.prev_ytdlp = Some(format!("{old_channel}@{old_ver}"));
            }
            local_cfg.state.ytdlp_channel = Some(channel.to_string());
            local_cfg.state.auto_repair_paused = false;
            home::save_local_config(local_cfg)?;
            println!("yt-dlp version: {old_ver} -> {new_ver} (channel: {channel})");
            Ok(())
        }
        Err(err) => {
            let msg = format!("{err:#}");
            if errors::is_network_error(&msg) {
                eprintln!("warn: yt-dlp update skipped (network unreachable): {msg}");
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

fn rollback_ytdlp(local_cfg: &mut LocalConfig) -> Result<()> {
    let prev =
        local_cfg.state.prev_ytdlp.clone().ok_or_else(|| {
            anyhow!("no previous yt-dlp version recorded on this OS to roll back to")
        })?;
    let yt_dlp = doctor::require_tool(&local_cfg.tools, "yt-dlp")?;

    let current_ver = query_ytdlp_version(&yt_dlp).unwrap_or_else(|| "unknown".to_string());
    println!("Rolling back yt-dlp: {current_ver} -> {prev} ...");

    run_ytdlp_update_to(&yt_dlp, &prev)?;

    let restored_ver = query_ytdlp_version(&yt_dlp).unwrap_or_else(|| "unknown".to_string());
    let prev_channel = prev.split('@').next().unwrap_or("stable").to_string();
    local_cfg.state.ytdlp_channel = Some(prev_channel);
    local_cfg.state.auto_repair_paused = true;
    home::save_local_config(local_cfg)?;

    println!("yt-dlp restored to {restored_ver} (target: {prev}).");
    println!("Automatic repair updates are paused until the next manual `ytrs update`.");
    Ok(())
}

fn run_ytdlp_update_to(yt_dlp: &Path, target: &str) -> Result<()> {
    let output = Command::new(yt_dlp)
        .args(["--update-to", target])
        .output()
        .with_context(|| format!("failed to run {} --update-to {target}", yt_dlp.display()))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stdout.lines() {
        println!("  {line}");
    }
    if !output.status.success() {
        let details = if stderr.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            stderr.trim().to_string()
        };
        return Err(anyhow!(
            "yt-dlp --update-to {target} exited with {}: {details}",
            output.status
        ));
    }
    Ok(())
}

fn query_ytdlp_version(yt_dlp: &Path) -> Option<String> {
    doctor::query_tool_version(yt_dlp, &["--version"])
}

fn update_deno(local_cfg: &LocalConfig) {
    let Some(deno) = doctor::resolve_tool(&local_cfg.tools, "deno") else {
        println!("Deno: not found on PATH.");
        println!("  Install manually: {}", deno_manual_upgrade_hint());
        return;
    };

    let before = doctor::query_tool_version(&deno, &["--version"]).unwrap_or_default();
    println!("Updating Deno ({before}) ...");

    match Command::new(&deno).arg("upgrade").output() {
        Ok(out) if out.status.success() => {
            let after = doctor::query_tool_version(&deno, &["--version"]).unwrap_or_default();
            println!("Deno version: {after}");
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if errors::is_network_error(&stderr) {
                eprintln!(
                    "warn: Deno upgrade skipped (network unreachable): {}",
                    stderr.trim()
                );
            } else {
                eprintln!(
                    "warn: `deno upgrade` failed (possibly installed via a package manager)."
                );
                if !stderr.trim().is_empty() {
                    eprintln!("      {}", stderr.trim());
                }
                println!("  Update manually: {}", deno_manual_upgrade_hint());
            }
        }
        Err(err) => {
            eprintln!("warn: failed to run `deno upgrade`: {err}");
            println!("  Update manually: {}", deno_manual_upgrade_hint());
        }
    }
}

fn deno_manual_upgrade_hint() -> &'static str {
    if cfg!(target_os = "windows") {
        "winget upgrade DenoLand.Deno"
    } else {
        "curl -fsSL https://deno.land/install.sh | sh (or your OS package manager)"
    }
}

fn report_ffmpeg(local_cfg: &LocalConfig) {
    match doctor::resolve_tool(&local_cfg.tools, "ffmpeg") {
        Some(ff) => {
            let ver = doctor::query_tool_version(&ff, &["-version"])
                .unwrap_or_else(|| "(unknown)".to_string());
            println!("ffmpeg (report only): {ver}");
        }
        None => println!("ffmpeg: not found on PATH"),
    }
}

struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

struct GithubAsset {
    name: String,
    browser_download_url: String,
}

fn build_http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .build()
}

fn fetch_latest_github_release(agent: &ureq::Agent, repo: &str) -> Result<GithubRelease> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let resp = agent
        .get(&url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => anyhow!("GitHub API HTTP {code} for {repo}"),
            ureq::Error::Transport(t) => anyhow!("GitHub unreachable ({:?})", t.kind()),
        })?;

    let val: Value = resp
        .into_json()
        .context("failed to parse GitHub release JSON")?;
    let tag_name = val
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("GitHub release missing tag_name"))?
        .to_string();

    let assets = val
        .get("assets")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let name = a.get("name")?.as_str()?.to_string();
                    let browser_download_url = a.get("browser_download_url")?.as_str()?.to_string();
                    Some(GithubAsset {
                        name,
                        browser_download_url,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(GithubRelease { tag_name, assets })
}

fn download_bytes(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>> {
    let resp = agent
        .get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => anyhow!("download failed: HTTP {code}"),
            ureq::Error::Transport(t) => anyhow!("download unreachable ({:?})", t.kind()),
        })?;

    let mut buf = Vec::new();
    resp.into_reader()
        .take(MAX_ASSET_BYTES + 1)
        .read_to_end(&mut buf)
        .context("failed to read downloaded asset")?;
    if buf.len() as u64 > MAX_ASSET_BYTES {
        return Err(anyhow!("downloaded asset exceeded safety limit"));
    }
    Ok(buf)
}

fn current_os_asset_name() -> Result<&'static str> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Ok("ytrs-linux-x86_64")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Ok("ytrs-windows-x86_64.exe")
    } else {
        Err(anyhow!(
            "no prebuilt ytrs release binary for this OS/architecture"
        ))
    }
}

fn update_ytrs_self() -> Result<()> {
    let current_ver = env!("CARGO_PKG_VERSION");
    let repo = parse_github_repo(env!("CARGO_PKG_REPOSITORY"))?;
    let agent = build_http_agent();

    println!("Checking ytrs updates ({repo}, installed {current_ver}) ...");
    let release = match fetch_latest_github_release(&agent, &repo) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("warn: skipping ytrs self-update ({err})");
            return Ok(());
        }
    };

    let latest_clean = release.tag_name.trim_start_matches('v');
    if !is_newer_version(current_ver, &release.tag_name)? {
        println!("ytrs is up to date ({current_ver}, latest {latest_clean}).");
        return Ok(());
    }

    let asset_name = current_os_asset_name()?;
    let bin_asset = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .ok_or_else(|| {
            anyhow!(
                "release {} is missing asset '{asset_name}'",
                release.tag_name
            )
        })?;
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .ok_or_else(|| anyhow!("release {} is missing SHA256SUMS", release.tag_name))?;

    println!(
        "Downloading {asset_name} and SHA256SUMS ({}) ...",
        release.tag_name
    );
    let bin_bytes = download_bytes(&agent, &bin_asset.browser_download_url)?;
    let sums_bytes = download_bytes(&agent, &sums_asset.browser_download_url)?;
    let sums_text = String::from_utf8(sums_bytes).context("SHA256SUMS is not valid UTF-8")?;

    // Never replace on checksum mismatch.
    verify_sha256(&bin_bytes, &sums_text, asset_name)?;
    println!("SHA-256 verified for {asset_name}.");

    let current_exe = std::env::current_exe().context("failed to determine current ytrs path")?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| anyhow!("current executable has no parent directory"))?;
    let old_backup = exe_dir.join("ytrs.old");
    let tmp_path = write_temp_binary(exe_dir, &bin_bytes)?;

    if let Err(err) = backup_and_replace(&current_exe, &old_backup, &tmp_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    let _ = fs::remove_file(&tmp_path);

    println!(
        "ytrs updated: {current_ver} -> {latest_clean} (previous saved to {})",
        old_backup.display()
    );
    Ok(())
}

fn write_temp_binary(dir: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let tmp_path = dir.join(format!(".ytrs_update_{}", std::process::id()));
    fs::write(&tmp_path, bytes)
        .with_context(|| format!("failed to write temporary binary {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(&tmp_path, perms)
            .with_context(|| format!("failed to chmod {}", tmp_path.display()))?;
    }
    Ok(tmp_path)
}

fn backup_and_replace(current_exe: &Path, old_backup: &Path, new_binary: &Path) -> Result<()> {
    fs::copy(current_exe, old_backup).with_context(|| {
        format!(
            "failed to back up current binary to {}",
            old_backup.display()
        )
    })?;
    self_replace::self_replace(new_binary).context("failed to replace ytrs executable")?;
    Ok(())
}

/// Parses `owner/repo` from a GitHub repository URL.
pub fn parse_github_repo(url: &str) -> Result<String> {
    let trimmed = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .ok_or_else(|| anyhow!("repository URL is not a GitHub HTTPS URL: {url}"))?;
    let mut parts = rest.split('/');
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("");
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return Err(anyhow!("invalid GitHub repository path in URL: {url}"));
    }
    Ok(format!("{owner}/{repo}"))
}

/// Compares `current` and `latest_tag` using semver (allows leading `v`).
pub fn is_newer_version(current: &str, latest_tag: &str) -> Result<bool> {
    let cur = Version::parse(current.trim().trim_start_matches('v'))
        .with_context(|| format!("invalid current version '{current}'"))?;
    let lat = Version::parse(latest_tag.trim().trim_start_matches('v'))
        .with_context(|| format!("invalid release version '{latest_tag}'"))?;
    Ok(lat > cur)
}

/// Verifies `data` against the entry for `asset_name` in a `SHA256SUMS` file.
pub fn verify_sha256(data: &[u8], checksums_text: &str, asset_name: &str) -> Result<()> {
    let expected = find_checksum_entry(checksums_text, asset_name)
        .ok_or_else(|| anyhow!("checksum entry for '{asset_name}' not found in SHA256SUMS"))?;
    let actual = sha256_hex(data);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(anyhow!(
            "SHA-256 checksum mismatch for {asset_name}: expected {expected}, got {actual}"
        ));
    }
    Ok(())
}

fn find_checksum_entry<'a>(checksums_text: &'a str, asset_name: &str) -> Option<&'a str> {
    for line in checksums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == asset_name {
            return Some(hash);
        }
    }
    None
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Infers `stable` vs `nightly` from yt-dlp's version string.
/// Stable versions are `YYYY.MM.DD` (3 segments); nightlies append a revision/timestamp segment.
pub fn infer_ytdlp_channel(version: &str) -> &'static str {
    let segments = version.trim().split('.').count();
    if segments > 3 {
        "nightly"
    } else {
        "stable"
    }
}

/// Returns true if `last_iso` is an RFC3339 timestamp within the past 24 hours.
pub fn is_within_cooldown(last_iso: Option<&str>) -> bool {
    let Some(ts) = last_iso else {
        return false;
    };
    let Ok(dt) = DateTime::parse_from_rfc3339(ts) else {
        return false;
    };
    let elapsed = Utc::now().signed_duration_since(dt.with_timezone(&Utc));
    elapsed >= ChronoDuration::zero() && elapsed < ChronoDuration::hours(AUTO_UPDATE_COOLDOWN_HOURS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_verification_passes_and_rejects_mismatch() {
        let data = b"ytrs-test-binary-payload";
        let good_hash = sha256_hex(data);
        let sums = format!(
            "{good_hash}  ytrs-linux-x86_64\n0000000000000000000000000000000000000000000000000000000000000000 *ytrs-windows-x86_64.exe\n"
        );

        assert!(verify_sha256(data, &sums, "ytrs-linux-x86_64").is_ok());

        let tampered = b"ytrs-tampered-binary-payload";
        let err = verify_sha256(tampered, &sums, "ytrs-linux-x86_64")
            .unwrap_err()
            .to_string();
        assert!(err.contains("checksum mismatch"));

        let missing = verify_sha256(data, &sums, "ytrs-macos-arm64")
            .unwrap_err()
            .to_string();
        assert!(missing.contains("not found in SHA256SUMS"));
    }

    #[test]
    fn version_comparison_uses_semver() {
        assert!(is_newer_version("0.2.0", "v0.3.0").unwrap());
        assert!(is_newer_version("0.3.0", "0.3.1").unwrap());
        assert!(is_newer_version("0.3.0-rc.1", "0.3.0").unwrap());
        assert!(!is_newer_version("0.3.0", "v0.3.0").unwrap());
        assert!(!is_newer_version("0.4.0", "v0.3.9").unwrap());
        assert!(is_newer_version("bad", "v0.3.0").is_err());
    }

    #[test]
    fn parses_github_repository_url() {
        assert_eq!(
            parse_github_repo("https://github.com/nav-shubham/ytrs").unwrap(),
            "nav-shubham/ytrs"
        );
        assert_eq!(
            parse_github_repo("https://github.com/nav-shubham/ytrs.git").unwrap(),
            "nav-shubham/ytrs"
        );
        assert!(parse_github_repo("https://gitlab.com/foo/bar").is_err());
    }

    #[test]
    fn infers_ytdlp_channel_from_version_shape() {
        assert_eq!(infer_ytdlp_channel("2026.12.20"), "stable");
        assert_eq!(infer_ytdlp_channel("2026.12.30.232959"), "nightly");
    }

    #[test]
    fn cooldown_checks_24h_window() {
        let now = Utc::now();
        let recent = (now - ChronoDuration::hours(2)).to_rfc3339();
        let old = (now - ChronoDuration::hours(25)).to_rfc3339();
        assert!(is_within_cooldown(Some(&recent)));
        assert!(!is_within_cooldown(Some(&old)));
        assert!(!is_within_cooldown(None));
    }
}
