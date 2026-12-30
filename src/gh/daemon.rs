//! daemon 端的共用部分：憑證、HTTP 與回覆。請求的執行在各指令群組的檔案。

use crate::curl_ffi::{same_origin, CurlClient, HttpResponse};
use crate::ipc::{self, Json};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::Mutex;

pub(in crate::gh) fn resolve_api_context(
    req: &Json,
    token_cache: &Mutex<HashMap<String, String>>,
) -> Option<(String, String, Option<String>)> {
    let host = req.get_str("host").unwrap_or("github.com").to_string();
    let custom_base = std::env::var("RUSH_GH_API_BASE")
        .ok()
        .filter(|s| !s.is_empty());

    let api_base = match &custom_base {
        Some(b) => b.trim_end_matches('/').to_string(),
        None => {
            if host == "github.com" {
                "https://api.github.com".to_string()
            } else {
                format!("https://{host}/api/v3")
            }
        }
    };

    // Auth (D5): caller token -> in-memory cache -> `gh auth token --hostname <host>`
    // run with the caller's gh config dir.
    let token = if let Some(t) = req.get_str("token").filter(|s| !s.is_empty()) {
        Some(t.to_string())
    } else {
        req.get_str("config_dir")
            .filter(|s| std::path::Path::new(s).is_absolute())
            .zip(crate::forge::original::login_program(req, "gh"))
            .and_then(|(dir, program)| resolve_cached_token(&host, dir, &program, token_cache))
    };

    // If no token and talking to real GitHub, fall back to real `gh`
    if token.is_none() && custom_base.is_none() {
        return None;
    }

    Some((host, api_base, token))
}

pub fn handle_gh_read(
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
    let jq = req.get_str("jq");
    if req.get_str("op") == Some("gh_read_jq")
        && (!matches!(
            req.get("jq_output_version"),
            Some(Json::Int(1..=super::JQ_OUTPUT_VERSION))
        ) || !matches!(
            kind,
            "api"
                | "api_graphql"
                | "issue_view"
                | "issue_list"
                | "pr_view"
                | "pr_list"
                | "pr_checks"
        ) || !jq.is_some_and(crate::jq::is_supported_filter))
    {
        return fallback_json();
    }
    if req.get_str("op") == Some("gh_read_v3") && (kind != "api" || jq.is_none()) {
        return ok_result(1, String::new(), "rush: invalid API jq request\n".into());
    }
    if matches!(kind, "api" | "api_graphql")
        && req.get("jq").is_some()
        && (jq.is_none()
            || req.get_bool("silent") == Some(true)
            || req.get_bool("include") == Some(true))
    {
        // A terminal rejection also prevents an old client running its old
        // implementation locally after receiving a fallback.
        return ok_result(
            1,
            String::new(),
            "rush: conflicting or invalid API jq options\n".into(),
        );
    }
    let Some((_host, api_base, token)) = resolve_api_context(req, token_cache) else {
        return no_login();
    };

    let res = super::GROUPS
        .iter()
        .find_map(|g| (g.read)(kind, req, &api_base, token.as_deref(), client))
        .unwrap_or_else(fallback_json);

    // API filters evaluate the original HTTP document in their handlers.
    // Typed reads evaluate the projected JSON without sanitizing it again.
    if matches!(kind, "api" | "api_graphql") {
        return res;
    }
    if let Some(jq_expr) = jq {
        if kind == "pr_diff" {
            return fallback_json();
        }
        if res.get_bool("fallback") != Some(true) && res.get_i64("exit_code") == Some(0) {
            let stdout = res.get_str("stdout").unwrap_or("");
            let stderr = res.get_str("stderr").unwrap_or("");
            return match crate::jq::eval_gh_jq_str(jq_expr, stdout.as_bytes()) {
                Some(Ok(out_bytes)) => ok_result(
                    0,
                    String::from_utf8_lossy(&out_bytes).into_owned(),
                    stderr.to_string(),
                ),
                Some(Err(err_msg)) => ok_result(1, String::new(), format!("{err_msg}\n")),
                None => fallback_json(),
            };
        }
    }
    res
}

pub fn handle_gh_write(
    req: &Json,
    client: &mut CurlClient,
    token_cache: &Mutex<HashMap<String, String>>,
) -> Json {
    let kind = req.get_str("kind").unwrap_or("");
    let Some((_host, api_base, token)) = resolve_api_context(req, token_cache) else {
        return no_login();
    };

    client.begin_write();
    let res = super::GROUPS
        .iter()
        .find_map(|g| (g.write)(kind, req, &api_base, token.as_deref(), client))
        .unwrap_or_else(fallback_json);
    let may_have_written = client.end_write();
    crate::forge::exec::mark_write_fallback(
        warn_if_applied(res, may_have_written),
        may_have_written,
    )
}

/// Entries kept by the stored-token cache, and how long one is used.
pub(in crate::gh) const TOKEN_CACHE_MAX: usize = 32;

pub(in crate::gh) const TOKEN_CACHE_TTL_SECS: u64 = 600;

/// Modification time of a file in nanoseconds, `None` when it is missing.
pub(crate) fn file_stamp(path: &std::path::Path) -> Option<u128> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Cache values are `<fetched at, epoch seconds>\n<token>`.
pub(crate) fn cache_get(
    cache: &Mutex<HashMap<String, String>>,
    key: &str,
    now: u64,
) -> Option<String> {
    let guard = cache.lock().ok()?;
    let (at, tok) = guard.get(key)?.split_once('\n')?;
    let at: u64 = at.parse().ok()?;
    (now < at.saturating_add(TOKEN_CACHE_TTL_SECS)).then(|| tok.to_string())
}

pub(crate) fn cache_put(cache: &Mutex<HashMap<String, String>>, key: &str, tok: &str, now: u64) {
    let Ok(mut guard) = cache.lock() else { return };
    if guard.len() >= TOKEN_CACHE_MAX && !guard.contains_key(key) {
        guard.retain(|_, v| {
            v.split_once('\n')
                .and_then(|(at, _)| at.parse::<u64>().ok())
                .is_some_and(|at| now < at.saturating_add(TOKEN_CACHE_TTL_SECS))
        });
        if guard.len() >= TOKEN_CACHE_MAX {
            guard.clear();
        }
    }
    guard.insert(key.to_string(), format!("{now}\n{tok}"));
}

/// The reply when there is no login. The caller counts only this fixed reason.
pub(crate) fn no_login() -> Json {
    let mut reply = fallback_json();
    if let Json::Object(fields) = &mut reply {
        fields.push(("reason".into(), Json::Str("login".into())));
    }
    reply
}

/// The token `gh auth token` gives the caller: its config dir, none of
/// the daemon's token variables. `gh auth login` / `switch` rewrite
/// `hosts.yml`, so its modification time is part of the cache key.
pub(in crate::gh) fn resolve_cached_token(
    host: &str,
    config_dir: &str,
    program: &str,
    cache: &Mutex<HashMap<String, String>>,
) -> Option<String> {
    // No hosts.yml: nothing tells a new login from the old one, so the
    // token is not cached.
    let key = file_stamp(&std::path::Path::new(config_dir).join("hosts.yml"))
        .map(|stamp| format!("{config_dir}\0{host}\0{program}\0{stamp}"));
    let now = now_secs();
    if let Some(t) = key.as_deref().and_then(|k| cache_get(cache, k, now)) {
        return Some(t);
    }
    let out = Command::new(&*crate::raw::os(program))
        .args(["auth", "token", "--hostname", host])
        .env("GH_CONFIG_DIR", config_dir)
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_ENTERPRISE_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN")
        .env_remove("GH_HOST")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let tok = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if tok.is_empty() || tok.contains('\n') {
        return None;
    }
    if let Some(k) = key {
        cache_put(cache, &k, &tok, now);
    }
    Some(tok)
}

pub(in crate::gh) fn has_header(headers: &[String], name: &str) -> bool {
    headers.iter().any(|h| {
        h.split_once(':')
            .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
    })
}

pub(in crate::gh) fn base_headers(
    token: Option<&str>,
    accept: &str,
    extra: &[String],
) -> Vec<String> {
    let mut h = Vec::with_capacity(extra.len() + 3);
    if !has_header(extra, "accept") {
        h.push(format!("Accept: {accept}"));
    }
    if !has_header(extra, "x-github-api-version") {
        h.push("X-GitHub-Api-Version: 2022-11-28".to_string());
    }
    if let Some(t) = token {
        if !has_header(extra, "authorization") {
            h.push(format!("Authorization: Bearer {t}"));
        }
    }
    for e in extra {
        h.push(e.clone());
    }
    h
}

pub(in crate::gh) fn base_write_headers(token: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut h = base_headers(token, "application/vnd.github+json", extra);
    if !has_header(extra, "content-type") {
        h.push("Content-Type: application/json".to_string());
    }
    h
}

pub(in crate::gh) fn collect_str_array(req: &Json, key: &str) -> Vec<String> {
    req.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

pub(in crate::gh) fn pct_encode_ref(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(in crate::gh) fn format_api_output(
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

pub(in crate::gh) fn build_graphql_body(req: &Json, query: &str) -> String {
    if let Some(raw) = req.get_str("raw_body") {
        return raw.to_string();
    }
    let mut payload = vec![("query".into(), Json::Str(query.to_string()))];
    if let Some(op_name) = req.get_str("operation_name") {
        payload.push(("operationName".into(), Json::Str(op_name.to_string())));
    }
    if let Some(vars) = req.get("variables") {
        if matches!(vars, Json::Object(entries) if !entries.is_empty()) {
            payload.push(("variables".into(), vars.clone()));
        }
    }
    Json::Object(payload).to_json_string()
}

/// A failed request. A write turned away by a redirect to another host
/// was not sent; when nothing else was written yet, real gh runs it.
pub(in crate::gh) fn send_err(e: String, nothing_written: bool) -> Json {
    if nothing_written && e == crate::curl_ffi::WRITE_NOT_SENT {
        return fallback_json();
    }
    ok_result(1, String::new(), format!("gh: {e}\n"))
}

/// A failed command whose write may have taken effect says so.
pub(in crate::gh) fn warn_if_applied(mut res: Json, may_have_written: bool) -> Json {
    if may_have_written && res.get_i64("exit_code").is_some_and(|code| code != 0) {
        if let Some(stderr) = res.get_str_mut("stderr") {
            stderr.push_str(ipc::WRITE_MAY_HAVE_HAPPENED);
        }
    }
    res
}

pub(in crate::gh) fn fallback_json() -> Json {
    Json::Object(vec![
        ("ok".into(), Json::Bool(true)),
        ("fallback".into(), Json::Bool(true)),
    ])
}

pub(in crate::gh) fn ok_result(exit_code: i32, stdout: String, stderr: String) -> Json {
    Json::Object(vec![
        ("ok".into(), Json::Bool(true)),
        ("fallback".into(), Json::Bool(false)),
        ("exit_code".into(), Json::Int(exit_code as i64)),
        ("stdout".into(), Json::Str(stdout)),
        ("stderr".into(), Json::Str(ipc::redact_secrets(&stderr))),
    ])
}

pub(in crate::gh) fn http_error_result(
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
        .and_then(|j| j.get_str("message").map(|s| s.to_string()))
        .unwrap_or_else(|| format!("HTTP {status}"));
    let mut err = format!("gh: {msg} (HTTP {status})");
    if let Some(ra) = retry_after {
        err.push_str(&format!(" retry-after={ra}"));
    }
    err.push('\n');
    ok_result(1, String::new(), err)
}

/// The request URL for an endpoint. An absolute URL is used only on the
/// API origin; elsewhere gh picks the credential (usually none).
pub(in crate::gh) fn api_url(api_base: &str, ep: &str) -> Option<String> {
    if ep.starts_with("http://") || ep.starts_with("https://") {
        return same_origin(ep, api_base).then(|| ep.to_string());
    }
    Some(format!("{}/{}", api_base, ep.trim_start_matches('/')))
}

/// Pages one `gh api --paginate` reads before real gh takes over.
pub(in crate::gh) const MAX_API_PAGES: usize = 50;

/// Pages of 100 one list reads before real gh takes over.
pub(in crate::gh) const MAX_LIST_PAGES: usize = 20;

/// Only a gh jq read needs the original wire decoding and strict JSON
/// validation. Malformed input after HTTP is a terminal failure.
pub(in crate::gh) fn read_json(body: &[u8], jq: bool) -> Result<Json, Json> {
    if jq {
        Json::parse_gh_jq_input(body).map_err(|_| {
            ok_result(
                1,
                String::new(),
                "rush: invalid JSON in gh jq response\n".into(),
            )
        })
    } else {
        Json::parse(&String::from_utf8_lossy(body)).map_err(|_| fallback_json())
    }
}

/// Give `page` the body of each page from `url` until it returns true or
/// no next page is left. `Err` is the reply to send instead of the items:
/// the failure of a request, or the fallback when the pages cannot all be
/// read here.
pub(in crate::gh) fn each_page(
    client: &mut CurlClient,
    mut url: String,
    hdrs: &[String],
    api_base: &str,
    jq: bool,
    mut page: impl FnMut(&Json) -> Result<bool, Json>,
) -> Result<(), Json> {
    for _ in 0..MAX_LIST_PAGES {
        let resp = client
            .request("GET", &url, hdrs, None)
            .map_err(|e| ok_result(1, String::new(), format!("gh: {e}\n")))?;
        if resp.status >= 400 {
            return Err(http_error_result(resp.status, &resp.body, &resp.headers));
        }
        let json = read_json(&resp.body, jq)?;
        if page(&json)? {
            return Ok(());
        }
        match crate::forge::pagination::next_link(&resp.headers) {
            Ok(None) => return Ok(()),
            Ok(Some(next)) if same_origin(next, api_base) => url = next.to_owned(),
            _ => return Err(fallback_json()),
        }
    }
    Err(fallback_json())
}

/// A write whose reply does not say that it was done.
pub(in crate::gh) fn unconfirmed(status: u16, field: &str) -> Json {
    let err = format!("rush: the write was not confirmed: HTTP {status} without `{field}`\n");
    ok_result(1, String::new(), err)
}

/// The URL of what a write created, from its reply.
pub(in crate::gh) fn created_url(resp: &HttpResponse) -> Json {
    Json::parse(&String::from_utf8_lossy(&resp.body))
        .ok()
        .as_ref()
        .and_then(|j| j.get_str("html_url"))
        .filter(|url| !url.is_empty())
        .map(|url| ok_result(0, format!("{url}\n"), String::new()))
        .unwrap_or_else(|| unconfirmed(resp.status, "html_url"))
}

// ---------------------------------------------------------------------------
// `--json` Field Projection (Matching `gh` Schema)
// ---------------------------------------------------------------------------

pub(in crate::gh) fn split_fields(s: &str) -> Vec<&str> {
    s.split(',')
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .collect()
}

pub(in crate::gh) fn project_user(u: &Json) -> Json {
    let login = u.get_str("login").unwrap_or("").to_string();
    Json::Object(vec![("login".into(), Json::Str(login))])
}

pub(in crate::gh) fn project_labels(raw: &Json) -> Json {
    let arr = raw
        .get("labels")
        .and_then(|v| v.as_array())
        .map(|labels| {
            labels
                .iter()
                .map(|l| {
                    Json::Object(vec![
                        (
                            "name".into(),
                            Json::Str(l.get_str("name").unwrap_or("").into()),
                        ),
                        (
                            "color".into(),
                            Json::Str(l.get_str("color").unwrap_or("").into()),
                        ),
                    ])
                })
                .collect()
        })
        .unwrap_or_default();
    Json::Array(arr)
}

/// gh's `[/+]json(;|$)`.
pub(in crate::gh) fn is_json_content_type(value: &str) -> bool {
    value.match_indices("json").any(|(i, _)| {
        matches!(value[..i].bytes().last(), Some(b'/' | b'+'))
            && matches!(value[i + 4..].bytes().next(), None | Some(b';'))
    })
}

/// The message `gh` reports for a response body (`parseErrorResponse`),
/// `None` for a successful one. Only the top-level `message` and `errors`
/// count; the rest is skipped without building it.
pub(in crate::gh) fn graphql_error(body: &[u8], status: u16) -> Result<Option<String>, String> {
    let (message, errors) = top_level_fields(body)?;
    let message = match message {
        Some(raw) => string_field(&json_value(raw)?)?.unwrap_or_default(),
        None => String::new(),
    };
    let errors = match errors {
        Some(raw) if matches!(raw.first(), Some(b'"' | b'[')) => json_value(raw)?,
        _ => Json::Null,
    };
    if let Some(text) = errors.as_str().filter(|s| !s.is_empty()) {
        return Ok(Some(if message.is_empty() {
            text.to_string()
        } else {
            format!("{text} ({message})")
        }));
    }
    if !message.is_empty() {
        return Ok(Some(format!("{message} (HTTP {status})")));
    }
    let mut lines = Vec::new();
    // gh decodes every object into one value, so an object without a
    // message repeats the one before it.
    let mut last = String::new();
    for item in errors.as_array().unwrap_or_default() {
        match item {
            Json::Object(entries) => {
                for (key, value) in entries {
                    if key.eq_ignore_ascii_case("message") {
                        if let Some(text) = string_field(value)? {
                            last = text;
                        }
                    }
                }
                lines.push(last.clone());
            }
            Json::Str(text) => lines.push(text.clone()),
            _ => {}
        }
    }
    Ok(Some(lines.join("\n")).filter(|s| !s.is_empty()))
}

pub(in crate::gh) fn json_value(raw: &[u8]) -> Result<Json, String> {
    Json::parse(std::str::from_utf8(raw).map_err(|_| "invalid utf-8")?)
}

/// A string, or `None` for `null`, which leaves a Go string as it was.
pub(in crate::gh) fn string_field(value: &Json) -> Result<Option<String>, String> {
    match value {
        Json::Str(s) => Ok(Some(s.clone())),
        Json::Null => Ok(None),
        _ => Err("`message` is not a string".into()),
    }
}

pub(in crate::gh) type RawFields<'a> = (Option<&'a [u8]>, Option<&'a [u8]>);

/// The raw `message` and `errors` values of a JSON object. Keys match
/// without case and the last one wins, as in Go. No depth limit: values
/// are skipped by counting brackets.
pub(in crate::gh) fn top_level_fields(body: &[u8]) -> Result<RawFields<'_>, String> {
    fn skip_ws(b: &[u8], mut i: usize) -> usize {
        while b.get(i).is_some_and(|c| c.is_ascii_whitespace()) {
            i += 1;
        }
        i
    }
    fn string_end(b: &[u8], mut i: usize) -> Option<usize> {
        i += 1;
        loop {
            match b.get(i)? {
                b'"' => return Some(i + 1),
                b'\\' => i += 2,
                _ => i += 1,
            }
        }
    }
    fn value_end(b: &[u8], mut i: usize) -> Option<usize> {
        let start = i;
        let mut depth = 0usize;
        loop {
            match b.get(i)? {
                b'"' => i = string_end(b, i)?,
                b'{' | b'[' => {
                    depth += 1;
                    i += 1;
                    continue;
                }
                b'}' | b']' if depth > 0 => {
                    depth -= 1;
                    i += 1;
                }
                b',' | b'}' | b']' if depth == 0 => return (i > start).then_some(i),
                _ => {
                    i += 1;
                    continue;
                }
            }
            if depth == 0 {
                return Some(i);
            }
        }
    }

    const BAD: &str = "not a JSON object";
    let (mut message, mut errors) = (None, None);
    let mut i = skip_ws(body, 0);
    if body.trim_ascii() == b"null" {
        return Ok((message, errors));
    }
    if body.get(i) != Some(&b'{') {
        return Err(BAD.into());
    }
    i = skip_ws(body, i + 1);
    if body.get(i) != Some(&b'}') {
        loop {
            if body.get(i) != Some(&b'"') {
                return Err(BAD.into());
            }
            let key_end = string_end(body, i).ok_or(BAD)?;
            let key = json_value(&body[i..key_end])?;
            i = skip_ws(body, key_end);
            if body.get(i) != Some(&b':') {
                return Err(BAD.into());
            }
            i = skip_ws(body, i + 1);
            let end = value_end(body, i).ok_or(BAD)?;
            let value = body[i..end].trim_ascii_end();
            match key.as_str() {
                Some(k) if k.eq_ignore_ascii_case("message") => message = Some(value),
                Some(k) if k.eq_ignore_ascii_case("errors") => errors = Some(value),
                _ => {}
            }
            i = skip_ws(body, end);
            match body.get(i) {
                Some(b',') => i = skip_ws(body, i + 1),
                Some(b'}') => break,
                _ => return Err(BAD.into()),
            }
        }
    }
    if skip_ws(body, i + 1) != body.len() {
        return Err(BAD.into());
    }
    Ok((message, errors))
}
