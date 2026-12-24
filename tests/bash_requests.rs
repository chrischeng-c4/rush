//! Issue 288: a tool request without a snapshot has the rules of `SHELL`. For bash, rush
//! runs what it knows to be the same there, and bash runs the rest.
//!
//! No run here is a login shell, and `sudo` and `rm` are stand-ins that write a log.

mod common;

use common::guard::{Env, Seen};
use common::{Fixture, RUSH};
use std::fs;
use std::os::unix::fs::PermissionsExt;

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
        let c = Case {
            fx: Fixture::new(&format!("288-{name}")),
        };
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
        "n=D; export $n=$FROM_ENV; echo \"$D\"",
        "command echo a; builtin echo b",
    ] {
        for locale in LOCALES {
            let (route, rush, bash) = c.same(command, &[("LC_ALL", locale)]);
            assert_eq!(route, "rush\t\n", "{command}");
            assert_eq!(rush, bash, "{command}");
        }
    }
    // the words of an error are those of rush
    for command in ["nosuchcmd", "cd nodir", "echo a; echo $((1/0)); echo b"] {
        let (route, rush, bash) = c.same(command, &[]);
        assert_eq!(route, "rush\t\n", "{command}");
        assert!(rush.starts_with("rush: ") && !bash.is_empty(), "{command}");
    }
}

#[test]
fn bash_runs_what_can_differ() {
    let c = Case::new("differ");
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
        "O=-e; set $O; false; echo after",
        "builtin set -e; false; echo after",
        "command return 2; echo after",
        "\\return 2; echo after",
        "c='set -e'; $c; false; echo after",
        "trap 'echo err' ERR; false; echo after",
        "export -f nosuch; echo $?",
        "exit x; echo after",
        "command export D=$FROM_ENV; echo \"$D\"",
        "builtin export D=$FROM_ENV; echo \"$D\"",
        "D=a; export D+=b; echo $D",
        "export D=a:~; echo $D",
        "D=1 export E=2; echo \"[$D]\"",
        "D=1 :; echo \"[$D]\"",
        "exit 1 2; echo after",
        "'' ; echo $?",
        "printf '%q\\n' 'a b'",
        "echo $\"hi\"",
        "echo a\\",
        "cd - >/dev/null; pwd -P",
        "cd sub; cd -",
        "echo \"[$OLDPWD]\"",
        "a=(x y); echo ${a[1]}",
        "echo $BASH_VERSION",
        "[[ a == a* ]] && echo yes",
        "echo {a,b}",
        "echo a | read v; echo \"[$v]\"",
        "shopt extglob; echo $?",
    ] {
        for locale in LOCALES {
            let (route, rush, bash) = c.same(command, &[("LC_ALL", locale)]);
            assert!(route.starts_with("bash\t"), "{command}: {route}");
            assert_eq!(rush, bash, "{command}");
        }
    }
    // `return` in a file ends the file, in rush too
    let (route, rush, bash) = c.same(". ./early.sh; echo $? $V", &[]);
    assert_eq!((route.as_str(), rush), ("rush\t\n", bash));
}

/// bash reads these before the command, or takes functions from them.
#[test]
fn bash_runs_a_request_with_its_own_variables() {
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
        let (route, rush, bash) = c.same("echo a", &[(name, value)]);
        assert!(route.starts_with("bash\t"), "{name}: {route}");
        assert_eq!(rush, bash, "{name}");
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
        // the name of a snapshot in the command does not count
        let split = "v=\"a b\"; printf '<%s>' $v; : /shell-snapshots/snapshot-zsh-1 /shell-snapshots/snapshot-bash-1";
        let request = format!("{source}{}", c.request(split));
        let seen = c.agent(&request, &env);
        assert_eq!(seen.stdout, want, "{place}: {}", seen.stderr);
        // the dry run gives the same answer, and runs nothing
        let bash = want == "<a><b>";
        for (command, in_rush) in [(split, snapshot != "bash"), ("echo {a,b}", !bash)] {
            let request = format!("{source}{}", c.request(command));
            let dry = c.run(RUSH, &["--agent-coverage", &request], &env).stdout;
            let route = if in_rush { "rush" } else { "bash" };
            assert!(
                dry.starts_with(&format!("route={route}\n")),
                "{place}: {command}: {dry}"
            );
        }
    }
}

#[test]
fn a_deletion_goes_to_the_trash_or_is_denied() {
    let trashed = [
        "rm ../marker",
        "rm \"$HOME/marker\"",
        "v=../marker; rm -f $v",
        "for i in 1; do rm ../marker; done",
        "x=$(rm ../marker)",
    ];
    // bash would run these, so rush cannot look at the words when they are known
    let denied = [
        "set -e; rm ../marker",
        "a=(1); rm ../marker",
        "[[ a == a ]] && rm \"$HOME/marker\"",
        "return 0; rm ../marker",
        "shopt extglob; $CMD # rm",
        "sudo true",
        "rm ../trash/saved",
    ];
    for (command, moved) in trashed
        .iter()
        .map(|c| (c, true))
        .chain(denied.iter().map(|c| (c, false)))
    {
        let c = Case::new("delete");
        fs::write(c.path("trash/saved"), "saved").unwrap();
        let seen = c.agent(&c.request(command), &[]);
        let trash = c.take("trash/marker").is_some();
        assert_eq!(trash, moved, "{command}: {}", seen.stderr);
        assert_eq!(c.take("marker").is_some(), !moved, "{command}");
        assert_eq!(c.take("trash/saved").as_deref(), Some("saved"), "{command}");
        // no program ran, neither from rush nor from bash
        assert_eq!(c.take("ran.log"), None, "{command}");
        let code = if moved { 0 } else { 126 };
        assert_eq!(seen.code, Some(code), "{command}: {}", seen.stderr);
        if !moved {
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
            "o=-v; printf $o out x; echo \"[$out]\"",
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
    as_in_bash(
        "unset",
        &[
            "f(){ echo hi; }; unset f; f",
            "f(){ echo hi; }; unset -f f; f",
            "f=1; f(){ echo hi; }; unset f; f; echo \"[$f]\"",
            "printf '%s\\n' 'g(){ echo g; }' > g.sh; . ./g.sh; unset g; g",
        ],
    );
}

#[test]
fn an_indirect_parameter() {
    as_in_bash(
        "indirect",
        &["set -- a b c; echo ${!#}", "x=y; y=z; echo ${!x}"],
    );
}

/// Forms that were not compared go to bash.
#[test]
fn only_known_forms_are_run_by_rush() {
    let c = Case::new("known");
    for command in [
        "printf -v out x",
        "printf \"$FROM_ENV\"",
        "echo ~+",
        "umask -S",
        "[ -o errexit ]",
        "[ -v FROM_ENV ]",
        "export",
        "hash",
        "getopts ab o -a",
        "exec 2>&1; echo a",
        "trap -p",
        "command -V cd",
        "cd -P sub /",
        "unset -n x",
        "kill -l",
    ] {
        let (route, ..) = c.same(command, &[]);
        assert!(route.starts_with("bash\t"), "{command}: {route}");
    }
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
    for command in ["set -e; rm marker", "shopt extglob; rm marker"] {
        let c = Case::new("preamble");
        let request = format!(
            "cd .. && eval '{command}' < /dev/null && pwd -P >| {}",
            c.path("cwd")
        );
        let seen = c.agent(&request, &[]);
        assert_eq!(seen.code, Some(126), "{command}: {}", seen.stderr);
        assert_eq!(c.take("marker").as_deref(), Some("keep"), "{command}");
        assert_eq!(c.take("ran.log"), None, "{command}");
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
fn a_directory_in_a_variable_is_left_to_bash() {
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

    let inside = [
        ("sub", "rm marker"),
        ("sub", "rm ../a.txt"),
        ("\"sub\"", "rm marker"),
    ];
    // main moves these to the trash, or denies them
    let refused = |c: &Case| {
        [
            ("..".to_string(), format!("rm {}", c.path("work/a.txt"))),
            (c.path("outside"), format!("rm {}", c.path("work/a.txt"))),
            ("..".to_string(), "rm marker".to_string()),
            (c.path("outside"), "rm x".to_string()),
            ("sub".to_string(), "rm ../../marker".to_string()),
            ("-".to_string(), format!("rm {}", c.path("work/a.txt"))),
            ("nodir".to_string(), "rm marker".to_string()),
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
            assert_eq!(c.take("ran.log"), None, "{place}: {}", seen.stderr);
            assert_ne!(seen.code, Some(0), "{place}: {}", seen.stderr);
        }
    }
}
