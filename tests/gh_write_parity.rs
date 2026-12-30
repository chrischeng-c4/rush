//! Integration & parity tests for Issue 016 (`gh` write commands via `rush --daemon`):
//! - Localhost mock HTTP/1.1 server capturing exact method, path, headers, and JSON body
//! - Full coverage of:
//!   - `gh issue comment` (`--body`, `--body-file`)
//!   - `gh issue create` (`--title`, `--body`, `--label`, `--assignee`, `-R`)
//!   - `gh issue edit` (`--title`, `--body`, `--add-label`, `--remove-label`, `--add-assignee`, `--remove-assignee`)
//!   - `gh issue close` (`--reason completed|not_planned`, `--comment`)
//!   - `gh pr create` (`--title`, `--body`, `--base`, `--head`, `--draft`, default-branch + git-branch detection)
//!   - `gh pr merge` (`--merge`, `--squash`, `--rebase`, `--delete-branch`, `--auto`)
//!   - `gh api` writes (`-X POST|PATCH|PUT|DELETE`, `-f`/`-F` typed fields, `--input <file>`, GraphQL `mutation`)
//! - Transparent fallback to external `gh` for interactive/missing-arg/ambiguous forms & `RUSH_EXTERNAL=1`
//! - HTTP error propagation & zero token leakage in `stats.json`, `debug-<sid>.log`, and stderr

mod common;
use common::daemon::DaemonGuard;
use common::mock::{MockServer, RecordedReq, Reply};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

fn rush_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rush")
}

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = PathBuf::from(format!("/tmp/rw-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn mock_reply(req: &RecordedReq) -> Reply {
    let (status, body) = route_mock_response(req);
    Reply::new(status, body)
}

fn route_mock_response(req: &RecordedReq) -> (&'static str, String) {
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/repos/acme/demo/issues/42/comments") => (
            "201 Created",
            r#"{"id":9001,"html_url":"https://github.com/acme/demo/issues/42#issuecomment-9001"}"#
                .into(),
        ),
        ("POST", "/repos/acme/demo/issues") => (
            "201 Created",
            r#"{"number":99,"html_url":"https://github.com/acme/demo/issues/99"}"#.into(),
        ),
        ("PATCH", "/repos/acme/demo/issues/42") => (
            "200 OK",
            r#"{"number":42,"html_url":"https://github.com/acme/demo/issues/42","state":"open"}"#
                .into(),
        ),
        ("POST", "/repos/acme/demo/issues/42/labels") => {
            ("200 OK", r#"[{"name":"bug"},{"name":"urgent"}]"#.into())
        }
        ("DELETE", p) if p.starts_with("/repos/acme/demo/issues/42/labels/") => {
            ("200 OK", r#"[]"#.into())
        }
        ("POST", "/repos/acme/demo/issues/42/assignees") => (
            "201 Created",
            r#"{"number":42,"html_url":"https://github.com/acme/demo/issues/42"}"#.into(),
        ),
        ("DELETE", "/repos/acme/demo/issues/42/assignees") => (
            "200 OK",
            r#"{"number":42,"html_url":"https://github.com/acme/demo/issues/42"}"#.into(),
        ),
        ("GET", "/repos/acme/demo") => ("200 OK", r#"{"default_branch":"main"}"#.into()),
        ("POST", "/repos/acme/demo/pulls") => (
            "201 Created",
            r#"{"number":17,"html_url":"https://github.com/acme/demo/pull/17"}"#.into(),
        ),
        ("GET", "/repos/acme/demo/pulls/17") => (
            "200 OK",
            r#"{"number":17,"node_id":"PR_kwDO_17","head":{"ref":"feat/fast-write","repo":{"full_name":"acme/demo"}}}"#
                .into(),
        ),
        ("PUT", "/repos/acme/demo/pulls/17/merge") => (
            "200 OK",
            r#"{"sha":"abc123","merged":true,"message":"Pull Request successfully merged"}"#.into(),
        ),
        ("DELETE", "/repos/acme/demo/git/refs/heads/feat/fast-write") => {
            ("204 No Content", String::new())
        }
        ("POST", "/graphql") => (
            "200 OK",
            r#"{"data":{"enablePullRequestAutoMerge":{"pullRequest":{"number":17}}}}"#.into(),
        ),
        ("POST", p) if p.starts_with("/repos/acme/demo/dispatches") => {
            ("204 No Content", String::new())
        }
        ("PATCH", "/repos/acme/demo/releases/5") => {
            ("200 OK", r#"{"id":5,"draft":false,"tag_name":"v1.0.0"}"#.into())
        }
        ("PUT", "/repos/acme/demo/topics") => ("200 OK", r#"{"names":["rust","cli"]}"#.into()),
        ("DELETE", "/repos/acme/demo/issues/42/lock") => ("204 No Content", String::new()),
        ("POST", "/repos/acme/demo/error-secret") => (
            "422 Unprocessable Entity",
            r#"{"message":"bad token ghp_LEAKED_IN_ERR_BODY and Bearer secret_val"}"#.into(),
        ),
        _ => ("404 Not Found", r#"{"message":"Not Found"}"#.into()),
    }
}

fn install_fake_gh(dir: &Path) -> String {
    let bin_dir = dir.join("fakebin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let fake_gh = bin_dir.join("gh");
    std::fs::write(&fake_gh, "#!/bin/sh\nprintf 'FALLBACK_GH:%s\\n' \"$*\"\n").unwrap();
    unsafe {
        let c = std::ffi::CString::new(fake_gh.to_str().unwrap()).unwrap();
        libc::chmod(c.as_ptr(), 0o755);
    }
    format!("{}:/usr/bin:/bin", bin_dir.display())
}

fn run_rush_gh(
    cmd: &str,
    daemon_dir: &Path,
    path_env: &str,
    cwd: &Path,
    api_base: &str,
    token: &str,
    extra_env: &[(&str, &str)],
) -> std::process::Output {
    let mut c = common::forge_command(rush_bin());
    c.args(["-c", cmd])
        .current_dir(cwd)
        .env("PATH", path_env)
        .env(
            "RUSH_TEST_NATIVE_STUB_DIR",
            path_env.split(':').next().unwrap(),
        )
        .env("RUSH_DAEMON_DIR", daemon_dir)
        .env("RUSH_GH_API_BASE", api_base)
        .env("GH_TOKEN", token)
        .env("HANGAR_SESSION_ID", "gh-write-sess");
    for (k, v) in extra_env {
        c.env(k, v);
    }
    c.output().expect("run rush")
}

fn assert_std_write_headers(req: &RecordedReq, expected_token: &str, expect_json_ct: bool) {
    assert_eq!(
        req.header("accept"),
        Some("application/vnd.github+json"),
        "missing Accept header on {} {}",
        req.method,
        req.path
    );
    assert_eq!(
        req.header("x-github-api-version"),
        Some("2022-11-28"),
        "missing X-GitHub-Api-Version header on {} {}",
        req.method,
        req.path
    );
    assert_eq!(
        req.header("authorization"),
        Some(format!("Bearer {expected_token}").as_str()),
        "missing Authorization header on {} {}",
        req.method,
        req.path
    );
    if expect_json_ct {
        assert_eq!(
            req.header("content-type"),
            Some("application/json"),
            "missing Content-Type: application/json on {} {}",
            req.method,
            req.path
        );
    }
}

#[test]
fn gh_write_commands_parity_against_mock_server() {
    let Some(server) = MockServer::start(mock_reply) else {
        // Under strict Seatbelt no-network, verify daemon RPC routing for gh_write directly.
        let dir = unique_dir("sandbox");
        let daemon = DaemonGuard::start_forge(&dir, &[("RUSH_GH_API_BASE", "http://127.0.0.1:1")]);
        let bad_kind = daemon.rpc(r#"{"op":"gh_write","kind":"repo_delete","host":"github.com"}"#);
        assert!(bad_kind.contains("\"fallback\":true"));
        let bad_gql = daemon.rpc(
            r#"{"op":"gh_write","kind":"api_graphql_mutation","host":"github.com","query":"query { viewer { login } }"}"#,
        );
        assert!(bad_gql.contains("\"fallback\":true"));
        daemon.stop();
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let dir = unique_dir("write-parity");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let path_env = install_fake_gh(&dir);
    let token = "ghp_WRITE_TEST_SECRET_11111";

    let daemon = DaemonGuard::start_forge(
        &dir,
        &[
            ("RUSH_GH_API_BASE", &server.base_url),
            ("NO_PROXY", "127.0.0.1,localhost"),
            ("no_proxy", "127.0.0.1,localhost"),
        ],
    );

    // Enable per-session debug trace so we can verify ZERO token leakage at the end!
    let dbg = daemon.rpc(r#"{"op":"set_debug","session_id":"gh-write-sess","enabled":true}"#);
    assert!(dbg.contains("\"ok\":true"));

    // -----------------------------------------------------------------------
    // 1. `gh issue comment <number> --body <text>` & `--body-file <file>`
    // -----------------------------------------------------------------------
    let out = run_rush_gh(
        r#"gh issue comment 42 --body "Looks great!" -R acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "https://github.com/acme/demo/issues/42#issuecomment-9001\n"
    );
    assert!(out.stderr.is_empty());
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/repos/acme/demo/issues/42/comments");
    assert_std_write_headers(&reqs[0], token, true);
    assert_eq!(reqs[0].body, r#"{"body":"Looks great!"}"#);

    let body_file = work.join("comment.md");
    std::fs::write(&body_file, "Line 1\nLine 2\n").unwrap();
    let out = run_rush_gh(
        r#"gh issue comment 42 --body-file comment.md --repo acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "https://github.com/acme/demo/issues/42#issuecomment-9001\n"
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/repos/acme/demo/issues/42/comments");
    assert_eq!(reqs[0].body, r#"{"body":"Line 1\nLine 2\n"}"#);

    // -----------------------------------------------------------------------
    // 2. `gh issue create --title <t> --body <b> [--label ...] [--assignee ...] [-R ...]`
    // -----------------------------------------------------------------------
    let out = run_rush_gh(
        r#"gh issue create --title "Bug report" --body "Steps to repro" --label "bug,p1" --label triaged --assignee alice --assignee bob -R acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "https://github.com/acme/demo/issues/99\n"
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/repos/acme/demo/issues");
    assert_std_write_headers(&reqs[0], token, true);
    assert_eq!(
        reqs[0].body,
        r#"{"title":"Bug report","body":"Steps to repro","labels":["bug","p1","triaged"],"assignees":["alice","bob"]}"#
    );

    // -----------------------------------------------------------------------
    // 3. `gh issue edit <number> [--title] [--body] [--add-label] [--remove-label] [--add-assignee]`
    // -----------------------------------------------------------------------
    let out = run_rush_gh(
        r#"gh issue edit 42 --title "New title" --body "New body" --add-label "bug,urgent" --remove-label "help wanted" --add-assignee alice --remove-assignee bob -R acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "https://github.com/acme/demo/issues/42\n"
    );
    let reqs = server.take_recorded();
    assert_eq!(
        reqs.len(),
        5,
        "expected 5 requests for full issue edit: {reqs:?}"
    );

    assert_eq!(reqs[0].method, "PATCH");
    assert_eq!(reqs[0].path, "/repos/acme/demo/issues/42");
    assert_std_write_headers(&reqs[0], token, true);
    assert_eq!(reqs[0].body, r#"{"title":"New title","body":"New body"}"#);

    assert_eq!(reqs[1].method, "POST");
    assert_eq!(reqs[1].path, "/repos/acme/demo/issues/42/labels");
    assert_std_write_headers(&reqs[1], token, true);
    assert_eq!(reqs[1].body, r#"{"labels":["bug","urgent"]}"#);

    assert_eq!(reqs[2].method, "DELETE");
    assert_eq!(
        reqs[2].path,
        "/repos/acme/demo/issues/42/labels/help%20wanted"
    );
    assert_std_write_headers(&reqs[2], token, false);

    assert_eq!(reqs[3].method, "POST");
    assert_eq!(reqs[3].path, "/repos/acme/demo/issues/42/assignees");
    assert_std_write_headers(&reqs[3], token, true);
    assert_eq!(reqs[3].body, r#"{"assignees":["alice"]}"#);

    assert_eq!(reqs[4].method, "DELETE");
    assert_eq!(reqs[4].path, "/repos/acme/demo/issues/42/assignees");
    assert_std_write_headers(&reqs[4], token, true);
    assert_eq!(reqs[4].body, r#"{"assignees":["bob"]}"#);

    // -----------------------------------------------------------------------
    // 4. `gh issue close <number> [--reason completed|not_planned] [--comment ...]`
    // -----------------------------------------------------------------------
    let out = run_rush_gh(
        r#"gh issue close 42 --reason not_planned --comment "Closing as wontfix" -R acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/repos/acme/demo/issues/42/comments");
    assert_std_write_headers(&reqs[0], token, true);
    assert_eq!(reqs[0].body, r#"{"body":"Closing as wontfix"}"#);

    assert_eq!(reqs[1].method, "PATCH");
    assert_eq!(reqs[1].path, "/repos/acme/demo/issues/42");
    assert_std_write_headers(&reqs[1], token, true);
    assert_eq!(
        reqs[1].body,
        r#"{"state":"closed","state_reason":"not_planned"}"#
    );

    let out = run_rush_gh(
        r#"gh issue close 42 --reason completed -R acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(out.status.success());
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "PATCH");
    assert_eq!(
        reqs[0].body,
        r#"{"state":"closed","state_reason":"completed"}"#
    );

    // -----------------------------------------------------------------------
    // 5. `gh pr create --title <t> --body <b> [--base] [--head] [--draft]`
    // -----------------------------------------------------------------------
    let out = run_rush_gh(
        r#"gh pr create --title "Add feature" --body "Details" --base main --head feat/fast-write --draft -R acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "https://github.com/acme/demo/pull/17\n"
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/repos/acme/demo/pulls");
    assert_std_write_headers(&reqs[0], token, true);
    assert_eq!(
        reqs[0].body,
        r#"{"title":"Add feature","body":"Details","head":"feat/fast-write","base":"main","draft":true}"#
    );

    // Also test omitting `--base` and `--head` inside a git checkout (auto-detects HEAD + default_branch)
    let git_work = dir.join("gitrepo");
    std::fs::create_dir_all(git_work.join(".git")).unwrap();
    std::fs::write(
        git_work.join(".git/HEAD"),
        "ref: refs/heads/feat/local-br\n",
    )
    .unwrap();
    std::fs::write(
        git_work.join(".git/config"),
        "[remote \"origin\"]\n\turl = https://github.com/acme/demo.git\n",
    )
    .unwrap();
    let out = run_rush_gh(
        r#"gh pr create --title "Auto PR" --body "Auto body""#,
        &dir,
        &path_env,
        &git_work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "https://github.com/acme/demo/pull/17\n"
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/repos/acme/demo");
    assert_eq!(reqs[1].method, "POST");
    assert_eq!(reqs[1].path, "/repos/acme/demo/pulls");
    assert_eq!(
        reqs[1].body,
        r#"{"title":"Auto PR","body":"Auto body","head":"feat/local-br","base":"main"}"#
    );

    // -----------------------------------------------------------------------
    // 6. `gh pr merge <number> (--merge|--squash|--rebase) [--delete-branch] [--auto]`
    // -----------------------------------------------------------------------
    let out = run_rush_gh(
        r#"gh pr merge 17 --squash --delete-branch -R acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 3, "expected GET + PUT + DELETE: {reqs:?}");
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/repos/acme/demo/pulls/17");
    assert_eq!(reqs[1].method, "PUT");
    assert_eq!(reqs[1].path, "/repos/acme/demo/pulls/17/merge");
    assert_std_write_headers(&reqs[1], token, true);
    assert_eq!(reqs[1].body, r#"{"merge_method":"squash"}"#);
    assert_eq!(reqs[2].method, "DELETE");
    assert_eq!(
        reqs[2].path,
        "/repos/acme/demo/git/refs/heads/feat/fast-write"
    );
    assert_std_write_headers(&reqs[2], token, false);

    // `--rebase`
    let out = run_rush_gh(
        r#"gh pr merge 17 --rebase -R acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(out.status.success());
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "PUT");
    assert_eq!(reqs[0].path, "/repos/acme/demo/pulls/17/merge");
    assert_eq!(reqs[0].body, r#"{"merge_method":"rebase"}"#);

    // `--merge` + `--auto` (GraphQL `enablePullRequestAutoMerge`)
    let out = run_rush_gh(
        r#"gh pr merge 17 --merge --auto -R acme/demo"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/repos/acme/demo/pulls/17");
    assert_eq!(reqs[1].method, "POST");
    assert_eq!(reqs[1].path, "/graphql");
    assert_std_write_headers(&reqs[1], token, true);
    assert!(
        reqs[1].body.contains("enablePullRequestAutoMerge")
            && reqs[1].body.contains("\"pullRequestId\":\"PR_kwDO_17\"")
            && reqs[1].body.contains("\"mergeMethod\":\"MERGE\""),
        "unexpected auto-merge payload: {}",
        reqs[1].body
    );

    // -----------------------------------------------------------------------
    // 7. Write `gh api`: POST/PATCH/PUT/DELETE, `-f`/`-F`, `--input`, GraphQL `mutation`
    // -----------------------------------------------------------------------
    // 7a. PATCH with `-f` (string) and `-F` (typed bool/int)
    let out = run_rush_gh(
        r#"gh api -X PATCH /repos/acme/demo/releases/5 -f tag_name=v1.0.0 -F draft=false -F count=3"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        r#"{"id":5,"draft":false,"tag_name":"v1.0.0"}"#
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "PATCH");
    assert_eq!(reqs[0].path, "/repos/acme/demo/releases/5");
    assert_std_write_headers(&reqs[0], token, true);
    assert_eq!(
        reqs[0].body,
        r#"{"tag_name":"v1.0.0","draft":false,"count":3}"#
    );

    // 7b. PUT with `--input <file>`
    let input_json = work.join("topics.json");
    std::fs::write(&input_json, r#"{"names":["rust","cli"]}"#).unwrap();
    let out = run_rush_gh(
        r#"gh api -X PUT /repos/acme/demo/topics --input topics.json"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        r#"{"names":["rust","cli"]}"#
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "PUT");
    assert_eq!(reqs[0].path, "/repos/acme/demo/topics");
    assert_std_write_headers(&reqs[0], token, true);
    assert_eq!(reqs[0].body, r#"{"names":["rust","cli"]}"#);

    // 7c. DELETE without body
    let out = run_rush_gh(
        r#"gh api -X DELETE /repos/acme/demo/issues/42/lock"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "DELETE");
    assert_eq!(reqs[0].path, "/repos/acme/demo/issues/42/lock");
    assert_std_write_headers(&reqs[0], token, false);
    assert!(reqs[0].body.is_empty());

    // 7d. POST with empty body (explicit `-X POST` without fields)
    let out = run_rush_gh(
        r#"gh api -X POST /repos/acme/demo/dispatches"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(out.status.success());
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/repos/acme/demo/dispatches");
    assert_std_write_headers(&reqs[0], token, true);
    assert!(reqs[0].body.is_empty());

    // 7e. GraphQL `mutation` with variables (`-f` and `-F`)
    let out = run_rush_gh(
        r#"gh api graphql -f query='mutation($id: ID!) { addComment(input:{subjectId:$id}) { clientMutationId } }' -f id=I_123 -F num=7"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/graphql");
    assert_std_write_headers(&reqs[0], token, true);
    assert!(
        reqs[0].body.contains("mutation($id: ID!)")
            && reqs[0]
                .body
                .contains(r#""variables":{"id":"I_123","num":7}"#),
        "unexpected GraphQL mutation body: {}",
        reqs[0].body
    );

    // -----------------------------------------------------------------------
    // 8. HTTP error handling & secret redaction in stderr
    // -----------------------------------------------------------------------
    let out = run_rush_gh(
        r#"gh api -X POST /repos/acme/demo/error-secret -f msg=hi"#,
        &dir,
        &path_env,
        &work,
        &server.base_url,
        token,
        &[],
    );
    assert!(!out.status.success(), "expected non-zero exit on HTTP 422");
    let stderr_str = String::from_utf8(out.stderr).unwrap();
    assert!(stderr_str.contains("HTTP 422"), "stderr: {stderr_str}");
    assert!(
        !stderr_str.contains("ghp_LEAKED_IN_ERR_BODY") && !stderr_str.contains("secret_val"),
        "secret leaked into stderr: {stderr_str}"
    );
    let _ = server.take_recorded();

    // -----------------------------------------------------------------------
    // 9. Verify tokens NEVER appear in `stats.json` or `debug-*.log`
    // -----------------------------------------------------------------------
    thread::sleep(Duration::from_millis(120));
    let st_json = daemon.rpc("{\"op\":\"status\"}");
    daemon.stop();

    assert!(
        !st_json.contains(token),
        "token leaked into status RPC: {st_json}"
    );
    assert!(
        !st_json.contains("\"rush_daemon_calls\":0"),
        "expected rush_daemon_calls > 0: {st_json}"
    );
    assert!(
        dir.join("debug-gh-write-sess.log").exists(),
        "expected debug log to exist"
    );
    assert!(dir.join("stats.json").exists(), "expected stats.json");

    for entry in std::fs::read_dir(&dir).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            let content = std::fs::read_to_string(&p).unwrap_or_default();
            assert!(
                !content.contains(token),
                "token leaked into {}",
                p.display()
            );
            assert!(
                !content.contains("ghp_LEAKED_IN_ERR_BODY"),
                "error token leaked into {}",
                p.display()
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gh_write_interactive_and_ambiguous_forms_fallback_cleanly() {
    let dir = unique_dir("write-fallback");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let path_env = install_fake_gh(&dir);
    let token = "ghp_FALLBACK_TEST_SECRET_22222";

    let server = MockServer::start(mock_reply);
    let base = server
        .as_ref()
        .map(|s| s.base_url.as_str())
        .unwrap_or("http://127.0.0.1:1");

    let daemon = DaemonGuard::start_forge(
        &dir,
        &[
            ("RUSH_GH_API_BASE", base),
            ("NO_PROXY", "127.0.0.1,localhost"),
            ("no_proxy", "127.0.0.1,localhost"),
        ],
    );

    let fallback_cases: &[(&str, &[(&str, &str)])] = &[
        // Missing body/title -> would open interactive prompt/editor
        ("gh issue create -R acme/demo", &[]),
        (r#"gh issue create --title "Only title" -R acme/demo"#, &[]),
        (r#"gh issue create --body "Only body" -R acme/demo"#, &[]),
        ("gh issue comment 42 -R acme/demo", &[]),
        ("gh issue comment 42 --body-file - -R acme/demo", &[]),
        ("gh issue edit 42 -R acme/demo", &[]),
        // `pr create` missing title/body or using `--fill`
        ("gh pr create --fill -R acme/demo", &[]),
        (
            r#"gh pr create --title "T" --body "B" --fill --head f -R acme/demo"#,
            &[],
        ),
        (
            r#"gh pr create --title "No body" --head f -R acme/demo"#,
            &[],
        ),
        (
            r#"gh pr create --body "No title" --head f -R acme/demo"#,
            &[],
        ),
        // `pr merge` without explicit merge method flag or with conflicting method flags
        ("gh pr merge 17 -R acme/demo", &[]),
        ("gh pr merge 17 --delete-branch -R acme/demo", &[]),
        ("gh pr merge 17 --merge --squash -R acme/demo", &[]),
        ("gh pr merge --squash -R acme/demo", &[]),
        // `gh api` stdin input, subscription, or --jq
        ("gh api -X POST /repos/acme/demo/issues --input -", &[]),
        (
            r#"gh api graphql -f query='subscription { onEvent { id } }'"#,
            &[],
        ),
        (
            r#"gh api -X POST /repos/acme/demo/issues -f title=hi --jq .number"#,
            &[],
        ),
        // Special `@me` assignee requires viewer resolution -> fallback
        (
            r#"gh issue create --title "T" --body "B" --assignee @me -R acme/demo"#,
            &[],
        ),
        // Explicit `RUSH_EXTERNAL=1` bypass (env and shell-exported)
        (
            r#"gh issue comment 42 --body "Bypass" -R acme/demo"#,
            &[("RUSH_EXTERNAL", "1")],
        ),
        (
            r#"export RUSH_EXTERNAL=1; gh issue comment 42 --body "Bypass" -R acme/demo"#,
            &[],
        ),
    ];

    for (cmd, extra) in fallback_cases {
        let out = run_rush_gh(cmd, &dir, &path_env, &work, base, token, extra);
        assert!(
            out.status.success(),
            "fallback case `{cmd}` failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            stdout.starts_with("FALLBACK_GH:"),
            "case `{cmd}` should have fallen back to external `gh`, got stdout={stdout:?}"
        );
    }

    if let Some(ref srv) = server {
        let reqs = srv.take_recorded();
        assert!(
            reqs.is_empty(),
            "fallback cases must NOT hit the mock API server, got: {reqs:?}"
        );
    }

    daemon.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
