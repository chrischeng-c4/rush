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
        let git = reference().unwrap_or_else(|| "/usr/bin/git".into());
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

    /// 會寫入的命令在 repo 的新副本執行，兩邊的路徑相同；讀取的命令共用一份。
    fn run(&self, slot: &str, args: &[&str], rush: bool) -> Output {
        let writes = matches!(args, ["add" | "push", ..] | ["worktree", "add", ..]);
        let dir = self.root.join(if writes { slot } else { "fx" });
        if writes {
            let copied = common::command("/bin/cp")
                .arg("-Rp")
                .arg(self.root.join("fx"))
                .arg(&dir)
                .status()
                .unwrap();
            assert!(copied.success());
        }
        let mut c = if rush {
            let mut c = self.command(Path::new(common::RUSH));
            c.args(["-c", "git \"$@\"", "git"])
                .env("RUSH_TOOL_STRICT", "1");
            c
        } else {
            self.command(&self.git)
        };
        let out = c.args(args).current_dir(dir.join("w")).output().unwrap();
        if writes {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        out
    }
}

/// 依序分給多個執行緒，回傳不是空的訊息。
fn check<T: Sync>(items: &[T], f: impl Fn(usize, &T) -> Option<String> + Sync) -> Vec<String> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..8 {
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
    let report = table::report();
    assert!(report.contains("options"), "{report}");
}

#[test]
fn every_claimed_form_runs_in_rush_and_matches_official_git() {
    let f = Fixture::new("claims");
    let compare = reference().is_some();
    // CI 的映像檔不一定有 2.54.0：仍檢查是否由 rush 執行，但要講明沒有比對。
    if !compare {
        assert!(
            std::env::var_os("CI").is_some(),
            "no git 2.54.0 to compare with: run `cargo run --example git_suite -- prepare`"
        );
        eprintln!("NOT COMPARED: no git 2.54.0 on this machine");
    }
    let wrong = check(&table::claims(), |i, c| {
        let args: Vec<&str> = c.example.split(' ').collect();
        let rush = f.run(&format!("c{i}"), &args, true);
        if rush.status.code() == Some(125) {
            return Some(format!("{}: rush does not run it", c.example));
        }
        if !compare {
            return None;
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
}

/// 反向：rush 自己處理而沒有列出的參數。
#[test]
fn every_option_that_rush_runs_is_claimed() {
    let claims = table::claims();
    let claimed: BTreeSet<table::Key> = claims.iter().map(|c| c.key.clone()).collect();
    let f = Fixture::new("reverse");
    let mut forms: Vec<(table::Key, String)> = Vec::new();
    // 有些命令的參數只在其他寫法才由 rush 處理。
    let more = ["show HEAD", "status", "rev-parse"].map(|e| {
        let command = e.split(' ').next().unwrap_or_default().to_string();
        (command, e.to_string())
    });
    let bases = claims.iter().filter(|c| c.key.1 == "-");
    let bases = bases.map(|c| (c.key.0.clone(), c.example.clone()));
    for (command, example) in bases.chain(more) {
        let rest = example[command.len()..].to_string();
        for (key, takes) in table::inventory() {
            if key.0 != command || key.1 == "-" || claimed.contains(&key) {
                continue;
            }
            let name = &key.1;
            let joined = if name.starts_with("--") { "=" } else { "" };
            let mut add =
                |form: String| forms.push((key.clone(), format!("{command} {form}{rest}")));
            if takes != "value" {
                add(name.clone());
            }
            if takes != "bool" {
                for value in ["1", "main", "all"] {
                    add(format!("{name}{joined}{value}"));
                }
            }
        }
    }
    assert!(forms.len() > 300, "{}", forms.len());
    let missing = check(&forms, |i, (key, example)| {
        let args: Vec<&str> = example.split(' ').collect();
        let out = f.run(&format!("r{i}"), &args, true);
        (out.status.code() != Some(125))
            .then(|| format!("{}\t{}\tpartial\t{example}", key.0, key.1))
    });
    assert!(
        missing.is_empty(),
        "not in claims.tsv:\n{}",
        missing.join("\n")
    );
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
}
