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

    let host = parsed
        .host_override
        .map(|h| normalize_host(&h))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            env_lookup(vars, temp, "GITLAB_HOST")
                .map(|h| normalize_host(&h))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "gitlab.com".to_string());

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
    }
    if let Some(cfg_dir) = resolve_config_dir(vars, temp) {
        parsed
            .fields
            .push(("config_dir".into(), Json::Str(cfg_dir)));
    }

    let req = Json::Object(parsed.fields);
    let dir = ipc::daemon_dir(None);
    let resp = ipc::rpc_call(&dir, &req, 35_000).ok()?;

    if resp.get_bool("ok") != Some(true) || resp.get_bool("fallback") == Some(true) {
        return None;
    }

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
    use crate::curl_ffi::CurlClient;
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
            resolve_cached_token(&host, req.get_str("config_dir"), token_cache)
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
            return fallback_json();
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
            return fallback_json();
        };

        match kind {
            "api_write" => exec_api_write(req, &api_base, token.as_deref(), client),
            "mr_create" => exec_mr_create(req, &api_base, token.as_deref(), client),
            "mr_merge" => exec_mr_merge(req, &api_base, token.as_deref(), client),
            "issue_create" => exec_issue_create(req, &api_base, token.as_deref(), client),
            "issue_close" => exec_issue_close(req, &api_base, token.as_deref(), client),
            "issue_note" => exec_issue_note(req, &host, &api_base, token.as_deref(), client),
            _ => fallback_json(),
        }
    }

    fn resolve_cached_token(
        host: &str,
        config_dir: Option<&str>,
        cache: &Mutex<HashMap<String, String>>,
    ) -> Option<String> {
        let cache_key = format!("{}\0{host}", config_dir.unwrap_or(""));
        if let Ok(guard) = cache.lock() {
            if let Some(t) = guard.get(&cache_key) {
                return Some(t.clone());
            }
        }

        // 1. Read `~/.config/glab-cli/config.yml` (or caller's GLAB_CONFIG_DIR)
        let cfg_path = config_dir
            .filter(|s| !s.is_empty())
            .map(|d| PathBuf::from(d).join("config.yml"))
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .map(|h| {
                        PathBuf::from(h)
                            .join(".config")
                            .join("glab-cli")
                            .join("config.yml")
                    })
            });
        let tok = cfg_path
            .as_deref()
            .and_then(|p| read_token_from_config_yml(p, host))
            .or_else(|| fetch_token_via_glab_auth_status(host, config_dir))?;

        if let Ok(mut guard) = cache.lock() {
            guard.insert(cache_key, tok.clone());
        }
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

    fn fetch_token_via_glab_auth_status(host: &str, config_dir: Option<&str>) -> Option<String> {
        let mut cmd = Command::new("glab");
        cmd.args(["auth", "status", "--hostname", host, "--show-token"])
            .stdin(Stdio::null());
        if let Some(d) = config_dir.filter(|s| !s.is_empty()) {
            cmd.env("GLAB_CONFIG_DIR", d);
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

    fn build_api_url(api_base: &str, ep: &str) -> String {
        if ep.starts_with("http://") || ep.starts_with("https://") {
            return ep.to_string();
        }
        let mut trimmed = ep.trim_start_matches('/');
        if api_base.ends_with("/api/v4") {
            if let Some(rest) = trimmed.strip_prefix("api/v4/") {
                trimmed = rest;
            }
        }
        format!("{api_base}/{trimmed}")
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

    fn exec_api(req: &Json, api_base: &str, token: Option<&str>, client: &mut CurlClient) -> Json {
        let ep = req.get_str("endpoint").unwrap_or("");
        let paginate = req.get_bool("paginate").unwrap_or(false);
        let include = req.get_bool("include").unwrap_or(false);
        let silent = req.get_bool("silent").unwrap_or(false);
        let extra = collect_str_array(req, "headers");

        let mut url = build_api_url(api_base, ep);
        let hdrs = base_headers(token, &extra);
        let mut combined_out = String::new();

        for _page in 0..50 {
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
            if !paginate {
                break;
            }
            if let Some(next_url) = extract_next_link(&resp.headers) {
                url = next_url;
            } else if let Some(next_page) = extract_x_next_page(&resp.headers) {
                url = set_query_param(&url, "page", &next_page);
            } else {
                break;
            }
        }

        ok_result(0, combined_out, String::new())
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

        let url = build_api_url(api_base, ep);
        let (hdrs, body_opt) = if has_body {
            (base_write_headers(token, &extra), Some(raw_body.as_bytes()))
        } else if matches!(method, "POST" | "PUT" | "PATCH") {
            (base_write_headers(token, &extra), None)
        } else {
            (base_headers(token, &extra), None)
        };

        let resp = match client.request(method, &url, &hdrs, body_opt) {
            Ok(r) => r,
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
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
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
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
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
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
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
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
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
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
            Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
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
