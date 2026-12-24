//! The message of a native `git commit -m` (issue 49). The command line leaves the command to
//! the official git, so the tests call it here, in repositories that they made.

use std::fs;
use std::process::Output;

use super::switch_tests::Repo;
use crate::git::fallback::{reason, stage};

/// The official git: the one that `git_suite prepare` built, or the one of the system.
fn git(repo: &Repo, args: &[&str]) -> Output {
    let built = std::env::var("HOME").unwrap() + "/Library/Caches/rush/git-suite/inst/bin/git";
    let program = if fs::exists(&built).unwrap() {
        &built
    } else {
        "git"
    };
    repo.command(program, &[&["-C", "w"], args].concat())
}

fn commit<'a>(options: &[&'a str], messages: &[&'a str]) -> Vec<&'a str> {
    let messages = messages.iter().flat_map(|m| ["-m", *m]);
    let options = ["commit", "--allow-empty"].iter().chain(options).copied();
    options.chain(messages).collect()
}

/// What a commit leaves: the files, the refs, the reflogs, every object, and the message.
fn state(repo: &Repo) -> Vec<String> {
    let mut out = repo.state();
    out.extend(repo.git_dir());
    out.push(
        repo.sh("cat .git/logs/refs/heads/main\ngit cat-file commit HEAD\n\
         git cat-file --batch-all-objects --batch-check\n\
         ! test -f .git/COMMIT_EDITMSG || cat .git/COMMIT_EDITMSG"),
    );
    out
}

/// Runs the command natively in `a` and with the official git in `b`, and compares.
fn same(a: &Repo, b: &Repo, args: &[&str]) {
    let ran = a.native("", args);
    let ran = ran.unwrap_or_else(|| panic!("{args:?}: left to git, {}", reason()));
    let out = git(b, args);
    assert_eq!(
        (
            ran.status,
            String::from_utf8(ran.stdout).unwrap(),
            String::from_utf8(ran.stderr).unwrap()
        ),
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap()
        ),
        "{args:?}"
    );
    assert_eq!(state(a), state(b), "{args:?}");
}

/// Rush leaves the command to the official git for this reason, and changes nothing before.
fn left_to_git(repo: &Repo, args: &[&str], why: &str) {
    let before = (repo.exact(), state(repo));
    stage("none");
    assert!(repo.native("", args).is_none(), "{args:?}");
    assert_eq!(reason(), why, "{args:?}");
    assert_eq!((repo.exact(), state(repo)), before, "{args:?}");
}

#[test]
fn a_message_is_cleaned_as_git_does() {
    let a = Repo::new("", "");
    let b = a.copy();
    for messages in [
        &["subject   ", "", "body  "][..],
        &["plain"],
        &["\n\n \t\n  subject \n\n\n\nbody\t\n \n\n"],
        &["", "after an empty one"],
        &["a\n", "b\n\n", "\n\nc", "", "", "d"],
        &["# a\n#b", "# c"],
        &["s\r\n\r\n\r\nb  \r\n"],
        &["a\rb\r"],
        &["a\u{b}\n\u{c}\n\nb\u{c}"],
        &["\u{c}"],
        &["a\u{a0}", "\u{3000}", "\u{2028}"],
        &["標題 \n\n內文\u{3000}  "],
        &["\u{fffd} \u{10fffd}"],
        &["a\u{1}\u{1b}[31mb\u{7f}"],
        &["s\n\n# ------------------------ >8 ------------------------\nb"],
        &["s", "Signed-off-by: A <a@b>"],
        &[" Signed-off-by: A <a@b>"],
        &["signed-off-by: A <a@b>"],
    ] {
        same(&a, &b, &commit(&[], messages));
    }
    same(&a, &b, &commit(&["-q"], &["quiet  ", "b"]));
    same(&a, &b, &["commit", "--allow-empty", "-mjoined  \n\n\nb"]);
    same(&a, &b, &["commit", "--allow-empty", "--message=long  "]);
}

#[test]
fn a_reflog_has_the_first_line_only() {
    let a = Repo::new("", "");
    let b = a.copy();
    for message in [
        "one\ntwo  \n\nbody",
        "  a   b\tc  \n d",
        "a \r b",
        "a \u{b} \u{a0}  b",
    ] {
        same(&a, &b, &commit(&[], &[message]));
    }
}

#[test]
fn a_first_commit_and_a_commit_of_files_have_the_result_of_git() {
    let first = "rm -rf .git\ngit init -q --template= -b main .\n\
                 git config maintenance.auto false\ngit add -A";
    let a = Repo::new("", first);
    let b = a.copy();
    same(&a, &b, &["commit", "-m", "first  \nline", "-m", "b "]);
    for repo in [&a, &b] {
        repo.sh("echo more >> a\ngit add a");
    }
    same(&a, &b, &["commit", "-m", "second  ", "-m", "", "-m", "b "]);
}

#[test]
fn settings_that_change_nothing_are_accepted() {
    for (key, value) in [
        ("commit.cleanup", "default"),
        ("commit.cleanup", "whitespace"),
        ("commit.cleanup", "scissors"),
        ("i18n.commitEncoding", "UTF-8"),
        ("i18n.commitEncoding", "utf8"),
        ("i18n.logOutputEncoding", "utf-8"),
    ] {
        let a = Repo::new("", &format!("git config {key} {value}"));
        let b = a.copy();
        same(&a, &b, &commit(&[], &["sübject  \n# x", "", "b "]));
    }
}

#[test]
fn settings_that_change_the_message_are_left_to_git_before_any_change() {
    let repo = Repo::new("", "");
    let config = repo.read(".git/config");
    for text in [
        "[commit]\n\tcleanup = strip",
        "[commit]\n\tcleanup = verbatim",
        "[commit]\n\tcleanup = Whitespace",
        "[commit]\n\tcleanup = bogus",
        "[commit]\n\tcleanup =",
        "[commit]\n\tcleanup",
        "[commit]\n\tcleanup\n\tcleanup = whitespace",
        "[core]\n\tcommentChar = ;",
        "[core]\n\tcommentChar = auto",
        "[core]\n\tcommentChar =",
        "[core]\n\tcommentString = //",
        "[i18n]\n\tcommitEncoding = latin1",
        "[i18n]\n\tcommitEncoding = utf_8",
        "[i18n]\n\tcommitEncoding =",
        "[i18n]\n\tlogOutputEncoding = latin1",
        "[i18n]\n\tcommitEncoding\n\tcommitEncoding = utf-8",
    ] {
        let with = [&config, text.as_bytes(), b"\n"].concat();
        let path = repo.work().join(".git/config");
        // an invalid setting stops also the git that reads the state
        let before = state(&repo);
        fs::write(&path, with).unwrap();
        stage("none");
        assert!(repo.native("", &commit(&[], &["m"])).is_none(), "{text}");
        assert_eq!(reason(), "config-commit", "{text}");
        fs::write(&path, &config).unwrap();
        assert_eq!(state(&repo), before, "{text}");
    }
}

#[test]
fn messages_that_git_refuses_or_converts_are_left_to_git_before_any_change() {
    let repo = Repo::new("", "");
    for messages in [
        &[""][..],
        &[" \n\t\r\n"],
        &["", " "],
        &["Signed-off-by: A <a@b>"],
        &["", "Signed-off-by: A <a@b>\n\nSigned-off-by: B <b@b>  "],
        &["a\u{fffe}"],
        &["a", "b\u{fdd0}"],
        &["\u{fdef}"],
        &["a\u{1ffff}"],
        &["a\u{10fffe}"],
    ] {
        left_to_git(&repo, &commit(&[], messages), "arguments");
    }
}

#[test]
fn an_old_message_is_left_to_git_before_any_change() {
    let repo = Repo::new("", "");
    for name in ["SQUASH_MSG", "MERGE_MSG", "MERGE_MODE", "AUTO_MERGE"] {
        let path = repo.work().join(".git").join(name);
        fs::write(&path, "old\n").unwrap();
        left_to_git(&repo, &commit(&[], &["m"]), "state");
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn the_file_of_the_message_follows_the_lock() {
    let repo = Repo::new("", "");
    let file = repo.work().join(".git/COMMIT_EDITMSG");
    let lock = repo.work().join(".git/index.lock");
    fs::write(&file, "mine\n").unwrap();
    fs::write(&lock, "").unwrap();
    let ran = repo.native("", &commit(&[], &["m"])).unwrap();
    assert_eq!(ran.status, 128);
    assert_eq!(fs::read(&file).unwrap(), b"mine\n");
    fs::remove_file(&lock).unwrap();
    // it cannot be written: git reports it, and no object may stay
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    left_to_git(&repo, &commit(&[], &["m"]), "state");
}

#[test]
fn a_commit_in_a_linked_worktree_has_a_message_file_of_its_own() {
    let a = Repo::new("", "git worktree add -q ../w2 b");
    let args = commit(&[], &["there  ", "b "]);
    assert_eq!(a.native("../w2", &args).unwrap().status, 0);
    let file = |name: &str| fs::read(a.work().join(".git").join(name)).unwrap();
    assert_eq!(file("worktrees/w2/COMMIT_EDITMSG"), b"there\n\nb\n");
    assert_ne!(file("COMMIT_EDITMSG"), b"there\n\nb\n");
}
