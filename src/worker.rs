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
use std::sync::mpsc::{self, Receiver, Sender};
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

fn run(mut cfg: Arc<Config>, rx: Receiver<WorkerMsg>) {
    let _com = ComGuard::new(true);
    let mut pear = PearClient::new(cfg.pear_api_port);
    for msg in rx {
        match msg {
            WorkerMsg::Config(c) => {
                pear.set_port(c.pear_api_port);
                cfg = c;
            }
            WorkerMsg::Action(Action::RepeatOne) => toggle_repeat(&mut pear),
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

fn toggle_repeat(pear: &mut PearClient) {
    match pear.toggle_repeat_one() {
        Ok(Some(RepeatMode::One)) => log::info!("repeat_one: repeating the current track"),
        Ok(Some(RepeatMode::None)) => log::info!("repeat_one: repeat off"),
        Ok(Some(RepeatMode::All)) => log::warn!("repeat_one: Pear still reports repeat all after toggling"),
        Ok(None) => log::warn!("repeat_one: clicked repeat, but Pear did not report the resulting mode"),
        Err(e) => log::warn!("repeat_one: {e}"),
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
