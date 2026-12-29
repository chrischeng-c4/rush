//! The message of a native `git commit -m` (issue 49). The command line leaves the command to
//! the official git, so the tests call it here, in repositories that they made.

use std::fs;
use std::process::Output;

use super::switch_tests::{walk, Repo};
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

/// What a commit leaves: the files, the refs, the reflogs and every object.
fn state(repo: &Repo) -> Vec<String> {
    let mut out = repo.state();
    out.extend(repo.git_dir());
    out.push(
        repo.sh("cat .git/logs/refs/heads/main\ngit cat-file --batch-all-objects --batch-check"),
    );
    out
}

/// Every file of the repository, with its content and identity.
fn files(repo: &Repo) -> Vec<String> {
    let mut out = Vec::new();
    walk(&repo.work(), &repo.work(), true, &mut out);
    walk(&repo.work(), &repo.work().join(".git"), true, &mut out);
    out
}

/// Runs the commands natively in `a` and with the official git in `b`, and compares. A commit
/// has the hash of the one before, so the whole state is compared only at the end.
fn same_all(a: &Repo, b: &Repo, commands: &[Vec<&str>]) {
    for args in commands {
        same(a, b, args);
    }
    assert_eq!(state(a), state(b));
}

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
    for file in ["COMMIT_EDITMSG", "refs/heads/main", "logs/HEAD"] {
        let read = |repo: &Repo| String::from_utf8(repo.read(&format!(".git/{file}"))).unwrap();
        assert_eq!(read(a), read(b), "{args:?}");
    }
}

/// Rush leaves the command to the official git for this reason, and changes nothing before.
fn left_to_git(repo: &Repo, args: &[&str], why: &str) {
    let before = files(repo);
    stage("none");
    assert!(repo.native("", args).is_none(), "{args:?}");
    assert_eq!(reason(), why, "{args:?}");
    assert_eq!(files(repo), before, "{args:?}");
}

#[test]
fn a_message_is_cleaned_as_git_does() {
    let a = Repo::new("", "");
    let b = a.copy();
    let mut commands: Vec<_> = [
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
    ]
    .iter()
    .map(|messages| commit(&[], messages))
    .collect();
    commands.push(commit(&["-q"], &["quiet  ", "b"]));
    commands.push(commit(&["-mjoined  \n\n\nb"], &[]));
    commands.push(commit(&["--message=long  "], &[]));
    same_all(&a, &b, &commands);
}

#[test]
fn a_reflog_has_the_first_line_only() {
    let a = Repo::new("", "");
    let b = a.copy();
    let commands = [
        "one\ntwo  \n\nbody",
        "  a   b\tc  \n d",
        "a \r b",
        "a \u{b} \u{a0}  b",
    ]
    .map(|message| commit(&[], &[message]));
    same_all(&a, &b, &commands);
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
    assert_eq!(state(&a), state(&b));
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
        fs::write(&path, with).unwrap();
        // git stops at some of these in every command, so the settings as a whole are refused
        let why = match text {
            // `;` starts a comment, so this one is empty too
            "[core]\n\tcommentChar = ;" | "[core]\n\tcommentChar =" => "config-value",
            "[i18n]\n\tcommitEncoding\n\tcommitEncoding = utf-8" => "config-value",
            _ => "config-commit",
        };
        left_to_git(&repo, &commit(&[], &["m"]), why);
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

/// The name of the settings is in the commit, so another name is another hash (issue 277).
#[test]
fn a_name_of_the_settings_keeps_its_bytes() {
    let a = Repo::new(
        "",
        "git config user.name 鄭é\ngit config user.email 鄭@例.invalid",
    );
    let b = a.copy();
    let vars = ["AUTHOR", "COMMITTER"]
        .map(|who| ["NAME", "EMAIL"].map(|part| (format!("GIT_{who}_{part}"), String::new())));
    let args = commit(&[], &["m"]);
    let ran = a.native_with("", &args, vars.as_flattened()).unwrap();
    assert_eq!(ran.status, 0);
    b.sh(
        "unset GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL\n\
          git commit -q --allow-empty -m m",
    );
    assert_eq!(state(&a), state(&b));
}

/// Git checks the whole commit, and converts all of it.
#[test]
fn names_that_git_converts_are_left_to_git_before_any_change() {
    let repo = Repo::new("", "");
    for name in [
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
    ] {
        let temp = [(name.to_string(), "a\u{fffe}".to_string())];
        let before = files(&repo);
        let ran = repo.native_with("", &commit(&[], &["m"]), &temp);
        assert!(ran.is_none(), "{name}");
        assert_eq!(files(&repo), before, "{name}");
    }
}

#[test]
fn an_old_message_is_left_to_git_before_any_change() {
    let repo = Repo::new("", "");
    for name in [
        "SQUASH_MSG",
        "MERGE_MSG",
        "MERGE_MODE",
        "MERGE_RR",
        "AUTO_MERGE",
    ] {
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

#[test]
fn config_hooks_and_index_or_ref_hooks_are_left_to_git_before_any_change() {
    // 1. `hook.*` config
    let repo = Repo::new(
        "",
        "git config hook.chk.event post-index-change\ngit config hook.chk.command false",
    );
    left_to_git(&repo, &commit(&[], &["m"]), "hook");
    left_to_git(&repo, &commit(&["--no-verify"], &["m"]), "hook");

    // 2. Executable hook files `post-index-change` and `reference-transaction`
    for name in ["post-index-change", "reference-transaction"] {
        let repo = Repo::new("", "");
        let hook = repo.work().join(".git/hooks").join(name);
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        left_to_git(&repo, &commit(&[], &["m"]), "hook");
        left_to_git(&repo, &commit(&["--no-verify"], &["m"]), "hook");
    }
}
