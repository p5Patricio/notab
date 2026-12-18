//! Playback control through the WinRT System Media Transport Controls (SMTC).
//!
//! `GetCurrentSession()` is deliberately not used: Windows hands the "current"
//! session to whatever played last (e.g. a browser tab with Reels). Instead every
//! session is inspected and only the configured music app is targeted.

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as SessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};

/// True when `app_id` contains one of `include` and none of `exclude` (case-insensitive).
pub fn smtc_id_matches(app_id: &str, include: &[String], exclude: &[String]) -> bool {
    let id = app_id.to_lowercase();
    let contains = |list: &[String]| {
        list.iter().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).any(|s| id.contains(&s))
    };
    contains(include) && !contains(exclude)
}

#[derive(Debug, Clone, Copy)]
pub enum MediaCommand {
    PlayPause,
    Next,
    Previous,
}

fn all_sessions() -> windows::core::Result<Vec<Session>> {
    let manager = SessionManager::RequestAsync()?.join()?;
    let list = manager.GetSessions()?;
    let mut out = Vec::new();
    for i in 0..list.Size()? {
        if let Ok(s) = list.GetAt(i) {
            out.push(s);
        }
    }
    Ok(out)
}

fn find_session(include: &[String], exclude: &[String]) -> windows::core::Result<Option<(String, Session)>> {
    for s in all_sessions()? {
        let id = s.SourceAppUserModelId().map(|h| h.to_string_lossy()).unwrap_or_default();
        if smtc_id_matches(&id, include, exclude) {
            return Ok(Some((id, s)));
        }
    }
    Ok(None)
}

/// Sends `cmd` to the matching session. Returns the app id that handled it, or
/// `None` when no session matched (music app closed).
pub fn send(cmd: MediaCommand, include: &[String], exclude: &[String]) -> windows::core::Result<Option<String>> {
    let Some((id, session)) = find_session(include, exclude)? else {
        return Ok(None);
    };
    let op = match cmd {
        MediaCommand::PlayPause => session.TryTogglePlayPauseAsync()?,
        MediaCommand::Next => session.TrySkipNextAsync()?,
        MediaCommand::Previous => session.TrySkipPreviousAsync()?,
    };
    if !op.join()? {
        log::warn!("{id} rejected {cmd:?}");
    }
    Ok(Some(id))
}

/// Side length in pixels of the decoded album art.
pub const ARTWORK_SIZE: u32 = 128;

/// What the target app is playing right now.
#[derive(Debug, Clone)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// Square RGBA8 image of `ARTWORK_SIZE` x `ARTWORK_SIZE`, if the app exposes one.
    pub artwork: Option<Vec<u8>>,
}

impl NowPlaying {
    /// Identifies the track, used to avoid decoding the same artwork twice.
    pub fn key(&self) -> String {
        format!("{}\u{1f}{}", self.title, self.artist)
    }
}

/// Decodes the session thumbnail with WinRT's `BitmapDecoder`, center-cropped to a square.
fn decode_artwork(
    thumb: &windows::Storage::Streams::IRandomAccessStreamReference,
) -> windows::core::Result<Vec<u8>> {
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapBounds, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat, BitmapTransform,
        ColorManagementMode, ExifOrientationMode,
    };
    let stream = thumb.OpenReadAsync()?.join()?;
    let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
    let (w, h) = (decoder.PixelWidth()?.max(1), decoder.PixelHeight()?.max(1));
    let short = w.min(h);
    let (sw, sh) = (w * ARTWORK_SIZE / short, h * ARTWORK_SIZE / short);
    let transform = BitmapTransform::new()?;
    transform.SetScaledWidth(sw.max(ARTWORK_SIZE))?;
    transform.SetScaledHeight(sh.max(ARTWORK_SIZE))?;
    transform.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
    transform.SetBounds(BitmapBounds {
        X: (sw.max(ARTWORK_SIZE) - ARTWORK_SIZE) / 2,
        Y: (sh.max(ARTWORK_SIZE) - ARTWORK_SIZE) / 2,
        Width: ARTWORK_SIZE,
        Height: ARTWORK_SIZE,
    })?;
    let pixels = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Rgba8,
            BitmapAlphaMode::Straight,
            &transform,
            ExifOrientationMode::RespectExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )?
        .join()?
        .DetachPixelData()?;
    Ok(pixels.to_vec())
}

/// Reads title, artist, playback state and (unless `known_key` matches) artwork.
/// Returns `None` when the target app has no SMTC session.
pub fn now_playing(
    include: &[String],
    exclude: &[String],
    known_key: Option<&str>,
) -> windows::core::Result<Option<NowPlaying>> {
    let Some((_, session)) = find_session(include, exclude)? else {
        return Ok(None);
    };
    let playing = session
        .GetPlaybackInfo()
        .and_then(|i| i.PlaybackStatus())
        .map(|s| s == Status::Playing)
        .unwrap_or(false);
    let props = session.TryGetMediaPropertiesAsync()?.join()?;
    let title = props.Title().map(|h| h.to_string_lossy()).unwrap_or_default();
    let artist = props.Artist().map(|h| h.to_string_lossy()).unwrap_or_default();
    let mut np = NowPlaying { title, artist, playing, artwork: None };
    if known_key != Some(np.key().as_str()) {
        np.artwork = props.Thumbnail().and_then(|t| decode_artwork(&t)).ok();
    }
    Ok(Some(np))
}

fn status_name(s: Status) -> &'static str {
    match s {
        Status::Playing => "playing",
        Status::Paused => "paused",
        Status::Stopped => "stopped",
        Status::Changing => "changing",
        Status::Opened => "opened",
        Status::Closed => "closed",
        _ => "unknown",
    }
}

/// `(app_user_model_id, playback_status)` for every SMTC session.
pub fn list_sessions() -> windows::core::Result<Vec<(String, &'static str)>> {
    let mut out = Vec::new();
    for s in all_sessions()? {
        let id = s.SourceAppUserModelId().map(|h| h.to_string_lossy()).unwrap_or_default();
        let status = s
            .GetPlaybackInfo()
            .and_then(|i| i.PlaybackStatus())
            .map(status_name)
            .unwrap_or("unknown");
        out.push((id, status));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn check(id: &str) -> bool {
        let c = Config::default();
        smtc_id_matches(id, &c.smtc_app_ids, &c.smtc_exclude_ids)
    }

    #[test]
    fn matches_desktop_music_apps() {
        assert!(check("com.github.th-ch.youtube-music"));
        assert!(check("Pear Desktop"));
        assert!(check("YTM-Desktop"));
        assert!(check("YOUTUBE MUSIC"));
    }

    #[test]
    fn excludes_browsers_even_when_title_matches() {
        assert!(!check("Chrome"));
        assert!(!check("MSEdge"));
        assert!(!check("308046B0AF4A39CB")); // Firefox AUMID hash: no include match
        assert!(!check("Chrome._crx_youtubemusicpwa"));
        assert!(!check("Brave.youtube"));
        assert!(!check("firefox.exe youtube"));
        assert!(!check("Opera youtube"));
    }

    #[test]
    fn unrelated_apps_do_not_match() {
        assert!(!check("Spotify.exe"));
        assert!(!check(""));
    }

    #[test]
    fn empty_entries_are_ignored() {
        let inc = vec![String::new(), "music".to_string()];
        let exc = vec![" ".to_string()];
        assert!(smtc_id_matches("MyMusic", &inc, &exc));
        assert!(!smtc_id_matches("Other", &inc, &exc));
    }
}
