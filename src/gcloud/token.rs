//! Native OAuth2 token acquisition, cross-process refresh coordination,
//! service-account RS256 JWT signing, revocation, and strict CLI/ADC identity
//! isolation for `gcloud` (Issue #393 Work B).
//!
//! Ported in part from Google Cloud SDK 594.0.1 (Apache-2.0, Copyright Google LLC):
//! - `lib/googlecloudsdk/core/credentials/creds.py`
//! - `lib/googlecloudsdk/core/credentials/store.py`
//! - `lib/googlecloudsdk/core/credentials/google_auth_credentials.py`
//! - `lib/googlecloudsdk/core/credentials/exceptions.py`

#![cfg(target_os = "macos")]
#![allow(dead_code)]

use std::fmt;
use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};

use crate::curl_ffi::CurlClient;
use crate::gcloud::store::{CachedToken, Store, StoreError};
use crate::google::http;
use crate::ipc::{self, Json};

/// Default OAuth2 token endpoint (SDK 594.0.1 `auth/token_host`).
pub(crate) const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
/// Default OAuth2 revoke endpoint (SDK 594.0.1 `creds._REVOKE_URI`).
pub(crate) const DEFAULT_REVOKE_URI: &str = "https://oauth2.googleapis.com/revoke";
/// Default Cloud SDK OAuth client ID (used as default audience for SA ID tokens).
pub(crate) const CLOUDSDK_CLIENT_ID: &str = "32555940559.apps.googleusercontent.com";
/// Default Cloud SDK scopes (SDK 594.0.1 `core/config.py`).
pub(crate) const CLOUDSDK_SCOPES: &[&str] = &[
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/appengine.admin",
    "https://www.googleapis.com/auth/sqlservice.login",
    "https://www.googleapis.com/auth/compute",
];
pub(crate) const CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const JWT_BEARER_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// Refresh tokens expiring within 300 seconds (SDK `_CREDENTIALS_EXPIRY_WINDOW = '300s'`).
pub(crate) const EXPIRY_WINDOW_SECS: i64 = 300;

/// Debug-only environment variable naming a loopback mock OAuth server
/// (`http://127.0.0.1:<port>`). Ignored in release builds.
pub(crate) const TEST_OAUTH_BASE_ENV: &str = "RUSH_GCLOUD_OAUTH_BASE";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TokenError {
    NoActiveAccount,
    NoCredentials(String),
    AdcNotFound,
    Revoked {
        account: Option<String>,
        for_adc: bool,
        detail: String,
    },
    RefreshFailed {
        account: Option<String>,
        for_adc: bool,
        detail: String,
    },
    Network(String),
    DisallowedHost(String),
    InvalidCredential(String),
    WrongAccountType(String),
    UnsupportedCredentialType(String),
    Store(StoreError),
}

impl From<StoreError> for TokenError {
    fn from(e: StoreError) -> Self {
        TokenError::Store(e)
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenError::NoActiveAccount => write!(
                f,
                "You do not currently have an active account selected.\n\
Please run:\n\n\
  $ gcloud auth login\n\n\
to obtain new credentials.\n\n\
If you have already logged in with a different account, run:\n\n\
  $ gcloud config set account ACCOUNT\n\n\
to select an already authenticated account to use."
            ),
            TokenError::NoCredentials(account) => write!(
                f,
                "Your current active account [{account}] does not have any valid credentials\n\
Please run:\n\n\
  $ gcloud auth login\n\n\
to obtain new credentials.\n\n\
For service account, please activate it first:\n\n\
  $ gcloud auth activate-service-account ACCOUNT"
            ),
            TokenError::AdcNotFound => write!(
                f,
                "Your default credentials were not found. To set up Application Default Credentials, see https://cloud.google.com/docs/authentication/external/set-up-adc for more information."
            ),
            TokenError::Revoked {
                account,
                for_adc,
                detail,
            } => {
                let cmd = if *for_adc {
                    "gcloud auth application-default login"
                } else {
                    "gcloud auth login"
                };
                if let Some(acct) = account {
                    write!(
                        f,
                        "There was a problem refreshing auth tokens for account {acct}: {detail}\n\
Please run:\n\n\
  $ {cmd}\n\n\
to obtain new credentials."
                    )
                } else {
                    write!(
                        f,
                        "There was a problem refreshing your current auth tokens: {detail}\n\
Please run:\n\n\
  $ {cmd}\n\n\
to obtain new credentials."
                    )
                }
            }
            TokenError::RefreshFailed {
                account,
                for_adc,
                detail,
            } => {
                let cmd = if *for_adc {
                    "gcloud auth application-default login"
                } else {
                    "gcloud auth login"
                };
                if let Some(acct) = account {
                    write!(
                        f,
                        "There was a problem refreshing auth tokens for account {acct}: {detail}\n\
Please run:\n\n\
  $ {cmd}\n\n\
to obtain new credentials."
                    )
                } else {
                    write!(
                        f,
                        "There was a problem refreshing your current auth tokens: {detail}"
                    )
                }
            }
            TokenError::Network(msg) => write!(f, "Network error while refreshing token: {msg}"),
            TokenError::DisallowedHost(msg)
            | TokenError::InvalidCredential(msg)
            | TokenError::WrongAccountType(msg)
            | TokenError::UnsupportedCredentialType(msg) => f.write_str(msg),
            TokenError::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TokenError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RevokeOutcome {
    Revoked,
    AlreadyRevoked,
}

// ---------------------------------------------------------------------------
// Secret Scrubbing & Host Validation
// ---------------------------------------------------------------------------

/// Remove any explicit secret values plus known token/key patterns from text
/// before emitting any diagnostic, error, or log message.
pub(crate) fn scrub_secrets(input: &str, known_secrets: &[&str]) -> String {
    let mut s = input.to_string();
    for secret in known_secrets {
        if !secret.is_empty() && s.contains(secret) {
            s = s.replace(secret, "[REDACTED]");
        }
    }
    s = redact_pattern(&s, "1//");
    s = redact_pattern(&s, "GOCSPX-");
    if s.contains("-----BEGIN") {
        s = "[REDACTED PRIVATE KEY]".to_string();
    }
    ipc::redact_secrets(&s)
}

fn redact_pattern(input: &str, prefix: &str) -> String {
    let bytes = input.as_bytes();
    let pbytes = prefix.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(pbytes) {
            out.push_str("[REDACTED]");
            i += pbytes.len();
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || matches!(bytes[i], b'_' | b'-' | b'.' | b'+' | b'/' | b'='))
            {
                i += 1;
            }
        } else if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Resolve and validate an OAuth/token endpoint URI.
///
/// Only Google's HTTPS OAuth hosts (`accounts.google.com`, `*.googleapis.com`)
/// are permitted in production. In debug builds, `oauth_base_override`
/// (`RUSH_GCLOUD_OAUTH_BASE`) may redirect allowed Google URIs (or accept a
/// URI already pointing to that loopback origin) to a loopback mock server.
pub(crate) fn resolve_token_endpoint(
    raw_uri: &str,
    oauth_base_override: Option<&str>,
) -> Result<String, TokenError> {
    let uri = raw_uri.trim();
    if uri.is_empty() || uri.chars().any(char::is_control) {
        return Err(TokenError::DisallowedHost(
            "invalid empty or malformed token endpoint URI".into(),
        ));
    }

    let debug_base = if cfg!(debug_assertions) {
        oauth_base_override
            .filter(|s| !s.is_empty())
            .filter(|s| http::loopback(s))
            .map(|s| s.trim_end_matches('/'))
    } else {
        None
    };

    if is_allowed_google_https(uri) {
        if let Some(base) = debug_base {
            let path = uri
                .strip_prefix("https://")
                .and_then(|r| r.split_once('/'))
                .map(|(_, p)| p)
                .unwrap_or("token");
            return Ok(format!("{base}/{path}"));
        }
        return Ok(uri.to_string());
    }

    // In debug builds with a loopback override, allow a service account key
    // whose token_uri already targets that loopback address (or any loopback
    // mock while debug override is active).
    if let Some(base) = debug_base {
        if let Some(rest) = uri.strip_prefix("http://") {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            let origin = format!("http://{authority}");
            if http::loopback(&origin) {
                if let Some(after_host) = rest.split_once('/').map(|(_, p)| p) {
                    if origin == base {
                        return Ok(uri.to_string());
                    }
                    return Ok(format!("{base}/{after_host}"));
                }
                return Ok(uri.to_string());
            }
        }
    }

    Err(TokenError::DisallowedHost(format!(
        "refusing to send credentials to disallowed token endpoint host: {}",
        sanitize_uri_for_error(uri)
    )))
}

fn is_allowed_google_https(uri: &str) -> bool {
    let Some(rest) = uri.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    let host = authority.trim_end_matches('.');
    let plain = host
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'));
    plain && (host == "accounts.google.com" || host.ends_with(".googleapis.com"))
}

fn sanitize_uri_for_error(uri: &str) -> String {
    let without_query = uri.split(['?', '#']).next().unwrap_or(uri);
    ipc::redact_secrets(without_query)
}

// ---------------------------------------------------------------------------
// Time, Encoding & Cross-Process File Lock
// ---------------------------------------------------------------------------

pub(crate) fn now_epoch() -> i64 {
    unsafe { libc::time(std::ptr::null_mut()) }
}

fn form_encode(params: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in params.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(&http::encode(k));
        out.push('=');
        out.push_str(&http::encode(v));
    }
    out
}

fn base64_url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        }
    }
    out
}

fn base64_std_decode(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

struct RefreshLock {
    _file: std::fs::File,
}

impl RefreshLock {
    fn acquire(config_dir: &Path) -> Result<Self, TokenError> {
        if !config_dir.exists() {
            let mut b = std::fs::DirBuilder::new();
            b.recursive(true).mode(0o700);
            b.create(config_dir).map_err(|e| {
                TokenError::Store(StoreError::Io(format!("create config dir: {e}")))
            })?;
        }
        let lock_path = config_dir.join(".rush_token_refresh.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| TokenError::Store(StoreError::Io(format!("open refresh lock: {e}"))))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(TokenError::Store(StoreError::Io(
                "failed to acquire cross-process token refresh lock".into(),
            )));
        }
        Ok(Self { _file: file })
    }
}

// ---------------------------------------------------------------------------
// RS256 Service Account JWT Signing
// ---------------------------------------------------------------------------

fn parse_rsa_key(pem: &str) -> Result<RsaKeyPair, TokenError> {
    let is_pkcs1 = pem.contains("BEGIN RSA PRIVATE KEY");
    let b64: String = pem
        .lines()
        .filter(|l| !l.trim_start().starts_with("-----"))
        .map(str::trim)
        .collect();
    let der = base64_std_decode(&b64).ok_or_else(|| {
        TokenError::InvalidCredential("service account private_key is not valid PEM".into())
    })?;
    if is_pkcs1 {
        RsaKeyPair::from_der(&der)
    } else {
        RsaKeyPair::from_pkcs8(&der).or_else(|_| RsaKeyPair::from_der(&der))
    }
    .map_err(|_| {
        TokenError::InvalidCredential("service account private_key is not a valid RSA key".into())
    })
}

fn sign_service_account_jwt(
    email: &str,
    private_key_pem: &str,
    private_key_id: Option<&str>,
    aud: &str,
    scope: Option<&str>,
    target_audience: Option<&str>,
) -> Result<String, TokenError> {
    let pair = parse_rsa_key(private_key_pem)?;
    let now = now_epoch();

    let mut hdr_fields = vec![
        ("alg".to_string(), Json::Str("RS256".into())),
        ("typ".to_string(), Json::Str("JWT".into())),
    ];
    if let Some(kid) = private_key_id.filter(|s| !s.is_empty()) {
        hdr_fields.push(("kid".to_string(), Json::Str(kid.to_string())));
    }
    let header_json = Json::Object(hdr_fields).to_json_string();

    let mut claims = vec![
        ("iss".to_string(), Json::Str(email.to_string())),
        ("aud".to_string(), Json::Str(aud.to_string())),
        ("exp".to_string(), Json::Int(now + 3600)),
        ("iat".to_string(), Json::Int(now)),
    ];
    if let Some(s) = scope {
        claims.push(("scope".to_string(), Json::Str(s.to_string())));
    }
    if let Some(ta) = target_audience {
        claims.push(("target_audience".to_string(), Json::Str(ta.to_string())));
    }
    let claims_json = Json::Object(claims).to_json_string();

    let mut jwt = format!(
        "{}.{}",
        base64_url_encode(header_json.as_bytes()),
        base64_url_encode(claims_json.as_bytes())
    );
    let mut sig = vec![0u8; pair.public().modulus_len()];
    pair.sign(
        &RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        jwt.as_bytes(),
        &mut sig,
    )
    .map_err(|_| TokenError::InvalidCredential("failed to sign service account JWT".into()))?;
    jwt.push('.');
    jwt.push_str(&base64_url_encode(&sig));
    Ok(jwt)
}

// ---------------------------------------------------------------------------
// OAuth2 HTTP Exchanges
// ---------------------------------------------------------------------------

fn post_oauth_form(url: &str, body: &str, secrets: &[&str]) -> Result<(u16, String), TokenError> {
    let mut client =
        CurlClient::new().map_err(|e| TokenError::Network(scrub_secrets(&e, secrets)))?;
    let resp = client
        .request(
            "POST",
            url,
            &[
                "Content-Type: application/x-www-form-urlencoded".to_string(),
                "Accept: application/json".to_string(),
            ],
            Some(body.as_bytes()),
        )
        .map_err(|e| TokenError::Network(scrub_secrets(&e, secrets)))?;
    let text = String::from_utf8_lossy(&resp.body).into_owned();
    Ok((resp.status, text))
}

fn classify_oauth_error(
    status: u16,
    body: &str,
    account: Option<&str>,
    for_adc: bool,
    secrets: &[&str],
) -> TokenError {
    let parsed = Json::parse_exact(body).ok();
    let code = parsed
        .as_ref()
        .and_then(|j| j.get_str("error"))
        .unwrap_or("");
    let desc = parsed
        .as_ref()
        .and_then(|j| j.get_str("error_description"))
        .unwrap_or("");
    let raw_detail = if !code.is_empty() && !desc.is_empty() {
        format!("('{code}: {desc}')")
    } else if !code.is_empty() {
        format!("('{code}')")
    } else {
        format!("HTTP {status}")
    };
    let detail = scrub_secrets(&raw_detail, secrets);
    let acct = account.map(str::to_string);
    if matches!(
        code,
        "invalid_grant" | "unauthorized_client" | "invalid_client"
    ) {
        TokenError::Revoked {
            account: acct,
            for_adc,
            detail,
        }
    } else {
        TokenError::RefreshFailed {
            account: acct,
            for_adc,
            detail,
        }
    }
}

fn refresh_authorized_user(
    cred: &Json,
    account: Option<&str>,
    for_adc: bool,
    scopes: Option<&[String]>,
    rapt_token: Option<&str>,
    oauth_base_override: Option<&str>,
) -> Result<CachedToken, TokenError> {
    let client_id = cred
        .get_str("client_id")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TokenError::InvalidCredential("authorized_user credential missing client_id".into())
        })?;
    let client_secret = cred
        .get_str("client_secret")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TokenError::InvalidCredential("authorized_user credential missing client_secret".into())
        })?;
    let refresh_token = cred
        .get_str("refresh_token")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TokenError::InvalidCredential("authorized_user credential missing refresh_token".into())
        })?;
    let raw_uri = cred
        .get_str("token_uri")
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOKEN_URI);
    let endpoint = resolve_token_endpoint(raw_uri, oauth_base_override)?;

    let scope_joined = scopes.map(|s| s.join(" "));
    let mut params: Vec<(&str, &str)> = vec![
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("refresh_token", refresh_token),
    ];
    if let Some(ref sc) = scope_joined {
        params.push(("scope", sc.as_str()));
    }
    if let Some(rapt) = rapt_token {
        params.push(("rapt", rapt));
    }
    let body = form_encode(&params);
    let secrets = [client_secret, refresh_token];
    let (status, resp_text) = post_oauth_form(&endpoint, &body, &secrets)?;
    if !(200..300).contains(&status) {
        return Err(classify_oauth_error(
            status, &resp_text, account, for_adc, &secrets,
        ));
    }
    let json = Json::parse_exact(&resp_text).map_err(|_| TokenError::RefreshFailed {
        account: account.map(str::to_string),
        for_adc,
        detail: "invalid JSON in OAuth token response".into(),
    })?;
    let access_token = json
        .get_str("access_token")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| TokenError::RefreshFailed {
            account: account.map(str::to_string),
            for_adc,
            detail: "OAuth token response missing access_token".into(),
        })?
        .to_string();
    let expires_in = json.get_i64("expires_in").unwrap_or(3600).max(0);
    let expiry = now_epoch().saturating_add(expires_in);
    let id_token = json
        .get_str("id_token")
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(CachedToken {
        token: access_token,
        expiry: Some(expiry),
        id_token,
        rapt_token: rapt_token.map(str::to_string),
    })
}

fn exchange_service_account_access_token(
    cred: &Json,
    for_adc: bool,
    scopes: &[&str],
    oauth_base_override: Option<&str>,
) -> Result<CachedToken, TokenError> {
    let email = cred
        .get_str("client_email")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TokenError::InvalidCredential("service_account credential missing client_email".into())
        })?;
    let private_key = cred
        .get_str("private_key")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TokenError::InvalidCredential("service_account credential missing private_key".into())
        })?;
    let private_key_id = cred.get_str("private_key_id");
    let raw_uri = cred
        .get_str("token_uri")
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOKEN_URI);
    let endpoint = resolve_token_endpoint(raw_uri, oauth_base_override)?;

    let scope_str = scopes.join(" ");
    let assertion = sign_service_account_jwt(
        email,
        private_key,
        private_key_id,
        raw_uri,
        Some(&scope_str),
        None,
    )?;
    let body = form_encode(&[
        ("grant_type", JWT_BEARER_GRANT_TYPE),
        ("assertion", &assertion),
    ]);
    let secrets = [private_key, assertion.as_str()];
    let (status, resp_text) = post_oauth_form(&endpoint, &body, &secrets)?;
    if !(200..300).contains(&status) {
        return Err(classify_oauth_error(
            status,
            &resp_text,
            Some(email),
            for_adc,
            &secrets,
        ));
    }
    let json = Json::parse_exact(&resp_text).map_err(|_| TokenError::RefreshFailed {
        account: Some(email.to_string()),
        for_adc,
        detail: "invalid JSON in service account token response".into(),
    })?;
    let access_token = json
        .get_str("access_token")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| TokenError::RefreshFailed {
            account: Some(email.to_string()),
            for_adc,
            detail: "service account token response missing access_token".into(),
        })?
        .to_string();
    let expires_in = json.get_i64("expires_in").unwrap_or(3600).max(0);
    let expiry = now_epoch().saturating_add(expires_in);
    let id_token = json
        .get_str("id_token")
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(CachedToken {
        token: access_token,
        expiry: Some(expiry),
        id_token,
        rapt_token: None,
    })
}

fn exchange_service_account_id_token(
    cred: &Json,
    target_audience: &str,
    oauth_base_override: Option<&str>,
) -> Result<String, TokenError> {
    let email = cred
        .get_str("client_email")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TokenError::InvalidCredential("service_account credential missing client_email".into())
        })?;
    let private_key = cred
        .get_str("private_key")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TokenError::InvalidCredential("service_account credential missing private_key".into())
        })?;
    let private_key_id = cred.get_str("private_key_id");
    let raw_uri = cred
        .get_str("token_uri")
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOKEN_URI);
    let endpoint = resolve_token_endpoint(raw_uri, oauth_base_override)?;

    let assertion = sign_service_account_jwt(
        email,
        private_key,
        private_key_id,
        raw_uri,
        None,
        Some(target_audience),
    )?;
    let body = form_encode(&[
        ("grant_type", JWT_BEARER_GRANT_TYPE),
        ("assertion", &assertion),
    ]);
    let secrets = [private_key, assertion.as_str()];
    let (status, resp_text) = post_oauth_form(&endpoint, &body, &secrets)?;
    if !(200..300).contains(&status) {
        return Err(classify_oauth_error(
            status,
            &resp_text,
            Some(email),
            false,
            &secrets,
        ));
    }
    let json = Json::parse_exact(&resp_text).map_err(|_| TokenError::RefreshFailed {
        account: Some(email.to_string()),
        for_adc: false,
        detail: "invalid JSON in service account ID token response".into(),
    })?;
    json.get_str("id_token")
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            TokenError::InvalidCredential(
                "No identity token can be obtained from the current credentials.".into(),
            )
        })
}

fn is_fresh(cached: &CachedToken, now: i64) -> bool {
    !cached.token.is_empty()
        && cached
            .expiry
            .is_some_and(|exp| exp > now.saturating_add(EXPIRY_WINDOW_SECS))
}

// ---------------------------------------------------------------------------
// High-Level Public Token APIs
// ---------------------------------------------------------------------------

/// Acquire a fresh access token for a CLI account (`credentials.db` +
/// `access_tokens.db`). Strictly isolated from ADC / `GOOGLE_APPLICATION_CREDENTIALS`.
///
/// If `rejected_token` is `Some(tok)`, forces a refresh if the currently cached
/// token equals `tok` (e.g. after HTTP 401), while still coalescing concurrent
/// refreshes via the cross-process lock.
pub(crate) fn get_cli_access_token(
    config_dir: &Path,
    account: Option<&str>,
    scopes_override: Option<&[String]>,
    oauth_base_override: Option<&str>,
    rejected_token: Option<&str>,
) -> Result<CachedToken, TokenError> {
    let account = account
        .filter(|s| !s.is_empty())
        .ok_or(TokenError::NoActiveAccount)?;
    let store = Store::open(config_dir)?;
    let cred = store
        .credential(account)?
        .ok_or_else(|| TokenError::NoCredentials(account.to_string()))?;

    let use_cache = scopes_override.is_none();
    let now = now_epoch();

    // Fast path: unexpired cached token in `access_tokens.db`.
    if use_cache {
        if let Some(cached) = store.access_token(account)? {
            if is_fresh(&cached, now) && rejected_token != Some(cached.token.as_str()) {
                return Ok(cached);
            }
        }
    }

    // Serialize refreshes across processes for this config_dir so concurrent
    // callers do not stampede or overwrite each other.
    let _lock = RefreshLock::acquire(config_dir)?;

    // Re-check `access_tokens.db` after acquiring the lock!
    let prev_rapt = if use_cache {
        if let Some(cached) = store.access_token(account)? {
            if is_fresh(&cached, now_epoch()) && rejected_token != Some(cached.token.as_str()) {
                return Ok(cached);
            }
            cached.rapt_token
        } else {
            None
        }
    } else {
        store.access_token(account)?.and_then(|c| c.rapt_token)
    };

    let cred_type = cred.get_str("type").unwrap_or("");
    let refreshed = match cred_type {
        "authorized_user" => refresh_authorized_user(
            &cred,
            Some(account),
            false,
            scopes_override,
            prev_rapt.as_deref(),
            oauth_base_override,
        )?,
        "service_account" => {
            let owned_scopes: Vec<&str> = match scopes_override {
                Some(sc) => sc.iter().map(String::as_str).collect(),
                None => CLOUDSDK_SCOPES.to_vec(),
            };
            exchange_service_account_access_token(&cred, false, &owned_scopes, oauth_base_override)?
        }
        other => {
            return Err(TokenError::UnsupportedCredentialType(format!(
                "credential type '{other}' is not supported natively"
            )));
        }
    };

    if use_cache {
        // Persist refreshed token to `access_tokens.db` for cross-process & SDK sharing.
        store.save_cached_token(account, &refreshed)?;
    }
    Ok(refreshed)
}

/// Acquire an OIDC identity token for a CLI account (`gcloud auth print-identity-token`).
/// Strictly isolated from ADC.
pub(crate) fn get_cli_identity_token(
    config_dir: &Path,
    account: Option<&str>,
    audiences: Option<&str>,
    oauth_base_override: Option<&str>,
) -> Result<String, TokenError> {
    let account = account
        .filter(|s| !s.is_empty())
        .ok_or(TokenError::NoActiveAccount)?;
    let store = Store::open(config_dir)?;
    let cred = store
        .credential(account)?
        .ok_or_else(|| TokenError::NoCredentials(account.to_string()))?;

    let cred_type = cred.get_str("type").unwrap_or("");
    match cred_type {
        "authorized_user" => {
            if audiences.is_some() {
                return Err(TokenError::WrongAccountType(
                    "Invalid account type for `--audiences`. Requires valid service account."
                        .into(),
                ));
            }
            let _lock = RefreshLock::acquire(config_dir)?;
            let prev_rapt = store.access_token(account)?.and_then(|c| c.rapt_token);
            let refreshed = refresh_authorized_user(
                &cred,
                Some(account),
                false,
                None,
                prev_rapt.as_deref(),
                oauth_base_override,
            )?;
            let _ = store.save_cached_token(account, &refreshed);
            refreshed.id_token.ok_or_else(|| {
                TokenError::InvalidCredential(
                    "No identity token can be obtained from the current credentials.".into(),
                )
            })
        }
        "service_account" => {
            let aud = audiences.unwrap_or(CLOUDSDK_CLIENT_ID);
            exchange_service_account_id_token(&cred, aud, oauth_base_override)
        }
        other => Err(TokenError::UnsupportedCredentialType(format!(
            "identity token for credential type '{other}' is not supported natively"
        ))),
    }
}

/// Resolve the ADC file path: `GOOGLE_APPLICATION_CREDENTIALS` if set &
/// non-empty, otherwise `<config_dir>/application_default_credentials.json`.
pub(crate) fn resolve_adc_path(config_dir: &Path, gac_env: Option<&str>) -> (PathBuf, bool) {
    if let Some(p) = gac_env.filter(|s| !s.is_empty()) {
        (PathBuf::from(p), true)
    } else {
        (
            config_dir.join("application_default_credentials.json"),
            false,
        )
    }
}

/// Acquire an access token strictly from Application Default Credentials (ADC).
/// NEVER falls back to CLI accounts or `CLOUDSDK_AUTH_ACCESS_TOKEN`.
pub(crate) fn get_adc_access_token(
    config_dir: &Path,
    gac_env: Option<&str>,
    scopes_override: Option<&[String]>,
    oauth_base_override: Option<&str>,
) -> Result<CachedToken, TokenError> {
    let (adc_path, from_env) = resolve_adc_path(config_dir, gac_env);
    if !adc_path.is_file() {
        return if from_env {
            Err(TokenError::InvalidCredential(format!(
                "File {} was not found.",
                adc_path.display()
            )))
        } else {
            Err(TokenError::AdcNotFound)
        };
    }
    let raw = crate::google::read_text(&adc_path, 1024 * 1024).ok_or_else(|| {
        TokenError::InvalidCredential(format!("Could not read ADC file: {}", adc_path.display()))
    })?;
    let cred = Json::parse_exact(&raw).map_err(|_| {
        TokenError::InvalidCredential(format!(
            "ADC file {} is not valid JSON.",
            adc_path.display()
        ))
    })?;

    let cred_type = cred.get_str("type").unwrap_or("");
    match cred_type {
        "authorized_user" => {
            let scoped = scopes_override.map(|s| {
                let mut v = s.to_vec();
                v.push("openid".into());
                v.push("https://www.googleapis.com/auth/userinfo.email".into());
                v
            });
            refresh_authorized_user(
                &cred,
                None,
                true,
                scoped.as_deref(),
                None,
                oauth_base_override,
            )
        }
        "service_account" => {
            let owned_scopes: Vec<String>;
            let scope_refs: Vec<&str> = match scopes_override {
                Some(sc) => {
                    owned_scopes = sc
                        .iter()
                        .cloned()
                        .chain([
                            "openid".to_string(),
                            "https://www.googleapis.com/auth/userinfo.email".to_string(),
                        ])
                        .collect();
                    owned_scopes.iter().map(String::as_str).collect()
                }
                None => vec![CLOUD_PLATFORM_SCOPE],
            };
            exchange_service_account_access_token(&cred, true, &scope_refs, oauth_base_override)
        }
        other => Err(TokenError::UnsupportedCredentialType(format!(
            "ADC credential type '{other}' is not supported natively"
        ))),
    }
}

/// Validate a service account key JSON file, exchange a fresh token via RS256
/// JWT assertion to verify it works, and return `(account_email, normalized_cred_json, cached_token)`.
pub(crate) fn validate_and_exchange_service_account(
    raw_json: &Json,
    oauth_base_override: Option<&str>,
) -> Result<(String, Json, CachedToken), TokenError> {
    if raw_json.get_str("type") != Some("service_account") {
        return Err(TokenError::InvalidCredential(
            "The key file is not a valid service account JSON key (missing \"type\": \"service_account\")."
                .into(),
        ));
    }
    let email = raw_json
        .get_str("client_email")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TokenError::InvalidCredential("Service account key JSON missing 'client_email'.".into())
        })?
        .to_string();
    let private_key = raw_json
        .get_str("private_key")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TokenError::InvalidCredential("Service account key JSON missing 'private_key'.".into())
        })?;
    let private_key_id = raw_json.get_str("private_key_id").unwrap_or("");
    let client_id = raw_json.get_str("client_id").unwrap_or("");
    let token_uri = raw_json
        .get_str("token_uri")
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TOKEN_URI);
    let universe_domain = raw_json
        .get_str("universe_domain")
        .filter(|s| !s.is_empty())
        .unwrap_or("googleapis.com");

    // Validate host & RSA key and perform live token exchange before persisting.
    let cached = exchange_service_account_access_token(
        raw_json,
        false,
        CLOUDSDK_SCOPES,
        oauth_base_override,
    )?;

    let mut fields: Vec<(String, Json)> = vec![
        ("client_email".into(), Json::Str(email.clone())),
        ("client_id".into(), Json::Str(client_id.to_string())),
        ("private_key".into(), Json::Str(private_key.to_string())),
        (
            "private_key_id".into(),
            Json::Str(private_key_id.to_string()),
        ),
        (
            "project_id".into(),
            raw_json
                .get_str("project_id")
                .map_or(Json::Null, |p| Json::Str(p.to_string())),
        ),
        ("token_uri".into(), Json::Str(token_uri.to_string())),
        ("type".into(), Json::Str("service_account".into())),
        (
            "universe_domain".into(),
            Json::Str(universe_domain.to_string()),
        ),
    ];
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((email, Json::Object(fields), cached))
}

/// Revoke an `authorized_user` credential on Google's OAuth2 revoke endpoint.
pub(crate) fn revoke_user_credential(
    cred: &Json,
    oauth_base_override: Option<&str>,
) -> Result<RevokeOutcome, TokenError> {
    if cred.get_str("type") != Some("authorized_user") {
        return Err(TokenError::WrongAccountType(
            "only authorized_user credentials can be revoked on the server".into(),
        ));
    }
    let token = cred
        .get_str("refresh_token")
        .or_else(|| cred.get_str("token"))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| TokenError::InvalidCredential("credential has no token to revoke".into()))?;
    let raw_uri = cred
        .get_str("revoke_uri")
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REVOKE_URI);
    let endpoint = resolve_token_endpoint(raw_uri, oauth_base_override)?;
    let body = form_encode(&[("token", token)]);
    let secrets = [token];
    let (status, resp_text) = post_oauth_form(&endpoint, &body, &secrets)?;
    if status == 200 {
        return Ok(RevokeOutcome::Revoked);
    }
    let err_code = Json::parse_exact(&resp_text)
        .ok()
        .and_then(|j| j.get_str("error").map(str::to_string))
        .unwrap_or_default();
    if status == 400 && matches!(err_code.as_str(), "invalid_token" | "invalid_request") {
        return Ok(RevokeOutcome::AlreadyRevoked);
    }
    Err(TokenError::RefreshFailed {
        account: None,
        for_adc: false,
        detail: scrub_secrets(
            &format!("revoke endpoint returned HTTP {status} ({err_code})"),
            &secrets,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_token_hosts_reject_non_google_and_userinfo() {
        for ok in [
            "https://oauth2.googleapis.com/token",
            "https://accounts.google.com/o/oauth2/token",
            "https://oauth2.googleapis.com/revoke",
            "https://www.googleapis.com/oauth2/v3/token",
            "https://www.googleapis.com/oauth2/v4/token",
        ] {
            assert_eq!(resolve_token_endpoint(ok, None).as_deref(), Ok(ok));
        }
        for bad in [
            "",
            "http://oauth2.googleapis.com/token",
            "https://example.invalid/token",
            "https://oauth2.googleapis.com.evil.invalid/token",
            "https://user@oauth2.googleapis.com/token",
            "https://oauth2.googleapis.com:8443/token",
            "https://storage.googleapis.com/token",
            "https://iamcredentials.googleapis.com/token",
            "https://www.googleapis.com/drive/v3/files",
            "https://www.googleapis.com/oauth2/v3/token?x=1",
            "http://127.0.0.1:9999/token",
            "file:///etc/passwd",
        ] {
            assert!(
                matches!(
                    resolve_token_endpoint(bad, None),
                    Err(TokenError::DisallowedHost(_))
                ),
                "{bad}"
            );
        }
        // Credential file specifying loopback URI must be rejected even when test override is set
        assert!(matches!(
            resolve_token_endpoint("http://127.0.0.1:8888/token", Some("http://127.0.0.1:9999")),
            Err(TokenError::DisallowedHost(_))
        ));
        assert!(matches!(
            resolve_token_endpoint("http://127.0.0.1:9999/token", Some("http://127.0.0.1:9999")),
            Err(TokenError::DisallowedHost(_))
        ));
        // Debug loopback override rewrites validated Google endpoints only
        assert_eq!(
            resolve_token_endpoint(DEFAULT_TOKEN_URI, Some("http://127.0.0.1:9999")).as_deref(),
            Ok("http://127.0.0.1:9999/token")
        );
        // Non-loopback override is ignored and disallowed host still fails
        assert!(matches!(
            resolve_token_endpoint("https://evil.invalid/token", Some("https://evil.invalid")),
            Err(TokenError::DisallowedHost(_))
        ));
    }

    #[test]
    fn secret_scrubbing_removes_tokens_refresh_and_keys() {
        let msg =
            "failed for ya29.secret_tok and 1//refresh_val and GOCSPX-abc123 and custom_secret";
        let scrubbed = scrub_secrets(msg, &["custom_secret"]);
        for s in [
            "ya29.secret_tok",
            "1//refresh_val",
            "GOCSPX-abc123",
            "custom_secret",
        ] {
            assert!(!scrubbed.contains(s), "leaked {s}: {scrubbed}");
        }
        assert_eq!(
            scrub_secrets("-----BEGIN PRIVATE KEY-----\nMIIE...", &[]),
            "[REDACTED PRIVATE KEY]"
        );
    }
}
