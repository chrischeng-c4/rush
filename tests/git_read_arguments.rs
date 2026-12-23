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
        "diff d/",
        "diff HEAD a",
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
