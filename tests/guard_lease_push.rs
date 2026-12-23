//! Issue 225: the guard lets a `git push` rewrite or delete a remote branch only when each
//! branch is named in full with its full commit id, so git refuses when the branch moved.
//!
//! Real git runs here, against a bare repository in the temporary directory of the test.

mod common;

use std::fs;
use std::path::PathBuf;

use common::{isolated, Fixture, RUSH};

struct Env {
    fx: Fixture,
    /// The first commit, and the second one: `main`, `feat`, `old`, `v1` are at the second.
    one: String,
    two: String,
}

struct Seen {
    code: i32,
    stderr: String,
}

const REFS: &[&str] = &[
    "refs/heads/feat",
    "refs/heads/main",
    "refs/heads/master",
    "refs/heads/old",
    "refs/tags/v1",
];

impl Env {
    fn new(name: &str) -> Env {
        let fx = Fixture::new(name);
        let mut env = Env {
            fx,
            one: String::new(),
            two: String::new(),
        };
        fs::create_dir_all(env.work()).unwrap();
        fs::create_dir_all(env.fx.dir.join("home")).unwrap();
        env.git(&["init", "-q", "--bare", "-b", "main", "../up.git"]);
        env.git(&["init", "-q", "-b", "main"]);
        env.git(&["remote", "add", "origin", "../up.git"]);
        env.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        env.one = env.git(&["rev-parse", "HEAD"]);
        env.git(&["commit", "-q", "--allow-empty", "-m", "two"]);
        env.two = env.git(&["rev-parse", "HEAD"]);
        for name in REFS {
            env.git(&["push", "-q", "origin", &format!("HEAD:{name}")]);
        }
        env
    }

    fn work(&self) -> PathBuf {
        self.fx.dir.join("work")
    }

    fn command(&self, program: &str) -> std::process::Command {
        let mut cmd = common::command(program);
        isolated(&mut cmd)
            .current_dir(self.work())
            .env("HOME", self.fx.dir.join("home"))
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Rush Test")
            .env("GIT_AUTHOR_EMAIL", "test@rush.local")
            .env("GIT_COMMITTER_NAME", "Rush Test")
            .env("GIT_COMMITTER_EMAIL", "test@rush.local");
        cmd
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.command("/usr/bin/git").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// The refs of the remote as `name id` lines.
    fn remote(&self) -> String {
        self.git(&[
            "--git-dir=../up.git",
            "for-each-ref",
            "--format=%(refname) %(objectname)",
        ])
    }

    /// `ONE` and `TWO` in `script` stand for the two commit ids.
    fn agent(&self, script: &str) -> Seen {
        let script = script.replace("ONE", &self.one).replace("TWO", &self.two);
        let invocation = format!(
            "eval '{}' < /dev/null && pwd -P >| {}",
            script.replace('\'', "'\"'\"'"),
            self.fx.dir.join("cwd").display()
        );
        let out = self
            .command(RUSH)
            .args(["--agent-prefix", &invocation])
            .output()
            .unwrap();
        Seen {
            code: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8(out.stderr).unwrap(),
        }
    }
}

#[test]
fn a_branch_with_its_full_commit_id_can_be_rewritten_and_deleted() {
    let env = Env::new("lease-allowed");
    let two = env.two.clone();
    let all: Vec<String> = REFS.iter().map(|r| format!("{r} {two}")).collect();
    assert_eq!(env.remote(), all.join("\n"));

    let o =
        env.agent("git push -q --force-with-lease=refs/heads/feat:TWO origin ONE:refs/heads/feat");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(env
        .remote()
        .contains(&format!("refs/heads/feat {}", env.one)));

    // several branches in one push, as in a clean-up of merged branches
    let o = env.agent(
        "git push --atomic --force-with-lease=refs/heads/feat:ONE \
         --force-with-lease=refs/heads/old:TWO origin :refs/heads/feat :refs/heads/old",
    );
    assert_eq!(o.code, 0, "{}", o.stderr);
    let left: Vec<&String> = all
        .iter()
        .filter(|l| !l.contains("/feat ") && !l.contains("/old "))
        .collect();
    assert_eq!(
        env.remote(),
        left.iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn git_refuses_a_branch_that_moved() {
    let env = Env::new("lease-moved");
    let before = env.remote();
    for script in [
        "git push --force-with-lease=refs/heads/feat:ONE origin :refs/heads/feat",
        "git push --force-with-lease=refs/heads/feat:ONE origin ONE:refs/heads/feat",
        "git push --atomic --force-with-lease=refs/heads/feat:ONE \
         --force-with-lease=refs/heads/old:TWO origin :refs/heads/feat :refs/heads/old",
    ] {
        let o = env.agent(script);
        assert_eq!(o.code, 1, "`{script}`: {}", o.stderr);
        assert!(o.stderr.contains("stale info"), "`{script}`: {}", o.stderr);
        assert_eq!(env.remote(), before, "`{script}`");
    }
}

#[test]
fn every_other_form_is_still_refused() {
    let env = Env::new("lease-denied");
    let before = env.remote();
    for script in [
        // main, master and tags
        "git push --force-with-lease=refs/heads/main:TWO origin ONE:refs/heads/main",
        "git push --force-with-lease=refs/heads/main:TWO origin :refs/heads/main",
        "git push --force-with-lease=refs/heads/master:TWO origin :refs/heads/master",
        "git push --force-with-lease=refs/heads/Main:TWO origin :refs/heads/Main",
        "git push --force-with-lease=refs/tags/v1:TWO origin :refs/tags/v1",
        // a short name can be a tag
        "git push --force-with-lease=v1:TWO origin :v1",
        "git push --force-with-lease=feat:TWO origin :feat",
        "git push --force-with-lease=refs/heads/feat:TWO origin :feat",
        "git push --force-with-lease=feat:TWO origin :refs/heads/feat",
        // no full commit id
        "git push --force-with-lease origin :refs/heads/feat",
        "git push --force-with-lease=refs/heads/feat origin :refs/heads/feat",
        "git push --force-with-lease=refs/heads/feat: origin :refs/heads/feat",
        "git push --force-with-lease=refs/heads/feat:main origin :refs/heads/feat",
        "git push --force-with-lease=refs/heads/feat:$(git rev-parse --short TWO) origin :refs/heads/feat",
        "git push --force-with-lease=refs/heads/feat:0000000000000000000000000000000000000000 origin :refs/heads/feat",
        "git push --force-with-le=refs/heads/feat:TWO origin :refs/heads/feat",
        // a destination without its own lease
        "git push --force-with-lease=refs/heads/feat:TWO origin :refs/heads/feat :refs/heads/old",
        "git push --force-with-lease=refs/heads/feat:TWO origin :refs/heads/old",
        "git push --force-with-lease=refs/heads/feat:TWO origin",
        "git push --force-with-lease=refs/heads/feat:TWO",
        "git push --force-with-lease=refs/heads/feat:TWO origin feat",
        "git push --force-with-lease=refs/heads/feat:TWO --force-with-lease=refs/heads/old origin :refs/heads/feat :refs/heads/old",
        // a force that makes git ignore the lease
        "git push --force-with-lease=refs/heads/feat:ONE origin +ONE:refs/heads/feat",
        "git push --force-with-lease=refs/heads/feat:ONE origin +:refs/heads/feat",
        "git push --force --force-with-lease=refs/heads/feat:ONE origin ONE:refs/heads/feat",
        "git push -f --force-with-lease=refs/heads/feat:ONE origin ONE:refs/heads/feat",
        "git push --force-with-lease=refs/heads/feat:ONE origin ONE:refs/heads/feat --forc",
        "git push -qf --force-with-lease=refs/heads/feat:ONE origin ONE:refs/heads/feat",
        // other options
        "git push --delete --force-with-lease=refs/heads/feat:TWO origin refs/heads/feat",
        "git push -d --force-with-lease=refs/heads/feat:TWO origin refs/heads/feat",
        "git push --mirror --force-with-lease=refs/heads/feat:TWO origin",
        "git push --prune --force-with-lease=refs/heads/feat:TWO origin :refs/heads/feat",
        "git push --tags --force-with-lease=refs/heads/feat:TWO origin :refs/heads/feat",
        "git push --no-force-with-lease --force-with-lease=refs/heads/feat:TWO origin :refs/heads/feat",
        "git push --force-with-lease=refs/heads/feat:TWO --no-force-with-lease origin :refs/heads/feat",
        // the guard reads the command as text only
        "c=git; $c push --force-with-lease=refs/heads/feat:TWO origin :refs/heads/feat --force",
        "git push --force-with-lease=refs/heads/feat:TWO origin :refs/heads/feat $(x",
    ] {
        let o = env.agent(script);
        assert_eq!(o.code, 126, "`{script}`: {}", o.stderr);
        assert!(
            o.stderr.starts_with("rush: guard: not run: "),
            "`{script}`: {}",
            o.stderr
        );
        assert_eq!(env.remote(), before, "`{script}`");
    }
}

#[test]
fn a_refusal_says_when_earlier_commands_may_have_run() {
    let env = Env::new("lease-message");
    let before = env.remote();
    let marker = env.work().join("marker");
    let note = "; commands before it may already have run\n";

    // the words are known before anything runs: nothing ran
    let o = env.agent("touch marker && git push --delete origin feat");
    assert_eq!(o.code, 126);
    assert!(!marker.exists());
    assert!(!o.stderr.contains("already have run"), "{}", o.stderr);

    // the option is known only after the expansion
    let o = env.agent("touch marker && x=--delete && git push $x origin feat");
    assert_eq!(o.code, 126);
    assert!(marker.exists());
    assert!(
        o.stderr.starts_with("rush: guard: not run: `git push' ") && o.stderr.ends_with(note),
        "{}",
        o.stderr
    );
    assert_eq!(env.remote(), before);
}

/// The guard may trust the words only when nothing changes them before git gets them.
/// `L` stands for `--force-with-lease=refs/heads/`. `ONE` is a wrong id for the lease.
#[test]
fn words_that_another_program_can_change_are_refused() {
    let env = Env::new("lease-changed");
    fs::write(env.work().join("main"), "").unwrap();
    fs::write(
        env.work().join("push.sh"),
        format!(
            "git push --force-with-lease=refs/heads/feat:{} origin :refs/heads/feat; autoload x\n",
            env.two
        ),
    )
    .unwrap();
    let long = "a".repeat(64);
    env.git(&["branch", &long]);
    let before = env.remote();
    let long_id = format!("git push Lfeat:{long} origin :refs/heads/feat");
    for script in [
        // xargs and find put words in, or add them
        "echo main | xargs -I{} git push L{}:TWO origin :refs/heads/{}",
        "echo main | xargs -I% git push L%:TWO origin :refs/heads/%",
        "echo main | xargs -I B git push LB:TWO origin :refs/heads/B",
        "echo --force | xargs git push Lfeat:ONE origin ONE:refs/heads/feat",
        "echo +ONE:refs/heads/main | xargs git push Lfeat:TWO origin :refs/heads/feat",
        "echo +ONE:refs/heads/main | xargs -P2 git push Lfeat:TWO origin :refs/heads/feat",
        "find main -exec git push L{}:TWO origin :refs/heads/{} \\;",
        "find main -exec git push Lfeat:TWO origin :refs/heads/feat \\;",
        // another shell expands braces and variables
        "bash -c 'git push L{main,feat}:TWO origin :refs/heads/{main,feat}'",
        "bash -c 'git push Lfeat:ONE {--force,origin} ONE:refs/heads/feat'",
        "git push L{main,feat}:TWO origin :refs/heads/{main,feat}",
        "git push L{main,feat}:TWO origin :refs/heads/{main,feat}; autoload x",
        "sh -c 'git push Lm$1n:TWO origin :refs/heads/m$1n' _ ai",
        "sh -c 'x=ai; git push Lm${x}n:TWO origin :refs/heads/m${x}n'",
        "x=ai; git push Lm${x}n:TWO origin :refs/heads/m${x}n",
        "x=ai; git push Lm${x}n:TWO origin :refs/heads/m${x}n; autoload y",
        "sh -c 'git push Lfeat:TWO origin :refs/heads/feat'",
        "eval 'git push L{main,feat}:TWO origin :refs/heads/{main,feat}'",
        "git push Lfeat:TWO origin :refs/heads/feat; autoload x",
        ". ./push.sh",
        "env git push Lfeat:TWO origin :refs/heads/feat",
        // rush drops a NUL when it starts git
        "x=$'\\0'; git push Lma${x}in:TWO origin :refs/heads/ma${x}in",
        "x=$'\\0'; b=feat; git push L$b:ONE origin ${x}+ONE:refs/heads/feat",
        // 64 characters are no id here: git reads them as a branch name
        long_id.as_str(),
    ] {
        let o = env.agent(&script.replace(" L", " --force-with-lease=refs/heads/"));
        assert_eq!(o.code, 126, "`{script}`: {}", o.stderr);
        assert!(
            o.stderr.contains("guard: not run: "),
            "`{script}`: {}",
            o.stderr
        );
        assert_eq!(env.remote(), before, "`{script}`");
    }
}

#[test]
fn a_loop_over_branches_works() {
    let env = Env::new("lease-loop");
    let o = env.agent(
        "for b in feat old; do git -C . push -q --force-with-lease=refs/heads/$b:$(git rev-parse HEAD) \
         origin :refs/heads/$b || exit 3; done",
    );
    assert_eq!(o.code, 0, "{}", o.stderr);
    let left = env.remote();
    assert!(
        !left.contains("/feat ") && !left.contains("/old "),
        "{left}"
    );
    assert!(left.contains("refs/heads/main ") && left.contains("refs/tags/v1 "));
}
