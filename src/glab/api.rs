//! `glab api`（018）。

use super::{parse_repo_spec, pct_encode, read_file_arg, resolve_repo_with_host};
use crate::forge::args::Matches;
use crate::forge::exec::{Ctx, Group, Request};
use crate::forge::spec::{Command, Flag};
use crate::ipc::Json;

const FLAGS: &[Flag] = &[
    Flag::bool("paginate", None),
    Flag::bool("include", Some('i')),
    Flag::bool("silent", None),
    Flag::value("method", Some('X')),
    Flag::list("header", Some('H')),
    Flag::value("hostname", None),
    Flag::value("repo", Some('R')),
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
    let method = m.get("method").map(str::to_ascii_uppercase);
    let mut host_override = m.get("hostname").map(str::to_string);
    let repo_flag = m.get("repo").map(str::to_string);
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
            parse_typed_api_field(v, cwd)?
        } else {
            Json::Str(v.to_string())
        };
        fields.push((k.to_string(), value));
    }
    let [endpoint] = &m.positionals[..] else {
        return None;
    };
    let endpoint = Some(endpoint.clone());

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
        return Some(Request::read(req_fields).on_host(host_override));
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
    Some(Request::write(req_fields).on_host(host_override))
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

#[cfg(target_os = "macos")]
mod exec {
    use super::super::daemon::*;
    use crate::curl_ffi::CurlClient;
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
            _ => return None,
        })
    }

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
        let mut relative_links_allowed = true;

        for _page in 0..MAX_API_PAGES {
            let (resp, stayed_on_origin) =
                match client.request_tracking_origin("GET", &url, &hdrs, None) {
                    Ok(r) => r,
                    Err(e) => return ok_result(1, String::new(), format!("glab: {e}\n")),
                };
            relative_links_allowed &= stayed_on_origin;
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
                Ok(None) => match extract_x_next_page(&resp.headers) {
                    Some(next_page) => url = set_query_param(&url, "page", &next_page),
                    None => return ok_result(0, combined_out, String::new()),
                },
                _ => return fallback_json(),
            }
        }

        // Pages are left.
        fallback_json()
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
}
