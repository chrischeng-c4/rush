//! Native `gcloud auth login` and `gcloud auth application-default login` (#393).
//!
//! Uses shared loopback/PKCE/state/cancellation helpers from
//! `crate::google::oauth`. Never uses Google's bundled `gcloud` OAuth client
//! and never stores any `client_secret` in this repository.
//!
//! Ported in part from Google Cloud SDK 594.0.1 (Apache-2.0, Copyright Google LLC):
//! - `lib/surface/auth/login.py`
//! - `lib/surface/auth/application_default/login.py`
//! - `lib/googlecloudsdk/core/credentials/flow.py`
//! - `lib/googlecloudsdk/core/credentials/creds.py`
//! - `lib/googlecloudsdk/api_lib/auth/util.py`
//! - `lib/googlecloudsdk/core/config.py`

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::auth::invalidate_daemon_cache;
use super::config_write;
use super::store::{
    check_parent_dir_writable, ActivateWriteError, ActivateWriteRequest, CachedToken, Store,
};
use super::token;
use crate::curl_ffi::{ApiOptions, CurlClient};
use crate::google::oauth::{self, WaitError, WaitOutcome};
use crate::google::{field, local, read_text, CliOutput, Env};
use crate::ipc::Json;

/// Rush's own OAuth 2.0 Desktop app client ID (GCP project: `Rustation`).
///
/// Centralized here so maintainers only edit one constant after completing
/// `docs/gcloud-oauth-setup.md`. Never put Google's `gcloud` client ID or any
/// `client_secret` in this repository.
pub(crate) const RUSH_OAUTH_CLIENT_ID: &str = "";

const DEFAULT_AUTH_URI: &str = "https://accounts.google.com/o/oauth2/auth";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const DEFAULT_REVOKE_URI: &str = "https://oauth2.googleapis.com/revoke";
const USERINFO_URI: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
const CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const GOOGLE_DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive";
const REAUTH_SCOPE: &str = "https://www.googleapis.com/auth/accounts.reauth";
const DEFAULT_UNIVERSE_DOMAIN: &str = "googleapis.com";
const TEST_OAUTH_BASE_ENV: &str = "RUSH_GCLOUD_OAUTH_BASE";
const TEST_CLIENT_ID_ENV: &str = "RUSH_GCLOUD_OAUTH_CLIENT_ID";
const TEST_TIMEOUT_MS_ENV: &str = "RUSH_GCLOUD_LOGIN_TIMEOUT_MS";
const TEST_NO_OPEN_ENV: &str = "RUSH_GCLOUD_NO_OPEN_BROWSER";
const TEST_OPEN_CMD_ENV: &str = "RUSH_GCLOUD_OPEN_CMD";
const LOGIN_WAIT: Duration = Duration::from_secs(300);
const MAX_CLIENT_FILE_BYTES: u64 = 64 * 1024;

const CLOUDSDK_SCOPES: &[&str] = &[
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    CLOUD_PLATFORM_SCOPE,
    "https://www.googleapis.com/auth/appengine.admin",
    "https://www.googleapis.com/auth/sqlservice.login",
    "https://www.googleapis.com/auth/compute",
];

const ADC_DEFAULT_SCOPES: &[&str] = &[
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    CLOUD_PLATFORM_SCOPE,
    "https://www.googleapis.com/auth/sqlservice.login",
];

const LANDING_OK: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<!DOCTYPE html><html><head><meta charset=\"UTF-8\"><title>Callback Received</title></head><body><h1>Callback received.</h1><p>You may close this window and return to your terminal to check the result.</p></body></html>";

/// Step 0 read-only check for the shared `legacy_credentials` parent directory
/// when `[ACCOUNT]` is omitted. Rejects non-directory obstacles (e.g. a regular
/// file) before opening a browser or sending any request.
fn check_legacy_parent_writable(store: &Store) -> Result<(), String> {
    let parent = store.config_dir().join("legacy_credentials");
    match std::fs::symlink_metadata(&parent) {
        Ok(meta) if !meta.is_dir() => Err(format!(
            "legacy credentials path {} is not a directory",
            parent.display()
        )),
        Ok(_) => {
            let Ok(c_path) = std::ffi::CString::new(parent.to_string_lossy().as_bytes()) else {
                return Err(format!("invalid path: {}", parent.display()));
            };
            let rc = unsafe { libc::access(c_path.as_ptr(), libc::W_OK | libc::X_OK) };
            if rc != 0 {
                return Err(format!(
                    "legacy credentials directory {} is not writable: {}",
                    parent.display(),
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            check_parent_dir_writable(&parent).map_err(|e| e.to_string())
        }
        Err(e) => Err(format!("cannot inspect {}: {e}", parent.display())),
    }
}

/// Step 0 read-only check for `application-default login` only (does not inspect
/// `credentials.db`, `access_tokens.db`, or active configuration so CLI errors
/// never block ADC login).
fn check_adc_write_target(store: &Store) -> Result<(), String> {
    let adc = store.adc_path();
    match std::fs::symlink_metadata(&adc) {
        Ok(meta) if meta.is_dir() => {
            return Err(format!("ADC path {} is a directory", adc.display()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!("cannot inspect {}: {e}", adc.display()));
        }
    }
    check_parent_dir_writable(&adc).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Cli,
    Adc,
}

#[derive(Debug, Clone)]
struct LoginArgs {
    target: Target,
    account: Option<String>,
    project: Option<String>,
    configuration: Option<String>,
    quiet: bool,
    activate: bool,
    brief: bool,
    force: bool,
    enable_gdrive_access: bool,
    update_adc: bool,
    add_quota_project_to_adc: bool,
    launch_browser: bool,
    browser: bool,
    remote_bootstrap: Option<String>,
    client_id_file: Option<String>,
    scopes: Option<Vec<String>>,
}

impl LoginArgs {
    fn new(target: Target) -> Self {
        Self {
            target,
            account: None,
            project: None,
            configuration: None,
            quiet: false,
            activate: true,
            brief: false,
            force: false,
            enable_gdrive_access: false,
            update_adc: false,
            add_quota_project_to_adc: false,
            launch_browser: true,
            browser: true,
            remote_bootstrap: None,
            client_id_file: None,
            scopes: None,
        }
    }
}

#[derive(Debug, Clone)]
struct OAuthClient {
    client_id: String,
    client_secret: String,
    auth_uri: String,
    token_uri: String,
    raw_token_uri: String,
}

#[derive(Debug)]
enum ParseResult {
    Ok(LoginArgs),
    ValidationError(String),
    Unsupported(String),
}

/// Fast predicate used by `gcloud::classify` and `google::streams`.
/// Returns `true` only when the command and all supplied flags are natively supported.
pub(crate) fn is_login_command(args: &[String]) -> bool {
    let Some((target, cmd_end)) = match_command(args) else {
        return false;
    };
    matches!(parse_args(args, target, cmd_end), ParseResult::Ok(_))
}

fn match_command(args: &[String]) -> Option<(Target, usize)> {
    // Allow global flags before `auth ...` only when they don't consume the subcommand.
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "auth" {
            let next = args.get(i + 1).map(String::as_str)?;
            if next == "login" {
                return Some((Target::Cli, i + 2));
            }
            if next == "application-default" && args.get(i + 2).map(String::as_str) == Some("login")
            {
                return Some((Target::Adc, i + 3));
            }
            return None;
        }
        if matches!(a, "--quiet" | "-q") {
            i += 1;
        } else if matches!(
            a,
            "--project" | "--account" | "--configuration" | "--billing-project"
        ) {
            i += 2;
        } else if a.starts_with("--project=")
            || a.starts_with("--account=")
            || a.starts_with("--configuration=")
            || a.starts_with("--billing-project=")
        {
            i += 1;
        } else {
            return None;
        }
    }
    None
}

fn parse_args(args: &[String], target: Target, cmd_end: usize) -> ParseResult {
    let mut parsed = LoginArgs::new(target);
    let mut global_account: Option<String> = None;
    let mut positional_account: Option<String> = None;

    // Collect slices: global prefix before `auth ...` + everything after command words.
    let cmd_len = match target {
        Target::Cli => 2,
        Target::Adc => 3,
    };
    let prefix_end = cmd_end - cmd_len;
    let mut tokens: Vec<&str> = Vec::with_capacity(args.len() - cmd_len);
    for s in &args[..prefix_end] {
        tokens.push(s.as_str());
    }
    for s in &args[cmd_end..] {
        tokens.push(s.as_str());
    }

    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        if !tok.starts_with('-') {
            if positional_account.is_some() {
                return ParseResult::ValidationError(format!("unrecognized argument: {tok}"));
            }
            positional_account = Some(tok.to_string());
            i += 1;
            continue;
        }
        let (flag, inline) = match tok.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (tok, None),
        };
        let next_val = |idx: &mut usize| -> Result<String, String> {
            if let Some(v) = inline {
                if v.is_empty() {
                    return Err(format!("argument {flag}: expected non-empty value"));
                }
                return Ok(v.to_string());
            }
            *idx += 1;
            let Some(v) = tokens.get(*idx) else {
                return Err(format!("argument {flag}: expected one argument"));
            };
            if v.is_empty() {
                return Err(format!("argument {flag}: expected non-empty value"));
            }
            if v.starts_with('-') && *v != "-" {
                return Err(format!("argument {flag}: expected one argument"));
            }
            Ok((*v).to_string())
        };
        let no_val = || -> Result<(), String> {
            if inline.is_some() {
                return Err(format!("argument {flag}: ignored explicit argument"));
            }
            Ok(())
        };

        match flag {
            "--project" => match next_val(&mut i) {
                Ok(v) => parsed.project = Some(v),
                Err(e) => return ParseResult::ValidationError(e),
            },
            "--account" => match next_val(&mut i) {
                Ok(v) => global_account = Some(v),
                Err(e) => return ParseResult::ValidationError(e),
            },
            "--configuration" => match next_val(&mut i) {
                Ok(v) => parsed.configuration = Some(v),
                Err(e) => return ParseResult::ValidationError(e),
            },
            "--billing-project" => {
                if let Err(e) = next_val(&mut i) {
                    return ParseResult::ValidationError(e);
                }
                return ParseResult::Unsupported(format!("`gcloud auth` flag `{flag}`"));
            }
            "--quiet" | "-q" => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.quiet = true;
            }
            "--launch-browser" => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.launch_browser = true;
            }
            "--no-launch-browser" => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.launch_browser = false;
            }
            "--browser" => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.browser = true;
            }
            "--no-browser" => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.browser = false;
            }
            "--remote-bootstrap" => match next_val(&mut i) {
                Ok(v) => parsed.remote_bootstrap = Some(v),
                Err(e) => return ParseResult::ValidationError(e),
            },
            "--client-id-file" => match next_val(&mut i) {
                Ok(v) => parsed.client_id_file = Some(v),
                Err(e) => return ParseResult::ValidationError(e),
            },
            "--activate" if target == Target::Cli => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.activate = true;
            }
            "--no-activate" | "--do-not-activate" if target == Target::Cli => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.activate = false;
            }
            "--brief" if target == Target::Cli => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.brief = true;
            }
            "--force" if target == Target::Cli => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.force = true;
            }
            "--enable-gdrive-access" if target == Target::Cli => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.enable_gdrive_access = true;
            }
            "--update-adc" if target == Target::Cli => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.update_adc = true;
            }
            "--add-quota-project-to-adc" if target == Target::Cli => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                parsed.add_quota_project_to_adc = true;
            }
            "--scopes" if target == Target::Adc => match next_val(&mut i) {
                Ok(v) => {
                    let list: Vec<String> = v
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect();
                    if list.is_empty() {
                        return ParseResult::ValidationError(
                            "argument --scopes: expected at least one scope".into(),
                        );
                    }
                    parsed.scopes = Some(list);
                }
                Err(e) => return ParseResult::ValidationError(e),
            },
            "--disable-quota-project" if target == Target::Adc => {
                if let Err(e) = no_val() {
                    return ParseResult::ValidationError(e);
                }
                return ParseResult::Unsupported(
                    "`gcloud auth application-default login` flag `--disable-quota-project`".into(),
                );
            }
            "--cred-file" | "--login-config" => {
                return ParseResult::Unsupported(format!("`gcloud auth` flag `{flag}`"));
            }
            _ => {
                let cmd = match target {
                    Target::Cli => "gcloud auth login",
                    Target::Adc => "gcloud auth application-default login",
                };
                return ParseResult::Unsupported(format!("`{cmd}` flag `{flag}`"));
            }
        }
        i += 1;
    }

    parsed.account = positional_account.or(global_account);

    if !parsed.browser && parsed.remote_bootstrap.is_some() {
        return ParseResult::ValidationError(
            "argument --no-browser: Not allowed with argument --remote-bootstrap".into(),
        );
    }
    if parsed.target == Target::Cli && parsed.add_quota_project_to_adc {
        if !parsed.update_adc {
            return ParseResult::ValidationError(
                "--add-quota-project-to-adc cannot be specified without specifying --update-adc."
                    .into(),
            );
        }
        return ParseResult::Unsupported(
            "`gcloud auth login` flag `--add-quota-project-to-adc`".into(),
        );
    }
    if parsed.target == Target::Adc && parsed.client_id_file.is_some() && !parsed.launch_browser {
        return ParseResult::ValidationError(
            "argument --no-launch-browser: `--no-launch-browser` flow no longer works with the `--client-id-file`. Please replace `--no-launch-browser` with `--no-browser`."
                .into(),
        );
    }
    if let (Target::Adc, Some(scopes)) = (parsed.target, &parsed.scopes) {
        if !scopes.iter().any(|s| s == CLOUD_PLATFORM_SCOPE) {
            return ParseResult::ValidationError(format!(
                "{CLOUD_PLATFORM_SCOPE} scope is required but not requested. Please include it in the --scopes flag."
            ));
        }
    }
    ParseResult::Ok(parsed)
}

fn path_value<'a>(env: &'a Env<'_>) -> &'a str {
    env.nonempty("PATH").unwrap_or("/usr/bin:/bin")
}

fn original_installed(arg0: &str, env: &Env<'_>) -> bool {
    if arg0.contains('/') {
        return Path::new(arg0)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    }
    crate::shell::Shell::search_path(path_value(env), "gcloud").is_some()
}

fn hand_over(arg0: &str, env: &Env<'_>, reason: &str) -> Option<CliOutput> {
    if env.get("RUSH_TOOL_STRICT") == Some("1") || original_installed(arg0, env) {
        return None;
    }
    Some(local(
        3,
        String::new(),
        format!(
            "rush: gcloud: {reason} is not supported natively and requires the original gcloud\n"
        ),
    ))
}

fn resolve_config_dir(env: &Env<'_>) -> Option<PathBuf> {
    if let Some(d) = env.nonempty("CLOUDSDK_CONFIG") {
        return Some(PathBuf::from(d));
    }
    let home = env.nonempty("HOME")?;
    Some(PathBuf::from(home).join(".config").join("gcloud"))
}

fn check_auth_endpoint(env: &Env<'_>, uri: &str) -> Result<String, String> {
    let trimmed = uri.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.contains(['?', '#'])
        || !oauth::allowed_google_host(trimmed)
    {
        return Err(
            "invalid `auth_uri` in OAuth client file: only HTTPS Google OAuth endpoints are allowed"
                .into(),
        );
    }
    oauth::endpoint_override(env, TEST_OAUTH_BASE_ENV, trimmed).ok_or_else(|| {
        format!(
            "invalid `{TEST_OAUTH_BASE_ENV}` override: only loopback HTTP URLs are allowed in debug builds"
        )
    })
}

fn check_token_endpoint(env: &Env<'_>, uri: &str) -> Result<String, String> {
    token::resolve_token_endpoint(uri, env.nonempty(TEST_OAUTH_BASE_ENV))
        .map_err(|e| token::scrub_secrets(&e.to_string(), &[]))
}

fn load_client_file(env: &Env<'_>, path_str: &str) -> Result<OAuthClient, String> {
    let path = Path::new(path_str);
    let safe_path = token::scrub_secrets(path_str, &[]);
    let text = read_text(path, MAX_CLIENT_FILE_BYTES)
        .ok_or_else(|| format!("cannot read OAuth client file: \"{safe_path}\""))?;
    let json = Json::parse_exact(&text)
        .map_err(|_| format!("OAuth client file \"{safe_path}\" is not valid JSON."))?;
    let Some(root) = json.as_object() else {
        return Err(
            "OAuth client file must contain a JSON object with a single \"installed\" key.".into(),
        );
    };
    if root.len() != 1 || root[0].0 != "installed" {
        let found = token::scrub_secrets(
            root.first().map(|(k, _)| k.as_str()).unwrap_or("(empty)"),
            &[],
        );
        return Err(format!(
            "Only OAuth client IDs of type 'installed' (Desktop app) are supported, but encountered '{found}'."
        ));
    }
    let installed = &root[0].1;
    let client_id = installed
        .get_str("client_id")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "OAuth client file is missing a non-empty \"client_id\" field.".to_string()
        })?;
    let client_secret = match installed.get("client_secret") {
        None | Some(Json::Null) => String::new(),
        Some(Json::Str(s)) => s.clone(),
        Some(_) => {
            return Err("OAuth client file field \"client_secret\" must be a string.".into())
        }
    };
    let auth_raw = installed.get_str("auth_uri").unwrap_or(DEFAULT_AUTH_URI);
    let token_raw = installed.get_str("token_uri").unwrap_or(DEFAULT_TOKEN_URI);
    let auth_uri = check_auth_endpoint(env, auth_raw)?;
    let token_uri = check_token_endpoint(env, token_raw)?;
    Ok(OAuthClient {
        client_id: client_id.to_string(),
        client_secret,
        auth_uri,
        token_uri,
        raw_token_uri: token_raw.trim().to_string(),
    })
}

fn resolve_client(env: &Env<'_>, args: &LoginArgs) -> Result<OAuthClient, String> {
    if let Some(path) = &args.client_id_file {
        return load_client_file(env, path);
    }
    let built_in_id = if !RUSH_OAUTH_CLIENT_ID.is_empty() {
        RUSH_OAUTH_CLIENT_ID
    } else if cfg!(debug_assertions) {
        env.nonempty(TEST_CLIENT_ID_ENV).unwrap_or("")
    } else {
        ""
    };
    if !built_in_id.is_empty() {
        let auth_uri = check_auth_endpoint(env, DEFAULT_AUTH_URI)?;
        let token_uri = check_token_endpoint(env, DEFAULT_TOKEN_URI)?;
        return Ok(OAuthClient {
            client_id: built_in_id.to_string(),
            client_secret: String::new(),
            auth_uri,
            token_uri,
            raw_token_uri: DEFAULT_TOKEN_URI.to_string(),
        });
    }
    let msg = match args.target {
        Target::Cli => concat!(
            "No Rush OAuth client ID is configured in this build yet (GCP project: Rustation).\n",
            "\n",
            "To authenticate now, use one of:\n",
            "  1. Pass your own Desktop app client JSON: --client-id-file=/path/to/client_secret.json\n",
            "  2. Use a service account key: gcloud auth activate-service-account --key-file=KEY.json\n",
            "  3. Provide an existing token: CLOUDSDK_AUTH_ACCESS_TOKEN=<token>\n",
            "\n",
            "Maintainers: see docs/gcloud-oauth-setup.md to register the Rustation OAuth client.\n"
        ),
        Target::Adc => concat!(
            "No Rush OAuth client ID is configured in this build yet (GCP project: Rustation).\n",
            "\n",
            "To provide Application Default Credentials now, use one of:\n",
            "  1. Pass your own Desktop app client JSON: --client-id-file=/path/to/client_secret.json\n",
            "  2. Point GOOGLE_APPLICATION_CREDENTIALS to a service account key JSON file\n",
            "\n",
            "Maintainers: see docs/gcloud-oauth-setup.md to register the Rustation OAuth client.\n"
        ),
    };
    Err(msg.to_string())
}

fn scopes_for(args: &LoginArgs) -> Vec<String> {
    match args.target {
        Target::Cli => {
            let mut scopes: Vec<String> = CLOUDSDK_SCOPES.iter().map(|s| (*s).into()).collect();
            scopes.push(REAUTH_SCOPE.into());
            if args.enable_gdrive_access {
                scopes.push(GOOGLE_DRIVE_SCOPE.into());
            }
            scopes
        }
        Target::Adc => args
            .scopes
            .clone()
            .unwrap_or_else(|| ADC_DEFAULT_SCOPES.iter().map(|s| (*s).into()).collect()),
    }
}

fn timeout_limit(env: &Env<'_>) -> Duration {
    env.get(TEST_TIMEOUT_MS_ENV)
        .filter(|_| cfg!(debug_assertions))
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(LOGIN_WAIT, Duration::from_millis)
}

fn maybe_open_browser(env: &Env<'_>, args: &LoginArgs, url: &str) {
    if !args.launch_browser {
        return;
    }
    if cfg!(debug_assertions) {
        if let Some(launcher) = env.nonempty(TEST_OPEN_CMD_ENV) {
            if let Err(e) = Command::new(launcher)
                .arg(url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                let safe = token::scrub_secrets(&e.to_string(), &[]);
                oauth::say_stderr(&format!(
                    "Warning: could not launch browser automatically ({safe}). Open the URL above manually.\n"
                ));
            }
            return;
        }
        if env.nonempty(TEST_NO_OPEN_ENV).is_some() || env.nonempty(TEST_OAUTH_BASE_ENV).is_some() {
            return;
        }
    }
    if let Err(e) = Command::new("/usr/bin/open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        let safe = token::scrub_secrets(&e.to_string(), &[]);
        oauth::say_stderr(&format!(
            "Warning: could not launch browser automatically ({safe}). Open the URL above manually.\n"
        ));
    }
}

fn redact_login_text(text: &str, secrets: &[&str]) -> String {
    token::scrub_secrets(text, secrets)
}

fn build_auth_url(
    auth_uri: &str,
    client_id: &str,
    scopes: &[String],
    state: &str,
    challenge: &str,
    redirect_uri: Option<&str>,
    remote: bool,
) -> String {
    let scope_enc = scopes
        .iter()
        .map(|s| oauth::query(s))
        .collect::<Vec<_>>()
        .join("%20");
    let mut url = format!(
        "{auth_uri}?response_type=code&client_id={}&scope={scope_enc}&state={}&code_challenge={}&code_challenge_method=S256&access_type=offline&prompt=consent",
        oauth::query(client_id),
        oauth::query(state),
        oauth::query(challenge),
    );
    if let Some(redir) = redirect_uri {
        url.push_str("&redirect_uri=");
        url.push_str(&oauth::query(redir));
    }
    if remote {
        url.push_str("&token_usage=remote");
    }
    url
}

struct TokenResponse {
    access_token: String,
    refresh_token: String,
    id_token: Option<String>,
    expires_in: Option<i64>,
    granted_scopes: Option<Vec<String>>,
}

enum LoginError {
    Client(String),
    Cancelled(String),
    Timeout(String),
    Rejected(String),
    Exchange(String),
    Network(String),
    Storage(String),
}

impl LoginError {
    fn message(&self) -> &str {
        match self {
            LoginError::Client(m)
            | LoginError::Cancelled(m)
            | LoginError::Timeout(m)
            | LoginError::Rejected(m)
            | LoginError::Exchange(m)
            | LoginError::Network(m)
            | LoginError::Storage(m) => m,
        }
    }
}

fn exchange_code(
    client: &OAuthClient,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<TokenResponse, LoginError> {
    let mut fields = vec![
        ("code", code),
        ("client_id", client.client_id.as_str()),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier),
    ];
    if !client.client_secret.is_empty() {
        fields.push(("client_secret", client.client_secret.as_str()));
    }
    let body = oauth::form(&fields);
    let headers = [
        "Content-Type: application/x-www-form-urlencoded".to_string(),
        "Accept: application/json".to_string(),
    ];
    let mut curl = CurlClient::new()
        .map_err(|_| LoginError::Network("Failed to initialize HTTP client.".into()))?;
    let resp = curl
        .post_no_redirect(
            &client.token_uri,
            &headers,
            body.as_bytes(),
            ApiOptions {
                max_bytes: 1024 * 1024,
                timeout_ms: 30_000,
                ca_pem: None,
            },
        )
        .map_err(|_| {
            LoginError::Network(
                "Network error: failed to reach Google OAuth token endpoint.".into(),
            )
        })?;
    if (300..400).contains(&resp.status) {
        return Err(LoginError::Exchange(format!(
            "Refusing to follow HTTP {} redirect from token endpoint.",
            resp.status
        )));
    }

    let secrets = [code, verifier, client.client_secret.as_str()];
    let text = std::str::from_utf8(&resp.body).unwrap_or("");
    let json = Json::parse_exact(text).ok();

    if !(200..300).contains(&resp.status) {
        let oauth_err = json.as_ref().and_then(|j| j.get_str("error")).unwrap_or("");
        let oauth_desc = json
            .as_ref()
            .and_then(|j| j.get_str("error_description"))
            .unwrap_or("");
        let access_tok = json
            .as_ref()
            .and_then(|j| j.get_str("access_token"))
            .unwrap_or("");
        let refresh_tok = json
            .as_ref()
            .and_then(|j| j.get_str("refresh_token"))
            .unwrap_or("");
        let id_tok = json
            .as_ref()
            .and_then(|j| j.get_str("id_token"))
            .unwrap_or("");
        let mut all_secrets = Vec::from(secrets);
        // Also strip any bearer-like token values echoed in error_description.
        for tok in [access_tok, refresh_tok, id_tok] {
            if !tok.is_empty() {
                all_secrets.push(tok);
            }
        }
        let safe_err = redact_login_text(oauth_err, &all_secrets);
        let safe_desc = redact_login_text(oauth_desc, &all_secrets);
        let msg = if !safe_err.is_empty() && !safe_desc.is_empty() {
            format!(
                "Token exchange rejected ({}): {safe_err}: {safe_desc}",
                resp.status
            )
        } else if !safe_err.is_empty() {
            format!("Token exchange failed ({}): {safe_err}", resp.status)
        } else {
            format!("Token exchange failed with HTTP status {}", resp.status)
        };
        return if matches!(
            oauth_err,
            "invalid_grant" | "access_denied" | "invalid_client"
        ) {
            Err(LoginError::Rejected(msg))
        } else {
            Err(LoginError::Exchange(msg))
        };
    }

    let Some(reply) = json else {
        return Err(LoginError::Exchange(
            "Token endpoint returned an invalid JSON response.".into(),
        ));
    };
    let Some(access_token) = reply
        .get_str("access_token")
        .filter(|s| !s.is_empty())
        .map(String::from)
    else {
        return Err(LoginError::Exchange(
            "Token endpoint response is missing `access_token`.".into(),
        ));
    };
    let Some(refresh_token) = reply
        .get_str("refresh_token")
        .filter(|s| !s.is_empty())
        .map(String::from)
    else {
        return Err(LoginError::Exchange(
            "OAuth flow completed but no refresh token was returned.".into(),
        ));
    };
    let id_token = reply
        .get_str("id_token")
        .filter(|s| !s.is_empty())
        .map(String::from);
    let expires_in = reply.get_i64("expires_in").filter(|&n| n > 0);
    let granted_scopes = reply.get_str("scope").map(|s| {
        s.split_whitespace()
            .filter(|t| !t.is_empty())
            .map(String::from)
            .collect()
    });
    Ok(TokenResponse {
        access_token,
        refresh_token,
        id_token,
        expires_in,
        granted_scopes,
    })
}

fn email_from_id_token(id_token: &str) -> Option<String> {
    let payload_b64 = id_token.split('.').nth(1)?;
    let payload_bytes = oauth::base64_url_decode(payload_b64)?;
    let text = String::from_utf8(payload_bytes).ok()?;
    let json = Json::parse_exact(&text).ok()?;
    json.get_str("email")
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn email_from_userinfo(env: &Env<'_>, access_token: &str) -> Option<String> {
    let url = oauth::endpoint_override(env, TEST_OAUTH_BASE_ENV, USERINFO_URI)?;
    let headers = [format!("Authorization: Bearer {access_token}")];
    let opts = ApiOptions {
        max_bytes: 1024 * 1024,
        timeout_ms: 15_000,
        ca_pem: None,
    };
    let resp = CurlClient::new().ok()?.api_get(&url, &headers, opts).ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let json = Json::parse_exact(std::str::from_utf8(&resp.body).ok()?).ok()?;
    json.get_str("email")
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn build_user_credential_json(
    client: &OAuthClient,
    refresh_token: &str,
    scopes: &[String],
) -> Json {
    let mut entries = Vec::new();
    field(&mut entries, "client_id", &client.client_id);
    field(&mut entries, "client_secret", &client.client_secret);
    field(&mut entries, "refresh_token", refresh_token);
    field(&mut entries, "revoke_uri", DEFAULT_REVOKE_URI);
    entries.push((
        "scopes".into(),
        Json::Array(scopes.iter().map(|s| Json::Str(s.clone())).collect()),
    ));
    field(&mut entries, "token_uri", &client.raw_token_uri);
    field(&mut entries, "type", "authorized_user");
    field(&mut entries, "universe_domain", DEFAULT_UNIVERSE_DOMAIN);
    Json::Object(entries)
}

fn build_adc_json(client: &OAuthClient, account: &str, refresh_token: &str) -> Json {
    let mut entries = Vec::new();
    if !account.is_empty() {
        field(&mut entries, "account", account);
    }
    field(&mut entries, "client_id", &client.client_id);
    field(&mut entries, "client_secret", &client.client_secret);
    field(&mut entries, "refresh_token", refresh_token);
    field(&mut entries, "type", "authorized_user");
    field(&mut entries, "universe_domain", DEFAULT_UNIVERSE_DOMAIN);
    Json::Object(entries)
}

fn is_usable_credential(cred: &Json) -> bool {
    match cred.get_str("type") {
        Some("authorized_user") => {
            cred.get_str("client_id").is_some_and(|s| !s.is_empty())
                && cred.get_str("client_secret").is_some()
                && cred.get_str("refresh_token").is_some_and(|s| !s.is_empty())
        }
        Some("service_account") => {
            cred.get_str("client_email").is_some_and(|s| !s.is_empty())
                && cred.get_str("private_key").is_some_and(|s| !s.is_empty())
                && cred.get_str("token_uri").is_some_and(|s| !s.is_empty())
        }
        _ => false,
    }
}

fn prompt_if_adc_env_var_set(env: &Env<'_>, store: &Store, quiet: bool) -> Result<(), LoginError> {
    let Some(override_file) = env.nonempty("GOOGLE_APPLICATION_CREDENTIALS") else {
        return Ok(());
    };
    let msg = format!(
        "\nThe environment variable [GOOGLE_APPLICATION_CREDENTIALS] is set to:\n  [{override_file}]\nCredentials will still be generated to the default location:\n  [{}]\nTo use these credentials, unset this environment variable before\nrunning your application.\n",
        store.adc_path().display()
    );
    if quiet {
        oauth::say_stderr(&format!("WARNING: {msg}\n"));
        return Ok(());
    }
    let prompt = format!("{msg}\nDo you want to continue (Y/n)? ");
    let answer = oauth::read_line_stderr(&prompt).map_err(wait_error_to_login)?;
    match answer.as_deref().map(str::trim) {
        Some("") | Some("y") | Some("Y") | Some("yes") | Some("YES") | Some("Yes") => Ok(()),
        _ => Err(LoginError::Cancelled("Login cancelled.".into())),
    }
}

fn now_epoch() -> i64 {
    unsafe { libc::time(std::ptr::null_mut()) }
}

fn parse_pasted_callback(
    pasted: &str,
    expected_state: &str,
) -> Result<(String, Option<u16>), LoginError> {
    let pairs = oauth::parse_query(pasted).ok_or_else(|| {
        LoginError::Rejected(
            "The provided authorization response is invalid. Expected a URL with `state` and `code` query parameters.".into(),
        )
    })?;
    let value = |name: &str| {
        pairs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let Some(state) = value("state") else {
        return Err(LoginError::Rejected(
            "The provided authorization response is missing the `state` parameter.".into(),
        ));
    };
    if !oauth::state_matches(state, expected_state) {
        return Err(LoginError::Rejected(
            "OAuth state mismatch in authorization response.".into(),
        ));
    }
    if let Some(error) = value("error") {
        let safe = token::scrub_secrets(error, &[expected_state]);
        return Err(LoginError::Rejected(format!(
            "Authorization was denied: {safe}"
        )));
    }
    let Some(code) = value("code").filter(|c| !c.is_empty()) else {
        return Err(LoginError::Rejected(
            "The provided authorization response is missing the `code` parameter.".into(),
        ));
    };
    Ok((code.to_string(), oauth::url_port(pasted)))
}

fn wait_error_to_login(err: WaitError) -> LoginError {
    match err {
        WaitError::Timeout => {
            LoginError::Timeout("Timed out waiting for the OAuth browser callback.".into())
        }
        WaitError::Interrupted => LoginError::Cancelled("Login cancelled.".into()),
        WaitError::Denied(e) => {
            let safe = token::scrub_secrets(&e, &[]);
            LoginError::Rejected(format!("Authorization was denied: {safe}"))
        }
    }
}

fn run_remote_bootstrap(
    env: &Env<'_>,
    args: &LoginArgs,
    partial_url: &str,
) -> Result<CliOutput, LoginError> {
    if partial_url.contains('#') || partial_url.chars().any(char::is_control) {
        return Err(LoginError::Client(
            "Invalid `--remote-bootstrap` URL: unexpected fragment or control character.".into(),
        ));
    }
    let base_url = partial_url
        .split_once('?')
        .map(|(b, _)| b)
        .unwrap_or(partial_url);
    let allowed = oauth::allowed_google_host(base_url)
        || (cfg!(debug_assertions)
            && env.nonempty(TEST_OAUTH_BASE_ENV).is_some()
            && crate::google::http::loopback(
                &base_url.split('/').take(3).collect::<Vec<_>>().join("/"),
            ));
    if !allowed {
        return Err(LoginError::Client(
            "Invalid `--remote-bootstrap` URL: expected a Google OAuth authorization URL.".into(),
        ));
    }
    let params = oauth::parse_query(partial_url).ok_or_else(|| {
        LoginError::Client("Invalid `--remote-bootstrap` URL: missing query parameters.".into())
    })?;
    let mut seen_keys = std::collections::BTreeSet::new();
    for (k, _) in &params {
        if !matches!(
            k.as_str(),
            "response_type"
                | "client_id"
                | "scope"
                | "state"
                | "code_challenge"
                | "code_challenge_method"
                | "access_type"
                | "prompt"
                | "token_usage"
                | "login_hint"
                | "include_granted_scopes"
                | "hd"
        ) {
            return Err(LoginError::Client(format!(
                "Invalid `--remote-bootstrap` URL: disallowed parameter `{}`.",
                token::scrub_secrets(k, &[])
            )));
        }
        if !seen_keys.insert(k.as_str()) {
            return Err(LoginError::Client(format!(
                "Invalid `--remote-bootstrap` URL: duplicate parameter `{}`.",
                token::scrub_secrets(k, &[])
            )));
        }
    }
    let param = |k: &str| {
        params
            .iter()
            .find(|(pk, _)| pk == k)
            .map(|(_, v)| v.as_str())
    };
    let Some(state) = param("state").filter(|s| !s.is_empty()) else {
        return Err(LoginError::Client(
            "Invalid `--remote-bootstrap` URL: missing `state` parameter.".into(),
        ));
    };
    for required in [
        "client_id",
        "scope",
        "code_challenge",
        "code_challenge_method",
    ] {
        if param(required).is_none_or(str::is_empty) {
            return Err(LoginError::Client(format!(
                "Invalid `--remote-bootstrap` URL: missing `{required}` parameter."
            )));
        }
    }
    if param("code_challenge_method") != Some("S256") {
        return Err(LoginError::Client(
            "Invalid `--remote-bootstrap` URL: `code_challenge_method` must be `S256`.".into(),
        ));
    }
    if let Some(rt) = param("response_type") {
        if rt != "code" {
            return Err(LoginError::Client(
                "Invalid `--remote-bootstrap` URL: `response_type` must be `code`.".into(),
            ));
        }
    }

    // Helper confirmation defaults to False (including under `--quiet`),
    // matching SDK `NoBrowserHelperFlow._ShouldContinue`.
    if args.quiet {
        return Err(LoginError::Cancelled("Login cancelled.".into()));
    }
    let cmd = match args.target {
        Target::Cli => "gcloud auth login",
        Target::Adc => "gcloud auth application-default login",
    };
    let prompt = format!(
        "DO NOT PROCEED UNLESS YOU ARE BOOTSTRAPPING GCLOUD ON A TRUSTED MACHINE WITHOUT A WEB BROWSER AND THE ABOVE COMMAND WAS THE OUTPUT OF `{cmd} --no-browser`.\nProceed (y/N)? "
    );
    let answer = oauth::read_line_stderr(&prompt).map_err(wait_error_to_login)?;
    if !answer.is_some_and(|a| matches!(a.to_ascii_lowercase().as_str(), "y" | "yes")) {
        return Err(LoginError::Cancelled("Login cancelled.".into()));
    }

    let (port, listeners) = oauth::listen()
        .map_err(|e| LoginError::Network(format!("Failed to start local server: {e}")))?;
    let redirect_uri = format!("http://localhost:{port}/");
    let mut rebuilt = Vec::with_capacity(params.len() + 1);
    for (k, v) in &params {
        rebuilt.push(format!("{}={}", oauth::query(k), oauth::query(v)));
    }
    rebuilt.push(format!("redirect_uri={}", oauth::query(&redirect_uri)));
    let auth_url = format!("{base_url}?{}", rebuilt.join("&"));
    oauth::say_stderr(&format!(
        "Your browser has been opened to visit:\n\n    {auth_url}\n\n"
    ));
    maybe_open_browser(env, args, &auth_url);

    let wait_res = oauth::wait(&listeners, state, timeout_limit(env));
    let (code, mut browser) = match wait_res {
        Ok(pair) => pair,
        Err(e) => return Err(wait_error_to_login(e)),
    };
    let _ = browser.write_all(LANDING_OK.as_bytes());
    drop((browser, listeners));

    // Match SDK `NoBrowserHelperFlow`: use `https:` and print to stderr (`log.status`).
    let callback_url = format!(
        "https://localhost:{port}/?state={}&code={}",
        oauth::query(state),
        oauth::query(&code)
    );
    let stderr = format!(
        "Copy the following line back to the gcloud CLI waiting to continue the login flow. WARNING: The following line enables access to your Google Cloud resources. Only copy it to the trusted machine that you ran the `{cmd} --no-browser` command on earlier.\n\n{callback_url}\n"
    );
    Ok(local(0, String::new(), stderr))
}

fn run_flow(env: &Env<'_>, config_dir: &Path, args: &LoginArgs) -> Result<CliOutput, LoginError> {
    if let Some(partial) = &args.remote_bootstrap {
        return run_remote_bootstrap(env, args, partial);
    }

    let client = resolve_client(env, args).map_err(LoginError::Client)?;
    let store = Store::open(config_dir).map_err(|e| LoginError::Storage(e.to_string()))?;
    let target_cfg = args
        .configuration
        .as_deref()
        .or_else(|| env.nonempty("CLOUDSDK_ACTIVE_CONFIG_NAME"));
    let cfg_flag = target_cfg
        .map(|c| format!(" --configuration {c}"))
        .unwrap_or_default();

    // Step 0: inspect all known write targets BEFORE opening a browser or
    // contacting Google. Only `NotFound` counts as absent; nothing is created
    // or modified on failure.
    match args.target {
        Target::Cli => {
            store
                .check_common_write_targets(args.update_adc)
                .map_err(|e| LoginError::Storage(e.to_string()))?;
            if args.activate {
                let mut cfg_props: Vec<(&str, &str, &str)> = vec![(
                    "core",
                    "account",
                    args.account.as_deref().unwrap_or("account@example.invalid"),
                )];
                if let Some(ref project) = args.project {
                    cfg_props.push(("core", "project", project.as_str()));
                }
                config_write::check_target_config_writable(config_dir, target_cfg, &cfg_props)
                    .map_err(|e| LoginError::Storage(e.to_string()))?;
            }
            if let Some(ref acct) = args.account {
                store
                    .check_legacy_write_targets(acct)
                    .map_err(|e| LoginError::Storage(e.to_string()))?;
            } else {
                // Unknown account still must validate the shared `legacy_credentials`
                // parent directory before opening a browser or hitting the network.
                check_legacy_parent_writable(&store).map_err(LoginError::Storage)?;
            }
        }
        Target::Adc => {
            check_adc_write_target(&store).map_err(LoginError::Storage)?;
        }
    }

    // Reuse locally stored credentials for CLI login when account is specified and not --force.
    if args.target == Target::Cli && !args.force {
        if let Some(account) = &args.account {
            let stored = store
                .credential(account)
                .map_err(|e| LoginError::Storage(token::scrub_secrets(&e.to_string(), &[])))?;
            if let Some(cred) = stored.filter(is_usable_credential) {
                if args.update_adc {
                    prompt_if_adc_env_var_set(env, &store, args.quiet)?;
                    store.write_adc(&cred).map_err(|e| {
                        LoginError::Storage(token::scrub_secrets(&e.to_string(), &[]))
                    })?;
                    invalidate_daemon_cache(config_dir, env);
                }
                if args.activate {
                    let mut props: Vec<(&str, &str, &str)> = vec![("core", "account", account)];
                    if let Some(ref project) = args.project {
                        props.push(("core", "project", project.as_str()));
                    }
                    config_write::set_properties(config_dir, target_cfg, &props)
                        .map_err(|e| LoginError::Storage(e.to_string()))?;
                }
                let mut stderr = String::new();
                if !args.brief {
                    stderr.push_str(&format!(
                        "WARNING: Re-using locally stored credentials for [{account}]. To fetch new credentials, re-run the command with the `--force` flag.\n"
                    ));
                    if args.update_adc {
                        stderr.push_str(&format!(
                            "Credentials saved to file: [{}]\n",
                            store.adc_path().display()
                        ));
                    }
                    if args.activate {
                        stderr.push_str(&format!("You are now logged in as [{account}].\n"));
                    }
                }
                return Ok(local(0, String::new(), stderr));
            }
        }
    }

    // Warn when GOOGLE_APPLICATION_CREDENTIALS overrides default ADC before browser login.
    if args.target == Target::Adc || args.update_adc {
        prompt_if_adc_env_var_set(env, &store, args.quiet)?;
    }

    // Reuse existing valid ADC when [ACCOUNT] is specified and --scopes is omitted.
    if args.target == Target::Adc && args.scopes.is_none() {
        if let Some(account) = &args.account {
            let existing = store
                .read_adc()
                .map_err(|e| LoginError::Storage(token::scrub_secrets(&e.to_string(), &[])))?;
            if let Some(adc) = existing.filter(is_usable_credential) {
                if adc.get_str("type") == Some("authorized_user")
                    && adc
                        .get_str("account")
                        .is_some_and(|a| a.eq_ignore_ascii_case(account))
                {
                    let stderr = format!(
                        "WARNING: \nValid credentials already exist for {account}. To force refresh the existing credentials, omit the \"ACCOUNT_NAME\" positional field.\n"
                    );
                    return Ok(local(0, String::new(), stderr));
                }
            }
        }
    }

    let scopes = scopes_for(args);
    let state = oauth::random_token()
        .ok_or_else(|| LoginError::Client("Failed to generate random OAuth state.".into()))?;
    let (verifier, challenge) = oauth::pkce_pair()
        .ok_or_else(|| LoginError::Client("Failed to generate PKCE code verifier.".into()))?;

    let (code, redirect_uri) = if !args.browser {
        // `--no-browser` two-step headless flow.
        let partial_url = build_auth_url(
            &client.auth_uri,
            &client.client_id,
            &scopes,
            &state,
            &challenge,
            None,
            true,
        );
        let (target_label, cmd) = match args.target {
            Target::Cli => ("gcloud CLI", "gcloud auth login"),
            Target::Adc => ("client libraries", "gcloud auth application-default login"),
        };
        oauth::say_stderr(&format!(
            "You are authorizing {target_label} without access to a web browser. Please run the following command on a machine with a web browser and copy its output back here:\n\n{cmd} --remote-bootstrap=\"{partial_url}\"\n\n"
        ));
        let Some(pasted) = oauth::read_line_stderr("Enter the output of the above command: ")
            .map_err(wait_error_to_login)?
        else {
            return Err(LoginError::Cancelled("Login cancelled.".into()));
        };
        let (code, port_opt) = parse_pasted_callback(&pasted, &state)?;
        let port = port_opt.ok_or_else(|| {
            LoginError::Rejected(
                "The provided authorization response is missing a loopback port.".into(),
            )
        })?;
        (code, format!("http://localhost:{port}/"))
    } else {
        let (port, listeners) = oauth::listen()
            .map_err(|e| LoginError::Network(format!("Failed to start local server: {e}")))?;
        let redirect_uri = format!("http://localhost:{port}/");
        let auth_url = build_auth_url(
            &client.auth_uri,
            &client.client_id,
            &scopes,
            &state,
            &challenge,
            Some(&redirect_uri),
            false,
        );
        if args.launch_browser {
            oauth::say_stderr(&format!(
                "Your browser has been opened to visit:\n\n    {auth_url}\n\n"
            ));
            maybe_open_browser(env, args, &auth_url);
            let (code, mut browser) = match oauth::wait(&listeners, &state, timeout_limit(env)) {
                Ok(pair) => pair,
                Err(e) => return Err(wait_error_to_login(e)),
            };
            let _ = browser.write_all(LANDING_OK.as_bytes());
            drop((browser, listeners));
            (code, redirect_uri)
        } else {
            oauth::say_stderr(&format!(
                "Go to the following link in your browser, and complete the sign-in prompts:\n\n    {auth_url}\n\nOr paste the redirected callback URL below:\n"
            ));
            match oauth::wait_or_paste(&listeners, &state, timeout_limit(env)) {
                Ok(WaitOutcome::Loopback(code, mut browser)) => {
                    let _ = browser.write_all(LANDING_OK.as_bytes());
                    drop((browser, listeners));
                    (code, redirect_uri)
                }
                Ok(WaitOutcome::Pasted(line)) => {
                    drop(listeners);
                    let (code, pasted_port) = parse_pasted_callback(&line, &state)?;
                    let effective_redirect = pasted_port
                        .map(|p| format!("http://localhost:{p}/"))
                        .unwrap_or(redirect_uri);
                    (code, effective_redirect)
                }
                Err(e) => {
                    drop(listeners);
                    return Err(wait_error_to_login(e));
                }
            }
        }
    };

    let token = exchange_code(&client, &code, &redirect_uri, &verifier)?;

    if let Some(granted) = &token.granted_scopes {
        if !granted.iter().any(|s| s == CLOUD_PLATFORM_SCOPE) {
            return Err(LoginError::Rejected(format!(
                "{CLOUD_PLATFORM_SCOPE} scope is required but not consented. Please run the login command again and consent in the login page."
            )));
        }
    }

    let detected_email = token
        .id_token
        .as_deref()
        .and_then(email_from_id_token)
        .or_else(|| email_from_userinfo(env, &token.access_token));
    let email = match (args.target, &args.account, detected_email) {
        (_, _, Some(e)) => e,
        (Target::Adc, None, None) => String::new(),
        (_, _, None) => {
            return Err(LoginError::Exchange(
                "Could not determine the authenticated account email from the OAuth response."
                    .into(),
            ));
        }
    };

    if let Some(expected) = &args.account {
        if !expected.eq_ignore_ascii_case(&email) {
            return Err(LoginError::Rejected(format!(
                "You attempted to log in as account [{expected}] but the received credentials were for account [{email}]."
            )));
        }
    }

    match args.target {
        Target::Cli => {
            // When the account email was unknown in Step 0, check its
            // legacy_credentials directory now, BEFORE Step 1 deletes old tokens.
            if args.account.is_none() {
                store
                    .check_legacy_write_targets(&email)
                    .map_err(|e| LoginError::Storage(e.to_string()))?;
            }

            let effective_scopes = token.granted_scopes.as_deref().unwrap_or(&scopes);
            let cred_json =
                build_user_credential_json(&client, &token.refresh_token, effective_scopes);
            let cached_token = token.expires_in.map(|ttl| CachedToken {
                token: token.access_token.clone(),
                expiry: Some(now_epoch().saturating_add(ttl)),
                id_token: token.id_token.clone(),
                rapt_token: None,
            });
            let proj_hint = args
                .project
                .as_deref()
                .map(|p| format!(" and `gcloud config set project {p}{cfg_flag}`"))
                .unwrap_or_default();
            let secrets = [
                code.as_str(),
                verifier.as_str(),
                client.client_secret.as_str(),
                token.access_token.as_str(),
                token.refresh_token.as_str(),
                token.id_token.as_deref().unwrap_or(""),
            ];

            // Steps 1–6 via the shared write helper (fixed order, no automatic rollback).
            let outcome = match store.store_activated_credential(&ActivateWriteRequest {
                account: &email,
                cred: &cred_json,
                token: cached_token.as_ref(),
                update_adc: args.update_adc,
                configuration: target_cfg,
                project: args.project.as_deref(),
                activate: args.activate,
            }) {
                Ok(o) => o,
                Err(ActivateWriteError::Step1TokenClear(e)) => {
                    return Err(LoginError::Storage(redact_login_text(
                        &format!(
                            "Failed to clear old token cache for [{email}]: {e}. Existing credentials and configuration are unchanged. Fix the issue and rerun the same command."
                        ),
                        &secrets,
                    )));
                }
                Err(ActivateWriteError::Step2Credential(e)) => {
                    invalidate_daemon_cache(config_dir, env);
                    return Err(LoginError::Storage(redact_login_text(
                        &format!(
                            "Old token cache was cleared, but writing credentials.db for [{email}] failed: {e}. Existing credentials remain usable (next use will re-fetch a token). Fix the issue and rerun the same command."
                        ),
                        &secrets,
                    )));
                }
                Err(ActivateWriteError::Step3Legacy(e)) => {
                    invalidate_daemon_cache(config_dir, env);
                    return Err(LoginError::Storage(redact_login_text(
                        &format!(
                            "Credentials for [{email}] were saved to credentials.db, but updating legacy_credentials failed: {e}. Active account is unchanged. Run `gcloud config set account {email}{cfg_flag}` to use it, or fix the issue and rerun the same command with `--force` to finish writing legacy files."
                        ),
                        &secrets,
                    )));
                }
                Err(ActivateWriteError::Step4Adc(e)) => {
                    invalidate_daemon_cache(config_dir, env);
                    return Err(LoginError::Storage(redact_login_text(
                        &format!(
                            "Credentials for [{email}] were saved, but updating ADC failed: {e}. Old ADC and active account are unchanged. Run `gcloud config set account {email}{cfg_flag}` to use it, or fix the issue and rerun the same command with `--force` to finish updating ADC."
                        ),
                        &secrets,
                    )));
                }
                Err(ActivateWriteError::Step5Config(e)) => {
                    invalidate_daemon_cache(config_dir, env);
                    return Err(LoginError::Storage(redact_login_text(
                        &format!(
                            "Credentials for [{email}] were saved, but updating configuration failed: {e}. Both core/account and core/project are unchanged. Run `gcloud config set account {email}{cfg_flag}`{proj_hint} (no re-authentication needed)."
                        ),
                        &secrets,
                    )));
                }
            };

            invalidate_daemon_cache(config_dir, env);

            let mut stderr = String::new();
            if let Some(w) = outcome.cache_warning {
                let clean = redact_login_text(&token::scrub_secrets(&w, &secrets), &secrets);
                stderr.push_str(&format!(
                    "WARNING: Could not cache access token for [{email}]: {clean}. Next command will fetch a new token.\n"
                ));
            }
            if !args.brief {
                stderr.push_str(&format!("\nYou are now logged in as [{email}].\n"));
                if args.update_adc {
                    stderr.push_str("\nApplication Default Credentials (ADC) were updated.\n");
                }
            }
            Ok(local(0, String::new(), stderr))
        }
        Target::Adc => {
            let adc_json = build_adc_json(&client, &email, &token.refresh_token);
            let path = store.write_adc(&adc_json).map_err(|e| {
                LoginError::Storage(token::scrub_secrets(
                    &e.to_string(),
                    &[
                        code.as_str(),
                        verifier.as_str(),
                        client.client_secret.as_str(),
                        token.access_token.as_str(),
                        token.refresh_token.as_str(),
                        token.id_token.as_deref().unwrap_or(""),
                    ],
                ))
            })?;
            let stderr = format!(
                "\nCredentials saved to file: [{}]\n\nThese credentials will be used by any library that requests Application Default Credentials (ADC).\n",
                path.display()
            );
            Ok(local(0, String::new(), stderr))
        }
    }
}

/// Entry point called from `src/gcloud.rs::try_run_gcloud`.
/// Returns `None` for non-login commands or unsupported forms when the original
/// `gcloud` is installed (or `RUSH_TOOL_STRICT=1`).
pub(crate) fn try_run(arg0: &str, args: &[String], env: &Env<'_>) -> Option<CliOutput> {
    let (target, cmd_end) = match_command(args)?;
    let parsed = match parse_args(args, target, cmd_end) {
        ParseResult::Ok(p) => p,
        ParseResult::ValidationError(msg) => {
            return Some(local(2, String::new(), format!("ERROR: {msg}\n")));
        }
        ParseResult::Unsupported(reason) => {
            return hand_over(arg0, env, &reason);
        }
    };
    if let Some(reason) = crate::gcloud::nonstandard_login_transport_reason(
        arg0,
        parsed.configuration.as_deref(),
        env,
    ) {
        return hand_over(arg0, env, reason);
    }
    let Some(config_dir) = resolve_config_dir(env) else {
        return Some(local(
            1,
            String::new(),
            "ERROR: could not determine gcloud configuration directory (set CLOUDSDK_CONFIG or HOME).\n"
                .into(),
        ));
    };
    match run_flow(env, &config_dir, &parsed) {
        Ok(out) => Some(out),
        Err(err) => Some(local(
            1,
            String::new(),
            format!("ERROR: {}\n", err.message()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read as _};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    fn unit_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rgl-unit-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_token_server(email: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(n) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let payload =
                    oauth::base64_url_nopad(format!(r#"{{"email":"{email}"}}"#).as_bytes());
                let id_token = format!("hdr.{payload}.sig");
                let reply = format!(
                    r#"{{"access_token":"ya29.unit-tok","refresh_token":"1//unit-ref","id_token":"{id_token}","expires_in":3600,"token_type":"Bearer","scope":"openid {CLOUD_PLATFORM_SCOPE}"}}"#
                );
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        base
    }

    #[test]
    fn cli_login_saves_credential_token_and_sets_core_account_via_shared_store() {
        let dir = unit_dir("shared-store");
        let base = fake_token_server("alice@example.invalid");
        let vars = Default::default();
        let temp = [
            (TEST_OAUTH_BASE_ENV.to_string(), base),
            (
                TEST_CLIENT_ID_ENV.to_string(),
                "123-unit.apps.googleusercontent.com".to_string(),
            ),
            (TEST_NO_OPEN_ENV.to_string(), "1".to_string()),
        ];
        let env = Env {
            vars: &vars,
            temp: &temp,
        };
        config_write::create_configuration(&dir, "work", false).unwrap();
        let store = Store::open(&dir).unwrap();
        let mut args = LoginArgs::new(Target::Cli);
        args.project = Some("demo-proj".into());
        args.configuration = Some("work".into());
        args.enable_gdrive_access = true;
        args.update_adc = true;
        args.browser = false;

        let client = resolve_client(&env, &args).unwrap();
        assert_eq!(client.client_secret, "");
        let token = exchange_code(&client, "unit-code", "http://localhost:9999/", "unit-ver")
            .unwrap_or_else(|e| panic!("{}", e.message()));
        let email = email_from_id_token(token.id_token.as_deref().unwrap()).unwrap();
        assert_eq!(email, "alice@example.invalid");
        let scopes = scopes_for(&args);
        assert!(scopes.iter().any(|s| s == GOOGLE_DRIVE_SCOPE));
        let cred = build_user_credential_json(&client, &token.refresh_token, &scopes);
        assert_eq!(cred.get_str("type"), Some("authorized_user"));
        assert_eq!(cred.get_str("client_secret"), Some(""));
        assert_eq!(cred.get_str("revoke_uri"), Some(DEFAULT_REVOKE_URI));
        assert_eq!(
            cred.get_str("universe_domain"),
            Some(DEFAULT_UNIVERSE_DOMAIN)
        );
        let cached = CachedToken {
            token: token.access_token.clone(),
            expiry: Some(now_epoch() + 3600),
            id_token: token.id_token.clone(),
            rapt_token: None,
        };
        let outcome = store
            .store_activated_credential(&ActivateWriteRequest {
                account: &email,
                cred: &cred,
                token: Some(&cached),
                update_adc: true,
                configuration: Some("work"),
                project: Some("demo-proj"),
                activate: true,
            })
            .unwrap_or_else(|_| panic!("store_activated_credential failed"));
        assert!(outcome.cache_warning.is_none());
        assert!(store.credential("alice@example.invalid").unwrap().is_some());
        assert_eq!(
            store
                .access_token("alice@example.invalid")
                .unwrap()
                .map(|c| c.token),
            Some("ya29.unit-tok".into())
        );
        assert!(store.read_adc().unwrap().is_some());
        let work_ini = std::fs::read_to_string(dir.join("configurations/config_work")).unwrap();
        assert!(work_ini.contains("account = alice@example.invalid"));
        assert!(work_ini.contains("project = demo-proj"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_login_reuses_cached_credential_unless_forced() {
        let dir = unit_dir("reuse");
        let vars = Default::default();
        let temp = [(
            TEST_CLIENT_ID_ENV.to_string(),
            "123-unit.apps.googleusercontent.com".to_string(),
        )];
        let env = Env {
            vars: &vars,
            temp: &temp,
        };
        let store = Store::open(&dir).unwrap();
        let cred = Json::Object(vec![
            ("type".into(), Json::Str("authorized_user".into())),
            ("client_id".into(), Json::Str("123-unit".into())),
            ("client_secret".into(), Json::Str(String::new())),
            ("refresh_token".into(), Json::Str("1//unit".into())),
        ]);
        store.save_credential("bob@example.invalid", &cred).unwrap();
        let mut args = LoginArgs::new(Target::Cli);
        args.account = Some("bob@example.invalid".into());
        let out = run_flow(&env, &dir, &args).unwrap_or_else(|e| panic!("{}", e.message()));
        assert_eq!(out.status, 0);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("Re-using locally stored credentials")
        );
        let default_ini =
            std::fs::read_to_string(dir.join("configurations/config_default")).unwrap();
        assert!(default_ini.contains("account = bob@example.invalid"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pasted_callback_validates_state_and_errors() {
        assert!(
            parse_pasted_callback("http://localhost:8085/?state=bad&code=abc", "good").is_err()
        );
        assert!(parse_pasted_callback(
            "http://localhost:8085/?state=good&error=access_denied",
            "good"
        )
        .is_err());
        assert!(parse_pasted_callback("not-a-url", "good").is_err());
        assert_eq!(
            parse_pasted_callback("http://localhost:8085/?state=good&code=abc", "good").ok(),
            Some(("abc".into(), Some(8085)))
        );
        let _ = std::mem::size_of::<TcpStream>();
    }
}
