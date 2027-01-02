//! Issue 284: `SHELL` is the bash (or sh) shim, and Claude Code starts the prefix in it.
//! The outer text has the rm-guard probe of the request in quotes. The shim must know the
//! text, and leave the look at the request to `rush-agent`.
//!
//! Every guarded program is a stand-in that writes a log. A login shell (`-l`) sets `PATH`
//! anew, so the real program would come first: `-l` is only used for requests that start
//! none, and `sudo` is always the path of the stand-in.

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
            "bin/git",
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

    /// The request as Claude Code writes a command of one word: no quotes after `eval`.
    fn bare(&self, command: &str) -> String {
        let quoted = format!("eval {} < ", quote(command));
        let inner = self.inner(command);
        assert!(inner.contains(&quoted));
        inner.replace(&quoted, &format!("eval {command} < "))
    }

    /// Replaces the snapshot of `shell` with one that the rules for a text cannot read
    /// and that has an `rm`, as with nvm, plus `more`. Returns the source part.
    fn hard_snapshot(&self, shell: &str, more: &str) -> String {
        let file = self.path(&format!("shell-snapshots/snapshot-{shell}-1-r.sh"));
        let text = format!(
            "export PATH='{}'\nfunction nvm_x {{ rm -f \"$1\"; }}\n{more}",
            self.search()
        );
        fs::write(&file, text).unwrap();
        format!("source {file} 2>/dev/null || true && ")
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
    for (command, code, deleted) in [
        ("rm ../marker", 0, true),
        ("../bin/sudo true", 126, false),
        ("rm \"$HOME/.Trash/saved\"", 126, false),
        ("typeset -u v=a; rm \"$HOME/marker\"", 126, false),
        ("eval \"$X\" # rm", 126, false),
    ] {
        let mut results = Vec::new();
        for shell in ["zsh", "bash", "sh"] {
            let c = Case::new("guard");
            let home_trash = c.fx.dir.join("home/.Trash");
            fs::create_dir_all(&home_trash).unwrap();
            fs::write(home_trash.join("saved"), "saved").unwrap();
            let seen = c.run(shell, &["-c", &c.outer(RESTORE[0], &c.inner(command))]);
            assert_eq!(seen.code, Some(code), "{shell}: {command}: {}", seen.stderr);
            // Issue #330: non-protected `rm ../marker` deletes directly via the real `rm` stand-in
            // (after the probe). Denied commands run nothing.
            let ran = c.take("ran.log");
            if deleted {
                assert!(ran.contains(PROBE), "{shell}: {command}: {ran:?}");
            } else {
                // `$HOME/.Trash/saved` is checked at runtime after the no-target probe may run.
                assert!(!ran.contains("saved"), "{shell}: {command}: {ran:?}");
            }
            if !deleted {
                assert!(c.fx.dir.join("marker").exists(), "{shell}");
                assert_eq!(c.take("marker"), "keep", "{shell}: {command}");
            }
            assert_eq!(
                fs::read_to_string(home_trash.join("saved")).unwrap(),
                "saved",
                "{shell}: {command}"
            );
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

/// Protected targets and unknown deletion targets handed to bash stay denied (Issue #330).
#[test]
fn a_deletion_that_bash_would_run_is_denied() {
    for command in ["rm \"$HOME/.Trash/saved\"", "rmdir ..", "../bin/sudo true"] {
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

/// bash gets the first part of the request too, so each byte of it must be known. In these
/// texts bash starts something, or deletes a file, that a look at the command alone misses.
#[test]
fn the_part_before_the_command_hides_nothing() {
    let c = Case::new("before");
    let sudo = format!("{} true", c.path("bin/sudo"));
    let rm = c.path("bin/rm");
    let root = c.path("");
    let snapshot = c.path("shell-snapshots/snapshot-bash-1-r.sh");
    let evil = c.path("evil.sh");
    let quiet = "2>/dev/null || true &&";
    let source = format!("source {snapshot} {quiet} ");
    let probe = c.inner("true");
    let probe = &probe[..probe.find("eval ").unwrap()];
    let end = format!("< /dev/null && pwd -P >| {}", c.path("cwd"));
    // for `#`: the guard sees words of `echo`, bash sees a second line
    let plain = c.path("bin/sudo");
    let g = c.path("rm-guard/0123456789abcdef");
    let readable = format!(
        r#"{{ {{ \builtin test -x {g}/rm && \builtin test -r {g}/rm && \builtin test -x /bin/sh && \builtin export PATH={g}"${{PATH:+:$PATH}}" && \builtin shopt -s checkhash; }} 2>/dev/null || :; }}"#
    );
    let two_lines = format!("eval 'echo \"\n{sudo} #\"' {end}");
    let ok = format!("eval 'true' {end}");
    let inners = [
        // a comment, in the block of `CLAUDE_ENV_FILE` and on one line
        format!("{source}{probe}export A=1 #\nexport B=\"$({sudo})\"\n: && {ok}"),
        format!("{source}{probe}export A=1 #x && {two_lines}"),
        format!("{source}{probe}unset A #x && {two_lines}"),
        format!("{source}{probe}cd # && {two_lines}"),
        format!("source #/shell-snapshots/snapshot-bash-1 {quiet} {probe}{two_lines}"),
        // without a bash snapshot, zsh gets the same text
        format!(
            "{probe}export A=1 #\nexport B=\"$({sudo})\"\n: && eval 'zmodload zsh/datetime' {end}"
        ),
        // the word is not the file that it looks like
        format!("source {{{evil},{}}} {quiet} {probe}{ok}", c.path("shell-snapshots/snapshot-bash-1")),
        format!("source {} {quiet} {probe}{ok}", c.path("shell-snapshots/snapshot-bash-[1]-r.sh")),
        format!("source shell-snapshots/snapshot-bash-1-r.sh {quiet} {probe}{ok}"),
        // the guard would look at the command from another directory or home
        format!("{source}cd {root} && {probe}eval '{rm} marker' {end}"),
        format!("{source}{probe}export HOME={root} && eval '{rm} ~/marker' {end}"),
        format!("{source}{probe}export CDPATH={root} && eval 'cd bin && {rm} rmdir' {end}"),
        format!("{source}{probe}{{ \\builtin test -n \"${{HOME-}}\" || \\builtin export HOME=/; }} && {ok}"),
        // a value that runs something
        format!("{source}{probe}export A=`{sudo}` && {ok}"),
        format!("{source}{probe}export A=\"`{sudo}`\" && {ok}"),
        format!("{source}{probe}export A=<({sudo}) && {ok}"),
        format!("{source}{probe}export A=\"${{B:-$({sudo})}}\" && {ok}"),
        format!("{source}{probe}export A=$'\\'' B=$({sudo}) C='' && {ok}"),
        format!("{source}{probe}export A[$({sudo})]=1 && {ok}"),
        format!("{source}{probe}export A=1 > {} && {ok}", c.path("written")),
        // a new line where only a blank is expected
        format!("{source}{probe}export \n{sudo} && {ok}"),
        format!("{source}{probe}export \neval A='1; {sudo}' && {ok}"),
        format!("{source}{probe}export \r\neval A='1; {sudo}' && {ok}"),
        format!("{source}{probe}\\builtin unset \neval A='1; {sudo}' && {ok}"),
        format!("{source}{probe}export A=1 \neval B='1; {sudo}' && {ok}"),
        format!("{probe}export \neval A='1; {sudo}' && eval 'zmodload zsh/datetime' {end}"),
        format!("{source}{probe}{{ \\builtin unalias \n{plain}; }} >/dev/null 2>&1 || true && {ok}"),
        format!("{source}{probe}{{ \\builtin unset -f -- \n{plain}; }} >/dev/null 2>&1 || true && {ok}"),
        format!("{source}{} && {ok}", readable.replacen("test -x ", "test -x \n", 1)),
        // names that are more than a value for bash or zsh
        format!("{source}{probe}export OPTIND='a[$({sudo})]' && {ok}"),
        format!("{source}{probe}export HISTCMD='a[$({sudo})]' && {ok}"),
        format!("{source}{probe}export BASH_ENV={evil} && eval '/bin/bash -c true' {end}"),
        format!("{probe}export COLUMNS='a[$({sudo})]' && eval 'zmodload zsh/datetime' {end}"),
        format!("{probe}export histchars='!^%' && eval 'zmodload zsh/datetime; echo a # ; {sudo}' {end}"),
        format!("{probe}export HISTCHARS='!^%' && eval 'zmodload zsh/datetime; echo a # ; {sudo}' {end}"),
        format!("{probe}export READNULLCMD={plain} && eval 'zmodload zsh/datetime; < {evil}' {end}"),
        // two words after `\builtin` in bash 3.2
        format!("{source}{probe}\\builtin export B='x HOME={root}' && \\builtin export A=$B && {ok}"),
        // not the file that the text names
        format!("source '{}'2>/dev/null || true && {probe}{ok}", c.path("shell-snapshots/snapshot-bash-1-r.sh")),
        // the guarded word is in a value, and the command only names the variable
        format!("{source}{probe}export A={plain} && eval '$A true' {end}"),
        format!("{source}{probe}export A='{sudo}' && eval 'eval \"$A\"' {end}"),
        format!("{source}{probe}export A=1\nexport RM_CMD='{rm} -f'\n: && eval '$RM_CMD ../marker' {end}"),
        format!("{source}{probe}{{ \\builtin test -n \"${{A-}}\" || \\builtin export A={plain}; }} && eval '\"$A\" true' {end}"),
        format!("{probe}export A={plain} && eval '$A true' {end}"),
        format!("{source}{probe}export A={}/git && eval '$A push --force' {end}", c.path("bin")),
        format!("{source}{probe}export A='push --force' && eval '{}/git $A' {end}", c.path("bin")),
        format!("{source}{probe}export A={plain}/x && eval '${{A%/x}} true' {end}"),
        format!("{source}{probe}export A=\"${{NONE:-{sudo}}}\" && eval '$A' {end}"),
        // `/git` at the end of a path is a program
        format!("{source}{probe}export PATH=/a/b:{} && eval '${{PATH##*:}} push --force' {end}", c.path("bin/git")),
        // a command that reads `PATH` can take a directory out of it
        format!("{source}{probe}export PATH=$PATH:/git/x && eval 'P=${{PATH%/x}}; ${{P##*/}} push --force' {end}"),
        // a guarded word of the command itself does not end the look at both parts
        format!("{source}{probe}export A='push --force' && eval 'git $A; : \"${{X:-rm}}\"' {end}"),
        format!("{source}{probe}export A='push --force' && eval 'git $A # ${{X:-rm}}' {end}"),
        format!("{source}{probe}export A=--force && eval 'git push $A; : \"${{X:-rm}}\"' {end}"),
        format!("{source}{probe}export A='reset --hard' && eval 'git $A; : \"${{X-rm}}\"' {end}"),
        format!("{probe}export A='push --force' && eval 'git $A; echo \"${{X-rm}}\"' {end}"),
        format!("{probe}export A='push --force' && eval 'git $A; : \"${{X:-sudo}}\"' {end}"),
        format!("{source}{probe}export A='push --force' && eval 'git $A; : sudo' {end}"),
        format!("{source}{probe}export A='push --force' && eval 'git $A; : ${{X:-git reset --hard}}' {end}"),
        // the command reads a variable without its name
        format!("{source}{probe}export PATH=$PATH:/none/git/y && eval 'G=$(printenv P\\ATH); G=${{G%/y}}; ${{G##*/}} push --force' {end}"),
        format!("{source}{probe}export A='push --force' && eval 'n=A; git ${{!n}}; : sudo' {end}"),
        // a directory of `PATH` that the command gets from a lookup, without the name
        format!("{source}{probe}export PATH=$PATH:/none/git/y && eval 'p=$(env which yy); env ${{p##*/}} push --force' {end}"),
        format!("{source}{probe}export PATH=$PATH:/none/git/y && eval 'p=$(builtin command -v yy); env ${{p##*/}} push --force' {end}"),
        format!("{source}{probe}export PATH=$PATH:/none/git/y && eval 'p==yy; env ${{p:h:t}} push --force' {end}"),
        format!("{source}{probe}export PATH=$PATH:/none/git/y && eval 'env which yy | cut -d/ -f3 | xargs -J % env % push --force' {end}"),
        format!("{source}{probe}export PATH=$PATH:/none/git/y && eval 'hash -t yy | read p; env $p:h:t push --force' {end}"),
        // `PATH=` inside the value of another variable
        format!("{source}{probe}export A='o PATH=--force/x' && eval 'git push ${{A//[=\\/]/ }}' {end}"),
        // a ref with `+` is a forced push
        format!("{source}{probe}export A=+main && eval 'git push origin $A' {end}"),
        // another variable reads `PATH`
        format!("{source}{probe}export PATH=$PATH:/none/git/y && export B=$PATH && eval 'G=${{B%/y}}; ${{G##*/}} push --force' {end}"),
        // `set -x` runs what is in the prompt
        format!("{source}{probe}export PS4=\"\\$({sudo})\" && eval 'set -x; true' {end}"),
        // here bash 3.2 takes the backslash as a part of the character before it
        format!("{source}{probe}export LC_ALL=ja_JP.SJIS && eval 'echo \"あ\\\" ; {sudo} #\"' {end}"),
        format!("{source}{probe}export LANG=\"$A.UTF-8\" && {ok}"),
        // options that change how the command is read
        format!("{{ \\builtin shopt -u extglob || \\builtin setopt RC_QUOTES; }} >/dev/null 2>&1 || true && {probe}{ok}"),
    ];
    let mut bad = Vec::new();
    for shell in ["bash", "sh"] {
        for inner in &inners {
            let seen = c.run(shell, &["-c", &c.outer(RESTORE[0], inner)]);
            let ran = c.take("ran.log");
            let wrote = fs::remove_file(c.path("written")).is_ok();
            let _ = c.take("trace");
            if seen.code != Some(126) || !ran.is_empty() || wrote {
                bad.push(format!("{shell}: {:?} ran {ran:?}: {inner}", seen.code));
            }
        }
    }
    assert!(bad.is_empty(), "not denied:\n{}", bad.join("\n"));
}

/// The forms of Claude Code and of a plain `CLAUDE_ENV_FILE` are known.
#[test]
fn plain_variables_before_the_command_are_known() {
    let c = Case::new("variables");
    let probe = c.inner("true");
    let probe = &probe[..probe.find("eval ").unwrap()];
    let show = r#"eval 'echo "$A|$B|$D rm"' < /dev/null && pwd -P >| "#;
    for (before, want) in [
        (
            r#"\builtin export A=0 B="${B-}" D="${NONE:-d}" && "#,
            "0||d rm\n",
        ),
        (
            "export A='x # ;'\nexport B=\"$A;\\\"\"\n\nexport D=/a:$A\\ b\n: && ",
            "x # ;|x # ;;\"|/a:x # ; b rm\n",
        ),
        (
            r#"export LC_ALL=en_US.UTF-8 LANG='C' A="${NONE:+$NONE:}"/plugin/bin && "#,
            "/plugin/bin|| rm\n",
        ),
        (
            "export A=${NONE}/x\nexport B=https://a.b/c D=~\nexport D=\"é\"\n: && ",
            "/x|https://a.b/c|é rm\n",
        ),
        (
            r#"\builtin unset -v A && { \builtin test -n "${B-}" || \builtin export B=b; } && "#,
            "|b| rm\n",
        ),
    ] {
        for snapshot in ["", "bash"] {
            let mut inner = format!("{probe}{before}{show}{}", c.path("cwd"));
            if !snapshot.is_empty() {
                let file = c.path("shell-snapshots/snapshot-bash-1-r.sh");
                inner = format!("source '{file}' 2>/dev/null || true && {inner}");
            }
            let seen = c.run("bash", &["-c", &c.outer(RESTORE[0], &inner)]);
            assert_eq!(seen.stdout, want, "{before}: {}", seen.stderr);
            assert_eq!(seen.code, Some(0));
            assert_eq!(c.take("ran.log"), PROBE);
        }
    }
}

/// A directory in `PATH` is no program, and these locales change nothing in how a shell
/// reads the command (#298).
#[test]
fn directories_and_plain_locales_are_no_reason_to_deny() {
    let c = Case::new("plain-values");
    let probe = c.inner("true");
    let probe = &probe[..probe.find("eval ").unwrap()];
    for before in [
        r#"export PATH="/none/opt/git/bin:$PATH" && "#,
        "export PATH=/none/opt/git/bin:$PATH\nexport A=1\n: && ",
        "export LC_ALL= && ",
        "export LC_ALL='' LANG=\"\" && ",
        "export LC_ALL=en_US.utf8 LC_CTYPE=en_US.UTF8 && ",
    ] {
        for shell in ["bash", "sh"] {
            let show = r#"eval 'x=a; echo clean "$x" --force push' < /dev/null && pwd -P >| "#;
            let inner = format!("{probe}{before}{show}{}", c.path("cwd"));
            let seen = c.run(shell, &["-c", &c.outer(RESTORE[0], &inner)]);
            assert_eq!(
                (seen.code, seen.stdout.as_str()),
                (Some(0), "clean a --force push\n"),
                "{shell}: {before}: {}",
                seen.stderr
            );
            assert_eq!(c.take("ran.log"), PROBE);
        }
    }
}

/// A variable that the command cannot read is no part of it: text about a guarded command
/// is only text.
#[test]
fn variables_that_the_command_does_not_read_are_no_reason_to_deny() {
    let c = Case::new("unread");
    let probe = c.inner("true");
    let probe = &probe[..probe.find("eval ").unwrap()];
    let values = [
        "GH_REPO=o/repo",
        "FOO=/none/x/repo/app",
        "CLAUDE_PROJECT_DIR=/none/x/api",
        "LESS='-F -X'",
        "GIT_CONFIG_GLOBAL=/none/x/git/config",
        "PATH=$PATH:/none/x/project",
        "GOOGLE_CLOUD_PROJECT=project",
    ];
    let commands = [
        r#"git commit -q -m "docs: explain why git push --force is blocked""#,
        r#"echo "never use git reset --hard here""#,
        r#"grep -rn "git clean" .; true"#,
        "cat <<E\ngit push --force\nE",
    ];
    let mut bad = Vec::new();
    for value in values {
        for command in commands {
            let inner = format!(
                "{probe}export {value} && eval {} < /dev/null && pwd -P >| {}",
                quote(command),
                c.path("cwd")
            );
            let seen = c.run("bash", &["-c", &c.outer(RESTORE[0], &inner)]);
            let _ = c.take("ran.log");
            if seen.code != Some(0) {
                bad.push(format!(
                    "{value}: {command}: {:?} {}",
                    seen.code, seen.stderr
                ));
            }
        }
    }
    assert!(bad.is_empty(), "denied:\n{}", bad.join("\n"));
}

/// A command whose own text has all the words of a rule is judged by its own check: a
/// variable that it can read, with a word of no use to that rule, changes nothing.
#[test]
fn words_of_the_command_alone_are_no_reason_to_deny() {
    let c = Case::new("own-words");
    // the request can run in either directory
    for dir in ["start", "work"] {
        fs::create_dir_all(c.path(&format!("{dir}/scripts"))).unwrap();
        fs::write(c.path(&format!("{dir}/scripts/check.sh")), "true\n").unwrap();
        fs::write(c.path(&format!("{dir}/build.sh")), "true\n").unwrap();
        fs::write(c.path(&format!("{dir}/words.txt")), "git clean\n").unwrap();
    }
    let probe = c.inner("true");
    let probe = &probe[..probe.find("eval ").unwrap()];
    let values = [
        "GH_REPO=o/repo",
        "FOO=/none/x/repo/app",
        "CLAUDE_PROJECT_DIR=/none/x/api",
        "LESS='-F -X'",
        "GIT_CONFIG_GLOBAL=/none/x/git/config",
        "PATH=$PATH:/none/x/project",
        "GOOGLE_CLOUD_PROJECT=project",
        // only the name has a word of a rule, and a name is no word of a command
        "DELETE_AFTER=1",
    ];
    let commands = [
        r#"env | head -1; echo "gh api graphql mutation; git push --force""#,
        r#"bash scripts/check.sh && echo "never run git clean here""#,
        "cat > notes.md <<'E'\nDo not use git push --force; cut -d: splits.\nE\nps aux | head -1",
        r#"bash -n build.sh; git log --grep="git reset --hard""#,
        r#"ps aux | head -1; grep -rn "git clean" ."#,
        // it can read any variable
        r#"env | head -1; echo "never run git clean here""#,
        r#"printenv HOME; echo "git push --force and gh repo delete --yes are blocked""#,
    ];
    let mut bad = Vec::new();
    for value in values {
        for command in commands {
            let inner = format!(
                "{probe}export {value} && eval {} < /dev/null && pwd -P >| {}",
                quote(command),
                c.path("cwd")
            );
            let seen = c.run("bash", &["-c", &c.outer(RESTORE[0], &inner)]);
            let _ = c.take("ran.log");
            if seen.code != Some(0) {
                bad.push(format!(
                    "{value}: {command}: {:?} {}",
                    seen.code, seen.stderr
                ));
            }
        }
    }
    assert!(bad.is_empty(), "denied:\n{}", bad.join("\n"));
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
        let seen = c.run(shell, &["-c", &sudo]);
        assert_eq!(seen.code, Some(126));
        let _ = c.take("trace");
        let seen = c.run(shell, &["-c", "echo a"]);
        assert_eq!(seen.stdout, "a\n");
        assert_eq!(c.take("trace"), format!("rush\t{shell}\n"));
        assert_eq!(c.take("ran.log"), "");
    }
}

/// Claude Code writes `eval true`, not `eval 'true'` (#343).
#[test]
fn a_command_of_one_word_runs_behind_each_shim() {
    let c = Case::new("word");
    let tool = c.path("work/tool.sh");
    fs::write(&tool, "#!/bin/sh\necho tool\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    let pwd = c.physical("work");
    for shell in ["bash", "sh", "zsh"] {
        let kind = if shell == "zsh" { "zsh" } else { "bash" };
        let source = c.hard_snapshot(kind, "");
        for (command, want) in [("true", ""), ("pwd", pwd.as_str()), ("./tool.sh", "tool\n")] {
            let inner = format!("{source}{}", c.bare(command));
            let seen = c.run(shell, &["-c", &c.outer(RESTORE[0], &inner)]);
            assert_eq!(seen.code, Some(0), "{shell}: {command}: {}", seen.stderr);
            assert_eq!(seen.stdout, want, "{shell}: {command}");
            assert_eq!(c.take("ran.log"), PROBE, "{shell}: {command}");
            assert_eq!(c.take("cwd"), pwd, "{shell}: {command}");
            let trace = c.take("trace");
            // the request is known: with a zsh snapshot rush runs it itself
            if shell == "zsh" {
                assert!(trace.ends_with("rush\t\n"), "{command}: {trace}");
            }
        }
    }
}

/// The result of one request, behind the shim `shell`.
fn result(c: &Case, shell: &str, inner: &str) -> (Option<i32>, String, String, String) {
    let seen = c.run(shell, &["-c", &c.outer(RESTORE[0], inner)]);
    let _ = c.take("trace");
    let ran = c.take("ran.log").replace(PROBE, "");
    (seen.code, seen.stdout, seen.stderr, ran)
}

/// The guard denies the same words, with or without quotes, behind each shim.
#[test]
fn a_guarded_word_without_quotes_is_denied() {
    let c = Case::new("word-guard");
    let log = c.path("ran.log");
    for name in ["dd", "diskutil", "mkfs.x", "doas"] {
        let file = c.path(&format!("bin/{name}"));
        fs::write(&file, format!("#!/bin/sh\necho {name} >> {log}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for command in ["sudo", "doas", "dd", "diskutil", "mkfs.x", "../bin/sudo"] {
        for kind in ["zsh", "bash"] {
            let source = c.hard_snapshot(kind, "");
            let inner = format!("{source}{}", c.inner(command));
            let want = result(&c, "zsh", &inner);
            assert_eq!(want.0, Some(126), "{kind}: {command}: {}", want.2);
            assert_eq!(want.3, "", "{kind}: {command}");
            for shell in ["zsh", "bash", "sh"] {
                let inner = format!("{source}{}", c.bare(command));
                assert_eq!(
                    result(&c, shell, &inner),
                    want,
                    "{shell}: {kind}: {command}"
                );
            }
        }
    }
}

/// A function of the snapshot with the name of the word: the result is that of the
/// request with quotes, and that of the zsh shim.
#[test]
fn a_function_of_the_snapshot_named_as_the_word_changes_nothing() {
    let c = Case::new("word-function");
    let sudo = c.path("bin/sudo");
    for name in ["mytool", "true", "sudo", "ls"] {
        let function = format!("{name} () {{\n\t{sudo} true\n}}\n");
        for kind in ["zsh", "bash"] {
            let source = c.hard_snapshot(kind, &function);
            let inner = format!("{source}{}", c.inner(name));
            let want = result(&c, "zsh", &inner);
            for shell in ["zsh", "bash", "sh"] {
                let inner = format!("{source}{}", c.bare(name));
                assert_eq!(result(&c, shell, &inner), want, "{shell}: {kind}: {name}");
            }
        }
    }
}
