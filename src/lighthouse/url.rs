//! URLs as JavaScript's `URL` has them: https://url.spec.whatwg.org/ (027 section 7.3).

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Url {}

#[allow(clippy::unused_self)]
impl Url {
    /// `new URL(input)`; `None` when that throws.
    pub fn parse(_input: &str) -> Option<Url> {
        None
    }

    /// `new URL(input, base)`.
    pub fn join(_input: &str, _base: &str) -> Option<Url> {
        None
    }

    pub fn href(&self) -> String {
        String::new()
    }

    pub fn origin(&self) -> String {
        String::new()
    }

    /// With the colon.
    pub fn protocol(&self) -> String {
        String::new()
    }

    pub fn username(&self) -> &str {
        ""
    }

    pub fn password(&self) -> &str {
        ""
    }

    /// With the port, if it is not the default one.
    pub fn host(&self) -> String {
        String::new()
    }

    pub fn hostname(&self) -> &str {
        ""
    }

    pub fn port(&self) -> String {
        String::new()
    }

    pub fn pathname(&self) -> String {
        String::new()
    }

    /// With the question mark, or empty.
    pub fn search(&self) -> String {
        String::new()
    }

    /// With the number sign, or empty.
    pub fn hash(&self) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighthouse::tests::unit_cases;

    #[test]
    fn urls_are_those_of_node() {
        let mut failures = Vec::new();
        for case in unit_cases("urls.json") {
            let input = case.get_str("input").unwrap();
            let got = match case.get_str("base") {
                Some(base) => Url::join(input, base),
                None => Url::parse(input),
            };
            let want = case.get("url").and_then(|u| u.as_object());
            let (Some(got), Some(want)) = (&got, want) else {
                if got.is_some() != want.is_some() {
                    failures.push(format!("{case:?}: {got:?}"));
                }
                continue;
            };
            for (part, value) in want {
                let got = match part.as_str() {
                    "href" => got.href(),
                    "origin" => got.origin(),
                    "protocol" => got.protocol(),
                    "username" => got.username().into(),
                    "password" => got.password().into(),
                    "host" => got.host(),
                    "hostname" => got.hostname().into(),
                    "port" => got.port(),
                    "pathname" => got.pathname(),
                    "search" => got.search(),
                    "hash" => got.hash(),
                    _ => panic!("{part}"),
                };
                if Some(got.as_str()) != value.as_str() {
                    failures.push(format!("{input:?}: {part} {got:?}, want {value:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A page chooses its links, so their length must not matter much.
    #[test]
    fn a_long_url_does_not_take_long() {
        let start = std::time::Instant::now();
        let long = "../a%zz é/".repeat(200_000);
        assert!(Url::join(&long, "http://example.com/").is_some());
        assert!(Url::parse(&format!("http://{}/", "a.".repeat(500_000))).is_some());
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }
}
