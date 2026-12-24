//! Which paths a robots.txt file blocks for a robot.
//!
//! Ported from robots-parser 3.0.1 (`Robots.js`), MIT, Copyright (c) 2014 Sam Clarke;
//! rewritten in Rust for rush.

use super::js;
use super::url::Url;
use std::collections::HashMap;

struct Rule {
    pattern: Vec<u8>,
    allow: bool,
    line: usize,
}

pub(super) struct Robots {
    rules: Vec<Rule>,
    /// The rules of each robot that has a group: places in `rules`.
    groups: HashMap<String, Vec<usize>>,
}

impl Robots {
    /// Only the groups of `wanted` and of `*` are kept: a file can name any number of robots.
    pub fn parse(content: &str, wanted: &[Option<&str>]) -> Robots {
        let mut robots = Robots {
            rules: Vec::new(),
            groups: HashMap::new(),
        };
        let wanted: Vec<String> = wanted
            .iter()
            .map(|w| agent_name(w.unwrap_or("*")))
            .collect();
        let mut agents: Vec<String> = Vec::new();
        let mut in_agents = false;
        for (at, line) in js::lines(content).into_iter().enumerate() {
            let line = line.split('#').next().unwrap_or_default();
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let (name, value) = (js::trim(name).to_lowercase(), js::trim(value));
            if name.is_empty() {
                continue;
            }
            let is_agent = name == "user-agent";
            if is_agent {
                if !in_agents {
                    agents.clear();
                }
                let agent = agent_name(value);
                if !value.is_empty() && wanted.contains(&agent) && !agents.contains(&agent) {
                    agents.push(agent);
                }
            }
            in_agents = is_agent;
            // A delay makes a group too, even without a rule.
            if !matches!(name.as_str(), "disallow" | "allow" | "crawl-delay") {
                continue;
            }
            let is_rule = name != "crawl-delay" && !value.is_empty();
            for agent in &agents {
                let group = robots.groups.entry(agent.clone()).or_default();
                group.extend(is_rule.then_some(robots.rules.len()));
            }
            if is_rule && !agents.is_empty() {
                robots.rules.push(Rule {
                    pattern: encoded(value),
                    allow: name == "allow",
                    line: at + 1,
                });
            }
        }
        robots
    }

    /// The rule for a URL of the site of this file.
    fn rule(&self, url: &Url, agent: Option<&str>) -> Option<&Rule> {
        let name = agent_name(agent.unwrap_or("*"));
        let group = self.groups.get(&name).or_else(|| self.groups.get("*"))?;
        let path = upper((url.pathname() + &url.search()).into_bytes());
        let mut best: Option<&Rule> = None;
        for rule in group.iter().filter_map(|at| self.rules.get(*at)) {
            let better = best.is_none_or(|best| {
                rule.pattern.len() > best.pattern.len()
                    || (rule.pattern.len() == best.pattern.len() && rule.allow && !best.allow)
            });
            // Only a rule that would win needs the slower check.
            if better && matches(&rule.pattern, &path) {
                best = Some(rule);
            }
        }
        best
    }

    pub fn is_allowed(&self, url: &Url, agent: Option<&str>) -> bool {
        self.rule(url, agent).is_none_or(|rule| rule.allow)
    }

    /// The line of the rule, from 1.
    pub fn line(&self, url: &Url, agent: Option<&str>) -> Option<usize> {
        self.rule(url, agent).map(|rule| rule.line)
    }
}

/// In lower case and without a version.
fn agent_name(agent: &str) -> String {
    let agent = agent.to_lowercase();
    js::trim(agent.split('/').next().unwrap_or_default()).to_string()
}

/// `encodeURI`, but a percent sign stays, and its two digits are in upper case.
fn encoded(pattern: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(pattern.len());
    for byte in pattern.bytes() {
        if byte.is_ascii_alphanumeric() || b"%;,/?:@&=+$-_.!~*'()#".contains(&byte) {
            out.push(byte);
        } else {
            out.extend(format!("%{byte:02X}").bytes());
        }
    }
    upper(out)
}

/// `%2f` becomes `%2F`.
fn upper(mut text: Vec<u8>) -> Vec<u8> {
    let mut at = 0;
    while at + 2 < text.len() {
        let is_code = text[at] == b'%' && text[at + 1..at + 3].iter().all(u8::is_ascii_hexdigit);
        if is_code {
            text[at + 1..at + 3].make_ascii_uppercase();
        }
        at += if is_code { 3 } else { 1 };
    }
    text
}

/// `*` stands for any text, and `$` at the end for the end of the path. `lengths` are those of
/// the starts of the path that the pattern matches so far, in order.
fn matches(pattern: &[u8], path: &[u8]) -> bool {
    let mut lengths = vec![0];
    for (at, &c) in pattern.iter().enumerate() {
        if c == b'$' && at + 1 == pattern.len() {
            return lengths.last() == Some(&path.len());
        }
        if c == b'*' {
            let first = lengths.first().copied().unwrap_or(0);
            lengths = (first..=path.len()).collect();
            continue;
        }
        lengths.retain(|length| path.get(*length) == Some(&c));
        if lengths.is_empty() {
            return false;
        }
        lengths.iter_mut().for_each(|length| *length += 1);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_robots_do_not_multiply_the_rules() {
        let agents: String = (0..500).map(|n| format!("User-agent: r{n}\n")).collect();
        let rules: String = (0..500).map(|n| format!("Disallow: /{n}\n")).collect();
        let text = format!("{agents}User-agent: *\nUser-agent: *\nUser-agent: Bot/2\n{rules}");
        let robots = Robots::parse(&text, &[None, Some("bot"), Some("other")]);
        assert_eq!((robots.rules.len(), robots.groups.len()), (500, 2));
        let url = Url::parse("http://x/499").unwrap();
        for agent in [None, Some("Bot"), Some("other")] {
            assert!(!robots.is_allowed(&url, agent));
            assert_eq!(robots.line(&url, agent), Some(1003));
        }
    }
}
