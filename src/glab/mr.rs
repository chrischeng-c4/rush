//! `glab mr`（018）。

use std::path::Path;

use super::{detect_git_branch, flag_format, number_word, push_csv_values, resolve_repo_with_host};
use crate::forge::args::Matches;
use crate::forge::exec::{Ctx, Group, Request};
use crate::forge::spec::{Command, Flag};
use crate::ipc::Json;

const REPO: Flag = Flag::value("repo", Some('R'));
const OUTPUT: Flag = Flag::value("output", Some('F'));
const OUTPUT_FORMAT: Flag = Flag::value("output-format", None);
const YES: Flag = Flag::bool("yes", Some('y'));

pub(super) const GROUP: Group = Group {
    commands: &[
        Command::new(&["mr", "view"], &[REPO, OUTPUT, OUTPUT_FORMAT]),
        Command::new(
            &["mr", "list"],
            &[
                REPO,
                OUTPUT,
                OUTPUT_FORMAT,
                Flag::value("state", None),
                Flag::bool("all", Some('A')),
                Flag::bool("merged", Some('M')),
                Flag::bool("closed", Some('c')),
                Flag::value("per-page", Some('P')),
                Flag::value("page", Some('p')),
            ],
        ),
        Command::new(
            &["mr", "create"],
            &[
                REPO,
                YES,
                Flag::value("title", Some('t')),
                Flag::value("description", Some('d')),
                Flag::value("source-branch", Some('s')),
                Flag::value("target-branch", Some('b')),
                Flag::list("label", Some('l')),
                Flag::bool("draft", None),
                Flag::bool("remove-source-branch", None),
                Flag::bool("squash-before-merge", None),
            ],
        ),
        Command::new(
            &["mr", "merge"],
            &[
                REPO,
                YES,
                Flag::bool("squash", Some('s')),
                Flag::bool("remove-source-branch", Some('d')),
                Flag::value("message", Some('m')),
                Flag::value("squash-message", None),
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
        "view" => view(m, ctx),
        "list" => list(m, ctx),
        "create" => create(m, ctx),
        "merge" => merge(m, ctx),
        _ => None,
    }
}

fn view(m: &Matches, ctx: &Ctx) -> Option<Request> {
    let format = flag_format(m)?;
    let iid = number_word(m, '!')?;
    let rref = resolve_repo_with_host(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let fields = vec![
        ("kind".into(), Json::Str("mr_view".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("iid".into(), Json::Str(iid)),
        ("format".into(), Json::Str(format.into())),
    ];
    Some(Request::read(fields).to_host(rref.host))
}

fn list(m: &Matches, ctx: &Ctx) -> Option<Request> {
    if !m.positionals.is_empty() {
        return None;
    }
    let format = flag_format(m)?;
    let mut state = "opened";
    for (flag, value) in &m.set {
        state = match (*flag, value.as_str()) {
            ("state", value) => normalize_mr_state(value)?,
            ("all", "true") => "all",
            ("merged", "true") => "merged",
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
        ("kind".into(), Json::Str("mr_list".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("state".into(), Json::Str(state.into())),
        ("per_page".into(), Json::Int(per_page.clamp(1, 100))),
        ("format".into(), Json::Str(format.into())),
    ];
    if let Some(p) = page {
        fields.push(("page".into(), Json::Int(p)));
    }
    Some(Request::read(fields).to_host(rref.host))
}

fn create(m: &Matches, ctx: &Ctx) -> Option<Request> {
    if !m.positionals.is_empty() {
        return None;
    }
    // Both are required, so that no editor opens.
    let title = m.get("title").filter(|s| !s.is_empty())?.to_string();
    let description = m.get("description")?.to_string();
    let source = match m.get("source-branch") {
        Some(s) if !s.is_empty() => s.to_string(),
        Some(_) => return None,
        None => detect_git_branch(Path::new(ctx.cwd))?,
    };
    let mut labels = Vec::new();
    for value in m.all("label") {
        push_csv_values(value, &mut labels);
    }
    let rref = resolve_repo_with_host(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let mut fields = vec![
        ("kind".into(), Json::Str("mr_create".into())),
        ("repo".into(), Json::Str(rref.path)),
        ("title".into(), Json::Str(title)),
        ("description".into(), Json::Str(description)),
        ("source_branch".into(), Json::Str(source)),
        ("draft".into(), Json::Bool(m.flag("draft"))),
        (
            "remove_source_branch".into(),
            Json::Bool(m.flag("remove-source-branch")),
        ),
        (
            "squash_before_merge".into(),
            Json::Bool(m.flag("squash-before-merge")),
        ),
    ];
    if let Some(tb) = m.get("target-branch").filter(|s| !s.is_empty()) {
        fields.push(("target_branch".into(), Json::Str(tb.into())));
    }
    if !labels.is_empty() {
        fields.push(("labels".into(), Json::Str(labels.join(","))));
    }
    Some(Request::write(fields).to_host(rref.host))
}

fn merge(m: &Matches, ctx: &Ctx) -> Option<Request> {
    let iid = number_word(m, '!')?;
    let squash = m.flag("squash");
    let remove_source_branch = m.flag("remove-source-branch");
    let message = m.get("message").map(str::to_string);
    let squash_message = m.get("squash-message").map(str::to_string);
    let rref = resolve_repo_with_host(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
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
    Some(Request::write(fields).to_host(rref.host))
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
            "mr_view" => exec_mr_view(req, api_base, token, client),
            "mr_list" => exec_mr_list(req, api_base, token, client),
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
            "mr_create" => exec_mr_create(req, api_base, token, client),
            "mr_merge" => exec_mr_merge(req, api_base, token, client),
            _ => return None,
        })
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
}
