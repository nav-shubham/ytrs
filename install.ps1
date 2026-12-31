function Install-Ytrs {
    $ErrorActionPreference = 'Stop'
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

    $ytrsRepo = 'nav-shubham/ytrs'
    $ytdlpRepo = 'yt-dlp/yt-dlp'
    $installDir = Join-Path $env:LOCALAPPDATA 'Programs\ytrs'
    $ytrsExe = Join-Path $installDir 'ytrs.exe'
    $ytdlpExe = Join-Path $installDir 'yt-dlp.exe'
    $ytrsAsset = 'ytrs-windows-x86_64.exe'
    $ytdlpAsset = 'yt-dlp.exe'
    $denoBinDir = Join-Path $env:USERPROFILE '.deno\bin'
    $headers = @{ 'User-Agent' = 'ytrs-installer/1.0' }

    function Add-UserPathEntry {
        param([Parameter(Mandatory = $true)][string]$Entry)
        $normalized = $Entry.TrimEnd('\')
        $currentUserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        if ($null -eq $currentUserPath) { $currentUserPath = '' }
        $parts = @($currentUserPath -split ';' | Where-Object { $_ -and $_.Trim() -ne '' })
        $exists = $false
        foreach ($p in $parts) {
            if ($p.Trim().TrimEnd('\').Equals($normalized, [StringComparison]::OrdinalIgnoreCase)) {
                $exists = $true
                break
            }
        }
        if (-not $exists) {
            $newPath = ($parts + $Entry) -join ';'
            [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
            Write-Host "    Added $Entry to User PATH."
        }
        $procParts = @($env:Path -split ';' | Where-Object { $_ -and $_.Trim() -ne '' })
        $inProc = $false
        foreach ($p in $procParts) {
            if ($p.Trim().TrimEnd('\').Equals($normalized, [StringComparison]::OrdinalIgnoreCase)) {
                $inProc = $true
                break
            }
        }
        if (-not $inProc) {
            $env:Path = "$Entry;$env:Path"
        }
    }

    function Find-Checksum {
        param(
            [Parameter(Mandatory = $true)][string]$SumsPath,
            [Parameter(Mandatory = $true)][string]$AssetName
        )
        foreach ($line in Get-Content -LiteralPath $SumsPath) {
            $trimmed = $line.Trim()
            if ([string]::IsNullOrEmpty($trimmed) -or $trimmed.StartsWith('#')) { continue }
            $tokens = $trimmed -split '\s+'
            if ($tokens.Length -ge 2) {
                $name = $tokens[1].TrimStart('*')
                if ($name -eq $AssetName) {
                    return $tokens[0].ToLowerInvariant()
                }
            }
        }
        return $null
    }

    function Assert-Sha256 {
        param(
            [Parameter(Mandatory = $true)][string]$FilePath,
            [Parameter(Mandatory = $true)][string]$SumsPath,
            [Parameter(Mandatory = $true)][string]$AssetName
        )
        $expected = Find-Checksum -SumsPath $SumsPath -AssetName $AssetName
        if (-not $expected) {
            throw "Checksum entry for '$AssetName' not found in $SumsPath."
        }
        $actual = (Get-FileHash -LiteralPath $FilePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            throw "SHA-256 mismatch for $AssetName.`n  expected: $expected`n  actual:   $actual"
        }
    }

    function Refresh-SessionPath {
        $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
        $user = [Environment]::GetEnvironmentVariable('Path', 'User')
        $combined = @($installDir, $denoBinDir, $machine, $user) | Where-Object { $_ }
        $env:Path = ($combined -join ';')
    }

    if ([Environment]::Is64BitOperatingSystem -eq $false) {
        throw 'Unsupported architecture. ytrs requires 64-bit Windows.'
    }

    if (-not (Test-Path -LiteralPath $installDir)) {
        New-Item -ItemType Directory -Path $installDir -Force | Out-Null
    }

    $tmpDir = Join-Path ([IO.Path]::GetTempPath()) ("ytrs-install-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null

    try {
        # ------------------------------------------------------------------
        # 1. ytrs
        # ------------------------------------------------------------------
        Write-Host '==> [1/7] Checking ytrs ...'
        $ytrsInstalled = ''
        if (Test-Path -LiteralPath $ytrsExe) {
            try {
                $verOut = & $ytrsExe --version 2>$null
                if ($LASTEXITCODE -eq 0 -and $verOut) {
                    $ytrsInstalled = ($verOut -replace '^ytrs\s+', '').Trim()
                }
            } catch {
                $ytrsInstalled = ''
            }
        }

        $ytrsRelease = $null
        try {
            $ytrsRelease = Invoke-RestMethod -Uri "https://api.github.com/repos/$ytrsRepo/releases/latest" -Headers $headers
        } catch {
            if ($ytrsInstalled) {
                Write-Warning "Could not check latest ytrs release; keeping installed $ytrsInstalled."
            } else {
                throw "Failed to fetch latest ytrs release metadata from GitHub: $_"
            }
        }

        if ($ytrsRelease) {
            $ytrsTag = [string]$ytrsRelease.tag_name
            $ytrsLatestVer = $ytrsTag.TrimStart('v')
            if ($ytrsInstalled -and $ytrsInstalled -eq $ytrsLatestVer) {
                Write-Host "    ytrs $ytrsInstalled is already up to date — skipping."
            } else {
                Write-Host "    Downloading ytrs $ytrsTag ..."
                $ytrsBase = "https://github.com/$ytrsRepo/releases/download/$ytrsTag"
                $ytrsTmp = Join-Path $tmpDir $ytrsAsset
                $ytrsSums = Join-Path $tmpDir 'SHA256SUMS'
                Invoke-WebRequest -UseBasicParsing -Headers $headers -Uri "$ytrsBase/$ytrsAsset" -OutFile $ytrsTmp
                Invoke-WebRequest -UseBasicParsing -Headers $headers -Uri "$ytrsBase/SHA256SUMS" -OutFile $ytrsSums
                Assert-Sha256 -FilePath $ytrsTmp -SumsPath $ytrsSums -AssetName $ytrsAsset
                Move-Item -LiteralPath $ytrsTmp -Destination $ytrsExe -Force
                Write-Host "    Installed ytrs $ytrsLatestVer to $ytrsExe"
            }
        }

        Add-UserPathEntry -Entry $installDir

        # ------------------------------------------------------------------
        # 2. yt-dlp (official standalone binary, same folder as ytrs)
        # ------------------------------------------------------------------
        Write-Host '==> [2/7] Checking yt-dlp ...'
        $ytdlpInstalled = ''
        if (Test-Path -LiteralPath $ytdlpExe) {
            try {
                $verOut = & $ytdlpExe --version 2>$null
                if ($LASTEXITCODE -eq 0 -and $verOut) {
                    $ytdlpInstalled = ($verOut | Select-Object -First 1).Trim()
                }
            } catch {
                $ytdlpInstalled = ''
            }
        }

        $ytdlpRelease = $null
        try {
            $ytdlpRelease = Invoke-RestMethod -Uri "https://api.github.com/repos/$ytdlpRepo/releases/latest" -Headers $headers
        } catch {
            if ($ytdlpInstalled) {
                Write-Warning "Could not check latest yt-dlp release; keeping installed $ytdlpInstalled."
            } else {
                throw "Failed to fetch latest yt-dlp release metadata from GitHub: $_"
            }
        }

        if ($ytdlpRelease) {
            $ytdlpTag = [string]$ytdlpRelease.tag_name
            if ($ytdlpInstalled -and $ytdlpInstalled -eq $ytdlpTag) {
                Write-Host "    yt-dlp $ytdlpInstalled is already up to date — skipping."
            } else {
                Write-Host "    Downloading yt-dlp $ytdlpTag ..."
                $ytdlpBase = "https://github.com/$ytdlpRepo/releases/download/$ytdlpTag"
                $ytdlpTmp = Join-Path $tmpDir $ytdlpAsset
                $ytdlpSums = Join-Path $tmpDir 'SHA2-256SUMS'
                Invoke-WebRequest -UseBasicParsing -Headers $headers -Uri "$ytdlpBase/$ytdlpAsset" -OutFile $ytdlpTmp
                Invoke-WebRequest -UseBasicParsing -Headers $headers -Uri "$ytdlpBase/SHA2-256SUMS" -OutFile $ytdlpSums
                Assert-Sha256 -FilePath $ytdlpTmp -SumsPath $ytdlpSums -AssetName $ytdlpAsset
                Move-Item -LiteralPath $ytdlpTmp -Destination $ytdlpExe -Force
                Write-Host "    Installed yt-dlp $ytdlpTag to $ytdlpExe"
            }
        }

        # ------------------------------------------------------------------
        # 3. Deno (official non-interactive installer)
        # ------------------------------------------------------------------
        Write-Host '==> [3/7] Checking Deno ...'
        $denoCmd = Get-Command deno -ErrorAction SilentlyContinue
        $denoPath = if ($denoCmd) {
            $denoCmd.Source
        } elseif (Test-Path -LiteralPath (Join-Path $denoBinDir 'deno.exe')) {
            Join-Path $denoBinDir 'deno.exe'
        } else {
            $null
        }

        $denoOk = $false
        if ($denoPath) {
            try {
                $denoLine = (& $denoPath --version 2>$null | Select-Object -First 1)
                if ($denoLine -match '(\d+)\.(\d+)') {
                    $major = [int]$Matches[1]
                    $minor = [int]$Matches[2]
                    if ($major -gt 2 -or ($major -eq 2 -and $minor -ge 3)) {
                        $denoOk = $true
                        Write-Host "    Deno $major.$minor ($denoPath) already installed — skipping."
                    }
                }
            } catch {
                $denoOk = $false
            }
        }

        if (-not $denoOk) {
            Write-Host '    Installing Deno (official installer) ...'
            $denoInstaller = (Invoke-WebRequest -UseBasicParsing -Uri 'https://deno.land/install.ps1').Content
            Invoke-Expression $denoInstaller
            Add-UserPathEntry -Entry $denoBinDir
        }

        # ------------------------------------------------------------------
        # 4. ffmpeg (via winget)
        # ------------------------------------------------------------------
        Write-Host '==> [4/7] Checking ffmpeg ...'
        Refresh-SessionPath
        $hasFfmpeg = $null -ne (Get-Command ffmpeg -ErrorAction SilentlyContinue)
        $hasFfprobe = $null -ne (Get-Command ffprobe -ErrorAction SilentlyContinue)
        if (-not ($hasFfmpeg -and $hasFfprobe)) {
            $wingetLinks = Join-Path $env:LOCALAPPDATA 'Microsoft\WinGet\Links'
            if ((Test-Path -LiteralPath (Join-Path $wingetLinks 'ffmpeg.exe')) -and
                (Test-Path -LiteralPath (Join-Path $wingetLinks 'ffprobe.exe'))) {
                $hasFfmpeg = $true
                $hasFfprobe = $true
            }
        }

        if ($hasFfmpeg -and $hasFfprobe) {
            Write-Host '    ffmpeg and ffprobe already installed — skipping.'
        } else {
            if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
                throw 'winget not found. Install App Installer from the Microsoft Store or install ffmpeg manually.'
            }
            Write-Host '    Installing ffmpeg via winget (Gyan.FFmpeg) ...'
            & winget install --id Gyan.FFmpeg -e --accept-package-agreements --accept-source-agreements
            if ($LASTEXITCODE -ne 0) {
                throw "winget install Gyan.FFmpeg failed with exit code $LASTEXITCODE."
            }
            Refresh-SessionPath
        }

        # ------------------------------------------------------------------
        # 5. Home folder & ytrs init
        # ------------------------------------------------------------------
        Write-Host '==> [5/7] Configuring shared home folder ...'
        $homeFolder = (Read-Host 'Enter the path to your shared ytrs home folder (e.g. D:\ytrs)').Trim()
        if ([string]::IsNullOrEmpty($homeFolder)) {
            throw 'Home folder cannot be empty.'
        }
        if (-not (Test-Path -LiteralPath $homeFolder -PathType Container)) {
            throw "Folder '$homeFolder' does not exist — the shared drive may not be mounted. Please check and re-run."
        }

        $dbPath = Join-Path $homeFolder 'ytrs.db'
        if (-not (Test-Path -LiteralPath $dbPath)) {
            $confirm = (Read-Host "No ytrs.db found in '$homeFolder'. Create a new ytrs home there? [y/N]").Trim()
            if ($confirm -notmatch '^(y|yes)$') {
                Write-Host 'Cancelled; existing files were not modified.'
                return
            }
        }

        & $ytrsExe init $homeFolder
        if ($LASTEXITCODE -ne 0) {
            throw "ytrs init failed with exit code $LASTEXITCODE."
        }

        # ------------------------------------------------------------------
        # 6. Optional daily Task Scheduler entry
        # ------------------------------------------------------------------
        Write-Host '==> [6/7] Optional daily schedule ...'
        $taskName = 'ytrs-daily-run'
        $existingTask = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
        if ($existingTask) {
            Write-Host "    Scheduled task '$taskName' already exists — skipping."
        } else {
            $schedAns = (Read-Host 'Schedule `ytrs run` to run daily in Task Scheduler? [y/N]').Trim()
            if ($schedAns -match '^(y|yes)$') {
                $schedTime = (Read-Host 'Daily time in 24-hour HH:MM (e.g. 02:30)').Trim()
                if ($schedTime -match '^(?:[01]\d|2[0-3]):[0-5]\d$') {
                    $action = New-ScheduledTaskAction -Execute $ytrsExe -Argument 'run'
                    $trigger = New-ScheduledTaskTrigger -Daily -At $schedTime
                    $settings = New-ScheduledTaskSettingsSet -StartWhenAvailable
                    Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Settings $settings -Description 'Daily ytrs download queue run' | Out-Null
                    Write-Host "    Scheduled task '$taskName' created for daily run at $schedTime."
                } else {
                    Write-Warning "Invalid time '$schedTime' (expected HH:MM); skipped scheduling."
                }
            } else {
                Write-Host '    Skipped Task Scheduler setup.'
            }
        }

        # ------------------------------------------------------------------
        # 7. Run doctor & reminders
        # ------------------------------------------------------------------
        Write-Host '==> [7/7] Running ytrs doctor ...'
        & $ytrsExe doctor
        if ($LASTEXITCODE -ne 0) {
            throw "ytrs doctor reported issues (exit code $LASTEXITCODE)."
        }

        Write-Host ''
        Write-Host 'Setup complete! Next steps (optional, per-OS):'
        Write-Host '  ytrs telegram setup          # enable Telegram notifications'
        Write-Host '  ytrs cookies import <file>   # import youtube.com cookies if needed'
        Write-Host ''
        Write-Host 'Restart your terminal so PATH updates take effect everywhere.'
    } finally {
        if (Test-Path -LiteralPath $tmpDir) {
            Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

Install-Ytrs
