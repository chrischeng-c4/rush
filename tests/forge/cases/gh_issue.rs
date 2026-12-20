use super::{graphql, route, Case, Route, Rush, CASE};

const ROUTES: &[Route] = &[
    // gh 的 GraphQL
    graphql(
        "query IssueByNumber",
        r#"{"data":{"repository":{"hasIssuesEnabled":true,"issue":{"__typename":"Issue","id":"I_42","number":42,"title":"Speed up","state":"OPEN","url":"https://github.com/acme/demo/issues/42"}}}}"#,
    ),
    graphql(
        "query IssueList",
        r#"{"data":{"repository":{"hasIssuesEnabled":true,"issues":{"totalCount":1,"nodes":[{"number":42,"title":"Speed up","state":"OPEN"}],"pageInfo":{"hasNextPage":false,"endCursor":""}}}}}"#,
    ),
    graphql(
        "mutation CommentCreate",
        r#"{"data":{"addComment":{"commentEdge":{"node":{"url":"https://github.com/acme/demo/issues/42#issuecomment-9001"}}}}}"#,
    ),
    graphql(
        "query RepositoryInfo",
        r#"{"data":{"repository":{"id":"R_1","name":"demo","owner":{"login":"acme"},"hasIssuesEnabled":true,"viewerPermission":"WRITE","defaultBranchRef":{"name":"main"}}}}"#,
    ),
    graphql(
        "mutation IssueCreate",
        r#"{"data":{"createIssue":{"issue":{"id":"I_99","url":"https://github.com/acme/demo/issues/99"}}}}"#,
    ),
    graphql(
        "mutation IssueUpdate",
        r#"{"data":{"updateIssue":{"__typename":"UpdateIssuePayload"}}}"#,
    ),
    graphql(
        "mutation IssueClose",
        r#"{"data":{"closeIssue":{"issue":{"id":"I_42"}}}}"#,
    ),
    graphql(
        "query IssueSearch",
        r#"{"data":{"repository":{"hasIssuesEnabled":true},"search":{"issueCount":1,"nodes":[{"number":42}],"pageInfo":{"hasNextPage":false,"endCursor":""}}}}"#,
    ),
    graphql(
        "query RepositoryResolveMetadataIDs",
        r#"{"data":{"u000":{"id":"U_1","login":"octo"},"repository":{"l000":{"id":"L_1","name":"bug"}}}}"#,
    ),
    graphql(
        "query RepositoryLabelList",
        r#"{"data":{"repository":{"labels":{"nodes":[{"id":"L_1","name":"bug"},{"id":"L_2","name":"old"}],"pageInfo":{"hasNextPage":false,"endCursor":""}}}}}"#,
    ),
    graphql(
        "query RepositoryAssignableUsers",
        r#"{"data":{"repository":{"assignableUsers":{"nodes":[{"id":"U_1","login":"octo","name":""},{"id":"U_2","login":"gone","name":""}],"pageInfo":{"hasNextPage":false,"endCursor":""}}}}}"#,
    ),
    graphql(
        "mutation LabelAdd",
        r#"{"data":{"addLabelsToLabelable":{"__typename":"AddLabelsToLabelablePayload"}}}"#,
    ),
    graphql(
        "mutation LabelRemove",
        r#"{"data":{"removeLabelsFromLabelable":{"__typename":"RemoveLabelsFromLabelablePayload"}}}"#,
    ),
    // rush 的 REST
    route(
        "POST",
        "/repos/acme/demo/issues/42/labels",
        r#"[{"name":"bug"}]"#,
    ),
    route("DELETE", "/repos/acme/demo/issues/42/labels/old", "[]"),
    route(
        "POST",
        "/repos/acme/demo/issues/42/assignees",
        r#"{"number":42,"html_url":"https://github.com/acme/demo/issues/42"}"#,
    ),
    route(
        "DELETE",
        "/repos/acme/demo/issues/42/assignees",
        r#"{"number":42,"html_url":"https://github.com/acme/demo/issues/42"}"#,
    ),
    route(
        "GET",
        "/repos/acme/demo/issues/42",
        r#"{"number":42,"title":"Speed up","state":"open","html_url":"https://github.com/acme/demo/issues/42"}"#,
    ),
    route(
        "GET",
        "/repos/acme/demo/issues",
        r#"[{"number":42,"title":"Speed up","state":"open"}]"#,
    ),
    route(
        "POST",
        "/repos/acme/demo/issues/42/comments",
        r#"{"id":9001,"html_url":"https://github.com/acme/demo/issues/42#issuecomment-9001"}"#,
    ),
    route(
        "POST",
        "/repos/acme/demo/issues",
        r#"{"number":99,"html_url":"https://github.com/acme/demo/issues/99"}"#,
    ),
    route(
        "PATCH",
        "/repos/acme/demo/issues/42",
        r#"{"number":42,"state":"closed","html_url":"https://github.com/acme/demo/issues/42"}"#,
    ),
];

const FILES: &[(&str, &str)] = &[("body.md", "Body from a file.\n")];

pub const CASES: &[Case] = &[
    Case {
        name: "issue_view",
        args: &[
            "issue",
            "view",
            "42",
            "-R",
            "acme/demo",
            "--json",
            "number,title",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_view_jq",
        args: &[
            "issue",
            "view",
            "42",
            "--repo",
            "acme/demo",
            "--json",
            "title",
            "-q",
            ".title",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_list",
        args: &[
            "issue",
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
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_comment",
        args: &[
            "issue",
            "comment",
            "42",
            "-R",
            "acme/demo",
            "--body",
            "Done.",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_comment_file",
        args: &[
            "issue",
            "comment",
            "42",
            "-R",
            "acme/demo",
            "--body-file",
            "body.md",
        ],
        files: FILES,
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_create",
        args: &[
            "issue",
            "create",
            "-R",
            "acme/demo",
            "--title",
            "New",
            "--body",
            "Text",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_create_file",
        args: &[
            "issue",
            "create",
            "-R",
            "acme/demo",
            "--title",
            "New",
            "--body-file",
            "body.md",
        ],
        files: FILES,
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_edit",
        args: &[
            "issue",
            "edit",
            "42",
            "-R",
            "acme/demo",
            "--title",
            "Better",
            "--body",
            "Text",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_close",
        args: &[
            "issue",
            "close",
            "42",
            "-R",
            "acme/demo",
            "--reason",
            "completed",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["stderr", "requests"]),
        ..CASE
    },
    Case {
        name: "issue_list_filters",
        args: &[
            "issue",
            "list",
            "-R",
            "acme/demo",
            "--json",
            "number",
            "--assignee",
            "octo",
            "--label",
            "bug",
            "--state",
            "closed",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_create_labels",
        args: &[
            "issue",
            "create",
            "-R",
            "acme/demo",
            "--title",
            "New",
            "--body",
            "Text",
            "--label",
            "bug",
            "--assignee",
            "octo",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_edit_labels",
        args: &[
            "issue",
            "edit",
            "42",
            "-R",
            "acme/demo",
            "--add-label",
            "bug",
            "--remove-label",
            "old",
            "--add-assignee",
            "octo",
            "--remove-assignee",
            "gone",
        ],
        routes: ROUTES,
        unordered: true,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "issue_close_comment",
        args: &[
            "issue",
            "close",
            "42",
            "-R",
            "acme/demo",
            "--comment",
            "Done",
        ],
        routes: ROUTES,
        rush: Rush::Native(&["stderr", "requests"]),
        ..CASE
    },
];
