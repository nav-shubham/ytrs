use anyhow::{anyhow, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

use crate::home;

const HTTP_ONLY_PREFIX: &str = "#HttpOnly_";

/// Filters a Netscape cookies.txt string to keep only `youtube.com` cookies.
/// Validates the Netscape header and treats `#HttpOnly_` lines as cookies, not comments.
pub fn filter_youtube_cookies(raw: &str) -> Result<(String, usize)> {
    let mut lines = raw.lines();
    let first_non_empty = lines
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| anyhow!("cookies file is empty"))?;

    let header = first_non_empty.trim_start_matches('\u{feff}').trim();
    if !header.starts_with("# Netscape HTTP Cookie File")
        && !header.starts_with("# HTTP Cookie File")
    {
        return Err(anyhow!(
            "invalid cookies file: missing Netscape HTTP Cookie File header"
        ));
    }

    let mut out = vec!["# Netscape HTTP Cookie File".to_string()];
    let mut kept = 0usize;

    for line in lines {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.trim().is_empty() {
            continue;
        }
        if let Some(after_prefix) = trimmed.strip_prefix(HTTP_ONLY_PREFIX) {
            if is_youtube_cookie_line(after_prefix) {
                out.push(trimmed.to_string());
                kept += 1;
            }
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        if is_youtube_cookie_line(trimmed) {
            out.push(trimmed.to_string());
            kept += 1;
        }
    }

    let mut content = out.join("\n");
    content.push('\n');
    Ok((content, kept))
}

fn is_youtube_cookie_line(line: &str) -> bool {
    let mut cols = line.split('\t');
    let Some(domain_raw) = cols.next() else {
        return false;
    };
    let domain = domain_raw
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    domain == "youtube.com" || domain.ends_with(".youtube.com")
}

/// Imports and filters cookies from `src_file` into the per-OS local config dir (mode 0600).
pub fn import_cookies(src_file: &Path) -> Result<()> {
    let raw = fs::read_to_string(src_file)
        .with_context(|| format!("failed to read cookies file {}", src_file.display()))?;
    let (filtered, count) = filter_youtube_cookies(&raw)?;
    if count == 0 {
        return Err(anyhow!("no youtube.com cookies found in input file"));
    }

    let dest = home::local_cookies_path()?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create config dir {}", parent.display()))?;
    }
    fs::write(&dest, filtered)
        .with_context(|| format!("failed to write cookies to {}", dest.display()))?;
    home::set_private_permissions(&dest)?;

    println!(
        "Imported {count} youtube.com cookie(s) to {}",
        dest.display()
    );
    println!(
        "Important: delete the original exported file now ({}).",
        src_file.display()
    );
    Ok(())
}

/// Prints status for locally imported cookies (never prints cookie contents).
pub fn show_status() -> Result<()> {
    let path = home::local_cookies_path()?;
    if !path.exists() {
        println!("Cookies: not imported ({})", path.display());
        return Ok(());
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("failed to read cookies file {}", path.display()))?;
    let count = count_cookie_lines(&raw);
    println!("Cookies: present ({})", path.display());
    println!("  youtube.com entries: {count}");
    Ok(())
}

/// Deletes locally imported cookies.
pub fn remove_cookies() -> Result<()> {
    let path = home::local_cookies_path()?;
    if path.exists() {
        fs::remove_file(&path).with_context(|| format!("failed to remove {}", path.display()))?;
        println!("Removed cookies from {}", path.display());
    } else {
        println!("No cookies file to remove ({}).", path.display());
    }
    Ok(())
}

/// Returns the local cookies path if present, otherwise an error.
pub fn require_cookies_path() -> Result<PathBuf> {
    let path = home::local_cookies_path()?;
    if path.exists() {
        Ok(path)
    } else {
        Err(anyhow!(
            "--cookies requested, but no cookies imported on this OS. Run `ytrs cookies import <file>`."
        ))
    }
}

fn count_cookie_lines(raw: &str) -> usize {
    raw.lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && (t.starts_with(HTTP_ONLY_PREFIX) || !t.starts_with('#'))
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_youtube_only_and_keeps_httponly() {
        let input = "\
# Netscape HTTP Cookie File
# regular comment
.google.com\tTRUE\t/\tTRUE\t9999\tNID\tsecret
.youtube.com\tTRUE\t/\tTRUE\t9999\tVISITOR\tval1
#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t9999\tSID\tval2
#HttpOnly_.example.com\tTRUE\t/\tTRUE\t9999\tOTHER\tval3
music.youtube.com\tFALSE\t/\tTRUE\t9999\tPREF\tval4
notyoutube.com\tTRUE\t/\tTRUE\t9999\tBAD\tval5
";
        let (out, count) = filter_youtube_cookies(input).unwrap();
        assert_eq!(count, 3);
        assert!(out.contains(".youtube.com\tTRUE\t/\tTRUE\t9999\tVISITOR\tval1"));
        assert!(out.contains("#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t9999\tSID\tval2"));
        assert!(out.contains("music.youtube.com\tFALSE\t/\tTRUE\t9999\tPREF\tval4"));
        assert!(!out.contains("google.com"));
        assert!(!out.contains("example.com"));
        assert!(!out.contains("notyoutube.com"));
    }

    #[test]
    fn rejects_missing_netscape_header() {
        let bad = ".youtube.com\tTRUE\t/\tTRUE\t9999\tSID\tval\n";
        assert!(filter_youtube_cookies(bad).is_err());
    }
}
