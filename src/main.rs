#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! NoTab: control the volume and playback of one music app with global hotkeys,
//! without Alt+Tab and without browser tabs hijacking media keys.

mod audio;
mod config;
mod hotkeys;
mod media;
mod startup;
mod tray;

use config::Config;
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use hotkeys::{Action, HotkeyRegistry};
use media::MediaCommand;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use tray_icon::menu::MenuEvent;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, PostQuitMessage, SW_SHOWNORMAL, TranslateMessage};
use windows::core::{HSTRING, PCWSTR, w};

/// Balances `CoInitializeEx` on the current thread.
struct ComGuard(bool);

impl ComGuard {
    fn new(multithreaded: bool) -> Self {
        let mode = if multithreaded { COINIT_MULTITHREADED } else { COINIT_APARTMENTTHREADED };
        Self(unsafe { CoInitializeEx(None, mode) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

enum WorkerMsg {
    Config(Arc<Config>),
    Action(Action),
}

/// Audio/media work runs on its own MTA thread so blocking WinRT calls never
/// stall the tray/hotkey message loop.
fn spawn_worker(cfg: Arc<Config>) -> Sender<WorkerMsg> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || worker(cfg, rx));
    tx
}

fn worker(mut cfg: Arc<Config>, rx: Receiver<WorkerMsg>) {
    let _com = ComGuard::new(true);
    for msg in rx {
        match msg {
            WorkerMsg::Config(c) => cfg = c,
            WorkerMsg::Action(action) => run_action(&cfg, action),
        }
    }
}

fn run_action(cfg: &Config, action: Action) {
    let step = cfg.step_scalar();
    let targets = &cfg.target_processes;
    let result = match action {
        Action::VolumeUp | Action::VolumeDown => {
            let delta = if action == Action::VolumeUp { step } else { -step };
            audio::change_volume(targets, delta).map(|v| match v {
                Some(v) => format!("volume {:.0}%", v * 100.0),
                None => "no matching audio session (is the music app running?)".into(),
            })
        }
        Action::Mute => audio::toggle_mute(targets).map(|m| match m {
            Some(true) => "muted".into(),
            Some(false) => "unmuted".into(),
            None => "no matching audio session (is the music app running?)".into(),
        }),
        Action::PlayPause | Action::NextTrack | Action::PrevTrack => {
            let cmd = match action {
                Action::PlayPause => MediaCommand::PlayPause,
                Action::NextTrack => MediaCommand::Next,
                _ => MediaCommand::Previous,
            };
            media::send(cmd, &cfg.smtc_app_ids, &cfg.smtc_exclude_ids).map(|id| match id {
                Some(id) => format!("sent to {id}"),
                None => "no matching SMTC session (is the music app running?)".into(),
            })
        }
    };
    match result {
        Ok(msg) => log::info!("{}: {msg}", action.name()),
        Err(e) => log::warn!("{}: {e}", action.name()),
    }
}

fn open_with_default_app(path: &Path) {
    let file = HSTRING::from(path.as_os_str());
    let code = unsafe { ShellExecuteW(None, w!("open"), &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    // ShellExecute returns a value <= 32 on failure (e.g. no app associated with .toml).
    if code.0 as usize <= 32 {
        log::warn!("no default app for {}, falling back to notepad", path.display());
        if let Err(e) = std::process::Command::new("notepad.exe").arg(path).spawn() {
            log::error!("could not open {}: {e}", path.display());
        }
    }
}

fn load_config(path: &Path) -> Config {
    match Config::load_or_create(path) {
        Ok(c) => c,
        Err(e) => {
            log::error!("config error, using defaults: {e}");
            Config::default()
        }
    }
}

fn sync_autostart(enabled: bool) {
    if startup::is_enabled() != enabled {
        match startup::set_enabled(enabled) {
            Ok(()) => log::info!("start with Windows: {enabled}"),
            Err(e) => log::error!("start with Windows: {e}"),
        }
    }
}

fn init_logging() {
    use simplelog::{ConfigBuilder, LevelFilter, WriteLogger};
    let path = config::log_path();
    let _ = std::fs::create_dir_all(config::app_dir());
    // File::create truncates, so the log never grows across runs.
    if let Ok(file) = std::fs::File::create(&path) {
        let level = if cfg!(debug_assertions) { LevelFilter::Debug } else { LevelFilter::Info };
        let cfg = ConfigBuilder::new().set_time_offset_to_local().unwrap_or_else(|b| b).build();
        let _ = WriteLogger::init(level, cfg, file);
    }
}

fn list_sessions() -> i32 {
    // GUI-subsystem builds have no console: borrow the parent's so println! works.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    let _com = ComGuard::new(true);
    let cfg = Config::load_or_create(&config::config_path()).unwrap_or_default();
    let mut code = 0;

    println!();
    println!("WASAPI audio sessions (default output device):");
    match audio::list_sessions() {
        Ok(list) if list.is_empty() => println!("  (none)"),
        Ok(list) => {
            println!("  {:>7}  {:<32} {:>7}  {:<6} {:<9} target", "PID", "EXE", "VOLUME", "MUTED", "STATE");
            for s in list {
                let target = if audio::process_matches(&s.exe, &cfg.target_processes) { "yes" } else { "" };
                println!(
                    "  {:>7}  {:<32} {:>6.0}%  {:<6} {:<9} {target}",
                    s.pid,
                    s.exe,
                    s.volume * 100.0,
                    if s.muted { "yes" } else { "no" },
                    s.state
                );
            }
        }
        Err(e) => {
            println!("  error: {e}");
            code = 1;
        }
    }

    println!();
    println!("SMTC media sessions:");
    match media::list_sessions() {
        Ok(list) if list.is_empty() => println!("  (none)"),
        Ok(list) => {
            println!("  {:<60} {:<9} target", "SourceAppUserModelId", "STATUS");
            for (id, status) in list {
                let target =
                    if media::smtc_id_matches(&id, &cfg.smtc_app_ids, &cfg.smtc_exclude_ids) { "yes" } else { "" };
                println!("  {id:<60} {status:<9} {target}");
            }
        }
        Err(e) => {
            println!("  error: {e}");
            code = 1;
        }
    }
    println!();
    code
}

/// Prevents two instances from fighting over the same hotkeys.
fn acquire_single_instance() -> bool {
    match unsafe { CreateMutexW(None, true, w!("Local\\NoTab.SingleInstance")) } {
        // The handle is intentionally leaked: it must live for the whole process.
        Ok(_) => (unsafe { GetLastError() }) != ERROR_ALREADY_EXISTS,
        Err(_) => true,
    }
}

struct App {
    cfg_path: std::path::PathBuf,
    cfg: Arc<Config>,
    worker: Sender<WorkerMsg>,
    registry: HotkeyRegistry,
    tray: tray::Tray,
    paused: bool,
}

impl App {
    fn apply_hotkeys(&mut self) {
        if self.paused {
            self.registry.unregister_all();
            self.tray.set_status(false, "");
            log::info!("hotkeys paused");
            return;
        }
        let n = self.registry.register_all(&self.cfg.hotkeys);
        let detail = if n == 6 { String::new() } else { format!("{n}/6 hotkeys, see log") };
        self.tray.set_status(true, &detail);
    }

    fn reload(&mut self) {
        log::info!("reloading configuration");
        self.cfg = Arc::new(load_config(&self.cfg_path));
        let _ = self.worker.send(WorkerMsg::Config(self.cfg.clone()));
        sync_autostart(self.cfg.start_with_windows);
        self.tray.autostart.set_checked(startup::is_enabled());
        self.apply_hotkeys();
    }

    fn toggle_autostart(&mut self) {
        let wanted = self.tray.autostart.is_checked();
        if let Err(e) = startup::set_enabled(wanted) {
            log::error!("start with Windows: {e}");
        }
        let actual = startup::is_enabled();
        self.tray.autostart.set_checked(actual);
        let mut cfg = (*self.cfg).clone();
        cfg.start_with_windows = actual;
        if let Err(e) = cfg.save(&self.cfg_path) {
            log::error!("saving config: {e}");
        }
        self.cfg = Arc::new(cfg);
        let _ = self.worker.send(WorkerMsg::Config(self.cfg.clone()));
    }

    fn handle_menu(&mut self, event: MenuEvent) {
        let id = event.id;
        if id == *self.tray.pause.id() {
            self.paused = self.tray.pause.is_checked();
            self.apply_hotkeys();
        } else if id == *self.tray.open_config.id() {
            open_with_default_app(&self.cfg_path);
        } else if id == *self.tray.reload.id() {
            self.reload();
        } else if id == *self.tray.autostart.id() {
            self.toggle_autostart();
        } else if id == *self.tray.open_logs.id() {
            open_with_default_app(&config::log_path());
        } else if id == *self.tray.quit.id() {
            unsafe { PostQuitMessage(0) };
        }
    }

    fn handle_hotkey(&self, event: GlobalHotKeyEvent) {
        if event.state() != HotKeyState::Pressed {
            return;
        }
        if let Some(action) = self.registry.action_for(event.id()) {
            let _ = self.worker.send(WorkerMsg::Action(action));
        }
    }

    fn drain_events(&mut self) {
        while let Ok(e) = GlobalHotKeyEvent::receiver().try_recv() {
            self.handle_hotkey(e);
        }
        while let Ok(e) = MenuEvent::receiver().try_recv() {
            self.handle_menu(e);
        }
    }
}

fn run() -> Result<(), String> {
    // Checked before logging so a second launch does not truncate the running instance's log.
    if !acquire_single_instance() {
        return Ok(());
    }
    init_logging();
    log::info!("NoTab {} starting", env!("CARGO_PKG_VERSION"));
    let _com = ComGuard::new(false);

    let cfg_path = config::config_path();
    let cfg = Arc::new(load_config(&cfg_path));
    log::info!("config: {}", cfg_path.display());
    sync_autostart(cfg.start_with_windows);

    let worker = spawn_worker(cfg.clone());
    let registry = HotkeyRegistry::new()?;
    let tray = tray::Tray::new(startup::is_enabled())?;
    let mut app = App { cfg_path, cfg, worker, registry, tray, paused: false };
    app.apply_hotkeys();

    // Native Win32 message loop: hotkey and tray windows live on this thread.
    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break; // WM_QUIT (0) or error (-1)
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        app.drain_events();
    }
    log::info!("exiting");
    Ok(())
}

fn main() {
    if std::env::args().skip(1).any(|a| a == "--list-sessions") {
        std::process::exit(list_sessions());
    }
    if let Err(e) = run() {
        log::error!("fatal: {e}");
        std::process::exit(1);
    }
}
