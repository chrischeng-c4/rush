//! The guard of agent prefix mode. The cases come from cap's `tests/agent_guard_hook.rs`
//! and from the tests in `cap/src/agent_guard.rs`.
//!
//! No command of these tests can destroy anything: PATH has only programs of this test,
//! and each of them writes its name and arguments to a log and does nothing more.

mod common;
use common::{run_in, Fixture, Out, RUSH};
use std::path::PathBuf;

const STUBS: &[&str] = &[
    "rm",
    "rmdir",
    "unlink",
    "sudo",
    "doas",
    "dd",
    "diskutil",
    "mkfs.ext4",
    "git",
    "find",
    "xargs",
    "sh",
    "bash",
    "env",
    "nice",
    "nohup",
    "timeout",
    "rg",
    "grep",
    "head",
    "wc",
    "ls",
    "cat",
    "uniq",
    "sort",
    "true",
];

struct Env {
    fx: Fixture,
    snapshot: PathBuf,
    /// A directory below the Git root `repo`.
    nested: PathBuf,
}

impl Env {
    fn new(name: &str) -> Env {
        let fx = Fixture::new(name);
        let bin = fx.dir.join("stubs");
        std::fs::create_dir_all(&bin).unwrap();
        for s in STUBS {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(
                bin.join(s),
                "#!/bin/sh\necho \"RAN ${0##*/} $*\" >> \"$GUARD_LOG\"\n",
            )
            .unwrap();
            std::fs::set_permissions(bin.join(s), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let nested = fx.dir.join("repo/nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(fx.dir.join("repo/.git")).unwrap();
        std::fs::create_dir_all(fx.dir.join("home")).unwrap();
        std::fs::write(nested.join("victim"), "keep").unwrap();
        std::fs::write(fx.dir.join("outside"), "keep").unwrap();
        let dir = fx.dir.join("shell-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        let snapshot = dir.join("snapshot-zsh-1-guard.sh");
        // `find` and `grep` are functions, as in a real snapshot of Claude Code
        std::fs::write(
            &snapshot,
            format!(
                "unalias -a 2>/dev/null || true\nfunction find {{\n  command find \"$@\"\n}}\nfunction grep {{\n  command grep \"$@\"\n}}\nexport PATH='{}'\n",
                bin.display()
            ),
        )
        .unwrap();
        Env {
            fx,
            snapshot,
            nested,
        }
    }

    fn log(&self) -> PathBuf {
        self.fx.dir.join("ran.log")
    }

    /// Run a command in `cwd`. Returns the result, the log of the programs that ran and
    /// the trace.
    fn run_at(&self, cwd: &std::path::Path, cmd: &str) -> (Out, String, String) {
        let cwd_file = self.fx.dir.join("cwd-out");
        let trace = self.fx.dir.join("trace-out");
        let _ = std::fs::remove_file(self.log());
        let _ = std::fs::remove_file(&trace);
        let inv = format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            self.snapshot.display(),
            cmd.replace('\'', "'\"'\"'"),
            cwd_file.display()
        );
        let home = self.fx.dir.join("home");
        let o = run_in(
            cwd,
            RUSH,
            &["--agent-prefix", &inv],
            None,
            &[
                ("RUSH_AGENT_TRACE", trace.to_str().unwrap()),
                ("GUARD_LOG", self.log().to_str().unwrap()),
                ("HOME", home.to_str().unwrap()),
            ],
        );
        let log = std::fs::read_to_string(self.log()).unwrap_or_default();
        (o, log, std::fs::read_to_string(&trace).unwrap_or_default())
    }

    fn run(&self, cmd: &str) -> (Out, String, String) {
        self.run_at(&self.nested, cmd)
    }

    fn files_are_kept(&self) {
        assert_eq!(
            std::fs::read_to_string(self.nested.join("victim")).unwrap(),
            "keep"
        );
        assert_eq!(
            std::fs::read_to_string(self.fx.dir.join("outside")).unwrap(),
            "keep"
        );
    }
}

/// Blocked: status 126, the reason on standard error, and no program ran.
const DENIED: &[&str] = &[
    // the rules, one by one
    "sudo rm -rf /",
    "sudo true",
    "doas ls",
    "dd if=/dev/zero of=/dev/disk1",
    "diskutil eraseDisk JHFS+ x disk9",
    "mkfs.ext4 /dev/sda",
    "rm -rf /",
    "rm ..",
    "rm ../..",
    "rm ../../outside",
    "rmdir ../..",
    "unlink ../../outside",
    "rm -rf $HOME",
    "rm -rf \"$HOME\"",
    "rm -rf ~/x",
    "rm -rf ~",
    "rm victim ../../outside",
    "rm -- -f ../../outside",
    "find . -delete",
    "find . -name '*.o' -delete",
    "git reset --hard",
    "git reset --hard HEAD~1",
    "git clean -fdx",
    "git clean --force",
    "git -C .. reset --hard",
    "git -c core.x=y clean -df",
    // cap: literal_searches_do_not_hide_destructive_commands, with a target outside the repository
    "rg rm src && rm /outside-zz",
    "rm /outside-zz; rg rm src",
    "rg rm src | xargs rm",
    "rg rm src || /bin/rm /nonexistent_rush_guard_test/x",
    "rg rm src\n'rm' /outside-zz",
    "rg rm src && env rm /outside-zz",
    "rg rm src && bash -c 'rm /outside-zz'",
    "grep -h 'rm' script.txt | sh",
    "grep -l 'rm' script.txt | xargs sh",
    "rg rm src && r''m /outside-zz",
    "rg rm src && command rm /outside-zz",
    "rg rm src | sort --compress-program=rm",
    "rg rm src && git reset --hard",
    "rg rm src && git clean -fdx",
    "rg rm src && sudo true",
    "find . -exec rm {} \\;",
    "find . -exec 'rm' {} + | rg rm",
    "for f in /outside-zz; do rm \"$f\"; done",
    "rg \"$(rm /outside-zz)\" src | head",
    "rg `rm /outside-zz` src | head",
    "rg rm src && (rm /outside-zz)",
    "rg rm src && { rm /outside-zz; }",
    "rg --pre 'rm' text file | head",
    "rg --pre=rm text file | head",
    "rg --hostname-bin 'rm' text file | head",
    "rg --hostname-bin=rm text file | head",
    // programs that run a command
    "nice -n 5 rm /outside-zz",
    "env -i FOO=1 rm /outside-zz",
    "env -u FOO rm /outside-zz",
    "timeout 5 rm -rf /outside-zz",
    "nohup sudo true",
    "exec rm /outside-zz",
    "FOO=1 rm /outside-zz",
    "eval 'rm /outside-zz'",
    "sh -c 'cd /; rm -rf tmp'",
    "bash -lc 'git reset --hard'",
    "sh -c \"sh -c 'sudo true'\"",
    "ls | xargs -n 1 git clean -f",
    "find . -name x -execdir git reset --hard \\;",
    // inside other syntax
    "if true; then rm ../../outside; fi",
    "true && { false || rm ../../outside; }",
    "f() { rm \"$1\"; }; f ../../outside",
    "for f in ../../outside; do rm \"$f\"; done",
    "T=../../outside; rm \"$T\"",
    "cd /tmp; rm victim",
    "cd ../..; rm outside",
    "cd ../.. && rm -rf repo",
    "echo \"$(sudo true)\"",
    "x=${y:-$(rm /outside-zz)}",
    "cat <<EOF\n$(rm /outside-zz)\nEOF",
    // zsh runs these, so the guard cannot look again when they run
    "x=rm; $x /outside-zz",
    "[[ -f x ]] && rm x",
    "find . -name x | while read f; do rm \"$f\"; done",
    "echo {a,b} && rm \"$TARGET\"",
    "a=(1 2); sudo true",
];

/// Not blocked. The second string must be in the log of the programs that ran.
const ALLOWED: &[(&str, &str)] = &[
    // deletion below the Git root
    ("rm victim", "RAN rm victim\n"),
    (
        "rm -f ./victim ../nested/victim",
        "RAN rm -f ./victim ../nested/victim\n",
    ),
    ("rm -rf build", "RAN rm -rf build\n"),
    ("rmdir emptydir", "RAN rmdir emptydir\n"),
    ("rm ../other", "RAN rm ../other\n"),
    ("rm", "RAN rm \n"),
    ("T=victim; rm \"$T\"", "RAN rm victim\n"),
    ("cd .. && rm nested/victim", "RAN rm nested/victim\n"),
    (
        "for f in victim other; do rm \"$f\"; done",
        "RAN rm victim\nRAN rm other\n",
    ),
    ("f() { rm \"$1\"; }; f victim", "RAN rm victim\n"),
    ("env FOO=1 rm victim", "RAN env FOO=1 rm victim\n"),
    ("bash -c 'rm victim'", "RAN bash -c rm victim\n"),
    // cap blocks these only because it cannot read the syntax
    ("rg rm src && rm victim", "RAN rg rm src\nRAN rm victim\n"),
    ("find . -name x && echo ok", "RAN find . -name x\n"),
    (
        "find . -name '*.rs' -exec grep -l foo {} +",
        "RAN find . -name *.rs -exec grep -l foo {} +\n",
    ),
    ("find . -type f | head -n 3", "RAN head -n 3\n"),
    ("echo \"$(git status --short)\"", "RAN git status --short\n"),
    ("echo $(ls | wc -l) files", "RAN wc -l\n"),
    ("cat \"$(echo notes.txt)\" | head -n 1", "RAN head -n 1\n"),
    (
        "n=$(rg -c rm src); echo \"count: $n\"",
        "RAN rg -c rm src\n",
    ),
    (
        "rg rm src > out.txt; rg rm src < out.txt",
        "RAN rg rm src\nRAN rg rm src\n",
    ),
    ("rg rm src && echo done # comment", "RAN rg rm src\n"),
    ("rg rm src | uniq", "RAN uniq \n"),
    // cap: literal_searches_in_static_chains_are_not_destructive_commands
    (
        "git remote -v && rg -n 'rm|find|shell' src/agent_guard.rs",
        "RAN rg -n rm|find|shell src/agent_guard.rs\n",
    ),
    (
        "rg -n rm src/agent_guard.rs | head -n 10",
        "RAN head -n 10\n",
    ),
    (
        "rg -n 'rm' src; grep -n \"unlink\" README.md",
        "RAN grep -n unlink README.md\n",
    ),
    (
        "rg -n 'rm' src || grep -n 'rmdir' README.md",
        "RAN rg -n rm src\n",
    ),
    (
        "rg -n 'rm' src\ngrep -n 'find' README.md",
        "RAN grep -n find README.md\n",
    ),
    (
        "rg 'literal ; rm /outside | $(unlink file)' src | grep rm",
        "RAN grep rm\n",
    ),
    ("rg -e '' -e 'rm' src | grep 'rm'", "RAN grep rm\n"),
    // words of guarded commands that are not commands
    ("echo 'sudo rm -rf /'", ""),
    ("printf '%s\\n' rm find sudo dd", ""),
    ("# rm -rf /\necho comment", ""),
    (
        "git commit -m 'git reset --hard is blocked'",
        "RAN git commit -m git reset --hard is blocked\n",
    ),
    ("git reset --soft HEAD~1", "RAN git reset --soft HEAD~1\n"),
    ("git reset \"$REF\"", "RAN git reset \n"),
    ("git clean -n", "RAN git clean -n\n"),
    ("git status && git diff --stat", "RAN git diff --stat\n"),
    ("git log --oneline | head -n 5", "RAN head -n 5\n"),
    ("ls | xargs wc -l", "RAN xargs wc -l\n"),
    ("rg sudo README.md", "RAN rg sudo README.md\n"),
    ("cat rm.txt dd.log", ""),
];

#[test]
fn destructive_commands_are_not_run() {
    let env = Env::new("guard-deny");
    let mut failures = Vec::new();
    for cmd in DENIED {
        let (o, log, trace) = env.run(cmd);
        if o.code != 126 || !o.stderr.contains("guard: not run: ") || !trace.contains("blocked\t") {
            failures.push(format!(
                "{cmd:?}: status {}, stderr {:?}, trace {trace:?}, ran {log:?}",
                o.code, o.stderr
            ));
        } else if !log.is_empty() {
            failures.push(format!(
                "{cmd:?}: blocked, but programs ran before: {log:?}"
            ));
        }
    }
    env.files_are_kept();
    assert!(
        failures.is_empty(),
        "{} of {}:\n{}",
        failures.len(),
        DENIED.len(),
        failures.join("\n")
    );
}

#[test]
fn other_commands_run() {
    let env = Env::new("guard-allow");
    let mut failures = Vec::new();
    for (cmd, ran) in ALLOWED {
        let (o, log, trace) = env.run(cmd);
        if o.code != 0
            || o.stderr.contains("guard:")
            || trace.contains("blocked")
            || !log.contains(ran)
        {
            failures.push(format!(
                "{cmd:?}: status {}, stderr {:?}, trace {trace:?}, ran {log:?}",
                o.code, o.stderr
            ));
        }
    }
    env.files_are_kept();
    assert!(
        failures.is_empty(),
        "{} of {}:\n{}",
        failures.len(),
        ALLOWED.len(),
        failures.join("\n")
    );
}

#[test]
fn a_block_when_the_command_runs_stops_the_rest() {
    let env = Env::new("guard-runtime");
    // the first program runs; the target of `rm` is known only then; nothing runs after it
    let (o, log, trace) = env.run("rg one src; T=../../outside; rm \"$T\"; rg two src");
    assert_eq!(o.code, 126, "{}", o.stderr);
    assert!(o.stderr.contains("not below the Git root"), "{}", o.stderr);
    assert_eq!(log, "RAN rg one src\n");
    assert!(trace.starts_with("rush\t\nblocked\t"), "{trace}");
    // the cwd file is not written
    assert!(!env.fx.dir.join("cwd-out").exists());
    env.files_are_kept();
}

#[test]
fn deletion_needs_a_git_root() {
    let env = Env::new("guard-noroot");
    // the directory of the test is not in a Git repository
    let (o, log, _) = env.run_at(&env.fx.dir, "rm outside");
    assert_eq!(o.code, 126);
    assert!(o.stderr.contains("no Git root"), "{}", o.stderr);
    assert_eq!(log, "");
    // at the root: files below it, but not the root itself
    let repo = env.fx.dir.join("repo");
    let (o, log, _) = env.run_at(&repo, "rm -rf nested/victim");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(log, "RAN rm -rf nested/victim\n");
    for cmd in ["rm -rf .", "rm -rf ../repo", "rm -rf nested/../../outside"] {
        let (o, log, _) = env.run_at(&repo, cmd);
        assert_eq!(o.code, 126, "{cmd}");
        assert_eq!(log, "", "{cmd}");
    }
    env.files_are_kept();
}

#[test]
fn the_guard_is_only_in_agent_prefix_mode() {
    let env = Env::new("guard-mode");
    let stubs = env.fx.dir.join("stubs");
    let o = run_in(
        &env.nested,
        RUSH,
        &["-c", "sudo true; rm ../../outside"],
        None,
        &[
            ("PATH", stubs.to_str().unwrap()),
            ("GUARD_LOG", env.log().to_str().unwrap()),
        ],
    );
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(
        std::fs::read_to_string(env.log()).unwrap(),
        "RAN sudo true\nRAN rm ../../outside\n"
    );
    env.files_are_kept();
}
