//! Discovery documents: the cache gws 0.22.5 keeps, the two public addresses
//! behind it, and the only hosts a document may send a request to.
use super::report::Failure;
use super::value::{self, Value};
use crate::curl_ffi::{ApiOptions, CurlClient};
use crate::google::{http, read_text, Env};
use std::borrow::Cow;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::time::Duration;

const TTL: Duration = Duration::from_secs(86400);
const LIMIT: usize = 16 * 1024 * 1024;

/// Removes curl's own `User-Agent` and `Accept-Encoding`, which gws does not
/// send.
pub(super) const HEADERS: [&str; 2] = ["User-Agent:", "Accept-Encoding:"];

/// `https://` to a host under `googleapis.com`, with no user, port or
/// anything else which could name another host.
pub(super) fn allowed(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if url.chars().any(|c| c <= ' ' || c == '\\' || c.is_control()) {
        return false;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        && host.to_ascii_lowercase().ends_with(".googleapis.com")
}

/// The loopback server tests put in Google's place.
pub(super) enum Mock {
    None,
    At(String),
    /// Set to something else: nothing is sent anywhere.
    Refused,
}

impl Mock {
    pub(super) fn from(value: Option<&str>) -> Mock {
        match value {
            None => Mock::None,
            Some(base) if http::loopback(base) => Mock::At(base.trim_end_matches('/').into()),
            Some(_) => Mock::Refused,
        }
    }

    /// Where an allowed URL is really sent.
    pub(super) fn route(&self, url: &str) -> Option<String> {
        if !allowed(url) {
            return None;
        }
        match self {
            Mock::None => Some(url.to_string()),
            Mock::Refused => None,
            Mock::At(base) => {
                let rest = &url["https://".len()..];
                let path = &rest[rest.find(['/', '?']).unwrap_or(rest.len())..];
                Some(format!("{base}{path}"))
            }
        }
    }
}

/// gws accepts only these as an API name or version in a path.
pub(super) fn identifier(text: &str) -> bool {
    !text.is_empty()
        && !text.contains("..")
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn reason(status: u16) -> &'static str {
    match status {
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "<unknown status code>",
    }
}

pub(super) enum Loading {
    /// Leave the command to the original, with what Rush cannot handle.
    Original(Cow<'static, str>),
    Failed(Failure),
}

impl From<Failure> for Loading {
    fn from(failure: Failure) -> Loading {
        Loading::Failed(failure)
    }
}

fn read(text: &str) -> Result<Value, Loading> {
    match value::parse(text) {
        Ok(doc @ Value::Object(_)) => Ok(doc),
        Ok(_) => Err(Failure::Discovery("the Discovery Document is not an object".into()).into()),
        Err(error) => Err(Failure::Discovery(error).into()),
    }
}

/// A GET without credentials; the status and the body.
fn get(client: &mut CurlClient, url: &str) -> Result<(u16, Vec<u8>), Loading> {
    let headers: Vec<String> = HEADERS.iter().map(|h| h.to_string()).collect();
    let options = ApiOptions {
        max_bytes: LIMIT,
        timeout_ms: 30_000,
        ca_pem: None,
    };
    client
        .api_get(url, &headers, options)
        .map(|r| (r.status, r.body))
        .map_err(|e| Failure::Discovery(format!("Failed to fetch Discovery Document: {e}")).into())
}

/// Puts a new file in place of `file`: a temporary one beside it, with a name
/// nobody can guess, renamed over it. A link there is replaced, not followed.
pub(super) fn replace(file: &Path, body: &[u8], mode: u32) -> std::io::Result<()> {
    let mut noise = [0u8; 8];
    // SAFETY: the buffer is as long as the length given.
    if unsafe { libc::getentropy(noise.as_mut_ptr().cast(), noise.len()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let temp = file.with_file_name(format!(".rush-{:016x}.tmp", u64::from_ne_bytes(noise)));
    let mut new = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)?;
    let written = new
        .write_all(body)
        .and_then(|()| std::fs::rename(&temp, file));
    if written.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    written
}

/// Keeps a document; the next call fetches it again if this fails.
fn store(file: &Path, body: &[u8]) {
    let Some(dir) = file.parent() else { return };
    let made = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir);
    let _ = made.and_then(|()| replace(file, body, 0o600));
}

/// The document for `api` and `version`, cached for a day.
pub(super) fn load(env: &Env<'_>, dir: &Path, api: &str, version: &str) -> Result<Value, Loading> {
    if !identifier(api) || !identifier(version) {
        return Err(Loading::Original(Cow::Owned(format!(
            "API or version '{api}/{version}'"
        ))));
    }
    let file = dir.join("cache").join(format!("{api}_{version}.json"));
    let fresh = file
        .metadata()
        .and_then(|m| m.modified())
        .is_ok_and(|at| at.elapsed().unwrap_or_default() < TTL);
    if fresh {
        return read(
            &read_text(&file, LIMIT as u64).ok_or(Loading::Original(Cow::Borrowed(
                "unreadable Discovery cache file",
            )))?,
        );
    }
    if let Some(var) = env.transport_setting() {
        return Err(Loading::Original(Cow::Owned(format!(
            "custom proxy or CA setting ({var})"
        ))));
    }
    let mock = Mock::from(env.get("RUSH_GWS_API_BASE"));
    if matches!(mock, Mock::Refused) {
        return Err(Loading::Original(Cow::Borrowed(
            "non-loopback RUSH_GWS_API_BASE",
        )));
    }
    let mut client =
        CurlClient::new().map_err(|e| Loading::from(Failure::Discovery(e.to_string())))?;
    let first = format!("https://www.googleapis.com/discovery/v1/apis/{api}/{version}/rest");
    let second = format!("https://{api}.googleapis.com/$discovery/rest?version={version}");
    let route = |url: &str| {
        mock.route(url)
            .ok_or(Loading::Original(Cow::Borrowed("Discovery URL")))
    };
    let (mut status, mut body) = get(&mut client, &route(&first)?)?;
    if !(200..300).contains(&status) {
        (status, body) = get(&mut client, &route(&second)?)?;
    }
    if !(200..300).contains(&status) {
        return Err(Failure::Discovery(format!(
            "Failed to fetch Discovery Document for {api}/{version}: HTTP {status} {} (tried both standard and $discovery URLs)",
            reason(status)
        ))
        .into());
    }
    let text = String::from_utf8(body)
        .map_err(|_| Loading::Original(Cow::Borrowed("non-UTF-8 Discovery document")))?;
    let doc = read(&text)?;
    store(&file, text.as_bytes());
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_google_api_hosts_are_reachable() {
        for url in [
            "https://www.googleapis.com/x",
            "https://Sheets.GoogleApis.com",
            "https://a.googleapis.com?x",
        ] {
            assert!(allowed(url), "{url}");
        }
        for url in [
            "http://www.googleapis.com/",
            "https://googleapis.com/",
            "https://www.googleapis.com.evil.example/",
            "https://www.googleapis.com@evil.example/",
            "https://www.googleapis.com:8443/",
            "https://evil.example/.googleapis.com",
            "https://evil.example\\@www.googleapis.com/",
            "https://www.googleapis.com/a b",
            "https://www.googleapis.com/a\nHost: x",
            "HTTPS://www.googleapis.com/",
        ] {
            assert!(!allowed(url), "{url}");
        }
    }

    #[test]
    fn only_a_loopback_server_can_stand_in() {
        let mock = Mock::from(Some("http://127.0.0.1:9/"));
        assert_eq!(
            mock.route("https://a.googleapis.com/b?c").as_deref(),
            Some("http://127.0.0.1:9/b?c")
        );
        assert_eq!(mock.route("https://evil.example/"), None);
        for base in ["https://evil.example", "http://10.0.0.1:80"] {
            assert_eq!(
                Mock::from(Some(base)).route("https://a.googleapis.com/"),
                None
            );
        }
        assert!(identifier("reports_v1") && !identifier("v1/..") && !identifier(".."));
        assert_eq!(reason(418), "<unknown status code>");
    }
}
