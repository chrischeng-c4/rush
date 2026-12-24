//! Bytes that are not UTF-8 reach programs, files and output unchanged (#237, docs 029).
//! Each case runs the same command in the real shell and in rush.

mod common;

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// `é` in Latin-1, and `t`.
const LATIN: &[u8] = b"\xe9t";
/// Two bytes of a character of three.
const CUT: &[u8] = b"\xe4\xbd";
/// A valid character that rush uses inside to stand for the byte 0xE9.
const INNER: &[u8] = "\u{10fee9}".as_bytes();

const INNER_CHAR: char = '\u{10fee9}';

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("rush-raw-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn base(program: &str, dir: &Dir) -> Command {
    let mut c = common::command(program);
    c.current_dir(&dir.0)
        .env("LC_ALL", "en_US.UTF-8")
        .env("HOME", &dir.0)
        .env("RUSH_DAEMON_DIR", dir.0.join("daemon"))
        .stdin(Stdio::null());
    c
}

fn run(mut c: Command, script: &[u8], args: &[&[u8]]) -> Output {
    c.arg("-c").arg(OsStr::from_bytes(script)).arg("x");
    c.args(args.iter().map(|a| OsStr::from_bytes(a)));
    c.output().unwrap()
}

/// The same standard output and status as `/bin/sh`.
fn same(dir: &Dir, script: &[u8], args: &[&[u8]]) -> Output {
    let want = run(base("/bin/sh", dir), script, args);
    let got = run(base(common::RUSH, dir), script, args);
    let name = String::from_utf8_lossy(script);
    assert_eq!(
        (got.status.code(), got.stdout.escape_ascii().to_string()),
        (want.status.code(), want.stdout.escape_ascii().to_string()),
        "{name}\nrush stderr: {}",
        got.stderr.escape_ascii()
    );
    got
}

/// Standard output and status.
fn outcome(o: &Output) -> (String, Option<i32>) {
    (o.stdout.escape_ascii().to_string(), o.status.code())
}

fn replace(text: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let at = text.windows(from.len()).position(|w| w == from).unwrap();
    [&text[..at], to, &text[at + from.len()..]].concat()
}

/// `script` with `bytes` for each `@`.
fn fill(script: &str, bytes: &[u8]) -> Vec<u8> {
    script
        .as_bytes()
        .split(|b| *b == b'@')
        .collect::<Vec<_>>()
        .join(bytes)
}

/// The text inside single quotes, as `common::zsh::invocation` writes it.
fn in_quotes(text: &[u8]) -> Vec<u8> {
    text.split(|b| *b == b'\'')
        .collect::<Vec<_>>()
        .join(&b"'\"'\"'"[..])
}

fn snapshot(dir: &Dir, path: &[u8]) -> PathBuf {
    let file = dir.0.join("snapshot-zsh-1-test.sh");
    let head = b"# Snapshot file\nunalias -a 2>/dev/null || true\nexport PATH='";
    std::fs::write(&file, [head, path, b"'\n"].concat()).unwrap();
    file
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn arguments_reach_programs_unchanged() {
    let d = Dir::new("args");
    for a in [
        LATIN,
        CUT,
        INNER,
        b"\xff\xfe",
        "é中😀".as_bytes(),
        b"a\xf4\x8f\xbb",
    ] {
        same(&d, br#"/usr/bin/printf '<%s>' "$@""#, &[a, b"plain", a]);
        same(&d, br#"/usr/bin/printf '<%s>' $1"#, &[a]);
        same(
            &d,
            br#"set -- "$1" y; shift; /usr/bin/printf '<%s>' "$@""#,
            &[a],
        );
    }
}

#[test]
fn environment_reaches_programs_unchanged() {
    let d = Dir::new("env");
    for script in [
        "/usr/bin/printenv T_A",
        "printenv T_A",
        // any change makes rush build the environment itself
        "export T_B=1; /usr/bin/printenv T_A",
        "T_B=1 /usr/bin/printenv T_A",
        "export T_B=\"$T_A\"; /usr/bin/printenv T_B",
        "T_B=\"$T_A\" /usr/bin/printenv T_B",
    ] {
        for value in [LATIN, INNER] {
            let mut c = base(common::RUSH, &d);
            c.env("T_A", OsStr::from_bytes(value));
            let out = run(c, script.as_bytes(), &[]);
            let want = [value, b"\n"].concat();
            assert_eq!(
                out.stdout.escape_ascii().to_string(),
                want.escape_ascii().to_string(),
                "{script}"
            );
        }
    }
}

#[test]
fn command_text_keeps_its_bytes() {
    let d = Dir::new("text");
    for a in [LATIN, INNER] {
        same(&d, &[b"/usr/bin/printf '<%s>' ", a].concat(), &[]);
        same(&d, &[b"/usr/bin/printf '<%s>' '", a, b"'"].concat(), &[]);
        same(&d, &[b"/usr/bin/printf '<%s>' \"", a, b"\""].concat(), &[]);
        same(&d, &[b"/usr/bin/printf '<%s>' \\", a].concat(), &[]);
        same(
            &d,
            &[b"/usr/bin/printf '<%s>' $'", a, b"\\t'"].concat(),
            &[],
        );
        same(&d, &[b"/bin/cat <<E\n", a, b" $1\nE\n"].concat(), &[a]);
        same(&d, &[b"/bin/cat <<'E'\n", a, b"\nE\n"].concat(), &[]);
    }
    same(
        &d,
        br"/usr/bin/printf '<%s>' $'\xe9t' $'\351t' $'\xc3\xa9'",
        &[],
    );

    // a script file, `source`, and commands on standard input
    let text = [b"/usr/bin/printf '<%s>' ", LATIN, b"\n"].concat();
    std::fs::write(d.0.join("s.sh"), &text).unwrap();
    let want = b"<\xe9t>".to_vec();
    let out = base(common::RUSH, &d).arg("s.sh").output().unwrap();
    assert_eq!(out.stdout, want);
    let out = run(base(common::RUSH, &d), b". ./s.sh", &[]);
    assert_eq!(out.stdout, want);
    let out = base(common::RUSH, &d)
        .stdin(std::fs::File::open(d.0.join("s.sh")).unwrap())
        .output()
        .unwrap();
    assert_eq!(out.stdout, want);
}

#[test]
fn expansion_keeps_bytes() {
    let d = Dir::new("expand");
    std::fs::write(d.0.join("f"), b"\xe9t\n").unwrap();
    for script in [
        r#"/usr/bin/printf '<%s>' "$(/usr/bin/printf '\351t')""#,
        r#"/usr/bin/printf '<%s>' "$(printf '\351t')""#,
        r#"/usr/bin/printf '<%s>' "$(cat f)" "$(< f)" "$(cat f | cat)""#,
        r#"read a < f; /usr/bin/printf '<%s>' "$a""#,
        r#"read -r a < f; /usr/bin/printf '<%s>' "$a""#,
        r#"/usr/bin/printf '<%s>' "${1#?}" "${1%?}" "${1%t}" "${1/?/X}" "${1:0:1}" "${1:-x}""#,
        r#"/usr/bin/printf '<%s>' "${#1}""#,
        r#"case $1 in ?t) echo two;; *) echo other;; esac"#,
        r#"/bin/cat <<< "$1""#,
        r#"for i in "$@"; do /usr/bin/printf '<%s>' "$i"; done"#,
        r#"/usr/bin/printf '<%s>' /nonexistent/"$1"*"#,
        // two invalid parts that make one valid character
        r#"a=$(printf '\303'); b=$(printf '\251'); c=$a$b; echo "${#c}"; /usr/bin/printf '<%s>' "$c""#,
    ] {
        same(&d, script.as_bytes(), &[LATIN]);
    }
    for script in [
        r#"/usr/bin/printf '<%s>' "${1#?}" "${1%?}" "$1$1""#,
        r#"/usr/bin/printf '<%s>' "${#1}""#,
    ] {
        same(&d, script.as_bytes(), &[CUT]);
        same(&d, script.as_bytes(), &["é中".as_bytes()]);
    }
}

#[test]
fn builtins_write_the_bytes() {
    let d = Dir::new("builtins");
    for script in [
        r#"echo "$1""#,
        r#"echo "$1" "$1" | /bin/cat"#,
        r#"printf '%s|%4s|%-4s|' "$1" "$1" "$1""#,
        r#"printf '%b' "$1""#,
        r#"printf "$1\n""#,
        r#"printf '\351t'"#,
        r#"printf '\é'"#,
        r#"x=$(echo "$1"); echo "$x""#,
        r#"test "$1" = "$1" && echo same"#,
    ] {
        same(&d, script.as_bytes(), &[LATIN]);
        same(&d, script.as_bytes(), &[INNER]);
    }
}

#[test]
fn file_names_are_the_real_ones() {
    let d = Dir::new("names");
    // APFS refuses such a name. rush used to write another file and report success.
    for script in [
        r#"echo hi > "$1""#,
        r#"echo hi >> "$1""#,
        r#"cat < "$1""#,
        r#"cat "$1""#,
        r#"ls "$1""#,
        r#"head -n 1 "$1""#,
        r#"wc -l "$1""#,
        r#"touch "$1""#,
        r#"mkdir "$1""#,
        r#"cd "$1""#,
        r#"test -e "$1""#,
        r#". ./"$1""#,
        r#"printf '%s\n' "$1" | xargs cat"#,
        r#"cat f | grep "$1""#,
        r#"grep x "$1""#,
    ] {
        std::fs::write(d.0.join("f"), b"a\xe9t\n").unwrap();
        let want = run(base("/bin/sh", &d), script.as_bytes(), &[LATIN]);
        let got = run(base(common::RUSH, &d), script.as_bytes(), &[LATIN]);
        assert_eq!(got.stdout, want.stdout, "{script}");
        assert_eq!(
            got.status.success(),
            want.status.success(),
            "{script}: {}",
            got.stderr.escape_ascii()
        );
        assert_eq!(
            has(&got.stderr, LATIN),
            has(&want.stderr, LATIN),
            "{script}: {}",
            got.stderr.escape_ascii()
        );
        assert!(!has(&got.stderr, "\u{fffd}".as_bytes()), "{script}");
        assert!(!has(&got.stderr, b"\xf4\x8f\xbb"), "{script}");
        let names: Vec<OsString> = std::fs::read_dir(&d.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n != "f" && n != "daemon")
            .collect();
        assert!(names.is_empty(), "{script}: made {names:?}");
    }
}

#[test]
fn xargs_passes_the_bytes_of_its_input() {
    let d = Dir::new("xargs");
    for script in [
        r#"printf '\351t x\n' | xargs echo"#,
        r#"printf '\351t x\n' | xargs /usr/bin/printf '<%s>'"#,
        r#"printf '\351t\0x\0' | xargs -0 echo"#,
        r#"printf '\364\217\273\251\0' | xargs -0 echo"#,
        r#"printf 'x\n' | xargs echo "$1""#,
    ] {
        same(&d, script.as_bytes(), &[LATIN]);
    }
}

#[test]
fn a_commit_gets_the_bytes_of_its_message() {
    let who = "-c user.name=n -c user.email=e@example.com -c commit.gpgsign=false";
    let script = format!(
        r#"git init -q . && git {who} commit -q --allow-empty -m "$1" 2>/dev/null; git cat-file commit HEAD | tail -n 1"#
    );
    // git takes a message that is not UTF-8 as Latin-1. It can do so only with the real byte.
    let run_in = |tag: &str, program: &str| {
        let sub = Dir::new(&format!("git-{tag}"));
        run(base(program, &sub), script.as_bytes(), &[LATIN])
    };
    let (want, got) = (run_in("sh", "/bin/sh"), run_in("rush", common::RUSH));
    assert_eq!(want.stdout, "ét\n".as_bytes());
    assert_eq!(
        got.stdout.escape_ascii().to_string(),
        want.stdout.escape_ascii().to_string(),
        "{}",
        got.stderr.escape_ascii()
    );
}

/// No changed text goes out when the original program is not there to take the bytes.
#[test]
fn a_native_client_alone_refuses_the_argument() {
    let d = Dir::new("client");
    for name in ["gh", "glab", "gws", "gcloud"] {
        let mut c = base(common::RUSH, &d);
        c.env("PATH", d.0.join("none"));
        let out = run(c, format!(r#"{name} api "$1""#).as_bytes(), &[LATIN]);
        assert_eq!(out.status.code(), Some(2), "{name}");
        assert!(has(&out.stderr, b"not valid UTF-8"), "{name}");
        assert!(out.stdout.is_empty(), "{name}");
    }
}

#[test]
fn shims_keep_the_arguments() {
    let d = Dir::new("shim");
    let trace = d.0.join("trace");
    for (name, shell) in [
        ("sh", "/bin/sh"),
        ("zsh", "/bin/zsh"),
        ("bash", "/bin/bash"),
    ] {
        for script in [
            r#"/usr/bin/printf '<%s>' "$@"; echo "$1""#,
            r#"export T_B=1; /usr/bin/printf '<%s>' "$1"; /usr/bin/printenv T_A"#,
            r#"cat "$1""#,
        ] {
            let _ = std::fs::remove_file(&trace);
            let mut c = base(common::RUSH, &d);
            c.arg0(name)
                .env("RUSH_AGENT_TRACE", &trace)
                .env("T_A", OsStr::from_bytes(LATIN));
            let got = run(c, script.as_bytes(), &[LATIN]);
            let mut c = base(shell, &d);
            c.env("T_A", OsStr::from_bytes(LATIN));
            let want = run(c, script.as_bytes(), &[LATIN]);
            assert_eq!(
                (got.stdout.escape_ascii().to_string(), got.status.code()),
                (want.stdout.escape_ascii().to_string(), want.status.code()),
                "{name}: {script}"
            );
            // rush ran it: not a fallback to the shell
            let route = std::fs::read_to_string(&trace).unwrap();
            assert!(route.starts_with("rush\t"), "{name}: {script}: {route}");
        }
    }
}

/// The text of the command of a shim, and of an agent, is input too.
#[test]
fn agent_command_text_keeps_its_bytes() {
    let d = Dir::new("agent-text");
    let snapshot = snapshot(&d, b"/usr/bin:/bin");
    let trace = d.0.join("trace");
    std::fs::create_dir(d.0.join(format!("d{INNER_CHAR}"))).unwrap();
    std::fs::write(d.0.join(format!("d{INNER_CHAR}/f{INNER_CHAR}")), "in\n").unwrap();
    for script in [
        "/usr/bin/printf '<%s>' '@'; echo '@'; echo \"@$(echo @)\"",
        "/bin/cat <<'E'\n@\nE\n",
        "cat d@/f@; cat d@/*; ls d@; cd d@ && pwd | tail -c 6",
        "echo hi > '@.out' && cat '@.out'",
        "typeset -i q=1; echo '@'",
        "! echo '@'",
    ] {
        for a in [LATIN, INNER] {
            // APFS has no such name: zsh then fails too, and only the messages differ
            let text = fill(script, a);
            for (name, shell) in [
                ("sh", "/bin/sh"),
                ("zsh", "/bin/zsh"),
                ("bash", "/bin/bash"),
            ] {
                let mut c = base(common::RUSH, &d);
                c.arg0(name).env("RUSH_AGENT_TRACE", &trace);
                let _ = std::fs::remove_file(&trace);
                let got = run(c, &text, &[]);
                let want = run(base(shell, &d), &text, &[]);
                assert_eq!(outcome(&got), outcome(&want), "{name}: {script}");
                // text that is not UTF-8 is no reason to leave rush
                let route = std::fs::read_to_string(&trace).unwrap();
                assert!(!route.contains("UTF-8"), "{name}: {script}: {route}");
                if script.starts_with("/usr/bin/printf") {
                    assert!(route.starts_with("rush\t"), "{name}: {script}: {route}");
                }
            }
            let inv = common::zsh::invocation(&snapshot, "SCRIPT", &d.0.join("cwd"));
            let quoted = in_quotes(&text);
            let inv = replace(inv.as_bytes(), b"SCRIPT", &quoted);
            let run = |program: &str, flag: &str| {
                base(program, &d)
                    .env("SHELL", "/bin/zsh")
                    .arg(flag)
                    .arg(OsStr::from_bytes(&inv))
                    .output()
                    .unwrap()
            };
            let got = run(common::RUSH, "--agent-prefix");
            let want = run("/bin/zsh", "-c");
            assert_eq!(outcome(&got), outcome(&want), "agent: {script}");
        }
    }
}

/// The guard judges the path that the command acts on, also when a real shell runs it.
#[test]
fn the_guard_sees_the_real_path() {
    let d = Dir::new("guard");
    let sandbox = common::Sandbox::new(&d.0);
    std::os::unix::fs::symlink(
        std::path::Path::new(&sandbox.victim).parent().unwrap(),
        sandbox.work.join(format!("l{INNER_CHAR}")),
    )
    .unwrap();
    let snapshot = snapshot(&d, sandbox.stand_ins.path().as_bytes());
    for script in [
        "rm 'l@/victim'",
        "typeset -i q=1; rm 'l@/victim'",
        "rm $'l\\xf4\\x8f\\xbb\\xa9/victim'",
    ] {
        let text = fill(script, INNER);
        for name in ["sh", "bash", "zsh"] {
            let mut c = sandbox.command(common::RUSH);
            c.arg0(name).stdin(Stdio::null());
            let out = run(c, &text, &[]);
            assert_eq!(out.status.code(), Some(126), "{name}: {script}");
        }
        let inv = common::zsh::invocation(&snapshot, "SCRIPT", &d.0.join("cwd"));
        let inv = replace(inv.as_bytes(), b"SCRIPT", &in_quotes(&text));
        let out = sandbox
            .command(common::RUSH)
            .env("SHELL", "/bin/zsh")
            .arg("--agent-prefix")
            .arg(OsStr::from_bytes(&inv))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(126), "agent: {script}");
        sandbox.assert_untouched();
    }
    // the guard reads the file of a GraphQL call in the folder of `env -C`
    let query = sandbox.work.join(format!("q{INNER_CHAR}"));
    std::fs::create_dir(&query).unwrap();
    std::fs::write(
        query.join("q.graphql"),
        "mutation { deleteIssue(input: {issueId: \"x\"}) { clientMutationId } }",
    )
    .unwrap();
    let gh = common::StandIns::install(&d.0.join("gh"), &["gh"]);
    let mut c = sandbox.command(common::RUSH);
    c.arg0("sh").env("PATH", gh.path());
    let script = br#"env -C "$1" gh api graphql -F query=@q.graphql"#;
    let out = run(c, script, &[&[b"q", INNER].concat()]);
    assert_eq!(out.status.code(), Some(126));
    gh.assert_not_run();
}

/// One byte that is not UTF-8, also in a comment or in a file that the command reads,
/// does not keep the guard from the rest.
#[test]
fn the_guard_reads_text_that_is_not_utf8() {
    let d = Dir::new("guard-text");
    let sandbox = common::Sandbox::new(&d.0);
    let outside = std::path::Path::new(&sandbox.victim).parent().unwrap();
    for link in ["plain".to_string(), format!("l{INNER_CHAR}")] {
        std::os::unix::fs::symlink(outside, sandbox.work.join(link)).unwrap();
    }
    let file = |name: &str, text: &str, a: &[u8]| {
        std::fs::write(sandbox.work.join(name), fill(text, a)).unwrap();
    };
    file("inner.sh", "env rm 'l@/victim'\n", INNER);
    file("latin.sh", "# @\nenv rm 'plain/victim'\n", LATIN);
    let snapshot = snapshot(&d, sandbox.stand_ins.path().as_bytes());
    for script in [
        "git reset --hard # @",
        "echo '@'; env rm plain/victim",
        "typeset -i q=1; echo '@'; rm plain/victim",
        ". ./inner.sh; typeset -i q=1",
        ". ./latin.sh; typeset -i q=1",
        ". ./latin.sh",
    ] {
        for a in [LATIN, INNER, b"e"] {
            let text = fill(script, a);
            for name in ["sh", "bash", "zsh"] {
                let mut c = sandbox.command(common::RUSH);
                c.arg0(name).stdin(Stdio::null());
                let out = run(c, &text, &[]);
                assert_eq!(out.status.code(), Some(126), "{name}: {script}");
            }
            let inv = common::zsh::invocation(&snapshot, "SCRIPT", &d.0.join("cwd"));
            let inv = replace(inv.as_bytes(), b"SCRIPT", &in_quotes(&text));
            let out = sandbox
                .command(common::RUSH)
                .env("SHELL", "/bin/zsh")
                .arg("--agent-prefix")
                .arg(OsStr::from_bytes(&inv))
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(126), "agent: {script}");
            sandbox.assert_untouched();
        }
    }
}

#[test]
fn start_files_in_a_home_with_a_reserved_character() {
    let d = Dir::new("home");
    let home = d.0.join(format!("h{INNER_CHAR}"));
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    std::fs::write(home.join(".rush_profile"), "echo profile\n").unwrap();
    let mut c = base(common::RUSH, &d);
    c.env("HOME", &home).args(["-l", "-c", "echo $PATH"]);
    let out = c.output().unwrap().stdout;
    assert!(out.starts_with(b"profile\n"), "{}", out.escape_ascii());
    let bin = home.join(".local/bin");
    assert!(
        has(&out, bin.as_os_str().as_bytes()),
        "{}",
        out.escape_ascii()
    );
}

/// The function of the snapshot gets the input that rush does not search, also from a
/// pipeline that rush runs in one process.
#[test]
fn the_grep_function_is_found_by_the_path_of_the_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    let d = Dir::new("grepfn");
    let claude = d.0.join("claude");
    std::fs::write(&claude, "#!/bin/sh\ncat > /dev/null\necho from-function\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = d.0.to_str().unwrap();
    let cut = home.rfind('/').unwrap();
    let function = include_str!("fixtures/claude_grep_function.txt")
        .replace("@CLAUDE1@", "/nonexistent/claude")
        .replace("@CLAUDE2@", claude.to_str().unwrap())
        .replace("@HOME@", home)
        .replace("@BASE@", &home[cut..])
        .replace("@PARENT@", &home[..cut]);
    let dir = d.0.join(format!("s{INNER_CHAR}"));
    std::fs::create_dir(&dir).unwrap();
    let snapshot = dir.join("snapshot-zsh-1-test.sh");
    std::fs::write(
        &snapshot,
        format!("unalias -a 2>/dev/null || true\n{function}\nexport PATH='/usr/bin:/bin'\n"),
    )
    .unwrap();
    std::fs::write(d.0.join("bin"), b"needle\0\xff\nneedle\n").unwrap();
    let inv = common::zsh::invocation(&snapshot, "cat bin | grep -c needle", &d.0.join("cwd"));
    let run = |program: &str, flag: &str| {
        base(program, &d)
            .env("SHELL", "/bin/zsh")
            .env("TMPDIR", &d.0)
            .args([flag, &inv])
            .output()
            .unwrap()
    };
    let want = run("/bin/zsh", "-c");
    assert_eq!(want.stdout, b"from-function\n");
    let got = run(common::RUSH, "--agent-prefix");
    assert_eq!(outcome(&got), outcome(&want));
}

#[test]
fn tools_that_read_folders_find_the_names() {
    let d = Dir::new("walk");
    let sub = d.0.join(format!("top/s{INNER_CHAR}"));
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join(format!("f{INNER_CHAR}")), "needle\n").unwrap();
    for script in [
        "du -sk top",
        "du -k top",
        "ls -lR top | wc -l",
        "ls top/*",
        "find top -type f",
        "find top -type f | xargs cat",
        "find top -type f -print0 | xargs -0 cat",
        "grep -r needle top",
        "cat top/*/*",
    ] {
        same(&d, script.as_bytes(), &[]);
        let mut c = base(common::RUSH, &d);
        c.arg0("zsh");
        let got = run(c, script.as_bytes(), &[]);
        let want = run(base("/bin/zsh", &d), script.as_bytes(), &[]);
        assert_eq!(outcome(&got), outcome(&want), "zsh: {script}");
        assert_eq!(got.stderr, want.stderr, "zsh: {script}");
    }
}

#[test]
fn the_trash_gets_the_file_and_the_message_names_it() {
    let d = Dir::new("trash");
    let trash = d.0.join("trash");
    std::fs::create_dir_all(d.0.join("w/.git")).unwrap();
    let name = format!("f{INNER_CHAR}");
    // outside the workspace `w`: only there `rm` moves to the trash
    std::fs::write(d.0.join(&name), "x").unwrap();
    let mut c = base(common::RUSH, &d);
    c.current_dir(d.0.join("w"))
        .arg0("sh")
        .env("RUSH_TRASH_DIR", &trash);
    let out = run(c, br#"rm "../$1""#, &[name.as_bytes()]);
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr.escape_ascii());
    assert!(
        has(&out.stderr, format!("trash/{name}'").as_bytes()),
        "{}",
        out.stderr.escape_ascii()
    );
    assert_eq!(std::fs::read_to_string(trash.join(&name)).unwrap(), "x");
}

/// The `PATH` of the snapshot is part of the environment of the programs.
#[test]
fn the_path_of_the_snapshot_keeps_its_bytes() {
    let d = Dir::new("snapshot");
    let snapshot = snapshot(&d, b"/x\xe9:/usr/bin:/bin");
    let inv = common::zsh::invocation(&snapshot, "/usr/bin/printenv PATH", &d.0.join("cwd"));
    // the second run reads the index from the cache
    for _ in 0..2 {
        let out = base(common::RUSH, &d)
            .env("SHELL", "/bin/zsh")
            .env("TMPDIR", &d.0)
            .args(["--agent-prefix", &inv])
            .output()
            .unwrap();
        assert_eq!(
            out.stdout.escape_ascii().to_string(),
            r"/x\xe9:/usr/bin:/bin\n",
            "{}",
            out.stderr.escape_ascii()
        );
    }
}

/// zsh shows such a byte in its messages as `\M-i`.
#[test]
fn agent_mode_gives_what_zsh_gives() {
    let d = Dir::new("agent");
    let snapshot = snapshot(&d, b"/usr/bin:/bin");
    let trace = d.0.join("trace");
    for script in [
        r"nosuchcmd$'\xe9t'",
        r"echo /nonexistent$'\xe9t'*",
        r"/bin/cat < $'\xe9t'",
        r"cd $'\xe9t'",
        r"echo hi > $'\xe9t'",
        r"cat $'\xe9t'",
        r"echo $'\xe9t'; /usr/bin/printf '<%s>' $'\xe9t'",
        r"x=$(printf '\351t'); echo ${#x} ${x%t}; echo $x | wc -c",
        r"x=$(printf '\351t'); echo ${#x} ${x%?}",
        r"/usr/bin/printf '%s' $T_A; export T_B=1; /usr/bin/printenv T_A",
    ] {
        for locale in ["en_US.UTF-8", "C"] {
            // zsh runs this one in the C locale, by rule (`Check::param_word`)
            if locale == "C" && script.contains("%?}") {
                continue;
            }
            let text = common::zsh::invocation(&snapshot, script, &d.0.join("cwd"));
            let _ = std::fs::remove_file(&trace);
            let run = |program: &str, flag: &str| {
                base(program, &d)
                    .env("LC_ALL", locale)
                    .env("SHELL", "/bin/zsh")
                    .env("RUSH_AGENT_TRACE", &trace)
                    .env("T_A", OsStr::from_bytes(LATIN))
                    .args([flag, &text])
                    .output()
                    .unwrap()
            };
            let got = run(common::RUSH, "--agent-prefix");
            let want = run("/bin/zsh", "-c");
            let show = |o: &Output| {
                (
                    o.stdout.escape_ascii().to_string(),
                    o.stderr.escape_ascii().to_string(),
                    o.status.code(),
                )
            };
            assert_eq!(show(&got), show(&want), "{locale}: {script}");
            let route = std::fs::read_to_string(&trace).unwrap();
            assert!(route.starts_with("rush\t"), "{locale}: {script}: {route}");
        }
    }
}
