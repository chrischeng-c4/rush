//! The `Link` header of a response (027 section 7.5).

use crate::ipc::Json;

/// The links of a header, or why it is not one.
pub(super) fn parse(_header: &str) -> Result<Vec<Json>, String> {
    Err("not written yet".into())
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
