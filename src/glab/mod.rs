//! `glab` 的原生子集（018、026）。
//!
//! 每個指令群組一個檔案，內含指令表、解析後的處理和 daemon 端的執行。新增指令只改
//! 自己的群組檔案。指令表以外的指令與參數，在送出任何請求前交給原版。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::forge::args::Matches;
use crate::forge::exec::{self, Ctx, ExecResult, Group, Request};
use crate::ipc::Json;
use crate::shell::Var;
use crate::sys;

mod api;
mod auth;
mod ci;
#[cfg(target_os = "macos")]
mod daemon;
mod extras;
mod issue;
mod mr;
mod repo;
mod runner;
mod stack;
#[cfg(test)]
mod tests;

#[cfg(target_os = "macos")]
pub use daemon::{handle_glab_read, handle_glab_write};

/// 全部指令群組。
pub const GROUPS: &[&Group] = &[
    &api::GROUP,
    &auth::GROUP,
    &ci::GROUP,
    &extras::GROUP,
    &issue::GROUP,
    &mr::GROUP,
    &repo::GROUP,
    &runner::GROUP,
    &stack::GROUP,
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
        "glab_write"
    } else {
        "glab_read"
    }
}

/// 指令表中的形式回傳要送出的請求，其他回 `None`。`args` 不含程式名。
fn parse_glab_args(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<Request> {
    exec::build(GROUPS, args, &Ctx { cwd, vars, temp })
}

/// The last `-F` / `--output` / `--output-format`; every one of them must be known.
fn flag_format(m: &Matches) -> Option<&'static str> {
    let mut format = "text";
    for (flag, value) in &m.set {
        if matches!(*flag, "output" | "output-format") {
            format = match value.as_str() {
                "json" => "json",
                "text" => "text",
                _ => return None,
            };
        }
    }
    Some(format)
}

/// The one number of the command line, with or without its `!` or `#`.
fn number_word(m: &Matches, prefix: char) -> Option<String> {
    let [word] = &m.positionals[..] else {
        return None;
    };
    let digits = word.strip_prefix(prefix).unwrap_or(word);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| digits.to_string())
}

/// 執行原生的 `glab` 形式。`original` 是原版的路徑。回 `None` 表示交給原版。
pub fn try_run_glab(
    argv: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
    original: Option<&str>,
) -> Option<ExecResult> {
    if argv.first()?.rsplit('/').next() != Some("glab") {
        return None;
    }
    // Non-TTY stdout only; TTY formatting/colors/prompts stay with real `glab`.
    if sys::isatty(1) {
        return None;
    }
    if env_lookup(vars, temp, "RUSH_EXTERNAL").as_deref() == Some("1") {
        return None;
    }

    let mut parsed = parse_glab_args(&argv[1..], cwd, vars, temp)?;

    let env_host = match env_lookup(vars, temp, "GITLAB_HOST").filter(|s| !s.is_empty()) {
        Some(h) => Some(host_name(&h)?),
        None => None,
    };
    let host = match parsed.host_override.take().filter(|s| !s.is_empty()) {
        Some(h) => host_name(&h)?,
        None => env_host.clone().unwrap_or_else(|| "gitlab.com".to_string()),
    };
    let cfg_dir = resolve_config_dir(vars, temp).map(|d| absolute_in(cwd, &d));
    // glab talks only to a known host. With `GITLAB_HOST` set, only that
    // host; otherwise gitlab.com or a host in its config. Leave any other
    // host to glab, which refuses it.
    let known = match &env_host {
        Some(e) => *e == host,
        None => {
            host == "gitlab.com"
                || cfg_dir
                    .as_deref()
                    .is_some_and(|d| config_lists_host(Path::new(d), &host))
        }
    };
    if !known {
        return None;
    }

    let token = env_lookup(vars, temp, "GITLAB_TOKEN")
        .filter(|s| !s.is_empty())
        .or_else(|| env_lookup(vars, temp, "GLAB_TOKEN").filter(|s| !s.is_empty()))
        .unwrap_or_default();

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
            "glab_write_v2"
        } else {
            "glab_read_v2"
        }
    };
    parsed.fields.push(("op".into(), Json::Str(op.into())));
    parsed.fields.push(("host".into(), Json::Str(host)));
    if !token.is_empty() {
        parsed.fields.push(("token".into(), Json::Str(token)));
    } else if let Some(original) = original {
        parsed
            .fields
            .push(("program".into(), Json::Str(absolute_in(cwd, original))));
    }
    if let Some(cfg_dir) = cfg_dir {
        parsed
            .fields
            .push(("config_dir".into(), Json::Str(cfg_dir)));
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
        if exec::logical_op(req.get_str("op").unwrap_or("")) == "glab_write" {
            daemon::handle_glab_write(req, client, &cache)
        } else {
            daemon::handle_glab_read(req, client, &cache)
        }
    }))
}

#[cfg(not(target_os = "macos"))]
fn local(_req: &Json) -> Option<Json> {
    None
}

fn resolve_config_dir(vars: &HashMap<String, Var>, temp: &[(String, String)]) -> Option<String> {
    if let Some(d) = env_lookup(vars, temp, "GLAB_CONFIG_DIR").filter(|s| !s.is_empty()) {
        return Some(d);
    }
    if let Some(xdg) = env_lookup(vars, temp, "XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
        return Some(
            PathBuf::from(xdg)
                .join("glab-cli")
                .to_string_lossy()
                .into_owned(),
        );
    }
    let home = env_lookup(vars, temp, "HOME").filter(|s| !s.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("glab-cli")
            .to_string_lossy()
            .into_owned(),
    )
}

fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let no_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    no_scheme.split('/').next().unwrap_or("").trim().to_string()
}

/// Whether `hosts:` in `<dir>/config.yml` has an entry for `host`.
fn config_lists_host(dir: &Path, host: &str) -> bool {
    let Ok(content) = std::fs::read_to_string(dir.join("config.yml")) else {
        return false;
    };
    let mut hosts_indent: Option<usize> = None;
    let mut key_indent: Option<usize> = None;
    for line in content.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        let Some(hi) = hosts_indent else {
            if t == "hosts:" {
                hosts_indent = Some(indent);
            }
            continue;
        };
        if indent <= hi {
            break;
        }
        if *key_indent.get_or_insert(indent) == indent {
            let key = t
                .strip_suffix(':')
                .unwrap_or("")
                .trim()
                .trim_matches(['"', '\'']);
            if key.eq_ignore_ascii_case(host) {
                return true;
            }
        }
    }
    false
}

/// A host name from `GITLAB_HOST` or `--hostname`, lower case. `None` when it
/// is not a plain host name.
fn host_name(raw: &str) -> Option<String> {
    let h = normalize_host(raw).to_ascii_lowercase();
    let h = h.trim_end_matches('.');
    (!h.is_empty() && !h.contains(['@', '?', '#', ' ', '\t', '\\'])).then(|| h.to_string())
}

/// A config directory as the caller's tools see it: relative to its cwd.
fn absolute_in(cwd: &str, dir: &str) -> String {
    if Path::new(dir).is_absolute() {
        dir.to_string()
    } else {
        Path::new(cwd).join(dir).to_string_lossy().into_owned()
    }
}

fn read_file_arg(path: &str, cwd: &str) -> Option<String> {
    if path.is_empty() || path == "-" {
        return None;
    }
    let full = if Path::new(path).is_absolute() {
        PathBuf::from(path)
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

// ---------------------------------------------------------------------------
// Host & Project Path Resolution (including GitLab nested subgroups)
// ---------------------------------------------------------------------------

struct RepoRef {
    host: Option<String>,
    path: String,
}

fn clean_project_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(".git").trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() >= 2 && parts.iter().all(|p| !p.is_empty()) {
        Some(parts.join("/"))
    } else {
        None
    }
}

fn parse_repo_spec(raw: &str) -> Option<RepoRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("ssh://")
        || trimmed.starts_with("git@")
    {
        return parse_git_remote_url_with_host(trimmed);
    }
    let clean = trimmed.trim_end_matches(".git").trim_matches('/');
    let parts: Vec<&str> = clean.split('/').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    if parts.len() >= 3 && (parts[0].contains('.') || parts[0].contains(':')) {
        let host = parts[0].to_string();
        let path = parts[1..].join("/");
        Some(RepoRef {
            host: Some(host),
            path,
        })
    } else {
        Some(RepoRef {
            host: None,
            path: parts.join("/"),
        })
    }
}

fn parse_git_remote_url_with_host(url: &str) -> Option<RepoRef> {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("git@") {
        let (host, path_raw) = rest.split_once(':')?;
        let path = clean_project_path(path_raw)?;
        let host = host.trim();
        return Some(RepoRef {
            host: (!host.is_empty()).then(|| host.to_string()),
            path,
        });
    }
    if let Some(idx) = url.find("://") {
        let after = &url[idx + 3..];
        let (host_part, path_raw) = after.split_once('/')?;
        // Strip any user[:pass]@ prefix from host so credentials never leak into host
        let host_clean = host_part
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(host_part)
            .trim();
        let path = clean_project_path(path_raw)?;
        return Some(RepoRef {
            host: (!host_clean.is_empty()).then(|| host_clean.to_string()),
            path,
        });
    }
    None
}

fn resolve_repo_with_host(
    explicit: Option<&str>,
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<RepoRef> {
    if let Some(r) = explicit {
        return parse_repo_spec(r);
    }
    if let Some(r) = env_lookup(vars, temp, "GITLAB_REPO")
        .filter(|s| !s.is_empty())
        .or_else(|| env_lookup(vars, temp, "GLAB_REPO").filter(|s| !s.is_empty()))
    {
        return parse_repo_spec(&r);
    }
    detect_repo_from_git(Path::new(cwd))
}

fn detect_repo_from_git(start: &Path) -> Option<RepoRef> {
    let mut cur = start.to_path_buf();
    for _ in 0..16 {
        let dot_git = cur.join(".git");
        let cfg_path = if dot_git.is_dir() {
            dot_git.join("config")
        } else if dot_git.is_file() {
            let txt = std::fs::read_to_string(&dot_git).ok()?;
            let gitdir = txt.trim().strip_prefix("gitdir:")?.trim();
            let resolved = if Path::new(gitdir).is_absolute() {
                PathBuf::from(gitdir)
            } else {
                cur.join(gitdir)
            };
            let commondir_file = resolved.join("commondir");
            if let Ok(cd) = std::fs::read_to_string(&commondir_file) {
                let cd = cd.trim();
                let base = if Path::new(cd).is_absolute() {
                    PathBuf::from(cd)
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
                    return parse_git_remote_url_with_host(url);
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
                PathBuf::from(gitdir)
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
