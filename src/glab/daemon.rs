//! daemon 端的共用部分：憑證、HTTP 與回覆。請求的執行在各指令群組的檔案。

use crate::curl_ffi::{same_origin, CurlClient};
use crate::ipc::{self, Json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

pub(in crate::glab) fn resolve_api_context(
    req: &Json,
    token_cache: &Mutex<HashMap<String, String>>,
) -> Option<(String, String, Option<String>)> {
    let host = req.get_str("host").unwrap_or("gitlab.com").to_string();
    let custom_base = std::env::var("RUSH_GLAB_API_BASE")
        .ok()
        .filter(|s| !s.is_empty());

    let api_base = match &custom_base {
        Some(b) => b.trim_end_matches('/').to_string(),
        None => format!("https://{host}/api/v4"),
    };

    // Auth (D5): caller token -> RAM cache -> config.yml -> `glab auth status`
    let token = if let Some(t) = req.get_str("token").filter(|s| !s.is_empty()) {
        Some(t.to_string())
    } else {
        let program = crate::forge::original::login_program(req, "glab");
        resolve_cached_token(
            &host,
            req.get_str("config_dir"),
            program.as_deref(),
            token_cache,
        )
    };

    // If no token and talking to real GitLab, fall back to real `glab`.
    if token.is_none() && custom_base.is_none() {
        return None;
    }

    Some((host, api_base, token))
}

pub fn handle_glab_read(
    req: &Json,
    client: &mut CurlClient,
    token_cache: &Mutex<HashMap<String, String>>,
) -> Json {
    client.begin_read();
    let reply = read(req, client, token_cache);
    crate::forge::exec::mark_read_fallback(reply, client.end_read())
}

fn read(req: &Json, client: &mut CurlClient, token_cache: &Mutex<HashMap<String, String>>) -> Json {
    let kind = req.get_str("kind").unwrap_or("");
    let Some((_host, api_base, token)) = resolve_api_context(req, token_cache) else {
        return crate::gh::no_login();
    };

    super::GROUPS
        .iter()
        .find_map(|g| (g.read)(kind, req, &api_base, token.as_deref(), client))
        .unwrap_or_else(fallback_json)
}

pub fn handle_glab_write(
    req: &Json,
    client: &mut CurlClient,
    token_cache: &Mutex<HashMap<String, String>>,
) -> Json {
    let kind = req.get_str("kind").unwrap_or("");
    let Some((_host, api_base, token)) = resolve_api_context(req, token_cache) else {
        return crate::gh::no_login();
    };

    client.begin_write();
    let res = super::GROUPS
        .iter()
        .find_map(|g| (g.write)(kind, req, &api_base, token.as_deref(), client))
        .unwrap_or_else(fallback_json);
    warn_if_applied(res, client.end_write())
}

pub(in crate::glab) fn resolve_cached_token(
    host: &str,
    config_dir: Option<&str>,
    program: Option<&str>,
    cache: &Mutex<HashMap<String, String>>,
) -> Option<String> {
    // Only the caller's own config dir, never the daemon's.
    let config_dir = config_dir.filter(|d| Path::new(d).is_absolute())?;
    let cfg_path = PathBuf::from(config_dir).join("config.yml");
    // `glab auth login` rewrites config.yml, so its modification time is
    // part of the key; same lifetime and size limits as the gh cache.
    let stamp = crate::gh::file_stamp(&cfg_path).map_or("-".to_string(), |n| n.to_string());
    let cache_key = format!("{config_dir}\0{host}\0{}\0{stamp}", program.unwrap_or(""));
    let now = crate::gh::now_secs();
    if let Some(t) = crate::gh::cache_get(cache, &cache_key, now) {
        return Some(t);
    }
    let tok = read_token_from_config_yml(&cfg_path, host)
        .or_else(|| fetch_token_via_glab_auth_status(program?, host, config_dir))
        .filter(|t| !t.contains('\n'))?;
    crate::gh::cache_put(cache, &cache_key, &tok, now);
    Some(tok)
}

/// Minimal indentation-aware parser for `glab-cli/config.yml`:
/// ```yaml
/// hosts:
///     gitlab.com:
///         token: glpat-xxxx
/// ```
pub(in crate::glab) fn read_token_from_config_yml(
    path: &Path,
    target_host: &str,
) -> Option<String> {
    let content = std::fs::read_to_string(path).ok()?;
    let mut in_hosts = false;
    let mut hosts_indent: usize = 0;
    let mut host_indent: Option<usize> = None;
    let mut in_target_host = false;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches([' ', '\t']).len();
        if !in_hosts {
            if trimmed == "hosts:" {
                in_hosts = true;
                hosts_indent = indent;
            }
            continue;
        }
        if indent <= hosts_indent {
            break;
        }
        if host_indent.is_none() || Some(indent) == host_indent {
            host_indent = Some(indent);
            let host_key = trimmed
                .strip_suffix(':')
                .unwrap_or("")
                .trim()
                .trim_matches(['"', '\'']);
            in_target_host = host_key.eq_ignore_ascii_case(target_host);
            continue;
        }
        if in_target_host && host_indent.is_some_and(|hi| indent > hi) {
            if let Some((k, v)) = trimmed.split_once(':') {
                if k.trim() == "token" {
                    let val = unquote_yaml_scalar(v);
                    if !val.is_empty() {
                        return Some(val);
                    }
                }
            }
        }
    }
    None
}

pub(in crate::glab) fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        return s[1..s.len() - 1].to_string();
    }
    // Strip trailing inline comment if unquoted
    let no_comment = s.split(" #").next().unwrap_or(s).trim();
    no_comment.to_string()
}

pub(in crate::glab) fn fetch_token_via_glab_auth_status(
    program: &str,
    host: &str,
    config_dir: &str,
) -> Option<String> {
    let mut cmd = Command::new(&*crate::raw::os(program));
    cmd.args(["auth", "status", "--hostname", host, "--show-token"])
        .stdin(Stdio::null())
        .env("GLAB_CONFIG_DIR", config_dir);
    // The daemon's own token variables would override the caller's login.
    for v in [
        "GITLAB_TOKEN",
        "GLAB_TOKEN",
        "GITLAB_ACCESS_TOKEN",
        "OAUTH_TOKEN",
        "GITLAB_HOST",
    ] {
        cmd.env_remove(v);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    for bytes in [&out.stdout, &out.stderr] {
        let txt = String::from_utf8_lossy(bytes);
        for line in txt.lines() {
            if let Some(idx) = line.find("Token:") {
                let tok = line[idx + "Token:".len()..].trim();
                if !tok.is_empty() && !tok.chars().all(|c| c == '*') {
                    return Some(tok.to_string());
                }
            }
        }
    }
    None
}

pub(in crate::glab) fn has_header(headers: &[String], name: &str) -> bool {
    headers.iter().any(|h| {
        h.split_once(':')
            .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
    })
}

pub(in crate::glab) fn base_headers(token: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut h = Vec::with_capacity(extra.len() + 2);
    if !has_header(extra, "accept") {
        h.push("Accept: application/json".to_string());
    }
    if let Some(t) = token {
        if !has_header(extra, "private-token") && !has_header(extra, "authorization") {
            h.push(format!("PRIVATE-TOKEN: {t}"));
        }
    }
    for e in extra {
        h.push(e.clone());
    }
    h
}

pub(in crate::glab) fn base_write_headers(token: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut h = base_headers(token, extra);
    if !has_header(extra, "content-type") {
        h.push("Content-Type: application/json".to_string());
    }
    h
}

pub(in crate::glab) fn collect_str_array(req: &Json, key: &str) -> Vec<String> {
    req.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// A failed request. A write turned away by a redirect to another host
/// was not sent; real glab runs it.
pub(in crate::glab) fn send_err(e: String, nothing_written: bool) -> Json {
    if nothing_written && e == crate::curl_ffi::WRITE_NOT_SENT {
        return fallback_json();
    }
    ok_result(1, String::new(), format!("glab: {e}\n"))
}

/// A failed command whose write may have taken effect says so.
pub(in crate::glab) fn warn_if_applied(mut res: Json, may_have_written: bool) -> Json {
    if may_have_written && res.get_i64("exit_code").is_some_and(|code| code != 0) {
        if let Some(stderr) = res.get_str_mut("stderr") {
            stderr.push_str(ipc::WRITE_MAY_HAVE_HAPPENED);
        }
    }
    res
}

pub(in crate::glab) fn fallback_json() -> Json {
    Json::Object(vec![
        ("ok".into(), Json::Bool(true)),
        ("fallback".into(), Json::Bool(true)),
    ])
}

pub(in crate::glab) fn ok_result(exit_code: i32, stdout: String, stderr: String) -> Json {
    Json::Object(vec![
        ("ok".into(), Json::Bool(true)),
        ("fallback".into(), Json::Bool(false)),
        ("exit_code".into(), Json::Int(exit_code as i64)),
        ("stdout".into(), Json::Str(stdout)),
        ("stderr".into(), Json::Str(ipc::redact_secrets(&stderr))),
    ])
}

pub(in crate::glab) fn http_error_result(
    status: u16,
    body: &[u8],
    headers: &[(String, String)],
) -> Json {
    let retry_after = headers
        .iter()
        .find(|(k, _)| k == "retry-after")
        .map(|(_, v)| v.as_str());
    let msg = Json::parse(&String::from_utf8_lossy(body))
        .ok()
        .and_then(|j| {
            j.get_str("message")
                .map(|s| s.to_string())
                .or_else(|| j.get_str("error").map(|s| s.to_string()))
                .or_else(|| j.get("message").map(|m| m.to_json_string()))
        })
        .unwrap_or_else(|| format!("HTTP {status}"));
    let mut err = format!("glab: {msg} (HTTP {status})");
    if let Some(ra) = retry_after {
        err.push_str(&format!(" retry-after={ra}"));
    }
    err.push('\n');
    ok_result(1, String::new(), err)
}

pub(in crate::glab) fn format_api_output(
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
    include: bool,
    silent: bool,
) -> String {
    let mut out = String::new();
    if include {
        out.push_str(&format!("HTTP/1.1 {status}\n"));
        for (k, v) in headers {
            out.push_str(&format!("{k}: {v}\n"));
        }
        out.push('\n');
    }
    if !silent {
        out.push_str(&String::from_utf8_lossy(body));
    }
    out
}

/// The request URL for an endpoint. An absolute URL is used only on the
/// API origin; elsewhere glab picks the credential.
pub(in crate::glab) fn build_api_url(api_base: &str, ep: &str) -> Option<String> {
    if ep.starts_with("http://") || ep.starts_with("https://") {
        return same_origin(ep, api_base).then(|| ep.to_string());
    }
    let mut trimmed = ep.trim_start_matches('/');
    if api_base.ends_with("/api/v4") {
        if let Some(rest) = trimmed.strip_prefix("api/v4/") {
            trimmed = rest;
        }
    }
    Some(format!("{api_base}/{trimmed}"))
}

pub(in crate::glab) fn extract_next_link(headers: &[(String, String)]) -> Option<String> {
    for (k, v) in headers {
        if k == "link" {
            for part in v.split(',') {
                if part.contains("rel=\"next\"") {
                    let s = part.trim();
                    if let (Some(lt), Some(gt)) = (s.find('<'), s.find('>')) {
                        if gt > lt + 1 {
                            return Some(s[lt + 1..gt].to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

pub(in crate::glab) fn extract_x_next_page(headers: &[(String, String)]) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k == "x-next-page")
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) && v != "0")
}

pub(in crate::glab) fn set_query_param(url: &str, key: &str, value: &str) -> String {
    if let Some((base, query)) = url.split_once('?') {
        let mut parts: Vec<String> = Vec::new();
        let mut replaced = false;
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let k = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
            if k == key {
                if !replaced {
                    parts.push(format!("{key}={value}"));
                    replaced = true;
                }
            } else {
                parts.push(pair.to_string());
            }
        }
        if !replaced {
            parts.push(format!("{key}={value}"));
        }
        format!("{base}?{}", parts.join("&"))
    } else {
        format!("{url}?{key}={value}")
    }
}

// -----------------------------------------------------------------------
// Read Executors
// -----------------------------------------------------------------------

/// Pages one `glab api --paginate` reads before real glab takes over.
pub(in crate::glab) const MAX_API_PAGES: usize = 50;

pub(in crate::glab) fn json_body_with_newline(body: &[u8]) -> String {
    let mut s = String::from_utf8_lossy(body).into_owned();
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

pub(in crate::glab) fn join_json_str_array(val: Option<&Json>) -> String {
    val.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

pub(in crate::glab) fn join_usernames(val: Option<&Json>) -> String {
    val.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get_str("username"))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}
