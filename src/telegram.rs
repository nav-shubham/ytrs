use anyhow::{anyhow, Context, Result};
use std::io::{self, Write};
use std::time::Duration;

use crate::home::{self, TelegramConfig};

const TIMEOUT_SECS: u64 = 10;

/// Interactively configures Telegram bot token and chat ID in per-OS `local.toml` (0600).
pub fn setup() -> Result<()> {
    let token = prompt_line("Telegram bot token: ")?;
    if token.is_empty() {
        return Err(anyhow!("bot token cannot be empty"));
    }
    let chat_id = prompt_line("Telegram chat ID: ")?;
    if chat_id.is_empty() {
        return Err(anyhow!("chat ID cannot be empty"));
    }

    let mut local = home::load_local_config().unwrap_or_default();
    local.telegram = Some(TelegramConfig {
        bot_token: token,
        chat_id,
    });
    let path = home::save_local_config(&local)?;
    println!(
        "Telegram settings saved to {} (private permissions).",
        path.display()
    );
    Ok(())
}

/// Removes Telegram settings from per-OS `local.toml`.
pub fn turn_off() -> Result<()> {
    let mut local = home::load_local_config().unwrap_or_default();
    local.telegram = None;
    let path = home::save_local_config(&local)?;
    println!("Telegram notifications disabled ({}).", path.display());
    Ok(())
}

/// Sends a test notification and fails clearly if unconfigured or rejected.
pub fn send_test() -> Result<()> {
    let local = home::load_local_config()?;
    let cfg = local
        .telegram
        .as_ref()
        .ok_or_else(|| anyhow!("Telegram is not configured. Run `ytrs telegram setup`."))?;
    send_message(cfg, "ytrs: Telegram test notification OK")?;
    println!("Telegram test message sent.");
    Ok(())
}

/// Best-effort notification: warns on failure, never prints the bot token, never returns Err.
pub fn notify_best_effort(cfg: Option<&TelegramConfig>, text: &str) {
    let Some(tg) = cfg else {
        return;
    };
    if let Err(err) = send_message(tg, text) {
        eprintln!("warn: Telegram notification failed: {err}");
    }
}

fn send_message(cfg: &TelegramConfig, text: &str) -> Result<()> {
    let url = format!("https://api.telegram.org/bot{}/sendMessage", cfg.bot_token);
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(TIMEOUT_SECS))
        .build();

    let payload = serde_json::json!({
        "chat_id": cfg.chat_id,
        "text": text,
    });

    match agent.post(&url).send_json(payload) {
        Ok(resp) => {
            if (200..300).contains(&resp.status()) {
                Ok(())
            } else {
                Err(anyhow!("HTTP {}", resp.status()))
            }
        }
        // Never bubble up ureq::Error verbatim because its Display/Debug can contain the URL token.
        Err(ureq::Error::Status(code, _)) => Err(anyhow!("HTTP {code}")),
        Err(ureq::Error::Transport(t)) => Err(anyhow!("network error ({:?})", t.kind())),
    }
}

fn prompt_line(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush().context("failed to flush stdout")?;
    let mut buf = String::new();
    io::stdin()
        .read_line(&mut buf)
        .context("failed to read input")?;
    Ok(buf.trim().to_string())
}
