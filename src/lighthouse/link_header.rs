//! The `Link` header of a response (027 section 7.5).
//!
//! Ported from http-link-header 1.1.4 (`lib/link.js`), MIT, Copyright (c) 2016-2026 Jonas
//! Hermsmeier, and contributors; rewritten in Rust for rush. Its errors are part of the report, so they are the same.

use super::js;
use crate::ipc::Json;

type Attributes = Vec<(String, Json)>;

/// The links of a header, each with its attributes, or why it is not one. An attribute that
/// came more than once is a list; one whose name ends in `*` is an object.
pub(super) fn parse(header: &str) -> Result<Vec<Json>, String> {
    // Places in the errors are those of UTF-16.
    let text: Vec<u16> = unfolded(js::trim(header)).encode_utf16().collect();
    let mut links = Vec::new();
    let mut link: Option<Attributes> = None;
    let mut state = State::Idle;
    let mut at = 0;
    while at < text.len() {
        let c = text[at];
        match state {
            State::Idle | State::Uri if is_space(c) => {}
            State::Idle if c == LESS => {
                if let Some(link) = link.take() {
                    push(&mut links, link)?;
                }
                let end = find(&text, at, b'>')
                    .ok_or_else(|| format!("Expected end of URI delimiter at offset {at}"))?;
                link = Some(vec![("uri".into(), string(&text[at + 1..end]))]);
                at = end;
                state = State::Uri;
            }
            State::Uri if c == SEMICOLON => state = State::Attribute,
            State::Uri if c == COMMA => state = State::Idle,
            State::Idle | State::Uri => {
                let c = String::from_utf16_lossy(&[c]);
                return Err(format!("Unexpected character \"{c}\" at offset {at}"));
            }
            State::Attribute if c == SEMICOLON || is_space(c) => {}
            State::Attribute => {
                let end = find(&text, at, b'=')
                    .or_else(|| find(&text, at, b';'))
                    .unwrap_or(text.len());
                let name = js::trim(&String::from_utf16_lossy(&text[at..end])).to_lowercase();
                let value;
                (value, at) = attribute_value(&text, end + 1);
                if let Some(link) = &mut link {
                    set(link, name, value)?;
                }
                if text.get(at) == Some(&COMMA) {
                    state = State::Idle;
                }
            }
        }
        at += 1;
    }
    if let Some(link) = link {
        push(&mut links, link)?;
    }
    Ok(links)
}

const LESS: u16 = b'<' as u16;
const SEMICOLON: u16 = b';' as u16;
const COMMA: u16 = b',' as u16;
const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;

#[derive(Clone, Copy)]
enum State {
    Idle,
    Uri,
    Attribute,
}

fn is_space(c: u16) -> bool {
    char::from_u32(c.into()).is_some_and(js::is_space)
}

fn find(text: &[u16], from: usize, c: u8) -> Option<usize> {
    let found = text
        .get(from..)?
        .iter()
        .position(|&other| other == c.into());
    found.map(|at| from + at)
}

fn string(text: &[u16]) -> Json {
    Json::Str(String::from_utf16_lossy(text))
}

/// Without `\r?\n[ \t]+`.
fn unfolded(text: &str) -> String {
    let mut lines = text.split('\n');
    let mut out = lines.next().unwrap_or_default().to_string();
    for line in lines {
        let rest = line.trim_start_matches([' ', '\t']);
        if rest.len() == line.len() {
            out.push('\n');
        } else if out.ends_with('\r') {
            out.pop();
        }
        out.push_str(rest);
    }
    out
}

/// The value that starts at `at`, or after the space there, and the place after it.
fn attribute_value(text: &[u16], mut at: usize) -> (String, usize) {
    while text.get(at).copied().is_some_and(is_space) {
        at += 1;
    }
    if text.get(at) != Some(&QUOTE) {
        let is_end = |c: &u16| [SEMICOLON, COMMA, QUOTE].contains(c);
        let rest = text.get(at + 1..).unwrap_or_default();
        let end = at + 1 + rest.iter().position(is_end).unwrap_or(rest.len());
        let value = text.get(at..end.min(text.len())).unwrap_or_default();
        return (String::from_utf16_lossy(value), end);
    }
    at += 1;
    let mut value = Vec::new();
    while at < text.len() {
        if text[at] == QUOTE {
            at += 1;
            break;
        }
        if text[at] == BACKSLASH {
            at += 1;
        }
        match text.get(at) {
            Some(c) => value.push(*c),
            None => value.extend("undefined".encode_utf16()),
        }
        at += 1;
    }
    (String::from_utf16_lossy(&value), at)
}

fn set(link: &mut Attributes, name: String, value: String) -> Result<(), String> {
    let known = link.iter_mut().find(|(other, _)| *other == name);
    let is_set = match &known {
        Some((_, Json::Str(text))) => !text.is_empty(),
        known => known.is_some(),
    };
    if is_set && ["rel", "type", "media", "title", "title*"].contains(&name.as_str()) {
        return Ok(());
    }
    if name.ends_with('*') {
        let value = extended(&value)?;
        match known {
            Some((_, known)) => *known = value,
            None => link.push((name, value)),
        }
        return Ok(());
    }
    let value = Json::Str(match name.as_str() {
        "type" => value.to_lowercase(),
        _ => value,
    });
    match known {
        Some((_, Json::Array(values))) => values.push(value),
        Some((_, known)) => *known = Json::Array(vec![known.clone(), value]),
        None => link.push((name, value)),
    }
    Ok(())
}

/// `charset'language'value`. Lighthouse uses no such attribute, so only the errors count.
fn extended(value: &str) -> Result<Json, String> {
    let undefined = "Cannot read properties of undefined (reading 'toLowerCase')";
    // `/([^']+)?(?:'([^']*)')?(.+)/`, which does not go over the end of a line.
    let is_line_end = |c: char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    if value.chars().all(is_line_end) {
        return Err("Cannot read properties of null (reading '2')".into());
    }
    let mut parts = value.splitn(3, '\'');
    let (Some(charset), Some(language), Some(text)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(undefined.into());
    };
    if charset.is_empty() || text.is_empty() || text.starts_with(is_line_end) {
        return Err(undefined.into());
    }
    let end = text.find(is_line_end).unwrap_or(text.len());
    let is_known = is_compatible(charset);
    if is_known && decoded(&text[..end]).is_none() {
        return Err("URI malformed".into());
    }
    Ok(Json::Object(vec![(
        "language".into(),
        Json::Str(language.to_lowercase()),
    )]))
}

/// `/^utf-?8|ascii|utf-?16-?le|ucs-?2|base-?64|latin-?1$/i`.
fn is_compatible(charset: &str) -> bool {
    let name = charset.to_ascii_lowercase();
    let has = |names: &[&str]| names.iter().any(|part| name.contains(part));
    ["utf8", "utf-8"]
        .iter()
        .any(|start| name.starts_with(start))
        || has(&["ascii", "utf16le", "utf-16le", "utf16-le", "utf-16-le"])
        || has(&["ucs2", "ucs-2", "base64", "base-64"])
        || ["latin1", "latin-1"].iter().any(|end| name.ends_with(end))
}

/// `decodeURIComponent`.
fn decoded(text: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let mut digit = || (bytes.next()? as char).to_digit(16);
                (digit()? * 16 + digit()?) as u8
            }
            b => b,
        });
    }
    String::from_utf8(out).ok()
}

fn push(links: &mut Vec<Json>, link: Attributes) -> Result<(), String> {
    let at = link.iter().position(|(name, _)| name == "rel");
    let Some(at) = at else {
        links.push(Json::Object(link));
        return Ok(());
    };
    let Json::Str(rel) = &link[at].1 else {
        return Err("ref.rel.split is not a function".into());
    };
    // A link for each relation.
    for rel in rel.split(' ') {
        let mut link = link.clone();
        link[at].1 = Json::Str(rel.into());
        links.push(Json::Object(link));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::unit_cases;
    use super::*;

    const USED: [&str; 6] = [
        "rel",
        "uri",
        "hreflang",
        "as",
        "crossorigin",
        "fetchpriority",
    ];

    /// `scripts/lighthouse-link-cases.mjs` recorded what http-link-header does.
    #[test]
    fn links_are_those_of_http_link_header() {
        let mut failures = Vec::new();
        for case in unit_cases("links.json") {
            let header = case.get_str("header").unwrap();
            let got = parse(header).map(|links| {
                let used = |link: &Json| {
                    let part = |name: &&str| link.get(name).cloned().unwrap_or(Json::Null);
                    Json::Array(USED.iter().map(part).collect())
                };
                Json::Array(links.iter().map(used).collect())
            });
            let want = match case.get_str("error") {
                Some(error) => Err(error.to_string()),
                None => Ok(case.get("links").unwrap().clone()),
            };
            if got != want {
                failures.push(format!("{header:?}: {got:?}, want {want:?}"));
            }
        }
        let shown = failures.len().min(20);
        assert!(
            failures.is_empty(),
            "{} failures\n{}",
            failures.len(),
            failures[..shown].join("\n")
        );
    }
}
