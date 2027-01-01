//! Native `gcloud auth` and `gcloud auth application-default` subcommands
//! (Issue #393 Work B):
//! - `auth list`
//! - `auth revoke`
//! - `auth activate-service-account`
//! - `auth print-access-token`
//! - `auth print-identity-token`
//! - `auth application-default print-access-token`
//! - `auth application-default revoke`
//! - `auth application-default set-quota-project`
//!
//! Ported in part from Google Cloud SDK 594.0.1 (Apache-2.0, Copyright Google LLC):
//! - `lib/surface/auth/list.py`
//! - `lib/surface/auth/revoke.py`
//! - `lib/surface/auth/activate_service_account.py`
//! - `lib/surface/auth/print_access_token.py`
//! - `lib/surface/auth/print_identity_token.py`
//! - `lib/surface/auth/application_default/print_access_token.py`
//! - `lib/surface/auth/application_default/revoke.py`
//! - `lib/surface/auth/application_default/set_quota_project.py`
//! - `lib/googlecloudsdk/command_lib/auth/auth_util.py`

#![cfg(target_os = "macos")]

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::curl_ffi::CurlClient;
use crate::gcloud::store::Store;
use crate::gcloud::token::{self, RevokeOutcome, TEST_OAUTH_BASE_ENV};
use crate::gcloud::{write_json_pretty, GlobalFlags, LoadedConfig};
use crate::google::{http, local, CliOutput, Env};
use crate::ipc::{self, Json};
use crate::shell::Var;
use crate::sys;

const CRM_BASE: &str = "https://cloudresourcemanager.googleapis.com";
const SERVICEUSAGE_PERMISSION: &str = "serviceusage.services.use";

pub(crate) enum AuthAction<'a> {
    List {
        filter_account: Option<&'a str>,
        filter: Option<&'a str>,
        format: Option<&'a str>,
    },
    Revoke {
        accounts: Vec<&'a str>,
        all: bool,
    },
    ActivateServiceAccount {
        account: Option<&'a str>,
        key_file: &'a str,
        password_file: Option<&'a str>,
        prompt_for_password: bool,
    },
    PrintAccessToken {
        account: Option<&'a str>,
        scopes: Option<Vec<String>>,
        lifetime: Option<&'a str>,
        format: Option<&'a str>,
    },
    PrintIdentityToken {
        account: Option<&'a str>,
        audiences: Option<&'a str>,
        token_format: Option<&'a str>,
        include_license: bool,
        include_email: bool,
    },
    AdcPrintAccessToken {
        scopes: Option<Vec<String>>,
        lifetime: Option<&'a str>,
    },
    AdcRevoke,
    AdcSetQuotaProject {
        quota_project: &'a str,
    },
}

/// Classify whether `args` is a supported `gcloud auth ...` command for
/// `--agent-coverage`.
pub(crate) fn classify(args: &[String]) -> Option<&'static str> {
    let (_, action) = parse(args)?;
    Some(match action {
        AuthAction::PrintAccessToken {
            scopes: None,
            lifetime: None,
            format: None,
            ..
        } => "daemon",
        _ => "in-process",
    })
}

/// Parse `gcloud auth ...` arguments (without `argv[0]`).
/// Returns `None` for forms owned by another worker (`auth login`,
/// `auth application-default login`) or unrecognized flags/commands.
pub(in crate::gcloud) fn parse(args: &[String]) -> Option<(GlobalFlags, AuthAction<'_>)> {
    let mut flags = GlobalFlags::default();
    let mut words: Vec<&str> = Vec::new();
    let mut kv: Vec<(&str, &str)> = Vec::new();
    let mut switches: Vec<&str> = Vec::new();

    const VALUED: &[&str] = &[
        "--project",
        "--account",
        "--configuration",
        "--format",
        "--billing-project",
        "--filter",
        "--filter-account",
        "--key-file",
        "--password-file",
        "--scopes",
        "--lifetime",
        "--audiences",
        "--token-format",
        "--impersonate-service-account",
    ];
    const SWITCHES: &[&str] = &[
        "--quiet",
        "-q",
        "--all",
        "--prompt-for-password",
        "--include-license",
        "--include-email",
    ];

    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        if !arg.starts_with('-') || arg == "-" {
            words.push(arg);
            continue;
        }
        let (key, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(k, v)| (k, Some(v)));
        if VALUED.contains(&key) {
            let val = inline.or_else(|| iter.next())?;
            if val.is_empty() || (val.starts_with('-') && !(key == "--key-file" && val == "-")) {
                return None;
            }
            if kv.iter().any(|(k, _)| *k == key) {
                return None;
            }
            kv.push((key, val));
        } else if inline.is_none() && SWITCHES.contains(&key) {
            if !switches.contains(&key) {
                switches.push(key);
            }
        } else {
            return None;
        }
    }

    fn take_kv<'a>(list: &mut Vec<(&'a str, &'a str)>, name: &str) -> Option<&'a str> {
        let i = list.iter().position(|(k, _)| *k == name)?;
        Some(list.swap_remove(i).1)
    }
    fn take_sw(list: &mut Vec<&str>, names: &[&str]) -> bool {
        let mut found = false;
        list.retain(|k| {
            if names.contains(k) {
                found = true;
                false
            } else {
                true
            }
        });
        found
    }

    flags.project = take_kv(&mut kv, "--project").map(str::to_owned);
    flags.account = take_kv(&mut kv, "--account").map(str::to_owned);
    flags.configuration = take_kv(&mut kv, "--configuration").map(str::to_owned);
    flags.billing_project = take_kv(&mut kv, "--billing-project").map(str::to_owned);
    let fmt = take_kv(&mut kv, "--format");
    flags.format = fmt.map(str::to_owned);
    flags.quiet = take_sw(&mut switches, &["--quiet", "-q"]);

    // Impersonation is not handled natively here; let real gcloud handle it if present.
    if kv
        .iter()
        .any(|(k, _)| *k == "--impersonate-service-account")
    {
        return None;
    }
    let action = match words.as_slice() {
        ["auth", "list"] => {
            let filter_account = take_kv(&mut kv, "--filter-account");
            let filter = take_kv(&mut kv, "--filter");
            if !is_supported_list_format(fmt) {
                return None;
            }
            AuthAction::List {
                filter_account,
                filter,
                format: fmt,
            }
        }
        ["auth", "revoke", rest @ ..] => {
            let all = take_sw(&mut switches, &["--all"]);
            if fmt.is_some() {
                return None;
            }
            AuthAction::Revoke {
                accounts: rest.to_vec(),
                all,
            }
        }
        ["auth", "activate-service-account", rest @ ..] if rest.len() <= 1 => {
            let key_file = take_kv(&mut kv, "--key-file")?;
            let password_file = take_kv(&mut kv, "--password-file");
            let prompt_for_password = take_sw(&mut switches, &["--prompt-for-password"]);
            if fmt.is_some() {
                return None;
            }
            AuthAction::ActivateServiceAccount {
                account: rest.first().copied(),
                key_file,
                password_file,
                prompt_for_password,
            }
        }
        ["auth", "print-access-token", rest @ ..] if rest.len() <= 1 => {
            let scopes = take_kv(&mut kv, "--scopes").map(split_csv);
            let lifetime = take_kv(&mut kv, "--lifetime");
            if !matches!(fmt, None | Some("value(token)")) {
                return None;
            }
            AuthAction::PrintAccessToken {
                account: rest.first().copied(),
                scopes,
                lifetime,
                format: fmt,
            }
        }
        ["auth", "print-identity-token", rest @ ..] if rest.len() <= 1 => {
            let audiences = take_kv(&mut kv, "--audiences");
            let token_format = take_kv(&mut kv, "--token-format");
            let include_license = take_sw(&mut switches, &["--include-license"]);
            let include_email = take_sw(&mut switches, &["--include-email"]);
            if !matches!(fmt, None | Some("value(id_token)")) {
                return None;
            }
            AuthAction::PrintIdentityToken {
                account: rest.first().copied(),
                audiences,
                token_format,
                include_license,
                include_email,
            }
        }
        ["auth", "application-default", "print-access-token"] => {
            let scopes = take_kv(&mut kv, "--scopes").map(split_csv);
            let lifetime = take_kv(&mut kv, "--lifetime");
            if !matches!(fmt, None | Some("value(token)")) {
                return None;
            }
            AuthAction::AdcPrintAccessToken { scopes, lifetime }
        }
        ["auth", "application-default", "revoke"] => {
            if fmt.is_some() {
                return None;
            }
            AuthAction::AdcRevoke
        }
        ["auth", "application-default", "set-quota-project", quota_project] => {
            if fmt.is_some() {
                return None;
            }
            AuthAction::AdcSetQuotaProject { quota_project }
        }
        _ => return None,
    };

    if !kv.is_empty() || !switches.is_empty() {
        return None;
    }
    Some((flags, action))
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn is_supported_list_format(fmt: Option<&str>) -> bool {
    match fmt {
        None | Some("json") => true,
        Some(s) => s
            .strip_prefix("value(")
            .and_then(|r| r.strip_suffix(')'))
            .is_some_and(|inner| {
                !inner.is_empty()
                    && inner
                        .split(',')
                        .all(|f| matches!(f.trim(), "account" | "status" | "universe_domain"))
            }),
    }
}

/// Execute a parsed `gcloud auth ...` command in-process.
/// Returns `None` only when the form requires external `gcloud` (e.g. non-standard
/// transport or `.p12` key file with original `gcloud` available).
pub(in crate::gcloud) fn run(
    action: &AuthAction<'_>,
    cfg: &LoadedConfig,
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<CliOutput> {
    let env = Env { vars, temp };
    let oauth_base = env.nonempty(TEST_OAUTH_BASE_ENV);
    let api_base = env.nonempty("RUSH_GCLOUD_API_BASE");

    // Auth commands that talk to the network respect custom proxy / CA settings
    // by falling back when standard transport is not active.
    let needs_network = !matches!(action, AuthAction::List { .. });
    if needs_network && !env.standard_transport() {
        return None;
    }

    match action {
        AuthAction::List {
            filter_account,
            filter,
            format,
        } => Some(run_list(cfg, *filter_account, *filter, *format)),

        AuthAction::Revoke { accounts, all } => {
            Some(run_revoke(cfg, accounts, *all, oauth_base, &env))
        }

        AuthAction::ActivateServiceAccount {
            account,
            key_file,
            password_file,
            prompt_for_password,
        } => run_activate_service_account(
            cfg,
            flags,
            *account,
            key_file,
            *password_file,
            *prompt_for_password,
            oauth_base,
            &env,
        ),

        AuthAction::PrintAccessToken {
            account,
            scopes,
            lifetime,
            ..
        } => Some(run_print_access_token(
            cfg,
            flags,
            *account,
            scopes.as_deref(),
            *lifetime,
            oauth_base,
            &env,
        )),

        AuthAction::PrintIdentityToken {
            account,
            audiences,
            token_format,
            include_license,
            include_email,
        } => Some(run_print_identity_token(
            cfg,
            flags,
            *account,
            *audiences,
            *token_format,
            *include_license,
            *include_email,
            oauth_base,
        )),

        AuthAction::AdcPrintAccessToken { scopes, lifetime } => Some(run_adc_print_access_token(
            cfg,
            scopes.as_deref(),
            *lifetime,
            oauth_base,
            &env,
        )),

        AuthAction::AdcRevoke => Some(run_adc_revoke(cfg, flags, oauth_base)),

        AuthAction::AdcSetQuotaProject { quota_project } => Some(run_adc_set_quota_project(
            cfg,
            quota_project,
            oauth_base,
            api_base,
        )),
    }
}

// ---------------------------------------------------------------------------
// 1. `gcloud auth list`
// ---------------------------------------------------------------------------

struct AccountRow {
    account: String,
    active: bool,
}

fn matches_list_filter(row: &AccountRow, filter: &str) -> bool {
    let status = if row.active { "ACTIVE" } else { "" };
    for term in filter.split_whitespace() {
        let (negated, expr) = match term.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, term),
        };
        let matched =
            if let Some((field, pat)) = expr.split_once(':').or_else(|| expr.split_once('=')) {
                let val = match field {
                    "status" => status,
                    "account" => row.account.as_str(),
                    _ => return false,
                };
                wildcard_match_ci(val, pat)
            } else {
                false
            };
        if negated == matched {
            return false;
        }
    }
    true
}

fn wildcard_match_ci(value: &str, pattern: &str) -> bool {
    let v = value.to_ascii_lowercase();
    let p = pattern.to_ascii_lowercase();
    if let Some(prefix) = p.strip_suffix('*') {
        v.starts_with(prefix)
    } else if let Some(suffix) = p.strip_prefix('*') {
        v.ends_with(suffix)
    } else {
        v == p
    }
}

fn run_list(
    cfg: &LoadedConfig,
    filter_account: Option<&str>,
    filter: Option<&str>,
    format: Option<&str>,
) -> CliOutput {
    let store = match Store::open(&cfg.config_dir) {
        Ok(s) => s,
        Err(e) => return err_out("auth.list", &e.to_string()),
    };
    let accounts = match store.accounts() {
        Ok(a) => a,
        Err(e) => return err_out("auth.list", &e.to_string()),
    };
    let active = cfg.property("core", "account");
    let mut rows: Vec<AccountRow> = accounts
        .into_iter()
        .filter(|a| filter_account.is_none_or(|f| a == f))
        .map(|a| {
            let is_active = active == Some(a.as_str());
            AccountRow {
                account: a,
                active: is_active,
            }
        })
        .collect();
    if let Some(expr) = filter {
        rows.retain(|r| matches_list_filter(r, expr));
    }

    let mut stdout = String::new();
    let mut stderr = String::new();

    match format {
        Some("json") => {
            let items: Vec<Json> = rows
                .iter()
                .map(|r| {
                    Json::Object(vec![
                        ("account".into(), Json::Str(r.account.clone())),
                        (
                            "status".into(),
                            Json::Str(if r.active { "ACTIVE" } else { "" }.into()),
                        ),
                    ])
                })
                .collect();
            write_json_pretty(&Json::Array(items), 0, &mut stdout);
            stdout.push('\n');
        }
        Some(vfmt) => {
            let inner = vfmt
                .strip_prefix("value(")
                .and_then(|s| s.strip_suffix(')'))
                .unwrap_or("account");
            let cols: Vec<&str> = inner.split(',').map(str::trim).collect();
            for r in &rows {
                let vals: Vec<&str> = cols
                    .iter()
                    .map(|c| match *c {
                        "account" => r.account.as_str(),
                        "status" => {
                            if r.active {
                                "ACTIVE"
                            } else {
                                ""
                            }
                        }
                        "universe_domain" => "googleapis.com",
                        _ => "",
                    })
                    .collect();
                stdout.push_str(&vals.join("\t"));
                stdout.push('\n');
            }
        }
        None => {
            if rows.is_empty() {
                stderr.push_str(
                    "\nNo credentialed accounts.\n\nTo login, run:\n  $ gcloud auth login `ACCOUNT`\n\n",
                );
            } else {
                stdout.push_str(&format_account_table(&rows));
                stderr.push_str(
                    "\nTo set the active account, run:\n    $ gcloud config set account `ACCOUNT`\n\n",
                );
            }
        }
    }

    local(0, stdout, stderr)
}

fn format_account_table(rows: &[AccountRow]) -> String {
    let mut out = String::new();
    out.push_str("      Credentialed Accounts\n");
    out.push_str("ACTIVE  ACCOUNT\n");
    for r in rows {
        if r.active {
            out.push_str("*       ");
        } else {
            out.push_str("        ");
        }
        out.push_str(&r.account);
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------
// 2. `gcloud auth revoke`
// ---------------------------------------------------------------------------

fn run_revoke(
    cfg: &LoadedConfig,
    requested: &[&str],
    all: bool,
    oauth_base: Option<&str>,
    env: &Env<'_>,
) -> CliOutput {
    let store = match Store::open(&cfg.config_dir) {
        Ok(s) => s,
        Err(e) => return err_out("auth.revoke", &e.to_string()),
    };
    let available = match store.accounts() {
        Ok(a) => a,
        Err(e) => return err_out("auth.revoke", &e.to_string()),
    };

    let unknown: Vec<&str> = requested
        .iter()
        .copied()
        .filter(|a| !available.iter().any(|x| x == a))
        .collect();
    if !unknown.is_empty() {
        return err_out(
            "auth.revoke",
            &format!("unrecognized arguments: {}", unknown.join(" ")),
        );
    }

    let active_account = cfg.property("core", "account").map(str::to_string);
    let targets: Vec<String> = if all {
        available.clone()
    } else if !requested.is_empty() {
        requested.iter().map(|s| (*s).to_string()).collect()
    } else if let Some(ref acct) = active_account {
        if !available.iter().any(|x| x == acct) {
            return err_out(
                "auth.revoke",
                &format!(
                    "Your current active account [{acct}] does not have any valid credentials"
                ),
            );
        }
        vec![acct.clone()]
    } else {
        return err_out(
            "auth.revoke",
            "Invalid value for [accounts]: No credentials available to revoke.",
        );
    };

    if targets.is_empty() {
        return err_out(
            "auth.revoke",
            "Invalid value for [accounts]: No credentials available to revoke.",
        );
    }

    let mut stderr = String::new();
    let mut revoked_user_cred = false;

    for acct in &targets {
        let cred = match store.credential(acct) {
            Ok(Some(c)) => c,
            Ok(None) => {
                return err_out(
                    "auth.revoke",
                    &format!("No credentials available for account [{acct}]."),
                );
            }
            Err(e) => return err_out("auth.revoke", &e.to_string()),
        };

        let cred_type = cred.get_str("type").unwrap_or("");
        if cred_type == "authorized_user" {
            match token::revoke_user_credential(&cred, oauth_base) {
                Ok(RevokeOutcome::Revoked) => {
                    revoked_user_cred = true;
                }
                Ok(RevokeOutcome::AlreadyRevoked) => {
                    stderr.push_str(&format!(
                        "WARNING: [{acct}] already inactive (previously revoked?)\n"
                    ));
                }
                Err(e) => {
                    return err_out("auth.revoke", &e.to_string());
                }
            }
        } else if cred_type == "service_account" || acct.ends_with(".gserviceaccount.com") {
            stderr.push_str(&format!(
                "WARNING: [{acct}] appears to be a service account. Service account tokens cannot be revoked, but they will expire automatically. To prevent use of the service account token earlier than the expiration, delete or disable the parent service account. To explicitly delete the key associated with the service account use `gcloud iam service-accounts keys delete` instead`.\n"
            ));
        } else {
            stderr.push_str(&format!(
                "WARNING: [{acct}] appears to be an external account. External account tokens cannot be revoked, but they will expire automatically.\n"
            ));
        }

        if active_account.as_deref() == Some(acct.as_str()) {
            if let Err(e) =
                persist_config_property(&cfg.config_dir, &cfg.active_name, "core", "account", None)
            {
                return err_out("auth.revoke", &e);
            }
        }

        if let Err(e) = store.remove(acct) {
            return err_out("auth.revoke", &e.to_string());
        }
    }

    // Immediately evict daemon RAM token cache for this config_dir so revoked
    // tokens cannot be served by subsequent reads.
    invalidate_daemon_cache(&cfg.config_dir, env);

    // Warn if user-account ADC also exists (matching SDK `_WarnIfRevokeAndADCExists`)
    if revoked_user_cred {
        if let Ok(Some(adc)) = store.read_adc() {
            if adc.get_str("type") == Some("authorized_user") {
                stderr.push_str(
                    "WARNING: You also have Application Default Credentials (ADC) set up. If you want to revoke your Application Default Credentials as well, use the `gcloud auth application-default revoke` command.\n\nFor information about ADC credentials and gcloud CLI credentials, see https://cloud.google.com/docs/authentication/external/credential-types\n\n",
                );
            }
        }
    }

    let mut stdout = String::from("Revoked credentials:\n");
    for acct in &targets {
        stdout.push_str(&format!(" - {acct}\n"));
    }

    // Epilog: remaining credentialed accounts
    if let Ok(rem) = store.accounts() {
        if !rem.is_empty() {
            let new_active = if active_account.as_ref().is_some_and(|a| targets.contains(a)) {
                None
            } else {
                active_account.as_deref()
            };
            let rows: Vec<AccountRow> = rem
                .into_iter()
                .map(|a| AccountRow {
                    active: new_active == Some(a.as_str()),
                    account: a,
                })
                .collect();
            stderr.push_str(&format_account_table(&rows));
        }
    }

    local(0, stdout, stderr)
}

// ---------------------------------------------------------------------------
// 3. `gcloud auth activate-service-account`
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn run_activate_service_account(
    cfg: &LoadedConfig,
    flags: &GlobalFlags,
    positional_account: Option<&str>,
    key_file: &str,
    password_file: Option<&str>,
    prompt_for_password: bool,
    oauth_base: Option<&str>,
    env: &Env<'_>,
) -> Option<CliOutput> {
    let raw_bytes = if key_file == "-" {
        let mut buf = Vec::new();
        if io::stdin().take(1024 * 1024).read_to_end(&mut buf).is_err() {
            return Some(err_out(
                "auth.activate-service-account",
                "Could not read key file from stdin.",
            ));
        }
        buf
    } else {
        match fs::read(key_file) {
            Ok(b) if b.len() <= 1024 * 1024 => b,
            Ok(_) => {
                return Some(err_out(
                    "auth.activate-service-account",
                    &format!("Key file [{key_file}] exceeds size limit."),
                ));
            }
            Err(e) => {
                return Some(err_out(
                    "auth.activate-service-account",
                    &format!("Could not read key file [{key_file}]: {e}"),
                ));
            }
        }
    };

    let parsed = std::str::from_utf8(&raw_bytes)
        .ok()
        .and_then(|s| Json::parse_exact(s).ok());

    let Some(json) = parsed else {
        if key_file.ends_with(".json") {
            return Some(err_out(
                "auth.activate-service-account",
                &format!("Could not read json file {key_file}: invalid JSON"),
            ));
        }
        // Legacy `.p12` key files: fall back to original `gcloud` if installed.
        return None;
    };

    if password_file.is_some() || prompt_for_password {
        return Some(err_out(
            "auth.activate-service-account",
            "Invalid value for [--password-file]: A .json service account key does not require a password.",
        ));
    }

    let requested_account = positional_account.or(flags.account.as_deref());
    let key_email = match json.get_str("client_email").filter(|s| !s.is_empty()) {
        Some(e) => e,
        None => {
            return Some(err_out(
                "auth.activate-service-account",
                "The key file is not a valid service account JSON key (missing client_email).",
            ));
        }
    };
    if let Some(req_acct) = requested_account {
        if req_acct != key_email {
            return Some(err_out(
                "auth.activate-service-account",
                "Invalid value for [ACCOUNT_NAME]: The given account name does not match the account name in the key file.  This argument can be omitted when using .json keys.",
            ));
        }
    }

    let (account, normalized_cred, cached_token) =
        match token::validate_and_exchange_service_account(&json, oauth_base) {
            Ok(v) => v,
            Err(e) => return Some(err_out("auth.activate-service-account", &e.to_string())),
        };

    let store = match Store::open(&cfg.config_dir) {
        Ok(s) => s,
        Err(e) => return Some(err_out("auth.activate-service-account", &e.to_string())),
    };
    if let Err(e) = store.save_credential(&account, &normalized_cred) {
        return Some(err_out("auth.activate-service-account", &e.to_string()));
    }
    if let Err(e) = store.save_cached_token(&account, &cached_token) {
        return Some(err_out("auth.activate-service-account", &e.to_string()));
    }

    if let Err(e) = persist_config_property(
        &cfg.config_dir,
        &cfg.active_name,
        "core",
        "account",
        Some(&account),
    ) {
        return Some(err_out("auth.activate-service-account", &e));
    }
    if let Some(ref project) = flags.project {
        if let Err(e) = persist_config_property(
            &cfg.config_dir,
            &cfg.active_name,
            "core",
            "project",
            Some(project),
        ) {
            return Some(err_out("auth.activate-service-account", &e));
        }
    }

    invalidate_daemon_cache(&cfg.config_dir, env);

    Some(local(
        0,
        String::new(),
        format!("Activated service account credentials for: [{account}]\n"),
    ))
}

// ---------------------------------------------------------------------------
// 4. `gcloud auth print-access-token`
// ---------------------------------------------------------------------------

pub(in crate::gcloud) fn run_print_access_token(
    cfg: &LoadedConfig,
    flags: &GlobalFlags,
    positional_account: Option<&str>,
    scopes: Option<&[String]>,
    lifetime: Option<&str>,
    oauth_base: Option<&str>,
    env: &Env<'_>,
) -> CliOutput {
    if lifetime.is_some() {
        return err_out(
            "auth.print-access-token",
            "Invalid value for [--lifetime]: Lifetime flag is for service account impersonation only. It must be used together with the --impersonate-service-account flag.",
        );
    }

    // Explicit `CLOUDSDK_AUTH_ACCESS_TOKEN` takes precedence (never cached,
    // never falls back to ADC).
    if let Some(tok) = env.nonempty("CLOUDSDK_AUTH_ACCESS_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return local(0, format!("{trimmed}\n"), String::new());
        }
    }

    let account = positional_account
        .or(flags.account.as_deref())
        .or_else(|| cfg.property("core", "account"));

    match token::get_cli_access_token(&cfg.config_dir, account, scopes, oauth_base, None) {
        Ok(cached) => local(0, format!("{}\n", cached.token), String::new()),
        Err(e) => err_out("auth.print-access-token", &e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// 5. `gcloud auth print-identity-token`
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn run_print_identity_token(
    cfg: &LoadedConfig,
    flags: &GlobalFlags,
    positional_account: Option<&str>,
    audiences: Option<&str>,
    token_format: Option<&str>,
    include_license: bool,
    include_email: bool,
    oauth_base: Option<&str>,
) -> CliOutput {
    if token_format.is_some() || include_license {
        return err_out(
            "auth.print-identity-token",
            "Invalid account type for `--token-format` or `--include-license`. Requires a valid GCE service account.",
        );
    }
    if include_email {
        return err_out(
            "auth.print-identity-token",
            "Invalid account type for `--include-email`. Requires an impersonate service account.",
        );
    }

    let account = positional_account
        .or(flags.account.as_deref())
        .or_else(|| cfg.property("core", "account"));

    match token::get_cli_identity_token(&cfg.config_dir, account, audiences, oauth_base) {
        Ok(id_token) => local(0, format!("{id_token}\n"), String::new()),
        Err(e) => err_out("auth.print-identity-token", &e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// 6. `gcloud auth application-default print-access-token`
// ---------------------------------------------------------------------------

fn run_adc_print_access_token(
    cfg: &LoadedConfig,
    scopes: Option<&[String]>,
    lifetime: Option<&str>,
    oauth_base: Option<&str>,
    env: &Env<'_>,
) -> CliOutput {
    if lifetime.is_some() {
        return err_out(
            "auth.application-default.print-access-token",
            "Invalid value for [--lifetime]: Lifetime flag is for service account impersonation only. It must be used together with either --impersonate-service-account flag or auth/impersonate_service_account property, or the application default credential json file must have `impersonated_service_account` type.",
        );
    }

    let gac = env.nonempty("GOOGLE_APPLICATION_CREDENTIALS");
    match token::get_adc_access_token(&cfg.config_dir, gac, scopes, oauth_base) {
        Ok(cached) => local(0, format!("{}\n", cached.token), String::new()),
        Err(e) => err_out(
            "auth.application-default.print-access-token",
            &e.to_string(),
        ),
    }
}

// ---------------------------------------------------------------------------
// 7. `gcloud auth application-default revoke`
// ---------------------------------------------------------------------------

fn run_adc_revoke(cfg: &LoadedConfig, flags: &GlobalFlags, oauth_base: Option<&str>) -> CliOutput {
    let store = match Store::open(&cfg.config_dir) {
        Ok(s) => s,
        Err(e) => return err_out("auth.application-default.revoke", &e.to_string()),
    };
    let adc_path = store.adc_path();
    let adc = match store.read_adc() {
        Ok(Some(v)) => v,
        Ok(None) => {
            return local(
                0,
                String::new(),
                "Application Default Credentials have not been set up, nothing to revoke.\n".into(),
            );
        }
        Err(e) => return err_out("auth.application-default.revoke", &e.to_string()),
    };

    let cred_type = adc.get_str("type").unwrap_or("");
    if cred_type == "service_account" {
        return err_out(
            "auth.application-default.revoke",
            "The given credential file is a service account credential, and cannot be revoked.",
        );
    }

    let disable_prompts = flags.quiet
        || cfg
            .property("core", "disable_prompts")
            .is_some_and(|v| matches!(v, "true" | "True" | "1"));

    if !disable_prompts {
        if !sys::isatty(0) {
            return err_out(
                "auth.application-default.revoke",
                &format!(
                    "You are about to revoke the credentials stored in: [{}]\nThis command requires interactive confirmation; pass `--quiet` to proceed non-interactively.",
                    adc_path.display()
                ),
            );
        }
        let _ = write!(
            io::stderr(),
            "You are about to revoke the credentials stored in: [{}]\n\nDo you want to continue (Y/n)?  ",
            adc_path.display()
        );
        let _ = io::stderr().flush();
        let mut line = String::new();
        if io::stdin().read_line(&mut line).is_err() {
            return err_out("auth.application-default.revoke", "Aborted by user.");
        }
        let ans = line.trim().to_ascii_lowercase();
        if !(ans.is_empty() || ans == "y" || ans == "yes") {
            return err_out("auth.application-default.revoke", "Aborted by user.");
        }
    }

    if cred_type == "authorized_user" {
        match token::revoke_user_credential(&adc, oauth_base) {
            Ok(RevokeOutcome::Revoked | RevokeOutcome::AlreadyRevoked) => {}
            Err(e) => return err_out("auth.application-default.revoke", &e.to_string()),
        }
        if let Err(e) = store.remove_adc() {
            return err_out("auth.application-default.revoke", &e.to_string());
        }
        local(0, String::new(), "Credentials revoked.\n".into())
    } else {
        if let Err(e) = store.remove_adc() {
            return err_out("auth.application-default.revoke", &e.to_string());
        }
        local(
            0,
            String::new(),
            format!(
                "WARNING: The credentials stored in: [{}] are not revocable from the server but have been deleted from the file system.\n",
                adc_path.display()
            ),
        )
    }
}

// ---------------------------------------------------------------------------
// 8. `gcloud auth application-default set-quota-project`
// ---------------------------------------------------------------------------

fn run_adc_set_quota_project(
    cfg: &LoadedConfig,
    quota_project: &str,
    oauth_base: Option<&str>,
    api_base: Option<&str>,
) -> CliOutput {
    if !crate::gcloud::identifier(quota_project) {
        return err_out(
            "auth.application-default.set-quota-project",
            &format!("Invalid project ID [{quota_project}]."),
        );
    }
    let store = match Store::open(&cfg.config_dir) {
        Ok(s) => s,
        Err(e) => return err_out("auth.application-default.set-quota-project", &e.to_string()),
    };
    let mut adc = match store.read_adc() {
        Ok(Some(v)) => v,
        Ok(None) => {
            return err_out(
                "auth.application-default.set-quota-project",
                "Application default credentials have not been set up. Run $ gcloud auth application-default login to set it up first.",
            );
        }
        Err(e) => return err_out("auth.application-default.set-quota-project", &e.to_string()),
    };
    if adc.get_str("type") != Some("authorized_user") {
        return err_out(
            "auth.application-default.set-quota-project",
            "The application default credentials are not user credentials, quota project cannot be added.",
        );
    }

    // Refresh the ADC token (specifically from the default ADC file, not
    // GOOGLE_APPLICATION_CREDENTIALS, matching SDK `AddQuotaProjectToADC`).
    let cached = match token::get_adc_access_token(&cfg.config_dir, None, None, oauth_base) {
        Ok(t) => t,
        Err(e) => return err_out("auth.application-default.set-quota-project", &e.to_string()),
    };

    // Verify `serviceusage.services.use` permission via Cloud Resource Manager
    // `projects.testIamPermissions` without sending `X-Goog-User-Project`.
    let base = match api_base {
        Some(b) if cfg!(debug_assertions) && http::loopback(b) => b.trim_end_matches('/'),
        Some(_) => {
            return err_out(
                "auth.application-default.set-quota-project",
                "Refusing non-loopback RUSH_GCLOUD_API_BASE override.",
            );
        }
        None => CRM_BASE,
    };
    let url = format!(
        "{base}/v1/projects/{}:testIamPermissions",
        http::encode(quota_project)
    );
    let body = format!(r#"{{"permissions":["{SERVICEUSAGE_PERMISSION}"]}}"#);
    let headers = vec![
        format!("Authorization: Bearer {}", cached.token),
        "Content-Type: application/json".to_string(),
        "Accept: application/json".to_string(),
    ];
    let mut client = match CurlClient::new() {
        Ok(c) => c,
        Err(e) => {
            return err_out(
                "auth.application-default.set-quota-project",
                &token::scrub_secrets(&e, &[&cached.token]),
            );
        }
    };
    let resp = match client.request("POST", &url, &headers, Some(body.as_bytes())) {
        Ok(r) => r,
        Err(e) => {
            return err_out(
                "auth.application-default.set-quota-project",
                &format!(
                    "Network error checking permissions on project [{quota_project}]: {}",
                    token::scrub_secrets(&e, &[&cached.token])
                ),
            );
        }
    };
    if !(200..300).contains(&resp.status) {
        let detail = String::from_utf8_lossy(&resp.body);
        let msg = Json::parse_exact(&detail)
            .ok()
            .and_then(|j| {
                j.get("error")
                    .unwrap_or(&j)
                    .get_str("message")
                    .map(str::to_string)
            })
            .unwrap_or_else(|| format!("HTTP {}", resp.status));
        return err_out(
            "auth.application-default.set-quota-project",
            &token::scrub_secrets(
                &format!(
                    "Cannot add the project \"{quota_project}\" to application default credentials (ADC) as a quota project: {msg}"
                ),
                &[&cached.token],
            ),
        );
    }

    let granted = std::str::from_utf8(&resp.body)
        .ok()
        .and_then(|s| Json::parse_exact(s).ok())
        .and_then(|j| {
            j.get("permissions").and_then(Json::as_array).map(|arr| {
                arr.iter()
                    .any(|p| p.as_str() == Some(SERVICEUSAGE_PERMISSION))
            })
        })
        .unwrap_or(false);

    if !granted {
        return err_out(
            "auth.application-default.set-quota-project",
            &format!(
                "Cannot add the project \"{quota_project}\" to application default credentials (ADC) as a quota project because the account in ADC does not have the \"{SERVICEUSAGE_PERMISSION}\" permission on this project."
            ),
        );
    }

    if let Json::Object(ref mut fields) = adc {
        fields.retain(|(k, _)| k != "quota_project_id");
        fields.push((
            "quota_project_id".to_string(),
            Json::Str(quota_project.to_string()),
        ));
    }

    let saved_path = match store.write_adc(&adc) {
        Ok(p) => p,
        Err(e) => return err_out("auth.application-default.set-quota-project", &e.to_string()),
    };

    let stderr = format!(
        "\nCredentials saved to file: [{}]\n\nThese credentials will be used by any library that requests Application Default Credentials (ADC).\n\nQuota project \"{quota_project}\" was added to ADC which can be used by Google client libraries for billing and quota. Note that some services may still bill the project owning the resource.\n",
        saved_path.display()
    );
    local(0, String::new(), stderr)
}

// ---------------------------------------------------------------------------
// Helpers: Error Formatting, Daemon Invalidation & Config Persistence
// ---------------------------------------------------------------------------

pub(crate) fn err_out(cmd: &str, msg: &str) -> CliOutput {
    let clean = token::scrub_secrets(msg, &[]);
    local(1, String::new(), format!("ERROR: (gcloud.{cmd}) {clean}\n"))
}

fn invalidate_daemon_cache(config_dir: &Path, env: &Env<'_>) {
    let dir = env.daemon_dir();
    let req = Json::Object(vec![
        ("op".into(), Json::Str("gcloud_read".into())),
        ("kind".into(), Json::Str("auth_invalidate".into())),
        (
            "config_dir".into(),
            Json::Str(config_dir.to_string_lossy().into_owned()),
        ),
    ]);
    let _ = ipc::rpc_once(&dir, &req, 1000);
}

/// Atomically persist or remove a property in the active gcloud configuration
/// INI file, using `config_sentinel` + `flock` for concurrency safety with
/// Work A's `config_write.rs` and official `gcloud`.
fn persist_config_property(
    config_dir: &Path,
    active_name: &str,
    section: &str,
    property: &str,
    value: Option<&str>,
) -> Result<(), String> {
    if active_name == "NONE" {
        return Err("Properties in configuration [NONE] cannot be set.".into());
    }
    if let Some(v) = value {
        if v.contains(['\r', '\n', '\0']) {
            return Err("Property value must not contain CR, LF, or NUL.".into());
        }
    }

    let cfgs_dir = config_dir.join("configurations");
    fs::create_dir_all(&cfgs_dir).map_err(|e| format!("cannot create configurations dir: {e}"))?;

    let sentinel_path = config_dir.join("config_sentinel");
    let sentinel = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&sentinel_path)
        .map_err(|e| format!("cannot open config_sentinel: {e}"))?;
    unsafe {
        libc::flock(sentinel.as_raw_fd(), libc::LOCK_EX);
    }

    // Auto-create active_config = "default" if absent/empty (matching SDK 594.0.1)
    let active_file = config_dir.join("active_config");
    let active_missing = fs::read_to_string(&active_file)
        .map(|s| s.trim().is_empty())
        .unwrap_or(true);
    if active_missing && active_name == "default" {
        let _ = fs::write(&active_file, "default");
    }

    let cfg_file = cfgs_dir.join(format!("config_{active_name}"));
    let mut map: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    if let Ok(content) = fs::read_to_string(&cfg_file) {
        let mut cur_sec: Option<String> = None;
        for line in content.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with(['#', ';']) {
                continue;
            }
            if let Some(sec) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                cur_sec = Some(sec.trim().to_ascii_lowercase());
            } else if let Some((k, v)) = t.split_once(['=', ':']) {
                if let Some(ref s) = cur_sec {
                    map.entry(s.clone())
                        .or_default()
                        .insert(k.trim().to_ascii_lowercase(), v.trim().replace("%%", "%"));
                }
            }
        }
    }

    let sec_lc = section.to_ascii_lowercase();
    let prop_lc = property.to_ascii_lowercase();
    match value {
        Some(v) => {
            map.entry(sec_lc)
                .or_default()
                .insert(prop_lc, v.to_string());
        }
        None => {
            if let Some(entries) = map.get_mut(&sec_lc) {
                entries.remove(&prop_lc);
                if entries.is_empty() {
                    map.remove(&sec_lc);
                }
            }
        }
    }

    let mut out = String::new();
    for (i, (sec, entries)) in map.iter().enumerate() {
        if entries.is_empty() {
            continue;
        }
        if i > 0 {
            out.push('\n');
        }
        out.push('[');
        out.push_str(sec);
        out.push_str("]\n");
        for (k, v) in entries {
            out.push_str(k);
            out.push_str(" = ");
            out.push_str(&v.replace('%', "%%"));
            out.push('\n');
        }
    }

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = cfgs_dir.join(format!(
        ".config_{active_name}.rush-tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)
        .map_err(|e| format!("cannot create temp config file: {e}"))?;
    if let Err(e) = f.write_all(out.as_bytes()).and_then(|()| f.sync_data()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write config file: {e}"));
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, &cfg_file) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot replace config file: {e}"));
    }

    // Touch sentinel timestamp so watchers/SDK notice the config change.
    let _ = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&sentinel_path);
    Ok(())
}
