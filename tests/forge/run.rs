//! 執行案例：原版和 rush 各自對自己的假伺服器送一次，比較五個欄位。

use super::cases::{Case, Order, Route, Rush};
use super::table;
use crate::common;
use crate::common::daemon::DaemonGuard;
use crate::common::mock::{MockServer, RecordedReq, Reply};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LOCALES: [&str; 2] = ["C", "en_US.UTF-8"];
const TOKEN: &str = "fake-token-not-real";
/// 原版以外的請求目標一律連到這個關閉的連接埠。
const DEAD_PROXY: &str = "http://127.0.0.1:9";
/// 原版替身的結束狀態。
const STUB_STATUS: &str = "97";
const FIELDS: [&str; 5] = ["status", "stdout", "stderr", "requests", "files"];

fn env_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// 一次執行的暫存目錄：`work`（工作目錄）、`home`、兩個設定目錄。
struct Sandbox {
    root: PathBuf,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Sandbox {
    fn new() -> Sandbox {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        // Unix socket 路徑有長度上限，所以放在 /tmp。
        let root = PathBuf::from(format!("/tmp/rf-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["work", "home", "gh", "glab", "bin", "daemon"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        Sandbox { root }
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// 寫輸入檔案與原版、rush 共用的設定檔。`glab_host` 是假 GitLab 的位址。
    fn configure(&self, case: &Case, glab_host: &str) {
        for (name, content) in case.files {
            let path = self.dir("work").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content.replace("{host}", glab_host)).unwrap();
        }
        let socket = self.dir("s");
        let write = |file: PathBuf, text: String| {
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(
            self.dir("gh").join("config.yml"),
            format!("version: \"1\"\nhttp_unix_socket: {}\n", socket.display()),
        );
        write(
            self.dir("glab").join("config.yml"),
            format!(
                "check_update: false\ntelemetry: false\nlast_seen_version: v1.106.0\n\
                 hosts:\n    {glab_host}:\n        \
                 api_protocol: http\n        api_host: {glab_host}\n        git_protocol: https\n"
            ),
        );
    }

    fn snapshot(&self) -> BTreeMap<String, String> {
        fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
            for path in table::files(dir) {
                if path.is_dir() {
                    walk(base, &path, out);
                } else if let Ok(meta) = std::fs::metadata(&path) {
                    let name = path.strip_prefix(base).unwrap().display().to_string();
                    let content =
                        String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default())
                            .into_owned();
                    out.insert(
                        name,
                        format!("{:o} {content:?}", meta.permissions().mode() & 0o777),
                    );
                }
            }
        }
        let mut out = BTreeMap::new();
        for dir in ["work", "gh", "glab"] {
            walk(&self.root, &self.dir(dir), &mut out);
        }
        out
    }
}

/// 沒有路由的請求記在 `missed`，和案例宣告的差異分開。
type Missed = Arc<Mutex<Vec<String>>>;

fn handler(
    routes: &'static [Route],
    missed: Missed,
) -> impl Fn(&RecordedReq) -> Reply + Send + Sync {
    let used = Mutex::new(vec![0usize; routes.len()]);
    move |req: &RecordedReq| {
        let matching: Vec<usize> = (0..routes.len())
            .filter(|&i| {
                let r = &routes[i];
                let path = req.path.split('?').next().unwrap_or("");
                r.method == req.method
                    && (r.path == req.path || r.path == path)
                    && req.body.contains(r.body_has)
            })
            .collect();
        let mut used = used.lock().unwrap();
        // 同一個請求有多個回應時依序使用，最後一個重複使用。
        let Some(&i) = matching.iter().find(|&&i| used[i] == 0).or(matching.last()) else {
            let request = format!("{} {}", req.method, req.path);
            missed.lock().unwrap().push(request);
            return Reply::new("404 Not Found", r#"{"message":"Not Found"}"#);
        };
        used[i] += 1;
        let r = &routes[i];
        let base = format!("http://{}", req.header("host").unwrap_or_default());
        let mut reply = Reply::new(r.status, r.reply);
        reply.hang_up = r.status.is_empty();
        reply.headers = r
            .headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.replace("{base}", &base)))
            .collect();
        reply
    }
}

/// 讀一個 JSON 值，寫成鍵排序後的文字。
fn json_value(s: &[u8], i: &mut usize) -> Option<String> {
    let space = |s: &[u8], i: &mut usize| {
        while s.get(*i).is_some_and(u8::is_ascii_whitespace) {
            *i += 1;
        }
    };
    space(s, i);
    let start = *i;
    match s.get(*i)? {
        b'"' => {
            *i += 1;
            while *s.get(*i)? != b'"' {
                *i += if s[*i] == b'\\' { 2 } else { 1 };
            }
            *i += 1;
            Some(String::from_utf8_lossy(&s[start..*i]).into_owned())
        }
        b'{' | b'[' => {
            let open = s[*i];
            let close = if open == b'{' { b'}' } else { b']' };
            *i += 1;
            let mut parts = Vec::new();
            loop {
                space(s, i);
                if *s.get(*i)? == close {
                    *i += 1;
                    break;
                }
                let mut part = json_value(s, i)?;
                if open == b'{' {
                    space(s, i);
                    if *s.get(*i)? != b':' {
                        return None;
                    }
                    *i += 1;
                    part = format!("{part}:{}", json_value(s, i)?);
                }
                parts.push(part);
                space(s, i);
                if *s.get(*i)? == b',' {
                    *i += 1;
                }
            }
            if open == b'{' {
                parts.sort();
            }
            let (a, b) = (open as char, close as char);
            Some(format!("{a}{}{b}", parts.join(",")))
        }
        _ => {
            while s.get(*i).is_some_and(|c| !b",]} \n\t\r:".contains(c)) {
                *i += 1;
            }
            (*i > start).then(|| String::from_utf8_lossy(&s[start..*i]).into_owned())
        }
    }
}

/// JSON 物件最外層的欄位（鍵和值都是 JSON 文字）；不是完整的物件就是 `None`。
fn members(text: &str) -> Option<Vec<(String, String)>> {
    let s = text.trim().as_bytes();
    let space = |i: &mut usize| {
        while s.get(*i).is_some_and(u8::is_ascii_whitespace) {
            *i += 1;
        }
    };
    if s.first() != Some(&b'{') {
        return None;
    }
    let (mut i, mut out) = (1, Vec::new());
    loop {
        space(&mut i);
        if *s.get(i)? == b'}' {
            return (i + 1 == s.len()).then_some(out);
        }
        let key = json_value(s, &mut i)?;
        space(&mut i);
        if *s.get(i)? != b':' {
            return None;
        }
        i += 1;
        out.push((key, json_value(s, &mut i)?));
        space(&mut i);
        if *s.get(i)? == b',' {
            i += 1;
        }
    }
}

/// 鍵排序後的 JSON；不是 JSON 時原樣傳回。
fn canonical(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut i = 0;
    match json_value(bytes, &mut i) {
        Some(v) if text[i..].trim().is_empty() => v,
        _ => text.to_string(),
    }
}

fn request_text(req: &RecordedReq) -> String {
    let mut out = format!("{} {}\n", req.method, req.path);
    let mut names: Vec<&String> = req
        .headers
        .keys()
        .filter(|n| {
            matches!(
                n.as_str(),
                "accept" | "authorization" | "private-token" | "x-github-api-version"
            ) || (n.as_str() == "content-type" && !req.body.is_empty())
                || (n.starts_with("x-") && n.as_str() != "x-github-api-version")
        })
        .collect();
    names.sort();
    for n in names {
        let mut v = req.headers[n].clone();
        if n == "authorization" {
            // `token X` 與 `Bearer X` 相同。
            v = v.split_whitespace().last().unwrap_or("").to_string();
        }
        out.push_str(&format!("  {n}: {v}\n"));
    }
    if !req.body.is_empty() {
        out.push_str(&format!("  body: {}\n", canonical(&req.body)));
    }
    out
}

/// 把順序不固定的請求排序。`ReadsMixed` 只排序相鄰的讀取，寫入留在原位。
pub fn arrange(mut requests: Vec<String>, order: Order) -> Vec<String> {
    match order {
        Order::Sent => {}
        Order::ReadsMixed => {
            for reads in requests.split_mut(|r| is_write(r)) {
                reads.sort();
            }
        }
        Order::Mixed => requests.sort(),
    }
    requests
}

/// 請求（`request_text` 的格式）是不是寫入。`GET`、`HEAD` 和 GraphQL query 是讀取。
fn is_write(request: &str) -> bool {
    let head = request.lines().next().unwrap_or("");
    if head.starts_with("POST ") && head.ends_with("/graphql") {
        let body = request.lines().find_map(|l| l.strip_prefix("  body: "));
        !body.is_some_and(is_query)
    } else {
        !head.starts_with("GET ") && !head.starts_with("HEAD ")
    }
}

/// 一次執行的結果，每個欄位是可以直接比較的文字。
#[derive(Debug, PartialEq)]
struct Outcome {
    fields: [String; 5],
}

impl Outcome {
    /// 固定結果的格式：每行以 `|` 開頭，控制字元寫成跳脫序列。
    fn text(&self) -> String {
        let mut out = String::new();
        for (name, value) in FIELDS.iter().zip(&self.fields) {
            out.push_str(&format!("--- {name}\n"));
            for line in value.split('\n') {
                let line = line
                    .replace('\\', "\\\\")
                    .replace('\r', "\\r")
                    .replace('\x1b', "\\e");
                out.push_str(&format!("|{line}\n"));
            }
        }
        out
    }

    fn section<'a>(text: &'a str, name: &str) -> &'a str {
        let start = format!("--- {name}\n");
        let Some(i) = text.find(&start) else {
            return "";
        };
        let rest = &text[i + start.len()..];
        &rest[..rest.find("\n--- ").map_or(rest.len(), |j| j + 1)]
    }
}

/// 兩份固定結果裡不同的欄位。
fn differs(a: &str, b: &str) -> Vec<&'static str> {
    FIELDS
        .into_iter()
        .filter(|f| Outcome::section(a, f) != Outcome::section(b, f))
        .collect()
}

/// 在期限內取得輸出；`tty` 時 stdout 接在虛擬終端機上。
fn execute(mut cmd: Command, tty: bool) -> Output {
    cmd.stdin(Stdio::null()).stderr(Stdio::piped());
    let mut master = -1;
    if tty {
        let mut slave = -1;
        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                // macOS 要 `*mut`，Linux 要 `*const`。
                std::ptr::addr_of_mut!(size),
            )
        };
        assert_eq!(rc, 0, "openpty");
        unsafe { libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC) };
        cmd.stdout(unsafe { Stdio::from_raw_fd(slave) });
    } else {
        cmd.stdout(Stdio::piped());
    }
    let mut child = cmd.spawn().expect("spawn");
    drop(cmd);
    let reader = |mut r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            // 終端機的另一端關閉後，讀取以錯誤結束；已讀到的保留。
            let _ = r.read_to_end(&mut out);
            out
        })
    };
    let stdout: Box<dyn Read + Send> = if tty {
        Box::new(unsafe { std::fs::File::from_raw_fd(master) })
    } else {
        Box::new(child.stdout.take().unwrap())
    };
    let out = reader(stdout);
    let err = reader(Box::new(child.stderr.take().unwrap()));
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            break child.wait().expect("wait");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    Output {
        status,
        stdout: out.join().unwrap(),
        stderr: err.join().unwrap(),
    }
}

fn outcome(
    sandbox: &Sandbox,
    before: &BTreeMap<String, String>,
    out: Output,
    requests: Vec<RecordedReq>,
    host: &str,
    order: Order,
) -> Outcome {
    let after = sandbox.snapshot();
    let mut files = String::new();
    for (name, value) in &after {
        if before.get(name) != Some(value) {
            files.push_str(&format!("changed {name} {value}\n"));
        }
    }
    for name in before.keys().filter(|n| !after.contains_key(*n)) {
        files.push_str(&format!("removed {name}\n"));
    }
    let root = sandbox.root.display().to_string();
    let normalize = |s: String| {
        let s = s
            .replace(&format!("/private{root}"), "TMP")
            .replace(&root, "TMP");
        if host.is_empty() {
            s
        } else {
            s.replace(host, "FAKE_HOST")
        }
    };
    let requests = arrange(requests.iter().map(request_text).collect(), order).concat();
    Outcome {
        fields: [
            status_text(&out),
            normalize(String::from_utf8_lossy(&out.stdout).into_owned()),
            normalize(String::from_utf8_lossy(&out.stderr).into_owned()),
            normalize(requests),
            normalize(files),
        ],
    }
}

/// 結束狀態；被 signal 終止時是 `signal`。
fn status_text(out: &Output) -> String {
    out.status.code().map_or("signal".into(), |c| c.to_string())
}

/// 對假伺服器執行一次原版。
fn run_original(case: &Case, program: &Path, locale: &str) -> Result<Outcome, String> {
    let sandbox = Sandbox::new();
    // gh 經 Unix socket，glab 經 TCP。
    let missed = Missed::default();
    let routes = handler(case.routes, missed.clone());
    let server = if case.tool == "gh" {
        MockServer::start_unix(&sandbox.dir("s"), routes)
    } else {
        MockServer::start(routes)
    }
    .ok_or("cannot start the fake server")?;
    let host = server.base_url.trim_start_matches("http://").to_string();
    sandbox.configure(case, &host);
    let before = sandbox.snapshot();
    let mut cmd = common::command(program);
    cmd.args(case.args)
        .current_dir(sandbox.dir("work"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", sandbox.dir("home"))
        .env("LANG", locale)
        .env("LC_ALL", locale)
        .env("TERM", "xterm-256color")
        .env("HTTPS_PROXY", DEAD_PROXY)
        .env("HTTP_PROXY", DEAD_PROXY)
        .env("NO_PROXY", "127.0.0.1,localhost");
    if case.tool == "gh" {
        cmd.env("GH_CONFIG_DIR", sandbox.dir("gh"))
            .env("GH_TOKEN", TOKEN)
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GH_PAGER", "cat");
    } else {
        cmd.env("GLAB_CONFIG_DIR", sandbox.dir("glab"))
            .env("GITLAB_TOKEN", TOKEN)
            .env("GITLAB_HOST", &host)
            .env("GLAB_CHECK_UPDATE", "false")
            .env("GLAB_SEND_TELEMETRY", "0")
            .env("PAGER", "cat");
    }
    let out = execute(cmd, case.tty);
    let requests = server.take_recorded();
    let missed = missed.lock().unwrap();
    if !missed.is_empty() {
        return Err(format!("no route for the original: {missed:?}"));
    }
    Ok(outcome(&sandbox, &before, out, requests, &host, case.order))
}

/// rush 與它的 daemon，原版換成只記錄呼叫的替身。
struct Rig {
    server: MockServer,
    _daemon: DaemonGuard,
    host: String,
    missed: Missed,
    /// 欄位依宣告順序釋放：daemon 停止後才刪除它的目錄。
    sandbox: Sandbox,
}

impl Rig {
    fn start(case: &'static Case) -> Result<Rig, String> {
        let sandbox = Sandbox::new();
        let missed = Missed::default();
        let server = MockServer::start(handler(case.routes, missed.clone()))
            .ok_or("cannot start the fake server")?;
        let host = server.base_url.trim_start_matches("http://").to_string();
        sandbox.configure(case, &host);
        let stub = sandbox.dir("bin").join(case.tool);
        std::fs::write(
            &stub,
            "#!/bin/sh\nprintf '%s\\n' \"$#\" \"$@\" >> \"${0%/*}/ran.log\"\nexit 97\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let api = if case.tool == "gh" {
            ("RUSH_GH_API_BASE", server.base_url.clone())
        } else {
            ("RUSH_GLAB_API_BASE", format!("{}/api/v4", server.base_url))
        };
        let daemon = DaemonGuard::start_forge(
            &sandbox.dir("daemon"),
            &[(api.0, &api.1), ("NO_PROXY", "127.0.0.1,localhost")],
        );
        Ok(Rig {
            sandbox,
            server,
            _daemon: daemon,
            host,
            missed,
        })
    }

    fn run(&self, case: &Case, args: &[&str], locale: &str) -> Ran {
        let log = self.sandbox.dir("bin").join("ran.log");
        let _ = std::fs::remove_file(&log);
        let _ = self.server.take_recorded();
        self.missed.lock().unwrap().clear();
        let before = self.sandbox.snapshot();
        let script: Vec<String> = std::iter::once(&case.tool)
            .chain(args)
            .map(|a| format!("'{}'", a.replace('\'', r"'\''")))
            .collect();
        // 指令名稱不加引號。
        let script = format!("{} {}", case.tool, script[1..].join(" "));
        let bin = self.sandbox.dir("bin");
        let mut cmd = common::command(common::RUSH);
        cmd.args(["-c", &script])
            .current_dir(self.sandbox.dir("work"))
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", self.sandbox.dir("home"))
            .env("LANG", locale)
            .env("LC_ALL", locale)
            .env("TERM", "xterm-256color")
            .env("HTTPS_PROXY", DEAD_PROXY)
            .env("HTTP_PROXY", DEAD_PROXY)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("RUSH_DAEMON_DIR", self.sandbox.dir("daemon"))
            .env("RUSH_GH_API_BASE", &self.server.base_url)
            .env(
                "RUSH_GLAB_API_BASE",
                format!("{}/api/v4", self.server.base_url),
            )
            .env("RUSH_TEST_NATIVE_STUB_DIR", &bin);
        if case.tool == "gh" {
            cmd.env("GH_CONFIG_DIR", self.sandbox.dir("gh"))
                .env("GH_TOKEN", TOKEN);
        } else {
            cmd.env("GLAB_CONFIG_DIR", self.sandbox.dir("glab"))
                .env("GITLAB_TOKEN", TOKEN)
                .env("GITLAB_HOST", &self.host);
        }
        let out = execute(cmd, case.tty);
        if let Ok(calls) = std::fs::read_to_string(&log) {
            let requests = self.server.take_recorded();
            return Ran::Delegated {
                calls,
                status: status_text(&out),
                requests: requests.iter().map(request_text).collect(),
            };
        }
        Ran::Native(outcome(
            &self.sandbox,
            &before,
            out,
            self.server.take_recorded(),
            &self.host,
            case.order,
        ))
    }
}

/// rush 對一次呼叫做了什麼。
enum Ran {
    Native(Outcome),
    /// 交給原版；`calls` 是替身的記錄，`requests` 是 rush 自己送出的請求。
    Delegated {
        calls: String,
        status: String,
        requests: Vec<String>,
    },
}

/// `expected` 是原版的固定結果，`expected_rush` 是 rush 目前的結果。
fn fixture(dir: &str, case: &Case) -> PathBuf {
    table::root()
        .join(dir)
        .join(case.tool)
        .join(case.args[0])
        .join(format!("{}.txt", case.name))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

/// 原版的固定結果；`FORGE_RECORD=1` 重錄，`FORGE_LIVE=1` 確認仍相同。
fn expected(case: &Case) -> Result<String, String> {
    let path = fixture("expected", case);
    let (record, live) = (env_set("FORGE_RECORD"), env_set("FORGE_LIVE"));
    if record || live {
        let program = super::help::find_original(case.tool, |p| common::command(p))?;
        let mut texts = Vec::new();
        for locale in LOCALES {
            texts.push(run_original(case, &program, locale)?.text());
        }
        if texts[0] != texts[1] {
            let diff: Vec<String> = texts[0]
                .lines()
                .zip(texts[1].lines())
                .filter(|(a, b)| a != b)
                .map(|(a, b)| format!("C    {a}\nUTF8 {b}"))
                .collect();
            return Err(format!(
                "the original differs between locales:\n{}",
                diff.join("\n")
            ));
        }
        if record {
            write(&path, &texts[0])?;
        } else if std::fs::read_to_string(&path).ok().as_deref() != Some(&texts[0]) {
            return Err(format!("the recorded result is stale:\n{}", texts[0]));
        }
    }
    std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// 請求內文能確定是 GraphQL query 才回傳 `true`：`query` 欄位是完整的字串，
/// 最外層只有 query 操作（含 `{` 開頭的簡寫），沒有 mutation 或 subscription。
/// 其他情況，包含看不懂的，都不是 query。`body` 是請求內文的 JSON。
fn is_query(body: &str) -> bool {
    let Some(fields) = members(body) else {
        return false;
    };
    // 跳脫的欄位名可能是另一個 `query`。
    if fields.iter().any(|(key, _)| key.contains('\\')) {
        return false;
    }
    let mut queries = fields.iter().filter(|(key, _)| key == "\"query\"");
    let (Some((_, text)), None) = (queries.next(), queries.next()) else {
        return false;
    };
    let Some(text) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else {
        return false;
    };
    let mut doc = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        doc.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => ' ',
                Some(c @ ('"' | '\\' | '/')) => c,
                // `\u` 可能拼出關鍵字，不解讀。
                _ => return false,
            },
            c => c,
        });
    }
    // block string 的結束規則不同，不解讀。
    if doc.contains("\"\"\"") {
        return false;
    }
    let (mut braces, mut parens) = (0usize, 0usize);
    let (mut query, mut other) = (false, false);
    // 操作或 fragment 關鍵字後面的字是名稱，不是關鍵字。
    let mut name_next = false;
    // 一個定義的開頭；`{` 在這裡才是簡寫的 query。
    let mut fresh = true;
    let mut chars = doc.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '#' => while chars.next_if(|&n| !matches!(n, '\n' | '\r')).is_some() {},
            '"' => {
                // GraphQL 字串；`\"` 不結束字串。
                while let Some(n) = chars.next() {
                    match n {
                        '\\' => {
                            chars.next();
                        }
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '{' => {
                if braces == 0 && parens == 0 && fresh {
                    query = true;
                }
                fresh = false;
                name_next = false;
                braces += 1;
            }
            '}' => {
                braces = braces.saturating_sub(1);
                fresh = braces == 0;
            }
            '(' => parens += 1,
            ')' => parens = parens.saturating_sub(1),
            c if c.is_alphanumeric() || c == '_' => {
                let mut word = String::from(c);
                while let Some(n) = chars.next_if(|n| n.is_alphanumeric() || *n == '_') {
                    word.push(n);
                }
                if braces > 0 || parens > 0 {
                    continue;
                }
                fresh = false;
                if std::mem::take(&mut name_next) {
                    continue;
                }
                match word.as_str() {
                    "query" => {
                        query = true;
                        name_next = true;
                    }
                    "fragment" => name_next = true,
                    "mutation" | "subscription" => other = true,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    query && !other
}

/// 固定結果裡的寫入請求，依送出順序。`GET`、`HEAD` 和 GraphQL query 是讀取。
fn writes(text: &str) -> Vec<String> {
    let mut requests: Vec<String> = Vec::new();
    for line in Outcome::section(text, "requests").lines() {
        let line = line.strip_prefix('|').unwrap_or(line);
        match requests.last_mut() {
            Some(last) if line.starts_with(' ') => {
                last.push('\n');
                last.push_str(line);
            }
            _ if line.is_empty() => {}
            _ => requests.push(line.to_string()),
        }
    }
    // 固定結果把反斜線寫成兩個。
    requests.retain(|r| is_write(&r.replace("\\\\", "\\")));
    requests
}

/// 一次 rush 執行是否符合案例。`original` 與 `rush` 是兩份固定結果，`got` 是這次的結果，
/// `missed` 是假伺服器沒有路由的請求。
pub fn judge(
    listed: &[&str],
    original: &str,
    rush: Option<&str>,
    got: &str,
    missed: &[String],
) -> Result<(), String> {
    let fail = |why: String| Err(format!("{why}\n# original\n{original}# rush\n{got}"));
    if !missed.is_empty() {
        return fail(format!("the fake server has no route for {missed:?}"));
    }
    // 請求只比對寫入的部分和順序；rush 多送寫入也算不同。
    let now: Vec<&str> = FIELDS
        .into_iter()
        .filter(|&f| match f {
            "requests" => writes(got) != writes(original),
            _ => Outcome::section(got, f) != Outcome::section(original, f),
        })
        .collect();
    if now != listed {
        return fail(format!(
            "fields that differ are {now:?}, the case lists {listed:?}"
        ));
    }
    match rush {
        None if got != original => fail("there is no recorded rush result".into()),
        Some(_) if got == original => fail("remove the recorded rush result".into()),
        Some(recorded) if recorded != got => fail(format!(
            "{:?} changed from the recorded rush result\n# recorded\n{recorded}",
            differs(got, recorded)
        )),
        _ => Ok(()),
    }
}

/// 交給原版的一次執行是否正確。`calls` 是替身記錄的呼叫：每次一行參數個數，
/// 接著每行一個參數。
pub fn judge_delegated(
    args: &[&str],
    calls: &str,
    status: &str,
    requests: &[String],
    missed: &[String],
) -> Result<(), String> {
    if !requests.is_empty() || !missed.is_empty() {
        return Err(format!(
            "rush sent requests before it delegated: {requests:?}, no route for {missed:?}"
        ));
    }
    if status != STUB_STATUS {
        return Err(format!(
            "the original exits with {STUB_STATUS}, rush with {status}"
        ));
    }
    let want = format!("{}\n{}\n", args.len(), args.join("\n"));
    if calls != want {
        return Err(format!(
            "the original must run once with {args:?}, the calls are {calls:?}"
        ));
    }
    Ok(())
}

/// 比對一個案例的 rush 結果；不符時回傳說明。
/// `FORGE_RECORD_RUSH=1` 重錄 rush 的固定結果。
pub fn check(case: &'static Case) -> Result<(), String> {
    let original = expected(case)?;
    let path = fixture("expected_rush", case);
    let rig = Rig::start(case)?;
    for locale in LOCALES {
        let got = rig.run(case, case.args, locale);
        let (listed, got) = match (&case.rush, got) {
            (
                Rush::Delegated,
                Ran::Delegated {
                    calls,
                    status,
                    requests,
                },
            ) => {
                let missed = rig.missed.lock().unwrap().clone();
                judge_delegated(case.args, &calls, &status, &requests, &missed)
                    .map_err(|e| format!("{locale}: {e}"))?;
                continue;
            }
            (Rush::Delegated, Ran::Native(o)) => {
                return Err(format!("{locale}: rush ran it itself:\n{}", o.text()))
            }
            (Rush::Native(_), Ran::Delegated { .. }) => {
                return Err(format!("{locale}: rush delegated it"))
            }
            (Rush::Native(listed), Ran::Native(o)) => (*listed, o.text()),
        };
        if env_set("FORGE_RECORD_RUSH") && locale == LOCALES[0] {
            if got == original {
                let _ = std::fs::remove_file(&path);
            } else {
                write(&path, &got)?;
            }
        }
        let recorded = std::fs::read_to_string(&path).ok();
        let missed = rig.missed.lock().unwrap().clone();
        judge(listed, &original, recorded.as_deref(), &got, &missed)
            .map_err(|e| format!("{locale}: {e}"))?;
    }
    Ok(())
}

/// 案例的指令裡，rush 自己處理而覆蓋表沒有列出的參數。
pub fn unclaimed_native_flags(case: &'static Case, command: &str) -> Vec<String> {
    // 值要能通過各個解析器；任一個被接受就算原生。
    const VALUES: [&str; 18] = [
        "1",
        "name",
        "@me",
        "k=v",
        "k:v",
        "acme/demo",
        "open",
        "in.json",
        "json",
        "number,title",
        ".",
        "all",
        "closed",
        "GET",
        "squash",
        "completed",
        "details",
        "1h",
    ];
    let claimed: Vec<String> = table::claims(case.tool)
        .into_iter()
        .filter(|c| c.command == command)
        .map(|c| c.name)
        .collect();
    let rig = Rig::start(case).expect("rig");
    let mut extra = Vec::new();
    for item in table::inventory(case.tool) {
        if item.kind != "flag" || item.command != command || claimed.contains(&item.name) {
            continue;
        }
        let name = item.name.as_str();
        let mut tries: Vec<Vec<String>> = Vec::new();
        if item.takes != "value" {
            tries.push(vec![name.into()]);
        }
        if item.takes == "value" {
            tries.extend(VALUES.map(|v| vec![name.into(), v.into()]));
        } else if item.takes == "optional" {
            // 可省略的值只能接在等號後面。
            tries.extend(VALUES.map(|v| vec![format!("{name}={v}")]));
        }
        let native = tries.iter().any(|more| {
            let mut args = case.args.to_vec();
            args.extend(more.iter().map(String::as_str));
            match rig.run(case, &args, "C") {
                Ran::Native(_) => true,
                // 先送出請求再交給原版，也算 rush 自己處理。
                Ran::Delegated { requests, .. } => !requests.is_empty(),
            }
        });
        if native {
            extra.push(item.name);
        }
    }
    extra
}
