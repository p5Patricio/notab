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
            Action::PlayPause => "play_pause",
            Action::NextTrack => "next_track",
            Action::PrevTrack => "prev_track",
        }
    }
}

/// Pairs each action with its configured key combination, in a stable order.
pub fn bindings(cfg: &HotkeysConfig) -> [(Action, &str); 6] {
    [
        (Action::VolumeUp, cfg.volume_up.as_str()),
        (Action::VolumeDown, cfg.volume_down.as_str()),
        (Action::Mute, cfg.mute.as_str()),
        (Action::PlayPause, cfg.play_pause.as_str()),
        (Action::NextTrack, cfg.next_track.as_str()),
        (Action::PrevTrack, cfg.prev_track.as_str()),
    ]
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

/// Parses a human-readable combination such as `"Ctrl+Alt+Up"` or `"Win+Shift+F13"`.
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
    /// Returns the number of hotkeys registered.
    pub fn register_all(&mut self, cfg: &HotkeysConfig) -> usize {
        self.unregister_all();
        for (action, text) in bindings(cfg) {
            let hotkey = match parse_hotkey(text) {
                Ok(h) => h,
                Err(e) => {
                    log::error!("{}: {e}", action.name());
                    continue;
                }
            };
            if let Some((_, other)) = self.active.get(&hotkey.id()) {
                log::error!("{}: '{text}' is already used by {}", action.name(), other.name());
                continue;
            }
            match self.manager.register(hotkey) {
                Ok(()) => {
                    log::info!("registered {} = {text}", action.name());
                    self.active.insert(hotkey.id(), (hotkey, action));
                }
                Err(e) => log::error!("{}: could not register '{text}' (taken by another program?): {e}", action.name()),
            }
        }
        self.active.len()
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
        for (_, text) in bindings(&HotkeysConfig::default()) {
            parse_hotkey(text).unwrap();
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
}
