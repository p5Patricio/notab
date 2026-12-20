//! Client for Pear Desktop's "API Server" plugin (local HTTP, default port 26538).
//!
//! Used only for what Windows media controls (SMTC) cannot do: Pear does not
//! report or accept the repeat mode through SMTC. Talks plain HTTP/1.1 to
//! 127.0.0.1 over `std::net`, so no HTTP dependency is needed.
//!
//! Auth: `POST /auth/{id}` returns a JWT. The first time, Pear shows an
//! Allow/Deny dialog and then remembers the client id, so later calls get a
//! token without asking. The token is kept in memory only.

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

    /// Current repeat mode. `Ok(None)` when Pear does not know it yet.
    pub fn repeat_mode(&mut self) -> Result<Option<RepeatMode>, PearError> {
        let body = self.authed("GET", "/api/v1/repeat-mode", None)?;
        Ok(json_string_field(&body, "mode").and_then(|m| RepeatMode::parse(&m)))
    }

    /// Toggles "repeat this track" and returns the mode requested.
    pub fn toggle_repeat_one(&mut self) -> Result<RepeatMode, PearError> {
        // Unknown mode (no player event seen yet) is treated as NONE.
        let current = self.repeat_mode()?.unwrap_or(RepeatMode::None);
        let target = toggle_target(current);
        let clicks = clicks_between(current, target);
        if clicks > 0 {
            let body = format!("{{\"iteration\":{clicks}}}");
            self.authed("POST", "/api/v1/switch-repeat", Some(&body))?;
        }
        Ok(target)
    }

    /// Sends a request with the token, authenticating first (and once more on 401).
    fn authed(&mut self, method: &str, path: &str, body: Option<&str>) -> Result<String, PearError> {
        for attempt in 0..2 {
            if self.token.is_none() {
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

/// One HTTP/1.1 request to 127.0.0.1. Returns `(status, body)`.
fn request(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
    timeout: Duration,
) -> Result<(u16, String), PearError> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|_| PearError::Unavailable)?;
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
    }
}
