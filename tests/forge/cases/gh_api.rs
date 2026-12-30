use super::{graphql, route, Case, Route, Rush, CASE};

const REPO: &[Route] = &[
    route(
        "GET",
        "/repos/acme/demo",
        r#"{"name":"demo","full_name":"acme/demo"}"#,
    ),
    route("POST", "/repos/acme/demo", r#"{"name":"demo"}"#),
    route("GET", "/graphql", r#"{"data":{}}"#),
    graphql("viewer", r#"{"data":{"viewer":{"login":"octo"}}}"#),
];

const PAGES: &[Route] = &[
    Route {
        headers: &[("Link", "<{base}/repos/acme/demo/tags?page=2>; rel=\"next\"")],
        ..route("GET", "/repos/acme/demo/tags", r#"[{"name":"v1"}]"#)
    },
    route("GET", "/repos/acme/demo/tags?page=2", r#"[{"name":"v2"}]"#),
];

const COMMA_PAGES: &[Route] = &[
    Route {
        headers: &[(
            "Link",
            "<{base}/repos/acme/demo/tags?page=2&labels=a,b>; rel=\"next\"",
        )],
        ..route("GET", "/repos/acme/demo/tags", r#"[{"name":"v1"}]"#)
    },
    route(
        "GET",
        "/repos/acme/demo/tags?page=2&labels=a,b",
        r#"[{"name":"v2"}]"#,
    ),
];

const RELATIVE_ROOT_PAGES: &[Route] = &[
    Route {
        headers: &[(
            "Link",
            "</repos/acme/demo/tags?page=2&labels=a,b>; rel=\"next\"",
        )],
        ..route("GET", "/repos/acme/demo/tags", r#"[{"name":"v1"}]"#)
    },
    route(
        "GET",
        "/repos/acme/demo/tags?page=2&labels=a,b",
        r#"[{"name":"v2"}]"#,
    ),
];

const RELATIVE_PATH_PAGES: &[Route] = &[
    Route {
        headers: &[("Link", "<sibling?page=2&labels=a,b>; rel=\"next\"")],
        ..route("GET", "/repos/acme/demo/tags", r#"[{"name":"v1"}]"#)
    },
    route("GET", "/sibling?page=2&labels=a,b", r#"[{"name":"v2"}]"#),
];

const RELATIVE_QUERY_PAGES: &[Route] = &[
    Route {
        headers: &[("Link", "<?page=2&labels=a,b>; rel=\"next\"")],
        ..route("GET", "/repos/acme/demo/tags", r#"[{"name":"v1"}]"#)
    },
    route("GET", "/?page=2&labels=a,b", r#"[{"name":"v2"}]"#),
];

const RATE_LIMITED: &[Route] = &[Route {
    status: "403 Forbidden",
    headers: &[
        ("X-RateLimit-Remaining", "0"),
        ("X-RateLimit-Limit", "5000"),
    ],
    ..route(
        "GET",
        "/repos/acme/demo",
        r#"{"message":"API rate limit exceeded for user ID 1."}"#,
    )
}];

const NOT_FOUND: &[Route] = &[Route {
    status: "404 Not Found",
    ..route("GET", "/repos/acme/missing", r#"{"message":"Not Found"}"#)
}];

const HANG_UP: &[Route] = &[Route {
    status: "",
    ..route("GET", "/repos/acme/demo", "")
}];

pub const CASES: &[Case] = &[
    Case {
        name: "api_get",
        args: &["api", "repos/acme/demo"],
        routes: REPO,
        rush: Rush::Native(&[]),
        ..CASE
    },
    Case {
        name: "api_jq",
        args: &[
            "api",
            "repos/acme/demo",
            "--jq",
            ".name",
            "--hostname",
            "github.com",
        ],
        routes: REPO,
        rush: Rush::Native(&[]),
        ..CASE
    },
    Case {
        name: "api_write_fields",
        args: &[
            "api",
            "repos/acme/demo",
            "-X",
            "POST",
            "-f",
            "title=hi",
            "-F",
            "count=2",
            "-H",
            "X-Test: 1",
            "--include",
            "--silent",
        ],
        routes: REPO,
        rush: Rush::Native(&["stdout", "requests"]),
        ..CASE
    },
    Case {
        name: "api_input",
        args: &[
            "api",
            "repos/acme/demo",
            "--method",
            "POST",
            "--input",
            "in.json",
        ],
        files: &[("in.json", r#"{"title":"from file"}"#)],
        routes: REPO,
        rush: Rush::Native(&["requests"]),
        ..CASE
    },
    Case {
        name: "api_graphql",
        args: &["api", "graphql", "-f", "query=query { viewer { login } }"],
        routes: REPO,
        rush: Rush::Native(&[]),
        ..CASE
    },
    Case {
        name: "api_paginate",
        args: &["api", "--paginate", "repos/acme/demo/tags"],
        routes: PAGES,
        rush: Rush::Native(&["stdout"]),
        ..CASE
    },
    Case {
        name: "api_paginate_comma_uri",
        args: &["api", "--paginate", "repos/acme/demo/tags"],
        routes: COMMA_PAGES,
        rush: Rush::Native(&["stdout"]),
        ..CASE
    },
    Case {
        name: "api_paginate_relative_root",
        args: &["api", "--paginate", "repos/acme/demo/tags"],
        routes: RELATIVE_ROOT_PAGES,
        rush: Rush::Native(&["stdout"]),
        ..CASE
    },
    Case {
        name: "api_paginate_relative_path",
        args: &["api", "--paginate", "repos/acme/demo/tags"],
        routes: RELATIVE_PATH_PAGES,
        rush: Rush::Native(&["stdout"]),
        ..CASE
    },
    Case {
        name: "api_paginate_relative_query",
        args: &["api", "--paginate", "repos/acme/demo/tags"],
        routes: RELATIVE_QUERY_PAGES,
        rush: Rush::Native(&["stdout"]),
        ..CASE
    },
    Case {
        name: "api_not_found",
        args: &["api", "repos/acme/missing"],
        routes: NOT_FOUND,
        rush: Rush::Native(&["stdout"]),
        ..CASE
    },
    Case {
        name: "api_rate_limit",
        args: &["api", "repos/acme/demo"],
        routes: RATE_LIMITED,
        rush: Rush::Native(&["stdout"]),
        ..CASE
    },
    Case {
        name: "api_hang_up",
        args: &["api", "repos/acme/demo"],
        routes: HANG_UP,
        rush: Rush::Native(&["stderr"]),
        ..CASE
    },
    Case {
        name: "api_tty",
        args: &["api", "repos/acme/demo"],
        routes: REPO,
        rush: Rush::Delegated,
        tty: true,
        ..CASE
    },
    Case {
        name: "api_template",
        args: &["api", "repos/acme/demo", "--template", "{{.name}}"],
        routes: REPO,
        rush: Rush::Delegated,
        ..CASE
    },
];
