//! Shared OAuth 2.0 loopback, PKCE (S256), state verification, timeout/signal
//! cancellation, and URL/form encoding helpers for `gws` and `gcloud`.
//!
//! Extracted from `src/google/workspace/login.rs` (originally ported in part
//! from gws, Apache-2.0, Copyright 2026 Google LLC:
//! `crates/google-workspace-cli/src/auth_commands.rs`).

use crate::google::{http, Env};
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use std::fmt;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

pub(crate) const REJECT: &str =
    "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WaitError {
    Timeout,
    Interrupted,
    Denied(String),
}

impl fmt::Display for WaitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WaitError::Timeout => f.write_str("timed out waiting for the browser"),
            WaitError::Interrupted => f.write_str("interrupted"),
            WaitError::Denied(err) => f.write_str(err),
        }
    }
}

pub(crate) enum WaitOutcome {
    Loopback(String, TcpStream),
    Pasted(String),
}

/// Unpadded URL-safe base64 (RFC 4648 §5), used by PKCE and JWT encoding.
pub(crate) fn base64_url_nopad(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut word = [0u8; 4];
        word[1..1 + chunk.len()].copy_from_slice(chunk);
        let n = u32::from_be_bytes(word);
        for i in 0..=chunk.len() {
            out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// Decode unpadded or padded URL-safe base64.
pub(crate) fn base64_url_decode(text: &str) -> Option<Vec<u8>> {
    let body = text.trim_end_matches('=');
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in body.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6 | u32::from(val)) & 0x00ff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// `application/x-www-form-urlencoded` body encoding.
pub(crate) fn form(fields: &[(&str, &str)]) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for (key, value) in fields {
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(key);
        out.push('=');
        for b in value.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_') {
                out.push(b as char);
            } else if b == b' ' {
                out.push('+');
            } else {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// Percent-encoding for a query value, matching `gws` and RFC 3986 safe chars.
pub(crate) fn query(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:/@!$'()*,;".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(crate) fn unescape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| value.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Generate a 256-bit cryptographically random URL-safe string (43 chars).
pub(crate) fn random_token() -> Option<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(base64_url_nopad(&bytes))
}

/// Compute the S256 PKCE `code_challenge` for `verifier`.
pub(crate) fn pkce_challenge(verifier: &str) -> String {
    let sum = digest(&SHA256, verifier.as_bytes());
    base64_url_nopad(sum.as_ref())
}

/// Generate a fresh PKCE `(verifier, challenge)` pair using S256.
pub(crate) fn pkce_pair() -> Option<(String, String)> {
    let verifier = random_token()?;
    let challenge = pkce_challenge(&verifier);
    Some((verifier, challenge))
}

/// Constant-time comparison of OAuth `state` parameters.
pub(crate) fn state_matches(actual: &str, expected: &str) -> bool {
    let (a, b) = (actual.as_bytes(), expected.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Parse query parameters from a URL or `/path?query` string.
pub(crate) fn parse_query(url_or_target: &str) -> Option<Vec<(String, String)>> {
    let after_q = url_or_target.split_once('?')?.1;
    let query_part = after_q.split('#').next().unwrap_or(after_q);
    Some(
        query_part
            .split('&')
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| (unescape(k), unescape(v)))
            .collect(),
    )
}

/// Extract the optional port number from an `http://host:port/...` or
/// `https://host:port/...` URL.
pub(crate) fn url_port(url: &str) -> Option<u16> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let port_str = authority.rsplit_once(':')?.1;
    port_str.parse::<u16>().ok()
}

/// Check whether `uri` points to an allowed Google OAuth host over HTTPS.
pub(crate) fn allowed_google_host(uri: &str) -> bool {
    let Some(rest) = uri.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
        && (host == "accounts.google.com" || host.ends_with(".googleapis.com"))
}

/// Replace Google's HTTPS origin with a debug-only loopback mock server base.
/// Release builds never honor `env_var` and return `None` if it is set.
pub(crate) fn endpoint_override(env: &Env<'_>, env_var: &str, url: &str) -> Option<String> {
    let Some(base) = env.nonempty(env_var) else {
        return Some(url.to_string());
    };
    if !cfg!(debug_assertions) || !http::loopback(base) {
        return None;
    }
    let path = url.strip_prefix("https://")?.split_once('/')?.1;
    Some(format!("{}/{path}", base.trim_end_matches('/')))
}

/// Bind the same ephemeral port on both IPv4 and IPv6 loopback addresses so
/// no other local process can hijack the unused address family for `localhost`.
pub(crate) fn listen() -> std::io::Result<(u16, Vec<TcpListener>)> {
    let mut attempts = 0;
    loop {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = v4.local_addr()?.port();
        match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
            Ok(v6) => return Ok((port, vec![v4, v6])),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && attempts < 20 => attempts += 1,
            Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => {
                return Ok((port, vec![v4]))
            }
            Err(e) => return Err(e),
        }
    }
}

/// Read one HTTP request from a loopback connection. Only a `GET /?...` carrying
/// the exact expected `state` ends the wait; all others return `None`.
pub(crate) fn answer(
    stream: &mut TcpStream,
    state: &str,
    until: Instant,
) -> Option<Result<String, String>> {
    let until = until.min(Instant::now() + Duration::from_secs(2));
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 16 * 1024 {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&request);
    let mut words = text.lines().next()?.split(' ');
    let (method, target) = (words.next()?, words.next()?);
    if method != "GET" || !target.starts_with("/?") {
        return None;
    }
    let pairs = parse_query(target)?;
    let value = |name: &str| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v);
    if !value("state").is_some_and(|s| state_matches(s, state)) {
        return None;
    }
    if let Some(error) = value("error") {
        return Some(Err(error.clone()));
    }
    value("code").filter(|c| !c.is_empty()).cloned().map(Ok)
}

fn interrupted() -> bool {
    [libc::SIGINT, libc::SIGTERM, libc::SIGHUP]
        .into_iter()
        .any(crate::signal::pending)
}

/// Wait for a valid loopback callback with timeout and signal cancellation.
pub(crate) fn wait(
    listeners: &[TcpListener],
    state: &str,
    limit: Duration,
) -> Result<(String, TcpStream), WaitError> {
    match wait_inner(listeners, state, limit, false)? {
        WaitOutcome::Loopback(code, stream) => Ok((code, stream)),
        WaitOutcome::Pasted(_) => unreachable!("stdin polling disabled"),
    }
}

/// Wait for either a valid loopback callback or a pasted callback line on stdin.
/// If stdin hits EOF immediately (e.g., `/dev/null`), stops polling fd 0 and
/// continues waiting on the loopback listeners.
pub(crate) fn wait_or_paste(
    listeners: &[TcpListener],
    state: &str,
    limit: Duration,
) -> Result<WaitOutcome, WaitError> {
    wait_inner(listeners, state, limit, true)
}

fn wait_inner(
    listeners: &[TcpListener],
    state: &str,
    limit: Duration,
    poll_stdin: bool,
) -> Result<WaitOutcome, WaitError> {
    let until = Instant::now() + limit;
    let mut watch_stdin = poll_stdin;
    let mut stdin_buf = Vec::new();
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(WaitError::Timeout);
        }
        if interrupted() {
            return Err(WaitError::Interrupted);
        }
        let mut fds: Vec<libc::pollfd> = listeners
            .iter()
            .map(|l| libc::pollfd {
                fd: l.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        if watch_stdin {
            fds.push(libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let ms = left.as_millis().min(100) as i32 + 1;
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        if rc <= 0 {
            continue;
        }
        for (listener, fd) in listeners.iter().zip(&fds[..listeners.len()]) {
            if fd.revents == 0 {
                continue;
            }
            let Ok((mut stream, _)) = listener.accept() else {
                continue;
            };
            match answer(&mut stream, state, until) {
                Some(Ok(code)) => return Ok(WaitOutcome::Loopback(code, stream)),
                Some(Err(error)) => {
                    let _ = stream.write_all(REJECT.as_bytes());
                    return Err(WaitError::Denied(error));
                }
                None => {
                    let _ = stream.write_all(REJECT.as_bytes());
                }
            }
        }
        if watch_stdin {
            let stdin_fd = &fds[listeners.len()];
            if stdin_fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                let mut byte = 0u8;
                loop {
                    let n = unsafe { libc::read(0, (&mut byte as *mut u8).cast(), 1) };
                    if n == 1 {
                        if byte == b'\n' || stdin_buf.len() >= 4096 {
                            let line = String::from_utf8_lossy(&stdin_buf).trim().to_string();
                            stdin_buf.clear();
                            if !line.is_empty() {
                                return Ok(WaitOutcome::Pasted(line));
                            }
                            break;
                        }
                        stdin_buf.push(byte);
                        // Avoid blocking if more bytes aren't ready immediately.
                        let mut peek = libc::pollfd {
                            fd: 0,
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        if unsafe { libc::poll(&mut peek, 1, 0) } <= 0 {
                            break;
                        }
                    } else if n == 0 {
                        watch_stdin = false;
                        if !stdin_buf.is_empty() {
                            let line = String::from_utf8_lossy(&stdin_buf).trim().to_string();
                            stdin_buf.clear();
                            if !line.is_empty() {
                                return Ok(WaitOutcome::Pasted(line));
                            }
                        }
                        break;
                    } else {
                        watch_stdin = false;
                        break;
                    }
                }
            }
        }
    }
}

pub(crate) fn say_stderr(text: &str) {
    crate::sys::write_all(2, text.as_bytes());
}

/// Read one line from fd 0 byte-at-a-time (so later commands keep unread input),
/// honoring `SIGINT`/`SIGTERM`/`SIGHUP`.
pub(crate) fn read_line_stderr(prompt: &str) -> Result<Option<String>, WaitError> {
    say_stderr(prompt);
    let mut bytes = Vec::new();
    loop {
        if interrupted() {
            return Err(WaitError::Interrupted);
        }
        let mut pfd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
        if rc == 0 {
            continue;
        }
        if rc < 0 {
            if interrupted() {
                return Err(WaitError::Interrupted);
            }
            continue;
        }
        let mut byte = 0u8;
        let n = unsafe { libc::read(0, (&mut byte as *mut u8).cast(), 1) };
        if n != 1 {
            if bytes.is_empty() {
                return Ok(None);
            }
            break;
        }
        if byte == b'\n' || bytes.len() >= 4096 {
            break;
        }
        bytes.push(byte);
    }
    Ok(Some(String::from_utf8_lossy(&bytes).trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_and_state_helpers() {
        let (verifier, challenge) = pkce_pair().unwrap();
        assert!(verifier.len() >= 43);
        assert!(!challenge.contains('='));
        assert_eq!(pkce_challenge(&verifier), challenge);
        assert!(state_matches("abc-123", "abc-123"));
        assert!(!state_matches("abc-123", "abc-124"));
        assert!(!state_matches("abc", "abcd"));
    }

    #[test]
    fn base64_url_roundtrip_and_host_checks() {
        let raw = br#"{"email":"user@example.invalid"}"#;
        let enc = base64_url_nopad(raw);
        assert!(!enc.contains(['+', '/', '=']));
        assert_eq!(base64_url_decode(&enc).unwrap(), raw);
        assert!(allowed_google_host("https://oauth2.googleapis.com/token"));
        assert!(allowed_google_host(
            "https://accounts.google.com/o/oauth2/auth"
        ));
        assert!(!allowed_google_host("http://oauth2.googleapis.com/token"));
        assert!(!allowed_google_host("https://evil.example/token"));
        assert!(!allowed_google_host("https://googleapis.com/token"));
        assert_eq!(url_port("http://localhost:8085/?code=a"), Some(8085));
        assert_eq!(url_port("https://accounts.google.com/o/oauth2/auth"), None);
    }
}
