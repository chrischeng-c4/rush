//! Zero-dependency JSON parser/serializer, secret redaction, non-blocking
//! telemetry client (`telem.sock`), deadlock-free concurrency gate client
//! (`rpc.sock`), and `rush stats` CLI.

use std::collections::HashMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::sys;

static REPLY_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON value, parser, and serializer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn parse(input: &str) -> Result<Json, String> {
        Self::parse_with_mode(input, false, 64, false)
    }

    /// For a program whose messages can be nested deeper. The parser calls itself for each
    /// level, so there must be a limit.
    #[cfg(target_os = "macos")] // Only `lighthouse` needs it.
    pub(crate) fn parse_deep(input: &str, deepest: usize) -> Result<Json, String> {
        Self::parse_with_mode(input, false, deepest, false)
    }

    /// API clients must be able to render the decoded number without
    /// losing integer precision or changing a numeric field's type.
    pub(crate) fn parse_exact(input: &str) -> Result<Json, String> {
        Self::parse_with_mode(input, true, 64, false)
    }

    /// The original gh --jq HTTP document, before any projection or filter.
    #[cfg(target_os = "macos")]
    pub(crate) fn parse_gh_jq_input(input: &[u8]) -> Result<Json, String> {
        let input = std::str::from_utf8(input).map_err(|_| "invalid UTF-8 in JSON input")?;
        Self::parse_with_mode(input, false, 64, true)
    }

    fn parse_with_mode(
        input: &str,
        exact: bool,
        deepest: usize,
        gh_jq_input: bool,
    ) -> Result<Json, String> {
        let mut p = JsonParser {
            bytes: input.as_bytes(),
            exact,
            gh_jq_input,
            pos: 0,
            depth: 0,
            deepest,
        };
        p.skip_ws();
        let v = p.parse_value()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(format!("trailing bytes at offset {}", p.pos));
        }
        Ok(v)
    }

    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(128);
        self.write_to(&mut out);
        out
    }

    pub fn write_to(&self, out: &mut String) {
        self.write_delimited(out, ",", ":")
    }

    pub(crate) fn write_delimited(&self, out: &mut String, comma: &str, colon: &str) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::Int(n) => {
                use std::fmt::Write;
                let _ = write!(out, "{n}");
            }
            Json::Float(f) => {
                if f.is_finite() {
                    use std::fmt::Write;
                    let _ = write!(out, "{f}");
                } else {
                    out.push_str("0.0");
                }
            }
            Json::Str(s) => write_json_str(s, out),
            Json::Array(arr) => {
                out.push('[');
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push_str(comma);
                    }
                    item.write_delimited(out, comma, colon);
                }
                out.push(']');
            }
            Json::Object(entries) => {
                out.push('{');
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push_str(comma);
                    }
                    write_json_str(k, out);
                    out.push_str(colon);
                    v.write_delimited(out, comma, colon);
                }
                out.push('}');
            }
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(n) => Some(*n),
            Json::Float(f) => Some(*f as i64),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Int(n) if *n >= 0 => Some(*n as u64),
            Json::Float(f) if *f >= 0.0 => Some(*f as u64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Float(f) => Some(*f),
            Json::Int(n) => Some(*n as f64),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Object(o) => Some(o.as_slice()),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn get_str_mut(&mut self, key: &str) -> Option<&mut String> {
        let Json::Object(entries) = self else {
            return None;
        };
        match entries.iter_mut().rev().find(|(k, _)| k == key) {
            Some((_, Json::Str(value))) => Some(value),
            _ => None,
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(|v| v.as_str())
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get(key).and_then(|v| v.as_u64())
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(|v| v.as_i64())
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(|v| v.as_f64())
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(|v| v.as_bool())
    }
}

pub fn write_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Decode one original JSON string for the gh-only jq input parser. This
/// shares wire escape validation with the typed response decoder.
#[cfg(target_os = "macos")]
pub(crate) fn parse_gh_jq_string(input: &[u8]) -> Result<(String, usize), String> {
    let mut parser = JsonParser {
        bytes: input,
        exact: false,
        gh_jq_input: true,
        pos: 0,
        depth: 0,
        deepest: 64,
    };
    let value = parser.parse_string()?;
    Ok((value, parser.pos))
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    exact: bool,
    gh_jq_input: bool,
    pos: usize,
    depth: usize,
    deepest: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<Json, String> {
        if self.depth > self.deepest {
            return Err("json nesting too deep".into());
        }
        self.skip_ws();
        let b = self.peek().ok_or_else(|| "unexpected eof".to_string())?;
        match b {
            b'n' => self.expect_lit(b"null", Json::Null),
            b't' => self.expect_lit(b"true", Json::Bool(true)),
            b'f' => self.expect_lit(b"false", Json::Bool(false)),
            b'"' => self.parse_string().map(Json::Str),
            b'[' => self.parse_array(),
            b'{' => self.parse_object(),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(format!("unexpected byte '{}' at {}", b as char, self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: Json) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected '\"'".into());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self
                    .peek()
                    .ok_or_else(|| "unterminated escape".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => {
                        out.push('\\');
                        if self.gh_jq_input {
                            self.append_gh_literal_control(&mut out);
                        }
                    }
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => self.append_unicode_escape(&mut out)?,
                    _ => return Err(format!("invalid escape '\\{}'", esc as char)),
                }
            } else {
                // Validate an entire string segment once. Validating the
                // remaining document for every non-ASCII character makes
                // Chinese Workspace responses quadratic in their length.
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if matches!(c, b'"' | b'\\') {
                        break;
                    }
                    if c < 0x20 {
                        return Err("unescaped control in JSON string".into());
                    }
                    self.pos += 1;
                }
                let segment = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "invalid utf-8 in json string")?;
                if self.gh_jq_input && segment.as_bytes().contains(&0xc2) {
                    for ch in segment.chars() {
                        if !matches!(ch, '\u{80}'..='\u{9f}')
                            || !Self::append_gh_control(ch as u16, &mut out)
                        {
                            out.push(ch);
                        }
                    }
                } else {
                    out.push_str(segment);
                }
            }
        }
        Err("unterminated json string".into())
    }

    /// gh converts these original wire escapes to two printable characters.
    fn append_gh_control(cp: u16, out: &mut String) -> bool {
        if !matches!(cp, 0..=8 | 12 | 14..=31 | 0x80..=0x9f) {
            return false;
        }
        out.push('^');
        out.push(((cp as u8 & 0x1f) + b'@') as char);
        true
    }

    /// The original gh sanitizer recognizes a wire escape even after an
    /// escaped backslash. Decode exactly that occurrence, not its equivalents
    /// produced later by Unicode escape decoding.
    fn append_gh_literal_control(&mut self, out: &mut String) {
        let Some(raw) = self.bytes.get(self.pos..self.pos + 5) else {
            return;
        };
        if !raw.starts_with(b"u00") || !raw[3..].iter().all(u8::is_ascii_hexdigit) {
            return;
        }
        let cp = u16::from_str_radix(std::str::from_utf8(&raw[3..]).unwrap(), 16).unwrap();
        if Self::append_gh_control(cp, out) {
            self.pos += 5;
        }
    }

    fn append_unicode_escape(&mut self, out: &mut String) -> Result<(), String> {
        let cp = self.parse_hex4()?;
        if self.gh_jq_input && Self::append_gh_control(cp, out) {
            return Ok(());
        }
        let codepoint = if (0xD800..=0xDBFF).contains(&cp) {
            if self.bytes[self.pos..].starts_with(b"\\u") {
                let before = self.pos;
                self.pos += 2;
                let low = self.parse_hex4()?;
                if (0xDC00..=0xDFFF).contains(&low) {
                    0x10000 + (((cp as u32 - 0xD800) << 10) | (low as u32 - 0xDC00))
                } else if self.gh_jq_input {
                    // Leave the next escape for normal processing. It may
                    // start a valid pair or be one of gh's control escapes.
                    self.pos = before;
                    0xfffd
                } else {
                    return Err("invalid low surrogate".into());
                }
            } else if self.gh_jq_input {
                0xfffd
            } else {
                return Err("missing low surrogate".into());
            }
        } else if self.gh_jq_input && (0xDC00..=0xDFFF).contains(&cp) {
            0xfffd
        } else {
            cp as u32
        };
        out.push(char::from_u32(codepoint).ok_or("invalid Unicode scalar")?);
        Ok(())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape".into());
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "invalid \\u escape".to_string())?;
        if self.gh_jq_input && !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid hex in \\u".into());
        }
        let val = u16::from_str_radix(s, 16).map_err(|_| "invalid hex in \\u".to_string())?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let int_start = self.pos;
        let mut is_float = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.gh_jq_input
            && (self.pos == int_start
                || (self.pos > int_start + 1 && self.bytes[int_start] == b'0'))
        {
            return Err("invalid JSON integer".into());
        }
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.gh_jq_input && self.pos == frac_start {
                return Err("invalid JSON fraction".into());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.gh_jq_input && self.pos == exp_start {
                return Err("invalid JSON exponent".into());
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number".to_string())?;
        if !is_float {
            if let Ok(n) = slice.parse::<i64>() {
                if self.exact && n.to_string() != slice {
                    return Err("non-canonical integer".into());
                }
                return Ok(Json::Int(n));
            }
        }
        let f = slice
            .parse::<f64>()
            .map_err(|_| format!("invalid number '{slice}'"))?;
        if !f.is_finite()
            || (self.exact
                && (!is_float || f.to_string() != slice || f.fract() == 0.0 || f.abs() < 1e-4))
        {
            return Err("unsupported numeric representation".into());
        }
        Ok(Json::Float(f))
    }

    fn parse_array(&mut self) -> Result<Json, String> {
        self.pos += 1;
        self.depth += 1;
        let mut arr = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Json::Array(arr));
        }
        loop {
            let v = self.parse_value()?;
            arr.push(v);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Json::Array(arr));
                }
                _ => return Err(format!("expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<Json, String> {
        self.pos += 1;
        self.depth += 1;
        let mut entries: Vec<(String, Json)> = Vec::new();
        let mut names = std::collections::HashSet::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            if self.exact && !names.insert(key.clone()) {
                return Err("duplicate JSON key".into());
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            if self.gh_jq_input {
                if let Some(slot) = entries.iter_mut().find(|(k, _)| k == &key) {
                    slot.1 = val;
                } else {
                    entries.push((key, val));
                }
            } else {
                entries.push((key, val));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Json::Object(entries));
                }
                _ => return Err(format!("expected ',' or '}}' at {}", self.pos)),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Secret Redaction
// ---------------------------------------------------------------------------

/// Redact sensitive tokens (`TOKEN=`, `Bearer `, the GitHub prefixes
/// `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`, `glpat-`, `ya29.`)
/// from logs, error messages, and debug traces.
pub fn redact_secrets(input: &str) -> String {
    const PREFIXES: &[&str] = &[
        "TOKEN=",
        "Bearer ",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "ya29.",
    ];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let mut matched: Option<&str> = None;
        for &pref in PREFIXES {
            if bytes[i..].starts_with(pref.as_bytes()) {
                matched = Some(pref);
                break;
            }
        }
        if let Some(pref) = matched {
            if pref == "TOKEN=" || pref == "Bearer " {
                out.push_str(pref);
            } else {
                // Keep nothing of the secret prefix itself so grep for prefix fails too
            }
            out.push_str("[REDACTED]");
            i += pref.len();
            while i < bytes.len() && is_token_char(bytes[i]) {
                i += 1;
            }
        } else {
            let rest = &input[i..];
            if let Some(ch) = rest.chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    out
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

// ---------------------------------------------------------------------------
// Runtime Directory, Time, Resource Usage & Env Helpers
// ---------------------------------------------------------------------------

pub fn daemon_dir(override_dir: Option<&str>) -> PathBuf {
    if let Some(d) = override_dir {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    if let Ok(d) = std::env::var("RUSH_DAEMON_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    runtime_dir(std::env::var("TMPDIR").ok().as_deref())
}

pub(crate) fn runtime_dir(tmp: Option<&str>) -> PathBuf {
    let uid = unsafe { libc::geteuid() };
    let trimmed = tmp
        .filter(|s| !s.is_empty())
        .unwrap_or("/tmp")
        .trim_end_matches('/');
    PathBuf::from(format!("{trimmed}/rush-{uid}"))
}

/// The daemon directory is trusted when it is a real directory (not a
/// symlink) owned by `euid` that no other user can write to.
pub(crate) fn private_dir_meta(is_dir: bool, uid: u32, mode: u32, euid: u32) -> bool {
    is_dir && uid == euid && mode & 0o022 == 0
}

/// Requests, telemetry and logs go to the daemon directory only when this
/// user owns it and only this user can change its entries.
pub(crate) fn trusted_daemon_dir(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let euid = unsafe { libc::geteuid() };
    dir.symlink_metadata()
        .is_ok_and(|m| private_dir_meta(m.is_dir(), m.uid(), m.mode(), euid))
}

/// The effective uid of the process at the other end of a Unix socket.
pub(crate) fn peer_uid(fd: i32) -> Option<u32> {
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd"))]
    {
        let (mut uid, mut gid) = (0, 0);
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } == 0 {
            return Some(uid);
        }
        None
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                &mut cred as *mut libc::ucred as *mut libc::c_void,
                &mut len,
            )
        };
        if rc == 0 {
            return Some(cred.uid);
        }
        None
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        let _ = fd;
        None
    }
}

/// Only a peer that runs as this user may send or receive daemon messages.
pub(crate) fn peer_is_self(peer: Option<u32>, euid: u32) -> bool {
    peer == Some(euid)
}

/// The variables that the terminal app sets in a tab. Hangar is renamed to
/// Rusterm; tabs of an old installation keep the old names.
pub(crate) struct HostNames {
    pub session: &'static str,
    pub socket: &'static str,
    pub brief: &'static str,
    pub context: &'static str,
}

pub(crate) const RUSTERM: HostNames = HostNames {
    session: "RUSTERM_SESSION_ID",
    socket: "RUSTERM_SOCKET",
    brief: "RUSTERM_AGENT_BRIEF",
    context: "RUSTERM_AGENT_CONTEXT",
};

pub(crate) const HANGAR: HostNames = HostNames {
    session: "HANGAR_SESSION_ID",
    socket: "HANGAR_SOCKET",
    brief: "HANGAR_AGENT_BRIEF",
    context: "HANGAR_AGENT_CONTEXT",
};

/// The one set that rush reads: the new one when its session and socket are both
/// set and not empty, otherwise the old one. `is_set` reads one variable.
pub(crate) fn host_names(is_set: impl Fn(&str) -> bool) -> &'static HostNames {
    if is_set(RUSTERM.session) && is_set(RUSTERM.socket) {
        &RUSTERM
    } else {
        &HANGAR
    }
}

pub fn session_id() -> String {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    std::env::var(host_names(set).session)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0".to_string())
}

pub fn gate_held() -> bool {
    std::env::var("RUSH_GATE_HELD").ok().as_deref() == Some("1")
}

/// Monotonic uptime clock in nanoseconds (`CLOCK_UPTIME_RAW` on macOS).
pub fn mono_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    #[cfg(target_os = "macos")]
    let clk = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_os = "macos"))]
    let clk = libc::CLOCK_MONOTONIC;
    unsafe {
        if libc::clock_gettime(clk, &mut ts) == 0 {
            return (ts.tv_sec as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(ts.tv_nsec as u64);
        }
    }
    0
}

/// Total CPU microseconds (user + sys) for `RUSAGE_SELF` + `RUSAGE_CHILDREN`.
pub fn rusage_cpu_us() -> u64 {
    let mut total = 0u64;
    for who in [libc::RUSAGE_SELF, libc::RUSAGE_CHILDREN] {
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(who, &mut ru) } == 0 {
            total = total
                .saturating_add(tv_to_us(&ru.ru_utime))
                .saturating_add(tv_to_us(&ru.ru_stime));
        }
    }
    total
}

fn tv_to_us(tv: &libc::timeval) -> u64 {
    (tv.tv_sec.max(0) as u64)
        .saturating_mul(1_000_000)
        .saturating_add(tv.tv_usec.max(0) as u64)
}

// ---------------------------------------------------------------------------
// Low-level Unix Socket Helpers
// ---------------------------------------------------------------------------

pub fn make_sockaddr_un(path: &Path) -> Result<(libc::sockaddr_un, libc::socklen_t), String> {
    let s = path
        .to_str()
        .ok_or_else(|| "non-utf8 socket path".to_string())?;
    let c = CString::new(s).map_err(|_| "interior nul in socket path".to_string())?;
    let bytes = c.as_bytes_with_nul();
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    if bytes.len() > addr.sun_path.len() {
        return Err(format!("unix socket path too long: {s}"));
    }
    for (i, &b) in bytes.iter().enumerate() {
        addr.sun_path[i] = b as libc::c_char;
    }
    let len = (std::mem::size_of::<libc::sockaddr_un>() - addr.sun_path.len() + bytes.len())
        as libc::socklen_t;
    Ok((addr, len))
}

pub fn set_nonblock(fd: i32) {
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        if fl >= 0 {
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
    }
}

pub fn connect_unix_stream(path: &Path, timeout_ms: i32) -> Result<i32, String> {
    let (addr, len) = make_sockaddr_un(path)?;
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(format!("socket failed: {}", sys::strerror(sys::errno())));
    }
    sys::set_cloexec(fd);
    // A daemon that stops can close the socket before the request is written. The write
    // then fails, and the signal would end the command.
    #[cfg(target_os = "macos")]
    {
        let on: libc::c_int = 1;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&on as *const libc::c_int).cast(),
                std::mem::size_of_val(&on) as libc::socklen_t,
            );
        }
    }
    if timeout_ms > 0 {
        let tv = libc::timeval {
            tv_sec: (timeout_ms / 1000) as libc::time_t,
            tv_usec: ((timeout_ms % 1000) * 1000) as libc::suseconds_t,
        };
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &tv as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_SNDTIMEO,
                &tv as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
    }
    let rc = unsafe {
        libc::connect(
            fd,
            &addr as *const libc::sockaddr_un as *const libc::sockaddr,
            len,
        )
    };
    if rc < 0 {
        let e = sys::errno();
        sys::close(fd);
        return Err(format!("connect failed: {}", sys::strerror(e)));
    }
    Ok(fd)
}

pub(crate) const RPC_LIMIT: usize = 16 * 1024 * 1024;

/// Include the last (newline-terminated) chunk in the size bound as well.
fn add_chunk(out: &mut Vec<u8>, chunk: &[u8]) -> Result<bool, String> {
    let end = chunk.iter().position(|b| *b == b'\n');
    let part = &chunk[..end.unwrap_or(chunk.len())];
    if part.len() > RPC_LIMIT.saturating_sub(out.len()) {
        return Err("rpc response too large".into());
    }
    out.extend_from_slice(part);
    Ok(end.is_some())
}

pub fn read_line_fd(fd: i32) -> Result<String, String> {
    let mut out = Vec::with_capacity(256);
    let mut buf = [0u8; 4096];
    loop {
        let n = sys::read_fd(fd, &mut buf);
        if n < 0 {
            return Err(format!("read failed: {}", sys::strerror(sys::errno())));
        }
        if n == 0 {
            break;
        }
        if add_chunk(&mut out, &buf[..n as usize])? {
            break;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid utf-8 in rpc response".to_string())
}

pub fn rpc_call(dir: &Path, req: &Json, timeout_ms: i32) -> Result<Json, String> {
    rpc_attempt(dir, req, timeout_ms, &mut false)
}

/// A lost reply is different from an unavailable daemon. Readers that
/// must not repeat a request use this flag to distinguish the two.
pub(crate) fn rpc_attempt(
    dir: &Path,
    req: &Json,
    timeout_ms: i32,
    sent: &mut bool,
) -> Result<Json, String> {
    *sent = false;
    if !trusted_daemon_dir(dir) {
        return Err("untrusted daemon directory".into());
    }
    let sock_path = dir.join("rpc.sock");
    if let Ok(fd) = connect_unix_stream(&sock_path, timeout_ms) {
        if !peer_is_self(peer_uid(fd), unsafe { libc::geteuid() }) {
            sys::close(fd);
            return Err("untrusted daemon peer".into());
        }
        let mut payload = req.to_json_string();
        payload.push('\n');
        let ok = sys::write_all(fd, payload.as_bytes());
        if !ok {
            sys::close(fd);
            return Err("write to rpc.sock failed".into());
        }
        *sent = true;
        let line = read_line_fd(fd);
        sys::close(fd);
        let line = line?;
        if line.is_empty() {
            return Err("empty response from rpc.sock".into());
        }
        return Json::parse(&line);
    }
    rpc_fifo_attempt(dir, req, timeout_ms, sent)
}

/// The answer to a request that the caller must not run twice.
///
/// `None`: the request did not leave or the daemon requested fallback.
/// `Some(Err)`: the request left and no usable reply came back, so it may have run.
/// Forge reads without an original use the stricter policy below.
pub(crate) fn rpc_once(dir: &Path, req: &Json, timeout_ms: i32) -> Option<Result<Json, String>> {
    rpc_once_with_policy(dir, req, timeout_ms, FallbackPolicy::Original)
}

/// A changed forge wire operation may fall back on explicit evidence only.
pub(crate) fn rpc_forge(
    dir: &Path,
    req: &Json,
    timeout_ms: i32,
    write: bool,
    has_original: bool,
) -> Option<Result<Json, String>> {
    let policy = if write {
        FallbackPolicy::Write
    } else if has_original {
        FallbackPolicy::KnownRead
    } else {
        FallbackPolicy::UnstartedRead
    };
    rpc_once_with_policy(dir, req, timeout_ms, policy)
}

#[derive(Clone, Copy)]
enum FallbackPolicy {
    Original,
    UnstartedRead,
    KnownRead,
    Write,
}

impl FallbackPolicy {
    fn before_execution(self, resp: &Json) -> bool {
        match self {
            Self::Original => true,
            Self::Write => write_not_applied(resp),
            Self::UnstartedRead | Self::KnownRead => read_not_started(resp),
        }
    }

    fn allows_fallback(self, resp: &Json) -> bool {
        self.before_execution(resp)
            || (matches!(self, Self::KnownRead)
                && explicit_fallback(resp)
                && resp.get_bool("read_started") == Some(true))
    }
}

fn rpc_once_with_policy(
    dir: &Path,
    req: &Json,
    timeout_ms: i32,
    policy: FallbackPolicy,
) -> Option<Result<Json, String>> {
    // The marker of a folder that others can write to is not waited for.
    if !trusted_daemon_dir(dir) {
        return None;
    }
    // Only a request that certainly did not run is sent again: one that did not leave,
    // and one that a daemon refused because it hands over.
    let attempt = across_switch(dir, || {
        let mut sent = false;
        match rpc_attempt(dir, req, timeout_ms, &mut sent) {
            Ok(resp)
                if resp.get_str("error") == Some("upgrading") && policy.before_execution(&resp) =>
            {
                None
            }
            Ok(resp) => Some(Ok(resp)),
            Err(e) => sent.then_some(Err(e)),
        }
    });
    let resp = match attempt? {
        Ok(resp) => resp,
        Err(e) => return Some(Err(e)),
    };
    if resp.get_bool("ok") == Some(false) || resp.get_bool("fallback") == Some(true) {
        if resp.get_str("reason") == Some("login") {
            send_forge_no_login(dir, req);
        }
        if !policy.allows_fallback(&resp) {
            return Some(Err("daemon execution may have started".into()));
        }
        return None;
    }
    if resp.get_bool("ok") != Some(true) {
        return Some(Err("unrecognized daemon reply".into()));
    }
    Some(Ok(resp))
}

/// A new daemon states whether HTTP could have started. With an older daemon,
/// accept only the fixed replies known to precede execution of the read.
fn read_not_started(resp: &Json) -> bool {
    match resp.get("read_started") {
        Some(Json::Bool(false)) => explicit_fallback(resp) || fixed_pre_execution_refusal(resp),
        Some(_) => false,
        None => fixed_pre_execution_refusal(resp),
    }
}

fn write_not_applied(resp: &Json) -> bool {
    match resp.get("write_may_have_happened") {
        Some(Json::Bool(false)) => explicit_fallback(resp) || fixed_pre_execution_refusal(resp),
        Some(_) => false,
        None => fixed_pre_execution_refusal(resp),
    }
}

fn explicit_fallback(resp: &Json) -> bool {
    resp.get_bool("ok") == Some(true) && resp.get_bool("fallback") == Some(true)
}

fn fixed_pre_execution_refusal(resp: &Json) -> bool {
    (explicit_fallback(resp) && resp.get_str("reason") == Some("login"))
        || (resp.get_bool("ok") == Some(false)
            && matches!(
                resp.get_str("error"),
                Some("unknown op" | "busy" | "invalid json" | "upgrading")
            ))
}

/// The daemon had no login for a `gh` / `glab` request: count it (issue 341).
fn send_forge_no_login(dir: &Path, req: &Json) {
    let command = match crate::forge::exec::logical_op(req.get_str("op").unwrap_or("")) {
        "gh_read" | "gh_write" => "gh",
        "glab_read" | "glab_write" => "glab",
        _ => return,
    };
    let msg = format!(r#"{{"ev":"forge","command":"{command}","reason":"login"}}"#);
    send_dgram_nonblock(&dir.join("telem.sock"), msg.as_bytes());
}

/// How long a `gh` / `glab` request waits for its reply. Tests of a debug
/// build shorten it; a release build does not read the variable.
pub(crate) fn forge_timeout_ms() -> i32 {
    if cfg!(debug_assertions) {
        if let Some(ms) = std::env::var("RUSH_TEST_RPC_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            return ms;
        }
    }
    35_000
}

/// Added to an error when a write of `gh` / `glab` may have taken effect.
pub(crate) const WRITE_MAY_HAVE_HAPPENED: &str =
    "rush: the write may already have happened; check the result before you retry\n";

/// Dual-transport v1.1 fallback: send JSON request over `<dir>/rpc.fifo` and
/// receive single-line JSON reply via `<dir>/reply-<pid>-<seq>.fifo`.
pub fn rpc_call_fifo(dir: &Path, req: &Json, timeout_ms: i32) -> Result<Json, String> {
    rpc_fifo_attempt(dir, req, timeout_ms, &mut false)
}

fn google_request(req: &Json) -> bool {
    matches!(
        req.get_str("op"),
        Some("gcloud_read" | "gws_read" | "kubectl_read")
    )
}

/// Request and reply FIFOs carry private values. Validate the opened
/// descriptor before writing, including when another process replaced
/// the pathname between the directory check and open.
pub(crate) fn fifo_writer(path: &Path) -> std::io::Result<i32> {
    use std::os::fd::IntoRawFd;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    let fifo = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let m = fifo.metadata()?;
    if !m.file_type().is_fifo() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Ok(fifo.into_raw_fd())
}

fn rpc_fifo_attempt(
    dir: &Path,
    req: &Json,
    timeout_ms: i32,
    sent: &mut bool,
) -> Result<Json, String> {
    let rpc_fifo = dir.join("rpc.fifo");
    if !rpc_fifo.exists() {
        return Err("rpc.fifo not found".into());
    }
    if !trusted_daemon_dir(dir) {
        return Err("untrusted daemon directory".into());
    }
    let pid = unsafe { libc::getpid() } as u32;
    let seq = REPLY_SEQ.fetch_add(1, Ordering::Relaxed);
    let reply_name = format!("reply-{pid}-{seq}.fifo");
    let reply_path = dir.join(&reply_name);
    let reply_c = sys::plain(&reply_path.to_string_lossy());
    if unsafe { libc::mkfifo(reply_c.as_ptr(), 0o600) } != 0 {
        return Err(format!("mkfifo failed: {}", sys::strerror(sys::errno())));
    }
    // Open reply FIFO O_RDONLY | O_NONBLOCK *before* sending request so daemon's O_WRONLY succeeds!
    let rfd = sys::open_plain(
        &reply_path.to_string_lossy(),
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        0,
    );
    if rfd < 0 {
        let e = sys::errno();
        let _ = std::fs::remove_file(&reply_path);
        return Err(format!("open reply fifo failed: {}", sys::strerror(e)));
    }

    // Inject `"reply":"reply-<pid>-<seq>.fifo"` into request JSON object
    let req_with_reply = match req {
        Json::Object(entries) => {
            let mut v = entries.clone();
            v.push(("reply".into(), Json::Str(reply_name)));
            Json::Object(v)
        }
        other => other.clone(),
    };
    let mut payload = req_with_reply.to_json_string();
    payload.push('\n');

    let wfd = match fifo_writer(&rpc_fifo) {
        Ok(fd) => fd,
        Err(e) => {
            sys::close(rfd);
            let _ = std::fs::remove_file(&reply_path);
            return Err(format!("open rpc.fifo failed: {e}"));
        }
    };
    // The shared FIFO must not interleave credentials or request fragments
    // from concurrent clients. Oversize Google requests require the socket.
    let atomic = !google_request(req)
        || payload.len() as i64 <= unsafe { libc::fpathconf(wfd, libc::_PC_PIPE_BUF) } as i64;
    let wrote = atomic && sys::write_all(wfd, payload.as_bytes());
    sys::close(wfd);
    if !wrote {
        sys::close(rfd);
        let _ = std::fs::remove_file(&reply_path);
        return Err("write to rpc.fifo failed".into());
    }

    *sent = true;
    let line = read_line_fifo_poll(rfd, timeout_ms);
    sys::close(rfd);
    let _ = std::fs::remove_file(&reply_path);
    let line = line?;
    if line.is_empty() {
        return Err("empty response from reply fifo".into());
    }
    Json::parse(&line)
}

fn read_line_fifo_poll(fd: i32, timeout_ms: i32) -> Result<String, String> {
    let mut out = Vec::with_capacity(256);
    let mut buf = [0u8; 4096];
    let start_ns = mono_ns();
    let deadline_ns = if timeout_ms > 0 {
        Some(start_ns.saturating_add((timeout_ms as u64).saturating_mul(1_000_000)))
    } else {
        None
    };

    loop {
        let n = sys::read_fd(fd, &mut buf);
        if n > 0 {
            if add_chunk(&mut out, &buf[..n as usize])? {
                break;
            }
            continue;
        }
        if n == 0 && !out.is_empty() {
            break;
        }
        if n < 0 {
            let e = sys::errno();
            if e != libc::EAGAIN && e != libc::EWOULDBLOCK {
                return Err(format!("read reply fifo failed: {}", sys::strerror(e)));
            }
        }
        let wait_ms = if let Some(dl) = deadline_ns {
            let now = mono_ns();
            if now >= dl {
                return Err("rpc.fifo reply timeout".into());
            }
            (((dl - now) / 1_000_000).min(200) as i32).max(1)
        } else {
            200
        };
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let prc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if prc < 0 && sys::errno() != libc::EINTR {
            return Err(format!(
                "poll reply fifo failed: {}",
                sys::strerror(sys::errno())
            ));
        }
        // If n == 0 (no writer yet) and POLLIN isn't set, yield briefly to avoid busy spin
        if n == 0 && (pfd.revents & libc::POLLIN) == 0 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    String::from_utf8(out).map_err(|_| "invalid utf-8 in fifo rpc response".to_string())
}

// ---------------------------------------------------------------------------
// Zero-Blocking Telemetry Client (`telem.sock`)
// ---------------------------------------------------------------------------

pub fn identity() -> Json {
    Json::Object(vec![
        (
            "version".into(),
            Json::Str(env!("CARGO_PKG_VERSION").into()),
        ),
        ("git_sha".into(), Json::Str(env!("RUSH_SHA").into())),
        ("build_id".into(), Json::Str(env!("RUSH_BUILD_ID").into())),
        ("dirty".into(), Json::Bool(env!("RUSH_DIRTY") == "true")),
        ("protocol_version".into(), Json::Int(2)),
        ("state_schema_version".into(), Json::Int(1)),
    ])
}

/// The part that a process has in a tool request of Claude Code. See "Records of one tool
/// request" in docs/daemon.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// Gets the command of the request.
    Request,
    /// The shell that only starts the prefix.
    Outer,
    /// A shim that `RUSH_SHIM_BYPASS=1` tells to step aside.
    Bypass,
}

impl Layer {
    const ALL: [(Layer, &'static str); 3] = [
        (Layer::Request, "request"),
        (Layer::Outer, "outer"),
        (Layer::Bypass, "bypass"),
    ];

    #[cfg(target_os = "macos")]
    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }

    /// Only the daemon reads a layer, and it runs only on macOS.
    #[cfg(target_os = "macos")]
    pub fn from_name(name: &str) -> Option<Layer> {
        Self::ALL.iter().find(|(_, n)| *n == name).map(|(l, _)| *l)
    }
}

/// The process that has a layer, and the index of the layer in its last two bits.
static LAYER: AtomicU64 = AtomicU64::new(0);

pub fn set_layer(layer: Layer) {
    let pid = unsafe { libc::getpid() } as u64;
    LAYER.store(pid << 2 | layer as u64, Ordering::Relaxed);
}

/// The guard stops the command. In the outer shell this is the end of the request: the
/// prefix does not start.
pub fn end_outer() {
    if layer_name(unsafe { libc::getpid() } as u32) == Some("outer") {
        set_layer(Layer::Request);
    }
}

/// `None` in a forked child: its records are not one more request.
fn layer_name(pid: u32) -> Option<&'static str> {
    let v = LAYER.load(Ordering::Relaxed);
    (v >> 2 == u64::from(pid)).then(|| Layer::ALL[(v & 3) as usize].1)
}

pub fn send_telem_start(route: &str, reason: &str, form: &str, exec_handoff: bool) -> u64 {
    let ts = mono_ns();
    let dir = daemon_dir(None);
    let sock_path = dir.join("telem.sock");
    let pid = unsafe { libc::getpid() } as u32;
    let sid = session_id();
    let mut msg = Json::Object(vec![
        ("build".into(), Json::Str(env!("RUSH_BUILD_ID").into())),
        ("ev".into(), Json::Str("start".into())),
        ("pid".into(), Json::Int(pid as i64)),
        ("sid".into(), Json::Str(sid)),
        ("ts".into(), Json::Int(ts as i64)),
        ("route".into(), Json::Str(route.into())),
        ("reason".into(), Json::Str(redact_secrets(reason))),
        ("form".into(), Json::Str(redact_secrets(form))),
        ("exec".into(), Json::Bool(exec_handoff)),
    ]);
    if let (Json::Object(fields), Some(layer)) = (&mut msg, layer_name(pid)) {
        fields.push(("layer".into(), Json::Str(layer.into())));
    }
    let mut wire = msg.to_json_string();
    for key in ["form", "reason", "sid"] {
        if wire.len() < 512 {
            break;
        }
        if let Json::Object(fields) = &mut msg {
            if let Some((_, Json::Str(v))) = fields.iter_mut().find(|(k, _)| k == key) {
                v.truncate(v.floor_char_boundary(v.len().saturating_sub(wire.len() - 511)));
            }
        }
        wire = msg.to_json_string();
    }
    send_dgram_nonblock(&sock_path, wire.as_bytes());
    ts
}

/// Native git left a command to the official git. Both values are names from
/// `git::fallback`.
pub fn send_git_fallback(command: &'static str, reason: &'static str) {
    let msg = format!(r#"{{"ev":"git","command":"{command}","reason":"{reason}"}}"#);
    send_dgram_nonblock(&daemon_dir(None).join("telem.sock"), msg.as_bytes());
}

pub fn send_telem_exec_upgrade(route: &str) {
    let dir = daemon_dir(None);
    let sock_path = dir.join("telem.sock");
    let pid = unsafe { libc::getpid() } as u32;
    let msg = Json::Object(vec![
        ("ev".into(), Json::Str("exec".into())),
        ("pid".into(), Json::Int(pid as i64)),
        ("route".into(), Json::Str(route.into())),
    ]);
    send_dgram_nonblock(&sock_path, msg.to_json_string().as_bytes());
}

pub fn send_telem_end(route: Option<&str>, gate_wait_us: u64, exit_code: i32) {
    let ts = mono_ns();
    let dir = daemon_dir(None);
    let sock_path = dir.join("telem.sock");
    let pid = unsafe { libc::getpid() } as u32;
    let cpu_us = rusage_cpu_us();
    let mut fields = vec![
        ("ev".into(), Json::Str("end".into())),
        ("pid".into(), Json::Int(pid as i64)),
        ("ts".into(), Json::Int(ts as i64)),
        ("cpu_us".into(), Json::Int(cpu_us as i64)),
        ("gate_wait_us".into(), Json::Int(gate_wait_us as i64)),
        ("code".into(), Json::Int(exit_code as i64)),
    ];
    if let Some(r) = route {
        fields.push(("route".into(), Json::Str(r.into())));
    }
    let msg = Json::Object(fields);
    send_dgram_nonblock(&sock_path, msg.to_json_string().as_bytes());
}

fn send_dgram_nonblock(path: &Path, payload: &[u8]) {
    if !path.parent().is_some_and(trusted_daemon_dir) {
        return;
    }
    let mut sent = false;
    if let Ok((addr, len)) = make_sockaddr_un(path) {
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM, 0) };
        if fd >= 0 {
            set_nonblock(fd);
            sys::set_cloexec(fd);
            let n = unsafe {
                libc::sendto(
                    fd,
                    payload.as_ptr() as *const libc::c_void,
                    payload.len(),
                    libc::MSG_DONTWAIT,
                    &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                    len,
                )
            };
            if n >= 0 {
                sent = true;
            }
            sys::close(fd);
        }
    }
    if !sent {
        // Dual-transport v1.1 fallback: write atomic < 512-byte line to `<dir>/telem.fifo`
        if let Some(dir) = path.parent() {
            let fifo_path = dir.join("telem.fifo");
            let fd = sys::open_plain(
                &fifo_path.to_string_lossy(),
                libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
                0,
            );
            if fd >= 0 {
                let mut line = Vec::with_capacity(payload.len() + 1);
                line.extend_from_slice(payload);
                line.push(b'\n');
                // Ensure atomic PIPE_BUF (< 512 bytes) write
                if line.len() <= 512 {
                    let _ = unsafe {
                        libc::write(fd, line.as_ptr() as *const libc::c_void, line.len())
                    };
                }
                sys::close(fd);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Deadlock-Free Concurrency Gate Client (`rpc.sock`)
// ---------------------------------------------------------------------------

/// Return the canonical heavy tool name if `argv` invokes a gated heavy build/test tool.
pub fn classify_heavy_tool(argv: &[String]) -> Option<&'static str> {
    let prog = argv.first()?.rsplit('/').next()?;
    match prog {
        "cargo" => Some("cargo"),
        "rustc" => Some("rustc"),
        "tsc" => Some("tsc"),
        "pytest" => Some("pytest"),
        "xcodebuild" => Some("xcodebuild"),
        "swift" => Some("swift"),
        "go" => {
            let sub = first_subcmd(&argv[1..])?;
            if matches!(sub, "build" | "test") {
                Some("go")
            } else {
                None
            }
        }
        "npm" | "pnpm" | "yarn" | "bun" => {
            let sub = first_subcmd(&argv[1..])?;
            if matches!(sub, "run" | "test" | "build") {
                match prog {
                    "npm" => Some("npm"),
                    "pnpm" => Some("pnpm"),
                    "yarn" => Some("yarn"),
                    _ => Some("bun"),
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

fn first_subcmd(args: &[String]) -> Option<&str> {
    for a in args {
        if !a.starts_with('-') {
            return Some(a.as_str());
        }
    }
    None
}

enum GateTransport {
    Uds(i32),
    Fifo { dir: PathBuf, pid: u32 },
}

/// RAII handle holding a gate slot over either an `FD_CLOEXEC` `rpc.sock`
/// connection or a `kqueue(EVFILT_PROC)`-watched `rpc.fifo` lease.
pub struct GateGuard {
    transport: GateTransport,
    pub wait_us: u64,
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        match &mut self.transport {
            GateTransport::Uds(fd) => {
                if *fd >= 0 {
                    sys::close(*fd);
                    *fd = -1;
                }
            }
            GateTransport::Fifo { dir, pid } => {
                if !trusted_daemon_dir(dir) {
                    return;
                }
                let fifo = dir.join("rpc.fifo");
                let fd = sys::open_plain(
                    &fifo.to_string_lossy(),
                    libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
                    0,
                );
                if fd >= 0 {
                    let msg = format!("{{\"op\":\"gate_release\",\"pid\":{pid}}}\n");
                    let _ =
                        unsafe { libc::write(fd, msg.as_ptr() as *const libc::c_void, msg.len()) };
                    sys::close(fd);
                }
            }
        }
    }
}

/// Acquire a heavy-command concurrency gate slot from `rush --daemon`.
/// Tries `rpc.sock` first, then automatically falls back to `rpc.fifo` (Seatbelt-safe).
/// Fail-open: returns `None` if interactive, already holding a gate (`RUSH_GATE_HELD=1`),
/// or if neither transport is available.
pub fn acquire_gate(tool: &str) -> Option<GateGuard> {
    if (sys::isatty(0) && sys::isatty(1)) || gate_held() {
        return None;
    }
    let dir = daemon_dir(None);
    if !trusted_daemon_dir(&dir) {
        return None;
    }
    across_switch(&dir, || try_gate(tool, &dir))
}

/// Tries `attempt` again for up to 6 s while it fails and a daemon hands over to the next.
/// Only for an attempt that did nothing when it failed.
fn across_switch<T>(dir: &Path, mut attempt: impl FnMut() -> Option<T>) -> Option<T> {
    let start = std::time::Instant::now();
    loop {
        // Read before the attempt too: a switch can end between a refused attempt
        // and the look at the marker, which `activate` has removed by then.
        let switching = upgrade_in_progress(dir);
        let result = attempt();
        if result.is_some()
            || start.elapsed() >= std::time::Duration::from_secs(6)
            || !(switching || upgrade_in_progress(dir))
        {
            return result;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
/// Whether the `upgrading` marker is still valid. A daemon that was killed cannot
/// remove its marker, so the age alone is not enough (docs/daemon.md).
fn upgrade_in_progress(dir: &Path) -> bool {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("upgrading"))
    else {
        return false;
    };
    let Some((true, Ok(age))) = file
        .metadata()
        .ok()
        .and_then(|m| Some((m.is_file(), m.modified().ok()?.elapsed())))
    else {
        return false;
    };
    let mut content = String::new();
    let _ = file.take(32).read_to_string(&mut content);
    if age >= std::time::Duration::from_secs(10) {
        false
    } else if content == MARKER_HANDOFF {
        // No daemon runs between the old one and the candidate.
        age < std::time::Duration::from_secs(2)
    } else if let Some(pid) = content
        .strip_prefix(MARKER_PID)
        .and_then(|p| p.parse::<libc::pid_t>().ok())
        .filter(|&p| p > 0)
    {
        (unsafe { libc::kill(pid, 0) }) == 0 || sys::errno() == libc::EPERM
    } else {
        true
    }
}
/// Content of `upgrading`: the daemon that holds the switch, or the time between two.
pub(crate) const MARKER_PID: &str = "pid ";
pub(crate) const MARKER_HANDOFF: &str = "handoff";
fn try_gate(tool: &str, dir: &Path) -> Option<GateGuard> {
    let pid = unsafe { libc::getpid() } as u32;
    let sid = session_id();
    let req = Json::Object(vec![
        ("op".into(), Json::Str("gate_acquire".into())),
        ("pid".into(), Json::Int(pid as i64)),
        ("session_id".into(), Json::Str(sid)),
        ("tool".into(), Json::Str(tool.into())),
        ("weight".into(), Json::Int(1)),
    ]);

    // 1. Try UDS primary transport
    let sock_path = dir.join("rpc.sock");
    if let Ok(fd) = connect_unix_stream(&sock_path, 0) {
        if !peer_is_self(peer_uid(fd), unsafe { libc::geteuid() }) {
            sys::close(fd);
            return None;
        }
        let mut payload = req.to_json_string();
        payload.push('\n');
        if !sys::write_all(fd, payload.as_bytes()) {
            sys::close(fd);
            return None;
        }
        let Ok(line) = read_line_fd(fd) else {
            sys::close(fd);
            return None;
        };
        let Ok(resp) = Json::parse(&line) else {
            sys::close(fd);
            return None;
        };
        if resp.get_bool("ok") != Some(true) {
            sys::close(fd);
            return None;
        }
        let wait_us = resp.get_u64("wait_us").unwrap_or(0);
        return Some(GateGuard {
            transport: GateTransport::Uds(fd),
            wait_us,
        });
    }

    // 2. Fallback to POSIX FIFO transport (`rpc.fifo`, Seatbelt-safe!)
    let resp = rpc_call_fifo(dir, &req, 0).ok()?;
    if resp.get_bool("ok") != Some(true) {
        return None;
    }
    let wait_us = resp.get_u64("wait_us").unwrap_or(0);
    Some(GateGuard {
        transport: GateTransport::Fifo {
            dir: dir.to_owned(),
            pid,
        },
        wait_us,
    })
}

// ---------------------------------------------------------------------------
// `rush stats` CLI
// ---------------------------------------------------------------------------

include!("history_cli.rs");
/// Where a history query without `--dir` looks for a daemon, in this order.
fn history_folders(own: PathBuf, home: Option<PathBuf>, uid: u32) -> Vec<PathBuf> {
    let mut folders = vec![own];
    if let Some(home) = home.filter(|h| !h.as_os_str().is_empty()) {
        folders.push(home.join("Library/Application Support/rusterm/rush"));
        folders.push(home.join(".rusterm/rush"));
    }
    folders.push(hangar_folder(uid));
    folders
}

/// The folder of a Hangar installation. A debug build lets a test replace it, so
/// that no test can reach the daemon of this user.
fn hangar_folder(uid: u32) -> PathBuf {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("RUSH_TEST_HANGAR_DIR") {
        return dir.into();
    }
    PathBuf::from(format!("/tmp/hangar-rush-{uid}"))
}

/// The first of `folders` whose daemon answers. A crash can leave a socket
/// behind, so the file alone does not show a running daemon.
fn first_running(folders: Vec<PathBuf>) -> Option<PathBuf> {
    let status = Json::Object(vec![("op".into(), Json::Str("status".into()))]);
    folders
        .into_iter()
        .find(|d| trusted_daemon_dir(d) && rpc_call(d, &status, 1000).is_ok())
}

pub fn run_stats_cli(args: &[String]) -> i32 {
    let mut window = None;
    let mut compare = false;
    let mut versions = false;
    let mut clear = false;
    let mut dir_override: Option<String> = None;
    let mut json_mode = false;
    let mut reset = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                if let Some(d) = args.get(i) {
                    dir_override = Some(d.clone());
                } else {
                    sys::err("stats: --dir requires a path");
                    return 2;
                }
            }
            "--since" | "--compare" => {
                if window.is_some() {
                    return 2;
                }
                compare = args[i] == "--compare";
                i += 1;
                let Some(n) = args.get(i).and_then(|s| duration_minutes(s)) else {
                    sys::err("expected 1m..7d");
                    return 2;
                };
                window = Some(n);
            }
            "--since-upgrade" => {
                if window.is_some() {
                    return 2;
                }
                window = Some(0);
            }
            "--by-version" => versions = true,
            "--clear-history" => clear = true,
            "--json" => json_mode = true,
            "--reset" => reset = true,
            "--help" | "-h" => {
                sys::write_all(1, b"usage: rush stats [--dir <path>] [--json] [--reset | --clear-history | --since 30m | --compare 30m | --since-upgrade] [--by-version]\n");
                return 0;
            }
            other => {
                sys::err(&format!("stats: unknown option '{other}'"));
                return 2;
            }
        }
        i += 1;
    }

    let dir = daemon_dir(dir_override.as_deref());
    // Files in a directory that another user can change are not read or removed.
    let trusted = trusted_daemon_dir(&dir);

    if window.is_some() || versions || clear {
        if reset || (clear && (window.is_some() || versions)) {
            return 2;
        }
        let search = !clear
            && dir_override.is_none()
            && std::env::var_os("RUSH_DAEMON_DIR").is_none_or(|v| v.is_empty());
        let found = if search {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let folders = history_folders(dir.clone(), home, unsafe { libc::geteuid() });
            first_running(folders)
        } else {
            None
        };
        return history_cli(
            found.as_deref().unwrap_or(&dir),
            window.unwrap_or(30),
            compare,
            versions,
            clear,
            json_mode,
        );
    }
    if reset && trusted {
        let req = Json::Object(vec![("op".into(), Json::Str("reset_stats".into()))]);
        match rpc_call(&dir, &req, 3000) {
            Ok(reply) if reply.get_bool("ok") == Some(true) => {}
            _ => {
                sys::err("stats: reset requires a running daemon");
                return 1;
            }
        }
    }

    let req = Json::Object(vec![("op".into(), Json::Str("status".into()))]);
    let status = match rpc_call(&dir, &req, 3000) {
        Ok(v) => v,
        Err(_) if !trusted => empty_status_json(),
        Err(_) => {
            // Fall back to <dir>/stats.json if daemon not running
            let stats_path = dir.join("stats.json");
            match std::fs::read_to_string(&stats_path) {
                Ok(text) => match Json::parse(text.trim()) {
                    Ok(v) => v,
                    Err(e) => {
                        sys::err(&format!(
                            "stats: failed to parse {}: {e}",
                            stats_path.display()
                        ));
                        return 1;
                    }
                },
                Err(_) => {
                    // Return empty valid snapshot when neither daemon nor stats.json exists
                    empty_status_json()
                }
            }
        }
    };

    if json_mode {
        let mut s = status.to_json_string();
        s.push('\n');
        sys::write_all(1, s.as_bytes());
        return 0;
    }

    print_human_stats(&status);
    0
}

/// A share, or `N/A` when there was nothing to count.
fn percent_text(j: &Json, key: &str) -> String {
    j.get_f64(key).map_or("N/A".into(), |p| format!("{p:.1}%"))
}

pub fn empty_status_json() -> Json {
    Json::Object(vec![
        ("ok".into(), Json::Bool(true)),
        ("daemon_pid".into(), Json::Int(0)),
        ("uptime_secs".into(), Json::Int(0)),
        ("total_calls".into(), Json::Int(0)),
        ("rush_inproc_calls".into(), Json::Int(0)),
        ("rush_daemon_calls".into(), Json::Int(0)),
        ("rush_ext_calls".into(), Json::Int(0)),
        ("fallback_zsh_calls".into(), Json::Int(0)),
        ("fallback_bash_calls".into(), Json::Int(0)),
        ("fallback_sh_calls".into(), Json::Int(0)),
        ("blocked_calls".into(), Json::Int(0)),
        ("m1_no_shell_pct".into(), Json::Float(0.0)),
        ("m2_inproc_pct".into(), Json::Float(0.0)),
        ("total_cpu_us".into(), Json::Int(0)),
        ("total_wall_us".into(), Json::Int(0)),
        ("estimated_saved_cpu_us".into(), Json::Int(0)),
        ("gate_limit".into(), Json::Int(0)),
        ("gate_active".into(), Json::Int(0)),
        ("gate_queued".into(), Json::Int(0)),
        ("total_gate_wait_us".into(), Json::Int(0)),
        ("sessions".into(), Json::Array(vec![])),
        ("top_forms".into(), Json::Array(vec![])),
        ("top_fallbacks".into(), Json::Array(vec![])),
    ])
}

fn print_human_stats(st: &Json) {
    let mut out = String::new();
    use std::fmt::Write;
    let pid = st.get_u64("daemon_pid").unwrap_or(0);
    let uptime = st.get_u64("uptime_secs").unwrap_or(0);
    let total = st.get_u64("total_calls").unwrap_or(0);
    let inproc = st.get_u64("rush_inproc_calls").unwrap_or(0);
    let daemon = st.get_u64("rush_daemon_calls").unwrap_or(0);
    let ext = st.get_u64("rush_ext_calls").unwrap_or(0);
    let fz = st.get_u64("fallback_zsh_calls").unwrap_or(0);
    let fb = st.get_u64("fallback_bash_calls").unwrap_or(0);
    let fs = st.get_u64("fallback_sh_calls").unwrap_or(0);
    let blocked = st.get_u64("blocked_calls").unwrap_or(0);
    let m1 = st.get_f64("m1_no_shell_pct").unwrap_or(0.0);
    let m2 = st.get_f64("m2_inproc_pct").unwrap_or(0.0);
    let cpu_ms = st.get_u64("total_cpu_us").unwrap_or(0) as f64 / 1000.0;
    let wall_ms = st.get_u64("total_wall_us").unwrap_or(0) as f64 / 1000.0;
    let saved_ms = st.get_u64("estimated_saved_cpu_us").unwrap_or(0) as f64 / 1000.0;
    let glim = st.get_u64("gate_limit").unwrap_or(0);
    let gact = st.get_u64("gate_active").unwrap_or(0);
    let gq = st.get_u64("gate_queued").unwrap_or(0);
    let gwait_ms = st.get_u64("total_gate_wait_us").unwrap_or(0) as f64 / 1000.0;

    let _ = writeln!(out, "rush daemon: pid={pid} uptime={uptime}s");
    let _ = writeln!(
        out,
        "calls: total={total} inproc={inproc} daemon={daemon} ext={ext} fallback=(zsh:{fz} bash:{fb} sh:{fs}) blocked={blocked}"
    );
    let _ = writeln!(out, "rates: M1(no-shell)={m1:.1}%  M2(in-proc)={m2:.1}%");
    if let Some(r) = st.get("requests") {
        let n = |key: &str| r.get_u64(key).unwrap_or(0);
        let _ = writeln!(
            out,
            "requests: total={} inproc={} daemon={} ext={} fallback={} blocked={}  M1(no-shell)={}  M2(in-proc)={}  outer={} bypass={}",
            n("total"), n("rush_inproc"), n("rush_daemon"), n("rush_ext"), n("fallback"),
            n("blocked"), percent_text(r, "m1"), percent_text(r, "m2"), n("outer"), n("bypass")
        );
    } else {
        out.push_str("requests: N/A\n");
    }
    let _ = writeln!(
        out,
        "time:  cpu={cpu_ms:.1}ms  wall={wall_ms:.1}ms  est_saved_cpu={saved_ms:.1}ms"
    );
    let _ = writeln!(
        out,
        "gate:  active={gact}/{glim}  queued={gq}  total_wait={gwait_ms:.1}ms"
    );

    if let Some(forms) = st.get("top_forms").and_then(|v| v.as_array()) {
        if !forms.is_empty() {
            let _ = writeln!(out, "\ntop forms:");
            for f in forms.iter().take(10) {
                let form = f.get_str("form").unwrap_or("");
                let count = f.get_u64("count").unwrap_or(0);
                let route = f.get_str("route").unwrap_or("");
                let w_ms = f.get_u64("total_wall_us").unwrap_or(0) as f64 / 1000.0;
                let _ = writeln!(out, "  {count:>6}  {route:<13}  {w_ms:>8.1}ms  {form}");
            }
        }
    }

    if let Some(fbs) = st.get("top_fallbacks").and_then(|v| v.as_array()) {
        if !fbs.is_empty() {
            let _ = writeln!(out, "\ntop fallbacks:");
            for fb in fbs.iter().take(10) {
                let reason = fb.get_str("reason").unwrap_or("");
                let count = fb.get_u64("count").unwrap_or(0);
                let _ = writeln!(out, "  {count:>6}  {reason}");
            }
        }
    }

    for (field, title) in [
        ("git_fallbacks", "native git left to git"),
        ("forge_fallbacks", "gh / glab left to the original"),
    ] {
        let Some(list) = st.get(field).and_then(|v| v.as_array()) else {
            continue;
        };
        if !list.is_empty() {
            let _ = writeln!(out, "\n{title}:");
            for f in list {
                let count = f.get_u64("count").unwrap_or(0);
                let command = f.get_str("command").unwrap_or("");
                let reason = f.get_str("reason").unwrap_or("");
                let _ = writeln!(out, "  {count:>6}  {command:<13}  {reason}");
            }
        }
    }

    if let Some(sessions) = st.get("sessions").and_then(|v| v.as_array()) {
        if !sessions.is_empty() {
            let _ = writeln!(out, "\nsessions:");
            for s in sessions {
                let id = s.get_str("id").unwrap_or("");
                let active = s.get_u64("active_cmds").unwrap_or(0);
                let calls = s.get_u64("total_calls").unwrap_or(0);
                let dbg = s.get_bool("debug_trace").unwrap_or(false);
                let _ = writeln!(
                    out,
                    "  id={id}  calls={calls}  active={active}  debug={dbg}"
                );
            }
        }
    }

    sys::write_all(1, out.as_bytes());
}

/// Helper to build a JSON object from a `HashMap<String, Json>` with sorted keys.
#[allow(dead_code)]
pub fn map_to_json(m: HashMap<String, Json>) -> Json {
    let mut entries: Vec<(String, Json)> = m.into_iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Json::Object(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    /// The program has `SIGPIPE` at its default. A daemon that stops can close a socket
    /// before the request is written, and the write must fail instead (#352).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_write_to_a_daemon_that_closed_raises_no_signal() {
        let dir = temp_dir("nosigpipe");
        let path = dir.join("s");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let fd = connect_unix_stream(&path, 0).unwrap();
        let mut on: libc::c_int = 0;
        let mut len = std::mem::size_of_val(&on) as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&mut on as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        sys::close(fd);
        drop(listener);
        let _ = std::fs::remove_dir_all(dir);
        assert!(rc == 0 && on != 0, "SO_NOSIGPIPE is not set");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("rush-unit-ipc-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn json_parse_serialize_accessors_and_errors() {
        let s = r#"{"n":null,"b":true,"f":false,"i":-42,"fl":3.5,"sci":1.5e+2,"neg":-2E-1,"big":999999999999999999999999,"str":"\"\\/\b\f\n\r\t\u0041\uD83D\uDE00é","arr":[1,[]],"empty":{}}"#;
        let v = Json::parse(s).unwrap();
        assert!(v.as_object().is_some());
        assert!(v.as_str().is_none());
        assert!(v.as_bool().is_none());
        assert!(v.as_i64().is_none());
        assert!(v.as_u64().is_none());
        assert!(v.as_f64().is_none());
        assert!(v.as_array().is_none());
        assert!(Json::Null.get("x").is_none());

        assert_eq!(v.get_bool("b"), Some(true));
        assert_eq!(v.get_bool("f"), Some(false));
        assert_eq!(v.get_i64("i"), Some(-42));
        assert_eq!(v.get_u64("i"), None);
        assert_eq!(v.get_i64("fl"), Some(3));
        assert_eq!(v.get_u64("fl"), Some(3));
        assert_eq!(v.get_f64("fl"), Some(3.5));
        assert_eq!(v.get_f64("i"), Some(-42.0));
        assert_eq!(v.get_f64("sci"), Some(150.0));
        assert!(v.get_f64("big").unwrap() > 1e20);
        let decoded = v.get_str("str").unwrap();
        assert!(decoded.contains("A😀é"));
        assert_eq!(v.get("arr").unwrap().as_array().unwrap().len(), 2);

        // Round-trip + control-char escaping + non-finite float
        let mut special = String::new();
        write_json_str("\x01\x08\x0c\n\r\t\"\\", &mut special);
        assert_eq!(special, "\"\\u0001\\b\\f\\n\\r\\t\\\"\\\\\"");
        assert_eq!(Json::Float(f64::NAN).to_json_string(), "0.0");
        assert_eq!(Json::Float(f64::INFINITY).to_json_string(), "0.0");
        assert!(Json::parse(&v.to_json_string()).is_ok());

        let mut hm = HashMap::new();
        hm.insert("b".into(), Json::Int(2));
        hm.insert("a".into(), Json::Int(1));
        assert_eq!(map_to_json(hm).to_json_string(), r#"{"a":1,"b":2}"#);

        // Parse error branches
        assert!(Json::parse("").is_err());
        assert!(Json::parse("1 2").is_err());
        assert!(Json::parse("?").is_err());
        assert!(Json::parse("nulx").is_err());
        assert!(Json::parse(r#""unterminated"#).is_err());
        assert!(Json::parse(r#""\"#).is_err());
        assert!(Json::parse(r#""\x""#).is_err());
        assert!(Json::parse(r#""\u12""#).is_err());
        assert!(Json::parse(r#""\uzzzz""#).is_err());
        assert!(Json::parse("-").is_err());
        assert!(Json::parse("[1 2]").is_err());
        assert!(Json::parse("{1:2}").is_err());
        assert!(Json::parse(r#"{"a" 1}"#).is_err());
        assert!(Json::parse(r#"{"a":1 "b":2}"#).is_err());
        let deep = format!("{}{}", "[".repeat(70), "]".repeat(70));
        assert!(Json::parse(&deep).is_err());
    }

    #[test]
    fn api_json_preserves_unicode_and_rejects_lossy_numbers() {
        let raw = "中文試算表🙂".repeat(100_000);
        let encoded =
            format!(r#"{{"data":"{raw}\n\uD83D\uDE00", "amount":0.125,"id":9007199254740993}}"#);
        let parsed = Json::parse_exact(&encoded).unwrap();
        let data = parsed.get_str("data").unwrap();
        assert!(data.starts_with(&raw));
        assert!(data.ends_with("\n😀"));
        assert_eq!(parsed.get_i64("id"), Some(9_007_199_254_740_993));
        assert_eq!(parsed.get_f64("amount"), Some(0.125));
        assert_eq!(Json::parse_exact(&parsed.to_json_string()).unwrap(), parsed);
        for invalid in [
            r#""\uDE00""#,
            r#""\uD83D""#,
            r#""\uD83D\u0041""#,
            r#"{"a":1,"\u0061":2}"#,
            r#"{"a":{"a":1,"a":2}}"#,
            "\"line\nbreak\"",
            "0001",
            "18446744073709551616",
            "-9223372036854775809",
            "1.0",
            "1.234567890123456789",
            "1e20",
            "1e9999",
            "1e-500",
            "-0",
            "-.2",
        ] {
            assert!(Json::parse_exact(invalid).is_err(), "{invalid}");
        }
        // Ordinary IPC stats still accept numbers that require f64.
        assert_eq!(Json::parse("1.0").unwrap().as_f64(), Some(1.0));
    }

    #[test]
    fn redaction_classification_and_socket_helpers() {
        let red = redact_secrets(
            "TOKEN=abc123 Bearer eyJ.tok ghp_secret123 github_pat_xyz glpat-999 ya29.oauth café",
        );
        assert!(red.contains("TOKEN=[REDACTED]"));
        assert!(red.contains("Bearer [REDACTED]"));
        assert!(!red.contains("ghp_"));
        assert!(!red.contains("github_pat_"));
        assert!(!red.contains("glpat-"));
        assert!(!red.contains("ya29."));
        assert!(red.contains("café"));

        // Heavy tool classification
        let sv = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            classify_heavy_tool(&sv(&["/usr/bin/cargo", "test"])),
            Some("cargo")
        );
        assert_eq!(classify_heavy_tool(&sv(&["rustc"])), Some("rustc"));
        assert_eq!(classify_heavy_tool(&sv(&["tsc"])), Some("tsc"));
        assert_eq!(classify_heavy_tool(&sv(&["pytest"])), Some("pytest"));
        assert_eq!(
            classify_heavy_tool(&sv(&["xcodebuild"])),
            Some("xcodebuild")
        );
        assert_eq!(classify_heavy_tool(&sv(&["swift", "build"])), Some("swift"));
        assert_eq!(classify_heavy_tool(&sv(&["go", "-v", "test"])), Some("go"));
        assert_eq!(classify_heavy_tool(&sv(&["go", "build"])), Some("go"));
        assert_eq!(classify_heavy_tool(&sv(&["go", "version"])), None);
        assert_eq!(classify_heavy_tool(&sv(&["go", "-v"])), None);
        assert_eq!(
            classify_heavy_tool(&sv(&["npm", "run", "build"])),
            Some("npm")
        );
        assert_eq!(classify_heavy_tool(&sv(&["pnpm", "test"])), Some("pnpm"));
        assert_eq!(classify_heavy_tool(&sv(&["yarn", "build"])), Some("yarn"));
        assert_eq!(classify_heavy_tool(&sv(&["bun", "test"])), Some("bun"));
        assert_eq!(classify_heavy_tool(&sv(&["npm", "install"])), None);
        assert_eq!(classify_heavy_tool(&sv(&["echo", "hi"])), None);
        assert_eq!(classify_heavy_tool(&[]), None);

        // Env/time/sockaddr helpers
        assert_eq!(
            daemon_dir(Some("/tmp/custom")),
            PathBuf::from("/tmp/custom")
        );
        assert!(!daemon_dir(Some("")).as_os_str().is_empty());
        assert!(!session_id().is_empty());
        let _ = gate_held();
        assert!(mono_ns() > 0);
        let _ = rusage_cpu_us();

        assert!(make_sockaddr_un(Path::new("/tmp/ok.sock")).is_ok());
        let long = "/tmp/".to_string() + &"a".repeat(200);
        assert!(make_sockaddr_un(Path::new(&long)).is_err());
        assert!(connect_unix_stream(Path::new("/tmp/no-such-rush-sock.sock"), 50).is_err());

        // `read_line_fd` over a pipe: newline, EOF without newline, bad UTF-8, bad fd
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        sys::write_all(fds[1], b"hello\nrest");
        sys::close(fds[1]);
        assert_eq!(read_line_fd(fds[0]).unwrap(), "hello");
        sys::close(fds[0]);

        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        sys::write_all(fds[1], b"no-newline");
        sys::close(fds[1]);
        assert_eq!(read_line_fd(fds[0]).unwrap(), "no-newline");
        sys::close(fds[0]);

        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        sys::write_all(fds[1], &[0xff, 0xfe, b'\n']);
        sys::close(fds[1]);
        assert!(read_line_fd(fds[0]).is_err());
        sys::close(fds[0]);

        assert!(read_line_fd(-1).is_err());
    }

    #[test]
    fn rpc_response_limits_include_the_final_chunk() {
        let mut exact = vec![b'x'; RPC_LIMIT - 2];
        assert_eq!(add_chunk(&mut exact, b"xy\nignored"), Ok(true));
        assert_eq!(exact.len(), RPC_LIMIT);
        assert!(add_chunk(&mut exact, b"x\n").is_err());
        assert!(add_chunk(&mut exact, b"z").is_err());
        assert_eq!(add_chunk(&mut exact, b"\n"), Ok(true));
        assert!(read_line_fifo_poll(-1, 10)
            .unwrap_err()
            .contains("read reply fifo failed"));
        assert!(make_sockaddr_un(Path::new(&"x".repeat(512))).is_err());
        assert!(make_sockaddr_un(Path::new("invalid\0socket")).is_err());
        use std::os::unix::ffi::OsStrExt;
        assert!(make_sockaddr_un(Path::new(std::ffi::OsStr::from_bytes(b"\xff"))).is_err());
    }

    #[test]
    fn fifo_never_interleaves_google_requests_and_marks_sent_calls() {
        let dir = std::env::temp_dir().join(format!("rush-022-fifo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rpc.fifo");
        let p = path.to_str().unwrap();
        assert_eq!(unsafe { libc::mkfifo(sys::cstr(p).as_ptr(), 0o600) }, 0);
        let r = sys::open(p, libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC, 0);
        assert!(r >= 0);
        let limit = unsafe { libc::fpathconf(r, libc::_PC_PIPE_BUF) };
        assert!(limit > 0 && limit < 1_000_000);
        let mut sent = false;
        for op in ["gcloud_read", "kubectl_read", "gws_read"] {
            let req = Json::Object(vec![
                ("op".into(), Json::Str(op.into())),
                ("params".into(), Json::Str("x".repeat(limit as usize))),
            ]);
            assert!(rpc_attempt(&dir, &req, 10, &mut sent).is_err());
            assert!(!sent);
            assert!(sys::read_fd(r, &mut [0u8; 8]) <= 0);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        let req = Json::parse(r#"{"op":"gws_read","method":"drive.files.list"}"#).unwrap();
        let err = rpc_attempt(&dir, &req, 25, &mut sent).unwrap_err();
        assert!(sent);
        assert!(err.contains("timeout"));
        let raw = read_line_fd(r).unwrap();
        assert!(raw.contains("drive.files.list") && raw.contains(".fifo"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        sys::close(r);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn credential_requests_never_write_to_regular_files_or_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = temp_dir("022-private-fifo");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("rpc.fifo");
        let req = Json::parse(r#"{"op":"kubectl_read","token":"sensitive"}"#).unwrap();
        let check = || {
            let mut sent = true;
            let err = rpc_attempt(&dir, &req, 50, &mut sent).unwrap_err();
            assert!(!sent, "{err}");
            assert_eq!(std::fs::read(&path).unwrap(), b"unchanged");
        };
        std::fs::write(&path, "unchanged").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        check();
        let dest = dir.join("untouched");
        std::fs::rename(&path, &dest).unwrap();
        symlink(&dest, &path).unwrap();
        check();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        check();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_lookup_order_and_name_selection() {
        let folders = history_folders(PathBuf::from("/own"), Some("/h".into()), 501);
        assert_eq!(
            folders,
            [
                "/own",
                "/h/Library/Application Support/rusterm/rush",
                "/h/.rusterm/rush",
                "/tmp/hangar-rush-501"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(history_folders("/own".into(), None, 7).len(), 2);
        assert_eq!(first_running(vec!["/nonexistent-rush".into()]), None);
        assert_eq!(host_names(|_| true).session, RUSTERM.session);
        assert_eq!(host_names(|n| n != RUSTERM.socket).session, HANGAR.session);
    }

    #[test]
    fn fifo_rpc_gate_telem_and_stats_cli() {
        let dir = temp_dir("fifo");
        let dir_s = dir.to_string_lossy().into_owned();

        // `rpc_call` when neither sock nor fifo exists -> Err
        assert!(rpc_call(&dir, &Json::Object(vec![]), 50).is_err());

        // `read_line_fifo_poll`: normal line, EOF with partial data, timeout
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        set_nonblock(fds[0]);
        sys::write_all(fds[1], b"{\"ok\":true}\n");
        sys::close(fds[1]);
        assert_eq!(read_line_fifo_poll(fds[0], 200).unwrap(), "{\"ok\":true}");
        sys::close(fds[0]);

        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        set_nonblock(fds[0]);
        sys::write_all(fds[1], b"partial");
        sys::close(fds[1]);
        assert_eq!(read_line_fifo_poll(fds[0], 200).unwrap(), "partial");
        sys::close(fds[0]);

        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        set_nonblock(fds[0]);
        assert!(read_line_fifo_poll(fds[0], 25).is_err());
        sys::close(fds[0]);
        sys::close(fds[1]);

        // `rpc_call_fifo` with no reader on rpc.fifo -> ENXIO error
        let rpc_fifo = dir.join("rpc.fifo");
        let c = sys::cstr(&rpc_fifo.to_string_lossy());
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(rpc_call_fifo(
            &dir,
            &Json::Object(vec![("op".into(), Json::Str("status".into()))]),
            50
        )
        .is_err());

        // `rpc_call_fifo` round-trip with background responder thread
        let rfd = sys::open(
            &rpc_fifo.to_string_lossy(),
            libc::O_RDWR | libc::O_CLOEXEC,
            0,
        );
        assert!(rfd >= 0);
        let dir_clone = dir.clone();
        let responder = std::thread::spawn(move || {
            let line = read_line_fd(rfd).unwrap();
            let req = Json::parse(&line).unwrap();
            let reply = req.get_str("reply").unwrap();
            let wfd = sys::open(
                &dir_clone.join(reply).to_string_lossy(),
                libc::O_WRONLY | libc::O_CLOEXEC,
                0,
            );
            sys::write_all(wfd, b"{\"ok\":true,\"val\":42}\n");
            sys::close(wfd);
            sys::close(rfd);
        });
        let resp = rpc_call(
            &dir,
            &Json::Object(vec![("op".into(), Json::Str("ping".into()))]),
            1000,
        )
        .unwrap();
        assert_eq!(resp.get_u64("val"), Some(42));
        responder.join().unwrap();

        // `GateGuard` Drop on both Uds and Fifo transports
        let mut sp = [0i32; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sp.as_mut_ptr()) },
            0
        );
        {
            let _g1 = GateGuard {
                transport: GateTransport::Uds(sp[0]),
                wait_us: 0,
            };
            let _g2 = GateGuard {
                transport: GateTransport::Fifo {
                    dir: dir.clone(),
                    pid: 123,
                },
                wait_us: 0,
            };
        }
        sys::close(sp[1]);

        // `send_dgram_nonblock` fallback to `telem.fifo`
        let tfifo = dir.join("telem.fifo");
        let tc = sys::cstr(&tfifo.to_string_lossy());
        assert_eq!(unsafe { libc::mkfifo(tc.as_ptr(), 0o600) }, 0);
        let trfd = sys::open(&tfifo.to_string_lossy(), libc::O_RDWR | libc::O_CLOEXEC, 0);
        send_dgram_nonblock(&dir.join("telem.sock"), b"{\"ev\":\"end\"}");
        assert_eq!(read_line_fd(trfd).unwrap(), "{\"ev\":\"end\"}");
        sys::close(trfd);

        // `run_stats_cli`: help, errors, empty fallback, reset, stats.json parse & human print with populated arrays, corrupt stats.json
        assert_eq!(run_stats_cli(&["--help".into()]), 0);
        assert_eq!(run_stats_cli(&["--dir".into()]), 2);
        assert_eq!(run_stats_cli(&["--bogus".into()]), 2);
        // An offline reset cannot clear the persistent daemon checkpoint.
        // Never unlink its last readable snapshot or report a false success.
        let snapshot = dir.join("stats.json");
        std::fs::write(&snapshot, r#"{"total_calls":42}"#).unwrap();
        assert_eq!(
            run_stats_cli(&[
                "--dir".into(),
                dir_s.clone(),
                "--json".into(),
                "--reset".into()
            ]),
            1
        );
        assert_eq!(
            std::fs::read_to_string(&snapshot).unwrap(),
            r#"{"total_calls":42}"#
        );
        let rich = Json::Object(vec![
            ("ok".into(), Json::Bool(true)),
            ("daemon_pid".into(), Json::Int(99)),
            ("uptime_secs".into(), Json::Int(12)),
            ("total_calls".into(), Json::Int(5)),
            ("rush_inproc_calls".into(), Json::Int(4)),
            ("fallback_zsh_calls".into(), Json::Int(1)),
            ("m1_no_shell_pct".into(), Json::Float(80.0)),
            ("m2_inproc_pct".into(), Json::Float(80.0)),
            (
                "top_forms".into(),
                Json::Array(vec![Json::Object(vec![
                    ("form".into(), Json::Str("git status".into())),
                    ("count".into(), Json::Int(4)),
                    ("route".into(), Json::Str("rush_inproc".into())),
                    ("total_wall_us".into(), Json::Int(2000)),
                ])]),
            ),
            (
                "top_fallbacks".into(),
                Json::Array(vec![Json::Object(vec![
                    ("reason".into(), Json::Str("zsh_glob".into())),
                    ("count".into(), Json::Int(1)),
                ])]),
            ),
            (
                "sessions".into(),
                Json::Array(vec![Json::Object(vec![
                    ("id".into(), Json::Str("s1".into())),
                    ("active_cmds".into(), Json::Int(0)),
                    ("total_calls".into(), Json::Int(5)),
                    ("debug_trace".into(), Json::Bool(true)),
                ])]),
            ),
        ]);
        std::fs::write(dir.join("stats.json"), rich.to_json_string()).unwrap();
        assert_eq!(run_stats_cli(&["--dir".into(), dir_s.clone()]), 0);
        // Wave U: `print_human_stats` with empty top_forms / top_fallbacks / sessions arrays
        let empty_stats = Json::Object(vec![
            ("ok".into(), Json::Bool(true)),
            ("daemon_pid".into(), Json::Int(1)),
            ("uptime_secs".into(), Json::Int(0)),
            ("total_calls".into(), Json::Int(0)),
            ("top_forms".into(), Json::Array(vec![])),
            ("top_fallbacks".into(), Json::Array(vec![])),
            ("sessions".into(), Json::Array(vec![])),
        ]);
        std::fs::write(dir.join("stats.json"), empty_stats.to_json_string()).unwrap();
        assert_eq!(run_stats_cli(&["--dir".into(), dir_s.clone()]), 0);

        std::fs::write(dir.join("stats.json"), "{corrupt").unwrap();
        assert_eq!(run_stats_cli(&["--dir".into(), dir_s]), 1);

        // Wave P: `rpc_call` over live Unix stream socket (valid JSON & empty EOF) + `rpc_call_fifo` non-object req
        let sock_dir = PathBuf::from(format!("/tmp/ru-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sock_dir);
        std::fs::create_dir_all(&sock_dir).unwrap();
        let sp = sock_dir.join("rpc.sock");
        if let Ok(listener) = std::os::unix::net::UnixListener::bind(&sp) {
            let _ = listener.set_nonblocking(true);
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_c = stop.clone();
            let srv = std::thread::spawn(move || {
                use std::io::{BufRead, BufReader, Write};
                let mut served = 0u8;
                while served < 2 && !stop_c.load(std::sync::atomic::Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            if served == 0 {
                                let mut line = String::new();
                                let _ = BufReader::new(&stream).read_line(&mut line);
                                let _ = stream.write_all(b"{\"ok\":true,\"echo\":1}\n");
                            }
                            served += 1;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            let r1 = rpc_call(
                &sock_dir,
                &Json::Object(vec![("op".into(), Json::Str("ping".into()))]),
                1000,
            );
            if r1.is_ok() {
                let r2 = rpc_call(
                    &sock_dir,
                    &Json::Object(vec![("op".into(), Json::Str("ping".into()))]),
                    1000,
                );
                assert!(r2.is_err());
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = srv.join();
        }
        // `rpc_call_fifo` with non-object request (`Json::Null`) and unreachable/unopened rpc.fifo
        let fdir = sock_dir.join("fifo_err");
        std::fs::create_dir_all(&fdir).unwrap();
        let rf = fdir.join("rpc.fifo");
        let rfc = sys::cstr(&rf.to_string_lossy());
        assert_eq!(unsafe { libc::mkfifo(rfc.as_ptr(), 0o600) }, 0);
        assert!(rpc_call_fifo(&fdir, &Json::Null, 50).is_err());
        let _ = std::fs::remove_dir_all(&sock_dir);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redaction_covers_every_github_token_prefix() {
        let red = redact_secrets("a gho_AAA1 b ghu_BBB2 c ghs_CCC3 d ghr_DDD4 e");
        for leak in [
            "gho_", "ghu_", "ghs_", "ghr_", "AAA1", "BBB2", "CCC3", "DDD4",
        ] {
            assert!(!red.contains(leak), "{leak} in {red}");
        }
        assert!(red.starts_with("a [REDACTED] b"), "{red}");
        assert!(red.ends_with(" e"), "{red}");
        // Words that only look like a prefix stay.
        assert_eq!(redact_secrets("ghost gh_x"), "ghost gh_x");
    }

    #[test]
    fn telemetry_skips_a_directory_that_other_users_can_change() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixDatagram;
        let dir = PathBuf::from(format!("/tmp/rui-{}-tl", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let sock = dir.join("telem.sock");
        let rx = UnixDatagram::bind(&sock).unwrap();
        rx.set_nonblocking(true).unwrap();
        let mut buf = [0u8; 512];

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        send_dgram_nonblock(&sock, b"{\"ev\":\"end\"}");
        assert!(rx.recv(&mut buf).is_err(), "sent to a shared directory");

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        send_dgram_nonblock(&sock, b"{\"ev\":\"end\"}");
        assert!(rx.recv(&mut buf).is_ok(), "private directory must work");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rpc_skips_a_directory_that_other_users_can_change() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        let dir = PathBuf::from(format!("/tmp/rui-{}-rp", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let listener = UnixListener::bind(dir.join("rpc.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        for op in ["gh_read", "gh_write", "glab_read", "status", "gate_acquire"] {
            let req = Json::Object(vec![("op".into(), Json::Str(op.into()))]);
            let d = dir.clone();
            let r = req.clone();
            let call = std::thread::spawn(move || {
                let mut sent = true;
                let res = rpc_attempt(&d, &r, 50, &mut sent);
                (res.is_err(), sent)
            });
            std::thread::sleep(std::time::Duration::from_millis(200));
            // Closing an accepted connection also ends a client that waits.
            let connected = listener.accept().is_ok();
            let (failed, sent) = call.join().unwrap();
            assert!(!connected, "{op} connected");
            assert!(failed && !sent, "{op}");
        }
        // A request FIFO in the same directory is not used either.
        let fifo = sys::cstr(&dir.join("rpc.fifo").to_string_lossy());
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let err = rpc_call_fifo(&dir, &Json::Object(vec![]), 50).unwrap_err();
        assert!(err.contains("untrusted"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_peer_and_directory_owner_must_be_this_user() {
        // Another user cannot be created in a test; check the decisions.
        assert!(private_dir_meta(true, 501, 0o40700, 501));
        assert!(private_dir_meta(true, 501, 0o40755, 501));
        assert!(!private_dir_meta(true, 502, 0o40700, 501));
        assert!(!private_dir_meta(true, 501, 0o40770, 501));
        assert!(!private_dir_meta(true, 501, 0o40777, 501));
        assert!(!private_dir_meta(false, 501, 0o120700, 501));
        assert!(peer_is_self(Some(501), 501));
        assert!(!peer_is_self(Some(0), 501));
        assert!(!peer_is_self(None, 501));
        assert!(!trusted_daemon_dir(Path::new("/nonexistent/rush-dir")));

        let mut fds = [0i32; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        assert_eq!(peer_uid(fds[0]), Some(unsafe { libc::geteuid() }));
        sys::close(fds[0]);
        sys::close(fds[1]);
        assert_eq!(peer_uid(-1), None);
    }
}
