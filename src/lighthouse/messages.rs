//! The messages of a report in the language of the run (027 section 7.2).
//!
//! Ported from Lighthouse 13.9.1 (`shared/localization/format.js`), Apache-2.0,
//! Copyright 2021 Google LLC; rewritten in Rust for rush. The part of the ICU message
//! syntax that the messages use is written from its documentation.

use crate::ipc::Json;

/// The messages of one language.
pub(super) struct Catalog {}

impl Catalog {
    /// `locale` is `en-US` or `zh-TW`.
    pub fn load(_locale: &str) -> Result<Catalog, String> {
        Err("not implemented".into())
    }

    /// The message of `id` (`path | name`) with its values, or `None` when this language
    /// does not have it.
    pub fn format(&self, _id: &str, _values: &[(String, Json)]) -> Result<Option<String>, String> {
        Err("not implemented".into())
    }

    /// Every message: its id and its text before the values are put in.
    pub fn all(&self) -> impl Iterator<Item = (&str, &str)> {
        [].into_iter()
    }
}

/// Put `values` into `message`, which is in ICU syntax.
fn format(_message: &str, _values: &[(String, Json)]) -> Result<String, String> {
    Err("not implemented".into())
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
            for (id, message) in catalog.all() {
                if !message.contains(['{', '\\']) {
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
