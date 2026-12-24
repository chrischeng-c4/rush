//! 用官方 git 的測試套件測 rush（028 第 7.2 節）。只用標準函式庫。
//!
//! 同一個執行檔有四種角色：
//! - 執行工具本身。
//! - 測試呼叫的 `git`：記成 `call`，執行 rush。
//! - rush 不處理時呼叫的 `git`：記成 `official`，執行官方 git。
//! - 官方 git 的執行目錄（`git --exec-path`）裡的 `git` 與 `git-*`：記成 `inner`，
//!   執行官方 git。hook、script 和官方 git 自己都從這裡呼叫 git。

use crate::common::command;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const VERSION: &str = "2.54.0";
pub const SHA256: &str = "f689162364c10de79ef89aa8dbf48731eb057e34edbbd20aca510ce0154681a3";
const URL: &str = "https://mirrors.edge.kernel.org/pub/software/scm/git/git-2.54.0.tar.xz";

/// 紀錄檔的路徑；只讓測試知道這是 rush 的那一次。
const LOG: &str = "RUSHSUITE_LOG";
/// 包裝程式的設定檔，和 `bin`、`exec` 放在一起。不用環境變數：測試或它啟動的伺服器
/// 可能清掉環境變數。
const SETTINGS: &str = "settings";
/// 由包裝程式設定：下一個 `git` 是 rush 交出來的。
const HANDED: &str = "RUSHSUITE_HANDED";
const HIDDEN: &str = "RUSHSUITE_HIDDEN_";

/// 只供測試框架與 `init`／`clone` 使用的變數，或官方 git 的除錯檢查。rush 看到不認得的
/// `GIT_*` 就全部交給官方 git，所以先收起，交給官方 git 時再還原。逐一列出名稱：
/// 測試用來改變行為的變數（例如 `GIT_TEST_ASSUME_DIFFERENT_OWNER`）必須讓 rush 看到。
/// `GIT_CEILING_DIRECTORIES` 只在值是測試框架自己設定的（`ceiling`）時才算。
pub fn harness_variable(name: &str, value: &str, ceiling: &str) -> bool {
    (name == "GIT_CEILING_DIRECTORIES" && value == ceiling)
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
                | "GIT_TEST_CHAIN_LINT"
                | "GIT_TEST_CHECK_CACHE_TREE"
                | "GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME"
                | "GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS"
                | "GIT_TEST_EXEC_PATH"
                | "GIT_TEST_FSYNC"
                | "GIT_TEST_INSTALLED"
                | "GIT_TEST_MAINT_AUTO_DETACH"
                | "GIT_TEST_MAINT_SCHEDULER"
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
            | "--config-env" | "--attr-source" | "--shallow-file" => i += 2,
            _ if a.starts_with('-') => i += 1,
            _ => return a.clone(),
        }
    }
    args.first().cloned().unwrap_or_else(|| "-".into())
}

/// `(紀錄, rush, 官方 git, 框架的 ceiling)`，一行一個。
fn settings(me: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(me.parent()?.parent()?.join(SETTINGS)).ok()?;
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    (lines.len() == 4).then_some(lines)
}

/// 官方 git 原本的執行目錄；`git` 是 `inst/bin/git`。
fn official_core(git: &Path) -> PathBuf {
    let inst = git.parent().and_then(Path::parent);
    inst.unwrap_or(Path::new("/")).join("libexec/git-core")
}

/// 執行檔旁邊沒有設定檔時回傳，表示它是執行工具；否則不回傳。
pub fn act_as_git() {
    let me = std::env::current_exe().unwrap_or_default();
    let Some(set) = settings(&me) else {
        return;
    };
    let (log, rush, git, ceiling) = (&set[0], &set[1], &set[2], &set[3]);
    let inner = me.parent().is_some_and(|d| d.ends_with("exec"));
    let handed = inner || std::env::var_os(HANDED).is_some();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let text: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // 執行目錄的 `git-foo` 等於 `git foo`。
    let name = me.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let dashed = name.strip_prefix("git-").filter(|_| inner);
    let sub = dashed.map_or_else(|| subcommand(&text), str::to_string);
    let mut sub = sub.replace(['\t', '\n'], " ");
    // 換了執行目錄，官方 git 之後的呼叫就沒有紀錄：用不在清單裡的名稱，不算 rush 通過。
    if handed && text.iter().any(|a| a.starts_with("--exec-path=")) {
        sub = "exec-path".into();
    }
    let kind = match (inner, handed) {
        (true, _) => "inner",
        (_, true) => "official",
        _ => "call",
    };
    // 沒有記到就不能執行，否則官方 git 的結果會算成 rush 的。
    let logged = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(log)
        .and_then(|mut f| f.write_all(format!("{kind}\t{sub}\n").as_bytes()));
    if let Err(e) = logged {
        eprintln!("git_suite: cannot log to {log}: {e}");
        std::process::exit(126);
    }
    let mut cmd;
    if handed {
        // 執行目錄的 `git-foo` 執行原本的同名檔案：可能是內建指令，也可能是 script。
        cmd = match dashed {
            Some(_) => command(official_core(Path::new(git)).join(name)),
            None => command(git),
        };
        cmd.args(&args).env_remove(HANDED);
        for (k, v) in std::env::vars_os() {
            if let Some(name) = k.to_str().and_then(|k| k.strip_prefix(HIDDEN)) {
                cmd.env(name, v).env_remove(&k);
            }
        }
        // 沒有這個變數或是空的時，官方 git 用編譯時決定的目錄，之後的呼叫就不會有紀錄。
        // 它可能被收起，所以還原之後才檢查。
        let hidden = std::env::var_os(format!("{HIDDEN}GIT_EXEC_PATH"));
        let given = hidden.or_else(|| std::env::var_os("GIT_EXEC_PATH"));
        if given.is_none_or(|v| v.is_empty()) {
            if let Some(root) = me.parent().and_then(Path::parent) {
                cmd.env("GIT_EXEC_PATH", root.join("exec"));
            }
        }
    } else {
        cmd = command(rush);
        cmd.args(["-c", "git \"$@\"", "git"])
            .args(&args)
            .env(HANDED, "1");
        // `command` 清掉所有 `RUSH_*`；只有這個開關要給 rush。
        if let Some(root) = me.parent().and_then(Path::parent) {
            cmd.env("RUSH_TEST_STANDARD_DIR", root.join("bin"));
        }
        for (k, v) in std::env::vars_os() {
            let value = v.to_string_lossy();
            if let Some(name) = k.to_str().filter(|k| harness_variable(k, &value, ceiling)) {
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
    /// 官方 git、hook 或 script 直接用官方 git 執行受測命令的次數。
    pub inner: usize,
    pub note: String,
}

impl Report {
    /// 由 rush 通過：有通過的項目、沒有失敗，而且受測命令沒有一次由官方 git 執行。
    /// 官方 git 內部的使用無法和 hook 分開，所以也擋下：寧可少算。
    pub fn by_rush(&self) -> bool {
        self.note.is_empty()
            && self.passed > 0
            && self.failed.is_empty()
            && self.calls > 0
            && self.handed == 0
            && self.inner == 0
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
    // 只有 rush 那次才有的項目：官方沒有對應的結果，失敗就是 rush 的問題。
    for (n, got) in rush {
        if !official.contains_key(n) {
            r.total += 1;
            match got {
                Outcome::Fail => r.failed.push(*n),
                _ => r.note = "different items than official git".into(),
            }
        }
    }
    let known = commands();
    for line in log.lines() {
        let Some((who, sub)) = line.split_once('\t') else {
            continue;
        };
        // 不認得的名稱可能是 alias，展開後可能就是受測命令。
        let alias = !sub.starts_with('-') && !known.contains(sub);
        let under_test = tested.iter().any(|t| t == sub) || (who != "call" && alias);
        let slot = match (who, under_test) {
            ("inner", true) => &mut r.inner,
            ("inner", false) => continue,
            ("call", true) => &mut r.calls,
            ("call", false) => &mut r.other_calls,
            (_, true) => &mut r.handed,
            (_, false) => &mut r.other_handed,
        };
        *slot += 1;
    }
    r
}

/// 對照版本的全部指令名稱（`scope.tsv`）。
fn commands() -> std::collections::HashSet<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/git_suite/scope.tsv");
    let text = std::fs::read_to_string(path).expect("scope.tsv");
    let names = text.lines().filter_map(|l| l.split('\t').next());
    names.map(str::to_string).collect()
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
    let out = command(git).arg("--version").output().ok()?;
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
            command("/usr/bin/curl")
                .args(["-fsS", "--max-time", "300", "-o"])
                .arg(&part)
                .arg(URL),
            "download",
        )?;
        std::fs::rename(&part, &archive).map_err(|e| e.to_string())?;
    }
    let sum = command("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(&archive)
        .output()
        .map_err(|e| e.to_string())?;
    if !String::from_utf8_lossy(&sum.stdout).starts_with(SHA256) {
        return Err(format!("{}: SHA-256 does not match", archive.display()));
    }
    let src = dir.join("src");
    if !src.join("Makefile").exists() {
        // 解開到一半的原始碼不能用來建置。
        let part = dir.join(format!("src.part{}", std::process::id()));
        std::fs::create_dir_all(&part).map_err(|e| e.to_string())?;
        step(
            command("/usr/bin/tar")
                .args(["-xJf"])
                .arg(&archive)
                .args(["--strip-components", "1", "-C"])
                .arg(&part),
            "unpack",
        )?;
        std::fs::rename(&part, &src).map_err(|e| format!("{}: {e}", src.display()))?;
    }
    let prefix = format!("prefix={}", dir.join("inst").display());
    let options = ["NO_GETTEXT=1", "NO_TCLTK=1", "NO_PYTHON=1"];
    for target in ["all", "install"] {
        let log = std::fs::File::create(dir.join(format!("build-{target}.log")))
            .map_err(|e| e.to_string())?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        step(
            command("/usr/bin/make")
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
    pub rush: PathBuf,
    pub work: PathBuf,
    /// 官方 git 的執行目錄裡，除了 git 之外的檔案，和它要不要換成包裝程式。
    core: Vec<(PathBuf, bool)>,
}

impl Paths {
    /// `me` 是這個工具的執行檔，會複製成包裝程式。
    pub fn new(cache: PathBuf, rush: PathBuf, work: PathBuf, me: &Path) -> Result<Self, String> {
        let err = |e: std::io::Error| format!("{}: {e}", work.display());
        std::fs::create_dir_all(&work).map_err(err)?;
        let work = work.canonicalize().map_err(err)?;
        // rush 不看 `GIT_CEILING_DIRECTORIES`：測試刪掉自己的 `.git` 後會找到外層的 repo。
        if let Some(outer) = work.ancestors().find(|d| d.join(".git").exists()) {
            return Err(format!(
                "{} is inside a repo ({}/.git): set RUSH_GIT_SUITE_DIR to another directory",
                work.display(),
                outer.display()
            ));
        }
        std::fs::copy(me, work.join("wrapper")).map_err(err)?;
        // 能執行的 `git-*` 都要記錄。不能執行的是給 script 讀入的檔案，用原本的。
        let files = std::fs::read_dir(official_core(&cache.join("inst/bin/git")));
        let program = |p: &Path| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let meta = p.metadata();
            name.starts_with("git-")
                && meta.is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        let core = files
            .map_err(err)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n != "git"))
            .map(|p| (p.clone(), program(&p)))
            .collect();
        Ok(Paths {
            cache,
            rush,
            work,
            core,
        })
    }

    /// 一個腳本的包裝程式：`<dir>/bin/git`、`<dir>/exec/git*` 與設定檔。
    fn wrap(&self, dir: &Path, script: &str) -> std::io::Result<()> {
        for d in ["bin", "exec"] {
            std::fs::create_dir_all(dir.join(d))?;
            // 不用符號連結：角色由執行檔的路徑決定。
            std::fs::hard_link(self.work.join("wrapper"), dir.join(d).join("git"))?;
        }
        for (from, program) in &self.core {
            let to = dir.join("exec").join(from.file_name().unwrap_or_default());
            if *program {
                std::fs::hard_link(self.work.join("wrapper"), to)?;
            } else {
                std::os::unix::fs::symlink(from, to)?;
            }
        }
        // 測試框架的寫法：測試目錄加上 `/..`。
        let ceiling = dir.join(format!("root/trash directory.{script}/.."));
        let git = self.cache.join("inst/bin/git");
        let lines = [&dir.join("log"), &self.rush, &git, &ceiling];
        let lines = lines.map(|p| p.display().to_string());
        std::fs::write(dir.join(SETTINGS), lines.join("\n"))
    }
}

/// 收到 SIGHUP、SIGINT 或 SIGTERM 後，正在執行的腳本要一起停止。
static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_signal(_: i32) {
    STOP.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn stopped() -> bool {
    STOP.load(std::sync::atomic::Ordering::Relaxed)
}

/// 測試腳本自己是行程群組的首領；結束後群組裡留下的行程也要停止。
fn signal(group: u32, sig: i32) {
    unsafe { libc_kill(-(group as i32), sig) };
}

fn wait(mut child: std::process::Child, limit: Duration) -> bool {
    let (group, end) = (child.id(), Instant::now() + limit);
    let done = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if Instant::now() < end && !stopped() => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => break false,
        }
    };
    if !done {
        // 先讓測試框架自己清理（例如停掉它啟動的伺服器）。
        signal(group, 15);
        let grace = Instant::now() + Duration::from_secs(5);
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < grace {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    signal(group, 9);
    let _ = child.wait();
    done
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
    let mut cmd = command("/bin/sh");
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
        p.wrap(&work, script).expect("wrapper");
        cmd.env("GIT_TEST_INSTALLED", work.join("bin"))
            .env("GIT_TEST_EXEC_PATH", work.join("exec"))
            .env(LOG, &log);
    } else {
        cmd.env("GIT_TEST_INSTALLED", &git)
            .env("GIT_TEST_EXEC_PATH", p.cache.join("inst/libexec/git-core"));
    }
    let done = wait(cmd.spawn().expect("sh"), Duration::from_secs(1800));
    let text = String::from_utf8_lossy(&std::fs::read(&tap).unwrap_or_default()).into_owned();
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    // 很多小檔案；結果和紀錄留著。
    let _ = std::fs::remove_dir_all(work.join("root"));
    let note = if !done {
        Some(if stopped() { "interrupted" } else { "timeout" }.into())
    } else if !text.lines().any(|l| l.starts_with("1..0")) && !complete(&text, &parse_tap(&text)) {
        Some("stopped early".into())
    } else {
        None
    };
    (text, calls, note)
}

/// 官方 git 的結果只和版本、腳本與機器有關，跑完一次就存起來。
/// 有失敗時再跑一次；仍然失敗就不存，下次重新判斷。
fn official_result(p: &Paths, script: &str) -> (String, Option<String>) {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    let source = p.cache.join("src/t").join(format!("{script}.sh"));
    (VERSION, std::fs::read(source).unwrap_or_default()).hash(&mut hash);
    let name = format!("{script}-{:016x}.tap", hash.finish());
    let saved = p.cache.join("official").join(name);
    if let Ok(text) = std::fs::read_to_string(&saved) {
        return (text, None);
    }
    let clean = |t: &str| !parse_tap(t).values().any(|o| *o == Outcome::Fail);
    let (mut text, _, mut note) = run_script(p, script, false);
    if note.is_none() && !clean(&text) && !stopped() {
        (text, _, note) = run_script(p, script, false);
    }
    if note.is_none() && clean(&text) {
        let part = saved.with_extension(format!("part{}", std::process::id()));
        let _ = std::fs::create_dir_all(p.cache.join("official"));
        let _ = std::fs::write(&part, &text).and_then(|()| std::fs::rename(&part, &saved));
    }
    (text, note)
}

/// 同時執行多個腳本，結果依輸入的順序。
pub fn run(p: &Paths, scripts: &[(String, Vec<String>)], jobs: usize) -> Vec<Report> {
    for sig in [1, 2, 15] {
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
                match (a, b) {
                    (Some(a), _) => r.note = format!("official: {a}"),
                    (None, Some(b)) => r.note = format!("rush: {b}"),
                    _ => {}
                }
                eprintln!("{}", row(&r));
                out.lock().expect("reports")[i] = r;
            });
        }
    });
    out.into_inner().expect("reports")
}

pub const HEADER: &str =
    "script\tby_rush\ttotal\tpassed\tfailed\tskipped\tofficial_failed\tcalls\thanded\tinner\tother_calls\tother_handed\tnote";

pub fn row(r: &Report) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        r.script,
        if r.by_rush() { "yes" } else { "no" },
        r.total,
        r.passed,
        r.failed.len(),
        r.skipped,
        r.official_failed,
        r.calls,
        r.handed,
        r.inner,
        r.other_calls,
        r.other_handed,
        r.note
    )
}
