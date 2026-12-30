//! Link headers shared by the two forge API readers.

use crate::curl_ffi::same_origin;

/// The original `api` commands append ordinary relative links to their API
/// base, including its path prefix. Absolute links keep the existing policy.
/// A relative continuation is safe only before any foreign redirect hop.
pub(crate) fn api_next_url(next: &str, api_base: &str, relative_allowed: bool) -> Option<String> {
    if same_origin(next, api_base) {
        return Some(next.to_owned());
    }
    if !relative_allowed
        || !ordinary_relative(next)
        || api_base.contains(['?', '#', '\\'])
        || api_base
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let url = format!(
        "{}/{}",
        api_base.trim_end_matches('/'),
        next.strip_prefix('/').unwrap_or(next)
    );
    same_origin(&url, api_base).then_some(url)
}

fn ordinary_relative(uri: &str) -> bool {
    let path = uri.split_once('?').map_or(uri, |(p, _)| p);
    let first_segment = path.split('/').next().unwrap_or("");
    !uri.is_empty()
        && !path.starts_with("//")
        && !first_segment.contains(':')
        && !escaped(first_segment, b"3a")
        && !escaped(path, b"2f")
        && !escaped(path, b"5c")
        && !path.split('/').any(dot_segment)
        && valid_uri_bytes(uri)
}

fn escaped(s: &str, hex: &[u8; 2]) -> bool {
    s.as_bytes()
        .windows(3)
        .any(|w| w[0] == b'%' && w[1..].eq_ignore_ascii_case(hex))
}

fn dot_segment(s: &str) -> bool {
    [".", "..", "%2e", "%2e%2e", ".%2e", "%2e."]
        .iter()
        .any(|dot| s.eq_ignore_ascii_case(dot))
}

/// Preserve encoded bytes and query punctuation. Reject malformed escapes,
/// fragments, whitespace and characters outside path/query URI syntax.
fn valid_uri_bytes(uri: &str) -> bool {
    let mut bytes = uri.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            if !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
            {
                return false;
            }
        } else if !b.is_ascii_alphanumeric() && !b"-._~!$&'()*+,;=:@/?".contains(&b) {
            return false;
        }
    }
    true
}

/// Keep the next URI exactly as received. An invalid or ambiguous Link header
/// means that the reader cannot be sure it has the final page.
pub(crate) fn next_link(headers: &[(String, String)]) -> Result<Option<&str>, ()> {
    let mut next = None;
    for (_, header) in headers.iter().filter(|(name, _)| name == "link") {
        let mut rest = header.as_str();
        loop {
            // HTTP lists may have empty members between delimiters.
            rest = rest.trim_start_matches([' ', '\t', ',']);
            if rest.is_empty() {
                break;
            }
            let (candidate, tail) = link_value(rest)?;
            if let Some(uri) = candidate {
                if next.is_some_and(|previous| previous != uri) {
                    return Err(());
                }
                next = Some(uri);
            }
            rest = tail;
        }
    }
    Ok(next)
}

/// One URI reference followed by its parameters. A comma ends the value only
/// outside the angle brackets and outside a quoted parameter value.
fn link_value(input: &str) -> Result<(Option<&str>, &str), ()> {
    let (uri, mut rest) = input
        .strip_prefix('<')
        .ok_or(())?
        .split_once('>')
        .ok_or(())?;
    if uri.is_empty()
        || uri
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '<' | '"'))
    {
        return Err(());
    }
    let mut relation = None;
    let mut is_next = false;
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        if rest.is_empty() {
            return Ok((is_next.then_some(uri), rest));
        }
        if let Some(tail) = rest.strip_prefix(',') {
            return Ok((is_next.then_some(uri), tail));
        }
        let param = rest
            .strip_prefix(';')
            .ok_or(())?
            .trim_start_matches([' ', '\t']);
        let (name, tail) = token(param);
        if name.is_empty() {
            return Err(());
        }
        rest = tail.trim_start_matches([' ', '\t']);
        if let Some(raw) = rest.strip_prefix('=') {
            let (value, after) = parameter_value(raw.trim_start_matches([' ', '\t']))?;
            if name == "rel" {
                if relation.is_some_and(|previous| previous != value) {
                    return Err(());
                }
                if relation.is_none() {
                    relation = Some(value);
                    // Keep the relation syntax the forge readers already support.
                    is_next = tail.starts_with('=') && raw.starts_with('"') && value == "\"next\"";
                }
            }
            rest = after;
        } else if name == "rel" {
            return Err(());
        }
    }
}

fn token(input: &str) -> (&str, &str) {
    let end = input
        .find(|ch: char| !ch.is_ascii_alphanumeric() && !"!#$%&'*+-.^_`|~".contains(ch))
        .unwrap_or(input.len());
    input.split_at(end)
}

fn parameter_value(input: &str) -> Result<(&str, &str), ()> {
    if let Some(quoted) = input.strip_prefix('"') {
        let mut escaped = false;
        for (index, ch) in quoted.char_indices() {
            if ch.is_control() && ch != '\t' {
                return Err(());
            }
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return Ok(input.split_at(index + 2));
            }
        }
        return Err(());
    }
    let (value, rest) = token(input);
    if value.is_empty() {
        return Err(());
    }
    Ok((value, rest))
}
