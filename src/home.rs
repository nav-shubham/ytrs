use anyhow::{anyhow, Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::db;

pub const CONFIG_FILE: &str = "config.toml";
pub const DB_FILE: &str = "ytrs.db";
pub const DOWNLOADS_DIR: &str = "downloads";
pub const PARTIAL_DIR: &str = ".partial";
pub const LOCAL_CONFIG_FILE: &str = "local.toml";
pub const COOKIES_FILE: &str = "cookies.txt";

fn default_quality() -> String {
    "720".to_string()
}

fn default_concurrent_fragments() -> u32 {
    4
}

fn default_delay_seconds() -> u64 {
    5
}

fn default_daily_quota() -> usize {
    5
}

fn default_skip_sponsors() -> bool {
    true
}

fn default_auto_repair() -> bool {
    true
}

fn default_ytdlp_channel() -> String {
    "stable".to_string()
}

fn default_min_free_gb() -> u64 {
    2
}

/// Validates a yt-dlp update channel (`stable` or `nightly`).
pub fn validate_ytdlp_channel(raw: &str) -> Result<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "stable" => Ok("stable".to_string()),
        "nightly" => Ok("nightly".to_string()),
        other => Err(anyhow!(
            "invalid yt-dlp channel '{other}'; expected 'stable' or 'nightly'"
        )),
    }
}

/// Shared config stored at `<home>/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SharedConfig {
    #[serde(default = "default_quality")]
    pub default_quality: String,
    #[serde(default = "default_concurrent_fragments")]
    pub concurrent_fragments: u32,
    #[serde(default = "default_delay_seconds")]
    pub delay_seconds: u64,
    #[serde(default = "default_daily_quota")]
    pub daily_quota: usize,
    #[serde(default)]
    pub sub_lang: String,
    #[serde(default = "default_skip_sponsors")]
    pub skip_sponsors: bool,
    #[serde(default)]
    pub notify_each_video: bool,
    #[serde(default = "default_auto_repair")]
    pub auto_repair: bool,
    #[serde(default = "default_ytdlp_channel")]
    pub ytdlp_channel: String,
    #[serde(default = "default_min_free_gb")]
    pub min_free_gb: u64,
}

impl Default for SharedConfig {
    fn default() -> Self {
        Self {
            default_quality: default_quality(),
            concurrent_fragments: default_concurrent_fragments(),
            delay_seconds: default_delay_seconds(),
            daily_quota: default_daily_quota(),
            sub_lang: String::new(),
            skip_sponsors: default_skip_sponsors(),
            notify_each_video: false,
            auto_repair: default_auto_repair(),
            ytdlp_channel: default_ytdlp_channel(),
            min_free_gb: default_min_free_gb(),
        }
    }
}

/// Per-OS Telegram notification credentials (stored only in local config).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramConfig {
    pub bot_token: String,
    pub chat_id: String,
}

/// Per-OS local update and self-repair state (stored only in local config).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalUpdateState {
    pub last_auto_update: Option<String>,
    pub prev_ytdlp: Option<String>,
    pub ytdlp_channel: Option<String>,
    #[serde(default)]
    pub auto_repair_paused: bool,
}

/// Per-OS local config stored in the OS config directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalConfig {
    pub home: Option<PathBuf>,
    #[serde(default)]
    pub tools: ToolOverrides,
    #[serde(default)]
    pub telegram: Option<TelegramConfig>,
    #[serde(default)]
    pub state: LocalUpdateState,
}

/// Optional per-OS tool binary path overrides (never stored in shared config).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolOverrides {
    pub yt_dlp: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub deno: Option<PathBuf>,
}

/// Resolved shared home folder and its config.
#[derive(Debug, Clone)]
pub struct Home {
    pub root: PathBuf,
    pub config: SharedConfig,
    pub root_source: String,
}

impl Home {
    pub fn config_path(&self) -> PathBuf {
        self.root.join(CONFIG_FILE)
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join(DB_FILE)
    }

    pub fn downloads_dir(&self) -> PathBuf {
        self.root.join(DOWNLOADS_DIR)
    }

    pub fn partial_dir(&self) -> PathBuf {
        self.root.join(PARTIAL_DIR)
    }
}

/// Returns the per-OS local config directory.
pub fn local_config_dir() -> Result<PathBuf> {
    let dirs = ProjectDirs::from("", "", "ytrs")
        .ok_or_else(|| anyhow!("could not determine OS config directory"))?;
    Ok(dirs.config_dir().to_path_buf())
}

/// Returns the per-OS local config file path (`<config_dir>/local.toml`).
pub fn local_config_path() -> Result<PathBuf> {
    Ok(local_config_dir()?.join(LOCAL_CONFIG_FILE))
}

/// Returns the per-OS local cookies file path (`<config_dir>/cookies.txt`).
pub fn local_cookies_path() -> Result<PathBuf> {
    Ok(local_config_dir()?.join(COOKIES_FILE))
}

/// Sets file mode to `0600` on Unix systems. No-op on Windows.
pub fn set_private_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, perms)
            .with_context(|| format!("failed to set 0600 permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Reads the per-OS local config if present, otherwise returns defaults.
pub fn load_local_config() -> Result<LocalConfig> {
    let path = local_config_path()?;
    if !path.exists() {
        return Ok(LocalConfig::default());
    }
    let content = fs::read_to_string(&path)
        .with_context(|| format!("failed to read local config at {}", path.display()))?;
    let cfg: LocalConfig = toml::from_str(&content)
        .with_context(|| format!("failed to parse local config at {}", path.display()))?;
    Ok(cfg)
}

/// Saves the per-OS local config with `0600` permissions on Linux.
pub fn save_local_config(cfg: &LocalConfig) -> Result<PathBuf> {
    let path = local_config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create config dir {}", parent.display()))?;
    }
    let content = toml::to_string_pretty(cfg).context("failed to serialize local config")?;
    fs::write(&path, content)
        .with_context(|| format!("failed to write local config at {}", path.display()))?;
    set_private_permissions(&path)?;
    Ok(path)
}

/// Resolves the home root path from `YTRS_HOME` env var or `local.toml`.
pub fn resolve_home_root() -> Result<(PathBuf, String)> {
    if let Ok(val) = env::var("YTRS_HOME") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Ok((PathBuf::from(trimmed), "YTRS_HOME".to_string()));
        }
    }

    let local = load_local_config()?;
    if let Some(home) = local.home {
        let path = local_config_path()?;
        return Ok((home, format!("{}", path.display())));
    }

    Err(anyhow!(
        "ytrs home is not configured. Run `ytrs init <folder>` or set YTRS_HOME."
    ))
}

/// Creates or attaches `<folder>` without overwriting existing `config.toml` or `ytrs.db`.
pub fn ensure_home_layout(folder: &Path) -> Result<(PathBuf, SharedConfig)> {
    fs::create_dir_all(folder)
        .with_context(|| format!("failed to create home folder {}", folder.display()))?;
    let root = fs::canonicalize(folder)
        .with_context(|| format!("failed to resolve home folder {}", folder.display()))?;

    let downloads = root.join(DOWNLOADS_DIR);
    let partial = root.join(PARTIAL_DIR);
    fs::create_dir_all(&downloads)
        .with_context(|| format!("failed to create {}", downloads.display()))?;
    fs::create_dir_all(&partial)
        .with_context(|| format!("failed to create {}", partial.display()))?;

    let cfg_path = root.join(CONFIG_FILE);
    let config = if cfg_path.exists() {
        load_shared_config(&cfg_path)?
    } else {
        let default_cfg = SharedConfig::default();
        let text = toml::to_string_pretty(&default_cfg)
            .context("failed to serialize default shared config")?;
        fs::write(&cfg_path, text)
            .with_context(|| format!("failed to write {}", cfg_path.display()))?;
        default_cfg
    };

    let db_path = root.join(DB_FILE);
    db::init_db(&db_path)?;

    Ok((root, config))
}

/// Creates or attaches `<folder>` as the shared home and updates `local.toml`.
pub fn init_home(folder: &Path) -> Result<Home> {
    let (root, config) = ensure_home_layout(folder)?;

    let mut local = load_local_config().unwrap_or_default();
    local.home = Some(root.clone());
    save_local_config(&local)?;

    Ok(Home {
        root,
        config,
        root_source: "init".to_string(),
    })
}

/// Loads the shared config from `<path>`.
pub fn load_shared_config(path: &Path) -> Result<SharedConfig> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("failed to read shared config at {}", path.display()))?;
    let cfg: SharedConfig = toml::from_str(&text)
        .with_context(|| format!("failed to parse shared config at {}", path.display()))?;
    Ok(cfg)
}

/// Loads an already-configured home.
pub fn load_home() -> Result<Home> {
    let (root, root_source) = resolve_home_root()?;
    let cfg_path = root.join(CONFIG_FILE);
    let config = if cfg_path.exists() {
        load_shared_config(&cfg_path)?
    } else {
        SharedConfig::default()
    };
    Ok(Home {
        root,
        config,
        root_source,
    })
}

/// Converts a path inside `home` into a DB-safe relative string using `/` separators.
pub fn to_relative_db_path(home: &Path, full_path: &Path) -> Result<String> {
    let rel = full_path.strip_prefix(home).with_context(|| {
        format!(
            "path {} is not inside home {}",
            full_path.display(),
            home.display()
        )
    })?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => {
                let text = s
                    .to_str()
                    .ok_or_else(|| anyhow!("non-UTF-8 path component in {}", rel.display()))?;
                parts.push(text);
            }
            Component::CurDir => {}
            other => {
                return Err(anyhow!(
                    "unexpected path component {:?} in {}",
                    other,
                    rel.display()
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(anyhow!("relative path is empty"));
    }
    Ok(parts.join("/"))
}

/// Converts a DB-stored relative path (with `/` separators) back into an OS `PathBuf`.
#[allow(dead_code)]
pub fn from_relative_db_path(home: &Path, rel: &str) -> PathBuf {
    let mut out = PathBuf::from(home);
    for part in rel.split('/') {
        if !part.is_empty() && part != "." {
            out.push(part);
        }
    }
    out
}

/// Sanitizes a playlist folder name for safe use on both Windows NTFS and Linux.
///
/// Replaces Windows reserved characters (`<>:"/\|?*`), control chars, `%`, and `$`.
/// Trims trailing dots and spaces, and prefixes Windows reserved device names.
pub fn sanitize_folder_name(name: &str) -> String {
    let mut cleaned = String::with_capacity(name.len());
    for ch in name.chars() {
        let forbidden = matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '%' | '$'
        ) || ch.is_control();
        if forbidden {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    let trimmed = cleaned
        .trim()
        .trim_end_matches(['.', ' '])
        .trim_start_matches(['.', ' ']);

    let result = if trimmed.is_empty() {
        "playlist".to_string()
    } else {
        trimmed.to_string()
    };

    let stem = result.split('.').next().unwrap_or(&result);
    if is_windows_reserved_name(stem) {
        format!("_{result}")
    } else {
        result
    }
}

fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_config_loads_with_v2_and_v3_defaults() {
        let v1_toml = "default_quality = \"1080\"\nconcurrent_fragments = 2\ndelay_seconds = 3\n";
        let cfg: SharedConfig = toml::from_str(v1_toml).unwrap();
        assert_eq!(cfg.default_quality, "1080");
        assert_eq!(cfg.concurrent_fragments, 2);
        assert_eq!(cfg.delay_seconds, 3);
        assert_eq!(cfg.daily_quota, 5);
        assert_eq!(cfg.sub_lang, "");
        assert!(cfg.skip_sponsors);
        assert!(!cfg.notify_each_video);
        assert!(cfg.auto_repair);
        assert_eq!(cfg.ytdlp_channel, "stable");
        assert_eq!(cfg.min_free_gb, 2);
    }

    #[test]
    fn sanitize_strips_reserved_chars_and_trailing_dots() {
        let raw = r#"  My:List<>?"\/|*%$...  "#;
        let out = sanitize_folder_name(raw);
        assert_eq!(out, "My_List__________");
    }

    #[test]
    fn sanitize_handles_windows_reserved_device_names() {
        assert_eq!(sanitize_folder_name("CON"), "_CON");
        assert_eq!(sanitize_folder_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_folder_name("com1"), "_com1");
        assert_eq!(sanitize_folder_name("LPT9"), "_LPT9");
    }

    #[test]
    fn sanitize_falls_back_when_empty() {
        assert_eq!(sanitize_folder_name("   ...  "), "playlist");
        assert_eq!(sanitize_folder_name(""), "playlist");
    }

    #[test]
    fn ensure_home_layout_preserves_existing_config_and_db() {
        let dir = std::env::temp_dir().join(format!("ytrs_init_keep_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let custom_toml = "default_quality = \"1080\"\ndaily_quota = 9\n";
        fs::write(dir.join(CONFIG_FILE), custom_toml).unwrap();

        let conn = db::init_db(&dir.join(DB_FILE)).unwrap();
        db::insert_item(
            &conn,
            &db::NewItem {
                video_id: "keep1",
                url: "https://youtu.be/keep1",
                title: "Existing Video",
                playlist: None,
                outputs: "video",
                quality: 720,
                lang: None,
                keep_sponsors: false,
                use_cookies: false,
            },
        )
        .unwrap();
        drop(conn);

        let (_root, cfg) = ensure_home_layout(&dir).unwrap();
        assert_eq!(cfg.default_quality, "1080");
        assert_eq!(cfg.daily_quota, 9);
        assert_eq!(
            fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(),
            custom_toml
        );

        let conn = db::init_db(&dir.join(DB_FILE)).unwrap();
        let items = db::list_items(&conn, None).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].video_id, "keep1");

        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_db_path_round_trip() {
        let home = Path::new("/mnt/d/ytrs");
        let full = home.join("downloads").join("My List").join("video.mp4");
        let rel = to_relative_db_path(home, &full).unwrap();
        assert_eq!(rel, "downloads/My List/video.mp4");
        assert_eq!(from_relative_db_path(home, &rel), full);
    }
}
