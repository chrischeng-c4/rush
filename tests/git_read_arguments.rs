//! Issues 221 and 234: a word that is no revision and no file is an error, not an empty result.
//! rush is compared with the official git for each combination of words.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{run_in, Out, RUSH};

const GIT: &str = "/usr/bin/git";
const VARS: [(&str, &str); 11] = [
    // rush leaves a command to the git in PATH: the same one, as the texts depend on the version
    ("PATH", "/usr/bin:/bin"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("LC_ALL", "C"),
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@t.invalid"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@t.invalid"),
    ("GIT_AUTHOR_DATE", "1700000000 +0000"),
    ("GIT_COMMITTER_DATE", "1700000000 +0000"),
];

struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> Out {
    run_in(dir, GIT, args, None, &VARS)
}

fn rush(dir: &Path, args: &[&str], more: &[(&str, &str)]) -> Out {
    let words: Vec<String> = args.iter().map(|a| format!("'{a}'")).collect();
    let command = format!("git {}", words.join(" "));
    run_in(
        dir,
        RUSH,
        &["-c", &command],
        None,
        &[&VARS[..], more].concat(),
    )
}

/// `a`, `d/x` and `both` are changed, `gone` is deleted and `u` is not tracked. `both` is a
/// branch too, and `tag` is the first of the two commits.
fn repo() -> Repo {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rush-read-args-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("d")).unwrap();
    let r = Repo(fs::canonicalize(dir).unwrap());
    let ok = |args: &[&str]| assert_eq!(git(&r.0, args).code, 0, "{args:?}");
    let write = |name: &str, text: &str| fs::write(r.0.join(name), text).unwrap();
    ok(&["init", "-q", "-b", "main"]);
    for name in ["a", "d/x", "gone", "both"] {
        write(name, "x 1\n");
    }
    std::os::unix::fs::symlink("d", r.0.join("ln")).unwrap();
    ok(&["add", "."]);
    ok(&["commit", "-qm", "one"]);
    ok(&["tag", "tag"]);
    write("a", "x 2\n");
    ok(&["commit", "-qam", "two"]);
    ok(&["branch", "both"]);
    for name in ["a", "d/x", "both", "u"] {
        write(name, "x 3\n");
    }
    fs::remove_file(r.0.join("gone")).unwrap();
    r
}

/// Runs each command with git and with rush, and returns the ones that are different.
fn different(dir: &Path, cases: &[Vec<&str>]) -> Vec<String> {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut bad = Vec::new();
        while let Some(args) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
            let (want, got) = (git(dir, args), rush(dir, args, &[]));
            if (want.code, &want.stdout, &want.stderr) != (got.code, &got.stdout, &got.stderr) {
                bad.push(format!(
                    "{}: git {}, rush {}",
                    args.join(" "),
                    want.code,
                    got.code
                ));
            }
        }
        bad
    };
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..4).map(|_| s.spawn(work)).collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect()
    })
}

fn with<'a>(command: &'a str, words: &[&'a str]) -> Vec<&'a str> {
    command.split(' ').chain(words.iter().copied()).collect()
}

const WORDS: [&str; 11] = [
    "HEAD", "both", "tag", "a", "d", "d/", "a/", "gone", "u", "nonesuch", "ln/x",
];

#[test]
fn revisions_and_paths_are_told_apart_as_in_git() {
    let r = repo();
    let mut cases = Vec::new();
    for command in ["diff", "diff --cached --stat", "grep x"] {
        cases.push(with(command, &["--"]));
        for x in WORDS {
            cases.push(with(command, &[x]));
            cases.push(with(command, &[x, "--"]));
            cases.push(with(command, &["--", x]));
            // the words are sorted in the same way with `--cached`
            for y in WORDS.iter().filter(|_| !command.contains("--cached")) {
                cases.push(with(command, &[x, y]));
            }
            cases.push(with(command, &["HEAD", "--", x]));
            cases.push(with(command, &["tag", "HEAD", x]));
            cases.push(with(command, &["tag..HEAD", x]));
            cases.push(with(command, &[x, "tag..HEAD"]));
        }
    }
    for command in [
        "log --format=%s",
        "log --oneline -1",
        "show --name-only --format=%s",
        "ls-files",
    ] {
        for x in WORDS {
            cases.push(with(command, &[x]));
            cases.push(with(command, &[x, "--"]));
            cases.push(with(command, &["--", x]));
        }
    }
    let bad = different(&r.0, &cases);
    assert!(
        bad.is_empty(),
        "{} of {}:\n{}",
        bad.len(),
        cases.len(),
        bad.join("\n")
    );
    // names are relative to the folder
    let cases: Vec<_> = ["x", "a", "d/x", "both", "HEAD", "../a", "."]
        .iter()
        .flat_map(|x| {
            [
                with("diff", &[x]),
                with("grep x", &[x]),
                with("log --format=%s", &[x]),
            ]
        })
        .collect();
    let bad = different(&r.0.join("d"), &cases);
    assert!(bad.is_empty(), "in a folder:\n{}", bad.join("\n"));
}

#[test]
fn a_file_with_the_name_of_a_revision() {
    let r = repo();
    fs::write(r.0.join("HEAD"), "x\n").unwrap();
    let cases: Vec<_> = [
        "diff",
        "log --format=%s",
        "show --name-only",
        "grep x",
        "rev-parse",
        "ls-tree",
    ]
    .iter()
    .flat_map(|c| {
        [
            with(c, &["HEAD"]),
            with(c, &["HEAD", "--"]),
            with(c, &["main"]),
        ]
    })
    .collect();
    let bad = different(&r.0, &cases);
    assert!(bad.is_empty(), "{}", bad.join("\n"));

    // the folder of a bare repository has a file `HEAD`, which does not count
    let bare = r.0.join("bare.git");
    let args = ["clone", "-q", "--bare", ".", bare.to_str().unwrap()];
    assert_eq!(git(&r.0, &args).code, 0);
    let cases = [
        with("log --format=%s", &["HEAD"]),
        with("diff --name-only", &["tag", "HEAD"]),
    ];
    let bad = different(&bare, &cases);
    assert!(bad.is_empty(), "bare: {}", bad.join("\n"));
    assert_eq!(
        rush(&bare, &cases[0], &[("RUSH_TOOL_STRICT", "1")]).stdout,
        "two\none\n"
    );
}

#[test]
fn a_short_name_needs_one_revision_and_a_format_a_known_name() {
    let r = repo();
    let mut cases = Vec::new();
    for words in [
        "",
        "HEAD",
        "HEAD tag",
        "HEAD nonesuch",
        "--git-dir",
        "--show-toplevel HEAD",
        "-q HEAD HEAD",
    ] {
        for option in ["--short", "--short=9", "--verify"] {
            let words: Vec<&str> = words.split(' ').filter(|w| !w.is_empty()).collect();
            cases.push(with("rev-parse", &[&[option], &words[..]].concat()));
        }
    }
    for name in [
        "", "foo", "one", "o", "for", "format", "tformat:", "ONELINE", "100%", "oneline", "raw",
    ] {
        for option in ["--format", "--pretty"] {
            let option: &'static str = format!("{option}={name}").leak();
            cases.push(with("log -2", &[option]));
            cases.push(with("show --no-patch", &[option]));
        }
    }
    let bad = different(&r.0, &cases);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// `git show --format= --name-only` is a list of files, with no empty lines before it.
#[test]
fn a_format_has_the_line_ends_of_git() {
    let r = repo();
    let ok = |args: &[&str]| assert_eq!(git(&r.0, args).code, 0, "{args:?}");
    ok(&["branch", "last"]);
    ok(&["commit", "-q", "--allow-empty", "-m", "no files\n\nbody"]);
    let mut cases = Vec::new();
    for format in [
        "",
        "tformat:",
        "format:",
        "%s",
        "format:%s",
        "tformat:%h",
        "format:%b",
        "%b",
        "format:%s%n",
        "short",
    ] {
        for option in ["--format", "--pretty"] {
            let option: &'static str = format!("{option}={format}").leak();
            for command in ["log", "log -1", "log -0", "log tag..last"] {
                cases.push(with(command, &[option]));
            }
            for command in ["show -s", "show --name-only", "show --stat"] {
                for rev in ["HEAD", "last", "tag"] {
                    cases.push(with(command, &[option, rev]));
                }
            }
        }
    }
    let bad = different(&r.0, &cases);
    assert!(
        bad.is_empty(),
        "{} of {}:\n{}",
        bad.len(),
        cases.len(),
        bad.join("\n")
    );
}

/// An option after the first path is an error. `rev-parse` counts what comes after `--short`.
#[test]
fn the_order_of_options_and_words() {
    let r = repo();
    let mut cases = Vec::new();
    for option in ["--stat", "--name-only", "--name-status", "--cached", "-U1"] {
        for words in [
            &["a"][..],
            &["HEAD"],
            &["HEAD", "a"],
            &["tag", "HEAD"],
            &["-U3"],
            &["--stat"],
            &["--name-only"],
        ] {
            cases.push([&["diff"], words, &[option]].concat());
            cases.push([&["diff"], words, &[option, "--", "d"]].concat());
            cases.push([&["diff"], words, &[option, "d"]].concat());
        }
    }
    for words in [
        "x -n",
        "x a -n",
        "x -n a",
        "x -n -- a",
        "-e x -n",
        "-e x a -n",
        "-e x -n a",
        "x a -l d",
        "x -",
        "-",
    ] {
        cases.push(with("grep", &words.split(' ').collect::<Vec<_>>()));
    }
    for option in ["--short", "--short=5", "--verify", "-q --verify"] {
        for words in [
            "HEAD {}",
            "{} HEAD --git-dir",
            "--git-dir {} HEAD",
            "HEAD {} HEAD",
            "--git-dir {} nonesuch",
            "{} nonesuch --git-dir",
        ] {
            let words: &'static str = words.replace("{}", option).leak();
            cases.push(with("rev-parse", &words.split(' ').collect::<Vec<_>>()));
        }
    }
    for word in ["^HEAD", "tag..HEAD", "HEAD..", "tag...HEAD"] {
        cases.push(with("rev-parse --verify -q", &[word]));
        cases.push(with("rev-parse --short -q", &[word]));
    }
    fs::write(r.0.join("-"), "x\n").unwrap();
    cases.push(with("grep -e x", &["-"]));
    let absent = "1234567890123456789012345678901234567890";
    cases.push(with("rev-parse --verify -q", &[absent]));
    for words in [
        "--stat -s",
        "-s --stat",
        "--name-only -s",
        "--name-only --stat",
        "--stat --name-only",
    ] {
        for format in ["--format=%s", "--pretty=", "--oneline"] {
            cases.push(with(
                "show",
                &[&words.split(' ').collect::<Vec<_>>()[..], &[format]].concat(),
            ));
        }
    }
    let bad = different(&r.0, &cases);
    assert!(
        bad.is_empty(),
        "{} of {}:\n{}",
        bad.len(),
        cases.len(),
        bad.join("\n")
    );
}

/// Paths that are not plain names: magic (`:!a`), `//`, `/./` and a backslash.
#[test]
fn a_path_with_a_special_spelling() {
    let r = repo();
    std::os::unix::fs::symlink("nowhere", r.0.join("dangling")).unwrap();
    let mut cases = Vec::new();
    for path in [
        ":!a", ":^a", ":/a", ":a", "d//x", "d/./x", "d/.", ".//a", "./d//", "d//", "\\a",
        "dangling", "./",
    ] {
        for command in ["diff", "diff --stat --", "grep x", "grep x --", "ls-files"] {
            cases.push(with(command, &[path]));
        }
        cases.push(with("grep x -- .", &[path]));
    }
    let bad = different(&r.0, &cases);
    assert!(
        bad.is_empty(),
        "{} of {}:\n{}",
        bad.len(),
        cases.len(),
        bad.join("\n")
    );
}

/// `sub/` is the entry of a submodule too, also one that is not checked out. A folder that
/// is deleted, or has taken the place of a file, is one as well.
#[test]
fn a_path_with_a_slash_at_the_end() {
    let r = repo();
    let ok = |args: &[&str]| assert_eq!(git(&r.0, args).code, 0, "{args:?}");
    let head = git(&r.0, &["rev-parse", "HEAD"]).stdout;
    let link = format!("160000,{},sub", head.trim());
    ok(&["update-index", "--add", "--cacheinfo", &link]);
    fs::create_dir(r.0.join("sub")).unwrap();
    ok(&["commit", "-qm", "a submodule"]);
    ok(&["rm", "-q", "--cached", "sub", "a"]);
    fs::remove_file(r.0.join("a")).unwrap();
    for name in ["a", "sub"] {
        fs::create_dir_all(r.0.join(name)).unwrap();
        fs::write(r.0.join(name).join("f"), "x\n").unwrap();
    }
    ok(&["add", "a/f", "sub/f"]);
    ok(&["commit", "-qm", "folders"]);
    fs::remove_dir_all(r.0.join("d")).unwrap();
    let mut cases = Vec::new();
    let check = |cases: &[Vec<&str>], what: &str| {
        let bad = different(&r.0, cases);
        assert!(
            bad.is_empty(),
            "{what}, {} of {}:\n{}",
            bad.len(),
            cases.len(),
            bad.join("\n")
        );
    };
    for path in [
        "sub/",
        "./sub/",
        "sub",
        "a/",
        "a",
        "d/",
        "d",
        "gone/",
        "ln/",
        "nonesuch/",
    ] {
        for command in [
            "ls-files",
            "ls-files -s --",
            "grep x --",
            "diff --name-status",
            "diff --name-status --",
            "diff --name-status HEAD~1 HEAD --",
            "diff --name-status HEAD~2 HEAD~1 --",
            "diff --name-status HEAD~1 --",
            "diff --cached --name-status HEAD~1 --",
        ] {
            cases.push(with(command, &[path]));
        }
    }
    check(&cases, "folders");
    let strict = [("RUSH_TOOL_STRICT", "1")];
    let args = with("diff --name-status HEAD~1 HEAD --", &["d/", "a/"]);
    assert_eq!(rush(&r.0, &args, &strict).stdout, "A\ta/f\n");
    // the submodule is in the index, and only an empty folder is there
    ok(&["reset", "-q", "--hard", "HEAD~1"]);
    fs::create_dir_all(r.0.join("sub")).unwrap();
    check(&cases, "a submodule");
    assert_eq!(
        rush(&r.0, &with("ls-files", &["sub/"]), &strict).stdout,
        "sub\n"
    );
}

/// A file that becomes a link, or a submodule that becomes a file, is `T` in git and not `M`.
#[test]
fn a_change_of_the_type() {
    let r = repo();
    let ok = |args: &[&str]| assert_eq!(git(&r.0, args).code, 0, "{args:?}");
    let head = git(&r.0, &["rev-parse", "HEAD"]).stdout;
    let link = format!("160000,{},sub", head.trim());
    ok(&["reset", "-q", "--hard"]);
    ok(&["update-index", "--add", "--cacheinfo", &link]);
    fs::create_dir(r.0.join("sub")).unwrap();
    ok(&["commit", "-qm", "a submodule"]);
    let mut cases = Vec::new();
    for command in [
        "diff --name-status",
        "diff --name-only",
        "diff --stat",
        "diff --cached --name-status",
        "diff --name-status HEAD",
        "diff --name-status HEAD~1 HEAD",
        "diff --name-status HEAD~1",
        "show --name-only --format=%s",
        "show --stat --format=%s",
    ] {
        cases.push(with(command, &[]));
        for path in ["sub", "sub/", "a", "ln"] {
            cases.push(with(command, &["--", path]));
        }
    }
    let check = |what: &str| {
        let bad = different(&r.0, &cases);
        assert!(
            bad.is_empty(),
            "{what}, {} of {}:\n{}",
            bad.len(),
            cases.len(),
            bad.join("\n")
        );
    };
    fs::remove_dir(r.0.join("sub")).unwrap();
    check("no folder");
    fs::write(r.0.join("sub"), "x\n").unwrap();
    fs::remove_file(r.0.join("a")).unwrap();
    std::os::unix::fs::symlink("both", r.0.join("a")).unwrap();
    fs::remove_file(r.0.join("ln")).unwrap();
    fs::write(r.0.join("ln"), "x\n").unwrap();
    check("in the working tree");
    ok(&["add", "-A"]);
    check("in the index");
    ok(&["commit", "-qm", "types"]);
    check("in a commit");
}

/// The message of a commit: an empty line has four spaces, a tab becomes spaces.
#[test]
fn the_message_is_indented_as_in_git() {
    let r = repo();
    let tree = git(&r.0, &["write-tree"]).stdout;
    let mut cases = Vec::new();
    for message in [
        "one",
        "one\n\nbody\n",
        "one\n\n\n\nbody\n\nmore\n\n",
        "one\ntwo\n\nbody\n",
        "one  \n \nbody  \n \t \nend\n",
        "\n\none\n\nbody\n",
        "one\n\n\ttab\n  a\tb\n",
        "one\ttab\n",
        "one\n\n\u{4e2d}\ttab\n",
        " lead\n\nbody\n",
        "one\n\nbody",
        "\n \none\t\ntwo \n \n\n  body\n\n\n",
        "one\r\n\r\nbody\r\n",
        "one\n\nx\u{1b}[0m\ty\na\rb\tc\n",
        "one\n\u{c}\nbody\n",
        "one\n\u{a0}\nbody\n",
        "",
        "\n",
    ] {
        let args = ["commit-tree", tree.trim(), "-p", "HEAD"];
        let made = run_in(&r.0, GIT, &args, Some(message), &VARS);
        let id: &'static str = made.stdout.trim().to_string().leak();
        assert_eq!(id.len(), 40, "{message:?}: {}", made.stderr);
        for format in [
            "--format=medium",
            "--format=short",
            "--format=full",
            "--format=fuller",
            "--format=<%s><%b><%B>",
        ] {
            cases.push(with("log -2", &[format, id]));
            cases.push(with("show -s", &[format, id]));
        }
        cases.push(with("log -2", &[id]));
        cases.push(with("show --stat", &[id]));
    }
    let bad = different(&r.0, &cases);
    assert!(
        bad.is_empty(),
        "{} of {}:\n{}",
        bad.len(),
        cases.len(),
        bad.join("\n")
    );
    git(
        &r.0,
        &["commit", "-q", "--allow-empty", "-m", "one\n\nbody"],
    );
    let got = rush(&r.0, &["log", "-1"], &[("RUSH_TOOL_STRICT", "1")]);
    let want = "    one\n    \n    body\n";
    assert!(got.stdout.ends_with(want), "{:?}", got.stdout);
}

/// The usual forms are still done by rush: strict mode refuses to start git.
#[test]
fn the_usual_forms_stay_native() {
    let r = repo();
    for line in [
        "diff",
        "diff HEAD",
        "diff tag HEAD",
        "diff tag..HEAD",
        "diff a",
        "diff a d",
        "diff ln",
        "diff d/",
        "diff HEAD a",
        "diff HEAD --stat a",
        "diff tag HEAD -- gone/",
        "rev-parse --show-toplevel --short HEAD",
        "diff HEAD -- gone",
        "diff --stat -- nonesuch",
        "diff tag HEAD -- a d/",
        // not the whole repository: a link is left to git
        "grep x a d",
        "grep -n x -- d/",
        "log --oneline -5 HEAD",
        "log --format=%h tag..HEAD",
        "show --stat HEAD",
        "show --format= --name-only HEAD",
        "log --pretty=format:%h",
        "show HEAD:a",
        "ls-files d/",
        "rev-parse --short HEAD",
    ] {
        let args = with(line, &[]);
        let got = rush(&r.0, &args, &[("RUSH_TOOL_STRICT", "1")]);
        let want = git(&r.0, &args);
        assert_eq!((got.code, &got.stdout), (want.code, &want.stdout), "{line}");
    }
}

/// Issue 238: `column.ui` and `column.<command>` can put a list in columns. The output of
/// these tests is no terminal, so `auto` changes nothing. A mode that git does not know is an
/// error, also when a later setting is valid.
#[test]
fn column_settings_give_what_git_gives() {
    let r = repo();
    for name in ["b1", "b2", "b3", "b4"] {
        assert_eq!(git(&r.0, &["branch", name]).code, 0);
        assert_eq!(git(&r.0, &["tag", &format!("t{name}")]).code, 0);
        fs::write(r.0.join(format!("new-{name}")), "x").unwrap();
    }
    let config = r.0.join(".git/config");
    let before = fs::read_to_string(&config).unwrap();
    let mut failures = Vec::new();
    let mut check = |column: &str, commands: &[&[&str]]| {
        fs::write(&config, format!("{before}[column]\n{column}\n")).unwrap();
        for args in commands {
            let (want, got) = (git(&r.0, args), rush(&r.0, args, &[]));
            if (want.code, &want.stdout, &want.stderr) != (got.code, &got.stdout, &got.stderr) {
                failures.push(format!(
                    "{column:?} {args:?}: git {} {:?}, rush {} {:?}",
                    want.code, want.stdout, got.code, got.stdout
                ));
            }
        }
    };
    for column in [
        "ui = column,dense",
        "ui = row",
        "ui = auto",
        "ui",
        "ui = nosuchmode\nui = never",
        "ui = always\nbranch = never",
        "branch = never\nui = always",
        "branch = always",
    ] {
        check(column, &[&["branch"]]);
    }
    for column in ["ui = always", "ui = nosuchmode"] {
        check(
            column,
            &[
                &["branch", "-a"],
                &["branch", "--show-current"],
                &["status", "--short"],
                &["tag"],
                &["log", "-1", "--format=%s"],
            ],
        );
    }
    check(
        "status = nosuchmode",
        &[&["status", "--short"], &["branch"]],
    );
    check("status = always", &[&["status", "--short"], &["status"]]);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
