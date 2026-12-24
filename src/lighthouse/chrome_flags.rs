//! `--chrome-flags`: the arguments for Chrome, and the ones that rush refuses.
//!
//! Ported in part from Lighthouse 13.9.1 (`cli/run.js`), Apache-2.0, Copyright 2017 Google
//! LLC, and yargs-parser 22.0.0 (`tokenize-arg-string.js`, `yargs-parser.js`), ISC,
//! Copyright (c) 2016, Contributors; rewritten in Rust for rush.

/// `cli/bin.js` adds it to the flags of the user.
const WEBMCP: &str = "--enable-features=DevToolsWebMCPSupport";

/// Where `.` of a regular expression of JavaScript ends.
const LINE_BREAKS: [char; 4] = ['\n', '\r', '\u{2028}', '\u{2029}'];

/// The arguments that official Lighthouse makes of the values of `--chrome-flags`, or why
/// rush refuses them. All values are one line: a flag that is there twice gets both values,
/// with a comma between them.
pub(super) fn split(values: &[String]) -> Result<Vec<String>, String> {
    let mut line = String::new();
    for value in values {
        line.push_str(unwrap(value));
        line.push(' ');
    }
    line.push_str(WEBMCP);
    let words = words(line.trim());
    // A flag without a value is `true` in JavaScript.
    let mut flags: Vec<(&str, Vec<Option<String>>)> = Vec::new();
    let mut words = words.iter().map(String::as_str).peekable();
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if !word.starts_with('-') || word == "-" || negative(word) {
            continue;
        }
        let Some(body) = word.strip_prefix("--") else {
            let name = word.split('=').next().unwrap_or(word);
            return Err(format!(
                "{name} in --chrome-flags needs two dashes: -{name}"
            ));
        };
        // The regular expressions of yargs-parser look for the name in the first line only.
        let line = body.split(LINE_BREAKS).next().unwrap_or_default();
        if line.is_empty() {
            continue;
        }
        let bare = body.trim_start_matches('-');
        if body.starts_with('-') && (bare.is_empty() || bare.starts_with('=')) {
            continue;
        }
        let (name, value) = match body.split_once('=') {
            Some(("", rest)) if line[1..].contains('=') => ("-", Some(value(rest))),
            Some((name, rest)) if !name.is_empty() && line.contains('=') => {
                (name, Some(value(rest)))
            }
            _ => (
                line,
                words
                    .next_if(|next| !next.starts_with('-') || negative(next))
                    .map(value),
            ),
        };
        match flags.iter_mut().find(|(n, _)| *n == name) {
            Some((_, values)) => values.push(value),
            None => flags.push((name, vec![value])),
        }
    }
    flags.retain(|(name, _)| *name != "_");
    let mut out = Vec::with_capacity(flags.len());
    for (name, values) in flags {
        if let Some(reason) = refusal(name) {
            return Err(format!(
                "--{name} is not allowed in --chrome-flags: {reason}."
            ));
        }
        out.push(match &values[..] {
            [None] => format!("--{name}"),
            values => {
                let values: Vec<&str> = values
                    .iter()
                    .map(|v| v.as_deref().unwrap_or("true"))
                    .collect();
                format!("--{name}={}", values.join(","))
            }
        });
    }
    Ok(out)
}

/// Why Chrome must not get this flag (027 section 9). The names are those of Chromium
/// 159.0.8154.110.
fn refusal(name: &str) -> Option<&'static str> {
    // Chrome removes white space around an argument.
    let name = name.trim();
    if name.ends_with("-cmd-prefix") {
        return Some("it runs another program");
    }
    if name.starts_with("remote-debugging-") {
        return Some("rush talks to Chrome over its own pipe");
    }
    if name.contains('.') {
        return Some("official Lighthouse does not pass on a name with a dot either");
    }
    Some(match name {
        "gpu-launcher"
        | "browser-subprocess-path"
        | "native-messaging-connect-host"
        | "native-messaging-connect-extension"
        | "native-messaging-connect-id" => "it runs another program",
        "type" => "the process would not be a browser, and can run another program",
        "clear-key-cdm-path-for-testing" | "translate-kit-binary-path" => {
            "it loads a library into Chrome"
        }
        "user-data-dir" | "profile-directory" => "rush uses a temporary profile",
        _ => return None,
    })
}

/// A value of `--chrome-flags` without the quotes around all of it.
fn unwrap(value: &str) -> &str {
    let value = value.trim();
    match unquoted(value) {
        "" => value,
        inner if inner.contains(LINE_BREAKS) => value,
        inner => inner.trim(),
    }
}

fn unquoted(s: &str) -> &str {
    match s.as_bytes() {
        [q @ (b'"' | b'\''), .., end] if q == end => &s[1..s.len() - 1],
        _ => s,
    }
}

/// Split on spaces that are not in quotes. The quotes stay.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    for c in line.chars() {
        if c == ' ' && quote.is_none() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && matches!(c, '"' | '\'') {
            quote = Some(c);
        }
        word.push(c);
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `-5`, `-5.5` or `-.5`: a value and not a flag.
fn negative(word: &str) -> bool {
    let Some(number) = word.strip_prefix('-') else {
        return false;
    };
    match number.split_once('.') {
        None => digits(number),
        Some((whole, part)) => (whole.is_empty() || digits(whole)) && digits(part),
    }
}

/// A value as JavaScript prints it: what looks like a number was one in between.
fn value(s: &str) -> String {
    let s = unquoted(s);
    number(s).map_or_else(|| s.to_string(), print)
}

fn number(s: &str) -> Option<f64> {
    const MAX_SAFE_INTEGER: f64 = 9007199254740991.0;
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        let all = !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
        return all.then(|| {
            hex.chars()
                .filter_map(|c| c.to_digit(16))
                .fold(0.0, |n, d| n * 16.0 + f64::from(d))
        });
    }
    // `010` keeps its zero.
    if s.starts_with('0') && s.len() > 1 && !s.starts_with("0.") {
        return None;
    }
    let (mantissa, exponent) = match s.split_once('e') {
        Some((m, e)) => (m, Some(e.strip_prefix(['+', '-']).unwrap_or(e))),
        None => (s, None),
    };
    let mantissa = mantissa.strip_prefix('-').unwrap_or(mantissa);
    let plain = match mantissa.split_once('.') {
        None => digits(mantissa),
        Some(("", part)) => digits(part),
        Some((whole, part)) => digits(whole) && (part.is_empty() || digits(part)),
    };
    if !plain || !exponent.is_none_or(digits) {
        return None;
    }
    s.parse()
        .ok()
        .filter(|n: &f64| n.floor().abs() <= MAX_SAFE_INTEGER)
}

fn print(n: f64) -> String {
    if n == 0.0 {
        "0".to_string()
    } else if n.abs() < 1e-6 {
        format!("{n:e}")
    } else if n >= 1e21 {
        format!("{n:e}").replace('e', "e+")
    } else {
        n.to_string()
    }
}
