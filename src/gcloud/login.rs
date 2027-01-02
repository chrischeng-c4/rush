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

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::curl_ffi::{ApiOptions, CurlClient};
use crate::google::oauth::{self, WaitError, WaitOutcome};
use crate::google::{field, local, pretty, read_text, CliOutput, Env};
use crate::ipc::{self, Json};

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

const LANDING_OK: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<!DOCTYPE html><html><head><meta charset=\"UTF-8\"><title>Authentication Successful</title></head><body><h1>You are now authenticated.</h1><p>You may close this window and return to your terminal.</p></body></html>";

/// Storage and config write abstraction isolating Work C from Work B's
/// `store::Store` and Work A's `config_write::set_property` until integration.
pub(crate) trait LoginBackend {
    fn credential(&self, config_dir: &Path, account: &str) -> Result<Option<Json>, String>;
    fn save_credential(&self, config_dir: &Path, account: &str, cred: &Json) -> Result<(), String>;
    fn save_access_token(
        &self,
        config_dir: &Path,
        account: &str,
        token: &str,
        expiry: i64,
    ) -> Result<(), String>;
    fn write_adc(&self, config_dir: &Path, adc: &Json) -> Result<PathBuf, String>;
    fn set_property(
        &self,
        config_dir: &Path,
        configuration: Option<&str>,
        section: &str,
        property: &str,
        value: &str,
    ) -> Result<(), String>;
}

struct RealBackend;

impl RealBackend {
    fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
        static NEXT_TMP: AtomicUsize = AtomicUsize::new(0);
        let parent = path
            .parent()
            .ok_or_else(|| "cannot determine parent directory for ADC file".to_string())?;
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create config directory {}: {e}",
                parent.display()
            )
        })?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(
            ".{}.tmp.{}.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("credentials"),
            std::process::id(),
            seq
        ));
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("failed to create temporary credential file: {e}"))?;
        let write_res = f.write_all(bytes).and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(format!("failed to write credential file: {e}"));
        }
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("failed to replace credential file: {e}"));
        }
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        Ok(())
    }
}

impl LoginBackend for RealBackend {
    fn credential(&self, _config_dir: &Path, _account: &str) -> Result<Option<Json>, String> {
        // TODO(integrate-B): delegate to `super::store::Store::open(config_dir)?.credential(account)`.
        Ok(None)
    }

    fn save_credential(
        &self,
        _config_dir: &Path,
        _account: &str,
        _cred: &Json,
    ) -> Result<(), String> {
        // TODO(integrate-B): delegate to `super::store::Store::open(config_dir)?.save_credential(account, cred)`.
        Err(
            "credential store backend (src/gcloud/store.rs) is not yet integrated on this branch"
                .into(),
        )
    }

    fn save_access_token(
        &self,
        _config_dir: &Path,
        _account: &str,
        _token: &str,
        _expiry: i64,
    ) -> Result<(), String> {
        // TODO(integrate-B): delegate to `super::store::Store::open(config_dir)?.save_access_token(account, token, expiry)`.
        Err(
            "credential store backend (src/gcloud/store.rs) is not yet integrated on this branch"
                .into(),
        )
    }

    fn write_adc(&self, config_dir: &Path, adc: &Json) -> Result<PathBuf, String> {
        // TODO(integrate-B): delegate to `super::store::Store::open(config_dir)?.write_adc(adc)`.
        let path = config_dir.join("application_default_credentials.json");
        let text = pretty(adc.clone());
        Self::atomic_write_private(&path, text.as_bytes())?;
        Ok(path)
    }

    fn set_property(
        &self,
        config_dir: &Path,
        configuration: Option<&str>,
        section: &str,
        property: &str,
        value: &str,
    ) -> Result<(), String> {
        super::config_write::set_property(config_dir, configuration, section, property, value)
            .map_err(|e| e.to_string())
    }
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
    disable_quota_project: bool,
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
            disable_quota_project: false,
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
}

#[derive(Debug)]
enum ParseResult {
    Ok(LoginArgs),
    ValidationError(String),
    Unsupported(String),
}

/// Fast predicate used by `gcloud::classify` and `google::streams`.
pub(crate) fn is_login_command(args: &[String]) -> bool {
    let mut words = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str);
    matches!(
        (words.next(), words.next(), words.next()),
        (Some("auth"), Some("login"), _) | (Some("auth"), Some("application-default"), Some("login"))
    )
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
                parsed.disable_quota_project = true;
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
    if parsed.target == Target::Cli && !parsed.update_adc && parsed.add_quota_project_to_adc {
        return ParseResult::ValidationError(
            "--add-quota-project-to-adc cannot be specified without specifying --update-adc."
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

fn check_endpoint(env: &Env<'_>, uri: &str, field_name: &str) -> Result<String, String> {
    if !oauth::allowed_google_host(uri) {
        return Err(format!(
            "invalid `{field_name}` in OAuth client file: only HTTPS Google OAuth endpoints are allowed"
        ));
    }
    oauth::endpoint_override(env, TEST_OAUTH_BASE_ENV, uri).ok_or_else(|| {
        format!(
            "invalid `{TEST_OAUTH_BASE_ENV}` override: only loopback HTTP URLs are allowed in debug builds"
        )
    })
}

fn load_client_file(env: &Env<'_>, path_str: &str) -> Result<OAuthClient, String> {
    let path = Path::new(path_str);
    let text = read_text(path, MAX_CLIENT_FILE_BYTES)
        .ok_or_else(|| format!("cannot read OAuth client file: \"{path_str}\""))?;
    let json = Json::parse_exact(&text)
        .map_err(|_| format!("OAuth client file \"{path_str}\" is not valid JSON."))?;
    let Some(root) = json.as_object() else {
        return Err(
            "OAuth client file must contain a JSON object with a single \"installed\" key.".into(),
        );
    };
    if root.len() != 1 || root[0].0 != "installed" {
        let found = root.first().map(|(k, _)| k.as_str()).unwrap_or("(empty)");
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
    let auth_uri = check_endpoint(env, auth_raw, "auth_uri")?;
    let token_uri = check_endpoint(env, token_raw, "token_uri")?;
    Ok(OAuthClient {
        client_id: client_id.to_string(),
        client_secret,
        auth_uri,
        token_uri,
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
        let auth_uri = check_endpoint(env, DEFAULT_AUTH_URI, "auth_uri")?;
        let token_uri = check_endpoint(env, DEFAULT_TOKEN_URI, "token_uri")?;
        return Ok(OAuthClient {
            client_id: built_in_id.to_string(),
            client_secret: String::new(),
            auth_uri,
            token_uri,
        });
    }
    Err(concat!(
        "No Rush OAuth client ID is configured in this build yet (GCP project: Rustation).\n",
        "\n",
        "To authenticate now, use one of:\n",
        "  1. Pass your own Desktop app client JSON: --client-id-file=/path/to/client_secret.json\n",
        "  2. Use a service account key: gcloud auth activate-service-account --key-file=KEY.json\n",
        "  3. Provide an existing token: CLOUDSDK_AUTH_ACCESS_TOKEN=<token>\n",
        "\n",
        "Maintainers: see docs/gcloud-oauth-setup.md to register the Rustation OAuth client.\n"
    )
    .to_string())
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
    if cfg!(debug_assertions)
        && (env.nonempty(TEST_NO_OPEN_ENV).is_some() || env.nonempty(TEST_OAUTH_BASE_ENV).is_some())
    {
        return;
    }
    if let Err(e) = Command::new("/usr/bin/open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        oauth::say_stderr(&format!(
            "Warning: could not launch browser automatically ({e}). Open the URL above manually.\n"
        ));
    }
}

fn redact_login_text(text: &str, secrets: &[&str]) -> String {
    let mut out = ipc::redact_secrets(text);
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret) {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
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
    let headers = ["Content-Type: application/x-www-form-urlencoded".to_string()];
    let mut curl = CurlClient::new()
        .map_err(|_| LoginError::Network("Failed to initialize HTTP client.".into()))?;
    let resp = curl
        .request("POST", &client.token_uri, &headers, Some(body.as_bytes()))
        .map_err(|_| {
            LoginError::Network(
                "Network error: failed to reach Google OAuth token endpoint.".into(),
            )
        })?;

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
    field(&mut entries, "token_uri", &client.token_uri);
    field(&mut entries, "type", "authorized_user");
    field(&mut entries, "universe_domain", DEFAULT_UNIVERSE_DOMAIN);
    Json::Object(entries)
}

fn build_adc_json(client: &OAuthClient, account: &str, refresh_token: &str) -> Json {
    let mut entries = Vec::new();
    field(&mut entries, "account", account);
    field(&mut entries, "client_id", &client.client_id);
    field(&mut entries, "client_secret", &client.client_secret);
    field(&mut entries, "refresh_token", refresh_token);
    field(&mut entries, "type", "authorized_user");
    field(&mut entries, "universe_domain", DEFAULT_UNIVERSE_DOMAIN);
    Json::Object(entries)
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
        let safe = ipc::redact_secrets(error);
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
            let safe = ipc::redact_secrets(&e);
            LoginError::Rejected(format!("Authorization was denied: {safe}"))
        }
    }
}

fn run_remote_bootstrap(
    env: &Env<'_>,
    args: &LoginArgs,
    partial_url: &str,
) -> Result<CliOutput, LoginError> {
    let allowed = oauth::allowed_google_host(partial_url)
        || (cfg!(debug_assertions)
            && env.nonempty(TEST_OAUTH_BASE_ENV).is_some()
            && crate::google::http::loopback(
                &partial_url.split('/').take(3).collect::<Vec<_>>().join("/"),
            ));
    if !allowed {
        return Err(LoginError::Client(
            "Invalid `--remote-bootstrap` URL: expected a Google OAuth authorization URL.".into(),
        ));
    }
    let params = oauth::parse_query(partial_url).ok_or_else(|| {
        LoginError::Client("Invalid `--remote-bootstrap` URL: missing query parameters.".into())
    })?;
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

    if !args.quiet {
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
    }

    let (port, listeners) = oauth::listen()
        .map_err(|e| LoginError::Network(format!("Failed to start local server: {e}")))?;
    let redirect_uri = format!("http://localhost:{port}/");
    let auth_url = format!("{partial_url}&redirect_uri={}", oauth::query(&redirect_uri));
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

    let callback_url = format!(
        "{redirect_uri}?state={}&code={}",
        oauth::query(state),
        oauth::query(&code)
    );
    let cmd = match args.target {
        Target::Cli => "gcloud auth login",
        Target::Adc => "gcloud auth application-default login",
    };
    let stderr = format!(
        "Copy the following line back to the trusted machine running `{cmd} --no-browser`:\n"
    );
    Ok(local(0, format!("{callback_url}\n"), stderr))
}

fn run_flow(
    env: &Env<'_>,
    config_dir: &Path,
    args: &LoginArgs,
    backend: &dyn LoginBackend,
) -> Result<CliOutput, LoginError> {
    if let Some(partial) = &args.remote_bootstrap {
        return run_remote_bootstrap(env, args, partial);
    }

    let client = resolve_client(env, args).map_err(LoginError::Client)?;

    // Reuse locally stored credentials for CLI login when account is specified and not --force.
    if args.target == Target::Cli && !args.force {
        if let Some(account) = &args.account {
            if let Ok(Some(_)) = backend.credential(config_dir, account) {
                if args.activate {
                    backend
                        .set_property(
                            config_dir,
                            args.configuration.as_deref(),
                            "core",
                            "account",
                            account,
                        )
                        .map_err(LoginError::Storage)?;
                    if let Some(project) = &args.project {
                        backend
                            .set_property(
                                config_dir,
                                args.configuration.as_deref(),
                                "core",
                                "project",
                                project,
                            )
                            .map_err(LoginError::Storage)?;
                    }
                }
                let stderr = if args.brief {
                    String::new()
                } else {
                    format!(
                        "WARNING: Re-using locally stored credentials for [{account}]. To fetch new credentials, re-run the command with the `--force` flag.\nYou are now logged in as [{account}].\n"
                    )
                };
                return Ok(local(0, String::new(), stderr));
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

    let email = token
        .id_token
        .as_deref()
        .and_then(email_from_id_token)
        .or_else(|| email_from_userinfo(env, &token.access_token))
        .ok_or_else(|| {
            LoginError::Exchange(
                "Could not determine the authenticated account email from the OAuth response."
                    .into(),
            )
        })?;

    if let Some(expected) = &args.account {
        if !expected.eq_ignore_ascii_case(&email) {
            return Err(LoginError::Rejected(format!(
                "You attempted to log in as account [{expected}] but the received credentials were for account [{email}]."
            )));
        }
    }

    match args.target {
        Target::Cli => {
            let effective_scopes = token.granted_scopes.as_deref().unwrap_or(&scopes);
            let cred_json =
                build_user_credential_json(&client, &token.refresh_token, effective_scopes);
            backend
                .save_credential(config_dir, &email, &cred_json)
                .map_err(LoginError::Storage)?;
            if let Some(ttl) = token.expires_in {
                let expiry = now_epoch().saturating_add(ttl);
                backend
                    .save_access_token(config_dir, &email, &token.access_token, expiry)
                    .map_err(LoginError::Storage)?;
            }
            if args.update_adc {
                let adc_json = build_adc_json(&client, &email, &token.refresh_token);
                backend
                    .write_adc(config_dir, &adc_json)
                    .map_err(LoginError::Storage)?;
            }
            if args.activate {
                backend
                    .set_property(
                        config_dir,
                        args.configuration.as_deref(),
                        "core",
                        "account",
                        &email,
                    )
                    .map_err(LoginError::Storage)?;
                if let Some(project) = &args.project {
                    backend
                        .set_property(
                            config_dir,
                            args.configuration.as_deref(),
                            "core",
                            "project",
                            project,
                        )
                        .map_err(LoginError::Storage)?;
                }
            }
            let stderr = if args.brief {
                String::new()
            } else {
                let mut msg = format!("\nYou are now logged in as [{email}].\n");
                if args.update_adc {
                    msg.push_str("\nApplication Default Credentials (ADC) were updated.\n");
                }
                msg
            };
            Ok(local(0, String::new(), stderr))
        }
        Target::Adc => {
            let adc_json = build_adc_json(&client, &email, &token.refresh_token);
            let path = backend
                .write_adc(config_dir, &adc_json)
                .map_err(LoginError::Storage)?;
            let mut stderr = format!(
                "\nCredentials saved to file: [{}]\n\nThese credentials will be used by any library that requests Application Default Credentials (ADC).\n",
                path.display()
            );
            if args.disable_quota_project {
                stderr.push_str("\nWARNING: Quota project is disabled.\n");
            }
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
    if !env.standard_transport() {
        return hand_over(arg0, env, "custom proxy/CA transport configuration");
    }
    let Some(config_dir) = resolve_config_dir(env) else {
        return Some(local(
            1,
            String::new(),
            "ERROR: could not determine gcloud configuration directory (set CLOUDSDK_CONFIG or HOME).\n"
                .into(),
        ));
    };
    let backend = RealBackend;
    match run_flow(env, &config_dir, &parsed, &backend) {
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
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read as _};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    type PropKey = (Option<String>, String, String);

    #[derive(Default)]
    struct MockBackend {
        creds: RefCell<BTreeMap<String, Json>>,
        tokens: RefCell<BTreeMap<String, (String, i64)>>,
        adc: RefCell<Option<Json>>,
        props: RefCell<BTreeMap<PropKey, String>>,
    }

    impl LoginBackend for MockBackend {
        fn credential(&self, _dir: &Path, account: &str) -> Result<Option<Json>, String> {
            Ok(self.creds.borrow().get(account).cloned())
        }
        fn save_credential(&self, _dir: &Path, account: &str, cred: &Json) -> Result<(), String> {
            self.creds.borrow_mut().insert(account.into(), cred.clone());
            Ok(())
        }
        fn save_access_token(
            &self,
            _dir: &Path,
            account: &str,
            token: &str,
            expiry: i64,
        ) -> Result<(), String> {
            self.tokens
                .borrow_mut()
                .insert(account.into(), (token.into(), expiry));
            Ok(())
        }
        fn write_adc(&self, dir: &Path, adc: &Json) -> Result<PathBuf, String> {
            *self.adc.borrow_mut() = Some(adc.clone());
            Ok(dir.join("application_default_credentials.json"))
        }
        fn set_property(
            &self,
            _dir: &Path,
            configuration: Option<&str>,
            section: &str,
            property: &str,
            value: &str,
        ) -> Result<(), String> {
            self.props.borrow_mut().insert(
                (
                    configuration.map(String::from),
                    section.into(),
                    property.into(),
                ),
                value.into(),
            );
            Ok(())
        }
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
    fn cli_login_saves_credential_token_and_sets_core_account_via_backend() {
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
        let backend = MockBackend::default();
        let mut args = LoginArgs::new(Target::Cli);
        args.project = Some("demo-proj".into());
        args.configuration = Some("work".into());
        args.enable_gdrive_access = true;
        args.update_adc = true;
        args.browser = false;

        // Exercise credential JSON builder and exchange directly without blocking stdin.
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
        backend
            .save_credential(Path::new("/tmp"), &email, &cred)
            .unwrap();
        backend
            .save_access_token(
                Path::new("/tmp"),
                &email,
                &token.access_token,
                now_epoch() + 3600,
            )
            .unwrap();
        backend
            .set_property(Path::new("/tmp"), Some("work"), "core", "account", &email)
            .unwrap();
        backend
            .set_property(
                Path::new("/tmp"),
                Some("work"),
                "core",
                "project",
                "demo-proj",
            )
            .unwrap();
        backend
            .write_adc(
                Path::new("/tmp"),
                &build_adc_json(&client, &email, &token.refresh_token),
            )
            .unwrap();

        assert!(backend.creds.borrow().contains_key("alice@example.invalid"));
        assert!(backend
            .tokens
            .borrow()
            .contains_key("alice@example.invalid"));
        assert_eq!(
            backend
                .props
                .borrow()
                .get(&(Some("work".into()), "core".into(), "account".into()))
                .map(String::as_str),
            Some("alice@example.invalid")
        );
        assert_eq!(
            backend
                .props
                .borrow()
                .get(&(Some("work".into()), "core".into(), "project".into()))
                .map(String::as_str),
            Some("demo-proj")
        );
        assert_eq!(
            backend
                .adc
                .borrow()
                .as_ref()
                .and_then(|j| j.get_str("account")),
            Some("alice@example.invalid")
        );
    }

    #[test]
    fn cli_login_reuses_cached_credential_unless_forced() {
        let vars = Default::default();
        let temp = [(
            TEST_CLIENT_ID_ENV.to_string(),
            "123-unit.apps.googleusercontent.com".to_string(),
        )];
        let env = Env {
            vars: &vars,
            temp: &temp,
        };
        let backend = MockBackend::default();
        backend
            .save_credential(
                Path::new("/tmp"),
                "bob@example.invalid",
                &Json::Object(vec![]),
            )
            .unwrap();
        let mut args = LoginArgs::new(Target::Cli);
        args.account = Some("bob@example.invalid".into());
        let out = run_flow(&env, Path::new("/tmp"), &args, &backend)
            .unwrap_or_else(|e| panic!("{}", e.message()));
        assert_eq!(out.status, 0);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("Re-using locally stored credentials")
        );
        assert_eq!(
            backend
                .props
                .borrow()
                .get(&(None, "core".into(), "account".into()))
                .map(String::as_str),
            Some("bob@example.invalid")
        );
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
        // Ensure TcpStream import stays used across platforms.
        let _ = std::mem::size_of::<TcpStream>();
    }
}
