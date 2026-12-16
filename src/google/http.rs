//! Shared, bounded daemon transport for the Google and Kubernetes clients.
use crate::curl_ffi::{ApiOptions, CurlClient};
use crate::ipc::{self, Json};
use std::collections::HashSet;
use std::fmt::Write;
use std::time::{Duration, Instant};

pub const MAX_BYTES: usize = ipc::RPC_LIMIT;

pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char)
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub fn fallback() -> Json {
    Json::Object(vec![
        ("ok".into(), Json::Bool(true)),
        ("fallback".into(), Json::Bool(true)),
    ])
}

pub fn result(code: i32, stdout: String, stderr: String) -> Json {
    Json::Object(vec![
        ("ok".into(), Json::Bool(true)),
        ("fallback".into(), Json::Bool(false)),
        ("exit_code".into(), Json::Int(code as i64)),
        ("stdout".into(), Json::Str(stdout)),
        ("stderr".into(), Json::Str(ipc::redact_secrets(&stderr))),
    ])
}

pub(crate) use super::pretty;

pub fn loopback(base: &str) -> bool {
    base.trim_end_matches('/')
        .strip_prefix("http://")
        .and_then(|v| v.parse::<std::net::SocketAddr>().ok())
        .is_some_and(|addr| addr.ip().is_loopback())
}

#[derive(Debug)]
pub struct Error {
    pub status: u16,
    pub body: Json,
}

impl Error {
    /// Server diagnostics can quote an opaque credential without a Bearer
    /// prefix, including in a nested Workspace reason. Sanitize those fields
    /// before any CLI-specific formatter or JSON escaping is applied.
    pub(crate) fn from_response(status: u16, mut body: Json, token: Option<&str>) -> Self {
        fn scrub_text(text: &mut String, token: Option<&str>) {
            if let Some(t) = token {
                if text.contains(t) {
                    *text = text.replace(t, "[REDACTED]");
                }
            }
            *text = ipc::redact_secrets(text);
        }
        fn scrub(v: &mut Json, token: Option<&str>) {
            match v {
                Json::Object(fields) => {
                    for (name, value) in fields {
                        // ErrorInfo metadata keys can be user-controlled too.
                        scrub_text(name, token);
                        scrub(value, token);
                    }
                }
                Json::Str(text) => scrub_text(text, token),
                Json::Array(a) => a.iter_mut().for_each(|v| scrub(v, token)),
                _ => {}
            }
        }
        scrub(&mut body, token.filter(|s| !s.is_empty()));
        Self { status, body }
    }
    pub fn invalid() -> Self {
        Self {
            status: 0,
            body: Json::Null,
        }
    }
    pub fn message(&self) -> String {
        self.body
            .get("error")
            .unwrap_or(&self.body)
            .get_str("message")
            .map(str::to_string)
            .unwrap_or_else(|| {
                if self.status == 0 {
                    "invalid or incomplete API response".into()
                } else {
                    format!("HTTP {}", self.status)
                }
            })
    }
}

pub type Response<T> = Result<T, Error>;

/// Keep only the spacing used by the server, never an unsanitized body.
/// Some SDK diagnostics reprint the JSON including the final newline.
#[derive(Clone, Copy)]
enum JsonLayout {
    Compact,
    Spaced,
    Indented,
}

/// Only the public, reproducible parts of a 429 response. Never retain
/// arbitrary headers, user filters or continuation tokens for diagnostics.
pub(crate) struct RateLimit {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

impl RateLimit {
    fn safe(url: &str, headers: Vec<(String, String)>, token: Option<&str>) -> Option<Self> {
        let (_, query) = url.split_once('?')?;
        let safe = |s: &str| {
            !token.is_some_and(|t| !t.is_empty() && s.contains(t)) && ipc::redact_secrets(s) == s
        };
        if !query.split('&').all(|param| {
            matches!(param, "alt=json" | "filter=lifecycleState%3AACTIVE")
                || param
                    .strip_prefix("pageSize=")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        }) || !safe(url)
            || headers.len() > 16
        {
            return None;
        }
        let mut seen = HashSet::new();
        for (name, value) in &headers {
            if !matches!(
                name.as_str(),
                "date"
                    | "server"
                    | "content-length"
                    | "content-type"
                    | "cache-control"
                    | "expires"
                    | "pragma"
                    | "retry-after"
            ) || !seen.insert(name)
                || value.len() > 256
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_:/;.,= +".contains(&b))
                || !safe(value)
            {
                return None;
            }
        }
        Some(Self {
            url: url.to_owned(),
            headers,
        })
    }
}

pub struct Api<'a> {
    client: &'a mut CurlClient,
    headers: Vec<String>,
    ca_pem: Option<&'a str>,
    remaining: usize,
    started: Instant,
    cursors: HashSet<String>,
    failed_page: Option<Json>,
    error_layout: Option<(JsonLayout, bool)>,
    pub(crate) rate_limit: Option<RateLimit>,
}
impl<'a> Api<'a> {
    pub fn new(client: &'a mut CurlClient, headers: Vec<String>) -> Self {
        Self {
            client,
            headers,
            ca_pem: None,
            remaining: MAX_BYTES,
            started: Instant::now(),
            cursors: HashSet::new(),
            failed_page: None,
            error_layout: None,
            rate_limit: None,
        }
    }
    pub fn with_ca(mut self, ca: Option<&'a str>) -> Self {
        self.ca_pem = ca;
        self
    }

    pub fn accept_table(&mut self) {
        self.headers.retain(|h| !h.starts_with("Accept:"));
        self.headers.push("Accept: application/json;as=Table;v=v1;g=meta.k8s.io,application/json;as=Table;v=v1beta1;g=meta.k8s.io,application/json".into());
    }

    pub fn get(&mut self, url: &str) -> Response<Json> {
        self.read(url, None)
    }

    /// Keep the rows preceding an HTTP failure for commands that print
    /// partial results. Never attach them to transport errors, cursor
    /// cycles, rejected JSON or diagnostics. Only this request owns them.
    pub fn page(&mut self, url: &str, rows: &mut Vec<Json>) -> Response<Json> {
        self.page_with(url, || Json::Array(std::mem::take(rows)))
    }

    pub fn log_page(&mut self, base: &str, query: &Json, rows: &mut Vec<Json>) -> Response<Json> {
        self.read_page(base, Some(query.to_json_string().as_bytes()), || {
            Json::Array(std::mem::take(rows))
        })
    }

    pub fn page_with(&mut self, url: &str, previous: impl FnOnce() -> Json) -> Response<Json> {
        self.read_page(url, None, previous)
    }

    fn read_page(
        &mut self,
        url: &str,
        logs: Option<&[u8]>,
        previous: impl FnOnce() -> Json,
    ) -> Response<Json> {
        self.read(url, logs).inspect_err(|error| {
            if error.status != 0 {
                self.failed_page = Some(previous());
            }
        })
    }

    pub fn take_failed_page(&mut self) -> Option<Json> {
        self.failed_page.take()
    }

    pub fn take_failed_rows(&mut self) -> Option<Vec<Json>> {
        match self.take_failed_page()? {
            Json::Array(rows) => Some(rows),
            _ => None,
        }
    }

    pub fn error_json(&self, error: &Error) -> Option<String> {
        let (layout, newline) = self.error_layout?;
        let mut out = String::new();
        match layout {
            JsonLayout::Compact => error.body.write_to(&mut out),
            JsonLayout::Spaced => error.body.write_delimited(&mut out, ", ", ": "),
            JsonLayout::Indented => crate::gcloud::write_json_pretty(&error.body, 0, &mut out),
        }
        if newline {
            out.push('\n');
        }
        Some(out)
    }

    /// Receive one binary GCS range. Never treat a partial reply, an
    /// encoded representation or a different generation as the requested data.
    pub fn media(
        &mut self,
        url: &str,
        generation: &str,
        start: u64,
        last: u64,
        size: u64,
    ) -> Response<Vec<u8>> {
        let len = last
            .checked_sub(start)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(Error::invalid)?;
        if len > MAX_BYTES as u64 || last >= size {
            return Err(Error::invalid());
        }
        let mut headers = self.headers.clone();
        headers.retain(|s| !s.starts_with("Accept:"));
        headers.push("Accept: */*".into());
        headers.push("Accept-Encoding: identity".into());
        headers.push(format!("Range: bytes={start}-{last}"));
        let transfer_error = || Error {
            status: 0,
            body: Json::Str("incomplete object range".into()),
        };
        let response = self
            .client
            .api_get(
                url,
                &headers,
                ApiOptions {
                    max_bytes: (len as usize).max(64 * 1024),
                    timeout_ms: 30_000,
                    ca_pem: None,
                },
            )
            .map_err(|_| transfer_error())?;
        if !(200..300).contains(&response.status) {
            return Err(Error {
                status: response.status,
                body: Json::Null,
            });
        }
        let get = |name: &str| {
            response
                .headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let matched = match response.status {
            206 => get("content-range") == Some(format!("bytes {start}-{last}/{size}").as_str()),
            200 => start == 0 && len == size,
            _ => false,
        };
        if !matched
            || response.body.len() as u64 != len
            || get("x-goog-generation").is_some_and(|n| n != generation)
            || get("content-encoding").is_some_and(|s| s != "identity")
        {
            return Err(transfer_error());
        }
        Ok(response.body)
    }

    pub fn pod_logs(&mut self, url: &str) -> Response<String> {
        self.headers.retain(|h| !h.starts_with("Accept:"));
        self.headers.push("Accept: application/json, */*".into());
        String::from_utf8(self.transfer(url, None)?).map_err(|_| Error::invalid())
    }

    fn read(&mut self, url: &str, logs: Option<&[u8]>) -> Response<Json> {
        let bytes = self.transfer(url, logs)?;
        std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| Json::parse_exact(s).ok())
            .filter(|v| v.as_object().is_some())
            .ok_or_else(Error::invalid)
    }

    fn transfer(&mut self, url: &str, logs: Option<&[u8]>) -> Response<Vec<u8>> {
        self.error_layout = None;
        self.rate_limit = None;
        if self.started.elapsed() >= Duration::from_secs(30) || self.remaining == 0 {
            return Err(Error::invalid());
        }
        let options = ApiOptions {
            max_bytes: self.remaining,
            timeout_ms: 30_000u32.saturating_sub(self.started.elapsed().as_millis() as u32),
            ca_pem: self.ca_pem,
        };
        let response = match logs {
            Some(query) => self
                .client
                .list_log_entries(url, &self.headers, query, options),
            None => self.client.api_get(url, &self.headers, options),
        }
        .map_err(|_| Error {
            status: 0,
            body: Json::Str("network request failed".into()),
        })?;
        self.remaining -= response.body.len();
        if !(200..300).contains(&response.status) {
            let parsed = std::str::from_utf8(&response.body)
                .ok()
                .and_then(|s| Json::parse_exact(s).ok());
            let bytes = &response.body;
            let layout = if bytes.starts_with(b"{\n  \"error\": ") {
                Some(JsonLayout::Indented)
            } else if bytes.starts_with(b"{\"error\": {") {
                Some(JsonLayout::Spaced)
            } else if bytes.starts_with(b"{\"error\":{") {
                Some(JsonLayout::Compact)
            } else {
                None
            };
            self.error_layout = layout.map(|style| (style, bytes.ends_with(b"\n")));
            let token = self
                .headers
                .iter()
                .find_map(|h| h.strip_prefix("Authorization: Bearer "));
            if response.status == 429 {
                self.rate_limit = RateLimit::safe(url, response.headers, token);
            }
            return Err(Error::from_response(
                response.status,
                parsed.unwrap_or(Json::Null),
                token,
            ));
        }
        Ok(response.body)
    }

    pub fn remember(&mut self, next: &str) -> Response<()> {
        if self.cursors.insert(next.to_owned()) {
            Ok(())
        } else {
            // A cursor cycle is an API failure, not an unrecognized CLI
            // form. Another external invocation could loop forever.
            Err(Error {
                status: 0,
                body: Json::Str("repeated page token".into()),
            })
        }
    }

    /// Collect a Google list only after the last page, including empty pages
    /// with a continuation token. Never return a truncated success.
    pub fn list(&mut self, url: &str, key: &str) -> Response<Vec<Json>> {
        self.list_up_to(url, key, usize::MAX)
    }

    pub fn list_up_to(&mut self, url: &str, key: &str, limit: usize) -> Response<Vec<Json>> {
        self.collect(url, key, limit, None)
    }

    /// IAM and Resource Manager reduce pageSize to the remaining result
    /// limit after every response, even on a short server page.
    pub fn list_sized(
        &mut self,
        url: &str,
        key: &str,
        limit: usize,
        page_size: usize,
    ) -> Response<Vec<Json>> {
        self.collect(url, key, limit, Some(page_size))
    }

    fn collect(
        &mut self,
        url: &str,
        key: &str,
        limit: usize,
        page_size: Option<usize>,
    ) -> Response<Vec<Json>> {
        self.cursors.clear();
        self.failed_page = None;
        let mut out = Vec::new();
        let mut cursor = String::new();
        let separator = if url.contains('?') { '&' } else { '?' };
        loop {
            let mut next_url = url.to_owned();
            if let Some(size) = page_size {
                let n = size.min(limit - out.len());
                let _ = write!(next_url, "{separator}pageSize={n}");
            }
            next_url += &cursor;
            let page = self.page(&next_url, &mut out)?;
            if page
                .get("unreachable")
                .and_then(Json::as_array)
                .is_some_and(|a| !a.is_empty())
            {
                // The SDK has service-specific warnings for partial results.
                return Err(Error::invalid());
            }
            if let Some(items) = page.get(key) {
                out.extend_from_slice(items.as_array().ok_or_else(Error::invalid)?);
            }
            // GCS returns prefixes alongside objects for a delimited listing.
            if key == "items" {
                if let Some(prefixes) = page.get("prefixes") {
                    for p in prefixes.as_array().ok_or_else(Error::invalid)? {
                        out.push(Json::Str(
                            p.as_str().ok_or_else(Error::invalid)?.to_string(),
                        ));
                    }
                }
            }
            if out.len() >= limit {
                out.truncate(limit);
                break;
            }
            let Some(token) = page
                .get("nextPageToken")
                .or_else(|| page.get("metadata")?.get("continue"))
            else {
                break;
            };
            let token = token.as_str().ok_or_else(Error::invalid)?;
            if token.is_empty() {
                break;
            }
            self.remember(token)?;
            let param = if page.get("nextPageToken").is_some() {
                "pageToken"
            } else {
                "continue"
            };
            let sep = if page_size.is_some() { '&' } else { separator };
            cursor = format!("{sep}{param}={}", encode(token));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quota_diagnostics_accept_public_metadata_only() {
        let base = "https://cloudresourcemanager.googleapis.com/v1/projects?alt=json";
        let header = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        let token = Some("opaque-secret");
        assert!(RateLimit::safe(
            &format!("{base}&filter=lifecycleState%3AACTIVE&pageSize=500"),
            vec![
                header("server", "ESF"),
                header("date", "Wed, 16 Dec 2026 10:11:12 GMT"),
                header("content-type", "application/json; charset=UTF-8"),
                header("content-length", "123")
            ],
            token
        )
        .is_some());
        for suffix in [
            "&pageSize=-3",
            "&pageSize=",
            "&pageToken=opaque",
            "&filter=id%3Ddemo",
            "&q=hidden",
            "&access_token=secret",
            "&key=secret",
        ] {
            assert!(RateLimit::safe(&format!("{base}{suffix}"), vec![], token).is_none());
        }
        for fields in [
            vec![header("authorization", "Bearer example")],
            vec![header("set-cookie", "private")],
            vec![header("server", "opaque-secret")],
            vec![header("server", "ya29.value")],
            vec![header("server", "value\ninjected")],
            vec![header("server", "'value'")],
            vec![header("server", "first"), header("server", "second")],
            vec![header("server", &"x".repeat(257))],
            vec![header("server", "x"); 17],
        ] {
            assert!(RateLimit::safe(base, fields, token).is_none());
        }
        assert!(RateLimit::safe(
            "https://cloudresourcemanager.googleapis.com/v1/projects/opaque-secret?alt=json",
            vec![],
            token
        )
        .is_none());
    }

    #[test]
    fn transport_and_protocol_limits_are_distinct() {
        assert_eq!(
            encode("foo/試 #?a+=%"),
            "foo%2F%E8%A9%A6%20%23%3Fa%2B%3D%25"
        );
        for base in ["http://127.0.0.1:8080", "http://[::1]:8123/"] {
            assert!(loopback(base));
        }
        for base in [
            "http://127.0.0.1@elsewhere:8080",
            "http://127.0.0.1:8080/path",
            "https://127.0.0.1:8080",
            "http://localhost.invalid",
        ] {
            assert!(!loopback(base));
        }
        let mut c = CurlClient::new().unwrap();
        let mut api = Api::new(&mut c, Vec::new());
        api.remember("p1").unwrap();
        api.remember("p2").unwrap();
        assert!(api.remember("p1").is_err());
        let url = "http://127.0.0.1:1/never";
        api.remaining = 0;
        let e = api.get(url).unwrap_err();
        assert_eq!(e.message(), "invalid or incomplete API response");
        api.remaining = MAX_BYTES;
        api.started = Instant::now() - Duration::from_secs(31);
        assert_eq!(api.list(url, "items").unwrap_err().body, Json::Null);
        assert!(api.cursors.is_empty());
        for (code, body, expected) in [
            (401, r#"{"error":{"message":"rejected"}}"#, "rejected"),
            (403, r#"{"message":"denied"}"#, "denied"),
            (429, "{}", "HTTP 429"),
        ] {
            let error = Error {
                status: code,
                body: Json::parse(body).unwrap(),
            };
            assert_eq!(error.message(), expected);
        }
    }
}
