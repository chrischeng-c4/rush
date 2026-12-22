use super::api::{parse_typed_api_field, *};
use super::*;
#[cfg(target_os = "macos")]
use std::io::{Read, Write};
#[cfg(target_os = "macos")]
use std::net::TcpListener;
#[cfg(target_os = "macos")]
use std::sync::Mutex;
#[cfg(target_os = "macos")]
use std::thread;

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn mk_vars(pairs: &[(&str, &str)]) -> HashMap<String, Var> {
    let mut m = HashMap::new();
    for (k, v) in pairs {
        m.insert(
            (*k).to_string(),
            Var {
                val: (*v).to_string(),
                exported: true,
                readonly: false,
            },
        );
    }
    m
}

#[test]
fn gh_parsers_and_helpers_coverage() {
    let tmp = std::env::temp_dir().join(format!("rush-gh-parse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let body_file = tmp.join("body.txt");
    std::fs::write(&body_file, "file body content").unwrap();
    let input_file = tmp.join("input.json");
    std::fs::write(&input_file, r#"{"hello":"world"}"#).unwrap();

    let cwd = tmp.to_str().unwrap();
    let vars = mk_vars(&[("GH_REPO", "org/repo"), ("GH_TOKEN", "tok")]);

    // Helper functions
    assert_eq!(
        parse_git_remote_url("https://github.com/org/repo.git"),
        Some("org/repo".to_string())
    );
    assert_eq!(
        parse_git_remote_url("git@github.com:org/repo.git"),
        Some("org/repo".to_string())
    );
    assert_eq!(
        parse_git_remote_url("ssh://git@github.com/org/repo.git"),
        Some("org/repo".to_string())
    );
    assert_eq!(parse_git_remote_url("not-a-url"), None);

    // Global rejections
    assert!(parse_gh_args(&[], cwd, &vars, &[]).is_none());
    assert!(parse_gh_args(&sv(&["issue", "list", "--web"]), cwd, &vars, &[]).is_none());
    assert!(parse_gh_args(
        &sv(&["issue", "list", "--template", "{{.}}"]),
        cwd,
        &vars,
        &[]
    )
    .is_none());
    assert!(parse_gh_args(&sv(&["unknown"]), cwd, &vars, &[]).is_none());
    assert!(try_run_gh(&[], cwd, &vars, &[], None).is_none());
    assert!(try_run_gh(&sv(&["git", "status"]), cwd, &vars, &[], None).is_none());
    assert!(try_run_gh(
        &sv(&["gh", "issue", "list"]),
        cwd,
        &vars,
        &[("RUSH_EXTERNAL".into(), "1".into())],
        None,
    )
    .is_none());

    // gh api variants
    assert!(parse_gh_args(
        &sv(&[
            "api",
            "repos/{owner}/{repo}/issues",
            "-H",
            "X-Test: 1",
            "--hostname",
            "ghe.local",
            "-q",
            ".title"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "api",
            "-X",
            "POST",
            "repos/org/repo/issues",
            "-f",
            "title=Bug",
            "-F",
            "draft=true",
            "-F",
            "num=42",
            "-F",
            "nil=null",
            "-F",
            &format!("body=@{}", body_file.display()),
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "api",
            "-X",
            "PATCH",
            "repos/org/repo/issues/1",
            "--input",
            input_file.to_str().unwrap()
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&["api", "graphql", "-f", "query=query { viewer { login } }"]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "api",
            "graphql",
            "-f",
            "query=mutation { closeIssue(input:{}) { clientMutationId } }",
            "-F",
            "n=1"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(&sv(&["api", "--paginate", "repos/a/b"]), cwd, &vars, &[]).is_some());
    assert!(parse_gh_args(&sv(&["api", "--slurp", "repos/a/b"]), cwd, &vars, &[]).is_none());

    // issue view / list / comment / create / edit / close
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "view",
            "12",
            "-R",
            "org/repo",
            "--json",
            "number,title,body,state,url,author,labels,createdAt,updatedAt,closedAt",
            "--jq",
            ".title"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "list",
            "-R",
            "org/repo",
            "--state",
            "all",
            "--label",
            "bug",
            "--assignee",
            "alice",
            "--limit",
            "10",
            "--json",
            "number,title,state"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "comment",
            "12",
            "-R",
            "org/repo",
            "--body-file",
            body_file.to_str().unwrap()
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "create",
            "-R",
            "org/repo",
            "--title",
            "T",
            "--body",
            "B",
            "--label",
            "bug,p1",
            "--assignee",
            "alice"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "edit",
            "12",
            "-R",
            "org/repo",
            "--title",
            "New",
            "--body",
            "Body",
            "--add-label",
            "l1",
            "--remove-label",
            "l2",
            "--add-assignee",
            "a1",
            "--remove-assignee",
            "a2"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "close",
            "12",
            "-R",
            "org/repo",
            "--reason",
            "not_planned",
            "--comment",
            "closing"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());

    // pr view / list / checks / diff / create / merge
    assert!(parse_gh_args(
        &sv(&[
            "pr",
            "view",
            "7",
            "-R",
            "org/repo",
            "--json",
            "number,title,body,state,url,author,labels,assignees,headRefName,baseRefName,isDraft,mergeable,mergeStateStatus,mergedAt,createdAt,updatedAt,closedAt"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "pr",
            "list",
            "-R",
            "org/repo",
            "--state",
            "merged",
            "--base",
            "main",
            "--head",
            "feat",
            "--limit",
            "5",
            "--json",
            "number,title,state"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "pr",
            "checks",
            "7",
            "-R",
            "org/repo",
            "--json",
            "name,state,bucket,startedAt,completedAt,link,description"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(&sv(&["pr", "diff", "7", "-R", "org/repo"]), cwd, &vars, &[]).is_some());
    assert!(parse_gh_args(
        &sv(&[
            "pr", "create", "-R", "org/repo", "--title", "PR", "--body", "Desc", "--base", "main",
            "--head", "feat", "--draft"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "pr",
            "merge",
            "7",
            "-R",
            "org/repo",
            "--squash",
            "--delete-branch",
            "--auto",
            "--subject",
            "Subj",
            "--body",
            "Msg",
            "--match-head-commit",
            "deadbeef"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    // Missing merge method -> fallback
    assert!(parse_gh_args(
        &sv(&["pr", "merge", "7", "-R", "org/repo"]),
        cwd,
        &vars,
        &[]
    )
    .is_none());

    // Exercise =value flag forms, repo/branch detection from real .git dir, and fallbacks
    let git_dir = tmp.join("repo/.git");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/feature-95\n").unwrap();
    std::fs::write(
        git_dir.join("config"),
        "[remote \"origin\"]\n\turl = git@github.com:org/detected.git\n",
    )
    .unwrap();
    let repo_cwd = tmp.join("repo");
    let repo_cwd_s = repo_cwd.to_str().unwrap();
    let no_repo_vars = mk_vars(&[("GH_TOKEN", "tok")]);
    assert!(parse_gh_args(
        &sv(&[
            "pr",
            "create",
            "--title=Auto",
            "--body=Body",
            "--base=main",
            "--draft"
        ]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "api",
            "--method=POST",
            "--header=X-A: 1",
            "--hostname=ghe.local",
            "--raw-field=a=1",
            "--field=b=true",
            "repos/{owner}/{repo}/issues?state=open"
        ]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&["api", "--jq=.id", "repos/{owner}/{repo}/issues/1"]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&["api", "-i", "repos/a/b"]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "edit",
            "12",
            "--repo=org/repo",
            "--title=New",
            "--body=B",
            "--add-label=l1",
            "--remove-label=l2",
            "--add-assignee=a1",
            "--remove-assignee=a2"
        ]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "create",
            "--repo=org/repo",
            "--title=T",
            "--body-file",
            body_file.to_str().unwrap(),
            "--label=bug",
            "--assignee=alice"
        ]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "pr",
            "merge",
            "7",
            "--repo=org/repo",
            "--rebase",
            "--subject=S",
            "--body=B",
            "--match-head-commit=abc"
        ]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&["pr", "merge", "7", "--repo=org/repo", "--merge"]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    // Linked worktree .git file detection (issue list + pr create + pr list = forms + GH_ENTERPRISE_TOKEN)
    let wt_dir = tmp.join("wt");
    std::fs::create_dir_all(&wt_dir).unwrap();
    std::fs::write(
        wt_dir.join(".git"),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .unwrap();
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "list",
            "--json=number,title",
            "--state=closed",
            "--limit=5"
        ]),
        wt_dir.to_str().unwrap(),
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "pr",
            "list",
            "--repo=org/repo",
            "--state=all",
            "--limit=10",
            "-B",
            "main",
            "-H",
            "feat",
            "--json=number,title"
        ]),
        wt_dir.to_str().unwrap(),
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&["pr", "create", "--title=WT PR", "--body=Desc",]),
        wt_dir.to_str().unwrap(),
        &no_repo_vars,
        &[]
    )
    .is_some());
    // api with --input (GraphQL + POST with -f query params)
    let ent_vars = mk_vars(&[
        ("GH_HOST", "ghe.local"),
        ("GH_ENTERPRISE_TOKEN", "ghe_tok_123"),
    ]);
    let gql_in = tmp.join("gql.json");
    std::fs::write(&gql_in, r#"{"query":"query { viewer { login } }"}"#).unwrap();
    assert!(parse_gh_args(
        &sv(&["api", "graphql", "--input", gql_in.to_str().unwrap()]),
        repo_cwd_s,
        &ent_vars,
        &[]
    )
    .is_some());
    let gql_mut = tmp.join("gql_mut.json");
    std::fs::write(&gql_mut, r#"{"query":"mutation { noop { id } }"}"#).unwrap();
    assert!(parse_gh_args(
        &sv(&["api", "graphql", "--input", gql_mut.to_str().unwrap()]),
        repo_cwd_s,
        &ent_vars,
        &[]
    )
    .is_some());
    // Duplicate --input returns None
    assert!(parse_gh_args(
        &sv(&[
            "api",
            "graphql",
            "--input",
            gql_in.to_str().unwrap(),
            "--input",
            gql_mut.to_str().unwrap()
        ]),
        repo_cwd_s,
        &ent_vars,
        &[]
    )
    .is_none());
    // Attached -f and -F on POST
    assert!(parse_gh_args(
        &sv(&[
            "api",
            "-X",
            "POST",
            "-ftitle=hello",
            "-Fdraft=true",
            "repos/org/repo/issues"
        ]),
        repo_cwd_s,
        &ent_vars,
        &[]
    )
    .is_some());
    let post_in = tmp.join("post.json");
    std::fs::write(&post_in, r#"{"title":"hi"}"#).unwrap();
    assert!(parse_gh_args(
        &sv(&[
            "api",
            "-X",
            "POST",
            "--input",
            post_in.to_str().unwrap(),
            "-f",
            "state=open",
            "-F",
            "per_page=10",
            "repos/org/repo/issues"
        ]),
        repo_cwd_s,
        &ent_vars,
        &[]
    )
    .is_some());

    // parse_typed_api_field & parse_pr_merge / parse_issue_edit short flags
    assert_eq!(
        parse_typed_api_field("true", repo_cwd_s, &no_repo_vars, &[]),
        Some(Json::Bool(true))
    );
    assert_eq!(
        parse_typed_api_field("false", repo_cwd_s, &no_repo_vars, &[]),
        Some(Json::Bool(false))
    );
    assert_eq!(
        parse_typed_api_field("null", repo_cwd_s, &no_repo_vars, &[]),
        Some(Json::Null)
    );
    assert_eq!(
        parse_typed_api_field("42", repo_cwd_s, &no_repo_vars, &[]),
        Some(Json::Int(42))
    );
    assert_eq!(
        parse_typed_api_field("-7", repo_cwd_s, &no_repo_vars, &[]),
        Some(Json::Int(-7))
    );
    assert_eq!(
        parse_typed_api_field("hello", repo_cwd_s, &no_repo_vars, &[]),
        Some(Json::Str("hello".into()))
    );
    assert_eq!(
        parse_typed_api_field(
            &format!("@{}", body_file.display()),
            repo_cwd_s,
            &no_repo_vars,
            &[]
        ),
        Some(Json::Str("file body content".into()))
    );
    assert_eq!(
        parse_typed_api_field("{owner}", repo_cwd_s, &no_repo_vars, &[]),
        Some(Json::Str("org".into()))
    );
    assert_eq!(
        parse_typed_api_field("{repo}", repo_cwd_s, &no_repo_vars, &[]),
        Some(Json::Str("detected".into()))
    );
    // api -X GET graphql returns None
    assert!(parse_gh_args(
        &sv(&["api", "-X", "GET", "graphql", "-f", "query={viewer{login}}"]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_none());

    // Table-driven fallback matrix: verify unsupported/malformed gh CLI forms cleanly return None
    let fallback_cases: &[&[&str]] = &[
        &[],
        &["auth", "status"],
        &["issue"],
        &["issue", "unknown"],
        &["issue", "view"],
        &[
            "issue", "view", "notnum", "-R", "org/repo", "--json", "number",
        ],
        &["issue", "view", "12", "-R", "org/repo"],
        &["issue", "view", "12", "-R", "org/repo", "--unknown"],
        &[
            "issue",
            "view",
            "12",
            "-R",
            "org/repo",
            "--json",
            "number",
            "--jq",
            "unsupported | map(.)",
        ],
        &["issue", "list", "-R", "org/repo"],
        &[
            "issue", "list", "-R", "org/repo", "--json", "number", "--limit", "bad",
        ],
        &[
            "issue",
            "list",
            "-R",
            "org/repo",
            "--json",
            "number",
            "--unknown",
        ],
        &[
            "issue",
            "list",
            "-R",
            "org/repo",
            "--json",
            "number",
            "--jq",
            "def f: .; f",
        ],
        &["issue", "create", "-R", "org/repo"],
        &["issue", "create", "-R", "org/repo", "--title", "T", "--web"],
        &[
            "issue",
            "create",
            "-R",
            "org/repo",
            "--title",
            "T",
            "--body-file",
            "/nonexistent/x",
        ],
        &[
            "issue",
            "create",
            "-R",
            "org/repo",
            "--title",
            "T",
            "--body",
            "B",
            "--unknown",
        ],
        &["issue", "comment", "-R", "org/repo"],
        &["issue", "comment", "abc", "-R", "org/repo", "--body", "hi"],
        &["issue", "comment", "12", "-R", "org/repo", "--web"],
        &[
            "issue",
            "comment",
            "12",
            "-R",
            "org/repo",
            "--body-file",
            "/nonexistent/x",
        ],
        &["issue", "edit"],
        &["issue", "edit", "abc", "-R", "org/repo", "--title", "T"],
        &["issue", "edit", "12", "-R", "org/repo"],
        &["issue", "edit", "12", "-R", "org/repo", "--unknown"],
        &["issue", "close"],
        &["issue", "close", "abc", "-R", "org/repo"],
        &[
            "issue", "close", "12", "-R", "org/repo", "--reason", "bogus",
        ],
        &["issue", "close", "12", "-R", "org/repo", "--unknown"],
        &["pr"],
        &["pr", "unknown"],
        &["pr", "view"],
        &["pr", "view", "abc", "-R", "org/repo", "--json", "number"],
        &["pr", "view", "7", "-R", "org/repo"],
        &[
            "pr",
            "view",
            "7",
            "-R",
            "org/repo",
            "--json",
            "number",
            "--unknown",
        ],
        &[
            "pr",
            "view",
            "7",
            "-R",
            "org/repo",
            "--json",
            "number",
            "--jq",
            "def f: .; f",
        ],
        &["pr", "list", "-R", "org/repo"],
        &[
            "pr", "list", "-R", "org/repo", "--json", "number", "--limit", "bad",
        ],
        &[
            "pr",
            "list",
            "-R",
            "org/repo",
            "--json",
            "number",
            "--unknown",
        ],
        &[
            "pr",
            "list",
            "-R",
            "org/repo",
            "--json",
            "number",
            "--jq",
            "def f: .; f",
        ],
        &["pr", "diff"],
        &["pr", "diff", "abc", "-R", "org/repo"],
        &["pr", "diff", "7", "-R", "org/repo", "--color", "always"],
        &["pr", "checks"],
        &["pr", "checks", "abc", "-R", "org/repo", "--json", "name"],
        &["pr", "checks", "7", "-R", "org/repo"],
        &[
            "pr", "checks", "7", "-R", "org/repo", "--json", "name", "--watch",
        ],
        &["pr", "create", "-R", "org/repo"],
        &["pr", "create", "-R", "org/repo", "--title", "T", "--web"],
        &[
            "pr", "create", "-R", "org/repo", "--title", "T", "--body", "B", "--fill",
        ],
        &["pr", "merge"],
        &["pr", "merge", "abc", "-R", "org/repo", "--squash"],
        &["pr", "merge", "7", "-R", "org/repo"],
        &["pr", "merge", "7", "-R", "org/repo", "--squash", "--merge"],
        &["pr", "merge", "7", "-R", "org/repo", "--squash", "--admin"],
        &[
            "pr",
            "merge",
            "7",
            "-R",
            "org/repo",
            "--squash",
            "--unknown",
        ],
        &["api"],
        &["api", "--paginate", "-X", "POST", "repos/a/b"],
        &[
            "api",
            "--paginate",
            "graphql",
            "-f",
            "query={viewer{login}}",
        ],
        &["api", "-i", "-q", ".id", "repos/a/b"],
        &["api", "-q", "def f: .; f", "repos/a/b"],
        &["api", "-X", "PATCH", "-q", ".id", "repos/a/b"],
        &["api", "-X", "HEAD", "repos/a/b"],
        &["api", "--input", "/nonexistent/in.json", "repos/a/b"],
        &["api", "--unknown", "repos/a/b"],
        &["api", "graphql", "-f", "query=subscription { x }"],
        &["api", "graphql", "-f", "notquery=1"],
        &["api", "-f", "noequals", "repos/a/b"],
        &["api", "-F", "noequals", "repos/a/b"],
    ];
    for case in fallback_cases {
        assert!(
            parse_gh_args(&sv(case), repo_cwd_s, &no_repo_vars, &[]).is_none(),
            "expected fallback None for gh {case:?}"
        );
    }

    // Exercise try_run_gh_via_daemon guard + host/token resolution branches (github.com + GHE)
    assert!(try_run_gh(&[], repo_cwd_s, &no_repo_vars, &[], None).is_none());
    assert!(try_run_gh(
        &sv(&["notgh", "api", "x"]),
        repo_cwd_s,
        &no_repo_vars,
        &[],
        None
    )
    .is_none());
    let ext_vars = mk_vars(&[("RUSH_EXTERNAL", "1")]);
    assert!(try_run_gh(
        &sv(&["gh", "api", "repos/a/b"]),
        repo_cwd_s,
        &ext_vars,
        &[],
        None,
    )
    .is_none());
    let gh_vars = mk_vars(&[("GH_TOKEN", "ghp_tok")]);
    let _ = try_run_gh(
        &sv(&["gh", "api", "repos/a/b"]),
        repo_cwd_s,
        &gh_vars,
        &[],
        None,
    );
    let _ = try_run_gh(
        &sv(&["gh", "api", "--hostname", "ghe.local", "repos/a/b"]),
        repo_cwd_s,
        &ent_vars,
        &[],
        None,
    );
    // Attached -q, -X, -H on gh api + relative .git file with commondir
    assert!(parse_gh_args(
        &sv(&["api", "-q.id", "-HAccept: application/json", "repos/a/b"]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&["api", "-XPOST", "-HAccept: application/json", "repos/a/b"]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    let wt_rel = tmp.join("wt_rel");
    let wt_meta = tmp.join("wt_meta");
    std::fs::create_dir_all(&wt_rel).unwrap();
    std::fs::create_dir_all(&wt_meta).unwrap();
    std::fs::write(wt_rel.join(".git"), "gitdir: ../wt_meta\n").unwrap();
    std::fs::write(wt_meta.join("HEAD"), "ref: refs/heads/rel-feat\n").unwrap();
    std::fs::write(wt_meta.join("commondir"), "../repo/.git\n").unwrap();
    assert!(parse_gh_args(
        &sv(&["issue", "list", "--json", "number"]),
        wt_rel.to_str().unwrap(),
        &no_repo_vars,
        &[]
    )
    .is_some());

    // Pass 15: pure helper coverage (parse_bool_opt, has_special_assignee, is_numeric_id,
    // normalize_repo_slug, parse_git_remote_url, pct_encode, is_confirmed_graphql_query/mutation)
    assert!(has_special_assignee(&["@me".to_string()]));
    assert!(!has_special_assignee(&["alice".to_string()]));
    assert!(is_numeric_id("123"));
    assert!(!is_numeric_id(""));
    assert!(!is_numeric_id("abc"));
    assert_eq!(
        normalize_repo_slug("org/repo"),
        Some("org/repo".to_string())
    );
    assert_eq!(
        normalize_repo_slug("https://github.com/org/repo.git"),
        Some("org/repo".to_string())
    );
    assert!(normalize_repo_slug("invalid").is_none());
    assert_eq!(
        parse_git_remote_url("git@github.com:org/repo.git"),
        Some("org/repo".to_string())
    );
    assert_eq!(
        parse_git_remote_url("ssh://git@github.com/org/repo.git"),
        Some("org/repo".to_string())
    );
    assert_eq!(
        parse_git_remote_url("https://github.com/org/repo"),
        Some("org/repo".to_string())
    );
    assert!(parse_git_remote_url("not-a-url").is_none());
    assert_eq!(pct_encode("a b/c?d=1&e=2"), "a%20b%2Fc%3Fd%3D1%26e%3D2");
    assert!(is_confirmed_graphql_query(
        "# comment\n  query Q { viewer { login } }"
    ));
    assert!(is_confirmed_graphql_query("{ viewer { login } }"));
    assert!(!is_confirmed_graphql_query("mutation M { x }"));
    assert!(is_confirmed_graphql_mutation("# c\nmutation M { x }"));
    assert!(!is_confirmed_graphql_mutation("query Q { x }"));
    assert!(!is_confirmed_graphql_mutation("subscription S { x }"));
    assert!(parse_gh_args(
        &sv(&["pr", "merge", "7", "-R", "org/repo", "-s", "-d", "-t", "Subj", "-b", "Body"]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&["pr", "merge", "7", "-R", "org/repo", "-m", "--auto"]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&["pr", "merge", "7", "-R", "org/repo", "-r"]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_some());
    assert!(parse_gh_args(
        &sv(&[
            "issue",
            "edit",
            "12",
            "-R",
            "org/repo",
            "-t",
            "NewT",
            "-b",
            "NewB",
            "-F",
            body_file.to_str().unwrap()
        ]),
        repo_cwd_s,
        &no_repo_vars,
        &[]
    )
    .is_none());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(target_os = "macos")]
#[test]
fn gh_daemon_read_and_write_mock_http() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_srv = std::sync::Arc::clone(&stop);

    let srv = thread::spawn(move || {
        while !stop_srv.load(std::sync::atomic::Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            if stop_srv.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let mut raw = Vec::with_capacity(4096);
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            raw.extend_from_slice(&buf[..n]);
            let req = String::from_utf8_lossy(&raw);
            let first = req.lines().next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("GET");
            let path = parts.next().unwrap_or("/");
            let body_in = req.split("\r\n\r\n").nth(1).unwrap_or("");

            let (status, ctype, body) = match (method, path) {
                ("GET", "/repos/org/repo/issues/12") => (
                    "200 OK",
                    "application/json",
                    r#"{"number":12,"title":"Fix bug","body":"desc","state":"open","html_url":"https://github.com/org/repo/issues/12","user":{"login":"alice"},"labels":[{"name":"bug","description":"d","color":"f00"}],"assignees":[{"login":"bob"}],"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z","closed_at":null,"state_reason":null,"milestone":{"title":"v1"}}"#,
                ),
                ("GET", p) if p.starts_with("/repos/org/repo/issues?") => (
                    "200 OK",
                    "application/json",
                    r#"[{"number":12,"title":"Fix bug","state":"open","html_url":"https://github.com/org/repo/issues/12","user":{"login":"alice"},"labels":[],"assignees":[]},{"number":99,"title":"Is PR","state":"open","pull_request":{"url":"x"}}]"#,
                ),
                ("GET", "/repos/org/repo/pulls/7")
                    if req.contains("application/vnd.github.v3.diff") =>
                {
                    ("200 OK", "text/plain", "diff --git a/a b/a\n+hello\n")
                }
                ("GET", "/repos/org/repo/pulls/7") => (
                    "200 OK",
                    "application/json",
                    r#"{"number":7,"node_id":"PR_node7","title":"Add feat","body":"pr body","state":"open","draft":true,"html_url":"https://github.com/org/repo/pull/7","user":{"login":"alice"},"labels":[{"name":"feat"}],"assignees":[{"login":"bob"}],"head":{"ref":"feat-x","sha":"abc123"},"base":{"ref":"main"},"mergeable":true,"mergeable_state":"clean","merged_at":null,"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z","closed_at":null}"#,
                ),
                ("GET", p) if p.starts_with("/repos/org/repo/pulls?") => (
                    "200 OK",
                    "application/json",
                    r#"[{"number":7,"title":"Add feat","state":"closed","merged_at":"2026-01-03T00:00:00Z","html_url":"https://github.com/org/repo/pull/7","head":{"ref":"feat-x"},"base":{"ref":"main"},"user":{"login":"alice"},"labels":[],"assignees":[]}]"#,
                ),
                ("GET", p) if p.starts_with("/repos/org/repo/commits/abc123/status") => (
                    "200 OK",
                    "application/json",
                    r#"{"total_count":0,"statuses":[]}"#,
                ),
                ("GET", p) if p.starts_with("/repos/org/repo/commits/abc123/check-runs") => (
                    "200 OK",
                    "application/json",
                    r#"{"check_runs":[{"name":"ci","status":"completed","conclusion":"success","started_at":"2026-01-01T00:00:00Z","completed_at":"2026-01-01T00:01:00Z","html_url":"https://ci","output":{"summary":"ok"}},{"name":"lint","status":"completed","conclusion":"failure"},{"name":"skip","status":"completed","conclusion":"skipped"},{"name":"cancel","status":"completed","conclusion":"cancelled"},{"name":"pending","status":"in_progress","conclusion":null},{"name":"neut","status":"completed","conclusion":"neutral"}]}"#,
                ),
                ("GET", "/repos/bad/repo/issues/1") => ("200 OK", "application/json", "not-json"),
                ("GET", p) if p.starts_with("/repos/bad/repo/issues?") => {
                    ("200 OK", "application/json", "not-json")
                }
                ("GET", "/repos/bad/repo/pulls/1") => ("200 OK", "application/json", "not-json"),
                ("GET", p) if p.starts_with("/repos/bad/repo/pulls?") => {
                    ("200 OK", "application/json", "not-json")
                }
                ("POST", "/repos/org/repo/issues/12/comments") => (
                    "201 Created",
                    "application/json",
                    r#"{"html_url":"https://github.com/org/repo/issues/12#issuecomment-1"}"#,
                ),
                ("POST", "/repos/org/repo/issues") => (
                    "201 Created",
                    "application/json",
                    r#"{"html_url":"https://github.com/org/repo/issues/13"}"#,
                ),
                ("PATCH", "/repos/org/repo/issues/12") => (
                    "200 OK",
                    "application/json",
                    r#"{"html_url":"https://github.com/org/repo/issues/12"}"#,
                ),
                ("POST", "/repos/org/repo/issues/12/labels") => {
                    ("200 OK", "application/json", r#"[{"name":"l1"}]"#)
                }
                ("DELETE", "/repos/org/repo/issues/12/labels/l2") => {
                    ("200 OK", "application/json", r#"[]"#)
                }
                ("POST", "/repos/org/repo/issues/12/assignees") => (
                    "201 Created",
                    "application/json",
                    r#"{"assignees":[{"login":"a1"}]}"#,
                ),
                ("DELETE", "/repos/org/repo/issues/12/assignees") => {
                    ("200 OK", "application/json", r#"{"assignees":[]}"#)
                }
                ("GET", "/repos/org/repo") => {
                    ("200 OK", "application/json", r#"{"default_branch":"main"}"#)
                }
                ("POST", "/repos/org/repo/pulls") => (
                    "201 Created",
                    "application/json",
                    r#"{"html_url":"https://github.com/org/repo/pull/8"}"#,
                ),
                ("PUT", "/repos/org/repo/pulls/7/merge") => (
                    "200 OK",
                    "application/json",
                    r#"{"merged":true,"message":"Pull Request successfully merged"}"#,
                ),
                ("DELETE", "/repos/org/repo/git/refs/heads/feat-x") => {
                    ("204 No Content", "application/json", "")
                }
                ("POST", "/graphql") if body_in.contains("PR_err") => (
                    "200 OK",
                    "application/json",
                    r#"{"errors":[{"message":"auto-merge not allowed"}]}"#,
                ),
                ("POST", "/graphql") if body_in.contains("enablePullRequestAutoMerge") => (
                    "200 OK",
                    "application/json",
                    r#"{"data":{"enablePullRequestAutoMerge":{"pullRequest":{"number":7}}}}"#,
                ),
                ("GET", "/repos/org/repo/pulls/999") => (
                    "200 OK",
                    "application/json",
                    r#"{"number":999,"node_id":"PR_err","title":"Err PR","state":"open","head":{"ref":"bad","sha":"dead"},"base":{"ref":"main"}}"#,
                ),
                ("PATCH", "/repos/org/repo/issues/999") => (
                    "422 Unprocessable Entity",
                    "application/json",
                    r#"{"message":"Validation Failed"}"#,
                ),
                ("POST", "/repos/org/repo/issues/999/labels") => (
                    "422 Unprocessable Entity",
                    "application/json",
                    r#"{"message":"Label error"}"#,
                ),
                ("DELETE", "/repos/org/repo/issues/999/labels/l2") => (
                    "404 Not Found",
                    "application/json",
                    r#"{"message":"Not Found"}"#,
                ),
                ("POST", "/repos/org/repo/issues/999/assignees") => (
                    "422 Unprocessable Entity",
                    "application/json",
                    r#"{"message":"Assignee error"}"#,
                ),
                ("DELETE", "/repos/org/repo/issues/999/assignees") => (
                    "422 Unprocessable Entity",
                    "application/json",
                    r#"{"message":"Unassign error"}"#,
                ),
                ("POST", "/repos/org/repo/issues/999/comments") => (
                    "422 Unprocessable Entity",
                    "application/json",
                    r#"{"message":"Comment error"}"#,
                ),
                ("GET", "/repos/org/repo/issues/999") => (
                    "404 Not Found",
                    "application/json",
                    r#"{"message":"Not Found"}"#,
                ),
                ("GET", "/repos/org/repo/pulls/998") => (
                    "404 Not Found",
                    "application/json",
                    r#"{"message":"Not Found"}"#,
                ),
                ("PUT", "/repos/org/repo/pulls/999/merge") => (
                    "405 Method Not Allowed",
                    "application/json",
                    r#"{"message":"Pull Request is not mergeable"}"#,
                ),
                ("POST", "/graphql") => (
                    "200 OK",
                    "application/json",
                    r#"{"data":{"viewer":{"login":"alice"}}}"#,
                ),
                ("GET", "/repos/org/repo/paginated") => {
                    ("200 OK", "application/json", r#"[{"number":1}]"#)
                }
                ("GET", "/repos/org/repo/paginated?page=2") => {
                    ("200 OK", "application/json", r#"[{"number":2}]"#)
                }
                ("PUT", "/repos/org/repo/pulls/888/merge") => (
                    "200 OK",
                    "application/json",
                    r#"{"merged":true,"message":"merged"}"#,
                ),
                ("GET", "/repos/org/repo/pulls/888") => (
                    "200 OK",
                    "application/json",
                    r#"{"number":888,"node_id":"PR_888","title":"Del Fail","state":"open","head":{"ref":"bad","sha":"abc"},"base":{"ref":"main"}}"#,
                ),
                ("DELETE", "/repos/org/repo/git/refs/heads/bad") => (
                    "422 Unprocessable Entity",
                    "application/json",
                    r#"{"message":"Reference does not exist"}"#,
                ),
                ("GET", p) if p.starts_with("/repos/err/repo/pulls?") => (
                    "404 Not Found",
                    "application/json",
                    r#"{"message":"Not Found"}"#,
                ),
                ("GET", p) if p.starts_with("/repos/err/repo/issues?") => (
                    "404 Not Found",
                    "application/json",
                    r#"{"message":"Not Found"}"#,
                ),
                ("GET", "/repos/err/repo") => (
                    "404 Not Found",
                    "application/json",
                    r#"{"message":"Not Found"}"#,
                ),
                ("POST", "/repos/err/repo/issues") => (
                    "422 Unprocessable Entity",
                    "application/json",
                    r#"{"message":"Issue create error"}"#,
                ),
                ("POST", "/repos/err/repo/pulls") => (
                    "422 Unprocessable Entity",
                    "application/json",
                    r#"{"message":"PR create error"}"#,
                ),
                ("GET", "/repos/org/repo/notfound") => (
                    "404 Not Found",
                    "application/json",
                    r#"{"message":"Not Found"}"#,
                ),
                _ => ("200 OK", "application/json", r#"{"ok":true}"#),
            };
            let extra_hdr = if path == "/repos/org/repo/paginated" {
                format!("Link: <http://127.0.0.1:{port}/repos/org/repo/paginated?page=2>; rel=\"next\"\r\n")
            } else {
                String::new()
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let prev_base = std::env::var("RUSH_GH_API_BASE").ok();
    std::env::set_var("RUSH_GH_API_BASE", &base);

    let cache: Mutex<HashMap<String, String>> = Mutex::new(HashMap::new());
    let mut client = crate::curl_ffi::CurlClient::new().expect("curl");
    let vars = mk_vars(&[("GH_TOKEN", "ghp_test123")]);
    let cwd = "/tmp";

    let mut run = |args: &[&str]| -> Json {
        let mut parsed = parse_gh_args(&sv(args), cwd, &vars, &[]).expect("parse");
        parsed
            .fields
            .push(("op".into(), Json::Str(op_of(&parsed).into())));
        parsed
            .fields
            .push(("host".into(), Json::Str("github.com".into())));
        parsed
            .fields
            .push(("token".into(), Json::Str("ghp_test123".into())));
        let op = op_of(&parsed);
        let req = Json::Object(parsed.fields);
        if op == "gh_read" {
            handle_gh_read(&req, &mut client, &cache)
        } else {
            handle_gh_write(&req, &mut client, &cache)
        }
    };

    // 1. issue view + jq (including assignees)
    let r = run(&[
        "issue",
        "view",
        "12",
        "-R",
        "org/repo",
        "--json",
        "number,title,body,state,url,author,labels,assignees,createdAt,updatedAt,closedAt",
        "--jq",
        ".title",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    assert_eq!(r.get_str("stdout"), Some("Fix bug\n"));

    // 2. issue list (filters out PR #99)
    let r = run(&["issue", "list", "-R", "org/repo", "--json", "number,title"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let out = r.get_str("stdout").unwrap();
    assert!(out.contains("Fix bug") && !out.contains("Is PR"));

    // 3. pr view (all fields)
    let r = run(&[
        "pr",
        "view",
        "7",
        "-R",
        "org/repo",
        "--json",
        "number,title,body,state,url,author,labels,headRefName,baseRefName,isDraft,additions,deletions,changedFiles,mergedAt,createdAt,updatedAt,closedAt",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    assert!(r.get_str("stdout").unwrap().contains("feat-x"));

    // 4. pr list (merged filter)
    let r = run(&[
        "pr",
        "list",
        "-R",
        "org/repo",
        "--state",
        "merged",
        "--json",
        "number,title,state",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    assert!(r.get_str("stdout").unwrap().contains("MERGED"));

    // 5. pr checks
    let r = run(&[
        "pr",
        "checks",
        "7",
        "-R",
        "org/repo",
        "--json",
        "name,state,bucket,startedAt,completedAt,link,description",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    assert!(r.get_str("stdout").unwrap().contains("\"pass\""));

    // 6. pr diff
    let r = run(&["pr", "diff", "7", "-R", "org/repo"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 7. api GET + 404 + GraphQL query + GraphQL mutation + api POST
    let r = run(&["api", "repos/org/repo/issues/12", "-q", ".number"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    assert_eq!(r.get_str("stdout"), Some("12\n"));
    let r = run(&["api", "repos/org/repo/notfound"]);
    assert_eq!(r.get_i64("exit_code"), Some(1));
    let r = run(&["api", "graphql", "-f", "query=query { viewer { login } }"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    assert!(r.get_str("stdout").unwrap().contains("alice"));
    let r = run(&["api", "graphql", "-f", "query=mutation { noop { id } }"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&[
        "api",
        "-X",
        "POST",
        "repos/org/repo/issues",
        "-f",
        "title=Hello",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 8. issue comment, create, edit (all ops), close (with comment + reason)
    let r = run(&["issue", "comment", "12", "-R", "org/repo", "--body", "hi"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&[
        "issue", "create", "-R", "org/repo", "--title", "New", "--body", "Body",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&[
        "issue",
        "edit",
        "12",
        "-R",
        "org/repo",
        "--title",
        "Edited",
        "--add-label",
        "l1",
        "--remove-label",
        "l2",
        "--add-assignee",
        "a1",
        "--remove-assignee",
        "a2",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&[
        "issue",
        "close",
        "12",
        "-R",
        "org/repo",
        "--reason",
        "completed",
        "--comment",
        "done",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 9. pr create (fetching default_branch)
    let r = run(&[
        "pr", "create", "-R", "org/repo", "--title", "New PR", "--body", "Desc", "--head", "feat-x",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 10. pr merge (--squash --delete-branch) + pr merge (--auto --squash)
    let r = run(&[
        "pr",
        "merge",
        "7",
        "-R",
        "org/repo",
        "--squash",
        "--delete-branch",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["pr", "merge", "7", "-R", "org/repo", "--auto", "--squash"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 11. Unknown kind fallbacks, extra pr merge modes, pagination & cached token
    let r = run(&[
        "pr",
        "merge",
        "7",
        "-R",
        "org/repo",
        "--merge",
        "--subject",
        "S",
        "--body",
        "B",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&[
        "pr",
        "merge",
        "7",
        "-R",
        "org/repo",
        "--rebase",
        "--match-head-commit",
        "abc123",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["api", "--paginate", "repos/org/repo/paginated"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let out = r.get_str("stdout").unwrap();
    assert!(out.contains("\"number\":1") && out.contains("\"number\":2"));

    // 12. Error paths for issue edit, close, comment, view, pr view, pr diff, pr checks, pr merge (REST + GraphQL)
    assert_eq!(
        run(&["issue", "view", "999", "-R", "org/repo", "--json", "number"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["pr", "view", "998", "-R", "org/repo", "--json", "number"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["pr", "diff", "998", "-R", "org/repo"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["pr", "checks", "998", "-R", "org/repo", "--json", "name"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["issue", "comment", "999", "-R", "org/repo", "--body", "x"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["issue", "edit", "999", "-R", "org/repo", "--title", "E"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&[
            "issue",
            "edit",
            "999",
            "-R",
            "org/repo",
            "--add-label",
            "l1"
        ])
        .get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&[
            "issue",
            "edit",
            "999",
            "-R",
            "org/repo",
            "--remove-label",
            "l2"
        ])
        .get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&[
            "issue",
            "edit",
            "999",
            "-R",
            "org/repo",
            "--add-assignee",
            "a1"
        ])
        .get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&[
            "issue",
            "edit",
            "999",
            "-R",
            "org/repo",
            "--remove-assignee",
            "a2"
        ])
        .get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&[
            "issue",
            "close",
            "999",
            "-R",
            "org/repo",
            "--comment",
            "fail"
        ])
        .get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["pr", "merge", "999", "-R", "org/repo", "--auto", "--squash"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["pr", "merge", "999", "-R", "org/repo", "--squash"]).get_i64("exit_code"),
        Some(1)
    );
    // pr merge --delete-branch where DELETE ref fails (422)
    let _ = run(&[
        "pr",
        "merge",
        "888",
        "-R",
        "org/repo",
        "--squash",
        "--delete-branch",
    ]);
    // pr list closed/all/base/head + 404 errors on pr list & issue list
    assert_eq!(
        run(&[
            "pr",
            "list",
            "-R",
            "org/repo",
            "--state",
            "all",
            "-B",
            "main",
            "-H",
            "feat-x",
            "--json",
            "number,title,state"
        ])
        .get_i64("exit_code"),
        Some(0)
    );
    assert_eq!(
        run(&["pr", "list", "-R", "err/repo", "--json", "number"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["issue", "list", "-R", "err/repo", "--json", "number"]).get_i64("exit_code"),
        Some(1)
    );
    // issue create / pr create / api POST error responses + --silent
    assert_eq!(
        run(&["issue", "create", "-R", "err/repo", "--title", "E", "--body", "B"])
            .get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&[
            "pr", "create", "-R", "err/repo", "--title", "E", "--body", "B", "--head", "f",
            "--base", "main"
        ])
        .get_i64("exit_code"),
        Some(1)
    );
    // pr create without --base on err/repo -> default_branch GET 404 error
    assert_eq!(
        run(&["pr", "create", "-R", "err/repo", "--title", "E", "--body", "B", "--head", "f"])
            .get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&[
            "api",
            "-X",
            "POST",
            "-f",
            "title=bad",
            "repos/err/repo/issues"
        ])
        .get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&[
            "issue",
            "create",
            "-R",
            "org/repo",
            "--title",
            "New",
            "--body",
            "Body",
            "--label",
            "bug",
            "--assignee",
            "alice"
        ])
        .get_i64("exit_code"),
        Some(0)
    );
    assert_eq!(
        run(&["issue", "edit", "12", "-R", "org/repo", "--body", "NewBody"]).get_i64("exit_code"),
        Some(0)
    );
    assert_eq!(
        run(&["pr", "merge", "7", "-R", "org/repo", "--auto", "--rebase"]).get_i64("exit_code"),
        Some(0)
    );
    assert_eq!(
        run(&["pr", "merge", "998", "-R", "org/repo", "--auto", "--squash"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["api", "-X", "POST", "repos/org/repo/issues"]).get_i64("exit_code"),
        Some(0)
    );
    assert_eq!(
        run(&["api", "-X", "DELETE", "repos/org/repo/issues/12/labels/l2"]).get_i64("exit_code"),
        Some(0)
    );
    assert_eq!(
        run(&[
            "api",
            "-X",
            "POST",
            "--silent",
            "-f",
            "title=ok",
            "repos/org/repo/issues"
        ])
        .get_i64("exit_code"),
        Some(0)
    );
    // api GET with query fields + -i include headers
    let r = run(&[
        "api",
        "-i",
        "-f",
        "state=open",
        "-F",
        "per_page=5",
        "repos/org/repo/issues",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 12b. Malformed JSON responses from API -> clean fallback
    for args in [
        &["issue", "view", "1", "-R", "bad/repo", "--json", "number"][..],
        &["issue", "list", "-R", "bad/repo", "--json", "number"],
        &["pr", "view", "1", "-R", "bad/repo", "--json", "number"],
        &["pr", "list", "-R", "bad/repo", "--json", "number"],
        &[
            "pr",
            "view",
            "7",
            "-R",
            "org/repo",
            "--json",
            "unknownField",
        ],
        &[
            "issue",
            "view",
            "12",
            "-R",
            "org/repo",
            "--json",
            "unknownField",
        ],
    ] {
        let r = run(args);
        assert_eq!(r.get_bool("fallback"), Some(true));
    }

    cache
        .lock()
        .unwrap()
        .insert("github.com".into(), "ghp_from_cache".into());
    let cached_req = Json::Object(vec![
        ("kind".into(), Json::Str("api".into())),
        (
            "endpoint".into(),
            Json::Str("repos/org/repo/issues/12".into()),
        ),
        ("host".into(), Json::Str("github.com".into())),
    ]);
    assert_eq!(
        handle_gh_read(&cached_req, &mut client, &cache).get_i64("exit_code"),
        Some(0)
    );

    let unk = Json::Object(vec![
        ("kind".into(), Json::Str("bogus".into())),
        ("host".into(), Json::Str("github.com".into())),
        ("token".into(), Json::Str("ghp_test123".into())),
    ]);
    assert_eq!(
        handle_gh_read(&unk, &mut client, &cache).get_bool("fallback"),
        Some(true)
    );
    assert_eq!(
        handle_gh_write(&unk, &mut client, &cache).get_bool("fallback"),
        Some(true)
    );

    // 13. Missing required fields -> fallback_json() across all gh_read & gh_write kinds
    for kind in [
        "issue_view",
        "issue_list",
        "pr_view",
        "pr_list",
        "pr_checks",
        "pr_diff",
        "api",
        "api_graphql",
    ] {
        let empty_req = Json::Object(vec![
            ("kind".into(), Json::Str(kind.into())),
            ("host".into(), Json::Str("github.com".into())),
            ("token".into(), Json::Str("ghp_test123".into())),
        ]);
        let r = handle_gh_read(&empty_req, &mut client, &cache);
        assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
    }
    for kind in [
        "issue_comment",
        "issue_create",
        "issue_edit",
        "issue_close",
        "pr_create",
        "pr_merge",
        "api_write",
        "api_graphql_mutation",
    ] {
        let empty_req = Json::Object(vec![
            ("kind".into(), Json::Str(kind.into())),
            ("host".into(), Json::Str("github.com".into())),
            ("token".into(), Json::Str("ghp_test123".into())),
        ]);
        let r = handle_gh_write(&empty_req, &mut client, &cache);
        assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
    }

    // 14. Transport-error (connection refused on 127.0.0.1:1) across read/write handlers
    std::env::set_var("RUSH_GH_API_BASE", "http://127.0.0.1:1");
    for args in [
        &["issue", "view", "12", "-R", "org/repo", "--json", "number"][..],
        &["issue", "list", "-R", "org/repo", "--json", "number"],
        &["pr", "view", "7", "-R", "org/repo", "--json", "number"],
        &["pr", "list", "-R", "org/repo", "--json", "number"],
        &["pr", "checks", "7", "-R", "org/repo", "--json", "name"],
        &["pr", "diff", "7", "-R", "org/repo"],
        &["api", "repos/org/repo/issues/12"],
        &["api", "graphql", "-f", "query=query { viewer { login } }"],
        &["issue", "comment", "12", "-R", "org/repo", "--body", "hi"],
        &[
            "issue", "create", "-R", "org/repo", "--title", "T", "--body", "B",
        ],
        &["issue", "edit", "12", "-R", "org/repo", "--title", "E"],
        &["issue", "edit", "12", "-R", "org/repo", "--add-label", "l1"],
        &[
            "issue",
            "edit",
            "12",
            "-R",
            "org/repo",
            "--remove-label",
            "l2",
        ],
        &[
            "issue",
            "edit",
            "12",
            "-R",
            "org/repo",
            "--add-assignee",
            "a1",
        ],
        &[
            "issue",
            "edit",
            "12",
            "-R",
            "org/repo",
            "--remove-assignee",
            "a2",
        ],
        &["issue", "close", "12", "-R", "org/repo"],
        &[
            "pr", "create", "-R", "org/repo", "--title", "T", "--body", "B", "--head", "f",
            "--base", "main",
        ],
        &["pr", "merge", "7", "-R", "org/repo", "--squash"],
        &["pr", "merge", "7", "-R", "org/repo", "--auto", "--squash"],
        &["api", "-X", "POST", "repos/org/repo/issues"],
        &["api", "graphql", "-f", "query=mutation { noop { id } }"],
    ] {
        let mut parsed = parse_gh_args(&sv(args), cwd, &vars, &[]).expect("parse");
        parsed
            .fields
            .push(("op".into(), Json::Str(op_of(&parsed).into())));
        parsed
            .fields
            .push(("host".into(), Json::Str("github.com".into())));
        parsed
            .fields
            .push(("token".into(), Json::Str("ghp_test123".into())));
        let op = op_of(&parsed);
        let req = Json::Object(parsed.fields);
        let res = if op == "gh_read" {
            handle_gh_read(&req, &mut client, &cache)
        } else {
            handle_gh_write(&req, &mut client, &cache)
        };
        assert_eq!(
            res.get_i64("exit_code"),
            Some(1),
            "expected err for {args:?}"
        );
    }

    match prev_base {
        Some(v) => std::env::set_var("RUSH_GH_API_BASE", v),
        None => std::env::remove_var("RUSH_GH_API_BASE"),
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    let _ = srv.join();
}

#[test]
fn host_and_repo_spec_rules() {
    assert_eq!(
        normalize_gh_host(" GitHub.com. ").as_deref(),
        Some("github.com")
    );
    assert_eq!(
        normalize_gh_host("ssh.github.com").as_deref(),
        Some("github.com")
    );
    assert_eq!(normalize_gh_host("ghe.local").as_deref(), Some("ghe.local"));
    for bad in ["", "https://ghe.local", "u@h", "a b"] {
        assert_eq!(normalize_gh_host(bad), None, "{bad}");
    }
    assert_eq!(repo_spec_host("o/r"), Some(None));
    assert_eq!(
        repo_spec_host("h.example/o/r"),
        Some(Some("h.example".into()))
    );
    assert_eq!(repo_spec_host("a/b/c/d"), None);
    assert_eq!(
        repo_spec_host("ssh://git@GHE.example:22/o/r.git"),
        Some(Some("ghe.example".into()))
    );
    assert_eq!(
        repo_spec_host("git@github.com:o/r.git"),
        Some(Some("github.com".into()))
    );
    let none = mk_vars(&[]);
    let bad_host = mk_vars(&[("GH_HOST", "https://x")]);
    assert_eq!(default_gh_host(&none, &[]).as_deref(), Some("github.com"));
    assert_eq!(default_gh_host(&bad_host, &[]), None);
    let xdg = mk_vars(&[("XDG_CONFIG_HOME", "/x/"), ("HOME", "/h")]);
    assert_eq!(gh_config_dir(&xdg, &[]).as_deref(), Some("/x/gh"));
    let home = mk_vars(&[("HOME", "/h/")]);
    assert_eq!(gh_config_dir(&home, &[]).as_deref(), Some("/h/.config/gh"));
}

#[cfg(target_os = "macos")]
#[test]
fn stored_token_cache_is_bounded_and_expires() {
    use super::daemon::{cache_get, cache_put, TOKEN_CACHE_MAX, TOKEN_CACHE_TTL_SECS};
    let cache = Mutex::new(HashMap::new());
    for i in 0..(TOKEN_CACHE_MAX * 4) {
        cache_put(&cache, &format!("cfg-{i}\0github.com"), "gho_x", 1_000);
        assert!(cache.lock().unwrap().len() <= TOKEN_CACHE_MAX);
    }
    cache_put(&cache, "k", "gho_fresh", 1_000);
    assert_eq!(cache_get(&cache, "k", 1_000).as_deref(), Some("gho_fresh"));
    assert_eq!(
        cache_get(&cache, "k", 1_000 + TOKEN_CACHE_TTL_SECS - 1).as_deref(),
        Some("gho_fresh")
    );
    assert_eq!(cache_get(&cache, "k", 1_000 + TOKEN_CACHE_TTL_SECS), None);
    assert_eq!(cache_get(&cache, "missing", 1_000), None);
}
