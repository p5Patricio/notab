#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! NoTab: control the volume and playback of one music app with global hotkeys,
//! without Alt+Tab and without browser tabs hijacking media keys.

mod audio;
mod config;
mod flyout;
mod hotkeys;
mod media;
mod startup;
mod tray;
mod worker;

use config::Config;
use flyout::FlyoutWindow;
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use hotkeys::HotkeyRegistry;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use tray_icon::menu::MenuEvent;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};
use worker::{ComGuard, WorkerMsg};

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

/// A click on the tray icon right after the flyout lost focus (because of that
/// same click) must not reopen it.
const REOPEN_GUARD: Duration = Duration::from_millis(300);

struct App {
    cfg_path: PathBuf,
    cfg: Arc<Config>,
    worker: Sender<WorkerMsg>,
    registry: HotkeyRegistry,
    tray: tray::Tray,
    paused: bool,
    flyout: Option<FlyoutWindow>,
    flyout_closed_at: Option<Instant>,
}

thread_local! {
    /// UI-thread state. Every event reaches it through `with_app` on the Slint event loop.
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app(f: impl FnOnce(&mut App)) {
    APP.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(app) = guard.as_mut()
        {
            f(app);
        }
    });
}

/// Runs `f` on the UI thread from any thread.
fn post(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

impl App {
    fn apply_hotkeys(&mut self) {
        if self.paused {
            self.registry.unregister_all();
            self.tray.set_status(false, "");
            log::info!("hotkeys paused");
        } else {
            let n = self.registry.register_all(&self.cfg.hotkeys);
            let detail = if n == 6 { String::new() } else { format!("{n}/6 hotkeys, see log") };
            self.tray.set_status(true, &detail);
        }
        if let Some(f) = &self.flyout {
            f.set_hotkeys_paused(self.paused);
        }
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
            self.flyout = None;
            let _ = slint::quit_event_loop();
        }
    }

    fn handle_hotkey(&mut self, event: GlobalHotKeyEvent) {
        if event.state() != HotKeyState::Pressed {
            return;
        }
        if let Some(action) = self.registry.action_for(event.id()) {
            let _ = self.worker.send(WorkerMsg::Action(action));
            self.request_snapshot(); // keep an open flyout in sync
        }
    }

    fn handle_tray(&mut self, event: TrayIconEvent) {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, rect, .. } = event {
            if self.flyout.is_some() {
                self.close_flyout();
            } else if self.flyout_closed_at.is_none_or(|t| t.elapsed() > REOPEN_GUARD) {
                self.open_flyout(Some(rect));
            }
        }
    }

    fn open_flyout(&mut self, anchor: Option<tray_icon::Rect>) {
        let on_close = || post(|app| app.close_flyout());
        let on_refresh = || with_app(|app| app.request_snapshot());
        match FlyoutWindow::open(self.worker.clone(), anchor, self.paused, on_close, on_refresh) {
            Ok(f) => {
                self.flyout = Some(f);
                self.request_snapshot();
            }
            Err(e) => log::error!("{e}"),
        }
    }

    fn close_flyout(&mut self) {
        if self.flyout.take().is_some() {
            self.flyout_closed_at = Some(Instant::now());
        }
    }

    fn request_snapshot(&self) {
        let Some(f) = &self.flyout else { return };
        let reply = Box::new(|snap| post(move |app| {
            if let Some(f) = app.flyout.as_mut() {
                f.apply(snap);
            }
        }));
        let _ = self.worker.send(WorkerMsg::Snapshot { known_key: f.known_key(), reply });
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

    // Slint's winit event loop pumps all Win32 messages of this thread, including
    // the hidden windows used by the tray icon and the hotkeys.
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|attrs| {
            use slint::winit_030::winit::platform::windows::{CornerPreference, WindowAttributesExtWindows};
            attrs.with_skip_taskbar(true).with_corner_preference(CornerPreference::Round)
        })
        .select()
        .map_err(|e| format!("UI backend: {e}"))?;

    let cfg_path = config::config_path();
    let cfg = Arc::new(load_config(&cfg_path));
    log::info!("config: {}", cfg_path.display());
    sync_autostart(cfg.start_with_windows);

    let worker = worker::spawn(cfg.clone());
    let registry = HotkeyRegistry::new()?;
    let tray = tray::Tray::new(startup::is_enabled())?;
    let mut app = App {
        cfg_path,
        cfg,
        worker,
        registry,
        tray,
        paused: false,
        flyout: None,
        flyout_closed_at: None,
    };
    app.apply_hotkeys();
    APP.with(|cell| *cell.borrow_mut() = Some(app));

    GlobalHotKeyEvent::set_event_handler(Some(|e| post(move |app| app.handle_hotkey(e))));
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(|e: MenuEvent| post(move |app| app.handle_menu(e)))));
    TrayIconEvent::set_event_handler(Some(|e| post(move |app| app.handle_tray(e))));

    slint::run_event_loop_until_quit().map_err(|e| format!("event loop: {e}"))?;

    // Drop the app (unregisters hotkeys, removes the tray icon) before exiting.
    APP.with(|cell| cell.borrow_mut().take());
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
