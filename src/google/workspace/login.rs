//! `gws auth login`: the loopback OAuth flow, saving what gws 0.22.5 saves.
//! Rush adds `state` and PKCE, listens on the loopback addresses only, and
//! gives up after a while. Nothing is written before Google returns a token.
//! Ported in part from gws (Apache-2.0, Copyright 2026 Google LLC):
//! crates/google-workspace-cli/src/auth_commands.rs.
use super::encoding::{base64_url, form};
use super::store::Store;
use super::{account, auth, prompt};
use crate::curl_ffi::{ApiOptions, CurlClient};
use crate::google::{field, local, pretty, CliOutput, Env};
use crate::ipc::Json;
use ring::rand::{SecureRandom, SystemRandom};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

const AUTH_URI: &str = "https://accounts.google.com/o/oauth2/auth";
const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const USERINFO_URI: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
const SCOPE: &str = "https://www.googleapis.com/auth/";
const WAIT: Duration = Duration::from_secs(300);
const PAGE: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html><body><h1>Success!</h1><p>You may now close this window.</p></body></html>";
const REJECT: &str = "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// The first seven are what a plain login asks for.
const SCOPES: [(&str, &str); 9] = [
    ("drive", "Google Drive"),
    ("spreadsheets", "Google Sheets"),
    ("gmail.modify", "Gmail"),
    ("calendar", "Google Calendar"),
    ("documents", "Google Docs"),
    ("presentations", "Google Slides"),
    ("tasks", "Google Tasks"),
    ("pubsub", "Cloud Pub/Sub"),
    ("cloud-platform", "Cloud Platform"),
];
const DEFAULT: usize = 7;

/// gws's service names, with the Discovery API and version behind each.
const SERVICES: [(&str, &str, &str); 20] = [
    ("drive", "drive", "v3"),
    ("sheets", "sheets", "v4"),
    ("gmail", "gmail", "v1"),
    ("calendar", "calendar", "v3"),
    ("admin-reports", "admin", "reports_v1"),
    ("reports", "admin", "reports_v1"),
    ("docs", "docs", "v1"),
    ("slides", "slides", "v1"),
    ("tasks", "tasks", "v1"),
    ("people", "people", "v1"),
    ("chat", "chat", "v1"),
    ("classroom", "classroom", "v1"),
    ("forms", "forms", "v1"),
    ("keep", "keep", "v1"),
    ("meet", "meet", "v2"),
    ("events", "workspaceevents", "v1"),
    ("modelarmor", "modelarmor", "v1"),
    ("workflow", "workflow", "v1"),
    ("wf", "workflow", "v1"),
    ("script", "script", "v1"),
];

#[derive(Default)]
pub(crate) struct Options {
    readonly: bool,
    full: bool,
    scopes: Option<String>,
    services: Option<String>,
}

pub(super) fn parse(args: &[&str]) -> Option<Options> {
    let mut options = Options::default();
    let mut words = args.iter();
    while let Some(&word) = words.next() {
        let (flag, inline) = match word.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (word, None),
        };
        let mut value = |slot: &mut Option<String>| {
            let value = inline.or_else(|| words.next().copied())?;
            (slot.is_none() && !value.starts_with('-')).then(|| *slot = Some(value.to_string()))
        };
        match flag {
            "--scopes" => value(&mut options.scopes)?,
            "-s" | "--services" => value(&mut options.services)?,
            "--readonly" if inline.is_none() && !options.readonly => options.readonly = true,
            "--full" if inline.is_none() && !options.full => options.full = true,
            _ => return None,
        }
    }
    let chosen = [options.readonly, options.full, options.scopes.is_some()];
    (chosen.iter().filter(|&&c| c).count() <= 1).then_some(options)
}

fn csv(text: &str) -> impl Iterator<Item = &str> {
    text.split(',').map(str::trim).filter(|s| !s.is_empty())
}

/// The scope name prefixes a service name stands for.
fn prefixes(service: &str) -> Vec<&str> {
    match service {
        "sheets" => vec!["spreadsheets"],
        "slides" => vec!["presentations"],
        "docs" => vec!["documents"],
        "people" => vec!["contacts", "directory"],
        other => vec![other],
    }
}

fn belongs(scope: &str, service: &str) -> bool {
    let short = scope.strip_prefix(SCOPE).unwrap_or(scope);
    let first = short.split('.').next().unwrap_or(short);
    prefixes(service)
        .iter()
        .any(|p| first == *p || short.starts_with(&format!("{p}.")))
}

/// `cloud-platform` passes every service filter and counts for none.
fn kept(scope: &str, services: &[String]) -> bool {
    let platform = scope.strip_prefix(SCOPE) == Some("cloud-platform");
    services.is_empty() || platform || services.iter().any(|s| belongs(scope, s))
}

fn get(url: &str, headers: &[String]) -> Option<(u16, Vec<u8>)> {
    let options = ApiOptions {
        max_bytes: 16 * 1024 * 1024,
        timeout_ms: 30_000,
        ca_pem: None,
    };
    let response = CurlClient::new()
        .ok()?
        .api_get(url, headers, options)
        .ok()?;
    Some((response.status, response.body))
}

/// A Discovery document, from gws's 24-hour cache or from Google.
fn discovery(env: &Env<'_>, dir: &Path, api: &str, version: &str) -> Option<Json> {
    let cache = dir.join("cache").join(format!("{api}_{version}.json"));
    let fresh = std::fs::metadata(&cache)
        .and_then(|m| m.modified())
        .is_ok_and(|at| at.elapsed().unwrap_or_default() < Duration::from_secs(86400));
    if fresh {
        return Json::parse_exact(&std::fs::read_to_string(&cache).ok()?).ok();
    }
    let urls = [
        format!("https://www.googleapis.com/discovery/v1/apis/{api}/{version}/rest"),
        format!("https://{api}.googleapis.com/$discovery/rest?version={version}"),
    ];
    let body = urls.iter().find_map(|url| {
        let (status, body) = get(&account::endpoint(env, url)?, &[])?;
        (200..300).contains(&status).then_some(body)
    })?;
    let document = Json::parse_exact(std::str::from_utf8(&body).ok()?).ok()?;
    let _ = std::fs::create_dir_all(dir.join("cache")).and_then(|()| std::fs::write(&cache, &body));
    Some(document)
}

/// Add the scopes of requested services which the fixed lists do not cover.
fn augment(env: &Env<'_>, dir: &Path, list: &mut Vec<String>, services: &[String], readonly: bool) {
    let missing = services.iter().filter(|service| {
        !list
            .iter()
            .any(|s| !s.ends_with("/cloud-platform") && s.starts_with(SCOPE) && belongs(s, service))
    });
    let mut found = Vec::new();
    for service in missing {
        let Some((_, api, version)) = SERVICES.iter().find(|(name, ..)| name == service) else {
            continue;
        };
        let Some(document) = discovery(env, dir, api, version) else {
            continue;
        };
        let scopes = document
            .get("auth")
            .and_then(|v| v.get("oauth2"))
            .and_then(|v| v.get("scopes"))
            .and_then(Json::as_object);
        for (url, _) in scopes.into_iter().flatten() {
            let app_only = [
                "/auth/chat.app.",
                "/auth/chat.bot",
                "/auth/chat.import",
                "/auth/keep",
                "/auth/apps.alerts",
            ]
            .iter()
            .any(|part| url.contains(part));
            if !app_only && (!readonly || url.ends_with(".readonly")) {
                found.push(url.clone());
            }
        }
    }
    found.sort();
    found.dedup();
    found.retain(|s| !list.contains(s));
    list.extend(found);
}

/// `None`: cancelled. An empty choice means the usual scopes.
fn pick(services: &[String]) -> Option<Option<Vec<String>>> {
    let entries: Vec<(String, &str)> = SCOPES
        .iter()
        .map(|(short, label)| (format!("{SCOPE}{short}"), *label))
        .filter(|(scope, _)| kept(scope, services))
        .collect();
    let items: Vec<String> = entries
        .iter()
        .map(|(scope, label)| format!("{label}  {scope}"))
        .collect();
    let chosen = prompt::select("Select OAuth scopes", &items, &vec![true; items.len()])?;
    let scopes: Vec<String> = chosen.iter().map(|&i| entries[i].0.clone()).collect();
    Some((!scopes.is_empty()).then_some(scopes))
}

/// The scopes to ask for, in the order gws 0.22.5 sends them.
fn scopes(env: &Env<'_>, dir: &Path, options: &Options) -> Option<Vec<String>> {
    let services: Vec<String> = csv(options.services.as_deref().unwrap_or_default())
        .map(str::to_lowercase)
        .collect();
    let fixed = |short: &[(&str, &str)]| -> Vec<String> {
        short
            .iter()
            .map(|(name, _)| format!("{SCOPE}{name}"))
            .filter(|scope| kept(scope, &services))
            .collect()
    };
    let readonly: Vec<(String, &str)> = SCOPES[..DEFAULT]
        .iter()
        .map(|(name, _)| (format!("{}.readonly", name.trim_end_matches(".modify")), ""))
        .collect();
    let mut list = if let Some(custom) = &options.scopes {
        csv(custom).map(String::from).collect()
    } else {
        let asking = !options.readonly && !options.full && prompt::attended(env, 0);
        let picked = if asking { pick(&services)? } else { None };
        picked.unwrap_or_else(|| {
            let mut list = if options.readonly {
                let names: Vec<(&str, &str)> = readonly
                    .iter()
                    .map(|(name, l)| (name.as_str(), *l))
                    .collect();
                fixed(&names)
            } else if options.full {
                fixed(&SCOPES)
            } else {
                fixed(&SCOPES[..DEFAULT])
            };
            augment(env, dir, &mut list, &services, options.readonly);
            list
        })
    };
    // `gmail.metadata` narrows what a broader Gmail scope allows.
    let broader = ["gmail.modify", "gmail.readonly"].map(|s| format!("{SCOPE}{s}"));
    if list
        .iter()
        .any(|s| s == "https://mail.google.com/" || broader.contains(s))
    {
        list.retain(|s| *s != format!("{SCOPE}gmail.metadata"));
    }
    for identity in [
        "openid".to_string(),
        format!("{SCOPE}userinfo.email"),
        format!("{SCOPE}userinfo.profile"),
    ] {
        if !list.contains(&identity) {
            list.push(identity);
        }
    }
    Some(list)
}

/// Percent-encoding for a query value, leaving what the original leaves.
fn query(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:/@!$'()*,;".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn unescape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| value.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn random() -> Option<String> {
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(base64_url(&bytes).trim_end_matches('=').to_string())
}

/// The same port on both loopback addresses: the redirect names `localhost`,
/// and no other program should be able to take the address left over.
fn listen() -> std::io::Result<(u16, Vec<TcpListener>)> {
    let mut attempts = 0;
    loop {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = v4.local_addr()?.port();
        match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
            Ok(v6) => return Ok((port, vec![v4, v6])),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && attempts < 20 => attempts += 1,
            // No IPv6 loopback on this machine.
            Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => {
                return Ok((port, vec![v4]))
            }
            Err(e) => return Err(e),
        }
    }
}

/// Read one request. Only an answer carrying our `state` ends the wait.
fn answer(stream: &mut TcpStream, state: &str, until: Instant) -> Option<Result<String, String>> {
    // One limit for the whole request: a client sending a byte at a time must
    // not keep the browser waiting.
    let until = until.min(Instant::now() + Duration::from_secs(2));
    let mut request = Vec::new();
    let mut chunk = [0; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 16 * 1024 {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&request);
    let mut words = text.lines().next()?.split(' ');
    let (method, target) = (words.next()?, words.next()?);
    let pairs: Vec<(&str, String)> = target
        .strip_prefix("/?")?
        .split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k, unescape(v)))
        .collect();
    let value = |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v);
    if method != "GET" || value("state").map(String::as_str) != Some(state) {
        return None;
    }
    if let Some(error) = value("error") {
        return Some(Err(error.clone()));
    }
    value("code").filter(|c| !c.is_empty()).cloned().map(Ok)
}

fn wait(
    listeners: &[TcpListener],
    state: &str,
    limit: Duration,
) -> Result<(String, TcpStream), String> {
    let until = Instant::now() + limit;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("timed out waiting for the browser".into());
        }
        // A trapped signal does not end the process, so it must end the wait.
        if [libc::SIGINT, libc::SIGTERM, libc::SIGHUP]
            .into_iter()
            .any(crate::shell::signal_pending)
        {
            return Err("interrupted".into());
        }
        let mut fds: Vec<libc::pollfd> = listeners
            .iter()
            .map(|l| libc::pollfd {
                fd: l.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let ms = left.as_millis().min(1000) as i32 + 1;
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) } <= 0 {
            continue;
        }
        for (listener, fd) in listeners.iter().zip(&fds) {
            if fd.revents == 0 {
                continue;
            }
            let Ok((mut stream, _)) = listener.accept() else {
                continue;
            };
            match answer(&mut stream, state, until) {
                Some(Ok(code)) => return Ok((code, stream)),
                Some(Err(error)) => {
                    let _ = stream.write_all(REJECT.as_bytes());
                    return Err(error);
                }
                None => {
                    let _ = stream.write_all(REJECT.as_bytes());
                }
            }
        }
    }
}

fn exchange(env: &Env<'_>, body: &str) -> Result<(String, String), String> {
    let unsent =
        || format!("Failed to send token request: error sending request for url ({TOKEN_URI})");
    let url = account::endpoint(env, TOKEN_URI).ok_or_else(unsent)?;
    let headers = ["Content-Type: application/x-www-form-urlencoded".to_string()];
    let response = CurlClient::new()
        .and_then(|mut c| c.request("POST", &url, &headers, Some(body.as_bytes())))
        .map_err(|_| unsent())?;
    if !(200..300).contains(&response.status) {
        let reason = match response.status {
            400 => " Bad Request",
            401 => " Unauthorized",
            403 => " Forbidden",
            _ => "",
        };
        return Err(format!(
            "Token exchange failed with status {}{reason}: {}",
            response.status,
            String::from_utf8_lossy(&response.body)
        ));
    }
    let reply = std::str::from_utf8(&response.body)
        .ok()
        .and_then(|text| Json::parse_exact(text).ok());
    let token = |name: &str| reply.as_ref().and_then(|r| r.get_str(name));
    let Some(access) = token("access_token") else {
        return Err("Failed to parse token response: error decoding response body".into());
    };
    let Some(refresh) = token("refresh_token") else {
        return Err("OAuth flow completed but no refresh token was returned. Ensure the OAuth consent screen includes 'offline' access.".into());
    };
    Ok((access.to_string(), refresh.to_string()))
}

fn email(env: &Env<'_>, token: &str) -> Option<String> {
    let bearer = [format!("Authorization: Bearer {token}")];
    let (status, body) = get(&account::endpoint(env, USERINFO_URI)?, &bearer)?;
    let user = Json::parse_exact(std::str::from_utf8(&body).ok()?).ok()?;
    (200..300)
        .contains(&status)
        .then(|| user.get_str("email"))?
        .map(str::to_string)
}

/// `client_secret.json` as the original writes it: fields in this order.
pub(super) fn save_client(
    env: &Env<'_>,
    dir: &Path,
    id: &str,
    secret: &str,
    project: &str,
) -> Option<()> {
    let mut fields = Vec::new();
    for (key, value) in [
        ("client_id", id),
        ("client_secret", secret),
        ("project_id", project),
        ("auth_uri", AUTH_URI),
        ("token_uri", TOKEN_URI),
        (
            "auth_provider_x509_cert_url",
            "https://www.googleapis.com/oauth2/v1/certs",
        ),
    ] {
        field(&mut fields, key, value);
    }
    fields.push((
        "redirect_uris".into(),
        Json::Array(vec![Json::Str("http://localhost".into())]),
    ));
    let mut text = String::new();
    let file = Json::Object(vec![("installed".into(), Json::Object(fields))]);
    crate::gcloud::write_json_pretty(&file, 0, &mut text);
    account::store(env, dir, "file").write("client_secret.json", text.as_bytes())
}

/// The OAuth client: from the environment, else from `client_secret.json`.
fn client(env: &Env<'_>, dir: &Path) -> Option<(String, String)> {
    let path = dir.join("client_secret.json");
    let saved = auth::client_config(&path);
    let named = (
        env.get("GOOGLE_WORKSPACE_CLI_CLIENT_ID"),
        env.get("GOOGLE_WORKSPACE_CLI_CLIENT_SECRET"),
    );
    let (id, secret) = match named {
        (Some(id), Some(secret)) => (id.to_string(), secret.to_string()),
        _ => {
            let saved = saved.as_ref()?;
            (saved.client_id.clone(), saved.client_secret.clone())
        }
    };
    // Kept so the login survives the variables going away.
    if !path.exists() {
        let project = saved.map(|s| s.project_id).unwrap_or_default();
        let _ = save_client(env, dir, &id, &secret, &project);
    }
    Some((id, secret))
}

/// A keychain item made by another program cannot be read without a dialog;
/// that program can still log in.
fn unreadable_for_us(env: &Env<'_>, store: &Store<'_>) -> bool {
    store.login_possible().is_err() && prompt::original(env)
}

/// `auth login`, or `None` to leave the whole command to an installed gws.
pub(super) fn run(env: &Env<'_>, dir: &Path, options: &Options) -> Option<CliOutput> {
    let picking = !options.readonly && !options.full && options.scopes.is_none();
    if picking && prompt::attended(env, 0) && prompt::original(env) {
        return None;
    }
    let backend = account::backend(env, &mut String::new());
    if unreadable_for_us(env, &account::store(env, dir, backend)) {
        return None;
    }
    Some(report(env, dir, options))
}

/// The whole flow. The URL is written while it runs; the report is returned.
pub(super) fn report(env: &Env<'_>, dir: &Path, options: &Options) -> CliOutput {
    match flow(env, dir, options) {
        Ok(output) => output,
        Err(Failed::Cancelled) => auth::failure(env, String::new(), 400, "Login cancelled"),
        Err(Failed::Auth(before, message)) => auth::failure(env, before, 401, &message),
    }
}

enum Failed {
    Cancelled,
    /// What stderr still has to show before the error, and the message.
    Auth(String, String),
}

fn flow(env: &Env<'_>, dir: &Path, options: &Options) -> Result<CliOutput, Failed> {
    let plain = |message: String| Failed::Auth(String::new(), message);
    let Some((id, secret)) = client(env, dir) else {
        return Err(plain(format!(
            "No OAuth client configured.\n\nEither:\n  1. Run `gws auth setup` to configure a GCP project and OAuth client\n  2. Download client_secret.json from Google Cloud Console and save it to:\n     {}\n  3. Set env vars: GOOGLE_WORKSPACE_CLI_CLIENT_ID and GOOGLE_WORKSPACE_CLI_CLIENT_SECRET",
            dir.join("client_secret.json").display()
        )));
    };
    let mut warnings = String::new();
    let backend = account::backend(env, &mut warnings);
    let store = account::store(env, dir, backend);
    store
        .login_possible()
        .map_err(|e| Failed::Auth(warnings.clone(), e))?;
    let wanted = scopes(env, dir, options).ok_or(Failed::Cancelled)?;

    let oauth = |e: String| plain(format!("OAuth flow failed: {e}"));
    let (port, listeners) =
        listen().map_err(|e| plain(format!("Failed to start local server: {e}")))?;
    let redirect = format!("http://localhost:{port}");
    let (Some(state), Some(verifier)) = (random(), random()) else {
        return Err(oauth("no random numbers".into()));
    };
    let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
    let challenge = base64_url(digest.as_ref());
    let list: Vec<String> = wanted.iter().map(|s| query(s)).collect();
    prompt::say(&format!(
        "Open this URL in your browser to authenticate:\n\n  {AUTH_URI}?scope={}&access_type=offline&redirect_uri={redirect}&response_type=code&client_id={}&prompt=select_account+consent&state={state}&code_challenge={}&code_challenge_method=S256\n\n",
        list.join("%20"),
        query(&id),
        challenge.trim_end_matches('='),
    ));
    let limit = env
        .get("RUSH_GWS_LOGIN_TIMEOUT_MS")
        .filter(|_| cfg!(debug_assertions))
        .and_then(|ms| ms.parse().ok())
        .map_or(WAIT, Duration::from_millis);
    let (code, mut browser) = wait(&listeners, &state, limit).map_err(oauth)?;
    let _ = browser.write_all(PAGE.as_bytes());
    drop((browser, listeners));

    let body = form(&[
        ("client_id", &id),
        ("client_secret", &secret),
        ("code", &code),
        ("redirect_uri", &redirect),
        ("grant_type", "authorization_code"),
        ("code_verifier", &verifier),
    ]);
    let (access, refresh) = exchange(env, &body).map_err(plain)?;
    let account_email = email(env, &access);

    let mut credentials = Vec::new();
    field(&mut credentials, "type", "authorized_user");
    field(&mut credentials, "client_id", &id);
    field(&mut credentials, "client_secret", &secret);
    field(&mut credentials, "refresh_token", &refresh);
    let text = pretty(Json::Object(credentials));
    if let Err(e) = store.save_login(text.trim_end().as_bytes()) {
        let message = format!("Failed to encrypt credentials: {e}");
        return Err(Failed::Auth(warnings + &store.notice(), message));
    }
    // Cached access tokens may belong to the account logged in before.
    for name in ["token_cache.json", "sa_token_cache.json"] {
        let _ = std::fs::remove_file(dir.join(name));
    }

    let mut out = Vec::new();
    field(&mut out, "status", "success");
    field(
        &mut out,
        "message",
        "Authentication successful. Encrypted credentials saved.",
    );
    field(
        &mut out,
        "account",
        account_email.as_deref().unwrap_or("(unknown)"),
    );
    field(
        &mut out,
        "credentials_file",
        &dir.join("credentials.enc").display().to_string(),
    );
    field(&mut out, "encryption", "AES-256-GCM (key in OS keyring or local `.encryption_key`; set GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=file for headless)");
    let wanted = wanted.into_iter().map(Json::Str).collect();
    out.push(("scopes".into(), Json::Array(wanted)));
    Ok(local(
        0,
        pretty(Json::Object(out)),
        warnings + &store.notice(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_and_encodings() {
        for bad in [
            &["--readonly=1"][..],
            &["--readonly", "--readonly"],
            &["--scopes", "a", "--scopes", "b"],
            &["--services", "-x"],
        ] {
            assert!(parse(bad).is_none(), "{bad:?}");
        }
        assert!(parse(&["-s", "drive", "--full"]).is_some());
        assert_eq!(unescape("a%2Fb+c%zz%4"), "a/b c%zz%4");
        assert_eq!(query("a b&c=d#e%+"), "a%20b%26c%3Dd%23e%25%2B");
        assert!(kept("https://www.googleapis.com/auth/cloud-platform", &[]));
    }

    #[test]
    fn a_silent_connection_and_other_methods_are_not_answers() {
        let (port, listeners) = listen().unwrap();
        for request in ["", "POST /?state=s&code=c HTTP/1.1\r\n\r\n", "junk"] {
            let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            client.write_all(request.as_bytes()).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            let (mut stream, _) = listeners[0].accept().unwrap();
            assert_eq!(
                answer(&mut stream, "s", Instant::now() + WAIT),
                None,
                "{request:?}"
            );
        }
    }

    #[test]
    fn an_unreadable_keychain_goes_to_an_installed_original() {
        struct Locked;
        impl super::super::store::Keyring for Locked {
            fn get(&self) -> Result<Option<Vec<u8>>, ()> {
                Err(())
            }
            fn add(&self, _: &[u8]) -> Result<(), ()> {
                Err(())
            }
        }
        let dir = std::env::temp_dir().join(format!("rush-gws39-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("gws");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let vars = Default::default();
        let path = [("PATH".to_string(), dir.display().to_string())];
        let found = Env {
            vars: &vars,
            temp: &path,
        };
        let none = Env {
            vars: &vars,
            temp: &[],
        };
        let mut store = account::store(&found, &dir, "file");
        assert!(!unreadable_for_us(&found, &store));
        store.keyring = Some(Box::new(Locked));
        assert!(unreadable_for_us(&found, &store));
        assert!(!unreadable_for_us(&none, &store));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
