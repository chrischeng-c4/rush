//! Agent prefix mode: `rush --agent-prefix '<invocation>'` must give the same result as
//! `zsh -c '<invocation>'`, and it must give the invocation to zsh or sh when rush is not
//! sure that it reads the command as zsh does.

mod common;
use common::{run_in, Fixture, Out, RUSH};
use std::path::{Path, PathBuf};

const ZSH: &str = "/bin/zsh";
const FIXTURE_SNAPSHOT: &str = "/Users/USER/.claude/shell-snapshots/snapshot-zsh-1797044522714-vjitbh.sh";

fn have_zsh() -> bool {
    Path::new(ZSH).exists()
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
        std::fs::write(bin.join("hello-tool"), "#!/bin/sh\necho hello from the tool\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("hello-tool"), std::fs::Permissions::from_mode(0o755)).unwrap();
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
        let o = run_in(&self.fx.dir, RUSH, &["--agent-prefix", inv], stdin, &[("RUSH_AGENT_TRACE", trace.to_str().unwrap())]);
        let cwd = std::fs::read_to_string(self.cwd_file()).ok();
        (o, cwd, std::fs::read_to_string(&trace).unwrap_or_default().trim_end().to_string())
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
    ("[[ -f f.txt ]] && echo yes", ""),
    ("echo {a,b}.txt", "brace"),
    ("echo f{1..3}", "brace"),
    ("echo **/*.rs", "recursive"),
    ("which cat", "command of zsh"),
    ("command -v ll", "not the same in zsh"),
    ("command -V cat", "not the same in zsh"),
    ("print -l a b", "command of zsh"),
    ("typeset -i n=3; echo $n", "command of zsh"),
    ("eval 'echo nested'", "command of zsh"),
    ("source ./nofile", "command of zsh"),
    ("echo hi | read v; echo \"v=$v\"", "last command of a pipeline"),
    ("echo hi | while read l; do echo \"got $l\"; done", "last command of a pipeline"),
    ("cmd=echo; $cmd hi", "not literal"),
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
        } else if r.stdout != z.stdout || r.code != z.code || rcwd != zcwd || r.stderr.is_empty() != z.stderr.is_empty() {
            failures.push(format!(
                "{cmd:?}\n  zsh : {:?} {:?} {} cwd {:?}\n  rush: {:?} {:?} {} cwd {:?}",
                z.stdout, z.stderr, z.code, zcwd, r.stdout, r.stderr, r.code, rcwd
            ));
        }
    }
    assert!(failures.is_empty(), "{} of {} differ:\n{}", failures.len(), RUSH_CASES.len(), failures.join("\n"));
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
            failures.push(format!("{cmd:?}: trace is {trace:?}; expected zsh and {why:?}"));
        } else if r.stdout != z.stdout || r.stderr != z.stderr || r.code != z.code || rcwd != zcwd {
            failures.push(format!("{cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}", z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code));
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
    assert_eq!(cwd.as_deref(), Some(format!("{}/sub/deep\n", real.display()).as_str()));

    // the file is written again, not appended to
    std::fs::write(env.cwd_file(), "old content that is longer than the new content, old content\n").unwrap();
    let inv = env.inv("true", true);
    let trace = env.trace_file();
    let o = run_in(&env.fx.dir, RUSH, &["--agent-prefix", &inv], None, &[("RUSH_AGENT_TRACE", trace.to_str().unwrap())]);
    assert_eq!(o.code, 0);
    assert_eq!(std::fs::read_to_string(env.cwd_file()).unwrap(), format!("{}\n", real.display()));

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
    assert_eq!(o.stdout, format!("hello from the tool\n{}/snapbin:/usr/bin:/bin\n", env.fx.dir.display()));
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

    std::fs::write(&env.snapshot, snapshot_text(&env.fx.dir.join("snapbin"), "alias -- newname='echo from-alias'\n")).unwrap();
    let (o, _, trace) = env.rush("newname; echo status=$?");
    assert_eq!(route(&trace), "zsh", "{trace}");
    if have_zsh() {
        assert_eq!(o.stdout, "from-alias\nstatus=0\n");
    }

    // a snapshot that sets more than PATH: rush cannot apply it
    std::fs::write(&env.snapshot, snapshot_text(&env.fx.dir.join("snapbin"), "export OTHER='value'\n")).unwrap();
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
    for inv in ["echo plain; echo $0", "if [ -f f.txt ]; then cat g.txt; else cat >/dev/null 2>&1 || :; fi", "exit 4", "cat"] {
        let (r, _, trace) = env.rush_inv(inv, Some("input\n"));
        let s = run_in(&env.fx.dir, "/bin/sh", &["-c", inv], Some("input\n"), &[]);
        assert_eq!(route(&trace), "sh", "{inv}");
        assert_eq!((r.stdout, r.stderr, r.code), (s.stdout, s.stderr, s.code), "{inv}");
    }
}

#[test]
fn started_by_the_name_rush_agent() {
    let env = Env::new("agent-name");
    let link = env.fx.dir.join("rush-agent");
    std::os::unix::fs::symlink(RUSH, &link).unwrap();
    let trace = env.trace_file();
    let o = run_in(&env.fx.dir, link.to_str().unwrap(), &[&env.inv("echo by name", true)], None, &[("RUSH_AGENT_TRACE", trace.to_str().unwrap())]);
    assert_eq!(o.stdout, "by name\n");
    assert_eq!(std::fs::read_to_string(&trace).unwrap(), "rush\t\n");
    // the number of arguments must be one
    let o = run_in(&env.fx.dir, link.to_str().unwrap(), &[], None, &[]);
    assert_eq!(o.code, 2);
    let o = run_in(&env.fx.dir, RUSH, &["--agent-prefix", "a", "b"], None, &[]);
    assert_eq!(o.code, 2);
}

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_invocations").join(name);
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
        ("bash-heredoc.inv", "       2\n/tmp\n", Some("/private/tmp\n")),
        ("bash-background.inv", "bg-done\n", None),
    ];
    let here = format!("{}\n", std::fs::canonicalize(&env.fx.dir).unwrap().display());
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
    let (_, _, trace) = env.rush_inv(&fixture("bash-quotes.inv").replace("/tmp/work", work.to_str().unwrap()), None);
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
        let inv = format!("source {}{}{}", env.snapshot.display(), &text[snap_end..cwd_at], env.cwd_file().display());
        let (o, cwd, trace) = env.rush_inv(&inv, None);
        assert_eq!(route(&trace), "rush", "{name}: {trace}");
        assert_eq!((o.stdout.as_str(), o.code), (stdout, 0), "{name}: {}", o.stderr);
        if have_zsh() {
            let (z, zcwd) = env.zsh_inv(&inv, None);
            assert_eq!((z.stdout, z.code, zcwd), (o.stdout, o.code, cwd), "{name}");
        }
    }
}

#[test]
fn recorded_hook_and_mcp_invocations_go_to_sh() {
    let env = Env::new("agent-hooks");
    for name in ["hook-status.inv", "hook-args.inv", "hook-compound.inv", "mcp-server.inv"] {
        let inv = fixture(name);
        let (r, _, trace) = env.rush_inv(&inv, Some("{}\n"));
        let s = run_in(&env.fx.dir, "/bin/sh", &["-c", &inv], Some("{}\n"), &[]);
        assert_eq!(route(&trace), "sh", "{name}");
        assert_eq!((r.stdout, r.stderr, r.code), (s.stdout, s.stderr, s.code), "{name}");
    }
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
            failures.push(format!("{cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}", z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code));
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
            failures.push(format!("{cmd:?}: zsh {:?} {:?} {}; rush {:?} {:?} {}", z.stdout, z.stderr, z.code, r.stdout, r.stderr, r.code));
        }
    }
    // `--exclude-dir` does have an effect in the search of directories: the reason for the rule
    let (z, _) = env.zsh_inv(&env.inv("grep -r foo sub", true), None);
    assert_eq!(z.stdout, "sub/r.txt:foo in sub\n");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
