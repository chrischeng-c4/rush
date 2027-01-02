//! Where gws 0.22.5 keeps its configuration, which credentials win, and how
//! an access token is obtained and cached. Token handling runs in the client
//! process; the daemon only ever receives the short-lived access token.
//! Ported in part from gws (Apache-2.0, Copyright 2026 Google LLC):
//! crates/google-workspace-cli/src/auth.rs.
use super::encoding::{base64_decode, base64_url, form};
use super::keychain::Keychain;
use super::store::{Error, Keyring, Store};
use crate::curl_ffi::CurlClient;
use crate::google::{http, read_text, Env};
use crate::ipc::Json;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use std::borrow::Cow;
use std::path::{Path, PathBuf};

const USER_TOKEN_URI: &str = "https://accounts.google.com/o/oauth2/token";
/// The loopback stand-in for Google's OAuth hosts, honoured by debug builds
/// only. A release build that sees it sends nothing anywhere.
const TEST_BASE: &str = "RUSH_GWS_OAUTH_BASE";
const LIMIT: u64 = 1024 * 1024;

pub(super) fn config_dir(env: &Env<'_>) -> Option<PathBuf> {
    if let Some(dir) = env.get("GOOGLE_WORKSPACE_CLI_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    let home = Path::new(env.nonempty("HOME")?);
    let primary = home.join(".config/gws");
    let legacy = home.join("Library/Application Support/gws");
    Some(if !primary.exists() && legacy.exists() {
        legacy
    } else {
        primary
    })
}

pub(super) fn backend(env: &Env<'_>, warnings: &mut String) -> &'static str {
    let value = env
        .get("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND")
        .unwrap_or_default()
        .to_lowercase();
    match value.as_str() {
        "file" => "file",
        "keyring" | "" => "keyring",
        other => {
            warnings.push_str(&format!("Warning: unknown GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=\"{other}\", defaulting to \"keyring\". Valid values: \"keyring\", \"file\".\n"));
            "keyring"
        }
    }
}

pub(super) fn store<'a>(env: &Env<'_>, dir: &'a Path, backend: &str) -> Store<'a> {
    let keyring = (backend == "keyring").then(|| {
        Box::new(Keychain {
            keychain: std::ptr::null_mut(),
            service: "gws-cli",
            account: env
                .get("USER")
                .or_else(|| env.get("USERNAME"))
                .unwrap_or("unknown-user")
                .to_string(),
            // A dialog needs someone at the terminal to answer it.
            interactive: crate::sys::isatty(0) && crate::sys::isatty(2),
        }) as Box<dyn Keyring>
    });
    Store {
        dir,
        keyring,
        used: Default::default(),
        exposed: Default::default(),
        opened: Default::default(),
    }
}

/// Google's endpoint, or the test stand-in for it.
pub(super) fn endpoint(env: &Env<'_>, url: &str) -> Option<String> {
    let Some(base) = env.nonempty(TEST_BASE) else {
        return Some(url.to_string());
    };
    if !cfg!(debug_assertions) || !http::loopback(base) {
        return None;
    }
    let path = url.strip_prefix("https://")?.split_once('/')?.1;
    Some(format!("{}/{path}", base.trim_end_matches('/')))
}

/// A service account's key names its token endpoint. Only Google's may
/// receive a signed assertion.
fn allowed_token_uri(env: &Env<'_>, uri: &str) -> bool {
    let plain = |host: &str| {
        host.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    };
    if let Some(rest) = uri.strip_prefix("https://") {
        let host = rest.split('/').next().unwrap_or_default();
        return plain(host) && (host == "accounts.google.com" || host.ends_with(".googleapis.com"));
    }
    cfg!(debug_assertions)
        && env.nonempty(TEST_BASE).is_some()
        && uri.strip_prefix("http://").is_some_and(|rest| {
            http::loopback(&format!(
                "http://{}",
                rest.split('/').next().unwrap_or_default()
            ))
        })
}

pub(super) enum Credential {
    User {
        client_id: String,
        client_secret: String,
        refresh_token: String,
    },
    Service {
        email: String,
        private_key: String,
        token_uri: String,
    },
}

fn parse(text: &str) -> Option<Credential> {
    let json = Json::parse_exact(text).ok()?;
    let get = |key: &str| json.get_str(key).map(str::to_string);
    if json.get_str("type") == Some("service_account") {
        return Some(Credential::Service {
            email: get("client_email")?,
            private_key: get("private_key")?,
            token_uri: get("token_uri")?,
        });
    }
    get("type")?;
    Some(Credential::User {
        client_id: get("client_id")?,
        client_secret: get("client_secret")?,
        refresh_token: get("refresh_token")?,
    })
}

fn parse_file(path: &Path) -> Option<Credential> {
    parse(&read_text(path, LIMIT)?)
}

/// Why there is no token.
pub(super) enum Failure {
    /// The original can handle this call, with why Rush did not.
    Fallback(Cow<'static, str>),
    /// No credential of any kind is configured.
    Missing,
    /// The stored login cannot be decrypted. The original would delete it, so
    /// this is reported instead: what was printed so far, and the message.
    Undecryptable(String, String),
}

enum Loaded {
    Credential(Credential),
    KeychainUnavailable,
    Undecryptable(&'static str),
}

/// The first source that exists wins, even if it turns out to be unusable.
fn load(env: &Env<'_>, store: &Store<'_>) -> Option<Loaded> {
    let explicit = |name: &str| env.get(name).map(PathBuf::from);
    if let Some(path) = explicit("GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE") {
        return parse_file(&path).map(Loaded::Credential);
    }
    let encrypted = store.dir.join("credentials.enc");
    if encrypted.exists() {
        return match store.decrypt(&std::fs::read(encrypted).ok()?) {
            Ok(plain) => parse(std::str::from_utf8(&plain).ok()?).map(Loaded::Credential),
            Err(Error::Unavailable) => Some(Loaded::KeychainUnavailable),
            Err(error) => Some(Loaded::Undecryptable(error.message())),
        };
    }
    unencrypted(env, store).map(Loaded::Credential)
}

/// Whether any source of credentials is present, usable or not.
fn configured(env: &Env<'_>, dir: &Path) -> bool {
    let named = [
        "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE",
        "GOOGLE_APPLICATION_CREDENTIALS",
    ];
    let adc = env
        .get("HOME")
        .map(|home| Path::new(home).join(".config/gcloud/application_default_credentials.json"));
    named.iter().any(|name| env.get(name).is_some())
        || dir.join("credentials.enc").exists()
        || dir.join("credentials.json").exists()
        || adc.is_some_and(|path| path.exists())
}

fn unencrypted(env: &Env<'_>, store: &Store<'_>) -> Option<Credential> {
    let explicit = |name: &str| env.get(name).map(PathBuf::from);
    let plain = store.dir.join("credentials.json");
    if plain.exists() {
        return parse_file(&plain).filter(|c| matches!(c, Credential::User { .. }));
    }
    if let Some(path) = explicit("GOOGLE_APPLICATION_CREDENTIALS") {
        return parse_file(&path);
    }
    parse_file(
        &Path::new(env.get("HOME")?).join(".config/gcloud/application_default_credentials.json"),
    )
}

pub(super) fn now() -> i64 {
    unsafe { libc::time(std::ptr::null_mut()) }
}

/// The `time` crate's serde form: year, day of the year, time, offset.
fn timestamp(at: i64) -> Json {
    let time = at as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&time, &mut tm) };
    let fields = [
        tm.tm_year + 1900,
        tm.tm_yday + 1,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        0,
        0,
        0,
        0,
    ];
    Json::Array(fields.iter().map(|&n| Json::Int(n.into())).collect())
}

fn epoch(value: &Json) -> Option<i64> {
    let fields: Vec<i64> = value
        .as_array()?
        .iter()
        .map(|v| match v {
            Json::Int(n) => Some(*n),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let [year, day, hour, minute, second, _, off_h, off_m, off_s] = fields[..] else {
        return None;
    };
    if !(1970..=9999).contains(&year) || !(1..=366).contains(&day) {
        return None;
    }
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = (year - 1900) as i32;
    tm.tm_mday = 1;
    let january = unsafe { libc::timegm(&mut tm) };
    Some(
        january + (day - 1) * 86400 + hour * 3600 + minute * 60 + second
            - (off_h * 3600 + off_m * 60 + off_s),
    )
}

/// An unexpired cached token. A token without an expiry never expires.
fn cached_token(cache: &Json, scope: &str) -> Option<String> {
    let entry = cache.get(scope)?;
    let fresh = match entry.get("expires_at") {
        None | Some(Json::Null) => true,
        Some(at) => epoch(at)? - 60 > now(),
    };
    fresh
        .then(|| entry.get_str("access_token"))?
        .map(str::to_string)
}

fn assertion(email: &str, key: &str, uri: &str, scope: &str) -> Option<String> {
    let body: String = key
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .map(str::trim)
        .collect();
    let pair = RsaKeyPair::from_pkcs8(&base64_decode(&body)?).ok()?;
    let at = now();
    let claims = Json::Object(vec![
        ("iss".into(), Json::Str(email.into())),
        ("aud".into(), Json::Str(uri.into())),
        ("exp".into(), Json::Int(at + 3595)),
        ("iat".into(), Json::Int(at)),
        ("sub".into(), Json::Null),
        ("scope".into(), Json::Str(scope.into())),
    ]);
    let mut jwt = format!(
        "{}.{}",
        base64_url(br#"{"alg":"RS256","typ":"JWT"}"#),
        base64_url(claims.to_json_string().as_bytes())
    );
    let mut signature = vec![0; pair.public().modulus_len()];
    pair.sign(
        &RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        jwt.as_bytes(),
        &mut signature,
    )
    .ok()?;
    jwt.push('.');
    jwt.push_str(&base64_url(&signature));
    Some(jwt)
}

/// POST a form to an endpoint the caller has already checked.
pub(super) fn post(url: &str, body: &str) -> Option<Json> {
    let response = CurlClient::new()
        .ok()?
        .request(
            "POST",
            url,
            &["Content-Type: application/x-www-form-urlencoded".into()],
            Some(body.as_bytes()),
        )
        .ok()?;
    Json::parse_exact(std::str::from_utf8(&response.body).ok()?).ok()
}

fn grant(env: &Env<'_>, credential: &Credential, scope: Option<&str>) -> Option<Json> {
    match credential {
        Credential::User {
            client_id,
            client_secret,
            refresh_token,
        } => post(
            &endpoint(env, USER_TOKEN_URI)?,
            &form(&[
                ("client_id", client_id),
                ("client_secret", client_secret),
                ("refresh_token", refresh_token),
                ("grant_type", "refresh_token"),
            ]),
        ),
        Credential::Service {
            email,
            private_key,
            token_uri,
        } => {
            if !allowed_token_uri(env, token_uri) {
                return None;
            }
            post(
                token_uri,
                &form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                    (
                        "assertion",
                        &assertion(email, private_key, token_uri, scope?)?,
                    ),
                ]),
            )
        }
    }
}

/// An access token for one Discovery scope, and what the original would have
/// printed on stderr while obtaining it.
pub(super) fn access_token(
    env: &Env<'_>,
    scope: Option<&str>,
) -> Result<(String, String), Failure> {
    if let Some(token) = env.nonempty("GOOGLE_WORKSPACE_CLI_TOKEN") {
        return Ok((token.to_string(), String::new()));
    }
    // A proxy or private trust store is still the original's job.
    if let Some(var) = env.transport_setting() {
        return Err(Failure::Fallback(Cow::Owned(format!(
            "custom proxy or CA setting ({var})"
        ))));
    }
    let dir = config_dir(env).ok_or(Failure::Fallback(Cow::Borrowed(
        "configuration directory (HOME is not set)",
    )))?;
    let mut warnings = String::new();
    let backend = backend(env, &mut warnings);
    let store = store(env, &dir, backend);
    let loaded = load(env, &store).ok_or_else(|| {
        if configured(env, &dir) {
            Failure::Fallback(Cow::Borrowed("configured credentials"))
        } else {
            Failure::Missing
        }
    })?;
    match loaded {
        Loaded::KeychainUnavailable => Err(Failure::Fallback(Cow::Borrowed(
            "non-interactive keychain access",
        ))),
        Loaded::Undecryptable(detail) => Err(Failure::Undecryptable(
            warnings + &store.notice(),
            format!("Failed to decrypt credentials: {detail}. May have been created on a different machine."),
        )),
        Loaded::Credential(credential) => obtain(env, scope, &store, &credential, warnings)
            .ok_or(Failure::Fallback(Cow::Borrowed("OAuth token refresh"))),
    }
}

/// The cached token for the scope, or a new one.
fn obtain(
    env: &Env<'_>,
    scope: Option<&str>,
    store: &Store<'_>,
    credential: &Credential,
    warnings: String,
) -> Option<(String, String)> {
    let dir = store.dir;
    let name = match credential {
        Credential::User { .. } => "token_cache.json",
        Credential::Service { .. } => "sa_token_cache.json",
    };
    // An unreadable cache is left as it is, never overwritten.
    let mut writable = true;
    let mut entries = Vec::new();
    let mut complaint = String::new();
    if let Ok(data) = std::fs::read(dir.join(name)) {
        let plain = store.decrypt(&data).map_err(|error| {
            if error != Error::Unavailable {
                complaint = format!(
                    "warning: failed to decrypt token cache ({}): {}\nhint: you may need to re-authenticate with `gws auth login`\n",
                    dir.join(name).display(),
                    error.message()
                );
            }
        });
        let cache = plain
            .ok()
            .and_then(|plain| Json::parse_exact(std::str::from_utf8(&plain).ok()?).ok());
        match cache {
            Some(Json::Object(fields)) => entries = fields,
            _ => writable = false,
        }
    }
    let cache = Json::Object(entries);
    if let Some(token) = scope.and_then(|s| cached_token(&cache, s)) {
        return Some((token, warnings + &store.notice() + &complaint));
    }
    let reply = grant(env, credential, scope)?;
    let token = reply.get_str("access_token").filter(|t| !t.is_empty())?;
    if reply
        .get_str("token_type")
        .is_some_and(|t| !t.eq_ignore_ascii_case("bearer"))
    {
        return None;
    }
    if let (true, Some(scope), Json::Object(mut entries)) = (writable, scope, cache) {
        let text = |key: &str| {
            reply
                .get_str(key)
                .map_or(Json::Null, |v| Json::Str(v.into()))
        };
        let expires = reply
            .get_i64("expires_in")
            .map_or(Json::Null, |n| timestamp(now().saturating_add(n)));
        entries.retain(|(k, _)| k != scope);
        entries.push((
            scope.into(),
            Json::Object(vec![
                ("access_token".into(), Json::Str(token.into())),
                ("refresh_token".into(), text("refresh_token")),
                ("expires_at".into(), expires),
                ("id_token".into(), text("id_token")),
            ]),
        ));
        // Failing to cache only costs another token request next time.
        if let Some(data) = store.encrypt(Json::Object(entries).to_json_string().as_bytes()) {
            let _ = store.write(name, &data);
        }
    }
    Some((token.to_string(), warnings + &store.notice() + &complaint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_tokens_expire_a_minute_early() {
        for at in [0, 86399, 951_782_400, 1_798_761_599] {
            assert_eq!(epoch(&timestamp(at)), Some(at));
        }
        let original = Json::parse("[2026,351,17,37,2,7230000,1,0,0]").unwrap();
        assert_eq!(epoch(&original), Some(1_797_525_422));
        for bad in [
            "[1]",
            "[1969,1,0,0,0,0,0,0,0]",
            "[2026,0,0,0,0,0,0,0,0]",
            "[\"x\"]",
            "1",
        ] {
            assert_eq!(epoch(&Json::parse(bad).unwrap()), None, "{bad}");
        }
        let entry = |expires: Json| {
            Json::Object(vec![(
                "s".into(),
                Json::Object(vec![
                    ("access_token".into(), Json::Str("t".into())),
                    ("expires_at".into(), expires),
                ]),
            )])
        };
        assert_eq!(cached_token(&entry(Json::Null), "s").as_deref(), Some("t"));
        assert!(cached_token(&entry(timestamp(now() + 120)), "s").is_some());
        assert!(cached_token(&entry(timestamp(now() + 30)), "s").is_none());
        assert!(cached_token(&entry(Json::Null), "other").is_none());
    }

    #[test]
    fn only_google_receives_credentials() {
        let vars = Default::default();
        let env = |temp: &[(String, String)], uri: &str| {
            allowed_token_uri(&Env { vars: &vars, temp }, uri)
        };
        for uri in [
            "https://oauth2.googleapis.com/token",
            "https://accounts.google.com/o/oauth2/token",
        ] {
            assert!(env(&[], uri), "{uri}");
        }
        for uri in [
            "http://127.0.0.1:1/token",
            "https://googleapis.com/token",
            "https://oauth2.googleapis.com:8443/token",
            "https://oauth2.googleapis.com?x/token",
            "file:///tmp/token",
        ] {
            assert!(!env(&[], uri), "{uri}");
        }
        let test = [(TEST_BASE.to_string(), "http://127.0.0.1:9".to_string())];
        assert!(env(&test, "http://127.0.0.1:1/token"));
        assert!(!env(&test, "http://example.invalid/token"));
        let url = endpoint(
            &Env {
                vars: &vars,
                temp: &test,
            },
            USER_TOKEN_URI,
        );
        assert_eq!(url.as_deref(), Some("http://127.0.0.1:9/o/oauth2/token"));
        let bad = [(TEST_BASE.to_string(), "https://example.invalid".to_string())];
        assert_eq!(
            endpoint(
                &Env {
                    vars: &vars,
                    temp: &bad
                },
                USER_TOKEN_URI
            ),
            None
        );
    }

    #[test]
    fn incomplete_credentials_are_rejected() {
        for text in [
            "",
            "{}",
            r#"{"client_id":"i","client_secret":"s","refresh_token":"r"}"#,
            r#"{"type":"service_account","client_email":"e","private_key":"k"}"#,
        ] {
            assert!(parse(text).is_none(), "{text}");
        }
        assert!(assertion("e", "not a key", "u", "s").is_none());
    }
}
