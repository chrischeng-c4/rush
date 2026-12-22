use super::{graphql, route, Case, Order, Route, Rush, CASE};

/// gh 先詢問伺服器支援哪些欄位；回應只能含查詢要的型別。
const FIELDS: Route = graphql(
    "query PullRequest_fields{",
    r#"{"data":{"PullRequest":{"fields":[{"name":"isInMergeQueue"},{"name":"isMergeQueueEnabled"}]},"StatusCheckRollupContextConnection":{"fields":[{"name":"checkRunCountsByState"}]}}}"#,
);
const RUN_FIELDS: Route = graphql(
    "query PullRequest_fields2",
    r#"{"data":{"WorkflowRun":{"fields":[{"name":"event"}]}}}"#,
);

const STATUS_CHECKS: Route = graphql(
    "query PullRequestStatusChecks",
    r#"{"data":{"node":{"statusCheckRollup":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}],"pageInfo":{"hasNextPage":false,"endCursor":""}}}}}]}}}}"#,
);

const ROUTES: &[Route] = &[
    // gh 的 GraphQL
    FIELDS,
    RUN_FIELDS,
    graphql(
        "query PullRequestForBranch",
        r#"{"data":{"repository":{"pullRequests":{"nodes":[]},"defaultBranchRef":{"name":"main"}}}}"#,
    ),
    graphql(
        "query PullRequestByNumber",
        r#"{"data":{"repository":{"pullRequest":{"id":"PR_17","number":17,"title":"Fast path","state":"OPEN","url":"https://github.com/acme/demo/pull/17","headRefName":"feat/x","headRepositoryOwner":{"login":"acme"},"mergeStateStatus":"CLEAN","mergeable":"MERGEABLE","isDraft":false,"isInMergeQueue":false,"isMergeQueueEnabled":false,"baseRefName":"main","body":"","viewerMergeBodyText":"","statusCheckRollup":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}],"pageInfo":{"hasNextPage":false,"endCursor":""}}}}}]}}}}}"#,
    ),
    graphql(
        "query PullRequestList",
        r#"{"data":{"repository":{"pullRequests":{"totalCount":1,"nodes":[{"number":17,"title":"Fast path","state":"OPEN"}],"pageInfo":{"hasNextPage":false,"endCursor":""}}}}}"#,
    ),
    graphql(
        "query RepositoryInfo",
        r#"{"data":{"repository":{"id":"R_1","name":"demo","owner":{"login":"acme"},"hasIssuesEnabled":true,"viewerPermission":"WRITE","defaultBranchRef":{"name":"main"},"mergeCommitAllowed":true,"squashMergeAllowed":true,"rebaseMergeAllowed":true}}}"#,
    ),
    graphql(
        "mutation PullRequestCreate",
        r#"{"data":{"createPullRequest":{"pullRequest":{"id":"PR_17","url":"https://github.com/acme/demo/pull/17"}}}}"#,
    ),
    graphql(
        "mutation PullRequestMerge",
        r#"{"data":{"mergePullRequest":{"clientMutationId":""}}}"#,
    ),
    // rush 的 REST
    Route {
        reply: "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-1\n+2\n",
        headers: &[("Content-Type", "text/plain")],
        ..route("GET", "/repos/acme/demo/pulls/17", "")
    },
    route(
        "GET",
        "/repos/acme/demo/pulls",
        r#"[{"number":17,"title":"Fast path","state":"open","head":{"ref":"feat/x"}}]"#,
    ),
    route("GET", "/repos/acme/demo", r#"{"default_branch":"main"}"#),
    route(
        "POST",
        "/repos/acme/demo/pulls",
        r#"{"number":17,"html_url":"https://github.com/acme/demo/pull/17"}"#,
    ),
    route(
        "PUT",
        "/repos/acme/demo/pulls/17/merge",
        r#"{"sha":"abc123","merged":true,"message":"Pull Request successfully merged"}"#,
    ),
];

/// `pr view`、`checks`、`merge` 讀的是同一條路徑的 JSON，不是 diff。
const DELETED: Route = Route {
    status: "204 No Content",
    ..route("DELETE", "/repos/acme/demo/git/refs/heads/feat%2Fx", "")
};
const DELETED_PLAIN: Route = Route {
    status: "204 No Content",
    ..route("DELETE", "/repos/acme/demo/git/refs/heads/feat/x", "")
};

const JSON_ROUTES: &[Route] = &[
    // GitHub 對可以直接合併的 PR 拒絕開啟 auto-merge；只有 rush 會送這個請求。
    graphql(
        "enablePullRequestAutoMerge",
        r#"{"data":{"enablePullRequestAutoMerge":null},"errors":[{"message":"Pull request Pull request is in clean status"}]}"#,
    ),
    DELETED,
    DELETED_PLAIN,
    STATUS_CHECKS,
    ROUTES[0],
    ROUTES[1],
    ROUTES[3],
    ROUTES[5],
    ROUTES[7],
    route(
        "GET",
        "/repos/acme/demo/pulls/17",
        r#"{"number":17,"title":"Fast path","state":"open","node_id":"PR_17","head":{"sha":"abc123","ref":"feat/x","repo":{"full_name":"acme/demo"}}}"#,
    ),
    route(
        "GET",
        "/repos/acme/demo/commits/abc123/check-runs",
        r#"{"total_count":1,"check_runs":[{"name":"test","status":"completed","conclusion":"success"}]}"#,
    ),
    route(
        "GET",
        "/repos/acme/demo/commits/abc123/status",
        r#"{"total_count":0,"statuses":[]}"#,
    ),
    route(
        "PUT",
        "/repos/acme/demo/pulls/17/merge",
        r#"{"sha":"abc123","merged":true,"message":"Pull Request successfully merged"}"#,
    ),
];

const FILES: &[(&str, &str)] = &[("body.md", "Body from a file.\n")];

pub const CASES: &[Case] = &[
    Case {
        name: "pr_view",
        args: &[
            "pr",
            "view",
            "17",
            "-R",
            "acme/demo",
            "--json",
            "number,title",
            "--jq",
            ".title",
        ],
        routes: JSON_ROUTES,
        rush: Rush::Native(&[]),
        ..CASE
    },
    Case {
        name: "pr_list",
        args: &[
            "pr",
            "list",
            "-R",
            "acme/demo",
            "--json",
            "number,title",
            "--state",
            "open",
            "--limit",
            "5",
            "--jq",
            ".[].title",
        ],
        routes: ROUTES,
        rush: Rush::Native(&[]),
        ..CASE
    },
    Case {
        name: "pr_checks",
        args: &[
            "pr",
            "checks",
            "17",
            "-R",
            "acme/demo",
            "--json",
            "name,state",
        ],
        routes: JSON_ROUTES,
        order: Order::ReadsMixed,
        rush: Rush::Native(&[]),
        ..CASE
    },
    Case {
        name: "pr_checks_jq",
        args: &[
            "pr",
            "checks",
            "17",
            "-R",
            "acme/demo",
            "--json",
            "name",
            "--jq",
            ".[].name",
        ],
        routes: JSON_ROUTES,
        order: Order::ReadsMixed,
        rush: Rush::Native(&[]),
        ..CASE
    },
    Case {
        name: "pr_diff",
        args: &["pr", "diff", "17", "-R", "acme/demo"],
        routes: ROUTES,
        rush: Rush::Native(&[]),
        ..CASE
    },
    Case {
        name: "pr_create",
        args: &[
            "pr",
            "create",
            "-R",
            "acme/demo",
            "--title",
            "Fast path",
            "--body",
            "Text",
            "--head",
            "feat/x",
            "--base",
            "main",
            "--draft",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "pr_create_file",
        args: &[
            "pr",
            "create",
            "-R",
            "acme/demo",
            "--title",
            "Fast path",
            "--body-file",
            "body.md",
            "--head",
            "feat/x",
        ],
        files: FILES,
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "pr_merge",
        args: &["pr", "merge", "17", "-R", "acme/demo", "--squash"],
        routes: JSON_ROUTES,
        order: Order::ReadsMixed,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "pr_list_branches",
        args: &[
            "pr",
            "list",
            "-R",
            "acme/demo",
            "--json",
            "number",
            "--base",
            "main",
            "--head",
            "feat/x",
        ],
        routes: ROUTES,
        rush: Rush::Native(&[]),
        ..CASE
    },
    Case {
        name: "pr_merge_auto",
        args: &[
            "pr",
            "merge",
            "17",
            "-R",
            "acme/demo",
            "--merge",
            "--auto",
            "--subject",
            "Title",
            "--body",
            "Text",
            "--match-head-commit",
            "abc123",
        ],
        routes: JSON_ROUTES,
        order: Order::ReadsMixed,
        rush: Rush::Native(&["status", "stderr", "requests"]),
        ..CASE
    },
    Case {
        name: "pr_merge_delete",
        args: &[
            "pr",
            "merge",
            "17",
            "-R",
            "acme/demo",
            "--rebase",
            "--delete-branch",
        ],
        routes: JSON_ROUTES,
        order: Order::ReadsMixed,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
];
