//! Background thread for all audio (WASAPI) and media (SMTC) calls.
//!
//! These calls can block (WinRT `join`), so they never run on the UI thread that
//! pumps the tray, hotkey and flyout messages.

use crate::config::Config;
use crate::hotkeys::Action;
use crate::media::{self, MediaCommand, NowPlaying};
use crate::pear::{PearClient, RepeatMode, RepeatState};
use crate::audio;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// Balances `CoInitializeEx` on the current thread.
pub struct ComGuard(bool);

impl ComGuard {
    pub fn new(multithreaded: bool) -> Self {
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

/// State shown by the flyout.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// `(volume 0..=1, muted)` of the target app's audio session.
    pub audio: Option<(f32, bool)>,
    pub media: Option<NowPlaying>,
    /// Whether Pear's API Server is reachable, NoTab is allowed, and the repeat mode.
    pub repeat: RepeatState,
}

pub type SnapshotReply = Box<dyn FnOnce(Snapshot) + Send>;

pub enum WorkerMsg {
    Config(Arc<Config>),
    Action(Action),
    SetVolume(f32),
    SetMute(bool),
    /// Reads the current state; artwork is skipped when the track matches `known_key`.
    Snapshot { known_key: Option<String>, reply: SnapshotReply },
}

pub fn spawn(cfg: Arc<Config>) -> Sender<WorkerMsg> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || run(cfg, rx));
    tx
}

/// How often sticky repeat checks that Pear still repeats the current track.
const STICKY_CHECK: Duration = Duration::from_secs(1);

fn run(mut cfg: Arc<Config>, rx: Receiver<WorkerMsg>) {
    let _com = ComGuard::new(true);
    let mut pear = PearClient::new(cfg.pear_api_port);
    // Set by the repeat hotkey; cleared only by it. YouTube Music resets repeat
    // when another track is picked, so while this is on Pear is polled.
    let mut sticky = false;
    loop {
        let msg = if sticky {
            match rx.recv_timeout(STICKY_CHECK) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Timeout) => {
                    keep_repeating(&mut pear);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(msg) => msg,
                Err(_) => break,
            }
        };
        match msg {
            WorkerMsg::Config(c) => {
                pear.set_port(c.pear_api_port);
                cfg = c;
            }
            WorkerMsg::Action(Action::RepeatOne) => sticky = toggle_repeat(&mut pear, sticky),
            WorkerMsg::Action(action) => run_action(&cfg, action),
            WorkerMsg::SetVolume(v) => {
                if let Err(e) = audio::set_volume(&cfg.target_processes, v) {
                    log::warn!("set volume: {e}");
                }
            }
            WorkerMsg::SetMute(m) => {
                if let Err(e) = audio::set_mute(&cfg.target_processes, m) {
                    log::warn!("set mute: {e}");
                }
            }
            WorkerMsg::Snapshot { known_key, reply } => reply(snapshot(&cfg, &mut pear, known_key.as_deref())),
        }
    }
}

fn snapshot(cfg: &Config, pear: &mut PearClient, known_key: Option<&str>) -> Snapshot {
    let audio = audio::target_state(&cfg.target_processes).unwrap_or_else(|e| {
        log::debug!("audio state: {e}");
        None
    });
    let media = media::now_playing(&cfg.smtc_app_ids, &cfg.smtc_exclude_ids, known_key).unwrap_or_else(|e| {
        log::debug!("now playing: {e}");
        None
    });
    // Never authenticates, so opening the flyout never pops Pear's dialog.
    let repeat = pear.repeat_state();
    Snapshot { audio, media, repeat }
}

/// Handles the repeat hotkey and returns the new sticky state. When sticky
/// repeat is on, the hotkey always turns it off (even if Pear already reset it).
fn toggle_repeat(pear: &mut PearClient, sticky: bool) -> bool {
    let result = if sticky { pear.set_repeat(RepeatMode::None) } else { pear.toggle_repeat_one() };
    match &result {
        Ok(Some(RepeatMode::One)) => log::info!("repeat_one: repeating tracks until the hotkey is pressed again"),
        Ok(Some(RepeatMode::None)) => log::info!("repeat_one: repeat off"),
        Ok(Some(RepeatMode::All)) => log::warn!("repeat_one: Pear still reports repeat all after toggling"),
        Ok(None) => log::warn!("repeat_one: clicked repeat, but Pear did not report the resulting mode"),
        Err(e) => log::warn!("repeat_one: {e}"),
    }
    !sticky && matches!(result, Ok(Some(RepeatMode::One)))
}

/// Puts "repeat one" back after YouTube Music reset it (new track picked).
fn keep_repeating(pear: &mut PearClient) {
    let observed = match pear.repeat_mode() {
        Ok(mode) => mode,
        Err(e) => {
            log::debug!("sticky repeat: {e}");
            return;
        }
    };
    if let Some(target) = crate::pear::sticky_restore(true, observed) {
        match pear.set_repeat(target) {
            Ok(Some(RepeatMode::One)) => log::info!("repeat_one: track changed, repeat restored"),
            Ok(other) => log::warn!("repeat_one: could not restore repeat (Pear reports {other:?})"),
            Err(e) => log::warn!("repeat_one: restoring repeat: {e}"),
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
        Action::RepeatOne => return, // handled by `toggle_repeat`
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
