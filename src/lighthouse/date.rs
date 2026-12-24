//! `Date.parse` of V8, for the `unavailable_after` directive (027 section 7.4).

/// The time in milliseconds since 1970, or `None` for an invalid date. `utc` turns a local
/// time into UTC, both in milliseconds.
pub(super) fn parse(_text: &str, _utc: impl Fn(i64) -> i64) -> Option<i64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighthouse::tests::unit_cases;

    #[test]
    fn dates_are_those_of_node() {
        let mut failures = Vec::new();
        for case in unit_cases("dates.json") {
            let text = case.get_str("text").unwrap();
            let got = parse(text, |local| local);
            if got != case.get("time").and_then(|t| t.as_i64()) {
                failures.push(format!("{case:?}: {got:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
