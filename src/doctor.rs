use anyhow::{anyhow, Result};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::home::{self, Home, ToolOverrides};

struct ToolSpec {
    label: &'static str,
    exe_name: &'static str,
    version_args: &'static [&'static str],
}

const TOOLS: &[ToolSpec] = &[
    ToolSpec {
        label: "yt-dlp",
        exe_name: "yt-dlp",
        version_args: &["--version"],
    },
    ToolSpec {
        label: "ffmpeg",
        exe_name: "ffmpeg",
        version_args: &["-version"],
    },
    ToolSpec {
        label: "ffprobe",
        exe_name: "ffprobe",
        version_args: &["-version"],
    },
    ToolSpec {
        label: "deno",
        exe_name: "deno",
        version_args: &["--version"],
    },
];

pub fn run_doctor() -> Result<()> {
    let mut ok = true;

    let local_cfg = home::load_local_config().unwrap_or_default();
    let local_cfg_path = home::local_config_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "(unknown)".to_string());
    println!("Local config: {local_cfg_path}");

    println!("\nHome folder:");
    match home::load_home() {
        Ok(h) => {
            println!(
                "  [OK]   path   : {} (from {})",
                h.root.display(),
                h.root_source
            );
            println!(
                "  [OK]   config : quality={}, fragments={}, delay={}s",
                h.config.default_quality, h.config.concurrent_fragments, h.config.delay_seconds
            );
            if !check_home(&h) {
                ok = false;
            }
        }
        Err(err) => {
            println!("  [FAIL] {err}");
            ok = false;
        }
    }

    println!("\nExternal tools:");
    for spec in TOOLS {
        let override_path = get_override(&local_cfg.tools, spec.label);
        if !check_tool(spec, override_path) {
            ok = false;
        }
    }

    println!();
    if ok {
        println!("Doctor result: all checks passed.");
        Ok(())
    } else {
        Err(anyhow!("one or more doctor checks failed"))
    }
}

fn check_home(home: &Home) -> bool {
    let mut ok = true;
    for (label, path) in [
        ("config.toml", home.config_path()),
        ("ytrs.db", home.db_path()),
        ("downloads/", home.downloads_dir()),
        (".partial/", home.partial_dir()),
    ] {
        if path.exists() {
            println!("  [OK]   {label:<12}: present");
        } else {
            println!("  [WARN] {label:<12}: missing ({})", path.display());
            ok = false;
        }
    }

    match probe_writable(&home.root) {
        Ok(()) => println!("  [OK]   writable    : yes"),
        Err(err) => {
            println!("  [FAIL] writable    : no ({err})");
            if cfg!(target_os = "linux") && should_hint_fast_startup(&err) {
                println!(
                    "         hint: if this is a shared NTFS drive, disable Windows Fast Startup \
                     and do a full shutdown in Windows."
                );
            }
            ok = false;
        }
    }

    ok
}

fn should_hint_fast_startup(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::PermissionDenied
    )
}

fn probe_writable(dir: &Path) -> io::Result<()> {
    let probe = dir.join(format!(".ytrs_write_probe_{}", std::process::id()));
    fs::write(&probe, b"ok")?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

/// Resolves an external tool path using local overrides first, then `PATH`.
pub fn resolve_tool(overrides: &ToolOverrides, label: &str) -> Option<PathBuf> {
    let override_path = get_override(overrides, label);
    resolve_tool_path(label, override_path)
}

/// Resolves an external tool path or returns a helpful error.
pub fn require_tool(overrides: &ToolOverrides, label: &str) -> Result<PathBuf> {
    resolve_tool(overrides, label).ok_or_else(|| {
        anyhow!("required tool '{label}' not found (run `ytrs doctor` to check setup)")
    })
}

fn get_override<'a>(overrides: &'a ToolOverrides, label: &str) -> Option<&'a Path> {
    match label {
        "yt-dlp" => overrides.yt_dlp.as_deref(),
        "ffmpeg" => overrides.ffmpeg.as_deref(),
        "ffprobe" => overrides.ffprobe.as_deref(),
        "deno" => overrides.deno.as_deref(),
        _ => None,
    }
}

fn resolve_tool_path(exe_name: &str, override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = override_path {
        if p.exists() {
            return Some(p.to_path_buf());
        }
        return None;
    }
    which::which(exe_name).ok()
}

fn check_tool(spec: &ToolSpec, override_path: Option<&Path>) -> bool {
    let Some(path) = resolve_tool_path(spec.exe_name, override_path) else {
        match override_path {
            Some(p) => println!(
                "  [FAIL] {:<8}: override not found ({})",
                spec.label,
                p.display()
            ),
            None => println!("  [FAIL] {:<8}: not found on PATH", spec.label),
        }
        return false;
    };

    let output = Command::new(&path).args(spec.version_args).output();
    let version_line = match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            stdout
                .lines()
                .next()
                .or_else(|| stderr.lines().next())
                .unwrap_or("(unknown)")
                .trim()
                .to_string()
        }
        Ok(out) => {
            println!(
                "  [FAIL] {:<8}: {} (exited with {})",
                spec.label,
                path.display(),
                out.status
            );
            return false;
        }
        Err(err) => {
            println!("  [FAIL] {:<8}: {} ({err})", spec.label, path.display());
            return false;
        }
    };

    println!(
        "  [OK]   {:<8}: {} ({})",
        spec.label,
        version_line,
        path.display()
    );

    if spec.label == "yt-dlp" && looks_like_system_ytdlp(&path) {
        println!(
            "         warn: looks like a system package ({}); install the official standalone \
             binary so `ytrs update` works.",
            path.display()
        );
    }

    if spec.label == "deno" {
        match parse_deno_major_minor(&version_line) {
            Some((major, minor)) if (major, minor) >= (2, 3) => {}
            Some((major, minor)) => {
                println!("         warn: Deno {major}.{minor} detected; Deno 2.3+ is recommended.");
                return false;
            }
            None => {
                println!("         warn: could not parse Deno version.");
            }
        }
    }

    true
}

pub fn looks_like_system_ytdlp(path: &Path) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let s = path.to_string_lossy();
    s == "/usr/bin/yt-dlp" || s.contains("/dist-packages/") || s.contains("/site-packages/")
}

fn parse_deno_major_minor(version_line: &str) -> Option<(u32, u32)> {
    let ver = version_line
        .split_whitespace()
        .find(|tok| tok.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let mut parts = ver.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    Some((major, minor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_deno_version_line() {
        assert_eq!(
            parse_deno_major_minor("deno 2.9.10 (stable, release, x86_64-unknown-linux-gnu)"),
            Some((2, 9))
        );
        assert_eq!(parse_deno_major_minor("deno 2.3.0"), Some((2, 3)));
        assert_eq!(parse_deno_major_minor("deno 1.46.3"), Some((1, 46)));
    }
}
