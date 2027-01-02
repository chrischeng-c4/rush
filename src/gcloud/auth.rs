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

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use crate::curl_ffi::CurlClient;
use crate::gcloud::store::{ActivateWriteError, ActivateWriteRequest, RefreshLock, Store};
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
    },
    PrintAccessToken {
        account: Option<&'a str>,
        format: Option<&'a str>,
    },
    PrintIdentityToken {
        account: Option<&'a str>,
        audiences: Option<&'a str>,
    },
    AdcPrintAccessToken {
        scopes: Option<Vec<String>>,
    },
    AdcRevoke,
    AdcSetQuotaProject {
        quota_project: &'a str,
    },
}

impl AuthAction<'_> {
    pub(in crate::gcloud) fn cmd_name(&self) -> &'static str {
        match self {
            AuthAction::List { .. } => "auth.list",
            AuthAction::Revoke { .. } => "auth.revoke",
            AuthAction::ActivateServiceAccount { .. } => "auth.activate-service-account",
            AuthAction::PrintAccessToken { .. } => "auth.print-access-token",
            AuthAction::PrintIdentityToken { .. } => "auth.print-identity-token",
            AuthAction::AdcPrintAccessToken { .. } => "auth.application-default.print-access-token",
            AuthAction::AdcRevoke => "auth.application-default.revoke",
            AuthAction::AdcSetQuotaProject { .. } => "auth.application-default.set-quota-project",
        }
    }
}

fn target_configuration<'a>(
    cfg: &'a LoadedConfig,
    flags: &GlobalFlags,
    env: &Env<'_>,
) -> (Option<&'a str>, String) {
    let has_override = flags
        .configuration
        .as_deref()
        .is_some_and(|s| !s.is_empty())
        || env.nonempty("CLOUDSDK_ACTIVE_CONFIG_NAME").is_some();
    let target_cfg = if cfg.active_name == "default" && !cfg.has_active_config_file && !has_override
    {
        None
    } else {
        Some(cfg.active_name.as_str())
    };
    let cfg_flag = if has_override && cfg.active_name != "NONE" {
        format!(" --configuration={}", cfg.active_name)
    } else {
        String::new()
    };
    (target_cfg, cfg_flag)
}

/// Classify whether `args` is a supported `gcloud auth ...` command for
/// `--agent-coverage`.
pub(crate) fn classify(args: &[String]) -> Option<&'static str> {
    let (_, action) = parse(args)?;
    Some(match action {
        AuthAction::PrintAccessToken { format: None, .. } => "daemon",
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
        "--filter",
        "--filter-account",
        "--key-file",
        "--scopes",
        "--audiences",
    ];
    const SWITCHES: &[&str] = &["--quiet", "-q", "--all"];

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
    let fmt = take_kv(&mut kv, "--format");
    flags.format = fmt.map(str::to_owned);
    flags.quiet = take_sw(&mut switches, &["--quiet", "-q"]);

    let action = match words.as_slice() {
        ["auth", "list"] => {
            let filter_account = take_kv(&mut kv, "--filter-account");
            let filter = take_kv(&mut kv, "--filter");
            if let Some(expr) = filter {
                if !is_supported_list_filter(expr) {
                    return None;
                }
            }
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
            if fmt.is_some() || (all && !rest.is_empty()) {
                return None;
            }
            AuthAction::Revoke {
                accounts: rest.to_vec(),
                all,
            }
        }
        ["auth", "activate-service-account", rest @ ..] if rest.len() <= 1 => {
            let key_file = take_kv(&mut kv, "--key-file")?;
            if fmt.is_some() {
                return None;
            }
            AuthAction::ActivateServiceAccount {
                account: rest.first().copied(),
                key_file,
            }
        }
        ["auth", "print-access-token", rest @ ..] if rest.len() <= 1 => {
            if !matches!(fmt, None | Some("value(token)")) {
                return None;
            }
            AuthAction::PrintAccessToken {
                account: rest.first().copied(),
                format: fmt,
            }
        }
        ["auth", "print-identity-token", rest @ ..] if rest.len() <= 1 => {
            let audiences = take_kv(&mut kv, "--audiences");
            if !matches!(fmt, None | Some("value(id_token)")) {
                return None;
            }
            AuthAction::PrintIdentityToken {
                account: rest.first().copied(),
                audiences,
            }
        }
        ["auth", "application-default", "print-access-token"] => {
            let scopes = take_kv(&mut kv, "--scopes").map(split_csv);
            if !matches!(fmt, None | Some("value(token)")) {
                return None;
            }
            AuthAction::AdcPrintAccessToken { scopes }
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

fn is_supported_list_filter(filter: &str) -> bool {
    let mut saw_term = false;
    for term in filter.split_whitespace() {
        saw_term = true;
        let expr = term.strip_prefix('-').unwrap_or(term);
        let Some((field, pat)) = expr.split_once(':').or_else(|| expr.split_once('=')) else {
            return false;
        };
        if !matches!(field, "status" | "account") {
            return false;
        }
        if pat.is_empty()
            || pat.contains(['(', ')', '"', '\''])
            || pat
                .strip_prefix('*')
                .or_else(|| pat.strip_suffix('*'))
                .unwrap_or(pat)
                .contains('*')
        {
            return false;
        }
    }
    saw_term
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
            Some(run_revoke(cfg, flags, accounts, *all, oauth_base, &env))
        }

        AuthAction::ActivateServiceAccount { account, key_file } => {
            run_activate_service_account(cfg, flags, *account, key_file, oauth_base, &env)
        }

        AuthAction::PrintAccessToken { account, .. } => Some(run_print_access_token(
            cfg, flags, *account, oauth_base, &env,
        )),

        AuthAction::PrintIdentityToken { account, audiences } => Some(run_print_identity_token(
            cfg, flags, *account, *audiences, oauth_base,
        )),

        AuthAction::AdcPrintAccessToken { scopes } => Some(run_adc_print_access_token(
            cfg,
            scopes.as_deref(),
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
    flags: &GlobalFlags,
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
    let (target_cfg, cfg_flag) = target_configuration(cfg, flags, env);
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
    if let Some(ref acct) = active_account {
        if targets.iter().any(|t| t == acct) && target_cfg == Some("NONE") {
            return err_out(
                "auth.revoke",
                &crate::gcloud::config_write::ConfigError::ReadOnlyConfiguration("NONE".into())
                    .to_string(),
            );
        }
    }

    // Step 0: check ALL target accounts and config writability BEFORE any
    // remote Google revocation or local change.
    if let Err(e) = store.check_common_write_targets(false) {
        return err_out("auth.revoke", &e.to_string());
    }
    for acct in &targets {
        if let Err(e) = store.check_legacy_write_targets(acct) {
            return err_out("auth.revoke", &e.to_string());
        }
    }
    if let Some(ref acct) = active_account {
        if targets.iter().any(|t| t == acct) {
            if target_cfg == Some("NONE") {
                return err_out(
                    "auth.revoke",
                    &crate::gcloud::config_write::ConfigError::ReadOnlyConfiguration("NONE".into())
                        .to_string(),
                );
            }
            if let Err(e) = crate::gcloud::config_write::check_target_config_writable(
                &cfg.config_dir,
                target_cfg,
                &[],
            ) {
                return err_out("auth.revoke", &e.to_string());
            }
        }
    }

    let mut stderr = String::new();
    let mut revoked_user_cred = false;
    let mut completed: Vec<&str> = Vec::new();

    let progress_note = |done: &[&str],
                         current_acct: &str,
                         current_status: &str,
                         idx: usize|
     -> String {
        if targets.len() <= 1 {
            return String::new();
        }
        let done_s = if done.is_empty() {
            "none".to_string()
        } else {
            done.join(", ")
        };
        let rest: Vec<&str> = targets[idx + 1..].iter().map(String::as_str).collect();
        let rest_s = if rest.is_empty() {
            "none".to_string()
        } else {
            rest.join(", ")
        };
        format!(
            " Completed: [{done_s}]; failed account [{current_acct}]: {current_status}; unprocessed: [{rest_s}]."
        )
    };

    for (idx, acct) in targets.iter().enumerate() {
        let cred = match store.credential(acct) {
            Ok(Some(c)) => c,
            Ok(None) => {
                return err_out(
                    "auth.revoke",
                    &format!(
                        "No credentials available for account [{acct}].{}",
                        progress_note(
                            &completed,
                            acct,
                            "not revoked at Google, no local changes",
                            idx
                        )
                    ),
                );
            }
            Err(e) => {
                return err_out(
                    "auth.revoke",
                    &format!(
                        "{e}{}",
                        progress_note(
                            &completed,
                            acct,
                            "not revoked at Google, no local changes",
                            idx
                        )
                    ),
                );
            }
        };

        let cred_type = cred.get_str("type").unwrap_or("");
        let is_service_account =
            cred_type == "service_account" || acct.ends_with(".gserviceaccount.com");
        let mut server_revoked = false;
        // Step 1: remote revocation (only authorized_user; unlocked).
        if cred_type == "authorized_user" {
            match token::revoke_user_credential(&cred, oauth_base) {
                Ok(RevokeOutcome::Revoked) => {
                    revoked_user_cred = true;
                    server_revoked = true;
                }
                Ok(RevokeOutcome::AlreadyRevoked) => {
                    server_revoked = true;
                    stderr.push_str(&format!(
                        "WARNING: [{acct}] already inactive (previously revoked?)\n"
                    ));
                }
                Err(e) => {
                    return err_out(
                        "auth.revoke",
                        &format!(
                            "Revoking [{acct}] at Google failed (local credentials unchanged): {e}{}",
                            progress_note(
                                &completed,
                                acct,
                                "Google revocation failed, local credentials unchanged",
                                idx
                            )
                        ),
                    );
                }
            }
        } else if is_service_account {
            stderr.push_str(&format!(
                "WARNING: [{acct}] appears to be a service account. Service account tokens cannot be revoked, but they will expire automatically. To prevent use of the service account token earlier than the expiration, delete or disable the parent service account. To explicitly delete the key associated with the service account use `gcloud iam service-accounts keys delete` instead`.\n"
            ));
        } else {
            stderr.push_str(&format!(
                "WARNING: [{acct}] appears to be an external account. External account tokens cannot be revoked, but they will expire automatically.\n"
            ));
        }

        let (remote_note, google_state) = if server_revoked {
            (
                format!("Token for [{acct}] was already revoked at Google (no longer usable); "),
                "revoked at Google",
            )
        } else if is_service_account {
            (
                format!(
                    "No remote revocation was sent to Google for service account [{acct}] (service account tokens cannot be revoked); "
                ),
                "not revoked at Google",
            )
        } else {
            (
                format!(
                    "No remote revocation was sent to Google for [{acct}] (not revocable at Google); "
                ),
                "not revoked at Google",
            )
        };

        // Steps 2–5: acquire the shared refresh lock (`RefreshLock` first, then `config_sentinel`).
        let lock = match RefreshLock::acquire(&cfg.config_dir) {
            Ok(l) => l,
            Err(e) => {
                return err_out(
                    "auth.revoke",
                    &format!(
                        "{remote_note}failed to acquire credential lock for [{acct}]: {e}; local credentials and active configuration [core/account] were left unchanged.{}",
                        progress_note(
                            &completed,
                            acct,
                            &format!("{google_state}, failed to acquire lock, local credentials and config unchanged"),
                            idx
                        )
                    ),
                );
            }
        };

        // Step 2: delete token cache.
        if let Err(e) = store.remove_access_token(acct) {
            return err_out(
                "auth.revoke",
                &format!(
                    "{remote_note}failed to remove cached token for [{acct}]: {e}; credentials and active configuration [core/account] were left unchanged.{}",
                    progress_note(
                        &completed,
                        acct,
                        &format!("{google_state}, token cache removal failed, credentials and config unchanged"),
                        idx
                    )
                ),
            );
        }

        // Step 3: delete credentials.db row.
        if let Err(e) = store.remove_credential_row_only(acct) {
            invalidate_daemon_cache(&cfg.config_dir, env);
            return err_out(
                "auth.revoke",
                &format!(
                    "{remote_note}token cache was removed, but removing local credentials for [{acct}] failed: {e}; credentials.db and active configuration [core/account] were left unchanged.{}",
                    progress_note(
                        &completed,
                        acct,
                        &format!("{google_state}, token cache removed, credentials.db removal failed, credentials and config unchanged"),
                        idx
                    )
                ),
            );
        }

        // Step 4: delete known legacy files (directory removed only if empty).
        if let Err(e) = store.remove_legacy_known_files(acct) {
            invalidate_daemon_cache(&cfg.config_dir, env);
            return err_out(
                "auth.revoke",
                &format!(
                    "{remote_note}credentials for [{acct}] were removed from the database, but removing legacy files failed: {e}.{}",
                    progress_note(
                        &completed,
                        acct,
                        &format!("{google_state}, DB credentials removed, legacy file removal failed"),
                        idx
                    )
                ),
            );
        }

        // Step 5: clear core/account only after credentials are removed.
        if active_account.as_deref() == Some(acct.as_str()) {
            let unset_res = crate::gcloud::config_write::unset_property(
                &cfg.config_dir,
                target_cfg,
                "core",
                "account",
            );
            drop(lock);
            if let Err(e) = unset_res {
                invalidate_daemon_cache(&cfg.config_dir, env);
                let msg = format!(
                    "{remote_note}credentials for [{acct}] were removed locally, but clearing core/account failed: {e}. Run `gcloud config unset account{cfg_flag}` to clear the active account.{}",
                    progress_note(
                        &completed,
                        acct,
                        &format!("{google_state}, DB credentials and legacy files removed, clearing core/account failed"),
                        idx
                    )
                );
                return err_out("auth.revoke", &msg);
            }
        } else {
            drop(lock);
        }
        completed.push(acct.as_str());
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

fn run_activate_service_account(
    cfg: &LoadedConfig,
    flags: &GlobalFlags,
    positional_account: Option<&str>,
    key_file: &str,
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

    // Step 0: check target configuration, property values, database paths, and
    // legacy directory BEFORE sending any OAuth exchange or writing anything.
    let (target_cfg, cfg_flag) = target_configuration(cfg, flags, env);
    let mut cfg_props: Vec<(&str, &str, &str)> = vec![("core", "account", key_email)];
    if let Some(ref project) = flags.project {
        cfg_props.push(("core", "project", project.as_str()));
    }
    if let Err(e) = crate::gcloud::config_write::check_target_config_writable(
        &cfg.config_dir,
        target_cfg,
        &cfg_props,
    ) {
        return Some(err_out("auth.activate-service-account", &e.to_string()));
    }
    let store = match Store::open(&cfg.config_dir) {
        Ok(s) => s,
        Err(e) => return Some(err_out("auth.activate-service-account", &e.to_string())),
    };
    if let Err(e) = store.check_common_write_targets(false) {
        return Some(err_out("auth.activate-service-account", &e.to_string()));
    }
    if let Err(e) = store.check_legacy_write_targets(key_email) {
        return Some(err_out("auth.activate-service-account", &e.to_string()));
    }

    // Exchange with Google (unlocked).
    let (account, normalized_cred, cached_token) =
        match token::validate_and_exchange_service_account(&json, oauth_base) {
            Ok(v) => v,
            Err(e) => return Some(err_out("auth.activate-service-account", &e.to_string())),
        };

    // Steps 1–6 via shared write helper (fixed order, no automatic rollback).
    let proj_hint = flags
        .project
        .as_deref()
        .map(|p| format!(" and `gcloud config set project {p}{cfg_flag}`"))
        .unwrap_or_default();

    let outcome = match store.store_activated_credential(&ActivateWriteRequest {
        account: &account,
        cred: &normalized_cred,
        token: Some(&cached_token),
        update_adc: false,
        configuration: target_cfg,
        project: flags.project.as_deref(),
        activate: true,
    }) {
        Ok(o) => o,
        Err(ActivateWriteError::Step1TokenClear(e)) => {
            return Some(err_out(
                "auth.activate-service-account",
                &format!(
                    "Failed to clear old token cache for [{account}]: {e}. Existing credentials and configuration are unchanged. Fix the issue and rerun the same command."
                ),
            ));
        }
        Err(ActivateWriteError::Step2Credential(e)) => {
            invalidate_daemon_cache(&cfg.config_dir, env);
            return Some(err_out(
                "auth.activate-service-account",
                &format!(
                    "Old token cache was cleared, but writing credentials.db for [{account}] failed: {e}. Existing credentials remain usable (next use will re-fetch a token). Fix the issue and rerun the same command."
                ),
            ));
        }
        Err(ActivateWriteError::Step3Legacy(e)) => {
            invalidate_daemon_cache(&cfg.config_dir, env);
            return Some(err_out(
                "auth.activate-service-account",
                &format!(
                    "Credentials for [{account}] were saved to credentials.db, but updating legacy_credentials failed: {e}. Active account is unchanged. Run `gcloud config set account {account}{cfg_flag}` to use it, or fix the issue and rerun the same command to finish writing legacy files."
                ),
            ));
        }
        Err(ActivateWriteError::Step4Adc(e)) => {
            invalidate_daemon_cache(&cfg.config_dir, env);
            return Some(err_out(
                "auth.activate-service-account",
                &format!(
                    "Credentials for [{account}] were saved, but updating ADC failed: {e}. Old ADC and active account are unchanged. Run `gcloud config set account {account}{cfg_flag}` to use it, or fix the issue and rerun the same command."
                ),
            ));
        }
        Err(ActivateWriteError::Step5Config(e)) => {
            invalidate_daemon_cache(&cfg.config_dir, env);
            return Some(err_out(
                "auth.activate-service-account",
                &format!(
                    "Credentials for [{account}] were saved, but updating configuration failed: {e}. Both core/account and core/project are unchanged. Run `gcloud config set account {account}{cfg_flag}`{proj_hint} (no re-authentication needed)."
                ),
            ));
        }
    };

    invalidate_daemon_cache(&cfg.config_dir, env);

    let mut stderr = String::new();
    if let Some(w) = outcome.cache_warning {
        stderr.push_str(&format!(
            "WARNING: Could not cache access token for [{account}]: {}. Next command will fetch a new token.\n",
            token::scrub_secrets(&w, &[&cached_token.token])
        ));
    }
    stderr.push_str(&format!(
        "Activated service account credentials for: [{account}]\n"
    ));

    Some(local(0, String::new(), stderr))
}

// ---------------------------------------------------------------------------
// 4. `gcloud auth print-access-token`
// ---------------------------------------------------------------------------

pub(in crate::gcloud) fn run_print_access_token(
    cfg: &LoadedConfig,
    flags: &GlobalFlags,
    positional_account: Option<&str>,
    oauth_base: Option<&str>,
    env: &Env<'_>,
) -> CliOutput {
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

    match token::get_cli_access_token(&cfg.config_dir, account, None, oauth_base, None) {
        Ok(cached) => local(0, format!("{}\n", cached.token), String::new()),
        Err(e) => token_err_out("auth.print-access-token", &e),
    }
}

// ---------------------------------------------------------------------------
// 5. `gcloud auth print-identity-token`
// ---------------------------------------------------------------------------

fn run_print_identity_token(
    cfg: &LoadedConfig,
    flags: &GlobalFlags,
    positional_account: Option<&str>,
    audiences: Option<&str>,
    oauth_base: Option<&str>,
) -> CliOutput {
    let account = positional_account
        .or(flags.account.as_deref())
        .or_else(|| cfg.property("core", "account"));

    match token::get_cli_identity_token(&cfg.config_dir, account, audiences, oauth_base) {
        Ok(id_token) => local(0, format!("{id_token}\n"), String::new()),
        Err(e) => token_err_out("auth.print-identity-token", &e),
    }
}

// ---------------------------------------------------------------------------
// 6. `gcloud auth application-default print-access-token`
// ---------------------------------------------------------------------------

fn run_adc_print_access_token(
    cfg: &LoadedConfig,
    scopes: Option<&[String]>,
    oauth_base: Option<&str>,
    env: &Env<'_>,
) -> CliOutput {
    let gac = env.nonempty("GOOGLE_APPLICATION_CREDENTIALS");
    match token::get_adc_access_token(&cfg.config_dir, gac, scopes, oauth_base) {
        Ok(cached) => local(0, format!("{}\n", cached.token), String::new()),
        Err(e) => token_err_out("auth.application-default.print-access-token", &e),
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
    // Step 0: check ADC can be removed before prompting or revoking at Google.
    if let Err(e) = store.check_adc_removable() {
        return err_out("auth.application-default.revoke", &e.to_string());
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
            return err_out(
                "auth.application-default.revoke",
                &format!(
                    "Credentials were already revoked at Google (no longer usable), but removing [{}] failed: {e}",
                    adc_path.display()
                ),
            );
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
    // Step 0: check ADC directory is writable before token refresh or remote IAM check.
    if let Err(e) = store.check_common_write_targets(true) {
        return err_out("auth.application-default.set-quota-project", &e.to_string());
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
    let resp = match client.post_no_redirect(
        &url,
        &headers,
        body.as_bytes(),
        crate::curl_ffi::ApiOptions {
            max_bytes: 1024 * 1024,
            timeout_ms: 30_000,
            ca_pem: None,
        },
    ) {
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

fn token_err_out(cmd: &str, err: &token::TokenError) -> CliOutput {
    let clean = token::scrub_secrets(&err.to_string(), &[]);
    if matches!(err, token::TokenError::UnsupportedCredentialType(_)) {
        local(
            3,
            String::new(),
            format!("rush: gcloud: {clean} and requires the original gcloud\n"),
        )
    } else {
        local(1, String::new(), format!("ERROR: (gcloud.{cmd}) {clean}\n"))
    }
}

pub(super) fn invalidate_daemon_cache(config_dir: &Path, env: &Env<'_>) {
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
