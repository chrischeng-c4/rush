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

/// zsh shows such a byte in its messages as `\M-i`.
#[test]
fn agent_mode_gives_what_zsh_gives() {
    let d = Dir::new("agent");
    let snapshot = d.0.join("snapshot-zsh-1-test.sh");
    std::fs::write(
        &snapshot,
        "# Snapshot file\nunalias -a 2>/dev/null || true\nexport PATH='/usr/bin:/bin'\n",
    )
    .unwrap();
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
        r"/usr/bin/printf '%s' $T_A; export T_B=1; /usr/bin/printenv T_A",
    ] {
        for locale in ["en_US.UTF-8", "C"] {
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
