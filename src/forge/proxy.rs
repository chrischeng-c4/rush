//! Proxy settings for one forge command, independent of the executing process.

use super::exec::{Ctx, ExecResult};
use crate::curl_ffi::CurlClient;
use crate::ipc::Json;

const ERROR: &str = "rush: unsupported forge proxy configuration\n";

pub(crate) struct ProxyPolicy {
    http: String,
    https: String,
    bypass: String,
}

impl ProxyPolicy {
    /// Match the environment lookup of the system libcurl. Empty values do
    /// not override a later name. HTTP_PROXY is deliberately not considered.
    pub(crate) fn from_caller(ctx: &Ctx<'_>) -> Option<Self> {
        let pick = |names: &[&str]| {
            names
                .iter()
                .find_map(|name| ctx.env(name).filter(|s| !s.is_empty()))
        };
        let all = pick(&["all_proxy", "ALL_PROXY"]).unwrap_or_default();
        Self::checked(
            pick(&["http_proxy"]).unwrap_or_else(|| all.clone()),
            pick(&["https_proxy", "HTTPS_PROXY"]).unwrap_or(all),
            pick(&["no_proxy", "NO_PROXY"]).unwrap_or_default(),
        )
    }

    pub(crate) fn into_json(self) -> Json {
        Json::Object(vec![
            ("http".into(), Json::Str(self.http)),
            ("https".into(), Json::Str(self.https)),
            ("bypass".into(), Json::Str(self.bypass)),
        ])
    }

    fn from_json(json: &Json) -> Option<Self> {
        let fields = json.as_object()?;
        if fields.len() != 3 {
            return None;
        }
        Self::checked(
            json.get_str("http")?.to_owned(),
            json.get_str("https")?.to_owned(),
            json.get_str("bypass")?.to_owned(),
        )
    }

    fn checked(http: String, https: String, bypass: String) -> Option<Self> {
        if !ordinary_proxy(&http)
            || !ordinary_proxy(&https)
            || !bypass.is_ascii()
            || bypass.bytes().any(|b| b.is_ascii_control() || b == b'@')
        {
            return None;
        }
        Some(Self {
            http,
            https,
            bypass,
        })
    }

    pub(crate) fn for_url(&self, url: &str) -> Option<(&str, &str)> {
        let (scheme, _) = url.split_once("://")?;
        let proxy = if scheme.eq_ignore_ascii_case("http") {
            &self.http
        } else if scheme.eq_ignore_ascii_case("https") {
            &self.https
        } else {
            return None;
        };
        Some((proxy, &self.bypass))
    }
}

/// Only plain HTTP proxy addresses are confirmed. Credentials, special
/// schemes, malformed authorities and anything resembling a URL path are
/// rejected before RPC or HTTP. The actual host lookup belongs to libcurl.
fn ordinary_proxy(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    let authority = match value.split_once("://") {
        Some((scheme, authority)) if scheme.eq_ignore_ascii_case("http") => authority,
        Some(_) => return false,
        None => value,
    };
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let Some((host, tail)) = v6.split_once(']') else {
            return false;
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':').unwrap_or(""))
        };
        (host, port)
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        if !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return false;
        }
        (host, port)
    };
    !host.is_empty()
        && port.is_none_or(|p| {
            p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n != 0)
        })
}

pub(crate) fn config_error() -> ExecResult {
    ExecResult {
        status: 1,
        stdout: Vec::new(),
        stderr: ERROR.as_bytes().to_vec(),
        local: true,
    }
}

/// The original operation names are retained for old clients. New names
/// always require a complete, valid proxy snapshot, even when it is empty.
pub(crate) fn run(
    req: &Json,
    client: &mut CurlClient,
    f: impl FnOnce(&mut CurlClient) -> Json,
) -> Json {
    let wire_op = req.get_str("op").unwrap_or("");
    if super::exec::logical_op(wire_op) == wire_op {
        return f(client);
    }
    let Some(policy) = req.get("proxy").and_then(ProxyPolicy::from_json) else {
        return Json::Object(vec![
            ("ok".into(), Json::Bool(true)),
            ("fallback".into(), Json::Bool(false)),
            ("exit_code".into(), Json::Int(1)),
            ("stdout".into(), Json::Str(String::new())),
            ("stderr".into(), Json::Str(ERROR.into())),
        ]);
    };
    client.with_forge_proxy(policy, f)
}
