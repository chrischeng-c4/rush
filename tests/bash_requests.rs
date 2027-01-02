//! Issue 288: a tool request without a snapshot has the rules of `SHELL`. For bash, rush
//! runs what it knows to be the same there. The rest takes the same way as with zsh.
//!
//! No run here is a login shell, and `sudo` and `rm` are stand-ins that write a log.

mod common;

use common::guard::{Env, Seen};
use common::{Fixture, RUSH};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Case {
    fx: Fixture,
}

#[derive(Debug, PartialEq)]
struct Outcome {
    code: Option<i32>,
    stdout: String,
    /// The file of `pwd -P`, if the request wrote it.
    cwd: Option<String>,
}

impl Case {
    fn new(name: &str) -> Case {
        let mut c = Case {
            fx: Fixture::new(&format!("288-{name}")),
        };
        // the paths of the tests have no symlink, unless a test makes one
        c.fx.dir = fs::canonicalize(&c.fx.dir).unwrap();
        for dir in ["work/.git", "work/sub", "bin", "trash", "shell-snapshots"] {
            fs::create_dir_all(c.fx.dir.join(dir)).unwrap();
        }
        for name in ["rm", "sudo"] {
            let file = c.fx.dir.join("bin").join(name);
            let log = c.path("ran.log");
            fs::write(&file, format!("#!/bin/sh\necho {name} \"$@\" >> {log}\n")).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(c.fx.dir.join("marker"), "keep").unwrap();
        fs::write(c.fx.dir.join("work/a.txt"), "a\nb\n").unwrap();
        fs::write(c.fx.dir.join("work/b.txt"), "c\n").unwrap();
        fs::write(c.fx.dir.join("work/lib.sh"), "V=lib\n").unwrap();
        fs::write(c.fx.dir.join("work/early.sh"), "V=1; return 3; V=2\n").unwrap();
        c
    }

    fn path(&self, name: &str) -> String {
        self.fx.dir.join(name).to_str().unwrap().to_string()
    }

    fn request(&self, command: &str) -> String {
        let command = command.replace('\'', r#"'"'"'"#);
        format!(
            "{{ \\builtin shopt -u extglob failglob || \\builtin setopt NO_EXTENDED_GLOB; }} >/dev/null 2>&1 || true && \
             export FROM_ENV='a  b' && eval '{command}' < /dev/null && pwd -P >| {}",
            self.path("cwd")
        )
    }

    fn run(&self, program: &str, args: &[&str], env: &[(&str, &str)]) -> Seen {
        let mut c = common::command(program);
        c.args(args)
            .current_dir(self.path("work"))
            .env("HOME", &self.fx.dir)
            .env("ZDOTDIR", &self.fx.dir)
            .env("PWD", self.path("work"))
            .env("OLDPWD", self.path("trash"))
            .env("LC_ALL", "C")
            .env("PATH", format!("{}:/usr/bin:/bin", self.path("bin")))
            .env("SHELL", "/bin/bash")
            .env("RUSH_DAEMON_DIR", self.path("none"))
            .env("RUSH_TRASH_DIR", self.path("trash"))
            .env("RUSH_AGENT_TRACE", self.path("trace"))
            .env_remove("BASH_ENV")
            .env_remove("ENV")
            .envs(env.iter().copied());
        Env::output(c)
    }

    fn agent(&self, request: &str, env: &[(&str, &str)]) -> Seen {
        self.run(RUSH, &["--agent-prefix", request], env)
    }

    /// Reads a file and removes it, for the next run.
    fn take(&self, name: &str) -> Option<String> {
        let text = fs::read_to_string(self.path(name)).ok();
        let _ = fs::remove_file(self.path(name));
        text
    }

    fn outcome(&self, seen: &Seen) -> Outcome {
        Outcome {
            code: seen.code,
            stdout: seen.stdout.clone(),
            cwd: self.take("cwd"),
        }
    }

    /// Runs the command in bash and as a request. Returns the route of rush, and what
    /// rush and bash wrote to standard error.
    fn same(&self, command: &str, env: &[(&str, &str)]) -> (String, String, String) {
        let request = self.request(command);
        let bash = self.run("/bin/bash", &["-c", &request], env);
        let want = self.outcome(&bash);
        let _ = self.take("trace");
        let rush = self.agent(&request, env);
        assert_eq!(
            self.outcome(&rush),
            want,
            "{command} {env:?}: {}",
            rush.stderr
        );
        (self.take("trace").unwrap(), rush.stderr, bash.stderr)
    }
}

const LOCALES: [&str; 2] = ["C", "en_US.UTF-8"];

#[test]
fn rush_runs_what_is_the_same_in_bash() {
    let c = Case::new("same");
    for command in [
        "true",
        "false",
        "exit 3",
        "exit 0",
        "false; exit $?",
        "(exit 4); echo $?",
        r#"v="a b"; for i in $v; do echo "<$i>"; done"#,
        "printf '<%s>\\n' $FROM_ENV \"$FROM_ENV\"",
        "echo *.none; echo *.txt",
        "ls *.none; echo $?",
        "x='*.txt'; echo $x \"$x\"",
        "IFS=:; v=a:b; echo $v",
        "echo a | { v=1; cat; }; echo \"[$v]\"",
        "echo -e 'a\\tb'; echo 'a\\tb'",
        "false | true; echo $?",
        "set -o pipefail; false | true; echo $?",
        "f() { echo in $1; return 5; }; f x; echo $?",
        "for i in 1 2 3; do [ $i = 2 ] && continue; echo $i; done",
        "while :; do echo once; break; done",
        "f() { for i in 1 2; do return $i; done; }; f; echo $?",
        "cd sub && pwd -P",
        "cd sub; cd ..; echo $?",
        "trap 'echo bye' EXIT; echo hi",
        "trap 'echo bye' EXIT; exit 2",
        ". ./lib.sh; echo $V",
        "cat a.txt | grep b | wc -l",
        "cat <<X\nhi $((1+2)) $FROM_ENV\nX",
        "echo a\necho 'é ü' | tr -d a",
        "[ -f a.txt ] && test 1 -lt 2 && echo yes",
        "x=$(cat b.txt; exit 3); echo $? $x",
        "echo ${NONE:-d} ${FROM_ENV#a} ${#FROM_ENV}",
        "echo b >out.txt; cat out.txt",
        "set -- a b; echo $2 $#",
        "D=/bin; \"$D/echo\" a; $D/echo b",
        "export D=$FROM_ENV E=x$FROM_ENV\\ z; echo \"$D|$E\"",
        "export D=$(echo 'p  q'); echo \"$D\"",
        "readonly D=$FROM_ENV; echo \"$D\"",
        "touch D=a; export D=*; echo \"$D\"",
        "'export' D=$FROM_ENV; echo \"$D\"",
        "command echo a; builtin echo b",
    ] {
        for locale in LOCALES {
            let (route, rush, bash) = c.same(command, &[("LC_ALL", locale)]);
            assert_eq!(route, "rush\t\n", "{command}");
            assert_eq!(rush, bash, "{command}");
        }
    }
    // the words of an error are those of rush
    for command in ["cd nodir", "echo a; echo $((1/0)); echo b"] {
        let (route, rush, bash) = c.same(command, &[]);
        assert_eq!(route, "rush\t\n", "{command}");
        assert!(rush.starts_with("rush: ") && !bash.is_empty(), "{command}");
    }
}

/// What rush does not run with the rules of bash takes the same way as with zsh.
#[test]
fn what_rush_does_not_confirm_is_run_as_with_zsh() {
    for command in [
        "return 2; echo after",
        "(return 2); echo $?",
        "break; echo after",
        "if true; then continue; fi; echo after",
        "f() { break; }; for i in 1 2; do f; echo $i; done",
        "for i in 1 2; do (break); echo $i; done",
        "echo ${X?unset}; echo after",
        "f() { echo ${1:?no}; }; f; echo after",
        "set -e; false; echo after",
        "set -eu; echo $NOPE; echo after",
        "set -o errexit; false; echo after",
        "builtin set -e; false; echo after",
        "command return 2; echo after",
        "\\return 2; echo after",
        "trap 'echo err' ERR; false; echo after",
        "export -f nosuch; echo $?",
        "exit x; echo after",
        "D=a; export D+=b; echo $D",
        "export D=a:~; echo $D",
        "D=1 export E=2; echo \"[$D]\"",
        "D=1 :; echo \"[$D]\"",
        "exit 1 2; echo after",
        "'' ; echo $?",
        "printf '%q\\n' 'a b'",
        "n=D; export $n=$FROM_ENV; echo \"$D\"",
        "echo a\\",
        "cd - >/dev/null; pwd -P",
        "cd sub; cd -",
        "echo \"[$OLDPWD]\"",
        "echo $BASH_VERSION",
        "echo {a,b}",
        "echo a | read v; echo \"[$v]\"",
        "shopt extglob; echo $?",
        "echo ~+",
        "umask -S",
        "[ -o errexit ]",
        "[ -v FROM_ENV ]",
        "hash",
        "getopts ab o -a",
        "exec 2>&1; echo a",
        "trap -p",
        "command -V cd",
        "cd -P sub /",
        "unset -n x",
        "kill -l",
        "c='set -e'; $c; echo after",
        "x=y; y=z; echo ${!x}",
        "a=(x y); echo ${a[1]}",
        "o=-v; printf $o out x",
        "O=-e; set $O; echo after",
        "printf '%s\\n' 'g(){ echo g; }' > g.sh; . ./g.sh; unset g; g",
    ] {
        same_as_with_zsh(command, &[]);
    }
}

/// Runs the request with each of the two as `SHELL`, in a place made for it. The trace,
/// the status, the output and the directory are the same.
fn same_as_with_zsh(command: &str, env: &[(&str, &str)]) {
    // the tests run at the same time, so each call has its own place
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let name = format!("as-zsh-{}", CALLS.fetch_add(1, Ordering::Relaxed));
    let [zsh, bash] = ["/bin/zsh", "/bin/bash"].map(|shell| {
        // the same place for both, so that the words of an error are the same
        let c = Case::new(&name);
        let mut env = env.to_vec();
        env.push(("SHELL", shell));
        for name in ["m1", "m2"] {
            fs::write(c.path(name), name).unwrap();
        }
        let seen = c.agent(&c.request(command), &env);
        let trace = c.take("trace").unwrap_or_default();
        assert!(!trace.starts_with("bash\t"), "{command}: {trace}");
        let (outcome, ran) = (c.outcome(&seen), c.take("ran.log"));
        (trace, outcome, seen.stderr, ran, files(&c.fx.dir))
    });
    assert_eq!(bash, zsh, "{command}");
}

/// The files below a directory with their text, in the order of the names.
fn files(dir: &std::path::Path) -> Vec<(String, String)> {
    let mut all = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(files(&path));
        } else {
            let text = fs::read(&path).unwrap_or_default();
            all.push((
                path.display().to_string(),
                String::from_utf8_lossy(&text).into_owned(),
            ));
        }
    }
    all.sort();
    all
}

/// `return` in a file ends the file, in rush too.
#[test]
fn return_ends_a_sourced_file() {
    let c = Case::new("return-sourced");
    let (route, rush, bash) = c.same(". ./early.sh; echo $? $V", &[]);
    assert_eq!((route.as_str(), rush), ("rush\t\n", bash));
}

/// bash reads these before the command, or takes functions from them, so rush does not
/// confirm a request then.
#[test]
fn a_request_with_variables_of_bash_is_run_as_with_zsh() {
    let c = Case::new("environment");
    fs::write(c.path("start.sh"), "echo started\n").unwrap();
    let start = c.path("start.sh");
    for (name, value) in [
        ("BASH_ENV", start.as_str()),
        ("SHELLOPTS", "nounset"),
        ("POSIXLY_CORRECT", "1"),
        ("BASH_FUNC_echo%%", "() { builtin echo mine; }"),
        ("BASH_FUNC_echo()", "() { builtin echo mine; }"),
    ] {
        same_as_with_zsh("echo a", &[(name, value)]);
        let seen = c.agent(&c.request("echo a"), &[(name, value)]);
        assert_eq!(
            (seen.code, seen.stdout.as_str()),
            (Some(0), "a\n"),
            "{name}: {}",
            seen.stderr
        );
        assert!(
            c.take("trace").is_some_and(|t| !t.starts_with("bash\t")),
            "{name}"
        );
    }
    let (route, ..) = c.same("echo a", &[("BASH_ENV", "")]);
    assert_eq!(route, "rush\t\n");
}

#[test]
fn the_snapshot_or_shell_selects_the_rules() {
    let c = Case::new("select");
    for kind in ["zsh", "bash"] {
        let file = c.path(&format!("shell-snapshots/snapshot-{kind}-1-r.sh"));
        fs::write(file, "").unwrap();
    }
    for (snapshot, shell, want) in [
        ("", "/bin/bash", "<a><b>"),
        ("", "/opt/none/bash", "<a><b>"),
        ("", "/bin/zsh", "<a b>"),
        ("", "/bin/sh", "<a b>"),
        ("", "", "<a b>"),
        ("zsh", "/bin/bash", "<a b>"),
        ("bash", "/bin/zsh", "<a><b>"),
    ] {
        let source = match snapshot {
            "" => String::new(),
            kind => format!(
                "source {} 2>/dev/null || true && ",
                c.path(&format!("shell-snapshots/snapshot-{kind}-1-r.sh"))
            ),
        };
        let env = [("SHELL", shell)];
        let place = format!("snapshot {snapshot:?} SHELL {shell:?}");
        // the name of the snapshot of zsh in the command does not count
        let split = "v=\"a b\"; printf '<%s>' $v; : /shell-snapshots/snapshot-zsh-1";
        let request = format!("{source}{}", c.request(split));
        let seen = c.agent(&request, &env);
        assert_eq!(seen.stdout, want, "{place}: {}", seen.stderr);
        // the dry run gives the same answer, and runs nothing
        for command in [split, "echo {a,b}"] {
            let request = format!("{source}{}", c.request(command));
            let dry = c.run(RUSH, &["--agent-coverage", &request], &env).stdout;
            let route = if snapshot == "bash" { "bash" } else { "rush" };
            assert!(
                dry.starts_with(&format!("route={route}\n")),
                "{place}: {command}: {dry}"
            );
        }
    }
}

#[test]
fn a_deletion_goes_to_the_trash_or_is_denied() {
    // Issue #330: non-protected targets run directly (no Trash redirect);
    // protected targets and unknown commands handed to another shell stay denied.
    let allowed = [
        "rm ../marker",
        "rm \"$HOME/marker\"",
        "v=../marker; rm -f $v",
        "for i in 1; do rm ../marker; done",
        "x=$(rm ../marker)",
        "set -e; rm ../marker",
        "[[ a == a ]] && rm \"$HOME/marker\"",
    ];
    let denied = [
        "a=(1); rm ../marker",
        "shopt extglob; $CMD # rm",
        "sudo true",
        "rm ..",
    ];
    for (command, ok) in allowed
        .iter()
        .map(|c| (c, true))
        .chain(denied.iter().map(|c| (c, false)))
    {
        let c = Case::new("delete");
        let seen = c.agent(&c.request(command), &[]);
        assert_eq!(c.take("trash/marker"), None, "{command}");
        assert!(!seen.stderr.contains("trash"), "{command}: {}", seen.stderr);
        let code = if ok { 0 } else { 126 };
        assert_eq!(seen.code, Some(code), "{command}: {}", seen.stderr);
        if !ok {
            assert_eq!(c.take("ran.log"), None, "{command}");
            assert!(
                seen.stderr.starts_with("rush: guard: not run: "),
                "{command}: {}",
                seen.stderr
            );
        }
    }
}

/// Each command has the stdout, status and directory of bash, whoever runs it.
fn as_in_bash(name: &str, commands: &[&str]) {
    let c = Case::new(name);
    let mut wrong = Vec::new();
    for command in commands {
        for locale in LOCALES {
            let env = [("LC_ALL", locale)];
            let request = c.request(command);
            let bash = c.run("/bin/bash", &["-c", &request], &env);
            let want = c.outcome(&bash);
            let rush = c.agent(&request, &env);
            let got = c.outcome(&rush);
            if got != want {
                wrong.push(format!(
                    "{locale} {command}\n  bash {want:?}\n  rush {got:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn printf_into_a_variable() {
    as_in_bash(
        "printf-v",
        &[
            "printf -v out '%s' x; echo \"[$out]\"",
            "printf -v d '%s' sub; cd \"$d\"; pwd",
            "printf -- '%s\\n' -v",
        ],
    );
}

#[test]
fn a_tilde_after_a_colon_or_equals() {
    as_in_bash(
        "tilde",
        &[
            "x=~/a:~; echo $x",
            "x=a:~/b; echo \"$x\"",
            "x=a:~ ; echo $x",
            "f() { local x=a:~; echo $x; }; f",
            "echo a=~ b:~",
        ],
    );
}

#[test]
fn arithmetic_in_brackets() {
    as_in_bash(
        "brackets",
        &[
            "echo $[1+2]",
            "echo \"v=$[2*3]\"",
            "x=$[4-1]; echo $x",
            "cat <<X\n$[1+1]\nX",
        ],
    );
}

#[test]
fn ifs_has_a_value() {
    as_in_bash(
        "ifs",
        &[
            "o=$IFS; IFS=:; IFS=$o; v=\"a b\"; printf '<%s>' $v",
            "[ -n \"$IFS\" ] && echo set",
            "printf '%s' \"$IFS\" | od -c",
            "echo ${#IFS} ${IFS+set}",
            "unset IFS; v=\"a b\"; printf '<%s>' $v",
        ],
    );
}

#[test]
fn the_length_of_a_value() {
    as_in_bash(
        "length",
        &[
            "v=é; echo ${#v}",
            "v='a é'; echo ${#v}",
            "set -- é; echo ${#1}",
        ],
    );
}

#[test]
fn unset_of_a_function() {
    same_as_with_zsh("f(){ echo hi; }; unset f; f", &[]);
    as_in_bash(
        "unset",
        &[
            "f(){ echo hi; }; unset -f f; f",
            "f=1; f(){ echo hi; }; unset f; f; echo \"[$f]\"",
        ],
    );
}

#[test]
fn an_indirect_parameter() {
    same_as_with_zsh("set -- a b c; echo ${!#}", &[]);
}

/// The forms that were compared are run by rush.
#[test]
fn only_known_forms_are_run_by_rush() {
    let c = Case::new("known");
    for command in [
        "printf -- '%s %d %%\\n' a 1",
        "command -v cd",
        "cd -P sub && pwd",
        "umask",
        "umask 022; umask",
        "x=1; unset x; unset -v FROM_ENV; echo \"[$x$FROM_ENV]\"",
        "set -- a b c; shift; shift 1; echo $1",
        "sleep 0 & wait $!; echo $?",
        "kill -0 $$; echo $?",
        "f() { echo $#; }; f a b",
    ] {
        let (route, rush, bash) = c.same(command, &[]);
        assert_eq!(route, "rush\t\n", "{command}");
        assert_eq!(rush, bash, "{command}");
    }
}

#[test]
fn a_shell_that_is_not_there() {
    let c = Case::new("no-shell");
    for command in ["set -e; echo a", "echo {a,b}"] {
        let seen = c.agent(&c.request(command), &[("SHELL", "/opt/none/bash")]);
        assert_eq!(seen.code, Some(0), "{command}: {}", seen.stderr);
        assert!(seen.stdout.starts_with('a'), "{command}: {}", seen.stdout);
    }
}

#[test]
fn a_cd_of_the_preamble_counts_for_the_guard() {
    for (cd_dir, command, ok) in [
        ("..", "set -e; rm marker", true),
        ("sub", "shopt extglob; rm ../../.Trash/saved", false),
    ] {
        let c = Case::new("preamble");
        let request = format!(
            "cd {cd_dir} && eval '{command}' < /dev/null && pwd -P >| {}",
            c.path("cwd")
        );
        let seen = c.agent(&request, &[]);
        let code = if ok { 0 } else { 126 };
        assert_eq!(seen.code, Some(code), "{command}: {}", seen.stderr);
        assert_eq!(c.take("trash/marker"), None, "{command}");
        if !ok {
            assert_eq!(c.take("ran.log"), None, "{command}");
        }
    }
}

/// The same for the requests that zsh runs: with a zsh snapshot or none, given to
/// `--agent-prefix` or to the zsh shim.
#[test]
fn a_cd_of_the_preamble_counts_when_zsh_runs_the_command() {
    for snapshot in [true, false] {
        for shim in [false, true] {
            let c = Case::new("preamble-zsh");
            // the program that zsh would find is the stand-in
            let file = c.path("shell-snapshots/snapshot-zsh-1-p.sh");
            let path = format!("export PATH={}:/usr/bin:/bin\n", c.path("bin"));
            fs::write(&file, path).unwrap();
            let source = if snapshot {
                format!("source {file} 2>/dev/null || true && ")
            } else {
                String::new()
            };
            // zsh has to run `zmodload`, so rush cannot look at the command when it runs
            let request = format!(
                "{source}cd .. && eval 'zmodload zsh/datetime; rm marker' < /dev/null && pwd -P >| {}",
                c.path("cwd")
            );
            let place = format!("snapshot {snapshot} shim {shim}");
            let env = [("SHELL", "/bin/zsh")];
            let seen = if shim {
                fs::create_dir_all(c.path("shims")).unwrap();
                std::os::unix::fs::symlink(RUSH, c.path("shims/zsh")).unwrap();
                c.run(&c.path("shims/zsh"), &["-c", &request], &env)
            } else {
                c.agent(&request, &env)
            };
            assert_eq!(c.take("ran.log"), None, "{place}");
            assert_eq!(c.take("marker").as_deref(), Some("keep"), "{place}");
            assert_eq!(seen.code, Some(126), "{place}: {}", seen.stderr);
        }
    }
}

#[test]
fn the_c_locale_counts_bytes_in_every_form() {
    as_in_bash(
        "bytes",
        &[
            "v=é; printf %s \"${v:0:1}\" | od -An -tx1",
            "v=é; printf %s \"${v:1}\" | od -An -tx1",
            "v=é; printf %s \"${v#?}\" | od -An -tx1",
            "v=é; printf %s \"${v%?}\" | od -An -tx1",
            "v=aé; printf %s \"${v##a?}\" | od -An -tx1",
            "v=éa; printf %s \"${v%%?a}\" | od -An -tx1",
            "v=é; printf %s \"${v/?/x}\" | od -An -tx1",
            "v=é; printf %s \"${v//?/x}\"",
            "v=中文; echo \"[${v:$((${#v}-3))}]\"",
            "v=aébéc; echo \"${v#*é}\" \"${v%é*}\" \"${v/é/e}\"",
        ],
    );
    // the bash shim has the same unit
    let c = Case::new("bytes-shim");
    fs::create_dir_all(c.path("shims")).unwrap();
    std::os::unix::fs::symlink(RUSH, c.path("shims/bash")).unwrap();
    for command in [
        "v=中文; echo \"[${v:$((${#v}-3))}]\"",
        "v=é; printf %s \"${v#?}\" | od -An -tx1",
    ] {
        let want = c.run("/bin/bash", &["-c", command], &[]);
        let got = c.run(&c.path("shims/bash"), &["-c", command], &[]);
        assert_eq!(
            (got.code, got.stdout),
            (want.code, want.stdout),
            "{command}"
        );
    }
}

#[test]
fn a_directory_in_a_variable_of_cd() {
    as_in_bash("cd-word", &["x=-; cd $x; pwd", "x=-; cd \"$x\"; pwd"]);
}

/// Who runs a request whose command rush does not run itself.
const OTHERS: [(&str, &str); 3] = [
    ("/bin/bash", "bash"),
    ("/bin/zsh", "zsh"),
    ("/bin/zsh", "shim"),
];

/// A request with `cd` before the command, which only bash or zsh can run.
fn after_cd(c: &Case, runner: &str, shell: &str, target: &str, rest: &str) -> Seen {
    let file = c.path("shell-snapshots/snapshot-zsh-1-p.sh");
    let path = format!("export PATH={}:/usr/bin:/bin\n", c.path("bin"));
    fs::write(&file, path).unwrap();
    let (source, unread) = match runner {
        "bash" => (String::new(), "set -e"),
        _ => (
            format!("source {file} 2>/dev/null || true && "),
            "zmodload zsh/datetime",
        ),
    };
    let request = format!(
        "{source}cd {target} && eval '{unread}; {rest}' < /dev/null && pwd -P >| {}",
        c.path("cwd")
    );
    let env = [("SHELL", shell)];
    if runner != "shim" {
        return c.agent(&request, &env);
    }
    fs::create_dir_all(c.path("shims")).unwrap();
    std::os::unix::fs::symlink(RUSH, c.path("shims/zsh")).unwrap();
    c.run(&c.path("shims/zsh"), &["-c", &request], &env)
}

#[test]
fn a_cd_of_the_preamble_gives_the_start_of_the_paths() {
    // rush runs this one, and reads the file from where the command runs
    let c = Case::new("cd-source");
    fs::write(c.path("work/sub/lib.sh"), "V=1\n").unwrap();
    let request = format!(
        "cd sub && eval '. ./lib.sh; rm marker; echo $V' < /dev/null && pwd -P >| {}",
        c.path("cwd")
    );
    let seen = c.agent(&request, &[]);
    assert_eq!(
        (seen.code, seen.stdout.as_str()),
        (Some(0), "1\n"),
        "{}",
        seen.stderr
    );
    assert_eq!(c.take("ran.log").as_deref(), Some("rm marker\n"));

    let inside = [("sub", "rm marker"), ("\"sub\"", "rm marker")];
    // these are protected (`<HOME>/.Trash/saved`) or unknown after `cd`, so not run by the stand-in
    let refused = |c: &Case| {
        [
            ("..".to_string(), "rm .Trash/saved".to_string()),
            (c.path("outside"), "rm ../.Trash/saved".to_string()),
            (c.path("trash"), "rm ../.Trash/saved".to_string()),
            (c.path("outside"), "rm \"$X\"".to_string()),
            ("sub".to_string(), "rm ../../.Trash/saved".to_string()),
            ("-".to_string(), "rm ../.Trash/saved".to_string()),
            ("nodir".to_string(), "rm .Trash/saved".to_string()),
        ]
    };
    for (shell, runner) in OTHERS {
        for (target, rest) in inside {
            let c = Case::new("cd-inside");
            let seen = after_cd(&c, runner, shell, target, rest);
            let place = format!("{runner}: cd {target}; {rest}");
            assert_eq!(seen.code, Some(0), "{place}: {}", seen.stderr);
            // the stand-in ran, as the program would
            let ran = c.take("ran.log").unwrap_or_default();
            assert!(ran.starts_with("rm "), "{place}: {ran:?}");
        }
        for i in 0..7 {
            let c = Case::new("cd-outside");
            fs::create_dir_all(c.path("outside")).unwrap();
            let (target, rest) = refused(&c)[i].clone();
            let seen = after_cd(&c, runner, shell, &target, &rest);
            let place = format!("{runner}: cd {target}; {rest}");
            let ran = c.take("ran.log").is_some();
            if runner == "bash" {
                // a request that bash does not get is run as one of zsh
                let c = Case::new("cd-outside-zsh");
                fs::create_dir_all(c.path("outside")).unwrap();
                let (target, rest) = refused(&c)[i].clone();
                let zsh = after_cd(&c, runner, "/bin/zsh", &target, &rest);
                let same = (c.take("ran.log").is_some(), zsh.code);
                assert_eq!((ran, seen.code), same, "{place}: {}", seen.stderr);
            } else {
                assert!(!ran, "{place}: {}", seen.stderr);
                assert_ne!(seen.code, Some(0), "{place}: {}", seen.stderr);
            }
        }
    }
}

/// What `${v/x/y}` and the other forms of a parameter give for values with and without
/// characters of several bytes. The patterns are literal, so only the length and the
/// substrings depend on the unit.
fn forms(in_bytes: bool) -> (String, Vec<u8>) {
    let mut script = String::new();
    let mut want = Vec::new();
    let mut line = |form: &str, value: &str| {
        script.push_str(&format!("printf '<%s>\\n' \"{form}\"; "));
        want.extend_from_slice(format!("<{value}>\n").as_bytes());
    };
    let mut scripts_of_values = String::new();
    for (i, v) in ["abc", "a中c", "草稿.txt"].into_iter().enumerate() {
        scripts_of_values.push_str(&format!("v{i}='{v}'; "));
        for pat in ["a", "c", "中", "草稿", "txt"] {
            for rep in ["x", "定稿"] {
                line(&format!("${{v{i}/{pat}/{rep}}}"), &v.replacen(pat, rep, 1));
                line(&format!("${{v{i}//{pat}/{rep}}}"), &v.replace(pat, rep));
                let head = match v.strip_prefix(pat) {
                    Some(rest) => format!("{rep}{rest}"),
                    None => v.to_string(),
                };
                line(&format!("${{v{i}/#{pat}/{rep}}}"), &head);
                let tail = match v.strip_suffix(pat) {
                    Some(rest) => format!("{rest}{rep}"),
                    None => v.to_string(),
                };
                line(&format!("${{v{i}/%{pat}/{rep}}}"), &tail);
            }
            let front = v.strip_prefix(pat).unwrap_or(v);
            let back = v.strip_suffix(pat).unwrap_or(v);
            line(&format!("${{v{i}#{pat}}}"), front);
            line(&format!("${{v{i}##{pat}}}"), front);
            line(&format!("${{v{i}%{pat}}}"), back);
            line(&format!("${{v{i}%%{pat}}}"), back);
        }
        let n = if in_bytes { v.len() } else { v.chars().count() };
        line(&format!("${{#v{i}}}"), &n.to_string());
    }
    // cuts that are between two characters with either unit
    let second = if in_bytes { "中" } else { "中c" };
    for (form, value) in [
        ("${v1:0:1}", "a"),
        ("${v1: -1}", "c"),
        ("${v1:1:3}", second),
    ] {
        line(form, value);
    }
    (scripts_of_values + &script, want)
}

#[test]
fn a_replacement_keeps_the_characters_of_both_words() {
    let c = Case::new("replace-forms");
    fs::create_dir_all(c.path("shims")).unwrap();
    for name in ["bash", "sh"] {
        std::os::unix::fs::symlink(RUSH, c.path(&format!("shims/{name}"))).unwrap();
    }
    let snapshot = c.path("shell-snapshots/snapshot-zsh-1-p.sh");
    fs::write(&snapshot, "export PATH=/usr/bin:/bin\n").unwrap();
    for (locale, in_bytes) in [("en_US.UTF-8", false), ("C", true), ("", true)] {
        // an empty value is the same as no value
        let env = [("LC_ALL", locale), ("LC_CTYPE", ""), ("LANG", "")];
        let (script, want) = forms(in_bytes);
        let want = String::from_utf8(want).unwrap();
        let zsh_env = [env[0], env[1], env[2], ("SHELL", "/bin/zsh")];
        let snap_request = format!(
            "source {snapshot} 2>/dev/null || true && eval '{}' < /dev/null && pwd -P >| {}",
            script.replace('\'', r#"'"'"'"#),
            c.path("cwd")
        );
        for (mode, seen) in [
            ("-c", c.run(RUSH, &["-c", &script], &env)),
            ("zsh snapshot", c.agent(&snap_request, &zsh_env)),
            ("bash request", c.agent(&c.request(&script), &env)),
            (
                "bash -c",
                c.run(&c.path("shims/bash"), &["-c", &script], &env),
            ),
            ("sh -c", c.run(&c.path("shims/sh"), &["-c", &script], &env)),
        ] {
            assert_eq!(seen.code, Some(0), "{mode} {locale:?}: {}", seen.stderr);
            let differ: Vec<_> = seen
                .stdout
                .lines()
                .zip(want.lines())
                .enumerate()
                .filter(|(_, (got, want))| got != want)
                .take(4)
                .collect();
            assert!(
                differ.is_empty() && seen.stdout == want,
                "{mode} {locale:?}: (line, (got, want)) {differ:?}"
            );
        }
    }
}

/// One request after `cd`, in a place made for it, with the stand-in `rm`. `true` if the
/// stand-in ran.
fn deletes_after_cd(
    runner: &str,
    shell: &str,
    target: &str,
    rest: &str,
    env: &[(&str, &str)],
    snapshot: &str,
) -> (bool, Seen) {
    // the tests run at the same time, so each call has its own place
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let c = Case::new(&format!(
        "cd-certain-{}",
        CALLS.fetch_add(1, Ordering::Relaxed)
    ));
    for dir in [
        "outside/.hid",
        "outside/deep",
        "other/.git",
        "work/.hid",
        "work/sub/deep",
        "outside/work/sub",
    ] {
        fs::create_dir_all(c.path(dir)).unwrap();
    }
    for file in [
        "outside/a",
        "outside/.hid/a",
        "other/a",
        "work/.hid/a",
        "outside/work/sub/a",
    ] {
        fs::write(c.path(file), "keep").unwrap();
    }
    let link = |to: &str, at: &str| std::os::unix::fs::symlink(c.path(to), c.path(at)).unwrap();
    fs::create_dir_all(c.path("work/work-dir")).unwrap();
    fs::write(c.path("work/.git/index"), "keep").unwrap();
    link("outside/deep", "work/out-link");
    link("work/sub/deep", "work/in-link");
    link("outside", "work/sub/away");
    link("work", "outside/work-link");
    let fill = |s: &str| s.replace("{T}", c.fx.dir.to_str().unwrap());
    let file = c.path("shell-snapshots/snapshot-zsh-1-p.sh");
    let text = format!("export PATH={}:/usr/bin:/bin\n{snapshot}\n", c.path("bin"));
    fs::write(&file, fill(&text)).unwrap();
    let (source, unread) = match runner {
        "bash" => (String::new(), "set -e"),
        _ => (
            format!("source {file} 2>/dev/null || true && "),
            "zmodload zsh/datetime",
        ),
    };
    let request = format!(
        "{source}cd {} && eval '{unread}; {}' < /dev/null && pwd -P >| {}",
        fill(target),
        fill(rest),
        c.path("cwd")
    );
    let env: Vec<(&str, String)> = env.iter().map(|(n, v)| (*n, fill(v))).collect();
    let mut env: Vec<(&str, &str)> = env.iter().map(|(n, v)| (*n, v.as_str())).collect();
    env.push(("SHELL", shell));
    let seen = if runner == "shim" {
        fs::create_dir_all(c.path("shims")).unwrap();
        std::os::unix::fs::symlink(RUSH, c.path("shims/zsh")).unwrap();
        c.run(&c.path("shims/zsh"), &["-c", &request], &env)
    } else {
        c.agent(&request, &env)
    };
    (c.take("ran.log").is_some(), seen)
}

#[test]
fn a_deletion_after_cd_needs_a_directory_that_is_certain() {
    type Env<'a> = &'a [(&'a str, &'a str)];
    let refused: [(&str, &str, Env, &str); 13] = [
        // another shell can go to another directory than the one that is read here
        (
            ".hid",
            "rm ../.Trash/saved",
            &[("CDPATH", "{T}/outside")],
            "",
        ),
        (
            "sub",
            "rm ../../.Trash/saved",
            &[("CDPATH", "{T}/outside")],
            "",
        ),
        (
            "..",
            "rm .Trash/saved",
            &[("PWD", "{T}/outside/work-link")],
            "",
        ),
        (
            "sub",
            "rm ../../.Trash/saved",
            &[("PWD", "{T}/outside/work-link")],
            "",
        ),
        (
            "../work/sub",
            "rm ../../.Trash/saved",
            &[("PWD", "{T}/outside/work-link")],
            "",
        ),
        ("in-link", "rm ../../.Trash/saved", &[], ""),
        ("out-link/..", "rm ../.Trash/saved", &[], ""),
        (
            "sub",
            "rm ../../.Trash/saved",
            &[],
            "cd() { builtin cd {T}/outside/deep }",
        ),
        // another repository, and a way out of this one
        ("{T}/other", "rm ../.Trash/saved", &[], ""),
        ("{T}/other", "rm {T}/.Trash/saved", &[], ""),
        ("sub", "rm away/../../.Trash/saved", &[], ""),
        ("sub", "rm ../out-link/../../.Trash/saved", &[], ""),
        // refused without the `cd`, so refused with it
        ("sub", "rm ../../.Trash/saved", &[], ""),
    ];
    for (shell, runner) in OTHERS {
        for (target, rest, env, snapshot) in refused {
            // a snapshot is only for zsh
            if runner == "bash" && !snapshot.is_empty() {
                continue;
            }
            let (ran, seen) = deletes_after_cd(runner, shell, target, rest, env, snapshot);
            let place = format!("{runner}: cd {target}; {rest} {env:?}");
            if runner == "bash" {
                // a request that bash does not get is run as one of zsh
                let (zsh_ran, zsh) =
                    deletes_after_cd(runner, "/bin/zsh", target, rest, env, snapshot);
                assert_eq!(
                    (ran, seen.code),
                    (zsh_ran, zsh.code),
                    "{place}: {}",
                    seen.stderr
                );
            } else {
                assert!(!ran, "{place}: {}", seen.stderr);
                assert_ne!(seen.code, Some(0), "{place}: {}", seen.stderr);
            }
        }
        for (target, rest) in [
            ("sub", "rm marker"),
            ("./sub", "rm marker"),
            ("{T}/work/sub", "rm marker"),
        ] {
            let (ran, seen) = deletes_after_cd(runner, shell, target, rest, &[], "");
            assert!(ran, "{runner}: cd {target}; {rest}: {}", seen.stderr);
        }
    }
}

#[test]
fn a_cd_of_the_preamble_that_searches_is_run_as_with_zsh() {
    let c = Case::new("cd-where");
    for dir in [
        "work/.hid",
        "outside/.hid",
        "outside/work-sub",
        "work/work-sub",
    ] {
        fs::create_dir_all(c.path(dir)).unwrap();
    }
    std::os::unix::fs::symlink(c.path("work"), c.path("outside/link")).unwrap();
    let cdpath = c.path("outside");
    let link = c.path("outside/link");
    for (target, env) in [
        (".hid", ("CDPATH", cdpath.as_str())),
        ("work-sub", ("CDPATH", cdpath.as_str())),
        ("../work-sub", ("PWD", link.as_str())),
        ("./sub", ("PWD", link.as_str())),
    ] {
        let [zsh, bash] = ["/bin/zsh", "/bin/bash"].map(|shell| {
            let request = format!(
                "cd {target} && eval '/bin/pwd -P' < /dev/null && pwd -P >| {}",
                c.path("cwd")
            );
            let seen = c.agent(&request, &[env, ("SHELL", shell)]);
            c.outcome(&seen)
        });
        assert_eq!(bash, zsh, "cd {target} {env:?}");
    }
}

/// The `cd` of the preamble never makes a deletion pass that is refused without it,
/// whatever the snapshot or the command does to `cd` or to the names.
#[test]
fn a_cd_of_the_preamble_lets_nothing_more_through() {
    for (rest, snapshot) in [
        ("rm ../../.Trash/saved", "cd () { builtin cd {T}/outside }"),
        (
            "rm ../../.Trash/saved",
            "if ! hash rg >/dev/null 2>&1; then\n cd () { builtin cd {T}/outside }\nfi",
        ),
        ("rm ../../.Trash/saved", "alias -g XX={T}/outside/a"),
        ("set -o extendedglob; set -o globdots; rm -r ../^zz", ""),
        ("rm ../.Trash/saved", ""),
    ] {
        for runner in ["zsh", "shim"] {
            let (ran, seen) = deletes_after_cd(runner, "/bin/zsh", "sub", rest, &[], snapshot);
            assert!(!ran, "{runner}: {rest}; {snapshot}: {}", seen.stderr);
        }
    }
    // a snapshot of Claude Code does not stop a deletion after `cd`
    let plain = "add-zsh-hook () {\n\thooktypes=(chpwd precmd)\n}\nalias -- ll='ls -l'\n";
    let (ran, seen) = deletes_after_cd("zsh", "/bin/zsh", "sub", "rm marker", &[], plain);
    assert!(ran, "{}", seen.stderr);
}

/// Runs a request in a place made for it. Returns it, with what the stand-in `rm` got.
fn in_new_place(name: &str, command: &str) -> (Seen, Option<String>) {
    let c = Case::new(name);
    fs::create_dir_all(c.path(".Trash")).unwrap();
    fs::create_dir_all(c.path("keep")).unwrap();
    fs::write(c.path("keep/f"), "keep").unwrap();
    fs::write(c.path("work/f1"), "1").unwrap();
    fs::write(c.path("work/f2"), "2").unwrap();
    fs::write(c.path("work/sub/a"), "a").unwrap();
    std::os::unix::fs::symlink("../.Trash", c.path("work/link")).unwrap();
    let seen = c.agent(&c.request(command), &[]);
    let ran = c.take("ran.log");
    (seen, ran)
}

#[test]
fn a_request_that_is_not_certain_is_run_as_without_bash() {
    for (i, command) in [
        "c=r; d=m; $c$d -rf ../.Trash/saved",
        "g=; ${g}rm -rf ../.Trash/saved",
        "set -e; ln -s ../.Trash x && rm x/saved",
        "set -e; mv link moved; rm moved/saved",
    ]
    .into_iter()
    .enumerate()
    {
        let (seen, ran) = in_new_place(&format!("uncertain-{i}"), command);
        assert_eq!(ran, None, "{command}: {}", seen.stderr);
    }
}

#[test]
fn a_deletion_that_rush_checks_when_it_runs_is_not_refused() {
    for (i, command) in [
        "d=sub; cd \"$d\" && rm a",
        "cd \"$(pwd)/sub\" && rm a",
        "rm f{1,2}",
        "[[ -f f1 ]] && rm f1",
        "set -e; rm -f f*",
        "S=sub; rm ${S:?}/a",
    ]
    .into_iter()
    .enumerate()
    {
        let (seen, ran) = in_new_place(&format!("checked-{i}"), command);
        assert_eq!(seen.code, Some(0), "{command}: {}", seen.stderr);
        assert!(ran.is_some(), "{command}: {}", seen.stderr);
    }
}

#[test]
fn a_negative_length_is_an_error() {
    for command in [
        "v=; echo \"[${v:0:${#v}-1}]\"; echo after",
        "v=abc; echo \"[${v:0:-1}]\"; echo after",
        "v=abc; n=-1; echo \"[${v:0:$n}]\"; echo after",
        "v='a b'; printf %s ${v:1:-1}; echo after",
    ] {
        same_as_with_zsh(command, &[]);
    }
    // the bash shim has the rules of bash
    let c = Case::new("negative-shim");
    fs::create_dir_all(c.path("shims")).unwrap();
    std::os::unix::fs::symlink(RUSH, c.path("shims/bash")).unwrap();
    let command = "v=; echo \"[${v:0:${#v}-1}]\"; echo after";
    let want = c.run("/bin/bash", &["-c", command], &[]);
    let got = c.run(&c.path("shims/bash"), &["-c", command], &[]);
    assert_eq!((got.code, got.stdout), (want.code, want.stdout));
}

/// Forms that rush expands in another way than bash. It does not take them over.
#[test]
fn what_rush_expands_in_another_way_is_run_as_with_zsh() {
    for command in [
        // the positional parameters with an operation
        "set -- a 'b c'; printf '<%s>' \"${@:1}\"",
        "set -- a 'b c'; printf '<%s>' \"${@#a}\"",
        "set --; for i in \"$*$@\"; do printf '<%s>' \"$i\"; done",
        "set -- a; cat <<X\n${@:1}\nX\n",
        // substrings, patterns and words of an operation
        "v=abc; echo ${v:08}",
        "v=abc; echo \"[${v/}]\"",
        "echo ${u:-~}",
        // redirections
        "x='*'; echo hi > $x; echo $?",
        "x='a b'; { echo hi; } >> $x; echo $?",
        "x=a; cat <<< $FROM_ENV",
        "echo hi > *.txt; echo $?",
        "f() { echo hi; } > $FROM_ENV; f; echo $?",
        "echo hi >& \"*\"; echo $?",
        // backquotes
        "echo \"`echo \\\"a  b\\\"`\"",
        // printf, echo and the status
        "printf '%5s|' é; echo",
        "v=é; printf '%.1s|' \"$v\"; echo",
        "printf '%c' 中; echo",
        "printf '%b' '\\u4e2d'; echo",
        "printf '%d' ' 7 '; echo $?",
        "x=3.5; printf '%d' $x; echo $?",
        "v='\\e'; echo -e \"$v\"",
        "echo -e '\\e[1m'",
        "x=; (exit $x); echo $?",
        "x=abc; (exit \"$x\"); echo $?",
        "x='1 2'; f() { return $x; }; f; echo $?",
        "(exit 99999999999999999999); echo $?",
        // names of files, splitting, patterns and arithmetic
        "x=~+; echo \"$x\"",
        "printf '<%s>' ~:a; echo",
        "x=$\"y\"; echo \"$x\"",
        "printf '<%s>' .*; echo",
        "v=aébé; IFS=é; printf '<%s>' $v; echo",
        "case 中 in ?) echo y;; *) echo n;; esac",
        "echo $((x[0]))",
        // found by comparing the forms in combination
        "printf '\\u4e2d'; echo",
        "printf '\\\"'; echo",
        "for i in 1 2; do break 0; echo in; done; echo $?",
        "for i in 1 2; do continue 0; echo in; done; echo $?",
        "echo hi >& -; echo $?",
        "set -- p q; { echo hi; } > \"$@\"; echo $?",
        "set --; for i in \"$*$@\"; do printf '<%s>' \"$i\"; done; echo",
        "set -- a; IFS=$FROM_ENV; x=$@; printf '<%s>' \"$x\"",
        "set -- a 'b c'; IFS=; printf '<%s>' ${1+\"$@\"}",
        "set -- a 'b c'; IFS=; x=${u-$@}; printf '<%s>' \"$x\"",
    ] {
        for locale in LOCALES {
            same_as_with_zsh(command, &[("LC_ALL", locale)]);
        }
    }
}

/// A deletion with such a form is refused or moved as with zsh.
#[test]
fn a_deletion_with_such_a_form_is_checked_as_with_zsh() {
    for command in [
        "set -- sub ../marker; rm \"${@:1}\"",
        "v=../markerx; rm ${v:0:-1}",
        "x=../marker; rm a.txt > $x",
        "x=; rm ../marker; (exit $x)",
    ] {
        same_as_with_zsh(command, &[]);
    }
}

/// zsh would give another result than bash with such an operation, so nothing runs.
#[test]
fn an_operation_that_zsh_and_bash_read_differently_is_refused() {
    for command in [
        "set -- a 'b c'; printf '<%s>' ${*:2}",
        "set -- a 'b c'; printf '<%s>' \"${*/a/x}\"",
        "set -- a 'b c'; printf '<%s>' \"${@:-d}\"",
        "set -- a 'b c'; printf '<%s>' \"${@:+d}\"",
        "set -- ../marker; rm ${*#x}",
    ] {
        let c = Case::new("refused-op");
        let seen = c.agent(&c.request(command), &[("SHELL", "/bin/bash")]);
        let got = c.outcome(&seen);
        assert_eq!(
            (got.code, got.stdout.as_str()),
            (Some(126), ""),
            "{command}"
        );
        assert!(
            seen.stderr.contains("can give another result in bash"),
            "{command}"
        );
        assert_eq!(c.take("ran.log"), None, "{command}");
    }
}

/// Forms near those, which rush still runs with the rules of bash.
#[test]
fn forms_that_rush_expands_as_bash_does_are_still_taken() {
    let c = Case::new("still-taken");
    for command in [
        "set -- a 'b c'; printf '<%s>' \"$@\" $# ${#1}",
        "v=abcd; echo ${v:1} ${v:1:2} ${v: -2} ${v:0:0}",
        "v=abcd; n=1; echo ${v:$n} ${v:$((n+1)):1}",
        "f=out.txt; echo hi > \"$f\"; cat \"$f\"; echo x >>out.txt; cat < out.txt 2>&1",
        "printf '%5s|%-4d|%.2f\\n' ab 7 3",
        "v='a b'; printf '<%s>' \"$v\" $v; echo -e 'a\\tb'; echo \"$v\" $v",
        "false; x=$?; (exit 3); exit $?",
        "IFS=:; v=a:b; echo $v; x=~/a; echo \"${x##*/}\"",
        "case abc in a*) echo y;; esac; case x in \"?\") echo n;; *) echo z;; esac",
    ] {
        for locale in LOCALES {
            let (route, rush, bash) = c.same(command, &[("LC_ALL", locale)]);
            assert_eq!(route, "rush\t\n", "{command}");
            assert_eq!(rush, bash, "{command}");
        }
    }
}

/// The names that a pattern matches are in the order of the locale.
#[test]
fn a_pattern_gives_the_names_in_the_order_of_bash() {
    as_in_bash(
        "order",
        &[
            "touch B.txt Z _x; echo *",
            "touch B.txt; for f in *.txt; do echo $f; done",
            "mkdir Y y2; touch Y/b y2/A; printf '<%s>' */*",
        ],
    );
}

/// Forms in which rush differs from bash are not taken over.
#[test]
fn a_pattern_or_an_operation_that_differs_is_not_taken_over() {
    for command in [
        "v=a/b; echo ${v/~/x}",
        "v=a/b; echo \"${v/b/~}\"",
        "v=aXb; echo \"${v/X/\"f\"}\"",
        "v=aXb; echo \"${v/X/'f'}\"",
        "echo ?",
        "echo [!a-z]*",
        "v='?'; echo $v",
    ] {
        for locale in LOCALES {
            same_as_with_zsh(command, &[("LC_ALL", locale)]);
        }
    }
    let env = [("LC_ALL", "C"), ("SEP", "é")];
    same_as_with_zsh("IFS=$SEP; v=aébéc; printf '<%s>' $v", &env);
}

/// A request that can delete takes the way of a request with zsh: the same status,
/// targets and trash.
#[test]
fn a_deletion_is_run_as_with_zsh() {
    for command in [
        "rm a.txt b.txt",
        "rm *.txt",
        "v='a.txt b.txt'; rm $v",
        "set -- a.txt 'b c'; rm \"$@\"; echo $# $1",
        "for f in a.txt b.txt; do rm \"$f\"; done; echo $?",
        "f() { rm \"$1\"; }; f a.txt",
        "set -e; cd sub; rm -f x; echo done",
        "d=..; rm \"$d/m1\" $d/m2",
        "d=..; rm -f sub/a \"$d/m1\" a.txt \"$d/m2\"",
        "set -- ../m1 ../m2; rm \"$@\"",
        "for f in ../m1 ../m2; do rm $f; done",
        "rm ../m[12]",
        "rm ../m{1,2}",
        "x=$(rm ../m1 ../m2)",
        "rm ../m1 ../m2",
        "status=1; rm ../m1",
        "v=a.txt; rm ${v/~/x}",
        "c=rm; $c ../m1",
        "eval 'rm ../m1'",
        "trap 'rm ../m1' EXIT",
    ] {
        same_as_with_zsh(command, &[]);
    }
}

/// Each place of the syntax that can hold a command is looked at.
#[test]
fn a_deletion_in_any_place_is_run_as_with_zsh() {
    // `status=1` cannot run in zsh, so a request that rush takes over differs
    for command in [
        "cat <<E\n$(rm ../m1)\nE",
        "cat <<-E\n\t$(rm ../m1)\n\tE",
        "cat <<E\n`rm ../m1`\nE",
        "cat <<E\n${x:-$(rm ../m1)}\nE",
        "{ cat; } <<E\n$(rm ../m1)\nE",
        "cat <<< \"$(rm ../m1)\"",
        "[[ $(rm ../m1) ]]",
        "[[ -n $(rm ../m1) ]]",
        "[[ x = $(rm ../m1) ]]",
        "[[ ! $(rm ../m1) && x || $(rm ../m1) ]]",
        "case $(rm ../m1) in *) :;; esac",
        "case x in $(rm ../m1)) :;; esac",
        "case x in x) rm ../m1;; esac",
        "echo $(( $(rm ../m1) 1 ))",
        "echo ${x:-$(rm ../m1)}",
        "echo ${x:=$(rm ../m1)}",
        "echo ${x:+$(rm ../m1)}",
        "echo ${x:?$(rm ../m1)}",
        "x=a; echo ${x#$(rm ../m1)}",
        "x=a; echo ${x%$(rm ../m1)}",
        "x=a; echo ${x/$(rm ../m1)/b}",
        "x=a; echo ${x/a/$(rm ../m1)}",
        "x=a; echo ${x:$(rm ../m1)}",
        "x=a; echo ${x:0:$(rm ../m1)}",
        "echo \"$(echo \"$(rm ../m1)\")\"",
        "for i in $(rm ../m1); do :; done",
        "for i in a; do rm ../m1; done",
        "set -- a; for i do rm ../m1; done",
        "while rm ../m1; do break; done",
        "until rm ../m1; do break; done",
        "if rm ../m1; then :; fi",
        "if false; then :; elif rm ../m1; then :; fi",
        "if false; then :; else rm ../m1; fi",
        "{ rm ../m1; }",
        "(rm ../m1)",
        "f() { rm ../m1; }; f",
        "cat() { rm ../m1; }; cat",
        "echo a | rm ../m1",
        "rm ../m1 & wait",
        "true && rm ../m1",
        "! rm ../m1",
        "x=$(rm ../m1)",
        "x=1 rm ../m1",
        "echo a > \"$(rm ../m1)out\"",
        "{ :; } > \"$(rm ../m1)out\"",
        "f() { :; } > \"$(rm ../m1)out\"; f",
        "v='$(rm ../m1)'; echo $((v))",
        "x='a[$(rm ../m1)]'; unset \"$x\"",
        // calls that are not of the function above
        "rm ../m1; rm() { :; }",
        "if false; then rm() { :; }; fi; rm ../m1",
        "rm() { :; }; command rm ../m1",
        "rm() { :; }; unset -f rm; rm ../m1",
        "rm() { :; }; unset rm; rm ../m1",
        // arithmetic can set `PATH`
        "v=abc; echo ${v:PATH=0}; ls",
        "v=abc; echo ${v:0:PATH=0}; ls",
        "a[PATH=0]=1; ls",
        "echo ${a[PATH=0]}; ls",
        "[[ PATH=0 -eq 0 ]]; ls",
        // another `PATH` gives a name another program
        "PATH=sub; ls",
        "PATH=sub ls",
        "export PATH=sub; ls",
        "export PATH; ls",
        "local PATH; ls",
        "readonly PATH=sub; ls",
        "unset PATH; ls",
        "for PATH in sub; do ls; done",
        "echo ${PATH:=sub}; ls",
        "echo $((PATH=1)); ls",
        "printf -v PATH sub; ls",
        "o=-vPATH; printf $o sub; ls",
        "read PATH; ls",
        "n=PATH=sub; export $n; ls",
        // options that write or run
        "date 010100002001",
        "date -s now",
    ] {
        same_as_with_zsh(&format!("status=1; {command}"), &[]);
    }
}

/// The guard looks at these names before it looks for a function, so a function of the
/// same name does not make them only read.
#[test]
fn a_function_with_the_name_of_a_guarded_command() {
    for name in [
        "rm", "rmdir", "unlink", "git", "sudo", "env", "xargs", "find",
    ] {
        same_as_with_zsh(
            &format!("status=1; {name}() {{ echo no; }}; {name} ../m1"),
            &[],
        );
    }
    same_as_with_zsh("readonly Q=1; rm() { :; }; x=../m1; rm $x", &[]);
}

/// A command that names the snapshot of bash goes to bash, as before. That it names one
/// does not let a deletion go on.
#[test]
fn a_command_that_names_the_snapshot_of_bash() {
    // Issue #330: test with a protected target (`../.Trash/saved`) relative to `work`.
    let command = "echo ~/.claude/shell-snapshots/snapshot-bash-x; rm ../.Trash/saved";
    for shell in ["/bin/bash", "/bin/zsh"] {
        for snapshot in [false, true] {
            let c = Case::new("names-snapshot");
            fs::write(c.path("m1"), "m1").unwrap();
            let mut request = c.request(command);
            if snapshot {
                let file = c.path("shell-snapshots/snapshot-zsh-1.sh");
                fs::write(&file, "").unwrap();
                request = format!("source {file} 2>/dev/null || true && {request}");
            }
            let seen = c.agent(&request, &[("SHELL", shell)]);
            let what = format!("{shell} {snapshot}: {}", seen.stderr);
            assert_eq!(seen.code, Some(126), "{what}");
            assert_eq!(c.take("m1").as_deref(), Some("m1"), "{what}");
            assert_eq!(c.take("ran.log"), None, "{what}");
        }
    }
}

/// bash reads `0x` with no digit as 0.
#[test]
fn a_hexadecimal_number_without_digits() {
    let c = Case::new("no-digits");
    for locale in LOCALES {
        let (route, _, _) = c.same(
            "echo $((0x)) $((0X)) $((-0x)) $((1+0x)); echo $?",
            &[("LC_ALL", locale)],
        );
        assert_eq!(route, "rush\t\n");
    }
}

/// The preamble of a request is looked at too.
#[test]
fn a_path_of_the_preamble_is_not_only_read() {
    let c = Case::new("preamble-path");
    for preamble in ["export PATH=sub:$PATH", "PATH=sub", "unset PATH"] {
        let request = format!(
            "{preamble} && eval 'status=1; ls' < /dev/null && pwd -P >| {}",
            c.path("cwd")
        );
        let seen = c.agent(&request, &[]);
        let trace = c.take("trace").unwrap_or_default();
        assert!(!trace.starts_with("rush\t"), "{preamble}: {trace}");
        assert_ne!(seen.code, Some(0), "{preamble}: {}", seen.stderr);
    }
}

#[test]
fn an_assignment_of_pwd_before_cd_is_refused() {
    let c = Case::new("assigned-pwd");
    fs::create_dir_all(c.path("work/sub/deep")).unwrap();
    let request = format!(
        "export PWD={} && cd .. && eval 'rm marker' < /dev/null && pwd -P >| {}",
        c.path("work/sub/deep"),
        c.path("cwd")
    );
    let seen = c.agent(&request, &[]);
    assert_eq!(c.take("ran.log"), None, "{}", seen.stderr);
    assert_ne!(seen.code, Some(0), "{}", seen.stderr);
}

/// Claude Code writes a command of one plain word after `eval` without quotes. It takes
/// the same way as the quoted form.
#[test]
fn a_command_of_one_word_without_quotes() {
    for (word, route) in [("pwd", "rush"), ("hash", "zsh"), ("sudo", "blocked")] {
        let c = Case::new("one-word");
        let [quoted, plain] = [format!("'{word}'"), word.to_string()].map(|arg| {
            let request = format!("eval {arg} < /dev/null && pwd -P >| {}", c.path("cwd"));
            let seen = c.agent(&request, &[]);
            let trace = c.take("trace").unwrap_or_default();
            assert!(
                trace.starts_with(&format!("{route}\t")),
                "{arg}: {trace} {}",
                seen.stderr
            );
            (seen.code, seen.stdout, c.take("ran.log"))
        });
        assert_eq!(plain, quoted, "{word}");
    }
}

/// What the guard refuses stays refused when the name comes from a variable.
#[test]
fn a_guarded_command_from_a_variable_is_refused() {
    for command in [
        "c=sudo; $c true",
        "c=su; ${c}do true",
        "for c in sudo; do $c true; done",
        "f() { \"$@\"; }; f sudo true",
    ] {
        let c = Case::new("guarded-name");
        let seen = c.agent(&c.request(command), &[]);
        assert_eq!(c.take("ran.log"), None, "{command}: {}", seen.stderr);
        assert_eq!(seen.code, Some(126), "{command}: {}", seen.stderr);
    }
}
