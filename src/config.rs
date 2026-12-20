//! Configuration loading and persistence (`%APPDATA%\NoTab\config.toml`).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const MIN_VOLUME_STEP: u8 = 1;
pub const MAX_VOLUME_STEP: u8 = 50;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeysConfig {
    pub volume_up: String,
    pub volume_down: String,
    /// Empty means "not bound".
    pub mute: String,
    /// Toggles "repeat this track" through Pear Desktop's API Server.
    pub repeat_one: String,
    pub play_pause: String,
    pub next_track: String,
    pub prev_track: String,
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            volume_up: "Ctrl+Alt+Up".into(),
            volume_down: "Ctrl+Alt+Down".into(),
            mute: String::new(),
            repeat_one: "Ctrl+Alt+N".into(),
            play_pause: "Ctrl+Alt+P".into(),
            next_track: "Ctrl+Alt+Right".into(),
            prev_track: "Ctrl+Alt+Left".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Executable names whose WASAPI sessions are controlled (case-insensitive).
    pub target_processes: Vec<String>,
    /// Substrings that identify the SMTC session of the music app (case-insensitive).
    pub smtc_app_ids: Vec<String>,
    /// Substrings that exclude an SMTC session even if it matches `smtc_app_ids`.
    pub smtc_exclude_ids: Vec<String>,
    /// Volume change per key press, in percent (clamped to 1..=50).
    pub volume_step: u8,
    pub hotkeys: HotkeysConfig,
    pub start_with_windows: bool,
    /// Port of Pear Desktop's "API Server" plugin (used for repeat).
    pub pear_api_port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            target_processes: vec![
                "YouTube Music.exe".into(),
                "Pear Desktop.exe".into(),
                "ytm-desktop.exe".into(),
            ],
            smtc_app_ids: vec!["youtube".into(), "pear".into(), "ytm".into()],
            smtc_exclude_ids: vec![
                "msedge".into(),
                "chrome".into(),
                "firefox".into(),
                "brave".into(),
                "opera".into(),
            ],
            volume_step: 5,
            hotkeys: HotkeysConfig::default(),
            start_with_windows: false,
            pear_api_port: crate::pear::DEFAULT_PORT,
        }
    }
}

impl Config {
    /// Parses a TOML document. Missing fields fall back to defaults.
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let mut cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        cfg.normalize();
        Ok(cfg)
    }

    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }

    /// Clamps out-of-range values instead of rejecting the whole file.
    pub fn normalize(&mut self) {
        self.volume_step = self.volume_step.clamp(MIN_VOLUME_STEP, MAX_VOLUME_STEP);
        // Configs written before `repeat_one` existed bind mute to the combination
        // that is now repeat's default. Repeat takes it; mute becomes unbound.
        let same = |a: &str, b: &str| {
            matches!((crate::hotkeys::parse_hotkey(a), crate::hotkeys::parse_hotkey(b)), (Ok(x), Ok(y)) if x.id() == y.id())
        };
        if same(&self.hotkeys.mute, &self.hotkeys.repeat_one) {
            self.hotkeys.mute.clear();
        }
    }

    /// Volume step as a scalar in `0.0..=1.0`.
    pub fn step_scalar(&self) -> f32 {
        f32::from(self.volume_step) / 100.0
    }

    /// Loads the config from `path`, creating it with defaults when missing.
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            let cfg = Config::default();
            cfg.save(path)?;
            return Ok(cfg);
        }
        let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Config::from_toml(&text)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        }
        let text = self.to_toml()?;
        fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
    }
}

/// `%APPDATA%\NoTab`, falling back to the current directory if APPDATA is unset.
pub fn app_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("NoTab")
}

pub fn config_path() -> PathBuf {
    app_dir().join("config.toml")
}

pub fn log_path() -> PathBuf {
    app_dir().join("notab.log")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_roundtrips_through_toml() {
        let cfg = Config::default();
        let text = cfg.to_toml().unwrap();
        assert_eq!(Config::from_toml(&text).unwrap(), cfg);
    }

    #[test]
    fn default_values_match_spec() {
        let cfg = Config::default();
        assert_eq!(cfg.volume_step, 5);
        assert!(!cfg.start_with_windows);
        assert_eq!(cfg.hotkeys.play_pause, "Ctrl+Alt+P");
        assert_eq!(cfg.hotkeys.mute, "");
        assert_eq!(cfg.hotkeys.repeat_one, "Ctrl+Alt+N");
        assert_eq!(cfg.pear_api_port, 26538);
        assert!(cfg.smtc_exclude_ids.iter().any(|s| s == "chrome"));
        assert!(cfg.target_processes.iter().any(|s| s == "Pear Desktop.exe"));
    }

    #[test]
    fn missing_fields_use_defaults() {
        let cfg = Config::from_toml("volume_step = 10\n[hotkeys]\nmute = \"Ctrl+Shift+F9\"\n").unwrap();
        assert_eq!(cfg.volume_step, 10);
        assert_eq!(cfg.hotkeys.mute, "Ctrl+Shift+F9");
        assert_eq!(cfg.hotkeys.volume_up, "Ctrl+Alt+Up");
        assert_eq!(cfg.target_processes, Config::default().target_processes);
    }

    #[test]
    fn old_mute_binding_gives_way_to_repeat() {
        // A config from before repeat existed: mute on the new repeat default.
        let cfg = Config::from_toml("[hotkeys]\nmute = \"ctrl+alt+n\"\n").unwrap();
        assert_eq!(cfg.hotkeys.repeat_one, "Ctrl+Alt+N");
        assert_eq!(cfg.hotkeys.mute, "");
        // A mute binding on another combination is kept.
        let cfg = Config::from_toml("[hotkeys]\nmute = \"Ctrl+Alt+M\"\n").unwrap();
        assert_eq!(cfg.hotkeys.mute, "Ctrl+Alt+M");
        assert_eq!(cfg.hotkeys.repeat_one, "Ctrl+Alt+N");
    }

    #[test]
    fn volume_step_is_clamped() {
        assert_eq!(Config::from_toml("volume_step = 0").unwrap().volume_step, 1);
        assert_eq!(Config::from_toml("volume_step = 200").unwrap().volume_step, 50);
    }

    #[test]
    fn invalid_toml_is_an_error() {
        assert!(Config::from_toml("volume_step = \"loud\"").is_err());
        assert!(Config::from_toml("this is not toml").is_err());
    }

    #[test]
    fn load_or_create_writes_defaults() {
        let dir = std::env::temp_dir().join(format!("notab-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = fs::remove_dir_all(&dir);
        let cfg = Config::load_or_create(&path).unwrap();
        assert_eq!(cfg, Config::default());
        assert!(path.exists());
        assert_eq!(Config::load_or_create(&path).unwrap(), cfg);
        let _ = fs::remove_dir_all(&dir);
    }
}
