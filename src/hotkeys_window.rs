//! Hotkeys window (Slint): lists the global shortcuts and records new ones.
//!
//! Recording reads the *physical* key from winit (`KeyCode`), so it works with
//! any keyboard layout and tells the numpad apart. It only sees keys sent to
//! NoTab's own focused window: no keyboard hooks are involved.

use crate::config::HotkeysConfig;
use crate::hotkeys::{self, ACTIONS, Action, Capture};
use crate::ui::{HotkeyRow, HotkeysWindow as Ui};
use slint::winit_030::winit::event::{ElementState, WindowEvent};
use slint::winit_030::winit::keyboard::{ModifiersState, PhysicalKey};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

/// Logical size of the window; must match `ui/hotkeys.slint`.
const WIDTH: f32 = 380.0;
const HEIGHT: f32 = 524.0;

/// UI events, forwarded to the app on the UI thread.
pub enum HotkeysEvent {
    StartCapture(Action),
    Captured(Action, Capture),
    CancelCapture,
    TogglePause,
    ResetDefaults,
    OpenConfig,
    Close,
}

pub struct HotkeysWindow {
    ui: Ui,
    capturing: Rc<Cell<i32>>,
}

impl HotkeysWindow {
    pub fn open(
        anchor: Option<tray_icon::Rect>,
        paused: bool,
        send: impl Fn(HotkeysEvent) + Clone + 'static,
    ) -> Result<Self, String> {
        let ui = Ui::new().map_err(|e| format!("hotkeys window: {e}"))?;
        ui.set_paused(paused);
        let capturing = Rc::new(Cell::new(-1));

        let s = send.clone();
        ui.on_start_capture(move |i| {
            if let Some(action) = usize::try_from(i).ok().and_then(|i| ACTIONS.get(i)) {
                s(HotkeysEvent::StartCapture(*action));
            }
        });
        let s = send.clone();
        ui.on_cancel_capture(move || s(HotkeysEvent::CancelCapture));
        let s = send.clone();
        ui.on_toggle_pause(move || s(HotkeysEvent::TogglePause));
        let s = send.clone();
        ui.on_reset_defaults(move || s(HotkeysEvent::ResetDefaults));
        let s = send.clone();
        ui.on_open_config(move || s(HotkeysEvent::OpenConfig));
        let s = send.clone();
        ui.on_dismiss(move || s(HotkeysEvent::Close));

        let (cap, mods) = (capturing.clone(), Rc::new(Cell::new(ModifiersState::empty())));
        ui.window().on_winit_window_event(move |_, event| match event {
            WindowEvent::Focused(false) => {
                send(HotkeysEvent::Close);
                EventResult::Propagate
            }
            WindowEvent::ModifiersChanged(m) => {
                mods.set(m.state());
                EventResult::Propagate
            }
            WindowEvent::KeyboardInput { event, .. } if cap.get() >= 0 => {
                if event.state == ElementState::Pressed && !event.repeat {
                    let action = ACTIONS[cap.get() as usize];
                    if let PhysicalKey::Code(code) = event.physical_key {
                        let m = mods.get();
                        let result = hotkeys::combo_from_capture(
                            &format!("{code:?}"),
                            m.control_key(),
                            m.alt_key(),
                            m.shift_key(),
                            m.super_key(),
                        );
                        if result != Capture::Incomplete {
                            send(HotkeysEvent::Captured(action, result));
                        }
                    }
                }
                EventResult::PreventDefault // keep Slint from acting on recorded keys
            }
            _ => EventResult::Propagate,
        });

        let pos = crate::flyout::position(anchor, WIDTH, HEIGHT);
        ui.window().set_position(pos);
        ui.show().map_err(|e| format!("show hotkeys window: {e}"))?;
        ui.window().set_position(pos);
        ui.window().with_winit_window(|w| w.focus_window());
        Ok(Self { ui, capturing })
    }

    pub fn is_capturing(&self) -> bool {
        self.capturing.get() >= 0
    }

    pub fn set_capturing(&self, action: Option<Action>) {
        let index = action.and_then(|a| ACTIONS.iter().position(|x| *x == a)).map_or(-1, |i| i as i32);
        self.capturing.set(index);
        self.ui.set_capturing(index);
    }

    pub fn set_paused(&self, paused: bool) {
        self.ui.set_paused(paused);
    }

    pub fn set_status(&self, text: &str, is_error: bool) {
        self.ui.set_status(text.into());
        self.ui.set_status_is_error(is_error);
    }

    /// Shows the configured combinations and, per action, why it is not active.
    pub fn set_rows(&self, cfg: &HotkeysConfig, failures: &HashMap<Action, String>, paused: bool) {
        let rows: Vec<HotkeyRow> = ACTIONS
            .iter()
            .map(|&action| {
                let keys: Vec<SharedString> =
                    hotkeys::display_parts(hotkeys::get_binding(cfg, action)).into_iter().map(Into::into).collect();
                let error = if paused { String::new() } else { failures.get(&action).cloned().unwrap_or_default() };
                HotkeyRow {
                    label: action.label().into(),
                    keys: ModelRc::new(VecModel::from(keys)),
                    error: error.into(),
                }
            })
            .collect();
        self.ui.set_rows(ModelRc::new(VecModel::from(rows)));
    }
}

impl Drop for HotkeysWindow {
    fn drop(&mut self) {
        let _ = self.ui.hide();
    }
}
