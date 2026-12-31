#!/bin/sh
set -eu

main() {
    ytrs_repo="nav-shubham/ytrs"
    ytdlp_repo="yt-dlp/yt-dlp"
    bin_dir="$HOME/.local/bin"
    ytrs_bin="$bin_dir/ytrs"
    ytdlp_bin="$bin_dir/yt-dlp"
    ytrs_asset="ytrs-linux-x86_64"
    ytdlp_asset="yt-dlp_linux"
    deno_dir="$HOME/.deno/bin"
    ua="ytrs-installer/1.0"

    if ! command -v curl >/dev/null 2>&1; then
        printf 'error: curl is required. Install it with: sudo apt install curl\n' >&2
        return 1
    fi
    if ! command -v sha256sum >/dev/null 2>&1; then
        printf 'error: sha256sum is required.\n' >&2
        return 1
    fi

    arch=$(uname -m)
    os=$(uname -s)
    if [ "$os" != "Linux" ] || [ "$arch" != "x86_64" ]; then
        printf 'error: unsupported platform (%s %s). Expected Linux x86_64.\n' "$os" "$arch" >&2
        return 1
    fi

    if [ ! -r /dev/tty ]; then
        printf 'error: no interactive terminal (/dev/tty) available for prompts.\n' >&2
        return 1
    fi

    mkdir -p "$bin_dir"
    export PATH="$bin_dir:$deno_dir:$PATH"

    YTRS_TMP_DIR=$(mktemp -d)
    trap 'if [ -n "${YTRS_TMP_DIR:-}" ]; then rm -rf "$YTRS_TMP_DIR"; fi' EXIT INT TERM

    # ------------------------------------------------------------------
    # 1. ytrs
    # ------------------------------------------------------------------
    printf '==> [1/7] Checking ytrs ...\n'
    ytrs_installed=""
    if [ -x "$ytrs_bin" ]; then
        ytrs_installed=$("$ytrs_bin" --version 2>/dev/null | sed 's/^ytrs[[:space:]]*//' | tr -d '[:space:]' || true)
    fi

    ytrs_latest_tag=$(curl -fsSL -H "User-Agent: $ua" \
        "https://api.github.com/repos/$ytrs_repo/releases/latest" \
        | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1 || true)

    if [ -z "$ytrs_latest_tag" ]; then
        if [ -n "$ytrs_installed" ]; then
            printf 'warn: could not check latest ytrs release; keeping installed %s.\n' "$ytrs_installed"
        else
            printf 'error: failed to fetch latest ytrs release metadata from GitHub.\n' >&2
            return 1
        fi
    else
        ytrs_latest_ver=${ytrs_latest_tag#v}
        if [ -n "$ytrs_installed" ] && [ "$ytrs_installed" = "$ytrs_latest_ver" ]; then
            printf '    ytrs %s is already up to date — skipping.\n' "$ytrs_installed"
        else
            printf '    Downloading ytrs %s ...\n' "$ytrs_latest_tag"
            ytrs_base="https://github.com/$ytrs_repo/releases/download/$ytrs_latest_tag"
            curl -fsSL -H "User-Agent: $ua" -o "$YTRS_TMP_DIR/$ytrs_asset" "$ytrs_base/$ytrs_asset"
            curl -fsSL -H "User-Agent: $ua" -o "$YTRS_TMP_DIR/SHA256SUMS" "$ytrs_base/SHA256SUMS"

            expected=$(awk -v f="$ytrs_asset" '$2 == f || $2 == "*" f { print $1; exit }' "$YTRS_TMP_DIR/SHA256SUMS" | tr '[:upper:]' '[:lower:]')
            if [ -z "$expected" ]; then
                printf 'error: checksum entry for %s not found in SHA256SUMS.\n' "$ytrs_asset" >&2
                return 1
            fi
            actual=$(sha256sum "$YTRS_TMP_DIR/$ytrs_asset" | awk '{ print $1 }' | tr '[:upper:]' '[:lower:]')
            if [ "$actual" != "$expected" ]; then
                printf 'error: SHA-256 mismatch for %s\n  expected: %s\n  actual:   %s\n' "$ytrs_asset" "$expected" "$actual" >&2
                return 1
            fi

            chmod 755 "$YTRS_TMP_DIR/$ytrs_asset"
            mv -f "$YTRS_TMP_DIR/$ytrs_asset" "$ytrs_bin"
            printf '    Installed ytrs %s to %s\n' "$ytrs_latest_ver" "$ytrs_bin"
        fi
    fi

    # Add ~/.local/bin to user PATH profiles if missing (never duplicate).
    for rc_file in "$HOME/.profile" "$HOME/.bashrc"; do
        if [ "$rc_file" = "$HOME/.bashrc" ] && [ ! -f "$rc_file" ]; then
            continue
        fi
        if [ ! -f "$rc_file" ]; then
            touch "$rc_file"
        fi
        if ! grep -qF '.local/bin' "$rc_file"; then
            # shellcheck disable=SC2016
            printf '\n# Added by ytrs installer\nexport PATH="$HOME/.local/bin:$PATH"\n' >> "$rc_file"
            printf '    Added ~/.local/bin to PATH in %s\n' "$rc_file"
        fi
    done

    # ------------------------------------------------------------------
    # 2. yt-dlp (official standalone binary, same folder as ytrs)
    # ------------------------------------------------------------------
    printf '==> [2/7] Checking yt-dlp ...\n'
    ytdlp_installed=""
    if [ -x "$ytdlp_bin" ]; then
        ytdlp_installed=$("$ytdlp_bin" --version 2>/dev/null | head -n 1 | tr -d '[:space:]' || true)
    fi

    ytdlp_latest_tag=$(curl -fsSL -H "User-Agent: $ua" \
        "https://api.github.com/repos/$ytdlp_repo/releases/latest" \
        | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1 || true)

    if [ -z "$ytdlp_latest_tag" ]; then
        if [ -n "$ytdlp_installed" ]; then
            printf 'warn: could not check latest yt-dlp release; keeping installed %s.\n' "$ytdlp_installed"
        else
            printf 'error: failed to fetch latest yt-dlp release metadata from GitHub.\n' >&2
            return 1
        fi
    else
        if [ -n "$ytdlp_installed" ] && [ "$ytdlp_installed" = "$ytdlp_latest_tag" ]; then
            printf '    yt-dlp %s is already up to date — skipping.\n' "$ytdlp_installed"
        else
            printf '    Downloading yt-dlp %s ...\n' "$ytdlp_latest_tag"
            ytdlp_base="https://github.com/$ytdlp_repo/releases/download/$ytdlp_latest_tag"
            curl -fsSL -H "User-Agent: $ua" -o "$YTRS_TMP_DIR/$ytdlp_asset" "$ytdlp_base/$ytdlp_asset"
            curl -fsSL -H "User-Agent: $ua" -o "$YTRS_TMP_DIR/SHA2-256SUMS" "$ytdlp_base/SHA2-256SUMS"

            expected=$(awk -v f="$ytdlp_asset" '$2 == f || $2 == "*" f { print $1; exit }' "$YTRS_TMP_DIR/SHA2-256SUMS" | tr '[:upper:]' '[:lower:]')
            if [ -z "$expected" ]; then
                printf 'error: checksum entry for %s not found in SHA2-256SUMS.\n' "$ytdlp_asset" >&2
                return 1
            fi
            actual=$(sha256sum "$YTRS_TMP_DIR/$ytdlp_asset" | awk '{ print $1 }' | tr '[:upper:]' '[:lower:]')
            if [ "$actual" != "$expected" ]; then
                printf 'error: SHA-256 mismatch for %s\n  expected: %s\n  actual:   %s\n' "$ytdlp_asset" "$expected" "$actual" >&2
                return 1
            fi

            chmod 755 "$YTRS_TMP_DIR/$ytdlp_asset"
            mv -f "$YTRS_TMP_DIR/$ytdlp_asset" "$ytdlp_bin"
            printf '    Installed yt-dlp %s to %s\n' "$ytdlp_latest_tag" "$ytdlp_bin"
        fi
    fi

    # ------------------------------------------------------------------
    # 3. Deno (official non-interactive installer; needs unzip)
    # ------------------------------------------------------------------
    printf '==> [3/7] Checking Deno ...\n'
    deno_path=""
    if command -v deno >/dev/null 2>&1; then
        deno_path=$(command -v deno)
    elif [ -x "$deno_dir/deno" ]; then
        deno_path="$deno_dir/deno"
    elif [ -x "$bin_dir/deno" ]; then
        deno_path="$bin_dir/deno"
    fi

    deno_ok=0
    if [ -n "$deno_path" ]; then
        deno_ver=$("$deno_path" --version 2>/dev/null | head -n 1 | awk '{ print $2 }' || true)
        deno_major=$(printf '%s' "$deno_ver" | cut -d. -f1)
        deno_minor=$(printf '%s' "$deno_ver" | cut -d. -f2)
        case "$deno_major:$deno_minor" in
            [0-9]*:[0-9]*)
                if [ "$deno_major" -gt 2 ] || { [ "$deno_major" -eq 2 ] && [ "$deno_minor" -ge 3 ]; }; then
                    deno_ok=1
                    printf '    Deno %s (%s) already installed — skipping.\n' "$deno_ver" "$deno_path"
                fi
                ;;
        esac
    fi

    if [ "$deno_ok" -eq 0 ]; then
        if ! command -v unzip >/dev/null 2>&1; then
            printf '    Installing unzip via apt ...\n'
            sudo apt-get update && sudo apt-get install -y unzip
        fi
        printf '    Installing Deno (official installer) ...\n'
        curl -fsSL https://deno.land/install.sh | DENO_INSTALL="$HOME/.deno" sh -s -- -y --no-modify-path
        for rc_file in "$HOME/.profile" "$HOME/.bashrc"; do
            if [ "$rc_file" = "$HOME/.bashrc" ] && [ ! -f "$rc_file" ]; then
                continue
            fi
            if [ ! -f "$rc_file" ]; then
                touch "$rc_file"
            fi
            if ! grep -qF '.deno/bin' "$rc_file"; then
                # shellcheck disable=SC2016
                printf '\n# Added by ytrs installer\nexport PATH="$HOME/.deno/bin:$PATH"\n' >> "$rc_file"
                printf '    Added ~/.deno/bin to PATH in %s\n' "$rc_file"
            fi
        done
    fi

    # ------------------------------------------------------------------
    # 4. ffmpeg / ffprobe
    # ------------------------------------------------------------------
    printf '==> [4/7] Checking ffmpeg ...\n'
    if command -v ffmpeg >/dev/null 2>&1 && command -v ffprobe >/dev/null 2>&1; then
        printf '    ffmpeg and ffprobe already installed — skipping.\n'
    else
        printf '    Installing ffmpeg via apt ...\n'
        sudo apt-get update && sudo apt-get install -y ffmpeg
    fi

    # ------------------------------------------------------------------
    # 5. Home folder & ytrs init
    # ------------------------------------------------------------------
    printf '==> [5/7] Configuring shared home folder ...\n'
    printf 'Enter the path to your shared ytrs home folder (e.g. /mnt/d/ytrs): '
    IFS= read -r home_folder < /dev/tty
    home_folder=$(printf '%s' "$home_folder" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    if [ -z "$home_folder" ]; then
        printf 'error: home folder cannot be empty.\n' >&2
        return 1
    fi

    # shellcheck disable=SC2088
    case "$home_folder" in
        "~") home_folder="$HOME" ;;
        "~/"*) home_folder="$HOME/${home_folder#~/}" ;;
    esac

    if [ ! -d "$home_folder" ]; then
        printf 'error: %s does not exist — the shared drive may not be mounted.\n' "$home_folder" >&2
        printf '       Mount the drive manually (this installer never edits /etc/fstab) and re-run.\n' >&2
        return 1
    fi

    if [ ! -f "$home_folder/ytrs.db" ]; then
        printf 'No ytrs.db found in %s. Create a new ytrs home there? [y/N]: ' "$home_folder"
        IFS= read -r create_ans < /dev/tty
        case "$create_ans" in
            y|Y|yes|YES|Yes) ;;
            *)
                printf 'Cancelled; existing files were not modified.\n'
                return 0
                ;;
        esac
    fi

    "$ytrs_bin" init "$home_folder"

    # ------------------------------------------------------------------
    # 6. Optional daily cron schedule
    # ------------------------------------------------------------------
    printf '==> [6/7] Optional daily schedule ...\n'
    existing_cron=$(crontab -l 2>/dev/null || true)
    if printf '%s\n' "$existing_cron" | grep -qF 'ytrs run'; then
        printf '    A cron entry for ytrs run already exists — skipping.\n'
    else
        printf 'Schedule ytrs run to run daily? [y/N]: '
        IFS= read -r sched_ans < /dev/tty
        case "$sched_ans" in
            y|Y|yes|YES|Yes)
                printf 'Daily time in 24-hour HH:MM (e.g. 02:30): '
                IFS= read -r sched_time < /dev/tty
                sched_time=$(printf '%s' "$sched_time" | tr -d '[:space:]')
                case "$sched_time" in
                    [0-1][0-9]:[0-5][0-9]|2[0-3]:[0-5][0-9])
                        cron_hour=$(printf '%s' "$sched_time" | cut -d: -f1 | sed 's/^0//')
                        cron_min=$(printf '%s' "$sched_time" | cut -d: -f2 | sed 's/^0//')
                        if [ -z "$cron_hour" ]; then cron_hour=0; fi
                        if [ -z "$cron_min" ]; then cron_min=0; fi
                        mkdir -p "$HOME/.cache"
                        new_line="$cron_min $cron_hour * * * $ytrs_bin run >> $HOME/.cache/ytrs-cron.log 2>&1 # ytrs-daily-run"
                        if [ -n "$existing_cron" ]; then
                            printf '%s\n%s\n' "$existing_cron" "$new_line" | crontab -
                        else
                            printf '%s\n' "$new_line" | crontab -
                        fi
                        printf '    Scheduled daily at %s.\n' "$sched_time"
                        ;;
                    *)
                        printf 'warn: invalid time "%s" (expected HH:MM); skipped scheduling.\n' "$sched_time"
                        ;;
                esac
                ;;
            *)
                printf '    Skipped cron scheduling.\n'
                ;;
        esac
    fi

    # ------------------------------------------------------------------
    # 7. Run doctor & reminders
    # ------------------------------------------------------------------
    printf '==> [7/7] Running ytrs doctor ...\n'
    "$ytrs_bin" doctor

    printf '\nSetup complete! Next steps (optional, per-OS):\n'
    printf '  ytrs telegram setup          # enable Telegram notifications\n'
    printf '  ytrs cookies import <file>   # import youtube.com cookies if needed\n'
    printf '\nOpen a new shell (or run: . ~/.profile) so PATH updates take effect.\n'
}

main "$@"
