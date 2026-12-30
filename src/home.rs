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

/// Shared config stored at `<home>/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SharedConfig {
    pub default_quality: String,
    pub concurrent_fragments: u32,
    pub delay_seconds: u64,
}

impl Default for SharedConfig {
    fn default() -> Self {
        Self {
            default_quality: "720".to_string(),
            concurrent_fragments: 4,
            delay_seconds: 5,
        }
    }
}

/// Per-OS local config stored in the OS config directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalConfig {
    pub home: Option<PathBuf>,
    #[serde(default)]
    pub tools: ToolOverrides,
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

/// Returns the per-OS local config file path (`<config_dir>/local.toml`).
pub fn local_config_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from("", "", "ytrs")
        .ok_or_else(|| anyhow!("could not determine OS config directory"))?;
    Ok(dirs.config_dir().join(LOCAL_CONFIG_FILE))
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

/// Saves the per-OS local config atomically-ish (creates parent directory first).
pub fn save_local_config(cfg: &LocalConfig) -> Result<PathBuf> {
    let path = local_config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create config dir {}", parent.display()))?;
    }
    let content = toml::to_string_pretty(cfg).context("failed to serialize local config")?;
    fs::write(&path, content)
        .with_context(|| format!("failed to write local config at {}", path.display()))?;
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

/// Creates or attaches `<folder>` as the shared home and updates `local.toml`.
pub fn init_home(folder: &Path) -> Result<Home> {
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

/// Loads an already-configured home (for `doctor`, etc.).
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
#[allow(dead_code)]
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
#[allow(dead_code)]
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

#[allow(dead_code)]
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
    fn relative_db_path_round_trip() {
        let home = Path::new("/mnt/d/ytrs");
        let full = home.join("downloads").join("My List").join("video.mp4");
        let rel = to_relative_db_path(home, &full).unwrap();
        assert_eq!(rel, "downloads/My List/video.mp4");
        assert_eq!(from_relative_db_path(home, &rel), full);
    }
}
