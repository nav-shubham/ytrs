use anyhow::{Context, Result};
use serde_json::Value;
use std::fmt;
use std::path::Path;

pub const GIB: u64 = 1024 * 1024 * 1024;
pub const DISK_FULL_EXIT_CODE: i32 = 3;

/// Sentinel error returned when a run stops due to insufficient disk space (exit code 3).
#[derive(Debug)]
pub struct DiskFullExit(pub String);

impl fmt::Display for DiskFullExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DiskFullExit {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceCheck {
    Ok { available: u64, required: u64 },
    Short { available: u64, required: u64 },
}

/// Estimates download size from yt-dlp `-J` output:
/// sums `filesize` or `filesize_approx` over `requested_formats`,
/// falling back to the top-level `filesize` or `filesize_approx`.
pub fn estimate_download_size(info_json: &Value) -> Option<u64> {
    if let Some(req_formats) = info_json.get("requested_formats").and_then(Value::as_array) {
        if !req_formats.is_empty() {
            let mut sum = 0u64;
            let mut found_any = false;
            for fmt in req_formats {
                if let Some(sz) = entry_size(fmt) {
                    sum = sum.saturating_add(sz);
                    found_any = true;
                }
            }
            if found_any {
                return Some(sum);
            }
        }
    }
    entry_size(info_json)
}

fn entry_size(val: &Value) -> Option<u64> {
    val.get("filesize")
        .and_then(Value::as_u64)
        .or_else(|| val.get("filesize_approx").and_then(Value::as_u64))
}

/// Computes required free space in bytes:
/// `2 * estimate + min_free_gb` (merging and post-processing need temporary copies),
/// or `min_free_gb` if the size is unknown.
pub fn required_free_bytes(estimate_bytes: Option<u64>, min_free_gb: u64) -> u64 {
    let min_bytes = min_free_gb.saturating_mul(GIB);
    match estimate_bytes {
        Some(est) => est.saturating_mul(2).saturating_add(min_bytes),
        None => min_bytes,
    }
}

/// Returns free bytes available on the filesystem containing `path`.
pub fn available_space(path: &Path) -> Result<u64> {
    fs4::available_space(path)
        .with_context(|| format!("failed to check free disk space on {}", path.display()))
}

/// Checks whether the drive holding `home_root` has enough free space.
pub fn check_space(
    home_root: &Path,
    estimate_bytes: Option<u64>,
    min_free_gb: u64,
) -> Result<SpaceCheck> {
    let available = available_space(home_root)?;
    let required = required_free_bytes(estimate_bytes, min_free_gb);
    if available < required {
        Ok(SpaceCheck::Short {
            available,
            required,
        })
    } else {
        Ok(SpaceCheck::Ok {
            available,
            required,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_space_doubles_estimate_plus_min_free() {
        let est = 500 * 1024 * 1024;
        assert_eq!(required_free_bytes(Some(est), 2), 2 * est + 2 * GIB);
    }

    #[test]
    fn required_space_falls_back_to_min_free_when_unknown() {
        assert_eq!(required_free_bytes(None, 2), 2 * GIB);
        assert_eq!(required_free_bytes(None, 5), 5 * GIB);
    }

    #[test]
    fn estimate_sums_requested_formats_else_top_level() {
        let merged = serde_json::json!({
            "requested_formats": [
                { "format_id": "137", "filesize": 100_000 },
                { "format_id": "140", "filesize_approx": 25_000 }
            ],
            "filesize": 999_999
        });
        assert_eq!(estimate_download_size(&merged), Some(125_000));

        let single = serde_json::json!({
            "filesize_approx": 50_000
        });
        assert_eq!(estimate_download_size(&single), Some(50_000));

        let missing = serde_json::json!({
            "requested_formats": [{ "format_id": "18" }]
        });
        assert_eq!(estimate_download_size(&missing), None);
    }
}
