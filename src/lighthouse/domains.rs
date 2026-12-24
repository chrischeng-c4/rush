//! Who serves a URL: its root domain and the known third parties (027 section 7.3).
//!
//! Ported from tldts 7.6.10 (`getDomain`), MIT, Copyright (c) 2017 Thomas Parisot, 2018
//! Rémi Berson, and from third-party-web 0.30.0 (`lib/create-entity-finder-api.js`), MIT,
//! Copyright (c) 2019 Patrick Hulce; rewritten in Rust for rush.

use super::url::Url;

/// The rules that say where a registered domain starts.
pub(super) struct Suffixes {}

impl Suffixes {
    pub fn load() -> Result<Suffixes, String> {
        Err("not implemented".into())
    }

    /// `UrlUtils.getRootDomain`: `example.co.uk` of `a.example.co.uk`, or the host itself.
    pub fn root_domain(&self, _url: &Url) -> String {
        String::new()
    }
}

/// A company or product that serves files to other sites.
#[derive(Debug)]
pub(super) struct Entity {
    pub name: String,
    pub homepage: Option<String>,
    pub category: String,
}

pub(super) struct Entities {}

impl Entities {
    pub fn load() -> Result<Entities, String> {
        Err("not implemented".into())
    }

    /// `thirdPartyWeb.getEntity`.
    pub fn find(&self, _url: &str) -> Option<&Entity> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighthouse::tests::unit_cases;

    #[test]
    fn root_domains_and_entities_are_those_of_official_lighthouse() {
        let suffixes = Suffixes::load().unwrap();
        let entities = Entities::load().unwrap();
        let mut failures = Vec::new();
        for case in unit_cases("domains.json") {
            let url = case.get_str("url").unwrap();
            let root = suffixes.root_domain(&Url::parse(url).unwrap());
            if Some(root.as_str()) != case.get_str("rootDomain") {
                failures.push(format!("{case:?}: {root:?}"));
            }
            let got = entities.find(url);
            let want = case.get("entity").filter(|e| e.as_object().is_some());
            let same = match (got, want) {
                (None, None) => true,
                (Some(got), Some(want)) => {
                    Some(got.name.as_str()) == want.get_str("name")
                        && got.homepage.as_deref() == want.get_str("homepage")
                        && Some(got.category.as_str()) == want.get_str("category")
                }
                _ => false,
            };
            if !same {
                failures.push(format!("{case:?}: {got:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
