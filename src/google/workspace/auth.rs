//! `gws auth`: status, export and logout here, `login` and `setup` in their own
//! modules. Printing what gws 0.22.5 prints.
//! Ported in part from gws (Apache-2.0, Copyright 2026 Google LLC):
//! crates/google-workspace-cli/src/auth_commands.rs.
use super::encoding::form;
use super::store::{Error, Store};
use super::{account, login, setup};
use crate::curl_ffi::{ApiOptions, CurlClient};
use crate::google::{local, pretty, read_text, CliOutput, Env};
use crate::ipc::Json;
use std::borrow::Cow;
use std::path::{Path, PathBuf};

const STATUS_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const USERINFO_URI: &str = "https://www.googleapis.com/oauth2/v1/userinfo";
const TOKENINFO_URI: &str = "https://oauth2.googleapis.com/tokeninfo";

pub(crate) enum Action {
    Status,
    Export { unmasked: bool },
    Logout,
    Login(login::Options),
    Setup(setup::Options),
}

/// Help and usage errors stay with the original.
pub(crate) fn parse(args: &[String]) -> Option<Action> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    Some(match words[..] {
        ["auth", "status"] => Action::Status,
        ["auth", "export"] => Action::Export { unmasked: false },
        ["auth", "export", "--unmasked"] => Action::Export { unmasked: true },
        ["auth", "logout"] => Action::Logout,
        ["auth", "login", ..] => Action::Login(login::parse(&words[2..])?),
        ["auth", "setup", ..] => Action::Setup(setup::parse(&words[2..])?),
        _ => return None,
    })
}

pub(crate) fn run(action: Action, env: &Env<'_>) -> Result<CliOutput, Cow<'static, str>> {
    if let Some(var) = ["GOOGLE_WORKSPACE_CLI_LOG", "GOOGLE_WORKSPACE_CLI_LOG_FILE"]
        .into_iter()
        .find(|name| env.get(name).is_some())
    {
        return Err(Cow::Borrowed(var));
    }
    if super::dotenv_may_apply() {
        return Err(Cow::Borrowed(".env configuration"));
    }
    let dir = account::config_dir(env)
        .ok_or(Cow::Borrowed("configuration directory (HOME is not set)"))?;
    match action {
        Action::Status => status(env, &dir),
        Action::Export { unmasked } => export(env, &dir, unmasked),
        Action::Logout => Ok(logout(env, &dir)),
        // These send the user, a code or a token to Google; a proxy or
        // private trust store is still the original's job.
        _ if !env.standard_transport() => Err(Cow::Owned(format!(
            "custom proxy or CA setting ({})",
            env.transport_setting().unwrap_or("proxy/CA")
        ))),
        Action::Login(options) => {
            login::run(env, &dir, &options).ok_or(Cow::Borrowed("this `auth login` form"))
        }
        Action::Setup(options) => {
            setup::run(env, &dir, &options).ok_or(Cow::Borrowed("this `auth setup` form"))
        }
    }
}

/// gws's error report: JSON on stdout, one labelled line on stderr.
pub(super) fn failure(env: &Env<'_>, before: String, code: u16, message: &str) -> CliOutput {
    let (exit, reason, label, color) = if code == 401 {
        (2, "authError", "error[auth]:", "31")
    } else {
        (3, "validationError", "error[validation]:", "33")
    };
    let label = if crate::sys::isatty(2) && env.get("NO_COLOR").is_none() {
        format!("\x1b[1;{color}m{label}\x1b[0m")
    } else {
        label.to_string()
    };
    let mut fields = vec![("code".into(), Json::Int(code.into()))];
    crate::google::field(&mut fields, "message", message);
    crate::google::field(&mut fields, "reason", reason);
    let printable: String = message
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect();
    local(
        exit,
        pretty(Json::Object(vec![("error".into(), Json::Object(fields))])),
        format!("{before}{label} {printable}\n"),
    )
}

/// The first and last characters of a secret, as `export` shows it.
fn mask(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() > 8 {
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}...{tail}")
    } else {
        "***".into()
    }
}

/// `status` shortens a client id. The original slices bytes; an id that
/// cannot be sliced like that is left to it.
fn short_id(id: &str) -> Option<String> {
    if id.len() > 12 {
        Some(format!("{}...{}", id.get(..8)?, id.get(id.len() - 4..)?))
    } else {
        Some(id.to_string())
    }
}

fn decrypt_file(store: &Store<'_>, path: &Path) -> Result<String, Option<String>> {
    let data = std::fs::read(path).map_err(|e| Some(e.to_string()))?;
    let plain = store.decrypt(&data).map_err(|e| match e {
        Error::Unavailable => None,
        other => Some(other.message().to_string()),
    })?;
    String::from_utf8(plain).map_err(|e| Some(e.utf8_error().to_string()))
}

fn export(env: &Env<'_>, dir: &Path, unmasked: bool) -> Result<CliOutput, Cow<'static, str>> {
    let path = dir.join("credentials.enc");
    if !path.exists() {
        let message = "No encrypted credentials found. Run 'gws auth login' first.";
        return Ok(failure(env, String::new(), 401, message));
    }
    let mut warnings = String::new();
    let backend = account::backend(env, &mut warnings);
    let store = account::store(env, dir, backend);
    let text = match decrypt_file(&store, &path) {
        Ok(text) => text,
        Err(detail) => {
            let detail = detail.ok_or(Cow::Borrowed("non-interactive keychain access"))?;
            let message = format!(
                "Failed to decrypt credentials: {detail}. May have been created on a different machine."
            );
            return Ok(failure(env, warnings + &store.notice(), 401, &message));
        }
    };
    let shown = match Json::parse_exact(&text) {
        Ok(mut json) if !unmasked => {
            if let Json::Object(fields) = &mut json {
                for (key, value) in fields {
                    if matches!(key.as_str(), "client_secret" | "refresh_token") {
                        if let Json::Str(secret) = value {
                            *secret = mask(secret);
                        }
                    }
                }
            }
            pretty(json)
        }
        _ => format!("{text}\n"),
    };
    Ok(local(0, shown, warnings + &store.notice()))
}

fn plain_path(env: &Env<'_>, dir: &Path) -> PathBuf {
    env.get("GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE")
        .map_or_else(|| dir.join("credentials.json"), PathBuf::from)
}

fn logout(env: &Env<'_>, dir: &Path) -> CliOutput {
    let targets = [
        dir.join("credentials.enc"),
        plain_path(env, dir),
        dir.join("token_cache.json"),
        dir.join("sa_token_cache.json"),
    ];
    let mut removed = Vec::new();
    for path in targets.iter().filter(|p| p.exists()) {
        if let Err(e) = std::fs::remove_file(path) {
            let message = format!("Failed to remove {}: {e}", path.display());
            return failure(env, String::new(), 400, &message);
        }
        removed.push(Json::Str(path.display().to_string()));
    }
    let _ = std::fs::remove_file(dir.join("cache/account_timezone"));
    let mut fields = Vec::new();
    crate::google::field(&mut fields, "status", "success");
    let message = if removed.is_empty() {
        "No credentials found to remove."
    } else {
        fields.push(("removed".into(), Json::Array(removed)));
        "Logged out. All credentials and token caches removed."
    };
    crate::google::field(&mut fields, "message", message);
    local(0, pretty(Json::Object(fields)), String::new())
}

pub(super) struct ClientConfig {
    pub client_id: String,
    pub client_secret: String,
    pub project_id: String,
}

/// The fields the original requires of `client_secret.json`.
pub(super) fn client_config(path: &Path) -> Option<ClientConfig> {
    let json = Json::parse_exact(&read_text(path, 1024 * 1024)?).ok()?;
    let installed = json.get("installed")?;
    for key in ["auth_uri", "token_uri"] {
        installed.get_str(key)?;
    }
    Some(ClientConfig {
        client_id: installed.get_str("client_id")?.to_string(),
        client_secret: installed.get_str("client_secret")?.to_string(),
        project_id: installed.get_str("project_id")?.to_string(),
    })
}

fn get(url: &str, headers: &[String]) -> Option<Json> {
    let options = ApiOptions {
        max_bytes: 1024 * 1024,
        timeout_ms: 30_000,
        ca_pem: None,
    };
    let response = CurlClient::new()
        .ok()?
        .api_get(url, headers, options)
        .ok()?;
    Json::parse_exact(std::str::from_utf8(&response.body).ok()?).ok()
}

/// Ask Google whether the stored refresh token still works, and for whom.
fn check_token(env: &Env<'_>, body: &str, out: &mut Vec<(String, Json)>) -> Option<()> {
    let reply = account::post(&account::endpoint(env, STATUS_TOKEN_URI)?, body)?;
    let Some(token) = reply.get_str("access_token") else {
        out.push(("token_valid".into(), Json::Bool(false)));
        if let Some(error) = reply.get_str("error_description") {
            crate::google::field(out, "token_error", error);
        }
        return Some(());
    };
    out.push(("token_valid".into(), Json::Bool(true)));
    let bearer = [format!("Authorization: Bearer {token}")];
    if let Some(user) = get(&account::endpoint(env, USERINFO_URI)?, &bearer) {
        if let Some(email) = user.get_str("email") {
            crate::google::field(out, "user", email);
        }
    }
    let url = format!(
        "{}?access_token={token}",
        account::endpoint(env, TOKENINFO_URI)?
    );
    if let Some(scope) = get(&url, &[]).as_ref().and_then(|v| v.get_str("scope")) {
        let scopes: Vec<Json> = scope.split(' ').map(|s| Json::Str(s.into())).collect();
        out.push(("scope_count".into(), Json::Int(scopes.len() as i64)));
        out.push(("scopes".into(), Json::Array(scopes)));
    }
    Some(())
}

fn status(env: &Env<'_>, dir: &Path) -> Result<CliOutput, Cow<'static, str>> {
    let plain = plain_path(env, dir);
    let encrypted = dir.join("credentials.enc");
    let config_path = dir.join("client_secret.json");
    let has_encrypted = encrypted.exists();
    let has_plain = plain.exists();
    // The parser's own error text cannot be reproduced, so an unreadable
    // client configuration is the original's to report.
    let config = if config_path.exists() {
        Some(client_config(&config_path).ok_or(Cow::Borrowed("unparseable client_secret.json"))?)
    } else {
        None
    };

    let mut warnings = String::new();
    let backend = account::backend(env, &mut warnings);
    let store = account::store(env, dir, backend);
    let mut out = Vec::new();
    let mut text = |key: &str, value: &str| crate::google::field(&mut out, key, value);
    text(
        "auth_method",
        if has_encrypted || has_plain {
            "oauth2"
        } else {
            "none"
        },
    );
    text(
        "storage",
        if has_encrypted {
            "encrypted"
        } else if has_plain {
            "plaintext"
        } else {
            "none"
        },
    );
    text("keyring_backend", backend);
    text("encrypted_credentials", &encrypted.display().to_string());
    text("plain_credentials", &plain.display().to_string());
    text("client_config", &config_path.display().to_string());
    let from_env = env.get("GOOGLE_WORKSPACE_CLI_CLIENT_ID").is_some()
        && env.get("GOOGLE_WORKSPACE_CLI_CLIENT_SECRET").is_some();
    let token_env = env.nonempty("GOOGLE_WORKSPACE_CLI_TOKEN").is_some();
    text(
        "credential_source",
        if token_env {
            "token_env_var"
        } else if from_env {
            "environment_variables"
        } else if config.is_some() {
            "client_secret.json"
        } else {
            "none"
        },
    );
    if let Some(config) = &config {
        text("project_id", &config.project_id);
        let short =
            short_id(&config.client_id).ok_or(Cow::Borrowed("non-ASCII client_id formatting"))?;
        text("config_client_id", &short);
    }
    let mut flag = |key: &str, value: bool| out.push((key.to_string(), Json::Bool(value)));
    flag("encrypted_credentials_exists", has_encrypted);
    flag("plain_credentials_exists", has_plain);
    flag("token_cache_exists", dir.join("token_cache.json").exists());
    flag("client_config_exists", config.is_some());
    if token_env {
        flag("token_env_var", true);
    }

    let mut credentials = None;
    if has_encrypted {
        match decrypt_file(&store, &encrypted) {
            Ok(json) => {
                out.push(("encryption_valid".into(), Json::Bool(true)));
                credentials = Some(json);
            }
            Err(detail) => {
                detail.ok_or(Cow::Borrowed("non-interactive keychain access"))?;
                out.push(("encryption_valid".into(), Json::Bool(false)));
                crate::google::field(
                    &mut out,
                    "encryption_error",
                    "Could not decrypt. May have been created on a different machine.",
                );
            }
        }
    } else if has_plain {
        match std::fs::read_to_string(&plain) {
            Ok(json) => credentials = Some(json),
            Err(_) => out.push(("credentials_readable".into(), Json::Bool(false))),
        }
    }
    let credentials = credentials.and_then(|s| Json::parse_exact(&s).ok());
    if let Some(creds) = &credentials {
        if let Some(id) = creds.get_str("client_id") {
            let short = short_id(id).ok_or(Cow::Borrowed("non-ASCII client_id formatting"))?;
            crate::google::field(&mut out, "client_id", &short);
        }
        let token = if has_encrypted {
            creds.get_str("refresh_token").is_some()
        } else {
            creds.get("refresh_token").is_some()
        };
        out.push(("has_refresh_token".into(), Json::Bool(token)));
        let parts = ["client_id", "client_secret", "refresh_token"].map(|k| creds.get_str(k));
        if let [Some(id), Some(secret), Some(refresh)] = parts {
            if let Some(var) = env.transport_setting() {
                return Err(Cow::Owned(format!("custom proxy or CA setting ({var})")));
            }
            let body = form(&[
                ("client_id", id),
                ("client_secret", secret),
                ("refresh_token", refresh),
                ("grant_type", "refresh_token"),
            ]);
            // Offline is not an error: the live fields are simply absent.
            let _ = check_token(env, &body, &mut out);
        }
    }
    if let Some(config) = &config {
        let apis = setup::enabled_apis(env, &config.project_id);
        let apis: Vec<Json> = apis.into_iter().map(Json::Str).collect();
        if !apis.is_empty() {
            out.push(("enabled_api_count".into(), Json::Int(apis.len() as i64)));
            out.push(("enabled_apis".into(), Json::Array(apis)));
        }
    }
    Ok(local(
        0,
        pretty(Json::Object(out)),
        warnings + &store.notice(),
    ))
}
