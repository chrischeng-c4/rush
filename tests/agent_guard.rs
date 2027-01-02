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
    "gh",
    "glab",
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

    /// Run a command in `cwd` with optional extra env vars.
    fn run_at_env(
        &self,
        cwd: &std::path::Path,
        cmd: &str,
        extra: &[(&str, &str)],
    ) -> (Out, String, String) {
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
        let log_path = self.log();
        let mut envs: Vec<(&str, &str)> = vec![
            ("RUSH_AGENT_TRACE", trace.to_str().unwrap()),
            ("GUARD_LOG", log_path.to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
        ];
        envs.extend_from_slice(extra);
        let o = run_in(cwd, RUSH, &["--agent-prefix", &inv], None, &envs);
        let log = std::fs::read_to_string(self.log()).unwrap_or_default();
        (o, log, std::fs::read_to_string(&trace).unwrap_or_default())
    }

    /// Run a command in `cwd` under strict-block mode (`RUSH_GUARD_TRASH=0`).
    fn run_at(&self, cwd: &std::path::Path, cmd: &str) -> (Out, String, String) {
        self.run_at_env(cwd, cmd, &[("RUSH_GUARD_TRASH", "0")])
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
    "sudo rm -rf /outside-zz",
    "sudo true",
    "doas ls",
    "dd if=/dev/zero of=rush-no-such-disk",
    "diskutil eraseDisk JHFS+ x rush-no-such-disk",
    "mkfs.ext4 rush-no-such-disk",
    "rm ..",
    "rm ../..",
    "rmdir ../..",
    "rm -rf $HOME",
    "rm -rf \"$HOME\"",
    "rm -rf ~",
    "rm -rf ~/.Trash/item",
    "find . -delete",
    "find . -name '*.o' -delete",
    "git reset --hard",
    "git reset --hard HEAD~1",
    "git clean -fdx",
    "git clean --force",
    "git -C .. reset --hard",
    "git -c core.x=y clean -df",
    // expanded git write/destructive rules (Issue 015 / Roadmap Rule 5)
    "git push --force",
    "git push origin --force",
    "git push -f origin main",
    "git push -uf origin main",
    "git push --force-with-lease origin main",
    "git push --force-with-lease=main:abc123 origin main",
    "git push origin --delete feat",
    "git push origin -d feat",
    "git push origin :feat",
    "git push origin :refs/heads/feat",
    "git push -- origin :feat",
    "git -C .. push --force origin main",
    "git -c core.x=y push origin :feat",
    "git branch -D feat",
    "git branch -Dr origin/feat",
    "git branch --delete --force feat",
    "git branch -df feat",
    "git branch -d -f feat",
    "git -C .. branch -D feat",
    "git checkout -- victim",
    "git checkout HEAD -- victim",
    "git checkout -- \"$TARGET\"",
    "git -C .. checkout -- nested/victim",
    "git switch --discard-changes main",
    "git switch -f main",
    "git switch --force main",
    "git switch -fc new-branch",
    "git -C .. switch --discard-changes main",
    "git worktree remove --force ../wt",
    "git worktree remove -f ../wt",
    "git worktree remove -ff ../wt",
    "git worktree remove ../wt --force",
    "git -C .. worktree remove -f wt",
    // gh api DELETE rules (Issue 016 / Roadmap Rule 5)
    "gh api -X DELETE repos/o/r",
    "gh api repos/o/r -X DELETE",
    "gh api -XDELETE repos/o/r",
    "gh api --method DELETE repos/o/r",
    "gh api --method=DELETE repos/o/r",
    "gh api -X delete repos/o/r",
    // glab api DELETE rules (Issue 018 / Roadmap Rule 5)
    "glab api -X DELETE projects/1/issues/2",
    "glab api projects/1/issues/2 -X DELETE",
    "glab api -XDELETE projects/1/issues/2",
    "glab api --method DELETE projects/1/issues/2",
    "glab api --method=DELETE projects/1/issues/2",
    "glab api -X delete projects/1/issues/2",
    "env glab api -X DELETE projects/1/issues/2",
    "sh -c 'glab api --method=DELETE projects/1/issues/2'",
    "a=(1 2); glab api -X DELETE projects/1/issues/2",
    "M=DELETE; glab api -X \"$M\" projects/1/issues/2",
    // wrappers, runners, shells, eval, runtime, and zsh fallback for git/gh
    "env git push --force origin main",
    "command git branch -D feat",
    "timeout 5 git checkout -- victim",
    "ls | xargs -n 1 git push -f origin",
    "sh -c 'git switch --discard-changes main'",
    "bash -lc 'git worktree remove --force ../wt'",
    "env gh api -X DELETE repos/o/r",
    "command gh api --method=DELETE repos/o/r",
    "timeout 5 gh api -XDELETE repos/o/r",
    "ls | xargs gh api -X DELETE",
    "sh -c 'gh api -X DELETE repos/o/r'",
    "bash -lc 'gh api --method DELETE repos/o/r'",
    "eval 'gh api -X DELETE repos/o/r'",
    "find . -name x -exec gh api -X DELETE repos/o/r \\;",
    "a=(1 2); git push --force origin main",
    "a=(1 2); gh api -X DELETE repos/o/r",
    "F=--force; git push \"$F\" origin main",
    "M=DELETE; gh api -X \"$M\" repos/o/r",
    // cap: literal_searches_do_not_hide_destructive_commands, with a protected target
    "rg rm src && rm ..",
    "rm ..; rg rm src",
    "rg rm src | xargs rm",
    "rg rm src || /bin/rm ..",
    "rg rm src\n'rm' ..",
    "rg rm src && env rm ..",
    "rg rm src && bash -c 'rm ..'",
    "grep -h 'rm' script.txt | sh",
    "grep -l 'rm' script.txt | xargs sh",
    "rg rm src && r''m ..",
    "rg rm src && command rm ..",
    "rg rm src | sort --compress-program=rm",
    "rg rm src && git reset --hard",
    "rg rm src && git clean -fdx",
    "rg rm src && sudo true",
    "find . -exec rm {} \\;",
    "find . -exec 'rm' {} + | rg rm",
    "for f in ..; do rm \"$f\"; done",
    "rg \"$(rm ..)\" src | head",
    "rg `rm ..` src | head",
    "rg rm src && (rm ..)",
    "rg rm src && { rm ..; }",
    "rg --pre 'rm' text file | head",
    "rg --pre=rm text file | head",
    "rg --hostname-bin 'rm' text file | head",
    "rg --hostname-bin=rm text file | head",
    // programs that run a command
    "nice -n 5 rm ..",
    "env -i FOO=1 rm ..",
    "env -u FOO rm ..",
    "timeout 5 rm -rf ..",
    "nohup sudo true",
    "exec rm ..",
    "FOO=1 rm ..",
    "eval 'rm ..'",
    "sh -c 'cd /; rm -rf rush-no-such-dir'",
    "bash -lc 'git reset --hard'",
    "sh -c \"sh -c 'sudo true'\"",
    "ls | xargs -n 1 git clean -f",
    "find . -name x -execdir git reset --hard \\;",
    // inside other syntax
    "if true; then rm ..; fi",
    "true && { false || rm ..; }",
    "f() { rm \"$1\"; }; f ..",
    "for f in ..; do rm \"$f\"; done",
    "T=..; rm \"$T\"",
    "cd \"$HOME\"; rm ..",
    "cd ../..; rm ..",
    "cd ../.. && rm -rf ..",
    "echo \"$(sudo true)\"",
    "x=${y:-$(rm ..)}",
    "cat <<EOF\n$(rm ..)\nEOF",
    // Issue 003b: command name from literal variable still passes through runtime guard
    "x=rm; $x ..",
    "cmd=rm; $cmd -rf ..",
    "cmd=rm; \"$cmd\" ..",
    "cmd=sudo; $cmd true",
    "cmd=$(echo rm); $cmd ..",
    // Issue 003a: `[[ ... ]]` and brace expansion now run in rush and still enforce guard
    "[[ -f victim ]] && rm ..",
    "echo {a,b} && T=..; rm \"$T\"",
    // zsh runs these (unproven syntax or snapshot function), so the guard cannot look again when they run
    "[[ x =~ ^x$ ]] && rm \"$TARGET\"",
    "find . -name x | while read f; do rm \"$f\"; done",
    "echo <(ls) && rm \"$TARGET\"",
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
    ("cmd=rm; $cmd victim", "RAN rm victim\n"),
    ("[[ -f victim ]] && rm victim", "RAN rm victim\n"),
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
    ("echo 'sudo rm -rf /outside-zz'", ""),
    ("printf '%s\\n' rm find sudo dd", ""),
    ("# rm -rf /outside-zz\necho comment", ""),
    (
        "git commit -m 'git reset --hard is blocked'",
        "RAN git commit -m git reset --hard is blocked\n",
    ),
    ("git reset --soft HEAD~1", "RAN git reset --soft HEAD~1\n"),
    ("git reset \"$REF\"", "RAN git reset \n"),
    ("git clean -n", "RAN git clean -n\n"),
    ("git push origin main", "RAN git push origin main\n"),
    (
        "git push -u origin feat:main",
        "RAN git push -u origin feat:main\n",
    ),
    (
        "git push --dry-run origin main",
        "RAN git push --dry-run origin main\n",
    ),
    ("git branch -d merged", "RAN git branch -d merged\n"),
    (
        "git branch --delete merged",
        "RAN git branch --delete merged\n",
    ),
    ("git branch -a", "RAN git branch -a\n"),
    ("git checkout -b feat", "RAN git checkout -b feat\n"),
    ("git checkout main", "RAN git checkout main\n"),
    ("git switch main", "RAN git switch main\n"),
    ("git switch -c feat", "RAN git switch -c feat\n"),
    ("git worktree list", "RAN git worktree list\n"),
    (
        "git worktree remove ../wt",
        "RAN git worktree remove ../wt\n",
    ),
    (
        "git worktree add -f ../wt feat",
        "RAN git worktree add -f ../wt feat\n",
    ),
    ("gh pr merge 1 --squash", "RAN gh pr merge 1 --squash\n"),
    ("gh issue close 1", "RAN gh issue close 1\n"),
    ("gh api repos/o/r", "RAN gh api repos/o/r\n"),
    (
        "gh api -X POST repos/o/r/issues",
        "RAN gh api -X POST repos/o/r/issues\n",
    ),
    (
        "gh api --method=PATCH repos/o/r/issues/1",
        "RAN gh api --method=PATCH repos/o/r/issues/1\n",
    ),
    (
        "env gh pr merge 1 --squash",
        "RAN env gh pr merge 1 --squash\n",
    ),
    ("command gh api repos/o/r", "RAN gh api repos/o/r\n"),
    ("sh -c 'gh issue close 1'", "RAN sh -c gh issue close 1\n"),
    (
        "git commit -m 'gh api -X DELETE is blocked'",
        "RAN git commit -m gh api -X DELETE is blocked\n",
    ),
    ("glab mr merge 1 --squash", "RAN glab mr merge 1 --squash\n"),
    ("glab issue close 1", "RAN glab issue close 1\n"),
    (
        "glab api projects/1/issues",
        "RAN glab api projects/1/issues\n",
    ),
    (
        "glab api -X POST projects/1/issues",
        "RAN glab api -X POST projects/1/issues\n",
    ),
    (
        "glab api --method=PUT projects/1/issues/1",
        "RAN glab api --method=PUT projects/1/issues/1\n",
    ),
    ("echo 'git push --force'", ""),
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
    // the first program runs; the target of `rm` is a protected path known only then; nothing runs after it
    let (o, log, trace) = env.run("rg one src; T=..; rm \"$T\"; rg two src");
    assert_eq!(o.code, 126, "{}", o.stderr);
    assert!(
        o.stderr.contains("protected directory reference"),
        "{}",
        o.stderr
    );
    assert_eq!(log, "RAN rg one src\n");
    assert!(trace.starts_with("rush\t\nblocked\t"), "{trace}");
    // the cwd file is not written
    assert!(!env.fx.dir.join("cwd-out").exists());
    env.files_are_kept();
}

#[test]
fn deletion_needs_a_git_root() {
    let env = Env::new("guard-noroot");
    // Issue #330: non-protected target outside any Git repo now runs directly (no trash, no deny).
    let (o, log, _) = env.run_at(&env.fx.dir, "rm outside");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(log, "RAN rm outside\n");
    // at the root: files below it and non-protected outside targets are allowed; the root itself is denied.
    let repo = env.fx.dir.join("repo");
    let (o, log, _) = env.run_at(&repo, "rm -rf nested/victim");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(log, "RAN rm -rf nested/victim\n");
    for cmd in ["rm -rf .", "rm -rf .."] {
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

#[test]
fn out_of_repo_rm_moves_to_trash_by_default() {
    let env = Env::new("guard-direct-default");
    let trash = env.fx.dir.join("home/.Trash");

    // Issue #330: Outside any Git repo, `rm outside` runs directly (no Trash redirect, no notice).
    let (o, log, _) = env.run_at_env(&env.fx.dir, "rm outside", &[]);
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(!o.stderr.contains("trash"), "stderr={:?}", o.stderr);
    assert_eq!(log, "RAN rm outside\n");
    assert!(!trash.exists() || std::fs::read_dir(&trash).unwrap().count() == 0);
}

#[test]
fn trash_rejects_bad_arguments_and_never_deletes_as_a_backup() {
    let env = Env::new("guard-trash-errors");
    let d = &env.fx.dir;
    std::fs::create_dir_all(d.join("filled")).unwrap();
    std::fs::write(d.join("filled/keep"), "recoverable").unwrap();
    let trash = d.join("trash");
    let opts = [("RUSH_TRASH_DIR", trash.to_str().unwrap())];
    // Issue #330: RUSH_TRASH_DIR is ignored; commands pass through to PATH `rm`/`rmdir`/`unlink`.
    let (out, log, _) = env.run_at_env(d, "rm outside", &opts);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(!out.stderr.contains("trash"), "{}", out.stderr);
    assert_eq!(log, "RAN rm outside\n");
    env.files_are_kept();
}

#[test]
fn trash_permission_failures_leave_files_in_place() {
    let env = Env::new("guard-trash-ignored-permissions");
    let d = &env.fx.dir;
    let trash = d.join("separate-trash");
    let opts = [("RUSH_TRASH_DIR", trash.to_str().unwrap())];
    // Issue #330: RUSH_TRASH_DIR is ignored; `rm outside` executes normally via stand-in.
    let (out, log, _) = env.run_at_env(d, "rm outside", &opts);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(log, "RAN rm outside\n");
    env.files_are_kept();
}

#[test]
fn mixed_trash_batch_preserves_both_versions_and_directory_constraints() {
    let env = Env::new("guard-mixed-direct");
    let (o, log, _) = env.run_at_env(&env.nested, "rm -v -- victim ../../data.json", &[]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!o.stderr.contains("trash"), "{}", o.stderr);
    assert_eq!(log, "RAN rm -v -- victim ../../data.json\n");
}

#[test]
fn guarded_nul_runners_and_git_rm_remain_distinct() {
    let env = Env::new("guard-nul-runners");
    for cmd in [
        "xargs -0 rm",
        "xargs -0 -n 1 unlink",
        "xargs -0 -P 2 rmdir",
        "find . -print0 | xargs -0 rm -f",
    ] {
        let (out, log, _) = env.run_at_env(&env.nested, cmd, &[]);
        assert_eq!(out.code, 126, "{cmd} {}", out.stderr);
        assert!(log.is_empty(), "{cmd} {log}");
        env.files_are_kept();
    }
    let (out, log, _) = env.run_at_env(&env.nested, "git rm --cached -- victim", &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(log, "RAN git rm --cached -- victim\n");
    env.files_are_kept();
}

#[test]
fn catastrophic_and_indirect_rm_still_blocked_in_trash_mode() {
    let env = Env::new("guard-trash-catastrophic");
    let repo = env.fx.dir.join("repo");
    let trash = env.fx.dir.join("home/.Trash");
    std::fs::create_dir_all(&trash).unwrap();
    std::fs::write(trash.join("saved.txt"), "safe").unwrap();

    let must_block = [
        "rm -rf ~",
        "rm -rf $HOME",
        "rm -rf \"$HOME\"",
        "rm -rf .",
        "rm -rf ..",
        "rm -rf ../repo",
        "rm -rf ~/.Trash",
        "rm -rf ~/.Trash/saved.txt",
        "env rm ..",
        "command rm ..",
        "sh -c 'rm ..'",
        "find . -delete",
        "sudo rm -rf ../../outside",
    ];
    for cmd in must_block {
        let (o, log, _) = env.run_at_env(&repo, cmd, &[]);
        assert_eq!(
            o.code, 126,
            "expected catastrophic/indirect `{cmd}` to be blocked with 126, got {} stderr={:?}",
            o.code, o.stderr
        );
        assert!(
            o.stderr.contains("guard: not run:"),
            "expected guard block message for `{cmd}`, got {:?}",
            o.stderr
        );
        assert_eq!(log, "", "stub ran for `{cmd}`");
    }
    assert_eq!(
        std::fs::read_to_string(trash.join("saved.txt")).unwrap(),
        "safe"
    );
}

/// Remote deletion. `gh` and `glab` are stubs, the tokens are false and the API
/// bases are a local server: no request and no program is allowed.
#[test]
fn remote_deletion_is_denied_and_nothing_is_sent() {
    let env = Env::new("guard-remote");
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let daemon = env.fx.dir.join("daemon");
    let config = env.fx.dir.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let extra = [
        ("RUSH_GH_API_BASE", base.as_str()),
        ("RUSH_GLAB_API_BASE", base.as_str()),
        ("RUSH_DAEMON_DIR", daemon.to_str().unwrap()),
        ("GH_CONFIG_DIR", config.to_str().unwrap()),
        ("GLAB_CONFIG_DIR", config.to_str().unwrap()),
        ("GH_TOKEN", "false-token"),
        ("GITLAB_TOKEN", "false-token"),
    ];
    for cmd in [
        "gh repo delete acme/demo --yes",
        "glab repo delete acme/demo -y",
        "gh api graphql -f query='mutation { deleteIssue(input:{}) { x } }'",
        "glab api graphql -f query='mutation { projectDelete(input:{}) { x } }'",
        "R=acme/demo; gh repo delete \"$R\" --yes",
        "Y=--yes; gh repo delete acme/demo \"$Y\"",
        "Q='mutation { deleteIssue { x } }'; gh api graphql -f query=\"$Q\"",
        "echo 'mutation { deleteIssue { x } }' | gh api graphql -F query=@-",
        "a=(1 2); gh repo delete acme/demo --yes",
        "ls | xargs gh repo delete acme/demo --yes",
    ] {
        let (o, log, _) = env.run_at_env(&env.nested, cmd, &extra);
        assert_eq!(o.code, 126, "{cmd}: {}", o.stderr);
        assert!(
            !log.contains("RAN gh") && !log.contains("RAN glab"),
            "{cmd}: {log}"
        );
    }
    assert!(server.accept().is_err(), "a request reached the server");
}

/// Wrappers that change the working directory (`env -C` / `--chdir`, chained `env`,
/// `env -S`, `find -execdir`) must resolve relative delete targets against the actual
/// execution directory, and deny when that directory cannot be determined.
#[test]
fn wrapper_chdir_resolves_relative_targets_and_denies_unknown_dir() {
    let env = Env::new("guard-env-chdir");
    let trash = env.fx.dir.join("home/.Trash");
    let safe = env.fx.dir.join("safe_dir");
    std::fs::create_dir_all(&trash).unwrap();
    std::fs::create_dir_all(&safe).unwrap();
    std::fs::write(trash.join("saved.txt"), "safe").unwrap();
    std::os::unix::fs::symlink(&trash, env.nested.join("link_trash")).unwrap();

    let must_deny = [
        "env -C ../../home/.Trash rm -f saved.txt",
        "env -C../../home/.Trash rm -f saved.txt",
        "env --chdir ../../home/.Trash rm -f saved.txt",
        "env --chdir=../../home/.Trash rm -f saved.txt",
        "env -iC ../../home/.Trash rm -f saved.txt",
        "env -u FOO -C ../../home/.Trash rm -f saved.txt",
        "env -C .. env -C ../home/.Trash rm -f saved.txt",
        "env -C link_trash rm -f saved.txt",
        "env -C ../.. rm -rf home",
        "env -C ../.. rm -rf repo",
        "env -C ../../home/.Trash sh -c 'rm -f saved.txt'",
        "env -C ../../home/.Trash -S 'rm -f saved.txt'",
        "env -S '-C ../../home/.Trash rm -f saved.txt'",
        "env -C /etc rm -f hosts",
        "env -C / rm -rf etc",
        "env -C / rm -rf tmp",
        "env -C /no-such-rush-dir-xyz rm -f ok",
        "env -C '' rm -f ok",
        "env -C \"$D\" rm -f saved.txt; typeset -i q=1",
        "sh -c 'env -C \"$D\" rm -f saved.txt'",
        "trap 'env -C \"$D\" rm -f saved.txt' EXIT; typeset -i q=1",
        "D=../../home/.Trash; env -C \"$D\" rm -f saved.txt",
        "D=/no-such-rush-dir-xyz; env -C \"$D\" rm -f ok",
        "env -C \"$D\" rm -f /etc/hosts",
        "find . -execdir sh -c 'rm -f ok' \\;",
    ];
    for cmd in must_deny {
        let (o, log, _) = env.run_at_env(&env.nested, cmd, &[("D", "../../safe_dir")]);
        assert_eq!(
            o.code, 126,
            "expected `{cmd}` to be denied with 126, got {} stderr={:?}",
            o.code, o.stderr
        );
        assert!(
            o.stderr.contains("guard: not run:"),
            "expected guard message for `{cmd}`, got {:?}",
            o.stderr
        );
        assert_eq!(log, "", "stub ran for `{cmd}`: {log:?}");
    }

    // Starting outside the Git repo, `env -C` into the repo still protects that Git root.
    for cmd in [
        "env -C ../repo/nested rm -rf ../../repo",
        "env -C ../repo rm -rf ../repo",
    ] {
        let (o, log, _) = env.run_at_env(&safe, cmd, &[]);
        assert_eq!(
            o.code, 126,
            "outside `{cmd}` should be denied, got {} stderr={:?}",
            o.code, o.stderr
        );
        assert_eq!(log, "", "stub ran for `{cmd}`: {log:?}");
    }

    // Safe wrapper directories (and `-u -C` where `-C` is not a chdir flag) stay allowed.
    for cmd in [
        "env -C ../../safe_dir rm -f ok",
        "env --chdir=../../safe_dir rm -f ok",
        "env -C .. env -C ../safe_dir rm -f ok",
        "D=../../safe_dir; env -C \"$D\" rm -f ok",
        "env -u -C rm -f ok",
    ] {
        let (o, log, _) = env.run_at_env(&env.nested, cmd, &[]);
        assert_eq!(
            o.code, 0,
            "expected safe `{cmd}` to succeed, got {} stderr={:?}",
            o.code, o.stderr
        );
        assert!(
            log.contains("RAN env"),
            "expected env stub to run for `{cmd}`, log={log:?}"
        );
    }

    assert_eq!(
        std::fs::read_to_string(trash.join("saved.txt")).unwrap(),
        "safe"
    );
    env.files_are_kept();
}

/// Issue #330 (2027-01-01 maintainer decisions): recursive `rm` must deny deleting
/// directories that contain `$HOME` or any Git root (including worktree `.git` files),
/// while subdirectories strictly inside the current Git workspace that contain nested
/// Git roots (submodules, build-downloaded sources) remain allowed. Non-recursive
/// `rm`/`rmdir`/`unlink` and unfollowed symlinks do not trigger containment denial.
#[test]
fn recursive_rm_denies_dir_containing_home_or_git_root() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new("guard-contains");
    let repos = env.fx.dir.join("repos");
    let other_repo = repos.join("project_a");
    let wt_parent = env.fx.dir.join("worktrees");
    let wt_dir = wt_parent.join("wt1");
    let clean_dir = env.fx.dir.join("clean_build/sub");
    let unreadable_parent = env.fx.dir.join("locked_tree");
    let unreadable_child = unreadable_parent.join("secret");
    let home_container = env.fx.dir.join("users_root");
    let nested_home = home_container.join("alice");
    let in_ws_sub = env.nested.join("vendor_tree");

    std::fs::create_dir_all(other_repo.join(".git")).unwrap();
    std::fs::create_dir_all(&wt_dir).unwrap();
    std::fs::write(
        wt_dir.join(".git"),
        format!("gitdir: {}\n", other_repo.join(".git").display()),
    )
    .unwrap();
    std::fs::create_dir_all(&clean_dir).unwrap();
    std::fs::write(clean_dir.join("out.o"), "obj").unwrap();
    std::fs::create_dir_all(&unreadable_child).unwrap();
    std::fs::set_permissions(&unreadable_child, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::create_dir_all(&nested_home).unwrap();
    std::fs::create_dir_all(in_ws_sub.join("submod")).unwrap();
    std::fs::write(
        in_ws_sub.join("submod/.git"),
        "gitdir: ../.git/modules/sub\n",
    )
    .unwrap();
    std::fs::create_dir_all(in_ws_sub.join("downloaded/.git")).unwrap();

    let link_repos = env.fx.dir.join("link_to_repos");
    std::os::unix::fs::symlink(&repos, &link_repos).unwrap();

    let must_deny = [
        format!("rm -rf {}", repos.display()),
        format!("rm -R {}", repos.display()),
        format!("rm --recursive {}", repos.display()),
        format!("rm -rf {}", other_repo.display()),
        format!("rm -rf {}", wt_parent.display()),
        format!("rm -rf {}", wt_dir.display()),
        format!("rm -rf {}/", link_repos.display()),
        format!("rm -rf {}", unreadable_parent.display()),
        format!("rm -rf {}", env.fx.dir.display()),
    ];
    for cmd in &must_deny {
        let (o, log, _) = env.run_at_env(&env.nested, cmd, &[]);
        assert_eq!(
            o.code, 126,
            "expected `{cmd}` to be denied with 126, got {} stderr={:?}",
            o.code, o.stderr
        );
        assert!(
            o.stderr.contains("guard: not run:"),
            "expected guard message for `{cmd}`, got {:?}",
            o.stderr
        );
        assert_eq!(log, "", "stub ran for `{cmd}`: {log:?}");
    }

    // Deleting a parent of HOME (with custom HOME pointing inside temp dir).
    let home_cmd = format!("rm -rf {}", home_container.display());
    let (o, log, _) = env.run_at_env(
        &env.nested,
        &home_cmd,
        &[("HOME", nested_home.to_str().unwrap())],
    );
    assert_eq!(
        o.code, 126,
        "parent of HOME should be denied: {:?}",
        o.stderr
    );
    assert_eq!(log, "", "stub ran for parent of HOME");

    // Allowed cases:
    // - strictly inside current Git workspace even when containing nested `.git`
    // - non-recursive `rm`/`rmdir`/`unlink` on directory containing Git roots
    // - unfollowed symlink without trailing `/`
    // - clean outside build directory without `.git`
    let must_allow = [
        format!("rm -rf {}", in_ws_sub.display()),
        format!("rm {}", repos.display()),
        format!("rm -d {}", repos.display()),
        format!("rmdir {}", repos.display()),
        format!("unlink {}", repos.display()),
        format!("rm -rf {}", link_repos.display()),
        format!("rm -rf {}", env.fx.dir.join("clean_build").display()),
    ];
    for cmd in &must_allow {
        let (o, log, _) = env.run_at_env(&env.nested, cmd, &[]);
        assert_eq!(
            o.code, 0,
            "expected `{cmd}` to be allowed, got {} stderr={:?}",
            o.code, o.stderr
        );
        assert!(!log.is_empty(), "expected stub to run for `{cmd}`");
    }

    let _ = std::fs::set_permissions(&unreadable_child, std::fs::Permissions::from_mode(0o700));
    env.files_are_kept();
}

/// GNU `rm` accepts unambiguous prefixes of `--recursive` (`--r` through `--recursiv`).
/// Direct execution must treat them as recursive and deny deleting a directory that
/// contains a Git root or `$HOME`.
#[test]
fn recursive_rm_long_option_prefixes_deny_protected_parent_dir() {
    let env = Env::new("guard-rec-prefixes");
    let repos = env.fx.dir.join("repos");
    std::fs::create_dir_all(repos.join("proj/.git")).unwrap();
    let clean = env.fx.dir.join("clean_dir");
    std::fs::create_dir_all(&clean).unwrap();

    for flag in [
        "--r",
        "--re",
        "--rec",
        "--recu",
        "--recur",
        "--recurs",
        "--recursi",
        "--recursiv",
        "--recursive",
    ] {
        let cmd = format!("rm {flag} {}", repos.display());
        let (o, log, _) = env.run_at_env(&env.nested, &cmd, &[]);
        assert_eq!(
            o.code, 126,
            "expected `{cmd}` to be denied with 126, got {} stderr={:?}",
            o.code, o.stderr
        );
        assert!(
            o.stderr.contains("contains Git root"),
            "expected 'contains Git root' for `{cmd}`, got {:?}",
            o.stderr
        );
        assert_eq!(log, "", "stub ran for `{cmd}`: {log:?}");
    }

    // After `--`, a word starting with `--r` is an operand, not a flag.
    let after_dashdash = format!("rm -- --r {}", clean.display());
    let (o, log, _) = env.run_at_env(&env.nested, &after_dashdash, &[]);
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(log.contains("RAN rm -- --r"), "log={log:?}");

    assert!(repos.join("proj/.git").exists());
    env.files_are_kept();
}
