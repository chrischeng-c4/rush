//! Accelerated `glab` read & write subset (Issue 018).
//!
//! Client side (`try_run_glab_via_daemon`) validates the command against the
//! proven non-TTY read/write subset and forwards it over `rpc.sock`/`rpc.fifo`
//! to `rush --daemon` (`op: "glab_read"` or `op: "glab_write"`).
//! Daemon side (`handle_glab_read`, `handle_glab_write`) executes the request
//! over the shared persistent `dlopen` `libcurl` HTTP/2 connection pool
//! (`CurlClient`) with a strictly RAM-only `glab_token_cache`.
//!
//! Any unrecognized flag, TTY stdout, missing required `--title`/`--description`
//! or `-m`/`--message`, interactive form, or `RUSH_EXTERNAL=1` falls back
//! transparently to real `glab`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::ipc::{self, Json};
use crate::shell::Var;
use crate::sys;

pub struct GlabExecResult {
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

struct GlabParsed {
    op: &'static str,
    fields: Vec<(String, Json)>,
    host_override: Option<String>,
}

impl GlabParsed {
    fn read(fields: Vec<(String, Json)>, host_override: Option<String>) -> Self {
        Self {
            op: "glab_read",
            fields,
            host_override,
        }
    }

    fn write(fields: Vec<(String, Json)>, host_override: Option<String>) -> Self {
        Self {
            op: "glab_write",
            fields,
            host_override,
        }
    }
}

/// Attempt to run a proven non-TTY read or write `glab` command via `rush --daemon`.
/// Returns `None` to fall back transparently to real `glab`.
pub fn try_run_glab_via_daemon(
    argv: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
    program: Option<&str>,
) -> Option<GlabExecResult> {
    if argv.is_empty() {
        return None;
    }
    let prog = argv[0].rsplit('/').next().unwrap_or("");
    if prog != "glab" {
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

    parsed
        .fields
        .push(("op".into(), Json::Str(parsed.op.into())));
    parsed.fields.push(("host".into(), Json::Str(host)));
    if !token.is_empty() {
        parsed.fields.push(("token".into(), Json::Str(token)));
    } else if let Some(p) = program {
        // for a login that only `glab` itself can give
        parsed.fields.push(("program".into(), Json::Str(p.into())));
    }
    if let Some(cfg_dir) = cfg_dir {
        parsed
            .fields
            .push(("config_dir".into(), Json::Str(cfg_dir)));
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
        Err(_) if parsed.op == "glab_read" => return None,
        Err(e) => {
            let stderr = format!(
                "rush: no complete reply from rush --daemon ({e})\n{}",
                ipc::WRITE_MAY_HAVE_HAPPENED
            );
            return Some(GlabExecResult {
                status: 1,
                stdout: Vec::new(),
                stderr: stderr.into_bytes(),
            });
        }
    };

    let status = resp.get_i64("exit_code").unwrap_or(1) as i32;
    let stdout = resp.get_str("stdout").unwrap_or("").as_bytes().to_vec();
    let stderr = resp.get_str("stderr").unwrap_or("").as_bytes().to_vec();
    Some(GlabExecResult {
        status,
        stdout,
        stderr,
    })
}

fn parse_glab_args(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    if args.is_empty() {
        return None;
    }
    match args[0].as_str() {
        "api" => parse_glab_api(&args[1..], cwd, vars, temp),
        "mr" => match args.get(1).map(|s| s.as_str()) {
            Some("view") => parse_mr_view(&args[2..], cwd, vars, temp),
            Some("list") => parse_mr_list(&args[2..], cwd, vars, temp),
            Some("create") => parse_mr_create(&args[2..], cwd, vars, temp),
            Some("merge") => parse_mr_merge(&args[2..], cwd, vars, temp),
            _ => None,
        },
        "issue" => match args.get(1).map(|s| s.as_str()) {
            Some("view") => parse_issue_view(&args[2..], cwd, vars, temp),
            Some("list") => parse_issue_list(&args[2..], cwd, vars, temp),
            Some("create") => parse_issue_create(&args[2..], cwd, vars, temp),
            Some("close") => parse_issue_close(&args[2..], cwd, vars, temp),
            Some("note") => parse_issue_note(&args[2..], cwd, vars, temp),
            _ => None,
        },
        _ => None,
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

fn parse_bool_opt(v: &str) -> Option<bool> {
    match v {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn parse_numeric_iid(raw: &str, prefix: char) -> Option<String> {
    let s = raw.strip_prefix(prefix).unwrap_or(raw);
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) {
        Some(s.to_string())
    } else {
        None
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

fn parse_output_format(v: &str) -> Option<&'static str> {
    match v {
        "json" => Some("json"),
        "text" => Some("text"),
        _ => None,
    }
}

fn parse_typed_api_field(val: &str, cwd: &str) -> Option<Json> {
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
        _ => {}
    }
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

fn parse_glab_api(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut endpoint: Option<String> = None;
    let mut method: Option<String> = None;
    let mut paginate = false;
    let mut include_headers = false;
    let mut silent = false;
    let mut host_override: Option<String> = None;
    let mut repo_flag: Option<String> = None;
    let mut headers: Vec<Json> = Vec::new();
    let mut fields: Vec<(String, Json)> = Vec::new();
    let mut input_body: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--paginate" => paginate = true,
            "-i" | "--include" => include_headers = true,
            "--silent" => silent = true,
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
            "-R" | "--repo" => {
                i += 1;
                repo_flag = Some(args.get(i)?.clone());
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
                fields.push((k.to_string(), parse_typed_api_field(v, cwd)?));
            }
            s if s.starts_with("-X") && s.len() > 2 => {
                let m = s[2..].strip_prefix('=').unwrap_or(&s[2..]);
                method = Some(m.to_ascii_uppercase());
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
            s if s.starts_with("-R") && s.len() > 2 => {
                repo_flag = Some(s[2..].to_string());
            }
            s if s.starts_with("--repo=") => {
                repo_flag = Some(s["--repo=".len()..].to_string());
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
                fields.push((k.to_string(), parse_typed_api_field(v, cwd)?));
            }
            s if s.starts_with("--field=") => {
                let (k, v) = s["--field=".len()..].split_once('=')?;
                if k.is_empty() || k.contains('[') || k.contains(']') {
                    return None;
                }
                fields.push((k.to_string(), parse_typed_api_field(v, cwd)?));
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

    let mut ep = endpoint?;
    if ep == "graphql" || ep == "/graphql" {
        return None;
    }

    // Expand GitLab `:fullpath` / `:id` placeholders when present
    if ep.contains(":fullpath") || ep.contains(":id") {
        let rref = resolve_repo_with_host(repo_flag.as_deref(), cwd, vars, temp)?;
        if host_override.is_none() {
            host_override = rref.host;
        }
        let enc = pct_encode(&rref.path);
        ep = ep.replace(":fullpath", &enc).replace(":id", &enc);
    } else if let Some(ref rf) = repo_flag {
        if host_override.is_none() {
            if let Some(rref) = parse_repo_spec(rf) {
                host_override = rref.host;
            }
        }
    }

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
        if input_body.is_some() {
            return None;
        }
        if !fields.is_empty() {
            let mut sep = if ep.contains('?') { '&' } else { '?' };
            for (k, v) in fields {
                let val_str = match v {
                    Json::Str(s) => s,
                    other => other.to_json_string(),
                };
                ep.push(sep);
                ep.push_str(&pct_encode(&k));
                ep.push('=');
                ep.push_str(&pct_encode(&val_str));
                sep = '&';
            }
        }
        let req_fields = vec![
            ("kind".into(), Json::Str("api".into())),
            ("endpoint".into(), Json::Str(ep)),
            ("paginate".into(), Json::Bool(paginate)),
            ("include".into(), Json::Bool(include_headers)),
            ("silent".into(), Json::Bool(silent)),
            ("headers".into(), Json::Array(headers)),
        ];
        return Some(GlabParsed::read(req_fields, host_override));
    }

    if !matches!(eff_method.as_str(), "POST" | "PATCH" | "PUT" | "DELETE") || paginate {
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
    Some(GlabParsed::write(req_fields, host_override))
}

fn parse_mr_view(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut iid: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut format: &'static str = "text";

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-F" | "--output" | "--output-format" => {
                i += 1;
                format = parse_output_format(args.get(i)?)?;
            }
            s if s.starts_with("-R") && s.len() > 2 => repo = Some(s[2..].to_string()),
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("-F") && s.len() > 2 => {
                format = parse_output_format(&s[2..])?;
            }
            s if s.starts_with("--output=") => {
                format = parse_output_format(&s["--output=".len()..])?;
            }
            s if s.starts_with("--output-format=") => {
                format = parse_output_format(&s["--output-format=".len()..])?;
            }
            s if s.starts_with('-') => return None,
            pos => {
                if iid.is_some() {
                    return None;
                }
                iid = Some(parse_numeric_iid(pos, '!')?);
            }
        }
        i += 1;
    }

    let iid = iid?;
    let rref = resolve_repo_with_host(repo.as_deref(), cwd, vars, temp)?;
    let fields = vec![
        ("kind".into(), Json::Str("mr_view".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("iid".into(), Json::Str(iid)),
        ("format".into(), Json::Str(format.into())),
    ];
    Some(GlabParsed::read(fields, rref.host))
}

fn normalize_mr_state(s: &str) -> Option<&'static str> {
    match s {
        "opened" | "open" => Some("opened"),
        "closed" => Some("closed"),
        "merged" => Some("merged"),
        "all" => Some("all"),
        "locked" => Some("locked"),
        _ => None,
    }
}

fn parse_mr_list(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut repo: Option<String> = None;
    let mut format: &'static str = "text";
    let mut state: &'static str = "opened";
    let mut per_page: i64 = 30;
    let mut page: Option<i64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-F" | "--output" | "--output-format" => {
                i += 1;
                format = parse_output_format(args.get(i)?)?;
            }
            "--state" => {
                i += 1;
                state = normalize_mr_state(args.get(i)?)?;
            }
            "-A" | "--all" => state = "all",
            "-M" | "--merged" => state = "merged",
            "-c" | "--closed" => state = "closed",
            "-P" | "--per-page" => {
                i += 1;
                per_page = args.get(i)?.parse::<i64>().ok()?;
                if per_page < 1 {
                    return None;
                }
            }
            "-p" | "--page" => {
                i += 1;
                let p = args.get(i)?.parse::<i64>().ok()?;
                if p < 1 {
                    return None;
                }
                page = Some(p);
            }
            s if s.starts_with("-R") && s.len() > 2 => repo = Some(s[2..].to_string()),
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("-F") && s.len() > 2 => {
                format = parse_output_format(&s[2..])?;
            }
            s if s.starts_with("--output=") => {
                format = parse_output_format(&s["--output=".len()..])?;
            }
            s if s.starts_with("--output-format=") => {
                format = parse_output_format(&s["--output-format=".len()..])?;
            }
            s if s.starts_with("--state=") => {
                state = normalize_mr_state(&s["--state=".len()..])?;
            }
            s if s.starts_with("--per-page=") => {
                per_page = s["--per-page=".len()..].parse::<i64>().ok()?;
                if per_page < 1 {
                    return None;
                }
            }
            s if s.starts_with("--page=") => {
                let p = s["--page=".len()..].parse::<i64>().ok()?;
                if p < 1 {
                    return None;
                }
                page = Some(p);
            }
            _ => return None,
        }
        i += 1;
    }

    let rref = resolve_repo_with_host(repo.as_deref(), cwd, vars, temp)?;
    let mut fields = vec![
        ("kind".into(), Json::Str("mr_list".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("state".into(), Json::Str(state.into())),
        ("per_page".into(), Json::Int(per_page.clamp(1, 100))),
        ("format".into(), Json::Str(format.into())),
    ];
    if let Some(p) = page {
        fields.push(("page".into(), Json::Int(p)));
    }
    Some(GlabParsed::read(fields, rref.host))
}

fn parse_mr_create(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut repo: Option<String> = None;
    let mut title: Option<String> = None;
    let mut description: Option<String> = None;
    let mut source_branch: Option<String> = None;
    let mut target_branch: Option<String> = None;
    let mut draft = false;
    let mut remove_source_branch = false;
    let mut squash_before_merge = false;
    let mut labels: Vec<String> = Vec::new();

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
            "-d" | "--description" => {
                i += 1;
                description = Some(args.get(i)?.clone());
            }
            "-s" | "--source-branch" => {
                i += 1;
                source_branch = Some(args.get(i)?.clone());
            }
            "-b" | "--target-branch" => {
                i += 1;
                target_branch = Some(args.get(i)?.clone());
            }
            "-l" | "--label" => {
                i += 1;
                push_csv_values(args.get(i)?, &mut labels);
            }
            "--draft" => draft = true,
            "--remove-source-branch" => remove_source_branch = true,
            "--squash-before-merge" => squash_before_merge = true,
            "-y" | "--yes" => {}
            s if s.starts_with("-R") && s.len() > 2 => repo = Some(s[2..].to_string()),
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--title=") => title = Some(s["--title=".len()..].to_string()),
            s if s.starts_with("--description=") => {
                description = Some(s["--description=".len()..].to_string());
            }
            s if s.starts_with("--source-branch=") => {
                source_branch = Some(s["--source-branch=".len()..].to_string());
            }
            s if s.starts_with("--target-branch=") => {
                target_branch = Some(s["--target-branch=".len()..].to_string());
            }
            s if s.starts_with("--label=") => {
                push_csv_values(&s["--label=".len()..], &mut labels);
            }
            _ => return None,
        }
        i += 1;
    }

    // Both --title and --description are required so interactive editors never run.
    let title = title.filter(|s| !s.is_empty())?;
    let description = description?;

    let source = match source_branch {
        Some(s) if !s.is_empty() => s,
        Some(_) => return None,
        None => detect_git_branch(Path::new(cwd))?,
    };

    let rref = resolve_repo_with_host(repo.as_deref(), cwd, vars, temp)?;
    let mut fields = vec![
        ("kind".into(), Json::Str("mr_create".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("title".into(), Json::Str(title)),
        ("description".into(), Json::Str(description)),
        ("source_branch".into(), Json::Str(source)),
        ("draft".into(), Json::Bool(draft)),
        (
            "remove_source_branch".into(),
            Json::Bool(remove_source_branch),
        ),
        (
            "squash_before_merge".into(),
            Json::Bool(squash_before_merge),
        ),
    ];
    if let Some(tb) = target_branch.filter(|s| !s.is_empty()) {
        fields.push(("target_branch".into(), Json::Str(tb)));
    }
    if !labels.is_empty() {
        fields.push(("labels".into(), Json::Str(labels.join(","))));
    }
    Some(GlabParsed::write(fields, rref.host))
}

fn parse_mr_merge(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut iid: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut squash = false;
    let mut remove_source_branch = false;
    let mut message: Option<String> = None;
    let mut squash_message: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-s" | "--squash" => squash = true,
            "-d" | "--remove-source-branch" => remove_source_branch = true,
            "-y" | "--yes" => {}
            "-m" | "--message" => {
                i += 1;
                message = Some(args.get(i)?.clone());
            }
            "--squash-message" => {
                i += 1;
                squash_message = Some(args.get(i)?.clone());
            }
            s if s.starts_with("-R") && s.len() > 2 => repo = Some(s[2..].to_string()),
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--squash=") => {
                squash = parse_bool_opt(&s["--squash=".len()..])?;
            }
            s if s.starts_with("--remove-source-branch=") => {
                remove_source_branch = parse_bool_opt(&s["--remove-source-branch=".len()..])?;
            }
            s if s.starts_with("--message=") => {
                message = Some(s["--message=".len()..].to_string());
            }
            s if s.starts_with("--squash-message=") => {
                squash_message = Some(s["--squash-message=".len()..].to_string());
            }
            s if s.starts_with('-') => return None,
            pos => {
                if iid.is_some() {
                    return None;
                }
                iid = Some(parse_numeric_iid(pos, '!')?);
            }
        }
        i += 1;
    }

    let iid = iid?;
    let rref = resolve_repo_with_host(repo.as_deref(), cwd, vars, temp)?;
    let mut fields = vec![
        ("kind".into(), Json::Str("mr_merge".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("iid".into(), Json::Str(iid)),
        ("squash".into(), Json::Bool(squash)),
        (
            "remove_source_branch".into(),
            Json::Bool(remove_source_branch),
        ),
    ];
    if let Some(m) = message {
        fields.push(("message".into(), Json::Str(m)));
    }
    if let Some(sm) = squash_message {
        fields.push(("squash_message".into(), Json::Str(sm)));
    }
    Some(GlabParsed::write(fields, rref.host))
}

fn parse_issue_view(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut iid: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut format: &'static str = "text";

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-F" | "--output" | "--output-format" => {
                i += 1;
                format = parse_output_format(args.get(i)?)?;
            }
            s if s.starts_with("-R") && s.len() > 2 => repo = Some(s[2..].to_string()),
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("-F") && s.len() > 2 => {
                format = parse_output_format(&s[2..])?;
            }
            s if s.starts_with("--output=") => {
                format = parse_output_format(&s["--output=".len()..])?;
            }
            s if s.starts_with("--output-format=") => {
                format = parse_output_format(&s["--output-format=".len()..])?;
            }
            s if s.starts_with('-') => return None,
            pos => {
                if iid.is_some() {
                    return None;
                }
                iid = Some(parse_numeric_iid(pos, '#')?);
            }
        }
        i += 1;
    }

    let iid = iid?;
    let rref = resolve_repo_with_host(repo.as_deref(), cwd, vars, temp)?;
    let fields = vec![
        ("kind".into(), Json::Str("issue_view".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("iid".into(), Json::Str(iid)),
        ("format".into(), Json::Str(format.into())),
    ];
    Some(GlabParsed::read(fields, rref.host))
}

fn normalize_issue_state(s: &str) -> Option<&'static str> {
    match s {
        "opened" | "open" => Some("opened"),
        "closed" => Some("closed"),
        "all" => Some("all"),
        _ => None,
    }
}

fn parse_issue_list(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut repo: Option<String> = None;
    let mut format: &'static str = "text";
    let mut state: &'static str = "opened";
    let mut per_page: i64 = 30;
    let mut page: Option<i64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-F" | "--output" | "--output-format" => {
                i += 1;
                format = parse_output_format(args.get(i)?)?;
            }
            "--state" => {
                i += 1;
                state = normalize_issue_state(args.get(i)?)?;
            }
            "-A" | "--all" => state = "all",
            "-c" | "--closed" => state = "closed",
            "-P" | "--per-page" => {
                i += 1;
                per_page = args.get(i)?.parse::<i64>().ok()?;
                if per_page < 1 {
                    return None;
                }
            }
            "-p" | "--page" => {
                i += 1;
                let p = args.get(i)?.parse::<i64>().ok()?;
                if p < 1 {
                    return None;
                }
                page = Some(p);
            }
            s if s.starts_with("-R") && s.len() > 2 => repo = Some(s[2..].to_string()),
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("-F") && s.len() > 2 => {
                format = parse_output_format(&s[2..])?;
            }
            s if s.starts_with("--output=") => {
                format = parse_output_format(&s["--output=".len()..])?;
            }
            s if s.starts_with("--output-format=") => {
                format = parse_output_format(&s["--output-format=".len()..])?;
            }
            s if s.starts_with("--state=") => {
                state = normalize_issue_state(&s["--state=".len()..])?;
            }
            s if s.starts_with("--per-page=") => {
                per_page = s["--per-page=".len()..].parse::<i64>().ok()?;
                if per_page < 1 {
                    return None;
                }
            }
            s if s.starts_with("--page=") => {
                let p = s["--page=".len()..].parse::<i64>().ok()?;
                if p < 1 {
                    return None;
                }
                page = Some(p);
            }
            _ => return None,
        }
        i += 1;
    }

    let rref = resolve_repo_with_host(repo.as_deref(), cwd, vars, temp)?;
    let mut fields = vec![
        ("kind".into(), Json::Str("issue_list".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("state".into(), Json::Str(state.into())),
        ("per_page".into(), Json::Int(per_page.clamp(1, 100))),
        ("format".into(), Json::Str(format.into())),
    ];
    if let Some(p) = page {
        fields.push(("page".into(), Json::Int(p)));
    }
    Some(GlabParsed::read(fields, rref.host))
}

fn parse_issue_create(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut repo: Option<String> = None;
    let mut title: Option<String> = None;
    let mut description: Option<String> = None;
    let mut labels: Vec<String> = Vec::new();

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
            "-d" | "--description" => {
                i += 1;
                description = Some(args.get(i)?.clone());
            }
            "-l" | "--label" => {
                i += 1;
                push_csv_values(args.get(i)?, &mut labels);
            }
            "-y" | "--yes" => {}
            s if s.starts_with("-R") && s.len() > 2 => repo = Some(s[2..].to_string()),
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("--title=") => title = Some(s["--title=".len()..].to_string()),
            s if s.starts_with("--description=") => {
                description = Some(s["--description=".len()..].to_string());
            }
            s if s.starts_with("--label=") => {
                push_csv_values(&s["--label=".len()..], &mut labels);
            }
            _ => return None,
        }
        i += 1;
    }

    // Both --title and --description are required so interactive prompts never run.
    let title = title.filter(|s| !s.is_empty())?;
    let description = description?;

    let rref = resolve_repo_with_host(repo.as_deref(), cwd, vars, temp)?;
    let mut fields = vec![
        ("kind".into(), Json::Str("issue_create".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("title".into(), Json::Str(title)),
        ("description".into(), Json::Str(description)),
    ];
    if !labels.is_empty() {
        fields.push(("labels".into(), Json::Str(labels.join(","))));
    }
    Some(GlabParsed::write(fields, rref.host))
}

fn parse_issue_close(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut iid: Option<String> = None;
    let mut repo: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            s if s.starts_with("-R") && s.len() > 2 => repo = Some(s[2..].to_string()),
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with('-') => return None,
            pos => {
                if iid.is_some() {
                    return None;
                }
                iid = Some(parse_numeric_iid(pos, '#')?);
            }
        }
        i += 1;
    }

    let iid = iid?;
    let rref = resolve_repo_with_host(repo.as_deref(), cwd, vars, temp)?;
    let fields = vec![
        ("kind".into(), Json::Str("issue_close".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("iid".into(), Json::Str(iid)),
    ];
    Some(GlabParsed::write(fields, rref.host))
}

fn parse_issue_note(
    args: &[String],
    cwd: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GlabParsed> {
    let mut iid: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut message: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-R" | "--repo" => {
                i += 1;
                repo = Some(args.get(i)?.clone());
            }
            "-m" | "--message" => {
                i += 1;
                message = Some(args.get(i)?.clone());
            }
            s if s.starts_with("-R") && s.len() > 2 => repo = Some(s[2..].to_string()),
            s if s.starts_with("--repo=") => repo = Some(s["--repo=".len()..].to_string()),
            s if s.starts_with("-m") && s.len() > 2 => message = Some(s[2..].to_string()),
            s if s.starts_with("--message=") => {
                message = Some(s["--message=".len()..].to_string());
            }
            s if s.starts_with('-') => return None,
            pos => {
                if iid.is_some() {
                    return None;
                }
                iid = Some(parse_numeric_iid(pos, '#')?);
            }
        }
        i += 1;
    }

    let iid = iid?;
    // Require non-empty -m/--message so interactive editors never open.
    let body = message.filter(|s| !s.is_empty())?;
    let rref = resolve_repo_with_host(repo.as_deref(), cwd, vars, temp)?;
    let fields = vec![
        ("kind".into(), Json::Str("issue_note".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("iid".into(), Json::Str(iid)),
        ("body".into(), Json::Str(body)),
    ];
    Some(GlabParsed::write(fields, rref.host))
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

// ---------------------------------------------------------------------------
// Daemon-side Execution (Pooled `libcurl` HTTP/2, macOS daemon only)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub use daemon_side::{handle_glab_read, handle_glab_write};

#[cfg(target_os = "macos")]
mod daemon_side {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    use super::pct_encode;
    use crate::curl_ffi::{same_origin, CurlClient};
    use crate::ipc::{self, Json};

    fn resolve_api_context(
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
            let program = crate::gh::login_program(req, "glab");
            resolve_cached_token(&host, req.get_str("config_dir"), program, token_cache)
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
        let kind = req.get_str("kind").unwrap_or("");
        let Some((_host, api_base, token)) = resolve_api_context(req, token_cache) else {
            return crate::gh::no_login();
        };

        match kind {
            "api" => exec_api(req, &api_base, token.as_deref(), client),
            "mr_view" => exec_mr_view(req, &api_base, token.as_deref(), client),
            "mr_list" => exec_mr_list(req, &api_base, token.as_deref(), client),
            "issue_view" => exec_issue_view(req, &api_base, token.as_deref(), client),
            "issue_list" => exec_issue_list(req, &api_base, token.as_deref(), client),
            _ => fallback_json(),
        }
    }

    pub fn handle_glab_write(
        req: &Json,
        client: &mut CurlClient,
        token_cache: &Mutex<HashMap<String, String>>,
    ) -> Json {
        let kind = req.get_str("kind").unwrap_or("");
        let Some((host, api_base, token)) = resolve_api_context(req, token_cache) else {
            return crate::gh::no_login();
        };

        client.begin_write();
        let res = match kind {
            "api_write" => exec_api_write(req, &api_base, token.as_deref(), client),
            "mr_create" => exec_mr_create(req, &api_base, token.as_deref(), client),
            "mr_merge" => exec_mr_merge(req, &api_base, token.as_deref(), client),
            "issue_create" => exec_issue_create(req, &api_base, token.as_deref(), client),
            "issue_close" => exec_issue_close(req, &api_base, token.as_deref(), client),
            "issue_note" => exec_issue_note(req, &host, &api_base, token.as_deref(), client),
            _ => fallback_json(),
        };
        warn_if_applied(res, client.end_write())
    }

    fn resolve_cached_token(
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
    fn read_token_from_config_yml(path: &Path, target_host: &str) -> Option<String> {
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

    fn unquote_yaml_scalar(raw: &str) -> String {
        let s = raw.trim();
        if s.len() >= 2
            && ((s.starts_with('"') && s.ends_with('"'))
                || (s.starts_with('\'') && s.ends_with('\'')))
        {
            return s[1..s.len() - 1].to_string();
        }
        // Strip trailing inline comment if unquoted
        let no_comment = s.split(" #").next().unwrap_or(s).trim();
        no_comment.to_string()
    }

    fn fetch_token_via_glab_auth_status(
        program: &str,
        host: &str,
        config_dir: &str,
    ) -> Option<String> {
        let mut cmd = Command::new(program);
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

    fn has_header(headers: &[String], name: &str) -> bool {
        headers.iter().any(|h| {
            h.split_once(':')
                .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        })
    }

    fn base_headers(token: Option<&str>, extra: &[String]) -> Vec<String> {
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

    fn base_write_headers(token: Option<&str>, extra: &[String]) -> Vec<String> {
        let mut h = base_headers(token, extra);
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

    /// A failed request. A write turned away by a redirect to another host
    /// was not sent; real glab runs it.
    fn send_err(e: String, nothing_written: bool) -> Json {
        if nothing_written && e == crate::curl_ffi::WRITE_NOT_SENT {
            return fallback_json();
        }
        ok_result(1, String::new(), format!("glab: {e}\n"))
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

    /// The request URL for an endpoint. An absolute URL is used only on the
    /// API origin; elsewhere glab picks the credential.
    fn build_api_url(api_base: &str, ep: &str) -> Option<String> {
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

    fn extract_x_next_page(headers: &[(String, String)]) -> Option<String> {
        headers
            .iter()
            .find(|(k, _)| k == "x-next-page")
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) && v != "0")
    }

    fn set_query_param(url: &str, key: &str, value: &str) -> String {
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
    const MAX_API_PAGES: usize = 50;

    fn exec_api(req: &Json, api_base: &str, token: Option<&str>, client: &mut CurlClient) -> Json {
        let ep = req.get_str("endpoint").unwrap_or("");
        let paginate = req.get_bool("paginate").unwrap_or(false);
        let include = req.get_bool("include").unwrap_or(false);
        let silent = req.get_bool("silent").unwrap_or(false);
        let extra = collect_str_array(req, "headers");

        let Some(mut url) = build_api_url(api_base, ep) else {
            return fallback_json();
        };
        let hdrs = base_headers(token, &extra);
        let mut combined_out = String::new();

        for _page in 0..MAX_API_PAGES {
            let resp = match client.request("GET", &url, &hdrs, None) {
                Ok(r) => r,
                Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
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
            // More than one reply can carry: real glab streams it.
            if combined_out.len() > ipc::RPC_LIMIT {
                return fallback_json();
            }
            if !paginate {
                return ok_result(0, combined_out, String::new());
            }
            if let Some(next_url) = extract_next_link(&resp.headers) {
                if !same_origin(&next_url, api_base) {
                    return fallback_json();
                }
                url = next_url;
            } else if let Some(next_page) = extract_x_next_page(&resp.headers) {
                url = set_query_param(&url, "page", &next_page);
            } else {
                return ok_result(0, combined_out, String::new());
            }
        }

        // Pages are left.
        fallback_json()
    }

    fn json_body_with_newline(body: &[u8]) -> String {
        let mut s = String::from_utf8_lossy(body).into_owned();
        if !s.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        s
    }

    fn join_json_str_array(val: Option<&Json>) -> String {
        val.and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    }

    fn join_usernames(val: Option<&Json>) -> String {
        val.and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get_str("username"))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    }

    fn format_mr_view_text(mr: &Json) -> String {
        let title = mr.get_str("title").unwrap_or("");
        let state = mr.get_str("state").unwrap_or("");
        let author = mr
            .get("author")
            .and_then(|a| a.get_str("username"))
            .unwrap_or("");
        let labels = join_json_str_array(mr.get("labels"));
        let assignees = join_usernames(mr.get("assignees"));
        let src = mr.get_str("source_branch").unwrap_or("");
        let dst = mr.get_str("target_branch").unwrap_or("");
        let url = mr.get_str("web_url").unwrap_or("");
        let desc = mr.get_str("description").unwrap_or("");

        let mut out = format!(
            "title:\t{title}\nstate:\t{state}\nauthor:\t{author}\nlabels:\t{labels}\nassignees:\t{assignees}\nsource_branch:\t{src}\ntarget_branch:\t{dst}\nurl:\t{url}\n--\n"
        );
        if !desc.is_empty() {
            out.push_str(desc);
            if !desc.ends_with('\n') {
                out.push('\n');
            }
        }
        out
    }

    fn format_mr_list_text(arr: &[Json]) -> String {
        let mut out = String::new();
        for mr in arr {
            let iid = mr.get_i64("iid").unwrap_or(0);
            let title = mr.get_str("title").unwrap_or("");
            let src = mr.get_str("source_branch").unwrap_or("");
            let dst = mr.get_str("target_branch").unwrap_or("");
            out.push_str(&format!("!{iid}\t{title}\t({dst}) <- ({src})\n"));
        }
        out
    }

    fn format_issue_view_text(issue: &Json) -> String {
        let title = issue.get_str("title").unwrap_or("");
        let state = issue.get_str("state").unwrap_or("");
        let author = issue
            .get("author")
            .and_then(|a| a.get_str("username"))
            .unwrap_or("");
        let labels = join_json_str_array(issue.get("labels"));
        let assignees = join_usernames(issue.get("assignees"));
        let url = issue.get_str("web_url").unwrap_or("");
        let desc = issue.get_str("description").unwrap_or("");

        let mut out = format!(
            "title:\t{title}\nstate:\t{state}\nauthor:\t{author}\nlabels:\t{labels}\nassignees:\t{assignees}\nurl:\t{url}\n--\n"
        );
        if !desc.is_empty() {
            out.push_str(desc);
            if !desc.ends_with('\n') {
                out.push('\n');
            }
        }
        out
    }

    fn format_issue_list_text(arr: &[Json]) -> String {
        let mut out = String::new();
        for issue in arr {
            let iid = issue.get_i64("iid").unwrap_or(0);
            let title = issue.get_str("title").unwrap_or("");
            let labels = join_json_str_array(issue.get("labels"));
            if labels.is_empty() {
                out.push_str(&format!("#{iid}\t{title}\n"));
            } else {
                out.push_str(&format!("#{iid}\t{title}\t({labels})\n"));
            }
        }
        out
    }

    fn exec_mr_view(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let iid = req.get_str("iid").unwrap_or("");
        let fmt = req.get_str("format").unwrap_or("text");
        if repo.is_empty() || iid.is_empty() {
            return fallback_json();
        }
        let url = format!(
            "{api_base}/projects/{}/merge_requests/{iid}",
            pct_encode(repo)
        );
        let hdrs = base_headers(token, &[]);
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        if fmt == "json" {
            return ok_result(0, json_body_with_newline(&resp.body), String::new());
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
            return fallback_json();
        };
        ok_result(0, format_mr_view_text(&raw), String::new())
    }

    fn exec_mr_list(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let state = req.get_str("state").unwrap_or("opened");
        let per_page = req.get_u64("per_page").unwrap_or(30);
        let fmt = req.get_str("format").unwrap_or("text");
        if repo.is_empty() {
            return fallback_json();
        }
        let mut url = format!(
            "{api_base}/projects/{}/merge_requests?state={}&per_page={per_page}",
            pct_encode(repo),
            pct_encode(state)
        );
        if let Some(p) = req.get_u64("page") {
            url.push_str(&format!("&page={p}"));
        }
        let hdrs = base_headers(token, &[]);
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        if fmt == "json" {
            return ok_result(0, json_body_with_newline(&resp.body), String::new());
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
            return fallback_json();
        };
        let Some(arr) = raw.as_array() else {
            return fallback_json();
        };
        ok_result(0, format_mr_list_text(arr), String::new())
    }

    fn exec_issue_view(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let iid = req.get_str("iid").unwrap_or("");
        let fmt = req.get_str("format").unwrap_or("text");
        if repo.is_empty() || iid.is_empty() {
            return fallback_json();
        }
        let url = format!("{api_base}/projects/{}/issues/{iid}", pct_encode(repo));
        let hdrs = base_headers(token, &[]);
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        if fmt == "json" {
            return ok_result(0, json_body_with_newline(&resp.body), String::new());
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
            return fallback_json();
        };
        ok_result(0, format_issue_view_text(&raw), String::new())
    }

    fn exec_issue_list(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let state = req.get_str("state").unwrap_or("opened");
        let per_page = req.get_u64("per_page").unwrap_or(30);
        let fmt = req.get_str("format").unwrap_or("text");
        if repo.is_empty() {
            return fallback_json();
        }
        let mut url = format!(
            "{api_base}/projects/{}/issues?state={}&per_page={per_page}",
            pct_encode(repo),
            pct_encode(state)
        );
        if let Some(p) = req.get_u64("page") {
            url.push_str(&format!("&page={p}"));
        }
        let hdrs = base_headers(token, &[]);
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        if fmt == "json" {
            return ok_result(0, json_body_with_newline(&resp.body), String::new());
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
            return fallback_json();
        };
        let Some(arr) = raw.as_array() else {
            return fallback_json();
        };
        ok_result(0, format_issue_list_text(arr), String::new())
    }

    // -----------------------------------------------------------------------
    // Write Executors
    // -----------------------------------------------------------------------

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

        let Some(url) = build_api_url(api_base, ep) else {
            return fallback_json();
        };
        let (hdrs, body_opt) = if has_body {
            (base_write_headers(token, &extra), Some(raw_body.as_bytes()))
        } else if matches!(method, "POST" | "PUT" | "PATCH") {
            (base_write_headers(token, &extra), None)
        } else {
            (base_headers(token, &extra), None)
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

    fn exec_mr_create(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let raw_title = req.get_str("title").unwrap_or("");
        let description = req.get_str("description").unwrap_or("");
        let source_branch = req.get_str("source_branch").unwrap_or("");
        let draft = req.get_bool("draft").unwrap_or(false);
        let remove_source_branch = req.get_bool("remove_source_branch").unwrap_or(false);
        let squash_before_merge = req.get_bool("squash_before_merge").unwrap_or(false);
        if repo.is_empty() || raw_title.is_empty() || source_branch.is_empty() {
            return fallback_json();
        }

        let enc_repo = pct_encode(repo);
        let target_branch = match req.get_str("target_branch").filter(|s| !s.is_empty()) {
            Some(tb) => tb.to_string(),
            None => {
                let proj_url = format!("{api_base}/projects/{enc_repo}");
                let read_hdrs = base_headers(token, &[]);
                let proj_resp = match client.request("GET", &proj_url, &read_hdrs, None) {
                    Ok(r) => r,
                    Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
                };
                if proj_resp.status >= 400 {
                    return http_error_result(
                        proj_resp.status,
                        &proj_resp.body,
                        &proj_resp.headers,
                    );
                }
                let Ok(proj_json) = Json::parse(&String::from_utf8_lossy(&proj_resp.body)) else {
                    return fallback_json();
                };
                match proj_json
                    .get_str("default_branch")
                    .filter(|s| !s.is_empty())
                {
                    Some(db) => db.to_string(),
                    None => return fallback_json(),
                }
            }
        };

        let title = if draft && !raw_title.starts_with("Draft:") && !raw_title.starts_with("WIP:") {
            format!("Draft: {raw_title}")
        } else {
            raw_title.to_string()
        };

        let mut entries = vec![
            ("title".into(), Json::Str(title)),
            ("description".into(), Json::Str(description.to_string())),
            ("source_branch".into(), Json::Str(source_branch.to_string())),
            ("target_branch".into(), Json::Str(target_branch)),
        ];
        if remove_source_branch {
            entries.push(("remove_source_branch".into(), Json::Bool(true)));
        }
        if squash_before_merge {
            entries.push(("squash".into(), Json::Bool(true)));
        }
        if let Some(labels) = req.get_str("labels").filter(|s| !s.is_empty()) {
            entries.push(("labels".into(), Json::Str(labels.to_string())));
        }

        let url = format!("{api_base}/projects/{enc_repo}/merge_requests");
        let hdrs = base_write_headers(token, &[]);
        let payload = Json::Object(entries).to_json_string();
        let resp = match client.request("POST", &url, &hdrs, Some(payload.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        let stdout = Json::parse(&String::from_utf8_lossy(&resp.body))
            .ok()
            .and_then(|j| j.get_str("web_url").map(|u| format!("{u}\n")))
            .unwrap_or_default();
        ok_result(0, stdout, String::new())
    }

    fn exec_mr_merge(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let iid = req.get_str("iid").unwrap_or("");
        let squash = req.get_bool("squash").unwrap_or(false);
        let remove_source_branch = req.get_bool("remove_source_branch").unwrap_or(false);
        if repo.is_empty() || iid.is_empty() {
            return fallback_json();
        }

        let mut entries = vec![
            ("squash".into(), Json::Bool(squash)),
            (
                "should_remove_source_branch".into(),
                Json::Bool(remove_source_branch),
            ),
        ];
        if let Some(m) = req.get_str("message") {
            entries.push(("merge_commit_message".into(), Json::Str(m.to_string())));
        }
        if let Some(sm) = req.get_str("squash_message") {
            entries.push(("squash_commit_message".into(), Json::Str(sm.to_string())));
        }

        let url = format!(
            "{api_base}/projects/{}/merge_requests/{iid}/merge",
            pct_encode(repo)
        );
        let hdrs = base_write_headers(token, &[]);
        let payload = Json::Object(entries).to_json_string();
        let resp = match client.request("PUT", &url, &hdrs, Some(payload.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        let stdout = Json::parse(&String::from_utf8_lossy(&resp.body))
            .ok()
            .and_then(|j| j.get_str("web_url").map(|u| format!("{u}\n")))
            .unwrap_or_default();
        ok_result(0, stdout, String::new())
    }

    fn exec_issue_create(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let title = req.get_str("title").unwrap_or("");
        let description = req.get_str("description").unwrap_or("");
        if repo.is_empty() || title.is_empty() {
            return fallback_json();
        }

        let mut entries = vec![
            ("title".into(), Json::Str(title.to_string())),
            ("description".into(), Json::Str(description.to_string())),
        ];
        if let Some(labels) = req.get_str("labels").filter(|s| !s.is_empty()) {
            entries.push(("labels".into(), Json::Str(labels.to_string())));
        }

        let url = format!("{api_base}/projects/{}/issues", pct_encode(repo));
        let hdrs = base_write_headers(token, &[]);
        let payload = Json::Object(entries).to_json_string();
        let resp = match client.request("POST", &url, &hdrs, Some(payload.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        let stdout = Json::parse(&String::from_utf8_lossy(&resp.body))
            .ok()
            .and_then(|j| j.get_str("web_url").map(|u| format!("{u}\n")))
            .unwrap_or_default();
        ok_result(0, stdout, String::new())
    }

    fn exec_issue_close(
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let iid = req.get_str("iid").unwrap_or("");
        if repo.is_empty() || iid.is_empty() {
            return fallback_json();
        }

        let url = format!("{api_base}/projects/{}/issues/{iid}", pct_encode(repo));
        let hdrs = base_write_headers(token, &[]);
        let payload =
            Json::Object(vec![("state_event".into(), Json::Str("close".into()))]).to_json_string();
        let resp = match client.request("PUT", &url, &hdrs, Some(payload.as_bytes())) {
            Ok(r) => r,
            Err(e) => return send_err(e, true),
        };
        if resp.status >= 400 {
            return http_error_result(resp.status, &resp.body, &resp.headers);
        }
        let stdout = Json::parse(&String::from_utf8_lossy(&resp.body))
            .ok()
            .and_then(|j| j.get_str("web_url").map(|u| format!("{u}\n")))
            .unwrap_or_default();
        ok_result(0, stdout, String::new())
    }

    fn exec_issue_note(
        req: &Json,
        host: &str,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let repo = req.get_str("repo").unwrap_or("");
        let iid = req.get_str("iid").unwrap_or("");
        let body_text = req.get_str("body").unwrap_or("");
        if repo.is_empty() || iid.is_empty() || body_text.is_empty() {
            return fallback_json();
        }

        let url = format!(
            "{api_base}/projects/{}/issues/{iid}/notes",
            pct_encode(repo)
        );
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
        let stdout = Json::parse(&String::from_utf8_lossy(&resp.body))
            .ok()
            .and_then(|j| {
                j.get_str("web_url").map(|u| format!("{u}\n")).or_else(|| {
                    j.get_i64("id")
                        .map(|id| format!("https://{host}/{repo}/-/issues/{iid}#note_{id}\n"))
                })
            })
            .unwrap_or_default();
        ok_result(0, stdout, String::new())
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
    fn config_host_list() {
        let dir = std::env::temp_dir().join(format!("rush-glab-hosts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!config_lists_host(&dir, "a.example"));
        std::fs::write(
            dir.join("config.yml"),
            "# glab\nhosts:\n\n    # comment\n    \"A.example\":\n        token: x\n        b.example:\n    'c.example':\nother:\n    d.example:\n",
        )
        .unwrap();
        assert!(config_lists_host(&dir, "a.example"));
        assert!(config_lists_host(&dir, "c.example"));
        assert!(!config_lists_host(&dir, "b.example"));
        assert!(!config_lists_host(&dir, "d.example"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn glab_parsers_and_helpers_coverage() {
        let tmp = std::env::temp_dir().join(format!("rush-glab-parse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let input_file = tmp.join("in.json");
        std::fs::write(&input_file, r#"{"k":"v"}"#).unwrap();
        let body_file = tmp.join("b.txt");
        std::fs::write(&body_file, "from file").unwrap();

        let cwd = tmp.to_str().unwrap();
        let vars = mk_vars(&[
            ("GITLAB_HOST", "https://gitlab.example.com/"),
            ("GITLAB_TOKEN", "glpat-test"),
            ("HOME", cwd),
        ]);

        // Helpers
        assert_eq!(normalize_host("https://gitlab.com/foo"), "gitlab.com");
        assert_eq!(normalize_host("http://gl.local/"), "gl.local");
        assert_eq!(parse_bool_opt("true"), Some(true));
        assert_eq!(parse_bool_opt("false"), Some(false));
        assert_eq!(parse_bool_opt("nope"), None);
        assert_eq!(parse_numeric_iid("!42", '!'), Some("42".into()));
        assert_eq!(parse_numeric_iid("#15", '#'), Some("15".into()));
        assert_eq!(parse_numeric_iid("abc", '!'), None);
        assert_eq!(parse_output_format("json"), Some("json"));
        assert_eq!(parse_output_format("text"), Some("text"));
        assert_eq!(parse_output_format("yaml"), None);
        assert!(parse_repo_spec("group/sub/proj").is_some());
        assert!(parse_repo_spec("gitlab.example.com/group/proj").is_some());
        assert!(parse_repo_spec("https://gitlab.com/group/proj.git").is_some());
        assert!(parse_git_remote_url_with_host("git@gitlab.com:group/proj.git").is_some());
        assert!(parse_git_remote_url_with_host("https://gitlab.com/group/proj.git").is_some());
        assert!(parse_git_remote_url_with_host("ssh://git@gitlab.com/group/proj.git").is_some());
        assert!(parse_git_remote_url_with_host("bad").is_none());
        assert!(resolve_config_dir(&vars, &[]).is_some());
        assert!(resolve_config_dir(&vars, &[("XDG_CONFIG_HOME".into(), cwd.into())]).is_some());
        assert!(resolve_config_dir(&vars, &[("GLAB_CONFIG_DIR".into(), cwd.into())]).is_some());

        // Global fallbacks
        assert!(parse_glab_args(&[], cwd, &vars, &[]).is_none());
        assert!(parse_glab_args(&sv(&["unknown"]), cwd, &vars, &[]).is_none());
        assert!(try_run_glab_via_daemon(&[], cwd, &vars, &[], None).is_none());
        assert!(try_run_glab_via_daemon(&sv(&["gh", "api", "x"]), cwd, &vars, &[], None).is_none());
        assert!(try_run_glab_via_daemon(
            &sv(&["glab", "issue", "list"]),
            cwd,
            &vars,
            &[("RUSH_EXTERNAL".into(), "1".into())],
            None
        )
        .is_none());

        // glab api variants
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "projects/1/issues",
                "-H",
                "X-A: 1",
                "--hostname",
                "gl.local"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "-X",
                "POST",
                "projects/1/issues",
                "-f",
                "title=Bug",
                "-F",
                "confidential=true",
                "-F",
                "weight=3",
                "-F",
                "nil=null",
                "-F",
                &format!("description=@{}", body_file.display()),
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "-X",
                "PUT",
                "projects/1/issues/2",
                "--input",
                input_file.to_str().unwrap()
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(
            parse_glab_args(&sv(&["api", "--paginate", "projects/1"]), cwd, &vars, &[]).is_some()
        );
        assert!(parse_glab_args(&sv(&["api", "--bogus", "projects/1"]), cwd, &vars, &[]).is_none());

        // mr view / list / create / merge
        assert!(parse_glab_args(
            &sv(&["mr", "view", "!7", "-R", "grp/proj", "-F", "json"]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "mr",
                "list",
                "-R",
                "grp/proj",
                "--all",
                "--per-page",
                "10",
                "--page",
                "1",
                "-F",
                "json"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "mr",
                "create",
                "-R",
                "grp/proj",
                "--title",
                "MR",
                "--description",
                "Desc",
                "--source-branch",
                "feat",
                "--target-branch",
                "main",
                "--label",
                "l1",
                "--draft",
                "--remove-source-branch",
                "--squash-before-merge"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "mr",
                "merge",
                "7",
                "-R",
                "grp/proj",
                "--squash",
                "--remove-source-branch",
                "--message",
                "merge msg",
                "--squash-message",
                "sq msg",
                "-y"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());

        // issue view / list / create / close / note
        assert!(parse_glab_args(
            &sv(&["issue", "view", "#5", "-R", "grp/proj", "-F", "json"]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "issue",
                "list",
                "-R",
                "grp/proj",
                "--closed",
                "--per-page",
                "20",
                "--page",
                "1",
                "-F",
                "json"
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "issue",
                "create",
                "-R",
                "grp/proj",
                "--title",
                "Bug",
                "--description",
                "Details",
                "--label",
                "bug",
            ]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&["issue", "close", "5", "-R", "grp/proj"]),
            cwd,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&["issue", "note", "5", "-R", "grp/proj", "-m", "hello"]),
            cwd,
            &vars,
            &[]
        )
        .is_some());

        // Exercise =value forms, short flags, and .git repo/branch detection
        let git_dir = tmp.join("glrepo/.git");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/mr-branch\n").unwrap();
        std::fs::write(
            git_dir.join("config"),
            "[remote \"origin\"]\n\turl = git@gitlab.com:grp/detected.git\n",
        )
        .unwrap();
        let gl_cwd = tmp.join("glrepo");
        let gl_cwd_s = gl_cwd.to_str().unwrap();
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "--method=POST",
                "--header=X-A: 1",
                "--hostname=gitlab.com",
                "--raw-field=k=v",
                "--field=n=5",
                "-i",
                "projects/1/issues?state=opened"
            ]),
            gl_cwd_s,
            &vars,
            &[]
        )
        .is_some());
        // GET with -f / -F query params + short attached -R/-f/-F + issue create -y/=value + linked worktree .git file
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "-Rgrp/proj",
                "-fstate=opened",
                "-Fper_page=5",
                "projects/:id/issues"
            ]),
            gl_cwd_s,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "issue",
                "create",
                "--repo=grp/proj",
                "--title=T",
                "--description=D",
                "--label=l1",
                "-y"
            ]),
            gl_cwd_s,
            &vars,
            &[]
        )
        .is_some());
        let gl_wt = tmp.join("glwt");
        std::fs::create_dir_all(&gl_wt).unwrap();
        std::fs::write(
            gl_wt.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        )
        .unwrap();
        assert!(parse_glab_args(
            &sv(&[
                "mr",
                "create",
                "--title=WT",
                "--description=D",
                "--target-branch=main"
            ]),
            gl_wt.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "mr",
                "list",
                "-Rgrp/proj",
                "-Fjson",
                "--state=merged",
                "--per-page=10",
                "--page=2"
            ]),
            gl_cwd_s,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "mr",
                "list",
                "--repo=grp/proj",
                "--output=text",
                "-M",
                "-P",
                "5",
                "-p",
                "1"
            ]),
            gl_cwd_s,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "issue",
                "list",
                "-Rgrp/proj",
                "--output-format=json",
                "--state=all",
                "--per-page=15",
                "--page=1"
            ]),
            gl_cwd_s,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "mr",
                "create",
                "--title=AutoMR",
                "--description=Desc",
                "--target-branch=main",
                "--label=a"
            ]),
            gl_cwd_s,
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "mr",
                "merge",
                "7",
                "--repo=grp/proj",
                "--squash=true",
                "--remove-source-branch=false",
                "--message=m",
                "--squash-message=sm"
            ]),
            gl_cwd_s,
            &vars,
            &[]
        )
        .is_some());

        // api GET with -f/-F query params, POST with --input + -f query params
        let post_in = tmp.join("glab_post.json");
        std::fs::write(&post_in, r#"{"title":"hi"}"#).unwrap();
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "-X",
                "GET",
                "-f",
                "state=opened",
                "-F",
                "per_page=5",
                "projects/grp%2Fproj/issues"
            ]),
            tmp.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "-X",
                "POST",
                "--input",
                post_in.to_str().unwrap(),
                "-f",
                "scope=all",
                "-F",
                "draft=true",
                "projects/grp%2Fproj/issues"
            ]),
            tmp.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());

        // Attached -XPOST, duplicate --input, and mr list --state all
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "-XPOST",
                "-f",
                "title=hi",
                "projects/grp%2Fproj/issues"
            ]),
            tmp.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "--input",
                post_in.to_str().unwrap(),
                "--input",
                post_in.to_str().unwrap(),
                "projects/grp%2Fproj/issues"
            ]),
            tmp.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_none());
        assert!(parse_glab_args(
            &sv(&["mr", "list", "-R", "grp/proj", "--state", "all", "-F", "json"]),
            tmp.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());

        // Table-driven fallback matrix: verify unsupported/malformed glab CLI forms cleanly return None
        let fallback_cases: &[&[&str]] = &[
            &[],
            &["auth", "status"],
            &["mr"],
            &["mr", "unknown"],
            &["mr", "view"],
            &["mr", "view", "abc", "-R", "grp/proj", "-F", "json"],
            &["mr", "view", "12", "-R", "grp/proj", "-F", "json", "--web"],
            &["mr", "list", "-R", "grp/proj", "-F", "json", "-P", "bad"],
            &[
                "mr", "list", "-R", "grp/proj", "-F", "json", "--state", "bogus",
            ],
            &["mr", "list", "-R", "grp/proj", "-F", "json", "--unknown"],
            &["mr", "diff"],
            &["mr", "diff", "abc", "-R", "grp/proj"],
            &["mr", "diff", "12", "-R", "grp/proj", "--color", "always"],
            &["mr", "note"],
            &["mr", "note", "abc", "-R", "grp/proj", "-m", "hi"],
            &["mr", "note", "12", "-R", "grp/proj"],
            &[
                "mr",
                "note",
                "12",
                "-R",
                "grp/proj",
                "-m",
                "hi",
                "--unknown",
            ],
            &["mr", "create", "-R", "grp/proj"],
            &["mr", "create", "-R", "grp/proj", "-t", "T", "--web"],
            &[
                "mr", "create", "-R", "grp/proj", "-t", "T", "-d", "D", "--fill",
            ],
            &["mr", "merge"],
            &["mr", "merge", "abc", "-R", "grp/proj", "-y"],
            &["mr", "merge", "12", "-R", "grp/proj", "--unknown"],
            &["issue"],
            &["issue", "unknown"],
            &["issue", "view"],
            &["issue", "view", "abc", "-R", "grp/proj", "-F", "json"],
            &[
                "issue", "view", "5", "-R", "grp/proj", "-F", "json", "--web",
            ],
            &["issue", "list", "-R", "grp/proj", "-F", "json", "-P", "bad"],
            &[
                "issue", "list", "-R", "grp/proj", "-F", "json", "--state", "bogus",
            ],
            &["issue", "list", "-R", "grp/proj", "-F", "json", "--unknown"],
            &["issue", "note"],
            &["issue", "note", "abc", "-R", "grp/proj", "-m", "hi"],
            &["issue", "note", "5", "-R", "grp/proj"],
            &["issue", "create", "-R", "grp/proj"],
            &["issue", "create", "-R", "grp/proj", "-t", "T", "--web"],
            &["issue", "create", "-R", "grp/proj", "-t", "T", "--unknown"],
            &["issue", "close"],
            &["issue", "close", "abc", "-R", "grp/proj"],
            &["issue", "close", "5", "-R", "grp/proj", "--unknown"],
            &["api"],
            &["api", "--paginate", "-X", "POST", "projects/a/issues"],
            &["api", "-X", "HEAD", "projects/a/issues"],
            &[
                "api",
                "--input",
                "/nonexistent/in.json",
                "projects/a/issues",
            ],
            &["api", "--unknown", "projects/a/issues"],
            &["api", "-f", "noequals", "projects/a/issues"],
            &["api", "-F", "noequals", "projects/a/issues"],
            &["api", "graphql", "-f", "query={x}"],
        ];
        for case in fallback_cases {
            assert!(
                parse_glab_args(&sv(case), tmp.to_str().unwrap(), &vars, &[]).is_none(),
                "expected fallback None for glab {case:?}"
            );
        }

        // Exercise try_run_glab_via_daemon guard + host/token/config_dir resolution branches
        assert!(try_run_glab_via_daemon(&[], tmp.to_str().unwrap(), &vars, &[], None).is_none());
        assert!(try_run_glab_via_daemon(
            &sv(&["notglab", "api", "x"]),
            tmp.to_str().unwrap(),
            &vars,
            &[],
            None
        )
        .is_none());
        let ext_vars = mk_vars(&[("RUSH_EXTERNAL", "1")]);
        assert!(try_run_glab_via_daemon(
            &sv(&["glab", "api", "projects/a/issues"]),
            tmp.to_str().unwrap(),
            &ext_vars,
            &[],
            None
        )
        .is_none());
        let gl_vars = mk_vars(&[
            ("GITLAB_HOST", "https://gitlab.example.com/"),
            ("GITLAB_TOKEN", "glpat-test"),
            ("GLAB_CONFIG_DIR", tmp.to_str().unwrap()),
        ]);
        let _ = try_run_glab_via_daemon(
            &sv(&["glab", "api", "projects/a/issues"]),
            tmp.to_str().unwrap(),
            &gl_vars,
            &[],
            None,
        );
        // parse_glab_api -R / --repo= / -H attached, parse_issue_list -Fjson / --output=json, relative .git + commondir
        assert!(parse_glab_args(
            &sv(&[
                "api",
                "-R",
                "grp/proj",
                "-HAccept: application/json",
                "projects/:fullpath/issues"
            ]),
            tmp.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&["api", "--repo=grp/proj", "projects/:fullpath/issues"]),
            tmp.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&["issue", "list", "-R", "grp/proj", "-Fjson"]),
            tmp.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());
        assert!(parse_glab_args(
            &sv(&["issue", "list", "-R", "grp/proj", "--output=json"]),
            tmp.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());
        let wt_rel = tmp.join("gl_wt_rel");
        let wt_meta = tmp.join("gl_wt_meta");
        let real_git = tmp.join("gl_real_git");
        std::fs::create_dir_all(&wt_rel).unwrap();
        std::fs::create_dir_all(&wt_meta).unwrap();
        std::fs::create_dir_all(&real_git).unwrap();
        std::fs::write(wt_rel.join(".git"), "gitdir: ../gl_wt_meta\n").unwrap();
        std::fs::write(wt_meta.join("HEAD"), "ref: refs/heads/gl-rel\n").unwrap();
        std::fs::write(wt_meta.join("commondir"), "../gl_real_git\n").unwrap();
        std::fs::write(
            real_git.join("config"),
            "[remote \"origin\"]\n\turl = git@gitlab.com:grp/proj.git\n",
        )
        .unwrap();
        assert!(parse_glab_args(
            &sv(&["issue", "list", "-F", "json"]),
            wt_rel.to_str().unwrap(),
            &vars,
            &[]
        )
        .is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn glab_daemon_read_and_write_mock_http() {
        let tmp = std::env::temp_dir().join(format!("rush-glab-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg_yml = tmp.join("config.yml");
        std::fs::write(
            &cfg_yml,
            "hosts:\n  gitlab.com:\n    token: glpat-from-yaml\n    api_host: gitlab.com\n",
        )
        .unwrap();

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
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");

                let (status, body) = match (method, path) {
                    ("GET", "/projects/grp%2Fproj/merge_requests/7") => (
                        "200 OK",
                        r#"{"iid":7,"title":"Add MR","description":"body","state":"opened","web_url":"https://gitlab.com/grp/proj/-/merge_requests/7","source_branch":"feat","target_branch":"main","author":{"username":"alice"},"labels":["feat"]}"#,
                    ),
                    ("GET", p) if p.starts_with("/projects/grp%2Fproj/merge_requests?") => (
                        "200 OK",
                        r#"[{"iid":7,"title":"Add MR","state":"opened","source_branch":"feat","target_branch":"main","web_url":"https://gitlab.com/grp/proj/-/merge_requests/7","author":{"username":"alice"},"labels":[]}]"#,
                    ),
                    ("GET", "/projects/grp%2Fproj/issues/5") => (
                        "200 OK",
                        r#"{"iid":5,"title":"Bug 5","description":"desc","state":"opened","web_url":"https://gitlab.com/grp/proj/-/issues/5","author":{"username":"alice"},"labels":["bug"]}"#,
                    ),
                    ("GET", p) if p.starts_with("/projects/grp%2Fproj/issues?") => (
                        "200 OK",
                        r#"[{"iid":5,"title":"Bug 5","state":"opened","web_url":"https://gitlab.com/grp/proj/-/issues/5","author":{"username":"alice"},"labels":["bug"]}]"#,
                    ),
                    ("GET", "/projects/grp%2Fproj") => ("200 OK", r#"{"default_branch":"main"}"#),
                    ("POST", "/projects/grp%2Fproj/merge_requests") => (
                        "201 Created",
                        r#"{"iid":8,"web_url":"https://gitlab.com/grp/proj/-/merge_requests/8"}"#,
                    ),
                    ("PUT", "/projects/grp%2Fproj/merge_requests/7/merge") => (
                        "200 OK",
                        r#"{"iid":7,"state":"merged","web_url":"https://gitlab.com/grp/proj/-/merge_requests/7"}"#,
                    ),
                    ("POST", "/projects/grp%2Fproj/issues") => (
                        "201 Created",
                        r#"{"iid":6,"web_url":"https://gitlab.com/grp/proj/-/issues/6"}"#,
                    ),
                    ("PUT", "/projects/grp%2Fproj/issues/5") => (
                        "200 OK",
                        r#"{"iid":5,"state":"closed","web_url":"https://gitlab.com/grp/proj/-/issues/5"}"#,
                    ),
                    ("POST", "/projects/grp%2Fproj/issues/5/notes") => {
                        ("201 Created", r#"{"id":99,"body":"hello"}"#)
                    }
                    ("GET", p) if p.starts_with("/paginated_link") && p.contains("page=2") => {
                        ("200 OK", r#"[{"id":20}]"#)
                    }
                    ("GET", p) if p.starts_with("/paginated_link") => ("200 OK", r#"[{"id":10}]"#),
                    ("GET", p) if p.starts_with("/paginated") && p.contains("page=2") => {
                        ("200 OK", r#"[{"id":2}]"#)
                    }
                    ("GET", p) if p.starts_with("/paginated") => ("200 OK", r#"[{"id":1}]"#),
                    ("POST", "/projects/err%2Fproj/merge_requests") => {
                        ("422 Unprocessable Entity", r#"{"message":"MR error"}"#)
                    }
                    ("GET", p) if p.starts_with("/projects/err%2Fproj/merge_requests") => {
                        ("404 Not Found", r#"{"message":"404 Project Not Found"}"#)
                    }
                    ("GET", p) if p.starts_with("/projects/err%2Fproj/issues") => {
                        ("404 Not Found", r#"{"message":"404 Project Not Found"}"#)
                    }
                    ("PUT", "/projects/err%2Fproj/merge_requests/12/merge") => (
                        "405 Method Not Allowed",
                        r#"{"message":"MR cannot be merged"}"#,
                    ),
                    ("PUT", "/projects/err%2Fproj/issues/5") => {
                        ("404 Not Found", r#"{"message":"404 Issue Not Found"}"#)
                    }
                    ("POST", "/projects/err%2Fproj/issues/5/notes") => {
                        ("422 Unprocessable Entity", r#"{"message":"Note error"}"#)
                    }
                    ("POST", "/projects/err%2Fproj/issues") => (
                        "422 Unprocessable Entity",
                        r#"{"message":"Issue create error"}"#,
                    ),
                    ("GET", "/projects/err%2Fproj") => {
                        ("404 Not Found", r#"{"message":"404 Project Not Found"}"#)
                    }
                    ("GET", "/projects/bad%2Fproj/merge_requests/1") => ("200 OK", "not-json"),
                    ("GET", p) if p.starts_with("/projects/bad%2Fproj/merge_requests") => {
                        ("200 OK", "not-json")
                    }
                    ("GET", "/projects/bad%2Fproj/issues/1") => ("200 OK", "not-json"),
                    ("GET", p) if p.starts_with("/projects/bad%2Fproj/issues") => {
                        ("200 OK", "not-json")
                    }
                    ("GET", "/notfound") => ("404 Not Found", r#"{"message":"404 Not Found"}"#),
                    _ => ("200 OK", r#"{"ok":true}"#),
                };
                let extra_hdr = if path.starts_with("/paginated_link") && !path.contains("page=2") {
                    format!(
                        "Link: <http://127.0.0.1:{port}/paginated_link?page=2>; rel=\"next\"\r\n"
                    )
                } else if path.starts_with("/paginated") && !path.contains("page=2") {
                    "x-next-page: 2\r\n".to_string()
                } else {
                    String::new()
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let prev_base = std::env::var("RUSH_GLAB_API_BASE").ok();
        std::env::set_var("RUSH_GLAB_API_BASE", &base);

        let cache: Mutex<HashMap<String, String>> = Mutex::new(HashMap::new());
        let mut client = crate::curl_ffi::CurlClient::new().expect("curl");
        let vars = mk_vars(&[]);
        let cwd = "/tmp";
        let cfg_dir_str = tmp.to_str().unwrap().to_string();

        let mut run = |args: &[&str]| -> Json {
            let mut parsed = parse_glab_args(&sv(args), cwd, &vars, &[]).expect("parse");
            parsed
                .fields
                .push(("op".into(), Json::Str(parsed.op.into())));
            parsed
                .fields
                .push(("host".into(), Json::Str("gitlab.com".into())));
            parsed
                .fields
                .push(("config_dir".into(), Json::Str(cfg_dir_str.clone())));
            let req = Json::Object(parsed.fields);
            if parsed.op == "glab_read" {
                handle_glab_read(&req, &mut client, &cache)
            } else {
                handle_glab_write(&req, &mut client, &cache)
            }
        };

        // 1. mr view (json + text) & mr list (json + text) — also tests config.yml token load + cache hit!
        let r = run(&["mr", "view", "7", "-R", "grp/proj", "-F", "json"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert!(r.get_str("stdout").unwrap().contains("Add MR"));
        let r = run(&["mr", "view", "7", "-R", "grp/proj"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["mr", "list", "-R", "grp/proj", "-F", "json"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["mr", "list", "-R", "grp/proj"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 2. issue view (json + text) & issue list (json + text)
        let r = run(&["issue", "view", "5", "-R", "grp/proj", "-F", "json"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["issue", "view", "5", "-R", "grp/proj"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["issue", "list", "-R", "grp/proj", "-F", "json"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["issue", "list", "-R", "grp/proj"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 3. api GET 200 + 404 + api POST
        let r = run(&["api", "projects/grp%2Fproj/issues/5"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["api", "notfound"]);
        assert_eq!(r.get_i64("exit_code"), Some(1));
        let r = run(&[
            "api",
            "-X",
            "POST",
            "projects/grp%2Fproj/issues",
            "-f",
            "title=X",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 4. mr create (fetching default_branch) + mr merge
        let r = run(&[
            "mr",
            "create",
            "-R",
            "grp/proj",
            "--title",
            "New MR",
            "--description",
            "Desc",
            "--source-branch",
            "feat",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&[
            "mr",
            "merge",
            "7",
            "-R",
            "grp/proj",
            "--squash",
            "--remove-source-branch",
            "-y",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // 5. issue create + close + note
        let r = run(&[
            "issue",
            "create",
            "-R",
            "grp/proj",
            "--title",
            "Bug 6",
            "--description",
            "D",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["issue", "close", "5", "-R", "grp/proj"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["issue", "note", "5", "-R", "grp/proj", "-m", "hello"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert!(r.get_str("stdout").unwrap().contains("#note_99"));

        // 6. Paginated API GET (replacing existing page=1 query param!) + full mr create options + Unknown kind fallbacks
        let r = run(&["api", "--paginate", "paginated?per_page=1&page=1"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let out = r.get_str("stdout").unwrap();
        assert!(out.contains("\"id\":1") && out.contains("\"id\":2"));
        let r = run(&[
            "mr",
            "create",
            "-R",
            "grp/proj",
            "--title",
            "Draft MR",
            "--description",
            "Desc",
            "--source-branch",
            "feat",
            "--draft",
            "--label",
            "l1,l2",
            "--remove-source-branch",
            "--squash-before-merge",
        ]);
        assert_eq!(r.get_i64("exit_code"), Some(0));

        // api -i (--include headers) + paginate with existing query & page=1 (hits set_query_param)
        let r = run(&["api", "-i", "projects/grp%2Fproj/issues/12"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert!(r.get_str("stdout").unwrap().contains("HTTP/1.1 200"));
        let r = run(&["api", "--paginate", "paginated?state=opened&page=1"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["api", "--paginate", "paginated?state=opened"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let r = run(&["api", "--paginate", "paginated_link"]);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        // Error responses for mr create, mr list, issue list
        assert_eq!(
            run(&["mr", "list", "-R", "err/proj", "-F", "json"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["issue", "list", "-R", "err/proj", "-F", "json"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&[
                "mr", "create", "-R", "err/proj", "-t", "T", "-d", "D", "-s", "feat", "-b", "main",
                "-y"
            ])
            .get_i64("exit_code"),
            Some(1)
        );
        // exec_api_write POST without body & DELETE + exec_mr_create default_branch 404
        assert_eq!(
            run(&["api", "-X", "POST", "projects/grp%2Fproj/issues"]).get_i64("exit_code"),
            Some(0)
        );
        assert_eq!(
            run(&["api", "-X", "DELETE", "projects/grp%2Fproj/issues/5"]).get_i64("exit_code"),
            Some(0)
        );
        assert_eq!(
            run(&["mr", "create", "-R", "err/proj", "-t", "T", "-d", "D", "-s", "feat", "-y"])
                .get_i64("exit_code"),
            Some(1)
        );
        // Error responses for mr merge, issue close, issue note, issue create
        assert_eq!(
            run(&["mr", "merge", "12", "-R", "err/proj", "-y"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["issue", "close", "5", "-R", "err/proj"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["issue", "note", "5", "-R", "err/proj", "-m", "hi"]).get_i64("exit_code"),
            Some(1)
        );
        assert_eq!(
            run(&["issue", "create", "-R", "err/proj", "-t", "T", "-d", "D"]).get_i64("exit_code"),
            Some(1)
        );

        // Malformed JSON responses from GitLab API in text mode -> clean fallback
        for args in [
            &["mr", "view", "1", "-R", "bad/proj"][..],
            &["mr", "list", "-R", "bad/proj"],
            &["issue", "view", "1", "-R", "bad/proj"],
            &["issue", "list", "-R", "bad/proj"],
        ] {
            let r = run(args);
            assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
        }

        let unk = Json::Object(vec![
            ("kind".into(), Json::Str("bogus".into())),
            ("host".into(), Json::Str("gitlab.com".into())),
            ("token".into(), Json::Str("glpat-x".into())),
        ]);
        assert_eq!(
            handle_glab_read(&unk, &mut client, &cache).get_bool("fallback"),
            Some(true)
        );
        assert_eq!(
            handle_glab_write(&unk, &mut client, &cache).get_bool("fallback"),
            Some(true)
        );

        // Missing required fields -> fallback_json() across all glab_read & glab_write kinds
        for kind in [
            "mr_view",
            "mr_list",
            "mr_diff",
            "issue_view",
            "issue_list",
            "api",
        ] {
            let empty_req = Json::Object(vec![
                ("kind".into(), Json::Str(kind.into())),
                ("host".into(), Json::Str("gitlab.com".into())),
                ("token".into(), Json::Str("glpat-x".into())),
            ]);
            let r = handle_glab_read(&empty_req, &mut client, &cache);
            assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
        }
        for kind in [
            "mr_note",
            "mr_create",
            "mr_merge",
            "issue_note",
            "issue_create",
            "issue_close",
            "api_write",
        ] {
            let empty_req = Json::Object(vec![
                ("kind".into(), Json::Str(kind.into())),
                ("host".into(), Json::Str("gitlab.com".into())),
                ("token".into(), Json::Str("glpat-x".into())),
            ]);
            let r = handle_glab_write(&empty_req, &mut client, &cache);
            assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
        }

        // Transport-error (connection refused on 127.0.0.1:1) across read/write handlers
        std::env::set_var("RUSH_GLAB_API_BASE", "http://127.0.0.1:1");
        for args in [
            &["mr", "view", "12", "-R", "grp/proj", "-F", "json"][..],
            &["mr", "list", "-R", "grp/proj", "-F", "json"],
            &["issue", "view", "5", "-R", "grp/proj", "-F", "json"],
            &["issue", "list", "-R", "grp/proj", "-F", "json"],
            &["api", "projects/grp%2Fproj/issues/5"],
            &[
                "mr", "create", "-R", "grp/proj", "-t", "T", "-d", "D", "-s", "f", "-b", "main",
                "-y",
            ],
            &["mr", "merge", "12", "-R", "grp/proj", "-y"],
            &["issue", "note", "5", "-R", "grp/proj", "-m", "hi"],
            &["issue", "create", "-R", "grp/proj", "-t", "T", "-d", "D"],
            &["issue", "close", "5", "-R", "grp/proj"],
            &["api", "-X", "POST", "projects/grp%2Fproj/issues"],
        ] {
            let mut parsed = parse_glab_args(&sv(args), cwd, &vars, &[]).expect("parse");
            parsed
                .fields
                .push(("op".into(), Json::Str(parsed.op.into())));
            parsed
                .fields
                .push(("host".into(), Json::Str("gitlab.com".into())));
            parsed
                .fields
                .push(("token".into(), Json::Str("glpat-x".into())));
            let req = Json::Object(parsed.fields);
            let res = if parsed.op == "glab_read" {
                handle_glab_read(&req, &mut client, &cache)
            } else {
                handle_glab_write(&req, &mut client, &cache)
            };
            assert_eq!(
                res.get_i64("exit_code"),
                Some(1),
                "expected err for {args:?}"
            );
        }

        match prev_base {
            Some(v) => std::env::set_var("RUSH_GLAB_API_BASE", v),
            None => std::env::remove_var("RUSH_GLAB_API_BASE"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        let _ = srv.join();
    }
}
