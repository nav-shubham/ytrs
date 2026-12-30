# ytrs

A lightweight Rust CLI YouTube download queue manager that wraps `yt-dlp`, designed for dual-boot **Windows + Linux** laptops sharing a single NTFS drive.

- No async runtime, no shell command strings (`std::process::Command` with argument arrays).
- One SQLite database (`DELETE` journal mode, never WAL) and relative `/` paths so a playlist interrupted on one OS resumes cleanly on the other.
- Prefers H.264/AAC MP4 for smooth playback on older hardware.

## Commands

```text
ytrs init <folder>                      Create or attach the shared home folder
ytrs doctor                             Check tools, versions, and home writability
ytrs info <url>                         Title, duration, qualities, approx size
ytrs add <url> [-q 1080|720|audio] [--playlist]
ytrs run                                Process the queue (one at a time)
ytrs get <url> [-q 1080|720|audio]      Add and download just this link
ytrs list [--status queued|done|failed] List queue items
ytrs retry [id | --failed]              Re-queue failed/interrupted items
ytrs remove <id>                        Remove queue entry (keeps downloaded file)
ytrs update                             Run yt-dlp -U and print the new version
```

## Shared Home Layout

```text
<home>/
  config.toml    # default_quality, concurrent_fragments = 4, delay_seconds = 5
  ytrs.db        # SQLite queue (DELETE journal mode)
  downloads/     # Single videos & sanitized playlist subfolders
  .partial/      # Temporary in-progress files
```

Each OS stores only the pointer to `<home>` (and optional per-OS tool path overrides) in its local config file:

- **Linux:** `~/.config/ytrs/local.toml`
- **Windows:** `%APPDATA%\ytrs\config\local.toml`

Set `YTRS_HOME` to override the home location temporarily.

Example `local.toml`:

```toml
home = "/mnt/d/ytrs"

[tools]
# Optional per-OS overrides (never stored in shared config.toml)
# yt_dlp = "/home/user/.local/bin/yt-dlp"
# ffmpeg = "/home/user/.local/bin/ffmpeg"
# ffprobe = "/home/user/.local/bin/ffprobe"
# deno = "/home/user/.local/bin/deno"
```

## Installing Required Tools

`ytrs` requires the **official standalone `yt-dlp` binary** (not `apt`/`pip`), `ffmpeg`, `ffprobe`, and **Deno 2.3+**.

### Linux Mint / Ubuntu

```bash
mkdir -p ~/.local/bin

# 1. Official standalone yt-dlp (supports `ytrs update` / `yt-dlp -U`)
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

Using `winget` in PowerShell (or download binaries directly and place them on `PATH`):

```powershell
# 1. Official standalone yt-dlp
winget install yt-dlp.yt-dlp

# 2. Deno 2.3+
winget install DenoLand.Deno

# 3. ffmpeg + ffprobe
winget install Gyan.FFmpeg
```

Restart your terminal and run `ytrs doctor`.

## Dual-Boot Notes

1. **Disable Windows Fast Startup** (`Control Panel -> Power Options -> Choose what the power buttons do -> uncheck Turn on fast startup`) and do a full shutdown before booting Linux, otherwise the shared NTFS partition mounts read-only.
2. **Initialize once per OS** pointing at the same shared folder:
   - Linux: `ytrs init /mnt/d/ytrs`
   - Windows: `ytrs init D:\ytrs`
3. **Resume across OSes:** If a playlist download is interrupted by Ctrl+C or a crash/power cut, the next `ytrs run` on either OS takes the OS file lock (`.ytrs.lock`), resets stale `downloading` rows back to `queued`, and continues where it left off.

## Building

Prebuilt release binaries for both **Linux (`x86_64`)** and **Windows (`x86_64`)** are built automatically via GitHub Actions on every push to `main`.

If building locally, keep `CARGO_TARGET_DIR` on each OS's own native partition (not the shared NTFS drive):

```bash
# Linux
CARGO_TARGET_DIR="$HOME/.cache/ytrs-target" cargo build --release

# Windows PowerShell
$env:CARGO_TARGET_DIR="$env:LOCALAPPDATA\ytrs-target"
cargo build --release
```

## License

MIT
