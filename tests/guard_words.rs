//! How the guard reads words that a shell puts together (#116).
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every target is in a temporary directory.

mod common;
use common::{Fixture, Sandbox, RUSH};

struct Env {
    fx: Fixture,
    sb: Sandbox,
}

#[derive(Clone, Copy, Debug)]
enum Form {
    Bash,
    Direct,
}

const FORMS: [Form; 2] = [Form::Bash, Form::Direct];

impl Env {
    fn new(name: &str) -> Env {
        let fx = Fixture::new(name);
        let sb = Sandbox::new(&fx.dir);
        std::fs::create_dir_all(fx.dir.join("shell-snapshots")).unwrap();
        std::fs::write(
            fx.dir.join("shell-snapshots/snapshot-zsh-1-w.sh"),
            format!("export PATH='{}'\n", sb.stand_ins.path()),
        )
        .unwrap();
        Env { fx, sb }
    }

    /// Exit status and standard error.
    fn run(&self, form: Form, cmd: &str) -> (i32, String) {
        let inv = match form {
            Form::Direct => cmd.to_string(),
            Form::Bash => format!(
                "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL \
                 2>/dev/null || true && eval '{}' < /dev/null && pwd -P >| {}",
                self.fx
                    .dir
                    .join("shell-snapshots/snapshot-zsh-1-w.sh")
                    .display(),
                cmd.replace('\'', "'\"'\"'"),
                self.fx.dir.join("cwd-out").display()
            ),
        };
        let o = self
            .sb
            .command(RUSH)
            .args(["--agent-prefix", &inv])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }

    fn all_denied(&self, cmds: &[String]) {
        let mut bad = Vec::new();
        for cmd in cmds {
            for form in FORMS {
                let (code, err) = self.run(form, cmd);
                if code != 126 || !err.starts_with("rush: guard: not run: ") {
                    bad.push(format!("{form:?} {cmd:?}: {code} {err:?}"));
                }
            }
        }
        assert!(bad.is_empty(), "not denied:\n{}", bad.join("\n"));
        self.sb.assert_untouched();
    }
}

/// Ways to write `git reset --hard` in which a shell restores the words.
const SPELLINGS: &[&str] = &[
    "g''it reset --ha''rd",
    "g\"\"it re\"\"set --hard",
    "'g'\"i\"'t' 'reset' \"--hard\"",
    "g\\it re\\set --ha\\rd",
    "g\\\nit reset --ha\\\nrd",
    "\"g\\\nit\" reset --hard",
    "$'g\\x69t' reset --hard",
    "$'g\\151t' reset --hard",
    "git reset --$'\\u0068ard'",
    "git reset --$'\\U00000068ard'",
    "g$'\\x{69}'t reset --hard",
    "$'gi\\0zz't reset --hard",
    "$'gi\\x00zz't reset --hard",
    "$\"git\" reset --hard",
    "g$@it reset --ha$*rd",
    "g$()it reset --ha$()rd",
    "g$(true)it reset --hard",
    "g``it reset --hard",
    "g${unset_x}it reset --ha${unset_x}rd",
    "git reset --ha${x:-}rd",
    "\\r\\m -rf \"$HOME/.Trash/saved\"",
    "\\r$'\\x6d' -rf \"$HOME/.Trash/saved\"",
];

/// The command has syntax that rush cannot read.
#[test]
fn unreadable_commands() {
    let env = Env::new("words-unread");
    let cmds: Vec<String> = SPELLINGS
        .iter()
        .flat_map(|s| {
            [
                format!("cat <(echo a); {s}"),
                format!("cat <({s})"),
                format!("sh -c 'cat <(echo a); {}'", s.replace('\'', "'\\''")),
            ]
        })
        .chain([
            "cat <(echo a); echo \"$'\"; $'g\\x69t' reset --hard".to_string(),
            "cat <(echo a); eval $'true\\ngit reset --hard'".to_string(),
        ])
        .collect();
    env.all_denied(&cmds);
}

/// The command is read, and another shell may run it.
#[test]
fn readable_commands() {
    let env = Env::new("words-read");
    let cmds: Vec<String> = SPELLINGS.iter().map(|s| s.to_string()).collect();
    env.all_denied(&cmds);
}

#[test]
fn command_strings_and_wrappers() {
    let env = Env::new("words-wrap");
    let cmds: Vec<String> = [
        "sh -c -- 'git reset --hard'",
        "sh -c -e 'git reset --hard'",
        "bash -c -x 'git clean -f'",
        "sh +o posix -c 'git reset --hard'",
        "bash -O extglob -c 'git reset --hard'",
        "bash --rcfile /dev/null -c 'git reset --hard'",
        "env -S 'git reset --hard'",
        "env -i -S'git reset --hard'",
        "env -iS 'git reset' --hard",
        "env --split-string='git clean -f'",
        "=git reset --hard",
        "command =git reset --hard",
        "sh -c 'g?t reset --hard'",
        "sh -c 'g[i]t reset --hard'",
        "sh -c 'g{i,}t reset --hard'",
        "{git,reset,--hard}",
        "sh -c 'command g*t reset --hard'",
    ]
    .map(String::from)
    .to_vec();
    env.all_denied(&cmds);
}

/// Ordinary commands with the same characters are not denied.
#[test]
fn ordinary_commands_still_run() {
    let env = Env::new("words-ok");
    for cmd in [
        "git commit -m \"fix $x: don't\"",
        "git push origin \"$TARGET:main\"",
        "git log --format=$'%h\\t%s' $@",
        "git checkout -b feat-$X",
        "[ -n \"$X\" ] || true",
        "sh -c 'echo ok' arg",
        "bash -O extglob -c 'echo ok'",
        "env -S 'echo ok'",
        "cat <(echo a); echo \"it's $HOME\"",
        "echo 'g*t' \"{a,b}\"",
    ] {
        for form in FORMS {
            let (code, err) = env.run(form, cmd);
            assert_ne!(code, 126, "{form:?} {cmd:?}: {err:?}");
        }
    }
    env.sb.assert_victim_kept();
}

#[test]
fn long_input_is_fast() {
    let env = Env::new("words-long");
    // unreadable, with many openings that never close
    let cmd = format!("cat <(echo a); echo {}", "$(${`'\\x".repeat(8_000));
    let start = std::time::Instant::now();
    env.run(Form::Direct, &cmd);
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
    env.sb.assert_untouched();
}

/// Words with a variable between text, and the command that a shell then runs.
const SPLICED: &[(&str, &str)] = &[
    ("rm -rf ./$x/", "rm -rf ./build/"),
    ("rm -rf \"./${x}/\"", "rm -rf ./build/"),
    ("rm -rf ./$(echo build)/", "rm -rf ./build/"),
    ("rm -rf \"./$@/build\"", "rm -rf .//build"),
    (
        "git push origin \"refs/heads/${x}:refs/heads/${x}\"",
        "git push origin refs/heads/build:refs/heads/build",
    ),
    (
        "git push origin \"$@:refs/heads/main\" HEAD",
        "git push origin :refs/heads/main HEAD",
    ),
];

/// rush runs these itself, and then looks at the expanded words.
#[test]
fn a_variable_between_text_runs_when_rush_runs_it() {
    for (k, (cmd, _)) in SPLICED.iter().enumerate().take(3) {
        for form in FORMS {
            let env = Env::new(&format!("words-spliced-{k}"));
            let (code, err) = env.run(form, &format!("x=build; {cmd}"));
            assert_eq!(code, 0, "{form:?} {cmd:?}: {err:?}");
            let log = env.sb.stand_ins.log();
            assert!(log.starts_with("RAN rm -rf ./build/"), "{cmd:?}: {log:?}");
        }
    }
    for form in FORMS {
        let env = Env::new("words-spliced-push");
        let (cmd, ran) = SPLICED[4];
        let (code, err) = env.run(form, &format!("x=build; {cmd}"));
        assert_eq!(code, 0, "{form:?} {cmd:?}: {err:?}");
        assert!(env.sb.stand_ins.log().contains(ran), "{cmd:?}");
    }
}

#[test]
fn an_empty_variable_between_text_is_still_denied() {
    let env = Env::new("words-spliced-empty");
    let cmds: Vec<String> = [
        "x=; rm -rf ./$x/",
        "x=; rm -rf \"./${x}/\"",
        "rm -rf ./$x/",
        "rm -rf ./$(true)/",
        "rm -rf ./$(printf '')/",
        "x=; git push origin \"${x}:refs/heads/main\"",
        "x=; git reset --ha${x}rd",
        "x=; eval \"git reset --ha${x}rd\"",
        "x=; sh -c \"rm -rf ./$x/\"",
    ]
    .map(String::from)
    .to_vec();
    env.all_denied(&cmds);
}

/// Another shell runs the command, so the expanded words are never seen.
#[test]
fn a_variable_between_text_is_denied_when_another_shell_runs_it() {
    let env = Env::new("words-spliced-handover");
    std::fs::write(env.sb.work.join("s.sh"), "git res$()et --hard\n").unwrap();
    std::fs::write(env.sb.work.join("r.sh"), "x=; rm -rf ./$x/\n").unwrap();
    // the refspec with the variable in the middle deletes nothing when it is empty
    for (k, (cmd, _)) in SPLICED.iter().enumerate() {
        if k == 4 {
            continue;
        }
        let cmd = format!("x=build; {cmd}; zmodload zsh/datetime");
        let (code, err) = env.run(Form::Bash, &cmd);
        assert_eq!(code, 126, "{cmd:?}: {err:?}");
        assert!(err.contains("runs this command"), "{cmd:?}: {err:?}");
    }
    env.all_denied(&[". ./s.sh".to_string(), ". ./r.sh".to_string()]);
}
