//! 讀取指令的錯誤案例：project 不存在。

use super::{route, Case, Route, Rush, CASE};

const fn not_found(path: &'static str) -> Route {
    Route {
        status: "404 Not Found",
        ..route("GET", path, r#"{"message":"404 Project Not Found"}"#)
    }
}

const ROUTES: &[Route] = &[
    not_found("/api/v4/projects/acme%2Fmissing"),
    not_found("/api/v4/projects/acme%2Fmissing/merge_requests/99"),
    not_found("/api/v4/projects/acme%2Fmissing/merge_requests"),
    not_found("/api/v4/projects/acme%2Fmissing/issues/99"),
    not_found("/api/v4/projects/acme%2Fmissing/issues"),
];

const MISSING: Case = Case {
    tool: "glab",
    routes: ROUTES,
    rush: Rush::Native(&["stderr"]),
    ..CASE
};

pub const CASES: &[Case] = &[
    Case {
        name: "mr_view_missing",
        args: &["mr", "view", "99", "-R", "acme/missing", "-F", "json"],
        ..MISSING
    },
    Case {
        name: "mr_list_missing",
        args: &["mr", "list", "-R", "acme/missing", "-F", "json"],
        ..MISSING
    },
    Case {
        name: "issue_view_missing",
        args: &["issue", "view", "99", "-R", "acme/missing", "-F", "json"],
        ..MISSING
    },
    Case {
        name: "issue_list_missing",
        args: &["issue", "list", "-R", "acme/missing", "-F", "json"],
        ..MISSING
    },
];
