use anyhow::{Context, Result};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const PAUSE_BREAK_MS: u64 = 2_500;
const MAX_PARAGRAPH_MS: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionCue {
    pub start_ms: u64,
    pub text: String,
}

/// Parses YouTube `json3` subtitles into clean caption cues (UTF-8, preserves Hindi/etc.).
pub fn parse_json3(raw: &str) -> Result<Vec<CaptionCue>> {
    let val: Value = serde_json::from_str(raw).context("failed to parse json3 subtitles")?;
    let events = val
        .get("events")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut cues = Vec::new();
    for event in events {
        let Some(segs) = event.get("segs").and_then(Value::as_array) else {
            continue;
        };
        let mut combined = String::new();
        for seg in segs {
            let Some(utf8) = seg.get("utf8").and_then(Value::as_str) else {
                continue;
            };
            // Skip empty and newline-only segments.
            if utf8.is_empty() || utf8.chars().all(|c| c == '\n' || c == '\r') {
                continue;
            }
            let cleaned = utf8.replace(['\r', '\n'], " ");
            combined.push_str(&cleaned);
        }

        let text = collapse_spaces(&combined);
        if text.is_empty() {
            continue;
        }
        let start_ms = event
            .get("tStartMs")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        cues.push(CaptionCue { start_ms, text });
    }

    Ok(cues)
}

fn collapse_spaces(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Formats cues as clean paragraphs breaking on pauses (>= 2.5 s) or roughly every 60 s.
pub fn format_clean_text(cues: &[CaptionCue]) -> String {
    if cues.is_empty() {
        return String::new();
    }

    let mut paragraphs: Vec<String> = Vec::new();
    let mut current: Vec<&str> = vec![cues[0].text.as_str()];
    let mut para_start_ms = cues[0].start_ms;
    let mut prev_ms = cues[0].start_ms;

    for cue in &cues[1..] {
        let pause = cue.start_ms.saturating_sub(prev_ms);
        let elapsed = cue.start_ms.saturating_sub(para_start_ms);
        if pause >= PAUSE_BREAK_MS || elapsed >= MAX_PARAGRAPH_MS {
            paragraphs.push(current.join(" "));
            current.clear();
            para_start_ms = cue.start_ms;
        }
        current.push(cue.text.as_str());
        prev_ms = cue.start_ms;
    }
    if !current.is_empty() {
        paragraphs.push(current.join(" "));
    }

    let mut out = paragraphs.join("\n\n");
    out.push('\n');
    out
}

/// Formats cues as `[hh:mm:ss] text` per caption.
pub fn format_timestamped_text(cues: &[CaptionCue]) -> String {
    let mut out = String::new();
    for cue in cues {
        let total_secs = cue.start_ms / 1000;
        let h = total_secs / 3600;
        let m = (total_secs % 3600) / 60;
        let s = total_secs % 60;
        out.push_str(&format!("[{h:02}:{m:02}:{s:02}] {}\n", cue.text));
    }
    out
}

/// Reads `json3_path`, writes `<base>.<lang>.txt` and `<base>.<lang>.timestamped.txt`,
/// and deletes the `.json3` file afterwards.
pub fn convert_json3_file(json3_path: &Path, lang: &str) -> Result<(PathBuf, PathBuf)> {
    let raw = fs::read_to_string(json3_path)
        .with_context(|| format!("failed to read json3 file {}", json3_path.display()))?;
    let cues = parse_json3(&raw)?;

    let base_stem = strip_json3_and_lang(json3_path, lang);
    let parent = json3_path.parent().unwrap_or_else(|| Path::new("."));
    let txt_path = parent.join(format!("{base_stem}.{lang}.txt"));
    let ts_path = parent.join(format!("{base_stem}.{lang}.timestamped.txt"));

    fs::write(&txt_path, format_clean_text(&cues))
        .with_context(|| format!("failed to write {}", txt_path.display()))?;
    fs::write(&ts_path, format_timestamped_text(&cues))
        .with_context(|| format!("failed to write {}", ts_path.display()))?;
    let _ = fs::remove_file(json3_path);

    Ok((txt_path, ts_path))
}

fn strip_json3_and_lang(path: &Path, lang: &str) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("transcript");
    let without_json3 = name.strip_suffix(".json3").unwrap_or(name);
    let lang_suffix = format!(".{lang}");
    without_json3
        .strip_suffix(&lang_suffix)
        .unwrap_or(without_json3)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json3_preserves_hindi_and_skips_empty_segs() {
        let json3 = r#"{
            "events": [
                { "tStartMs": 0, "segs": [{ "utf8": "\n" }] },
                { "tStartMs": 1000, "segs": [{ "utf8": "नमस्ते " }, { "utf8": "दोस्तों\n" }] },
                { "tStartMs": 2000, "segs": [{ "utf8": "   \n  " }] },
                { "tStartMs": 6000, "segs": [{ "utf8": "यह दूसरा" }, { "utf8": " वाक्य है" }] },
                { "tStartMs": 67000, "segs": [{ "utf8": "एक मिनट बाद" }] }
            ]
        }"#;

        let cues = parse_json3(json3).unwrap();
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].text, "नमस्ते दोस्तों");
        assert_eq!(cues[1].text, "यह दूसरा वाक्य है");
        assert_eq!(cues[2].text, "एक मिनट बाद");

        let clean = format_clean_text(&cues);
        assert_eq!(clean, "नमस्ते दोस्तों\n\nयह दूसरा वाक्य है\n\nएक मिनट बाद\n");

        let ts = format_timestamped_text(&cues);
        assert_eq!(
            ts,
            "[00:00:01] नमस्ते दोस्तों\n[00:00:06] यह दूसरा वाक्य है\n[00:01:07] एक मिनट बाद\n"
        );
    }

    #[test]
    fn breaks_paragraph_at_sixty_seconds_even_without_pause() {
        let cues = vec![
            CaptionCue {
                start_ms: 0,
                text: "Start".to_string(),
            },
            CaptionCue {
                start_ms: 30_000,
                text: "Middle".to_string(),
            },
            CaptionCue {
                start_ms: 60_500,
                text: "Next".to_string(),
            },
        ];
        // Note: pause 30s already triggers break; test tight 1s spacing across 60s.
        let _ = cues;
        let dense: Vec<CaptionCue> = (0..65)
            .map(|i| CaptionCue {
                start_ms: i * 1000,
                text: format!("w{i}"),
            })
            .collect();
        let clean = format_clean_text(&dense);
        assert!(clean.contains("w59\n\nw60"));
    }
}
