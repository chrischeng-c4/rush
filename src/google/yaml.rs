//! Deliberately bounded YAML subset for kubeconfig and KRM resources.
//! Reject ambiguous scalars, merges, anchors, tags, duplicate
//! keys and malformed indentation *before* a request or any stdout.
use crate::ipc::{write_json_str, Json};
use std::collections::HashSet;

mod literals;

pub(super) fn local_single(input: &str) -> Option<Json> {
    single(&literals::expand(input)?)
}

pub(super) fn local_documents(input: &str) -> Option<Vec<Json>> {
    documents(&literals::expand(input)?)
}

const DEPTH: usize = 64;

pub fn documents(input: &str) -> Option<Vec<Json>> {
    let mut out = Vec::new();
    let mut lines = Vec::new();
    for raw in input
        .strip_prefix('\u{feff}')
        .unwrap_or(input)
        .lines()
        .chain(["---"])
    {
        if raw.contains('\t') {
            return None;
        }
        let mut text = raw.trim_start_matches(' ');
        let indent = raw.len() - text.len();
        if text.starts_with('#') || text.trim().is_empty() {
            continue;
        }
        text = uncomment(text)?.trim_end();
        if indent == 0 && text == "---" {
            if !lines.is_empty() {
                let mut rest = lines.as_slice();
                let doc = block(&mut rest, 0)?;
                if !rest.is_empty() {
                    return None;
                }
                out.push(doc);
                lines.clear();
            }
            continue;
        }
        if indent > 512 || text == "..." || lines.len() > 100_000 {
            return None;
        }
        if text == "-" || text.starts_with("- ") {
            lines.push((indent, "-"));
            let tail = text[1..].trim_start();
            if !tail.is_empty() {
                lines.push((indent + text.len() - tail.len(), tail));
            }
        } else {
            lines.push((indent, text));
        }
    }
    Some(out)
}

pub fn single(s: &str) -> Option<Json> {
    if s.trim_start().starts_with('{') {
        let json = Json::parse_exact(s).ok()?;
        return unique(&json, 0).then_some(json);
    }
    let mut docs = documents(s)?;
    if docs.len() != 1 {
        return None;
    }
    docs.pop()
}

fn unique(v: &Json, depth: usize) -> bool {
    if depth > DEPTH {
        return false;
    }
    match v {
        Json::Object(map) => {
            let mut keys = HashSet::new();
            map.iter()
                .all(|(k, v)| keys.insert(k) && unique(v, depth + 1))
        }
        Json::Array(a) => a.iter().all(|v| unique(v, depth + 1)),
        _ => true,
    }
}

fn uncomment(s: &str) -> Option<&str> {
    let mut quote = None;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some('"') if c == '\\' => {
                chars.next()?;
            }
            Some('\'') if c == '\'' && chars.peek().is_some_and(|(_, c)| *c == '\'') => {
                chars.next();
            }
            Some(q) if q == c => quote = None,
            None if c == '#' && (i == 0 || s.as_bytes()[i - 1] == b' ') => return Some(&s[..i]),
            None if matches!(c, '\'' | '"') => quote = Some(c),
            _ => {}
        }
    }
    quote.is_none().then_some(s)
}

type Line<'a> = (usize, &'a str);

fn block(lines: &mut &[Line<'_>], depth: usize) -> Option<Json> {
    if depth > DEPTH {
        return None;
    }
    let &(level, first) = lines.first()?;
    if first == "-" {
        let mut values = Vec::new();
        while let Some(&(indent, "-")) = lines.first() {
            if indent != level {
                break;
            }
            *lines = &lines[1..];
            if lines.first()?.0 <= level {
                return None;
            }
            values.push(block(lines, depth + 1)?);
        }
        return Some(Json::Array(values));
    }
    if mapping(first).is_none() {
        *lines = &lines[1..];
        return scalar(first, depth);
    }
    let mut fields = Vec::new();
    let mut keys = HashSet::new();
    while let Some(&(indent, line)) = lines.first() {
        if indent != level || line == "-" {
            break;
        }
        let (k, v) = mapping(line)?;
        let key = key(k)?;
        if !keys.insert(key.clone()) {
            return None;
        }
        *lines = &lines[1..];
        let value = if !v.is_empty() {
            scalar(v, depth)?
        } else if lines
            .first()
            .is_some_and(|(n, s)| *n > level || (*n == level && *s == "-"))
        {
            block(lines, depth + 1)?
        } else {
            Json::Null
        };
        fields.push((key, value));
    }
    Some(Json::Object(fields))
}

fn mapping(s: &str) -> Option<(&str, &str)> {
    if s.starts_with(['{', '[']) {
        return None;
    }
    let i = s
        .match_indices(':')
        .find(|(i, _)| s.as_bytes().get(i + 1).is_none_or(|b| *b == b' '))?
        .0;
    Some((s[..i].trim_end(), s[i + 1..].trim_start()))
}

fn key(s: &str) -> Option<String> {
    if s.starts_with(['\'', '"']) {
        return quoted(s);
    }
    if s.is_empty()
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-'))
    {
        return None;
    }
    Some(s.to_string())
}

fn quoted(s: &str) -> Option<String> {
    if let Some(v) = s.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        if v.replace("''", "").contains('\'') {
            return None;
        }
        Some(v.replace("''", "'"))
    } else {
        Json::parse_exact(s).ok()?.as_str().map(str::to_owned)
    }
}

// Kubernetes' YAML printer orders digit runs by value (key2 before
// key10). Cloud SDK and Workspace use their own string writers and order.
fn key_order(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut left, mut right) = (a.as_bytes(), b.as_bytes());
    while let (Some(&l), Some(&r)) = (left.first(), right.first()) {
        let rank = |c: u8| {
            if c.is_ascii_digit() {
                1
            } else if c.is_ascii_alphabetic() || !c.is_ascii() {
                2
            } else {
                0
            }
        };
        let kind = rank(l).cmp(&rank(r));
        if kind != Ordering::Equal {
            return kind;
        }
        if !l.is_ascii_digit() {
            if l != r {
                return l.cmp(&r);
            }
            left = &left[1..];
            right = &right[1..];
            continue;
        }
        fn digits(s: &[u8]) -> (&[u8], usize) {
            let count = s.iter().take_while(|b| b.is_ascii_digit()).count();
            let zeros = s[..count].iter().take_while(|b| **b == b'0').count();
            (&s[zeros..count], count)
        }
        let (x, n) = digits(left);
        let (y, m) = digits(right);
        let order = (x.len(), x, n).cmp(&(y.len(), y, m));
        if order != Ordering::Equal {
            return order;
        }
        left = &left[n..];
        right = &right[m..];
    }
    left.len().cmp(&right.len())
}

// Mixed alphanumeric keys can compare inconsistently upstream. For
// example, a1e5 vs a10 may be ordered by the extra digit or the letter
// when a2 is also present. Defer rather than emit a version-dependent order.
fn stable_keys(fields: &[(String, Json)]) -> bool {
    if fields.len() < 2 {
        return true;
    }
    let mut prefixes = HashSet::new();
    for (key, _) in fields {
        if key.len() > 1024 {
            return false;
        }
        for (i, pair) in key.as_bytes().windows(2).enumerate() {
            if pair[0].is_ascii_digit() && pair[1].is_ascii_alphabetic() {
                prefixes.insert(&key.as_bytes()[..=i]);
                if prefixes.len() > 16384 {
                    return false;
                }
            }
        }
    }
    prefixes.is_empty()
        || !fields.iter().any(|(key, _)| {
            key.as_bytes().windows(2).enumerate().any(|(i, pair)| {
                pair[0].is_ascii_digit()
                    && pair[1].is_ascii_digit()
                    && prefixes.contains(&key.as_bytes()[..=i])
            })
        })
}

fn base60(s: &str) -> bool {
    let Some((first, rest)) = s.trim_start_matches(['+', '-']).split_once(':') else {
        return false;
    };
    if !first.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || !first.bytes().all(|b| b.is_ascii_digit() || b == b'_')
    {
        return false;
    }
    let fields = match rest.split_once('.') {
        None => rest,
        Some((fields, frac)) if frac.bytes().all(|b| b.is_ascii_digit() || b == b'_') => fields,
        _ => return false,
    };
    fields
        .split(':')
        .all(|v| matches!(v.as_bytes(), [b'0'..=b'9'] | [b'0'..=b'5', b'0'..=b'9']))
}

fn number_like(s: &str) -> bool {
    if base60(s) {
        return true;
    }
    if !s
        .trim_start_matches(['+', '-', '.'])
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_digit)
    {
        return false;
    }
    let parsed;
    let v = if s.contains('_') {
        parsed = s.replace('_', "");
        parsed.as_str()
    } else {
        s
    };
    if v.parse::<f64>().is_ok() {
        return true;
    }
    let v = v.trim_start_matches(['-', '+']);
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = v.strip_prefix(prefix) {
            return !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
        }
    }
    false
}

fn ambiguous(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "true"
            | "false"
            | "null"
            | "~"
            | "yes"
            | "no"
            | "on"
            | "off"
            | "y"
            | "n"
            | ".nan"
            | ".inf"
            | "-.inf"
            | "+.inf"
    ) || number_like(s)
        || (s.as_bytes().get(4) == Some(&b'-')
            && s.as_bytes().get(7) == Some(&b'-')
            && s[..4].bytes().all(|b| b.is_ascii_digit()))
}

fn scalar(s: &str, depth: usize) -> Option<Json> {
    if depth > DEPTH || s.is_empty() {
        return None;
    }
    if s.starts_with(['\'', '"']) {
        return Some(Json::Str(quoted(s)?));
    }
    if s.starts_with(['[', '{']) {
        if let Ok(j) = Json::parse_exact(s) {
            return unique(&j, depth).then_some(j);
        }
        // Support simple flow lists and maps. Complex flow syntax is left
        // to the original CLI, rather than splitting commas inside strings.
        let map = s.starts_with('{');
        let inside = s[1..].strip_suffix(if map { '}' } else { ']' })?;
        if inside.contains(['[', ']', '{', '}']) {
            return None;
        }
        let mut fields = Vec::new();
        let mut values = Vec::new();
        for part in inside.split(',').map(str::trim) {
            if map {
                let (k, v) = mapping(part)?;
                let name = key(k)?;
                if fields.iter().any(|(k, _)| *k == name) {
                    return None;
                }
                fields.push((name, scalar(v, depth + 1)?))
            } else {
                values.push(scalar(part, depth + 1)?)
            }
        }
        return Some(if map {
            Json::Object(fields)
        } else {
            Json::Array(values)
        });
    }
    if s.starts_with(['&', '*', '!', '|', '>', '@', '`', '%', ',', ']', '}'])
        || s == "-"
        || s.starts_with("? ")
        || s.contains(": ")
        || s.ends_with(':')
        || s.contains(['"', '\''])
    {
        return None;
    }
    match s {
        "true" => Some(Json::Bool(true)),
        "false" => Some(Json::Bool(false)),
        "null" | "~" => Some(Json::Null),
        _ => {
            if let Ok(n) = s.parse::<i64>() {
                (n.to_string() == s).then_some(Json::Int(n))
            } else if ambiguous(s) || s.trim_start_matches(['-', '+']).starts_with("0x") {
                None
            } else {
                Some(Json::Str(s.to_string()))
            }
        }
    }
}

fn string(s: &str, out: &mut String) {
    if s.is_empty() || ambiguous(s) || s.chars().any(char::is_control) {
        write_json_str(s, out);
    } else if s.trim() != s
        || s.starts_with([
            '#', '*', '!', '&', '{', '[', '@', '%', ']', '}', ',', '|', '>', '"', '\'', '`',
        ])
        || ["- ", "? ", "---", "..."]
            .iter()
            .any(|prefix| s.starts_with(prefix))
        || matches!(s, "-" | "?")
        || s.contains(": ")
        || s.ends_with(':')
        || s.contains(" #")
    {
        out.push('\'');
        out.push_str(&s.replace('\'', "''"));
        out.push('\'');
    } else {
        out.push_str(s)
    }
}

type StringWriter = fn(&str, &mut String) -> Option<()>;
fn node(v: &Json, level: usize, out: &mut String, writer: Option<StringWriter>) -> Option<()> {
    if level > 2 * DEPTH || out.len() > 16 * 1024 * 1024 {
        return None;
    }
    match v {
        Json::Object(fields) if !fields.is_empty() => {
            let mut sorted: Vec<_> = fields.iter().collect();
            if writer.is_some() {
                sorted.sort_by(|a, b| a.0.cmp(&b.0));
            } else {
                if !stable_keys(fields) {
                    return None;
                }
                sorted.sort_by(|a, b| key_order(&a.0, &b.0));
            }
            for (i, (k, value)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(&" ".repeat(level))
                }
                if let Some(custom) = writer {
                    custom(k, out)?;
                } else {
                    string(k, out);
                }
                out.push(':');
                if value.as_array().is_some_and(|a| !a.is_empty()) {
                    out.push('\n');
                    out.push_str(&" ".repeat(level));
                    node(value, level, out, writer)?;
                } else {
                    if value.as_object().is_some_and(|m| !m.is_empty()) {
                        out.push('\n');
                        out.push_str(&" ".repeat(level + 2));
                    } else {
                        out.push(' ')
                    }
                    node(value, level + 2, out, writer)?;
                }
            }
        }
        Json::Array(a) if !a.is_empty() => {
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(&" ".repeat(level))
                }
                out.push_str("- ");
                node(item, level + 2, out, writer)?;
            }
        }
        Json::Str(s) if writer.is_some() => {
            writer?(s, out)?;
            out.push('\n');
        }
        Json::Float(_) if writer.is_some() => return None,
        Json::Str(s) if s.contains('\n') => {
            if level == 0
                || s.starts_with([' ', '\n'])
                || s.chars().any(|c| c != '\n' && c.is_control())
            {
                return None;
            }
            out.push_str(if s.ends_with("\n\n") {
                "|+\n"
            } else if s.ends_with('\n') {
                "|\n"
            } else {
                "|-\n"
            });
            for line in s.lines() {
                if line.ends_with(' ') {
                    return None;
                }
                if !line.is_empty() {
                    out.push_str(&" ".repeat(level));
                }
                out.push_str(line);
                out.push('\n')
            }
        }
        Json::Str(s) => {
            string(s, out);
            out.push('\n')
        }
        _ => {
            v.write_to(out);
            out.push('\n')
        }
    }
    Some(())
}

// External API JSON can contain strings outside the YAML subset we
// parse locally. Multi-line block scalars and floats need upstream style.
#[cfg(target_os = "macos")]
pub fn printable(v: &Json) -> bool {
    match v {
        Json::Object(fields) => fields
            .iter()
            .all(|(k, v)| !k.chars().any(char::is_control) && printable(v)),
        Json::Array(a) => a.iter().all(printable),
        Json::Str(s) => !s.chars().any(char::is_control),
        Json::Float(_) => false,
        _ => true,
    }
}

pub fn render(v: &Json, out: &mut String) -> Option<()> {
    node(v, 0, out, None)
}

pub(crate) fn render_with(v: &Json, out: &mut String, writer: StringWriter) -> Option<()> {
    node(v, 0, out, Some(writer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_values_flow_and_sequence_indentation() {
        let docs=documents("\u{feff}---\n# skip\nouter:\n- body: 'a # value' # trailing\n  tags: [foo, bar]\n  parameters: {port: 3, yesno: true}\n- body: \"quote \\\" here\"\n  ready: false\n  child:\n---\nsecond: {\"foo\":[]}\n").unwrap();
        assert_eq!(docs.len(), 2);
        let rows = docs[0].get("outer").unwrap().as_array().unwrap();
        assert_eq!(rows[0].get_str("body"), Some("a # value"));
        assert_eq!(rows[0].get("parameters").unwrap().get_i64("port"), Some(3));
        assert_eq!(rows[1].get("child"), Some(&Json::Null));
        assert_eq!(rows[1].get_str("body"), Some("quote \" here"));
        let mut rendered = String::new();
        render(&docs[0], &mut rendered).unwrap();
        assert_eq!(rendered,"outer:\n- body: 'a # value'\n  parameters:\n    port: 3\n    yesno: true\n  tags:\n  - foo\n  - bar\n- body: quote \" here\n  child: null\n  ready: false\n");
        let obj =
            single("\"n\": '1'\nother: 'off'\ntext: 'hello: world'\nquote: 'it''s me'\n").unwrap();
        let mut out = String::new();
        render(&obj, &mut out).unwrap();
        assert_eq!(
            out,
            "\"n\": \"1\"\nother: \"off\"\nquote: it's me\ntext: 'hello: world'\n"
        );
    }

    #[test]
    fn kubernetes_order_and_sensitive_scalar_quoting() {
        for keys in [["a1e5", "a10"], ["1k", "12"], ["key5a", "key50"]] {
            let fields = keys.map(|key| (key.to_owned(), Json::Null));
            assert!(!stable_keys(&fields));
            assert!(render(&Json::Object(fields.to_vec()), &mut String::new()).is_none());
        }
        let fields =
            ["a1", "a2", "a10", "k8s.io/a", "k8s.io/b"].map(|key| (key.to_owned(), Json::Null));
        assert!(stable_keys(&fields));
        assert!(!stable_keys(&[
            ("x".repeat(1025), Json::Null),
            ("other".into(), Json::Null)
        ]));
        let mut keys = [
            "a010", "a10", "a2", "z", "a.", "a/", "aX", "a11", "a", "a2.10", "a2.2", "a_", "a-",
            "a02",
        ];
        keys.sort_by(|a, b| key_order(a, b));
        assert_eq!(
            keys,
            [
                "a", "a-", "a.", "a/", "a_", "a2", "a2.2", "a2.10", "a02", "a10", "a010", "a11",
                "aX", "z"
            ]
        );
        for value in [
            "1_000",
            "12:30",
            "1:23:45.3",
            "0xff",
            "0o77",
            "0b100",
            "1e4",
            "+.3",
            "-1.2",
        ] {
            assert!(number_like(value), "{value}");
        }
        for value in [
            "user:ok", "0xgg", "1:60", "1:2.3a", "1:123", "3.4:2", "1_2text",
        ] {
            assert!(!number_like(value), "{value}");
        }
        for (value, expected) in [
            ("---text", "'---text'"),
            ("...", "'...'"),
            ("?ok", "?ok"),
            ("? x", "'? x'"),
            ("?", "'?'"),
            ("10:23", "\"10:23\""),
        ] {
            let mut out = String::new();
            string(value, &mut out);
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn reject_ambiguous_or_malformed_inputs_instead_of_guessing() {
        for bad in [
            "k:\tvalue",
            "k: true\nk: false",
            "k: {key: a, key: b}",
            "k: 0123",
            "k: 1.2",
            "k: !custom value",
            "k: &anchor foo\nj: *anchor",
            "a: hello\n  indented: bad",
            "a: one\n---\na: two",
            "a: |\n  literal",
            "k: [a, [b]]",
            "a: [a, b,]",
            "k: 'unclosed",
            "k: 'a' 'b'",
            "k: \"a\" \"b\"",
            "a: 2020-01-01",
            "k: on",
            "k: 0x123",
            "k: 'a'\n...",
            "k: {foo: 1, bar: {}}",
            "{\"a\":1,\"a\":2}",
            "items:\n-\n- second",
            "invalid key: x",
            "",
        ] {
            assert!(single(bad).is_none(), "{bad:?}");
        }
        let nested = (0..70)
            .map(|n| format!("{}key:\n", " ".repeat(n)))
            .collect::<String>();
        assert!(single(&nested).is_none());
        assert!(single(&format!("{}x: y", " ".repeat(513))).is_none());
        assert!(unique(&Json::Null, DEPTH));
        assert!(!unique(&Json::Null, DEPTH + 1));
        assert!(scalar("tag", DEPTH + 1).is_none());
        assert!(node(&Json::Null, DEPTH * 2 + 1, &mut String::new(), None).is_none());
    }
}
