//! Agent prefix mode: `rush --agent-prefix '<invocation>'` must give the same result as
//! `zsh -c '<invocation>'`, and it must give the invocation to zsh or sh when rush is not
//! sure that it reads the command as zsh does.

mod common;
use common::{run_in, skipped, Fixture, Out, StandIns, DANGEROUS, RUSH};
use std::path::{Path, PathBuf};

const ZSH: &str = "/bin/zsh";
const FIXTURE_SNAPSHOT: &str =
    "/Users/USER/.claude/shell-snapshots/snapshot-zsh-1797044522714-vjitbh.sh";

fn have_zsh() -> bool {
    let there = Path::new(ZSH).exists();
    if !there {
        skipped("no /bin/zsh");
    }
    there
}

struct Env {
    fx: Fixture,
    snapshot: PathBuf,
}

impl Env {
    fn new(name: &str) -> Env {
        let fx = Fixture::new(name);
        let bin = fx.dir.join("snapbin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            bin.join("hello-tool"),
            "#!/bin/sh\necho hello from the tool\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            bin.join("hello-tool"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let dir = fx.dir.join("shell-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        let snapshot = dir.join("snapshot-zsh-1-test.sh");
        std::fs::write(&snapshot, snapshot_text(&bin, "")).unwrap();
        Env { fx, snapshot }
    }

    fn inv(&self, cmd: &str, stdin_null: bool) -> String {
        format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
             {{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; }} >/dev/null 2>&1 || true && \
             eval '{}'{} && pwd -P >| {}",
            self.snapshot.display(),
            cmd.replace('\'', "'\"'\"'"),
            if stdin_null { " < /dev/null" } else { "" },
            self.cwd_file().display()
        )
    }

    /// Stand-ins in the first directory of the `PATH` of the snapshot.
    fn stand_ins(&self) -> StandIns {
        StandIns::install(&self.fx.dir.join("snapbin"), DANGEROUS)
    }

    /// A file that a destructive case names, so that nothing of value is at risk.
    fn victim(&self) -> String {
        let p = self.fx.dir.join("victim");
        std::fs::write(&p, "keep").unwrap();
        p.display().to_string()
    }

    /// `rush_inv` for a command that the guard must deny: strict mode, and the
    /// stand-ins also in the `PATH` that rush inherits.
    fn rush_guarded(&self, inv: &str) -> (Out, String) {
        let stand = self.stand_ins();
        let path = stand.path();
        let trace = self.trace_file();
        let _ = std::fs::remove_file(&trace);
        let o = run_in(
            &self.fx.dir,
            RUSH,
            &["--agent-prefix", inv],
            None,
            &[
                ("RUSH_AGENT_TRACE", trace.to_str().unwrap()),
                ("RUSH_GUARD_TRASH", "0"),
                ("PATH", path.as_str()),
            ],
        );
        stand.assert_not_run();
        let trace = std::fs::read_to_string(&trace).unwrap_or_default();
        (o, trace.trim_end().to_string())
    }

    fn cwd_file(&self) -> PathBuf {
        self.fx.dir.join("cwd-out")
    }

    fn trace_file(&self) -> PathBuf {
        self.fx.dir.join("trace-out")
    }

    /// Run an invocation with rush. Returns the result, the content of the cwd file
    /// and the line of the trace.
    fn rush_inv(&self, inv: &str, stdin: Option<&str>) -> (Out, Option<String>, String) {
        let _ = std::fs::remove_file(self.cwd_file());
        let _ = std::fs::remove_file(self.trace_file());
        let trace = self.trace_file();
        let o = run_in(
            &self.fx.dir,
            RUSH,
            &["--agent-prefix", inv],
            stdin,
            &[("RUSH_AGENT_TRACE", trace.to_str().unwrap())],
        );
        let cwd = std::fs::read_to_string(self.cwd_file()).ok();
        (
            o,
            cwd,
            std::fs::read_to_string(&trace)
                .unwrap_or_default()
                .trim_end()
                .to_string(),
        )
    }

    fn zsh_inv(&self, inv: &str, stdin: Option<&str>) -> (Out, Option<String>) {
        let _ = std::fs::remove_file(self.cwd_file());
        let o = run_in(&self.fx.dir, ZSH, &["-c", inv], stdin, &[]);
        (o, std::fs::read_to_string(self.cwd_file()).ok())
    }

    fn rush(&self, cmd: &str) -> (Out, Option<String>, String) {
        self.rush_inv(&self.inv(cmd, true), None)
    }
}

fn snapshot_text(bin: &Path, more: &str) -> String {
    format!(
        "# Snapshot file\nunalias -a 2>/dev/null || true\nmyfn () {{\n\techo from-myfn\n}}\nsetopt nohashdirs\n\
         alias -- ll='ls -l'\nalias -- g=git\n{more}if ! (unalias rg 2>/dev/null; command -v rg) >/dev/null 2>&1; then\n  \
         function rg {{\n    echo from-rg-function\n  }}\nfi\nfunction grep {{\n  command grep \"$@\"\n}}\n\
         export PATH='{}:/usr/bin:/bin'\n",
        bin.display()
    )
}

fn route(trace: &str) -> &str {
    trace.split('\t').next().unwrap_or("")
}

/// Commands that rush runs itself. Standard output, exit status and the cwd file
/// must be the same as with zsh.
const RUSH_CASES: &[&str] = &[
    "true",
    "echo *.no-such-file",
    "false",
    "echo hello",
    "echo 'a b'   \"c d\"",
    "echo \"tab\\there\" 'and\\nnewline'",
    "echo -n no-newline",
    "echo -E 'a\\tb'",
    "cat f.txt",
    "cat f.txt | wc -l",
    "cat f.txt g.txt | head -n 3",
    "wc -l f.txt g.txt",
    "head -n 2 f.txt; tail -n 1 f.txt",
    "cat nofile; echo status=$?",
    "cat nofile",
    "exit 7",
    "cd sub && pwd",
    "cd sub/deep; cat z.txt",
    "cd nodir",
    "cd nodir; echo after",
    "x='a   b'; printf '[%s]' $x; echo",
    "x='*'; echo $x",
    "x=; printf '[%s]' a $x b; echo",
    "printf '[%s]' $(echo 'a  b'); echo",
    "printf '[%s]' $(echo '*.txt'); echo",
    "v=$(cat g.txt); echo \"$v\" | wc -l",
    "echo *.txt",
    "echo sub/*.rs",
    "echo *.nomatch; echo after",
    "echo *.nomatch || echo alt; echo after",
    "for f in *.nomatch; do echo $f; done; echo after",
    "for f in *.txt; do echo \"file $f\"; done",
    "if [ -f f.txt ] && [ ! -d f.txt ]; then echo yes; else echo no; fi",
    "case f.txt in *.txt) echo text;; *) echo other;; esac",
    "p='f*'; case f.txt in $p) echo match;; *) echo literal;; esac",
    "i=0; while [ $i -lt 3 ]; do i=$((i+1)); done; echo $i",
    "echo $((7/2)) $((2**3)) $(( (1+2)*3 ))",
    "echo one > out.txt && echo two >> out.txt && cat out.txt",
    "echo err >&2; echo out",
    "cat nofile 2>/dev/null || echo fallback",
    "f() { echo \"in f: $1\"; }; f arg",
    "(cd sub && pwd); pwd",
    "{ echo a; echo b; } | wc -l",
    "true && false || echo chain",
    "! true; echo $?",
    "true | false; echo $?",
    "set -- 'a b' c; printf '[%s]' \"$@\"; echo; echo $#",
    "echo \"${HOME:-none}\" \"${UNSET_VAR_ZZ:-default value}\"",
    "v=hello.tar.gz; echo ${v%.gz} ${v%%.*} ${v#*.} ${#v}",
    "export FOO=bar; sh -c 'echo $FOO'",
    "FOO=once sh -c 'echo $FOO'; echo \"[$FOO]\"",
    "hello-tool",
    "command -v hello-tool >/dev/null && echo found",
    "command -v hello-tool cat",
    "command cat g.txt",
    "nosuchcommand_zz; echo status=$?",
    "nosuchcommand_zz",
    "sh -c 'exit 5'; echo $?",
    "sleep 0 & wait; echo waited",
    "cat <<EOF\nhome is set: ${HOME:+yes}\nEOF",
    "cat <<'EOF' | wc -l\nline one $HOME\nline 'two'\nEOF\ncd sub && pwd",
    "echo a # comment",
    "echo 'it'\\''s'",
    "basename /a/b/c.txt; dirname /a/b/c.txt",
    "mkdir -p newdir/inner && touch newdir/inner/file && echo newdir/inner/*",
    "test -e f.txt; echo $?",
    "cat",
    // a command that stops early leaves the rest of the file for the next command
    "seq 1 9 > out.txt; (head -1; echo --; cat) < out.txt",
    "seq 1 9 > out.txt; (head -n 2; head -n 1; wc -l) < out.txt",
    "seq 1 9 > out.txt; (sed 2q; echo --; cat) < out.txt",
    "seq 1 9 > out.txt; (sed -n '3{p;q;}'; cat) < out.txt; seq 1 3 | (sed 1q; cat)",
    // Issues 003a-003e: proven zsh syntax, variable command name, `which`, and LASTPIPE
    "[[ -f f.txt ]] && echo yes",
    "echo {a,b}.txt",
    "echo f{1..3}",
    "echo **/*.rs",
    "which cat",
    "echo hi | read v; echo \"v=$v\"",
    "echo hi | while read l; do echo \"got $l\"; done",
    "cmd=echo; $cmd hi",
];

/// Commands that must go to zsh, with a part of the reason.
const ZSH_CASES: &[(&str, &str)] = &[
    ("ll f.txt | wc -l", "alias or a function"),
    ("g status", "alias or a function"),
    ("myfn", "alias or a function"),
    ("grep foo f.txt", "alias or a function"),
    ("cat f.txt | grep foo", "alias or a function"),
    ("rg foo", "alias or a function"),
    ("echo $(myfn)", "alias or a function"),
    ("if true; then myfn; fi", "alias or a function"),
    ("echo 'unterminated", "cannot parse"),
    ("[[ f.txt =~ txt ]] && echo yes", ""),
    ("echo {a..e..2}", "brace"),
    ("echo ***/*.rs", "***"),
    ("which ll", "alias or function"),
    ("which myfn", "alias or function"),
    ("command -v ll", "not the same in zsh"),
    ("command -V cat", "not the same in zsh"),
    ("print -l a b", "command of zsh"),
    ("typeset -i n=3; echo $n", "command of zsh"),
    ("eval 'echo nested'", "command of zsh"),
    ("source ./nofile", "command of zsh"),
    ("cmd=$(echo echo); $cmd hi", "not literal"),
    ("echo $RANDOM | wc -l", "not the same in zsh"),
    ("echo $0", "not the same in zsh"),
    ("a=(1 2 3); echo ${a[2]}", ""),
    ("x=abc; echo $x[1]", "subscript"),
    ("echo [abc", "bad pattern"),
    ("echo $((1.5 + 1))", "fraction"),
    ("read -t 1 v; echo $?", "not the same in zsh"),
    ("time true", "command of zsh"),
    ("cat <(echo hi)", ""),
    ("echo hi |& cat", ""),
    // zsh uses both redirections, or the redirection and the pipe
    ("echo x | cat < f.txt", "MULTIOS"),
    ("echo x | cat <<< y", "MULTIOS"),
    ("echo x > out.txt | cat; cat out.txt", "MULTIOS"),
    ("echo x > out.txt 2>&1 | cat", "MULTIOS"),
    (
        "echo x > out.txt > out2.txt; cat out.txt out2.txt",
        "MULTIOS",
    ),
    ("{ echo x; } > out.txt | cat", "MULTIOS"),
    ("echo x >&2 | cat", "MULTIOS"),
];

#[test]
fn rush_runs_what_it_knows_and_matches_zsh() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("agent-rush");
    let mut failures = Vec::new();
    for cmd in RUSH_CASES {
        let inv = env.inv(cmd, !cmd.contains("<<"));
        let (z, zcwd) = env.zsh_inv(&inv, None);
        let _ = std::fs::remove_dir_all(env.fx.dir.join("newdir"));
        let _ = std::fs::remove_file(env.fx.dir.join("out.txt"));
        let (r, rcwd, trace) = env.rush_inv(&inv, None);
        let _ = std::fs::remove_dir_all(env.fx.dir.join("newdir"));
        let _ = std::fs::remove_file(env.fx.dir.join("out.txt"));
        if route(&trace) != "rush" {
            failures.push(format!("{cmd:?}: route is {trace:?}, not rush"));
        } else if r.stdout != z.stdout
            || r.code != z.code
            || rcwd != zcwd
            || r.stderr.is_empty() != z.stderr.is_empty()
        {
            failures.push(format!(
                "{cmd:?}\n  zsh : {:?} {:?} {} cwd {:?}\n  rush: {:?} {:?} {} cwd {:?}",
                z.stdout, z.stderr, z.code, zcwd, r.stdout, r.stderr, r.code, rcwd
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        RUSH_CASES.len(),
        failures.join("\n")
    );
}

#[test]
fn other_commands_go_to_zsh_unchanged() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("agent-zsh");
    let mut failures = Vec::new();
    for (cmd, why) in ZSH_CASES {
        let inv = env.inv(cmd, true);
        let (z, zcwd) = env.zsh_inv(&inv, None);
        let (r, rcwd, trace) = env.rush_inv(&inv, None);
        if route(&trace) != "zsh" || !trace.contains(why) {
            failures.push(format!(
                "{cmd:?}: trace is {trace:?}; expected zsh and {why:?}"
            ));
        } else if r.stdout != z.stdout || r.stderr != z.stderr || r.code != z.code || rcwd != zcwd {
            failures.push(format!(
                "{cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}",
                z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn cwd_file_and_exit_status() {
    let env = Env::new("agent-cwd");
    let real = std::fs::canonicalize(&env.fx.dir).unwrap();

    let (o, cwd, trace) = env.rush("cd sub/deep");
    assert_eq!(route(&trace), "rush");
    assert_eq!(o.code, 0);
    assert_eq!(
        cwd.as_deref(),
        Some(format!("{}/sub/deep\n", real.display()).as_str())
    );

    // the file is written again, not appended to
    std::fs::write(
        env.cwd_file(),
        "old content that is longer than the new content, old content\n",
    )
    .unwrap();
    let inv = env.inv("true", true);
    let trace = env.trace_file();
    let o = run_in(
        &env.fx.dir,
        RUSH,
        &["--agent-prefix", &inv],
        None,
        &[("RUSH_AGENT_TRACE", trace.to_str().unwrap())],
    );
    assert_eq!(o.code, 0);
    assert_eq!(
        std::fs::read_to_string(env.cwd_file()).unwrap(),
        format!("{}\n", real.display())
    );

    // a command that fails: its status, and no cwd file
    let (o, cwd, _) = env.rush("cd sub; sh -c 'exit 9'");
    assert_eq!(o.code, 9);
    assert_eq!(cwd, None);
    let (o, cwd, _) = env.rush("exit 3");
    assert_eq!(o.code, 3);
    assert_eq!(cwd, None);

    // the EXIT trap runs
    let (o, _, _) = env.rush("trap 'echo bye' EXIT; echo hi");
    assert_eq!(o.stdout, "hi\nbye\n");
}

#[test]
fn stdin_is_dev_null_only_when_the_invocation_says_so() {
    let env = Env::new("agent-stdin");
    let (o, _, trace) = env.rush_inv(&env.inv("cat", true), Some("from the pipe\n"));
    assert_eq!(route(&trace), "rush");
    assert_eq!(o.stdout, "");
    let (o, _, _) = env.rush_inv(&env.inv("cat", false), Some("from the pipe\n"));
    assert_eq!(o.stdout, "from the pipe\n");
}

#[test]
fn path_comes_from_the_snapshot() {
    let env = Env::new("agent-path");
    let (o, _, trace) = env.rush("hello-tool; echo \"$PATH\"");
    assert_eq!(route(&trace), "rush");
    assert_eq!(
        o.stdout,
        format!(
            "hello from the tool\n{}/snapbin:/usr/bin:/bin\n",
            env.fx.dir.display()
        )
    );
    // a child gets the same PATH
    let (o, _, _) = env.rush("sh -c 'hello-tool'");
    assert_eq!(o.stdout, "hello from the tool\n");
}

#[test]
fn index_follows_a_change_of_the_snapshot() {
    let env = Env::new("agent-index");
    let (o, _, trace) = env.rush("newname; echo status=$?");
    assert_eq!(route(&trace), "rush", "{trace}");
    assert_eq!(o.stdout, "status=127\n");
    // the cached index is used
    let (_, _, trace) = env.rush("newname; echo status=$?");
    assert_eq!(route(&trace), "rush");

    std::fs::write(
        &env.snapshot,
        snapshot_text(
            &env.fx.dir.join("snapbin"),
            "alias -- newname='echo from-alias'\n",
        ),
    )
    .unwrap();
    let (o, _, trace) = env.rush("newname; echo status=$?");
    assert_eq!(route(&trace), "zsh", "{trace}");
    if have_zsh() {
        assert_eq!(o.stdout, "from-alias\nstatus=0\n");
    }

    // a snapshot that sets more than PATH: rush cannot apply it
    std::fs::write(
        &env.snapshot,
        snapshot_text(&env.fx.dir.join("snapbin"), "export OTHER='value'\n"),
    )
    .unwrap();
    let (_, _, trace) = env.rush("echo hi");
    assert_eq!(route(&trace), "zsh", "{trace}");
    assert!(trace.contains("snapshot"), "{trace}");
}

#[test]
fn no_snapshot_file_is_not_an_error() {
    let env = Env::new("agent-nosnap");
    std::fs::remove_file(&env.snapshot).unwrap();
    let (o, cwd, trace) = env.rush("echo still works");
    assert_eq!(route(&trace), "rush");
    assert_eq!(o.stdout, "still works\n");
    assert!(cwd.is_some());
}

#[test]
fn unknown_form_of_invocation_goes_to_zsh() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("agent-form");
    let good = env.inv("echo hi", true);
    let variants = [
        format!("{good} && echo more"),
        good.replace("eval 'echo hi'", "eval \"echo hi\""),
        good.replace(" && \\builtin setopt", " && setopt"),
        good.replace("pwd -P >| ", "pwd -P >| $HOME/../"),
        good.replace("< /dev/null", "< /dev/zero"),
        good.replace("eval 'echo hi'", "eval 'echo hi' 'echo second'"),
    ];
    for v in &variants {
        assert_ne!(v, &good);
        let (_, _, trace) = env.rush_inv(v, None);
        assert_eq!(route(&trace), "zsh", "{v}\n{trace}");
        assert!(trace.contains("form of the invocation"), "{trace}");
    }
    let (o, _, trace) = env.rush_inv(&good, None);
    assert_eq!(route(&trace), "rush");
    assert_eq!(o.stdout, "hi\n");
}

#[test]
fn what_is_not_a_bash_invocation_goes_to_sh() {
    let env = Env::new("agent-sh");
    // Unsafe/ambiguous sh constructs still fall back to /bin/sh
    for inv in ["echo plain; echo $0", "echo {a,b}"] {
        let (r, _, trace) = env.rush_inv(inv, Some("input\n"));
        let s = run_in(&env.fx.dir, "/bin/sh", &["-c", inv], Some("input\n"), &[]);
        assert_eq!(route(&trace), "sh", "{inv}");
        assert_eq!(
            (r.stdout, r.stderr, r.code),
            (s.stdout, s.stderr, s.code),
            "{inv}"
        );
    }
    // Safe POSIX/sh commands run natively in rush with full parity
    for inv in [
        "if [ -f f.txt ]; then cat g.txt; else cat >/dev/null 2>&1 || :; fi",
        "exit 4",
        "cat",
    ] {
        let (r, _, trace) = env.rush_inv(inv, Some("input\n"));
        let s = run_in(&env.fx.dir, "/bin/sh", &["-c", inv], Some("input\n"), &[]);
        assert_eq!(route(&trace), "rush", "{inv}");
        assert_eq!(
            (r.stdout, r.stderr, r.code),
            (s.stdout, s.stderr, s.code),
            "{inv}"
        );
    }
}

#[test]
fn started_by_the_name_rush_agent() {
    let env = Env::new("agent-name");
    let link = env.fx.dir.join("rush-agent");
    std::os::unix::fs::symlink(RUSH, &link).unwrap();
    let trace = env.trace_file();
    let o = run_in(
        &env.fx.dir,
        link.to_str().unwrap(),
        &[&env.inv("echo by name", true)],
        None,
        &[("RUSH_AGENT_TRACE", trace.to_str().unwrap())],
    );
    assert_eq!(o.stdout, "by name\n");
    assert_eq!(std::fs::read_to_string(&trace).unwrap(), "rush\t\n");
    // the number of arguments must be one
    let o = run_in(&env.fx.dir, link.to_str().unwrap(), &[], None, &[]);
    assert_eq!(o.code, 2);
    let o = run_in(&env.fx.dir, RUSH, &["--agent-prefix", "a", "b"], None, &[]);
    assert_eq!(o.code, 2);
}

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude_invocations")
        .join(name);
    std::fs::read_to_string(path).unwrap()
}

/// The recorded invocations of the Bash tool, with the paths of this test in place of
/// the recorded paths.
#[test]
fn recorded_bash_invocations() {
    let env = Env::new("agent-recorded");
    let work = env.fx.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let cases = [
        ("bash-quotes.inv", "", None),
        (
            "bash-heredoc.inv",
            "       2\n/tmp\n",
            Some("/private/tmp\n"),
        ),
        ("bash-background.inv", "bg-done\n", None),
    ];
    let here = format!(
        "{}\n",
        std::fs::canonicalize(&env.fx.dir).unwrap().display()
    );
    for (name, stdout, cwd_want) in cases {
        let text = fixture(name);
        assert!(text.contains(FIXTURE_SNAPSHOT), "{name}");
        let cwd_at = text.rfind(" && pwd -P >| ").unwrap() + " && pwd -P >| ".len();
        let inv = format!("{}{}", &text[..cwd_at], env.cwd_file().display())
            .replace(FIXTURE_SNAPSHOT, env.snapshot.to_str().unwrap())
            .replace("/tmp/work", work.to_str().unwrap());
        let (o, cwd, trace) = env.rush_inv(&inv, None);
        assert_eq!(route(&trace), "rush", "{name}: {trace}");
        assert_eq!(o.code, 0, "{name}: {}", o.stderr);
        assert_eq!(o.stdout, stdout, "{name}");
        assert_eq!(cwd.as_deref(), Some(cwd_want.unwrap_or(&here)), "{name}");
        if have_zsh() {
            let (z, zcwd) = env.zsh_inv(&inv, None);
            assert_eq!((z.stdout, z.code, zcwd), (o.stdout, o.code, cwd), "{name}");
        }
    }
    // the fixtures themselves, with no change, are of the known form: the snapshot
    // does not exist, and rush goes on as zsh does
    let (_, _, trace) = env.rush_inv(
        &fixture("bash-quotes.inv").replace("/tmp/work", work.to_str().unwrap()),
        None,
    );
    assert_eq!(route(&trace), "rush", "{trace}");
}

/// The invocations that Claude Code gave to a prefix program (`prefix-*.inv`). The first
/// part of the preamble is not the same as without a prefix.
#[test]
fn recorded_prefix_invocations() {
    let env = Env::new("agent-recorded-prefix");
    for (name, stdout) in [
        ("prefix-echo.inv", "rec-one\n"),
        ("prefix-quotes.inv", "       9\n"),
        ("prefix-heredoc.inv", "       2\n"),
        ("prefix-cd.inv", "/tmp\n"),
    ] {
        let text = fixture(name);
        assert!(text.contains("{ \\builtin shopt -u "), "{name}");
        let snap_end = text.find(" 2>/dev/null").unwrap();
        let cwd_at = text.rfind(" && pwd -P >| ").unwrap() + " && pwd -P >| ".len();
        let inv = format!(
            "source {}{}{}",
            env.snapshot.display(),
            &text[snap_end..cwd_at],
            env.cwd_file().display()
        );
        let (o, cwd, trace) = env.rush_inv(&inv, None);
        assert_eq!(route(&trace), "rush", "{name}: {trace}");
        assert_eq!(
            (o.stdout.as_str(), o.code),
            (stdout, 0),
            "{name}: {}",
            o.stderr
        );
        if have_zsh() {
            let (z, zcwd) = env.zsh_inv(&inv, None);
            assert_eq!((z.stdout, z.code, zcwd), (o.stdout, o.code, cwd), "{name}");
        }
    }
}

#[test]
fn recorded_hook_and_mcp_invocations_go_to_sh() {
    let env = Env::new("agent-hooks");
    for name in [
        "hook-status.inv",
        "hook-args.inv",
        "hook-compound.inv",
        "mcp-server.inv",
    ] {
        let inv = fixture(name);
        let (r, _, trace) = env.rush_inv(&inv, Some("{}\n"));
        let s = run_in(&env.fx.dir, "/bin/sh", &["-c", &inv], Some("{}\n"), &[]);
        assert_eq!(route(&trace), "rush", "{name}");
        assert_eq!((r.stdout, r.code), (s.stdout, s.code), "{name}");
    }
}

#[test]
fn snapshotless_and_direct_bang_commands_run_natively_in_rush_agent() {
    let env = Env::new("agent-bang");

    // 1. Snapshot-less Bash invocation with preamble (when SHELL=rush omits `source <snapshot>`)
    let cwd_file = env.fx.dir.join("cwd-no-snap-1");
    let inv = format!(
        "{{ \\builtin shopt -u extglob || \\builtin setopt NO_EXTENDED_GLOB; }} >/dev/null 2>&1 || true && \
         eval 'for g in hitl_a hitl_b; do printf \"%s\\n\" $g; done' < /dev/null && pwd -P >| {}",
        cwd_file.display()
    );
    let (r, _, trace) = env.rush_inv(&inv, None);
    assert_eq!(route(&trace), "rush", "trace: {trace}");
    assert_eq!(r.code, 0, "stderr: {}", r.stderr);
    assert_eq!(r.stdout, "hitl_a\nhitl_b\n");
    assert!(
        !std::fs::read_to_string(&cwd_file)
            .unwrap()
            .trim()
            .is_empty(),
        "cwd file should be written"
    );

    // 2. Snapshot-less Bash invocation without preamble
    let cwd_file2 = env.fx.dir.join("cwd-no-snap-2");
    let inv2 = format!(
        "eval 'for g in hitl_1 hitl_2; do printf \"%s\\n\" $g; done' < /dev/null && pwd -P >| {}",
        cwd_file2.display()
    );
    let (r, _, trace) = env.rush_inv(&inv2, None);
    assert_eq!(route(&trace), "rush", "trace: {trace}");
    assert_eq!(r.code, 0, "stderr: {}", r.stderr);
    assert_eq!(r.stdout, "hitl_1\nhitl_2\n");
    assert!(
        !std::fs::read_to_string(&cwd_file2)
            .unwrap()
            .trim()
            .is_empty(),
        "cwd file 2 should be written"
    );

    // 3. Direct non-bash invocations (with and without leading `! `)
    for (inv, want) in [
        (
            "for g in hitl_a hitl_b; do printf '%s\\n' $g; done",
            "hitl_a\nhitl_b\n",
        ),
        (
            "! for g in hitl_a hitl_b; do printf '%s\\n' $g; done",
            "hitl_a\nhitl_b\n",
        ),
        ("! true && printf 'ok\\n'", "ok\n"),
    ] {
        let (r, _, trace) = env.rush_inv(inv, None);
        assert_eq!(route(&trace), "rush", "{inv}: trace={trace}");
        assert_eq!(r.code, 0, "{inv}: stderr={}", r.stderr);
        assert_eq!(r.stdout, want, "{inv}");
    }

    // 4. Destructive direct `! <cmd>` is still blocked by the guard
    let victim = env.victim();
    let (r, _) = env.rush_guarded(&format!("! sudo rm -rf {victim}"));
    assert_eq!(r.code, 126, "guard must block destructive bang command");
}

/// An alias of the snapshot that only adds flags about colour, or `--exclude-dir` to a
/// `grep` that does not search directories: rush runs the command with no alias, and
/// the result is the result of zsh with the alias.
#[test]
fn aliases_that_only_add_harmless_flags_run_in_rush() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("agent-soft");
    let text = format!(
        "# Snapshot file\nunalias -a 2>/dev/null || true\n\
         alias -- grep='grep --color=auto --exclude-dir={{.bzr,CVS,.git,.hg,.svn,.idea,.tox,.venv,venv}}'\n\
         alias -- ls='ls -G'\nalias -- cat='cat -n'\nalias -- egrep='grep -E'\nalias -- sort='sort -r'\n\
         alias -- wc='wc -l'\nwc () {{\n\tcommand wc \"$@\"\n}}\n\
         export PATH='{}:/usr/bin:/bin'\n",
        env.fx.dir.join("snapbin").display()
    );
    std::fs::write(&env.snapshot, text).unwrap();
    std::fs::create_dir_all(env.fx.dir.join("sub/.git")).unwrap();
    std::fs::write(env.fx.dir.join("sub/.git/config"), "foo in git\n").unwrap();
    std::fs::write(env.fx.dir.join("sub/r.txt"), "foo in sub\n").unwrap();

    let in_rush = [
        "grep foo f.txt",
        "grep -n foo f.txt",
        "grep -c foo f.txt g.txt",
        "grep -i FOO < f.txt",
        "grep -E 'foo|zeta' f.txt | grep -v bar",
        "grep nomatch f.txt; echo status=$?",
        "grep foo nofile.txt 2>/dev/null; echo status=$?",
        "grep -n 'line 2999[0-9] ' big.txt",
        "grep foo sub; echo status=$?",
        "echo \"$(grep -c foo f.txt)\"",
        "ls sub",
        "ls -la sub | grep -c rs",
        "ls -1 sub/deep nodir; echo status=$?",
    ];
    let mut failures = Vec::new();
    for cmd in in_rush {
        let inv = env.inv(cmd, true);
        let (z, zcwd) = env.zsh_inv(&inv, None);
        let (r, rcwd, trace) = env.rush_inv(&inv, None);
        if route(&trace) != "rush" {
            failures.push(format!("{cmd:?}: route is {trace:?}, not rush"));
        } else if r.stdout != z.stdout || r.stderr != z.stderr || r.code != z.code || rcwd != zcwd {
            failures.push(format!(
                "{cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}",
                z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code
            ));
        }
    }
    // the flags of the alias can have an effect, or the alias is of another kind
    let in_zsh = [
        "grep -r foo sub",
        "grep -Rn foo sub",
        "grep -nr foo .",
        "grep -d recurse foo sub",
        "grep --recursive foo sub",
        "grep --include='*.txt' foo f.txt",
        "opt=-r; grep $opt foo sub",
        // an argument that is not literal can be a flag
        "for f in f.txt g.txt; do grep -c o $f; done",
        "grep foo f.txt > /dev/stdout",
        "CLICOLOR_FORCE=1 ls sub",
        "export GREP_COLOR=1; grep foo f.txt",
        "cat f.txt",
        "egrep foo f.txt",
        "sort g.txt",
        "wc f.txt",
        "command -v grep",
    ];
    for cmd in in_zsh {
        let inv = env.inv(cmd, true);
        let (z, zcwd) = env.zsh_inv(&inv, None);
        let (r, rcwd, trace) = env.rush_inv(&inv, None);
        if route(&trace) != "zsh" {
            failures.push(format!("{cmd:?}: route is {trace:?}, not zsh"));
        } else if r.stdout != z.stdout || r.stderr != z.stderr || r.code != z.code || rcwd != zcwd {
            failures.push(format!(
                "{cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}",
                z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code
            ));
        }
    }
    // `--exclude-dir` does have an effect in the search of directories: the reason for the rule
    let (z, _) = env.zsh_inv(&env.inv("grep -r foo sub", true), None);
    assert_eq!(z.stdout, "sub/r.txt:foo in sub\n");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The `function grep` that Claude Code writes into the snapshot
/// (tests/fixtures/claude_grep_function.txt, from Claude Code 2.1.346), for a home
/// directory and the path of the `claude` program.
fn claude_grep_function(home: &Path, claude: &str) -> String {
    grep_function_of(home, "/nonexistent/claude", claude)
}

/// The function with its two programs, each written as the snapshot writes it.
fn grep_function_of(home: &Path, first: &str, second: &str) -> String {
    let home = home.to_str().unwrap();
    let cut = home.rfind('/').unwrap();
    fixture("../claude_grep_function.txt")
        .replace("@CLAUDE1@", first)
        .replace("@CLAUDE2@", second)
        .replace("@HOME@", home)
        .replace("@BASE@", &home[cut..])
        .replace("@PARENT@", &home[..cut])
}

/// The function runs ugrep only when `-x` is true for one of its two programs, and else
/// `command grep`. rush must not run its own grep in place of a ugrep that is not there.
/// This needs no Claude Code: each program here is a script that says it ran and then
/// searches with the system grep, which prints what ugrep prints for one text file.
#[test]
fn grep_function_needs_one_of_its_programs() {
    use std::os::unix::fs::PermissionsExt;
    if !have_zsh() {
        return;
    }
    let env = Env::new("agent-grepfn-programs");
    let home = env.fx.dir.clone();
    let work = home.join("work");
    std::fs::create_dir_all(work.join("sub")).unwrap();
    std::fs::write(work.join("a.txt"), "foo\nbar\nfood\n").unwrap();
    std::fs::write(work.join("sub/x.txt"), "sub foo\n").unwrap();
    let marker = home.join("ran");
    let trace_file = env.trace_file();
    // a space in the path: the snapshot quotes it
    let bin = home.join("stand ins");
    std::fs::create_dir_all(&bin).unwrap();
    let programs = [bin.join("first"), bin.join("second")];
    for (n, program) in programs.iter().enumerate() {
        // the function gives 11 flags of its own before those of the command
        let script = format!(
            "#!/bin/sh\necho {n} >> {}\nshift 11\nexec /usr/bin/grep \"$@\"\n",
            marker.display()
        );
        std::fs::write(program, script).unwrap();
    }
    let quoted: Vec<String> = programs
        .iter()
        .map(|p| format!("'{}'", p.display()))
        .collect();
    std::fs::write(
        &env.snapshot,
        format!(
            "# Snapshot file\nunalias -a 2>/dev/null || true\n{}export PATH='/usr/bin:/bin'\n",
            grep_function_of(&home, &quoted[0], &quoted[1])
        ),
    )
    .unwrap();
    let run = |shell: &str, cmd: &str| {
        let inv = env.inv(cmd, true);
        let _ = std::fs::remove_file(&marker);
        let _ = std::fs::remove_file(&trace_file);
        let vars = [
            ("HOME", home.to_str().unwrap()),
            ("RUSH_AGENT_TRACE", trace_file.to_str().unwrap()),
        ];
        let o = if shell == ZSH {
            run_in(&work, ZSH, &["-c", &inv], None, &vars[..1])
        } else {
            run_in(&work, RUSH, &["--agent-prefix", &inv], None, &vars)
        };
        (
            o,
            std::fs::read_to_string(&marker).unwrap_or_default(),
            std::fs::read_to_string(&trace_file).unwrap_or_default(),
        )
    };
    let mut failures = Vec::new();
    // the modes of the two programs (`None`: no file), and the one that the function runs
    let states: [([Option<u32>; 2], Option<usize>); 7] = [
        ([None, None], None),
        ([Some(0o644), None], None),
        ([Some(0o644), Some(0o600)], None),
        ([Some(0o755), None], Some(0)),
        ([None, Some(0o755)], Some(1)),
        ([Some(0o644), Some(0o755)], Some(1)),
        ([Some(0o755), Some(0o755)], Some(0)),
    ];
    let scripts: Vec<Vec<u8>> = programs.iter().map(|p| std::fs::read(p).unwrap()).collect();
    for (modes, chosen) in states {
        for ((program, script), mode) in programs.iter().zip(&scripts).zip(modes) {
            let _ = std::fs::remove_file(program);
            if let Some(mode) = mode {
                std::fs::write(program, script).unwrap();
                std::fs::set_permissions(program, std::fs::Permissions::from_mode(mode)).unwrap();
            }
        }
        // a directory and a file that is not there: system grep and ugrep differ on these,
        // so they are compared only when no program can run
        let mut cases = vec![
            "grep foo a.txt",
            "grep -c foo a.txt",
            "cat a.txt | grep foo",
        ];
        if chosen.is_none() {
            cases.extend(["grep foo sub", "grep -L foo a.txt; echo status=$?"]);
        }
        for cmd in cases {
            let (z, ran, _) = run(ZSH, cmd);
            let want = chosen.map_or_else(String::new, |n| format!("{n}\n"));
            assert_eq!(ran, want, "{modes:?} {cmd:?}: the program that zsh runs");
            let (r, _, trace) = run(RUSH, cmd);
            let got = route(trace.trim_end());
            let want = if chosen.is_some() { "rush" } else { "zsh" };
            if got != want {
                failures.push(format!("{modes:?} {cmd:?}: route is {got:?}, not {want}"));
            } else if chosen.is_none() && !trace.contains("no program of the `grep' function") {
                failures.push(format!("{modes:?} {cmd:?}: the reason is {trace:?}"));
            }
            if r.stdout != z.stdout || r.stderr != z.stderr || r.code != z.code {
                failures.push(format!(
                    "{modes:?} {cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}",
                    z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code
                ));
            }
        }
        // the check is for calls with a `grep`
        let (_, _, trace) = run(RUSH, "echo hello");
        if route(trace.trim_end()) != "rush" {
            failures.push(format!("{modes:?} \"echo hello\": {trace:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Forms of `grep` on files that rush runs in place of the function.
const GREP_FILE_CASES: &[&str] = &[
    "grep foo a.txt",
    "grep -n foo a.txt",
    "grep -i foo a.txt",
    "grep -c foo a.txt",
    "grep -l foo a.txt",
    "grep -o foo a.txt",
    "grep -w foo a.txt",
    "grep -x foo a.txt",
    "grep -q foo a.txt; echo status=$?",
    "grep -v foo a.txt",
    "grep -h foo a.txt",
    "grep -H foo a.txt",
    "grep -s foo a.txt",
    "grep -in foo a.txt",
    "grep -n -i foo a.txt",
    "grep -vc foo a.txt",
    "grep -on foo a.txt",
    "grep -A1 foo a.txt",
    "grep -B 1 Foo a.txt",
    "grep -nC1 gamma a.txt",
    "grep -m1 foo a.txt",
    "grep -m 2 -n foo a.txt",
    "grep -e foo a.txt",
    "grep -n -e 'foo bar' a.txt",
    "grep nomatch a.txt; echo status=$?",
    "grep 'foo bar' a.txt",
    "grep foo.bar a.txt",
    "grep 'a.*a' a.txt",
    "grep '^foo' a.txt",
    "grep 'foo$' a.txt",
    "grep 'a\\*b' a.txt",
    "grep 'fo*d' a.txt",
    "grep '[fF]oo' a.txt",
    "grep '[a-f]o' a.txt",
    "grep 'fo\\+' a.txt",
    "grep 'foo\\|zeta' a.txt",
    "grep 'foo\\.bar' a.txt",
    "grep -E 'foo|zeta' a.txt",
    "grep -E '(foo|zeta) ' a.txt",
    "grep -E 'fo+d?' a.txt",
    "grep -Eo 'fo+' a.txt",
    "grep -F foo.bar a.txt",
    "grep -Fn 'x=1' a.txt",
    "grep foo nonl.txt",
    "grep -c foo nonl.txt",
    "grep foo empty.txt; echo status=$?",
    "grep foo ./a.txt",
    "grep foo sub/x.txt",
    "grep foo 'sp ace.txt'",
    "grep foo .hid.txt",
    "grep foo ign.txt",
    "grep foo utf.txt",
    "grep -n 'foo\\.bar' utf.txt 2>&1; echo status=$?",
    "grep -c foo utf.txt",
    "grep -o foo utf.txt",
    "grep foo a.txt | head -2",
    "grep -n foo a.txt | sed -n 2,3p | wc -l",
    "grep foo a.txt > out.txt; cat out.txt",
    "grep foo a.txt 2>/dev/null || echo none",
    "grep -c foo a.txt && echo found",
    "grep -n 'line 2999[0-9] ' big.txt",
    "printf '\\357\\273\\277foo\\n' > new.txt; true && grep foo new.txt",
    "grep foo sub",
    "grep foo bin.dat; echo status=$?",
    "grep foo latin.txt",
    "grep foo ctl.txt",
    "grep foo crlf.txt",
    "grep -l foo *.txt | sort",
    "grep --include='*.txt' foo a.txt",
    "grep -w foo utf.txt",
    "grep 'fo.' utf.txt",
    // more than one file, and folders. The files of each search here are in the
    // order that rush uses, or there is only one line of output for each search
    "grep foo sub/x.txt a.txt | sort",
    "grep -n foo a.txt nonl.txt 2>&1 | sort",
    // other forms: the file is looked at when the `grep` runs
    "grep foo nofile.txt; echo status=$?",
    "grep -l foo a.txt nonl.txt | sort",
    "grep foo link.txt",
    "grep -L foo a.txt; echo status=$?",
    "f=a.txt; grep foo $f",
    "grep foo \"$(echo a.txt)\"",
    "cd sub && grep foo x.txt",
    "echo foo > new.txt; grep foo new.txt",
    "true && grep foo a.txt",
    "for f in a.txt; do grep foo a.txt; done",
    "(grep foo a.txt)",
];

/// Searches of folders. With the alias of `grep` in force, which excludes folders, zsh
/// runs them; without it rush does, as with the snapshot of Claude Code.
const GREP_FOLDER_CASES: &[&str] = &[
    "grep -r foo sub",
    "grep -R foo sub",
    "grep -rn foo sub",
    "grep -rn foo . | sort",
    "grep -rl foo . | sort",
    "grep -rc foo . | sort",
    "grep -rvc foo . | sort",
    "grep -rn zzz .; echo status=$?",
    "grep -rn --include='a*' 'foo\\|zeta' . | sort",
];

/// Forms that stay with zsh and the function, and the reason.
const GREP_ZSH_CASES: &[&str] = &[
    // a search of standard input with arguments that rush does not take
    "cat a.txt | grep -cq foo; echo status=$?",
    "cat a.txt | grep 'z*'",
    "cat a.txt | grep -L foo",
    "cat a.txt | grep -rc foo sub",
    "cat a.txt | grep --line-number foo",
    "echo foo | LC_ALL=C grep foo",
    "p=foo; echo foo | grep $p",
    "cat a.txt | grep foo -",
    // flags
    "grep -r foo sub",
    "grep -R foo sub",
    "grep -d skip foo a.txt",
    "grep --color=never foo a.txt",
    "grep -b foo a.txt",
    "grep -P foo a.txt",
    "grep -z foo a.txt",
    "grep -f a.txt nonl.txt",
    "grep foo a.txt -n",
    "grep -- foo a.txt",
    // the pattern
    "grep -c '' a.txt",
    "grep -o '' a.txt",
    "grep 'fo\\{2\\}' a.txt",
    "grep '\\(foo\\)' a.txt",
    "grep '\\bfoo' a.txt",
    "grep '\\w' a.txt",
    "grep '[[:upper:]]' a.txt",
    "grep '[^a]' empty.txt",
    "grep -E 'a||b' a.txt",
    "grep -E '(foo' a.txt; echo status=$?",
    "grep -e foo -e bar a.txt",
    "grep -e -n a.txt",
    // a letter of the file matches an ASCII letter only when the case is not used
    "grep -i k utf.txt",
    // other characters than ASCII in the pattern
    "grep 測試 utf.txt",
    // an argument that is not literal, or a command before `grep`
    "p=foo; grep $p a.txt",
    "LC_ALL=C grep foo a.txt",
    "grep foo a.txt > a.txt.out 2>/dev/stdout",
    "grep foo a.txt > a.txt; echo status=$?",
    "command -v grep",
];

/// A search of standard input, with the function of Claude Code in the snapshot. rush
/// takes the command, and reads the input before it knows who runs the search.
/// The second value: true if zsh runs the function then.
const GREP_STDIN_CASES: &[(&str, bool)] = &[
    ("grep foo; echo status=$?", false),
    ("echo foo | grep foo", false),
    ("grep foo < a.txt", false),
    ("grep -n foo a.txt | grep -v bar | wc -l", false),
    ("cat a.txt | grep -c foo", false),
    ("cat a.txt | grep -in foo | head -3", false),
    ("cat a.txt | grep nomatch; echo status=$?", false),
    ("cat a.txt | grep -E 'foo|zeta' | grep -v bar", false),
    ("cat a.txt | grep -m1 foo", false),
    ("cat a.txt | grep -A1 gamma", false),
    ("cat a.txt | grep -H foo | head -2", false),
    ("cat a.txt | grep -l foo", false),
    ("cat a.txt | grep -oE 'fo+'", false),
    ("cat a.txt | grep -e foo | wc -l", false),
    ("grep -q foo < a.txt && echo yes", false),
    ("grep -c foo <<< 'foo bar'", false),
    ("grep -n b <<EOF\na\nb\nEOF", false),
    ("printf 'a\\nb\\n' | grep -v a", false),
    ("cd sub && cat x.txt | grep foo", false),
    (
        "for f in a.txt ign.txt; do cat $f | grep -c foo; done",
        false,
    ),
    ("(cat a.txt | grep -c foo)", false),
    ("cat a.txt | (x=$(grep -c foo); echo $x)", false),
    ("x=$(cat a.txt | grep -c foo); echo $x", false),
    ("x=$(grep -n foo < a.txt); echo \"$x\"", false),
    ("cat crlf.txt | (x=$(grep -c 'foo$'); echo $x)", true),
    ("x=$(grep -c 'foo$' < crlf.txt); echo $x", true),
    ("(head -1; grep -c foo) < a.txt", false),
    (
        "while read -r l; do echo \"$l\" | grep foo; done < a.txt",
        false,
    ),
    ("grep foo <&-; echo $?", true),
    ("yes foo | grep -m2 foo", true),
    ("cat a.txt | grep foo > out.txt; cat out.txt", false),
    ("ls | grep -c txt", false),
    // more than a pipe holds: the input is kept in a file
    ("cat big.txt | grep -c file", false),
    ("cat big.txt | grep -n 'line 2999[0-9] '", false),
    ("grep -n 'line 2999[0-9] ' < big.txt | tail -2", false),
    ("cat big.txt | grep -n 'line 12' | head -2", false),
    // other characters than ASCII
    ("cat utf.txt | grep foo", false),
    ("cat utf.txt | grep -c 'foo\\.bar'", false),
    ("cat utf.txt | grep -w foo", true),
    ("cat utf.txt | grep -i k", true),
    ("cat utf.txt | grep 'fo.'", true),
    // input that is not text
    ("cat bin.dat | grep foo; echo status=$?", true),
    ("grep foo < bin.dat; echo status=$?", true),
    ("cat crlf.txt | grep 'foo$'", true),
    ("cat crlf.txt | grep -c foo", true),
    ("cat latin.txt | grep foo", true),
    ("cat ctl.txt | grep foo", true),
    ("cat nonl.txt | grep -c foo", true),
    ("grep -c foo < nonl.txt", true),
    ("cat nonl.txt | grep -cv foo; echo status=$?", true),
    (
        "cat bin.dat | grep -c foo | cat; cat a.txt | grep -c foo",
        true,
    ),
    // the end of the input does not come at once: the function reads what rush has
    // read, and the rest
    ("(sleep 0.4; echo foo) | grep foo", true),
    ("(echo foo; sleep 0.4; echo food) | grep -c foo", true),
    (
        "(echo foo; sleep 0.4; echo food) | grep -m1 foo | cat",
        true,
    ),
    // more input than rush keeps
    ("yes 'foo bar' | head -n 3000000 | grep -c foo", true),
    (
        "yes 'foo bar' | head -n 3000000 | grep -n foo | tail -1",
        true,
    ),
];

/// A `grep` that stops early (`-q`, `-m`, `-l`) and shares standard input with a later
/// command: the programs do not read the same amount, so zsh runs the whole command.
/// The second value: true if the output of zsh is the same in every run.
const GREP_SHARED_CASES: &[(&str, bool)] = &[
    ("(grep -q file; wc -l) < big.txt", true),
    ("(grep -l file; wc -l) < big.txt", true),
    ("(grep -m1 file; wc -l) < big.txt", true),
    ("{ grep -q file; wc -l; } < big.txt", true),
    ("while grep -q file; do wc -l; break; done < big.txt", true),
    ("if grep -q file; then wc -l; fi < big.txt", true),
    ("f() { grep -q file; wc -l; }; f < big.txt", true),
    ("(grep -m1 foo; echo --; cat) < a.txt", true),
    ("cat big.txt | (grep -q file; wc -l)", false),
    ("cat big.txt | { grep -l file; wc -l; }", false),
    ("x=$(cat big.txt | (grep -q file; wc -l)); echo $x", false),
    ("cat big.txt | (x=$(grep -m1 file); wc -l)", false),
    ("(cat big.txt; sleep 0.3) | (grep -q file; wc -l)", false),
    ("grep -q foo; echo $?", true),
    ("trap 'grep -q foo' EXIT; cat a.txt", true),
];

/// `pipefail` shows the status of a command before the `grep`, and of a `grep` that is
/// before a command which stops early.
const GREP_PIPEFAIL_CASES: &[&str] = &[
    "set -o pipefail; cat big.txt | grep file | head -1; echo $?",
    "set -o pipefail; cat big.txt | grep -q file; echo $?",
    "set -o pipefail; cat big.txt | grep -m1 file; echo $?",
    "set -o pipefail; cat big.txt | grep -l file; echo $?",
    "set -o pipefail; grep file < big.txt | head -1; echo $?",
    "set -eo pipefail; cat big.txt | grep -q file; echo $?",
    "command set -o pipefail; cat big.txt | grep -q file; echo $?",
    "o=pipefail; set -o $o; cat big.txt | grep -q file; echo $?",
    "set -o pipefail; cat nofile | grep foo; echo $?",
    "f() { cat big.txt | grep -q file; }; set -o pipefail; f; echo $?",
];

/// The input is not shared: rush keeps the command.
const GREP_OWN_INPUT_CASES: &[&str] = &[
    "cat big.txt | grep -q file; echo $?",
    "grep -q file < big.txt; echo $?",
    "cat big.txt | grep -m1 file",
    "grep -m1 file < big.txt",
    "cat big.txt | grep -l file",
    "(grep -q foo <<< foo; echo $?; cat) < a.txt",
    "set -e; cat a.txt | grep -q foo; echo $?",
    "set -- pipefail; cat a.txt | grep -q foo; echo $?",
];

const GREP_A_TXT: &[u8] =
    b"alpha\nbeta foo\ngamma\nFoo delta\nepsilon foo bar\nzeta foo.bar\nfoobar food\n\nlast a*b line\nfoo\n  indented foo_bar x=1\n(foo) a|b fo+ fo? {2} [x] ^c $d\nfoo foo foo\nFOO\tTAB\n";

fn grep_files(dir: &Path) {
    let w = |p: &str, data: &[u8]| std::fs::write(dir.join(p), data).unwrap();
    w("a.txt", GREP_A_TXT);
    w("nonl.txt", b"one foo\ntwo\nthree foo");
    w("empty.txt", b"");
    w("crlf.txt", b"one foo\r\ntwo\r\nFOO three\r\n");
    w(
        "utf.txt",
        "中文 foo\nKelvin \u{212a} sign\nfoo 結尾\nnaïve food\nfoo.bar 測試 foo\n".as_bytes(),
    );
    w("latin.txt", b"caf\xe9 foo\nbar\n");
    w("ctl.txt", b"esc \x1b[1m foo\nbar\n");
    w("bin.dat", b"foo\0bar\n");
    w(".gitignore", b"ign.txt\n");
    w("ign.txt", b"ignored foo\n");
    w(".hid.txt", b"hidden foo\n");
    w("sp ace.txt", b"space foo\n");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    w("sub/x.txt", b"sub foo\n");
    let mut big = String::new();
    for i in 0..30000 {
        big.push_str(&format!("line {i} of the big file\n"));
    }
    w("big.txt", big.as_bytes());
    std::os::unix::fs::symlink("a.txt", dir.join("link.txt")).unwrap();
}

/// The `grep` function of Claude Code: rush runs searches of files itself, and
/// the result is the same as with zsh and the function (which runs the ugrep of the
/// `claude` program). Run this test again after an update of Claude Code; see README,
/// "The grep function of Claude Code".
#[test]
fn grep_function_of_claude_code() {
    if !have_zsh() {
        return;
    }
    // the `claude` program of this machine has the ugrep. Without it the function runs
    // `command grep`, and rush leaves every `grep` to zsh: that is compared by
    // `grep_function_needs_one_of_its_programs`, and nothing is compared here
    let claude = std::env::var("HOME")
        .map(|h| format!("{h}/.local/bin/claude"))
        .unwrap_or_default();
    let claude = if !claude.contains(' ') && Path::new(&claude).exists() {
        claude
    } else {
        skipped("no `claude` program, so no ugrep");
        return;
    };
    let env = Env::new("agent-grepfn");
    let home = env.fx.dir.clone();
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    grep_files(&work);
    let text = format!(
        "# Snapshot file\nunalias -a 2>/dev/null || true\n\
         alias -- grep='grep --color=auto --exclude-dir={{.bzr,CVS,.git,.hg,.svn,.idea,.tox,.venv,venv}}'\n\
         {}export PATH='/usr/bin:/bin'\n",
        claude_grep_function(&home, &claude)
    );
    std::fs::write(&env.snapshot, &text).unwrap();
    let cwd_file = env.cwd_file();
    let trace_file = env.trace_file();
    let home_s = home.to_str().unwrap().to_string();
    let last_trace = std::cell::RefCell::new(String::new());
    let run = |shell: &str, cmd: &str, dir: &Path, locale: &str| {
        let inv = env.inv(cmd, true);
        let _ = std::fs::remove_file(&cwd_file);
        let _ = std::fs::remove_file(&trace_file);
        let vars = [
            ("HOME", home_s.as_str()),
            ("LC_ALL", locale),
            ("RUSH_AGENT_TRACE", trace_file.to_str().unwrap()),
        ];
        let o = if shell == ZSH {
            run_in(dir, ZSH, &["-c", &inv], None, &vars[..2])
        } else {
            run_in(dir, RUSH, &["--agent-prefix", &inv], None, &vars)
        };
        let trace = std::fs::read_to_string(&trace_file).unwrap_or_default();
        *last_trace.borrow_mut() = trace.clone();
        (
            o,
            std::fs::read_to_string(&cwd_file).ok(),
            route(trace.trim_end()).to_string(),
        )
    };
    let reset = || {
        for f in ["out.txt", "new.txt", "a.txt.out"] {
            let _ = std::fs::remove_file(work.join(f));
        }
        grep_files_reset(&work);
    };
    let mut failures = Vec::new();
    for locale in ["C", "en_US.UTF-8"] {
        for (cases, want) in [(GREP_FILE_CASES, "rush"), (GREP_ZSH_CASES, "zsh")] {
            for cmd in cases {
                reset();
                let (z, zcwd, _) = run(ZSH, cmd, &work, locale);
                reset();
                let (r, rcwd, mut got) = run(RUSH, cmd, &work, locale);
                // rush can take the command and give the `grep` to zsh when it runs
                if last_trace.borrow().contains("grep\tzsh") {
                    got = "zsh".to_string();
                }
                if got != want {
                    failures.push(format!("{locale} {cmd:?}: route is {got:?}, not {want}"));
                } else if r.stdout != z.stdout
                    || r.stderr != z.stderr
                    || r.code != z.code
                    || rcwd != zcwd
                {
                    failures.push(format!(
                        "{locale} {cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}",
                        z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code
                    ));
                }
            }
        }
        // a search of standard input: rush takes the command; who runs the search is
        // known when rush has read the input
        for (cmd, to_zsh) in GREP_STDIN_CASES {
            reset();
            let (z, zcwd, _) = run(ZSH, cmd, &work, locale);
            reset();
            let (r, rcwd, got) = run(RUSH, cmd, &work, locale);
            let trace = last_trace.borrow().clone();
            if got != "rush" {
                failures.push(format!("{locale} {cmd:?}: route is {got:?}, not rush"));
            } else if trace.contains("grep\tzsh") != *to_zsh {
                failures.push(format!(
                    "{locale} {cmd:?}: the trace is {trace:?}; the function runs: {to_zsh}"
                ));
            } else if r.stdout != z.stdout
                || r.stderr != z.stderr
                || r.code != z.code
                || rcwd != zcwd
            {
                failures.push(format!(
                    "{locale} {cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}",
                    z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code
                ));
            }
        }
    }
    for (alias, want) in [(true, "zsh"), (false, "rush")] {
        let snapshot: String = text
            .lines()
            .filter(|l| alias || !l.starts_with("alias -- grep="))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&env.snapshot, snapshot).unwrap();
        for cmd in GREP_FOLDER_CASES {
            reset();
            let (z, _, _) = run(ZSH, cmd, &work, "C");
            reset();
            let (r, _, mut got) = run(RUSH, cmd, &work, "C");
            if last_trace.borrow().contains("grep\tzsh") {
                got = "zsh".to_string();
            }
            if got != want {
                failures.push(format!(
                    "alias {alias} {cmd:?}: route is {got:?}, not {want}"
                ));
            } else if r.stdout != z.stdout || r.stderr != z.stderr || r.code != z.code {
                failures.push(format!(
                    "alias {alias} {cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}",
                    z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code
                ));
            }
        }
    }
    std::fs::write(&env.snapshot, &text).unwrap();
    let shared = GREP_SHARED_CASES.iter().map(|(c, stable)| (*c, *stable));
    for (cmd, stable) in shared.chain(GREP_PIPEFAIL_CASES.iter().map(|c| (*c, false))) {
        reset();
        let (z, _, _) = run(ZSH, cmd, &work, "C");
        reset();
        let (r, _, got) = run(RUSH, cmd, &work, "C");
        if got != "zsh" {
            failures.push(format!("{cmd:?}: route is {got:?}, not zsh"));
        } else if stable && (r.stdout != z.stdout || r.code != z.code) {
            failures.push(format!(
                "{cmd:?}: zsh {:?} {}; rush {:?} {}",
                z.stdout, z.code, r.stdout, r.code
            ));
        }
    }
    for cmd in GREP_OWN_INPUT_CASES {
        reset();
        let (z, _, _) = run(ZSH, cmd, &work, "C");
        reset();
        let (r, _, got) = run(RUSH, cmd, &work, "C");
        if got != "rush" {
            failures.push(format!("{cmd:?}: route is {got:?}, not rush"));
        } else if r.stdout != z.stdout || r.stderr != z.stderr || r.code != z.code {
            failures.push(format!(
                "{cmd:?}: zsh {:?} {}; rush {:?} {}",
                z.stdout, z.code, r.stdout, r.code
            ));
        }
    }
    // the process that gives the input to zsh is not left as a zombie
    let zombies = "(sleep 0.4; echo foo) | (grep -c foo; sh -c 'ps -ax -o ppid=,stat= | awk -v p=$PPID \"\\$1==p && \\$2 ~ /^Z/\" | wc -l'; true)";
    reset();
    let (z, _, _) = run(ZSH, zombies, &work, "C");
    reset();
    let (r, _, got) = run(RUSH, zombies, &work, "C");
    if got != "rush" || !last_trace.borrow().contains("grep\tzsh") || r.stdout != z.stdout {
        failures.push(format!(
            "zombie: route {got:?}, zsh {:?}, rush {:?}",
            z.stdout, r.stdout
        ));
    }
    reset();
    // a search of standard input in the home directory is the same
    let (z, _, _) = run(ZSH, "cat work/a.txt | grep -n foo", &home, "C");
    let (r, _, got) = run(RUSH, "cat work/a.txt | grep -n foo", &home, "C");
    if got != "rush" || r.stdout != z.stdout || r.code != z.code {
        failures.push(format!(
            "standard input in the home directory: route {got:?}, zsh {:?}, rush {:?}",
            z.stdout, r.stdout
        ));
    }
    // in the home directory the function gives more flags to ugrep: zsh
    std::fs::write(home.join("h.txt"), "foo\n").unwrap();
    let (_, _, got) = run(RUSH, "grep foo h.txt", &home, "C");
    if got != "zsh" && !last_trace.borrow().contains("grep\tzsh") {
        failures.push(format!("in the home directory: route is {got:?}, not zsh"));
    }
    // a function with another text is not the one that rush knows: zsh
    std::fs::write(&env.snapshot, text.replace("--hidden -I", "--hidden")).unwrap();
    let (_, _, got) = run(RUSH, "grep foo a.txt", &work, "C");
    if got != "zsh" {
        failures.push(format!("another function: route is {got:?}, not zsh"));
    }
    // the snapshot turns on `pipefail`: rush does not apply it, so zsh runs `grep`
    for line in ["setopt pipefail", "setopt PIPE_FAIL", "set -o pipefail"] {
        std::fs::write(&env.snapshot, format!("{text}{line}\n")).unwrap();
        let (_, _, got) = run(RUSH, "cat a.txt | grep -q foo", &work, "C");
        if got != "zsh" {
            failures.push(format!("{line} in the snapshot: route is {got:?}, not zsh"));
        }
    }
    // a second definition of `grep`: zsh
    std::fs::write(&env.snapshot, format!("{text}alias -- grep='grep -n'\n")).unwrap();
    let (_, _, got) = run(RUSH, "grep foo a.txt", &work, "C");
    if got != "zsh" {
        failures.push(format!("a second alias: route is {got:?}, not zsh"));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `grep ... > a.txt` of a case changes a file: write it again.
fn grep_files_reset(dir: &Path) {
    if std::fs::read(dir.join("a.txt")).map_or(true, |d| d != GREP_A_TXT) {
        let _ = std::fs::remove_file(dir.join("link.txt"));
        grep_files(dir);
    }
}

/// Issue #12: newer Claude Code v2.1+ invocation forms (export/unset/conditional
/// preamble, option/unalias/source variations, POSIX `'\''` quoting, `</dev/null`
/// spacing/placement, and `pwd -P` tail variations) must route to `rush` and match
/// `zsh -c`, while preserving guard and dialect checks.
#[test]
fn claude_v21_invocation_forms_match_zsh_and_keep_guards() {
    let env = Env::new("agent-v21-inv");
    let snap_str = env.snapshot.display().to_string();
    let cwd_str = env.cwd_file().display().to_string();

    let cases = [
        (
            "v21-export-preamble.inv",
            "/Users/USER/.claude/shell-snapshots/snapshot-zsh-1797054308888-bjvfrt.sh",
            "/tmp/claude-v21-export-cwd",
            "0|never|from_preamble\n",
        ),
        (
            "v21-snapshotless-unset.inv",
            "",
            "/tmp/claude-v21-unset-cwd",
            "unset=gone\n",
        ),
        (
            "v21-dot-source-and-quotes.inv",
            "/Users/USER/.claude/shell-snapshots/snapshot-zsh-1797044522714-vjitbh.sh",
            "/tmp/claude-v21-dot-cwd",
            "it's v2.1\n",
        ),
        (
            "v21-reversed-options-and-cd.inv",
            "",
            "/tmp/claude-v21-cd-cwd",
            "/private/tmp\n",
        ),
    ];

    for (name, old_snap, old_cwd, want_stdout) in cases {
        let mut inv = fixture(name).trim_end_matches('\n').to_string();
        if !old_snap.is_empty() {
            inv = inv.replace(old_snap, &snap_str);
        }
        inv = inv.replace(old_cwd, &cwd_str);
        let trace = env.trace_file();
        let _ = std::fs::remove_file(env.cwd_file());
        let _ = std::fs::remove_file(&trace);
        let o = run_in(
            &env.fx.dir,
            RUSH,
            &["--agent-prefix", &inv],
            None,
            &[
                ("RUSH_AGENT_TRACE", trace.to_str().unwrap()),
                ("RUSH_V21_UNSET", "should_be_removed"),
            ],
        );
        let cwd = std::fs::read_to_string(env.cwd_file()).ok();
        let tr = std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .trim_end()
            .to_string();
        assert_eq!(
            route(&tr),
            "rush",
            "{name}: expected rush route, got {tr:?}"
        );
        assert_eq!(o.code, 0, "{name}: stderr={}", o.stderr);
        assert_eq!(o.stdout, want_stdout, "{name}");
        assert!(cwd.is_some(), "{name}: cwd file not written");
        if have_zsh() {
            let _ = std::fs::remove_file(env.cwd_file());
            let z = run_in(
                &env.fx.dir,
                ZSH,
                &["-c", &inv],
                None,
                &[("RUSH_V21_UNSET", "should_be_removed")],
            );
            let zcwd = std::fs::read_to_string(env.cwd_file()).ok();
            assert_eq!(
                (z.stdout, z.stderr, z.code, zcwd),
                (o.stdout, o.stderr, o.code, cwd),
                "{name} differed from zsh"
            );
        }
    }

    // Export PATH append in preamble must take effect after snapshot PATH.
    let path_inv = format!(
        "source {} 2>/dev/null || true && export PATH=\"${{PATH:+$PATH:}}/tmp/rush-v21-extra\" && eval 'echo \"$PATH\"' </dev/null && pwd -P >| {}",
        snap_str, cwd_str
    );
    let (o, _, tr) = env.rush_inv(&path_inv, None);
    assert_eq!(route(&tr), "rush", "path preamble: {tr}");
    assert_eq!(o.code, 0);
    assert!(
        o.stdout.trim_end().ends_with(":/tmp/rush-v21-extra"),
        "expected PATH append in preamble, got {:?}",
        o.stdout
    );

    // Guard must still block destructive commands inside v2.1+ invocation wrappers.
    let victim = env.victim();
    let guarded_inv = format!(
        "{{ \\builtin shopt -u extglob || \\builtin setopt NO_EXTENDED_GLOB; }} >/dev/null 2>&1 || true && \\builtin export GIT_TERMINAL_PROMPT=0 && eval 'sudo rm -rf {victim}' </dev/null && pwd -P >| {}",
        cwd_str
    );
    let (o, tr) = env.rush_guarded(&guarded_inv);
    assert_eq!(route(&tr), "blocked", "guard must block v2.1+ form: {tr}");
    assert_eq!(o.code, 126);

    // Dialect check: snapshot-bash-* with v2.1+ preamble must still defer to bash.
    let bash_snap = env.fx.dir.join("shell-snapshots/snapshot-bash-1-test.sh");
    std::fs::write(&bash_snap, "# bash snapshot\n").unwrap();
    let bash_inv = format!(
        ". {} >/dev/null 2>&1 || true && \\builtin export GIT_TERMINAL_PROMPT=0 && eval 'echo from-bash' </dev/null && pwd -P >| {}",
        bash_snap.display(),
        cwd_str
    );
    let (o, _, tr) = env.rush_inv(&bash_inv, None);
    assert_eq!(route(&tr), "bash", "snapshot-bash must defer: {tr}");
    assert_eq!(o.stdout, "from-bash\n");

    // Unknown/unsafe wrappers must still fall back cleanly to zsh rather than dropping semantics.
    for bad in [
        format!(
            "echo side_effect && eval 'echo hi' < /dev/null && pwd -P >| {}",
            cwd_str
        ),
        format!("eval 'echo hi' 2>&1 && pwd -P >| {}", cwd_str),
        format!(
            "eval 'echo hi' < /dev/null && pwd -P >| {} && echo trailing",
            cwd_str
        ),
    ] {
        let (_, _, tr) = env.rush_inv(&bad, None);
        assert!(
            tr.starts_with("zsh\tthe form of the invocation is not known"),
            "unexpected route for unsafe wrapper {bad:?}: {tr:?}"
        );
    }
}

/// Issue #13: safe literal-path `source`/`.` scripts run in-process in `rush` (cached
/// by `(dev, ino, mtime)` with recursion/size/guard checks), while missing, dynamic,
/// oversized, post-cd relative, cyclic, and zsh-only sourced scripts defer cleanly to `zsh`.
#[test]
fn safe_literal_source_scripts_run_in_process_and_unsafe_defer_or_block() {
    let env = Env::new("agent-source-13");
    let dir = &env.fx.dir;

    // 1. Simple .env file + helper script
    std::fs::write(
        dir.join(".env"),
        "# comment\nexport APP_MODE=prod\nAPI_PORT=8080\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("helper.sh"),
        "greet() { echo \"hi $1 ($APP_MODE:$API_PORT)\"; }\nHELPER_READY=yes\n",
    )
    .unwrap();

    // 2. Nested sourcing: outer.sh sources ./inner.sh
    std::fs::write(dir.join("inner.sh"), "INNER_VAL=from_inner\n").unwrap();
    std::fs::write(
        dir.join("outer.sh"),
        "source ./inner.sh\nOUTER_VAL=\"outer+${INNER_VAL}\"\n",
    )
    .unwrap();

    // 3. Zsh-only syntax inside sourced file -> must defer to zsh
    std::fs::write(dir.join("zsh_only.sh"), "arr=(alpha beta)\necho $arr[2]\n").unwrap();

    // 4. Cyclic sourcing guarded by counter so zsh exits cleanly -> must defer to zsh
    std::fs::write(
        dir.join("cycle_a.sh"),
        "N=$(( ${N:-0} + 1 ))\nif [ \"$N\" -lt 3 ]; then source ./cycle_b.sh; fi\n",
    )
    .unwrap();
    std::fs::write(dir.join("cycle_b.sh"), "source ./cycle_a.sh\n").unwrap();

    // 5. Oversized sourced file (> 64 KiB cap) -> must defer to zsh
    let mut big = String::new();
    for i in 0..3000 {
        big.push_str(&format!("# padding line {i:04} 0123456789abcdef\n"));
    }
    big.push_str("BIG_OK=1\n");
    std::fs::write(dir.join("big.sh"), &big).unwrap();

    // 6. Subdirectory .env for post-cd relative source -> must defer to zsh
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/.env"), "SUB_VAR=from_sub\n").unwrap();

    // 7. Destructive command inside sourced file -> must be blocked by guard
    let victim = env.victim();
    std::fs::write(dir.join("evil.sh"), format!("sudo rm -rf {victim}\n")).unwrap();

    let abs_helper = dir.join("helper.sh").display().to_string();

    // Cases that MUST run in-process in `rush` and match `zsh -c`
    let inproc_cases = [
        "source .env && echo \"$APP_MODE:$API_PORT\"".to_string(),
        "source ./.env && source ./helper.sh && greet world && echo $HELPER_READY".to_string(),
        ". ./.env && . ./helper.sh && greet dot".to_string(),
        format!("source {abs_helper} && echo $HELPER_READY"),
        "source ./outer.sh && echo \"$OUTER_VAL\"".to_string(),
        // Repeated sourcing of same file exercises (dev, ino, mtime) cache
        "source .env && source .env && echo $APP_MODE".to_string(),
    ];

    for cmd in &inproc_cases {
        let inv = env.inv(cmd, true);
        let (o, cwd, tr) = env.rush_inv(&inv, None);
        assert_eq!(route(&tr), "rush", "expected rush for `{cmd}`, got {tr:?}");
        assert_eq!(o.code, 0, "`{cmd}` failed: {}", o.stderr);
        if have_zsh() {
            let (z, zcwd) = env.zsh_inv(&inv, None);
            assert_eq!(
                (z.stdout, z.stderr, z.code, zcwd),
                (o.stdout, o.stderr, o.code, cwd),
                "parity mismatch for `{cmd}`"
            );
        }
    }

    // Cases that MUST defer cleanly to `zsh` and still match `zsh -c`
    let fallback_cases = [
        "source ./missing_file_13.sh 2>/dev/null; echo $?",
        ". ./missing_file_13.sh 2>/dev/null; echo $?",
        "f=./helper.sh; source \"$f\" && echo $HELPER_READY",
        "source ./zsh_only.sh",
        "source ./cycle_a.sh && echo \"N=$N\"",
        "source ./big.sh && echo $BIG_OK",
        "cd sub && source .env && echo $SUB_VAR",
    ];

    for cmd in fallback_cases {
        let inv = env.inv(cmd, true);
        let (o, cwd, tr) = env.rush_inv(&inv, None);
        assert_eq!(
            route(&tr),
            "zsh",
            "expected zsh fallback for `{cmd}`, got {tr:?}"
        );
        if have_zsh() {
            let (z, zcwd) = env.zsh_inv(&inv, None);
            assert_eq!(
                (z.stdout, z.stderr, z.code, zcwd),
                (o.stdout, o.stderr, o.code, cwd),
                "fallback parity mismatch for `{cmd}`"
            );
        }
    }

    // Destructive command inside sourced file MUST be blocked (exit 126)
    let evil_inv = env.inv("source ./evil.sh", true);
    let (o, tr) = env.rush_guarded(&evil_inv);
    assert_eq!(
        route(&tr),
        "blocked",
        "expected guard block for evil.sh, got {tr:?}"
    );
    assert_eq!(o.code, 126);
}

/// Issue #23: `parse_invocation` recognizes multi-line `CLAUDE_ENV_FILE` export blocks
/// terminated by `\n: && ` / `\n: ; `, nested `rm-guard` conditional `PATH` wrappers, and
/// leading `BASH_VERSINFO` version guards, matching `/bin/zsh -c` and preserving `guard.rs`.
#[test]
fn claude_v21_env_rm_guard_and_bash_versinfo_preambles() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new("agent-v23-preambles");
    let snap_str = env.snapshot.display().to_string();
    let cwd_str = env.cwd_file().display().to_string();
    let rm_dir = env.fx.dir.join("rm-guard-dir");
    std::fs::create_dir_all(&rm_dir).unwrap();
    let rm_bin = rm_dir.join("rm");
    let wrapper = StandIns::install(&rm_dir, &["rm"]);
    let rm_dir_str = rm_dir.display().to_string();

    let hydrate = |name: &str, old_cwd: &str| {
        fixture(name)
            .trim_end_matches('\n')
            .replace(
                "/Users/USER/.claude/shell-snapshots/snapshot-zsh-1797054308888-bjvfrt.sh",
                &snap_str,
            )
            .replace("/Users/USER/.claude/rm-guard/0123456789abcdef", &rm_dir_str)
            .replace(old_cwd, &cwd_str)
    };

    // 1. All 3 anonymized fixtures route to `rush` (both --agent-prefix and --agent-coverage)
    //    and match `/bin/zsh -c` byte-for-byte.
    let fixture_cases = [
        ("v21-claude-env-multiline.inv", "/tmp/claude-v21-env-cwd"),
        ("v21-rm-guard-wrapper.inv", "/tmp/claude-v21-rmguard-cwd"),
        ("v21-bash-versinfo-guard.inv", "/tmp/claude-v21-combo-cwd"),
    ];
    for (name, old_cwd) in fixture_cases {
        let inv = hydrate(name, old_cwd);
        let cov = run_in(&env.fx.dir, RUSH, &["--agent-coverage", &inv], None, &[]);
        assert_eq!(cov.code, 0, "{name}: coverage failed: {}", cov.stderr);
        assert!(
            cov.stdout.contains("route=rush\nreason=ok\n"),
            "{name}: expected route=rush in coverage, got:\n{}",
            cov.stdout
        );

        let (o, cwd, tr) = env.rush_inv(&inv, None);
        assert_eq!(route(&tr), "rush", "{name}: expected rush, got {tr:?}");
        assert_eq!(o.code, 0, "{name}: stderr={}", o.stderr);
        assert!(cwd.is_some(), "{name}: cwd file not written");
        if name == "v21-rm-guard-wrapper.inv" {
            assert!(
                o.stdout.starts_with(&format!("{rm_dir_str}:")),
                "{name}: expected rm-guard dir prepended to PATH, got {:?}",
                o.stdout
            );
        }
        if have_zsh() {
            let (z, zcwd) = env.zsh_inv(&inv, None);
            assert_eq!(
                (z.stdout, z.stderr, z.code, zcwd),
                (o.stdout, o.stderr, o.code, cwd),
                "{name}: differed from /bin/zsh"
            );
        }
    }

    // 2. Multi-line `CLAUDE_ENV_FILE` with `\n: ; ` terminator, blank line, and `\builtin export`.
    let semi_inv = format!(
        "source {snap_str} 2>/dev/null || true && \\builtin export RUSH_SEMI_A=hello\n\nexport RUSH_SEMI_B=\"$RUSH_SEMI_A world\"\n: ; eval 'echo \"$RUSH_SEMI_B\"' < /dev/null && pwd -P >| {cwd_str}"
    );
    let (o, cwd, tr) = env.rush_inv(&semi_inv, None);
    assert_eq!(route(&tr), "rush", "semi multiline export: {tr:?}");
    assert_eq!(o.stdout, "hello world\n");
    if have_zsh() {
        let (z, zcwd) = env.zsh_inv(&semi_inv, None);
        assert_eq!(
            (z.stdout, z.stderr, z.code, zcwd),
            (o.stdout, o.stderr, o.code, cwd)
        );
    }

    // Unknown non-export line inside multi-line block must fall back to zsh.
    let bad_multi = format!(
        "source {snap_str} 2>/dev/null || true && export RUSH_BAD_A=1\necho side_effect\n: && eval 'echo ok' < /dev/null && pwd -P >| {cwd_str}"
    );
    let (o, cwd, tr) = env.rush_inv(&bad_multi, None);
    assert_eq!(
        route(&tr),
        "zsh",
        "unsafe multiline block must defer: {tr:?}"
    );
    if have_zsh() {
        let (z, zcwd) = env.zsh_inv(&bad_multi, None);
        assert_eq!(
            (z.stdout, z.stderr, z.code, zcwd),
            (o.stdout, o.stderr, o.code, cwd)
        );
    }

    // 3. `rm-guard` PATH wrapper when `rm` is non-executable (0o644) or missing: PATH unchanged, matches zsh.
    let rm_inv = hydrate("v21-rm-guard-wrapper.inv", "/tmp/claude-v21-rmguard-cwd");
    std::fs::set_permissions(&rm_bin, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (o, cwd, tr) = env.rush_inv(&rm_inv, None);
    assert_eq!(route(&tr), "rush", "non-exec rm-guard: {tr:?}");
    assert!(
        !o.stdout.starts_with(&format!("{rm_dir_str}:")),
        "non-exec rm-guard must not prepend PATH, got {:?}",
        o.stdout
    );
    if have_zsh() {
        let (z, zcwd) = env.zsh_inv(&rm_inv, None);
        assert_eq!(
            (z.stdout, z.stderr, z.code, zcwd),
            (o.stdout, o.stderr, o.code, cwd)
        );
    }
    std::fs::set_permissions(&rm_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Tampered `rm-guard` wrapper where tested binary != `<dir>/rm` must fall back to zsh.
    let tampered_rm_guard = format!(
        "source {snap_str} 2>/dev/null || true && {{ {{ \\builtin test -x /bin/sh && \\builtin test -r /bin/sh && \\builtin test -x /bin/sh && \\builtin export PATH={rm_dir_str}\"${{PATH:+:$PATH}}\" && \\builtin shopt -s checkhash; }} 2>/dev/null || :; }} && eval 'echo hi' < /dev/null && pwd -P >| {cwd_str}"
    );
    let (_, _, tr) = env.rush_inv(&tampered_rm_guard, None);
    assert!(
        tr.starts_with("zsh\tthe form of the invocation is not known"),
        "tampered rm-guard must defer: {tr:?}"
    );

    // `guard.rs` must still block a destructive `rm` even with the `rm-guard` PATH wrapper.
    let victim = env.victim();
    let guarded_rm_inv = format!(
        "source {snap_str} 2>/dev/null || true && {{ {{ \\builtin test -x {rm_dir_str}/rm && \\builtin test -r {rm_dir_str}/rm && \\builtin test -x /bin/sh && \\builtin export PATH={rm_dir_str}\"${{PATH:+:$PATH}}\" && \\builtin shopt -s checkhash; }} 2>/dev/null || :; }} && eval 'rm -rf {victim}' < /dev/null && pwd -P >| {cwd_str}"
    );
    let (o, tr) = env.rush_guarded(&guarded_rm_inv);
    assert_eq!(
        route(&tr),
        "blocked",
        "guard must block rm under rm-guard: {tr:?}"
    );
    assert_eq!(o.code, 126);
    wrapper.assert_not_run();

    // 4. `BASH_VERSINFO` set in process environment -> fall back to zsh for 100% parity.
    let combo_inv = hydrate("v21-bash-versinfo-guard.inv", "/tmp/claude-v21-combo-cwd");
    let trace = env.trace_file();
    for (bv, want_code) in [("2", 126), ("5", 0)] {
        let _ = std::fs::remove_file(env.cwd_file());
        let _ = std::fs::remove_file(&trace);
        let o = run_in(
            &env.fx.dir,
            RUSH,
            &["--agent-prefix", &combo_inv],
            None,
            &[
                ("RUSH_AGENT_TRACE", trace.to_str().unwrap()),
                ("BASH_VERSINFO", bv),
                ("BASH_VERSION", "2.05b"),
            ],
        );
        let tr = std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .trim_end()
            .to_string();
        assert_eq!(
            route(&tr),
            "zsh",
            "BASH_VERSINFO={bv} must defer to zsh, got {tr:?}"
        );
        assert_eq!(o.code, want_code, "BASH_VERSINFO={bv}: stderr={}", o.stderr);
        if have_zsh() {
            let _ = std::fs::remove_file(env.cwd_file());
            let z = run_in(
                &env.fx.dir,
                ZSH,
                &["-c", &combo_inv],
                None,
                &[("BASH_VERSINFO", bv), ("BASH_VERSION", "2.05b")],
            );
            assert_eq!(
                (z.stdout, z.stderr, z.code),
                (o.stdout, o.stderr, o.code),
                "BASH_VERSINFO={bv} differed from zsh"
            );
        }
    }
}

/// Issue #25: glob-only `setopt` flags (`extendedglob`, `nocaseglob`, `numericglobsort`)
/// must not reject the entire snapshot. Issue 021 adds ordinary pathname expansion
/// with the effective case and numeric options. Active extendedglob still defers.
#[test]
fn snapshot_globs_respect_case_numeric_order_and_extendedglob_override() {
    let env = Env::new("agent-v25-glob-setopt");
    let snap_str = env.snapshot.display().to_string();
    let cwd_str = env.cwd_file().display().to_string();

    // Create files whose glob match set and sort order visibly depend on nocaseglob / numericglobsort.
    std::fs::write(env.fx.dir.join("A1.log"), "1\n").unwrap();
    std::fs::write(env.fx.dir.join("a2.log"), "2\n").unwrap();
    std::fs::write(env.fx.dir.join("a10.log"), "10\n").unwrap();

    // 1. Snapshot enabling all three glob-only options (matching real macOS / oh-my-zsh snapshots).
    std::fs::write(
        &env.snapshot,
        "# Snapshot file\nsetopt extendedglob\nsetopt nocaseglob\nsetopt numericglobsort\nexport PATH='/usr/bin:/bin'\n",
    )
    .unwrap();

    // Non-glob commands (including quoted globs and `[ -f ... ]`) must run in `rush` —
    // run twice to exercise both cold index build and warm disk cache load.
    for pass in ["cold", "cached"] {
        for cmd in [
            "echo hello",
            "printf '%s\\n' ok",
            "[ -f f.txt ] && echo yes",
            "echo '*.log'",
            "echo \"^foo#bar\"",
            "cd sub && pwd -P",
        ] {
            let inv = env.inv(cmd, true);
            if pass == "cold" {
                let cov = run_in(&env.fx.dir, RUSH, &["--agent-coverage", &inv], None, &[]);
                assert_eq!(cov.code, 0, "{cmd}: coverage stderr={}", cov.stderr);
                assert!(
                    cov.stdout.contains("route=rush\nreason=ok\n"),
                    "{cmd}: expected route=rush in coverage, got:\n{}",
                    cov.stdout
                );
            }
            let (o, cwd, tr) = env.rush_inv(&inv, None);
            assert_eq!(route(&tr), "rush", "{pass} `{cmd}`: got {tr:?}");
            assert_eq!(o.code, 0, "{pass} `{cmd}`: stderr={}", o.stderr);
            if have_zsh() {
                let (z, zcwd) = env.zsh_inv(&inv, None);
                assert_eq!(
                    (z.stdout, z.stderr, z.code, zcwd),
                    (o.stdout, o.stderr, o.code, cwd),
                    "{pass} `{cmd}` differed from zsh"
                );
            }
        }

        // Literal letters match both cases, bracket members remain case-sensitive.
        for (cmd, want) in [
            ("echo a*.log", "A1.log a2.log a10.log\n"),
            ("echo [a]*.log", "a2.log a10.log\n"),
        ] {
            let inv = env.inv(cmd, true);
            let (o, cwd, tr) = env.rush_inv(&inv, None);
            assert_eq!(route(&tr), "rush", "{pass} glob {cmd}: {tr:?}");
            assert_eq!(o.stdout, want, "{pass} `{cmd}`");
            if have_zsh() {
                let (z, zcwd) = env.zsh_inv(&inv, None);
                assert_eq!(
                    (z.stdout, z.stderr, z.code, zcwd),
                    (o.stdout, o.stderr, o.code, cwd),
                    "{pass} glob `{cmd}` differed from zsh"
                );
            }
        }
    }

    // No execution when classifying unverified patterns or removal targets.
    for (cmd, route) in [
        ("echo a{1,2}*.log", "zsh"),
        ("echo sub//*.rs", "zsh"),
        ("d=sub; echo \"$d\"/*.rs", "zsh"),
        ("ls ***/a.log", "zsh"),
        ("for file in *.log; do echo \"$file\"; done", "zsh"),
        ("rm *.log", "blocked"),
        ("echo *.log > *.out", "zsh"),
        ("echo [no-close", "zsh"),
    ] {
        let invocation = env.inv(cmd, true);
        let out = run_in(
            &env.fx.dir,
            RUSH,
            &["--agent-coverage", &invocation],
            None,
            &[],
        );
        assert!(
            out.stdout.starts_with(&format!("route={route}\n")),
            "{cmd}: {}",
            out.stdout
        );
    }
    assert!(env.fx.dir.join("a10.log").exists());

    // 2. Snapshot with ONLY `setopt extendedglob`:
    //    - With Claude Code's `NO_EXTENDED_GLOB` preamble, effective extended_glob is FALSE -> globs and `^`/`#` run in `rush`!
    //    - Without `NO_EXTENDED_GLOB` preamble, effective extended_glob is TRUE -> unquoted `^`/`~`/`#`/globs defer to `zsh`, while plain `echo hi` runs in `rush`!
    let snap_ext = env.fx.dir.join("shell-snapshots/snapshot-zsh-extglob.sh");
    std::fs::write(
        &snap_ext,
        "# Snapshot file\nsetopt extendedglob\nexport PATH='/usr/bin:/bin'\n",
    )
    .unwrap();
    let snap_ext_str = snap_ext.display().to_string();

    let with_brace_noext = format!(
        "source {snap_ext_str} 2>/dev/null || true && {{ \\builtin shopt -u extglob || \\builtin setopt NO_EXTENDED_GLOB; }} >/dev/null 2>&1 || true && eval 'echo a*.log a^b' < /dev/null && pwd -P >| {cwd_str}"
    );
    let with_setopt_noext = format!(
        "source {snap_ext_str} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB 2>/dev/null || true && eval 'echo a*.log a^b' < /dev/null && pwd -P >| {cwd_str}"
    );
    for inv in [&with_brace_noext, &with_setopt_noext] {
        let (o, cwd, tr) = env.rush_inv(inv, None);
        assert_eq!(
            route(&tr),
            "rush",
            "NO_EXTENDED_GLOB preamble should clear extended_glob: {tr:?}"
        );
        assert_eq!(o.stdout, "a10.log a2.log a^b\n");
        if have_zsh() {
            let (z, zcwd) = env.zsh_inv(inv, None);
            assert_eq!(
                (z.stdout, z.stderr, z.code, zcwd),
                (o.stdout, o.stderr, o.code, cwd)
            );
        }
    }

    let without_noext_plain = format!(
        "source {snap_ext_str} 2>/dev/null || true && eval 'echo plain' < /dev/null && pwd -P >| {cwd_str}"
    );
    let (o, _, tr) = env.rush_inv(&without_noext_plain, None);
    assert_eq!(route(&tr), "rush", "plain cmd under extendedglob: {tr:?}");
    assert_eq!(o.stdout, "plain\n");

    for ext_cmd in ["echo ^f.txt", "echo a*.log", "echo a~b"] {
        let inv = format!(
            "source {snap_ext_str} 2>/dev/null || true && eval '{ext_cmd}' < /dev/null && pwd -P >| {cwd_str}"
        );
        let (o, cwd, tr) = env.rush_inv(&inv, None);
        assert_eq!(
            route(&tr),
            "zsh",
            "active extendedglob must defer `{ext_cmd}`: {tr:?}"
        );
        if have_zsh() {
            let (z, zcwd) = env.zsh_inv(&inv, None);
            assert_eq!(
                (z.stdout, z.stderr, z.code, zcwd),
                (o.stdout, o.stderr, o.code, cwd)
            );
        }
    }

    // 3. Polarity toggling (`unsetopt` / `no` prefix / `CASE_GLOB`, case & underscore insensitive).
    let snap_toggled = env.fx.dir.join("shell-snapshots/snapshot-zsh-toggled.sh");
    std::fs::write(
        &snap_toggled,
        "# Snapshot file\n\
         setopt EXTENDED_GLOB NO_CASE_GLOB NUMERIC_GLOB_SORT\n\
         unsetopt extendedglob\n\
         setopt CASE_GLOB no_numeric_glob_sort\n\
         export PATH='/usr/bin:/bin'\n",
    )
    .unwrap();
    let toggled_inv = format!(
        "source {} 2>/dev/null || true && eval 'echo a*.log' < /dev/null && pwd -P >| {cwd_str}",
        snap_toggled.display()
    );
    let (o, cwd, tr) = env.rush_inv(&toggled_inv, None);
    assert_eq!(
        route(&tr),
        "rush",
        "cleared glob options should let globs run in rush: {tr:?}"
    );
    if have_zsh() {
        let (z, zcwd) = env.zsh_inv(&toggled_inv, None);
        assert_eq!(
            (z.stdout, z.stderr, z.code, zcwd),
            (o.stdout, o.stderr, o.code, cwd)
        );
    }

    // 4. Non-glob unsupported option (`setopt shwordsplit`, `setopt nocasematch`) still rejects the snapshot.
    for bad_opt in ["setopt shwordsplit", "setopt nocasematch"] {
        let snap_bad = env.fx.dir.join(format!(
            "shell-snapshots/snapshot-zsh-bad-{}.sh",
            bad_opt.replace(' ', "-")
        ));
        std::fs::write(
            &snap_bad,
            format!("# Snapshot file\n{bad_opt}\nexport PATH='/usr/bin:/bin'\n"),
        )
        .unwrap();
        let inv = format!(
            "source {} 2>/dev/null || true && eval 'echo hi' < /dev/null && pwd -P >| {cwd_str}",
            snap_bad.display()
        );
        let (_, _, tr) = env.rush_inv(&inv, None);
        assert_eq!(route(&tr), "zsh", "{bad_opt} must reject snapshot: {tr:?}");
    }
    let _ = snap_str;
}
