# NoTab

A tiny native Windows tray utility, written in Rust, that controls the volume and playback of **one specific music app** (YouTube Music desktop clients such as Pear Desktop by default) with global hotkeys.

- No Alt+Tab out of your game.
- Browser tabs (Instagram Reels, YouTube, etc.) can't hijack the controls: NoTab ignores the "current" media session and targets only the app you configure.
- Anti-cheat friendly: uses only `RegisterHotKey`. No low-level keyboard hooks (`WH_KEYBOARD_LL`), no process injection.
- Portable single `.exe` (~9 MB), tray icon drawn in memory, no console window.
- Tray flyout (left click) with now playing, artwork, transport controls and a per-app volume slider. About 13 MB of RAM while closed.
- Handles a closed music app, no audio session, or switching output devices (speakers ↔ headphones) mid-game without crashing.

## Installation

### From source

Requirements: Windows 10/11, Rust (stable, `x86_64-pc-windows-msvc`).

```powershell
git clone https://github.com/p5Patricio/notab.git
cd notab
cargo build --release
```

Then install it for the current user (no admin rights needed):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\install.ps1
```

The script copies the binary to `%LOCALAPPDATA%\Programs\NoTab\notab.exe`, enables **Start with Windows**, starts NoTab and pins its tray icon so Windows 11 does not hide it in the overflow menu. Pass `-NoAutostart` to skip autostart. Run it again after every rebuild to update the installed copy.

Manual alternative: the binary is `target\release\notab.exe`. Copy it anywhere (e.g. `%LOCALAPPDATA%\Programs\NoTab\notab.exe`) and run it. A red play icon appears in the system tray.

To launch it at logon, enable **Start with Windows** in the tray menu (writes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, no admin rights needed). If you move the `.exe` afterwards, toggle the option off and on again.

## Default hotkeys

| Action         | Hotkey           |
| -------------- | ---------------- |
| Volume up      | `Ctrl+Alt+Up`    |
| Volume down    | `Ctrl+Alt+Down`  |
| Play / pause   | `Ctrl+Alt+P`     |
| Next track     | `Ctrl+Alt+Right` |
| Previous track | `Ctrl+Alt+Left`  |
| Repeat track   | `Ctrl+Alt+N` (Pear Desktop only, see below) |
| Mute / unmute  | not set (assign one in the hotkeys window) |

If a hotkey is already taken by another program, NoTab logs it, keeps the rest working, and shows `n/m hotkeys` in the tray status. Pick another combination in `config.toml` and use **Reload configuration**.

## Repeat track (Pear Desktop)

`Ctrl+Alt+N` toggles **repeat this track** on and off. Pear Desktop does not expose the repeat mode through Windows media controls, so NoTab uses Pear's own **API Server** plugin over `127.0.0.1` instead:

1. In Pear Desktop open the **Plugins** menu and enable **API Server**. If nothing listens on the port afterwards, restart Pear. In the plugin's options, setting the hostname to `127.0.0.1` keeps the server off your local network (the plugin defaults to `0.0.0.0`).
2. Press `Ctrl+Alt+N` (or click the repeat button in the flyout). The first time, Pear asks whether to allow the client **NoTab**: choose **Allow**. Pear remembers it; NoTab keeps the access token in memory only.

YouTube Music's repeat button cycles off → repeat all → repeat one. NoTab reads the current mode, clicks as many times as needed to switch between "repeat one" and off, then reads the mode again to confirm it. If Pear reports a different mode (for example because it did not know the mode before the first click), NoTab sends the missing clicks once. The log records the mode Pear actually confirmed. The port is `pear_api_port` in `config.toml` (default `26538`).

Repeat stays on across tracks. YouTube Music turns repeat off when you pick another song (for example from search or your library); while repeat is on, NoTab checks Pear once a second and switches "repeat one" back on. Only `Ctrl+Alt+N` (or the flyout button) turns it off. Turning repeat off in YouTube Music itself does not stick while NoTab's repeat is on, because NoTab restores it within a second. The state is kept in memory: restarting NoTab forgets it.

While repeat is on, NoTab sends the track back to 0:00 during its last second instead of letting it end, so up to about a second of the ending is skipped. YouTube Music does not really loop: when a track ends it loads it again, and by then it may have queued the next track for gapless playback, which could be heard for a moment. "Repeat one" stays on as a fallback.

The flyout shows whether repeat can work:

- **Enable Pear's API Server plugin**: nothing listens on the port (Pear is closed or the plugin is off). The repeat button is dimmed and does not change when clicked.
- **Click to allow NoTab in Pear**: the plugin is on but NoTab has not been allowed yet. Clicking the button shows Pear's Allow dialog.
- No message: the button shows the real repeat state (red when "repeat one" is on). A click flips it right away, and the next refresh corrects it if Pear disagrees.

Opening the flyout never triggers Pear's dialog: until NoTab is allowed, it only checks whether the port accepts connections. If Pear is unreachable, the hotkey does nothing and the log says why.

## Tray flyout

Left-click the tray icon to open a small panel next to the taskbar:

- Album art, title, artist and playback state of the music app.
- Previous / play-pause / next buttons, and a repeat-track toggle (red when on).
- Mute button and a volume slider that only affects the music app.

It closes when you click anywhere else or press `Esc` (`Space` toggles play/pause while it is open). The window is created when opened and destroyed when closed, so it uses no memory while hidden. It is built with [Slint](https://slint.dev) using the software renderer.

The keyboard button in the top-right corner opens the hotkeys window.

## Hotkeys window

Open it from the keyboard button in the flyout or from **Edit hotkeys...** in the tray menu. It lists every shortcut as keycaps and lets you change them without touching `config.toml`:

1. Click a shortcut. NoTab temporarily unregisters all hotkeys so the keys reach the window.
2. Press the new combination (for example `Ctrl+Alt+K`). `Esc` cancels; `Delete` or `Backspace` removes the hotkey.
3. NoTab registers it for real. If another program already owns it, or another action uses it, the old binding stays and the window says why.

Combinations need at least one of `Ctrl`, `Alt`, `Shift` or `Win` (F1–F24 also work alone). Keys are recorded by their physical position, so any keyboard layout works. Recording only reads keys sent to NoTab's own focused window: no keyboard hooks are used. Changes are saved to `config.toml` right away. The window also has a switch to pause all hotkeys, **Reset to defaults** and a shortcut to the config file.

## Tray menu

Right-click the tray icon:

1. **NoTab - Active / Paused** — status (not clickable).
2. **Pause hotkeys** — temporarily unregisters all hotkeys (icon turns grey).
3. **Edit hotkeys...** — opens the hotkeys window.
4. **Open configuration** — opens `config.toml` in your default editor (Notepad as fallback).
5. **Reload configuration** — re-reads the file and re-registers hotkeys, no restart.
6. **Start with Windows** — synced with the `HKCU\...\Run` registry key.
7. **Open logs** — opens `%APPDATA%\NoTab\notab.log` (truncated on every start).
8. **Quit**.

## Configuration

File: `%APPDATA%\NoTab\config.toml`, created with defaults on first run.

```toml
# Executables whose audio sessions get volume/mute changes (case-insensitive).
# Electron apps may play audio from several processes; all matching ones are changed.
target_processes = ["YouTube Music.exe", "Pear Desktop.exe", "ytm-desktop.exe"]

# Substrings that identify the SMTC (media controls) session of your app.
smtc_app_ids = ["youtube", "pear", "ytm"]

# Sessions containing any of these are ignored, even if they match above.
smtc_exclude_ids = ["msedge", "chrome", "firefox", "brave", "opera"]

# Percent per key press, 1..=50.
volume_step = 5

start_with_windows = false

# Port of Pear Desktop's "API Server" plugin, used for repeat track.
pear_api_port = 26538

[hotkeys]
volume_up = "Ctrl+Alt+Up"
volume_down = "Ctrl+Alt+Down"
mute = ""                # empty = no hotkey
repeat_one = "Ctrl+Alt+N"
play_pause = "Ctrl+Alt+P"
next_track = "Ctrl+Alt+Right"
prev_track = "Ctrl+Alt+Left"
```

Hotkey syntax: modifiers `Ctrl`, `Alt`, `Shift`, `Win` joined with `+` and exactly one key: letters `A`–`Z`, digits `0`–`9`, `Up`/`Down`/`Left`/`Right`, `Space`, `Enter`, `Tab`, `Esc`, `Home`, `End`, `PageUp`, `PageDown`, `Insert`, `Delete`, `F1`–`F24`, `Numpad0`–`Numpad9`, `NumpadAdd`, `NumpadSubtract`, `NumpadMultiply`, `NumpadDivide`, `NumpadDecimal`, `NumpadEnter`. Case and spaces don't matter. An empty string leaves the action without a hotkey.

Example for keyboards without arrow-friendly layouts, using keys games rarely bind:

```toml
[hotkeys]
volume_up = "Ctrl+Shift+F10"
volume_down = "Ctrl+Shift+F9"
mute = "Ctrl+Shift+F8"
repeat_one = "Ctrl+Shift+F6"
play_pause = "Ctrl+Shift+F7"
next_track = "Ctrl+Shift+F12"
prev_track = "Ctrl+Shift+F11"
```

Example for Spotify:

```toml
target_processes = ["Spotify.exe"]
smtc_app_ids = ["spotify"]
```

Note: toggling **Start with Windows** from the tray rewrites `config.toml`, which drops any comments in it.

## Diagnostics: `--list-sessions`

Prints every WASAPI audio session on the default output device and every SMTC media session, marking which ones NoTab would target, then exits:

```powershell
.\notab.exe --list-sessions
```

```
WASAPI audio sessions (default output device):
      PID  EXE                               VOLUME  MUTED  STATE     target
    12345  Pear Desktop.exe                     60%  no     active    yes
    21648  msedge.exe                          100%  no     inactive

SMTC media sessions:
  SourceAppUserModelId                                         STATUS    target
  MSEdge                                                       paused
  com.github.th-ch.youtube-music                               playing   yes
```

Use the `EXE` column for `target_processes` and the `SourceAppUserModelId` column for `smtc_app_ids`. Because the release build has no console of its own, it attaches to the parent console; in PowerShell the prompt may reappear before the output. Redirect to a file if that bothers you: `.\notab.exe --list-sessions > sessions.txt`.

### YouTube Music installed as a browser app (PWA)

If YouTube Music is installed from Edge/Chrome as an app, its SMTC id looks like `music.youtube.com-...!App` (play/pause/next work), but its audio comes from `msedge.exe`/`chrome.exe`. Adding the browser to `target_processes` would change the volume of every tab, so for per-app volume use a real desktop client such as Pear Desktop.

## Installing Pear Desktop (th-ch/youtube-music)

Pear Desktop is the open-source YouTube Music desktop client from [th-ch/youtube-music](https://github.com/th-ch/youtube-music).

1. Open the [releases page](https://github.com/th-ch/youtube-music/releases/latest).
2. Download the Windows installer (`...Setup...exe`) or the portable build.
3. Install, sign in, and play something.
4. Run `notab.exe --list-sessions` and confirm its process and SMTC session show `target = yes`. If the executable name differs in your version, add it to `target_processes`.

Alternatively: `winget install th-ch.YouTubeMusic` (package id may change; check `winget search "youtube music"`).

## Stop the browser from grabbing media keys

Chromium browsers register their tabs with Windows media controls. NoTab already ignores them, but if you also want your physical media keys to stop going to Reels:

- **Chrome / Brave / Opera**: open `chrome://flags/#hardware-media-key-handling` (Brave: `brave://flags/...`, Opera: `opera://flags/...`), set **Hardware Media Key Handling** to **Disabled**, relaunch.
- **Edge**: open `edge://flags/#hardware-media-key-handling`, set it to **Disabled**, relaunch.
- **Firefox**: `about:config` → set `media.hardwaremediakeys.enabled` to `false`.

Some browser versions removed this flag; in that case NoTab's exclusion list is what keeps them out.

## Development

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

Debug builds keep a console window and log at debug level.

### Layout

| File             | Responsibility                                                       |
| ---------------- | -------------------------------------------------------------------- |
| `src/main.rs`    | CLI, logging, single instance, Slint event loop, tray/menu/hotkey events |
| `src/worker.rs`  | Background thread for WASAPI/SMTC calls and flyout snapshots         |
| `src/flyout.rs`  | Flyout window lifecycle, positioning next to the tray, state updates |
| `ui/flyout.slint`| Flyout layout and styling                                            |
| `src/hotkeys_window.rs` | Hotkeys window: listing, recording a combination from physical keys |
| `ui/hotkeys.slint` | Hotkeys window layout                                             |
| `ui/theme.slint` / `ui/app.slint` | Shared colours, icons and buttons / Slint entry point  |
| `src/ui.rs`      | Rust bindings generated from the Slint files                         |
| `src/config.rs`  | `config.toml` load/save/defaults                                     |
| `src/hotkeys.rs` | Hotkey parser and `RegisterHotKey` registry (hot reload)             |
| `src/audio.rs`   | WASAPI per-session volume/mute, re-resolving the default device      |
| `src/media.rs`   | SMTC session selection (include/exclude) and playback commands       |
| `src/pear.rs`    | Pear Desktop API Server client (repeat mode), plain HTTP on localhost |
| `src/tray.rs`    | Tray icon (drawn in memory) and menu                                 |
| `src/startup.rs` | `HKCU\...\Run` autostart                                             |
