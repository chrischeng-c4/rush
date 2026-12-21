//! 讀取指令的錯誤案例：repo 不存在。原版收到 GraphQL 錯誤，rush 收到 REST 404。

use super::{graphql, route, Case, Route, Rush, CASE};

const fn not_found(path: &'static str) -> Route {
    Route {
        status: "404 Not Found",
        ..route("GET", path, r#"{"message":"Not Found"}"#)
    }
}

const ROUTES: &[Route] = &[
    // `pr checks` 的原版先問伺服器支援哪些欄位。
    graphql(
        "PullRequest: __type",
        r#"{"data":{"PullRequest":{"fields":[]},"StatusCheckRollupContextConnection":{"fields":[]}}}"#,
    ),
    graphql(
        "WorkflowRun: __type",
        r#"{"data":{"WorkflowRun":{"fields":[]}}}"#,
    ),
    graphql(
        "",
        r#"{"data":{"repository":null},"errors":[{"type":"NOT_FOUND","path":["repository"],"message":"Could not resolve to a Repository with the name 'acme/missing'."}]}"#,
    ),
    not_found("/repos/acme/missing"),
    not_found("/repos/acme/missing/issues/99"),
    not_found("/repos/acme/missing/issues"),
    not_found("/repos/acme/missing/pulls/99"),
    not_found("/repos/acme/missing/pulls"),
];

const MISSING: Case = Case {
    routes: ROUTES,
    rush: Rush::Native(&["stderr"]),
    ..CASE
};

pub const CASES: &[Case] = &[
    Case {
        name: "issue_view_missing",
        args: &[
            "issue",
            "view",
            "99",
            "-R",
            "acme/missing",
            "--json",
            "number,title",
        ],
        ..MISSING
    },
    Case {
        name: "issue_list_missing",
        args: &[
            "issue",
            "list",
            "-R",
            "acme/missing",
            "--json",
            "number,title",
        ],
        ..MISSING
    },
    Case {
        name: "pr_view_missing",
        args: &[
            "pr",
            "view",
            "99",
            "-R",
            "acme/missing",
            "--json",
            "number,title",
        ],
        ..MISSING
    },
    Case {
        name: "pr_list_missing",
        args: &["pr", "list", "-R", "acme/missing", "--json", "number,title"],
        ..MISSING
    },
    Case {
        name: "pr_checks_missing",
        args: &[
            "pr",
            "checks",
            "99",
            "-R",
            "acme/missing",
            "--json",
            "name,state",
        ],
        ..MISSING
    },
    Case {
        name: "pr_diff_missing",
        args: &["pr", "diff", "99", "-R", "acme/missing"],
        ..MISSING
    },
];
