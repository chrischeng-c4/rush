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
    "rm -rf /outside-zz",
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
    "sh -c 'cd /; rm -rf rush-no-such-dir'",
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
    "cd \"$HOME\"; rm victim",
    "cd ../..; rm outside",
    "cd ../.. && rm -rf repo",
    "echo \"$(sudo true)\"",
    "x=${y:-$(rm /outside-zz)}",
    "cat <<EOF\n$(rm /outside-zz)\nEOF",
    // Issue 003b: command name from literal variable still passes through runtime guard
    "x=rm; $x /outside-zz",
    "cmd=rm; $cmd -rf /outside-zz",
    "cmd=rm; \"$cmd\" ../../outside",
    "cmd=sudo; $cmd true",
    "cmd=$(echo rm); $cmd /outside-zz",
    // Issue 003a: `[[ ... ]]` and brace expansion now run in rush and still enforce guard
    "[[ -f victim ]] && rm /outside-zz",
    "echo {a,b} && T=../../outside; rm \"$T\"",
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

#[test]
fn out_of_repo_rm_moves_to_trash_by_default() {
    let env = Env::new("guard-trash-default");
    let trash = env.fx.dir.join("home/.Trash");

    // 1. Outside any Git repo: `rm outside` moves to ~/.Trash instead of blocking.
    let (o, log, _) = env.run_at_env(&env.fx.dir, "rm outside", &[]);
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(
        o.stderr.contains("rush: trash: moved"),
        "expected trash notice, got {:?}",
        o.stderr
    );
    assert_eq!(log, "", "real rm stub must not run for trashed target");
    assert!(!env.fx.dir.join("outside").exists());
    assert_eq!(
        std::fs::read_to_string(trash.join("outside")).unwrap(),
        "keep"
    );

    // 2. Collision: trashing another file with the same name never overwrites the first.
    std::fs::write(env.fx.dir.join("outside"), "second").unwrap();
    let (o, _, _) = env.run_at_env(&env.nested, "rm ../../outside", &[]);
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(!env.fx.dir.join("outside").exists());
    assert_eq!(
        std::fs::read_to_string(trash.join("outside")).unwrap(),
        "keep",
        "original trashed file must be preserved"
    );
    let trashed_second = std::fs::read_dir(&trash)
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("outside-") && name != "outside"
        })
        .expect("expected collision-suffixed file in Trash");
    assert_eq!(
        std::fs::read_to_string(trashed_second.path()).unwrap(),
        "second"
    );

    // 3. Recursive directory trash (`rm -rf`) and `rmdir` / `unlink` outside Git root.
    let app_dir = env.fx.dir.join("FakeApp.app");
    std::fs::create_dir_all(app_dir.join("Contents")).unwrap();
    std::fs::write(app_dir.join("Contents/Info.plist"), "plist").unwrap();
    let (o, _, _) = env.run_at_env(&env.fx.dir, "rm -rf FakeApp.app", &[]);
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(!app_dir.exists());
    assert_eq!(
        std::fs::read_to_string(trash.join("FakeApp.app/Contents/Info.plist")).unwrap(),
        "plist"
    );

    let empty_dir = env.fx.dir.join("empty-out");
    std::fs::create_dir_all(&empty_dir).unwrap();
    let (o, _, _) = env.run_at_env(&env.nested, "rmdir ../../empty-out", &[]);
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(!empty_dir.exists());
    assert!(trash.join("empty-out").is_dir());

    let single = env.fx.dir.join("single.txt");
    std::fs::write(&single, "bye").unwrap();
    let (o, _, _) = env.run_at_env(&env.nested, "unlink ../../single.txt", &[]);
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(!single.exists());
    assert_eq!(
        std::fs::read_to_string(trash.join("single.txt")).unwrap(),
        "bye"
    );

    // 4. `rm -f` on missing out-of-repo file succeeds silently.
    let (o, _, _) = env.run_at_env(&env.fx.dir, "rm -f does-not-exist-xyz", &[]);
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
}

#[test]
fn trash_rejects_bad_arguments_and_never_deletes_as_a_backup() {
    let env = Env::new("guard-trash-errors");
    let d = &env.fx.dir;
    std::fs::create_dir_all(d.join("filled")).unwrap();
    std::fs::write(d.join("filled/keep"), "recoverable").unwrap();
    let trash = d.join("trash");
    let opts = [("RUSH_TRASH_DIR", trash.to_str().unwrap())];
    for (cmd, why) in [
        ("rm --invalid outside", "illegal option"),
        ("rm -Z outside", "illegal option"),
        ("rmdir -Q filled", "illegal option"),
        ("unlink -Z outside", "illegal option"),
        ("unlink outside filled/keep", "single operand"),
        ("rm missing", "No such file"),
        ("rm filled", "is a directory"),
        ("rm -d filled", "Directory not empty"),
        ("rmdir -p filled", "Directory not empty"),
        ("rmdir outside", "Not a directory"),
        ("unlink filled", "is a directory"),
    ] {
        let (out, log, _) = env.run_at_env(d, cmd, &opts);
        assert_eq!(out.code, 1, "{cmd} {}", out.stderr);
        assert!(out.stderr.contains(why), "{cmd} {}", out.stderr);
        assert_eq!(log, "", "no external deletion for {cmd}");
        env.files_are_kept();
        assert_eq!(
            std::fs::read(d.join("filled/keep")).unwrap(),
            b"recoverable"
        );
    }
    let blocked_trash = d.join("not-a-directory");
    std::fs::write(&blocked_trash, "keep too").unwrap();
    let (out, log, _) = env.run_at_env(
        d,
        "rm outside",
        &[("RUSH_TRASH_DIR", blocked_trash.to_str().unwrap())],
    );
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("cannot create Trash directory"));
    assert_eq!(log, "");
    env.files_are_kept();
    assert_eq!(std::fs::read(blocked_trash).unwrap(), b"keep too");
}

#[test]
fn trash_permission_failures_leave_files_in_place() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        common::skipped("the superuser can bypass directory permissions");
        return;
    }
    let env = Env::new("guard-trash-permissions");
    let d = &env.fx.dir;
    let trash = d.join("separate-trash");
    let locked = d.join("unreadable");
    let opts = [("RUSH_TRASH_DIR", trash.to_str().unwrap())];
    std::fs::create_dir(&locked).unwrap();
    std::fs::create_dir(&trash).unwrap();
    let restrict = |dir: &std::path::Path, mode| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    restrict(&locked, 0o000);
    let rm = env.run_at_env(d, "rm -d unreadable", &opts);
    let rmdir = env.run_at_env(d, "rmdir unreadable", &opts);
    restrict(&locked, 0o700);
    restrict(&trash, 0o500);
    let denied = env.run_at_env(d, "rm outside", &opts);
    restrict(&trash, 0o700);
    for (output, log, _) in [rm, rmdir, denied] {
        assert_eq!(output.code, 1, "{}", output.stderr);
        assert!(
            output.stderr.contains("Permission denied"),
            "{}",
            output.stderr
        );
        assert!(log.is_empty());
    }
    env.files_are_kept();
    assert!(locked.exists());
    assert_eq!(std::fs::read_dir(trash).unwrap().count(), 0);
}

#[test]
fn mixed_trash_batch_preserves_both_versions_and_directory_constraints() {
    let env = Env::new("guard-trash-versions");
    let d = &env.fx.dir;
    let trash = d.join("separate-trash");
    let opts = [("RUSH_TRASH_DIR", trash.to_str().unwrap())];
    std::fs::create_dir(&trash).unwrap();
    std::fs::write(trash.join("data.json"), "old").unwrap();
    std::fs::write(d.join("data.json"), "new").unwrap();
    std::fs::create_dir(d.join("empty")).unwrap();
    let (o, log, _) = env.run_at_env(&env.nested, "rm -v -- victim ../../data.json", &opts);
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(log, "");
    assert_eq!(o.stderr.matches("rush: trash: moved").count(), 2);
    assert_eq!(std::fs::read(trash.join("victim")).unwrap(), b"keep");
    assert_eq!(std::fs::read(trash.join("data.json")).unwrap(), b"old");
    let renamed: Vec<_> = std::fs::read_dir(&trash)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("data-"))
        .collect();
    assert_eq!(renamed.len(), 1);
    assert_eq!(renamed[0].path().extension().unwrap(), "json");
    assert_eq!(std::fs::read(renamed[0].path()).unwrap(), b"new");
    let (o, log, _) = env.run_at_env(d, "rm -d empty", &opts);
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(log.is_empty() && trash.join("empty").is_dir());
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
        "env rm ../../outside",
        "command rm ../../outside",
        "sh -c 'rm ../../outside'",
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
