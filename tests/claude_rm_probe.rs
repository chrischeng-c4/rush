//! Claude Code 2.1.348. The probe has no file operand. Only the evaluated
//! command asks to remove our disposable fixture. A stub records any handoff.
mod common;
use common::{Fixture, RUSH};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::Output;

struct Case {
    fx: Fixture,
    guard: String,
}

impl Case {
    fn new(name: &str) -> Self {
        let fx = Fixture::new(name);
        let d = &fx.dir;
        for sub in [
            "repo/.git",
            "shims",
            "bin",
            "rm-guard/0123456789abcdef",
            "trash",
        ] {
            fs::create_dir_all(d.join(sub)).unwrap();
        }
        for shim in ["rush-agent", "zsh"] {
            symlink(RUSH, d.join("shims").join(shim)).unwrap();
        }
        let dir = d.join("rm-guard/0123456789abcdef");
        let probe = dir.join("rm");
        fs::write(
            &probe,
            r#"#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = -f ]; then
    printf '%s\n' "$PATH" >> "$HOME/probes"
    echo probe-stdout
    echo probe-stderr >&2
    exit "$PROBE_STATUS"
fi
echo unexpected >> "$HOME/handoffs"
exit 93
"#,
        )
        .unwrap();
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&probe, d.join("bin/rm")).unwrap();
        fs::write(d.join("marker"), "keep").unwrap();
        fs::write(d.join("trash/existing"), "saved").unwrap();
        Self {
            guard: dir.display().to_string(),
            fx,
        }
    }
    fn inv(&self, cmd: &str) -> String {
        let g = &self.guard;
        format!(
            r#"export PATH="$HOME/bin:$PATH"
: && {{ \builtin shopt -u extglob failglob || \builtin setopt NO_EXTENDED_GLOB; }} >/dev/null 2>&1 || true && {{ {{ \builtin test -x {g}/rm && PATH="/bin:${{PATH-}}" {g}/rm -f >/dev/null && \builtin test -x /bin/sh && \builtin export PATH={g}"${{PATH:+:$PATH}}" && \builtin shopt -s checkhash; }} 2>/dev/null || :; }} && eval '{cmd}' < /dev/null && pwd -P >| {}/cwd"#,
            self.fx.dir.display()
        )
    }
    fn run(&self, route: &str, inv: &str, status: &str) -> Output {
        let d = &self.fx.dir;
        let mut p = match route {
            "coverage" => {
                let mut p = common::command(RUSH);
                p.args(["--agent-coverage", inv]);
                p
            }
            "prefix" | "compare" => {
                let mut p = common::command(d.join("shims/rush-agent"));
                p.arg(inv);
                p
            }
            "shim" => {
                let mut p = common::command(d.join("shims/zsh"));
                p.args(["-c", inv]);
                p
            }
            "outer" => {
                let mut p = common::command(d.join("shims/zsh"));
                let cmd = format!(
                    r#"\builtin [ "$PWD" = "${{__CLAUDE_CC_RETURN_TO-}}" ] || \builtin [ ! -d "${{__CLAUDE_CC_RETURN_TO-}}" ] || \builtin cd -P -- "$__CLAUDE_CC_RETURN_TO" >/dev/null || \builtin exit 126; \builtin unset -v __CLAUDE_CC_RETURN_TO; {}/shims/rush-agent '{}'"#,
                    d.display(),
                    inv.replace('\'', "'\"'\"'")
                );
                p.args(["-c", "-l", &cmd]);
                p
            }
            "zsh" => {
                let mut p = common::command("/bin/zsh");
                p.args(["-c", inv]);
                p
            }
            _ => unreachable!(),
        };
        common::isolated(&mut p)
            .current_dir(d.join("repo"))
            .env("HOME", d)
            .env("ZDOTDIR", d)
            .env("TMPDIR", d)
            .env("PWD", d.join("repo"))
            .env("__CLAUDE_CC_RETURN_TO", d.join("repo"))
            .env("LC_ALL", "C")
            .env("PROBE_STATUS", status)
            .env(
                "RUSH_AGENT_COMPARE",
                if route == "compare" { "1" } else { "0" },
            )
            .env("RUSH_DAEMON_DIR", d.join("disabled"))
            .env("RUSH_TRASH_DIR", d.join("trash"))
            .env("RUSH_SHIM_DIR", d.join("shims"))
            .env("SHELL", d.join("shims/zsh"))
            .env("RUSH_LOGIN_SHELL", "/bin/zsh")
            .env("RUSH_AGENT_TRACE", d.join("trace"))
            .env("PATH", format!("{}/bin:/usr/bin:/bin", d.display()))
            .output()
            .unwrap()
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.fx.dir.join(name)).unwrap_or_default()
    }
}

#[test]
fn probe_does_not_replace_the_trash_policy() {
    for route in ["outer", "prefix", "shim"] {
        for status in ["0", "7"] {
            let c = Case::new(&format!("probe-trash-{route}-{status}"));
            let out = c.run(route, &c.inv("rm ../marker"), status);
            assert!(
                out.status.success(),
                "{route}: {out:?}, trace={}",
                c.read("trace")
            );
            assert_eq!(c.read("trash/marker"), "keep");
            assert!(!c.fx.dir.join("marker").exists());
            assert_eq!(c.read("probes").lines().count(), 1);
            assert_eq!(c.read("handoffs"), "");
            assert!(String::from_utf8_lossy(&out.stderr).contains("rush: trash: moved"));
            // The invocation records pwd -P, even when TMPDIR starts with a symlink.
            let physical = fs::canonicalize(c.fx.dir.join("repo")).unwrap();
            assert_eq!(c.read("cwd"), format!("{}\n", physical.display()));
        }
    }
}

#[test]
fn command_substitution_honors_trash_even_with_a_builtin_rm() {
    for invalid in [true, false] {
        let fx = Fixture::new("020-subst");
        let d = &fx.dir;
        let repo = d.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let trash = d.join("isolated-trash");
        let cmd = if invalid {
            // A failed Trash setup must still be reported for a missing
            // target. No deletable operand is needed to expose a bypass.
            fs::write(&trash, "not a directory").unwrap();
            "out=$(rm -f ../missing)"
        } else {
            fs::write(d.join("marker"), "recoverable").unwrap();
            "out=$(rm ../marker)"
        };
        let invocation = format!("eval '{cmd}' < /dev/null && pwd -P >| {}/cwd", d.display());
        let result = common::isolated(&mut common::command(RUSH))
            .args(["--agent-prefix", &invocation])
            .current_dir(&repo)
            .env("PWD", &repo)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", d)
            .env("ZDOTDIR", d)
            .env("TMPDIR", d)
            .env("RUSH_DAEMON_DIR", d.join("disabled"))
            .env("RUSH_TRASH_DIR", &trash)
            .env("RUSH_TOOL_STRICT", "1")
            .env("RUSH_AGENT_COMPARE", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(result.stdout.is_empty());
        if invalid {
            assert_eq!(result.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains("cannot create Trash directory"));
            assert_eq!(fs::read(&trash).unwrap(), b"not a directory");
        } else {
            assert_eq!(result.status.code(), Some(0), "{stderr}");
            assert_eq!(stderr.matches("rush: trash: moved").count(), 1);
            assert_eq!(fs::read(trash.join("marker")).unwrap(), b"recoverable");
            assert!(!d.join("marker").exists());
        }
    }
}

#[test]
fn recognized_invocation_preserves_the_protected_target() {
    let c = Case::new("probe-deny");
    let o = c.run("outer", &c.inv("rm ../trash/existing"), "0");
    assert_eq!(o.status.code(), Some(126));
    assert_eq!(c.read("trash/existing"), "saved");
    assert_eq!(c.read("handoffs"), "");
    assert_eq!(c.read("probes"), "");
}

#[test]
fn probe_classification_does_not_execute_anything() {
    let c = Case::new("probe-dry");
    let i = c.inv("true");
    let dry = |s: &str| String::from_utf8(c.run("coverage", s, "0").stdout).unwrap();
    assert!(dry(&i).starts_with("route=rush\nreason=ok\n"));
    for bad in [
        i.replace("/rm -f ", "/rm -f extra "),
        i.replace("/rm -f ", "/other/rm -f "),
        i.replace("/bin:", "/sbin:"),
        i.replace("-f >/dev/null", "-f"),
        i.replace(" -f ", " -r "),
        i.replace("-f >/dev/null", "-f >/dev/null && true"),
        i.replace("/rm-guard/", "/other/"),
        i.replace("/rm-guard/", "/../rm-guard/"),
        i.replace("0123456789abcdef", "*"),
    ] {
        assert!(dry(&bad).contains("reason=unknown-invocation-form\n"));
    }
    assert_eq!(c.read("probes"), "");
    assert_eq!(c.read("handoffs"), "");
    assert!(!c.fx.dir.join("cwd").exists());
}

#[test]
fn unverified_preambles_cannot_start_the_probe_or_a_pipeline_in_dry_run() {
    let c = Case::new("probe-preflight");
    let body = c.inv("find data -type f -print0 | xargs -0 jq -r .name");
    for prefix in [
        "cd first second && ",
        "unset SAMPLE; echo wrong && ",
        "export SAMPLE=ok\n: malformed && ",
        r#"{ \builtin test -n "${A-}" || \builtin export B=value; } && "#,
        r#"{ \builtin test -n "${bad-name-}" || \builtin export bad-name=value; } && "#,
        r#"\builtin setopt NO_EXTENDED_GLOB; echo wrong 2>/dev/null || true && "#,
        r#"{ \builtin setopt NO_EXTENDED_GLOB || echo wrong; } 2>/dev/null || true && "#,
    ] {
        let inv = format!("{prefix}{body}");
        let output = c.run("coverage", &inv, "0");
        let report = String::from_utf8(output.stdout).unwrap();
        assert!(report.starts_with("route=zsh\n"), "{prefix} {report}");
        assert!(!report.contains("data"));
    }
    assert!(c.read("probes").is_empty());
    assert!(c.read("handoffs").is_empty());
    assert!(!c.fx.dir.join("cwd").exists());
}

#[test]
fn failed_directory_change_stops_before_the_probe_and_pipeline() {
    for route in ["prefix", "shim"] {
        let c = Case::new("probe-failed-cd");
        let inv = format!("cd absent && {}", c.inv("echo unexpected | cat"));
        let o = c.run(route, &inv, "0");
        assert_eq!(o.status.code(), Some(1), "{route}: {o:?}");
        assert!(o.stdout.is_empty());
        assert!(String::from_utf8_lossy(&o.stderr).contains("absent"));
        assert!(c.read("probes").is_empty());
        assert!(!c.fx.dir.join("cwd").exists());
    }
}

#[test]
fn unsupported_body_falls_back_before_any_probe() {
    let c = Case::new("probe-fallback");
    let out = c.run("prefix", &c.inv("arr=(first second); echo $arr[2]"), "0");
    assert!(out.status.success());
    assert_eq!(out.stdout, b"second\n");
    assert!(c.read("trace").starts_with("zsh\t"));
    assert_eq!(c.read("probes").lines().count(), 1);
    assert!(c.read("handoffs").is_empty());
}

#[test]
fn successful_and_failed_probes_match_zsh() {
    for status in ["0", "7"] {
        let c = Case::new(&format!("probe-path-{status}"));
        let inv = c.inv("printf \"%s\\n\" \"$PATH\"");
        let z = c.run("zsh", &inv, status);
        let expected = c.read("probes");
        assert!(expected.starts_with("/bin:"));
        for (n, route) in ["prefix", "shim"].iter().enumerate() {
            let r = c.run(route, &inv, status);
            assert_eq!(
                (&r.status, &r.stdout, &r.stderr),
                (&z.status, &z.stdout, &z.stderr)
            );
            assert_eq!(c.read("probes"), expected.repeat(n + 2));
            assert_eq!(
                c.read("trace").lines().last().unwrap().split('\t').next(),
                Some("rush")
            );
        }
    }
}

#[test]
fn compare_never_replays_the_executable_probe() {
    let c = Case::new("probe-once");
    let out = c.run("compare", &c.inv("true"), "0");
    assert!(out.status.success());
    assert_eq!(c.read("probes").lines().count(), 1);
    assert!(c.read("trace").starts_with("rush\t"));
}

#[test]
fn missing_or_nonexecutable_probe_does_not_change_path() {
    for missing in [false, true] {
        let c = Case::new("probe-missing");
        let bin = c.fx.dir.join("rm-guard/0123456789abcdef/rm");
        if missing {
            fs::rename(&bin, bin.with_extension("off")).unwrap();
        } else {
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let inv = c.inv("echo \"$PATH\"");
        let z = c.run("zsh", &inv, "0");
        let r = c.run("prefix", &inv, "0");
        assert_eq!(
            (r.status, r.stdout, r.stderr),
            (z.status, z.stdout, z.stderr)
        );
        assert!(c.read("trace").starts_with("rush\t"));
        assert_eq!(c.read("probes"), "");
    }
}
