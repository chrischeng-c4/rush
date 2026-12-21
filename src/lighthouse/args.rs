//! The command line of Lighthouse, as `yargs` reads it.
//!
//! Ported from Lighthouse 13.9.1 (`cli/cli-flags.js`), Apache-2.0, Copyright 2017
//! Google LLC; rewritten in Rust for rush. The `yargs` behaviour it relies on is
//! reproduced from recorded results, see `scripts/lighthouse-cli-cases.mjs`.

use crate::ipc::Json;
use std::path::Path;

/// One value of a flag.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Value {
    Bool(bool),
    Str(String),
    Num(f64),
    /// An object or other value of `--cli-flags-path`.
    Json(Json),
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Bool,
    Str,
    Num,
    Array,
    /// No declared type: the value decides.
    Any,
}

/// `(camelCase name, kind, default)` of the declared flags.
const OPTIONS: &[(&str, Kind, Option<&str>)] = &[
    ("cliFlagsPath", Kind::Str, None),
    ("verbose", Kind::Bool, None),
    ("quiet", Kind::Bool, None),
    ("saveAssets", Kind::Bool, None),
    ("listAllAudits", Kind::Bool, None),
    ("listLocales", Kind::Bool, None),
    ("listTraceCategories", Kind::Bool, None),
    ("debugNavigation", Kind::Bool, None),
    ("additionalTraceCategories", Kind::Str, None),
    ("configPath", Kind::Str, None),
    ("preset", Kind::Str, None),
    ("chromeFlags", Kind::Str, Some("")),
    ("port", Kind::Num, None),
    ("hostname", Kind::Str, Some("127.0.0.1")),
    ("formFactor", Kind::Str, None),
    ("screenEmulation", Kind::Any, None),
    ("emulatedUserAgent", Kind::Str, None),
    ("maxWaitForLoad", Kind::Num, None),
    ("enableErrorReporting", Kind::Bool, None),
    ("gatherMode", Kind::Any, None),
    ("auditMode", Kind::Any, None),
    ("onlyAudits", Kind::Array, None),
    ("onlyCategories", Kind::Array, None),
    ("skipAudits", Kind::Array, None),
    ("disableFullPageScreenshot", Kind::Bool, None),
    ("ignoreStatusCode", Kind::Bool, None),
    ("urlFile", Kind::Str, None),
    ("failFast", Kind::Bool, None),
    ("output", Kind::Array, Some("html")),
    ("outputPath", Kind::Str, None),
    ("view", Kind::Bool, None),
    ("locale", Kind::Any, None),
    ("blockedUrlPatterns", Kind::Array, None),
    ("disableStorageReset", Kind::Bool, None),
    ("throttlingMethod", Kind::Str, None),
    ("throttling", Kind::Any, None),
    ("extraHeaders", Kind::Any, None),
    ("precomputedLanternDataPath", Kind::Str, None),
    ("lanternDataOutputPath", Kind::Str, None),
    ("plugins", Kind::Array, None),
    ("channel", Kind::Str, Some("cli")),
    ("chromeIgnoreDefaultFlags", Kind::Bool, None),
    ("help", Kind::Bool, None),
    ("version", Kind::Bool, None),
];

fn kind(name: &str) -> Kind {
    OPTIONS
        .iter()
        .find(|(n, ..)| *n == name)
        .map_or(Kind::Any, |(_, k, _)| *k)
}

fn default_of(name: &str) -> Option<&'static str> {
    OPTIONS
        .iter()
        .find(|(n, ..)| *n == name)
        .and_then(|(_, _, d)| *d)
}

/// The flags and positional arguments, in the order of their first appearance.
#[derive(Debug, Default)]
pub(super) struct Parsed {
    flags: Vec<(String, Vec<Value>)>,
    pub positional: Vec<String>,
}

impl Parsed {
    fn push(&mut self, name: String, values: Vec<Value>) {
        match self.flags.iter_mut().find(|(n, _)| *n == name) {
            Some((_, old)) => old.extend(values),
            None => self.flags.push((name, values)),
        }
    }

    pub fn values(&self, name: &str) -> Option<&[Value]> {
        self.flags
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_slice())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.flags.iter().map(|(n, _)| n.as_str())
    }

    /// The last value of a boolean flag.
    pub fn flag(&self, name: &str) -> bool {
        matches!(
            self.values(name).and_then(<[_]>::last),
            Some(Value::Bool(true))
        )
    }

    /// The only value of a flag that was given once.
    pub fn single(&self, name: &str) -> Option<&Value> {
        match self.values(name)? {
            [v] => Some(v),
            _ => None,
        }
    }

    /// `--name.key` or a key of the object that `--cli-flags-path` gave.
    pub fn member(&self, name: &str, key: &str) -> Option<&[Value]> {
        self.values(&format!("{name}.{key}"))
    }

    pub fn has_members(&self, name: &str) -> bool {
        self.names().any(|n| {
            n.strip_prefix(name)
                .is_some_and(|rest| rest.starts_with('.'))
        })
    }

    /// The values of an array flag, or its default.
    pub fn list(&self, name: &str) -> Option<Vec<String>> {
        let values = self.values(name)?;
        let list: Vec<String> = values.iter().map(text).collect();
        match default_of(name) {
            Some(d) if list.is_empty() => Some(vec![d.to_string()]),
            _ => Some(list),
        }
    }
}

/// A value as JavaScript prints it.
pub(super) fn text(value: &Value) -> String {
    match value {
        Value::Bool(b) => b.to_string(),
        Value::Str(s) => s.clone(),
        Value::Num(n) => n.to_string(),
        Value::Json(j) => j.to_json_string(),
    }
}

/// `screen-emulation.width` and `screenEmulation.width` are one name.
fn camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for c in name.chars() {
        match c {
            '-' if !out.is_empty() && !out.ends_with('.') => upper = true,
            _ if upper => {
                out.extend(c.to_uppercase());
                upper = false;
            }
            _ => out.push(c),
        }
    }
    match out.as_str() {
        "G" => "gatherMode".to_string(),
        "A" => "auditMode".to_string(),
        _ => out,
    }
}

fn number(s: &str) -> Option<f64> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if let Some(hex) = digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        let n = u64::from_str_radix(hex, 16).ok()? as f64;
        return Some(if s.starts_with('-') { -n } else { n });
    }
    if !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    s.parse().ok().filter(|n: &f64| n.is_finite())
}

/// Can this argument be the value of the flag before it?
fn is_value(s: &str) -> bool {
    !s.starts_with('-') || s == "-" || number(s).is_some()
}

/// A value written after `=` or as the next argument.
fn typed(kind: Kind, s: &str) -> Value {
    match kind {
        Kind::Bool => Value::Bool(s == "true"),
        Kind::Str | Kind::Array => Value::Str(s.to_string()),
        Kind::Num => Value::Num(number(s.strip_prefix('+').unwrap_or(s)).unwrap_or(f64::NAN)),
        Kind::Any => match (s, number(s)) {
            ("true", _) => Value::Bool(true),
            ("false", _) => Value::Bool(false),
            (_, Some(n)) => Value::Num(n),
            _ => Value::Str(s.to_string()),
        },
    }
}

/// The value of `yargs` for a string flag written `'"x"'` without its outer quotes.
fn unquoted(s: &str) -> &str {
    let b = s.as_bytes();
    match b {
        [q @ (b'"' | b'\''), .., end] if q == end => &s[1..s.len() - 1],
        _ => s,
    }
}

/// `emulatedUserAgent` is a string flag, but the word `false` of it stays a word.
fn value_of(name: &str, s: &str) -> Value {
    let kind = match kind(name) {
        Kind::Str | Kind::Array => return Value::Str(unquoted(s).to_string()),
        k => k,
    };
    typed(kind, s)
}

/// The last letter of a group of short flags; the ones before it are set.
fn short(parsed: &mut Parsed, letters: &str) -> String {
    let mut letters: Vec<char> = letters.chars().collect();
    let last = letters.pop().unwrap_or('-');
    for c in letters {
        parsed.push(camel(&c.to_string()), vec![Value::Bool(true)]);
    }
    camel(&last.to_string())
}

pub(super) fn scan(args: &[String]) -> Parsed {
    let mut parsed = Parsed::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        if arg == "--" {
            parsed.positional.extend_from_slice(&args[i..]);
            break;
        }
        if is_value(arg) {
            parsed.positional.push(arg.to_string());
            continue;
        }
        let (long, body) = match arg.strip_prefix("--") {
            Some(rest) => (true, rest),
            None => (false, &arg[1..]),
        };
        if let Some((name, value)) = body.split_once('=') {
            let name = if long {
                camel(name)
            } else {
                short(&mut parsed, name)
            };
            let values = match value {
                "" if kind(&name) == Kind::Array => Vec::new(),
                _ => vec![value_of(&name, value)],
            };
            parsed.push(name, values);
            continue;
        }
        if long {
            if let Some(name) = body.strip_prefix("no-").filter(|n| !n.is_empty()) {
                parsed.push(camel(name), vec![Value::Bool(false)]);
                continue;
            }
        }
        // `-GA` is two flags; the last one can take a value.
        let name = if long {
            camel(body)
        } else {
            short(&mut parsed, body)
        };
        let next = args.get(i).map(String::as_str).filter(|s| is_value(s));
        let values = match kind(&name) {
            Kind::Bool => match next {
                Some(s @ ("true" | "false")) => {
                    i += 1;
                    vec![Value::Bool(s == "true")]
                }
                _ => vec![Value::Bool(true)],
            },
            Kind::Array => {
                let mut values = Vec::new();
                while let Some(s) = args.get(i).filter(|s| is_value(s)) {
                    values.push(value_of(&name, s));
                    i += 1;
                }
                values
            }
            k => match next {
                Some(s) => {
                    i += 1;
                    vec![value_of(&name, s)]
                }
                None => match (k, default_of(&name)) {
                    (_, Some(d)) => vec![Value::Str(d.to_string())],
                    (Kind::Str, None) => vec![Value::Str(String::new())],
                    (Kind::Num, None) => Vec::new(),
                    _ => vec![Value::Bool(true)],
                },
            },
        };
        parsed.push(name, values);
    }
    parsed
}

/// Add what `--cli-flags-path` gives and the command line does not.
pub(super) fn merge_file(parsed: &mut Parsed, cwd: &Path) -> Result<(), String> {
    let Some(path) = parsed.values("cliFlagsPath").and_then(<[_]>::last) else {
        return Ok(());
    };
    let path = text(path);
    let object = std::fs::read_to_string(cwd.join(&path))
        .ok()
        .and_then(|t| Json::parse(&t).ok());
    let Some(Json::Object(entries)) = object else {
        return Err(format!("Invalid JSON config file: {path}"));
    };
    let from = |v: &Json| match v {
        Json::Bool(b) => Value::Bool(*b),
        Json::Str(s) => Value::Str(s.clone()),
        Json::Int(n) => Value::Num(*n as f64),
        Json::Float(n) => Value::Num(*n),
        other => Value::Json(other.clone()),
    };
    for (key, value) in entries {
        let name = camel(&key);
        if parsed.values(&name).is_some() || parsed.has_members(&name) {
            continue;
        }
        match &value {
            Json::Array(items) if kind(&name) == Kind::Array => {
                parsed.push(name, items.iter().map(from).collect());
            }
            Json::Object(members) if matches!(&*name, "screenEmulation" | "throttling") => {
                for (member, value) in members {
                    parsed.push(format!("{name}.{member}"), vec![from(value)]);
                }
            }
            _ => parsed.push(name, vec![from(&value)]),
        }
    }
    Ok(())
}
