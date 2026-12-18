# Installs the release build of NoTab for the current user:
#   - copies target\release\notab.exe to %LOCALAPPDATA%\Programs\NoTab
#   - enables (or with -NoAutostart, disables) start with Windows
#   - starts NoTab and pins its tray icon so it is always visible
# No administrator rights are needed.
param([switch]$NoAutostart)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$src = Join-Path $root 'target\release\notab.exe'
if (-not (Test-Path $src)) { throw "Release build not found. Run: cargo build --release" }

$dest = Join-Path $env:LOCALAPPDATA 'Programs\NoTab'
$exe = Join-Path $dest 'notab.exe'

Get-Process notab -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500
New-Item -ItemType Directory -Force $dest | Out-Null
Copy-Item $src $exe -Force
Write-Host "Installed $exe"

# Make sure config.toml exists (NoTab creates it with defaults), then set start_with_windows.
$cfg = Join-Path $env:APPDATA 'NoTab\config.toml'
if (-not (Test-Path $cfg)) {
    Start-Process $exe -ArgumentList '--list-sessions' -Wait -WindowStyle Hidden
}
$value = if ($NoAutostart) { 'false' } else { 'true' }
$text = [IO.File]::ReadAllText($cfg)
$text = $text -replace '(?m)^start_with_windows\s*=\s*(true|false)', "start_with_windows = $value"
[IO.File]::WriteAllText($cfg, $text)  # UTF-8 without BOM
Write-Host "start_with_windows = $value"

# NoTab syncs the HKCU Run key with the config on startup.
Start-Process $exe
Start-Sleep -Seconds 2

$run = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name NoTab -ErrorAction SilentlyContinue
if ($run) { Write-Host "Autostart: $($run.NoTab)" } else { Write-Host 'Autostart: disabled' }

# Windows 11 hides new tray icons in the overflow menu; promote NoTab's icon.
$promoted = $false
for ($i = 0; $i -lt 10 -and -not $promoted; $i++) {
    Get-ChildItem 'HKCU:\Control Panel\NotifyIconSettings' -ErrorAction SilentlyContinue | ForEach-Object {
        $p = Get-ItemProperty $_.PSPath
        if ($p.ExecutablePath -like '*\Programs\NoTab\notab.exe') {
            Set-ItemProperty $_.PSPath -Name IsPromoted -Value 1 -Type DWord
            $promoted = $true
        }
    }
    if (-not $promoted) { Start-Sleep -Seconds 1 }
}
if ($promoted) {
    Write-Host 'Tray icon: always visible'
} else {
    Write-Host 'Tray icon: could not pin it automatically. Settings > Personalization > Taskbar > Other system tray icons > NoTab'
}
