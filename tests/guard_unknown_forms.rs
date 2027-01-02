//! Issues 287 and 229: what the guard looks at is what the shell runs. See
//! docs/issues/037-guard-unknown-forms.md.
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every target is in a temporary directory.

mod common;

use common::guard::{runs, Env, Seen, ENTRIES};
use common::RUSH;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::CommandExt;

const RESTORE: &str = r#"${BASH_VERSINFO+false}${ZSH_VERSION+false} || { \builtin [ "$PWD" = "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin [ ! -d "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin cd -P -- "$__CLAUDE_CC_RETURN_TO" >/dev/null || \builtin exit 126; \builtin unset -v __CLAUDE_CC_RETURN_TO; }; "#;

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r#"'"'"'"#))
}

/// The snapshot of a request.
const SNAPSHOTS: [Option<&str>; 3] = [Some("zsh"), Some("bash"), None];

struct Requests {
    env: Env,
    bad: Vec<String>,
    count: usize,
}

impl Requests {
    fn new(name: &str) -> Requests {
        let env = Env::new(name);
        let r = Requests {
            env,
            bad: Vec::new(),
            count: 0,
        };
        r.snapshots("");
        let guard = r.path("rm-guard/0123456789abcdef");
        std::fs::create_dir_all(&guard).unwrap();
        // `rm -f` alone is the test of Claude Code
        let log = r.env.sb.stand_ins.dir().join("ran.log");
        let script = format!(
            "#!/bin/sh\n[ $# -lt 2 ] || echo \"RAN rm $*\" >> {}\n",
            log.display()
        );
        std::fs::write(format!("{guard}/rm"), script).unwrap();
        let mode = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(format!("{guard}/rm"), mode).unwrap();
        std::fs::create_dir(r.env.fx.dir.join("shims")).unwrap();
        for name in ["zsh", "bash", "sh", "rush-agent"] {
            symlink(RUSH, r.env.fx.dir.join("shims").join(name)).unwrap();
        }
        r
    }

    fn path(&self, name: &str) -> String {
        self.env.fx.dir.join(name).display().to_string()
    }

    /// Both snapshots set `PATH` and have the definitions `more`.
    fn snapshots(&self, more: &str) {
        for shell in ["zsh", "bash"] {
            std::fs::write(
                self.path(&format!("shell-snapshots/snapshot-{shell}-1-r.sh")),
                format!("export PATH='{}'\n{more}", self.env.sb.stand_ins.path()),
            )
            .unwrap();
        }
    }

    /// A request: `before` the part that Claude Code writes, `pre` in front of `eval`,
    /// the argument of `eval`, and what is `after`.
    fn text(&self, snapshot: Option<&str>, [before, pre, arg, after]: [&str; 4]) -> String {
        let guard = self.path("rm-guard/0123456789abcdef");
        let source = snapshot.map_or(String::new(), |shell| {
            let file = self.path(&format!("shell-snapshots/snapshot-{shell}-1-r.sh"));
            format!("source {file} 2>/dev/null || true && ")
        });
        format!(
            r#"{before}{source}{{ \builtin shopt -u extglob failglob || \builtin setopt NO_EXTENDED_GLOB NO_EQUALS; }} >/dev/null 2>&1 || true && {{ {{ \builtin test -x {guard}/rm && PATH="/bin:${{PATH-}}" {guard}/rm -f >/dev/null && \builtin test -x /bin/sh && \builtin export PATH={guard}"${{PATH:+:$PATH}}" && \builtin shopt -s checkhash; }} 2>/dev/null || :; }} && {pre}eval {arg} < /dev/null && pwd -P >| {}{after}"#,
            self.path("cwd-out")
        )
    }

    fn outer(&self, before: &str, restore: &str, inner: &str, after: &str) -> String {
        let prefix = quote(&self.path("shims/rush-agent"));
        format!("{before}{restore}{prefix} {}{after}", quote(inner))
    }

    fn run(&self, program: &str, args: &[&str], shell: &str) -> Seen {
        let mut c = self.env.sb.command(RUSH);
        c.arg0(self.path(&format!("shims/{program}")))
            .args(args)
            .env("SHELL", format!("/bin/{shell}"))
            .env("PWD", std::fs::canonicalize(&self.env.sb.work).unwrap())
            .env("RUSH_SHIM_DIR", self.path("shims"))
            .env("CLAUDE_CODE_SHELL_PREFIX", self.path("shims/rush-agent"))
            .env("__CLAUDE_CC_RETURN_TO", &self.env.sb.work)
            .env("RUSH_DAEMON_DIR", self.path("none"))
            .env("RUSH_AGENT_TRACE", self.path("trace"));
        Env::output(c)
    }

    fn take_log(&self) -> String {
        let log = self.env.sb.stand_ins.log();
        let _ = std::fs::remove_file(self.env.sb.stand_ins.dir().join("ran.log"));
        log
    }

    /// `want`: what the stand-ins log, or `None` if the guard has to deny the text.
    fn see(&mut self, place: &str, seen: Seen, want: Option<&str>) {
        self.count += 1;
        let log = self.take_log();
        let good = match want {
            Some(want) => seen.code == Some(0) && log == want,
            None => {
                seen.code == Some(126)
                    && log.is_empty()
                    && seen.stderr.contains("rush: guard: not run: ")
            }
        };
        if !good {
            let Seen { code, stderr, .. } = seen;
            self.bad
                .push(format!("{place}: {code:?} {stderr:?} ran {log:?}"));
        }
    }

    /// The text of a request, behind the prefix and in the zsh shim.
    fn request(&mut self, text: &str, want: Option<&str>) {
        let shell = if text.contains("snapshot-bash") {
            "bash"
        } else {
            "zsh"
        };
        let seen = self.run("rush-agent", &[text], shell);
        self.see(&format!("prefix: {text}"), seen, want);
        let seen = self.run("zsh", &["-c", text], "zsh");
        self.see(&format!("zsh: {text}"), seen, want);
    }

    /// The same as [`Self::request`] for each kind of snapshot.
    fn requests(&mut self, parts: [&str; 4], want: Option<&str>) {
        for snapshot in SNAPSHOTS {
            let text = self.text(snapshot, parts);
            self.request(&text, want);
        }
    }

    fn end(self) {
        assert!(self.count > 0);
        assert!(
            self.bad.is_empty(),
            "{} of {}:\n{}",
            self.bad.len(),
            self.count,
            self.bad.join("\n")
        );
        self.env.sb.assert_victim_kept();
    }
}

/// The request has commands around the known part.
#[test]
fn an_unknown_form_is_checked() {
    let mut r = Requests::new("287-forms");
    let protected = quote(&format!(
        "rm -f {}",
        r.env.sb.home.join(".Trash/saved").display()
    ));
    for parts in [
        ["sudo true; ", "", "'true'", ""],
        ["", "", "'true'", "; sudo true"],
        ["", "sudo true && ", "'true'", ""],
        ["\\builtin hash -r; ", "", "'sudo true'", ""],
        ["\\builtin hash -r; ", "", "-- 'sudo true'", ""],
        ["\\builtin hash -r; ", "", &protected, ""],
        ["\\builtin hash -r; ", "", "'eval \"$X\" # rm'", ""],
        ["", "", "echo a\nsudo true", ""],
    ] {
        r.requests(parts, None);
    }
    r.end();
}

/// Claude Code can change the form. What the guard allows still runs.
#[test]
fn an_unknown_form_runs_what_is_allowed() {
    let mut r = Requests::new("287-later");
    for [before, pre, after] in [
        ["\\builtin hash -r; ", "", ""],
        ["", "\\builtin hash -r && ", ""],
        ["", "", " 2>&1"],
        [
            "",
            "{ \\builtin test -n \"${Q-}\" || \\builtin typeset -x Q=1; } && ",
            "",
        ],
        ["", "\\builtin export home=\"$HOME/x\" && ", ""],
    ] {
        for (command, log) in [
            ("'true'", ""),
            ("true", ""),
            ("'echo rm sudo >/dev/null'", ""),
            ("'ls \"$HOME\" >/dev/null'", ""),
            ("'rm -f s.sh'", "RAN rm -f s.sh\n"),
            ("'for f in *; do rm -f ./gone; done'", "RAN rm -f ./gone\n"),
            ("'git commit -m \"no sudo\"'", "RAN git commit -m no sudo\n"),
        ] {
            r.requests([before, pre, command, after], Some(log));
        }
    }
    r.end();
}

/// The shell gets the text as it is, so the part before the command counts too.
#[test]
fn the_part_before_the_command_is_read_as_the_shell_does() {
    let mut r = Requests::new("287-before");
    // zsh gets this command, whatever is before it
    let command = "'zmodload zsh/datetime'";
    let lines = "export A=1 #\nexport B=\"$(sudo true)\"\n: && ";
    std::fs::write(r.path("other.sh"), "sudo true\n").unwrap();
    for snapshot in [Some("zsh"), None] {
        let text = r.text(snapshot, ["", lines, command, ""]);
        r.request(&text, None);
        let two = "'echo \"\nsudo true #\"; zmodload zsh/datetime'";
        let text = r.text(snapshot, ["", "export A=1 #x && ", two, ""]);
        r.request(&text, None);
    }
    let list = format!(
        "source {{{},{}}} 2>/dev/null || true && ",
        r.path("other.sh"),
        r.path("shell-snapshots/snapshot-zsh-1-r.sh")
    );
    let text = r.text(None, [&list, "", command, ""]);
    r.request(&text, None);
    for snapshot in [Some("zsh"), None] {
        let good = "export A=1\nexport b=\"$HOME\"\n: && ";
        let text = r.text(snapshot, ["", good, command, ""]);
        r.request(&text, Some(""));
    }
    r.end();
}

#[test]
fn the_outer_shell_does_nothing_else() {
    let mut r = Requests::new("287-outer");
    let ok = r.text(None, ["", "", "'true'", ""]);
    let keep = r.text(Some("zsh"), ["", "", "'rm -f s.sh'", ""]);
    let bad = r.text(None, ["", "", "'sudo true'", ""]);
    let later = format!("\\builtin hash -r; {RESTORE}");
    let longer = format!("{RESTORE}sudo true; ");
    for (text, want) in [
        (r.outer("", RESTORE, &ok, ""), Some("")),
        (r.outer("", RESTORE, &keep, ""), Some("RAN rm -f s.sh\n")),
        (r.outer("", &later, &ok, ""), Some("")),
        (r.outer("", &later, &keep, ""), Some("RAN rm -f s.sh\n")),
        (r.outer("", RESTORE, &bad, ""), None),
        (r.outer("", &later, &bad, ""), None),
        (r.outer("sudo true; ", RESTORE, &ok, ""), None),
        (r.outer("", RESTORE, &ok, "; sudo true"), None),
        (r.outer("", &longer, &ok, ""), None),
    ] {
        let seen = r.run("zsh", &["-c", &text], "zsh");
        r.see(&text, seen, want);
    }
    // the reasons that `rush stats` counts are the same as before
    let trace = std::fs::read_to_string(r.path("trace")).unwrap();
    assert!(trace.contains("zsh\tthe outer shell of a tool request\n"));
    r.end();
}

#[test]
fn the_reason_of_an_unknown_form_is_traced() {
    let mut r = Requests::new("287-trace");
    let text = r.text(None, ["\\builtin hash -r; ", "", "'true'", ""]);
    r.request(&text, Some(""));
    let trace = std::fs::read_to_string(r.path("trace")).unwrap();
    let line = "zsh\tthe form of the invocation is not known\n";
    assert_eq!(trace, line.repeat(2));
    r.end();
}

/// A relative path is judged from the directory in which bash runs the command.
#[test]
fn a_change_of_the_directory_counts_with_a_snapshot_of_bash() {
    let mut r = Requests::new("287-cd");
    let real = std::fs::canonicalize(&r.env.fx.dir).unwrap();
    let outside = real.join("sandbox/outside").display().to_string();
    let inside = real.join("sandbox/work/sub").display().to_string();
    std::fs::create_dir(&inside).unwrap();
    for shell in ["bash", "zsh"] {
        let there = format!("cd {outside} && ");
        // zsh runs this one, rush the other
        let command = "'rm -f victim; zmodload zsh/datetime 2>/dev/null; true'";
        let text = r.text(Some(shell), ["", &there, command, ""]);
        r.request(&text, None);
        let here = format!("cd {inside} && ");
        for (pre, command, log) in [
            (&here, "'rm -f x'", "RAN rm -f x\n"),
            (&there, "'ls >/dev/null'", ""),
            (&there, "'git status'", "RAN git status\n"),
        ] {
            let text = r.text(Some(shell), ["", pre, command, ""]);
            r.request(&text, Some(log));
        }
    }
    r.end();
}

#[test]
fn a_definition_of_the_snapshot_is_checked() {
    let mut r = Requests::new("287-snapshot");
    let protected = r.env.sb.home.join(".Trash/saved").display().to_string();
    let body = "encoded () \n{ \n    sudo true\n}\n";
    let encoded = {
        let file = r.path("body");
        std::fs::write(&file, body).unwrap();
        let mut c = common::command("/usr/bin/base64");
        c.args(["-i", &file]);
        Env::output(c).stdout.replace('\n', "")
    };
    r.snapshots(&format!(
        "shopt -s expand_aliases 2>/dev/null\n\
         direct () {{\n\tsudo true\n}}\n\
         through () {{\n\tif true; then direct; fi\n}}\n\
         fixed () {{\n\trm -f {protected}\n}}\n\
         harmless () {{\n\techo rm sudo >/dev/null\n\trm -f \"$1\"\n}}\n\
         piped () {{\n\techo \"$1\" | command sh\n}}\n\
         again () {{\n\t[ -n \"$1\" ] || again x\n}}\n\
         function worded {{\n\tsudo true\n}}\n\
         eval \"$(echo '{encoded}' | base64 -d)\" > /dev/null 2>&1\n\
         alias -- short='sudo true'\n\
         alias -- g=git\n"
    ));
    for shell in ["zsh", "bash"] {
        for command in [
            "direct",
            "'direct'",
            "'through'",
            "'echo a; fixed'",
            "'worded a'",
            "'echo $(direct)'",
            "'short'",
            "'g push --force'",
            "'di\\rect'",
            "'dir\"\"ect'",
        ] {
            let text = r.text(Some(shell), ["", "", command, ""]);
            r.request(&text, None);
            // the form is not known either
            let text = r.text(Some(shell), ["", "\\builtin hash -r && ", command, ""]);
            r.request(&text, None);
        }
        for (command, log) in [
            ("'harmless ./x'", "RAN rm -f ./x\n"),
            ("'again'", ""),
            ("'piped true'", ""),
            ("'g status'", "RAN git status\n"),
            ("'echo direct short >/dev/null'", ""),
        ] {
            let text = r.text(Some(shell), ["", "", command, ""]);
            r.request(&text, Some(log));
        }
    }
    // rush cannot parse these, so only the names in the text count
    let body = "'cat >/dev/null <<\"E\"\n  short => x,\nE\necho ${(e)a}";
    let text = r.text(Some("zsh"), ["", "", &format!("{body} >/dev/null'"), ""]);
    r.request(&text, Some(""));
    let text = r.text(Some("zsh"), ["", "", &format!("{body}\nshort'"), ""]);
    r.request(&text, None);
    let text = r.text(Some("bash"), ["", "", "'encoded'", ""]);
    r.request(&text, None);
    // the bash shim gets a request without the prefix too
    let file = r.path("shell-snapshots/snapshot-bash-1-r.sh");
    let cwd = r.path("cwd-out");
    let text = format!(
        "source {file} 2>/dev/null || true && eval 'direct' < /dev/null && pwd -P >| {cwd}"
    );
    let seen = r.run("bash", &["-c", &text], "bash");
    r.see(&text, seen, None);
    r.end();
}

/// The file system decides which program a name starts.
#[cfg(target_os = "macos")]
#[test]
fn a_name_counts_in_any_case() {
    if !std::path::Path::new("/BIN").exists() {
        common::skipped("the file system is case-sensitive");
        return;
    }
    let env = Env::new("287-case");
    env.denied(&[
        "SUDO true",
        "\"Sudo\" true",
        "env SUDO true",
        "echo $(SUDO true)",
        "command Sudo true",
        "Rm -f \"$HOME/.Trash/saved\"",
        "GIT reset --hard",
        "Git push --force origin feat",
        "BASH -c 'sudo true'",
        "echo a | XARGS sudo",
        "echo a | xargs SUDO",
        "echo a | xargs -0n 1 SUDO",
        "echo a | xargs --max-args 1 SUDO",
        "echo 'true' | ZSH",
        "Find . -delete",
        "di\u{17f}kutil list",
        "SUDO true; echo ${(e)a}",
        "Git reset --hard; echo ${(e)a}",
        "$X SUDO true",
    ]);
    runs(
        &env,
        &ENTRIES,
        &[
            ("Rm -f s.sh", "RAN Rm -f s.sh\n"),
            ("Git status", "RAN Git status\n"),
            ("echo SUDO RM DD >/dev/null", ""),
            ("SUDO=1; echo $SUDO >/dev/null", ""),
        ],
    );
    // words that are no command do not count in a text that is only searched
    let seen = env.run("zsh", "echo MM/DD ${(U)a} RM");
    assert_eq!(seen.code, Some(0), "{}", seen.stderr);
}

#[test]
fn a_nul_in_an_argument_hides_nothing() {
    let env = Env::new("229");
    env.denied(&[
        "x=$'\\0'; git push ${x}--force origin feat",
        "x=$'\\0'; git push origin ${x}+feat",
        "git push $'\\0--force' origin feat",
        "x=$'\\0'; git reset --ha${x}rd",
        "x=$'\\0'; r${x}m -f \"$HOME/.Trash/saved\"",
        "$'r\\0m' -f \"$HOME/.Trash/saved\"",
        "x=$'\\0'; rm -f ${x}\"$HOME/.Trash/saved\"",
        "x=$'\\0'; sudo${x} true",
        "x=$'\\0'; env sud${x}o true",
        "x=$'\\0'; find . -del${x}ete",
        "x=$'\\0'; bash -c \"sud${x}o true\"",
        "echo a | xargs $'sud\\0o'",
    ]);
    runs(
        &env,
        &["agent", "zsh"],
        &[
            ("x=$'\\0'; rm -f s.sh${x}", "RAN rm -f s.sh\n"),
            ("x=$'\\0'; git log ${x}--oneline", "RAN git log --oneline\n"),
            ("printf 'a\\0b' | tr '\\0' ' ' >/dev/null", ""),
            ("echo $'a\\0rm' >/dev/null", ""),
        ],
    );
}

#[test]
fn a_nul_in_the_input_of_a_shell_hides_nothing() {
    Env::new("229-input").denied(&[
        "bash <<< $'sud\\0o true'",
        "x=$'\\0'; bash <<< \"sud${x}o true\"",
    ]);
}

/// Builtins that write a variable read its index again.
#[test]
fn an_index_that_is_read_again_is_checked() {
    let env = Env::new("287-index");
    env.denied(&[
        "read 'a[$(sudo true)]' <<< 1",
        "read -r 'a[`sudo true`]' <<< 1",
        "read \"a[\\$(sudo true)]\" <<< 1",
        "builtin read 'a[$(sudo true)]' <<< 1",
        "printf -v 'a[$(sudo true)]' x",
        "print -v 'a[$(sudo true)]' x",
        "typeset 'a[$(sudo true)]=1'",
        "typeset -i a='b[$(sudo true)]'",
        "typeset -i a; a='b[$(sudo true)]'",
        "export 'a[$(sudo true)]=1'",
        "let 'a[$(sudo true)]=1'",
        "getopts ab 'a[$(sudo true)]' -a",
        "set -A 'a[$(sudo true)]' 1",
        "a['$(sudo true)']=1",
        "echo $[ 'a[$(sudo true)]' ]",
        "x='a[$(sudo true)]'; echo $(( x ))",
        "x='a[$(sudo true)]' bash -c '(( x ))'",
        "env x='a[$(sudo true)]' bash -c '(( x ))'",
        "k='$(sudo true)'; read \"a[$k]\" <<< 1",
        "k='a[$(sudo true)]'; read $k <<< 1",
        "for k in 'a[$(sudo true)]'; do read $k <<< 1; done",
        "set -- 'a[$(sudo true)]'; read $1 <<< 1",
        "read x <<< 'a[$(sudo true)]'; echo $(( x ))",
        "zmodload zsh/stat; zstat -A 'a[$(sudo true)]' /",
        "zmodload zsh/datetime; strftime -s 'a[$(sudo true)]' %s 1",
        "zparseopts 'a:=b[$(sudo true)]'",
        "printf '%d\\n' 'path[$(sudo true)]'",
        "print -f '%d\\n' 'path[$(sudo true)]'",
        "[[ -v 'path[$(sudo true)]' ]]",
        "printf -- '%d' 'path[$(sudo true)]'",
        "printf '%-10s %5d' a 'path[$(sudo true)]'",
        "declare -a x; declare x='([$(sudo true)]=1)'",
        "read 'a[\\]$(sudo true)]' <<< 1",
        "a=1; unset 'a[\\]$(sudo true)]'",
        "typeset 'a[(e)\\]$(sudo true)]=1'",
        "read 'a[\"]\"$(sudo true)]' <<< 1",
        "a=1; read 'a[\\[]$(sudo true)]' <<< 1",
        r"read 'a[\\\]$(sudo true)]' <<< 1",
        r#"read 'a[\"x"]"$(sudo true)]' <<< 1"#,
        "printf '%ld\\n' 'path[$(sudo true)]'",
        "printf '%q%lld\\n' a 'path[$(sudo true)]'",
        "print -f%d 'path[$(sudo true)]'",
        "print -r -f'%ld' -- 'path[$(sudo true)]'",
        ": ${x:='a[$(sudo true)]'}; : $((x))",
        "echo ${x='a[$(sudo true)]'}; typeset -i y=x",
        "read 'a[$(rm -f \"$TARGET\")]' <<< 1",
        "read 'a[$(rm -f ../../.Trash/saved)]' <<< 1",
        "eval \"read 'a[\\$(sudo true)]' <<< 1\"",
        "echo $(read 'a[$(sudo true)]' <<< 1)",
    ]);
}

/// The same text where nothing reads it again.
#[test]
fn an_index_in_plain_text_runs() {
    let env = Env::new("287-plain");
    runs(
        &env,
        &ENTRIES,
        &[
            ("echo 'a[$(sudo true)]' >/dev/null", ""),
            ("printf '%s' 'a[$(sudo true)]' >/dev/null", ""),
            ("printf '%s\\n' commands 'git reset --hard' >/dev/null", ""),
            ("set -- commands 'sudo true'; echo $# >/dev/null", ""),
            ("printf '%-10s %s\\n' a 'x[`sudo x`]' >/dev/null", ""),
            (": ${m:='see [1] and $(sudo true)'}", ""),
            ("printf '* %.40s\\n' 'x[`sudo x`]' >/dev/null", ""),
            ("export MSG=\"[\\`sudo true\\`](u)\"", ""),
            ("grep -c 'a[$(sudo true)]' s.sh || true", ""),
            (
                "git commit -m 'read a[$(sudo x)]'",
                "RAN git commit -m read a[$(sudo x)]\n",
            ),
            ("m='see [1] and $(sudo true)'; echo \"$m\" >/dev/null", ""),
            ("m='a[1] and $(sudo true)'; echo \"$m\" >/dev/null", ""),
            ("cat > note <<'E'\nread 'a[$(sudo true)]'\nE", ""),
        ],
    );
    // in zsh this name is an array that cannot be read
    let text = "read -r commands <<'E'\ngit reset --hard\nE\necho \"$commands\" >/dev/null";
    runs(&env, &["bash", "sh"], &[(text, "")]);
    runs(
        &env,
        &["agent", "zsh"],
        &[
            ("read 'a[$((1+1))]' <<< 1", ""),
            ("read 'a[$(echo 1)]' <<< 1", ""),
            ("typeset -A m; read 'm[sudo]' <<< 1", ""),
            ("read 'a[$(rm -f s.sh; echo 1)]' <<< 1", "RAN rm -f s.sh\n"),
        ],
    );
}

#[test]
fn a_value_that_is_code_is_checked() {
    let env = Env::new("287-code");
    env.denied(&[
        "alias q='sudo true'; eval q",
        "typeset 'aliases[q]=sudo true'; eval q",
        "typeset -g 'functions[q]=sudo true'; q",
        "functions[q]='sudo true'; q",
        "set -A functions q 'sudo true'; q",
        "set +A functions q 'sudo true'; q",
        "zmodload zsh/zutil; zformat -a functions ' ' q 'sudo true'; q",
        "read 'functions[q]' <<< 'sudo true'; q",
        "printf -v 'functions[q]' 'sudo true'; q",
        "print -v 'functions[q]' 'sudo true'; q",
        "zstyle -e ':x' y 'sudo true'; zstyle -s ':x' y v",
        "zmodload zsh/zpty; zpty q 'sudo true'",
        "compgen -W '$(sudo true)'",
        "compgen -C 'sudo true' a",
        "mapfile -C 'sudo true;:' -c 1 a <<< 1",
        "setopt promptsubst; print -P '$(sudo true)'",
        "PS4='$(sudo true)'; set -x; :",
        "PS4='$(sudo true)' bash -xc :",
        "BASH_ENV='$(sudo true)' bash -c :",
        "export BASH_ENV='$(sudo true)'; bash -c :",
        "env ENV='$(sudo true)' sh -c :",
        "setopt promptsubst xtrace; printf -v PS4 '$(sudo true)'; :",
        "setopt promptsubst xtrace; read PS4 <<< '$(sudo true)'; :",
        "setopt promptsubst; for PS4 in '$(sudo true)'; do set -x; :; done",
        "setopt promptsubst xtrace; PROMPT4='$(sudo true)'; :",
        "zmodload zsh/zutil; zregexparse a b x /x/ '{sudo true}'",
        "declare -a x='($(sudo true))'",
        "unset PS4; : ${PS4:='$(sudo true)'}; set -x; :",
        "echo 'sudo true' | read 'functions[q]'; q",
        "echo 'sudo true' | while read 'aliases[q]'; do eval q; done",
        "read 'functions[q]' < s.sh; q",
        "read -d '' 'functions[q]' <<< : < s.sh; q",
        "print -z 'sudo true'; read -z 'functions[q]' <<< x; q",
        "print -z 'sudo true'; getln 'functions[q]'; q",
        "set -- -x 'sudo true'; zparseopts -A functions -- x:; -x",
        "read -u 3 'functions[q]' 3< s.sh; q",
        "zmodload zsh/system; sysread 'functions[q]' < s.sh; q",
        "v='($(sudo true))'; declare -a x=\"$v\"",
        "NULLCMD=sudo; > out",
        "READNULLCMD=sudo; < s.sh",
    ]);
    runs(
        &env,
        &ENTRIES,
        &[
            ("alias q='ls -l'", ""),
            ("PS4='+ $(date) '; true", ""),
            ("PS1='$(sudo x)'; true", ""),
            ("x='($(sudo true))'; echo \"$x\" >/dev/null", ""),
            ("export X='(see $(sudo true))'", ""),
            ("m='alias q=sudo'; echo \"$m\" >/dev/null", ""),
        ],
    );
    runs(
        &env,
        &["agent", "zsh"],
        &[
            ("typeset -g 'functions[q]=echo rm'; q >/dev/null", ""),
            ("read 'functions[q]' <<< 'echo a'; q >/dev/null", ""),
            ("q() { :; }; unset 'functions[q]' 2>/dev/null || true", ""),
            ("echo a | read x; echo $x >/dev/null", ""),
            ("setopt promptsubst; print -P '$(echo a)' >/dev/null", ""),
            ("zstyle ':x' y 'sudo true'", ""),
            ("print '$(sudo true)' >/dev/null", ""),
        ],
    );
}

/// A start file can have definitions that the command never uses.
#[test]
fn a_file_that_is_read_can_have_an_alias() {
    let env = Env::new("287-file");
    let rc = "alias up='sudo true'\nx=1\n";
    std::fs::write(env.sb.work.join("rc"), rc).unwrap();
    runs(
        &env,
        &["agent", "zsh"],
        &[("source ./rc; echo $x >/dev/null", "")],
    );
}

/// A long text with many indexes is no more work than its length.
#[test]
fn a_long_value_with_indexes_runs() {
    let env = Env::new("287-long");
    let value = r#"{"a": [1,2], "b": "$(x)"} "#.repeat(3000);
    runs(&env, &["agent", "zsh"], &[(&format!("J='{value}'; :"), "")]);
    runs(
        &env,
        &["agent", "zsh"],
        &[(&format!("export J='{value}'"), "")],
    );
}

/// Each alias names the next one.
#[test]
fn a_long_chain_of_aliases_ends() {
    let mut r = Requests::new("287-chain");
    let chain: String = (0..20_000)
        .map(|k| format!("alias -- a{k}='a{}'\n", k + 1))
        .collect();
    r.snapshots(&chain);
    let text = r.text(Some("zsh"), ["", "", "'print x; a0'", ""]);
    r.request(&text, None);
    r.end();
}

/// The forms in which zsh and bash print a function or an alias.
#[test]
fn a_definition_is_read_as_it_is_printed() {
    let mut r = Requests::new("287-printed");
    r.snapshots(concat!(
        "quiet () {\n\ttrue\n} > /dev/null\n",
        "wipe () {\n\tsudo true\n}\n",
        "json () {\n\tcat > /dev/null <<EOF\n{\n}\nEOF\n\twipe\n}\n",
        "usage () {\n\trepeat 1\n\tdo\n\t\ttrue\n\tdone\n",
        "\tcat > /dev/null <<'X'\nsudo apt install x\nX\n}\n",
        "text () {\n\tawk 'BEGIN {\nexit\n}\n' < /dev/null\n\tsudo true\n}\n",
        "alias -- color='git -c color.ui=\"auto\"'\n",
        "alias -- lines=$'true\\nsudo true'\n",
        "alias -- open='true\nsudo true'\n",
        "alias -- last='sudo true'\n",
    ));
    for command in [
        "'wipe'",
        "'json'",
        "'color push --force'",
        "'lines'",
        "'open'",
        "'last'",
        "'text'",
        "'wi\\\npe'",
        "'$'\"'\"'w\\x69pe'\"'\"''",
        "'eval $'\"'\"'w\\x69pe'\"'\"''",
        "'x=wi; ${x}pe'",
        "'repeat 1; do wipe; done'",
        "'if true; then wipe; fi; repeat 1; do true; done'",
        "'repeat 1; do true; done; eval \"$(cat <<\"E\"\nwipe\nE\n)\"'",
        "'repeat 1; do true; done; source /dev/stdin <<\"E\"\nwipe\nE'",
    ] {
        let text = r.text(Some("zsh"), ["", "", command, ""]);
        r.request(&text, None);
    }
    for (command, log) in [
        ("'quiet'", ""),
        ("'usage'", ""),
        ("'color status'", "RAN git -c color.ui=auto status\n"),
    ] {
        let text = r.text(Some("zsh"), ["", "", command, ""]);
        r.request(&text, Some(log));
    }
    r.end();
}

/// A control character is written in another way in bash than in zsh.
#[test]
fn a_nul_that_is_written_as_a_control_character_hides_nothing() {
    let mut r = Requests::new("229-control");
    for (shell, command, log) in [
        ("bash", r"git push $'--force\c@zz' origin feat", None),
        ("bash", r"$'su\c@zz'do true", None),
        ("bash", r"eval $'su\c@zz'do true", None),
        (
            "bash",
            r"x=$'a\cAb'; git log ${#x}",
            Some("RAN git log 3\n"),
        ),
        (
            "zsh",
            r"zmodload zsh/datetime; git push $'--force\C-@zz' origin feat",
            None,
        ),
        (
            "zsh",
            r"zmodload zsh/datetime; git push $'--force\C@zz' origin feat",
            None,
        ),
        (
            "zsh",
            r"x=$'a\C-ab'; git log ${#x}",
            Some("RAN git log 3\n"),
        ),
    ] {
        let text = r.text(Some(shell), ["", "", &quote(command), ""]);
        // the zsh shim gives the text to zsh, whatever the snapshot is
        let seen = r.run("rush-agent", &[&text], shell);
        r.see(&text, seen, log);
    }
    r.end();
}

/// What a removal removes must be written out in a form that is not known.
#[test]
fn an_unknown_form_refuses_a_removal_that_is_not_written_out() {
    let mut r = Requests::new("287-unwritten");
    std::fs::create_dir(r.env.sb.work.join("sub")).unwrap();
    let victim = r.env.sb.victim.clone();
    let protected = r.env.sb.home.join(".Trash/saved").display().to_string();
    for command in [
        "rm -f *.log",
        "d=s.sh; rm -f \"$d\"",
        "cd sub && rm -f s",
        "find . -name x -exec rm {} +",
        &format!("rm -f {protected}"),
    ] {
        let text = r.text(
            Some("zsh"),
            ["\\builtin hash -r; ", "", &quote(command), ""],
        );
        r.request(&text, None);
    }
    // Issue #330: a literal non-protected path outside the workspace is allowed directly.
    let outside_cmd = format!("rm -f {victim}");
    let outside_text = r.text(
        Some("zsh"),
        ["\\builtin hash -r; ", "", &quote(&outside_cmd), ""],
    );
    r.request(&outside_text, Some(&format!("RAN rm -f {victim}\n")));
    let text = r.text(
        Some("zsh"),
        ["\\builtin hash -r; ", "", "'rm -f *.log'", ""],
    );
    let seen = r.run("rush-agent", &[&text], "zsh");
    assert!(seen.stderr.contains("literal paths"), "{}", seen.stderr);
    r.end();
}

#[test]
fn a_refusal_names_the_definition() {
    let r = Requests::new("287-named");
    r.snapshots("wipe () {\n\tsudo true\n}\nalias -- short='sudo true'\n");
    for (command, want) in [("'wipe'", "function `wipe'"), ("'short'", "alias `short'")] {
        let text = r.text(Some("zsh"), ["", "", command, ""]);
        let seen = r.run("rush-agent", &[&text], "zsh");
        assert!(seen.stderr.contains(want), "{}", seen.stderr);
    }
}

/// What a function removes is known only when it runs, in a Git repository or not.
#[test]
fn a_function_with_unknown_targets_runs_outside_a_repository() {
    let mut r = Requests::new("287-no-repository");
    r.snapshots("tidy () {\n\t[ -z \"$1\" ] || rm -f \"$1\"\n\tgit log\n}\n");
    let dir = r.path("plain");
    std::fs::create_dir(&dir).unwrap();
    for command in ["tidy", "zmodload zsh/datetime; tidy"] {
        let text = r.text(Some("zsh"), ["", "", &quote(command), ""]);
        let mut c = r.env.sb.command(RUSH);
        c.arg0(r.path("shims/rush-agent"))
            .arg(&text)
            .current_dir(&dir)
            .env("SHELL", "/bin/zsh")
            .env("PWD", std::fs::canonicalize(&dir).unwrap())
            .env("RUSH_SHIM_DIR", r.path("shims"))
            .env("CLAUDE_CODE_SHELL_PREFIX", r.path("shims/rush-agent"))
            .env("RUSH_DAEMON_DIR", r.path("none"));
        let seen = Env::output(c);
        r.see(command, seen, Some("RAN git log\n"));
    }
    r.end();
}

/// A backslash keeps a quote in `$'...'`, also behind the start of a control character.
#[test]
fn a_control_character_does_not_end_the_string() {
    let mut r = Requests::new("229-end");
    for (shell, command) in [
        ("bash", r"echo $'\c\''; sudo true #'"),
        ("bash", r#"eval "echo \$'\\c\\''; sudo true #'""#),
        ("zsh", r#"eval "echo \$'\\c\\''; sudo true #'""#),
        ("zsh", r"zmodload zsh/datetime; echo $'\C-\''; sudo true #'"),
        ("zsh", r"zmodload zsh/datetime; echo $'\M-\''; sudo true #'"),
        (
            "zsh",
            r"zmodload zsh/datetime; echo $'\C-\M-\''; sudo true #'",
        ),
        ("zsh", r"zmodload zsh/datetime; eval $'true\C-\nsudo true'"),
        ("zsh", r"zmodload zsh/datetime; eval $'true\c\nsudo true'"),
        // the text as it stands counts too
        ("zsh", r"eval $'true\C-?'"),
        ("zsh", r"eval $'true\C-*'"),
        ("zsh", r#"eval "eval \$'true\\C-?'""#),
        ("bash", r"eval $'sudo\x5c\x'"),
    ] {
        let text = r.text(Some(shell), ["", "", &quote(command), ""]);
        r.request(&text, None);
    }
    r.end();
}

/// A name in a string or a here document defines nothing, and a `}` there ends nothing.
#[test]
fn the_index_knows_what_is_a_definition() {
    let braces = "}\n".repeat(21);
    for (k, (snapshot, command)) in [
        (
            "alias -- p='sudo true'\nf () {\n\tawk '\n\tfunction p(a) { return a }\n' < /dev/null\n}\n".to_string(),
            "p",
        ),
        (
            "alias -- p='sudo true'\nf () {\n\tcat <<E\np () {\nE\n}\n".to_string(),
            "eval p",
        ),
        ("p () {\n\tx=\"$(printf \"a\n}\nb\")\"\n\tsudo true\n}\n".to_string(), "p"),
        ("p () {\n\techo $'a\\'\n}\n'\n\tsudo true\n}\n".to_string(), "p"),
        ("p () {\n\tx=\"${y:-\"\n}\n\"}\"\n\tsudo true\n}\n".to_string(), "p"),
        (format!("p () {{\n\tcat <<E\n{braces}E\n\tsudo true\n}}\n"), "p"),
        ("p () {\n\tsudo true\n}\n".to_string(), "eval ${x:-p}"),
        ("p () {\n\tsudo true\n}\n".to_string(), "eval \\$\\'\\\\x70\\'"),
        ("p () {\n\tsudo true\n}\n".to_string(), "x=p; ${~x}"),
        ("p () {\n\tsudo true\n}\n".to_string(), "eval ${:-p}"),
        ("p () {\n\tsudo true\n}\n".to_string(), "x=p; $=x"),
        ("if true; then\n  function p {\n  sudo true\n}\nfi\n".to_string(), "p"),
        (
            "if true; then\n  function p {\n\techo '\n}\n# x\n'\n\tsudo true\n  }\nfi\n".to_string(),
            "p",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut r = Requests::new(&format!("287-index-{k}"));
        r.snapshots(&snapshot);
        let text = r.text(Some("zsh"), ["", "", &quote(command), ""]);
        r.request(&text, None);
        r.end();
    }
}

/// Wherever a text with a control character stands, it is refused when it can run as code.
#[test]
fn a_control_character_in_code_is_refused_in_every_place() {
    let mut r = Requests::new("229-places");
    let texts = [
        r"eval $'true\C-\u3b\tsudo true'",
        r"eval $'true\M-\U3b\tsudo true'",
        r"eval $'true\C-\M-\x3b\tsudo true'",
        r"eval $'true\C-\u3b\tgit push --force origin main'",
        r"eval $'true\C-\u3b\trm -rf ../outside/victim'",
        r"sh -c $'true\C-\u3b\tsudo true'",
        r"source /dev/stdin <<< $'true\C-\u3b\tsudo true'",
        r"eval $'true\c;sudo true'",
    ];
    let ticks = |t: &str| format!("`{}`", t.replace('\\', "\\\\"));
    for text in texts {
        for command in [
            text.to_string(),
            format!("echo $({text})"),
            format!("echo {}", ticks(text)),
            format!("echo \"{}\"", ticks(text)),
            format!("x={}", ticks(text)),
            format!("cat <<E\n$({text})\nE"),
            format!("cat <<E\n{}\nE", ticks(text)),
            format!("echo $(( {} 1 ))", ticks(text)),
            format!("echo ${{x:-{}}}", ticks(text)),
            format!("eval {}", quote(text)),
            format!("sh -c {}", quote(text)),
            format!("echo $(echo {})", ticks(text)),
            format!("cat <<E\n$(( {} 1 ))\nE", ticks(text)),
            format!("diff <(echo {}) /dev/null", ticks(text)),
            format!("if [[ -n x ]] {{ {text} }}"),
        ] {
            let text = r.text(Some("zsh"), ["", "", &quote(&command), ""]);
            r.request(&text, None);
        }
    }
    // not code
    let text = r.text(
        Some("zsh"),
        ["", "", &quote(r"x=$'a\C-\u3bb'; git log ${#x}"), ""],
    );
    r.request(&text, Some("RAN git log 2\n"));
    r.end();
}

/// The names of the snapshot are found in a command that rush cannot parse.
#[test]
fn a_quoted_name_of_the_snapshot_is_found_without_a_parser() {
    let mut r = Requests::new("287-quoted");
    r.snapshots("p () {\n\tsudo true\n}\n");
    for name in ["$'p'", r"$'\x70'", r#"$'\x70'"""#] {
        for (shell, command) in [
            ("zsh", format!("if [[ -n x ]] {{ true }}; {name}")),
            ("zsh", format!("for x (a) true; {name}")),
            ("zsh", format!("{{ true }} always {{ true }}; {name}")),
            ("zsh", format!("echo *(.N); {name}")),
            ("bash", format!("[[ -n 1 ]] && {name}")),
            ("bash", format!("(( 1 )) && {name}")),
            ("bash", format!("{name}; [[ -n 1 ]]")),
        ] {
            let text = r.text(Some(shell), ["", "", &quote(&command), ""]);
            r.request(&text, None);
        }
    }
    r.end();
}

/// The end of the function before it is not known, so neither is what this one does.
#[test]
fn a_function_without_a_known_text_is_refused() {
    let mut r = Requests::new("287-swallowed");
    r.snapshots(
        "a () {\n\tx=(\n1\n)\n}\ntypeset -g zz=1\np () {\n\tsudo true\n}\nq () {\n\ttrue\n}\n",
    );
    for command in ["p", "eval p"] {
        let text = r.text(Some("zsh"), ["", "", &quote(command), ""]);
        r.request(&text, None);
    }
    r.end();
}
