//! What the guard says when it denies a command (#96), and that the denials stay.
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every target is in a temporary directory.

mod common;
use common::{Fixture, Out, Sandbox, RUSH};

struct Env {
    fx: Fixture,
    sb: Sandbox,
}

/// How the command reaches rush.
#[derive(Clone, Copy, Debug)]
enum Form {
    /// The string of the Bash tool of Claude Code.
    Bash,
    /// A command that is not from the Bash tool: `rush --agent-prefix 'cmd'`.
    Direct,
}

const FORMS: [Form; 2] = [Form::Bash, Form::Direct];

impl Env {
    fn new(name: &str) -> Env {
        let fx = Fixture::new(name);
        let sb = Sandbox::new(&fx.dir);
        std::fs::create_dir_all(fx.dir.join("shell-snapshots")).unwrap();
        std::fs::write(
            fx.dir.join("shell-snapshots/snapshot-zsh-1-msg.sh"),
            format!("export PATH='{}'\n", sb.stand_ins.path()),
        )
        .unwrap();
        Env { fx, sb }
    }

    fn run(&self, form: Form, cmd: &str, extra: &[(&str, &str)]) -> Out {
        let inv = match form {
            Form::Direct => cmd.to_string(),
            Form::Bash => format!(
                "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL \
                 2>/dev/null || true && eval '{}' < /dev/null && pwd -P >| {}",
                self.fx
                    .dir
                    .join("shell-snapshots/snapshot-zsh-1-msg.sh")
                    .display(),
                cmd.replace('\'', "'\"'\"'"),
                self.fx.dir.join("cwd-out").display()
            ),
        };
        let mut c = self.sb.command(RUSH);
        c.args(["--agent-prefix", &inv])
            .stdin(std::process::Stdio::null());
        for (k, v) in extra {
            c.env(k, v);
        }
        let o = c.output().unwrap();
        Out {
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            code: o.status.code().unwrap_or(-1),
        }
    }

    /// Denied, with one line on standard error, and nothing ran.
    fn denied(&self, form: Form, cmd: &str) -> String {
        let o = self.run(form, cmd, &[]);
        assert_eq!(o.code, 126, "{form:?} {cmd:?}: {:?}", o.stderr);
        assert!(
            o.stderr.starts_with("rush: guard: not run: "),
            "{form:?} {cmd:?}: {:?}",
            o.stderr
        );
        assert_eq!(
            o.stderr.matches('\n').count(),
            1,
            "{form:?} {cmd:?}: {:?}",
            o.stderr
        );
        self.sb.assert_untouched();
        o.stderr
    }
}

#[test]
fn reset_hard_names_keep() {
    let env = Env::new("msg-reset");
    for form in FORMS {
        let msg = env.denied(form, "git reset --hard HEAD~1");
        assert!(msg.contains("`git reset --keep'"), "{msg:?}");
        // --keep still moves the branch: the message must not promise more
        assert!(msg.contains("the branch still moves"), "{msg:?}");
    }
}

#[test]
fn clean_force_names_dry_run() {
    let env = Env::new("msg-clean");
    for form in FORMS {
        let msg = env.denied(form, "git clean -fd");
        assert!(msg.contains("`git clean -n'"), "{msg:?}");
    }
}

#[test]
fn hints_keep_the_json_format() {
    let env = Env::new("msg-json");
    for (cmd, hint) in [
        ("git reset --hard", "git reset --keep"),
        ("git clean -f", "git clean -n"),
        ("echo git clean; cat <(echo a)", "process substitution"),
    ] {
        let o = env.run(Form::Bash, cmd, &[("RUSH_AGENT_ERRORS", "json")]);
        assert_eq!(o.code, 126, "{cmd:?}: {:?}", o.stderr);
        assert_eq!(o.stderr.matches('\n').count(), 1, "{:?}", o.stderr);
        let line = o.stderr.trim_end();
        assert!(
            line.starts_with(r#"{"source":"rush","error":"guard_denied","reason":""#),
            "{line:?}"
        );
        assert!(line.ends_with("\"}"), "{line:?}");
        assert!(line.contains(hint), "{line:?}");
    }
    env.sb.assert_untouched();
}

#[test]
fn reset_keep_and_dry_run_still_run() {
    let env = Env::new("msg-allowed");
    for form in FORMS {
        for cmd in ["git reset --keep HEAD~1", "git clean -n"] {
            let o = env.run(form, cmd, &[]);
            assert_eq!(o.code, 0, "{form:?} {cmd:?}: {:?}", o.stderr);
        }
    }
    let log = env.sb.stand_ins.log();
    assert_eq!(
        log.matches("RAN git reset --keep HEAD~1").count(),
        2,
        "{log}"
    );
    assert_eq!(log.matches("RAN git clean -n").count(), 2, "{log}");
}

/// Syntax that rush does not parse, with guarded words only in text.
#[test]
fn unreadable_syntax_is_named() {
    let env = Env::new("msg-syntax");
    for form in FORMS {
        let msg = env.denied(form, "echo git clean; cat <(echo a)");
        for want in [
            "`git' and `clean'",
            "syntax that rush cannot read",
            "process substitution `<(...)' is not supported",
            "simpler commands",
        ] {
            assert!(msg.contains(want), "{form:?} {want:?}: {msg:?}");
        }
    }
}

/// The syntax is fine, but a command name is known only when it runs.
#[test]
fn a_name_that_is_not_literal_is_named() {
    let env = Env::new("msg-name");
    for (form, cmd) in [
        (Form::Bash, "\"$T\" x; echo git clean"),
        (Form::Bash, "sh -c '\"$T\" x; echo git clean'"),
        (Form::Direct, "sh -c '\"$T\" x; echo git clean'"),
    ] {
        let msg = env.denied(form, cmd);
        for want in ["`git' and `clean'", "not literal", "separate commands"] {
            assert!(msg.contains(want), "{form:?} {want:?}: {msg:?}");
        }
        assert!(!msg.contains("syntax that rush"), "{msg:?}");
    }
}

#[test]
fn trigger_words_are_listed() {
    let env = Env::new("msg-words");
    for (text, want) in [
        ("echo rm", "`rm'"),
        ("echo mkfsHUNTER2", "`mkfs*'"),
        ("echo find -delete", "`find' and `-delete'"),
        ("echo git reset --hard", "`git' and `--hard'"),
        ("echo git push --force", "`git', `push' and `--force'"),
        ("echo git branch -D", "`git', `branch' and `-D'"),
        ("echo gh api -X DELETE", "`gh', `api' and `DELETE'"),
    ] {
        let msg = env.denied(Form::Bash, &format!("{text}; cat <(echo a)"));
        assert!(msg.contains(want), "{text:?}: {msg:?}");
        assert!(!msg.contains("HUNTER2"), "{msg:?}");
    }
}

/// Text of the command is not printed back, also where a parse error quotes it.
#[test]
fn the_message_does_not_quote_the_command() {
    let env = Env::new("msg-secret");
    for cmd in [
        "echo git clean HUNTER2; cat <(echo HUNTER2)",
        "echo git clean; ( echo a ) HUNTER2",
        "echo git clean; cat <<HUNTER2\nx",
        "echo git clean; echo `cat <<HUNTER2`",
        "sh -c 'TOKEN=HUNTER2 \"$T\" HUNTER2; echo git clean'",
    ] {
        for form in FORMS {
            let msg = env.denied(form, cmd);
            assert!(!msg.contains("HUNTER2"), "{form:?} {cmd:?}: {msg:?}");
        }
    }
}

/// What was denied stays denied, wherever it is written.
#[test]
fn destructive_commands_stay_denied_in_every_position() {
    let env = Env::new("msg-denied");
    for bad in [
        "git reset --hard",
        "git clean -fd",
        "git push --force origin main",
        "git branch -D feat",
        "rm -rf \"$HOME/.Trash/saved\"",
    ] {
        let quoted = bad.replace('"', "\\\"");
        for cmd in [
            bad.to_string(),
            format!("cat <(echo a); {bad}"),
            format!("cat <({bad})"),
            format!("{bad}; cat <(echo a)"),
            format!("cat <<E; cat <(echo a)\n{bad}\nE"),
            format!("sh -c '{bad}'"),
            format!("eval '{bad}'"),
            format!("sh -c '{bad}; cat <(echo a)'"),
            format!("eval \"{quoted}; cat <(echo a)\""),
            format!("c='{bad}'; eval \"$c\""),
            format!("\"$T\" x; {bad}"),
            format!("echo a | {bad}"),
            format!("echo '{bad}' | sh"),
        ] {
            for form in FORMS {
                let o = env.run(form, &cmd, &[]);
                assert_eq!(o.code, 126, "{form:?} {cmd:?}: {:?}", o.stderr);
                assert!(!env.sb.stand_ins.log().contains("RAN git"), "{cmd:?}");
                assert!(!env.sb.stand_ins.log().contains("RAN rm"), "{cmd:?}");
                env.sb.assert_victim_kept();
            }
        }
    }
}
