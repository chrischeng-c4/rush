use super::{route, Case, Route, Rush, CASE};

const ISSUE: &str = r#"{"id":1042,"iid":42,"project_id":101,"title":"Speed up","state":"opened","web_url":"https://gitlab.example.com/acme/demo/-/issues/42","author":{"username":"chris"},"labels":[],"assignees":[]}"#;
const LIST: &str = r#"[{"id":1042,"iid":42,"project_id":101,"title":"Speed up","state":"opened"}]"#;
const PROJECT: &str =
    r#"{"id":101,"path_with_namespace":"acme/demo","default_branch":"main","issues_enabled":true}"#;
const NOTE: &str = r#"{"id":9001,"body":"Done."}"#;

const ROUTES: &[Route] = &[
    route("GET", "/api/v4/projects/acme%2Fdemo", PROJECT),
    route("GET", "/api/v4/projects/101", PROJECT),
    route("GET", "/api/v4/projects/acme%2Fdemo/issues/42", ISSUE),
    route("GET", "/api/v4/projects/101/issues/42", ISSUE),
    route("GET", "/api/v4/projects/acme%2Fdemo/issues", LIST),
    route("GET", "/api/v4/projects/101/issues", LIST),
    route("POST", "/api/v4/projects/acme%2Fdemo/issues", ISSUE),
    route("POST", "/api/v4/projects/101/issues", ISSUE),
    route("PUT", "/api/v4/projects/acme%2Fdemo/issues/42", ISSUE),
    route("PUT", "/api/v4/projects/101/issues/42", ISSUE),
    route("POST", "/api/v4/projects/acme%2Fdemo/issues/42/notes", NOTE),
    route("POST", "/api/v4/projects/101/issues/42/notes", NOTE),
];

const GLAB: Case = Case {
    tool: "glab",
    routes: ROUTES,
    ..CASE
};

pub const CASES: &[Case] = &[
    Case {
        name: "issue_view",
        args: &["issue", "view", "42", "-R", "acme/demo", "-F", "json"],
        rush: Rush::Native(&["stdout"]),
        ..GLAB
    },
    Case {
        name: "issue_list",
        args: &[
            "issue",
            "list",
            "-R",
            "acme/demo",
            "-F",
            "json",
            "-P",
            "5",
            "--page",
            "1",
        ],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "issue_list_output",
        args: &["issue", "list", "-R", "acme/demo", "--output", "json"],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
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
            "--description",
            "Text",
            "--yes",
        ],
        rush: Rush::Native(&["stderr", "requests"]),
        ..GLAB
    },
    Case {
        name: "issue_close",
        args: &["issue", "close", "42", "-R", "acme/demo"],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "issue_note",
        args: &[
            "issue",
            "note",
            "42",
            "-R",
            "acme/demo",
            "--message",
            "Done.",
        ],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "issue_list_all",
        args: &[
            "issue",
            "list",
            "-R",
            "acme/demo",
            "--output",
            "json",
            "--all",
        ],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "issue_list_closed",
        args: &[
            "issue",
            "list",
            "-R",
            "acme/demo",
            "--output",
            "json",
            "--closed",
        ],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "issue_list_unknown_state",
        args: &[
            "issue",
            "list",
            "-R",
            "acme/demo",
            "--output",
            "json",
            "--state",
            "closed",
        ],
        rush: Rush::Native(&["status", "stdout", "stderr", "requests"]),
        ..GLAB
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
            "--description",
            "Text",
            "--label",
            "bug",
            "--yes",
        ],
        rush: Rush::Native(&["stderr", "requests"]),
        ..GLAB
    },
];
