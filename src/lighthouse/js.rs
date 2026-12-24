//! What JavaScript does with text and numbers, where Rust differs.

use crate::ipc::Json;

/// White space for `trim` and `\s`: U+FEFF is, U+0085 is not.
pub(super) fn is_space(c: char) -> bool {
    c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace())
}

pub(super) fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// The lines of `split(/\r\n|\r|\n/)`.
pub(super) fn lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['\r', '\n']) {
        out.push(&rest[..at]);
        let end = if rest[at..].starts_with("\r\n") { 2 } else { 1 };
        rest = &rest[at + end..];
    }
    out.push(rest);
    out
}

/// `String(n)`.
pub(super) fn number(n: f64) -> String {
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n == 0.0 {
        return "0".into();
    }
    if n.is_nan() || (1e-6..1e21).contains(&n.abs()) {
        return n.to_string();
    }
    let text = format!("{n:e}");
    match text.contains("e-") {
        true => text,
        false => text.replace('e', "e+"),
    }
}

/// JSON text whose strings Rust can hold: half of a character, which JavaScript allows and
/// writes as `\ud83d`, becomes U+FFFD.
pub(super) fn whole_characters(text: String) -> String {
    let bytes = text.as_bytes();
    let half = |at: usize| {
        let hex = bytes.get(at..at + 6)?.strip_prefix(b"\\u")?;
        let code = u32::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
        (0xd800..0xe000).contains(&code).then_some(code)
    };
    let mut out = String::new();
    let (mut done, mut at) = (0, 0);
    while let Some(next) = text[at..].find('\\') {
        at += next;
        match (half(at), half(at + 6)) {
            (Some(0xd800..=0xdbff), Some(0xdc00..)) => at += 12,
            (Some(_), _) => {
                out.push_str(&text[done..at]);
                out.push_str("\\ufffd");
                at += 6;
                done = at;
            }
            // The character after the backslash can be longer than a byte only in bad JSON.
            _ => {
                at = (at + 2..)
                    .find(|at| text.is_char_boundary(*at) || *at >= text.len())
                    .unwrap_or(at)
            }
        }
        if at >= text.len() {
            break;
        }
    }
    if done == 0 {
        return text;
    }
    out.push_str(&text[done..]);
    out
}

/// Can `c` control a terminal, or change the order of the text on it?
pub(super) fn is_control(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// The same JSON without characters that could control a terminal.
pub(super) fn for_terminal(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            c if c != '\n' && is_control(c) => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// `JSON.stringify(value, null, 2)`.
pub(super) fn pretty(value: &Json) -> String {
    let mut out = String::new();
    write(value, 0, &mut out);
    out
}

fn write(value: &Json, depth: usize, out: &mut String) {
    let line = |depth: usize, out: &mut String| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Int(n) => out.push_str(&n.to_string()),
        Json::Float(n) if !n.is_finite() => out.push_str("null"),
        Json::Float(n) => out.push_str(&number(*n)),
        Json::Str(text) => quote(text, out),
        Json::Array(items) if items.is_empty() => out.push_str("[]"),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(depth + 1, out);
                write(item, depth + 1, out);
            }
            line(depth, out);
            out.push(']');
        }
        Json::Object(entries) if entries.is_empty() => out.push_str("{}"),
        Json::Object(entries) => {
            out.push('{');
            for (i, (key, item)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(depth + 1, out);
                quote(key, out);
                out.push_str(": ");
                write(item, depth + 1, out);
            }
            line(depth, out);
            out.push('}');
        }
    }
}

fn quote(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_that_of_javascript() {
        let value = Json::Object(vec![
            ("a".into(), Json::Array(vec![])),
            ("b".into(), Json::Object(vec![])),
            (
                "c".into(),
                Json::Array(vec![
                    Json::Int(1),
                    Json::Float(2.0),
                    Json::Float(0.1),
                    Json::Float(1e21),
                    Json::Float(1.5e-7),
                    Json::Float(-0.0),
                    Json::Float(f64::NAN),
                    Json::Bool(true),
                    Json::Null,
                ]),
            ),
            (
                "d\"".into(),
                Json::Str("\u{8}\t\n\u{b}\u{c}\r\u{1f}\u{7f}\u{2028}/\\é".into()),
            ),
        ]);
        let want =
            "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1,\n    2,\n    0.1,\n    1e+21,\n    \
                    1.5e-7,\n    0,\n    null,\n    true,\n    null\n  ],\n  \"d\\\"\": \
                    \"\\b\\t\\n\\u000b\\f\\r\\u001f\u{7f}\u{2028}/\\\\é\"\n}";
        assert_eq!(pretty(&value), want);
    }
}
