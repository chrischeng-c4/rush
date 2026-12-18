//! JSON as gws 0.22.5 (serde_json 1.0 without `preserve_order`) reads and
//! prints it: sorted keys, its number forms and its error messages.
use std::collections::BTreeMap;
use std::fmt::Write;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Value {
    Null,
    Bool(bool),
    Unsigned(u64),
    Signed(i64),
    Float(f64),
    Str(String),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

const DEPTH: usize = 128;

struct Parser<'a> {
    data: &'a [u8],
    at: usize,
    depth: usize,
}

type Parsed<T> = Result<T, String>;

impl<'a> Parser<'a> {
    /// serde_json's position: the bytes consumed, as a line and a column.
    fn error_at(&self, message: &str, end: usize) -> String {
        let seen = &self.data[..end.min(self.data.len())];
        let line = 1 + seen.iter().filter(|&&b| b == b'\n').count();
        let column = seen.iter().rev().take_while(|&&b| b != b'\n').count();
        format!("{message} at line {line} column {column}")
    }

    /// An error about what has been consumed.
    fn error(&self, message: &str) -> String {
        self.error_at(message, self.at)
    }

    /// An error about the byte which is next.
    fn peek_error(&self, message: &str) -> String {
        self.error_at(message, self.at + 1)
    }

    fn peek(&mut self) -> Option<u8> {
        while matches!(self.data.get(self.at), Some(b' ' | b'\n' | b'\t' | b'\r')) {
            self.at += 1;
        }
        self.data.get(self.at).copied()
    }

    fn take(&mut self) -> Option<u8> {
        let byte = self.data.get(self.at).copied();
        self.at += usize::from(byte.is_some());
        byte
    }

    fn ident(&mut self, rest: &str, value: Value) -> Parsed<Value> {
        self.at += 1;
        for expected in rest.bytes() {
            match self.take() {
                None => return Err(self.error("EOF while parsing a value")),
                Some(b) if b != expected => return Err(self.error("expected ident")),
                _ => {}
            }
        }
        Ok(value)
    }

    fn value(&mut self) -> Parsed<Value> {
        match self.peek() {
            None => Err(self.peek_error("EOF while parsing a value")),
            Some(b'n') => self.ident("ull", Value::Null),
            Some(b't') => self.ident("rue", Value::Bool(true)),
            Some(b'f') => self.ident("alse", Value::Bool(false)),
            Some(b'"') => Ok(Value::Str(self.string()?)),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(open @ (b'[' | b'{')) => {
                self.depth += 1;
                if self.depth == DEPTH {
                    return Err(self.peek_error("recursion limit exceeded"));
                }
                self.at += 1;
                let value = if open == b'[' {
                    self.array()
                } else {
                    self.object()
                };
                self.depth -= 1;
                value
            }
            Some(_) => Err(self.peek_error("expected value")),
        }
    }

    fn array(&mut self) -> Parsed<Value> {
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None => return Err(self.peek_error("EOF while parsing a list")),
                Some(b']') => break,
                Some(b',') if !items.is_empty() => {
                    self.at += 1;
                    match self.peek() {
                        Some(b']') => return Err(self.peek_error("trailing comma")),
                        None => return Err(self.peek_error("EOF while parsing a value")),
                        _ => {}
                    }
                }
                Some(_) if !items.is_empty() => {
                    return Err(self.peek_error("expected `,` or `]`"));
                }
                _ => {}
            }
            items.push(self.value()?);
        }
        self.at += 1;
        Ok(Value::Array(items))
    }

    fn object(&mut self) -> Parsed<Value> {
        let mut fields = BTreeMap::new();
        let mut first = true;
        loop {
            match self.peek() {
                None => return Err(self.peek_error("EOF while parsing an object")),
                Some(b'}') => break,
                Some(b',') if !first => {
                    self.at += 1;
                    match self.peek() {
                        Some(b'}') => return Err(self.peek_error("trailing comma")),
                        None => return Err(self.peek_error("EOF while parsing a value")),
                        _ => {}
                    }
                }
                Some(_) if !first => return Err(self.peek_error("expected `,` or `}`")),
                _ => {}
            }
            if self.peek() != Some(b'"') {
                return Err(self.peek_error("key must be a string"));
            }
            let key = self.string()?;
            match self.peek() {
                Some(b':') => self.at += 1,
                Some(_) => return Err(self.peek_error("expected `:`")),
                None => return Err(self.peek_error("EOF while parsing an object")),
            }
            fields.insert(key, self.value()?);
            first = false;
        }
        self.at += 1;
        Ok(Value::Object(fields))
    }

    fn hex(&mut self) -> Parsed<u32> {
        if self.at + 4 > self.data.len() {
            self.at = self.data.len();
            return Err(self.error("EOF while parsing a string"));
        }
        let digits = &self.data[self.at..self.at + 4];
        self.at += 4;
        std::str::from_utf8(digits)
            .ok()
            .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|s| u32::from_str_radix(s, 16).ok())
            .ok_or_else(|| self.error("invalid escape"))
    }

    fn string(&mut self) -> Parsed<String> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            match self.take() {
                None => return Err(self.error("EOF while parsing a string")),
                Some(b'"') => break,
                Some(b'\\') => {
                    let c = match self.take() {
                        None => return Err(self.error("EOF while parsing a string")),
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => self.unicode()?,
                        Some(_) => return Err(self.error("invalid escape")),
                    };
                    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
                Some(b) if b < 0x20 => {
                    let message =
                        "control character (\\u0000-\\u001F) found while parsing a string";
                    return Err(self.error(message));
                }
                Some(b) => out.push(b),
            }
        }
        String::from_utf8(out).map_err(|_| self.error("invalid unicode code point"))
    }

    fn unicode(&mut self) -> Parsed<char> {
        let first = self.hex()?;
        let code = match first {
            0xDC00..=0xDFFF => return Err(self.error("lone leading surrogate in hex escape")),
            0xD800..=0xDBFF => {
                if self.take() != Some(b'\\') || self.take() != Some(b'u') {
                    return Err(self.error("unexpected end of hex escape"));
                }
                let second = self.hex()?;
                if !(0xDC00..=0xDFFF).contains(&second) {
                    return Err(self.error("lone leading surrogate in hex escape"));
                }
                0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
            }
            code => code,
        };
        char::from_u32(code).ok_or_else(|| self.error("invalid unicode code point"))
    }

    fn digits(&mut self) -> Parsed<()> {
        if !self.data.get(self.at).is_some_and(u8::is_ascii_digit) {
            return Err(match self.data.get(self.at) {
                None => self.peek_error("EOF while parsing a value"),
                Some(_) => self.peek_error("invalid number"),
            });
        }
        while self.data.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        Ok(())
    }

    fn number(&mut self) -> Parsed<Value> {
        let start = self.at;
        let negative = self.data[self.at] == b'-';
        self.at += usize::from(negative);
        if self.data.get(self.at) == Some(&b'0') {
            self.at += 1;
            if self.data.get(self.at).is_some_and(u8::is_ascii_digit) {
                return Err(self.peek_error("invalid number"));
            }
        } else {
            self.digits()?;
        }
        let mut float = false;
        if self.data.get(self.at) == Some(&b'.') {
            float = true;
            self.at += 1;
            self.digits()?;
        }
        if matches!(self.data.get(self.at), Some(b'e' | b'E')) {
            float = true;
            self.at += 1;
            if matches!(self.data.get(self.at), Some(b'+' | b'-')) {
                self.at += 1;
            }
            self.digits()?;
        }
        let text = std::str::from_utf8(&self.data[start..self.at]).unwrap_or_default();
        if !float {
            if !negative {
                if let Ok(n) = text.parse() {
                    return Ok(Value::Unsigned(n));
                }
            } else if let Some(n) = text.parse::<i64>().ok().filter(|&n| n != 0) {
                return Ok(Value::Signed(n));
            }
        }
        match text.parse::<f64>() {
            Ok(n) if n.is_finite() => Ok(Value::Float(n)),
            _ => Err(self.error("number out of range")),
        }
    }

    fn end(&mut self) -> Parsed<()> {
        match self.peek() {
            None => Ok(()),
            Some(_) => Err(self.peek_error("trailing characters")),
        }
    }
}

fn parser(text: &str) -> Parser<'_> {
    Parser {
        data: text.as_bytes(),
        at: 0,
        depth: 0,
    }
}

pub(super) fn parse(text: &str) -> Result<Value, String> {
    let mut p = parser(text);
    let value = p.value()?;
    p.end()?;
    Ok(value)
}

/// Deserialising into a map, as `--params` is: any other value is named in
/// the error.
pub(super) fn parse_object(text: &str) -> Result<BTreeMap<String, Value>, String> {
    let mut p = parser(text);
    let other = match p.peek() {
        Some(b'{') => None,
        Some(b'[') => Some((p.at, "sequence".to_string())),
        _ => {
            let value = p.value()?;
            let found = match value {
                Value::Null => "null".to_string(),
                Value::Bool(b) => format!("boolean `{b}`"),
                Value::Unsigned(n) => format!("integer `{n}`"),
                Value::Signed(n) => format!("integer `{n}`"),
                Value::Float(n) => format!("floating point `{}`", float(n)),
                Value::Str(s) => format!("string {s:?}"),
                Value::Array(_) | Value::Object(_) => unreachable!("peeked"),
            };
            Some((p.at, found))
        }
    };
    if let Some((end, found)) = other {
        return Err(p.error_at(&format!("invalid type: {found}, expected a map"), end));
    }
    let value = p.value()?;
    p.end()?;
    match value {
        Value::Object(fields) => Ok(fields),
        _ => unreachable!("peeked"),
    }
}

/// The shortest digits which read back, laid out as serde_json does.
fn float(value: f64) -> String {
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let digits: String = mantissa.chars().filter(|&c| c != '.').collect();
    let exponent: i32 = exponent.parse().unwrap_or_default();
    let length = digits.len() as i32;
    // The position of the decimal point among the digits.
    let point = exponent + 1;
    let body = if length <= point && point <= 16 {
        format!("{digits}{}.0", "0".repeat((point - length) as usize))
    } else if 0 < point && point <= 16 {
        let (whole, part) = digits.split_at(point as usize);
        format!("{whole}.{part}")
    } else if -5 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else {
        let (first, rest) = digits.split_at(1);
        let dot = if rest.is_empty() { "" } else { "." };
        format!("{first}{dot}{rest}e{exponent:+}")
    };
    if value.is_sign_negative() {
        format!("-{body}")
    } else {
        body
    }
}

fn quote(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl Value {
    pub(super) fn str(text: impl Into<String>) -> Value {
        Value::Str(text.into())
    }

    pub(super) fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
        Value::Object(fields.map(|(k, v)| (k.to_string(), v)).into())
    }

    pub(super) fn get(&self, key: &str) -> Option<&Value> {
        self.as_object()?.get(key)
    }

    pub(super) fn as_object(&self) -> Option<&BTreeMap<String, Value>> {
        match self {
            Value::Object(fields) => Some(fields),
            _ => None,
        }
    }

    pub(super) fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub(super) fn str_at(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }

    pub(super) fn flag(&self, key: &str) -> bool {
        matches!(self.get(key), Some(Value::Bool(true)))
    }

    /// The members of an object field; nothing when it is absent.
    pub(super) fn entries(&self, key: &str) -> impl Iterator<Item = (&String, &Value)> {
        self.get(key)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
    }

    fn write(&self, indent: Option<usize>, out: &mut String) {
        let line = |depth: usize, out: &mut String| {
            out.push('\n');
            out.extend(std::iter::repeat_n(' ', depth * 2));
        };
        match self {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Unsigned(n) => {
                let _ = write!(out, "{n}");
            }
            Value::Signed(n) => {
                let _ = write!(out, "{n}");
            }
            Value::Float(n) => out.push_str(&float(*n)),
            Value::Str(s) => quote(s, out),
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if let Some(depth) = indent {
                        line(depth + 1, out);
                    }
                    item.write(indent.map(|d| d + 1), out);
                }
                if let Some(depth) = indent.filter(|_| !items.is_empty()) {
                    line(depth, out);
                }
                out.push(']');
            }
            Value::Object(fields) => {
                out.push('{');
                for (i, (key, item)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if let Some(depth) = indent {
                        line(depth + 1, out);
                    }
                    quote(key, out);
                    out.push_str(if indent.is_some() { ": " } else { ":" });
                    item.write(indent.map(|d| d + 1), out);
                }
                if let Some(depth) = indent.filter(|_| !fields.is_empty()) {
                    line(depth, out);
                }
                out.push('}');
            }
        }
    }

    pub(super) fn compact(&self) -> String {
        let mut out = String::new();
        self.write(None, &mut out);
        out
    }

    pub(super) fn pretty(&self) -> String {
        let mut out = String::new();
        self.write(Some(0), &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_print_as_serde_json_does() {
        for (text, expected) in [
            ("0", "0"),
            ("-0", "-0.0"),
            ("-7", "-7"),
            ("18446744073709551615", "18446744073709551615"),
            ("18446744073709551616", "1.8446744073709552e+19"),
            ("1.50", "1.5"),
            ("1e3", "1000.0"),
            ("0.00001", "0.00001"),
            ("0.000001", "1e-6"),
            ("1.25e-7", "1.25e-7"),
            ("1e16", "1e+16"),
            ("1e15", "1000000000000000.0"),
            ("-12.5", "-12.5"),
        ] {
            assert_eq!(parse(text).unwrap().compact(), expected, "{text}");
        }
    }

    #[test]
    fn errors_read_as_serde_json_does() {
        for (text, expected) in [
            ("[1,]", "trailing comma at line 1 column 4"),
            ("[1 2]", "expected `,` or `]` at line 1 column 4"),
            ("[", "EOF while parsing a list at line 1 column 1"),
            ("[1,", "EOF while parsing a value at line 1 column 3"),
            ("{\"a\":1 \"b\"", "expected `,` or `}` at line 1 column 8"),
            ("{\"a\"", "EOF while parsing an object at line 1 column 4"),
            ("\"a", "EOF while parsing a string at line 1 column 2"),
            ("\"\\", "EOF while parsing a string at line 1 column 2"),
            ("\"\\u12", "EOF while parsing a string at line 1 column 5"),
            ("\"\\uzzzz\"", "invalid escape at line 1 column 7"),
            ("\"\\udc00\"", "lone leading surrogate in hex escape at line 1 column 7"),
            ("\"\\ud800x\"", "unexpected end of hex escape at line 1 column 8"),
            ("\"\\ud800\\u0041\"", "lone leading surrogate in hex escape at line 1 column 13"),
            ("\"\u{1}\"", "control character (\\u0000-\\u001F) found while parsing a string at line 1 column 2"),
            ("-", "EOF while parsing a value at line 1 column 1"),
            ("-x", "invalid number at line 1 column 2"),
            ("1.", "EOF while parsing a value at line 1 column 2"),
            ("1e999", "number out of range at line 1 column 5"),
            ("nul", "EOF while parsing a value at line 1 column 3"),
        ] {
            assert_eq!(parse(text).unwrap_err(), expected, "{text}");
        }
        assert!(parse(&"[".repeat(200))
            .unwrap_err()
            .starts_with("recursion limit"));
        assert_eq!(
            parse_object("-3").unwrap_err(),
            "invalid type: integer `-3`, expected a map at line 1 column 2"
        );
    }

    #[test]
    fn text_round_trips_with_sorted_keys() {
        let text = r#"{"b":"\b\f\n\r\t\"\\\/\u0001\ud83d\ude00","a":[],"c":{}}"#;
        assert_eq!(
            parse(text).unwrap().compact(),
            "{\"a\":[],\"b\":\"\\b\\f\\n\\r\\t\\\"\\\\/\\u0001😀\",\"c\":{}}"
        );
        assert_eq!(
            parse(r#"{"a":[1,false,null]}"#).unwrap().pretty(),
            "{\n  \"a\": [\n    1,\n    false,\n    null\n  ]\n}"
        );
    }
}
