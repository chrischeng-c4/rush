//! `gh api`（012、016）。

use std::collections::HashMap;
use std::path::Path;

use super::{detect_git_branch, pct_encode, read_file_arg, resolve_repo};
use crate::forge::args::Matches;
use crate::forge::exec::{Ctx, Group, Request};
use crate::forge::spec::{Command, Flag};
use crate::ipc::Json;
use crate::shell::Var;

const FLAGS: &[Flag] = &[
    Flag::bool("paginate", None),
    Flag::bool("include", Some('i')),
    Flag::bool("silent", None),
    Flag::value("jq", Some('q')),
    Flag::value("method", Some('X')),
    Flag::list("header", Some('H')),
    Flag::value("hostname", None),
    Flag::list("input", None),
    Flag::list("raw-field", Some('f')),
    Flag::list("field", Some('F')),
];

pub(super) const GROUP: Group = Group {
    commands: &[Command::new(&["api"], FLAGS)],
    build,
    #[cfg(target_os = "macos")]
    read: exec::read,
    #[cfg(target_os = "macos")]
    write: exec::write,
};

fn build(_command: &Command, m: &Matches, ctx: &Ctx) -> Option<Request> {
    let (cwd, vars, temp) = (ctx.cwd, ctx.vars, ctx.temp);
    let paginate = m.flag("paginate");
    let include_headers = m.flag("include");
    let silent = m.flag("silent");
    let jq_filter = m.get("jq").map(str::to_string);
    let method = m.get("method").map(str::to_ascii_uppercase);
    let host_override = m.get("hostname").map(str::to_string);
    let headers: Vec<Json> = m
        .all("header")
        .into_iter()
        .map(|h| Json::Str(h.to_string()))
        .collect();
    let input_body = match m.all("input")[..] {
        [] => None,
        [path] => Some(read_file_arg(path, cwd)?),
        _ => return None,
    };
    // `-f` and `-F` keep the order in which they were given.
    let mut fields: Vec<(String, Json)> = Vec::new();
    for (flag, word) in &m.set {
        let typed = match *flag {
            "raw-field" => false,
            "field" => true,
            _ => continue,
        };
        let (k, v) = word.split_once('=')?;
        if k.is_empty() || k.contains('[') || k.contains(']') {
            return None;
        }
        let value = if typed {
            parse_typed_api_field(v, cwd, vars, temp)?
        } else {
            Json::Str(v.to_string())
        };
        fields.push((k.to_string(), value));
    }
    let [endpoint] = &m.positionals[..] else {
        return None;
    };
    let endpoint = Some(endpoint.clone());

    if let Some(ref jq) = jq_filter {
        if include_headers || silent || !crate::jq::is_supported_filter(jq) {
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
            return Some(Request {
                write: op == "gh_write",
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
        return Some(Request {
            write: op == "gh_write",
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
        return Some(Request {
            write: false,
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

    Some(Request {
        write: true,
        fields: req_fields,
        host_override,
    })
}

pub(super) fn parse_typed_api_field(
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

pub(super) fn expand_api_endpoint(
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

#[cfg(target_os = "macos")]
mod exec {
    use super::super::daemon::*;
    use super::{is_confirmed_graphql_mutation, is_confirmed_graphql_query};
    use crate::curl_ffi::{CurlClient, HttpResponse};
    use crate::ipc::{self, Json};

    pub(super) fn read(
        kind: &str,
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Option<Json> {
        Some(match kind {
            "api" => exec_api(req, api_base, token, client),
            "api_graphql" => exec_api_graphql(req, api_base, token, client),
            _ => return None,
        })
    }

    pub(super) fn write(
        kind: &str,
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Option<Json> {
        Some(match kind {
            "api_write" => exec_api_write(req, api_base, token, client),
            "api_graphql_mutation" => exec_api_graphql_mutation(req, api_base, token, client),
            _ => return None,
        })
    }

    fn exec_api(req: &Json, api_base: &str, token: Option<&str>, client: &mut CurlClient) -> Json {
        let ep = req.get_str("endpoint").unwrap_or("");
        let paginate = req.get_bool("paginate").unwrap_or(false);
        let include = req.get_bool("include").unwrap_or(false);
        let silent = req.get_bool("silent").unwrap_or(false);
        let extra = collect_str_array(req, "headers");
        let filter = if let Some(jq) = req.get_str("jq") {
            let Some(filter) = crate::jq::ApiJqFilter::parse(jq) else {
                return fallback_json();
            };
            Some(filter)
        } else {
            None
        };

        let Some(mut url) = api_url(api_base, ep) else {
            return fallback_json();
        };

        let hdrs = base_headers(token, "application/vnd.github+json", &extra);
        let mut combined_out = String::new();
        let mut raw_bytes = 0usize;
        let mut relative_links_allowed = true;

        for _page in 0..MAX_API_PAGES {
            let (resp, stayed_on_origin) =
                match client.request_tracking_origin("GET", &url, &hdrs, None) {
                    Ok(r) => r,
                    Err(e) => return ok_result(1, String::new(), format!("gh: {e}\n")),
                };
            relative_links_allowed &= stayed_on_origin;
            if resp.status >= 400 {
                return http_error_result(resp.status, &resp.body, &resp.headers);
            }
            if let Some(filter) = &filter {
                // Keep the same aggregate input limit even when a filter
                // discards most of the response. A 204 has no JSON document.
                raw_bytes += resp.body.len();
                if raw_bytes > ipc::RPC_LIMIT {
                    return fallback_json();
                }
                if resp.status != 204 {
                    match filter.evaluate(&resp.body) {
                        Ok(output) => combined_out.push_str(&String::from_utf8_lossy(&output)),
                        Err(err) => return ok_result(1, String::new(), format!("{err}\n")),
                    }
                }
            } else {
                combined_out.push_str(&format_api_output(
                    resp.status,
                    &resp.headers,
                    &resp.body,
                    include,
                    silent,
                ));
                // Keep the original body limit for an unfiltered response.
                if combined_out.len() > ipc::RPC_LIMIT {
                    return fallback_json();
                }
            }
            // A filter can expand its input. Preserve the direct client's
            // output; the daemon enforces its separate serialized reply limit.
            if !paginate {
                return ok_result(0, combined_out, String::new());
            }
            match crate::forge::pagination::next_link(&resp.headers) {
                Ok(Some(next)) => {
                    let Some(next_url) = crate::forge::pagination::api_next_url(
                        next,
                        api_base,
                        relative_links_allowed,
                    ) else {
                        return fallback_json();
                    };
                    url = next_url;
                }
                Ok(None) => return ok_result(0, combined_out, String::new()),
                _ => return fallback_json(),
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
        let filter = if let Some(jq) = req.get_str("jq") {
            let Some(filter) = crate::jq::ApiJqFilter::parse(jq) else {
                return fallback_json();
            };
            Some(filter)
        } else {
            None
        };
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
        if let Some(filter) = filter {
            if resp.status == 204 {
                return ok_result(0, String::new(), String::new());
            }
            let input = match crate::jq::ApiJqFilter::parse_response(&resp.body) {
                Ok(input) => input,
                Err(err) => return ok_result(1, String::new(), format!("{err}\n")),
            };
            // Retain the existing GraphQL error response, but only after
            // establishing that the entire original JSON document is valid.
            let res = graphql_result(req, &resp, include, silent);
            if res.get_i64("exit_code") != Some(0) {
                return res;
            }
            return match filter.evaluate_response(input) {
                Ok(output) => ok_result(
                    0,
                    String::from_utf8_lossy(&output).into_owned(),
                    String::new(),
                ),
                Err(err) => ok_result(1, String::new(), format!("{err}\n")),
            };
        }
        graphql_result(req, &resp, include, silent)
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
}
