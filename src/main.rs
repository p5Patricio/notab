#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! NoTab: control the volume and playback of one music app with global hotkeys,
//! without Alt+Tab and without browser tabs hijacking media keys.

mod audio;
mod config;
mod flyout;
mod hotkeys;
mod hotkeys_window;
mod media;
mod pear;
mod startup;
mod tray;
mod ui;
mod worker;

use config::Config;
use flyout::FlyoutWindow;
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use hotkeys::{Action, Capture, HotkeyRegistry};
use hotkeys_window::{HotkeysEvent, HotkeysWindow};
use std::collections::HashMap;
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
    hotkeys_window: Option<HotkeysWindow>,
    /// Why each action is not registered, from the last registration attempt.
    failures: HashMap<Action, String>,
    /// Where the tray icon was last clicked, to place windows next to it.
    last_anchor: Option<tray_icon::Rect>,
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
            self.failures = self.registry.register_all(&self.cfg.hotkeys);
            let bound = hotkeys::bindings(&self.cfg.hotkeys).iter().filter(|(_, t)| !hotkeys::is_unbound(t)).count();
            let n = bound - self.failures.len();
            let detail = if self.failures.is_empty() { String::new() } else { format!("{n}/{bound} hotkeys, see log") };
            self.tray.set_status(true, &detail);
        }
        self.tray.pause.set_checked(self.paused);
        if let Some(f) = &self.flyout {
            f.set_hotkeys_paused(self.paused);
        }
        if let Some(w) = &self.hotkeys_window {
            w.set_paused(self.paused);
            w.set_rows(&self.cfg.hotkeys, &self.failures, self.paused);
        }
    }

    fn set_config(&mut self, cfg: Config) {
        if let Err(e) = cfg.save(&self.cfg_path) {
            log::error!("saving config: {e}");
        }
        self.cfg = Arc::new(cfg);
        let _ = self.worker.send(WorkerMsg::Config(self.cfg.clone()));
    }

    fn open_hotkeys(&mut self) {
        self.close_flyout();
        if self.hotkeys_window.is_some() {
            return;
        }
        let send = |event| post(move |app| app.handle_hotkeys_event(event));
        match HotkeysWindow::open(self.last_anchor, self.paused, send) {
            Ok(w) => {
                w.set_rows(&self.cfg.hotkeys, &self.failures, self.paused);
                self.hotkeys_window = Some(w);
            }
            Err(e) => log::error!("{e}"),
        }
    }

    fn close_hotkeys(&mut self) {
        if let Some(w) = self.hotkeys_window.take()
            && w.is_capturing()
        {
            self.apply_hotkeys(); // recording had unregistered them
        }
    }

    fn handle_hotkeys_event(&mut self, event: HotkeysEvent) {
        match event {
            HotkeysEvent::StartCapture(action) => {
                // Registered hotkeys would swallow the very keys being recorded.
                self.registry.unregister_all();
                if let Some(w) = &self.hotkeys_window {
                    w.set_capturing(Some(action));
                    w.set_status(&format!("Recording {}...", action.label().to_lowercase()), false);
                }
            }
            HotkeysEvent::Captured(action, capture) => self.finish_capture(action, capture),
            HotkeysEvent::CancelCapture => self.end_capture("", false),
            HotkeysEvent::TogglePause => {
                self.paused = !self.paused;
                if let Some(w) = &self.hotkeys_window {
                    w.set_capturing(None);
                }
                self.apply_hotkeys();
            }
            HotkeysEvent::ResetDefaults => {
                let mut cfg = (*self.cfg).clone();
                cfg.hotkeys = config::HotkeysConfig::default();
                self.set_config(cfg);
                self.end_capture("Restored default hotkeys", false);
            }
            HotkeysEvent::OpenConfig => open_with_default_app(&self.cfg_path),
            HotkeysEvent::Close => self.close_hotkeys(),
        }
    }

    /// Leaves recording mode, re-registers the hotkeys and shows `status`.
    fn end_capture(&mut self, status: &str, is_error: bool) {
        if let Some(w) = &self.hotkeys_window {
            w.set_capturing(None);
        }
        self.apply_hotkeys();
        if let Some(w) = &self.hotkeys_window {
            w.set_status(status, is_error);
        }
    }

    fn finish_capture(&mut self, action: Action, capture: Capture) {
        let text = match capture {
            Capture::Combo(text) => text,
            Capture::Clear => {
                let mut cfg = (*self.cfg).clone();
                hotkeys::set_binding(&mut cfg.hotkeys, action, "");
                self.set_config(cfg);
                log::info!("{} cleared", action.name());
                return self.end_capture(&format!("{} has no hotkey now", action.label()), false);
            }
            Capture::Cancel => return self.end_capture("", false),
            Capture::Invalid(reason) => {
                // Stay in recording mode so the user can try again right away.
                if let Some(w) = &self.hotkeys_window {
                    w.set_status(&reason, true);
                }
                return;
            }
            Capture::Incomplete => return,
        };
        if let Some(other) = self.duplicate_of(action, &text) {
            return self.end_capture(&format!("{text} is already used by {}", other.label()), true);
        }
        let old = (*self.cfg).clone();
        let mut cfg = old.clone();
        hotkeys::set_binding(&mut cfg.hotkeys, action, &text);
        // Test the new set for real: RegisterHotKey is the only way to know if
        // another program owns the combination.
        let failures = self.registry.register_all(&cfg.hotkeys);
        if failures.contains_key(&action) {
            self.end_capture(&format!("{text} is taken by another program"), true);
            return;
        }
        self.set_config(cfg);
        log::info!("{} set to {text}", action.name());
        self.end_capture(&format!("{} set to {text}", action.label()), false);
    }

    /// Another action already bound to the same combination, if any.
    fn duplicate_of(&self, action: Action, text: &str) -> Option<Action> {
        let id = hotkeys::parse_hotkey(text).ok()?.id();
        hotkeys::bindings(&self.cfg.hotkeys).into_iter().find_map(|(other, t)| {
            (other != action && hotkeys::parse_hotkey(t).is_ok_and(|h| h.id() == id)).then_some(other)
        })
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
            if let Some(w) = &self.hotkeys_window {
                w.set_capturing(None);
            }
            self.apply_hotkeys();
        } else if id == *self.tray.hotkeys.id() {
            self.open_hotkeys();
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
            self.hotkeys_window = None;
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
            self.last_anchor = Some(rect);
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
        let on_open_hotkeys = || post(|app| app.open_hotkeys());
        match FlyoutWindow::open(self.worker.clone(), anchor, self.paused, on_close, on_refresh, on_open_hotkeys) {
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
        hotkeys_window: None,
        failures: HashMap::new(),
        last_anchor: None,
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
