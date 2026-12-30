use super::{route, Case, Route, Rush, CASE};

const ROUTES: &[Route] = &[
    route("GET", "/api/v4/projects/1", r#"{"id":1,"name":"demo"}"#),
    route("POST", "/api/v4/projects/1", r#"{"id":1}"#),
];

const PAGES: &[Route] = &[
    Route {
        headers: &[
            ("X-Next-Page", "2"),
            (
                "Link",
                "<{base}/api/v4/projects/1/repository/tags?page=2>; rel=\"next\"",
            ),
        ],
        ..route(
            "GET",
            "/api/v4/projects/1/repository/tags",
            r#"[{"name":"v1"}]"#,
        )
    },
    route(
        "GET",
        "/api/v4/projects/1/repository/tags?page=2",
        r#"[{"name":"v2"}]"#,
    ),
];

const COMMA_PAGES: &[Route] = &[
    Route {
        headers: &[(
            "Link",
            "<{base}/api/v4/projects/1/repository/tags?page=2&labels=a,b>; rel=\"next\"",
        )],
        ..route(
            "GET",
            "/api/v4/projects/1/repository/tags",
            r#"[{"name":"v1"}]"#,
        )
    },
    route(
        "GET",
        "/api/v4/projects/1/repository/tags?page=2&labels=a,b",
        r#"[{"name":"v2"}]"#,
    ),
];

const RELATIVE_ROOT_PAGES: &[Route] = &[
    Route {
        headers: &[(
            "Link",
            "</api/v4/projects/1/repository/tags?page=2&labels=a,b>; rel=\"next\"",
        )],
        ..route(
            "GET",
            "/api/v4/projects/1/repository/tags",
            r#"[{"name":"v1"}]"#,
        )
    },
    route(
        "GET",
        "/api/v4/api/v4/projects/1/repository/tags?page=2&labels=a,b",
        r#"[{"name":"v2"}]"#,
    ),
];

const RELATIVE_PATH_PAGES: &[Route] = &[
    Route {
        headers: &[("Link", "<sibling?page=2&labels=a,b>; rel=\"next\"")],
        ..route(
            "GET",
            "/api/v4/projects/1/repository/tags",
            r#"[{"name":"v1"}]"#,
        )
    },
    route(
        "GET",
        "/api/v4/sibling?page=2&labels=a,b",
        r#"[{"name":"v2"}]"#,
    ),
];

const RELATIVE_QUERY_PAGES: &[Route] = &[
    Route {
        headers: &[("Link", "<?page=2&labels=a,b>; rel=\"next\"")],
        ..route(
            "GET",
            "/api/v4/projects/1/repository/tags",
            r#"[{"name":"v1"}]"#,
        )
    },
    route("GET", "/api/v4/?page=2&labels=a,b", r#"[{"name":"v2"}]"#),
];

const RATE_LIMITED: &[Route] = &[Route {
    status: "429 Too Many Requests",
    headers: &[("Retry-After", "0")],
    ..route(
        "GET",
        "/api/v4/projects/1",
        r#"{"message":"429 Too Many Requests"}"#,
    )
}];

const NOT_FOUND: &[Route] = &[Route {
    status: "404 Not Found",
    ..route("GET", "/api/v4/projects/2", r#"{"message":"Not Found"}"#)
}];

const HANG_UP: &[Route] = &[Route {
    status: "",
    ..route("GET", "/api/v4/projects/1", "")
}];

const GLAB: Case = Case {
    tool: "glab",
    routes: ROUTES,
    ..CASE
};

pub const CASES: &[Case] = &[
    Case {
        name: "api_get",
        args: &["api", "projects/1"],
        rush: Rush::Native(&[]),
        ..GLAB
    },
    Case {
        name: "api_write_fields",
        args: &[
            "api",
            "projects/1",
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
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "api_input",
        args: &[
            "api",
            "projects/1",
            "--method",
            "POST",
            "--input",
            "in.json",
        ],
        files: &[("in.json", r#"{"title":"from file"}"#)],
        rush: Rush::Native(&["requests"]),
        ..GLAB
    },
    Case {
        name: "api_paginate",
        args: &["api", "--paginate", "projects/1/repository/tags"],
        routes: PAGES,
        rush: Rush::Native(&[]),
        ..GLAB
    },
    Case {
        name: "api_paginate_comma_uri",
        args: &["api", "--paginate", "projects/1/repository/tags"],
        routes: COMMA_PAGES,
        rush: Rush::Native(&[]),
        ..GLAB
    },
    Case {
        name: "api_paginate_relative_root",
        args: &["api", "--paginate", "projects/1/repository/tags"],
        routes: RELATIVE_ROOT_PAGES,
        rush: Rush::Native(&[]),
        ..GLAB
    },
    Case {
        name: "api_paginate_relative_path",
        args: &["api", "--paginate", "projects/1/repository/tags"],
        routes: RELATIVE_PATH_PAGES,
        rush: Rush::Native(&[]),
        ..GLAB
    },
    Case {
        name: "api_paginate_relative_query",
        args: &["api", "--paginate", "projects/1/repository/tags"],
        routes: RELATIVE_QUERY_PAGES,
        rush: Rush::Native(&[]),
        ..GLAB
    },
    Case {
        name: "api_not_found",
        args: &["api", "projects/2"],
        routes: NOT_FOUND,
        rush: Rush::Native(&["stdout"]),
        ..GLAB
    },
    Case {
        name: "api_rate_limit",
        args: &["api", "projects/1"],
        routes: RATE_LIMITED,
        rush: Rush::Native(&["stdout", "stderr"]),
        ..GLAB
    },
    Case {
        name: "api_hang_up",
        args: &["api", "projects/1"],
        routes: HANG_UP,
        rush: Rush::Native(&["stderr"]),
        ..GLAB
    },
    Case {
        name: "api_tty",
        args: &["api", "projects/1"],
        rush: Rush::Delegated,
        tty: true,
        ..GLAB
    },
];
