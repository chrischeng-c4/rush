//! 用官方 git 的測試套件測 rush（028 第 7.2 節）。只用標準函式庫。
//!
//! 同一個執行檔有三種角色：執行工具、測試呼叫的 `git`（包裝程式），以及 rush
//! 不處理時呼叫的 `git`（記錄後執行官方 git）。後兩者以環境變數區分。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const VERSION: &str = "2.54.0";
pub const SHA256: &str = "f689162364c10de79ef89aa8dbf48731eb057e34edbbd20aca510ce0154681a3";
const URL: &str = "https://mirrors.edge.kernel.org/pub/software/scm/git/git-2.54.0.tar.xz";

const LOG: &str = "RUSHSUITE_LOG";
const RUSH: &str = "RUSHSUITE_RUSH";
const GIT: &str = "RUSHSUITE_GIT";
/// 由包裝程式設定：下一個 `git` 是 rush 交出來的。
const CEILING: &str = "RUSHSUITE_CEILING";
const HANDED: &str = "RUSHSUITE_HANDED";
const HIDDEN: &str = "RUSHSUITE_HIDDEN_";

/// 只供測試框架與 `init`／`clone` 使用的變數：不改變 rush 處理的命令的結果，
/// 但 rush 看到不認得的 `GIT_*` 就全部交給官方 git。交給官方 git 時會還原。
/// `GIT_CEILING_DIRECTORIES` 只在值是測試框架自己設定的（`ceiling`）時才算。
pub fn harness_variable(name: &str, value: &str, ceiling: &str) -> bool {
    name.starts_with("GIT_TEST_")
        || (name == "GIT_CEILING_DIRECTORIES" && value == ceiling)
        || matches!(
            name,
            "GIT_ATTR_NOSYSTEM"
                | "GIT_BUILD_DIR"
                | "GIT_DEFAULT_HASH"
                | "GIT_DEFAULT_REF_FORMAT"
                | "GIT_EXEC_PATH"
                | "GIT_MERGE_VERBOSITY"
                | "GIT_SOURCE_DIR"
                | "GIT_TEMPLATE_DIR"
                | "GIT_TRACE2_EVENT_NESTING"
                | "GIT_TRACE_BARE"
        )
}

/// 全域選項之後的子命令；沒有時是第一個引數（例如 `--version`）。
pub fn subcommand(args: &[String]) -> String {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix"
            | "--config-env" | "--attr-source" => i += 2,
            _ if a.starts_with('-') => i += 1,
            _ => return a.clone(),
        }
    }
    args.first().cloned().unwrap_or_else(|| "-".into())
}

/// 不是由執行工具啟動時回傳；否則不回傳。
pub fn act_as_git() {
    let Some(log) = std::env::var_os(LOG) else {
        return;
    };
    let handed = std::env::var_os(HANDED).is_some();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let text: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let sub = subcommand(&text).replace(['\t', '\n'], " ");
    let line = format!("{}\t{sub}\n", if handed { "official" } else { "call" });
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(log)
    {
        let _ = f.write_all(line.as_bytes());
    }
    let mut cmd;
    if handed {
        cmd = Command::new(std::env::var_os(GIT).expect("official git"));
        cmd.args(&args).env_remove(HANDED);
        for (k, v) in std::env::vars_os() {
            if let Some(name) = k.to_str().and_then(|k| k.strip_prefix(HIDDEN)) {
                cmd.env(name, v).env_remove(&k);
            }
        }
    } else {
        let ceiling = std::env::var(CEILING).unwrap_or_default();
        cmd = Command::new(std::env::var_os(RUSH).expect("rush"));
        cmd.args(["-c", "git \"$@\"", "git"])
            .args(&args)
            .env(HANDED, "1");
        for (k, v) in std::env::vars_os() {
            let value = v.to_string_lossy();
            if let Some(name) = k.to_str().filter(|k| harness_variable(k, &value, &ceiling)) {
                cmd.env(format!("{HIDDEN}{name}"), v).env_remove(&k);
            }
        }
    }
    let e = cmd.exec();
    eprintln!("git_suite: {e}");
    std::process::exit(127);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    Skip,
    /// 官方已知會失敗的項目。
    Known,
}

/// TAP 輸出：項目編號與結果。
pub fn parse_tap(text: &str) -> BTreeMap<u32, Outcome> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let (ok, rest) = if let Some(r) = line.strip_prefix("not ok ") {
            (false, r)
        } else if let Some(r) = line.strip_prefix("ok ") {
            (true, r)
        } else {
            continue;
        };
        let number: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Ok(n) = number.parse() else { continue };
        let outcome = if rest.contains("# TODO known breakage") {
            Outcome::Known
        } else if rest.contains("# skip") {
            Outcome::Skip
        } else if ok {
            Outcome::Pass
        } else {
            Outcome::Fail
        };
        out.insert(n, outcome);
    }
    out
}

/// 測試有沒有跑到最後（最後一行是 `1..N`，N 等於項目數）。
pub fn complete(text: &str, results: &BTreeMap<u32, Outcome>) -> bool {
    text.lines()
        .rev()
        .find_map(|l| l.strip_prefix("1.."))
        .and_then(|l| l.split_whitespace().next()?.parse::<usize>().ok())
        .is_some_and(|n| n == results.len())
}

#[derive(Debug, Default, Clone)]
pub struct Report {
    pub script: String,
    pub total: usize,
    pub passed: usize,
    /// 官方通過而 rush 失敗的項目。
    pub failed: Vec<u32>,
    pub skipped: usize,
    /// 官方也沒有通過的項目，不算 rush 的問題。
    pub official_failed: usize,
    /// 受測命令：呼叫次數與交給官方 git 的次數。
    pub calls: usize,
    pub handed: usize,
    /// 準備測試用的其他命令。
    pub other_calls: usize,
    pub other_handed: usize,
    pub note: String,
}

impl Report {
    /// 由 rush 通過：沒有失敗，而且受測命令一次都沒有交出去。
    pub fn by_rush(&self) -> bool {
        self.note.is_empty()
            && self.total > 0
            && self.failed.is_empty()
            && self.calls > 0
            && self.handed == 0
    }
}

pub fn judge(
    script: &str,
    tested: &[String],
    official: &BTreeMap<u32, Outcome>,
    rush: &BTreeMap<u32, Outcome>,
    log: &str,
) -> Report {
    let mut r = Report {
        script: script.into(),
        total: official.len(),
        ..Default::default()
    };
    for (n, want) in official {
        match (want, rush.get(n)) {
            (Outcome::Pass, Some(Outcome::Pass)) => r.passed += 1,
            (Outcome::Pass, _) => r.failed.push(*n),
            (Outcome::Skip, _) => r.skipped += 1,
            _ => r.official_failed += 1,
        }
    }
    for line in log.lines() {
        let Some((who, sub)) = line.split_once('\t') else {
            continue;
        };
        let under_test = tested.iter().any(|t| t == sub);
        let slot = match (who, under_test) {
            ("call", true) => &mut r.calls,
            ("call", false) => &mut r.other_calls,
            (_, true) => &mut r.handed,
            (_, false) => &mut r.other_handed,
        };
        *slot += 1;
    }
    r
}

/// `(命令, 腳本)`。
pub fn suite() -> Vec<(String, String)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/git_suite/suite.tsv");
    std::fs::read_to_string(path)
        .expect("suite.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

pub fn cache() -> PathBuf {
    if let Some(d) = std::env::var_os("RUSH_GIT_SUITE_DIR") {
        return d.into();
    }
    PathBuf::from(std::env::var_os("HOME").expect("HOME")).join("Library/Caches/rush/git-suite")
}

fn step(cmd: &mut Command, what: &str) -> Result<(), String> {
    match cmd.stdin(Stdio::null()).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{what}: {s}")),
        Err(e) => Err(format!("{what}: {e}")),
    }
}

pub fn version_of(git: &Path) -> Option<String> {
    let out = Command::new(git).arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    Some(text.trim().strip_prefix("git version ")?.to_string())
}

/// 下載、核對並建置官方 git。已完成時不重做。
pub fn prepare() -> Result<(), String> {
    let dir = cache();
    let git = dir.join("inst/bin/git");
    if version_of(&git).as_deref() == Some(VERSION) && dir.join("src/t/helper/test-tool").exists() {
        println!("ready: {}", dir.display());
        return Ok(());
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let archive = dir.join("git.tar.xz");
    if !archive.exists() {
        let part = dir.join("git.tar.xz.part");
        step(
            Command::new("/usr/bin/curl")
                .args(["-fsS", "--max-time", "300", "-o"])
                .arg(&part)
                .arg(URL),
            "download",
        )?;
        std::fs::rename(&part, &archive).map_err(|e| e.to_string())?;
    }
    let sum = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(&archive)
        .output()
        .map_err(|e| e.to_string())?;
    if !String::from_utf8_lossy(&sum.stdout).starts_with(SHA256) {
        return Err(format!("{}: SHA-256 does not match", archive.display()));
    }
    let src = dir.join("src");
    if !src.join("Makefile").exists() {
        std::fs::create_dir_all(&src).map_err(|e| e.to_string())?;
        step(
            Command::new("/usr/bin/tar")
                .args(["-xJf"])
                .arg(&archive)
                .args(["--strip-components", "1", "-C"])
                .arg(&src),
            "unpack",
        )?;
    }
    let prefix = format!("prefix={}", dir.join("inst").display());
    let options = ["NO_GETTEXT=1", "NO_TCLTK=1", "NO_PYTHON=1"];
    for target in ["all", "install"] {
        let log = std::fs::File::create(dir.join(format!("build-{target}.log")))
            .map_err(|e| e.to_string())?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        step(
            Command::new("/usr/bin/make")
                .current_dir(&src)
                .arg("-j8")
                .arg(&prefix)
                .args(options)
                .arg(target)
                .stdout(log)
                .stderr(err),
            &format!("make {target} (see {}/build-{target}.log)", dir.display()),
        )?;
    }
    match version_of(&git) {
        Some(v) if v == VERSION => {
            println!("ready: {}", dir.display());
            Ok(())
        }
        v => Err(format!("built git reports {v:?}, not {VERSION}")),
    }
}

pub struct Paths {
    pub cache: PathBuf,
    /// 放包裝程式的目錄。
    pub bin: PathBuf,
    pub rush: PathBuf,
    pub work: PathBuf,
}

/// 收到 SIGINT 或 SIGTERM 後，正在執行的腳本要一起停止。
static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_signal(_: i32) {
    STOP.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn stopped() -> bool {
    STOP.load(std::sync::atomic::Ordering::Relaxed)
}

fn wait(mut child: std::process::Child, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < end && !stopped() => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                // 測試腳本自己是行程群組的首領。
                unsafe { libc_kill(-(child.id() as i32), 9) };
                let _ = child.wait();
                return false;
            }
        }
    }
}

extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
    #[link_name = "signal"]
    fn libc_signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

/// 執行一個腳本。`Err` 是沒有跑完的原因，附上已有的輸出。
fn run_script(p: &Paths, script: &str, rush: bool) -> (String, String, Option<String>) {
    let kind = if rush { "rush" } else { "official" };
    let work = p.work.join(kind).join(script);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("work");
    let (tap, log) = (work.join("tap"), work.join("log"));
    let out = std::fs::File::create(&tap).expect("tap");
    let err = out.try_clone().expect("tap");
    let git = p.cache.join("inst/bin");
    let mut cmd = Command::new("/bin/sh");
    cmd.current_dir(p.cache.join("src/t"))
        .arg(format!("./{script}.sh"))
        .arg(format!("--root={}", work.join("root").display()))
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", &work)
        .env("TMPDIR", &work)
        .env("LANG", "C")
        .env("TERM", "dumb")
        // 只檢查腳本的寫法，和受測的 git 無關。
        .env("GIT_TEST_CHAIN_LINT", "0")
        .env("TEST_OUTPUT_DIRECTORY", work.join("out"))
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0);
    if rush {
        cmd.env("GIT_TEST_INSTALLED", &p.bin)
            .env("GIT_TEST_EXEC_PATH", p.cache.join("inst/libexec/git-core"))
            .env("RUSH_TEST_STANDARD_DIR", &p.bin)
            .env(LOG, &log)
            .env(
                CEILING,
                // 測試框架的寫法：測試目錄加上 `/..`。
                work.join(format!("root/trash directory.{script}/..")),
            )
            .env(RUSH, &p.rush)
            .env(GIT, git.join("git"));
    } else {
        cmd.env("GIT_TEST_INSTALLED", &git);
    }
    let done = wait(cmd.spawn().expect("sh"), Duration::from_secs(600));
    let text = String::from_utf8_lossy(&std::fs::read(&tap).unwrap_or_default()).into_owned();
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    let note = if !done {
        Some("timeout".into())
    } else if !text.contains("1..0") && !complete(&text, &parse_tap(&text)) {
        Some("stopped early".into())
    } else {
        None
    };
    (text, calls, note)
}

/// 官方 git 的結果只和版本、機器有關，跑完一次就存起來。
fn official_result(p: &Paths, script: &str) -> (String, Option<String>) {
    let saved = p.cache.join("official").join(format!("{script}.tap"));
    if let Ok(text) = std::fs::read_to_string(&saved) {
        return (text, None);
    }
    let (text, _, note) = run_script(p, script, false);
    if note.is_none() {
        let part = saved.with_extension(format!("part{}", std::process::id()));
        let _ = std::fs::create_dir_all(p.cache.join("official"));
        let _ = std::fs::write(&part, &text).and_then(|()| std::fs::rename(&part, &saved));
    }
    (text, note)
}

/// 同時執行多個腳本，結果依輸入的順序。
pub fn run(p: &Paths, scripts: &[(String, Vec<String>)], jobs: usize) -> Vec<Report> {
    for sig in [2, 15] {
        unsafe { libc_signal(sig, on_signal) };
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(vec![Report::default(); scripts.len()]);
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1) {
            s.spawn(|| loop {
                if stopped() {
                    return;
                }
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((script, tested)) = scripts.get(i) else {
                    return;
                };
                let (official, a) = official_result(p, script);
                let (rush, log, b) = run_script(p, script, true);
                let mut r = judge(
                    script,
                    tested,
                    &parse_tap(&official),
                    &parse_tap(&rush),
                    &log,
                );
                r.note = match (a, b) {
                    (Some(a), _) => format!("official: {a}"),
                    (None, Some(b)) => format!("rush: {b}"),
                    _ => String::new(),
                };
                eprintln!("{}", row(&r));
                out.lock().expect("reports")[i] = r;
            });
        }
    });
    out.into_inner().expect("reports")
}

pub const HEADER: &str =
    "script\tby_rush\ttotal\tpassed\tfailed\tskipped\tofficial_failed\tcalls\thanded\tother_calls\tother_handed\tnote";

pub fn row(r: &Report) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        r.script,
        if r.by_rush() { "yes" } else { "no" },
        r.total,
        r.passed,
        r.failed.len(),
        r.skipped,
        r.official_failed,
        r.calls,
        r.handed,
        r.other_calls,
        r.other_handed,
        r.note
    )
}
