//! Client for Pear Desktop's "API Server" plugin (local HTTP, default port 26538).
//!
//! Used only for what Windows media controls (SMTC) cannot do: Pear does not
//! report or accept the repeat mode through SMTC. Talks plain HTTP/1.1 to
//! 127.0.0.1 over `std::net`, so no HTTP dependency is needed.
//!
//! Auth: `POST /auth/{id}` returns a JWT. The first time, Pear shows an
//! Allow/Deny dialog and then remembers the client id, so later calls get a
//! token without asking. The token is kept in memory only. Polling for the
//! flyout (`repeat_state`) never authenticates: without a token it only checks
//! that the port is reachable, so it cannot pop Pear's dialog.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

/// Client id shown in Pear's authorization dialog.
pub const CLIENT_ID: &str = "NoTab";
pub const DEFAULT_PORT: u16 = 26538;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const IO_TIMEOUT: Duration = Duration::from_secs(3);
/// Long enough for the user to answer Pear's authorization dialog.
const AUTH_TIMEOUT: Duration = Duration::from_secs(120);
/// Pear updates the mode from player events, so it lags a click a little.
const CONFIRM_READS: usize = 5;
const CONFIRM_INTERVAL: Duration = Duration::from_millis(100);
const REPEAT_MODE_PATH: &str = "/api/v1/repeat-mode";

/// How often a repeated track is checked, and how often near its end.
const CHECK_INTERVAL: Duration = Duration::from_secs(1);
const END_CHECK_INTERVAL: Duration = Duration::from_millis(100);
/// Shorter tracks are left to YouTube Music's own repeat.
const MIN_LOOP_SECS: u64 = 10;

/// YouTube Music's repeat button cycles NONE -> ALL -> ONE -> NONE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatMode {
    None,
    All,
    One,
}

impl RepeatMode {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "NONE" => Some(Self::None),
            "ALL" => Some(Self::All),
            "ONE" => Some(Self::One),
            _ => None,
        }
    }

    fn cycle_index(self) -> u8 {
        match self {
            Self::None => 0,
            Self::All => 1,
            Self::One => 2,
        }
    }
}

/// Button clicks needed to go from `from` to `to`.
pub fn clicks_between(from: RepeatMode, to: RepeatMode) -> u8 {
    (to.cycle_index() + 3 - from.cycle_index()) % 3
}

/// "Repeat this track" toggles between ONE and NONE.
pub fn toggle_target(current: RepeatMode) -> RepeatMode {
    if current == RepeatMode::One { RepeatMode::None } else { RepeatMode::One }
}

/// Clicks still needed after a toggle. None when the mode is unknown: never click blindly.
pub fn correction_clicks(confirmed: Option<RepeatMode>, target: RepeatMode) -> u8 {
    confirmed.map_or(0, |mode| clicks_between(mode, target))
}

/// Playback position of the current track, in whole seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub elapsed: u64,
    pub duration: u64,
    pub paused: bool,
}

/// What repeating the current track needs right now.
#[derive(Debug, PartialEq, Eq)]
pub enum LoopStep {
    /// Far from the end.
    Wait,
    /// About to reach the last second: check again soon.
    Watch,
    /// In the last second: go back to the start.
    Restart,
}

impl Position {
    /// A repeated track must not reach its end: YouTube Music then reloads it,
    /// and the next track, queued ~10 s earlier for gapless playback without
    /// looking at the repeat mode, can be heard for a moment.
    pub fn loop_step(self) -> LoopStep {
        if self.paused || self.duration < MIN_LOOP_SECS {
            return LoopStep::Wait;
        }
        match self.duration.saturating_sub(self.elapsed) {
            0 | 1 => LoopStep::Restart,
            2 => LoopStep::Watch,
            _ => LoopStep::Wait,
        }
    }
}

/// What NoTab knows about Pear's repeat mode, for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatState {
    /// Nothing listens on the API Server port: Pear is closed or the plugin is off.
    Unavailable,
    /// The API Server answers, but NoTab has no valid token yet.
    NotAuthorized,
    /// Authorized. `None` when Pear does not know the mode yet.
    Mode(Option<RepeatMode>),
}

impl RepeatState {
    /// Maps the result of an authorized repeat-mode read.
    pub fn from_read(read: Result<Option<RepeatMode>, PearError>) -> Self {
        match read {
            Ok(mode) => Self::Mode(mode),
            Err(PearError::Unavailable) => Self::Unavailable,
            Err(PearError::Unauthorized) => Self::NotAuthorized,
            // Pear answered, just not as expected: reachable, mode unknown.
            Err(PearError::Other(_)) => Self::Mode(None),
        }
    }

    pub fn is_reachable(self) -> bool {
        self != Self::Unavailable
    }

    pub fn is_repeat_one(self) -> bool {
        self == Self::Mode(Some(RepeatMode::One))
    }

    /// Short explanation shown in the flyout; empty when repeat works.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Unavailable => "Enable Pear's API Server plugin",
            Self::NotAuthorized => "Click to allow NoTab in Pear",
            Self::Mode(_) => "",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PearError {
    /// Nothing listens on the port: Pear is closed or the plugin is off.
    Unavailable,
    /// The user denied access in Pear, or the token was rejected.
    Unauthorized,
    Other(String),
}

impl std::fmt::Display for PearError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => write!(f, "Pear Desktop API Server not reachable (is the plugin enabled?)"),
            Self::Unauthorized => write!(f, "Pear Desktop denied access (allow \"{CLIENT_ID}\" in Pear)"),
            Self::Other(e) => write!(f, "{e}"),
        }
    }
}

pub struct PearClient {
    port: u16,
    token: Option<String>,
}

impl PearClient {
    pub fn new(port: u16) -> Self {
        Self { port, token: None }
    }

    pub fn set_port(&mut self, port: u16) {
        if port != self.port {
            self.port = port;
            self.token = None;
        }
    }

    /// True once NoTab holds a token, so polling never triggers Pear's dialog.
    pub fn is_authorized(&self) -> bool {
        self.token.is_some()
    }

    /// Cheap check that something listens on the API Server port. Sends no
    /// request, so it never triggers Pear's authorization dialog.
    pub fn is_reachable(&self) -> bool {
        TcpStream::connect_timeout(&local_addr(self.port), CONNECT_TIMEOUT).is_ok()
    }

    /// Repeat state for display. Never authenticates: without a token it only
    /// checks reachability, and a rejected token just reports `NotAuthorized`.
    pub fn repeat_state(&mut self) -> RepeatState {
        if !self.is_authorized() {
            return if self.is_reachable() { RepeatState::NotAuthorized } else { RepeatState::Unavailable };
        }
        let read = self.authed("GET", REPEAT_MODE_PATH, None, false).map(|body| parse_mode(&body));
        if let Err(PearError::Other(e)) = &read {
            log::debug!("repeat mode: {e}");
        }
        RepeatState::from_read(read)
    }

    /// Current repeat mode, authenticating if needed. `Ok(None)` when Pear does not know it yet.
    pub fn repeat_mode(&mut self) -> Result<Option<RepeatMode>, PearError> {
        let body = self.authed("GET", REPEAT_MODE_PATH, None, true)?;
        Ok(parse_mode(&body))
    }

    /// Toggles "repeat this track", confirms the result with Pear and corrects
    /// it once if needed. Returns the mode Pear reports afterwards (`None` if
    /// it never reported one).
    pub fn toggle_repeat_one(&mut self) -> Result<Option<RepeatMode>, PearError> {
        toggle_and_confirm(self)
    }

    /// Sets the repeat mode to `target`, confirms, and corrects at most once.
    pub fn set_repeat(&mut self, target: RepeatMode) -> Result<Option<RepeatMode>, PearError> {
        set_and_confirm(self, target)
    }

    /// Keeps the current track repeating: restarts it just before it ends, and
    /// sets "repeat one" again if YouTube Music reset it because another track
    /// was picked. Returns how long to wait before the next call.
    pub fn keep_repeating(&mut self) -> Result<Duration, PearError> {
        let song = self.authed("GET", "/api/v1/song", None, true)?;
        match parse_position(&song).map_or(LoopStep::Wait, Position::loop_step) {
            LoopStep::Restart => {
                self.authed("POST", "/api/v1/seek-to", Some("{\"seconds\":0}"), true)?;
                return Ok(CHECK_INTERVAL);
            }
            LoopStep::Watch => return Ok(END_CHECK_INTERVAL),
            LoopStep::Wait => {}
        }
        // An unknown mode is left alone: never click blindly.
        if self.repeat_mode()?.is_some_and(|mode| mode != RepeatMode::One) {
            match self.set_repeat(RepeatMode::One)? {
                Some(RepeatMode::One) => log::info!("repeat_one: track changed, repeat restored"),
                other => log::warn!("repeat_one: could not restore repeat (Pear reports {other:?})"),
            }
        }
        Ok(CHECK_INTERVAL)
    }

    /// Sends a request with the token. When `may_authenticate`, gets a token
    /// first (and once more on 401); otherwise a missing or rejected token
    /// gives `Unauthorized` without contacting `/auth`.
    fn authed(&mut self, method: &str, path: &str, body: Option<&str>, may_authenticate: bool) -> Result<String, PearError> {
        for attempt in 0..2 {
            if self.token.is_none() {
                if !may_authenticate {
                    return Err(PearError::Unauthorized);
                }
                self.token = Some(self.authenticate()?);
            }
            let token = self.token.as_deref().unwrap_or_default();
            let (status, text) = request(self.port, method, path, Some(token), body, IO_TIMEOUT)?;
            match status {
                200..=299 => return Ok(text),
                401 | 403 if attempt == 0 => self.token = None, // stale token: get a new one
                401 | 403 => return Err(PearError::Unauthorized),
                _ => return Err(PearError::Other(format!("{method} {path}: HTTP {status}"))),
            }
        }
        Err(PearError::Unauthorized)
    }

    fn authenticate(&self) -> Result<String, PearError> {
        let path = format!("/auth/{CLIENT_ID}");
        let (status, text) = request(self.port, "POST", &path, None, None, AUTH_TIMEOUT)?;
        match status {
            200 => json_string_field(&text, "accessToken")
                .ok_or_else(|| PearError::Other("auth: no accessToken in response".into())),
            401 | 403 => Err(PearError::Unauthorized),
            _ => Err(PearError::Other(format!("auth: HTTP {status}"))),
        }
    }
}

impl RepeatButton for PearClient {
    fn read_mode(&mut self) -> Result<Option<RepeatMode>, PearError> {
        self.repeat_mode()
    }

    fn click(&mut self, times: u8) -> Result<(), PearError> {
        let body = format!("{{\"iteration\":{times}}}");
        self.authed("POST", "/api/v1/switch-repeat", Some(&body), true).map(drop)
    }

    fn pause(&mut self) {
        std::thread::sleep(CONFIRM_INTERVAL);
    }
}

/// What the toggle needs from Pear, so its logic is testable without Pear.
trait RepeatButton {
    fn read_mode(&mut self) -> Result<Option<RepeatMode>, PearError>;
    /// Clicks the repeat button `times` times.
    fn click(&mut self, times: u8) -> Result<(), PearError>;
    /// Waits between confirmation reads.
    fn pause(&mut self);
}

/// Toggles between ONE and NONE, confirms, and corrects at most once.
fn toggle_and_confirm(button: &mut impl RepeatButton) -> Result<Option<RepeatMode>, PearError> {
    // Unknown mode (no player event seen yet): assume NONE; the confirmation
    // below reads the real mode once the click makes Pear report it.
    let assumed = button.read_mode()?.unwrap_or(RepeatMode::None);
    let target = toggle_target(assumed);
    click_and_confirm(button, assumed, target)
}

/// Moves to `target` from the mode Pear reports now, confirms, corrects once.
fn set_and_confirm(button: &mut impl RepeatButton, target: RepeatMode) -> Result<Option<RepeatMode>, PearError> {
    let assumed = button.read_mode()?.unwrap_or(RepeatMode::None);
    click_and_confirm(button, assumed, target)
}

fn click_and_confirm(
    button: &mut impl RepeatButton,
    assumed: RepeatMode,
    target: RepeatMode,
) -> Result<Option<RepeatMode>, PearError> {
    button.click(clicks_between(assumed, target))?;
    let confirmed = confirm(button, target)?;
    match correction_clicks(confirmed, target) {
        0 => Ok(confirmed),
        fix => {
            button.click(fix)?;
            confirm(button, target)
        }
    }
}

/// Re-reads the mode until it equals `target` or the reads run out, since the
/// first reads after a click may still be stale. Returns the last known mode.
fn confirm(button: &mut impl RepeatButton, target: RepeatMode) -> Result<Option<RepeatMode>, PearError> {
    let mut last = None;
    for _ in 0..CONFIRM_READS {
        button.pause();
        if let Some(mode) = button.read_mode()? {
            last = Some(mode);
            if mode == target {
                break;
            }
        }
    }
    Ok(last)
}

/// `None` when nothing is loaded in the player.
fn parse_position(body: &str) -> Option<Position> {
    let seconds = |field| json_value(body, field)?.parse::<f64>().ok().map(|n| n as u64);
    Some(Position {
        elapsed: seconds("elapsedSeconds")?,
        duration: seconds("songDuration")?,
        paused: json_value(body, "isPaused") == Some("true"),
    })
}

fn parse_mode(body: &str) -> Option<RepeatMode> {
    json_string_field(body, "mode").and_then(|m| RepeatMode::parse(&m))
}

fn local_addr(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// One HTTP/1.1 request to 127.0.0.1. Returns `(status, body)`.
fn request(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
    timeout: Duration,
) -> Result<(u16, String), PearError> {
    let mut stream = TcpStream::connect_timeout(&local_addr(port), CONNECT_TIMEOUT).map_err(|_| PearError::Unavailable)?;
    let io = |e: std::io::Error| PearError::Other(format!("{method} {path}: {e}"));
    stream.set_read_timeout(Some(timeout)).map_err(io)?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).map_err(io)?;

    let body = body.unwrap_or("");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if let Some(t) = token {
        req.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    if method == "POST" {
        req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    req.push_str(body);
    stream.write_all(req.as_bytes()).map_err(io)?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(io)?;
    parse_response(&raw).ok_or_else(|| PearError::Other(format!("{method} {path}: malformed HTTP response")))
}

/// Parses status and body, decoding `Transfer-Encoding: chunked` if present.
fn parse_response(raw: &[u8]) -> Option<(u16, String)> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let mut lines = head.split("\r\n");
    let status = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
    let chunked = lines.any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = &raw[split + 4..];
    let body = if chunked { decode_chunked(body)? } else { body.to_vec() };
    Some((status, String::from_utf8_lossy(&body).into_owned()))
}

fn decode_chunked(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&data[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(..size)?);
        data = data.get(size + 2..)?;
    }
}

/// Raw number, boolean or null value of `field`.
fn json_value<'a>(json: &'a str, field: &str) -> Option<&'a str> {
    let key = format!("\"{field}\"");
    let rest = json[json.find(&key)? + key.len()..].trim_start().strip_prefix(':')?;
    rest.split([',', '}']).next().map(str::trim)
}

/// Value of a top-level string field in a small, flat JSON object
/// (`{"mode":"ONE"}` -> `ONE`). `null` and missing fields give `None`.
fn json_string_field(json: &str, field: &str) -> Option<String> {
    let key = format!("\"{field}\"");
    let rest = json[json.find(&key)? + key.len()..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => out.push(chars.next()?),
            c => out.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_goes_to_one_and_back_to_none() {
        assert_eq!(toggle_target(RepeatMode::None), RepeatMode::One);
        assert_eq!(toggle_target(RepeatMode::All), RepeatMode::One);
        assert_eq!(toggle_target(RepeatMode::One), RepeatMode::None);
    }

    #[test]
    fn clicks_follow_the_button_cycle() {
        assert_eq!(clicks_between(RepeatMode::None, RepeatMode::One), 2);
        assert_eq!(clicks_between(RepeatMode::All, RepeatMode::One), 1);
        assert_eq!(clicks_between(RepeatMode::One, RepeatMode::None), 1);
        assert_eq!(clicks_between(RepeatMode::One, RepeatMode::One), 0);
    }

    #[test]
    fn json_fields_are_extracted() {
        assert_eq!(json_string_field(r#"{"mode":"ONE"}"#, "mode").as_deref(), Some("ONE"));
        assert_eq!(json_string_field(r#"{ "mode" : "ALL" }"#, "mode").as_deref(), Some("ALL"));
        assert_eq!(json_string_field(r#"{"mode":null}"#, "mode"), None);
        assert_eq!(json_string_field(r#"{"accessToken":"a.b\"c"}"#, "accessToken").as_deref(), Some("a.b\"c"));
        assert_eq!(json_string_field("{}", "mode"), None);
    }

    #[test]
    fn responses_are_parsed_plain_and_chunked() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n{\"mode\":\"ONE\"}";
        assert_eq!(parse_response(plain), Some((200, "{\"mode\":\"ONE\"}".into())));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"mode\"\r\n7\r\n:\"ALL\"}\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked), Some((200, "{\"mode\":\"ALL\"}".into())));
        let empty = b"HTTP/1.1 204 No Content\r\n\r\n";
        assert_eq!(parse_response(empty), Some((204, String::new())));
        assert_eq!(parse_response(b"garbage"), None);
    }

    #[test]
    fn closed_port_reports_unavailable() {
        // Port 1 is never served on a normal Windows machine.
        let mut client = PearClient::new(1);
        assert_eq!(client.repeat_mode(), Err(PearError::Unavailable));
        assert!(!client.is_authorized());
        assert!(!client.is_reachable());
        assert_eq!(client.repeat_state(), RepeatState::Unavailable);
    }

    #[test]
    fn open_port_without_token_is_not_authorized() {
        // A listener that never answers: the state comes from the connect alone.
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = PearClient::new(listener.local_addr().unwrap().port());
        assert!(client.is_reachable());
        assert_eq!(client.repeat_state(), RepeatState::NotAuthorized);
    }

    #[test]
    fn rejected_token_never_falls_back_to_auth() {
        // Answers 401 to everything and reports each request line.
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let line = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_string();
                let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = tx.send(line);
            }
        });
        let mut client = PearClient::new(port);
        client.token = Some("stale".into());
        assert_eq!(client.repeat_state(), RepeatState::NotAuthorized);
        assert!(!client.is_authorized());
        let first = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(first.starts_with("GET /api/v1/repeat-mode "), "{first}");
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "no request to /auth expected");
    }

    #[test]
    fn read_results_map_to_states() {
        assert_eq!(RepeatState::from_read(Ok(Some(RepeatMode::One))), RepeatState::Mode(Some(RepeatMode::One)));
        assert_eq!(RepeatState::from_read(Ok(None)), RepeatState::Mode(None));
        assert_eq!(RepeatState::from_read(Err(PearError::Unavailable)), RepeatState::Unavailable);
        assert_eq!(RepeatState::from_read(Err(PearError::Unauthorized)), RepeatState::NotAuthorized);
        assert_eq!(RepeatState::from_read(Err(PearError::Other("x".into()))), RepeatState::Mode(None));
    }

    #[test]
    fn states_drive_button_and_hint() {
        assert!(!RepeatState::Unavailable.is_reachable());
        assert!(RepeatState::NotAuthorized.is_reachable());
        assert!(RepeatState::Mode(None).is_reachable());
        assert!(RepeatState::Mode(Some(RepeatMode::One)).is_repeat_one());
        assert!(!RepeatState::Mode(Some(RepeatMode::All)).is_repeat_one());
        assert!(!RepeatState::Unavailable.is_repeat_one());
        assert_eq!(RepeatState::Unavailable.hint(), "Enable Pear's API Server plugin");
        assert_eq!(RepeatState::NotAuthorized.hint(), "Click to allow NoTab in Pear");
        assert_eq!(RepeatState::Mode(Some(RepeatMode::One)).hint(), "");
    }

    #[test]
    fn correction_needs_a_known_mode() {
        assert_eq!(correction_clicks(None, RepeatMode::One), 0);
        assert_eq!(correction_clicks(Some(RepeatMode::One), RepeatMode::One), 0);
        assert_eq!(correction_clicks(Some(RepeatMode::None), RepeatMode::One), 2);
        assert_eq!(correction_clicks(Some(RepeatMode::All), RepeatMode::None), 2);
    }

    /// Simulated Pear: the reported mode lags each click by `lag` reads.
    struct FakePear {
        actual: RepeatMode,
        reported: Option<RepeatMode>,
        lag: usize,
        stale_left: usize,
        clicked: bool,
        ignores_clicks: bool,
        never_reports: bool,
        clicks: Vec<u8>,
    }

    impl FakePear {
        fn new(actual: RepeatMode, reported: Option<RepeatMode>) -> Self {
            Self { actual, reported, lag: 0, stale_left: 0, clicked: false, ignores_clicks: false, never_reports: false, clicks: Vec::new() }
        }
    }

    impl RepeatButton for FakePear {
        fn read_mode(&mut self) -> Result<Option<RepeatMode>, PearError> {
            if self.stale_left > 0 {
                self.stale_left -= 1;
            } else if self.clicked && !self.never_reports {
                self.reported = Some(self.actual);
            }
            Ok(self.reported)
        }

        fn click(&mut self, times: u8) -> Result<(), PearError> {
            self.clicks.push(times);
            if !self.ignores_clicks {
                for _ in 0..times {
                    self.actual = match self.actual {
                        RepeatMode::None => RepeatMode::All,
                        RepeatMode::All => RepeatMode::One,
                        RepeatMode::One => RepeatMode::None,
                    };
                }
            }
            self.clicked = true;
            self.stale_left = self.lag;
            Ok(())
        }

        fn pause(&mut self) {}
    }

    #[test]
    fn toggle_turns_repeat_one_on_and_off() {
        let mut pear = FakePear::new(RepeatMode::None, Some(RepeatMode::None));
        assert_eq!(toggle_and_confirm(&mut pear), Ok(Some(RepeatMode::One)));
        assert_eq!(pear.clicks, [2]);

        let mut pear = FakePear::new(RepeatMode::One, Some(RepeatMode::One));
        assert_eq!(toggle_and_confirm(&mut pear), Ok(Some(RepeatMode::None)));
        assert_eq!(pear.clicks, [1]);
    }

    #[test]
    fn stale_reads_do_not_cause_extra_clicks() {
        let mut pear = FakePear::new(RepeatMode::All, Some(RepeatMode::All));
        pear.lag = CONFIRM_READS - 1;
        assert_eq!(toggle_and_confirm(&mut pear), Ok(Some(RepeatMode::One)));
        assert_eq!(pear.clicks, [1]);
    }

    #[test]
    fn unknown_mode_is_corrected_once_known() {
        // Pear reports null, but the button is really on ALL: the guess (NONE)
        // is wrong, and the confirmation fixes it.
        let mut pear = FakePear::new(RepeatMode::All, None);
        assert_eq!(toggle_and_confirm(&mut pear), Ok(Some(RepeatMode::One)));
        assert_eq!(pear.clicks, [2, 2]);
    }

    #[test]
    fn mode_that_stays_unknown_is_not_clicked_blindly_again() {
        let mut pear = FakePear::new(RepeatMode::None, None);
        pear.never_reports = true;
        assert_eq!(toggle_and_confirm(&mut pear), Ok(None));
        assert_eq!(pear.clicks, [2]);
    }

    #[test]
    fn correction_happens_at_most_once() {
        let mut pear = FakePear::new(RepeatMode::None, Some(RepeatMode::None));
        pear.ignores_clicks = true;
        assert_eq!(toggle_and_confirm(&mut pear), Ok(Some(RepeatMode::None)));
        assert_eq!(pear.clicks, [2, 2]);
    }

    struct DownPear;

    impl RepeatButton for DownPear {
        fn read_mode(&mut self) -> Result<Option<RepeatMode>, PearError> {
            Err(PearError::Unavailable)
        }
        fn click(&mut self, _: u8) -> Result<(), PearError> {
            panic!("must not click when Pear is unreachable")
        }
        fn pause(&mut self) {}
    }

    #[test]
    fn unreachable_pear_is_reported_without_clicking() {
        assert_eq!(toggle_and_confirm(&mut DownPear), Err(PearError::Unavailable));
    }

    fn at(elapsed: u64, duration: u64) -> LoopStep {
        Position { elapsed, duration, paused: false }.loop_step()
    }

    #[test]
    fn repeated_track_restarts_in_its_last_second() {
        assert_eq!(at(0, 203), LoopStep::Wait);
        assert_eq!(at(200, 203), LoopStep::Wait);
        assert_eq!(at(201, 203), LoopStep::Watch);
        assert_eq!(at(202, 203), LoopStep::Restart);
        assert_eq!(at(203, 203), LoopStep::Restart);
        assert_eq!(at(204, 203), LoopStep::Restart);
    }

    #[test]
    fn paused_live_and_very_short_tracks_are_left_alone() {
        assert_eq!(Position { elapsed: 202, duration: 203, paused: true }.loop_step(), LoopStep::Wait);
        assert_eq!(at(50, 0), LoopStep::Wait);
        assert_eq!(at(4, 5), LoopStep::Wait);
    }

    #[test]
    fn position_is_read_from_the_song_response() {
        let body = r#"{"title":"a, b","isPaused":false,"songDuration":203,"elapsedSeconds":65.7,"tags":["x"]}"#;
        assert_eq!(parse_position(body), Some(Position { elapsed: 65, duration: 203, paused: false }));
        let last = r#"{"songDuration": 10, "elapsedSeconds": 3, "isPaused": true}"#;
        assert_eq!(parse_position(last), Some(Position { elapsed: 3, duration: 10, paused: true }));
        assert_eq!(parse_position(""), None);
        assert_eq!(parse_position(r#"{"songDuration":null,"elapsedSeconds":null}"#), None);
    }

    /// Fake API Server answering `song` and `mode`; returns the request lines received.
    fn requests_of_one_check(song: &'static str, mode: &'static str) -> (Result<Duration, PearError>, Vec<String>) {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let line = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_string();
                let body = if line.contains("/song") { song } else { mode };
                let _ = tx.send(line);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(format!("{head}{body}").as_bytes());
            }
        });
        let mut client = PearClient::new(port);
        client.token = Some("t".into());
        (client.keep_repeating(), rx.try_iter().collect())
    }

    #[test]
    fn a_check_near_the_end_seeks_to_the_start() {
        let (wait, lines) = requests_of_one_check(
            r#"{"songDuration":203,"elapsedSeconds":202,"isPaused":false}"#,
            r#"{"mode":"ONE"}"#,
        );
        assert_eq!(wait, Ok(CHECK_INTERVAL));
        assert_eq!(lines, ["GET /api/v1/song HTTP/1.1", "POST /api/v1/seek-to HTTP/1.1"]);
    }

    #[test]
    fn a_check_mid_track_does_not_touch_the_player() {
        let (wait, lines) = requests_of_one_check(
            r#"{"songDuration":203,"elapsedSeconds":60,"isPaused":false}"#,
            r#"{"mode":"ONE"}"#,
        );
        assert_eq!(wait, Ok(CHECK_INTERVAL));
        assert_eq!(lines, ["GET /api/v1/song HTTP/1.1", "GET /api/v1/repeat-mode HTTP/1.1"]);
    }

    #[test]
    fn a_reset_repeat_mode_is_clicked_back() {
        let (_, lines) = requests_of_one_check(
            r#"{"songDuration":203,"elapsedSeconds":3,"isPaused":false}"#,
            r#"{"mode":"NONE"}"#,
        );
        assert!(lines.iter().any(|l| l.starts_with("POST /api/v1/switch-repeat ")), "{lines:?}");
    }

    #[test]
    fn set_repeat_reaches_target_from_any_mode() {
        let mut pear = FakePear::new(RepeatMode::None, Some(RepeatMode::None));
        assert_eq!(set_and_confirm(&mut pear, RepeatMode::One), Ok(Some(RepeatMode::One)));
        assert_eq!(pear.clicks, [2]);

        let mut pear = FakePear::new(RepeatMode::One, Some(RepeatMode::One));
        assert_eq!(set_and_confirm(&mut pear, RepeatMode::None), Ok(Some(RepeatMode::None)));
        assert_eq!(pear.clicks, [1]);
    }
}
