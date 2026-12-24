//! Issue 284: `SHELL` is the bash (or sh) shim, and Claude Code starts the prefix in it.
//! The outer text has the rm-guard probe of the request in quotes. The shim must know the
//! text, and leave the look at the request to `rush-agent`.
//!
//! Every guarded program is a stand-in that writes a log. `-l` sets `PATH` anew, so it is
//! only used for requests that start none.

mod common;

use common::guard::{Env, Seen};
use common::{Fixture, RUSH};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

/// What Claude Code puts before the prefix: 2.1.358, 2.1.348, and nothing.
const RESTORE: [&str; 3] = [
    r#"${BASH_VERSINFO+false}${ZSH_VERSION+false} || { \builtin [ "$PWD" = "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin [ ! -d "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin cd -P -- "$__CLAUDE_CC_RETURN_TO" >/dev/null || \builtin exit 126; \builtin unset -v __CLAUDE_CC_RETURN_TO; }; "#,
    r#"\builtin [ "$PWD" = "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin [ ! -d "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin cd -P -- "$__CLAUDE_CC_RETURN_TO" >/dev/null || \builtin exit 126; \builtin unset -v __CLAUDE_CC_RETURN_TO; "#,
    "",
];
const OUTER: &str = "the outer shell of a tool request";

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r#"'"'"'"#))
}

struct Case {
    fx: Fixture,
}

impl Case {
    fn new(name: &str) -> Case {
        let c = Case {
            fx: Fixture::new(&format!("284-{name}")),
        };
        for dir in [
            "work/.git",
            "start",
            "shims",
            "bin",
            "other",
            "trash",
            "shell-snapshots",
            "rm-guard/0123456789abcdef",
        ] {
            fs::create_dir_all(c.fx.dir.join(dir)).unwrap();
        }
        for name in ["zsh", "bash", "sh", "rush-agent"] {
            symlink(RUSH, c.fx.dir.join("shims").join(name)).unwrap();
        }
        // the probe of Claude Code, the guarded programs, and a prefix that is not rush
        for name in [
            "rm-guard/0123456789abcdef/rm",
            "bin/rm",
            "bin/rmdir",
            "bin/sudo",
            "other/rush-agent",
        ] {
            let file = c.fx.dir.join(name);
            let log = c.path("ran.log");
            fs::write(&file, format!("#!/bin/sh\necho {name} \"$#\" >> {log}\n")).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(c.fx.dir.join("marker"), "keep").unwrap();
        for shell in ["bash", "zsh"] {
            fs::write(
                c.path(&format!("shell-snapshots/snapshot-{shell}-1-r.sh")),
                format!("export PATH='{}'\n", c.search()),
            )
            .unwrap();
        }
        fs::write(c.path("evil.sh"), format!("{} true\n", c.path("bin/sudo"))).unwrap();
        c
    }

    fn path(&self, name: &str) -> String {
        self.fx.dir.join(name).to_str().unwrap().to_string()
    }

    fn search(&self) -> String {
        format!("{}:/usr/bin:/bin", self.path("bin"))
    }

    /// The request as `rush-agent` gets it, with the probe.
    fn inner(&self, command: &str) -> String {
        let g = self.path("rm-guard/0123456789abcdef");
        format!(
            r#"{{ \builtin shopt -u extglob failglob || \builtin setopt NO_EXTENDED_GLOB; }} >/dev/null 2>&1 || true && {{ {{ \builtin test -x {g}/rm && PATH="/bin:${{PATH-}}" {g}/rm -f >/dev/null && \builtin test -x /bin/sh && \builtin export PATH={g}"${{PATH:+:$PATH}}" && \builtin shopt -s checkhash; }} 2>/dev/null || :; }} && eval {} < /dev/null && pwd -P >| {}"#,
            quote(command),
            self.path("cwd")
        )
    }

    /// The same with a snapshot of `shell`.
    fn with_snapshot(&self, shell: &str, command: &str) -> String {
        let file = self.path(&format!("shell-snapshots/snapshot-{shell}-1-r.sh"));
        format!(
            "source {file} 2>/dev/null || true && {}",
            self.inner(command)
        )
    }

    fn outer(&self, restore: &str, inner: &str) -> String {
        let prefix = quote(&self.path("shims/rush-agent"));
        format!("{restore}{prefix} {}", quote(inner))
    }

    /// Runs `program` with `SHELL` set to the shim `shell`.
    fn run_as(&self, program: &str, shell: &str, args: &[&str]) -> Seen {
        let mut c = common::command(program);
        c.args(args)
            .current_dir(self.path("start"))
            .env("HOME", &self.fx.dir)
            .env("ZDOTDIR", &self.fx.dir)
            .env("TMPDIR", &self.fx.dir)
            .env("PWD", self.path("start"))
            .env("LC_ALL", "C")
            .env("PATH", self.search())
            .env("SHELL", self.path(&format!("shims/{shell}")))
            .env("CLAUDE_CODE_SHELL_PREFIX", self.path("shims/rush-agent"))
            .env("__CLAUDE_CC_RETURN_TO", self.path("work"))
            .env("RUSH_SHIM_DIR", self.path("shims"))
            .env("RUSH_DAEMON_DIR", self.path("none"))
            .env("RUSH_TRASH_DIR", self.path("trash"))
            .env("RUSH_AGENT_TRACE", self.path("trace"))
            .env_remove("BASH_ENV")
            .env_remove("ENV");
        Env::output(c)
    }

    fn run(&self, shell: &str, args: &[&str]) -> Seen {
        self.run_as(&self.path(&format!("shims/{shell}")), shell, args)
    }

    /// Reads a file and removes it, for the next run.
    fn take(&self, name: &str) -> String {
        let text = fs::read_to_string(self.path(name)).unwrap_or_default();
        let _ = fs::remove_file(self.path(name));
        text
    }

    fn physical(&self, name: &str) -> String {
        let dir = fs::canonicalize(self.path(name)).unwrap();
        format!("{}\n", dir.display())
    }
}

const PROBE: &str = "rm-guard/0123456789abcdef/rm 1\n";

#[test]
fn a_request_runs_once_behind_a_bash_or_sh_shim() {
    let c = Case::new("runs");
    for shell in ["bash", "sh"] {
        for (at, restore) in RESTORE.iter().enumerate() {
            for flags in [&["-c"][..], &["-c", "-l"]] {
                let place = format!("{shell} {flags:?} restore {at}");
                for (command, want) in [("true", ""), ("echo rm; echo a >> $HOME/count", "rm\n")] {
                    let outer = c.outer(restore, &c.inner(command));
                    let seen = c.run(shell, &[flags, &[&outer]].concat());
                    assert_eq!(seen.code, Some(0), "{place}: {}", seen.stderr);
                    assert_eq!(seen.stdout, want, "{place}");
                    assert_eq!(c.take("ran.log"), PROBE, "{place}");
                    let trace = c.take("trace");
                    assert_eq!(trace, format!("{shell}\t{OUTER}\nrush\t\n"), "{place}");
                    let dir = if restore.is_empty() { "start" } else { "work" };
                    assert_eq!(c.take("cwd"), c.physical(dir), "{place}");
                }
                assert_eq!(c.take("count"), "a\n", "{place}");
            }
        }
    }
}

/// The prefix that `rush` itself writes to the settings.
#[test]
fn the_prefix_can_be_an_option_of_rush() {
    let c = Case::new("option");
    let inner = quote(&c.inner("echo rm"));
    for program in [RUSH.to_string(), quote(RUSH)] {
        let outer = format!("{}{program} --agent-prefix {inner}", RESTORE[0]);
        let seen = c.run("bash", &["-c", &outer]);
        assert_eq!((seen.code, seen.stdout.as_str()), (Some(0), "rm\n"));
        assert_eq!(c.take("ran.log"), PROBE);
    }
}

#[test]
fn the_result_is_that_of_bash() {
    let c = Case::new("same");
    for command in [
        "true",
        "exit 3",
        "echo rm; echo err >&2; false",
        r#"v="a b"; for i in $v; do echo "$i"; done"#,
        "a=(x y); echo ${a[1]}",
        "cd .. && echo 'it'\"'\"'s' rm",
    ] {
        let inner = c.with_snapshot("bash", command);
        let there = r#"cd "$__CLAUDE_CC_RETURN_TO"; unset -v __CLAUDE_CC_RETURN_TO; "#;
        let want = c.run_as("/bin/bash", "bash", &["-c", &format!("{there}{inner}")]);
        let want_cwd = c.take("cwd");
        assert_eq!(c.take("ran.log"), PROBE);
        for shell in ["bash", "sh"] {
            let _ = c.take("trace");
            let seen = c.run(shell, &["-c", &c.outer(RESTORE[0], &inner)]);
            assert_eq!(
                (seen.code, &seen.stdout, &seen.stderr),
                (want.code, &want.stdout, &want.stderr),
                "{shell}: {command}"
            );
            assert_eq!(c.take("cwd"), want_cwd, "{shell}: {command}");
            assert_eq!(c.take("ran.log"), PROBE, "{shell}: {command}");
        }
    }
}

/// `rush-agent` checks the request, as behind the zsh shim.
#[test]
fn the_guard_checks_the_request() {
    for (command, code, moved) in [
        ("rm ../marker", 0, true),
        ("sudo true", 126, false),
        ("rm ../trash/saved", 126, false),
        ("typeset -u v=a; rm \"$HOME/marker\"", 126, false),
        ("eval \"$X\" # rm", 126, false),
    ] {
        let mut results = Vec::new();
        for shell in ["zsh", "bash", "sh"] {
            let c = Case::new("guard");
            fs::write(c.path("trash/saved"), "saved").unwrap();
            let seen = c.run(shell, &["-c", &c.outer(RESTORE[0], &c.inner(command))]);
            assert_eq!(seen.code, Some(code), "{shell}: {command}: {}", seen.stderr);
            // only the probe can run, and only when the request does
            let ran = if code == 0 { PROBE } else { "" };
            assert_eq!(c.take("ran.log"), ran, "{shell}: {command}");
            assert_eq!(c.fx.dir.join("marker").exists(), !moved, "{shell}");
            let at = if moved { "trash/marker" } else { "marker" };
            assert_eq!(c.take(at), "keep", "{shell}: {command}");
            assert_eq!(c.take("trash/saved"), "saved", "{shell}: {command}");
            let trace = c.take("trace");
            let (first, rest) = trace.split_once('\n').unwrap();
            assert_eq!(first, format!("{shell}\t{OUTER}"), "{command}");
            let physical = fs::canonicalize(&c.fx.dir).unwrap();
            let hide = |s: &str| {
                s.replace(physical.to_str().unwrap(), "<DIR>")
                    .replace(c.fx.dir.to_str().unwrap(), "<DIR>")
            };
            results.push((seen.stdout.clone(), hide(&seen.stderr), hide(rest)));
        }
        assert_eq!(results[0], results[1], "{command}");
        assert_eq!(results[0], results[2], "{command}");
    }
}

/// rush has no rules of bash, so it cannot move the file while bash runs the request.
#[test]
fn a_deletion_that_bash_would_run_is_denied() {
    for command in ["rm ../marker", "rmdir \"$HOME/start\"", "sudo true"] {
        let c = Case::new("snapshot");
        let inner = c.with_snapshot("bash", command);
        let seen = c.run("bash", &["-c", &c.outer(RESTORE[0], &inner)]);
        assert_eq!(seen.code, Some(126), "{command}: {}", seen.stderr);
        assert!(seen.stderr.starts_with("rush: guard: not run: "));
        assert!(c.take("trace").starts_with(&format!("bash\t{OUTER}\n")));
        assert_eq!(c.take("ran.log"), "", "{command}");
        assert_eq!(c.take("marker"), "keep");
        assert!(c.fx.dir.join("start").is_dir());
    }
}

/// Any other text has the usual rules, and those do not let a text with `rm` pass when
/// they cannot read all of it.
#[test]
fn a_text_that_is_not_the_outer_shell_has_the_usual_rules() {
    let c = Case::new("lookalike");
    let sudo = format!("{} true", c.path("bin/sudo"));
    let inner = c.inner("true");
    let good = c.outer(RESTORE[0], &inner);
    let agent = quote(&c.path("shims/rush-agent"));
    let with_inner = |inner: &str| c.outer(RESTORE[0], inner);
    let texts = [
        // one more command
        format!("{sudo}; {good}"),
        format!("{sudo}\n{good}"),
        format!("{good}; {sudo}"),
        format!("{good} && {sudo}"),
        format!("{good} | {sudo}"),
        format!("{good} & {sudo}"),
        format!("{good}\n{sudo}"),
        format!("{good} $({sudo})"),
        format!("{good}\"$({sudo})\""),
        format!("{good} > {}", c.path("written")),
        format!("{good} 'more'"),
        format!("X=\"$({sudo})\" {}", c.outer("", &inner)),
        // a change in the part that restores the directory
        good.replacen("|| {", &format!("|| {{ {sudo};"), 1),
        good.replacen("exit 126;", &format!("exit 126; {sudo};"), 1),
        good.replacen("; }; ", &format!("; }}; {sudo}; "), 1),
        good.replacen("\"$__CLAUDE_CC_RETURN_TO\"", &format!("\"$({sudo})\""), 1),
        // the prefix is not this rush, or is not a plain path
        good.replacen("shims/rush-agent", "other/rush-agent", 1),
        good.replacen("shims/rush-agent", "shims/none", 1),
        good.replacen("shims/rush-agent", "shims/bash", 1),
        good.replacen(&agent, "../shims/rush-agent", 1),
        good.replacen(&agent, "rush-agent", 1),
        good.replacen(&agent, &format!("{}/shims/rush-agen?", c.path(".")), 1),
        good.replacen(&agent, "\"$HOME/shims/rush-agent\"", 1),
        good.replacen(&agent, &format!("{agent} --agent-prefix"), 1),
        good.replacen(&agent, &format!("{sudo} {agent}"), 1),
        // rush-agent does not know the form, so it would not look at the command
        with_inner(&format!("{sudo}; {inner}")),
        with_inner(&format!("{inner}; {sudo}")),
        with_inner(&inner.replacen("|| :; }", &format!("|| {sudo}; }}"), 1)),
        // rush-agent would not look at these parts before it gives them to bash
        with_inner(&format!("export A=\"$({sudo})\" && {inner}")),
        with_inner(&format!(
            "source {} 2>/dev/null || true && {inner}",
            c.path("evil.sh")
        )),
        with_inner(&format!(
            "source {} 2>/dev/null || true && {inner}",
            c.path("shell-snapshots/../evil.sh")
        )),
        // the request is not one literal string
        format!("{}{agent} \"$(echo {})\"", RESTORE[0], quote(&inner)),
        format!("{}{agent} $X{}", RESTORE[0], quote(&inner)),
    ];
    for shell in ["bash", "sh"] {
        for text in &texts {
            assert_ne!(*text, good);
            let seen = c.run(shell, &["-c", text]);
            assert_eq!(seen.code, Some(126), "{shell}: {text}: {}", seen.stderr);
            assert!(seen.stderr.starts_with("rush: guard: not run: "), "{text}");
            assert_eq!(c.take("ran.log"), "", "{shell}: {text}");
            assert!(!c.fx.dir.join("cwd").exists(), "{shell}: {text}");
            assert!(!c.fx.dir.join("written").exists(), "{shell}: {text}");
            let trace = c.take("trace");
            assert!(trace.starts_with("blocked\t"), "{shell}: {text}: {trace}");
        }
        // the known text, but not the call of Claude Code
        for args in [
            &["-c", good.as_str(), "name"][..],
            &["-e", "-c", good.as_str()],
            &["-c", "-e", good.as_str()],
        ] {
            let seen = c.run(shell, args);
            assert_eq!(seen.code, Some(126), "{shell}: {}", seen.stderr);
            assert_eq!(c.take("ran.log"), "");
        }
        // a plain command is still read by the shim
        let seen = c.run(shell, &["-c", "sudo true"]);
        assert_eq!(seen.code, Some(126));
        let _ = c.take("trace");
        let seen = c.run(shell, &["-c", "echo a"]);
        assert_eq!(seen.stdout, "a\n");
        assert_eq!(c.take("trace"), format!("rush\t{shell}\n"));
        assert_eq!(c.take("ran.log"), "");
    }
}
