//! Who serves a URL: its root domain and the known third parties (027 section 7.3).
//!
//! Ported from tldts 7.6.10 (`getDomain`), MIT, Copyright (c) 2017 Thomas Parisot, 2018
//! Rémi Berson, and from third-party-web 0.30.0 (`lib/create-entity-finder-api.js`), MIT,
//! Copyright (c) 2019 Patrick Hulce; rewritten in Rust for rush.

use super::data::{self, Data};
use super::url::Url;
use crate::ipc::Json;
use std::collections::{HashMap, HashSet};

/// The rules that say where a registered domain starts.
pub(super) struct Suffixes {
    rules: HashSet<String>,
}

impl Suffixes {
    pub fn load() -> Result<Suffixes, String> {
        let rules = data::text(Data::Suffixes)?;
        Ok(Suffixes {
            rules: rules.lines().map(str::to_string).collect(),
        })
    }

    /// `UrlUtils.getRootDomain`: `example.co.uk` of `a.example.co.uk`, or the host itself.
    /// For http and https: tldts reads `example.com:80`, whose scheme is `example.com`, as a
    /// host.
    pub fn root_domain(&self, url: &Url) -> String {
        let host = url.hostname();
        self.domain(host).unwrap_or(host).to_string()
    }

    /// `getDomain` of tldts for the host of a URL, which is in lower case and ASCII.
    fn domain<'a>(&self, host: &'a str) -> Option<&'a str> {
        let host = host.trim_end_matches('.');
        // A host that ends in a number is an address or is not valid, for tldts too. The URL
        // parser lets it through only with several dots at the end.
        let last = host.rsplit('.').next().unwrap_or(host);
        let number = match last.strip_prefix("0x") {
            Some(hex) => hex.bytes().all(|b| b.is_ascii_hexdigit()),
            None => !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()),
        };
        if host.starts_with('[') || number || !valid(host) {
            return None;
        }
        let suffix = self.suffix(host);
        // One dot at the start is allowed, and is no part of a name.
        let name = host.strip_prefix('.').unwrap_or(host);
        if suffix.len() == name.len() {
            return None;
        }
        let before = &host[..host.len() - suffix.len() - 1];
        Some(match before.rfind('.') {
            Some(dot) => &host[dot + 1..],
            None => host,
        })
    }

    fn suffix<'a>(&self, host: &'a str) -> &'a str {
        // These have no longer rules that matter here, and tldts does not look further.
        for ending in ["com", "org", "edu", "gov", "net", "de"] {
            let rest = host.strip_suffix(ending);
            if host.len() > 3 && rest.is_some_and(|r| r.ends_with('.')) {
                return ending;
            }
        }
        // The longest rule wins; an exception wins over all, and is one label shorter.
        let mut found = None;
        let mut end = host.len();
        loop {
            let start = host[..end].rfind('.').map_or(0, |dot| dot + 1);
            let name = &host[start..];
            if self.rules.contains(&format!("!{name}")) {
                return &host[end + 1..];
            }
            let wildcard = || {
                start < end
                    && end < host.len()
                    && self.rules.contains(&format!("*{}", &host[end..]))
            };
            if self.rules.contains(name) || wildcard() {
                found = Some(name);
            }
            if start == 0 {
                break;
            }
            end = start - 1;
        }
        found.unwrap_or_else(|| host.rsplit('.').next().unwrap_or(host))
    }
}

/// `isValidHostname` of tldts, for ASCII.
fn valid(host: &str) -> bool {
    let labels = host.strip_prefix('.').unwrap_or(host);
    host.len() <= 255
        && labels.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
        })
}

/// A company or product that serves files to other sites.
#[derive(Debug)]
pub(super) struct Entity {
    pub name: String,
    pub homepage: Option<String>,
    pub category: String,
}

pub(super) struct Entities {
    entities: Vec<Entity>,
    /// The entity of a domain, of the domains below `*.a.example.com`, and of those below
    /// `*.example.com`.
    by_domain: HashMap<String, usize>,
    by_subdomain: HashMap<String, usize>,
    by_root: HashMap<String, usize>,
}

impl Entities {
    pub fn load() -> Result<Entities, String> {
        let list = Json::parse(&data::text(Data::Entities)?)?;
        let mut out = Entities {
            entities: Vec::new(),
            by_domain: HashMap::new(),
            by_subdomain: HashMap::new(),
            by_root: HashMap::new(),
        };
        for item in list.as_array().unwrap_or_default() {
            let at = out.entities.len();
            let text = |key| item.get_str(key).map(str::to_string);
            out.entities.push(Entity {
                name: text("name").unwrap_or_default(),
                homepage: text("homepage"),
                category: text("category").unwrap_or_default(),
            });
            let domains = item.get("domains").and_then(Json::as_array);
            for domain in domains.unwrap_or_default().iter().filter_map(Json::as_str) {
                out.by_domain.insert(domain.into(), at);
                if let Some(parent) = domain.strip_prefix("*.") {
                    let is_root = root_of(parent) == parent;
                    let map = match is_root {
                        true => &mut out.by_root,
                        false => &mut out.by_subdomain,
                    };
                    map.insert(parent.into(), at);
                }
            }
        }
        Ok(out)
    }

    /// `thirdPartyWeb.getEntity`. The same party is always the same reference.
    pub fn find(&self, url: &str) -> Option<&Entity> {
        let domain = domain_in(url)?;
        let root = match is_ip(domain) {
            true => domain,
            false => root_of(domain),
        };
        let mut found = self.by_domain.get(domain);
        let mut name = domain;
        while found.is_none() && name.len() > root.len() {
            found = self.by_subdomain.get(name);
            name = name.split_once('.').map_or("", |(_, rest)| rest);
        }
        let at = found.or_else(|| self.by_root.get(root))?;
        self.entities.get(*at)
    }
}

/// The first text of `url` that looks like a domain:
/// `/(?:[a-z0-9.-]+\.[a-z0-9]+|localhost)/i`, or else what is after `://`.
fn domain_in(url: &str) -> Option<&str> {
    if url.encode_utf16().count() > 10000 || url.starts_with("data:") {
        return None;
    }
    let in_name = |b: u8| b.is_ascii_alphanumeric() || b == b'.' || b == b'-';
    let bytes = url.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        if !in_name(bytes[start]) {
            start += 1;
            continue;
        }
        let run = bytes[start..].iter().take_while(|b| in_name(**b)).count();
        let text = &url[start..start + run];
        // The last dot that has a name before it and a letter or digit after it.
        let dot = (1..run.saturating_sub(1)).rev().find(|i| {
            text.as_bytes()[*i] == b'.' && text.as_bytes()[i + 1].is_ascii_alphanumeric()
        });
        if let Some(dot) = dot {
            let tail = text.as_bytes()[dot + 1..]
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric())
                .count();
            return Some(&text[..dot + 1 + tail]);
        }
        if let Some(at) = text.to_ascii_lowercase().find("localhost") {
            return Some(&text[at..at + "localhost".len()]);
        }
        start += run;
    }
    let (_, rest) = url.split_once("://")?;
    let end = rest.find('/').unwrap_or(rest.len());
    let host = &rest[..end];
    let host = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    (!host.is_empty() && !host.contains(char::is_whitespace)).then_some(host)
}

fn is_ip(domain: &str) -> bool {
    let parts: Vec<&str> = domain.split('.').collect();
    let number = |p: &&str| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    parts.len() == 4 && parts.iter().all(number)
}

/// `/[^.]+\.([^.]+|(gov|com|co|ne)\.\w{2})$/i`: the last two labels, or three for `.co.uk`
/// and its like. This is not the root domain of `Suffixes`.
fn root_of(domain: &str) -> &str {
    let labels: Vec<&str> = domain.split('.').collect();
    let from = |count: usize| {
        let tail: usize = labels[labels.len() - count..]
            .iter()
            .map(|l| l.len() + 1)
            .sum();
        &domain[domain.len() + 1 - tail..]
    };
    if let [.., name, second, last] = labels[..] {
        let country = last.len() == 2
            && last.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && ["gov", "com", "co", "ne"].contains(&second.to_ascii_lowercase().as_str());
        if country && !name.is_empty() {
            return from(3);
        }
    }
    match labels[..] {
        [.., name, last] if !name.is_empty() && !last.is_empty() => from(2),
        _ => domain,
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
