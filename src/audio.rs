//! Per-application volume control through WASAPI session APIs.
//!
//! The default render device is resolved on every call so that switching from
//! speakers to headphones mid-game is picked up without restarting NoTab.

use std::path::Path;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, AudioSessionStateInactive, IAudioSessionControl2,
    IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::core::{Interface, PWSTR};

/// Returns true when `exe_name` equals one of `targets`, ignoring ASCII case.
/// Targets may omit the `.exe` suffix.
pub fn process_matches(exe_name: &str, targets: &[String]) -> bool {
    let exe = exe_name.to_lowercase();
    let stem = exe.strip_suffix(".exe").unwrap_or(&exe);
    targets.iter().map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty()).any(|t| t == exe || t == stem)
}

/// Snapshot of one WASAPI session, used by `--list-sessions`.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub pid: u32,
    pub exe: String,
    pub volume: f32,
    pub muted: bool,
    pub state: &'static str,
}

struct Session {
    pid: u32,
    exe: String,
    state: &'static str,
    volume: ISimpleAudioVolume,
}

fn exe_name_for_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return Some("[System Sounds]".into());
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let res = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        res.ok()?;
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full).file_name().map(|n| n.to_string_lossy().into_owned())
    }
}

/// Enumerates the non-expired sessions on the current default output device.
fn sessions() -> windows::core::Result<Vec<Session>> {
    let mut out = Vec::new();
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
        let list = manager.GetSessionEnumerator()?;
        for i in 0..list.GetCount()? {
            let Ok(control) = list.GetSession(i) else { continue };
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else { continue };
            let state = match control.GetState() {
                Ok(s) if s == AudioSessionStateExpired => continue,
                Ok(s) if s == AudioSessionStateActive => "active",
                Ok(s) if s == AudioSessionStateInactive => "inactive",
                _ => "unknown",
            };
            let Ok(pid) = control2.GetProcessId() else { continue };
            let Ok(volume) = control.cast::<ISimpleAudioVolume>() else { continue };
            let exe = exe_name_for_pid(pid).unwrap_or_else(|| "<access denied>".into());
            out.push(Session { pid, exe, state, volume });
        }
    }
    Ok(out)
}

fn matching(targets: &[String]) -> windows::core::Result<Vec<Session>> {
    Ok(sessions()?.into_iter().filter(|s| process_matches(&s.exe, targets)).collect())
}

/// Adds `delta` (may be negative) to the volume of every matching session.
/// Returns the new volume of the last session touched, or `None` if no session matched.
pub fn change_volume(targets: &[String], delta: f32) -> windows::core::Result<Option<f32>> {
    let mut last = None;
    for s in matching(targets)? {
        unsafe {
            let current = s.volume.GetMasterVolume()?;
            let next = (current + delta).clamp(0.0, 1.0);
            s.volume.SetMasterVolume(next, std::ptr::null())?;
            log::debug!("{} (pid {}): volume {current:.2} -> {next:.2}", s.exe, s.pid);
            last = Some(next);
        }
    }
    Ok(last)
}

/// Toggles mute on all matching sessions. If any session is unmuted, all are
/// muted; otherwise all are unmuted. Returns the new mute state.
pub fn toggle_mute(targets: &[String]) -> windows::core::Result<Option<bool>> {
    let list = matching(targets)?;
    if list.is_empty() {
        return Ok(None);
    }
    let mut all_muted = true;
    for s in &list {
        all_muted &= unsafe { s.volume.GetMute()? }.as_bool();
    }
    let target = !all_muted;
    for s in &list {
        unsafe { s.volume.SetMute(target, std::ptr::null())? };
    }
    Ok(Some(target))
}

/// Volume and mute state of the first matching session, or `None` when the app has no session.
pub fn target_state(targets: &[String]) -> windows::core::Result<Option<(f32, bool)>> {
    let Some(s) = matching(targets)?.into_iter().next() else {
        return Ok(None);
    };
    unsafe { Ok(Some((s.volume.GetMasterVolume()?, s.volume.GetMute()?.as_bool()))) }
}

/// Sets an absolute volume (`0.0..=1.0`) on every matching session.
pub fn set_volume(targets: &[String], level: f32) -> windows::core::Result<bool> {
    let list = matching(targets)?;
    for s in &list {
        unsafe { s.volume.SetMasterVolume(level.clamp(0.0, 1.0), std::ptr::null())? };
    }
    Ok(!list.is_empty())
}

pub fn set_mute(targets: &[String], muted: bool) -> windows::core::Result<bool> {
    let list = matching(targets)?;
    for s in &list {
        unsafe { s.volume.SetMute(muted, std::ptr::null())? };
    }
    Ok(!list.is_empty())
}

pub fn list_sessions() -> windows::core::Result<Vec<SessionInfo>> {
    let mut out = Vec::new();
    for s in sessions()? {
        let (volume, muted) = unsafe { (s.volume.GetMasterVolume()?, s.volume.GetMute()?.as_bool()) };
        out.push(SessionInfo { pid: s.pid, exe: s.exe, volume, muted, state: s.state });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets() -> Vec<String> {
        crate::config::Config::default().target_processes
    }

    #[test]
    fn matches_case_insensitively() {
        assert!(process_matches("YouTube Music.exe", &targets()));
        assert!(process_matches("youtube music.EXE", &targets()));
        assert!(process_matches("PEAR DESKTOP.EXE", &targets()));
        assert!(process_matches("ytm-desktop.exe", &targets()));
    }

    #[test]
    fn does_not_match_browsers_or_partial_names() {
        assert!(!process_matches("chrome.exe", &targets()));
        assert!(!process_matches("msedge.exe", &targets()));
        assert!(!process_matches("YouTube Music Helper.exe", &targets()));
        assert!(!process_matches("", &targets()));
    }

    #[test]
    fn target_without_exe_suffix_matches() {
        let t = vec!["Spotify".to_string()];
        assert!(process_matches("Spotify.exe", &t));
        assert!(process_matches("spotify.exe", &t));
    }

    #[test]
    fn empty_targets_never_match() {
        assert!(!process_matches("anything.exe", &[]));
        assert!(!process_matches("anything.exe", &["  ".to_string()]));
    }
}
