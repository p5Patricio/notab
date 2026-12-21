//! Tray flyout window (Slint): now playing, transport controls and volume.
//!
//! The window is created when opened and dropped when closed, so it costs no
//! memory while hidden.

use crate::ui::Flyout;

use crate::hotkeys::Action;
use crate::media::ARTWORK_SIZE;
use crate::pear::RepeatState;
use crate::worker::{Snapshot, WorkerMsg};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, Image, PhysicalPosition, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// Logical size of the window; must match `ui/flyout.slint`.
const WIDTH: f32 = 360.0;
const HEIGHT: f32 = 218.0;
const MARGIN: f32 = 12.0;
/// How long a slider drag wins over the polled volume.
const VOLUME_HOLD: Duration = Duration::from_millis(1500);
const REFRESH: Duration = Duration::from_millis(1000);

pub struct FlyoutWindow {
    ui: Flyout,
    _refresh: Timer,
    track_key: Option<String>,
    volume_touched: Rc<Cell<Option<Instant>>>,
    repeat_touched: Rc<Cell<Option<Instant>>>,
    /// Last Pear state from a snapshot; decides whether a click flips the button.
    repeat_state: Rc<Cell<RepeatState>>,
}

impl FlyoutWindow {
    /// Creates and shows the flyout next to `anchor` (the tray icon rectangle).
    /// `on_close` and `on_refresh` are invoked from the UI thread.
    pub fn open(
        worker: Sender<WorkerMsg>,
        anchor: Option<tray_icon::Rect>,
        hotkeys_paused: bool,
        on_close: impl Fn() + Clone + 'static,
        on_refresh: impl Fn() + 'static,
        on_open_hotkeys: impl Fn() + 'static,
    ) -> Result<Self, String> {
        let ui = Flyout::new().map_err(|e| format!("flyout: {e}"))?;
        ui.set_hotkeys_paused(hotkeys_paused);
        let volume_touched = Rc::new(Cell::new(None));
        let repeat_touched = Rc::new(Cell::new(None));
        // Until the first snapshot arrives, behave as if Pear were reachable.
        let repeat_state = Rc::new(Cell::new(RepeatState::Mode(None)));

        let (w, touched) = (worker.clone(), volume_touched.clone());
        ui.on_volume_changed(move |v| {
            touched.set(Some(Instant::now()));
            let _ = w.send(WorkerMsg::SetVolume(v / 100.0));
        });
        let (w, weak) = (worker.clone(), ui.as_weak());
        ui.on_toggle_mute(move || {
            if let Some(ui) = weak.upgrade() {
                let muted = !ui.get_muted();
                ui.set_muted(muted);
                let _ = w.send(WorkerMsg::SetMute(muted));
            }
        });
        let (w, weak) = (worker.clone(), ui.as_weak());
        ui.on_play_pause(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_playing(!ui.get_playing()); // optimistic; the next refresh corrects it
            }
            let _ = w.send(WorkerMsg::Action(Action::PlayPause));
        });
        let w = worker.clone();
        ui.on_next(move || {
            let _ = w.send(WorkerMsg::Action(Action::NextTrack));
        });
        let w = worker.clone();
        ui.on_previous(move || {
            let _ = w.send(WorkerMsg::Action(Action::PrevTrack));
        });
        let (w, weak, touched, state) = (worker, ui.as_weak(), repeat_touched.clone(), repeat_state.clone());
        ui.on_toggle_repeat(move || {
            // Flip optimistically only when Pear answered last time; an unreachable
            // Pear would leave the button showing a state that never happened.
            if state.get().is_reachable() {
                if let Some(ui) = weak.upgrade() {
                    ui.set_repeat_one(!ui.get_repeat_one()); // the next snapshot corrects it
                }
                touched.set(Some(Instant::now()));
            }
            let _ = w.send(WorkerMsg::Action(Action::RepeatOne));
        });
        let close = on_close.clone();
        ui.on_dismiss(close);
        ui.on_open_hotkeys(on_open_hotkeys);

        // Close when the user clicks anywhere else.
        ui.window().on_winit_window_event(move |_, event| {
            if matches!(event, winit::event::WindowEvent::Focused(false)) {
                on_close();
            }
            EventResult::Propagate
        });

        let pos = position(anchor, WIDTH, HEIGHT);
        ui.window().set_position(pos);
        ui.show().map_err(|e| format!("show flyout: {e}"))?;
        ui.window().set_position(pos);
        ui.window().with_winit_window(|w| w.focus_window());

        let refresh = Timer::default();
        refresh.start(TimerMode::Repeated, REFRESH, on_refresh);

        Ok(Self { ui, _refresh: refresh, track_key: None, volume_touched, repeat_touched, repeat_state })
    }

    /// Key of the track whose artwork is already shown.
    pub fn known_key(&self) -> Option<String> {
        self.track_key.clone()
    }

    pub fn set_hotkeys_paused(&self, paused: bool) {
        self.ui.set_hotkeys_paused(paused);
    }

    pub fn apply(&mut self, snap: Snapshot) {
        let ui = &self.ui;
        let repeat = snap.repeat;
        self.repeat_state.set(repeat);
        ui.set_repeat_available(repeat.is_reachable());
        ui.set_repeat_hint(repeat.hint().into());
        // Pear may show its authorization dialog on the first click, so keep the
        // optimistic state a little longer than for the volume slider. Only a
        // real mode waits; unreachable or not allowed shows "off" right away.
        let repeat_fresh = matches!(repeat, RepeatState::Mode(_))
            && self.repeat_touched.get().is_some_and(|t| t.elapsed() < VOLUME_HOLD * 2);
        if !repeat_fresh {
            ui.set_repeat_one(repeat.is_repeat_one());
        }
        match snap.audio {
            Some((volume, muted)) => {
                ui.set_has_audio(true);
                ui.set_muted(muted);
                let dragging = self.volume_touched.get().is_some_and(|t| t.elapsed() < VOLUME_HOLD);
                if !dragging {
                    ui.set_volume((volume * 100.0).round());
                }
            }
            None => ui.set_has_audio(false),
        }
        match snap.media {
            Some(np) => {
                ui.set_has_media(true);
                ui.set_playing(np.playing);
                ui.set_track_title(np.title.as_str().into());
                ui.set_track_artist(np.artist.as_str().into());
                let key = np.key();
                if self.track_key.as_deref() != Some(key.as_str()) {
                    match np.artwork {
                        Some(px) => {
                            let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&px, ARTWORK_SIZE, ARTWORK_SIZE);
                            ui.set_artwork(Image::from_rgba8(buf));
                            ui.set_has_artwork(true);
                            self.track_key = Some(key);
                        }
                        // Keep retrying: apps often publish the thumbnail after the title.
                        None => ui.set_has_artwork(false),
                    }
                }
            }
            None => {
                ui.set_has_media(false);
                ui.set_playing(false);
                ui.set_has_artwork(false);
                self.track_key = None;
            }
        }
    }
}

impl Drop for FlyoutWindow {
    fn drop(&mut self) {
        let _ = self.ui.hide();
    }
}

/// Places the flyout next to the tray icon, inside the monitor's work area
/// (so it never overlaps the taskbar, wherever the taskbar is docked).
pub(crate) fn position(anchor: Option<tray_icon::Rect>, width: f32, height: f32) -> PhysicalPosition {
    let (ax, ay) = match anchor {
        Some(r) => (
            (r.position.x + f64::from(r.size.width) / 2.0) as i32,
            (r.position.y + f64::from(r.size.height) / 2.0) as i32,
        ),
        None => {
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
            }
            (p.x, p.y)
        }
    };
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: ax, y: ay }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = dpi_x as f32 / 96.0;
        let (w, h, m) = ((width * scale) as i32, (height * scale) as i32, (MARGIN * scale) as i32);
        let wa = info.rcWork;

        let x = if ax <= wa.left {
            wa.left + m // taskbar docked left
        } else if ax >= wa.right {
            wa.right - w - m // taskbar docked right
        } else {
            (ax - w / 2).clamp(wa.left + m, (wa.right - w - m).max(wa.left + m))
        };
        let y = if ay <= wa.top { wa.top + m } else { wa.bottom - h - m };
        PhysicalPosition::new(x, y)
    }
}
