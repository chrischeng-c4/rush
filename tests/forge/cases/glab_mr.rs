use super::{route, Case, Route, Rush, CASE};

const MR: &str = r#"{"id":1012,"iid":12,"project_id":101,"title":"Fast path","state":"opened","source_branch":"feat/x","target_branch":"main","web_url":"https://gitlab.example.com/acme/demo/-/merge_requests/12","author":{"username":"alice"},"labels":[],"merge_when_pipeline_succeeds":false,"has_conflicts":false,"detailed_merge_status":"mergeable","sha":"abc123","user":{"can_merge":true}}"#;
const LIST: &str =
    r#"[{"id":1012,"iid":12,"project_id":101,"title":"Fast path","state":"opened"}]"#;
const PROJECT: &str = r#"{"id":101,"path_with_namespace":"acme/demo","default_branch":"main","merge_method":"merge","merge_requests_enabled":true,"merge_requests_access_level":"enabled","issues_enabled":true,"permissions":{"project_access":{"access_level":40}}}"#;

const ROUTES: &[Route] = &[
    // 原版的 `mr view` 會問核准狀態；沒有核准功能的專案回 404。
    Route {
        status: "404 Not Found",
        ..route(
            "GET",
            "/api/v4/projects/acme%2Fdemo/merge_requests/12/approval_state",
            r#"{"message":"Not Found"}"#,
        )
    },
    route("GET", "/api/v4/projects/acme%2Fdemo", PROJECT),
    route("GET", "/api/v4/projects/101", PROJECT),
    route("GET", "/api/v4/projects/acme%2Fdemo/merge_requests/12", MR),
    route("GET", "/api/v4/projects/101/merge_requests/12", MR),
    route("GET", "/api/v4/projects/acme%2Fdemo/merge_requests", LIST),
    route("POST", "/api/v4/projects/acme%2Fdemo/merge_requests", MR),
    route("POST", "/api/v4/projects/101/merge_requests", MR),
    route(
        "PUT",
        "/api/v4/projects/acme%2Fdemo/merge_requests/12/merge",
        MR,
    ),
    route("PUT", "/api/v4/projects/101/merge_requests/12/merge", MR),
];

/// `glab mr create` 要在 git 工作區裡。
const REPOSITORY: &[(&str, &str)] = &[
    (".git/HEAD", "ref: refs/heads/feat/x\n"),
    (
        ".git/config",
        "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = http://{host}/acme/demo.git\n\tglab-resolved = head\n",
    ),
    (".git/objects/keep", ""),
    (".git/refs/keep", ""),
];

const GLAB: Case = Case {
    tool: "glab",
    routes: ROUTES,
    ..CASE
};

pub const CASES: &[Case] = &[
    Case {
        name: "mr_view",
        args: &["mr", "view", "12", "-R", "acme/demo", "-F", "json"],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "mr_list",
        args: &[
            "mr",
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
        name: "mr_create",
        args: &[
            "mr",
            "create",
            "-R",
            "acme/demo",
            "--title",
            "Fast path",
            "--description",
            "Text",
            "--source-branch",
            "feat/x",
            "--target-branch",
            "main",
            "--yes",
        ],
        files: REPOSITORY,
        rush: Rush::Native(&["stderr", "requests"]),
        ..GLAB
    },
    Case {
        name: "mr_merge",
        args: &["mr", "merge", "12", "-R", "acme/demo", "--yes", "--squash"],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "mr_list_all",
        args: &["mr", "list", "-R", "acme/demo", "-F", "json", "--all"],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "mr_list_closed",
        args: &["mr", "list", "-R", "acme/demo", "-F", "json", "--closed"],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "mr_list_merged",
        args: &["mr", "list", "-R", "acme/demo", "-F", "json", "--merged"],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
    Case {
        name: "mr_list_unknown_state",
        args: &[
            "mr",
            "list",
            "-R",
            "acme/demo",
            "-F",
            "json",
            "--state",
            "closed",
        ],
        rush: Rush::Native(&["status", "stdout", "stderr", "requests"]),
        ..GLAB
    },
    Case {
        name: "mr_view_unknown_output_format",
        args: &[
            "mr",
            "view",
            "12",
            "-R",
            "acme/demo",
            "--output-format",
            "json",
        ],
        rush: Rush::Native(&["status", "stdout", "stderr", "requests"]),
        ..GLAB
    },
    Case {
        name: "mr_create_options",
        args: &[
            "mr",
            "create",
            "-R",
            "acme/demo",
            "--title",
            "T",
            "--description",
            "Text",
            "--source-branch",
            "feat/x",
            "--target-branch",
            "main",
            "--draft",
            "--label",
            "bug",
            "--remove-source-branch",
            "--squash-before-merge",
            "--yes",
        ],
        files: REPOSITORY,
        rush: Rush::Native(&["stderr", "requests"]),
        ..GLAB
    },
    Case {
        name: "mr_merge_options",
        args: &[
            "mr",
            "merge",
            "12",
            "-R",
            "acme/demo",
            "--yes",
            "--squash",
            "--remove-source-branch",
            "--message",
            "Msg",
            "--squash-message",
            "Sq",
        ],
        rush: Rush::Native(&["stdout", "requests"]),
        ..GLAB
    },
];
