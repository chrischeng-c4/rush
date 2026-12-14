//! Accelerated `gh` read subset (Issues 012 & 013).
//!
//! Client side (`try_run_gh_via_daemon`) validates the command against the
//! proven non-TTY read subset and forwards it over `rpc.sock` to `rush --daemon`.
//! Daemon side (`handle_gh_read`) executes the request over a persistent
//! `dlopen` `libcurl` HTTP/2 connection pool (`CurlClient`).
//!
//! Any unrecognized flag, TTY stdout, write method, GraphQL mutation, or
//! `--jq`/`--template` falls back transparently to real `gh`.

use std::path::Path;

use crate::ipc::{self, Json};
use crate::sys;

pub struct GhExecResult {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

// ---------------------------------------------------------------------------
// Client-side Parsing & Dispatch
// ---------------------------------------------------------------------------

fn env_lookup(temp: &[(String, String)], key: &str) -> Option<String> {
    if let Some((_, v)) = temp.iter().rev().find(|(k, _)| k == key) {
        return Some(v.clone());
    }
    std::env::var(key).ok()
}

/// Attempt to run a proven read-only `gh` command via `rush --daemon`.
/// Returns `None` to fall back transparently to real `gh`.
pub fn try_run_gh_via_daemon(
    argv: &[String],
    cwd: &str,
    temp: &[(String, String)],
) -> Option<GhExecResult> {
    if argv.is_empty() {
        return None;
    }
    let prog = argv[0].rsplit('/').next().unwrap_or("");
    if prog != "gh" {
        return None;
    }
    // Non-TTY stdout only; TTY formatting/colors stay with real `gh`.
    if sys::isatty(1) {
        return None;
    }
    if env_lookup(temp, "RUSH_EXTERNAL").as_deref() == Some("1") {
        return None;
    }

    let mut req_fields = parse_gh_read_args(&argv[1..], cwd, temp)?;

    let host = env_lookup(temp, "GH_HOST")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "github.com".to_string());
    let token = env_lookup(temp, "GH_TOKEN")
        .filter(|s| !s.is_empty())
        .or_else(|| env_lookup(temp, "GITHUB_TOKEN").filter(|s| !s.is_empty()))
        .unwrap_or_default();

    req_fields.push(("op".into(), Json::Str("gh_read".into())));
    req_fields.push(("host".into(), Json::Str(host)));
    if !token.is_empty() {
        req_fields.push(("token".into(), Json::Str(token)));
    }

    let req = Json::Object(req_fields);
    let dir = ipc::daemon_dir(None);
    let resp = ipc::rpc_call(&dir, &req, 35_000).ok()?;

    if resp.get_bool("ok") != Some(true) || resp.get_bool("fallback") == Some(true) {
        return None;
    }

    let status = resp.get_i64("exit_code").unwrap_or(1) as i32;
    let stdout = resp.get_str("stdout").unwrap_or("").as_bytes().to_vec();
    let stderr = resp.get_str("stderr").unwrap_or("").as_bytes().to_vec();
    Some(GhExecResult {
        status,
        stdout,
        stderr,
    })
}

/// Parse `gh` arguments (excluding argv[0]) into an RPC request field list,
/// or return `None` to fall back to real `gh`.
fn parse_gh_read_args(
    args: &[String],
    cwd: &str,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    if args.is_empty() {
        return None;
    }
    // Reject global --template / --web anywhere upfront; `--jq`/`-q` is allowed
    // when the filter is inside the proven `crate::jq` subset.
    for a in args {
        if a == "--template"
            || a.starts_with("--template=")
            || a == "-t"
            || a == "--web"
            || a == "-w"
        {
            return None;
        }
    }

    match args[0].as_str() {
        "api" => parse_gh_api(&args[1..]),
        "issue" => match args.get(1).map(|s| s.as_str()) {
            Some("view") => parse_issue_view(&args[2..], cwd, temp),
            Some("list") => parse_issue_list(&args[2..], cwd, temp),
            _ => None,
        },
        "pr" => match args.get(1).map(|s| s.as_str()) {
            Some("view") => parse_pr_view(&args[2..], cwd, temp),
            Some("list") => parse_pr_list(&args[2..], cwd, temp),
            Some("checks") => parse_pr_checks(&args[2..], cwd, temp),
            Some("diff") => parse_pr_diff(&args[2..], cwd, temp),
            _ => None,
        },
        _ => None,
    }
}

fn parse_gh_api(args: &[String]) -> Option<Vec<(String, Json)>> {
    let mut endpoint: Option<String> = None;
    let mut method: Option<String> = None;
    let mut paginate = false;
    let mut include_headers = false;
    let mut headers: Vec<Json> = Vec::new();
    let mut gql_query: Option<String> = None;
    let mut jq_filter: Option<String> = None;
    let mut has_write_field = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--paginate" => paginate = true,
            "-i" | "--include" => include_headers = true,
            "-q" | "--jq" => {
                i += 1;
                jq_filter = Some(args.get(i)?.clone());
            }
            "-X" | "--method" => {
                i += 1;
                method = Some(args.get(i)?.to_ascii_uppercase());
            }
            "-H" | "--header" => {
                i += 1;
                headers.push(Json::Str(args.get(i)?.clone()));
            }
            "-f" | "-F" | "--raw-field" | "--field" => {
                i += 1;
                let kv = args.get(i)?;
                if let Some(q) = kv.strip_prefix("query=") {
                    gql_query = Some(q.to_string());
                } else {
                    has_write_field = true;
                }
            }
            "--input" => return None,
            s if s.starts_with("--jq=") => {
                jq_filter = Some(s["--jq=".len()..].to_string());
            }
            s if s.starts_with("-q") && s.len() > 2 => {
                jq_filter = Some(s[2..].to_string());
            }
            s if s.starts_with("-X") && s.len() > 2 => {
                method = Some(s[2..].to_ascii_uppercase());
            }
            s if s.starts_with("--method=") => {
                method = Some(s["--method=".len()..].to_ascii_uppercase());
            }
            s if s.starts_with("-H") && s.len() > 2 => {
                headers.push(Json::Str(s[2..].to_string()));
            }
            s if s.starts_with("--header=") => {
                headers.push(Json::Str(s["--header=".len()..].to_string()));
            }
            s if s.starts_with('-') => return None,
            pos => {
                if endpoint.is_some() {
                    return None;
                }
                endpoint = Some(pos.to_string());
            }
        }
        i += 1;
    }

    if let Some(ref jq) = jq_filter {
        if include_headers || !crate::jq::is_supported_filter(jq) {
            return None;
        }
    }

    let ep = endpoint?;
    if ep == "graphql" || ep == "/graphql" {
        // Only allow GraphQL when confirmed read-only query and no extra mutation fields
        if has_write_field {
            return None;
        }
        let q = gql_query?;
        if !is_confirmed_graphql_query(&q) {
            return None;
        }
        if let Some(ref m) = method {
            if m != "POST" {
                return None;
            }
        }
        let mut out = vec![
            ("kind".into(), Json::Str("api_graphql".into())),
            ("query".into(), Json::Str(q)),
            ("headers".into(), Json::Array(headers)),
            ("include".into(), Json::Bool(include_headers)),
        ];
        if let Some(jq) = jq_filter {
            out.push(("jq".into(), Json::Str(jq)));
        }
        return Some(out);
    }

    // Standard REST `gh api`: reject any write fields or non-GET methods
    if has_write_field || gql_query.is_some() {
        return None;
    }
    if let Some(ref m) = method {
        if m != "GET" {
            return None;
        }
    }

    let mut out = vec![
        ("kind".into(), Json::Str("api".into())),
        ("endpoint".into(), Json::Str(ep)),
        ("paginate".into(), Json::Bool(paginate)),
        ("include".into(), Json::Bool(include_headers)),
        ("headers".into(), Json::Array(headers)),
    ];
    if let Some(jq) = jq_filter {
        out.push(("jq".into(), Json::Str(jq)));
    }
    Some(out)
}

/// Confirm that a GraphQL document is a read-only `query` (never `mutation` or `subscription`).
pub fn is_confirmed_graphql_query(q: &str) -> bool {
    let mut s = q;
    loop {
        s = s.trim_start();
        if s.starts_with('#') {
            if let Some(nl) = s.find('\n') {
                s = &s[nl + 1..];
                continue;
            } else {
                return false;
            }
        }
        break;
    }
    if s.starts_with('{') {
        return true;
    }
    if let Some(rest) = s.strip_prefix("query") {
        return rest.is_empty()
            || rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '{' || c == '(');
    }
    false
}

fn parse_issue_view(
    args: &[String],
    cwd: &str,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut num: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut fields: Option<String> = None;
    let mut jq_filter: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "--json" => {
                i += 1;
                fields = Some(args.get(i)?.clone());
            }
            "-q" | "--jq" => {
                i += 1;
                jq_filter = Some(args.get(i)?.clone());
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--json=") => fields = Some(s["--json=".len()..].to_string()),
            s if s.starts_with("--jq=") => jq_filter = Some(s["--jq=".len()..].to_string()),
            s if s.starts_with("-q") && s.len() > 2 => jq_filter = Some(s[2..].to_string()),
            s if s.starts_with('-') => return None,
            pos => {
                if num.is_some() {
                    return None;
                }
                if !pos.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                num = Some(pos.to_string());
            }
        }
        i += 1;
    }
    if let Some(ref jq) = jq_filter {
        if !crate::jq::is_supported_filter(jq) {
            return None;
        }
    }
    let repo = resolve_repo(repo.as_deref(), cwd, temp)?;
    let num = num?;
    let fields = fields?;
    let mut out = vec![
        ("kind".into(), Json::Str("issue_view".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
        ("json_fields".into(), Json::Str(fields)),
    ];
    if let Some(jq) = jq_filter {
        out.push(("jq".into(), Json::Str(jq)));
    }
    Some(out)
}

fn parse_issue_list(
    args: &[String],
    cwd: &str,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut repo: Option<String> = None;
    let mut fields: Option<String> = None;
    let mut jq_filter: Option<String> = None;
    let mut state = "open".to_string();
    let mut limit: i64 = 30;
    let mut label: Option<String> = None;
    let mut assignee: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "--json" => {
                i += 1;
                fields = Some(args.get(i)?.clone());
            }
            "-q" | "--jq" => {
                i += 1;
                jq_filter = Some(args.get(i)?.clone());
            }
            "-s" | "--state" => {
                i += 1;
                state = args.get(i)?.clone();
            }
            "-L" | "--limit" => {
                i += 1;
                limit = args.get(i)?.parse::<i64>().ok()?;
            }
            "-l" | "--label" => {
                i += 1;
                label = Some(args.get(i)?.clone());
            }
            "-a" | "--assignee" => {
                i += 1;
                assignee = Some(args.get(i)?.clone());
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--json=") => fields = Some(s["--json=".len()..].to_string()),
            s if s.starts_with("--jq=") => jq_filter = Some(s["--jq=".len()..].to_string()),
            s if s.starts_with("-q") && s.len() > 2 => jq_filter = Some(s[2..].to_string()),
            s if s.starts_with("--state=") => state = s["--state=".len()..].to_string(),
            s if s.starts_with("--limit=") => {
                limit = s["--limit=".len()..].parse::<i64>().ok()?;
            }
            _ => return None,
        }
        i += 1;
    }
    if let Some(ref jq) = jq_filter {
        if !crate::jq::is_supported_filter(jq) {
            return None;
        }
    }
    let repo = resolve_repo(repo.as_deref(), cwd, temp)?;
    let fields = fields?;
    let mut out = vec![
        ("kind".into(), Json::Str("issue_list".into())),
        ("repo".into(), Json::Str(repo)),
        ("json_fields".into(), Json::Str(fields)),
        ("state".into(), Json::Str(state)),
        ("limit".into(), Json::Int(limit.clamp(1, 100))),
    ];
    if let Some(l) = label {
        out.push(("label".into(), Json::Str(l)));
    }
    if let Some(a) = assignee {
        out.push(("assignee".into(), Json::Str(a)));
    }
    if let Some(jq) = jq_filter {
        out.push(("jq".into(), Json::Str(jq)));
    }
    Some(out)
}

fn parse_pr_view(
    args: &[String],
    cwd: &str,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut num: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut fields: Option<String> = None;
    let mut jq_filter: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "--json" => {
                i += 1;
                fields = Some(args.get(i)?.clone());
            }
            "-q" | "--jq" => {
                i += 1;
                jq_filter = Some(args.get(i)?.clone());
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--json=") => fields = Some(s["--json=".len()..].to_string()),
            s if s.starts_with("--jq=") => jq_filter = Some(s["--jq=".len()..].to_string()),
            s if s.starts_with("-q") && s.len() > 2 => jq_filter = Some(s[2..].to_string()),
            s if s.starts_with('-') => return None,
            pos => {
                if num.is_some() || !pos.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                num = Some(pos.to_string());
            }
        }
        i += 1;
    }
    if let Some(ref jq) = jq_filter {
        if !crate::jq::is_supported_filter(jq) {
            return None;
        }
    }
    let repo = resolve_repo(repo.as_deref(), cwd, temp)?;
    let num = num?;
    let fields = fields?;
    let mut out = vec![
        ("kind".into(), Json::Str("pr_view".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
        ("json_fields".into(), Json::Str(fields)),
    ];
    if let Some(jq) = jq_filter {
        out.push(("jq".into(), Json::Str(jq)));
    }
    Some(out)
}

fn parse_pr_list(
    args: &[String],
    cwd: &str,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut repo: Option<String> = None;
    let mut fields: Option<String> = None;
    let mut jq_filter: Option<String> = None;
    let mut state = "open".to_string();
    let mut limit: i64 = 30;
    let mut base: Option<String> = None;
    let mut head: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "--json" => {
                i += 1;
                fields = Some(args.get(i)?.clone());
            }
            "-q" | "--jq" => {
                i += 1;
                jq_filter = Some(args.get(i)?.clone());
            }
            "-s" | "--state" => {
                i += 1;
                state = args.get(i)?.clone();
            }
            "-L" | "--limit" => {
                i += 1;
                limit = args.get(i)?.parse::<i64>().ok()?;
            }
            "-B" | "--base" => {
                i += 1;
                base = Some(args.get(i)?.clone());
            }
            "-H" | "--head" => {
                i += 1;
                head = Some(args.get(i)?.clone());
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--json=") => fields = Some(s["--json=".len()..].to_string()),
            s if s.starts_with("--jq=") => jq_filter = Some(s["--jq=".len()..].to_string()),
            s if s.starts_with("-q") && s.len() > 2 => jq_filter = Some(s[2..].to_string()),
            s if s.starts_with("--state=") => state = s["--state=".len()..].to_string(),
            s if s.starts_with("--limit=") => {
                limit = s["--limit=".len()..].parse::<i64>().ok()?;
            }
            _ => return None,
        }
        i += 1;
    }
    if let Some(ref jq) = jq_filter {
        if !crate::jq::is_supported_filter(jq) {
            return None;
        }
    }
    let repo = resolve_repo(repo.as_deref(), cwd, temp)?;
    let fields = fields?;
    let mut out = vec![
        ("kind".into(), Json::Str("pr_list".into())),
        ("repo".into(), Json::Str(repo)),
        ("json_fields".into(), Json::Str(fields)),
        ("state".into(), Json::Str(state)),
        ("limit".into(), Json::Int(limit.clamp(1, 100))),
    ];
    if let Some(b) = base {
        out.push(("base".into(), Json::Str(b)));
    }
    if let Some(h) = head {
        out.push(("head".into(), Json::Str(h)));
    }
    if let Some(jq) = jq_filter {
        out.push(("jq".into(), Json::Str(jq)));
    }
    Some(out)
}

fn parse_pr_checks(
    args: &[String],
    cwd: &str,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut num: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut fields: Option<String> = None;
    let mut jq_filter: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "--json" => {
                i += 1;
                fields = Some(args.get(i)?.clone());
            }
            "-q" | "--jq" => {
                i += 1;
                jq_filter = Some(args.get(i)?.clone());
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--json=") => fields = Some(s["--json=".len()..].to_string()),
            s if s.starts_with("--jq=") => jq_filter = Some(s["--jq=".len()..].to_string()),
            s if s.starts_with("-q") && s.len() > 2 => jq_filter = Some(s[2..].to_string()),
            s if s.starts_with('-') => return None,
            pos => {
                if num.is_some() || !pos.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                num = Some(pos.to_string());
            }
        }
        i += 1;
    }
    if let Some(ref jq) = jq_filter {
        if !crate::jq::is_supported_filter(jq) {
            return None;
        }
    }
    let repo = resolve_repo(repo.as_deref(), cwd, temp)?;
    let num = num?;
    let fields = fields?;
    let mut out = vec![
        ("kind".into(), Json::Str("pr_checks".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
        ("json_fields".into(), Json::Str(fields)),
    ];
    if let Some(jq) = jq_filter {
        out.push(("jq".into(), Json::Str(jq)));
    }
    Some(out)
}

fn parse_pr_diff(
    args: &[String],
    cwd: &str,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut num: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with('-') => return None,
            pos => {
                if num.is_some() || !pos.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                num = Some(pos.to_string());
            }
        }
        i += 1;
    }
    let repo = resolve_repo(repo.as_deref(), cwd, temp)?;
    let num = num?;
    Some(vec![
        ("kind".into(), Json::Str("pr_diff".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
    ])
}

/// Resolve `owner/repo` from explicit flag, `GH_REPO`, or `.git/config` origin URL.
fn resolve_repo(explicit: Option<&str>, cwd: &str, temp: &[(String, String)]) -> Option<String> {
    if let Some(r) = explicit {
        return normalize_repo_slug(r);
    }
    if let Some(r) = env_lookup(temp, "GH_REPO") {
        if !r.is_empty() {
            return normalize_repo_slug(&r);
        }
    }
    detect_repo_from_git(Path::new(cwd))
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

fn detect_repo_from_git(start: &Path) -> Option<String> {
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
                    return parse_git_remote_url(url);
                }
            }
        }
        return None;
    }
    None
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

// ---------------------------------------------------------------------------
// Daemon-side Execution (Pooled `libcurl` HTTP/2, macOS daemon only)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub use daemon_side::handle_gh_read;

#[cfg(target_os = "macos")]
mod daemon_side {
    use std::collections::HashMap;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    use super::is_confirmed_graphql_query;
    use crate::curl_ffi::CurlClient;
    use crate::ipc::{self, Json};

    pub fn handle_gh_read(
        req: &Json,
        client: &mut CurlClient,
        token_cache: &Mutex<HashMap<String, String>>,
    ) -> Json {
        let kind = req.get_str("kind").unwrap_or("");
        let host = req.get_str("host").unwrap_or("github.com");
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
        let token = if let Some(t) = req.get_str("token").filter(|s| !s.is_empty()) {
            Some(t.to_string())
        } else {
            resolve_cached_token(host, token_cache)
        };

        // If no token and talking to real GitHub, fall back to real `gh`
        if token.is_none() && custom_base.is_none() {
            return fallback_json();
        }

        let res = match kind {
            "api" => exec_api(req, &api_base, token.as_deref(), client),
            "api_graphql" => exec_api_graphql(req, &api_base, token.as_deref(), client),
            "issue_view" => exec_issue_view(req, &api_base, token.as_deref(), client),
            "issue_list" => exec_issue_list(req, &api_base, token.as_deref(), client),
            "pr_view" => exec_pr_view(req, &api_base, token.as_deref(), client),
            "pr_list" => exec_pr_list(req, &api_base, token.as_deref(), client),
            "pr_checks" => exec_pr_checks(req, &api_base, token.as_deref(), client),
            "pr_diff" => exec_pr_diff(req, &api_base, token.as_deref(), client),
            _ => fallback_json(),
        };

        if let Some(jq_expr) = req.get_str("jq") {
            if kind == "pr_diff" {
                return fallback_json();
            }
            if res.get_bool("fallback") != Some(true) && res.get_i64("exit_code") == Some(0) {
                let stdout = res.get_str("stdout").unwrap_or("");
                let stderr = res.get_str("stderr").unwrap_or("");
                return match crate::jq::eval_jq_str(jq_expr, stdout.as_bytes(), true, true) {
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

    fn resolve_cached_token(host: &str, cache: &Mutex<HashMap<String, String>>) -> Option<String> {
        if let Ok(guard) = cache.lock() {
            if let Some(t) = guard.get(host) {
                return Some(t.clone());
            }
        }
        let out = Command::new("gh")
            .args(["auth", "token", "--hostname", host])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let tok = String::from_utf8(out.stdout).ok()?.trim().to_string();
        if tok.is_empty() {
            return None;
        }
        if let Ok(mut guard) = cache.lock() {
            guard.insert(host.to_string(), tok.clone());
        }
        Some(tok)
    }

    fn base_headers(token: Option<&str>, accept: &str, extra: &[String]) -> Vec<String> {
        let mut h = Vec::with_capacity(extra.len() + 3);
        h.push(format!("Accept: {accept}"));
        h.push("X-GitHub-Api-Version: 2022-11-28".to_string());
        if let Some(t) = token {
            h.push(format!("Authorization: Bearer {t}"));
        }
        for e in extra {
            h.push(e.clone());
        }
        h
    }

    fn fallback_json() -> Json {
        Json::Object(vec![
            ("ok".into(), Json::Bool(true)),
            ("fallback".into(), Json::Bool(true)),
        ])
    }

    fn ok_result(exit_code: i32, stdout: String, stderr: String) -> Json {
        Json::Object(vec![
            ("ok".into(), Json::Bool(true)),
            ("fallback".into(), Json::Bool(false)),
            ("exit_code".into(), Json::Int(exit_code as i64)),
            ("stdout".into(), Json::Str(stdout)),
            ("stderr".into(), Json::Str(ipc::redact_secrets(&stderr))),
        ])
    }

    fn http_error_result(status: u16, body: &[u8], headers: &[(String, String)]) -> Json {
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

    fn extract_next_link(headers: &[(String, String)]) -> Option<String> {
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

    fn exec_api(req: &Json, api_base: &str, token: Option<&str>, client: &mut CurlClient) -> Json {
        let ep = req.get_str("endpoint").unwrap_or("");
        let paginate = req.get_bool("paginate").unwrap_or(false);
        let include = req.get_bool("include").unwrap_or(false);
        let extra: Vec<String> = req
            .get("headers")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let mut url = if ep.starts_with("http://") || ep.starts_with("https://") {
            ep.to_string()
        } else {
            format!("{}/{}", api_base, ep.trim_start_matches('/'))
        };

        let hdrs = base_headers(token, "application/vnd.github+json", &extra);
        let mut combined_out = String::new();

        for _page in 0..50 {
            let resp = match client.request("GET", &url, &hdrs, None) {
                Ok(r) => r,
                Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
            };
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
            if include {
                combined_out.push_str(&format!("HTTP/1.1 {}\n", resp.status));
                for (k, v) in &resp.headers {
                    combined_out.push_str(&format!("{k}: {v}\n"));
                }
                combined_out.push('\n');
            }
            combined_out.push_str(&String::from_utf8_lossy(&resp.body));
            if !paginate {
                break;
            }
            match extract_next_link(&resp.headers) {
                Some(next) => url = next,
                None => break,
            }
        }

        ok_result(0, combined_out, String::new())
    }

    fn exec_api_graphql(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let query = req.get_str("query").unwrap_or("");
        if !is_confirmed_graphql_query(query) {
            return fallback_json();
        }
        let extra: Vec<String> = req
            .get("headers")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let mut hdrs = base_headers(token, "application/vnd.github+json", &extra);
        hdrs.push("Content-Type: application/json".to_string());

        let body =
            Json::Object(vec![("query".into(), Json::Str(query.to_string()))]).to_json_string();
        let url = format!("{api_base}/graphql");
        let resp = match client.request("POST", &url, &hdrs, Some(body.as_bytes())) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        ok_result(
            0,
            String::from_utf8_lossy(&resp.body).into_owned(),
            String::new(),
        )
    }

    fn exec_issue_view(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let num = req.get_str("number").unwrap_or("");
        let fields = split_fields(req.get_str("json_fields").unwrap_or(""));
        let url = format!("{api_base}/repos/{repo}/issues/{num}");
        let hdrs = base_headers(token, "application/vnd.github+json", &[]);
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
            return fallback_json();
        };
        let Some(projected) = project_issue(&raw, &fields) else {
            return fallback_json();
        };
        let mut out = projected.to_json_string();
        out.push('\n');
        ok_result(0, out, String::new())
    }

    fn exec_issue_list(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let fields = split_fields(req.get_str("json_fields").unwrap_or(""));
        let state = req.get_str("state").unwrap_or("open");
        let limit = req.get_u64("limit").unwrap_or(30) as usize;
        let mut url = format!("{api_base}/repos/{repo}/issues?state={state}&per_page={limit}");
        if let Some(l) = req.get_str("label") {
            url.push_str(&format!("&labels={}", pct_encode(l)));
        }
        if let Some(a) = req.get_str("assignee") {
            url.push_str(&format!("&assignee={}", pct_encode(a)));
        }
        let hdrs = base_headers(token, "application/vnd.github+json", &[]);
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
            return fallback_json();
        };
        let Some(arr) = raw.as_array() else {
            return fallback_json();
        };
        let mut items = Vec::new();
        for item in arr {
            // GitHub /issues endpoint also returns PRs; skip items with `pull_request` key
            if item.get("pull_request").is_some() {
                continue;
            }
            let Some(p) = project_issue(item, &fields) else {
                return fallback_json();
            };
            items.push(p);
            if items.len() >= limit {
                break;
            }
        }
        let mut out = Json::Array(items).to_json_string();
        out.push('\n');
        ok_result(0, out, String::new())
    }

    fn exec_pr_view(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let num = req.get_str("number").unwrap_or("");
        let fields = split_fields(req.get_str("json_fields").unwrap_or(""));
        let url = format!("{api_base}/repos/{repo}/pulls/{num}");
        let hdrs = base_headers(token, "application/vnd.github+json", &[]);
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
            return fallback_json();
        };
        let Some(projected) = project_pr(&raw, &fields) else {
            return fallback_json();
        };
        let mut out = projected.to_json_string();
        out.push('\n');
        ok_result(0, out, String::new())
    }

    fn exec_pr_list(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let fields = split_fields(req.get_str("json_fields").unwrap_or(""));
        let state = req.get_str("state").unwrap_or("open");
        let api_state = if state == "merged" { "closed" } else { state };
        let limit = req.get_u64("limit").unwrap_or(30) as usize;
        let mut url = format!("{api_base}/repos/{repo}/pulls?state={api_state}&per_page={limit}");
        if let Some(b) = req.get_str("base") {
            url.push_str(&format!("&base={}", pct_encode(b)));
        }
        if let Some(h) = req.get_str("head") {
            url.push_str(&format!("&head={}", pct_encode(h)));
        }
        let hdrs = base_headers(token, "application/vnd.github+json", &[]);
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
            return fallback_json();
        };
        let Some(arr) = raw.as_array() else {
            return fallback_json();
        };
        let mut items = Vec::new();
        for item in arr {
            if state == "merged"
                && item
                    .get("merged_at")
                    .map(|v| *v == Json::Null)
                    .unwrap_or(true)
            {
                continue;
            }
            let Some(p) = project_pr(item, &fields) else {
                return fallback_json();
            };
            items.push(p);
            if items.len() >= limit {
                break;
            }
        }
        let mut out = Json::Array(items).to_json_string();
        out.push('\n');
        ok_result(0, out, String::new())
    }

    fn exec_pr_checks(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let num = req.get_str("number").unwrap_or("");
        let fields = split_fields(req.get_str("json_fields").unwrap_or(""));
        let hdrs = base_headers(token, "application/vnd.github+json", &[]);

        let pr_url = format!("{api_base}/repos/{repo}/pulls/{num}");
        let pr_resp = match client.request("GET", &pr_url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
        };
        if pr_resp.status >= 400 {
            return http_error_result(pr_resp.status, &pr_resp.body, &pr_resp.headers);
        }
        let Ok(pr_json) = Json::parse(&String::from_utf8_lossy(&pr_resp.body)) else {
            return fallback_json();
        };
        let Some(sha) = pr_json.get("head").and_then(|h| h.get_str("sha")) else {
            return fallback_json();
        };

        let chk_url = format!("{api_base}/repos/{repo}/commits/{sha}/check-runs");
        let chk_resp = match client.request("GET", &chk_url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
        };
        if chk_resp.status >= 400 {
            return http_error_result(chk_resp.status, &chk_resp.body, &chk_resp.headers);
        }
        let Ok(chk_json) = Json::parse(&String::from_utf8_lossy(&chk_resp.body)) else {
            return fallback_json();
        };
        let Some(runs) = chk_json.get("check_runs").and_then(|v| v.as_array()) else {
            return fallback_json();
        };
        let mut items = Vec::new();
        for run in runs {
            let Some(p) = project_check_run(run, &fields) else {
                return fallback_json();
            };
            items.push(p);
        }
        let mut out = Json::Array(items).to_json_string();
        out.push('\n');
        ok_result(0, out, String::new())
    }

    fn exec_pr_diff(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let num = req.get_str("number").unwrap_or("");
        let url = format!("{api_base}/repos/{repo}/pulls/{num}");
        let hdrs = base_headers(token, "application/vnd.github.v3.diff", &[]);
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        ok_result(
            0,
            String::from_utf8_lossy(&resp.body).into_owned(),
            String::new(),
        )
    }

    // ---------------------------------------------------------------------------
    // `--json` Field Projection (Matching `gh` Schema)
    // ---------------------------------------------------------------------------

    fn split_fields(s: &str) -> Vec<&str> {
        s.split(',')
            .map(|x| x.trim())
            .filter(|x| !x.is_empty())
            .collect()
    }

    fn project_user(u: &Json) -> Json {
        let login = u.get_str("login").unwrap_or("").to_string();
        Json::Object(vec![("login".into(), Json::Str(login))])
    }

    fn project_labels(raw: &Json) -> Json {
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

    fn project_issue(raw: &Json, fields: &[&str]) -> Option<Json> {
        let mut entries = Vec::with_capacity(fields.len());
        for &f in fields {
            let val = match f {
                "number" => raw.get("number").cloned().unwrap_or(Json::Int(0)),
                "title" => raw
                    .get("title")
                    .cloned()
                    .unwrap_or(Json::Str(String::new())),
                "body" => raw.get("body").cloned().unwrap_or(Json::Str(String::new())),
                "state" => Json::Str(raw.get_str("state").unwrap_or("").to_ascii_uppercase()),
                "url" => raw
                    .get("html_url")
                    .cloned()
                    .unwrap_or(Json::Str(String::new())),
                "author" => raw.get("user").map(project_user).unwrap_or(Json::Null),
                "labels" => project_labels(raw),
                "assignees" => {
                    let arr = raw
                        .get("assignees")
                        .and_then(|v| v.as_array())
                        .map(|a| a.iter().map(project_user).collect())
                        .unwrap_or_default();
                    Json::Array(arr)
                }
                "createdAt" => raw.get("created_at").cloned().unwrap_or(Json::Null),
                "updatedAt" => raw.get("updated_at").cloned().unwrap_or(Json::Null),
                "closedAt" => raw.get("closed_at").cloned().unwrap_or(Json::Null),
                _ => return None,
            };
            entries.push((f.to_string(), val));
        }
        Some(Json::Object(entries))
    }

    fn project_pr(raw: &Json, fields: &[&str]) -> Option<Json> {
        let mut entries = Vec::with_capacity(fields.len());
        for &f in fields {
            let val = match f {
                "number" => raw.get("number").cloned().unwrap_or(Json::Int(0)),
                "title" => raw
                    .get("title")
                    .cloned()
                    .unwrap_or(Json::Str(String::new())),
                "body" => raw.get("body").cloned().unwrap_or(Json::Str(String::new())),
                "state" => {
                    let merged = raw
                        .get("merged_at")
                        .map(|v| *v != Json::Null)
                        .unwrap_or(false);
                    let s = if merged {
                        "MERGED".to_string()
                    } else {
                        raw.get_str("state").unwrap_or("").to_ascii_uppercase()
                    };
                    Json::Str(s)
                }
                "url" => raw
                    .get("html_url")
                    .cloned()
                    .unwrap_or(Json::Str(String::new())),
                "author" => raw.get("user").map(project_user).unwrap_or(Json::Null),
                "labels" => project_labels(raw),
                "baseRefName" => raw
                    .get("base")
                    .and_then(|b| b.get("ref"))
                    .cloned()
                    .unwrap_or(Json::Str(String::new())),
                "headRefName" => raw
                    .get("head")
                    .and_then(|h| h.get("ref"))
                    .cloned()
                    .unwrap_or(Json::Str(String::new())),
                "isDraft" => raw.get("draft").cloned().unwrap_or(Json::Bool(false)),
                "additions" => raw.get("additions").cloned().unwrap_or(Json::Int(0)),
                "deletions" => raw.get("deletions").cloned().unwrap_or(Json::Int(0)),
                "changedFiles" => raw.get("changed_files").cloned().unwrap_or(Json::Int(0)),
                "createdAt" => raw.get("created_at").cloned().unwrap_or(Json::Null),
                "updatedAt" => raw.get("updated_at").cloned().unwrap_or(Json::Null),
                "mergedAt" => raw.get("merged_at").cloned().unwrap_or(Json::Null),
                "closedAt" => raw.get("closed_at").cloned().unwrap_or(Json::Null),
                _ => return None,
            };
            entries.push((f.to_string(), val));
        }
        Some(Json::Object(entries))
    }

    fn project_check_run(run: &Json, fields: &[&str]) -> Option<Json> {
        let status = run.get_str("status").unwrap_or("");
        let conclusion = run.get_str("conclusion").unwrap_or("");
        let bucket = match (status, conclusion) {
            (_, "success") => "pass",
            (_, "failure" | "timed_out" | "action_required") => "fail",
            (_, "cancelled" | "skipped" | "neutral") => "skipping",
            _ => "pending",
        };
        let state = if !conclusion.is_empty() {
            conclusion.to_ascii_uppercase()
        } else {
            status.to_ascii_uppercase()
        };

        let mut entries = Vec::with_capacity(fields.len());
        for &f in fields {
            let val = match f {
                "name" => run.get("name").cloned().unwrap_or(Json::Str(String::new())),
                "state" => Json::Str(state.clone()),
                "bucket" => Json::Str(bucket.to_string()),
                "startedAt" => run.get("started_at").cloned().unwrap_or(Json::Null),
                "completedAt" => run.get("completed_at").cloned().unwrap_or(Json::Null),
                "link" => run
                    .get("html_url")
                    .cloned()
                    .unwrap_or(Json::Str(String::new())),
                "description" => run
                    .get("output")
                    .and_then(|o| o.get("summary"))
                    .cloned()
                    .unwrap_or(Json::Str(String::new())),
                _ => return None,
            };
            entries.push((f.to_string(), val));
        }
        Some(Json::Object(entries))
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
}
