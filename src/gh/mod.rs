//! `gh` 的原生子集（012、013、016、026）。
//!
//! 每個指令群組一個檔案，內含指令表、解析後的處理和 daemon 端的執行。新增指令只改
//! 自己的群組檔案。指令表以外的指令與參數，在送出任何請求前交給原版。

use std::collections::HashMap;
use std::path::Path;

use crate::forge::exec::{self, Ctx, ExecResult, Group, Request};
use crate::ipc::Json;
use crate::shell::Var;
use crate::sys;

mod api;
mod attestation;
mod auth;
mod codespace;
#[cfg(target_os = "macos")]
mod daemon;
mod extension;
mod issue;
mod pr;
mod project;
mod release;
mod repo;
mod run;
mod search;
mod secrets;
#[cfg(test)]
mod tests;

#[cfg(target_os = "macos")]
pub(crate) use daemon::{cache_get, cache_put, file_stamp, no_login, now_secs};
#[cfg(target_os = "macos")]
pub use daemon::{handle_gh_read, handle_gh_write};

#[cfg(target_os = "macos")]
const JQ_OUTPUT_VERSION: i64 = 1;

/// 全部指令群組。
pub const GROUPS: &[&Group] = &[
    &api::GROUP,
    &attestation::GROUP,
    &auth::GROUP,
    &codespace::GROUP,
    &extension::GROUP,
    &issue::GROUP,
    &pr::GROUP,
    &project::GROUP,
    &release::GROUP,
    &repo::GROUP,
    &run::GROUP,
    &search::GROUP,
    &secrets::GROUP,
];

fn env_lookup(vars: &HashMap<String, Var>, temp: &[(String, String)], key: &str) -> Option<String> {
    Ctx {
        cwd: "",
        vars,
        temp,
    }
    .env(key)
}

/// 請求在 daemon 的操作名稱。
#[cfg(any(test, not(target_os = "macos")))]
fn op_of(parsed: &Request) -> &'static str {
    if parsed.write {
        "gh_write"
    } else {
        "gh_read"
    }
}

/// 指令表中的形式回傳要送出的請求，其他回 `None`。`args` 不含程式名。
fn parse_gh_args(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<Request> {
    exec::build(GROUPS, args, &Ctx { cwd, vars, temp })
}

/// 執行原生的 `gh` 形式。`original` 是原版的路徑。回 `None` 表示交給原版。
pub fn try_run_gh(
    argv: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
    original: Option<&str>,
) -> Option<ExecResult> {
    if argv.first()?.rsplit('/').next() != Some("gh") {
        return None;
    }
    // Non-TTY stdout only; TTY formatting/colors/prompts stay with real `gh`.
    if sys::isatty(1) {
        return None;
    }
    let ctx = Ctx { cwd, vars, temp };
    if ctx.env("RUSH_EXTERNAL").as_deref() == Some("1") {
        return None;
    }

    let mut parsed = parse_gh_args(&argv[1..], cwd, vars, temp)?;

    let host = match parsed.host_override.take().filter(|s| !s.is_empty()) {
        Some(h) => normalize_gh_host(&h)?,
        None => default_gh_host(vars, temp)?,
    };
    // GHE.com tenancy and local dev hosts use another API layout.
    if host.ends_with(".ghe.com") || host == "github.localhost" {
        return None;
    }
    // As gh does: `GH_TOKEN` / `GITHUB_TOKEN` are for github.com only; an
    // enterprise host uses only its own variables or the stored login.
    let pick = |names: [&str; 2]| {
        names
            .iter()
            .find_map(|n| ctx.env(n).filter(|s| !s.is_empty()))
            .unwrap_or_default()
    };
    let token = if host == "github.com" {
        pick(["GH_TOKEN", "GITHUB_TOKEN"])
    } else {
        pick(["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"])
    };

    #[cfg(not(target_os = "macos"))]
    let op = op_of(&parsed);
    #[cfg(target_os = "macos")]
    let op = {
        let Some(policy) = crate::forge::proxy::ProxyPolicy::from_caller(&Ctx { cwd, vars, temp })
        else {
            return Some(crate::forge::proxy::config_error());
        };
        parsed.fields.push(("proxy".into(), policy.into_json()));
        if parsed.write {
            "gh_write_v2"
        } else if parsed.fields.iter().any(|(k, _)| k == "jq") {
            parsed
                .fields
                .push(("jq_output_version".into(), Json::Int(JQ_OUTPUT_VERSION)));
            "gh_read_jq"
        } else {
            "gh_read_v2"
        }
    };
    parsed.fields.push(("op".into(), Json::Str(op.into())));
    parsed.fields.push(("host".into(), Json::Str(host)));
    if !token.is_empty() {
        parsed.fields.push(("token".into(), Json::Str(token)));
    } else {
        if let Some(dir) = gh_config_dir(vars, temp) {
            // gh reads a relative config dir from the caller's cwd, and the daemon asks
            // `gh auth token` with the caller's login, not its own.
            parsed
                .fields
                .push(("config_dir".into(), Json::Str(absolute_in(cwd, &dir))));
        }
        if let Some(original) = original {
            parsed
                .fields
                .push(("program".into(), Json::Str(absolute_in(cwd, original))));
        }
    }

    let req = Json::Object(parsed.fields);
    exec::send(&req, parsed.write, original.is_some(), local)
}

/// 在本行程執行和 daemon 相同的函式。
#[cfg(target_os = "macos")]
fn local(req: &Json) -> Option<Json> {
    let mut client = crate::curl_ffi::CurlClient::new().ok()?;
    let cache = Default::default();
    Some(crate::forge::proxy::run(req, &mut client, |client| {
        if exec::logical_op(req.get_str("op").unwrap_or("")) == "gh_write" {
            daemon::handle_gh_write(req, client, &cache)
        } else {
            daemon::handle_gh_read(req, client, &cache)
        }
    }))
}

#[cfg(not(target_os = "macos"))]
fn local(_req: &Json) -> Option<Json> {
    None
}

/// A path as the caller's tools see it: relative to its cwd.
fn absolute_in(cwd: &str, path: &str) -> String {
    if Path::new(path).is_absolute() {
        path.to_string()
    } else {
        Path::new(cwd).join(path).to_string_lossy().into_owned()
    }
}

fn read_file_arg(path: &str, cwd: &str) -> Option<String> {
    // Reject "-" (stdin) unless explicitly proven; fall back to real `gh`.
    if path.is_empty() || path == "-" {
        return None;
    }
    let full = if Path::new(path).is_absolute() {
        std::path::PathBuf::from(path)
    } else {
        Path::new(cwd).join(path)
    };
    std::fs::read_to_string(full).ok()
}

fn push_csv_values(val: &str, out: &mut Vec<String>) {
    for part in val.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
}

fn has_special_assignee(assignees: &[String]) -> bool {
    assignees
        .iter()
        .any(|a| a.eq_ignore_ascii_case("@me") || a.eq_ignore_ascii_case("@copilot"))
}

fn is_numeric_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

/// gh's host name rules: lower case, and any `*.github.com` is github.com.
/// `None` for a value that is not a plain host name.
fn normalize_gh_host(raw: &str) -> Option<String> {
    let h = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() || h.contains(['/', '@', ' ', '\t']) {
        return None;
    }
    if h.ends_with(".github.com") {
        return Some("github.com".into());
    }
    Some(h)
}

/// The host gh uses without a repository context: `GH_HOST`, else github.com.
fn default_gh_host(vars: &HashMap<String, Var>, temp: &[(String, String)]) -> Option<String> {
    match env_lookup(vars, temp, "GH_HOST").filter(|s| !s.is_empty()) {
        Some(h) => normalize_gh_host(&h),
        None => Some("github.com".into()),
    }
}

/// gh's config directory: `GH_CONFIG_DIR`, `$XDG_CONFIG_HOME/gh`, `~/.config/gh`.
fn gh_config_dir(vars: &HashMap<String, Var>, temp: &[(String, String)]) -> Option<String> {
    let get = |k: &str| env_lookup(vars, temp, k).filter(|s| !s.is_empty());
    get("GH_CONFIG_DIR")
        .or_else(|| get("XDG_CONFIG_HOME").map(|x| format!("{}/gh", x.trim_end_matches('/'))))
        .or_else(|| get("HOME").map(|h| format!("{}/.config/gh", h.trim_end_matches('/'))))
}

/// Host named by a repository spec or remote URL, without user and port.
/// `Some(None)` for a plain `OWNER/REPO`; `None` for a form gh would reject.
fn repo_spec_host(spec: &str) -> Option<Option<String>> {
    let s = spec.trim();
    let authority = if let Some(rest) = s.strip_prefix("git@") {
        rest.split_once(':')?.0
    } else if let Some((_, rest)) = s.split_once("://") {
        rest.split('/').next()?
    } else {
        let parts: Vec<&str> = s
            .trim_end_matches(".git")
            .trim_matches('/')
            .split('/')
            .collect();
        return match parts.len() {
            2 => Some(None),
            3 => Some(Some(normalize_gh_host(parts[0])?)),
            _ => None,
        };
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.split(':').next().unwrap_or("");
    Some(Some(normalize_gh_host(host)?))
}

/// Resolve `owner/repo` from explicit flag, `GH_REPO`, or `.git/config` origin URL.
/// A repository on another host than the one rush would call is left to gh.
fn resolve_repo(
    explicit: Option<&str>,
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<String> {
    let named = explicit
        .map(str::to_string)
        .or_else(|| env_lookup(vars, temp, "GH_REPO").filter(|s| !s.is_empty()));
    let spec = match &named {
        Some(r) => r.clone(),
        None => detect_origin_url(Path::new(cwd))?,
    };
    if let Some(host) = repo_spec_host(&spec)? {
        if Some(host) != default_gh_host(vars, temp) {
            return None;
        }
    }
    match named {
        Some(_) => normalize_repo_slug(&spec),
        None => parse_git_remote_url(&spec),
    }
}

fn normalize_repo_slug(s: &str) -> Option<String> {
    let trimmed = s.trim().trim_end_matches(".git").trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() {
        Some(format!("{}/{}", parts[0], parts[1]))
    } else if parts.len() >= 3 {
        let n = parts.len();
        Some(format!("{}/{}", parts[n - 2], parts[n - 1]))
    } else {
        None
    }
}

/// The `url` of `remote "origin"` in the repository at or above `start`.
fn detect_origin_url(start: &Path) -> Option<String> {
    let mut cur = start.to_path_buf();
    for _ in 0..16 {
        let dot_git = cur.join(".git");
        let cfg_path = if dot_git.is_dir() {
            dot_git.join("config")
        } else if dot_git.is_file() {
            let txt = std::fs::read_to_string(&dot_git).ok()?;
            let gitdir = txt.trim().strip_prefix("gitdir:")?.trim();
            let resolved = if Path::new(gitdir).is_absolute() {
                std::path::PathBuf::from(gitdir)
            } else {
                cur.join(gitdir)
            };
            // Worktree gitdir has commondir pointing to main .git/config
            let commondir_file = resolved.join("commondir");
            if let Ok(cd) = std::fs::read_to_string(&commondir_file) {
                let cd = cd.trim();
                let base = if Path::new(cd).is_absolute() {
                    std::path::PathBuf::from(cd)
                } else {
                    resolved.join(cd)
                };
                base.join("config")
            } else {
                resolved.join("config")
            }
        } else {
            if !cur.pop() {
                break;
            }
            continue;
        };
        let cfg = std::fs::read_to_string(cfg_path).ok()?;
        let mut in_origin = false;
        for line in cfg.lines() {
            let l = line.trim();
            if l.starts_with('[') {
                in_origin = l == "[remote \"origin\"]";
                continue;
            }
            if in_origin {
                if let Some(url) = l.strip_prefix("url") {
                    let url = url.trim_start().strip_prefix('=')?.trim();
                    return Some(url.to_string());
                }
            }
        }
        return None;
    }
    None
}

fn detect_git_branch(start: &Path) -> Option<String> {
    let mut cur = start.to_path_buf();
    for _ in 0..16 {
        let dot_git = cur.join(".git");
        let head_path = if dot_git.is_dir() {
            dot_git.join("HEAD")
        } else if dot_git.is_file() {
            let txt = std::fs::read_to_string(&dot_git).ok()?;
            let gitdir = txt.trim().strip_prefix("gitdir:")?.trim();
            let resolved = if Path::new(gitdir).is_absolute() {
                std::path::PathBuf::from(gitdir)
            } else {
                cur.join(gitdir)
            };
            resolved.join("HEAD")
        } else {
            if !cur.pop() {
                break;
            }
            continue;
        };
        let head = std::fs::read_to_string(head_path).ok()?;
        let trimmed = head.trim();
        if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
            if !branch.is_empty() {
                return Some(branch.to_string());
            }
        }
        return None;
    }
    None
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn parse_git_remote_url(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("git@") {
        let (_, path) = rest.split_once(':')?;
        return normalize_repo_slug(path);
    }
    if let Some(idx) = url.find("://") {
        let after = &url[idx + 3..];
        let (_, path) = after.split_once('/')?;
        return normalize_repo_slug(path);
    }
    None
}
