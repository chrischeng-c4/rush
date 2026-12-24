//! git 覆蓋表（028 第 7.1 節）：清單、範圍與宣稱都要和實際相符。
mod common;
#[allow(dead_code)]
#[path = "git_suite/runner.rs"]
mod runner;
#[allow(dead_code)]
#[path = "git_suite/table.rs"]
mod table;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Output;

const VERSION: &str = "git version 2.54.0";

/// 對照用的官方 git：快取目錄中建好的，或系統的，版本必須是 2.54.0。
fn reference() -> Option<PathBuf> {
    [
        runner::cache().join("inst/bin/git"),
        PathBuf::from("/usr/bin/git"),
    ]
    .into_iter()
    .find(|git| {
        common::command(git)
            .arg("--version")
            .output()
            .is_ok_and(|o| {
                let text = String::from_utf8_lossy(&o.stdout).into_owned();
                text.trim() == VERSION || text.starts_with(&format!("{VERSION} "))
            })
    })
}

struct Fixture {
    root: PathBuf,
    git: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new(name: &str) -> Self {
        let git = reference().expect(
            "no git 2.54.0 to compare with: run `cargo run --example git_suite -- prepare`",
        );
        let root = std::env::temp_dir().join(format!("rush-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("fx/w/dir")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let f = Fixture { root, git };
        let w = f.root.join("fx/w");
        let write = |p: &str, t: &str| std::fs::write(w.join(p), t).unwrap();
        let git = |a: &[&str]| {
            let o = f.command(&f.git).args(a).current_dir(&w).output().unwrap();
            assert!(o.status.success(), "{a:?}: {o:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        write("a.txt", "one\ntwo\n");
        write("dir/b.txt", "bee\n");
        git(&["add", "."]);
        git(&["commit", "-qm", "first"]);
        git(&["branch", "topic"]);
        write("a.txt", "one\ntwo\nthree\n");
        git(&["commit", "-qam", "second"]);
        git(&["tag", "v1"]);
        git(&["clone", "-q", "--bare", ".", "../r.git"]);
        git(&["remote", "add", "origin", "../r.git"]);
        write("dir/c.txt", "sea\n");
        git(&["add", "."]);
        git(&["commit", "-qm", "third"]);
        write("a.txt", "one\n2\nthree\n");
        write("staged", "s\n");
        git(&["add", "staged"]);
        write("new", "n\n");
        for hooks in ["fx/w/.git/hooks", "fx/r.git/hooks"] {
            std::fs::remove_dir_all(f.root.join(hooks)).unwrap();
        }
        copy(&f.root.join("fx"), &f.source());
        f
    }

    fn command(&self, program: &Path) -> std::process::Command {
        let mut c = common::command(program);
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("GIT_") {
                c.env_remove(k);
            }
        }
        for who in ["AUTHOR", "COMMITTER"] {
            c.env(format!("GIT_{who}_NAME"), "A")
                .env(format!("GIT_{who}_EMAIL"), "a@example.invalid")
                .env(format!("GIT_{who}_DATE"), "1700000000 +0000");
        }
        c.env("HOME", self.root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::null());
        c
    }

    /// 寫入命令的副本從這裡複製。沒有命令在這裡執行：讀取的命令用 `fx`，而
    /// `status` 與 `diff` 也會在其中建立 `index.lock`、換掉 `index`。
    fn source(&self) -> PathBuf {
        self.root.join("source")
    }

    /// 寫入之後的 index、refs、worktree 與檔案，由官方 git 讀出。
    fn state(&self, dir: &Path) -> Vec<u8> {
        let mut all = b"\n--- state\n".to_vec();
        for (at, args) in [
            ("w", &["ls-files", "--stage"][..]),
            ("w", &["for-each-ref"]),
            ("w", &["worktree", "list", "--porcelain"]),
            ("w", &["status", "--porcelain"]),
            ("w", &["config", "--list", "--local"]),
            ("w", &["fsck", "--no-dangling"]),
            ("r.git", &["for-each-ref"]),
            ("r.git", &["fsck", "--no-dangling"]),
        ] {
            let mut c = self.command(&self.git);
            let o = c.args(args).current_dir(dir.join(at)).output().unwrap();
            all.extend(o.stdout);
            all.extend(o.stderr);
        }
        let mut files = self.command(Path::new("/usr/bin/find"));
        files.args([".", "-name", ".git", "-prune", "-o", "-print"]);
        let found = files.current_dir(dir).output().unwrap().stdout;
        let found = String::from_utf8_lossy(&found).into_owned();
        let mut found: Vec<&str> = found.lines().filter(|l| !l.contains("r.git/")).collect();
        found.sort_unstable();
        all.extend(found.join("\n").into_bytes());
        all
    }

    /// 會寫入的命令在 `source` 的新副本執行，兩邊的路徑相同；讀取的命令共用 `fx`。
    fn run(&self, slot: &str, args: &[&str], rush: bool) -> Output {
        let writes = matches!(
            args,
            [
                "add" | "push" | "commit" | "switch" | "checkout" | "fetch",
                ..
            ] | ["worktree", "add" | "remove", ..]
        );
        let dir = self.root.join(if writes { slot } else { "fx" });
        if writes {
            copy(&self.source(), &dir);
        }
        let mut c = if rush {
            let mut c = self.command(Path::new(common::RUSH));
            c.args(["-c", "git \"$@\"", "git"])
                .env("RUSH_TOOL_STRICT", "1");
            c
        } else {
            self.command(&self.git)
        };
        let mut out = c.args(args).current_dir(dir.join("w")).output().unwrap();
        if writes {
            out.stdout.extend(self.state(&dir));
            std::fs::remove_dir_all(&dir).unwrap();
        }
        out
    }
}

/// 不啟動 `cp`：反向檢查要複製上千次。
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let next = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &next);
        } else {
            std::fs::copy(e.path(), next).unwrap();
        }
    }
}

/// 每個檔案與目錄的修改時間。目錄中建了又刪的檔案（例如 `index.lock`）也看得出來。
fn modified(path: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let meta = std::fs::symlink_metadata(path).unwrap();
    let mut all = vec![(path.to_path_buf(), meta.modified().unwrap())];
    if meta.is_dir() {
        for e in std::fs::read_dir(path).unwrap() {
            all.extend(modified(&e.unwrap().path()));
        }
    }
    all.sort();
    all
}

/// 複製的來源在測試期間不能有任何改動，否則同時進行的複製會讀到做到一半的內容。
fn assert_untouched(path: &Path, before: &[(PathBuf, std::time::SystemTime)]) {
    let after = modified(path);
    let changed: BTreeSet<&PathBuf> = before
        .iter()
        .filter(|e| !after.contains(e))
        .chain(after.iter().filter(|e| !before.contains(e)))
        .map(|e| &e.0)
        .collect();
    assert!(
        changed.is_empty(),
        "a command changed what is copied: {changed:#?}"
    );
}

/// 依序分給多個執行緒，回傳不是空的訊息。
fn check<T: Sync>(items: &[T], f: impl Fn(usize, &T) -> Option<String> + Sync) -> Vec<String> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        let half = std::thread::available_parallelism().map_or(4, |n| n.get() / 2);
        for _ in 0..half.clamp(4, 16) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(item) = items.get(i) else { return };
                if let Some(m) = f(i, item) {
                    out.lock().unwrap().push(m);
                }
            });
        }
    });
    let mut out = out.into_inner().unwrap();
    out.sort();
    out
}

#[test]
fn every_command_has_a_scope_and_every_claim_is_in_the_inventory() {
    let (all, scope) = (table::inventory(), table::scope());
    let listed: BTreeSet<&String> = all
        .keys()
        .filter(|k| k.1 == "-" && !k.0.contains(' '))
        .map(|k| &k.0)
        .collect();
    assert_eq!(listed, scope.keys().collect::<BTreeSet<_>>());
    assert_eq!(listed.len(), 187);
    for s in scope.values() {
        assert!(
            ["support", "excluded", "internal"].contains(&s.as_str()),
            "{s}"
        );
    }
    let mut seen = BTreeSet::new();
    for c in table::claims() {
        assert!(
            all.contains_key(&c.key),
            "not in the inventory: {:?}",
            c.key
        );
        assert!(seen.insert(c.key.clone()), "twice: {:?}", c.key);
        assert!(
            c.status == "partial" || c.status.starts_with('#'),
            "{:?}: {}",
            c.key,
            c.status
        );
        // 例子必須用到它宣稱的指令與參數。
        let args: Vec<&str> = c.example.split(' ').collect();
        let path: Vec<&str> = c.key.0.split(' ').collect();
        assert_eq!(args[..path.len()], path[..], "{}", c.example);
        let long = c.key.1.starts_with("--");
        assert!(
            c.key.1 == "-"
                || args
                    .iter()
                    .any(|a| a.split('=').next() == Some(&c.key.1)
                        || (!long && a.starts_with(&c.key.1))),
            "{:?}: {}",
            c.key,
            c.example
        );
    }
    // 清單必須和實際的 2.54.0 相同，不能只和自己比。
    let git = reference().expect("run `cargo run --example git_suite -- prepare`");
    let real = table::commands(&git);
    assert_eq!(listed, real.iter().collect::<BTreeSet<_>>());
    let source = runner::cache().join("src");
    if git.starts_with(runner::cache()) {
        assert!(
            source.join("Documentation").is_dir(),
            "the reference build has no Documentation: run `prepare` again"
        );
        let fresh = table::generate(&git, &source).unwrap();
        let saved = std::fs::read_to_string(table::root().join("inventory.tsv")).unwrap();
        assert!(fresh == saved, "inventory.tsv is stale: run `generate`");
    }
    let report = table::report();
    assert!(report.contains("options"), "{report}");
}

#[test]
fn every_claimed_form_runs_in_rush_and_matches_official_git() {
    let f = Fixture::new("claims");
    let source = modified(&f.source());
    let wrong = check(&table::claims(), |i, c| {
        let args: Vec<&str> = c.example.split(' ').collect();
        let rush = f.run(&format!("c{i}"), &args, true);
        if rush.status.code() == Some(125) {
            return Some(format!("{}: rush does not run it", c.example));
        }
        let git = f.run(&format!("c{i}"), &args, false);
        let same = rush == git;
        match (same, c.status.as_str()) {
            (true, "partial") => None,
            (true, issue) => Some(format!("{}: matches now, remove {issue}", c.example)),
            (false, "partial") => Some(format!("{}\n  git:  {git:?}\n  rush: {rush:?}", c.example)),
            (false, _) => None,
        }
    });
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_untouched(&f.source(), &source);
}

/// 16 個命令的基本形式，逐一加上清單中的參數。
const BASES: [&str; 23] = [
    "rev-parse",
    "rev-parse HEAD",
    "ls-files",
    "ls-tree HEAD",
    "branch",
    "status",
    "status --short",
    "show HEAD",
    "show -s HEAD",
    "show HEAD:a.txt",
    "diff",
    "log",
    "grep one",
    "add new",
    "commit -m x",
    "switch topic",
    "checkout topic",
    "worktree list",
    "worktree add ../wt topic",
    "worktree remove ../wt",
    "fetch origin",
    "push origin main",
    "push",
];

/// 每個參數試的值：一般的值，加上該參數認得的值。
fn values(name: &str) -> Vec<&'static str> {
    let mut v = vec!["1", "main", "all"];
    v.extend(match name {
        "--pretty" | "--format" => &["oneline", "short", "raw", "%h", "format:%h"][..],
        "--color" | "--decorate" => &["always", "never", "auto", "short"],
        "--date" => &["iso", "short", "raw"],
        "--diff-filter" => &["M"],
        "--porcelain" => &["v1", "v2"],
        "--untracked-files" | "-u" | "--ignored" => &["no", "normal", "matching"],
        "--diff-algorithm" => &["myers", "histogram"],
        "--abbrev-ref" => &["strict", "loose"],
        "--sort" => &["refname", "-committerdate"],
        "--author" | "--grep" | "-e" | "-S" | "-G" => &["A", "one"],
        "--since" | "--until" | "--after" | "--before" => &["2020-01-01"],
        _ => &[],
    });
    v
}

/// 反向：rush 自己處理而沒有列出的參數。
#[test]
fn every_option_that_rush_runs_is_claimed() {
    let claims = table::claims();
    let claimed: BTreeSet<table::Key> = claims.iter().map(|c| c.key.clone()).collect();
    let f = Fixture::new("reverse");
    let source = modified(&f.source());
    let mut forms: Vec<(table::Key, String)> = Vec::new();
    for example in BASES {
        let path = example.split(' ').take(if example.starts_with("worktree") {
            2
        } else {
            1
        });
        let command = path.collect::<Vec<_>>().join(" ");
        let rest = example[command.len()..].to_string();
        forms.push(((command.clone(), "-".into()), example.to_string()));
        for (key, takes) in table::inventory() {
            // `worktree` 的參數在清單中屬於各子指令。
            if key.0 != command || key.1 == "-" || claimed.contains(&key) {
                continue;
            }
            let name = &key.1;
            let joined = if name.starts_with("--") { "=" } else { "" };
            let mut add = |form: String| {
                forms.push((key.clone(), format!("{command} {form}{rest}")));
            };
            if takes != "value" {
                add(name.clone());
            }
            if takes != "bool" {
                for value in values(name) {
                    add(format!("{name}{joined}{value}"));
                }
            }
        }
    }
    forms.retain(|(key, _)| !claimed.contains(key));
    assert!(forms.len() > 300, "{}", forms.len());
    let start = std::time::Instant::now();
    let missing = check(&forms, |i, (key, example)| {
        let args: Vec<&str> = example.split(' ').collect();
        let out = f.run(&format!("r{i}"), &args, true);
        (out.status.code() != Some(125))
            .then(|| format!("{}\t{}\tpartial\t{example}", key.0, key.1))
    });
    eprintln!("{} forms in {:?}", forms.len(), start.elapsed());
    assert!(
        missing.is_empty(),
        "not in claims.tsv:\n{}",
        missing.join("\n")
    );
    assert_untouched(&f.source(), &source);
}

#[test]
fn option_headings_are_read() {
    let o = |h: &str| {
        table::option(h)
            .into_iter()
            .map(|(n, t)| format!("{n}:{t}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(o("`--tool=<tool>`::"), "--tool:value");
    assert_eq!(o("--keep[=<msg>]::"), "--keep:optional");
    assert_eq!(o("`-O<orderfile>`::"), "-O:value");
    assert_eq!(o("-o <index-file>::"), "-o:value");
    assert_eq!(o("--[no-]progress"), "--progress:bool --no-progress:bool");
    assert_eq!(o("`<path>`::"), "");
    assert_eq!(o("--term-{new,old}"), "");
    let all: Vec<String> = table::mentions("git diff [<options>] [--cached|--staged] [-- <p>]")
        .iter()
        .map(|m| o(m))
        .collect();
    assert_eq!(all, ["--cached:bool", "--staged:bool", ""]);
}
