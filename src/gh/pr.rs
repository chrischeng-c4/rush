//! `gh pr`（012、016）。

use std::path::Path;

use super::{detect_git_branch, is_numeric_id, read_file_arg, resolve_repo};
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
        Command::new(&["pr", "view"], &[REPO, JSON, JQ]),
        Command::new(
            &["pr", "list"],
            &[
                REPO,
                JSON,
                JQ,
                Flag::value("state", Some('s')),
                Flag::value("limit", Some('L')),
                Flag::value("base", Some('B')),
                Flag::value("head", Some('H')),
            ],
        ),
        Command::new(&["pr", "checks"], &[REPO, JSON, JQ]),
        Command::new(&["pr", "diff"], &[REPO]),
        Command::new(
            &["pr", "create"],
            &[
                REPO,
                TITLE,
                BODY,
                BODY_FILE,
                Flag::value("base", Some('B')),
                Flag::value("head", Some('H')),
                Flag::bool("draft", Some('d')),
            ],
        ),
        Command::new(
            &["pr", "merge"],
            &[
                REPO,
                BODY,
                BODY_FILE,
                Flag::bool("merge", Some('m')),
                Flag::bool("squash", Some('s')),
                Flag::bool("rebase", Some('r')),
                Flag::bool("delete-branch", Some('d')),
                Flag::bool("auto", None),
                Flag::value("subject", Some('t')),
                Flag::value("match-head-commit", None),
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
        "view" => query("pr_view", m, ctx).map(Request::read),
        "list" => list(m, ctx).map(Request::read),
        "checks" => query("pr_checks", m, ctx).map(Request::read),
        "diff" => diff(m, ctx).map(Request::read),
        "create" => create(m, ctx).map(Request::write),
        "merge" => merge(m, ctx).map(Request::write),
        _ => None,
    }
}

/// The one pull request number of the command line.
fn number(m: &Matches) -> Option<&str> {
    match &m.positionals[..] {
        [n] if is_numeric_id(n) => Some(n),
        _ => None,
    }
}

/// `view` and `checks`: one pull request with `--json`.
fn query(kind: &str, m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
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
        ("kind".into(), Json::Str(kind.into())),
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
        ("kind".into(), Json::Str("pr_list".into())),
        ("repo".into(), Json::Str(repo)),
        ("json_fields".into(), Json::Str(json.join(","))),
        (
            "state".into(),
            Json::Str(m.get("state").unwrap_or("open").into()),
        ),
        ("limit".into(), Json::Int(limit)),
    ];
    for key in ["base", "head"] {
        if let Some(v) = m.get(key) {
            out.push((key.into(), Json::Str(v.into())));
        }
    }
    if let Some(jq) = jq {
        out.push(("jq".into(), Json::Str(jq.into())));
    }
    Some(out)
}

fn diff(m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
    let repo = resolve_repo(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let num = number(m)?;
    Some(vec![
        ("kind".into(), Json::Str("pr_diff".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num.into())),
    ])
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

fn create(m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
    if !m.positionals.is_empty() {
        return None;
    }
    let title = m.get("title").filter(|t| !t.is_empty())?.to_string();
    // Without a body `gh` opens an editor.
    let body = body(m, ctx)??;
    let repo = resolve_repo(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let head = match m.get("head") {
        Some(h) if !h.is_empty() => h.to_string(),
        None => detect_git_branch(Path::new(ctx.cwd))?,
        _ => return None,
    };
    let mut out = vec![
        ("kind".into(), Json::Str("pr_create".into())),
        ("repo".into(), Json::Str(repo)),
        ("title".into(), Json::Str(title)),
        ("body".into(), Json::Str(body)),
        ("head".into(), Json::Str(head)),
        ("draft".into(), Json::Bool(m.flag("draft"))),
    ];
    if let Some(b) = m.get("base").filter(|s| !s.is_empty()) {
        out.push(("base".into(), Json::Str(b.into())));
    }
    Some(out)
}

fn merge(m: &Matches, ctx: &Ctx) -> Option<Vec<(String, Json)>> {
    // One explicit method, so that the default never differs from `gh`.
    let method = match (m.flag("merge"), m.flag("squash"), m.flag("rebase")) {
        (true, false, false) => "merge",
        (false, true, false) => "squash",
        (false, false, true) => "rebase",
        _ => return None,
    };
    // Without the `--repo` flag `gh` also switches to the base branch and deletes the
    // local branch.
    if m.flag("delete-branch") && m.get("repo").is_none() {
        return None;
    }
    let body = body(m, ctx)?;
    let repo = resolve_repo(m.get("repo"), ctx.cwd, ctx.vars, ctx.temp)?;
    let num = number(m)?;
    let mut out = vec![
        ("kind".into(), Json::Str("pr_merge".into())),
        ("repo".into(), Json::Str(repo)),
        ("number".into(), Json::Str(num.into())),
        ("merge_method".into(), Json::Str(method.into())),
        ("delete_branch".into(), Json::Bool(m.flag("delete-branch"))),
        ("auto".into(), Json::Bool(m.flag("auto"))),
    ];
    if let Some(s) = m.get("subject") {
        out.push(("subject".into(), Json::Str(s.into())));
    }
    if let Some(b) = body {
        out.push(("body".into(), Json::Str(b)));
    }
    if let Some(sha) = m.get("match-head-commit") {
        out.push(("sha".into(), Json::Str(sha.into())));
    }
    Some(out)
}

#[cfg(target_os = "macos")]
mod exec {
    use super::super::daemon::*;
    use super::super::pct_encode;
    use crate::curl_ffi::CurlClient;
    use crate::curl_ffi::HttpResponse;
    use crate::ipc::Json;

    pub(super) fn read(
        kind: &str,
        req: &Json,
        api_base: &str,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Option<Json> {
        Some(match kind {
            "pr_view" => exec_pr_view(req, api_base, token, client),
            "pr_list" => exec_pr_list(req, api_base, token, client),
            "pr_checks" => exec_pr_checks(req, api_base, token, client),
            "pr_diff" => exec_pr_diff(req, api_base, token, client),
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
            "pr_create" => exec_pr_create(req, api_base, token, client),
            "pr_merge" => exec_pr_merge(req, api_base, token, client),
            _ => return None,
        })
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
        let raw = match read_json(&resp.body, req.get_str("jq").is_some()) {
            Ok(raw) => raw,
            Err(reply) => return reply,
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
        // The API takes `owner:branch` only and ignores anything else; `gh` compares the
        // branch name. Both filters read full pages.
        let head = req.get_str("head").filter(|h| !h.is_empty());
        let per_page = if state == "merged" || head.is_some() {
            100
        } else {
            limit.min(100)
        };
        let mut url =
            format!("{api_base}/repos/{repo}/pulls?state={api_state}&per_page={per_page}");
        if let Some(b) = req.get_str("base") {
            url.push_str(&format!("&base={}", pct_encode(b)));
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
                    if state == "merged"
                        && item
                            .get("merged_at")
                            .map(|v| *v == Json::Null)
                            .unwrap_or(true)
                    {
                        continue;
                    }
                    let branch = item.get("head").and_then(|h| h.get_str("ref"));
                    if head.is_some() && branch != head {
                        continue;
                    }
                    items.push(project_pr(item, &fields).ok_or_else(fallback_json)?);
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

    /// Every entry of `key` in a paged object. The fallback when the API
    /// counts more entries than its pages held.
    fn all_entries(
        client: &mut CurlClient,
        url: String,
        hdrs: &[String],
        api_base: &str,
        key: &str,
        jq: bool,
    ) -> Result<Vec<Json>, Json> {
        let mut all = Vec::new();
        let mut total = 0;
        each_page(client, url, hdrs, api_base, jq, |page| {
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
        let jq = req.get_str("jq").is_some();
        let pr_json = match read_json(&pr_resp.body, jq) {
            Ok(raw) => raw,
            Err(reply) => return reply,
        };
        let Some(sha) = pr_json.get("head").and_then(|h| h.get_str("sha")) else {
            return fallback_json();
        };

        // gh shows both kinds: check runs and commit statuses.
        let commit = format!("{api_base}/repos/{repo}/commits/{sha}");
        let url = format!("{commit}/check-runs?per_page=100");
        let runs = match all_entries(client, url, &hdrs, api_base, "check_runs", jq) {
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
        let statuses = match all_entries(client, url, &hdrs, api_base, "statuses", jq) {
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
