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
        let server = MockServer::start(move |req: &RecordedReq| {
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
        })?;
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
    let daemon = DaemonGuard::start(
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
    let daemon = DaemonGuard::start(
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
            DaemonGuard::start(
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
            DaemonGuard::start(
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
