# ytrs (v3)

A lightweight Rust CLI YouTube download queue manager that wraps `yt-dlp`, designed for dual-boot **Windows + Linux** laptops sharing a single NTFS drive.

- No async runtime, no shell command strings (`std::process::Command` with argument arrays).
- One SQLite database (`DELETE` journal mode, never WAL) with relative `/` paths so a playlist interrupted on one OS resumes cleanly on the other.
- Prefers H.264/AAC MP4 for smooth playback on older hardware.
- Embeds metadata, chapters, and JPEG thumbnails automatically, and strips SponsorBlock `sponsor` segments (without slow re-encoding).

## One-Command Install

**Windows 10/11 (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/nav-shubham/ytrs/main/install.ps1 | iex
```

**Linux Mint / Ubuntu:**

```bash
curl -fsSL https://raw.githubusercontent.com/nav-shubham/ytrs/main/install.sh | sh
```

Both installers verify SHA-256 checksums for `ytrs` and `yt-dlp`, install Deno and `ffmpeg` if missing, attach your shared home folder with `ytrs init` (saving absolute tool paths in `local.toml`), optionally schedule a daily `ytrs run`, and run `ytrs doctor`. They are safe to re-run and never duplicate PATH or schedule entries.

## Commands

```text
ytrs init <folder>
ytrs doctor
ytrs info <url> [--cookies]
ytrs add <url> | --file <links.txt> [--get video,audio,subs,transcript] [-q 1080|720] [--lang <code>] [--keep-sponsors] [--cookies] [--playlist]
ytrs run [--ignore-quota]
ytrs get <url> [--get video,audio,subs,transcript] [-q 1080|720] [--lang <code>] [--keep-sponsors] [--cookies]
ytrs list [--status queued|downloading|done|failed]
ytrs retry [id | --failed] [--cookies]
ytrs remove <id>
ytrs update [--check | --rollback | --channel stable|nightly]
ytrs cookies import <file> | status | remove
ytrs telegram setup | test | off
```

Notes:
- `--get` accepts any comma-separated combination of `video`, `audio`, `subs`, `transcript` (default: `video`). It replaces v1's `-q audio`; `-q` now sets video height only (`1080` or `720`).
- `--file` reads one URL per line, ignoring blank lines and `#` comments, reports bad lines, and continues.
- `get` ignores `daily_quota` but counts toward today's quota once finished.
- `transcript` parses `json3` captions into UTF-8 clean paragraphs (`<title> [<id>].<lang>.txt`) and timestamped lines (`<title> [<id>].<lang>.timestamped.txt`), then deletes the `.json3` file. Hindi and other scripts are preserved.

## Shared Home Layout

```text
<home>/
  config.toml    # Shared defaults & behaviour
  ytrs.db        # SQLite queue (schema v2, DELETE journal mode)
  downloads/     # Finished videos, audio, subs, transcripts, playlist subfolders
  .partial/      # Temporary in-progress files
```

Default `config.toml`:

```toml
default_quality = "720"
concurrent_fragments = 4
delay_seconds = 5
daily_quota = 5           # distinct videos per local day, 0 = unlimited
sub_lang = ""             # empty = video's original language
skip_sponsors = true
notify_each_video = false
auto_repair = true        # auto-update yt-dlp once per 24h on repairable errors/warnings
ytdlp_channel = "stable"  # stable or nightly
min_free_gb = 2           # minimum free space buffer on the <home> drive (GiB)
```

Each OS stores only the pointer to `<home>`, optional absolute tool overrides, and optional Telegram credentials in its private local config file (`0600` on Linux):

- **Linux:** `~/.config/ytrs/local.toml`
- **Windows:** `%APPDATA%\ytrs\config\local.toml`

Set `YTRS_HOME` to override `<home>` temporarily.

Example `local.toml`:

```toml
home = "/mnt/d/ytrs"

[tools]
# Save absolute paths here when scheduling via cron (minimal PATH)
yt_dlp = "/home/user/.local/bin/yt-dlp"
ffmpeg = "/home/user/.local/bin/ffmpeg"
ffprobe = "/home/user/.local/bin/ffprobe"
deno = "/home/user/.local/bin/deno"
```

## Installing Required Tools

`ytrs` requires the **official standalone `yt-dlp` binary** (not `apt`/`pip`), `ffmpeg`, `ffprobe`, and **Deno 2.3+**.

### Linux Mint / Ubuntu

```bash
mkdir -p ~/.local/bin

# 1. Official standalone yt-dlp (supports `ytrs update [--check | --rollback | --channel stable|nightly]` / `yt-dlp -U`)
curl -fsSL https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux \
  -o ~/.local/bin/yt-dlp
chmod +x ~/.local/bin/yt-dlp

# 2. Deno 2.3+
curl -fsSL https://deno.land/install.sh | sh

# 3. ffmpeg + ffprobe
sudo apt install ffmpeg
```

Ensure `~/.local/bin` (and `~/.deno/bin` if Deno installed there) is on your `PATH`, then verify with `ytrs doctor`.

### Windows

Using `winget` in PowerShell:

```powershell
# 1. Official standalone yt-dlp
winget install yt-dlp.yt-dlp

# 2. Deno 2.3+
winget install DenoLand.Deno

# 3. ffmpeg + ffprobe
winget install Gyan.FFmpeg
```

Restart your terminal and run `ytrs doctor`.

## Cookies (Optional, Per-OS Only)

Cookies are **off by default** and never stored on the shared drive. They are saved in the OS local config dir (`0600` on Linux) and filtered to keep only `youtube.com` entries (including `#HttpOnly_` cookies).

To export cleanly with **Get cookies.txt LOCALLY**:

1. Allow the extension to run in **private/incognito windows**.
2. Open a new private window and sign in to YouTube.
3. In the **same tab**, visit `https://www.youtube.com/robots.txt`.
4. Export cookies using the extension.
5. Close the private window immediately.
6. Import on each OS:
   ```bash
   ytrs cookies import ~/Downloads/cookies.txt
   ```
7. **Delete the original exported `cookies.txt` right away.**

Then use `--cookies` on `add`, `get`, `info`, or `retry <id> --cookies`. Manage with `ytrs cookies status` and `ytrs cookies remove`.

## Telegram Notifications (Optional, Per-OS Only)

```bash
ytrs telegram setup   # prompts for bot token and chat ID (stored 0600 in local.toml)
ytrs telegram test    # sends a test message
ytrs telegram off     # disables notifications
```

`ytrs` notifies on final failures, daily quota reached, run summary (`done` / `failed` / `remaining`), and each video when `notify_each_video = true`.

## Self-Repair & Disk Space Guard

- Every `video` or `audio` download runs a `-J` preflight with the same format arguments as the download.
- Signature or `n` challenge warnings in preflight trigger repair before downloading so low-quality files are never saved as `done`.
- Repairable errors (`Signature solving failed`, `n challenge solving failed`, `Unable to extract`, `Requested format is not available`, HTTP 403) check Deno, update `yt-dlp` (at most once per 24 hours per OS, paused after a rollback until the next manual update), send a Telegram message, and retry the item once without counting toward the 3 attempts.
- Permanent per-video errors (private, deleted, members-only, age-restricted, region-blocked) fail immediately without updating.
- Global stop errors (no network, HTTP 429, disk full) keep items queued without counting an attempt and stop the run.
- Disk space guard requires `2 × estimate + min_free_gb` (or `min_free_gb` if unknown) on the drive holding `<home>` (skipped for `subs`/`transcript`-only items). On low disk space or out-of-space errors, partial files are kept, Telegram is notified, and `ytrs` exits with code **3**.

## Updating

```text
ytrs update                        # update yt-dlp, Deno, and ytrs (reports ffmpeg version)
ytrs update --check                # show installed and latest versions only
ytrs update --rollback             # restore previous yt-dlp version & pause auto-repair
ytrs update --channel stable|nightly
```

`ytrs` self-updates verify `SHA256SUMS`, back up the previous binary as `ytrs.old`, and never replace on a checksum mismatch.

## Scheduling `ytrs run`

### Linux (`cron`)

`cron` runs with a minimal `PATH`, so first set absolute paths under `[tools]` in `~/.config/ytrs/local.toml` (see example above). Then edit `crontab -e`:

```cron
# Run every hour
0 * * * * /home/<you>/.local/bin/ytrs run >> /home/<you>/.cache/ytrs-cron.log 2>&1
```

### Windows (Task Scheduler)

1. Open **Task Scheduler** → **Create Basic Task**.
2. Set your trigger (e.g. Daily or Hourly).
3. Action: **Start a program**:
   - Program/script: `C:\path\to\ytrs.exe`
   - Add arguments: `run`
4. Ensure `yt-dlp.exe`, `ffmpeg.exe`, `ffprobe.exe`, and `deno.exe` are either on the user `PATH` or configured under `[tools]` in `%APPDATA%\ytrs\config\local.toml`.

## Dual-Boot Notes

1. **Disable Windows Fast Startup** (`Control Panel -> Power Options -> Choose what the power buttons do -> uncheck Turn on fast startup`) and do a full shutdown before booting Linux, otherwise the shared NTFS partition mounts read-only.
2. **Initialize once per OS** pointing at the same shared folder:
   - Linux: `ytrs init /mnt/d/ytrs`
   - Windows: `ytrs init D:\ytrs`
3. Existing v1 databases migrate automatically to v2 inside a single transaction using `PRAGMA user_version`.

## Building

Prebuilt release binaries for **Linux (`x86_64`)** and **Windows (`x86_64`)** are built automatically via GitHub Actions on every push to `main`.

If building locally, keep `CARGO_TARGET_DIR` on each OS's native partition:

```bash
# Linux
CARGO_TARGET_DIR="$HOME/.cache/ytrs-target" cargo build --release

# Windows PowerShell
$env:CARGO_TARGET_DIR="$env:LOCALAPPDATA\ytrs-target"
cargo build --release
```

## License

MIT
