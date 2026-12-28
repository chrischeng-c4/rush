//! Accelerated `gh` read & write subset (Issues 012, 013, 016).
//!
//! Client side (`try_run_gh_via_daemon`) validates the command against the
//! proven non-TTY read/write subset and forwards it over `rpc.sock`/`rpc.fifo`
//! to `rush --daemon` (`op: "gh_read"` or `op: "gh_write"`).
//! Daemon side (`handle_gh_read`, `handle_gh_write`) executes the request over
//! a persistent `dlopen` `libcurl` HTTP/2 connection pool (`CurlClient`) sharing
//! the in-memory RAM `token_cache`.
//!
//! Any unrecognized flag, TTY stdout, interactive form (e.g. missing required
//! `--title`/`--body` that would open an editor, `--body-file -`, `pr merge`
//! without an explicit merge method), or `--jq`/`--template` falls back
//! transparently to real `gh`.

use std::collections::HashMap;
use std::path::Path;

use crate::ipc::{self, Json};
use crate::shell::Var;
use crate::sys;

pub struct GhExecResult {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

// ---------------------------------------------------------------------------
// Client-side Parsing & Dispatch
// ---------------------------------------------------------------------------

fn env_lookup(vars: &HashMap<String, Var>, temp: &[(String, String)], key: &str) -> Option<String> {
    if let Some((_, v)) = temp.iter().rev().find(|(k, _)| k == key) {
        return Some(v.clone());
    }
    if let Some(v) = vars.get(key) {
        if v.exported {
            return Some(v.val.clone());
        }
        return None;
    }
    std::env::var(key).ok()
}

struct GhParsed {
    op: &'static str,
    fields: Vec<(String, Json)>,
    host_override: Option<String>,
}

impl GhParsed {
    fn read(fields: Vec<(String, Json)>) -> Self {
        Self {
            op: "gh_read",
            fields,
            host_override: None,
        }
    }

    fn write(fields: Vec<(String, Json)>) -> Self {
        Self {
            op: "gh_write",
            fields,
            host_override: None,
        }
    }
}

/// Attempt to run a proven non-TTY read or write `gh` command via `rush --daemon`.
/// Returns `None` to fall back transparently to real `gh`.
pub fn try_run_gh_via_daemon(
    argv: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
    program: Option<&str>,
) -> Option<GhExecResult> {
    if argv.is_empty() {
        return None;
    }
    let prog = argv[0].rsplit('/').next().unwrap_or("");
    if prog != "gh" {
        return None;
    }
    // Non-TTY stdout only; TTY formatting/colors/prompts stay with real `gh`.
    if sys::isatty(1) {
        return None;
    }
    if env_lookup(vars, temp, "RUSH_EXTERNAL").as_deref() == Some("1") {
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
            .find_map(|n| env_lookup(vars, temp, n).filter(|s| !s.is_empty()))
            .unwrap_or_default()
    };
    let token = if host == "github.com" {
        pick(["GH_TOKEN", "GITHUB_TOKEN"])
    } else {
        pick(["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"])
    };

    parsed
        .fields
        .push(("op".into(), Json::Str(parsed.op.into())));
    parsed.fields.push(("host".into(), Json::Str(host)));
    if !token.is_empty() {
        parsed.fields.push(("token".into(), Json::Str(token)));
    } else {
        if let Some(dir) = gh_config_dir(vars, temp) {
            // gh reads a relative config dir from the caller's cwd.
            let dir = if Path::new(&dir).is_absolute() {
                dir
            } else {
                Path::new(cwd).join(dir).to_string_lossy().into_owned()
            };
            // The daemon asks `gh auth token` with the caller's login, not its own.
            parsed.fields.push(("config_dir".into(), Json::Str(dir)));
        }
        // and with the caller's program, which its own `PATH` may not have
        if let Some(p) = program {
            parsed.fields.push(("program".into(), Json::Str(p.into())));
        }
    }

    let req = Json::Object(parsed.fields);
    // A unit test never reaches a daemon, so nothing leaves the machine.
    let dir = if cfg!(test) {
        std::path::PathBuf::from("/nonexistent/rush-unit-test")
    } else {
        ipc::daemon_dir(None)
    };
    let resp = match ipc::rpc_once(&dir, &req, ipc::forge_timeout_ms())? {
        Ok(resp) => resp,
        // A read may run again. A write may already have happened.
        Err(_) if parsed.op == "gh_read" => return None,
        Err(e) => {
            let stderr = format!(
                "rush: no complete reply from rush --daemon ({e})\n{}",
                ipc::WRITE_MAY_HAVE_HAPPENED
            );
            return Some(GhExecResult {
                status: 1,
                stdout: Vec::new(),
                stderr: stderr.into_bytes(),
            });
        }
    };

    let status = resp.get_i64("exit_code").unwrap_or(1) as i32;
    let stdout = resp.get_str("stdout").unwrap_or("").as_bytes().to_vec();
    let stderr = resp.get_str("stderr").unwrap_or("").as_bytes().to_vec();
    Some(GhExecResult {
        status,
        stdout,
        stderr,
    })
}

/// Parse `gh` arguments (excluding argv[0]) into an RPC request (`gh_read` or
/// `gh_write`), or return `None` to fall back to real `gh`.
fn parse_gh_args(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GhParsed> {
    if args.is_empty() {
        return None;
    }
    // Reject global --template / --web anywhere upfront; `--jq`/`-q` is allowed
    // when the filter is inside the proven `crate::jq` subset. Note `-t` is
    // `--title` on `issue create`/`edit` and `pr create`, and rejected per-cmd elsewhere.
    for a in args {
        if a == "--template" || a.starts_with("--template=") || a == "--web" || a == "-w" {
            return None;
        }
    }
    match args[0].as_str() {
        "api" => parse_gh_api(&args[1..], cwd, vars, temp),
        "issue" => match args.get(1).map(|s| s.as_str()) {
            Some("view") => parse_issue_view(&args[2..], cwd, vars, temp).map(GhParsed::read),
            Some("list") => parse_issue_list(&args[2..], cwd, vars, temp).map(GhParsed::read),
            Some("comment") => {
                parse_issue_comment(&args[2..], cwd, vars, temp).map(GhParsed::write)
            }
            Some("create") => parse_issue_create(&args[2..], cwd, vars, temp).map(GhParsed::write),
            Some("edit") => parse_issue_edit(&args[2..], cwd, vars, temp).map(GhParsed::write),
            Some("close") => parse_issue_close(&args[2..], cwd, vars, temp).map(GhParsed::write),
            _ => None,
        },
        "pr" => match args.get(1).map(|s| s.as_str()) {
            Some("view") => parse_pr_view(&args[2..], cwd, vars, temp).map(GhParsed::read),
            Some("list") => parse_pr_list(&args[2..], cwd, vars, temp).map(GhParsed::read),
            Some("checks") => parse_pr_checks(&args[2..], cwd, vars, temp).map(GhParsed::read),
            Some("diff") => parse_pr_diff(&args[2..], cwd, vars, temp).map(GhParsed::read),
            Some("create") => parse_pr_create(&args[2..], cwd, vars, temp).map(GhParsed::write),
            Some("merge") => parse_pr_merge(&args[2..], cwd, vars, temp).map(GhParsed::write),
            _ => None,
        },
        _ => None,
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

fn parse_bool_opt(v: &str) -> Option<bool> {
    match v {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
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

fn parse_typed_api_field(
    val: &str,
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<Json> {
    if val == "@-" {
        return None;
    }
    if let Some(fpath) = val.strip_prefix('@') {
        return Some(Json::Str(read_file_arg(fpath, cwd)?));
    }
    match val {
        "true" => return Some(Json::Bool(true)),
        "false" => return Some(Json::Bool(false)),
        "null" => return Some(Json::Null),
        "{owner}" => {
            let slug = resolve_repo(None, cwd, vars, temp)?;
            let (owner, _) = slug.split_once('/')?;
            return Some(Json::Str(owner.to_string()));
        }
        "{repo}" => {
            let slug = resolve_repo(None, cwd, vars, temp)?;
            let (_, name) = slug.split_once('/')?;
            return Some(Json::Str(name.to_string()));
        }
        "{branch}" => {
            return Some(Json::Str(detect_git_branch(Path::new(cwd))?));
        }
        _ => {}
    }
    // Parse integer literals (e.g. `42`, `-1`, `0`) without leading `+` or leading zeros
    let digits = val.strip_prefix('-').unwrap_or(val);
    if !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits.len() == 1 || !digits.starts_with('0'))
    {
        if let Ok(n) = val.parse::<i64>() {
            return Some(Json::Int(n));
        }
    }
    Some(Json::Str(val.to_string()))
}

fn expand_api_endpoint(
    ep: &str,
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<String> {
    let mut out = ep.to_string();
    if out.contains("{owner}") || out.contains("{repo}") {
        let slug = resolve_repo(None, cwd, vars, temp)?;
        let (owner, name) = slug.split_once('/')?;
        out = out.replace("{owner}", owner).replace("{repo}", name);
    }
    if out.contains("{branch}") {
        let br = detect_git_branch(Path::new(cwd))?;
        out = out.replace("{branch}", &br);
    }
    if out.contains('{') || out.contains('}') {
        return None;
    }
    Some(out)
}

fn parse_gh_api(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GhParsed> {
    let mut endpoint: Option<String> = None;
    let mut method: Option<String> = None;
    let mut paginate = false;
    let mut include_headers = false;
    let mut silent = false;
    let mut host_override: Option<String> = None;
    let mut headers: Vec<Json> = Vec::new();
    let mut fields: Vec<(String, Json)> = Vec::new();
    let mut input_body: Option<String> = None;
    let mut jq_filter: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--paginate" => paginate = true,
            "-i" | "--include" => include_headers = true,
            "--silent" => silent = true,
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
            "--hostname" => {
                i += 1;
                host_override = Some(args.get(i)?.clone());
            }
            "--input" => {
                i += 1;
                if input_body.is_some() {
                    return None;
                }
                input_body = Some(read_file_arg(args.get(i)?, cwd)?);
            }
            "-f" | "--raw-field" => {
                i += 1;
                let (k, v) = args.get(i)?.split_once('=')?;
                if k.is_empty() || k.contains('[') || k.contains(']') {
                    return None;
                }
                fields.push((k.to_string(), Json::Str(v.to_string())));
            }
            "-F" | "--field" => {
                i += 1;
                let (k, v) = args.get(i)?.split_once('=')?;
                if k.is_empty() || k.contains('[') || k.contains(']') {
                    return None;
                }
                fields.push((k.to_string(), parse_typed_api_field(v, cwd, vars, temp)?));
            }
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
            s if s.starts_with("--hostname=") => {
                host_override = Some(s["--hostname=".len()..].to_string());
            }
            s if s.starts_with("--input=") => {
                if input_body.is_some() {
                    return None;
                }
                input_body = Some(read_file_arg(&s["--input=".len()..], cwd)?);
            }
            s if s.starts_with("-f") && s.len() > 2 => {
                let (k, v) = s[2..].split_once('=')?;
                if k.is_empty() || k.contains('[') || k.contains(']') {
                    return None;
                }
                fields.push((k.to_string(), Json::Str(v.to_string())));
            }
            s if s.starts_with("--raw-field=") => {
                let (k, v) = s["--raw-field=".len()..].split_once('=')?;
                if k.is_empty() || k.contains('[') || k.contains(']') {
                    return None;
                }
                fields.push((k.to_string(), Json::Str(v.to_string())));
            }
            s if s.starts_with("-F") && s.len() > 2 => {
                let (k, v) = s[2..].split_once('=')?;
                if k.is_empty() || k.contains('[') || k.contains(']') {
                    return None;
                }
                fields.push((k.to_string(), parse_typed_api_field(v, cwd, vars, temp)?));
            }
            s if s.starts_with("--field=") => {
                let (k, v) = s["--field=".len()..].split_once('=')?;
                if k.is_empty() || k.contains('[') || k.contains(']') {
                    return None;
                }
                fields.push((k.to_string(), parse_typed_api_field(v, cwd, vars, temp)?));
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

    let ep = expand_api_endpoint(&endpoint?, cwd, vars, temp)?;
    if ep == "graphql" || ep == "/graphql" {
        if paginate {
            return None;
        }
        if let Some(ref m) = method {
            if m != "POST" {
                return None;
            }
        }
        if let Some(raw_in) = input_body {
            if !fields.is_empty() {
                return None;
            }
            let parsed = Json::parse(&raw_in).ok()?;
            let q = parsed.get_str("query")?.to_string();
            let op = if is_confirmed_graphql_query(&q) {
                "gh_read"
            } else if is_confirmed_graphql_mutation(&q) {
                if jq_filter.is_some() {
                    return None;
                }
                "gh_write"
            } else {
                return None;
            };
            let kind = if op == "gh_read" {
                "api_graphql"
            } else {
                "api_graphql_mutation"
            };
            let mut req_fields = vec![
                ("kind".into(), Json::Str(kind.into())),
                ("query".into(), Json::Str(q)),
                ("raw_body".into(), Json::Str(raw_in)),
                ("headers".into(), Json::Array(headers)),
                ("include".into(), Json::Bool(include_headers)),
                ("silent".into(), Json::Bool(silent)),
            ];
            if let Some(jq) = jq_filter {
                req_fields.push(("jq".into(), Json::Str(jq)));
            }
            if ep != "graphql" {
                req_fields.push(("slash_endpoint".into(), Json::Bool(true)));
            }
            return Some(GhParsed {
                op,
                fields: req_fields,
                host_override,
            });
        }

        let mut gql_query: Option<String> = None;
        let mut operation_name: Option<String> = None;
        let mut variables: Vec<(String, Json)> = Vec::new();
        for (k, v) in fields {
            if k == "query" {
                gql_query = Some(v.as_str()?.to_string());
            } else if k == "operationName" {
                operation_name = Some(v.as_str()?.to_string());
            } else {
                variables.push((k, v));
            }
        }
        let q = gql_query?;
        let is_query = is_confirmed_graphql_query(&q);
        let is_mutation = !is_query && is_confirmed_graphql_mutation(&q);
        if !is_query && !is_mutation {
            return None;
        }
        if is_mutation && jq_filter.is_some() {
            return None;
        }
        let (op, kind) = if is_query {
            ("gh_read", "api_graphql")
        } else {
            ("gh_write", "api_graphql_mutation")
        };
        let mut req_fields = vec![
            ("kind".into(), Json::Str(kind.into())),
            ("query".into(), Json::Str(q)),
            ("headers".into(), Json::Array(headers)),
            ("include".into(), Json::Bool(include_headers)),
            ("silent".into(), Json::Bool(silent)),
        ];
        if let Some(op_name) = operation_name {
            req_fields.push(("operation_name".into(), Json::Str(op_name)));
        }
        if !variables.is_empty() {
            req_fields.push(("variables".into(), Json::Object(variables)));
        }
        if let Some(jq) = jq_filter {
            req_fields.push(("jq".into(), Json::Str(jq)));
        }
        if ep != "graphql" {
            req_fields.push(("slash_endpoint".into(), Json::Bool(true)));
        }
        return Some(GhParsed {
            op,
            fields: req_fields,
            host_override,
        });
    }

    // Standard REST `gh api`
    let eff_method = match method {
        Some(m) => m,
        None => {
            if !fields.is_empty() || input_body.is_some() {
                "POST".to_string()
            } else {
                "GET".to_string()
            }
        }
    };

    if eff_method == "GET" {
        if !fields.is_empty() || input_body.is_some() {
            return None;
        }
        let mut req_fields = vec![
            ("kind".into(), Json::Str("api".into())),
            ("endpoint".into(), Json::Str(ep)),
            ("paginate".into(), Json::Bool(paginate)),
            ("include".into(), Json::Bool(include_headers)),
            ("silent".into(), Json::Bool(silent)),
            ("headers".into(), Json::Array(headers)),
        ];
        if let Some(jq) = jq_filter {
            req_fields.push(("jq".into(), Json::Str(jq)));
        }
        return Some(GhParsed {
            op: "gh_read",
            fields: req_fields,
            host_override,
        });
    }

    if jq_filter.is_some()
        || !matches!(eff_method.as_str(), "POST" | "PATCH" | "PUT" | "DELETE")
        || paginate
    {
        return None;
    }

    let mut final_ep = ep;
    let (has_body, raw_body) = if let Some(raw_in) = input_body {
        if !fields.is_empty() {
            let mut sep = if final_ep.contains('?') { '&' } else { '?' };
            for (k, v) in fields {
                let val_str = match v {
                    Json::Str(s) => s,
                    other => other.to_json_string(),
                };
                final_ep.push(sep);
                final_ep.push_str(&pct_encode(&k));
                final_ep.push('=');
                final_ep.push_str(&pct_encode(&val_str));
                sep = '&';
            }
        }
        (true, raw_in)
    } else if !fields.is_empty() {
        (true, Json::Object(fields).to_json_string())
    } else {
        (false, String::new())
    };

    let mut req_fields = vec![
        ("kind".into(), Json::Str("api_write".into())),
        ("method".into(), Json::Str(eff_method)),
        ("endpoint".into(), Json::Str(final_ep)),
        ("has_body".into(), Json::Bool(has_body)),
        ("include".into(), Json::Bool(include_headers)),
        ("silent".into(), Json::Bool(silent)),
        ("headers".into(), Json::Array(headers)),
    ];
    if has_body {
        req_fields.push(("raw_body".into(), Json::Str(raw_body)));
    }

    Some(GhParsed {
        op: "gh_write",
        fields: req_fields,
        host_override,
    })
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
    if has_top_level_mutation(s) {
        return false;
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

/// True when a definition of the document, outside every selection set, is
/// named `mutation`. Strings and comments do not count.
fn has_top_level_mutation(doc: &str) -> bool {
    let b = doc.as_bytes();
    let (mut i, mut depth) = (0, 0i32);
    while i < b.len() {
        match b[i] {
            b'#' => {
                while i < b.len() && !matches!(b[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'"' if b[i..].starts_with(b"\"\"\"") => {
                i += 3;
                while i < b.len() && !b[i..].starts_with(b"\"\"\"") {
                    i += if b[i..].starts_with(b"\\\"\"\"") {
                        4
                    } else {
                        1
                    };
                }
                i += 2;
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'(' => depth += 1,
            b'}' | b')' => depth -= 1,
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i + 1 < b.len() && (b[i + 1].is_ascii_alphanumeric() || b[i + 1] == b'_') {
                    i += 1;
                }
                if depth == 0 && &b[start..=i] == b"mutation" {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// Confirm that a GraphQL document is a `mutation` (never `query` or `subscription`).
pub fn is_confirmed_graphql_mutation(q: &str) -> bool {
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
    if let Some(rest) = s.strip_prefix("mutation") {
        return rest.is_empty()
            || rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '{' || c == '(');
    }
    false
}

fn parse_issue_view(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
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
    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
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
    vars: &HashMap<String, Var>,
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
    if limit < 1 {
        return None;
    }
    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
    let fields = fields?;
    let mut out = vec![
        ("kind".into(), Json::Str("issue_list".into())),
        ("repo".into(), Json::Str(repo)),
        ("json_fields".into(), Json::Str(fields)),
        ("state".into(), Json::Str(state)),
        ("limit".into(), Json::Int(limit)),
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
    vars: &HashMap<String, Var>,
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
    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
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
    vars: &HashMap<String, Var>,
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
    if limit < 1 {
        return None;
    }
    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
    let fields = fields?;
    let mut out = vec![
        ("kind".into(), Json::Str("pr_list".into())),
        ("repo".into(), Json::Str(repo)),
        ("json_fields".into(), Json::Str(fields)),
        ("state".into(), Json::Str(state)),
        ("limit".into(), Json::Int(limit)),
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
    vars: &HashMap<String, Var>,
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
    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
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
    vars: &HashMap<String, Var>,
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
    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
    let num = num?;
    Some(vec![
        ("kind".into(), Json::Str("pr_diff".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
    ])
}

// ---------------------------------------------------------------------------
// Client-side Write Command Parsers (Issue 016)
// ---------------------------------------------------------------------------

fn parse_issue_comment(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut num: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut body: Option<String> = None;
    let mut body_file: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-b" | "--body" => {
                i += 1;
                body = Some(args.get(i)?.clone());
            }
            "-F" | "--body-file" => {
                i += 1;
                body_file = Some(args.get(i)?.clone());
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--body=") => body = Some(s["--body=".len()..].to_string()),
            s if s.starts_with("--body-file=") => {
                body_file = Some(s["--body-file=".len()..].to_string());
            }
            s if s.starts_with('-') => return None,
            pos => {
                if num.is_some() || !is_numeric_id(pos) {
                    return None;
                }
                num = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let final_body = match (body, body_file) {
        (Some(b), None) => b,
        (None, Some(f)) => read_file_arg(&f, cwd)?,
        _ => return None, // missing body (interactive) or conflicting flags
    };
    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
    let num = num?;

    Some(vec![
        ("kind".into(), Json::Str("issue_comment".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
        ("body".into(), Json::Str(final_body)),
    ])
}

fn parse_issue_create(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut repo: Option<String> = None;
    let mut title: Option<String> = None;
    let mut body: Option<String> = None;
    let mut body_file: Option<String> = None;
    let mut labels: Vec<String> = Vec::new();
    let mut assignees: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-t" | "--title" => {
                i += 1;
                title = Some(args.get(i)?.clone());
            }
            "-b" | "--body" => {
                i += 1;
                body = Some(args.get(i)?.clone());
            }
            "-F" | "--body-file" => {
                i += 1;
                body_file = Some(args.get(i)?.clone());
            }
            "-l" | "--label" => {
                i += 1;
                push_csv_values(args.get(i)?, &mut labels);
            }
            "-a" | "--assignee" => {
                i += 1;
                push_csv_values(args.get(i)?, &mut assignees);
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--title=") => title = Some(s["--title=".len()..].to_string()),
            s if s.starts_with("--body=") => body = Some(s["--body=".len()..].to_string()),
            s if s.starts_with("--body-file=") => {
                body_file = Some(s["--body-file=".len()..].to_string());
            }
            s if s.starts_with("--label=") => {
                push_csv_values(&s["--label=".len()..], &mut labels);
            }
            s if s.starts_with("--assignee=") => {
                push_csv_values(&s["--assignee=".len()..], &mut assignees);
            }
            _ => return None,
        }
        i += 1;
    }

    let title = title.filter(|t| !t.is_empty())?;
    let final_body = match (body, body_file) {
        (Some(b), None) => b,
        (None, Some(f)) => read_file_arg(&f, cwd)?,
        _ => return None, // missing body (would open editor) or conflicting flags
    };
    if has_special_assignee(&assignees) {
        return None;
    }
    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;

    let mut out = vec![
        ("kind".into(), Json::Str("issue_create".into())),
        ("repo".into(), Json::Str(repo)),
        ("title".into(), Json::Str(title)),
        ("body".into(), Json::Str(final_body)),
    ];
    if !labels.is_empty() {
        out.push((
            "labels".into(),
            Json::Array(labels.into_iter().map(Json::Str).collect()),
        ));
    }
    if !assignees.is_empty() {
        out.push((
            "assignees".into(),
            Json::Array(assignees.into_iter().map(Json::Str).collect()),
        ));
    }
    Some(out)
}

fn parse_issue_edit(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut num: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut title: Option<String> = None;
    let mut body: Option<String> = None;
    let mut body_file: Option<String> = None;
    let mut add_labels: Vec<String> = Vec::new();
    let mut remove_labels: Vec<String> = Vec::new();
    let mut add_assignees: Vec<String> = Vec::new();
    let mut remove_assignees: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-t" | "--title" => {
                i += 1;
                title = Some(args.get(i)?.clone());
            }
            "-b" | "--body" => {
                i += 1;
                body = Some(args.get(i)?.clone());
            }
            "-F" | "--body-file" => {
                i += 1;
                body_file = Some(args.get(i)?.clone());
            }
            "--add-label" => {
                i += 1;
                push_csv_values(args.get(i)?, &mut add_labels);
            }
            "--remove-label" => {
                i += 1;
                push_csv_values(args.get(i)?, &mut remove_labels);
            }
            "--add-assignee" => {
                i += 1;
                push_csv_values(args.get(i)?, &mut add_assignees);
            }
            "--remove-assignee" => {
                i += 1;
                push_csv_values(args.get(i)?, &mut remove_assignees);
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--title=") => title = Some(s["--title=".len()..].to_string()),
            s if s.starts_with("--body=") => body = Some(s["--body=".len()..].to_string()),
            s if s.starts_with("--body-file=") => {
                body_file = Some(s["--body-file=".len()..].to_string());
            }
            s if s.starts_with("--add-label=") => {
                push_csv_values(&s["--add-label=".len()..], &mut add_labels);
            }
            s if s.starts_with("--remove-label=") => {
                push_csv_values(&s["--remove-label=".len()..], &mut remove_labels);
            }
            s if s.starts_with("--add-assignee=") => {
                push_csv_values(&s["--add-assignee=".len()..], &mut add_assignees);
            }
            s if s.starts_with("--remove-assignee=") => {
                push_csv_values(&s["--remove-assignee=".len()..], &mut remove_assignees);
            }
            s if s.starts_with('-') => return None,
            pos => {
                if num.is_some() || !is_numeric_id(pos) {
                    return None;
                }
                num = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let final_body = match (body, body_file) {
        (Some(b), None) => Some(b),
        (None, Some(f)) => Some(read_file_arg(&f, cwd)?),
        (None, None) => None,
        (Some(_), Some(_)) => return None,
    };
    if has_special_assignee(&add_assignees) || has_special_assignee(&remove_assignees) {
        return None;
    }
    // Require at least one explicit edit field; otherwise `gh issue edit` is interactive.
    if title.is_none()
        && final_body.is_none()
        && add_labels.is_empty()
        && remove_labels.is_empty()
        && add_assignees.is_empty()
        && remove_assignees.is_empty()
    {
        return None;
    }

    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
    let num = num?;

    let mut out = vec![
        ("kind".into(), Json::Str("issue_edit".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
    ];
    if let Some(t) = title {
        out.push(("title".into(), Json::Str(t)));
    }
    if let Some(b) = final_body {
        out.push(("body".into(), Json::Str(b)));
    }
    if !add_labels.is_empty() {
        out.push((
            "add_labels".into(),
            Json::Array(add_labels.into_iter().map(Json::Str).collect()),
        ));
    }
    if !remove_labels.is_empty() {
        out.push((
            "remove_labels".into(),
            Json::Array(remove_labels.into_iter().map(Json::Str).collect()),
        ));
    }
    if !add_assignees.is_empty() {
        out.push((
            "add_assignees".into(),
            Json::Array(add_assignees.into_iter().map(Json::Str).collect()),
        ));
    }
    if !remove_assignees.is_empty() {
        out.push((
            "remove_assignees".into(),
            Json::Array(remove_assignees.into_iter().map(Json::Str).collect()),
        ));
    }
    Some(out)
}

fn parse_issue_close(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut num: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut comment: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-r" | "--reason" => {
                i += 1;
                reason = Some(args.get(i)?.clone());
            }
            "-c" | "--comment" => {
                i += 1;
                comment = Some(args.get(i)?.clone());
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--reason=") => reason = Some(s["--reason=".len()..].to_string()),
            s if s.starts_with("--comment=") => {
                comment = Some(s["--comment=".len()..].to_string());
            }
            s if s.starts_with('-') => return None,
            pos => {
                if num.is_some() || !is_numeric_id(pos) {
                    return None;
                }
                num = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let normalized_reason = match reason.as_deref() {
        None => None,
        Some("completed") => Some("completed".to_string()),
        Some("not_planned" | "not planned") => Some("not_planned".to_string()),
        Some(_) => return None,
    };

    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
    let num = num?;

    let mut out = vec![
        ("kind".into(), Json::Str("issue_close".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
    ];
    if let Some(r) = normalized_reason {
        out.push(("reason".into(), Json::Str(r)));
    }
    if let Some(c) = comment {
        out.push(("comment".into(), Json::Str(c)));
    }
    Some(out)
}

fn parse_pr_create(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut repo: Option<String> = None;
    let mut title: Option<String> = None;
    let mut body: Option<String> = None;
    let mut body_file: Option<String> = None;
    let mut base: Option<String> = None;
    let mut head: Option<String> = None;
    let mut draft = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-t" | "--title" => {
                i += 1;
                title = Some(args.get(i)?.clone());
            }
            "-b" | "--body" => {
                i += 1;
                body = Some(args.get(i)?.clone());
            }
            "-F" | "--body-file" => {
                i += 1;
                body_file = Some(args.get(i)?.clone());
            }
            "-B" | "--base" => {
                i += 1;
                base = Some(args.get(i)?.clone());
            }
            "-H" | "--head" => {
                i += 1;
                head = Some(args.get(i)?.clone());
            }
            "-d" | "--draft" => draft = true,
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--title=") => title = Some(s["--title=".len()..].to_string()),
            s if s.starts_with("--body=") => body = Some(s["--body=".len()..].to_string()),
            s if s.starts_with("--body-file=") => {
                body_file = Some(s["--body-file=".len()..].to_string());
            }
            s if s.starts_with("--base=") => base = Some(s["--base=".len()..].to_string()),
            s if s.starts_with("--head=") => head = Some(s["--head=".len()..].to_string()),
            s if s.starts_with("--draft=") => {
                draft = parse_bool_opt(&s["--draft=".len()..])?;
            }
            // Reject --fill, -f, --fill-first, --fill-verbose, and any unrecognized flags/args
            _ => return None,
        }
        i += 1;
    }

    let title = title.filter(|t| !t.is_empty())?;
    let final_body = match (body, body_file) {
        (Some(b), None) => b,
        (None, Some(f)) => read_file_arg(&f, cwd)?,
        _ => return None, // missing body (would open editor) or conflicting flags
    };
    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
    let head = match head {
        Some(h) if !h.is_empty() => h,
        None => detect_git_branch(Path::new(cwd))?,
        _ => return None,
    };

    let mut out = vec![
        ("kind".into(), Json::Str("pr_create".into())),
        ("repo".into(), Json::Str(repo)),
        ("title".into(), Json::Str(title)),
        ("body".into(), Json::Str(final_body)),
        ("head".into(), Json::Str(head)),
        ("draft".into(), Json::Bool(draft)),
    ];
    if let Some(b) = base.filter(|s| !s.is_empty()) {
        out.push(("base".into(), Json::Str(b)));
    }
    Some(out)
}

fn parse_pr_merge(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<Vec<(String, Json)>> {
    let mut num: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut method_merge = false;
    let mut method_squash = false;
    let mut method_rebase = false;
    let mut delete_branch = false;
    let mut auto = false;
    let mut subject: Option<String> = None;
    let mut body: Option<String> = None;
    let mut body_file: Option<String> = None;
    let mut match_head_commit: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-m" | "--merge" => method_merge = true,
            "-s" | "--squash" => method_squash = true,
            "-r" | "--rebase" => method_rebase = true,
            "-d" | "--delete-branch" => delete_branch = true,
            "--auto" => auto = true,
            "-t" | "--subject" => {
                i += 1;
                subject = Some(args.get(i)?.clone());
            }
            "-b" | "--body" => {
                i += 1;
                body = Some(args.get(i)?.clone());
            }
            "-F" | "--body-file" => {
                i += 1;
                body_file = Some(args.get(i)?.clone());
            }
            "--match-head-commit" => {
                i += 1;
                match_head_commit = Some(args.get(i)?.clone());
            }
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--merge=") => {
                method_merge = parse_bool_opt(&s["--merge=".len()..])?;
            }
            s if s.starts_with("--squash=") => {
                method_squash = parse_bool_opt(&s["--squash=".len()..])?;
            }
            s if s.starts_with("--rebase=") => {
                method_rebase = parse_bool_opt(&s["--rebase=".len()..])?;
            }
            s if s.starts_with("--delete-branch=") => {
                delete_branch = parse_bool_opt(&s["--delete-branch=".len()..])?;
            }
            s if s.starts_with("--auto=") => {
                auto = parse_bool_opt(&s["--auto=".len()..])?;
            }
            s if s.starts_with("--subject=") => {
                subject = Some(s["--subject=".len()..].to_string());
            }
            s if s.starts_with("--body=") => body = Some(s["--body=".len()..].to_string()),
            s if s.starts_with("--body-file=") => {
                body_file = Some(s["--body-file=".len()..].to_string());
            }
            s if s.starts_with("--match-head-commit=") => {
                match_head_commit = Some(s["--match-head-commit=".len()..].to_string());
            }
            s if s.starts_with('-') => return None,
            pos => {
                if num.is_some() || !is_numeric_id(pos) {
                    return None;
                }
                num = Some(pos.to_string());
            }
        }
        i += 1;
    }

    // Require an explicit, unambiguous merge method flag so defaults never diverge from `gh`.
    let merge_method = match (method_merge, method_squash, method_rebase) {
        (true, false, false) => "merge",
        (false, true, false) => "squash",
        (false, false, true) => "rebase",
        _ => return None,
    };

    let final_body = match (body, body_file) {
        (Some(b), None) => Some(b),
        (None, Some(f)) => Some(read_file_arg(&f, cwd)?),
        (None, None) => None,
        (Some(_), Some(_)) => return None,
    };

    let repo = resolve_repo(repo.as_deref(), cwd, vars, temp)?;
    let num = num?;

    let mut out = vec![
        ("kind".into(), Json::Str("pr_merge".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
        ("merge_method".into(), Json::Str(merge_method.into())),
        ("delete_branch".into(), Json::Bool(delete_branch)),
        ("auto".into(), Json::Bool(auto)),
    ];
    if let Some(s) = subject {
        out.push(("subject".into(), Json::Str(s)));
    }
    if let Some(b) = final_body {
        out.push(("body".into(), Json::Str(b)));
    }
    if let Some(sha) = match_head_commit {
        out.push(("sha".into(), Json::Str(sha)));
    }
    Some(out)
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

// ---------------------------------------------------------------------------
// Daemon-side Execution (Pooled `libcurl` HTTP/2, macOS daemon only)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub(crate) use daemon_side::{cache_get, cache_put, file_stamp, login_program, no_login, now_secs};
#[cfg(target_os = "macos")]
pub use daemon_side::{handle_gh_read, handle_gh_write};

#[cfg(target_os = "macos")]
mod daemon_side {
    use std::collections::HashMap;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    use super::{is_confirmed_graphql_mutation, is_confirmed_graphql_query, pct_encode};
    use crate::curl_ffi::{same_origin, CurlClient, HttpResponse};
    use crate::ipc::{self, Json};

    fn resolve_api_context(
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
                .zip(login_program(req, "gh"))
                .and_then(|(dir, program)| resolve_cached_token(&host, dir, program, token_cache))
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
        let kind = req.get_str("kind").unwrap_or("");
        let Some((_host, api_base, token)) = resolve_api_context(req, token_cache) else {
            return no_login();
        };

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

    pub fn handle_gh_write(
        req: &Json,
        client: &mut CurlClient,
        token_cache: &Mutex<HashMap<String, String>>,
    ) -> Json {
        let kind = req.get_str("kind").unwrap_or("");
        let Some((host, api_base, token)) = resolve_api_context(req, token_cache) else {
            return no_login();
        };

        client.begin_write();
        let res = match kind {
            "issue_comment" => exec_issue_comment(req, &api_base, token.as_deref(), client),
            "issue_create" => exec_issue_create(req, &api_base, token.as_deref(), client),
            "issue_edit" => exec_issue_edit(req, &host, &api_base, token.as_deref(), client),
            "issue_close" => exec_issue_close(req, &api_base, token.as_deref(), client),
            "pr_create" => exec_pr_create(req, &api_base, token.as_deref(), client),
            "pr_merge" => exec_pr_merge(req, &api_base, token.as_deref(), client),
            "api_write" => exec_api_write(req, &api_base, token.as_deref(), client),
            "api_graphql_mutation" => {
                exec_api_graphql_mutation(req, &api_base, token.as_deref(), client)
            }
            _ => fallback_json(),
        };
        warn_if_applied(res, client.end_write())
    }

    /// Entries kept by the stored-token cache, and how long one is used.
    pub(super) const TOKEN_CACHE_MAX: usize = 32;
    pub(super) const TOKEN_CACHE_TTL_SECS: u64 = 600;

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

    pub(crate) fn cache_put(
        cache: &Mutex<HashMap<String, String>>,
        key: &str,
        tok: &str,
        now: u64,
    ) {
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

    /// The program that gives a stored login (issue 341): the one that the caller
    /// names, or `name` on the daemon's own `PATH` for a request without one. `None`
    /// for a path that does not pass the check: then nothing runs.
    pub(crate) fn login_program<'a>(req: &'a Json, name: &'a str) -> Option<&'a str> {
        let Some(named) = req.get("program") else {
            return Some(name);
        };
        named.as_str().filter(|p| {
            let path = std::path::Path::new(p);
            path.is_absolute()
                && path.file_name().is_some_and(|f| f == name)
                && path.is_file()
                // no `HOME`: these programs are not below it
                && crate::shell::forge_original(p, "")
        })
    }

    /// The reply when there is no login: the client runs the original and counts why.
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
    fn resolve_cached_token(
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
        let out = Command::new(program)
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

    fn has_header(headers: &[String], name: &str) -> bool {
        headers.iter().any(|h| {
            h.split_once(':')
                .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        })
    }

    fn base_headers(token: Option<&str>, accept: &str, extra: &[String]) -> Vec<String> {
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

    fn base_write_headers(token: Option<&str>, extra: &[String]) -> Vec<String> {
        let mut h = base_headers(token, "application/vnd.github+json", extra);
        if !has_header(extra, "content-type") {
            h.push("Content-Type: application/json".to_string());
        }
        h
    }

    fn collect_str_array(req: &Json, key: &str) -> Vec<String> {
        req.get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn pct_encode_ref(s: &str) -> String {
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

    fn format_api_output(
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

    fn build_graphql_body(req: &Json, query: &str) -> String {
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
    fn send_err(e: String, nothing_written: bool) -> Json {
        if nothing_written && e == crate::curl_ffi::WRITE_NOT_SENT {
            return fallback_json();
        }
        ok_result(1, String::new(), format!("gh: {e}\n"))
    }

    /// A failed command whose write may have taken effect says so.
    fn warn_if_applied(mut res: Json, may_have_written: bool) -> Json {
        if may_have_written && res.get_i64("exit_code").is_some_and(|code| code != 0) {
            if let Some(stderr) = res.get_str_mut("stderr") {
                stderr.push_str(ipc::WRITE_MAY_HAVE_HAPPENED);
            }
        }
        res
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

    /// The request URL for an endpoint. An absolute URL is used only on the
    /// API origin; elsewhere gh picks the credential (usually none).
    fn api_url(api_base: &str, ep: &str) -> Option<String> {
        if ep.starts_with("http://") || ep.starts_with("https://") {
            return same_origin(ep, api_base).then(|| ep.to_string());
        }
        Some(format!("{}/{}", api_base, ep.trim_start_matches('/')))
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

    /// Pages one `gh api --paginate` reads before real gh takes over.
    const MAX_API_PAGES: usize = 50;
    /// Pages of 100 one list reads before real gh takes over.
    const MAX_LIST_PAGES: usize = 20;

    /// Give `page` the body of each page from `url` until it returns true or
    /// no next page is left. `Err` is the reply to send instead of the items:
    /// the failure of a request, or the fallback when the pages cannot all be
    /// read here.
    fn each_page(
        client: &mut CurlClient,
        mut url: String,
        hdrs: &[String],
        api_base: &str,
        mut page: impl FnMut(&Json) -> Result<bool, Json>,
    ) -> Result<(), Json> {
        for _ in 0..MAX_LIST_PAGES {
            let resp = client
                .request("GET", &url, hdrs, None)
                .map_err(|e| ok_result(1, String::new(), format!("gh: {e}\n")))?;
            if resp.status >= 400 {
                return Err(http_error_result(resp.status, &resp.body, &resp.headers));
            }
            let json =
                Json::parse(&String::from_utf8_lossy(&resp.body)).map_err(|_| fallback_json())?;
            if page(&json)? {
                return Ok(());
            }
            match extract_next_link(&resp.headers) {
                None => return Ok(()),
                Some(next) if same_origin(&next, api_base) => url = next,
                Some(_) => return Err(fallback_json()),
            }
        }
        Err(fallback_json())
    }

    fn exec_api(req: &Json, api_base: &str, token: Option<&str>, client: &mut CurlClient) -> Json {
        let ep = req.get_str("endpoint").unwrap_or("");
        let paginate = req.get_bool("paginate").unwrap_or(false);
        let include = req.get_bool("include").unwrap_or(false);
        let silent = req.get_bool("silent").unwrap_or(false);
        let extra = collect_str_array(req, "headers");

        let Some(mut url) = api_url(api_base, ep) else {
            return fallback_json();
        };

        let hdrs = base_headers(token, "application/vnd.github+json", &extra);
        let mut combined_out = String::new();

        for _page in 0..MAX_API_PAGES {
            let resp = match client.request("GET", &url, &hdrs, None) {
                Ok(r) => r,
                Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
            };
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
            combined_out.push_str(&format_api_output(
                resp.status,
                &resp.headers,
                &resp.body,
                include,
                silent,
            ));
            // More than one reply can carry: real gh streams it.
            if combined_out.len() > ipc::RPC_LIMIT {
                return fallback_json();
            }
            if !paginate {
                return ok_result(0, combined_out, String::new());
            }
            match extract_next_link(&resp.headers) {
                // Another origin: gh decides which credential goes there.
                Some(next) if !same_origin(&next, api_base) => return fallback_json(),
                Some(next) => url = next,
                None => return ok_result(0, combined_out, String::new()),
            }
        }

        // Pages are left.
        fallback_json()
    }

    /// The reply to a GraphQL request that the API answered. `errors` in the
    /// body fails the command as `gh api graphql` does; the body is still
    /// printed, and nothing is sent again.
    fn graphql_result(req: &Json, resp: &HttpResponse, include: bool, silent: bool) -> Json {
        let out = format_api_output(resp.status, &resp.headers, &resp.body, include, silent);
        // gh checks only the endpoint spelled `graphql`, and only JSON.
        let checked = !req.get_bool("slash_endpoint").unwrap_or(false)
            && resp.status != 204
            && resp
                .headers
                .iter()
                .find(|(k, _)| k == "content-type")
                .is_some_and(|(_, v)| is_json_content_type(v));
        if !checked {
            return ok_result(0, out, String::new());
        }
        match graphql_error(&resp.body, resp.status) {
            Ok(None) => ok_result(0, out, String::new()),
            Ok(Some(msg)) => ok_result(1, out, format!("gh: {msg}\n")),
            // gh prints no body that it cannot read.
            Err(e) => ok_result(
                1,
                String::new(),
                format!("rush: cannot read the GraphQL response: {e}\n"),
            ),
        }
    }

    /// gh's `[/+]json(;|$)`.
    fn is_json_content_type(value: &str) -> bool {
        value.match_indices("json").any(|(i, _)| {
            matches!(value[..i].bytes().last(), Some(b'/' | b'+'))
                && matches!(value[i + 4..].bytes().next(), None | Some(b';'))
        })
    }

    /// The message `gh` reports for a response body (`parseErrorResponse`),
    /// `None` for a successful one. Only the top-level `message` and `errors`
    /// count; the rest is skipped without building it.
    fn graphql_error(body: &[u8], status: u16) -> Result<Option<String>, String> {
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

    fn json_value(raw: &[u8]) -> Result<Json, String> {
        Json::parse(std::str::from_utf8(raw).map_err(|_| "invalid utf-8")?)
    }

    /// A string, or `None` for `null`, which leaves a Go string as it was.
    fn string_field(value: &Json) -> Result<Option<String>, String> {
        match value {
            Json::Str(s) => Ok(Some(s.clone())),
            Json::Null => Ok(None),
            _ => Err("`message` is not a string".into()),
        }
    }

    type RawFields<'a> = (Option<&'a [u8]>, Option<&'a [u8]>);

    /// The raw `message` and `errors` values of a JSON object. Keys match
    /// without case and the last one wins, as in Go. No depth limit: values
    /// are skipped by counting brackets.
    fn top_level_fields(body: &[u8]) -> Result<RawFields<'_>, String> {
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
        let include = req.get_bool("include").unwrap_or(false);
        let silent = req.get_bool("silent").unwrap_or(false);
        let extra = collect_str_array(req, "headers");
        let hdrs = base_write_headers(token, &extra);

        let body = build_graphql_body(req, query);
        let url = format!("{api_base}/graphql");
        let resp = match client.request("POST", &url, &hdrs, Some(body.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        graphql_result(req, &resp, include, silent)
    }

    // ---------------------------------------------------------------------------
    // Daemon-side Write Executors (Issue 016)
    // ---------------------------------------------------------------------------

    fn exec_issue_comment(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let num = req.get_str("number").unwrap_or("");
        let body_text = req.get_str("body").unwrap_or("");
        if repo.is_empty() || num.is_empty() {
            return fallback_json();
        }

        let url = format!("{api_base}/repos/{repo}/issues/{num}/comments");
        let hdrs = base_write_headers(token, &[]);
        let payload =
            Json::Object(vec![("body".into(), Json::Str(body_text.to_string()))]).to_json_string();

        let resp = match client.request("POST", &url, &hdrs, Some(payload.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        created_url(&resp)
    }

    fn exec_issue_create(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let title = req.get_str("title").unwrap_or("");
        let body_text = req.get_str("body").unwrap_or("");
        if repo.is_empty() || title.is_empty() {
            return fallback_json();
        }

        let labels = collect_str_array(req, "labels");
        let assignees = collect_str_array(req, "assignees");
        let mut entries = vec![
            ("title".into(), Json::Str(title.to_string())),
            ("body".into(), Json::Str(body_text.to_string())),
        ];
        if !labels.is_empty() {
            entries.push((
                "labels".into(),
                Json::Array(labels.into_iter().map(Json::Str).collect()),
            ));
        }
        if !assignees.is_empty() {
            entries.push((
                "assignees".into(),
                Json::Array(assignees.into_iter().map(Json::Str).collect()),
            ));
        }

        let url = format!("{api_base}/repos/{repo}/issues");
        let hdrs = base_write_headers(token, &[]);
        let payload = Json::Object(entries).to_json_string();

        let resp = match client.request("POST", &url, &hdrs, Some(payload.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        created_url(&resp)
    }

    fn exec_issue_edit(
        req: &Json,
        host: &str,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let num = req.get_str("number").unwrap_or("");
        if repo.is_empty() || num.is_empty() {
            return fallback_json();
        }

        let title = req.get_str("title");
        let body = req.get_str("body");
        let add_labels = collect_str_array(req, "add_labels");
        let remove_labels = collect_str_array(req, "remove_labels");
        let add_assignees = collect_str_array(req, "add_assignees");
        let remove_assignees = collect_str_array(req, "remove_assignees");

        let write_hdrs = base_write_headers(token, &[]);
        let plain_hdrs = base_headers(token, "application/vnd.github+json", &[]);
        let mut issue_url: Option<String> = None;
        let mut wrote = false;

        if title.is_some() || body.is_some() {
            let mut entries = Vec::new();
            if let Some(t) = title {
                entries.push(("title".into(), Json::Str(t.to_string())));
            }
            if let Some(b) = body {
                entries.push(("body".into(), Json::Str(b.to_string())));
            }
            let url = format!("{api_base}/repos/{repo}/issues/{num}");
            let payload = Json::Object(entries).to_json_string();
            let resp = match client.request("PATCH", &url, &write_hdrs, Some(payload.as_bytes())) {
                Ok(r) => r,
                Err(e) => return send_err(e, !wrote),
            };
            wrote = true;
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
            if let Ok(j) = Json::parse(&String::from_utf8_lossy(&resp.body)) {
                if let Some(u) = j.get_str("html_url") {
                    issue_url = Some(u.to_string());
                }
            }
        }

        if !add_labels.is_empty() {
            let url = format!("{api_base}/repos/{repo}/issues/{num}/labels");
            let payload = Json::Object(vec![(
                "labels".into(),
                Json::Array(add_labels.into_iter().map(Json::Str).collect()),
            )])
            .to_json_string();
            let resp = match client.request("POST", &url, &write_hdrs, Some(payload.as_bytes())) {
                Ok(r) => r,
                Err(e) => return send_err(e, !wrote),
            };
            wrote = true;
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
        }

        for lbl in &remove_labels {
            let url = format!(
                "{api_base}/repos/{repo}/issues/{num}/labels/{}",
                pct_encode(lbl)
            );
            let resp = match client.request("DELETE", &url, &plain_hdrs, None) {
                Ok(r) => r,
                Err(e) => return send_err(e, !wrote),
            };
            wrote = true;
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
        }

        if !add_assignees.is_empty() {
            let url = format!("{api_base}/repos/{repo}/issues/{num}/assignees");
            let payload = Json::Object(vec![(
                "assignees".into(),
                Json::Array(add_assignees.into_iter().map(Json::Str).collect()),
            )])
            .to_json_string();
            let resp = match client.request("POST", &url, &write_hdrs, Some(payload.as_bytes())) {
                Ok(r) => r,
                Err(e) => return send_err(e, !wrote),
            };
            wrote = true;
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
            if issue_url.is_none() {
                if let Ok(j) = Json::parse(&String::from_utf8_lossy(&resp.body)) {
                    if let Some(u) = j.get_str("html_url") {
                        issue_url = Some(u.to_string());
                    }
                }
            }
        }

        if !remove_assignees.is_empty() {
            let url = format!("{api_base}/repos/{repo}/issues/{num}/assignees");
            let payload = Json::Object(vec![(
                "assignees".into(),
                Json::Array(remove_assignees.into_iter().map(Json::Str).collect()),
            )])
            .to_json_string();
            let resp = match client.request("DELETE", &url, &write_hdrs, Some(payload.as_bytes())) {
                Ok(r) => r,
                Err(e) => return send_err(e, !wrote),
            };
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
            if issue_url.is_none() {
                if let Ok(j) = Json::parse(&String::from_utf8_lossy(&resp.body)) {
                    if let Some(u) = j.get_str("html_url") {
                        issue_url = Some(u.to_string());
                    }
                }
            }
        }

        let final_url = issue_url.unwrap_or_else(|| format!("https://{host}/{repo}/issues/{num}"));
        ok_result(0, format!("{final_url}\n"), String::new())
    }

    fn exec_issue_close(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let num = req.get_str("number").unwrap_or("");
        if repo.is_empty() || num.is_empty() {
            return fallback_json();
        }
        let hdrs = base_write_headers(token, &[]);

        let mut wrote = false;
        if let Some(comment) = req.get_str("comment").filter(|c| !c.is_empty()) {
            let url = format!("{api_base}/repos/{repo}/issues/{num}/comments");
            let payload = Json::Object(vec![("body".into(), Json::Str(comment.to_string()))])
                .to_json_string();
            let resp = match client.request("POST", &url, &hdrs, Some(payload.as_bytes())) {
                Ok(r) => r,
                Err(e) => return send_err(e, true),
            };
            wrote = true;
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
        }

        let mut entries = vec![("state".into(), Json::Str("closed".into()))];
        if let Some(reason) = req.get_str("reason") {
            entries.push(("state_reason".into(), Json::Str(reason.to_string())));
        }
        let url = format!("{api_base}/repos/{repo}/issues/{num}");
        let payload = Json::Object(entries).to_json_string();
        let resp = match client.request("PATCH", &url, &hdrs, Some(payload.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, !wrote),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        ok_result(0, String::new(), String::new())
    }

    fn exec_pr_create(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let title = req.get_str("title").unwrap_or("");
        let body_text = req.get_str("body").unwrap_or("");
        let head = req.get_str("head").unwrap_or("");
        let draft = req.get_bool("draft").unwrap_or(false);
        if repo.is_empty() || title.is_empty() || head.is_empty() {
            return fallback_json();
        }

        let base = if let Some(b) = req.get_str("base").filter(|s| !s.is_empty()) {
            b.to_string()
        } else {
            let repo_url = format!("{api_base}/repos/{repo}");
            let read_hdrs = base_headers(token, "application/vnd.github+json", &[]);
            let r = match client.request("GET", &repo_url, &read_hdrs, None) {
                Ok(resp) => resp,
                Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
            };
            if r.status >= 400 {
                return http_error_result(r.status, &r.body, &r.headers);
            }
            let Ok(j) = Json::parse(&String::from_utf8_lossy(&r.body)) else {
                return fallback_json();
            };
            let Some(def) = j.get_str("default_branch").filter(|s| !s.is_empty()) else {
                return fallback_json();
            };
            def.to_string()
        };

        let mut entries = vec![
            ("title".into(), Json::Str(title.to_string())),
            ("body".into(), Json::Str(body_text.to_string())),
            ("head".into(), Json::Str(head.to_string())),
            ("base".into(), Json::Str(base)),
        ];
        if draft {
            entries.push(("draft".into(), Json::Bool(true)));
        }

        let url = format!("{api_base}/repos/{repo}/pulls");
        let hdrs = base_write_headers(token, &[]);
        let payload = Json::Object(entries).to_json_string();
        let resp = match client.request("POST", &url, &hdrs, Some(payload.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        created_url(&resp)
    }

    /// The reply to `enablePullRequestAutoMerge`. Status 0 only when it says
    /// that auto-merge is on; `errors` are reported as `gh pr merge` does.
    fn auto_merge_result(resp: &HttpResponse) -> Json {
        let fail = |stderr: String| ok_result(1, String::new(), stderr);
        let not_confirmed =
            |why: &str| fail(format!("rush: auto-merge was not confirmed: {why}\n"));
        if resp.status != 200 {
            return not_confirmed(&format!("HTTP {}", resp.status));
        }
        match auto_merge_reply(&resp.body) {
            Ok((Some(errors), _)) => fail(format!("GraphQL: {errors}\n")),
            Ok((None, true)) => ok_result(0, String::new(), String::new()),
            Ok((None, false)) => not_confirmed("no result in the reply"),
            Err(e) => fail(format!("rush: cannot read the GraphQL response: {e}\n")),
        }
    }

    /// The `errors` of the reply as one line, and whether it has the result.
    fn auto_merge_reply(body: &[u8]) -> Result<(Option<String>, bool), String> {
        let reply = json_value(body)?;
        let (_, errors) = top_level_fields(body)?;
        let errors = match errors.map(json_value).transpose()? {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::Array(items)) => items,
            Some(_) => return Err("`errors` is not an array".into()),
        };
        let mut messages = Vec::new();
        for item in &errors {
            if !matches!(item, Json::Object(_) | Json::Null) {
                return Err("an entry of `errors` is not an object".into());
            }
            let mut message = match item.get("message") {
                Some(value) => string_field(value)?.unwrap_or_default(),
                None => String::new(),
            };
            let path: Vec<String> = item
                .get("path")
                .and_then(Json::as_array)
                .unwrap_or_default()
                .iter()
                .map(|part| match part.as_str() {
                    Some(name) => name.to_string(),
                    None => part.to_json_string(),
                })
                .collect();
            if !path.is_empty() {
                message = format!("{message} ({})", path.join("."));
            }
            messages.push(message);
        }
        let confirmed = reply
            .get("data")
            .and_then(|d| d.get("enablePullRequestAutoMerge"))
            .and_then(|m| m.get("pullRequest"))
            .and_then(|p| p.get_i64("number"))
            .is_some();
        Ok((
            (!messages.is_empty()).then(|| messages.join(", ")),
            confirmed,
        ))
    }

    /// A write whose reply does not say that it was done.
    fn unconfirmed(status: u16, field: &str) -> Json {
        let err = format!("rush: the write was not confirmed: HTTP {status} without `{field}`\n");
        ok_result(1, String::new(), err)
    }

    /// The URL of what a write created, from its reply.
    fn created_url(resp: &HttpResponse) -> Json {
        Json::parse(&String::from_utf8_lossy(&resp.body))
            .ok()
            .as_ref()
            .and_then(|j| j.get_str("html_url"))
            .filter(|url| !url.is_empty())
            .map(|url| ok_result(0, format!("{url}\n"), String::new()))
            .unwrap_or_else(|| unconfirmed(resp.status, "html_url"))
    }

    fn exec_pr_merge(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let num = req.get_str("number").unwrap_or("");
        let merge_method = req.get_str("merge_method").unwrap_or("");
        let delete_branch = req.get_bool("delete_branch").unwrap_or(false);
        let auto = req.get_bool("auto").unwrap_or(false);
        if repo.is_empty()
            || num.is_empty()
            || !matches!(merge_method, "merge" | "squash" | "rebase")
        {
            return fallback_json();
        }

        let read_hdrs = base_headers(token, "application/vnd.github+json", &[]);
        let write_hdrs = base_write_headers(token, &[]);

        if auto {
            // Auto-merge uses GitHub GraphQL `enablePullRequestAutoMerge` mutation.
            let pr_url = format!("{api_base}/repos/{repo}/pulls/{num}");
            let pr_resp = match client.request("GET", &pr_url, &read_hdrs, None) {
                Ok(r) => r,
                Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
            };
            if pr_resp.status >= 400 {
                return http_error_result(pr_resp.status, &pr_resp.body, &pr_resp.headers);
            }
            let Ok(pr_json) = Json::parse(&String::from_utf8_lossy(&pr_resp.body)) else {
                return fallback_json();
            };
            let Some(node_id) = pr_json.get_str("node_id").filter(|s| !s.is_empty()) else {
                return fallback_json();
            };

            let gql_method = match merge_method {
                "merge" => "MERGE",
                "squash" => "SQUASH",
                "rebase" => "REBASE",
                _ => return fallback_json(),
            };
            let mut input_entries = vec![
                ("pullRequestId".into(), Json::Str(node_id.to_string())),
                ("mergeMethod".into(), Json::Str(gql_method.into())),
            ];
            if let Some(subj) = req.get_str("subject") {
                input_entries.push(("commitHeadline".into(), Json::Str(subj.to_string())));
            }
            if let Some(body) = req.get_str("body") {
                input_entries.push(("commitBody".into(), Json::Str(body.to_string())));
            }
            if let Some(sha) = req.get_str("sha") {
                input_entries.push(("expectedHeadOid".into(), Json::Str(sha.to_string())));
            }

            let mutation = "mutation EnablePullRequestAutoMerge($input: EnablePullRequestAutoMergeInput!) { enablePullRequestAutoMerge(input: $input) { pullRequest { number } } }";
            let payload = Json::Object(vec![
                ("query".into(), Json::Str(mutation.into())),
                (
                    "variables".into(),
                    Json::Object(vec![("input".into(), Json::Object(input_entries))]),
                ),
            ])
            .to_json_string();
            let gql_url = format!("{api_base}/graphql");
            let resp = match client.request("POST", &gql_url, &write_hdrs, Some(payload.as_bytes()))
            {
                Ok(r) => r,
                Err(e) => return send_err(e, true),
            };
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
            return auto_merge_result(&resp);
        }

        // Capture head branch info before merge if `--delete-branch` is requested.
        let mut head_delete_target: Option<(String, String)> = None;
        if delete_branch {
            let pr_url = format!("{api_base}/repos/{repo}/pulls/{num}");
            let pr_resp = match client.request("GET", &pr_url, &read_hdrs, None) {
                Ok(r) => r,
                Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
            };
            if pr_resp.status >= 400 {
                return http_error_result(pr_resp.status, &pr_resp.body, &pr_resp.headers);
            }
            if let Ok(pr_json) = Json::parse(&String::from_utf8_lossy(&pr_resp.body)) {
                if let Some(head) = pr_json.get("head") {
                    if let Some(head_ref) = head.get_str("ref").filter(|s| !s.is_empty()) {
                        let head_repo = head
                            .get("repo")
                            .and_then(|r| r.get_str("full_name"))
                            .filter(|s| !s.is_empty())
                            .unwrap_or(repo);
                        head_delete_target = Some((head_repo.to_string(), head_ref.to_string()));
                    }
                }
            }
        }

        let mut merge_entries = vec![("merge_method".into(), Json::Str(merge_method.into()))];
        if let Some(subj) = req.get_str("subject") {
            merge_entries.push(("commit_title".into(), Json::Str(subj.to_string())));
        }
        if let Some(body) = req.get_str("body") {
            merge_entries.push(("commit_message".into(), Json::Str(body.to_string())));
        }
        if let Some(sha) = req.get_str("sha") {
            merge_entries.push(("sha".into(), Json::Str(sha.to_string())));
        }
        let merge_url = format!("{api_base}/repos/{repo}/pulls/{num}/merge");
        let payload = Json::Object(merge_entries).to_json_string();
        let resp = match client.request("PUT", &merge_url, &write_hdrs, Some(payload.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }

        let merged = Json::parse(&String::from_utf8_lossy(&resp.body))
            .ok()
            .and_then(|j| j.get_bool("merged"));
        if merged != Some(true) {
            return unconfirmed(resp.status, "merged");
        }

        if let Some((head_repo, head_ref)) = head_delete_target {
            let del_url = format!(
                "{api_base}/repos/{head_repo}/git/refs/heads/{}",
                pct_encode_ref(&head_ref)
            );
            let del_resp = match client.request("DELETE", &del_url, &read_hdrs, None) {
                Ok(r) => r,
                Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
            };
            if del_resp.status >= 400 {
                // Ignore 422 when repo's "Automatically delete head branches" already removed it.
                let body_txt = String::from_utf8_lossy(&del_resp.body);
                if !(del_resp.status == 422 && body_txt.contains("Reference does not exist")) {
                    return http_error_result(del_resp.status, &del_resp.body, &del_resp.headers);
                }
            }
        }

        ok_result(0, String::new(), String::new())
    }

    fn exec_api_write(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let method = req.get_str("method").unwrap_or("");
        if !matches!(method, "POST" | "PATCH" | "PUT" | "DELETE") {
            return fallback_json();
        }
        let ep = req.get_str("endpoint").unwrap_or("");
        if ep.is_empty() {
            return fallback_json();
        }
        let include = req.get_bool("include").unwrap_or(false);
        let silent = req.get_bool("silent").unwrap_or(false);
        let has_body = req.get_bool("has_body").unwrap_or(false);
        let raw_body = req.get_str("raw_body").unwrap_or("");
        let extra = collect_str_array(req, "headers");

        let Some(url) = api_url(api_base, ep) else {
            return fallback_json();
        };

        let (hdrs, body_opt) = if has_body {
            (base_write_headers(token, &extra), Some(raw_body.as_bytes()))
        } else if matches!(method, "POST" | "PUT" | "PATCH") {
            (base_write_headers(token, &extra), None)
        } else {
            (
                base_headers(token, "application/vnd.github+json", &extra),
                None,
            )
        };

        let resp = match client.request(method, &url, &hdrs, body_opt) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        let out = format_api_output(resp.status, &resp.headers, &resp.body, include, silent);
        ok_result(0, out, String::new())
    }

    fn exec_api_graphql_mutation(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let query = req.get_str("query").unwrap_or("");
        if !is_confirmed_graphql_mutation(query) {
            return fallback_json();
        }
        let include = req.get_bool("include").unwrap_or(false);
        let silent = req.get_bool("silent").unwrap_or(false);
        let extra = collect_str_array(req, "headers");
        let hdrs = base_write_headers(token, &extra);

        let body = build_graphql_body(req, query);
        let url = format!("{api_base}/graphql");
        let resp = match client.request("POST", &url, &hdrs, Some(body.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        graphql_result(req, &resp, include, silent)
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
        // Full pages: the endpoint mixes in pull requests, which are skipped.
        let mut url = format!("{api_base}/repos/{repo}/issues?state={state}&per_page=100");
        if let Some(l) = req.get_str("label") {
            url.push_str(&format!("&labels={}", pct_encode(l)));
        }
        if let Some(a) = req.get_str("assignee") {
            url.push_str(&format!("&assignee={}", pct_encode(a)));
        }
        let hdrs = base_headers(token, "application/vnd.github+json", &[]);
        let mut items = Vec::new();
        let read = each_page(client, url, &hdrs, api_base, |page| {
            for item in page.as_array().ok_or_else(fallback_json)? {
                // GitHub /issues endpoint also returns PRs; skip items with `pull_request` key
                if item.get("pull_request").is_some() {
                    continue;
                }
                items.push(project_issue(item, &fields).ok_or_else(fallback_json)?);
                if items.len() >= limit {
                    return Ok(true);
                }
            }
            Ok(false)
        });
        if let Err(reply) = read {
            return reply;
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
        // Only a single pull request carries these; gh reads them for a list.
        if fields
            .iter()
            .any(|f| matches!(*f, "additions" | "deletions" | "changedFiles"))
        {
            return fallback_json();
        }
        let state = req.get_str("state").unwrap_or("open");
        let api_state = if state == "merged" { "closed" } else { state };
        let limit = req.get_u64("limit").unwrap_or(30) as usize;
        // `merged` skips closed pull requests, so it reads full pages.
        let per_page = if state == "merged" {
            100
        } else {
            limit.min(100)
        };
        let mut url =
            format!("{api_base}/repos/{repo}/pulls?state={api_state}&per_page={per_page}");
        if let Some(b) = req.get_str("base") {
            url.push_str(&format!("&base={}", pct_encode(b)));
        }
        if let Some(h) = req.get_str("head") {
            url.push_str(&format!("&head={}", pct_encode(h)));
        }
        let hdrs = base_headers(token, "application/vnd.github+json", &[]);
        let mut items = Vec::new();
        let read = each_page(client, url, &hdrs, api_base, |page| {
            for item in page.as_array().ok_or_else(fallback_json)? {
                if state == "merged"
                    && item
                        .get("merged_at")
                        .map(|v| *v == Json::Null)
                        .unwrap_or(true)
                {
                    continue;
                }
                items.push(project_pr(item, &fields).ok_or_else(fallback_json)?);
                if items.len() >= limit {
                    return Ok(true);
                }
            }
            Ok(false)
        });
        if let Err(reply) = read {
            return reply;
        }
        let mut out = Json::Array(items).to_json_string();
        out.push('\n');
        ok_result(0, out, String::new())
    }

    /// Every entry of `key` in a paged object. The fallback when the API
    /// counts more entries than its pages held.
    fn all_entries(
        client: &mut CurlClient,
        url: String,
        hdrs: &[String],
        api_base: &str,
        key: &str,
    ) -> Result<Vec<Json>, Json> {
        let mut all = Vec::new();
        let mut total = 0;
        each_page(client, url, hdrs, api_base, |page| {
            let entries = page.get(key).and_then(|v| v.as_array());
            all.extend_from_slice(entries.ok_or_else(fallback_json)?);
            total = total.max(page.get_u64("total_count").unwrap_or(0));
            Ok(false)
        })?;
        if total > all.len() as u64 {
            return Err(fallback_json());
        }
        Ok(all)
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
        // Among others, `event` and `workflow` are not in the REST replies.
        if !fields.iter().all(|f| CHECK_FIELDS.contains(f)) {
            return fallback_json();
        }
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

        // gh shows both kinds: check runs and commit statuses.
        let commit = format!("{api_base}/repos/{repo}/commits/{sha}");
        let url = format!("{commit}/check-runs?per_page=100");
        let runs = match all_entries(client, url, &hdrs, api_base, "check_runs") {
            Ok(runs) => runs,
            Err(reply) => return reply,
        };
        // gh keeps the latest run per name, workflow and event. Without the
        // last two, rush cannot tell which of two equal names counts.
        let mut names = std::collections::HashSet::new();
        if !runs
            .iter()
            .all(|r| names.insert(r.get_str("name").unwrap_or("")))
        {
            return fallback_json();
        }
        // The combined status holds the latest status of each context.
        let url = format!("{commit}/status?per_page=100");
        let statuses = match all_entries(client, url, &hdrs, api_base, "statuses") {
            Ok(statuses) => statuses,
            // A token may lack this permission where gh's query has it.
            Err(reply)
                if reply
                    .get_str("stderr")
                    .is_some_and(|e| e.contains("(HTTP 403)")) =>
            {
                return fallback_json()
            }
            Err(reply) => return reply,
        };
        // gh reports "no checks" as an error.
        if runs.is_empty() && statuses.is_empty() {
            return fallback_json();
        }

        let items: Vec<Json> = runs
            .iter()
            .map(|run| project_check_run(run, &fields))
            .chain(statuses.iter().map(|s| project_status(s, &fields)))
            .collect();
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

    const CHECK_FIELDS: [&str; 7] = [
        "name",
        "state",
        "bucket",
        "startedAt",
        "completedAt",
        "link",
        "description",
    ];

    /// gh's buckets, by the upper case state of a check run or commit status.
    fn check_bucket(state: &str) -> &'static str {
        match state {
            "SUCCESS" => "pass",
            "SKIPPED" | "NEUTRAL" => "skipping",
            "ERROR" | "FAILURE" | "TIMED_OUT" | "ACTION_REQUIRED" => "fail",
            "CANCELLED" => "cancel",
            _ => "pending",
        }
    }

    /// `fields` holds only names of [`CHECK_FIELDS`].
    fn project_check_run(run: &Json, fields: &[&str]) -> Json {
        let state = run
            .get_str("conclusion")
            .filter(|s| !s.is_empty())
            .or_else(|| run.get_str("status"))
            .unwrap_or("")
            .to_ascii_uppercase();
        let entry = |f: &str| match f {
            "name" => run.get("name").cloned().unwrap_or(Json::Str(String::new())),
            "state" => Json::Str(state.clone()),
            "bucket" => Json::Str(check_bucket(&state).into()),
            "startedAt" => run.get("started_at").cloned().unwrap_or(Json::Null),
            "completedAt" => run.get("completed_at").cloned().unwrap_or(Json::Null),
            "link" => run
                .get("html_url")
                .cloned()
                .unwrap_or(Json::Str(String::new())),
            _ => run
                .get("output")
                .and_then(|o| o.get("summary"))
                .cloned()
                .unwrap_or(Json::Str(String::new())),
        };
        Json::Object(fields.iter().map(|&f| (f.to_string(), entry(f))).collect())
    }

    /// A commit status as gh lists it among the checks.
    fn project_status(status: &Json, fields: &[&str]) -> Json {
        let state = status.get_str("state").unwrap_or("").to_ascii_uppercase();
        let text = |key: &str| Json::Str(status.get_str(key).unwrap_or("").into());
        let entry = |f: &str| match f {
            "name" => text("context"),
            "state" => Json::Str(state.clone()),
            "bucket" => Json::Str(check_bucket(&state).into()),
            // gh has no times for a commit status.
            "startedAt" | "completedAt" => Json::Str("0001-01-01T00:00:00Z".into()),
            "link" => text("target_url"),
            _ => text("description"),
        };
        Json::Object(fields.iter().map(|&f| (f.to_string(), entry(f))).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use std::io::{Read, Write};
    #[cfg(target_os = "macos")]
    use std::net::TcpListener;
    #[cfg(target_os = "macos")]
    use std::sync::Mutex;
    #[cfg(target_os = "macos")]
    use std::thread;

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    fn mk_vars(pairs: &[(&str, &str)]) -> HashMap<String, Var> {
        let mut m = HashMap::new();
        for (k, v) in pairs {
            m.insert(
                (*k).to_string(),
                Var {
                    val: (*v).to_string(),
                    exported: true,
                    readonly: false,
                },
            );
        }
        m
    }

    #[test]
    fn gh_parsers_and_helpers_coverage() {
        let tmp = std::env::temp_dir().join(format!("rush-gh-parse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let body_file = tmp.join("body.txt");
        std::fs::write(&body_file, "file body content").unwrap();
        let input_file = tmp.join("input.json");
        std::fs::write(&input_file, r#"{"hello":"world"}"#).unwrap();

        let cwd = tmp.to_str().unwrap();
        let vars = mk_vars(&[("GH_REPO", "org/repo"), ("GH_TOKEN", "tok")]);

        // Helper functions
        assert_eq!(parse_bool_opt("true"), Some(true));
        assert_eq!(parse_bool_opt("false"), Some(false));
        assert_eq!(parse_bool_opt("maybe"), None);
        assert_eq!(
            parse_git_remote_url("https://github.com/org/repo.git"),
            Some("org/repo".to_string())
        );
        assert_eq!(
            parse_git_remote_url("git@github.com:org/repo.git"),
            Some("org/repo".to_string())
        );
        assert_eq!(
            parse_git_remote_url("ssh://git@github.com/org/repo.git"),
            Some("org/repo".to_string())
        );
        assert_eq!(parse_git_remote_url("not-a-url"), None);

        // Global rejections
        assert!(parse_gh_args(&[], cwd, &vars, &[]).is_none());
        assert!(parse_gh_args(&sv(&["issue", "list", "--web"]), cwd, &vars, &[]).is_none());
        assert!(parse_gh_args(
            &sv(&["issue", "list", "--template", "{{.}}"]),
            cwd,
            &vars,
            &[]
        )
        .is_none());
        assert!(parse_gh_args(&sv(&["unknown"]), cwd, &vars, &[]).is_none());
        assert!(try_run_gh_via_daemon(&[], cwd, &vars, &[], None).is_none());
        assert!(try_run_gh_via_daemon(&sv(&["git", "status"]), cwd, &vars, &[], None).is_none());
        assert!(try_run_gh_via_daemon(
            &sv(&["gh", "issue", "list"]),
            cwd,
            &vars,
            &[("RUSH_EXTERNAL".into(), "1".into())],
            None
        )
        .is_none());

        // gh api variants
        assert!(parse_gh_args(
            &sv(&[
                "api",
                "repos/{owner}/{repo}/issues",
                "-H",
                "X-Test: 1",
                "--hostname",
                "ghe.local",
                "-q",
                ".title"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "api",
                "-X",
                "POST",
                "repos/org/repo/issues",
                "-f",
                "title=Bug",
                "-F",
                "draft=true",
                "-F",
                "num=42",
                "-F",
                "nil=null",
                "-F",
                &format!("body=@{}", body_file.display()),
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "api",
                "-X",
                "PATCH",
                "repos/org/repo/issues/1",
                "--input",
                input_file.to_str().unwrap()
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&["api", "graphql", "-f", "query=query { viewer { login } }"]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "api",
                "graphql",
                "-f",
                "query=mutation { closeIssue(input:{}) { clientMutationId } }",
                "-F",
                "n=1"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(&sv(&["api", "--paginate", "repos/a/b"]), cwd, &vars, &[]).is_some());
        assert!(parse_gh_args(&sv(&["api", "--slurp", "repos/a/b"]), cwd, &vars, &[]).is_none());

        // issue view / list / comment / create / edit / close
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "view",
                "12",
                "-R",
                "org/repo",
                "--json",
                "number,title,body,state,url,author,labels,createdAt,updatedAt,closedAt",
                "--jq",
                ".title"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "list",
                "-R",
                "org/repo",
                "--state",
                "all",
                "--label",
                "bug",
                "--assignee",
                "alice",
                "--limit",
                "10",
                "--json",
                "number,title,state"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "comment",
                "12",
                "-R",
                "org/repo",
                "--body-file",
                body_file.to_str().unwrap()
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "create",
                "-R",
                "org/repo",
                "--title",
                "T",
                "--body",
                "B",
                "--label",
                "bug,p1",
                "--assignee",
                "alice"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "edit",
                "12",
                "-R",
                "org/repo",
                "--title",
                "New",
                "--body",
                "Body",
                "--add-label",
                "l1",
                "--remove-label",
                "l2",
                "--add-assignee",
                "a1",
                "--remove-assignee",
                "a2"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "close",
                "12",
                "-R",
                "org/repo",
                "--reason",
                "not_planned",
                "--comment",
                "closing"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());

        // pr view / list / checks / diff / create / merge
        assert!(parse_gh_args(
            &sv(&[
                "pr",
                "view",
                "7",
                "-R",
                "org/repo",
                "--json",
                "number,title,body,state,url,author,labels,assignees,headRefName,baseRefName,isDraft,mergeable,mergeStateStatus,mergedAt,createdAt,updatedAt,closedAt"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "pr",
                "list",
                "-R",
                "org/repo",
                "--state",
                "merged",
                "--base",
                "main",
                "--head",
                "feat",
                "--limit",
                "5",
                "--json",
                "number,title,state"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "pr",
                "checks",
                "7",
                "-R",
                "org/repo",
                "--json",
                "name,state,bucket,startedAt,completedAt,link,description"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(
            parse_gh_args(&sv(&["pr", "diff", "7", "-R", "org/repo"]), cwd, &vars, &[]).is_some()
        );
        assert!(parse_gh_args(
            &sv(&[
                "pr", "create", "-R", "org/repo", "--title", "PR", "--body", "Desc", "--base",
                "main", "--head", "feat", "--draft"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "pr",
                "merge",
                "7",
                "-R",
                "org/repo",
                "--squash",
                "--delete-branch",
                "--auto",
                "--subject",
                "Subj",
                "--body",
                "Msg",
                "--match-head-commit",
                "deadbeef"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        // Missing merge method -> fallback
        assert!(parse_gh_args(
            &sv(&["pr", "merge", "7", "-R", "org/repo"]),
            cwd,
            &vars,
            &[]
        )
        .is_none());

        // Exercise =value flag forms, repo/branch detection from real .git dir, and fallbacks
        let git_dir = tmp.join("repo/.git");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/feature-95\n").unwrap();
        std::fs::write(
            git_dir.join("config"),
            "[remote \"origin\"]\n\turl = git@github.com:org/detected.git\n",
        )
        .unwrap();
        let repo_cwd = tmp.join("repo");
        let repo_cwd_s = repo_cwd.to_str().unwrap();
        let no_repo_vars = mk_vars(&[("GH_TOKEN", "tok")]);
        assert!(parse_gh_args(
            &sv(&[
                "pr",
                "create",
                "--title=Auto",
                "--body=Body",
                "--base=main",
                "--draft"
            ]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "api",
                "--method=POST",
                "--header=X-A: 1",
                "--hostname=ghe.local",
                "--raw-field=a=1",
                "--field=b=true",
                "repos/{owner}/{repo}/issues?state=open"
            ]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&["api", "--jq=.id", "repos/{owner}/{repo}/issues/1"]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&["api", "-i", "repos/a/b"]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "edit",
                "12",
                "--repo=org/repo",
                "--title=New",
                "--body=B",
                "--add-label=l1",
                "--remove-label=l2",
                "--add-assignee=a1",
                "--remove-assignee=a2"
            ]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "create",
                "--repo=org/repo",
                "--title=T",
                "--body-file",
                body_file.to_str().unwrap(),
                "--label=bug",
                "--assignee=alice"
            ]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "pr",
                "merge",
                "7",
                "--repo=org/repo",
                "--rebase",
                "--subject=S",
                "--body=B",
                "--match-head-commit=abc"
            ]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&["pr", "merge", "7", "--repo=org/repo", "--merge"]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        // Linked worktree .git file detection (issue list + pr create + pr list = forms + GH_ENTERPRISE_TOKEN)
        let wt_dir = tmp.join("wt");
        std::fs::create_dir_all(&wt_dir).unwrap();
        std::fs::write(
            wt_dir.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "list",
                "--json=number,title",
                "--state=closed",
                "--limit=5"
            ]),
            wt_dir.to_str().unwrap(),
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "pr",
                "list",
                "--repo=org/repo",
                "--state=all",
                "--limit=10",
                "-B",
                "main",
                "-H",
                "feat",
                "--json=number,title"
            ]),
            wt_dir.to_str().unwrap(),
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&["pr", "create", "--title=WT PR", "--body=Desc",]),
            wt_dir.to_str().unwrap(),
            &no_repo_vars,
            &[]
        )
        .is_some());
        // api with --input (GraphQL + POST with -f query params)
        let ent_vars = mk_vars(&[
            ("GH_HOST", "ghe.local"),
            ("GH_ENTERPRISE_TOKEN", "ghe_tok_123"),
        ]);
        let gql_in = tmp.join("gql.json");
        std::fs::write(&gql_in, r#"{"query":"query { viewer { login } }"}"#).unwrap();
        assert!(parse_gh_args(
            &sv(&["api", "graphql", "--input", gql_in.to_str().unwrap()]),
            repo_cwd_s,
            &ent_vars,
            &[]
        )
        .is_some());
        let gql_mut = tmp.join("gql_mut.json");
        std::fs::write(&gql_mut, r#"{"query":"mutation { noop { id } }"}"#).unwrap();
        assert!(parse_gh_args(
            &sv(&["api", "graphql", "--input", gql_mut.to_str().unwrap()]),
            repo_cwd_s,
            &ent_vars,
            &[]
        )
        .is_some());
        // Duplicate --input returns None
        assert!(parse_gh_args(
            &sv(&[
                "api",
                "graphql",
                "--input",
                gql_in.to_str().unwrap(),
                "--input",
                gql_mut.to_str().unwrap()
            ]),
            repo_cwd_s,
            &ent_vars,
            &[]
        )
        .is_none());
        // Attached -f and -F on POST
        assert!(parse_gh_args(
            &sv(&[
                "api",
                "-X",
                "POST",
                "-ftitle=hello",
                "-Fdraft=true",
                "repos/org/repo/issues"
            ]),
            repo_cwd_s,
            &ent_vars,
            &[]
        )
        .is_some());
        let post_in = tmp.join("post.json");
        std::fs::write(&post_in, r#"{"title":"hi"}"#).unwrap();
        assert!(parse_gh_args(
            &sv(&[
                "api",
                "-X",
                "POST",
                "--input",
                post_in.to_str().unwrap(),
                "-f",
                "state=open",
                "-F",
                "per_page=10",
                "repos/org/repo/issues"
            ]),
            repo_cwd_s,
            &ent_vars,
            &[]
        )
        .is_some());

        // parse_typed_api_field & parse_pr_merge / parse_issue_edit short flags
        assert_eq!(
            parse_typed_api_field("true", repo_cwd_s, &no_repo_vars, &[]),
            Some(Json::Bool(true))
        );
        assert_eq!(
            parse_typed_api_field("false", repo_cwd_s, &no_repo_vars, &[]),
            Some(Json::Bool(false))
        );
        assert_eq!(
            parse_typed_api_field("null", repo_cwd_s, &no_repo_vars, &[]),
            Some(Json::Null)
        );
        assert_eq!(
            parse_typed_api_field("42", repo_cwd_s, &no_repo_vars, &[]),
            Some(Json::Int(42))
        );
        assert_eq!(
            parse_typed_api_field("-7", repo_cwd_s, &no_repo_vars, &[]),
            Some(Json::Int(-7))
        );
        assert_eq!(
            parse_typed_api_field("hello", repo_cwd_s, &no_repo_vars, &[]),
            Some(Json::Str("hello".into()))
        );
        assert_eq!(
            parse_typed_api_field(
                &format!("@{}", body_file.display()),
                repo_cwd_s,
                &no_repo_vars,
                &[]
            ),
            Some(Json::Str("file body content".into()))
        );
        assert_eq!(
            parse_typed_api_field("{owner}", repo_cwd_s, &no_repo_vars, &[]),
            Some(Json::Str("org".into()))
        );
        assert_eq!(
            parse_typed_api_field("{repo}", repo_cwd_s, &no_repo_vars, &[]),
            Some(Json::Str("detected".into()))
        );
        // api -X GET graphql returns None
        assert!(parse_gh_args(
            &sv(&["api", "-X", "GET", "graphql", "-f", "query={viewer{login}}"]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_none());

        // Table-driven fallback matrix: verify unsupported/malformed gh CLI forms cleanly return None
        let fallback_cases: &[&[&str]] = &[
            &[],
            &["auth", "status"],
            &["issue"],
            &["issue", "unknown"],
            &["issue", "view"],
            &[
                "issue", "view", "notnum", "-R", "org/repo", "--json", "number",
            ],
            &["issue", "view", "12", "-R", "org/repo"],
            &["issue", "view", "12", "-R", "org/repo", "--unknown"],
            &[
                "issue",
                "view",
                "12",
                "-R",
                "org/repo",
                "--json",
                "number",
                "--jq",
                "unsupported | map(.)",
            ],
            &["issue", "list", "-R", "org/repo"],
            &[
                "issue", "list", "-R", "org/repo", "--json", "number", "--limit", "bad",
            ],
            &[
                "issue",
                "list",
                "-R",
                "org/repo",
                "--json",
                "number",
                "--unknown",
            ],
            &[
                "issue",
                "list",
                "-R",
                "org/repo",
                "--json",
                "number",
                "--jq",
                "def f: .; f",
            ],
            &["issue", "create", "-R", "org/repo"],
            &["issue", "create", "-R", "org/repo", "--title", "T", "--web"],
            &[
                "issue",
                "create",
                "-R",
                "org/repo",
                "--title",
                "T",
                "--body-file",
                "/nonexistent/x",
            ],
            &[
                "issue",
                "create",
                "-R",
                "org/repo",
                "--title",
                "T",
                "--body",
                "B",
                "--unknown",
            ],
            &["issue", "comment", "-R", "org/repo"],
            &["issue", "comment", "abc", "-R", "org/repo", "--body", "hi"],
            &["issue", "comment", "12", "-R", "org/repo", "--web"],
            &[
                "issue",
                "comment",
                "12",
                "-R",
                "org/repo",
                "--body-file",
                "/nonexistent/x",
            ],
            &["issue", "edit"],
            &["issue", "edit", "abc", "-R", "org/repo", "--title", "T"],
            &["issue", "edit", "12", "-R", "org/repo"],
            &["issue", "edit", "12", "-R", "org/repo", "--unknown"],
            &["issue", "close"],
            &["issue", "close", "abc", "-R", "org/repo"],
            &[
                "issue", "close", "12", "-R", "org/repo", "--reason", "bogus",
            ],
            &["issue", "close", "12", "-R", "org/repo", "--unknown"],
            &["pr"],
            &["pr", "unknown"],
            &["pr", "view"],
            &["pr", "view", "abc", "-R", "org/repo", "--json", "number"],
            &["pr", "view", "7", "-R", "org/repo"],
            &[
                "pr",
                "view",
                "7",
                "-R",
                "org/repo",
                "--json",
                "number",
                "--unknown",
            ],
            &[
                "pr",
                "view",
                "7",
                "-R",
                "org/repo",
                "--json",
                "number",
                "--jq",
                "def f: .; f",
            ],
            &["pr", "list", "-R", "org/repo"],
            &[
                "pr", "list", "-R", "org/repo", "--json", "number", "--limit", "bad",
            ],
            &[
                "pr",
                "list",
                "-R",
                "org/repo",
                "--json",
                "number",
                "--unknown",
            ],
            &[
                "pr",
                "list",
                "-R",
                "org/repo",
                "--json",
                "number",
                "--jq",
                "def f: .; f",
            ],
            &["pr", "diff"],
            &["pr", "diff", "abc", "-R", "org/repo"],
            &["pr", "diff", "7", "-R", "org/repo", "--color", "always"],
            &["pr", "checks"],
            &["pr", "checks", "abc", "-R", "org/repo", "--json", "name"],
            &["pr", "checks", "7", "-R", "org/repo"],
            &[
                "pr", "checks", "7", "-R", "org/repo", "--json", "name", "--watch",
            ],
            &["pr", "create", "-R", "org/repo"],
            &["pr", "create", "-R", "org/repo", "--title", "T", "--web"],
            &[
                "pr", "create", "-R", "org/repo", "--title", "T", "--body", "B", "--fill",
            ],
            &["pr", "merge"],
            &["pr", "merge", "abc", "-R", "org/repo", "--squash"],
            &["pr", "merge", "7", "-R", "org/repo"],
            &["pr", "merge", "7", "-R", "org/repo", "--squash", "--merge"],
            &["pr", "merge", "7", "-R", "org/repo", "--squash", "--admin"],
            &[
                "pr",
                "merge",
                "7",
                "-R",
                "org/repo",
                "--squash",
                "--unknown",
            ],
            &["api"],
            &["api", "--paginate", "-X", "POST", "repos/a/b"],
            &[
                "api",
                "--paginate",
                "graphql",
                "-f",
                "query={viewer{login}}",
            ],
            &["api", "-i", "-q", ".id", "repos/a/b"],
            &["api", "-q", "def f: .; f", "repos/a/b"],
            &["api", "-X", "PATCH", "-q", ".id", "repos/a/b"],
            &["api", "-X", "HEAD", "repos/a/b"],
            &["api", "--input", "/nonexistent/in.json", "repos/a/b"],
            &["api", "--unknown", "repos/a/b"],
            &["api", "graphql", "-f", "query=subscription { x }"],
            &["api", "graphql", "-f", "notquery=1"],
            &["api", "-f", "noequals", "repos/a/b"],
            &["api", "-F", "noequals", "repos/a/b"],
        ];
        for case in fallback_cases {
            assert!(
                parse_gh_args(&sv(case), repo_cwd_s, &no_repo_vars, &[]).is_none(),
                "expected fallback None for gh {case:?}"
            );
        }

        // Exercise try_run_gh_via_daemon guard + host/token resolution branches (github.com + GHE)
        assert!(try_run_gh_via_daemon(&[], repo_cwd_s, &no_repo_vars, &[], None).is_none());
        assert!(try_run_gh_via_daemon(
            &sv(&["notgh", "api", "x"]),
            repo_cwd_s,
            &no_repo_vars,
            &[],
            None
        )
        .is_none());
        let ext_vars = mk_vars(&[("RUSH_EXTERNAL", "1")]);
        assert!(try_run_gh_via_daemon(
            &sv(&["gh", "api", "repos/a/b"]),
            repo_cwd_s,
            &ext_vars,
            &[],
            None
        )
        .is_none());
        let gh_vars = mk_vars(&[("GH_TOKEN", "ghp_tok")]);
        let _ = try_run_gh_via_daemon(
            &sv(&["gh", "api", "repos/a/b"]),
            repo_cwd_s,
            &gh_vars,
            &[],
            None,
        );
        let _ = try_run_gh_via_daemon(
            &sv(&["gh", "api", "--hostname", "ghe.local", "repos/a/b"]),
            repo_cwd_s,
            &ent_vars,
            &[],
            None,
        );
        // Attached -q, -X, -H on gh api + relative .git file with commondir
        assert!(parse_gh_args(
            &sv(&["api", "-q.id", "-HAccept: application/json", "repos/a/b"]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&["api", "-XPOST", "-HAccept: application/json", "repos/a/b"]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        let wt_rel = tmp.join("wt_rel");
        let wt_meta = tmp.join("wt_meta");
        std::fs::create_dir_all(&wt_rel).unwrap();
        std::fs::create_dir_all(&wt_meta).unwrap();
        std::fs::write(wt_rel.join(".git"), "gitdir: ../wt_meta\n").unwrap();
        std::fs::write(wt_meta.join("HEAD"), "ref: refs/heads/rel-feat\n").unwrap();
        std::fs::write(wt_meta.join("commondir"), "../repo/.git\n").unwrap();
        assert!(parse_gh_args(
            &sv(&["issue", "list", "--json", "number"]),
            wt_rel.to_str().unwrap(),
            &no_repo_vars,
            &[]
        )
        .is_some());

        // Pass 15: pure helper coverage (parse_bool_opt, has_special_assignee, is_numeric_id,
        // normalize_repo_slug, parse_git_remote_url, pct_encode, is_confirmed_graphql_query/mutation)
        assert_eq!(parse_bool_opt("true"), Some(true));
        assert_eq!(parse_bool_opt("false"), Some(false));
        assert_eq!(parse_bool_opt("maybe"), None);
        assert!(has_special_assignee(&["@me".to_string()]));
        assert!(!has_special_assignee(&["alice".to_string()]));
        assert!(is_numeric_id("123"));
        assert!(!is_numeric_id(""));
        assert!(!is_numeric_id("abc"));
        assert_eq!(
            normalize_repo_slug("org/repo"),
            Some("org/repo".to_string())
        );
        assert_eq!(
            normalize_repo_slug("https://github.com/org/repo.git"),
            Some("org/repo".to_string())
        );
        assert!(normalize_repo_slug("invalid").is_none());
        assert_eq!(
            parse_git_remote_url("git@github.com:org/repo.git"),
            Some("org/repo".to_string())
        );
        assert_eq!(
            parse_git_remote_url("ssh://git@github.com/org/repo.git"),
            Some("org/repo".to_string())
        );
        assert_eq!(
            parse_git_remote_url("https://github.com/org/repo"),
            Some("org/repo".to_string())
        );
        assert!(parse_git_remote_url("not-a-url").is_none());
        assert_eq!(pct_encode("a b/c?d=1&e=2"), "a%20b%2Fc%3Fd%3D1%26e%3D2");
        assert!(is_confirmed_graphql_query(
            "# comment\n  query Q { viewer { login } }"
        ));
        assert!(is_confirmed_graphql_query("{ viewer { login } }"));
        assert!(!is_confirmed_graphql_query("mutation M { x }"));
        assert!(is_confirmed_graphql_mutation("# c\nmutation M { x }"));
        assert!(!is_confirmed_graphql_mutation("query Q { x }"));
        assert!(!is_confirmed_graphql_mutation("subscription S { x }"));
        assert!(parse_gh_args(
            &sv(&["pr", "merge", "7", "-R", "org/repo", "-s", "-d", "-t", "Subj", "-b", "Body"]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&["pr", "merge", "7", "-R", "org/repo", "-m", "--auto"]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&["pr", "merge", "7", "-R", "org/repo", "-r"]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_some());
        assert!(parse_gh_args(
            &sv(&[
                "issue",
                "edit",
                "12",
                "-R",
                "org/repo",
                "-t",
                "NewT",
                "-b",
                "NewB",
                "-F",
                body_file.to_str().unwrap()
            ]),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        )
        .is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn gh_daemon_read_and_write_mock_http() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = std::sync::Arc::clone(&stop);

        let srv = thread::spawn(move || {
            while !stop_srv.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_srv.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let mut raw = Vec::with_capacity(4096);
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                raw.extend_from_slice(&buf[..n]);
                let req = String::from_utf8_lossy(&raw);
                let first = req.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");
                let body_in = req.split("\r\n\r\n").nth(1).unwrap_or("");

                let (status, ctype, body) = match (method, path) {
                    ("GET", "/repos/org/repo/issues/12") => (
                        "200 OK",
                        "application/json",
                        r#"{"number":12,"title":"Fix bug","body":"desc","state":"open","html_url":"https://github.com/org/repo/issues/12","user":{"login":"alice"},"labels":[{"name":"bug","description":"d","color":"f00"}],"assignees":[{"login":"bob"}],"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z","closed_at":null,"state_reason":null,"milestone":{"title":"v1"}}"#,
                    ),
                    ("GET", p) if p.starts_with("/repos/org/repo/issues?") => (
                        "200 OK",
                        "application/json",
                        r#"[{"number":12,"title":"Fix bug","state":"open","html_url":"https://github.com/org/repo/issues/12","user":{"login":"alice"},"labels":[],"assignees":[]},{"number":99,"title":"Is PR","state":"open","pull_request":{"url":"x"}}]"#,
                    ),
                    ("GET", "/repos/org/repo/pulls/7")
                        if req.contains("application/vnd.github.v3.diff") =>
                    {
                        ("200 OK", "text/plain", "diff --git a/a b/a\n+hello\n")
                    }
                    ("GET", "/repos/org/repo/pulls/7") => (
                        "200 OK",
                        "application/json",
                        r#"{"number":7,"node_id":"PR_node7","title":"Add feat","body":"pr body","state":"open","draft":true,"html_url":"https://github.com/org/repo/pull/7","user":{"login":"alice"},"labels":[{"name":"feat"}],"assignees":[{"login":"bob"}],"head":{"ref":"feat-x","sha":"abc123"},"base":{"ref":"main"},"mergeable":true,"mergeable_state":"clean","merged_at":null,"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z","closed_at":null}"#,
                    ),
                    ("GET", p) if p.starts_with("/repos/org/repo/pulls?") => (
                        "200 OK",
                        "application/json",
                        r#"[{"number":7,"title":"Add feat","state":"closed","merged_at":"2026-01-03T00:00:00Z","html_url":"https://github.com/org/repo/pull/7","head":{"ref":"feat-x"},"base":{"ref":"main"},"user":{"login":"alice"},"labels":[],"assignees":[]}]"#,
                    ),
                    ("GET", p) if p.starts_with("/repos/org/repo/commits/abc123/status") => (
                        "200 OK",
                        "application/json",
                        r#"{"total_count":0,"statuses":[]}"#,
                    ),
                    ("GET", p) if p.starts_with("/repos/org/repo/commits/abc123/check-runs") => (
                        "200 OK",
                        "application/json",
                        r#"{"check_runs":[{"name":"ci","status":"completed","conclusion":"success","started_at":"2026-01-01T00:00:00Z","completed_at":"2026-01-01T00:01:00Z","html_url":"https://ci","output":{"summary":"ok"}},{"name":"lint","status":"completed","conclusion":"failure"},{"name":"skip","status":"completed","conclusion":"skipped"},{"name":"cancel","status":"completed","conclusion":"cancelled"},{"name":"pending","status":"in_progress","conclusion":null},{"name":"neut","status":"completed","conclusion":"neutral"}]}"#,
                    ),
                    ("GET", "/repos/bad/repo/issues/1") => {
                        ("200 OK", "application/json", "not-json")
                    }
                    ("GET", p) if p.starts_with("/repos/bad/repo/issues?") => {
                        ("200 OK", "application/json", "not-json")
                    }
                    ("GET", "/repos/bad/repo/pulls/1") => {
                        ("200 OK", "application/json", "not-json")
                    }
                    ("GET", p) if p.starts_with("/repos/bad/repo/pulls?") => {
                        ("200 OK", "application/json", "not-json")
                    }
                    ("POST", "/repos/org/repo/issues/12/comments") => (
                        "201 Created",
                        "application/json",
                        r#"{"html_url":"https://github.com/org/repo/issues/12#issuecomment-1"}"#,
                    ),
                    ("POST", "/repos/org/repo/issues") => (
                        "201 Created",
                        "application/json",
                        r#"{"html_url":"https://github.com/org/repo/issues/13"}"#,
                    ),
                    ("PATCH", "/repos/org/repo/issues/12") => (
                        "200 OK",
                        "application/json",
                        r#"{"html_url":"https://github.com/org/repo/issues/12"}"#,
                    ),
                    ("POST", "/repos/org/repo/issues/12/labels") => {
                        ("200 OK", "application/json", r#"[{"name":"l1"}]"#)
                    }
                    ("DELETE", "/repos/org/repo/issues/12/labels/l2") => {
                        ("200 OK", "application/json", r#"[]"#)
                    }
                    ("POST", "/repos/org/repo/issues/12/assignees") => (
                        "201 Created",
                        "application/json",
                        r#"{"assignees":[{"login":"a1"}]}"#,
                    ),
                    ("DELETE", "/repos/org/repo/issues/12/assignees") => {
                        ("200 OK", "application/json", r#"{"assignees":[]}"#)
                    }
                    ("GET", "/repos/org/repo") => {
                        ("200 OK", "application/json", r#"{"default_branch":"main"}"#)
                    }
                    ("POST", "/repos/org/repo/pulls") => (
                        "201 Created",
                        "application/json",
                        r#"{"html_url":"https://github.com/org/repo/pull/8"}"#,
                    ),
                    ("PUT", "/repos/org/repo/pulls/7/merge") => (
                        "200 OK",
                        "application/json",
                        r#"{"merged":true,"message":"Pull Request successfully merged"}"#,
                    ),
                    ("DELETE", "/repos/org/repo/git/refs/heads/feat-x") => {
                        ("204 No Content", "application/json", "")
                    }
                    ("POST", "/graphql") if body_in.contains("PR_err") => (
                        "200 OK",
                        "application/json",
                        r#"{"errors":[{"message":"auto-merge not allowed"}]}"#,
                    ),
                    ("POST", "/graphql") if body_in.contains("enablePullRequestAutoMerge") => (
                        "200 OK",
                        "application/json",
                        r#"{"data":{"enablePullRequestAutoMerge":{"pullRequest":{"number":7}}}}"#,
                    ),
                    ("GET", "/repos/org/repo/pulls/999") => (
                        "200 OK",
                        "application/json",
                        r#"{"number":999,"node_id":"PR_err","title":"Err PR","state":"open","head":{"ref":"bad","sha":"dead"},"base":{"ref":"main"}}"#,
                    ),
                    ("PATCH", "/repos/org/repo/issues/999") => (
                        "422 Unprocessable Entity",
                        "application/json",
                        r#"{"message":"Validation Failed"}"#,
                    ),
                    ("POST", "/repos/org/repo/issues/999/labels") => (
                        "422 Unprocessable Entity",
                        "application/json",
                        r#"{"message":"Label error"}"#,
                    ),
                    ("DELETE", "/repos/org/repo/issues/999/labels/l2") => (
                        "404 Not Found",
                        "application/json",
                        r#"{"message":"Not Found"}"#,
                    ),
                    ("POST", "/repos/org/repo/issues/999/assignees") => (
                        "422 Unprocessable Entity",
                        "application/json",
                        r#"{"message":"Assignee error"}"#,
                    ),
                    ("DELETE", "/repos/org/repo/issues/999/assignees") => (
                        "422 Unprocessable Entity",
                        "application/json",
                        r#"{"message":"Unassign error"}"#,
                    ),
                    ("POST", "/repos/org/repo/issues/999/comments") => (
                        "422 Unprocessable Entity",
                        "application/json",
                        r#"{"message":"Comment error"}"#,
                    ),
                    ("GET", "/repos/org/repo/issues/999") => (
                        "404 Not Found",
                        "application/json",
                        r#"{"message":"Not Found"}"#,
                    ),
                    ("GET", "/repos/org/repo/pulls/998") => (
                        "404 Not Found",
                        "application/json",
                        r#"{"message":"Not Found"}"#,
                    ),
                    ("PUT", "/repos/org/repo/pulls/999/merge") => (
                        "405 Method Not Allowed",
                        "application/json",
                        r#"{"message":"Pull Request is not mergeable"}"#,
                    ),
                    ("POST", "/graphql") => (
                        "200 OK",
                        "application/json",
                        r#"{"data":{"viewer":{"login":"alice"}}}"#,
                    ),
                    ("GET", "/repos/org/repo/paginated") => {
                        ("200 OK", "application/json", r#"[{"number":1}]"#)
                    }
                    ("GET", "/repos/org/repo/paginated?page=2") => {
                        ("200 OK", "application/json", r#"[{"number":2}]"#)
                    }
                    ("PUT", "/repos/org/repo/pulls/888/merge") => (
                        "200 OK",
                        "application/json",
                        r#"{"merged":true,"message":"merged"}"#,
                    ),
                    ("GET", "/repos/org/repo/pulls/888") => (
                        "200 OK",
                        "application/json",
                        r#"{"number":888,"node_id":"PR_888","title":"Del Fail","state":"open","head":{"ref":"bad","sha":"abc"},"base":{"ref":"main"}}"#,
                    ),
                    ("DELETE", "/repos/org/repo/git/refs/heads/bad") => (
                        "422 Unprocessable Entity",
                        "application/json",
                        r#"{"message":"Reference does not exist"}"#,
                    ),
                    ("GET", p) if p.starts_with("/repos/err/repo/pulls?") => (
                        "404 Not Found",
                        "application/json",
                        r#"{"message":"Not Found"}"#,
                    ),
                    ("GET", p) if p.starts_with("/repos/err/repo/issues?") => (
                        "404 Not Found",
                        "application/json",
                        r#"{"message":"Not Found"}"#,
                    ),
                    ("GET", "/repos/err/repo") => (
                        "404 Not Found",
                        "application/json",
                        r#"{"message":"Not Found"}"#,
                    ),
                    ("POST", "/repos/err/repo/issues") => (
                        "422 Unprocessable Entity",
                        "application/json",
                        r#"{"message":"Issue create error"}"#,
                    ),
                    ("POST", "/repos/err/repo/pulls") => (
                        "422 Unprocessable Entity",
                        "application/json",
                        r#"{"message":"PR create error"}"#,
                    ),
                    ("GET", "/repos/org/repo/notfound") => (
                        "404 Not Found",
                        "application/json",
                        r#"{"message":"Not Found"}"#,
                    ),
                    _ => ("200 OK", "application/json", r#"{"ok":true}"#),
                };
                let extra_hdr = if path == "/repos/org/repo/paginated" {
                    format!("Link: <http://127.0.0.1:{port}/repos/org/repo/paginated?page=2>; rel=\"next\"\r\n")
                } else {
                    String::new()
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let prev_base = std::env::var("RUSH_GH_API_BASE").ok();
        std::env::set_var("RUSH_GH_API_BASE", &base);

        let cache: Mutex<HashMap<String, String>> = Mutex::new(HashMap::new());
        let mut client = crate::curl_ffi::CurlClient::new().expect("curl");
        let vars = mk_vars(&[("GH_TOKEN", "ghp_test123")]);
        let cwd = "/tmp";

        let mut run = |args: &[&str]| -> Json {
            let mut parsed = parse_gh_args(&sv(args), cwd, &vars, &[]).expect("parse");
            parsed
                .fields
                .push(("op".into(), Json::Str(parsed.op.into())));
            parsed
                .fields
                .push(("host".into(), Json::Str("github.com".into())));
            parsed
                .fields
                .push(("token".into(), Json::Str("ghp_test123".into())));
            let req = Json::Object(parsed.fields);
            if parsed.op == "gh_read" {
                handle_gh_read(&req, &mut client, &cache)
            } else {
                handle_gh_write(&req, &mut client, &cache)
            }
        };

        // 1. issue view + jq (including assignees)
        let r = run(&[
            "issue",
            "view",
            "12",
            "-R",
            "org/repo",
            "--json",
            "number,title,body,state,url,author,labels,assignees,createdAt,updatedAt,closedAt",
            "--jq",
            ".title",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert_eq!(r.get_str("stdout"), Some("Fix bug\n"));

        // 2. issue list (filters out PR #99)
        let r = run(&["issue", "list", "-R", "org/repo", "--json", "number,title"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let out = r.get_str("stdout").unwrap();
        assert!(out.contains("Fix bug") && !out.contains("Is PR"));

        // 3. pr view (all fields)
        let r = run(&[
            "pr",
            "view",
            "7",
            "-R",
            "org/repo",
            "--json",
            "number,title,body,state,url,author,labels,headRefName,baseRefName,isDraft,additions,deletions,changedFiles,mergedAt,createdAt,updatedAt,closedAt",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert!(r.get_str("stdout").unwrap().contains("feat-x"));

        // 4. pr list (merged filter)
        let r = run(&[
            "pr",
            "list",
            "-R",
            "org/repo",
            "--state",
            "merged",
            "--json",
            "number,title,state",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert!(r.get_str("stdout").unwrap().contains("MERGED"));

        // 5. pr checks
        let r = run(&[
            "pr",
            "checks",
            "7",
            "-R",
            "org/repo",
            "--json",
            "name,state,bucket,startedAt,completedAt,link,description",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert!(r.get_str("stdout").unwrap().contains("\"pass\""));

        // 6. pr diff
        let r = run(&["pr", "diff", "7", "-R", "org/repo"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 7. api GET + 404 + GraphQL query + GraphQL mutation + api POST
        let r = run(&["api", "repos/org/repo/issues/12", "-q", ".number"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert_eq!(r.get_str("stdout"), Some("12\n"));
        let r = run(&["api", "repos/org/repo/notfound"]);
        assert_eq!(r.get_i64("exit_code"), Some(1));
        let r = run(&["api", "graphql", "-f", "query=query { viewer { login } }"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert!(r.get_str("stdout").unwrap().contains("alice"));
        let r = run(&["api", "graphql", "-f", "query=mutation { noop { id } }"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&[
            "api",
            "-X",
            "POST",
            "repos/org/repo/issues",
            "-f",
            "title=Hello",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 8. issue comment, create, edit (all ops), close (with comment + reason)
        let r = run(&["issue", "comment", "12", "-R", "org/repo", "--body", "hi"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&[
            "issue", "create", "-R", "org/repo", "--title", "New", "--body", "Body",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&[
            "issue",
            "edit",
            "12",
            "-R",
            "org/repo",
            "--title",
            "Edited",
            "--add-label",
            "l1",
            "--remove-label",
            "l2",
            "--add-assignee",
            "a1",
            "--remove-assignee",
            "a2",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&[
            "issue",
            "close",
            "12",
            "-R",
            "org/repo",
            "--reason",
            "completed",
            "--comment",
            "done",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 9. pr create (fetching default_branch)
        let r = run(&[
            "pr", "create", "-R", "org/repo", "--title", "New PR", "--body", "Desc", "--head",
            "feat-x",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 10. pr merge (--squash --delete-branch) + pr merge (--auto --squash)
        let r = run(&[
            "pr",
            "merge",
            "7",
            "-R",
            "org/repo",
            "--squash",
            "--delete-branch",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["pr", "merge", "7", "-R", "org/repo", "--auto", "--squash"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 11. Unknown kind fallbacks, extra pr merge modes, pagination & cached token
        let r = run(&[
            "pr",
            "merge",
            "7",
            "-R",
            "org/repo",
            "--merge",
            "--subject",
            "S",
            "--body",
            "B",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&[
            "pr",
            "merge",
            "7",
            "-R",
            "org/repo",
            "--rebase",
            "--match-head-commit",
            "abc123",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["api", "--paginate", "repos/org/repo/paginated"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let out = r.get_str("stdout").unwrap();
        assert!(out.contains("\"number\":1") && out.contains("\"number\":2"));

        // 12. Error paths for issue edit, close, comment, view, pr view, pr diff, pr checks, pr merge (REST + GraphQL)
        assert_eq!(
            run(&["issue", "view", "999", "-R", "org/repo", "--json", "number"])
                .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["pr", "view", "998", "-R", "org/repo", "--json", "number"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["pr", "diff", "998", "-R", "org/repo"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["pr", "checks", "998", "-R", "org/repo", "--json", "name"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["issue", "comment", "999", "-R", "org/repo", "--body", "x"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["issue", "edit", "999", "-R", "org/repo", "--title", "E"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&[
                "issue",
                "edit",
                "999",
                "-R",
                "org/repo",
                "--add-label",
                "l1"
            ])
            .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&[
                "issue",
                "edit",
                "999",
                "-R",
                "org/repo",
                "--remove-label",
                "l2"
            ])
            .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&[
                "issue",
                "edit",
                "999",
                "-R",
                "org/repo",
                "--add-assignee",
                "a1"
            ])
            .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&[
                "issue",
                "edit",
                "999",
                "-R",
                "org/repo",
                "--remove-assignee",
                "a2"
            ])
            .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&[
                "issue",
                "close",
                "999",
                "-R",
                "org/repo",
                "--comment",
                "fail"
            ])
            .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["pr", "merge", "999", "-R", "org/repo", "--auto", "--squash"])
                .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["pr", "merge", "999", "-R", "org/repo", "--squash"]).get_i64("exit_code"),
            Some(1)
        );
        // pr merge --delete-branch where DELETE ref fails (422)
        let _ = run(&[
            "pr",
            "merge",
            "888",
            "-R",
            "org/repo",
            "--squash",
            "--delete-branch",
        ]);
        // pr list closed/all/base/head + 404 errors on pr list & issue list
        assert_eq!(
            run(&[
                "pr",
                "list",
                "-R",
                "org/repo",
                "--state",
                "all",
                "-B",
                "main",
                "-H",
                "feat-x",
                "--json",
                "number,title,state"
            ])
            .get_i64("exit_code"),
            Some(0)
        );
        assert_eq!(
            run(&["pr", "list", "-R", "err/repo", "--json", "number"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["issue", "list", "-R", "err/repo", "--json", "number"]).get_i64("exit_code"),
            Some(1)
        );
        // issue create / pr create / api POST error responses + --silent
        assert_eq!(
            run(&["issue", "create", "-R", "err/repo", "--title", "E", "--body", "B"])
                .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&[
                "pr", "create", "-R", "err/repo", "--title", "E", "--body", "B", "--head", "f",
                "--base", "main"
            ])
            .get_i64("exit_code"),
            Some(1)
        );
        // pr create without --base on err/repo -> default_branch GET 404 error
        assert_eq!(
            run(&["pr", "create", "-R", "err/repo", "--title", "E", "--body", "B", "--head", "f"])
                .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&[
                "api",
                "-X",
                "POST",
                "-f",
                "title=bad",
                "repos/err/repo/issues"
            ])
            .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&[
                "issue",
                "create",
                "-R",
                "org/repo",
                "--title",
                "New",
                "--body",
                "Body",
                "--label",
                "bug",
                "--assignee",
                "alice"
            ])
            .get_i64("exit_code"),
            Some(0)
        );
        assert_eq!(
            run(&["issue", "edit", "12", "-R", "org/repo", "--body", "NewBody"])
                .get_i64("exit_code"),
            Some(0)
        );
        assert_eq!(
            run(&["pr", "merge", "7", "-R", "org/repo", "--auto", "--rebase"]).get_i64("exit_code"),
            Some(0)
        );
        assert_eq!(
            run(&["pr", "merge", "998", "-R", "org/repo", "--auto", "--squash"])
                .get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["api", "-X", "POST", "repos/org/repo/issues"]).get_i64("exit_code"),
            Some(0)
        );
        assert_eq!(
            run(&["api", "-X", "DELETE", "repos/org/repo/issues/12/labels/l2"])
                .get_i64("exit_code"),
            Some(0)
        );
        assert_eq!(
            run(&[
                "api",
                "-X",
                "POST",
                "--silent",
                "-f",
                "title=ok",
                "repos/org/repo/issues"
            ])
            .get_i64("exit_code"),
            Some(0)
        );
        // api GET with query fields + -i include headers
        let r = run(&[
            "api",
            "-i",
            "-f",
            "state=open",
            "-F",
            "per_page=5",
            "repos/org/repo/issues",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 12b. Malformed JSON responses from API -> clean fallback
        for args in [
            &["issue", "view", "1", "-R", "bad/repo", "--json", "number"][..],
            &["issue", "list", "-R", "bad/repo", "--json", "number"],
            &["pr", "view", "1", "-R", "bad/repo", "--json", "number"],
            &["pr", "list", "-R", "bad/repo", "--json", "number"],
            &[
                "pr",
                "view",
                "7",
                "-R",
                "org/repo",
                "--json",
                "unknownField",
            ],
            &[
                "issue",
                "view",
                "12",
                "-R",
                "org/repo",
                "--json",
                "unknownField",
            ],
        ] {
            let r = run(args);
            assert_eq!(r.get_bool("fallback"), Some(true));
        }

        cache
            .lock()
            .unwrap()
            .insert("github.com".into(), "ghp_from_cache".into());
        let cached_req = Json::Object(vec![
            ("kind".into(), Json::Str("api".into())),
            (
                "endpoint".into(),
                Json::Str("repos/org/repo/issues/12".into()),
            ),
            ("host".into(), Json::Str("github.com".into())),
        ]);
        assert_eq!(
            handle_gh_read(&cached_req, &mut client, &cache).get_i64("exit_code"),
            Some(0)
        );

        let unk = Json::Object(vec![
            ("kind".into(), Json::Str("bogus".into())),
            ("host".into(), Json::Str("github.com".into())),
            ("token".into(), Json::Str("ghp_test123".into())),
        ]);
        assert_eq!(
            handle_gh_read(&unk, &mut client, &cache).get_bool("fallback"),
            Some(true)
        );
        assert_eq!(
            handle_gh_write(&unk, &mut client, &cache).get_bool("fallback"),
            Some(true)
        );

        // 13. Missing required fields -> fallback_json() across all gh_read & gh_write kinds
        for kind in [
            "issue_view",
            "issue_list",
            "pr_view",
            "pr_list",
            "pr_checks",
            "pr_diff",
            "api",
            "api_graphql",
        ] {
            let empty_req = Json::Object(vec![
                ("kind".into(), Json::Str(kind.into())),
                ("host".into(), Json::Str("github.com".into())),
                ("token".into(), Json::Str("ghp_test123".into())),
            ]);
            let r = handle_gh_read(&empty_req, &mut client, &cache);
            assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
        }
        for kind in [
            "issue_comment",
            "issue_create",
            "issue_edit",
            "issue_close",
            "pr_create",
            "pr_merge",
            "api_write",
            "api_graphql_mutation",
        ] {
            let empty_req = Json::Object(vec![
                ("kind".into(), Json::Str(kind.into())),
                ("host".into(), Json::Str("github.com".into())),
                ("token".into(), Json::Str("ghp_test123".into())),
            ]);
            let r = handle_gh_write(&empty_req, &mut client, &cache);
            assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
        }

        // 14. Transport-error (connection refused on 127.0.0.1:1) across read/write handlers
        std::env::set_var("RUSH_GH_API_BASE", "http://127.0.0.1:1");
        for args in [
            &["issue", "view", "12", "-R", "org/repo", "--json", "number"][..],
            &["issue", "list", "-R", "org/repo", "--json", "number"],
            &["pr", "view", "7", "-R", "org/repo", "--json", "number"],
            &["pr", "list", "-R", "org/repo", "--json", "number"],
            &["pr", "checks", "7", "-R", "org/repo", "--json", "name"],
            &["pr", "diff", "7", "-R", "org/repo"],
            &["api", "repos/org/repo/issues/12"],
            &["api", "graphql", "-f", "query=query { viewer { login } }"],
            &["issue", "comment", "12", "-R", "org/repo", "--body", "hi"],
            &[
                "issue", "create", "-R", "org/repo", "--title", "T", "--body", "B",
            ],
            &["issue", "edit", "12", "-R", "org/repo", "--title", "E"],
            &["issue", "edit", "12", "-R", "org/repo", "--add-label", "l1"],
            &[
                "issue",
                "edit",
                "12",
                "-R",
                "org/repo",
                "--remove-label",
                "l2",
            ],
            &[
                "issue",
                "edit",
                "12",
                "-R",
                "org/repo",
                "--add-assignee",
                "a1",
            ],
            &[
                "issue",
                "edit",
                "12",
                "-R",
                "org/repo",
                "--remove-assignee",
                "a2",
            ],
            &["issue", "close", "12", "-R", "org/repo"],
            &[
                "pr", "create", "-R", "org/repo", "--title", "T", "--body", "B", "--head", "f",
                "--base", "main",
            ],
            &["pr", "merge", "7", "-R", "org/repo", "--squash"],
            &["pr", "merge", "7", "-R", "org/repo", "--auto", "--squash"],
            &["api", "-X", "POST", "repos/org/repo/issues"],
            &["api", "graphql", "-f", "query=mutation { noop { id } }"],
        ] {
            let mut parsed = parse_gh_args(&sv(args), cwd, &vars, &[]).expect("parse");
            parsed
                .fields
                .push(("op".into(), Json::Str(parsed.op.into())));
            parsed
                .fields
                .push(("host".into(), Json::Str("github.com".into())));
            parsed
                .fields
                .push(("token".into(), Json::Str("ghp_test123".into())));
            let req = Json::Object(parsed.fields);
            let res = if parsed.op == "gh_read" {
                handle_gh_read(&req, &mut client, &cache)
            } else {
                handle_gh_write(&req, &mut client, &cache)
            };
            assert_eq!(
                res.get_i64("exit_code"),
                Some(1),
                "expected err for {args:?}"
            );
        }

        match prev_base {
            Some(v) => std::env::set_var("RUSH_GH_API_BASE", v),
            None => std::env::remove_var("RUSH_GH_API_BASE"),
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        let _ = srv.join();
    }

    #[test]
    fn host_and_repo_spec_rules() {
        assert_eq!(
            normalize_gh_host(" GitHub.com. ").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            normalize_gh_host("ssh.github.com").as_deref(),
            Some("github.com")
        );
        assert_eq!(normalize_gh_host("ghe.local").as_deref(), Some("ghe.local"));
        for bad in ["", "https://ghe.local", "u@h", "a b"] {
            assert_eq!(normalize_gh_host(bad), None, "{bad}");
        }
        assert_eq!(repo_spec_host("o/r"), Some(None));
        assert_eq!(
            repo_spec_host("h.example/o/r"),
            Some(Some("h.example".into()))
        );
        assert_eq!(repo_spec_host("a/b/c/d"), None);
        assert_eq!(
            repo_spec_host("ssh://git@GHE.example:22/o/r.git"),
            Some(Some("ghe.example".into()))
        );
        assert_eq!(
            repo_spec_host("git@github.com:o/r.git"),
            Some(Some("github.com".into()))
        );
        let none = mk_vars(&[]);
        let bad_host = mk_vars(&[("GH_HOST", "https://x")]);
        assert_eq!(default_gh_host(&none, &[]).as_deref(), Some("github.com"));
        assert_eq!(default_gh_host(&bad_host, &[]), None);
        let xdg = mk_vars(&[("XDG_CONFIG_HOME", "/x/"), ("HOME", "/h")]);
        assert_eq!(gh_config_dir(&xdg, &[]).as_deref(), Some("/x/gh"));
        let home = mk_vars(&[("HOME", "/h/")]);
        assert_eq!(gh_config_dir(&home, &[]).as_deref(), Some("/h/.config/gh"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stored_token_cache_is_bounded_and_expires() {
        use super::daemon_side::{cache_get, cache_put, TOKEN_CACHE_MAX, TOKEN_CACHE_TTL_SECS};
        let cache = Mutex::new(HashMap::new());
        for i in 0..(TOKEN_CACHE_MAX * 4) {
            cache_put(&cache, &format!("cfg-{i}\0github.com"), "gho_x", 1_000);
            assert!(cache.lock().unwrap().len() <= TOKEN_CACHE_MAX);
        }
        cache_put(&cache, "k", "gho_fresh", 1_000);
        assert_eq!(cache_get(&cache, "k", 1_000).as_deref(), Some("gho_fresh"));
        assert_eq!(
            cache_get(&cache, "k", 1_000 + TOKEN_CACHE_TTL_SECS - 1).as_deref(),
            Some("gho_fresh")
        );
        assert_eq!(cache_get(&cache, "k", 1_000 + TOKEN_CACHE_TTL_SECS), None);
        assert_eq!(cache_get(&cache, "missing", 1_000), None);
    }
}
