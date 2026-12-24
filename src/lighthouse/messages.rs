//! The messages of a report in the language of the run (027 section 7.2).
//!
//! Ported from Lighthouse 13.9.1 (`shared/localization/format.js`), Apache-2.0,
//! Copyright 2021 Google LLC; rewritten in Rust for rush. The part of the ICU message
//! syntax that the messages use is written from its documentation.

use super::data::{self, Data};
use crate::ipc::Json;
use std::collections::HashMap;

/// The messages of one language.
pub(super) struct Catalog {
    messages: HashMap<String, String>,
}

impl Catalog {
    /// `locale` is `en-US` or `zh-TW`.
    pub fn load(locale: &str) -> Result<Catalog, String> {
        let data = match locale {
            "en-US" => Data::EnUs,
            "zh-TW" => Data::ZhTw,
            _ => return Err(format!("Unsupported locale '{locale}'")),
        };
        let Json::Object(entries) = Json::parse(&data::text(data)?)? else {
            return Err(format!("the messages of {locale} are not an object"));
        };
        let messages = entries
            .into_iter()
            .filter_map(|(id, entry)| Some((id, entry.get_str("message")?.to_string())))
            .collect();
        Ok(Catalog { messages })
    }

    /// The message of `id` (`path | name`) with its values, or `None` when this language
    /// does not have it.
    pub fn format(&self, id: &str, values: &[(String, Json)]) -> Result<Option<String>, String> {
        self.messages
            .get(id)
            .map(|message| format(message, values))
            .transpose()
    }

    /// Every message: its id and its text before the values are put in.
    pub fn all(&self) -> impl Iterator<Item = (&str, &str)> {
        self.messages
            .iter()
            .map(|(id, message)| (id.as_str(), message.as_str()))
    }
}

/// Put `values` into `message`, which is in ICU syntax.
fn format(message: &str, values: &[(String, Json)]) -> Result<String, String> {
    let message = &escape(message);
    let mut parser = Parser {
        message,
        text: message.chars().collect(),
        at: 0,
        values,
        used: Vec::new(),
    };
    let out = parser.message(0, None)?;
    // `errorCode` is always allowed: `LighthouseError` gives it to every message.
    match values
        .iter()
        .find(|(name, _)| name != "errorCode" && !parser.used.contains(name))
    {
        Some((name, _)) => Err(format!(
            "Provided value \"{name}\" does not match any placeholder in ICU message \"{message}\""
        )),
        None => Ok(out),
    }
}

/// The messages escape a brace with a backslash; ICU does it with quotes.
fn escape(message: &str) -> String {
    message
        .replace('\'', "''")
        .replace("\\{", "'{")
        .replace("\\}", "'}")
}

/// Reads a message and writes the result at the same time. All branches of a plural are
/// read, so that a wrong message is an error whatever its values are.
struct Parser<'a> {
    message: &'a str,
    text: Vec<char>,
    at: usize,
    values: &'a [(String, Json)],
    used: Vec<String>,
}

impl Parser<'_> {
    fn wrong<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("ICU Message \"{}\" {what}", self.message))
    }

    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }

    fn skip_spaces(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.at += 1;
        }
    }

    fn expect(&mut self, want: char) -> Result<(), String> {
        self.skip_spaces();
        if self.peek() != Some(want) {
            return self.wrong(&format!("no '{want}' at {}", self.at));
        }
        self.at += 1;
        Ok(())
    }

    /// A name, a type, a style or the selector of a branch.
    fn word(&mut self) -> Result<String, String> {
        self.skip_spaces();
        let start = self.at;
        while self
            .peek()
            .is_some_and(|c| !c.is_whitespace() && !matches!(c, ',' | '{' | '}'))
        {
            self.at += 1;
        }
        if start == self.at {
            return self.wrong(&format!("no name at {start}"));
        }
        Ok(self.text[start..self.at].iter().collect())
    }

    /// Text and arguments up to the end, or to the brace that ends a branch. `count` is
    /// what `#` stands for.
    fn message(&mut self, depth: usize, count: Option<f64>) -> Result<String, String> {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            match c {
                '}' if depth > 0 => return Ok(out),
                '{' if depth > 3 => return self.wrong("too deep"),
                '{' => {
                    self.at += 1;
                    let value = self.argument(depth)?;
                    out.push_str(&value);
                }
                '#' if count.is_some() => {
                    self.at += 1;
                    out.push_str(&decimal(count.unwrap_or_default(), 0, 3));
                }
                '\'' => {
                    self.at += 1;
                    self.quote(count.is_some(), &mut out);
                }
                c => {
                    self.at += 1;
                    out.push(c);
                }
            }
        }
        match depth {
            0 => Ok(out),
            _ => self.wrong("a branch without an end"),
        }
    }

    /// After a quote: two are one, and one before syntax quotes all up to the next one.
    fn quote(&mut self, in_plural: bool, out: &mut String) {
        match self.peek() {
            Some('\'') => self.at += 1,
            Some('{' | '}' | '<' | '>') => return self.quoted(out),
            Some('#') if in_plural => return self.quoted(out),
            _ => {}
        }
        out.push('\'');
    }

    fn quoted(&mut self, out: &mut String) {
        while let Some(c) = self.peek() {
            self.at += 1;
            if c == '\'' {
                if self.peek() != Some('\'') {
                    return;
                }
                self.at += 1;
            }
            out.push(c);
        }
    }

    /// After `{`: an argument and its closing brace.
    fn argument(&mut self, depth: usize) -> Result<String, String> {
        let name = self.word()?;
        let Some((_, value)) = self.values.iter().find(|(n, _)| *n == name) else {
            return self.wrong(&format!(
                "contains a value reference (\"{name}\") that wasn't provided"
            ));
        };
        self.used.push(name.clone());
        self.skip_spaces();
        if self.peek() == Some('}') {
            self.at += 1;
            return Ok(match value {
                Json::Str(text) => text.clone(),
                Json::Float(number) => javascript(*number),
                other => other.to_json_string(),
            });
        }
        self.expect(',')?;
        let kind = self.word()?;
        let Some(number) = value.as_f64() else {
            return self.wrong(&format!(
                "contains a numeric reference (\"{name}\") but provided value was not a number"
            ));
        };
        self.expect(',')?;
        match kind.as_str() {
            "number" => {
                let style = self.word()?;
                self.expect('}')?;
                // `_preformatValues` and the formats of Lighthouse.
                match style.as_str() {
                    "bytes" => Ok(decimal(number / 1024.0, 0, 0)),
                    "milliseconds" => Ok(decimal(round(number / 10.0) * 10.0, 0, 0)),
                    "seconds" if name == "timeInMs" => {
                        Ok(decimal(round(number / 100.0) / 10.0, 1, 1))
                    }
                    "seconds" => Ok(decimal(number, 1, 1)),
                    _ => self.wrong(&format!("the number style '{style}' is not supported")),
                }
            }
            "plural" => self.plural(number, depth),
            _ => self.wrong(&format!("the type '{kind}' is not supported")),
        }
    }

    /// The branches of a plural and its closing brace. In English and in Chinese the
    /// messages have only exact numbers and `other`.
    fn plural(&mut self, number: f64, depth: usize) -> Result<String, String> {
        let mut exact = None;
        let mut other = None;
        loop {
            self.skip_spaces();
            if self.peek() == Some('}') {
                self.at += 1;
                break;
            }
            let selector = self.word()?;
            self.expect('{')?;
            let text = self.message(depth + 1, Some(number))?;
            self.expect('}')?;
            if selector == "other" {
                other = Some(text);
                continue;
            }
            match selector
                .strip_prefix('=')
                .and_then(|n| n.parse::<f64>().ok())
            {
                Some(n) if n == number => exact = Some(text),
                Some(_) => {}
                None => return self.wrong(&format!("the plural '{selector}' is not supported")),
            }
        }
        match (exact, other) {
            (_, None) => self.wrong("a plural without 'other'"),
            (exact, Some(other)) => Ok(exact.unwrap_or(other)),
        }
    }
}

/// `String(n)`.
fn javascript(n: f64) -> String {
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

/// `Math.round`: a half goes up, and what a negative number becomes has its sign, even 0.
fn round(n: f64) -> f64 {
    let floor = n.floor();
    let rounded = if n - floor >= 0.5 { floor + 1.0 } else { floor };
    rounded.abs().copysign(n)
}

/// `Intl.NumberFormat` in English and in Chinese: groups of three digits, and from `least`
/// to `most` digits after the point. It rounds the shortest decimal form of the number, a
/// half away from zero.
fn decimal(n: f64, least: usize, most: usize) -> String {
    if !n.is_finite() {
        return if n.is_nan() {
            "NaN"
        } else if n > 0.0 {
            "∞"
        } else {
            "-∞"
        }
        .into();
    }
    let text = n.abs().to_string();
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    let mut digits: Vec<u8> = whole.bytes().chain(part.bytes().take(most)).collect();
    if part.as_bytes().get(most).is_some_and(|&d| d >= b'5') {
        let mut at = digits.len();
        loop {
            if at == 0 {
                digits.insert(0, b'1');
                break;
            }
            at -= 1;
            if digits[at] != b'9' {
                digits[at] += 1;
                break;
            }
            digits[at] = b'0';
        }
    }
    let point = digits.len() - part.len().min(most);
    let (whole, part) = digits.split_at(point);
    let mut part = part.to_vec();
    while part.len() > least && part.last() == Some(&b'0') {
        part.pop();
    }
    part.resize(part.len().max(least), b'0');

    let mut out = String::new();
    if n.is_sign_negative() {
        out.push('-');
    }
    for (i, digit) in whole.iter().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*digit as char);
    }
    if !part.is_empty() {
        out.push('.');
        out.extend(part.iter().map(|&d| d as char));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighthouse::tests::unit_cases;

    #[test]
    fn messages_are_those_of_official_lighthouse() {
        let mut failures = Vec::new();
        for locale in ["en-US", "zh-TW"] {
            let catalog = Catalog::load(locale).unwrap();
            for case in unit_cases("messages.json") {
                if case.get_str("locale") != Some(locale) {
                    continue;
                }
                let id = case.get_str("id").unwrap();
                let values = case.get("values").unwrap().as_object().unwrap();
                let got = catalog.format(id, values);
                if got.as_ref().ok().and_then(|t| t.as_deref()) != case.get_str("text") {
                    failures.push(format!("{case:?}: {got:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The recorded cases have each message with a brace or a backslash; the others are
    /// their own text.
    #[test]
    fn a_message_without_syntax_is_its_own_text() {
        for (locale, count) in [("en-US", 1284), ("zh-TW", 1274)] {
            let catalog = Catalog::load(locale).unwrap();
            assert_eq!(catalog.all().count(), count, "{locale}");
            let cases = unit_cases("messages.json");
            for (id, message) in catalog.all() {
                if message.contains(['{', '\\']) {
                    let recorded = cases.iter().any(|case| {
                        case.get_str("locale") == Some(locale) && case.get_str("id") == Some(id)
                    });
                    assert!(recorded, "{locale}: no case of {id}");
                } else {
                    let got = catalog.format(id, &[]).unwrap();
                    assert_eq!(got.as_deref(), Some(message), "{id}");
                }
            }
        }
    }

    #[test]
    fn a_language_without_the_message_says_so() {
        let catalog = Catalog::load("zh-TW").unwrap();
        assert_eq!(catalog.format("core/x.js | nothing", &[]), Ok(None));
    }

    #[test]
    fn values_must_agree_with_the_message() {
        let value = |name: &str| (name.to_string(), Json::Str("v".into()));
        assert_eq!(format("a {x}", &[value("x")]).as_deref(), Ok("a v"));
        assert!(format("a {x}", &[]).unwrap_err().contains("x"));
        assert!(format("a", &[value("y")]).unwrap_err().contains("y"));
        // `LighthouseError` always gives this one.
        assert_eq!(format("a", &[value("errorCode")]).as_deref(), Ok("a"));
        assert!(format("{x, number, bytes}", &[value("x")]).is_err());
    }

    /// The results of `String()` in Node.
    #[test]
    fn a_number_without_a_format_is_that_of_javascript() {
        for (n, want) in [
            (404.0, "404"),
            (0.5, "0.5"),
            (-0.0, "0"),
            (1e21, "1e+21"),
            (-1.5e21, "-1.5e+21"),
            (123456789012345680000.0, "123456789012345680000"),
            (1e-6, "0.000001"),
            (1.5e-7, "1.5e-7"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            let values = [("x".to_string(), Json::Float(n))];
            assert_eq!(format("{x}", &values).as_deref(), Ok(want));
        }
    }

    #[test]
    fn an_error_has_the_message_as_official_prints_it() {
        assert_eq!(
            format("it's {x}", &[]).unwrap_err(),
            "ICU Message \"it''s {x}\" contains a value reference (\"x\") that wasn't provided"
        );
    }

    /// The results of `Intl.NumberFormat` in Node.
    #[test]
    fn numbers_are_those_of_intl() {
        for (n, least, most, want) in [
            (1.005, 0, 2, "1.01"),
            (2.5, 0, 0, "3"),
            (-1234.5, 0, 0, "-1,235"),
            (0.35, 0, 1, "0.4"),
            (1234567.25, 1, 1, "1,234,567.3"),
            (1234.5678, 0, 3, "1,234.568"),
            (999.96, 1, 1, "1,000.0"),
            (5.0, 1, 1, "5.0"),
            (1e21, 0, 3, "1,000,000,000,000,000,000,000"),
            (-0.0, 0, 0, "-0"),
        ] {
            assert_eq!(decimal(n, least, most), want, "{n}");
        }
    }

    #[test]
    fn syntax_that_no_message_uses_is_an_error() {
        let one = [("x".to_string(), Json::Int(1))];
        for message in [
            "{x, select, a {b} other {c}}",
            "{x, number, percent}",
            "{x, number}",
            "{x, plural, one {b} other {c}}",
            "{x, plural, =2 {b}}",
            "{x",
            "{x, plural, =1 {b}",
            "{}",
        ] {
            assert!(format(message, &one).is_err(), "{message}");
        }
    }
}
