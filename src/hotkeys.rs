//! Global hotkeys via `RegisterHotKey` (through the `global-hotkey` crate).
//!
//! No low-level keyboard hooks are used, which keeps NoTab safe for anti-cheat software.

use crate::config::HotkeysConfig;
use global_hotkey::GlobalHotKeyManager;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use std::collections::HashMap;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    VolumeUp,
    VolumeDown,
    Mute,
    RepeatOne,
    PlayPause,
    NextTrack,
    PrevTrack,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Action::VolumeUp => "volume_up",
            Action::VolumeDown => "volume_down",
            Action::Mute => "mute",
            Action::RepeatOne => "repeat_one",
            Action::PlayPause => "play_pause",
            Action::NextTrack => "next_track",
            Action::PrevTrack => "prev_track",
        }
    }

    /// Human-readable label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Action::VolumeUp => "Volume up",
            Action::VolumeDown => "Volume down",
            Action::Mute => "Mute / unmute",
            Action::RepeatOne => "Repeat track",
            Action::PlayPause => "Play / pause",
            Action::NextTrack => "Next track",
            Action::PrevTrack => "Previous track",
        }
    }
}

/// All actions, in display order.
pub const ACTIONS: [Action; 7] = [
    Action::VolumeUp,
    Action::VolumeDown,
    Action::PlayPause,
    Action::NextTrack,
    Action::PrevTrack,
    Action::RepeatOne,
    Action::Mute,
];

fn slot(cfg: &mut HotkeysConfig, action: Action) -> &mut String {
    match action {
        Action::VolumeUp => &mut cfg.volume_up,
        Action::VolumeDown => &mut cfg.volume_down,
        Action::Mute => &mut cfg.mute,
        Action::RepeatOne => &mut cfg.repeat_one,
        Action::PlayPause => &mut cfg.play_pause,
        Action::NextTrack => &mut cfg.next_track,
        Action::PrevTrack => &mut cfg.prev_track,
    }
}

pub fn get_binding(cfg: &HotkeysConfig, action: Action) -> &str {
    bindings(cfg).into_iter().find(|(a, _)| *a == action).map(|(_, t)| t).unwrap_or("")
}

pub fn set_binding(cfg: &mut HotkeysConfig, action: Action, text: &str) {
    *slot(cfg, action) = text.to_string();
}

/// Pairs each action with its configured key combination, in a stable order.
pub fn bindings(cfg: &HotkeysConfig) -> [(Action, &str); 7] {
    [
        (Action::VolumeUp, cfg.volume_up.as_str()),
        (Action::VolumeDown, cfg.volume_down.as_str()),
        (Action::Mute, cfg.mute.as_str()),
        (Action::RepeatOne, cfg.repeat_one.as_str()),
        (Action::PlayPause, cfg.play_pause.as_str()),
        (Action::NextTrack, cfg.next_track.as_str()),
        (Action::PrevTrack, cfg.prev_track.as_str()),
    ]
}

/// Config-file name of a key, the inverse of `parse_key`.
fn key_name(code: Code) -> Option<String> {
    let name = match code {
        Code::ArrowUp => "Up".into(),
        Code::ArrowDown => "Down".into(),
        Code::ArrowLeft => "Left".into(),
        Code::ArrowRight => "Right".into(),
        Code::Escape => "Esc".into(),
        other => {
            let s = other.to_string();
            if let Some(letter) = s.strip_prefix("Key") {
                letter.to_string()
            } else if let Some(digit) = s.strip_prefix("Digit") {
                digit.to_string()
            } else {
                s
            }
        }
    };
    // Only names the parser understands round-trip.
    parse_key(&name).filter(|c| *c == code).map(|_| name)
}

/// Canonical config text of a hotkey, e.g. `"Ctrl+Alt+Up"`.
pub fn format_hotkey(mods: Modifiers, code: Code) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for (m, name) in [
        (Modifiers::CONTROL, "Ctrl"),
        (Modifiers::ALT, "Alt"),
        (Modifiers::SHIFT, "Shift"),
        (Modifiers::META, "Win"),
    ] {
        if mods.contains(m) {
            parts.push(name.into());
        }
    }
    parts.push(key_name(code)?);
    Some(parts.join("+"))
}

/// Keycaps to show in the UI for a configured combination (`["Ctrl", "Alt", "↑"]`).
/// Unparseable text is shown as-is so the user can see what is wrong.
pub fn display_parts(text: &str) -> Vec<String> {
    if is_unbound(text) {
        return Vec::new();
    }
    let Ok(hk) = parse_hotkey(text) else {
        return vec![text.trim().to_string()];
    };
    let Some(canonical) = format_hotkey(hk.mods, hk.key) else {
        return vec![text.trim().to_string()];
    };
    canonical
        .split('+')
        .map(|p| match p {
            "Up" => "↑".to_string(),
            "Down" => "↓".to_string(),
            "Left" => "←".to_string(),
            "Right" => "→".to_string(),
            p => p.strip_prefix("Numpad").map(|n| format!("Num {n}")).unwrap_or_else(|| p.to_string()),
        })
        .collect()
}

/// An empty binding means the action has no hotkey.
pub fn is_unbound(text: &str) -> bool {
    text.trim().is_empty()
}

/// Result of a key press while the hotkey editor is listening.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capture {
    /// Only a modifier was pressed; keep listening.
    Incomplete,
    /// Escape without modifiers.
    Cancel,
    /// Backspace or Delete without modifiers: remove the binding.
    Clear,
    Combo(String),
    Invalid(String),
}

/// Turns a physical key (W3C code name such as `"KeyM"`, as reported by winit)
/// plus held modifiers into a config combination. Layout-independent.
pub fn combo_from_capture(code_name: &str, ctrl: bool, alt: bool, shift: bool, win: bool) -> Capture {
    const MODIFIER_KEYS: [&str; 8] = [
        "ControlLeft", "ControlRight", "AltLeft", "AltRight", "ShiftLeft", "ShiftRight", "SuperLeft", "SuperRight",
    ];
    if MODIFIER_KEYS.contains(&code_name) || code_name.starts_with("Meta") {
        return Capture::Incomplete;
    }
    let mut mods = Modifiers::empty();
    for (held, m) in [(ctrl, Modifiers::CONTROL), (alt, Modifiers::ALT), (shift, Modifiers::SHIFT), (win, Modifiers::META)] {
        if held {
            mods |= m;
        }
    }
    if mods.is_empty() {
        match code_name {
            "Escape" => return Capture::Cancel,
            "Backspace" | "Delete" => return Capture::Clear,
            _ => {}
        }
    }
    let Ok(code) = Code::from_str(code_name) else {
        return Capture::Invalid(format!("Unsupported key ({code_name})"));
    };
    let is_function_key = code_name.strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok());
    if mods.is_empty() && !is_function_key {
        return Capture::Invalid("Add Ctrl, Alt, Shift or Win".into());
    }
    match format_hotkey(mods, code) {
        Some(text) => Capture::Combo(text),
        None => Capture::Invalid(format!("Unsupported key ({code_name})")),
    }
}

fn parse_modifier(token: &str) -> Option<Modifiers> {
    match token {
        "ctrl" | "control" => Some(Modifiers::CONTROL),
        "alt" => Some(Modifiers::ALT),
        "shift" => Some(Modifiers::SHIFT),
        "win" | "super" | "meta" | "cmd" => Some(Modifiers::META),
        _ => None,
    }
}

fn parse_key(token: &str) -> Option<Code> {
    let lower = token.to_ascii_lowercase();
    let named = match lower.as_str() {
        "up" | "arrowup" => Some(Code::ArrowUp),
        "down" | "arrowdown" => Some(Code::ArrowDown),
        "left" | "arrowleft" => Some(Code::ArrowLeft),
        "right" | "arrowright" => Some(Code::ArrowRight),
        "space" | "spacebar" => Some(Code::Space),
        "enter" | "return" => Some(Code::Enter),
        "tab" => Some(Code::Tab),
        "esc" | "escape" => Some(Code::Escape),
        "backspace" => Some(Code::Backspace),
        "insert" | "ins" => Some(Code::Insert),
        "delete" | "del" => Some(Code::Delete),
        "home" => Some(Code::Home),
        "end" => Some(Code::End),
        "pageup" | "pgup" => Some(Code::PageUp),
        "pagedown" | "pgdn" => Some(Code::PageDown),
        "numpadadd" | "numpadplus" | "num+" => Some(Code::NumpadAdd),
        "numpadsubtract" | "numpadminus" | "num-" => Some(Code::NumpadSubtract),
        "numpadmultiply" | "num*" => Some(Code::NumpadMultiply),
        "numpaddivide" | "num/" => Some(Code::NumpadDivide),
        "numpaddecimal" | "num." => Some(Code::NumpadDecimal),
        "numpadenter" => Some(Code::NumpadEnter),
        _ => None,
    };
    if named.is_some() {
        return named;
    }

    let bytes = lower.as_bytes();
    // Single letter or digit.
    if bytes.len() == 1 {
        let c = bytes[0];
        let name = if c.is_ascii_lowercase() {
            format!("Key{}", (c as char).to_ascii_uppercase())
        } else if c.is_ascii_digit() {
            format!("Digit{}", c as char)
        } else {
            return None;
        };
        return Code::from_str(&name).ok();
    }
    // F1..F24
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        return (1..=24).contains(&n).then(|| Code::from_str(&format!("F{n}")).ok()).flatten();
    }
    // Numpad0..Numpad9 (also "Num0")
    let digits = lower.strip_prefix("numpad").or_else(|| lower.strip_prefix("num"));
    if let Some(d) = digits.filter(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit()) {
        return Code::from_str(&format!("Numpad{d}")).ok();
    }
    None
}

/// Parses a human-readable combination such as `"Ctrl+Alt+Up"` or `"Shift+Win+F13"`.
pub fn parse_hotkey(text: &str) -> Result<HotKey, String> {
    let mut mods = Modifiers::empty();
    let mut key: Option<Code> = None;

    // Allow "Num+" style keys: a trailing empty token after '+' means the key was '+'.
    let tokens: Vec<&str> = text.split('+').map(str::trim).collect();
    if tokens.iter().all(|t| t.is_empty()) {
        return Err("empty hotkey".into());
    }
    for token in tokens {
        if token.is_empty() {
            return Err(format!("invalid hotkey '{text}': empty key segment"));
        }
        if let Some(m) = parse_modifier(&token.to_ascii_lowercase()) {
            mods |= m;
            continue;
        }
        let code = parse_key(token).ok_or_else(|| format!("invalid hotkey '{text}': unknown key '{token}'"))?;
        if key.replace(code).is_some() {
            return Err(format!("invalid hotkey '{text}': more than one non-modifier key"));
        }
    }
    let key = key.ok_or_else(|| format!("invalid hotkey '{text}': missing key"))?;
    Ok(HotKey::new((!mods.is_empty()).then_some(mods), key))
}

/// Owns the registered hotkeys and maps hotkey ids back to actions.
pub struct HotkeyRegistry {
    manager: GlobalHotKeyManager,
    active: HashMap<u32, (HotKey, Action)>,
}

impl HotkeyRegistry {
    pub fn new() -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new().map_err(|e| format!("hotkey manager: {e}"))?;
        Ok(Self { manager, active: HashMap::new() })
    }

    /// Registers every configured hotkey. Failures (parse errors, collisions with
    /// other programs, duplicates) are logged and skipped; the rest still register.
    /// Returns a short, user-facing reason for each action that failed.
    pub fn register_all(&mut self, cfg: &HotkeysConfig) -> HashMap<Action, String> {
        self.unregister_all();
        let mut failures = HashMap::new();
        for (action, text) in bindings(cfg) {
            if is_unbound(text) {
                continue;
            }
            let hotkey = match parse_hotkey(text) {
                Ok(h) => h,
                Err(e) => {
                    log::error!("{}: {e}", action.name());
                    failures.insert(action, "Invalid combination".to_string());
                    continue;
                }
            };
            if let Some((_, other)) = self.active.get(&hotkey.id()) {
                log::error!("{}: '{text}' is already used by {}", action.name(), other.name());
                failures.insert(action, format!("Already used by {}", other.label()));
                continue;
            }
            match self.manager.register(hotkey) {
                Ok(()) => {
                    log::info!("registered {} = {text}", action.name());
                    self.active.insert(hotkey.id(), (hotkey, action));
                }
                Err(e) => {
                    log::error!("{}: could not register '{text}' (taken by another program?): {e}", action.name());
                    failures.insert(action, "Taken by another program".to_string());
                }
            }
        }
        failures
    }

    pub fn unregister_all(&mut self) {
        for (_, (hotkey, action)) in self.active.drain() {
            if let Err(e) = self.manager.unregister(hotkey) {
                log::warn!("{}: unregister failed: {e}", action.name());
            }
        }
    }

    pub fn action_for(&self, id: u32) -> Option<Action> {
        self.active.get(&id).map(|(_, a)| *a)
    }
}

impl Drop for HotkeyRegistry {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hk(mods: Modifiers, code: Code) -> HotKey {
        HotKey::new((!mods.is_empty()).then_some(mods), code)
    }

    #[test]
    fn parses_default_bindings() {
        for (action, text) in bindings(&HotkeysConfig::default()) {
            if action == Action::Mute {
                assert!(is_unbound(text), "mute has no default hotkey");
            } else {
                parse_hotkey(text).unwrap();
            }
        }
        let ca = Modifiers::CONTROL | Modifiers::ALT;
        assert_eq!(parse_hotkey("Ctrl+Alt+Up").unwrap(), hk(ca, Code::ArrowUp));
        assert_eq!(parse_hotkey("Ctrl+Alt+Space").unwrap(), hk(ca, Code::Space));
        assert_eq!(parse_hotkey("Ctrl+Alt+M").unwrap(), hk(ca, Code::KeyM));
    }

    #[test]
    fn is_case_and_whitespace_insensitive() {
        assert_eq!(
            parse_hotkey(" ctrl + ALT + left ").unwrap(),
            hk(Modifiers::CONTROL | Modifiers::ALT, Code::ArrowLeft)
        );
        assert_eq!(parse_hotkey("control+m").unwrap(), hk(Modifiers::CONTROL, Code::KeyM));
    }

    #[test]
    fn supports_win_and_shift() {
        assert_eq!(
            parse_hotkey("Win+Shift+P").unwrap(),
            hk(Modifiers::META | Modifiers::SHIFT, Code::KeyP)
        );
    }

    #[test]
    fn supports_function_keys() {
        assert_eq!(parse_hotkey("F1").unwrap(), hk(Modifiers::empty(), Code::F1));
        assert_eq!(parse_hotkey("Ctrl+F24").unwrap(), hk(Modifiers::CONTROL, Code::F24));
        assert!(parse_hotkey("F25").is_err());
        assert!(parse_hotkey("F0").is_err());
    }

    #[test]
    fn supports_numpad_and_digits() {
        assert_eq!(parse_hotkey("Alt+Numpad5").unwrap(), hk(Modifiers::ALT, Code::Numpad5));
        assert_eq!(parse_hotkey("Alt+Num0").unwrap(), hk(Modifiers::ALT, Code::Numpad0));
        assert_eq!(parse_hotkey("Ctrl+NumpadAdd").unwrap(), hk(Modifiers::CONTROL, Code::NumpadAdd));
        assert_eq!(parse_hotkey("Ctrl+7").unwrap(), hk(Modifiers::CONTROL, Code::Digit7));
    }

    #[test]
    fn rejects_invalid_input() {
        assert!(parse_hotkey("").is_err());
        assert!(parse_hotkey("Ctrl+Alt").is_err(), "modifiers only");
        assert!(parse_hotkey("Ctrl+A+B").is_err(), "two keys");
        assert!(parse_hotkey("Ctrl++A").is_err(), "empty segment");
        assert!(parse_hotkey("Ctrl+Banana").is_err(), "unknown key");
    }

    #[test]
    fn same_combo_has_same_id() {
        let a = parse_hotkey("Ctrl+Alt+M").unwrap();
        let b = parse_hotkey("alt+ctrl+m").unwrap();
        assert_eq!(a.id(), b.id());
    }

    #[test]
    fn format_round_trips_through_parser() {
        for text in ["Ctrl+Alt+Up", "Ctrl+Alt+N", "Shift+Win+F13", "Alt+Numpad5", "Ctrl+7", "Ctrl+Shift+Space", "F9", "Ctrl+Alt+Esc"] {
            let hk = parse_hotkey(text).unwrap();
            let formatted = format_hotkey(hk.mods, hk.key).unwrap();
            assert_eq!(formatted, text, "canonical form");
            assert_eq!(parse_hotkey(&formatted).unwrap(), hk);
        }
        // Non-canonical input is normalized.
        let hk = parse_hotkey(" alt + control + m ").unwrap();
        assert_eq!(format_hotkey(hk.mods, hk.key).unwrap(), "Ctrl+Alt+M");
    }

    #[test]
    fn display_parts_use_symbols_and_keep_invalid_text() {
        assert_eq!(display_parts("Ctrl+Alt+Up"), ["Ctrl", "Alt", "\u{2191}"]);
        assert_eq!(display_parts("ctrl+alt+right"), ["Ctrl", "Alt", "\u{2192}"]);
        assert_eq!(display_parts("Alt+Numpad5"), ["Alt", "Num 5"]);
        assert_eq!(display_parts("Ctrl+Banana"), ["Ctrl+Banana"]);
        assert!(display_parts("").is_empty());
        assert!(display_parts("   ").is_empty());
    }

    #[test]
    fn capture_builds_layout_independent_combos() {
        assert_eq!(combo_from_capture("KeyQ", true, true, false, false), Capture::Combo("Ctrl+Alt+Q".into()));
        assert_eq!(combo_from_capture("ArrowUp", true, false, true, false), Capture::Combo("Ctrl+Shift+Up".into()));
        assert_eq!(combo_from_capture("Numpad7", false, true, false, false), Capture::Combo("Alt+Numpad7".into()));
        assert_eq!(combo_from_capture("KeyP", false, false, true, true), Capture::Combo("Shift+Win+P".into()));
        assert_eq!(combo_from_capture("F10", false, false, false, false), Capture::Combo("F10".into()));
    }

    #[test]
    fn capture_waits_for_a_key_and_handles_escape() {
        assert_eq!(combo_from_capture("ControlLeft", true, false, false, false), Capture::Incomplete);
        assert_eq!(combo_from_capture("AltRight", false, true, false, false), Capture::Incomplete);
        assert_eq!(combo_from_capture("SuperLeft", false, false, false, true), Capture::Incomplete);
        assert_eq!(combo_from_capture("Escape", false, false, false, false), Capture::Cancel);
        assert_eq!(combo_from_capture("Escape", true, false, false, false), Capture::Combo("Ctrl+Esc".into()));
        assert_eq!(combo_from_capture("Backspace", false, false, false, false), Capture::Clear);
        assert_eq!(combo_from_capture("Delete", false, false, false, false), Capture::Clear);
        assert_eq!(combo_from_capture("Delete", true, true, false, false), Capture::Combo("Ctrl+Alt+Delete".into()));
    }

    #[test]
    fn capture_rejects_plain_keys_and_unsupported_keys() {
        assert!(matches!(combo_from_capture("KeyM", false, false, false, false), Capture::Invalid(_)));
        assert!(matches!(combo_from_capture("Minus", true, false, false, false), Capture::Invalid(_)));
        assert!(matches!(combo_from_capture("NotAKey", true, false, false, false), Capture::Invalid(_)));
    }

    #[test]
    fn bindings_can_be_read_and_written() {
        let mut cfg = HotkeysConfig::default();
        set_binding(&mut cfg, Action::Mute, "Ctrl+Alt+F8");
        assert_eq!(get_binding(&cfg, Action::Mute), "Ctrl+Alt+F8");
        assert_eq!(cfg.mute, "Ctrl+Alt+F8");
        assert_eq!(get_binding(&cfg, Action::PlayPause), "Ctrl+Alt+P");
        assert_eq!(ACTIONS.len(), bindings(&cfg).len());
    }
}
