//! #125 的共用基礎，從外部看得到的行為：找原版、用戶端行程執行、參數寫法、
//! 不載入互動元件。只用假程式、假 token 和本機伺服器。

mod common;

#[cfg(target_os = "macos")]
use common::daemon::DaemonGuard;
use common::mock::{MockServer, RecordedReq, Reply};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const SYSTEM: &str = "/usr/bin:/bin";

/// `(指令, 是否寫入)`
const CALLS: &[(&str, bool)] = &[
    ("gh api repos/acme/demo", false),
    ("gh issue comment 1 -R acme/demo -b hello", true),
    ("glab api projects/1", false),
    ("glab issue note 1 -R acme/demo -m hello", true),
];

struct Rig {
    dir: PathBuf,
    server: MockServer,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Rig {
    /// `hang_up`：伺服器收到請求後不回應就關閉連線。
    fn new(hang_up: bool) -> Option<Rig> {
        Self::with_reply(move |req: &RecordedReq| {
            if req.path.starts_with("/repos/acme/demo/pulls?") {
                return Reply::new(
                    "200 OK",
                    r#"[{"number":1,"head":{"ref":"other"}},{"number":2,"head":{"ref":"feat/x"}}]"#,
                );
            }
            let mut reply = Reply::new(
                "201 Created",
                r#"{"id":1,"iid":1,"number":1,"title":"from-the-server","html_url":"https://example.invalid/from-the-server","web_url":"https://example.invalid/from-the-server","body":"from-the-server"}"#,
            );
            reply.hang_up = hang_up;
            reply
        })
    }

    fn with_reply(handler: impl Fn(&RecordedReq) -> Reply + Send + Sync + 'static) -> Option<Rig> {
        let mut template = b"/tmp/rfb-XXXXXX\0".to_vec();
        assert!(!unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) }.is_null());
        template.pop();
        let dir = PathBuf::from(OsString::from_vec(template));
        for sub in [
            "home",
            "xdg",
            "tmp",
            "trash",
            "link",
            "shims",
            "stub",
            "no-daemon",
        ] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for name in ["gh", "glab"] {
            // `link`: the program is rush itself. `shims`: a wrapper of rush.
            symlink(common::RUSH, dir.join("link").join(name)).unwrap();
            write_exec(&dir.join("shims").join(name), "#!/bin/sh\necho shim\n");
            write_exec(
                &dir.join("stub").join(name),
                &format!(
                    "#!/bin/sh\ncase \"$1 $2\" in 'auth token') echo stub-token; exit 0;; esac\necho original-{name} \"$@\"\n"
                ),
            );
        }
        let server = MockServer::start(handler)?;
        Some(Rig { dir, server })
    }

    fn sub(&self, name: &str) -> String {
        self.dir.join(name).display().to_string()
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("HOME", self.sub("home")),
            ("XDG_CONFIG_HOME", self.sub("xdg")),
            ("TMPDIR", self.sub("tmp")),
            ("RUSH_TRASH_DIR", self.sub("trash")),
            ("GH_CONFIG_DIR", self.sub("home/gh")),
            ("GLAB_CONFIG_DIR", self.sub("home/glab")),
            ("RUSH_GH_API_BASE", self.server.base_url.clone()),
            (
                "RUSH_GLAB_API_BASE",
                format!("{}/api/v4", self.server.base_url),
            ),
            ("RUSH_DAEMON_DIR", self.sub("no-daemon")),
            ("RUSH_SHIM_DIR", self.sub("shims")),
        ]
    }

    /// `rush -c script` with tokens; `env` adds to or replaces the defaults.
    fn run(&self, path: &str, script: &str, env: &[(&str, &str)]) -> Output {
        let mut cmd = common::command(common::RUSH);
        common::isolated(&mut cmd);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0");
        cmd.args(["-c", script])
            .current_dir(&self.dir)
            .env("PATH", path)
            .env("GH_TOKEN", "fake-token-not-real")
            .env("GITLAB_TOKEN", "fake-token-not-real")
            .stdin(Stdio::null());
        for (k, v) in self.env() {
            cmd.env(k, v);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().expect("run rush")
    }

    /// `link` and the shims come before the system directories.
    fn rush_first(&self) -> String {
        format!("{}:{}:{SYSTEM}", self.sub("link"), self.sub("shims"))
    }

    fn sent(&self) -> Vec<RecordedReq> {
        self.server.take_recorded()
    }
}

fn text(out: &Output) -> (Option<i32>, String, String) {
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn the_original_is_looked_up_past_rush_and_its_shims() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    let path = format!("{}:{}", rig.rush_first(), rig.sub("stub"));
    for name in ["gh", "glab"] {
        // Not a form that rush answers, so the original runs.
        for script in [
            format!("{name} version"),
            format!("x=$({name} version); echo $x"),
        ] {
            let out = rig.run(&path, &script, &[]);
            let (status, stdout, stderr) = text(&out);
            assert_eq!(
                (status, stdout.as_str()),
                (Some(0), format!("original-{name} version\n").as_str()),
                "{script}: {stderr}"
            );
        }
        let out = rig.run(&path, &format!("{name} version | cat"), &[]);
        assert_eq!(text(&out).1, format!("original-{name} version\n"));
    }
    assert!(rig.sent().is_empty());
}

#[test]
fn without_an_original_rush_does_not_call_itself() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    for name in ["gh", "glab"] {
        let out = rig.run(&rig.rush_first(), &format!("{name} version"), &[]);
        let (status, stdout, stderr) = text(&out);
        assert_eq!((status, stdout.as_str()), (Some(127), ""), "{stderr}");
        assert!(stderr.contains("command not found"), "{stderr}");
    }
    assert!(rig.sent().is_empty());
}

#[test]
fn asking_for_the_original_says_when_there_is_none() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    for (script, _) in CALLS {
        let out = rig.run(&rig.rush_first(), script, &[("RUSH_EXTERNAL", "1")]);
        let (status, _, stderr) = text(&out);
        assert_eq!(status, Some(127), "{script}: {stderr}");
        assert!(stderr.contains("RUSH_EXTERNAL=1"), "{script}: {stderr}");
    }
    assert!(rig.sent().is_empty());
}

/// macOS: the client can load `libcurl` itself.
#[cfg(target_os = "macos")]
#[test]
fn without_daemon_and_original_the_client_sends() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    for (script, write) in CALLS {
        let out = rig.run(&rig.rush_first(), script, &[]);
        let (status, stdout, stderr) = text(&out);
        assert_eq!(status, Some(0), "{script}: {stderr}");
        assert!(stdout.contains("from-the-server"), "{script}: {stdout}");
        let sent = rig.sent();
        let writes = sent.iter().filter(|r| r.method != "GET").count();
        assert_eq!(writes, usize::from(*write), "{script}: {sent:?}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_write_from_the_client_is_sent_once() {
    let Some(rig) = Rig::new(true) else {
        return common::skipped("no loopback");
    };
    for (script, write) in CALLS.iter().filter(|(_, write)| *write) {
        let out = rig.run(&rig.rush_first(), script, &[]);
        let (status, _, stderr) = text(&out);
        assert_eq!(status, Some(1), "{script}: {stderr}");
        assert!(
            stderr.contains("the write may already have happened"),
            "{script}: {stderr}"
        );
        assert_eq!(rig.sent().len(), 1, "{script} {write}");
    }
}

#[test]
fn with_an_original_and_no_daemon_the_original_answers() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    let stub = rig.sub("stub");
    let path = format!("{stub}:{SYSTEM}");
    for (script, _) in CALLS {
        // The stub counts as an original that rush may stand in for.
        let out = rig.run(&path, script, &[("RUSH_TEST_NATIVE_STUB_DIR", &stub)]);
        let (status, stdout, stderr) = text(&out);
        assert_eq!(status, Some(0), "{script}: {stderr}");
        assert!(stdout.starts_with("original-"), "{script}: {stdout}");
    }
    assert!(rig.sent().is_empty());
}

/// The daemon asks the caller's original for the stored login, not a `gh` of its own
/// `PATH` and not rush.
#[cfg(target_os = "macos")]
#[test]
fn the_daemon_uses_the_callers_original_for_the_login() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    let base = rig.server.base_url.clone();
    let stub = rig.sub("stub");
    let daemon = DaemonGuard::start_forge(
        &rig.dir.join("d"),
        &[
            ("RUSH_GH_API_BASE", &base),
            ("PATH", SYSTEM),
            ("RUSH_TEST_NATIVE_STUB_DIR", &stub),
        ],
    );
    let path = format!("{}:{stub}:{SYSTEM}", rig.sub("link"));
    let daemon_dir = daemon.dir.display().to_string();
    let out = rig.run(
        &path,
        "gh api repos/acme/demo",
        &[
            ("GH_TOKEN", ""),
            ("RUSH_DAEMON_DIR", &daemon_dir),
            ("RUSH_TEST_NATIVE_STUB_DIR", &stub),
        ],
    );
    let (status, _, stderr) = text(&out);
    assert_eq!(status, Some(0), "{stderr}");
    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer stub-token"),
        "{sent:?}"
    );
}

/// pflag forms that the hand-written parsers did not take.
#[cfg(target_os = "macos")]
#[test]
fn every_flag_form_of_the_original_is_native() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    for script in [
        "gh issue view 1 -Racme/demo --json title",
        "gh issue view 1 -R=acme/demo --json=title",
        "gh pr view -Racme/demo 1 --json title",
        "gh issue comment 1 -Racme/demo -bhello",
        "gh issue close 1 -R acme/demo --reason=completed -- ",
        "gh api -iXPOST repos/acme/demo/issues -ftitle=x",
        "glab issue note 1 -Racme/demo -mhello",
    ] {
        let out = rig.run(&rig.rush_first(), script, &[]);
        let (status, _, stderr) = text(&out);
        assert_eq!(status, Some(0), "{script}: {stderr}");
        assert!(!rig.sent().is_empty(), "{script}: nothing sent");
    }
}

/// An unknown or conflicting flag sends nothing: the original answers it.
#[test]
fn a_form_outside_the_table_sends_nothing() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    let path = format!("{}:{}", rig.rush_first(), rig.sub("stub"));
    let stub = rig.sub("stub");
    for script in [
        "gh issue view 1 -R acme/demo --json title --nope",
        "gh issue view 1 -R acme/demo --json title --help",
        "gh issue view 1 -R acme/demo --json title -t x",
        "gh pr merge 1 -R acme/demo --merge --squash",
        "glab mr view 1 -R acme/demo --nope",
    ] {
        let out = rig.run(&path, script, &[("RUSH_TEST_NATIVE_STUB_DIR", &stub)]);
        assert!(text(&out).1.starts_with("original-"), "{script}");
    }
    assert!(rig.sent().is_empty());
}

/// The paths of `gh` and `glab` reach no part of the interactive shell.
#[test]
fn the_forge_code_does_not_use_interactive_modules() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    for dir in ["forge", "gh", "glab"] {
        for entry in std::fs::read_dir(src.join(dir)).unwrap() {
            files.push(entry.unwrap().path());
        }
    }
    assert!(files.len() >= 20, "{files:?}");
    for file in files {
        let code = std::fs::read_to_string(&file).unwrap();
        for module in ["editor", "interactive", "complete", "history"] {
            assert!(
                !code.contains(&format!("crate::{module}")),
                "{} uses crate::{module}",
                file.display()
            );
        }
    }
}

/// A non-interactive run writes no control sequence, whatever the terminal settings say.
#[cfg(target_os = "macos")]
#[test]
fn the_agent_path_writes_no_control_sequences() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    let daemon = DaemonGuard::start_forge(
        &rig.dir.join("d"),
        &[("RUSH_GH_API_BASE", &rig.server.base_url.clone())],
    );
    let dir = daemon.dir.display().to_string();
    let out = rig.run(
        SYSTEM,
        "gh issue view 1 -R acme/demo --json title",
        &[("RUSH_DAEMON_DIR", &dir), ("RUSH_UI", "compact")],
    );
    let (status, stdout, stderr) = text(&out);
    assert_eq!(status, Some(0), "{stderr}");
    assert!(!format!("{stdout}{stderr}").contains('\x1b'), "{stdout:?}");
}

/// GitHub ignores a `head` filter without an owner, so `rush` filters by the branch name,
/// as `gh` does.
#[cfg(target_os = "macos")]
#[test]
fn a_head_filter_lists_only_that_branch() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    // An empty name is no filter.
    let out = rig.run(
        &rig.rush_first(),
        "gh pr list -R acme/demo --json number --head=",
        &[],
    );
    assert_eq!(text(&out).1, "[{\"number\":1},{\"number\":2}]\n", "{out:?}");
    for head in ["--head=feat/x", "-Hfeat/x", "--head feat/x"] {
        let out = rig.run(
            &rig.rush_first(),
            &format!("gh pr list -R acme/demo --json number {head}"),
            &[],
        );
        let (status, stdout, stderr) = text(&out);
        assert_eq!(
            (status, stdout.as_str()),
            (Some(0), "[{\"number\":2}]\n"),
            "{head}: {stderr}"
        );
    }
}

/// Forms that `rush` would answer differently go to the original. Without one, a form
/// that `rush` took itself would send a request here.
#[test]
fn forms_that_need_the_original_send_nothing() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    std::fs::create_dir_all(rig.dir.join(".git")).unwrap();
    std::fs::write(
        rig.dir.join(".git/config"),
        "[remote \"origin\"]\n\turl = https://github.com/acme/demo.git\n",
    )
    .unwrap();
    for script in [
        // Without `--repo` `gh` also deletes the local branch; `GH_REPO` does not count.
        "gh pr merge 1 -sd",
        "gh pr merge 1 --squash --delete-branch",
        "GH_REPO=acme/demo gh pr merge 1 -sd",
        "gh issue list -R acme/demo --json number --assignee=@me",
        "gh issue list -R acme/demo --json number -a @me",
    ] {
        let out = rig.run(&rig.rush_first(), script, &[]);
        assert_eq!(out.status.code(), Some(127), "{script}: {out:?}");
        assert!(rig.sent().is_empty(), "{script}");
    }
}

/// The client loads `libcurl` in a forked part of the shell too.
#[cfg(target_os = "macos")]
#[test]
fn the_client_sends_from_a_substitution_and_a_pipeline() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    for script in [
        "x=$(gh api repos/acme/demo); echo \"$x\"",
        "gh api repos/acme/demo | cat",
        "true | gh api repos/acme/demo",
    ] {
        let out = rig.run(&rig.rush_first(), script, &[]);
        let (status, stdout, stderr) = text(&out);
        assert_eq!(status, Some(0), "{script}: {stderr}");
        assert!(stdout.contains("from-the-server"), "{script}: {stdout}");
        assert_eq!(rig.sent().len(), 1, "{script}");
    }
}

/// Both execution locations use the caller's effective environment.
#[cfg(target_os = "macos")]
#[test]
fn the_forge_login_uses_the_effective_caller_environment() {
    for daemon_mode in [false, true] {
        let Some(rig) = Rig::new(false) else {
            return common::skipped("no loopback");
        };
        let base = rig.server.base_url.clone();
        let glab_base = format!("{base}/api/v4");
        let daemon = daemon_mode.then(|| {
            DaemonGuard::start_forge(
                &rig.dir.join("d"),
                &[
                    ("PATH", SYSTEM),
                    ("RUSH_GH_API_BASE", &base),
                    ("RUSH_GLAB_API_BASE", &glab_base),
                ],
            )
        });
        let dir = daemon
            .as_ref()
            .map_or_else(|| rig.sub("no-daemon"), |d| d.dir.display().to_string());
        for (primary, secondary, read, write, header, prefix) in [
            (
                "GH_TOKEN",
                "GITHUB_TOKEN",
                CALLS[0].0,
                CALLS[1].0,
                "authorization",
                "Bearer ",
            ),
            (
                "GITLAB_TOKEN",
                "GLAB_TOKEN",
                CALLS[2].0,
                CALLS[3].0,
                "private-token",
                "",
            ),
        ] {
            let env = [
                ("RUSH_DAEMON_DIR", dir.as_str()),
                (secondary, "secondary-fake"),
            ];
            for call in [read, write] {
                let script = format!("unset {primary}; {call}");
                let out = rig.run(&rig.rush_first(), &script, &env);
                assert_eq!(out.status.code(), Some(0), "{script}: {out:?}");
                let sent = rig.sent();
                assert_eq!(sent.len(), 1, "{script}: {sent:?}");
                let expected = format!("{prefix}secondary-fake");
                assert_eq!(sent[0].header(header), Some(expected.as_str()));
            }

            let script = format!("{primary}=temporary-fake {read}; {read}");
            let out = rig.run(&rig.rush_first(), &script, &env);
            assert_eq!(out.status.code(), Some(0), "{script}: {out:?}");
            let sent = rig.sent();
            assert_eq!(sent.len(), 2, "{script}: {sent:?}");
            let temporary = format!("{prefix}temporary-fake");
            let inherited = format!("{prefix}fake-token-not-real");
            assert_eq!(sent[0].header(header), Some(temporary.as_str()));
            assert_eq!(sent[1].header(header), Some(inherited.as_str()));
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn the_forge_config_uses_the_effective_caller_environment() {
    for daemon_mode in [false, true] {
        let Some(rig) = Rig::new(false) else {
            return common::skipped("no loopback");
        };
        for (dir, token) in [
            ("home/glab", "configured-fake"),
            ("home/.config/glab-cli", "home-fake"),
        ] {
            std::fs::create_dir_all(rig.dir.join(dir)).unwrap();
            std::fs::write(
                rig.dir.join(dir).join("config.yml"),
                format!("hosts:\n  gitlab.com:\n    token: {token}\n"),
            )
            .unwrap();
        }
        let base = format!("{}/api/v4", rig.server.base_url);
        let daemon = daemon_mode.then(|| {
            DaemonGuard::start_forge(
                &rig.dir.join("d"),
                &[("PATH", SYSTEM), ("RUSH_GLAB_API_BASE", &base)],
            )
        });
        let dir = daemon
            .as_ref()
            .map_or_else(|| rig.sub("no-daemon"), |d| d.dir.display().to_string());
        let out = rig.run(
            &rig.rush_first(),
            "unset GLAB_CONFIG_DIR XDG_CONFIG_HOME; glab api projects/1",
            &[
                ("RUSH_DAEMON_DIR", dir.as_str()),
                ("GITLAB_TOKEN", ""),
                ("GLAB_TOKEN", ""),
            ],
        );
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let sent = rig.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].header("private-token"), Some("home-fake"));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_substitution_uses_the_path_of_its_command() {
    let Some(rig) = Rig::new(false) else {
        return common::skipped("no loopback");
    };
    let outer = format!("{}:{SYSTEM}", rig.sub("stub"));
    for (call, _) in [CALLS[0], CALLS[2]] {
        let script = format!("x=$(PATH={} {call}); echo \"$x\"", rig.rush_first());
        let out = rig.run(&outer, &script, &[]);
        let (status, stdout, stderr) = text(&out);
        assert_eq!(status, Some(0), "{script}: {stderr}");
        assert!(stdout.contains("from-the-server"), "{script}: {stdout}");
        assert_eq!(rig.sent().len(), 1, "{script}");
    }
}

#[cfg(target_os = "macos")]
const PAGINATE: &[(&str, &str)] = &[
    ("gh api --paginate repos/acme/demo", "authorization"),
    ("glab api --paginate projects/1", "private-token"),
];

#[cfg(target_os = "macos")]
fn read_daemon(rig: &Rig, base: &str) -> DaemonGuard {
    let glab_base = format!("{base}/api/v4");
    DaemonGuard::start_forge(
        &rig.dir.join("d"),
        &[
            ("PATH", SYSTEM),
            ("HOME", &rig.sub("home")),
            ("TMPDIR", &rig.sub("tmp")),
            ("XDG_CONFIG_HOME", &rig.sub("xdg")),
            ("RUSH_GH_API_BASE", base),
            ("RUSH_GLAB_API_BASE", &glab_base),
            ("RUSH_TEST_NATIVE_STUB_DIR", &rig.sub("stub")),
        ],
    )
}

#[cfg(target_os = "macos")]
fn page_reply(req: &RecordedReq, page: usize) -> Reply {
    let path = req.path.split('?').next().unwrap();
    let url = format!("http://{}{path}?page={page}", req.header("host").unwrap());
    let mut reply = Reply::new("200 OK", "first-page");
    reply
        .headers
        .push(("Link".into(), format!("<{url}>; rel=\"next\"")));
    reply
}

/// A partial read never starts over in the client when there is no original.
#[cfg(target_os = "macos")]
#[test]
fn a_cross_origin_next_page_is_not_read_twice() {
    let Some(other) = MockServer::start(|_| Reply::new("200 OK", "foreign")) else {
        return common::skipped("no loopback");
    };
    let next = format!("{}/next", other.base_url);
    let Some(rig) = Rig::with_reply(move |_| {
        let mut reply = Reply::new("200 OK", "first-page");
        reply
            .headers
            .push(("Link".into(), format!("<{next}>; rel=\"next\"")));
        reply
    }) else {
        return common::skipped("no loopback");
    };
    let daemon = read_daemon(&rig, &rig.server.base_url);
    let dir = daemon.dir.display().to_string();
    for (command, header) in PAGINATE {
        for daemon_present in [false, true] {
            let daemon_dir = if daemon_present {
                dir.clone()
            } else {
                rig.sub("no-daemon")
            };
            for original_present in [false, true] {
                let stub = rig.sub("stub");
                let path = if original_present {
                    format!("{stub}:{SYSTEM}")
                } else {
                    rig.rush_first()
                };
                let out = rig.run(
                    &path,
                    command,
                    &[
                        ("RUSH_DAEMON_DIR", &daemon_dir),
                        ("RUSH_TEST_NATIVE_STUB_DIR", &stub),
                    ],
                );
                let (status, stdout, stderr) = text(&out);
                if original_present {
                    assert_eq!(status, Some(0), "{command}: {stderr}");
                    assert_eq!(stdout, format!("original-{command}\n"));
                } else {
                    assert_eq!(
                        (status, stdout.as_str()),
                        (Some(127), ""),
                        "{command}: {stderr}"
                    );
                    assert!(stderr.contains("command not found"), "{command}: {stderr}");
                }
                let sent = rig.sent();
                assert_eq!(
                    sent.len(),
                    usize::from(daemon_present || !original_present),
                    "{command}, daemon={daemon_present}, original={original_present}: {sent:?}"
                );
                for req in sent {
                    assert_eq!(req.method, "GET");
                    assert!(req.header(header).unwrap().contains("fake-token-not-real"));
                }
                assert!(
                    other.take_recorded().is_empty(),
                    "{command}: crossed API origin"
                );
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn the_page_limit_does_not_start_a_second_native_read() {
    let Some(rig) = Rig::with_reply(|req| {
        let page = req
            .path
            .split_once("?page=")
            .map_or(1, |(_, n)| n.parse::<usize>().unwrap());
        page_reply(req, page + 1)
    }) else {
        return common::skipped("no loopback");
    };
    let daemon = read_daemon(&rig, &rig.server.base_url);
    let dir = daemon.dir.display().to_string();
    for (command, _) in PAGINATE {
        for daemon_present in [false, true] {
            let daemon_dir = if daemon_present {
                dir.clone()
            } else {
                rig.sub("no-daemon")
            };
            let out = rig.run(
                &rig.rush_first(),
                command,
                &[("RUSH_DAEMON_DIR", &daemon_dir)],
            );
            let (status, stdout, stderr) = text(&out);
            assert_eq!(
                (status, stdout.as_str()),
                (Some(127), ""),
                "{command}: {stderr}"
            );
            let sent = rig.sent();
            assert_eq!(
                sent.len(),
                50,
                "{command}, daemon={daemon_present}: read more than once"
            );
            for (index, req) in sent.iter().enumerate() {
                if index > 0 {
                    assert!(
                        req.path.ends_with(&format!("?page={}", index + 1)),
                        "{req:?}"
                    );
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn completed_pages_and_second_page_failures_keep_their_result() {
    for failure in [None, Some("429"), Some("disconnect")] {
        let Some(rig) = Rig::with_reply(move |req| {
            if !req.path.ends_with("?page=2") {
                return page_reply(req, 2);
            }
            match failure {
                None => Reply::new("200 OK", "second-page"),
                Some("429") => Reply::new("429 Too Many Requests", r#"{"message":"rate limited"}"#),
                Some(_) => {
                    let mut reply = Reply::new("200 OK", "second-page");
                    reply.hang_up = true;
                    reply
                }
            }
        }) else {
            return common::skipped("no loopback");
        };
        let daemon = read_daemon(&rig, &rig.server.base_url);
        let dir = daemon.dir.display().to_string();
        for (command, _) in PAGINATE {
            for daemon_present in [false, true] {
                let daemon_dir = if daemon_present {
                    dir.clone()
                } else {
                    rig.sub("no-daemon")
                };
                let out = rig.run(
                    &rig.rush_first(),
                    command,
                    &[("RUSH_DAEMON_DIR", &daemon_dir)],
                );
                let (status, stdout, stderr) = text(&out);
                if failure.is_none() {
                    assert_eq!(status, Some(0), "{command}: {stderr}");
                    assert!(stdout.contains("first-page") && stdout.contains("second-page"));
                    assert!(stderr.is_empty());
                } else {
                    assert_eq!(
                        (status, stdout.as_str()),
                        (Some(1), ""),
                        "{command}: {stderr}"
                    );
                    assert!(!stderr.is_empty());
                    if failure == Some("429") {
                        assert!(stderr.contains("HTTP 429"), "{stderr}");
                    }
                }
                assert_eq!(
                    rig.sent().len(),
                    2,
                    "{command}, daemon={daemon_present}, failure={failure:?}"
                );
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn jq_pages(pages: &[(&str, &str)]) -> Rig {
    let pages: Vec<_> = pages
        .iter()
        .map(|(status, body)| (status.to_string(), body.to_string()))
        .collect();
    Rig::with_reply(move |req| {
        let page = req
            .path
            .split_once("?page=")
            .map_or(1, |(_, n)| n.parse::<usize>().unwrap());
        let (status, body) = &pages[page - 1];
        let mut reply = Reply::new(status, body);
        if page < pages.len() {
            reply.headers = page_reply(req, page + 1).headers;
        }
        reply
    })
    .expect("isolated HTTP endpoint")
}

/// The daemon and client have different endpoints. A repeated read must not
/// accidentally satisfy the request count.
#[cfg(target_os = "macos")]
fn check_api_jq(rig: &Rig, command: &str, status: i32, stdout: &str, paths: &[&str]) {
    let client = MockServer::start(|_| Reply::new("200 OK", "unexpected-client-read"))
        .expect("isolated client endpoint");
    let daemon = read_daemon(rig, &rig.server.base_url);
    let stub = rig.sub("stub");
    let mut observations = Vec::new();
    for (daemon_present, original_present) in [(false, false), (true, false), (true, true)] {
        let dir = if daemon_present {
            daemon.dir.display().to_string()
        } else {
            rig.sub("no-daemon")
        };
        let base = if daemon_present {
            &client.base_url
        } else {
            &rig.server.base_url
        };
        let path = if original_present {
            format!("{stub}:{SYSTEM}")
        } else {
            rig.rush_first()
        };
        let out = rig.run(
            &path,
            command,
            &[
                ("RUSH_DAEMON_DIR", &dir),
                ("RUSH_GH_API_BASE", base),
                ("RUSH_TEST_NATIVE_STUB_DIR", &stub),
            ],
        );
        assert!(
            client.take_recorded().is_empty(),
            "the daemon's read ran again in the client"
        );
        observations.push((daemon_present, original_present, text(&out), rig.sent()));
    }
    for (daemon, original, (code, output, stderr), sent) in &observations {
        let context = format!("{command}, daemon={daemon}, original={original}: {observations:?}");
        assert_eq!(
            (*code, output.as_str()),
            (Some(status), stdout),
            "{context}"
        );
        assert_eq!(stderr.is_empty(), status == 0, "{context}");
        assert_eq!(
            sent.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            paths,
            "{context}"
        );
        assert!(
            sent.iter().all(
                |r| r.method == (if r.path == "/graphql" { "POST" } else { "GET" })
                    && r.header("authorization") == Some("Bearer fake-token-not-real")
            ),
            "{context}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_uses_the_original_wire_escape_before_evaluation() {
    for (body, expected) in [
        (r#""A\u001bB""#, "A^[B\n"),
        (r#""A\u001BB""#, "A^[B\n"),
        (r#""A\\u001bB""#, "A\\^[B\n"),
        (r#""A\\\\u001bB""#, "A\\\\^[B\n"),
        (r#""A\\u001cB""#, "A\\^\\B\n"),
        (r#""A\u005cu001bB""#, "A\\u001bB\n"),
        (r#""A\\\u0075001bB""#, "A\\u001bB\n"),
        (r#""A\u005c\u0075001bB""#, "A\\u001bB\n"),
        (r#""A\\U001bB""#, "A\\U001bB\n"),
        (r#""A\u001bFB""#, "A^[FB\n"),
        (
            r#""A\u0008\u000c\u0009\u000a\u000b\u000dB""#,
            "A^H^L\t\n\x0b\rB\n",
        ),
        (r#""A\b\f\t\n\rB""#, "A\x08\x0c\t\n\rB\n"),
        (r#""A\u0080\u009b\u009fB""#, "A^@^[^_B\n"),
        ("\"A\u{80}\u{9b}\u{9f}B\"", "A^@^[^_B\n"),
        (r#""A\u007f\ufeff\ud800B""#, "A\u{7f}\u{feff}\u{fffd}B\n"),
    ] {
        let rig = jq_pages(&[("200 OK", body)]);
        check_api_jq(&rig, "gh api jq --jq '.'", 0, expected, &["/jq"]);
    }
    // Cover the complete escape ranges, including their boundaries and exceptions.
    let mut wire = String::from("\"");
    let mut expected = String::new();
    for cp in (0u8..=31).chain(0x7f..=0x9f) {
        use std::fmt::Write;
        write!(wire, "\\u{cp:04x}").unwrap();
        if matches!(cp, 0..=8 | 12 | 14..=31 | 0x80..=0x9f) {
            expected.push('^');
            expected.push(((cp & 0x1f) + b'@') as char);
        } else {
            expected.push(cp as char);
        }
    }
    wire.push('"');
    expected.push('\n');
    let rig = jq_pages(&[("200 OK", &wire)]);
    check_api_jq(&rig, "gh api jq --jq '.'", 0, &expected, &["/jq"]);
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_transforms_keys_and_values_before_filter_but_not_filter_literals() {
    for (body, filter, expected) in [
        (r#""A\u001bB""#, "length", "4\n"),
        (r#""A\u001bB""#, r#". == "A\u001bB""#, "false\n"),
        (r#""A\u001bB""#, r#". == "A^[B""#, "true\n"),
        (r#"{"A\u001bB":"yes"}"#, r#".["A^[B"]"#, "yes\n"),
        (r#"{"A\u001bB":"yes"}"#, r#".["A\u001bB"]"#, "\n"),
        (
            r#"{"\u001b":"first","^[":"last"}"#,
            ".",
            "{\"^[\":\"last\"}\n",
        ),
        (
            r#"{"^[":"first","\u001b":"last"}"#,
            ".",
            "{\"^[\":\"last\"}\n",
        ),
        (r#"{"\u0000":"first","\u0080":"last"}"#, "length", "1\n"),
        (r#"{"\u0000":"first","\u0080":"last"}"#, ".[]", "last\n"),
        ("null", r#""A\u001bB""#, "A\x1bB\n"),
        ("null", r#"["A\u001bB"]"#, "[\"A\\u001bB\"]\n"),
    ] {
        let rig = jq_pages(&[("200 OK", body)]);
        check_api_jq(
            &rig,
            &format!("gh api jq --jq '{filter}'"),
            0,
            expected,
            &["/jq"],
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_rejects_invalid_original_bytes_before_another_page() {
    for malformed in [
        &b"\"A\x9bB\""[..],
        b"\"A\xed\xa0\x80B\"",
        b"\"A\x1bB\"",
        b"\"A\0B\"",
        b"\xef\xbb\xbf\"A\"",
        br#""A\u001GB""#,
        b"01",
        b"1.",
        br#""A" "B""#,
    ] {
        let malformed = malformed.to_vec();
        let rig = Rig::with_reply(move |req| {
            if req.path.ends_with("?page=2") {
                return Reply::new("200 OK", r#""second""#);
            }
            let mut reply = Reply::bytes("200 OK", malformed.clone());
            reply.headers = page_reply(req, 2).headers;
            reply
        })
        .expect("isolated HTTP endpoint");
        check_api_jq(&rig, "gh api jq --paginate --jq '.'", 1, "", &["/jq"]);
    }
    let rig = Rig::with_reply(|req| {
        if req.path.ends_with("?page=2") {
            let mut reply = Reply::bytes("200 OK", b"\"A\x9bB\"".to_vec());
            reply.headers = page_reply(req, 3).headers;
            reply
        } else if req.path.ends_with("?page=3") {
            Reply::new("200 OK", r#""third""#)
        } else {
            let mut reply = Reply::new("200 OK", r#""first""#);
            reply.headers = page_reply(req, 2).headers;
            reply
        }
    })
    .expect("isolated HTTP endpoint");
    check_api_jq(
        &rig,
        "gh api jq --paginate --jq '.'",
        1,
        "",
        &["/jq", "/jq?page=2"],
    );
}

#[cfg(target_os = "macos")]
fn check_gh_jq_typed_input(field: &'static str, expected: &str) {
    let item = format!(r#"{{"title":"{field}","head":{{"sha":"deadbeef"}}}}"#);
    let rig = Rig::with_reply(move |req| {
        match req.path.split('?').next().unwrap() {
            "/repos/acme/demo/issues/17" | "/repos/acme/demo/pulls/17" => Reply::new("200 OK", item.clone()),
            "/repos/acme/demo/issues" | "/repos/acme/demo/pulls" => Reply::new("200 OK", format!("[{item}]")),
            "/repos/acme/demo/commits/deadbeef/check-runs" => Reply::new(
                "200 OK",
                format!(r#"{{"check_runs":[{{"name":"{field}","status":"completed","conclusion":"success"}}]}}"#),
            ),
            "/repos/acme/demo/commits/deadbeef/status" => Reply::new("200 OK", r#"{"statuses":[]}"#),
            "/graphql" => {
                assert_eq!(req.method, "POST");
                assert_eq!(req.body, r#"{"query":"query Q { viewer { name } }"}"#);
                Reply::new("200 OK", format!(r#"{{"data":{{"viewer":{{"name":"{field}"}}}}}}"#))
            }
            _ => Reply::new("404 Not Found", "{}"),
        }
    }).expect("isolated HTTP endpoint");
    for (command, paths) in [
        (
            "gh issue view 17 -R acme/demo --json title --jq '.title'",
            &["/repos/acme/demo/issues/17"][..],
        ),
        (
            "gh issue list -R acme/demo --limit 2 --json title --jq '.[].title'",
            &["/repos/acme/demo/issues?state=open&per_page=100"][..],
        ),
        (
            "gh pr view 17 -R acme/demo --json title --jq '.title'",
            &["/repos/acme/demo/pulls/17"][..],
        ),
        (
            "gh pr list -R acme/demo --limit 2 --json title --jq '.[].title'",
            &["/repos/acme/demo/pulls?state=open&per_page=2"][..],
        ),
        (
            "gh pr checks 17 -R acme/demo --json name --jq '.[].name'",
            &[
                "/repos/acme/demo/pulls/17",
                "/repos/acme/demo/commits/deadbeef/check-runs?per_page=100",
                "/repos/acme/demo/commits/deadbeef/status?per_page=100",
            ][..],
        ),
    ] {
        check_api_jq(&rig, command, 0, expected, paths);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_typed_reads_sanitize_the_original_wire_before_projection() {
    check_gh_jq_typed_input(
        r#"A\u001bB|A\\u001bB|A\u005cu001bB"#,
        "A^[B|A\\^[B|A\\u001bB\n",
    );
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_valid_surrogate_escapes_are_decoded_as_in_gh() {
    const FIELD: &str = r#"\ud800|\udc00|\ud800\u0041|\ud800\ud801|\udc00\ud800|\ud83d\ude00|\ud800\u001b|\ud800\ud83d\ude00|\ud83d\ude00\udc00|\ud800\u005cu001b"#;
    const OUTPUT: &str = "�|�|�A|��|��|😀|�^[|�😀|😀�|�\\u001b\n";
    let body = format!("\"{FIELD}\"");
    let rig = jq_pages(&[("200 OK", &body)]);
    check_api_jq(&rig, "gh api jq --jq '.'", 0, OUTPUT, &["/jq"]);
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_typed_legal_surrogate_escapes_are_not_rejected() {
    const FIELD: &str = r#"\ud800|\udc00|\ud800\u0041|\ud800\ud801|\udc00\ud800|\ud83d\ude00|\ud800\u001b|\ud800\ud83d\ude00|\ud83d\ude00\udc00|\ud800\u005cu001b"#;
    check_gh_jq_typed_input(FIELD, "�|�|�A|��|��|😀|�^[|�😀|😀�|�\\u001b\n");
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_rejects_a_leading_bom_on_any_page() {
    for first in [true, false] {
        let rig = Rig::with_reply(move |req| {
            let is_first = !req.path.contains('?');
            let mut reply = if is_first == first {
                Reply::bytes("200 OK", b"\xef\xbb\xbf\"bom\"".to_vec())
            } else {
                Reply::new("200 OK", r#""ok""#)
            };
            if !req.path.ends_with("?page=3") {
                reply.headers = page_reply(req, if is_first { 2 } else { 3 }).headers;
            }
            reply
        })
        .expect("isolated HTTP endpoint");
        let paths = if first {
            &["/jq"][..]
        } else {
            &["/jq", "/jq?page=2"][..]
        };
        check_api_jq(&rig, "gh api jq --paginate --jq '.'", 1, "", paths);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_typed_invalid_json_is_terminal_even_with_the_original() {
    for value in [
        &b"\"A\x9bB\""[..],
        b"\"A\x1bB\"",
        b"01",
        b"1.",
        br#""\u00GG""#,
    ] {
        let value = value.to_vec();
        let rig = Rig::with_reply(move |req| {
            let path = req.path.split('?').next().unwrap();
            match path {
                "/repos/acme/demo/issues/17" => {
                    Reply::bytes("200 OK", [b"{\"title\":".as_slice(), &value, b"}"].concat())
                }
                "/repos/acme/demo/issues" | "/repos/acme/demo/pulls" => {
                    let mut reply = Reply::bytes(
                        "200 OK",
                        [b"[{\"title\":".as_slice(), &value, b"}]"].concat(),
                    );
                    reply.headers = page_reply(req, 2).headers;
                    reply
                }
                "/repos/acme/demo/pulls/17" => Reply::bytes(
                    "200 OK",
                    [
                        b"{\"head\":{\"sha\":\"deadbeef\"},\"title\":".as_slice(),
                        &value,
                        b"}",
                    ]
                    .concat(),
                ),
                "/repos/acme/demo/commits/deadbeef/check-runs" => Reply::bytes(
                    "200 OK",
                    [b"{\"check_runs\":[{\"name\":".as_slice(), &value, b"}]}"].concat(),
                ),
                "/graphql" => {
                    assert_eq!(req.method, "POST");
                    Reply::bytes(
                        "200 OK",
                        [
                            b"{\"data\":{\"viewer\":{\"name\":".as_slice(),
                            &value,
                            b"}}}",
                        ]
                        .concat(),
                    )
                }
                _ => Reply::new("404 Not Found", "{}"),
            }
        })
        .expect("isolated HTTP endpoint");
        for (command, paths) in [
            (
                "gh issue view 17 -R acme/demo --json title --jq '.title'",
                &["/repos/acme/demo/issues/17"][..],
            ),
            (
                "gh issue list -R acme/demo --limit 2 --json title --jq '.[].title'",
                &["/repos/acme/demo/issues?state=open&per_page=100"][..],
            ),
            (
                "gh pr view 17 -R acme/demo --json title --jq '.title'",
                &["/repos/acme/demo/pulls/17"][..],
            ),
            (
                "gh pr list -R acme/demo --limit 2 --json title --jq '.[].title'",
                &["/repos/acme/demo/pulls?state=open&per_page=2"][..],
            ),
            (
                "gh pr checks 17 -R acme/demo --json name --jq '.[].name'",
                &["/repos/acme/demo/pulls/17"][..],
            ),
        ] {
            check_api_jq(&rig, command, 1, "", paths);
        }
    }
    // An invalid second check response must stop before reading the statuses.
    let rig = Rig::with_reply(|req| match req.path.split('?').next().unwrap() {
        "/repos/acme/demo/pulls/17" => Reply::new("200 OK", r#"{"head":{"sha":"deadbeef"}}"#),
        "/repos/acme/demo/commits/deadbeef/check-runs" => Reply::bytes(
            "200 OK",
            b"{\"check_runs\":[{\"name\":\"A\x9bB\"}]}".to_vec(),
        ),
        "/repos/acme/demo/commits/deadbeef/status" => Reply::new("200 OK", r#"{"statuses":[]}"#),
        _ => Reply::new("404 Not Found", "{}"),
    })
    .expect("isolated HTTP endpoint");
    check_api_jq(
        &rig,
        "gh pr checks 17 -R acme/demo --json name --jq '.[].name'",
        1,
        "",
        &[
            "/repos/acme/demo/pulls/17",
            "/repos/acme/demo/commits/deadbeef/check-runs?per_page=100",
        ],
    );
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_graphql_reads_original_wire_before_evaluation() {
    let rig = Rig::with_reply(|req| {
        assert_eq!(req.path, "/graphql");
        assert_eq!(req.method, "POST");
        assert_eq!(req.body, r#"{"query":"query Q { viewer { name } }"}"#);
        Reply::new(
            "200 OK",
            r#"{"data":{"viewer":{"name":"A\u001bB|A\\u001bB|A\u005cu001bB"}}}"#,
        )
    })
    .expect("isolated HTTP endpoint");
    let command = "gh api graphql -f 'query=query Q { viewer { name } }' --jq '.data.viewer.name'";
    check_api_jq(&rig, command, 0, "A^[B|A\\^[B|A\\u001bB\n", &["/graphql"]);
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_graphql_valid_surrogate_escapes_are_not_rejected() {
    let rig = Rig::with_reply(|_| {
        Reply::new(
            "200 OK",
            r#"{"data":{"viewer":{"name":"\ud800\u001b|\udc00|\ud83d\ude00"}}}"#,
        )
    })
    .expect("isolated HTTP endpoint");
    check_api_jq(
        &rig,
        "gh api graphql -f 'query=query Q { viewer { name } }' --jq '.data.viewer.name'",
        0,
        "�^[|�|😀\n",
        &["/graphql"],
    );
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_graphql_invalid_data_is_terminal_with_no_lossy_conversion() {
    for bytes in [
        &b"{\"data\":{\"viewer\":{\"name\":\"A\x9bB\"}}}"[..],
        b"{\"data\":{\"viewer\":{\"name\":\"A\x1bB\"}}}",
        b"{\"data\":{\"viewer\":{\"name\":01}}}",
        b"\xef\xbb\xbf{\"data\":{\"viewer\":{\"name\":\"ok\"}}}",
    ] {
        let bytes = bytes.to_vec();
        let rig = Rig::with_reply(move |req| {
            assert_eq!(req.path, "/graphql");
            assert_eq!(req.method, "POST");
            Reply::bytes("200 OK", bytes.clone())
        })
        .expect("isolated HTTP endpoint");
        check_api_jq(
            &rig,
            "gh api graphql -f 'query=query Q { viewer { name } }' --jq '.data.viewer.name'",
            1,
            "",
            &["/graphql"],
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_keeps_raw_api_and_shell_jq_control_bytes_unchanged() {
    let body = r#""A\u001bB""#;
    let rig = jq_pages(&[("200 OK", body)]);
    check_api_jq(&rig, "gh api jq", 0, body, &["/jq"]);
    let out = rig.run(
        &rig.rush_first(),
        r#"printf '%s' '"A\u001bB"' | jq -r ."#,
        &[("RUSH_TOOL_STRICT", "1")],
    );
    assert_eq!(text(&out), (Some(0), "A\x1bB\n".into(), String::new()));
    assert!(rig.sent().is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_limit_counts_raw_bytes_before_conversion() {
    // Two pages shrink from more than the raw 16 MiB limit to six MiB of decoded text.
    let body = format!("\"{}\"", r"\u001b".repeat(3 * 1024 * 1024 / 2));
    let rig = jq_pages(&[("200 OK", &body), ("200 OK", &body)]);
    let local = MockServer::start(|_| Reply::new("200 OK", "unexpected-client-read"))
        .expect("isolated client endpoint");
    let daemon = read_daemon(&rig, &rig.server.base_url);
    for (dir, base) in [
        (rig.sub("no-daemon"), &rig.server.base_url),
        (daemon.dir.display().to_string(), &local.base_url),
    ] {
        let out = rig.run(
            &rig.rush_first(),
            "gh api jq --paginate --jq 'length'",
            &[("RUSH_DAEMON_DIR", &dir), ("RUSH_GH_API_BASE", base)],
        );
        assert_eq!((text(&out).0, out.stdout.len()), (Some(127), 0));
        assert_eq!(rig.sent().len(), 2);
        assert!(local.take_recorded().is_empty());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_input_version_three_accepts_earlier_contracts() {
    let rig = jq_pages(&[("200 OK", r#""A\u001bB""#)]);
    let daemon = read_daemon(&rig, &rig.server.base_url);
    for (op, version) in [
        ("gh_read", 1),
        ("gh_read_v2", 1),
        ("gh_read_v3", 1),
        ("gh_read_jq", 1),
        ("gh_read_jq", 2),
        ("gh_read_jq", 3),
    ] {
        let req = format!(
            r#"{{"op":"{op}","kind":"api","endpoint":"jq","host":"github.com","token":"fake-token-not-real","jq":".","jq_output_version":{version},"proxy":{{"http":"","https":"","bypass":""}}}}"#
        );
        let reply = daemon.rpc(&req);
        assert!(
            reply.contains(r#""exit_code":0"#) && reply.contains(r#""stdout":"A^[B\n""#),
            "{op} {version}: {reply}"
        );
        assert_eq!(rig.sent().len(), 1);
    }
}

#[cfg(target_os = "macos")]
const GH_STRING: &str = r#"A&<>\u2028\u2029\u007fB"#;
#[cfg(target_os = "macos")]
const GH_ENCODED_STRING: &str = "A\\u0026\\u003c\\u003e\\u2028\\u2029\u{7f}B";
#[cfg(target_os = "macos")]
const GH_RAW_STRING: &str = "A&<>\u{2028}\u{2029}\u{7f}B";

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_encodes_nested_strings_and_keys_as_gh_does() {
    let body = format!(r#"{{"{GH_STRING}":["{GH_STRING}",null]}}"#);
    let expected = format!("{{\"{GH_ENCODED_STRING}\":[\"{GH_ENCODED_STRING}\",null]}}\n");
    let rig = jq_pages(&[("200 OK", &body)]);
    check_api_jq(&rig, "gh api jq --jq '.'", 0, &expected, &["/jq"]);
    let raw = format!("{GH_RAW_STRING}\n");
    check_api_jq(
        &rig,
        &format!("gh api jq --jq '.[\"{GH_STRING}\"][0]'"),
        0,
        &raw,
        &["/jq"],
    );
    let rig = jq_pages(&[("200 OK", "null")]);
    check_api_jq(
        &rig,
        &format!("gh api jq --jq '[\"{GH_STRING}\"]'"),
        0,
        &format!("[\"{GH_ENCODED_STRING}\"]\n"),
        &["/jq"],
    );
    check_api_jq(
        &rig,
        &format!("gh api jq --jq '\"{GH_STRING}\"'"),
        0,
        &raw,
        &["/jq"],
    );
    let body =
        r#"{"value":"\\u2028 \\u0026 \" \\ 中文🙂","control":"\u0000\u0080","other":"\t\n\r"}"#;
    let rig = jq_pages(&[("200 OK", body)]);
    let expected = format!("{body}\n").replace(r"\u0000\u0080", "^@^@");
    check_api_jq(&rig, "gh api jq --jq '.'", 0, &expected, &["/jq"]);
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_encodes_each_page_and_each_result_without_changing_raw_strings() {
    let body = format!(r#"["{GH_STRING}",["{GH_STRING}"]]"#);
    let rig = jq_pages(&[("200 OK", &body), ("200 OK", &body)]);
    let expected = format!("{GH_RAW_STRING}\n[\"{GH_ENCODED_STRING}\"]\n");
    check_api_jq(
        &rig,
        "gh api jq --paginate --jq '.[]'",
        0,
        &expected.repeat(2),
        &["/jq", "/jq?page=2"],
    );
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_uses_nested_encoding_for_all_existing_non_rest_reads() {
    let item = format!(r#"{{"title":"{GH_STRING}","head":{{"sha":"deadbeef"}}}}"#);
    let rig = Rig::with_reply(move |req| {
        match req.path.split('?').next().unwrap() {
            "/repos/acme/demo/issues/17" | "/repos/acme/demo/pulls/17" => Reply::new("200 OK", item.clone()),
            "/repos/acme/demo/issues" | "/repos/acme/demo/pulls" => Reply::new("200 OK", format!("[{item}]")),
            "/repos/acme/demo/commits/deadbeef/check-runs" => Reply::new(
                "200 OK",
                format!(r#"{{"check_runs":[{{"name":"{GH_STRING}","status":"completed","conclusion":"success"}}]}}"#),
            ),
            "/repos/acme/demo/commits/deadbeef/status" => Reply::new("200 OK", r#"{"statuses":[]}"#),
            "/graphql" => {
                assert_eq!(req.method, "POST");
                assert_eq!(req.body, r#"{"query":"query Q { viewer { name } }"}"#);
                Reply::new("200 OK", format!(r#"{{"data":{{"viewer":{{"name":"{GH_STRING}"}}}}}}"#))
            }
            _ => Reply::new("404 Not Found", "{}"),
        }
    }).expect("isolated HTTP endpoint");
    for (command, paths) in [
        (
            "gh api graphql -f 'query=query Q { viewer { name } }' --jq '[.data.viewer.name]'",
            &["/graphql"][..],
        ),
        (
            "gh issue view 17 -R acme/demo --json title --jq '[.title]'",
            &["/repos/acme/demo/issues/17"][..],
        ),
        (
            "gh issue list -R acme/demo --limit 2 --json title --jq '[.[].title]'",
            &["/repos/acme/demo/issues?state=open&per_page=100"][..],
        ),
        (
            "gh pr view 17 -R acme/demo --json title --jq '[.title]'",
            &["/repos/acme/demo/pulls/17"][..],
        ),
        (
            "gh pr list -R acme/demo --limit 2 --json title --jq '[.[].title]'",
            &["/repos/acme/demo/pulls?state=open&per_page=2"][..],
        ),
        (
            "gh pr checks 17 -R acme/demo --json name --jq '[.[].name]'",
            &[
                "/repos/acme/demo/pulls/17",
                "/repos/acme/demo/commits/deadbeef/check-runs?per_page=100",
                "/repos/acme/demo/commits/deadbeef/status?per_page=100",
            ][..],
        ),
    ] {
        check_api_jq(
            &rig,
            command,
            0,
            &format!("[\"{GH_ENCODED_STRING}\"]\n"),
            paths,
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_version_two_accepts_earlier_known_versions_and_corrects_their_output() {
    let body = format!(r#"["{GH_STRING}"]"#);
    let rig = jq_pages(&[("200 OK", &body)]);
    let daemon = read_daemon(&rig, &rig.server.base_url);
    for (op, version) in [
        ("gh_read", 1),
        ("gh_read_v2", 1),
        ("gh_read_v3", 1),
        ("gh_read_jq", 1),
        ("gh_read_jq", 2),
    ] {
        let req = format!(
            r#"{{"op":"{op}","kind":"api","endpoint":"jq","host":"github.com","token":"fake-token-not-real","jq":".","jq_output_version":{version},"proxy":{{"http":"","https":"","bypass":""}}}}"#
        );
        let reply = daemon.rpc(&req);
        assert!(reply.contains(r#""exit_code":0"#), "{reply}");
        // The RPC serializes the literal backslashes of the JSON result.
        assert!(
            reply.contains(r#"\\u0026\\u003c\\u003e\\u2028\\u2029"#),
            "{op} {version}: {reply}"
        );
        assert_eq!(rig.sent().len(), 1);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_formats_each_top_level_result_without_changing_nested_values() {
    for (body, filter, expected) in [
        ("null", ".", "\n"),
        (
            r#"{"value":null,"empty":"","literal":"null","nested":[null,{"n":null}]}"#,
            ".missing, .value, .empty, empty, .literal, .nested",
            "\n\n\nnull\n[null,{\"n\":null}]\n",
        ),
        ("null", "empty", ""),
        ("null", r#""null""#, "null\n"),
        ("{}", "[.missing]", "[null]\n"),
        ("{}", "{a:.missing}", "{\"a\":null}\n"),
    ] {
        let rig = jq_pages(&[("200 OK", body)]);
        check_api_jq(
            &rig,
            &format!("gh api jq --jq '{filter}'"),
            0,
            expected,
            &["/jq"],
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_keeps_blank_lines_across_pages() {
    for (pages, expected) in [
        ([("200 OK", "null"), ("200 OK", r#""null""#)], "\nnull\n"),
        ([("204 No Content", ""), ("200 OK", "null")], "\n"),
        ([("200 OK", "null"), ("200 OK", "null")], "\n\n"),
    ] {
        let rig = jq_pages(&pages);
        check_api_jq(
            &rig,
            "gh api jq --paginate --jq '.'",
            0,
            expected,
            &["/jq", "/jq?page=2"],
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_uses_the_same_format_for_existing_non_rest_reads() {
    const ITEM: &str = r#"{"number":17,"title":"fixture","closed_at":null,"merged_at":null,"head":{"sha":"deadbeef"}}"#;
    let rig = Rig::with_reply(|req| {
        let path = req.path.split('?').next().unwrap();
        match path {
            "/repos/acme/demo/issues/17" | "/repos/acme/demo/pulls/17" => Reply::new("200 OK", ITEM),
            "/repos/acme/demo/issues" | "/repos/acme/demo/pulls" => Reply::new("200 OK", format!("[{ITEM}]")),
            "/repos/acme/demo/commits/deadbeef/check-runs" => Reply::new("200 OK", r#"{"check_runs":[{"name":"fixture","status":"completed","conclusion":"success"}]}"#),
            "/repos/acme/demo/commits/deadbeef/status" => Reply::new("200 OK", r#"{"statuses":[]}"#),
            "/graphql" => {
                assert_eq!(req.method, "POST");
                assert_eq!(req.body, r#"{"query":"query Q { viewer { name login } }"}"#);
                Reply::new("200 OK", r#"{"data":{"viewer":{"name":null,"login":"fixture"}}}"#)
            }
            _ => Reply::new("404 Not Found", "{}"),
        }
    }).expect("isolated HTTP endpoint");
    for (command, expected, paths) in [
        ("gh api graphql -f 'query=query Q { viewer { name login } }' --jq '.data.viewer.name,.data.viewer.login,.missing'", "\nfixture\n\n", &["/graphql"][..]),
        ("gh issue view 17 -R acme/demo --json title --jq '.missing,.title,.missing'", "\nfixture\n\n", &["/repos/acme/demo/issues/17"][..]),
        ("gh issue view 17 -R acme/demo --json closedAt --jq '.closedAt'", "\n", &["/repos/acme/demo/issues/17"][..]),
        ("gh issue list -R acme/demo --limit 2 --json title --jq '.[] | .missing,.title'", "\nfixture\n", &["/repos/acme/demo/issues?state=open&per_page=100"][..]),
        ("gh pr view 17 -R acme/demo --json mergedAt --jq '.mergedAt'", "\n", &["/repos/acme/demo/pulls/17"][..]),
        ("gh pr list -R acme/demo --limit 2 --json title --jq '.[] | .missing,.title'", "\nfixture\n", &["/repos/acme/demo/pulls?state=open&per_page=2"][..]),
        ("gh pr checks 17 -R acme/demo --json name --jq '.[] | .missing,.name'", "\nfixture\n", &["/repos/acme/demo/pulls/17", "/repos/acme/demo/commits/deadbeef/check-runs?per_page=100", "/repos/acme/demo/commits/deadbeef/status?per_page=100"][..]),
    ] {
        check_api_jq(&rig, command, 0, expected, paths);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_command_substitution_removes_trailing_blank_lines() {
    let rig = jq_pages(&[("200 OK", r#"[null,"left",null,"right",null]"#)]);
    let local = MockServer::start(|_| Reply::new("200 OK", "unexpected-client-read"))
        .expect("isolated client endpoint");
    let daemon = read_daemon(&rig, &rig.server.base_url);
    for (dir, base) in [
        (rig.sub("no-daemon"), &rig.server.base_url),
        (daemon.dir.display().to_string(), &local.base_url),
    ] {
        let out = rig.run(
            &rig.rush_first(),
            r#"v=$(gh api jq --jq '.[]'); s=$?; printf "<%s>\n" "$v"; exit "$s""#,
            &[("RUSH_DAEMON_DIR", &dir), ("RUSH_GH_API_BASE", base)],
        );
        assert_eq!(
            text(&out),
            (Some(0), "<\nleft\n\nright>\n".into(), String::new())
        );
        assert_eq!(rig.sent().len(), 1);
        assert!(local.take_recorded().is_empty());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_versioned_daemon_contract_preserves_legacy_operations() {
    let rig = jq_pages(&[("200 OK", "null")]);
    let daemon = read_daemon(&rig, &rig.server.base_url);
    for op in ["gh_read", "gh_read_v2", "gh_read_v3", "gh_read_jq"] {
        let req = format!(
            r#"{{"op":"{op}","kind":"api","endpoint":"jq","host":"github.com","token":"fake-token-not-real","jq":".","jq_output_version":1,"proxy":{{"http":"","https":"","bypass":""}}}}"#
        );
        let reply = daemon.rpc(&req);
        assert!(
            reply.contains(r#""exit_code":0"#) && reply.contains(r#""stdout":"\n""#),
            "{op}: {reply}"
        );
        assert_eq!(rig.sent().len(), 1);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_jq_rejects_unknown_versions_and_unsupported_shapes_before_http() {
    let rig = jq_pages(&[("200 OK", "null")]);
    let daemon = read_daemon(&rig, &rig.server.base_url);
    for (kind, fields) in [
        ("api", r#","jq":".""#),
        ("api", r#","jq":".","jq_output_version":4"#),
        ("api", r#","jq":".","jq_output_version":0"#),
        ("api", r#","jq":".","jq_output_version":2.0"#),
        ("api", r#","jq":".","jq_output_version":"1""#),
        ("api", r#","jq":".","jq_output_version":1.5"#),
        ("api", r#","jq_output_version":1"#),
        ("api", r#","jq":"sort_by(.)","jq_output_version":1"#),
        ("pr_diff", r#","jq":".","jq_output_version":1"#),
    ] {
        let req = format!(
            r#"{{"op":"gh_read_jq","kind":"{kind}","endpoint":"jq","host":"github.com","token":"fake-token-not-real"{fields},"proxy":{{"http":"","https":"","bypass":""}}}}"#
        );
        let reply = daemon.rpc(&req);
        assert!(
            reply.contains(r#""fallback":true"#) && reply.contains(r#""read_started":false"#),
            "{reply}"
        );
        assert!(rig.sent().is_empty());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn api_jq_keeps_scalar_array_and_object_pages_separate() {
    for (filter, first, second, expected) in [
        (".", "1", "2", "1\n2\n"),
        (".", "1", "-2", "1\n-2\n"),
        (
            ".[] | .number",
            r#"[{"number":4},{"number":2}]"#,
            r#"[{"number":3},{"number":1}]"#,
            "4\n2\n3\n1\n",
        ),
        (".number", r#"{"number":5}"#, r#"{"number":6}"#, "5\n6\n"),
    ] {
        let rig = jq_pages(&[("200 OK", first), ("200 OK", second)]);
        check_api_jq(
            &rig,
            &format!("gh api jq --paginate --jq '{filter}'"),
            0,
            expected,
            &["/jq", "/jq?page=2"],
        );
    }
    for pages in [
        [("204 No Content", ""), ("200 OK", "2")],
        [("200 OK", "2"), ("204 No Content", "")],
    ] {
        let rig = jq_pages(&pages);
        check_api_jq(
            &rig,
            "gh api jq --paginate --jq '.'",
            0,
            "2\n",
            &["/jq", "/jq?page=2"],
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn api_jq_requires_one_json_document_per_successful_page() {
    for (status, body, filter, code, output) in [
        ("200 OK", "", ".", 1, ""),
        ("200 OK", " \n\t", ".", 1, ""),
        ("200 OK", r#"{"b":2} {"a":1}"#, ".", 1, ""),
        ("200 OK", "1 2", "empty", 1, ""),
        ("200 OK", "[", ".", 1, ""),
        ("200 OK", " 1 \n\t", ".", 0, "1\n"),
        ("200 OK", "[]", ".[]", 0, ""),
        ("204 No Content", "", ".", 0, ""),
    ] {
        let rig = jq_pages(&[(status, body)]);
        check_api_jq(
            &rig,
            &format!("gh api jq --jq '{filter}'"),
            code,
            output,
            &["/jq"],
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn api_jq_does_not_request_a_next_page_after_a_filter_error() {
    for first in ["[3]", "[", "", "[] []"] {
        let rig = jq_pages(&[("200 OK", first), ("200 OK", r#"[{"number":2}]"#)]);
        check_api_jq(
            &rig,
            "gh api jq --paginate --jq '.[] | .number'",
            1,
            "",
            &["/jq"],
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn api_jq_later_page_failure_never_returns_partial_success() {
    for (status, body) in [
        ("200 OK", "[3]"),
        ("200 OK", "["),
        ("200 OK", "1 2"),
        ("429 Too Many Requests", r#"{"message":"fixture quota"}"#),
    ] {
        let rig = jq_pages(&[("200 OK", r#"[{"number":1}]"#), (status, body)]);
        check_api_jq(
            &rig,
            "gh api jq --paginate --jq '.[] | .number'",
            1,
            "",
            &["/jq", "/jq?page=2"],
        );
    }
    let rig = Rig::with_reply(|req| {
        if req.path.ends_with("?page=2") {
            let mut reply = Reply::new("200 OK", "");
            reply.hang_up = true;
            reply
        } else {
            let mut reply = Reply::new("200 OK", r#"[{"number":1}]"#);
            reply.headers = page_reply(req, 2).headers;
            reply
        }
    })
    .expect("isolated HTTP endpoint");
    check_api_jq(
        &rig,
        "gh api jq --paginate --jq '.[] | .number'",
        1,
        "",
        &["/jq", "/jq?page=2"],
    );
}

#[cfg(target_os = "macos")]
#[test]
fn api_jq_rejects_silent_and_keeps_unsupported_writes_out_of_native_execution() {
    let rig = jq_pages(&[("200 OK", "1")]);
    let daemon = read_daemon(&rig, &rig.server.base_url);
    let stub = rig.sub("stub");
    for command in [
        "gh api jq --silent --jq '.'",
        "gh api jq --method POST --jq '.'",
        "gh api jq -f field=value --jq '.'",
        "gh api graphql -f 'query=mutation { updateThing }' --jq '.'",
    ] {
        for dir in [rig.sub("no-daemon"), daemon.dir.display().to_string()] {
            let out = rig.run(&rig.rush_first(), command, &[("RUSH_DAEMON_DIR", &dir)]);
            assert_eq!(text(&out).0, Some(127), "{command}: {:?}", text(&out));
            assert!(
                rig.sent().is_empty(),
                "{command} started an unsupported HTTP request"
            );
            let out = rig.run(
                &format!("{stub}:{SYSTEM}"),
                command,
                &[
                    ("RUSH_DAEMON_DIR", &dir),
                    ("RUSH_TEST_NATIVE_STUB_DIR", &stub),
                ],
            );
            assert_eq!(text(&out).0, Some(0), "{command}: {:?}", text(&out));
            assert!(text(&out).1.starts_with("original-gh api"));
            assert!(
                rig.sent().is_empty(),
                "the original was run after HTTP started"
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn api_jq_preserves_page_and_raw_body_limits_and_origin_checks() {
    let foreign =
        MockServer::start(|_| Reply::new("200 OK", "2")).expect("isolated foreign endpoint");
    let next = foreign.base_url.clone();
    let foreign_link = Rig::with_reply(move |_| {
        let mut reply = Reply::new("200 OK", "1");
        reply
            .headers
            .push(("Link".into(), format!("<{next}/jq>; rel=\"next\"")));
        reply
    })
    .expect("isolated HTTP endpoint");
    let too_many = Rig::with_reply(|req| {
        let page = req
            .path
            .split_once("?page=")
            .map_or(1, |(_, n)| n.parse::<usize>().unwrap());
        let mut reply = Reply::new("200 OK", "1");
        reply.headers = page_reply(req, page + 1).headers;
        reply
    })
    .expect("isolated HTTP endpoint");
    let too_large = Rig::with_reply(|req| {
        let mut reply = Reply::new(
            "200 OK",
            format!(
                r#"{{"number":1,"padding":"{}"}}"#,
                "a".repeat(9 * 1024 * 1024)
            ),
        );
        if !req.path.ends_with("?page=2") {
            reply.headers = page_reply(req, 2).headers;
        }
        reply
    })
    .expect("isolated HTTP endpoint");
    for (rig, filter, count) in [
        (&foreign_link, ".", 1),
        (&too_many, ".", 50),
        (&too_large, ".number", 2),
    ] {
        let daemon = read_daemon(rig, &rig.server.base_url);
        let local =
            MockServer::start(|_| Reply::new("200 OK", "3")).expect("isolated client endpoint");
        for (dir, base) in [
            (rig.sub("no-daemon"), &rig.server.base_url),
            (daemon.dir.display().to_string(), &local.base_url),
        ] {
            let command = format!("gh api jq --paginate --jq '{filter}'");
            let out = rig.run(
                &rig.rush_first(),
                &command,
                &[("RUSH_DAEMON_DIR", &dir), ("RUSH_GH_API_BASE", base)],
            );
            assert_eq!(
                (text(&out).0, out.stdout.len()),
                (Some(127), 0),
                "{:?}",
                text(&out)
            );
            assert_eq!(rig.sent().len(), count, "{command}: read more than once");
            assert!(
                local.take_recorded().is_empty(),
                "read started again locally"
            );
            assert!(foreign.take_recorded().is_empty(), "crossed origin");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn api_jq_keeps_local_filter_output_and_daemon_wire_limits_separate() {
    // The first result exceeds 16 MiB as text. The second exceeds it only
    // after JSON escaping the backslashes in the RPC reply.
    for (escaped, byte, len) in [
        ("a", b'a', 9 * 1024 * 1024),
        (r"\\", b'\\', 5 * 1024 * 1024),
    ] {
        let body = format!(r#"{{"padding":"{}"}}"#, escaped.repeat(len));
        let rig = jq_pages(&[("200 OK", &body)]);
        let command = "gh api jq --jq '.padding, .padding'";
        let out = rig.run(&rig.rush_first(), command, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stderr.is_empty());
        assert_eq!(out.stdout.len(), 2 * (len + 1));
        for line in out.stdout.split_inclusive(|&b| b == b'\n') {
            assert_eq!(line.len(), len + 1);
            assert_eq!(line[len], b'\n');
            assert!(line[..len].iter().all(|&b| b == byte));
        }
        assert_eq!(rig.sent().len(), 1);

        let daemon = read_daemon(&rig, &rig.server.base_url);
        let local = MockServer::start(|_| Reply::new("200 OK", "unexpected local read"))
            .expect("isolated client endpoint");
        let out = rig.run(
            &rig.rush_first(),
            command,
            &[
                ("RUSH_DAEMON_DIR", daemon.dir.to_str().unwrap()),
                ("RUSH_GH_API_BASE", &local.base_url),
            ],
        );
        assert_eq!((out.status.code(), out.stdout.len()), (Some(127), 0));
        assert_eq!(rig.sent().len(), 1);
        assert!(
            local.take_recorded().is_empty(),
            "oversize wire reply caused a local retry"
        );
    }
}

/// A changed API read contract must be distinguishable before an old daemon
/// starts HTTP. Old callers can still send their original operation names.
#[cfg(target_os = "macos")]
#[test]
fn api_jq_daemon_accepts_legacy_reads_and_the_new_operation() {
    let rig = jq_pages(&[("200 OK", "1"), ("200 OK", "2")]);
    let daemon = read_daemon(&rig, &rig.server.base_url);
    for op in ["gh_read", "gh_read_v2", "gh_read_v3"] {
        let req = format!(
            r#"{{"op":"{op}","kind":"api","endpoint":"jq","paginate":true,"host":"github.com","token":"fake-token-not-real","jq":".","proxy":{{"http":"","https":"","bypass":""}}}}"#
        );
        let reply = daemon.rpc(&req);
        assert!(
            reply.contains(r#""exit_code":0"#) && reply.contains(r#""stdout":"1\n2\n""#),
            "{op}: {reply}"
        );
        assert_eq!(rig.sent().len(), 2);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn api_jq_daemon_rejects_conflicting_legacy_flags_before_http() {
    let rig = jq_pages(&[("200 OK", "1")]);
    let daemon = read_daemon(&rig, &rig.server.base_url);
    for op in ["gh_read", "gh_read_v2", "gh_read_v3"] {
        for flag in ["silent", "include"] {
            let req = format!(
                r#"{{"op":"{op}","kind":"api","endpoint":"jq","token":"fake-token-not-real","jq":".","{flag}":true,"proxy":{{"http":"","https":"","bypass":""}}}}"#
            );
            let reply = daemon.rpc(&req);
            // A terminal failure prevents an old client retrying with its old local semantics.
            assert!(
                reply.contains(r#""exit_code":1"#)
                    && reply.contains(r#""fallback":false"#)
                    && reply.contains(r#""stdout":"""#),
                "{op} {flag}: {reply}"
            );
            assert!(
                rig.sent().is_empty(),
                "conflicting flags reached HTTP: {reply}"
            );
        }
        let req = format!(
            r#"{{"op":"{op}","kind":"api","endpoint":"jq","token":"fake-token-not-real","jq":"sort_by(.number)","proxy":{{"http":"","https":"","bypass":""}}}}"#
        );
        let reply = daemon.rpc(&req);
        assert!(
            reply.contains(r#""fallback":true"#) && reply.contains(r#""read_started":false"#),
            "{op}: {reply}"
        );
        assert!(
            rig.sent().is_empty(),
            "unsupported filter reached HTTP: {reply}"
        );
    }
    for kind in ["api", "other"] {
        let req = format!(
            r#"{{"op":"gh_read_v3","kind":"{kind}","endpoint":"jq","token":"fake-token-not-real","proxy":{{"http":"","https":"","bypass":""}}}}"#
        );
        let reply = daemon.rpc(&req);
        assert!(
            reply.contains(r#""exit_code":1"#) && reply.contains(r#""fallback":false"#),
            "{reply}"
        );
        assert!(
            rig.sent().is_empty(),
            "invalid v3 request reached HTTP: {reply}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn api_jq_does_not_give_a_new_contract_to_an_old_daemon() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};
    for (original, refusal) in [
        (false, Some(false)),
        (true, Some(false)),
        (false, Some(true)),
        (true, Some(true)),
        (false, None),
        (true, None),
    ] {
        let rig = jq_pages(&[("200 OK", "1"), ("200 OK", "2")]);
        let dir = rig.dir.join("rpc");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let listener = UnixListener::bind(dir.join("rpc.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let thread = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "no isolated RPC");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("accept: {e}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = String::new();
            BufReader::new(&mut stream).read_line(&mut request).unwrap();
            let new = request.contains(r#""op":"gh_read_jq""#)
                && request.contains(r#""jq_output_version":3"#);
            if !new {
                // Old daemon understands v2 but might silently join scalar pages.
                writeln!(
                    stream,
                    r#"{{"ok":true,"exit_code":0,"stdout":"12\n","stderr":""}}"#
                )
                .unwrap();
            } else if let Some(known_version_only) = refusal {
                if known_version_only {
                    writeln!(
                        stream,
                        r#"{{"ok":true,"fallback":true,"read_started":false}}"#
                    )
                    .unwrap();
                } else {
                    writeln!(stream, r#"{{"ok":false,"error":"unknown op"}}"#).unwrap();
                }
            } // Else the reply is lost after receiving the RPC.
            new
        });
        let stub = rig.sub("stub");
        let path = if original {
            format!("{stub}:{SYSTEM}")
        } else {
            rig.rush_first()
        };
        let out = rig.run(
            &path,
            "gh api jq --paginate --jq '.'",
            &[
                ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
                ("RUSH_TEST_NATIVE_STUB_DIR", &stub),
            ],
        );
        assert!(
            thread.join().unwrap(),
            "unchanged operation could silently return an old daemon's wrong result: {:?}",
            text(&out)
        );
        let (status, stdout, stderr) = text(&out);
        if refusal.is_some() {
            assert_eq!(status, Some(0), "{stderr}");
            if original {
                assert!(stdout.starts_with("original-gh api"));
            } else {
                assert_eq!(stdout, "1\n2\n");
            }
            assert_eq!(rig.sent().len(), if original { 0 } else { 2 });
        } else {
            assert_eq!(
                (status, stdout.as_str()),
                (Some(if original { 1 } else { 127 }), ""),
                "{stderr}"
            );
            assert!(
                rig.sent().is_empty(),
                "lost reply caused a read to be repeated"
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_response_that_grows_when_serialized_is_not_read_again() {
    let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "\\".repeat(9 * 1024 * 1024))) else {
        return common::skipped("no loopback");
    };
    let daemon = read_daemon(&rig, &rig.server.base_url);
    let dir = daemon.dir.display().to_string();
    for (command, _) in PAGINATE {
        let out = rig.run(&rig.rush_first(), command, &[("RUSH_DAEMON_DIR", &dir)]);
        let (status, stdout, stderr) = text(&out);
        assert_eq!(
            (status, stdout.len()),
            (Some(127), 0),
            "{command}: {stderr}"
        );
        assert_eq!(
            rig.sent().len(),
            1,
            "{command}: repeated a response too large for RPC"
        );
    }
}

/// The actual daemon rejects an absolute URL on a different API origin before reading;
/// the client's local configuration can still handle that URL.
#[cfg(target_os = "macos")]
#[test]
fn a_daemon_fallback_before_http_can_run_in_the_client() {
    let Some(other) = MockServer::start(|_| Reply::new("200 OK", "foreign")) else {
        return common::skipped("no loopback");
    };
    let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "local-page")) else {
        return common::skipped("no loopback");
    };
    let daemon = read_daemon(&rig, &other.base_url);
    let dir = daemon.dir.display().to_string();
    for name in ["gh", "glab"] {
        let command = format!("{name} api {}/endpoint", rig.server.base_url);
        let out = rig.run(&rig.rush_first(), &command, &[("RUSH_DAEMON_DIR", &dir)]);
        let (status, stdout, stderr) = text(&out);
        assert_eq!(status, Some(0), "{command}: {stderr}");
        assert!(stdout.contains("local-page"));
        assert_eq!(rig.sent().len(), 1);
        assert!(other.take_recorded().is_empty());
    }
}

/// A fake old or new daemon: the RPC protocol cannot silently turn an unknown
/// or already-started read into a second native read.
#[cfg(target_os = "macos")]
#[test]
fn read_fallback_replies_require_proof_before_local_execution() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};
    let replies: &[(&str, bool)] = &[
        (r#"{"ok":true,"fallback":true,"read_started":false}"#, true),
        (r#"{"ok":true,"fallback":true,"read_started":true}"#, false),
        (r#"{"ok":true,"fallback":true}"#, false),
        (r#"{"ok":true,"fallback":true,"reason":"login"}"#, true),
        (
            r#"{"ok":true,"fallback":true,"reason":"login","read_started":true}"#,
            false,
        ),
        (
            r#"{"ok":true,"fallback":true,"read_started":"false"}"#,
            false,
        ),
        (r#"{"ok":false,"error":"unknown op"}"#, true),
        (r#"{"ok":false,"error":"busy"}"#, true),
        (r#"{"ok":false,"error":"upgrading"}"#, true),
        (r#"{"ok":false,"error":"unknown reply"}"#, false),
        (r#"{"fallback":true,"read_started":false}"#, false),
        (
            r#"{"ok":false,"error":"unknown reply","read_started":false}"#,
            false,
        ),
        (
            r#"{"ok":false,"error":"upgrading","read_started":true}"#,
            false,
        ),
        (r#"{"ok":true,"exit_code":0}"#, false),
        (
            r#"{"ok":true,"fallback":false,"exit_code":0,"stdout":"partial"}"#,
            false,
        ),
        (r#"{"ok":true"#, false),
        ("", false),
    ];
    for (reply, may_read_locally) in replies {
        for name in ["gh", "glab"] {
            let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "local-page")) else {
                return common::skipped("no loopback");
            };
            let dir = rig.dir.join("rpc");
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let listener = UnixListener::bind(dir.join("rpc.sock")).unwrap();
            listener.set_nonblocking(true).unwrap();
            let line = reply.to_string();
            let op = format!("\"op\":\"{name}_read_v2\"");
            let thread = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "no isolated RPC");
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) => panic!("accept: {e}"),
                    }
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = String::new();
                BufReader::new(&mut stream).read_line(&mut request).unwrap();
                assert!(request.contains(&op));
                if !line.is_empty() {
                    writeln!(stream, "{line}").unwrap();
                }
            });
            let command = format!("{name} api endpoint");
            let dir = dir.display().to_string();
            let out = rig.run(&rig.rush_first(), &command, &[("RUSH_DAEMON_DIR", &dir)]);
            thread.join().unwrap();
            let (status, stdout, stderr) = text(&out);
            if *may_read_locally {
                assert_eq!(status, Some(0), "{name} {reply}: {stderr}");
                assert!(stdout.contains("local-page"));
            } else {
                assert_eq!(
                    (status, stdout.as_str()),
                    (Some(127), ""),
                    "{name} {reply}: {stderr}"
                );
            }
            assert_eq!(
                rig.sent().len(),
                usize::from(*may_read_locally),
                "{name} {reply}"
            );
        }
    }
}

/// Check both native execution locations. A distinct client endpoint exposes a
/// reread after the daemon has sent the first request.
#[cfg(target_os = "macos")]
fn check_link_read(rig: &Rig, command: &str, header: &str, next: Option<&str>) {
    check_link_read_count(
        rig,
        command,
        header,
        next,
        if next.is_some() { 2 } else { 1 },
    );
}

#[cfg(target_os = "macos")]
fn check_link_read_count(
    rig: &Rig,
    command: &str,
    header: &str,
    next: Option<&str>,
    expected_reads: usize,
) {
    let Some(client) = MockServer::start(|_| Reply::new("200 OK", "unexpected-local-read")) else {
        return common::skipped("no loopback for client control");
    };
    let daemon = read_daemon(rig, &rig.server.base_url);
    let stub = rig.sub("stub");
    for (daemon_present, original_present) in [(false, false), (true, false), (true, true)] {
        let dir = if daemon_present {
            daemon.dir.display().to_string()
        } else {
            rig.sub("no-daemon")
        };
        let base = if daemon_present {
            &client.base_url
        } else {
            &rig.server.base_url
        };
        let glab_base = format!("{base}/api/v4");
        let path = if original_present {
            format!("{stub}:{SYSTEM}")
        } else {
            rig.rush_first()
        };
        let context = format!("{command}, daemon={daemon_present}, original={original_present}");
        let out = rig.run(
            &path,
            command,
            &[
                ("RUSH_DAEMON_DIR", &dir),
                ("RUSH_GH_API_BASE", base),
                ("RUSH_GLAB_API_BASE", &glab_base),
                ("RUSH_TEST_NATIVE_STUB_DIR", &stub),
                ("HTTPS_PROXY", "http://127.0.0.1:9"),
                ("HTTP_PROXY", "http://127.0.0.1:9"),
                ("NO_PROXY", "127.0.0.1,localhost"),
            ],
        );
        let (status, stdout, stderr) = text(&out);
        let sent = rig.sent();
        if let Some(query) = next {
            assert_eq!(
                (status, stdout.as_str(), stderr.as_str()),
                (Some(0), "first-pagesecond-page", ""),
                "{context}: {sent:?}"
            );
            assert_eq!(sent.len(), expected_reads, "{context}: {sent:?}");
            let path = &sent.last().unwrap().path;
            if query.starts_with('/') {
                assert_eq!(path, query, "{context}: {sent:?}");
            } else {
                assert!(path.ends_with(query), "{context}: {sent:?}");
            }
        } else {
            assert_eq!(sent.len(), expected_reads, "{context}: {sent:?}");
            if original_present {
                assert_eq!(status, Some(0), "{context}: {stderr}");
                assert_eq!(stdout, format!("original-{command}\n"), "{context}");
            } else {
                assert_eq!(
                    (status, stdout.as_str()),
                    (Some(127), ""),
                    "{context}: {stderr}"
                );
                assert!(stderr.contains("command not found"));
            }
        }
        for req in sent {
            assert_eq!(req.method, "GET", "{context}");
            assert!(req.header(header).unwrap().contains("fake-token-not-real"));
        }
        assert!(
            client.take_recorded().is_empty(),
            "{context}: client reran the read"
        );
    }
}

#[cfg(target_os = "macos")]
fn check_link_values(command: &str, header: &str) {
    for shape in [
        "plain",
        "encoded",
        "uri",
        "multiple",
        "quoted",
        "quoted-before",
        "repeated",
        "relation-name",
        "quoted-text",
    ] {
        let query = match shape {
            "plain" => "?page=2",
            "encoded" => "?page=2&labels=a%2Cb",
            _ => "?page=2&labels=a,b",
        };
        let Some(rig) = Rig::with_reply(move |req| {
            if req.path.contains("?page=2") {
                return Reply::new("200 OK", "second-page");
            }
            if req.path.contains("?page=99") {
                return Reply::new("200 OK", "wrong-page");
            }
            let path = req.path.split('?').next().unwrap();
            let base = format!("http://{}", req.header("host").unwrap());
            let next = format!("<{base}{path}{query}>; rel=\"next\"");
            let wrong = format!("<{base}{path}?page=99>");
            let mut reply = Reply::new("200 OK", "first-page");
            let link = match shape {
                "plain" | "encoded" | "uri" => next,
                "multiple" => format!("{wrong}; rel=\"prev\", {next}"),
                "quoted" => format!(
                    "{wrong}; title=\"one,two\"; rel=\"prev\", {next}; title=\"three,four\""
                ),
                "quoted-before" => {
                    format!("<{base}{path}{query}>; title=\"one,two\"; rel=\"next\"")
                }
                "repeated" => {
                    reply
                        .headers
                        .push(("Link".into(), format!("{wrong}; rel=\"prev\"")));
                    next
                }
                "relation-name" => format!("{wrong}; x-rel=\"next\", {next}"),
                "quoted-text" => {
                    format!("{wrong}; title=\"escaped \\\"next\\\", still a title\", {next}")
                }
                _ => unreachable!(),
            };
            reply.headers.push(("Link".into(), link));
            reply
        }) else {
            return common::skipped("no loopback");
        };
        check_link_read(&rig, command, header, Some(query));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_link_values_keep_commas_inside_the_uri() {
    check_link_values(PAGINATE[0].0, PAGINATE[0].1);
}

#[cfg(target_os = "macos")]
#[test]
fn glab_link_values_keep_commas_inside_the_uri() {
    check_link_values(PAGINATE[1].0, PAGINATE[1].1);
}

#[cfg(target_os = "macos")]
#[test]
fn an_invalid_or_ambiguous_link_does_not_complete_a_partial_read() {
    for (command, header) in PAGINATE {
        for shape in ["unclosed-uri", "unclosed-quote", "two-next"] {
            let Some(rig) = Rig::with_reply(move |req| {
                if req.path.contains("?page=") {
                    return Reply::new("200 OK", "unexpected-page");
                }
                let base = format!("http://{}{}", req.header("host").unwrap(), req.path);
                let next = format!("<{base}?page=2>; rel=\"next\"");
                let link = match shape {
                    "unclosed-uri" => format!("<{base}?page=2; rel=\"next\""),
                    "unclosed-quote" => format!("{next}; title=\"not closed"),
                    "two-next" => format!("{next}, <{base}?page=99>; rel=\"next\""),
                    _ => unreachable!(),
                };
                let mut reply = Reply::new("200 OK", "first-page");
                reply.headers.push(("Link".into(), link));
                reply
            }) else {
                return common::skipped("no loopback");
            };
            check_link_read(&rig, command, header, None);
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_cross_origin_link_with_a_comma_never_sends_credentials_or_reports_success() {
    let Some(other) = MockServer::start(|_| Reply::new("200 OK", "foreign")) else {
        return common::skipped("no loopback");
    };
    for (command, header) in PAGINATE {
        let link = format!("<{}/next?page=2&labels=a,b>; rel=\"next\"", other.base_url);
        let Some(rig) = Rig::with_reply(move |_| {
            let mut reply = Reply::new("200 OK", "first-page");
            reply.headers.push(("Link".into(), link.clone()));
            reply
        }) else {
            return common::skipped("no loopback");
        };
        check_link_read(&rig, command, header, None);
        assert!(
            other.take_recorded().is_empty(),
            "{command}: crossed origin"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn glab_uses_x_next_page_when_no_next_link_is_present() {
    let Some(rig) = Rig::with_reply(|req| {
        if req.path.contains("?page=2") {
            return Reply::new("200 OK", "second-page");
        }
        let prev = format!(
            "<http://{}{}?page=1>; rel=\"prev\"",
            req.header("host").unwrap(),
            req.path
        );
        let mut reply = Reply::new("200 OK", "first-page");
        reply.headers.push(("Link".into(), prev));
        reply.headers.push(("X-Next-Page".into(), "2".into()));
        reply
    }) else {
        return common::skipped("no loopback");
    };
    check_link_read(&rig, PAGINATE[1].0, PAGINATE[1].1, Some("?page=2"));
}

#[cfg(target_os = "macos")]
fn check_api_relative_links(command: &str, header: &str, prefix: &str) {
    for path in ["/api/v4/items", "sibling", ""] {
        let query = "?page=2&labels=a,b&encoded=a%2Cb";
        let href = format!("{path}{query}");
        let expected = format!("{prefix}/{}{query}", path.trim_start_matches('/'));
        let Some(rig) = Rig::with_reply(move |req| {
            if req.path.contains("?page=2") {
                return Reply::new("200 OK", "second-page");
            }
            let mut reply = Reply::new("200 OK", "first-page");
            reply
                .headers
                .push(("Link".into(), format!("<{href}>; rel=\"next\"")));
            reply
        }) else {
            return common::skipped("no loopback");
        };
        check_link_read(&rig, command, header, Some(&expected));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_api_relative_links_use_the_api_base() {
    check_api_relative_links(PAGINATE[0].0, PAGINATE[0].1, "");
}

#[cfg(target_os = "macos")]
#[test]
fn glab_api_relative_links_use_the_api_base_including_its_prefix() {
    check_api_relative_links(PAGINATE[1].0, PAGINATE[1].1, "/api/v4");
}

#[cfg(target_os = "macos")]
#[test]
fn uncertain_relative_links_remain_safe_fallbacks() {
    let Some(other) = MockServer::start(|_| Reply::new("200 OK", "foreign")) else {
        return common::skipped("no loopback");
    };
    let foreign = other.base_url.trim_start_matches("http:");
    for (command, header) in PAGINATE {
        for href in [
            format!("{foreign}/other?page=2"),
            "../other?page=2".into(),
            "./other?page=2".into(),
            "/x/%2E%2e/other?page=2".into(),
            "%2F%2fother?page=2".into(),
            "https:other?page=2".into(),
            "foo%3abar?page=2".into(),
            "sibling#fragment".into(),
            "\\other?page=2".into(),
            "sibling?label=%ZZ".into(),
        ] {
            let Some(rig) = Rig::with_reply(move |_| {
                let mut reply = Reply::new("200 OK", "first-page");
                reply
                    .headers
                    .push(("Link".into(), format!("<{href}>; rel=\"next\"")));
                reply
            }) else {
                return common::skipped("no loopback");
            };
            check_link_read(&rig, command, header, None);
            assert!(other.take_recorded().is_empty());
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn relative_links_obey_page_and_total_output_limits_without_rereading() {
    for (command, header) in PAGINATE {
        for (large, count) in [(false, 50), (true, 2)] {
            let Some(rig) = Rig::with_reply(move |req| {
                let page = req
                    .path
                    .split_once("?page=")
                    .map_or(1, |(_, n)| n.parse::<usize>().unwrap());
                let body = if large {
                    "x".repeat(9 * 1024 * 1024)
                } else {
                    "page".into()
                };
                let mut reply = Reply::new("200 OK", body);
                reply
                    .headers
                    .push(("Link".into(), format!("<?page={}>; rel=\"next\"", page + 1)));
                reply
            }) else {
                return common::skipped("no loopback");
            };
            check_link_read_count(&rig, command, header, None, count);
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn same_origin_redirects_keep_relative_api_pagination() {
    for (command, header) in PAGINATE {
        let prefix = if command.starts_with("gh ") {
            ""
        } else {
            "/api/v4"
        };
        for status in [
            "301 Moved Permanently",
            "302 Found",
            "303 See Other",
            "307 Temporary Redirect",
            "308 Permanent Redirect",
        ] {
            let Some(rig) = Rig::with_reply(move |req| {
                if req.path.contains("?page=2") {
                    return Reply::new("200 OK", "second-page");
                }
                if req.path == "/same/leaf" {
                    let mut reply = Reply::new("200 OK", "first-page");
                    reply
                        .headers
                        .push(("Link".into(), "<sibling?page=2>; rel=\"next\"".into()));
                    return reply;
                }
                let mut reply = Reply::new(status, "");
                reply.headers.push(("Location".into(), "/same/leaf".into()));
                reply
            }) else {
                return common::skipped("no loopback");
            };
            let target = format!("{prefix}/sibling?page=2");
            check_link_read_count(&rig, command, header, Some(&target), 3);
        }
    }
}

/// The original origin's credentials may continue along same-origin redirects,
/// but never along a foreign redirect, even after it returns to the first host.
#[cfg(target_os = "macos")]
fn check_foreign_redirect(command: &str, header: &str, shape: &str, status: &'static str) {
    use std::sync::{Arc, Mutex};
    let primary = Arc::new(Mutex::new(String::new()));
    let base = primary.clone();
    let shape_name = shape.to_owned();
    let Some(foreign) = MockServer::start(move |_| {
        let base = base.lock().unwrap();
        match shape_name.as_str() {
            "roundtrip" | "mixed" => {
                let mut reply = Reply::new(status, "");
                reply
                    .headers
                    .push(("Location".into(), format!("{base}/returned")));
                reply
            }
            "absolute" => {
                let mut reply = Reply::new("200 OK", "first-page");
                reply.headers.push((
                    "Link".into(),
                    format!("<{base}/again?page=2>; rel=\"next\""),
                ));
                reply
            }
            "x-next" => {
                let mut reply = Reply::new("200 OK", "first-page");
                reply.headers.push(("X-Next-Page".into(), "2".into()));
                reply
            }
            _ => {
                let mut reply = Reply::new("200 OK", "first-page");
                reply
                    .headers
                    .push(("Link".into(), "<sibling?page=2>; rel=\"next\"".into()));
                reply
            }
        }
    }) else {
        return common::skipped("no foreign loopback");
    };
    let target = format!("{}/hop", foreign.base_url);
    let shape_name = shape.to_owned();
    let Some(rig) = Rig::with_reply(move |req| {
        let base = format!("http://{}", req.header("host").unwrap());
        if req.path.contains("?page=") {
            let mut reply = Reply::new("200 OK", "second-page");
            if shape_name == "mixed" {
                reply
                    .headers
                    .push(("Link".into(), "<sibling?page=3>; rel=\"next\"".into()));
            }
            return reply;
        }
        if req.path == "/returned" {
            if shape_name == "mixed" {
                let mut reply = Reply::new("200 OK", "first-page");
                reply.headers.push((
                    "Link".into(),
                    format!("<{base}/again?page=2>; rel=\"next\""),
                ));
                return reply;
            }
            let mut reply = Reply::new(status, "");
            reply.headers.push(("Location".into(), "/final".into()));
            return reply;
        }
        if req.path == "/final" {
            let mut reply = Reply::new("200 OK", "first-page");
            reply
                .headers
                .push(("Link".into(), "<sibling?page=2>; rel=\"next\"".into()));
            return reply;
        }
        let mut reply = Reply::new(status, "");
        let next = if shape_name == "roundtrip" && req.path != "/same" {
            "/same"
        } else {
            &target
        };
        reply.headers.push(("Location".into(), next.to_owned()));
        reply
    }) else {
        return common::skipped("no primary loopback");
    };
    *primary.lock().unwrap() = rig.server.base_url.clone();
    let Some(client) = MockServer::start(|_| Reply::new("200 OK", "unexpected-reread")) else {
        return common::skipped("no client control");
    };
    let daemon = read_daemon(&rig, &rig.server.base_url);
    let stub = rig.sub("stub");
    for (daemon_present, original_present) in [(false, false), (true, false), (true, true)] {
        let dir = if daemon_present {
            daemon.dir.display().to_string()
        } else {
            rig.sub("no-daemon")
        };
        let base = if daemon_present {
            &client.base_url
        } else {
            &rig.server.base_url
        };
        let glab_base = format!("{base}/api/v4");
        let path = if original_present {
            format!("{stub}:{SYSTEM}")
        } else {
            rig.rush_first()
        };
        let script = format!("{command} -H 'X-Caller: fake-caller'");
        let out = rig.run(
            &path,
            &script,
            &[
                ("RUSH_DAEMON_DIR", &dir),
                ("RUSH_GH_API_BASE", base),
                ("RUSH_GLAB_API_BASE", &glab_base),
                ("RUSH_TEST_NATIVE_STUB_DIR", &stub),
                ("NO_PROXY", "127.0.0.1,localhost"),
                ("HTTP_PROXY", "http://127.0.0.1:9"),
                ("HTTPS_PROXY", "http://127.0.0.1:9"),
            ],
        );
        let (code, stdout, stderr) = text(&out);
        let primary = rig.sent();
        let foreign = foreign.take_recorded();
        let auths: &[bool] = match shape {
            "roundtrip" => &[true, true, false, false],
            "mixed" => &[true, false, true],
            "absolute" | "x-next" => &[true, true],
            _ => &[true],
        };
        assert_eq!(
            primary.len(),
            auths.len(),
            "{shape}, {command}: {primary:?}"
        );
        assert_eq!(foreign.len(), 1, "{shape}: {foreign:?}");
        for (req, expected) in primary.iter().zip(auths) {
            assert_eq!(req.header(header).is_some(), *expected, "{shape}: {req:?}");
            assert_eq!(
                req.header("x-caller").is_some(),
                *expected,
                "{shape}: {req:?}"
            );
        }
        for req in &foreign {
            assert!(
                req.header("authorization").is_none()
                    && req.header("private-token").is_none()
                    && req.header("x-caller").is_none(),
                "{req:?}"
            );
        }
        assert!(client.take_recorded().is_empty(), "{shape}: client rerun");
        if matches!(shape, "absolute" | "x-next") {
            assert_eq!(
                (code, stdout.as_str(), stderr.as_str()),
                (Some(0), "first-pagesecond-page", "")
            );
        } else if original_present {
            assert_eq!(code, Some(0), "{shape}: {stderr}");
            assert!(
                stdout.starts_with(&format!("original-{command} ")) && stdout.lines().count() == 1
            );
        } else {
            assert_eq!(
                (code, stdout.as_str()),
                (Some(127), ""),
                "{shape}: {stderr}"
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn all_foreign_redirect_statuses_reject_relative_pagination() {
    for (command, header) in PAGINATE {
        for status in [
            "301 Moved Permanently",
            "302 Found",
            "303 See Other",
            "307 Temporary Redirect",
            "308 Permanent Redirect",
        ] {
            check_foreign_redirect(command, header, "direct", status);
        }
        for shape in ["roundtrip", "mixed"] {
            check_foreign_redirect(command, header, shape, "302 Found");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn the_existing_absolute_and_x_next_page_behaviour_survives_foreign_redirects() {
    for (command, header) in PAGINATE {
        check_foreign_redirect(command, header, "absolute", "302 Found");
    }
    check_foreign_redirect(PAGINATE[1].0, PAGINATE[1].1, "x-next", "302 Found");
}

#[cfg(target_os = "macos")]
fn proxy_daemon(rig: &Rig, proxy: &str) -> DaemonGuard {
    let mut env = rig.env();
    env.extend([
        ("http_proxy", proxy.to_owned()),
        ("HTTP_PROXY", String::new()),
        ("https_proxy", String::new()),
        ("HTTPS_PROXY", String::new()),
        ("all_proxy", String::new()),
        ("ALL_PROXY", String::new()),
        ("no_proxy", String::new()),
        ("NO_PROXY", String::new()),
    ]);
    let dir = rig.dir.join("proxy-daemon");
    let env: Vec<_> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    DaemonGuard::start_forge(&dir, &env)
}

#[cfg(target_os = "macos")]
fn proxy_reply(label: &'static str) -> Option<MockServer> {
    MockServer::start(move |_| Reply::new("200 OK", label))
}

#[cfg(target_os = "macos")]
fn assert_proxy_route(rig: &Rig, a: &MockServer, b: &MockServer, out: &Output, expected: &str) {
    let (status, stdout, stderr) = text(out);
    let routes = [
        ("direct", rig.sent()),
        ("a", a.take_recorded()),
        ("b", b.take_recorded()),
    ];
    assert_eq!(
        (status, stdout.as_str(), stderr.as_str()),
        (Some(0), expected, ""),
        "{routes:?}"
    );
    for (route, requests) in routes {
        assert_eq!(
            requests.len(),
            usize::from(route == expected),
            "{route}: {requests:?}"
        );
        for req in requests {
            assert_eq!(req.method, "GET");
            assert!(req
                .header("authorization")
                .or_else(|| req.header("private-token"))
                .unwrap()
                .contains("fake-token-not-real"));
            assert!(req.header("proxy-authorization").is_none());
            if route != "direct" {
                assert!(
                    req.path.starts_with(&format!("{}/", rig.server.base_url)),
                    "{req:?}"
                );
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn forge_proxy_uses_the_effective_command_environment() {
    let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "direct")) else {
        return common::skipped("no loopback");
    };
    let (Some(a), Some(b)) = (proxy_reply("a"), proxy_reply("b")) else {
        return common::skipped("no loopback");
    };
    for (command, _) in CALLS.iter().filter(|(_, write)| !write) {
        let path = rig.rush_first();
        let cases = [
            (
                command.to_string(),
                vec![("http_proxy", a.base_url.as_str())],
                "a",
            ),
            (
                format!("http_proxy={} {command}", b.base_url),
                vec![("http_proxy", a.base_url.as_str())],
                "b",
            ),
            (
                format!("export http_proxy={}; {command}", b.base_url),
                vec![("http_proxy", a.base_url.as_str())],
                "b",
            ),
            (
                format!("unset http_proxy; {command}"),
                vec![("http_proxy", a.base_url.as_str())],
                "direct",
            ),
            (
                format!("http_proxy= {command}"),
                vec![("http_proxy", a.base_url.as_str())],
                "direct",
            ),
            (
                format!("http_proxy={}; {command}", a.base_url),
                vec![],
                "direct",
            ),
            (
                format!("NO_PROXY=127.0.0.1 {command}"),
                vec![("http_proxy", a.base_url.as_str())],
                "direct",
            ),
            (
                format!("unset no_proxy; {command}"),
                vec![
                    ("http_proxy", a.base_url.as_str()),
                    ("no_proxy", "127.0.0.1"),
                ],
                "a",
            ),
            (
                command.to_string(),
                vec![("HTTP_PROXY", a.base_url.as_str())],
                "direct",
            ),
            (
                command.to_string(),
                vec![("http_proxy", ""), ("all_proxy", b.base_url.as_str())],
                "b",
            ),
            (
                command.to_string(),
                vec![
                    ("http_proxy", a.base_url.as_str()),
                    ("no_proxy", ""),
                    ("NO_PROXY", "127.0.0.1"),
                ],
                "direct",
            ),
            (
                command.to_string(),
                vec![
                    ("http_proxy", a.base_url.as_str()),
                    ("no_proxy", "other.invalid"),
                    ("NO_PROXY", "127.0.0.1"),
                ],
                "a",
            ),
        ];
        for (script, env, expected) in cases {
            let out = rig.run(&path, &script, &env);
            assert_proxy_route(&rig, &a, &b, &out, expected);
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn daemon_proxy_is_scoped_to_each_adjacent_and_parallel_caller() {
    let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "direct")) else {
        return common::skipped("no loopback");
    };
    let (Some(a), Some(b)) = (proxy_reply("a"), proxy_reply("b")) else {
        return common::skipped("no loopback");
    };
    let daemon = proxy_daemon(&rig, &a.base_url);
    let dir = daemon.dir.to_str().unwrap();
    let actual_stub = rig.sub("stub");
    let stub = format!("{actual_stub}:{SYSTEM}");
    for (command, _) in CALLS.iter().filter(|(_, write)| !write) {
        for path in [rig.rush_first(), stub.clone()] {
            for (proxy, bypass, expected) in [
                (b.base_url.as_str(), "", "b"),
                (a.base_url.as_str(), "127.0.0.1", "direct"),
                ("", "", "direct"),
                (a.base_url.as_str(), "", "a"),
                (b.base_url.as_str(), "", "b"),
            ] {
                let out = rig.run(
                    &path,
                    command,
                    &[
                        ("RUSH_DAEMON_DIR", dir),
                        ("RUSH_TEST_NATIVE_STUB_DIR", &actual_stub),
                        ("http_proxy", proxy),
                        ("NO_PROXY", bypass),
                    ],
                );
                assert_proxy_route(&rig, &a, &b, &out, expected);
            }
        }
    }
    std::thread::scope(|s| {
        let mut pending = Vec::new();
        for n in 0..12 {
            let (command, _) = CALLS[if n % 2 == 0 { 0 } else { 2 }];
            let (proxy, bypass, expected) = match n % 3 {
                0 => (a.base_url.as_str(), "", "a"),
                1 => (b.base_url.as_str(), "", "b"),
                _ => (a.base_url.as_str(), "127.0.0.1", "direct"),
            };
            let rig = &rig;
            pending.push(s.spawn(move || {
                let out = rig.run(
                    &rig.rush_first(),
                    command,
                    &[
                        ("RUSH_DAEMON_DIR", dir),
                        ("http_proxy", proxy),
                        ("NO_PROXY", bypass),
                    ],
                );
                let (status, stdout, stderr) = text(&out);
                assert_eq!(
                    (status, stdout.as_str(), stderr.as_str()),
                    (Some(0), expected, "")
                );
            }));
        }
        for job in pending {
            job.join().unwrap();
        }
    });
    assert_eq!(rig.sent().len(), 4);
    assert_eq!(a.take_recorded().len(), 4);
    assert_eq!(b.take_recorded().len(), 4);
}

#[cfg(target_os = "macos")]
#[test]
fn proxy_redirects_keep_origin_headers_separate_and_a_failed_transfer_does_not_poison_the_next() {
    let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "direct")) else {
        return common::skipped("no loopback");
    };
    let Some(foreign) = proxy_reply("unexpected-foreign-direct") else {
        return common::skipped("no loopback");
    };
    let target = foreign.base_url.clone();
    let Some(a) = MockServer::start(move |req| {
        if req.path.ends_with("/land") {
            return Reply::new("200 OK", "a");
        }
        let mut reply = Reply::new("302 Found", "");
        reply
            .headers
            .push(("Location".into(), format!("{target}/land")));
        reply
    }) else {
        return common::skipped("no loopback");
    };
    let Some(b) = MockServer::start(|_| {
        let mut reply = Reply::new("200 OK", "");
        reply.hang_up = true;
        reply
    }) else {
        return common::skipped("no loopback");
    };
    let daemon = proxy_daemon(&rig, "");
    let dir = daemon.dir.to_str().unwrap();
    for (command, _) in CALLS.iter().filter(|(_, write)| !write) {
        let command_with_header = format!("{command} -H 'X-Caller: only-origin'");
        let out = rig.run(
            &rig.rush_first(),
            &command_with_header,
            &[("RUSH_DAEMON_DIR", dir), ("http_proxy", &a.base_url)],
        );
        let (status, stdout, stderr) = text(&out);
        assert_eq!(
            (status, stdout.as_str(), stderr.as_str()),
            (Some(0), "a", "")
        );
        let sent = a.take_recorded();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].header("x-caller"), Some("only-origin"));
        assert!(sent[0]
            .header("authorization")
            .or_else(|| sent[0].header("private-token"))
            .is_some());
        for name in ["authorization", "private-token", "x-caller"] {
            assert!(sent[1].header(name).is_none());
        }
        assert!(foreign.take_recorded().is_empty());
        assert!(rig.sent().is_empty());
        let out = rig.run(
            &rig.rush_first(),
            command,
            &[("RUSH_DAEMON_DIR", dir), ("http_proxy", &b.base_url)],
        );
        assert_ne!(out.status.code(), Some(0));
        assert_eq!(b.take_recorded().len(), 1);
        let out = rig.run(&rig.rush_first(), command, &[("RUSH_DAEMON_DIR", dir)]);
        assert_proxy_route(&rig, &a, &b, &out, "direct");
    }
}

#[cfg(target_os = "macos")]
fn check_http_proxy_scheme(command: &str, scheme: &str) {
    let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "direct")) else {
        return common::skipped("no loopback");
    };
    let (Some(a), Some(b)) = (proxy_reply("a"), proxy_reply("b")) else {
        return common::skipped("no loopback");
    };
    let proxy = format!("{scheme}://{}", a.base_url.trim_start_matches("http://"));
    let daemon = proxy_daemon(&rig, "");
    for dir in [
        rig.sub("no-daemon"),
        daemon.dir.to_str().unwrap().to_owned(),
    ] {
        let out = rig.run(
            &rig.rush_first(),
            command,
            &[("RUSH_DAEMON_DIR", &dir), ("http_proxy", &proxy)],
        );
        assert_proxy_route(&rig, &a, &b, &out, "a");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn gh_accepts_uppercase_http_proxy_scheme() {
    check_http_proxy_scheme(CALLS[0].0, "HTTP");
}

#[cfg(target_os = "macos")]
#[test]
fn gh_accepts_mixed_case_http_proxy_scheme() {
    check_http_proxy_scheme(CALLS[0].0, "HtTp");
}

#[cfg(target_os = "macos")]
#[test]
fn glab_accepts_uppercase_http_proxy_scheme() {
    check_http_proxy_scheme(CALLS[2].0, "HTTP");
}

#[cfg(target_os = "macos")]
#[test]
fn glab_accepts_mixed_case_http_proxy_scheme() {
    check_http_proxy_scheme(CALLS[2].0, "HtTp");
}

#[cfg(target_os = "macos")]
#[test]
fn unsupported_proxy_config_is_rejected_before_an_http_transfer() {
    let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "direct")) else {
        return common::skipped("no loopback");
    };
    let Some(proxy) = proxy_reply("proxy") else {
        return common::skipped("no loopback");
    };
    let daemon = proxy_daemon(&rig, "");
    let dir = daemon.dir.to_str().unwrap();
    for (command, _) in CALLS.iter().filter(|(_, write)| !write) {
        for value in [
            format!(
                "http://fake-user:fake-password@{}",
                proxy.base_url.trim_start_matches("http://")
            ),
            format!("socks5://{}", proxy.base_url.trim_start_matches("http://")),
            format!(
                "HTTP://fake-user:fake-password@{}",
                proxy.base_url.trim_start_matches("http://")
            ),
            format!("HtTpS://{}", proxy.base_url.trim_start_matches("http://")),
            format!(
                "HTTP://{}/path",
                proxy.base_url.trim_start_matches("http://")
            ),
        ] {
            for where_dir in [rig.sub("no-daemon"), dir.to_string()] {
                let out = rig.run(
                    &rig.rush_first(),
                    command,
                    &[("RUSH_DAEMON_DIR", &where_dir), ("http_proxy", &value)],
                );
                let (status, stdout, stderr) = text(&out);
                assert_eq!((status, stdout.as_str()), (Some(1), ""));
                assert!(
                    !stderr.contains("fake-user")
                        && !stderr.contains("fake-password")
                        && !stderr.contains(&value)
                );
                assert!(rig.sent().is_empty() && proxy.take_recorded().is_empty());
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_proxy_redirect_selects_the_https_proxy_without_forwarding_origin_credentials() {
    let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "direct")) else {
        return common::skipped("no loopback");
    };
    let https_target = rig.server.base_url.replacen("http://", "https://", 1);
    let host = https_target.trim_start_matches("https://").to_owned();
    let Some(a) = MockServer::start(move |_| {
        let mut reply = Reply::new("302 Found", "");
        reply
            .headers
            .push(("Location".into(), format!("{https_target}/land")));
        reply
    }) else {
        return common::skipped("no loopback");
    };
    let Some(b) = MockServer::start(|_| Reply::new("403 Forbidden", "no tunnel")) else {
        return common::skipped("no loopback");
    };
    let daemon = proxy_daemon(&rig, "");
    let dir = daemon.dir.to_str().unwrap();
    for (command, _) in CALLS.iter().filter(|(_, write)| !write) {
        let out = rig.run(
            &rig.rush_first(),
            command,
            &[
                ("RUSH_DAEMON_DIR", dir),
                ("http_proxy", &a.base_url),
                ("HTTPS_PROXY", &b.base_url),
            ],
        );
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(a.take_recorded().len(), 1);
        let sent = b.take_recorded();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].method.as_str(), sent[0].path.as_str()),
            ("CONNECT", host.as_str())
        );
        assert!(sent[0].header("authorization").is_none());
        assert!(sent[0].header("private-token").is_none());
        assert!(rig.sent().is_empty());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn an_unanswered_write_through_the_callers_proxy_is_sent_once() {
    let Some(rig) = Rig::with_reply(|_| Reply::new("200 OK", "direct")) else {
        return common::skipped("no loopback");
    };
    let Some(proxy) = MockServer::start(|_| {
        let mut reply = Reply::new("200 OK", "");
        reply.hang_up = true;
        reply
    }) else {
        return common::skipped("no loopback");
    };
    let daemon = proxy_daemon(&rig, "");
    let dir = daemon.dir.to_str().unwrap();
    let stub = rig.sub("stub");
    for command in [
        "gh api -X POST repos/acme/demo/issues",
        "glab api -X POST projects/1/issues",
    ] {
        for path in [rig.rush_first(), format!("{stub}:{SYSTEM}")] {
            let out = rig.run(
                &path,
                command,
                &[
                    ("RUSH_DAEMON_DIR", dir),
                    ("http_proxy", &proxy.base_url),
                    ("RUSH_TEST_NATIVE_STUB_DIR", &stub),
                ],
            );
            let (status, stdout, stderr) = text(&out);
            assert_eq!((status, stdout.as_str()), (Some(1), ""));
            assert!(stderr.contains("write may already have happened"));
            let sent = proxy.take_recorded();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].method, "POST");
            assert!(rig.sent().is_empty());
        }
    }
}
