//! `glab issue`（018）。

use super::{flag_format, number_word, push_csv_values, resolve_repo_with_host};
use crate::forge::args::Matches;
use crate::forge::exec::{Ctx, Group, Request};
use crate::forge::spec::{Command, Flag};
use crate::ipc::Json;

const REPO: Flag = Flag::value("repo", Some('R'));
const OUTPUT: Flag = Flag::value("output", Some('F'));
const OUTPUT_FORMAT: Flag = Flag::value("output-format", None);

pub(super) const GROUP: Group = Group {
    commands: &[
        Command::new(&["issue", "view"], &[REPO, OUTPUT, OUTPUT_FORMAT]),
        Command::new(
            &["issue", "list"],
            &[
                REPO,
                OUTPUT,
                OUTPUT_FORMAT,
                Flag::value("state", None),
                Flag::bool("all", Some('A')),
                Flag::bool("closed", Some('c')),
                Flag::value("per-page", Some('P')),
                Flag::value("page", Some('p')),
            ],
        ),
        Command::new(
            &["issue", "create"],
            &[
                REPO,
                Flag::value("title", Some('t')),
                Flag::value("description", Some('d')),
                Flag::list("label", Some('l')),
                Flag::bool("yes", Some('y')),
            ],
        ),
        Command::new(&["issue", "close"], &[REPO]),
        Command::new(
            &["issue", "note"],
            &[REPO, Flag::value("message", Some('m'))],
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
        "view" => view(m, ctx),
        "list" => list(m, ctx),
        "create" => create(m, ctx),
        "close" => close(m, ctx),
        "note" => note(m, ctx),
        _ => None,
    }
}

fn view(m: &Matches, ctx: &Ctx) -> Option<Request> {
    let format = flag_format(m)?;
    let iid = number_word(m, '#')?;
    let rref = resolve_repo_with_host(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let fields = vec![
        ("kind".into(), Json::Str("issue_view".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("iid".into(), Json::Str(iid)),
        ("format".into(), Json::Str(format.into())),
    ];
    Some(Request::read(fields).on_host(rref.host))
}

fn list(m: &Matches, ctx: &Ctx) -> Option<Request> {
    if !m.positionals.is_empty() {
        return None;
    }
    let format = flag_format(m)?;
    let mut state = "opened";
    for (flag, value) in &m.set {
        state = match (*flag, value.as_str()) {
            ("state", value) => normalize_issue_state(value)?,
            ("all", "true") => "all",
            ("closed", "true") => "closed",
            _ => continue,
        };
    }
    let positive = |name: &str| match m.get(name) {
        Some(v) => v.parse::<i64>().ok().filter(|n| *n >= 1).map(Some),
        None => Some(None),
    };
    let per_page = positive("per-page")?.unwrap_or(30);
    let page = positive("page")?;
    let rref = resolve_repo_with_host(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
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
    Some(Request::read(fields).on_host(rref.host))
}

fn create(m: &Matches, ctx: &Ctx) -> Option<Request> {
    if !m.positionals.is_empty() {
        return None;
    }
    // Both are required, so that no prompt opens.
    let title = m.get("title").filter(|s| !s.is_empty())?.to_string();
    let description = m.get("description")?.to_string();
    let mut labels = Vec::new();
    for value in m.all("label") {
        push_csv_values(value, &mut labels);
    }
    let rref = resolve_repo_with_host(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let mut fields = vec![
        ("kind".into(), Json::Str("issue_create".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("title".into(), Json::Str(title)),
        ("description".into(), Json::Str(description)),
    ];
    if !labels.is_empty() {
        fields.push(("labels".into(), Json::Str(labels.join(","))));
    }
    Some(Request::write(fields).on_host(rref.host))
}

fn close(m: &Matches, ctx: &Ctx) -> Option<Request> {
    let iid = number_word(m, '#')?;
    let rref = resolve_repo_with_host(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let fields = vec![
        ("kind".into(), Json::Str("issue_close".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("iid".into(), Json::Str(iid)),
    ];
    Some(Request::write(fields).on_host(rref.host))
}

fn note(m: &Matches, ctx: &Ctx) -> Option<Request> {
    let iid = number_word(m, '#')?;
    // Without a message an editor opens.
    let body = m.get("message").filter(|s| !s.is_empty())?.to_string();
    let rref = resolve_repo_with_host(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let fields = vec![
        ("kind".into(), Json::Str("issue_note".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("iid".into(), Json::Str(iid)),
        ("body".into(), Json::Str(body)),
    ];
    Some(Request::write(fields).on_host(rref.host))
}

fn normalize_issue_state(s: &str) -> Option<&'static str> {
    match s {
        "opened" | "open" => Some("opened"),
        "closed" => Some("closed"),
        "all" => Some("all"),
        _ => None,
    }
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
            "issue_create" => exec_issue_create(req, api_base, token, client),
            "issue_close" => exec_issue_close(req, api_base, token, client),
            "issue_note" => {
                let host = req.get_str("host").unwrap_or("gitlab.com");
                exec_issue_note(req, host, api_base, token, client)
            }
            _ => return None,
        })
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
