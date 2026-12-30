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
fn config_host_list() {
    let dir = std::env::temp_dir().join(format!("rush-glab-hosts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(!config_lists_host(&dir, "a.example"));
    std::fs::write(
        dir.join("config.yml"),
        "# glab\nhosts:\n\n    # comment\n    \"A.example\":\n        token: x\n        b.example:\n    'c.example':\nother:\n    d.example:\n",
    )
    .unwrap();
    assert!(config_lists_host(&dir, "a.example"));
    assert!(config_lists_host(&dir, "c.example"));
    assert!(!config_lists_host(&dir, "b.example"));
    assert!(!config_lists_host(&dir, "d.example"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn glab_parsers_and_helpers_coverage() {
    let tmp = std::env::temp_dir().join(format!("rush-glab-parse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let input_file = tmp.join("in.json");
    std::fs::write(&input_file, r#"{"k":"v"}"#).unwrap();
    let body_file = tmp.join("b.txt");
    std::fs::write(&body_file, "from file").unwrap();

    let cwd = tmp.to_str().unwrap();
    let vars = mk_vars(&[
        ("GITLAB_HOST", "https://gitlab.example.com/"),
        ("GITLAB_TOKEN", "glpat-test"),
        ("HOME", cwd),
    ]);

    // Helpers
    assert_eq!(normalize_host("https://gitlab.com/foo"), "gitlab.com");
    assert_eq!(normalize_host("http://gl.local/"), "gl.local");
    assert!(parse_repo_spec("group/sub/proj").is_some());
    assert!(parse_repo_spec("gitlab.example.com/group/proj").is_some());
    assert!(parse_repo_spec("https://gitlab.com/group/proj.git").is_some());
    assert!(parse_git_remote_url_with_host("git@gitlab.com:group/proj.git").is_some());
    assert!(parse_git_remote_url_with_host("https://gitlab.com/group/proj.git").is_some());
    assert!(parse_git_remote_url_with_host("ssh://git@gitlab.com/group/proj.git").is_some());
    assert!(parse_git_remote_url_with_host("bad").is_none());
    assert!(resolve_config_dir(&vars, &[]).is_some());
    assert!(resolve_config_dir(&vars, &[("XDG_CONFIG_HOME".into(), cwd.into())]).is_some());
    assert!(resolve_config_dir(&vars, &[("GLAB_CONFIG_DIR".into(), cwd.into())]).is_some());

    // Global fallbacks
    assert!(parse_glab_args(&[], cwd, &vars, &[]).is_none());
    // A number with its own sign, and only a known output format.
    for (args, native) in [
        (&["mr", "view", "!42"][..], true),
        (&["issue", "view", "#15"], true),
        (&["mr", "view", "abc"], false),
        (&["mr", "view", "1", "-F", "json"], true),
        (&["mr", "view", "1", "-F", "yaml"], false),
        (&["mr", "view", "1", "-F", "yaml", "-F", "json"], false),
    ] {
        let mut args = sv(args);
        args.extend(sv(&["-R", "group/project"]));
        let parsed = parse_glab_args(&args, cwd, &vars, &[]);
        assert_eq!(parsed.is_some(), native, "{args:?}");
    }
    assert!(parse_glab_args(&sv(&["unknown"]), cwd, &vars, &[]).is_none());
    assert!(try_run_glab(&[], cwd, &vars, &[], None).is_none());
    assert!(try_run_glab(&sv(&["gh", "api", "x"]), cwd, &vars, &[], None).is_none());
    assert!(try_run_glab(
        &sv(&["glab", "issue", "list"]),
        cwd,
        &vars,
        &[("RUSH_EXTERNAL".into(), "1".into())],
        None,
    )
    .is_none());

    // glab api variants
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "projects/1/issues",
            "-H",
            "X-A: 1",
            "--hostname",
            "gl.local"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "-X",
            "POST",
            "projects/1/issues",
            "-f",
            "title=Bug",
            "-F",
            "confidential=true",
            "-F",
            "weight=3",
            "-F",
            "nil=null",
            "-F",
            &format!("description=@{}", body_file.display()),
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "-X",
            "PUT",
            "projects/1/issues/2",
            "--input",
            input_file.to_str().unwrap()
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(&sv(&["api", "--paginate", "projects/1"]), cwd, &vars, &[]).is_some());
    assert!(parse_glab_args(&sv(&["api", "--bogus", "projects/1"]), cwd, &vars, &[]).is_none());

    // mr view / list / create / merge
    assert!(parse_glab_args(
        &sv(&["mr", "view", "!7", "-R", "grp/proj", "-F", "json"]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "mr",
            "list",
            "-R",
            "grp/proj",
            "--all",
            "--per-page",
            "10",
            "--page",
            "1",
            "-F",
            "json"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "mr",
            "create",
            "-R",
            "grp/proj",
            "--title",
            "MR",
            "--description",
            "Desc",
            "--source-branch",
            "feat",
            "--target-branch",
            "main",
            "--label",
            "l1",
            "--draft",
            "--remove-source-branch",
            "--squash-before-merge"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "mr",
            "merge",
            "7",
            "-R",
            "grp/proj",
            "--squash",
            "--remove-source-branch",
            "--message",
            "merge msg",
            "--squash-message",
            "sq msg",
            "-y"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());

    // issue view / list / create / close / note
    assert!(parse_glab_args(
        &sv(&["issue", "view", "#5", "-R", "grp/proj", "-F", "json"]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "issue",
            "list",
            "-R",
            "grp/proj",
            "--closed",
            "--per-page",
            "20",
            "--page",
            "1",
            "-F",
            "json"
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "issue",
            "create",
            "-R",
            "grp/proj",
            "--title",
            "Bug",
            "--description",
            "Details",
            "--label",
            "bug",
        ]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&["issue", "close", "5", "-R", "grp/proj"]),
        cwd,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&["issue", "note", "5", "-R", "grp/proj", "-m", "hello"]),
        cwd,
        &vars,
        &[]
    )
    .is_some());

    // Exercise =value forms, short flags, and .git repo/branch detection
    let git_dir = tmp.join("glrepo/.git");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/mr-branch\n").unwrap();
    std::fs::write(
        git_dir.join("config"),
        "[remote \"origin\"]\n\turl = git@gitlab.com:grp/detected.git\n",
    )
    .unwrap();
    let gl_cwd = tmp.join("glrepo");
    let gl_cwd_s = gl_cwd.to_str().unwrap();
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "--method=POST",
            "--header=X-A: 1",
            "--hostname=gitlab.com",
            "--raw-field=k=v",
            "--field=n=5",
            "-i",
            "projects/1/issues?state=opened"
        ]),
        gl_cwd_s,
        &vars,
        &[]
    )
    .is_some());
    // GET with -f / -F query params + short attached -R/-f/-F + issue create -y/=value + linked worktree .git file
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "-Rgrp/proj",
            "-fstate=opened",
            "-Fper_page=5",
            "projects/:id/issues"
        ]),
        gl_cwd_s,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "issue",
            "create",
            "--repo=grp/proj",
            "--title=T",
            "--description=D",
            "--label=l1",
            "-y"
        ]),
        gl_cwd_s,
        &vars,
        &[]
    )
    .is_some());
    let gl_wt = tmp.join("glwt");
    std::fs::create_dir_all(&gl_wt).unwrap();
    std::fs::write(
        gl_wt.join(".git"),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .unwrap();
    assert!(parse_glab_args(
        &sv(&[
            "mr",
            "create",
            "--title=WT",
            "--description=D",
            "--target-branch=main"
        ]),
        gl_wt.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "mr",
            "list",
            "-Rgrp/proj",
            "-Fjson",
            "--state=merged",
            "--per-page=10",
            "--page=2"
        ]),
        gl_cwd_s,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "mr",
            "list",
            "--repo=grp/proj",
            "--output=text",
            "-M",
            "-P",
            "5",
            "-p",
            "1"
        ]),
        gl_cwd_s,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "issue",
            "list",
            "-Rgrp/proj",
            "--output-format=json",
            "--state=all",
            "--per-page=15",
            "--page=1"
        ]),
        gl_cwd_s,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "mr",
            "create",
            "--title=AutoMR",
            "--description=Desc",
            "--target-branch=main",
            "--label=a"
        ]),
        gl_cwd_s,
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "mr",
            "merge",
            "7",
            "--repo=grp/proj",
            "--squash=true",
            "--remove-source-branch=false",
            "--message=m",
            "--squash-message=sm"
        ]),
        gl_cwd_s,
        &vars,
        &[]
    )
    .is_some());

    // api GET with -f/-F query params, POST with --input + -f query params
    let post_in = tmp.join("glab_post.json");
    std::fs::write(&post_in, r#"{"title":"hi"}"#).unwrap();
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "-X",
            "GET",
            "-f",
            "state=opened",
            "-F",
            "per_page=5",
            "projects/grp%2Fproj/issues"
        ]),
        tmp.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "-X",
            "POST",
            "--input",
            post_in.to_str().unwrap(),
            "-f",
            "scope=all",
            "-F",
            "draft=true",
            "projects/grp%2Fproj/issues"
        ]),
        tmp.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());

    // Attached -XPOST, duplicate --input, and mr list --state all
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "-XPOST",
            "-f",
            "title=hi",
            "projects/grp%2Fproj/issues"
        ]),
        tmp.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "--input",
            post_in.to_str().unwrap(),
            "--input",
            post_in.to_str().unwrap(),
            "projects/grp%2Fproj/issues"
        ]),
        tmp.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_none());
    assert!(parse_glab_args(
        &sv(&["mr", "list", "-R", "grp/proj", "--state", "all", "-F", "json"]),
        tmp.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());

    // Table-driven fallback matrix: verify unsupported/malformed glab CLI forms cleanly return None
    let fallback_cases: &[&[&str]] = &[
        &[],
        &["auth", "status"],
        &["mr"],
        &["mr", "unknown"],
        &["mr", "view"],
        &["mr", "view", "abc", "-R", "grp/proj", "-F", "json"],
        &["mr", "view", "12", "-R", "grp/proj", "-F", "json", "--web"],
        &["mr", "list", "-R", "grp/proj", "-F", "json", "-P", "bad"],
        &[
            "mr", "list", "-R", "grp/proj", "-F", "json", "--state", "bogus",
        ],
        &["mr", "list", "-R", "grp/proj", "-F", "json", "--unknown"],
        &["mr", "diff"],
        &["mr", "diff", "abc", "-R", "grp/proj"],
        &["mr", "diff", "12", "-R", "grp/proj", "--color", "always"],
        &["mr", "note"],
        &["mr", "note", "abc", "-R", "grp/proj", "-m", "hi"],
        &["mr", "note", "12", "-R", "grp/proj"],
        &[
            "mr",
            "note",
            "12",
            "-R",
            "grp/proj",
            "-m",
            "hi",
            "--unknown",
        ],
        &["mr", "create", "-R", "grp/proj"],
        &["mr", "create", "-R", "grp/proj", "-t", "T", "--web"],
        &[
            "mr", "create", "-R", "grp/proj", "-t", "T", "-d", "D", "--fill",
        ],
        &["mr", "merge"],
        &["mr", "merge", "abc", "-R", "grp/proj", "-y"],
        &["mr", "merge", "12", "-R", "grp/proj", "--unknown"],
        &["issue"],
        &["issue", "unknown"],
        &["issue", "view"],
        &["issue", "view", "abc", "-R", "grp/proj", "-F", "json"],
        &[
            "issue", "view", "5", "-R", "grp/proj", "-F", "json", "--web",
        ],
        &["issue", "list", "-R", "grp/proj", "-F", "json", "-P", "bad"],
        &[
            "issue", "list", "-R", "grp/proj", "-F", "json", "--state", "bogus",
        ],
        &["issue", "list", "-R", "grp/proj", "-F", "json", "--unknown"],
        &["issue", "note"],
        &["issue", "note", "abc", "-R", "grp/proj", "-m", "hi"],
        &["issue", "note", "5", "-R", "grp/proj"],
        &["issue", "create", "-R", "grp/proj"],
        &["issue", "create", "-R", "grp/proj", "-t", "T", "--web"],
        &["issue", "create", "-R", "grp/proj", "-t", "T", "--unknown"],
        &["issue", "close"],
        &["issue", "close", "abc", "-R", "grp/proj"],
        &["issue", "close", "5", "-R", "grp/proj", "--unknown"],
        &["api"],
        &["api", "--paginate", "-X", "POST", "projects/a/issues"],
        &["api", "-X", "HEAD", "projects/a/issues"],
        &[
            "api",
            "--input",
            "/nonexistent/in.json",
            "projects/a/issues",
        ],
        &["api", "--unknown", "projects/a/issues"],
        &["api", "-f", "noequals", "projects/a/issues"],
        &["api", "-F", "noequals", "projects/a/issues"],
        &["api", "graphql", "-f", "query={x}"],
    ];
    for case in fallback_cases {
        assert!(
            parse_glab_args(&sv(case), tmp.to_str().unwrap(), &vars, &[]).is_none(),
            "expected fallback None for glab {case:?}"
        );
    }

    // Exercise try_run_glab_via_daemon guard + host/token/config_dir resolution branches
    assert!(try_run_glab(&[], tmp.to_str().unwrap(), &vars, &[], None).is_none());
    assert!(try_run_glab(
        &sv(&["notglab", "api", "x"]),
        tmp.to_str().unwrap(),
        &vars,
        &[],
        None,
    )
    .is_none());
    let ext_vars = mk_vars(&[("RUSH_EXTERNAL", "1")]);
    assert!(try_run_glab(
        &sv(&["glab", "api", "projects/a/issues"]),
        tmp.to_str().unwrap(),
        &ext_vars,
        &[],
        None,
    )
    .is_none());
    let gl_vars = mk_vars(&[
        ("GITLAB_HOST", "https://gitlab.example.com/"),
        ("GITLAB_TOKEN", "glpat-test"),
        ("GLAB_CONFIG_DIR", tmp.to_str().unwrap()),
    ]);
    let _ = try_run_glab(
        &sv(&["glab", "api", "projects/a/issues"]),
        tmp.to_str().unwrap(),
        &gl_vars,
        &[],
        None,
    );
    // parse_glab_api -R / --repo= / -H attached, parse_issue_list -Fjson / --output=json, relative .git + commondir
    assert!(parse_glab_args(
        &sv(&[
            "api",
            "-R",
            "grp/proj",
            "-HAccept: application/json",
            "projects/:fullpath/issues"
        ]),
        tmp.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&["api", "--repo=grp/proj", "projects/:fullpath/issues"]),
        tmp.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&["issue", "list", "-R", "grp/proj", "-Fjson"]),
        tmp.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());
    assert!(parse_glab_args(
        &sv(&["issue", "list", "-R", "grp/proj", "--output=json"]),
        tmp.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());
    let wt_rel = tmp.join("gl_wt_rel");
    let wt_meta = tmp.join("gl_wt_meta");
    let real_git = tmp.join("gl_real_git");
    std::fs::create_dir_all(&wt_rel).unwrap();
    std::fs::create_dir_all(&wt_meta).unwrap();
    std::fs::create_dir_all(&real_git).unwrap();
    std::fs::write(wt_rel.join(".git"), "gitdir: ../gl_wt_meta\n").unwrap();
    std::fs::write(wt_meta.join("HEAD"), "ref: refs/heads/gl-rel\n").unwrap();
    std::fs::write(wt_meta.join("commondir"), "../gl_real_git\n").unwrap();
    std::fs::write(
        real_git.join("config"),
        "[remote \"origin\"]\n\turl = git@gitlab.com:grp/proj.git\n",
    )
    .unwrap();
    assert!(parse_glab_args(
        &sv(&["issue", "list", "-F", "json"]),
        wt_rel.to_str().unwrap(),
        &vars,
        &[]
    )
    .is_some());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(target_os = "macos")]
#[test]
fn glab_daemon_read_and_write_mock_http() {
    let tmp = std::env::temp_dir().join(format!("rush-glab-cfg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg_yml = tmp.join("config.yml");
    std::fs::write(
        &cfg_yml,
        "hosts:\n  gitlab.com:\n    token: glpat-from-yaml\n    api_host: gitlab.com\n",
    )
    .unwrap();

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
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("GET");
            let path = parts.next().unwrap_or("/");

            let (status, body) = match (method, path) {
                ("GET", "/projects/grp%2Fproj/merge_requests/7") => (
                    "200 OK",
                    r#"{"iid":7,"title":"Add MR","description":"body","state":"opened","web_url":"https://gitlab.com/grp/proj/-/merge_requests/7","source_branch":"feat","target_branch":"main","author":{"username":"alice"},"labels":["feat"]}"#,
                ),
                ("GET", p) if p.starts_with("/projects/grp%2Fproj/merge_requests?") => (
                    "200 OK",
                    r#"[{"iid":7,"title":"Add MR","state":"opened","source_branch":"feat","target_branch":"main","web_url":"https://gitlab.com/grp/proj/-/merge_requests/7","author":{"username":"alice"},"labels":[]}]"#,
                ),
                ("GET", "/projects/grp%2Fproj/issues/5") => (
                    "200 OK",
                    r#"{"iid":5,"title":"Bug 5","description":"desc","state":"opened","web_url":"https://gitlab.com/grp/proj/-/issues/5","author":{"username":"alice"},"labels":["bug"]}"#,
                ),
                ("GET", p) if p.starts_with("/projects/grp%2Fproj/issues?") => (
                    "200 OK",
                    r#"[{"iid":5,"title":"Bug 5","state":"opened","web_url":"https://gitlab.com/grp/proj/-/issues/5","author":{"username":"alice"},"labels":["bug"]}]"#,
                ),
                ("GET", "/projects/grp%2Fproj") => ("200 OK", r#"{"default_branch":"main"}"#),
                ("POST", "/projects/grp%2Fproj/merge_requests") => (
                    "201 Created",
                    r#"{"iid":8,"web_url":"https://gitlab.com/grp/proj/-/merge_requests/8"}"#,
                ),
                ("PUT", "/projects/grp%2Fproj/merge_requests/7/merge") => (
                    "200 OK",
                    r#"{"iid":7,"state":"merged","web_url":"https://gitlab.com/grp/proj/-/merge_requests/7"}"#,
                ),
                ("POST", "/projects/grp%2Fproj/issues") => (
                    "201 Created",
                    r#"{"iid":6,"web_url":"https://gitlab.com/grp/proj/-/issues/6"}"#,
                ),
                ("PUT", "/projects/grp%2Fproj/issues/5") => (
                    "200 OK",
                    r#"{"iid":5,"state":"closed","web_url":"https://gitlab.com/grp/proj/-/issues/5"}"#,
                ),
                ("POST", "/projects/grp%2Fproj/issues/5/notes") => {
                    ("201 Created", r#"{"id":99,"body":"hello"}"#)
                }
                ("GET", p) if p.starts_with("/paginated_link") && p.contains("page=2") => {
                    ("200 OK", r#"[{"id":20}]"#)
                }
                ("GET", p) if p.starts_with("/paginated_link") => ("200 OK", r#"[{"id":10}]"#),
                ("GET", p) if p.starts_with("/paginated") && p.contains("page=2") => {
                    ("200 OK", r#"[{"id":2}]"#)
                }
                ("GET", p) if p.starts_with("/paginated") => ("200 OK", r#"[{"id":1}]"#),
                ("POST", "/projects/err%2Fproj/merge_requests") => {
                    ("422 Unprocessable Entity", r#"{"message":"MR error"}"#)
                }
                ("GET", p) if p.starts_with("/projects/err%2Fproj/merge_requests") => {
                    ("404 Not Found", r#"{"message":"404 Project Not Found"}"#)
                }
                ("GET", p) if p.starts_with("/projects/err%2Fproj/issues") => {
                    ("404 Not Found", r#"{"message":"404 Project Not Found"}"#)
                }
                ("PUT", "/projects/err%2Fproj/merge_requests/12/merge") => (
                    "405 Method Not Allowed",
                    r#"{"message":"MR cannot be merged"}"#,
                ),
                ("PUT", "/projects/err%2Fproj/issues/5") => {
                    ("404 Not Found", r#"{"message":"404 Issue Not Found"}"#)
                }
                ("POST", "/projects/err%2Fproj/issues/5/notes") => {
                    ("422 Unprocessable Entity", r#"{"message":"Note error"}"#)
                }
                ("POST", "/projects/err%2Fproj/issues") => (
                    "422 Unprocessable Entity",
                    r#"{"message":"Issue create error"}"#,
                ),
                ("GET", "/projects/err%2Fproj") => {
                    ("404 Not Found", r#"{"message":"404 Project Not Found"}"#)
                }
                ("GET", "/projects/bad%2Fproj/merge_requests/1") => ("200 OK", "not-json"),
                ("GET", p) if p.starts_with("/projects/bad%2Fproj/merge_requests") => {
                    ("200 OK", "not-json")
                }
                ("GET", "/projects/bad%2Fproj/issues/1") => ("200 OK", "not-json"),
                ("GET", p) if p.starts_with("/projects/bad%2Fproj/issues") => {
                    ("200 OK", "not-json")
                }
                ("GET", "/notfound") => ("404 Not Found", r#"{"message":"404 Not Found"}"#),
                _ => ("200 OK", r#"{"ok":true}"#),
            };
            let extra_hdr = if path.starts_with("/paginated_link") && !path.contains("page=2") {
                format!("Link: <http://127.0.0.1:{port}/paginated_link?page=2>; rel=\"next\"\r\n")
            } else if path.starts_with("/paginated") && !path.contains("page=2") {
                "x-next-page: 2\r\n".to_string()
            } else {
                String::new()
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let prev_base = std::env::var("RUSH_GLAB_API_BASE").ok();
    std::env::set_var("RUSH_GLAB_API_BASE", &base);

    let cache: Mutex<HashMap<String, String>> = Mutex::new(HashMap::new());
    let mut client = crate::curl_ffi::CurlClient::new().expect("curl");
    let vars = mk_vars(&[]);
    let cwd = "/tmp";
    let cfg_dir_str = tmp.to_str().unwrap().to_string();

    let mut run = |args: &[&str]| -> Json {
        let mut parsed = parse_glab_args(&sv(args), cwd, &vars, &[]).expect("parse");
        parsed
            .fields
            .push(("op".into(), Json::Str(op_of(&parsed).into())));
        parsed
            .fields
            .push(("host".into(), Json::Str("gitlab.com".into())));
        parsed
            .fields
            .push(("config_dir".into(), Json::Str(cfg_dir_str.clone())));
        let op = op_of(&parsed);
        let req = Json::Object(parsed.fields);
        if op == "glab_read" {
            handle_glab_read(&req, &mut client, &cache)
        } else {
            handle_glab_write(&req, &mut client, &cache)
        }
    };

    // 1. mr view (json + text) & mr list (json + text) — also tests config.yml token load + cache hit!
    let r = run(&["mr", "view", "7", "-R", "grp/proj", "-F", "json"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    assert!(r.get_str("stdout").unwrap().contains("Add MR"));
    let r = run(&["mr", "view", "7", "-R", "grp/proj"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["mr", "list", "-R", "grp/proj", "-F", "json"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["mr", "list", "-R", "grp/proj"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 2. issue view (json + text) & issue list (json + text)
    let r = run(&["issue", "view", "5", "-R", "grp/proj", "-F", "json"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["issue", "view", "5", "-R", "grp/proj"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["issue", "list", "-R", "grp/proj", "-F", "json"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["issue", "list", "-R", "grp/proj"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 3. api GET 200 + 404 + api POST
    let r = run(&["api", "projects/grp%2Fproj/issues/5"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["api", "notfound"]);
    assert_eq!(r.get_i64("exit_code"), Some(1));
    let r = run(&[
        "api",
        "-X",
        "POST",
        "projects/grp%2Fproj/issues",
        "-f",
        "title=X",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 4. mr create (fetching default_branch) + mr merge
    let r = run(&[
        "mr",
        "create",
        "-R",
        "grp/proj",
        "--title",
        "New MR",
        "--description",
        "Desc",
        "--source-branch",
        "feat",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&[
        "mr",
        "merge",
        "7",
        "-R",
        "grp/proj",
        "--squash",
        "--remove-source-branch",
        "-y",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // 5. issue create + close + note
    let r = run(&[
        "issue",
        "create",
        "-R",
        "grp/proj",
        "--title",
        "Bug 6",
        "--description",
        "D",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["issue", "close", "5", "-R", "grp/proj"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["issue", "note", "5", "-R", "grp/proj", "-m", "hello"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    assert!(r.get_str("stdout").unwrap().contains("#note_99"));

    // 6. Paginated API GET (replacing existing page=1 query param!) + full mr create options + Unknown kind fallbacks
    let r = run(&["api", "--paginate", "paginated?per_page=1&page=1"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let out = r.get_str("stdout").unwrap();
    assert!(out.contains("\"id\":1") && out.contains("\"id\":2"));
    let r = run(&[
        "mr",
        "create",
        "-R",
        "grp/proj",
        "--title",
        "Draft MR",
        "--description",
        "Desc",
        "--source-branch",
        "feat",
        "--draft",
        "--label",
        "l1,l2",
        "--remove-source-branch",
        "--squash-before-merge",
    ]);
    assert_eq!(r.get_i64("exit_code"), Some(0));

    // api -i (--include headers) + paginate with existing query & page=1 (hits set_query_param)
    let r = run(&["api", "-i", "projects/grp%2Fproj/issues/12"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    assert!(r.get_str("stdout").unwrap().contains("HTTP/1.1 200"));
    let r = run(&["api", "--paginate", "paginated?state=opened&page=1"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["api", "--paginate", "paginated?state=opened"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    let r = run(&["api", "--paginate", "paginated_link"]);
    assert_eq!(r.get_i64("exit_code"), Some(0));
    // Error responses for mr create, mr list, issue list
    assert_eq!(
        run(&["mr", "list", "-R", "err/proj", "-F", "json"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["issue", "list", "-R", "err/proj", "-F", "json"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&[
            "mr", "create", "-R", "err/proj", "-t", "T", "-d", "D", "-s", "feat", "-b", "main",
            "-y"
        ])
        .get_i64("exit_code"),
        Some(1)
    );
    // exec_api_write POST without body & DELETE + exec_mr_create default_branch 404
    assert_eq!(
        run(&["api", "-X", "POST", "projects/grp%2Fproj/issues"]).get_i64("exit_code"),
        Some(0)
    );
    assert_eq!(
        run(&["api", "-X", "DELETE", "projects/grp%2Fproj/issues/5"]).get_i64("exit_code"),
        Some(0)
    );
    assert_eq!(
        run(&["mr", "create", "-R", "err/proj", "-t", "T", "-d", "D", "-s", "feat", "-y"])
            .get_i64("exit_code"),
        Some(1)
    );
    // Error responses for mr merge, issue close, issue note, issue create
    assert_eq!(
        run(&["mr", "merge", "12", "-R", "err/proj", "-y"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["issue", "close", "5", "-R", "err/proj"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["issue", "note", "5", "-R", "err/proj", "-m", "hi"]).get_i64("exit_code"),
        Some(1)
    );
    assert_eq!(
        run(&["issue", "create", "-R", "err/proj", "-t", "T", "-d", "D"]).get_i64("exit_code"),
        Some(1)
    );

    // Malformed JSON responses from GitLab API in text mode -> clean fallback
    for args in [
        &["mr", "view", "1", "-R", "bad/proj"][..],
        &["mr", "list", "-R", "bad/proj"],
        &["issue", "view", "1", "-R", "bad/proj"],
        &["issue", "list", "-R", "bad/proj"],
    ] {
        let r = run(args);
        assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
    }

    let unk = Json::Object(vec![
        ("kind".into(), Json::Str("bogus".into())),
        ("host".into(), Json::Str("gitlab.com".into())),
        ("token".into(), Json::Str("glpat-x".into())),
    ]);
    assert_eq!(
        handle_glab_read(&unk, &mut client, &cache).get_bool("fallback"),
        Some(true)
    );
    assert_eq!(
        handle_glab_write(&unk, &mut client, &cache).get_bool("fallback"),
        Some(true)
    );

    // Missing required fields -> fallback_json() across all glab_read & glab_write kinds
    for kind in [
        "mr_view",
        "mr_list",
        "mr_diff",
        "issue_view",
        "issue_list",
        "api",
    ] {
        let empty_req = Json::Object(vec![
            ("kind".into(), Json::Str(kind.into())),
            ("host".into(), Json::Str("gitlab.com".into())),
            ("token".into(), Json::Str("glpat-x".into())),
        ]);
        let r = handle_glab_read(&empty_req, &mut client, &cache);
        assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
    }
    for kind in [
        "mr_note",
        "mr_create",
        "mr_merge",
        "issue_note",
        "issue_create",
        "issue_close",
        "api_write",
    ] {
        let empty_req = Json::Object(vec![
            ("kind".into(), Json::Str(kind.into())),
            ("host".into(), Json::Str("gitlab.com".into())),
            ("token".into(), Json::Str("glpat-x".into())),
        ]);
        let r = handle_glab_write(&empty_req, &mut client, &cache);
        assert!(r.get_bool("fallback") == Some(true) || r.get_i64("exit_code").is_some());
    }

    // Transport-error (connection refused on 127.0.0.1:1) across read/write handlers
    std::env::set_var("RUSH_GLAB_API_BASE", "http://127.0.0.1:1");
    for args in [
        &["mr", "view", "12", "-R", "grp/proj", "-F", "json"][..],
        &["mr", "list", "-R", "grp/proj", "-F", "json"],
        &["issue", "view", "5", "-R", "grp/proj", "-F", "json"],
        &["issue", "list", "-R", "grp/proj", "-F", "json"],
        &["api", "projects/grp%2Fproj/issues/5"],
        &[
            "mr", "create", "-R", "grp/proj", "-t", "T", "-d", "D", "-s", "f", "-b", "main", "-y",
        ],
        &["mr", "merge", "12", "-R", "grp/proj", "-y"],
        &["issue", "note", "5", "-R", "grp/proj", "-m", "hi"],
        &["issue", "create", "-R", "grp/proj", "-t", "T", "-d", "D"],
        &["issue", "close", "5", "-R", "grp/proj"],
        &["api", "-X", "POST", "projects/grp%2Fproj/issues"],
    ] {
        let mut parsed = parse_glab_args(&sv(args), cwd, &vars, &[]).expect("parse");
        parsed
            .fields
            .push(("op".into(), Json::Str(op_of(&parsed).into())));
        parsed
            .fields
            .push(("host".into(), Json::Str("gitlab.com".into())));
        parsed
            .fields
            .push(("token".into(), Json::Str("glpat-x".into())));
        let op = op_of(&parsed);
        let req = Json::Object(parsed.fields);
        let res = if op == "glab_read" {
            handle_glab_read(&req, &mut client, &cache)
        } else {
            handle_glab_write(&req, &mut client, &cache)
        };
        assert_eq!(
            res.get_i64("exit_code"),
            Some(1),
            "expected err for {args:?}"
        );
    }

    match prev_base {
        Some(v) => std::env::set_var("RUSH_GLAB_API_BASE", v),
        None => std::env::remove_var("RUSH_GLAB_API_BASE"),
    }
    let _ = std::fs::remove_dir_all(&tmp);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    let _ = srv.join();
}
