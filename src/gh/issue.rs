//! `gh issue`（012、016）。

use super::{has_special_assignee, is_numeric_id, push_csv_values, read_file_arg, resolve_repo};
use crate::forge::args::Matches;
use crate::forge::exec::{Ctx, Group, Request};
use crate::forge::spec::{Command, Flag};
use crate::ipc::Json;

const REPO: Flag = Flag::value("repo", Some('R'));
const JSON: Flag = Flag::list("json", None);
const JQ: Flag = Flag::value("jq", Some('q'));
const TITLE: Flag = Flag::value("title", Some('t'));
const BODY: Flag = Flag::value("body", Some('b'));
const BODY_FILE: Flag = Flag::value("body-file", Some('F'));

pub(super) const GROUP: Group = Group {
    commands: &[
        Command::new(&["issue", "view"], &[REPO, JSON, JQ]),
        Command::new(
            &["issue", "list"],
            &[
                REPO,
                JSON,
                JQ,
                Flag::value("state", Some('s')),
                Flag::value("limit", Some('L')),
                Flag::list("label", Some('l')),
                Flag::value("assignee", Some('a')),
            ],
        ),
        Command::new(&["issue", "comment"], &[REPO, BODY, BODY_FILE]),
        Command::new(
            &["issue", "create"],
            &[
                REPO,
                TITLE,
                BODY,
                BODY_FILE,
                Flag::list("label", Some('l')),
                Flag::list("assignee", Some('a')),
            ],
        ),
        Command::new(
            &["issue", "edit"],
            &[
                REPO,
                TITLE,
                BODY,
                BODY_FILE,
                Flag::list("add-label", None),
                Flag::list("remove-label", None),
                Flag::list("add-assignee", None),
                Flag::list("remove-assignee", None),
            ],
        ),
        Command::new(
            &["issue", "close"],
            &[
                REPO,
                Flag::value("reason", Some('r')),
                Flag::value("comment", Some('c')),
            ],
        ),
    ],
    build,
    #[cfg(target_os = "macos")]
    read: exec::read,
    #[cfg(target_os = "macos")]
    write: exec::write,
};

fn build(command: &Command, m: &Matches, ctx: &Ctx) -> Option<Request> {
    match command.path[1] {
        "view" => view(m, ctx).map(Request::read),
        "list" => list(m, ctx).map(Request::read),
        "comment" => comment(m, ctx).map(Request::write),
        "create" => create(m, ctx).map(Request::write),
        "edit" => edit(m, ctx).map(Request::write),
        "close" => close(m, ctx).map(Request::write),
        _ => None,
    }
}

/// The one issue number of the command line.
fn number(m: &Matches) -> Option<&str> {
    match &m.positionals[..] {
        [n] if is_numeric_id(n) => Some(n),
        _ => None,
    }
}

fn csv(m: &Matches, flag: &str) -> Vec<String> {
    let mut out = Vec::new();
    for value in m.all(flag) {
        push_csv_values(value, &mut out);
    }
    out
}

fn strings(values: Vec<String>) -> Json {
    Json::Array(values.into_iter().map(Json::Str).collect())
}

fn view(m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
    let num = number(m)?.to_string();
    let jq = m.get("jq");
    if jq.is_some_and(|jq| !crate::jq::is_supported_filter(jq)) {
        return None;
    }
    let repo = resolve_repo(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let json = m.all("json");
    if json.is_empty() {
        return None;
    }
    let mut out = vec![
        ("kind".into(), Json::Str("issue_view".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num)),
        ("json_fields".into(), Json::Str(json.join(","))),
    ];
    if let Some(jq) = jq {
        out.push(("jq".into(), Json::Str(jq.into())));
    }
    Some(out)
}

fn list(m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
    if !m.positionals.is_empty() {
        return None;
    }
    let jq = m.get("jq");
    if jq.is_some_and(|jq| !crate::jq::is_supported_filter(jq)) {
        return None;
    }
    // `gh` asks who `@me` is.
    let assignee = m.get("assignee").map(str::to_string);
    if assignee
        .as_ref()
        .is_some_and(|a| has_special_assignee(std::slice::from_ref(a)))
    {
        return None;
    }
    let limit = match m.get("limit") {
        Some(limit) => limit.parse::<i64>().ok().filter(|l| *l >= 1)?,
        None => 30,
    };
    let repo = resolve_repo(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let json = m.all("json");
    if json.is_empty() {
        return None;
    }
    let mut out = vec![
        ("kind".into(), Json::Str("issue_list".into())),
        ("repo".into(), Json::Str(repo)),
        ("json_fields".into(), Json::Str(json.join(","))),
        (
            "state".into(),
            Json::Str(m.get("state").unwrap_or("open").into()),
        ),
        ("limit".into(), Json::Int(limit)),
    ];
    let labels = m.all("label");
    if !labels.is_empty() {
        out.push(("label".into(), Json::Str(labels.join(","))));
    }
    if let Some(a) = m.get("assignee") {
        out.push(("assignee".into(), Json::Str(a.into())));
    }
    if let Some(jq) = jq {
        out.push(("jq".into(), Json::Str(jq.into())));
    }
    Some(out)
}

/// `--body` or `--body-file`, not both.
fn body(m: &Matches, ctx: &Ctx) -> Option<Option<String>> {
    match (m.get("body"), m.get("body-file")) {
        (Some(b), None) => Some(Some(b.to_string())),
        (None, Some(f)) => Some(Some(read_file_arg(f, ctx.cwd)?)),
        (None, None) => Some(None),
        (Some(_), Some(_)) => None,
    }
}

fn comment(m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
    // Without a body `gh` opens an editor.
    let body = body(m, ctx)??;
    let repo = resolve_repo(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let num = number(m)?;
    Some(vec![
        ("kind".into(), Json::Str("issue_comment".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num.into())),
        ("body".into(), Json::Str(body)),
    ])
}

fn create(m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
    if !m.positionals.is_empty() {
        return None;
    }
    let title = m.get("title").filter(|t| !t.is_empty())?.to_string();
    let body = body(m, ctx)??;
    let (labels, assignees) = (csv(m, "label"), csv(m, "assignee"));
    if has_special_assignee(&assignees) {
        return None;
    }
    let repo = resolve_repo(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let mut out = vec![
        ("kind".into(), Json::Str("issue_create".into())),
        ("repo".into(), Json::Str(repo)),
        ("title".into(), Json::Str(title)),
        ("body".into(), Json::Str(body)),
    ];
    if !labels.is_empty() {
        out.push(("labels".into(), strings(labels)));
    }
    if !assignees.is_empty() {
        out.push(("assignees".into(), strings(assignees)));
    }
    Some(out)
}

fn edit(m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
    let num = match &m.positionals[..] {
        [] => None,
        _ => Some(number(m)?),
    };
    let title = m.get("title");
    let body = body(m, ctx)?;
    let lists = [
        ("add_labels", csv(m, "add-label")),
        ("remove_labels", csv(m, "remove-label")),
        ("add_assignees", csv(m, "add-assignee")),
        ("remove_assignees", csv(m, "remove-assignee")),
    ];
    if has_special_assignee(&lists[2].1) || has_special_assignee(&lists[3].1) {
        return None;
    }
    // Without any field `gh issue edit` asks.
    if title.is_none() && body.is_none() && lists.iter().all(|(_, l)| l.is_empty()) {
        return None;
    }
    let repo = resolve_repo(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let mut out = vec![
        ("kind".into(), Json::Str("issue_edit".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num?.into())),
    ];
    if let Some(t) = title {
        out.push(("title".into(), Json::Str(t.into())));
    }
    if let Some(b) = body {
        out.push(("body".into(), Json::Str(b)));
    }
    for (key, values) in lists {
        if !values.is_empty() {
            out.push((key.into(), strings(values)));
        }
    }
    Some(out)
}

fn close(m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
    let reason = match m.get("reason") {
        None => None,
        Some("completed") => Some("completed"),
        Some("not_planned" | "not planned") => Some("not_planned"),
        Some(_) => return None,
    };
    let repo = resolve_repo(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let num = number(m)?;
    let mut out = vec![
        ("kind".into(), Json::Str("issue_close".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num.into())),
    ];
    if let Some(r) = reason {
        out.push(("reason".into(), Json::Str(r.into())));
    }
    if let Some(c) = m.get("comment") {
        out.push(("comment".into(), Json::Str(c.into())));
    }
    Some(out)
}

#[cfg(target_os = "macos")]
mod exec {
    use super::super::daemon::*;
    use super::super::pct_encode;
    use crate::curl_ffi::CurlClient;
    use crate::ipc::Json;

    pub(super) fn read(
        kind: &str,
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Option<Json> {
        Some(match kind {
            "issue_view" => exec_issue_view(req, api_base, token, client),
            "issue_list" => exec_issue_list(req, api_base, token, client),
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
            "issue_comment" => exec_issue_comment(req, api_base, token, client),
            "issue_create" => exec_issue_create(req, api_base, token, client),
            "issue_edit" => {
                let host = req.get_str("host").unwrap_or("github.com");
                exec_issue_edit(req, host, api_base, token, client)
            }
            "issue_close" => exec_issue_close(req, api_base, token, client),
            _ => return None,
        })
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
        let raw = match read_json(&resp.body, req.get_str("jq").is_some()) {
            Ok(raw) => raw,
            Err(reply) => return reply,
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
        let read = each_page(
            client,
            url,
            &hdrs,
            api_base,
            req.get_str("jq").is_some(),
            |page| {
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
            },
        );
        if let Err(reply) = read {
            return reply;
        }
        let mut out = Json::Array(items).to_json_string();
        out.push('\n');
        ok_result(0, out, String::new())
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
}
