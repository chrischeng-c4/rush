//! `gcloud auth login` and `gcloud auth application-default login` (#393).
//! Uses a throwaway HOME, cleared `RUSH_*` variables, fake OAuth clients/tokens,
//! and loopback mock HTTP servers only. Never touches `~/.config/gcloud` or
//! opens a browser.
#![cfg(target_os = "macos")]

mod common;

use common::RUSH;
use ring::digest::{digest, SHA256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const DEAD: &str = "http://127.0.0.1:1";
const FAKE_CLIENT_ID: &str = "123456789012-fakeclient.apps.googleusercontent.com";
const FAKE_CLIENT_SECRET: &str = "GOCSPX-fake-client-secret-value";
const FAKE_ACCESS_TOKEN: &str = "ya29.fake-access-token-secret-123";
const FAKE_REFRESH_TOKEN: &str = "1//0gfake-refresh-token-secret-456";
const FAKE_AUTH_CODE: &str = "4/0Afake-auth-code-secret-789";
const FAKE_EMAIL: &str = "tester@example.invalid";
const FAKE_OTHER_EMAIL: &str = "other@example.invalid";
const CLOUD_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const CHILD_TIMEOUT: Duration = Duration::from_secs(30);

struct TempHome(PathBuf);

impl TempHome {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rgl-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("daemon")).unwrap();
        Self(fs::canonicalize(dir).unwrap())
    }

    fn config_dir(&self) -> PathBuf {
        self.0.join(".config/gcloud")
    }

    fn write_file(&self, rel: &str, data: impl AsRef<[u8]>, mode: u32) -> PathBuf {
        let path = self.0.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    fn write_client_json(&self, name: &str, include_secret: bool) -> PathBuf {
        let secret_line = if include_secret {
            format!(",\n    \"client_secret\": \"{FAKE_CLIENT_SECRET}\"")
        } else {
            String::new()
        };
        let body = format!(
            r#"{{
  "installed": {{
    "client_id": "{FAKE_CLIENT_ID}"{secret_line},
    "auth_uri": "https://accounts.google.com/o/oauth2/auth",
    "token_uri": "https://oauth2.googleapis.com/token"
  }}
}}
"#
        );
        self.write_file(name, body, 0o600)
    }

    fn install_fake_gcloud(&self, marker: &Path) -> PathBuf {
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\necho original-gcloud-ran\nexit 42\n",
            marker.display()
        );
        self.write_file("bin/gcloud", script, 0o700)
    }

    fn command(&self, script: &str, oauth_base: &str) -> Command {
        let mut c = common::command(RUSH);
        common::isolated(&mut c)
            .env("HOME", &self.0)
            .env("CLOUDSDK_CONFIG", self.config_dir())
            .env("USER", "probe")
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.0.join("bin").display()),
            )
            .env("LC_ALL", "C")
            .env("RUSH_DAEMON_DIR", self.0.join("daemon"))
            .env("RUSH_GCLOUD_OAUTH_BASE", oauth_base)
            .env("RUSH_GCLOUD_NO_OPEN_BROWSER", "1")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args(["-c", script]);
        c
    }

    fn install_fake_browser(&self, log: &Path) -> PathBuf {
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nexit 0\n",
            log.display()
        );
        self.write_file("bin/fake-open", script, 0o700)
    }

    fn command_with_browser(&self, script: &str, oauth_base: &str, browser_cmd: &Path) -> Command {
        let mut c = self.command(script, oauth_base);
        c.env_remove("RUSH_GCLOUD_NO_OPEN_BROWSER")
            .env("RUSH_GCLOUD_OPEN_CMD", browser_cmd);
        c
    }

    fn files_snapshot(&self) -> BTreeMap<String, (Vec<u8>, u32)> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, (Vec<u8>, u32)>) {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.is_dir() {
                    walk(root, &path, out);
                } else if meta.is_file() {
                    let rel = path.strip_prefix(root).unwrap().display().to_string();
                    if !rel.starts_with("bin/") && !rel.starts_with("daemon/") {
                        out.insert(
                            rel,
                            (fs::read(&path).unwrap(), meta.permissions().mode() & 0o777),
                        );
                    }
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.0, &self.0, &mut out);
        out
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        fn unlock(dir: &Path) {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.is_dir() {
                    unlock(&path);
                } else if meta.is_file() {
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
                }
            }
        }
        unlock(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn b64url_nopad(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut word = [0u8; 4];
        word[1..1 + chunk.len()].copy_from_slice(chunk);
        let n = u32::from_be_bytes(word);
        for i in 0..=chunk.len() {
            out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn fake_id_token(email: &str) -> String {
    let header = b64url_nopad(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload =
        b64url_nopad(format!(r#"{{"email":"{email}","email_verified":true}}"#).as_bytes());
    format!("{header}.{payload}.fake-signature")
}

fn parse_form(body: &str) -> BTreeMap<String, String> {
    body.split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (percent_decode(k), percent_decode(v)))
        .collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(hex) = std::str::from_utf8(&b[i + 1..i + 3]) {
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1.split('#').next()?;
    query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| percent_decode(v))
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    target: String,
    body: String,
}

fn fake_oauth(
    handler: impl Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<RecordedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let records = log.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(&stream);
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                continue;
            }
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let target = parts.next().unwrap_or("").to_string();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_len = n.trim().parse().unwrap_or(0);
                }
            }
            let mut body_buf = vec![0u8; content_len];
            let _ = reader.read_exact(&mut body_buf);
            let req = RecordedRequest {
                method,
                target,
                body: String::from_utf8_lossy(&body_buf).into_owned(),
            };
            let (status, reply) = handler(&req);
            records.lock().unwrap().push(req);
            let _ = write!(
                stream,
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (base, log)
}

fn ok_token_handler(
    email: &'static str,
    scope: &'static str,
) -> impl Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static {
    move |req: &RecordedRequest| {
        if req.target == "/token" {
            let id_token = fake_id_token(email);
            let reply = format!(
                r#"{{"access_token":"{FAKE_ACCESS_TOKEN}","refresh_token":"{FAKE_REFRESH_TOKEN}","id_token":"{id_token}","expires_in":3600,"token_type":"Bearer","scope":"{scope}"}}"#
            );
            (200, reply)
        } else if req.target == "/oauth2/v2/userinfo" {
            (200, format!(r#"{{"email":"{email}"}}"#))
        } else {
            (404, "{}".into())
        }
    }
}

fn wait_output_with_timeout(mut child: Child, label: &str) -> Output {
    let started = Instant::now();
    let mut stdout_pipe = child.stdout.take().unwrap();
    let mut stderr_pipe = child.stderr.take().unwrap();
    let stdout_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if started.elapsed() >= CHILD_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            let out = stdout_thread.join().unwrap_or_default();
            let err = stderr_thread.join().unwrap_or_default();
            panic!(
                "{label}: timed out after {:?}\nstdout:\n{}\nstderr:\n{}",
                CHILD_TIMEOUT,
                String::from_utf8_lossy(&out),
                String::from_utf8_lossy(&err)
            );
        }
        thread::sleep(Duration::from_millis(10));
    };
    Output {
        status,
        stdout: stdout_thread.join().unwrap_or_default(),
        stderr: stderr_thread.join().unwrap_or_default(),
    }
}

fn run_with_timeout(mut cmd: Command, label: &str) -> Output {
    let child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{label}: failed to spawn: {e}"));
    wait_output_with_timeout(child, label)
}

fn extract_auth_url(line: &str) -> Option<String> {
    for word in line.split_whitespace() {
        let candidate = word
            .strip_prefix("--remote-bootstrap=")
            .unwrap_or(word)
            .trim_matches('"');
        if candidate.starts_with("https://") || candidate.starts_with("http://") {
            return Some(candidate.to_string());
        }
    }
    None
}

struct RunningLogin {
    child: Child,
    stdout_rx: std::sync::mpsc::Receiver<Vec<u8>>,
    stderr_rx: std::sync::mpsc::Receiver<String>,
    seen: String,
    url: String,
    started: Instant,
}

impl RunningLogin {
    fn start(mut cmd: Command) -> Self {
        let child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self::from_child(child)
    }

    fn from_child(mut child: Child) -> Self {
        let started = Instant::now();
        let mut stdout_pipe = child.stdout.take().unwrap();
        let (stdout_tx, stdout_rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout_pipe.read_to_end(&mut buf);
            let _ = stdout_tx.send(buf);
        });
        let stderr_pipe = child.stderr.take().unwrap();
        let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr_pipe);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if stderr_tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let mut seen = String::new();
        let url = loop {
            let Some(left) = CHILD_TIMEOUT.checked_sub(started.elapsed()) else {
                let _ = child.kill();
                let _ = child.wait();
                let out = stdout_rx
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap_or_default();
                panic!(
                    "timed out waiting for auth URL after {:?}\nstdout:\n{}\nstderr:\n{seen}",
                    CHILD_TIMEOUT,
                    String::from_utf8_lossy(&out)
                );
            };
            match stderr_rx.recv_timeout(left.min(Duration::from_millis(200))) {
                Ok(line) => {
                    seen.push_str(&line);
                    if let Some(found) = extract_auth_url(&line) {
                        break found;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = child.wait();
                    let out = stdout_rx
                        .recv_timeout(Duration::from_secs(2))
                        .unwrap_or_default();
                    panic!(
                        "process exited before printing auth URL\nstdout:\n{}\nstderr:\n{seen}",
                        String::from_utf8_lossy(&out)
                    );
                }
            }
        };
        Self {
            child,
            stdout_rx,
            stderr_rx,
            seen,
            url,
            started,
        }
    }

    fn drain_stderr(&mut self) {
        while let Ok(line) = self.stderr_rx.try_recv() {
            self.seen.push_str(&line);
        }
    }

    fn finish(mut self) -> Output {
        let status = loop {
            self.drain_stderr();
            if let Some(st) = self.child.try_wait().unwrap() {
                break st;
            }
            if self.started.elapsed() >= CHILD_TIMEOUT {
                let _ = self.child.kill();
                let _ = self.child.wait();
                self.drain_stderr();
                let out = self
                    .stdout_rx
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap_or_default();
                panic!(
                    "login child timed out after {:?}\nstdout:\n{}\nstderr:\n{}",
                    CHILD_TIMEOUT,
                    String::from_utf8_lossy(&out),
                    self.seen
                );
            }
            thread::sleep(Duration::from_millis(10));
        };
        while let Ok(line) = self.stderr_rx.recv_timeout(Duration::from_millis(500)) {
            self.seen.push_str(&line);
        }
        let stdout = self
            .stdout_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_default();
        Output {
            status,
            stdout,
            stderr: self.seen.into_bytes(),
        }
    }
}

fn send_callback(redirect_uri: &str, query: &str) -> String {
    let addr = redirect_uri
        .strip_prefix("http://")
        .unwrap()
        .trim_end_matches('/');
    let host_port = if addr.starts_with("localhost:") {
        format!("127.0.0.1:{}", addr.split_once(':').unwrap().1)
    } else {
        addr.to_string()
    };
    let mut stream = TcpStream::connect(host_port).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET /?{query} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn assert_no_secrets(label: &str, out: &Output, verifier: Option<&str>) {
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    for secret in [
        FAKE_CLIENT_SECRET,
        FAKE_ACCESS_TOKEN,
        FAKE_REFRESH_TOKEN,
        FAKE_AUTH_CODE,
    ] {
        assert!(
            !combined.contains(secret),
            "{label}: leaked secret {secret:?} in output:\n{combined}"
        );
    }
    if let Some(v) = verifier {
        assert!(
            !combined.contains(v),
            "{label}: leaked PKCE code_verifier in output:\n{combined}"
        );
    }
}

#[test]
fn missing_oauth_client_explains_setup_without_touching_network_or_files() {
    let home = TempHome::new("missing-client");
    let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
    let browser_log = home.0.join("browser.log");
    let browser = home.install_fake_browser(&browser_log);
    let before = home.files_snapshot();

    // CLI login missing client
    {
        let cmd = "gcloud auth login";
        let out = run_with_timeout(home.command_with_browser(cmd, &base, &browser), cmd);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{cmd}: stderr={err}");
        assert!(
            err.contains("client") && err.contains("--client-id-file"),
            "{cmd}: expected clear client setup explanation, got:\n{err}"
        );
        assert!(
            !err.contains("is not supported natively"),
            "{cmd}: missing client must not be reported as unsupported:\n{err}"
        );
    }

    // ADC login missing client must suggest ADC-usable alternatives (not CLI-only token).
    {
        let cmd = "gcloud auth application-default login";
        let out = run_with_timeout(home.command_with_browser(cmd, &base, &browser), cmd);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{cmd}: stderr={err}");
        assert!(
            err.contains("client")
                && err.contains("--client-id-file")
                && err.contains("GOOGLE_APPLICATION_CREDENTIALS"),
            "{cmd}: expected ADC-specific alternatives, got:\n{err}"
        );
        assert!(
            !err.contains("CLOUDSDK_AUTH_ACCESS_TOKEN"),
            "{cmd}: ADC missing-client message must not suggest CLI-only CLOUDSDK_AUTH_ACCESS_TOKEN:\n{err}"
        );
        assert!(
            !err.contains("is not supported natively"),
            "{cmd}: missing client must not be reported as unsupported:\n{err}"
        );
    }

    assert!(log.lock().unwrap().is_empty());
    assert!(!browser_log.exists(), "must not invoke browser launcher");
    assert_eq!(home.files_snapshot(), before);
}

#[test]
fn unsupported_login_forms_exit_3_without_original_and_handoff_with_original() {
    let home = TempHome::new("unsupported");
    let cases = [
        "gcloud auth login --cred-file=/tmp/fake.json",
        "gcloud auth login --login-config=/tmp/fake.json",
        "gcloud auth login --unknown-flag",
        "gcloud auth application-default login --login-config=/tmp/fake.json",
        "gcloud auth application-default login --unknown-flag",
    ];

    for cmd in cases {
        let out = run_with_timeout(home.command(cmd, DEAD), cmd);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{cmd}: stderr={err}");
        assert!(
            err.contains("not supported"),
            "{cmd}: expected unsupported message, got:\n{err}"
        );
    }

    let marker = home.0.join("original-ran");
    home.install_fake_gcloud(&marker);
    let out = run_with_timeout(
        home.command("gcloud auth login --cred-file=/tmp/fake.json", DEAD),
        "gcloud auth login --cred-file handoff",
    );
    assert_eq!(out.status.code(), Some(42));
    assert!(marker.exists());
}

#[test]
fn invalid_and_conflicting_flags_and_client_files_fail_cleanly() {
    let home = TempHome::new("bad-flags");
    let web_client = home.write_file(
        "web.json",
        r#"{"web":{"client_id":"id.apps.googleusercontent.com","client_secret":"s"}}"#,
        0o600,
    );
    let bad_json = home.write_file("bad.json", "{not json", 0o600);
    let empty_id = home.write_file("empty.json", r#"{"installed":{"client_id":""}}"#, 0o600);
    let bad_host = home.write_file(
        "badhost.json",
        r#"{"installed":{"client_id":"id.apps.googleusercontent.com","token_uri":"https://evil.example/token"}}"#,
        0o600,
    );
    let good_client = home.write_client_json("good.json", false);

    let cases = [
        format!("gcloud auth login --client-id-file={}", web_client.display()),
        format!("gcloud auth login --client-id-file={}", bad_json.display()),
        format!("gcloud auth login --client-id-file={}", empty_id.display()),
        format!("gcloud auth login --client-id-file={}", bad_host.display()),
        format!(
            "gcloud auth login --client-id-file={}",
            home.0.join("missing.json").display()
        ),
        format!(
            "gcloud auth login --client-id-file={} --add-quota-project-to-adc",
            good_client.display()
        ),
        format!(
            "gcloud auth login --client-id-file={} --no-browser --remote-bootstrap=https://accounts.google.com/o/oauth2/auth",
            good_client.display()
        ),
        format!(
            "gcloud auth application-default login --client-id-file={} --scopes=openid,https://www.googleapis.com/auth/userinfo.email",
            good_client.display()
        ),
    ];

    for cmd in cases {
        let out = run_with_timeout(home.command(&cmd, DEAD), &cmd);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            matches!(out.status.code(), Some(1 | 2)),
            "{cmd}: expected exit 1 or 2, got {:?}, stderr:\n{err}",
            out.status.code()
        );
        assert!(
            !err.contains("is not supported natively") && !err.contains("command not found"),
            "{cmd} must explain validation failure:\n{err}"
        );
    }
}

#[test]
fn adc_login_pkce_without_client_secret_isolates_from_cli_account() {
    let home = TempHome::new("adc-pkce");
    let client_path = home.write_client_json("client.json", false);
    let (base, log) = fake_oauth(ok_token_handler(
        FAKE_EMAIL,
        "openid https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/sqlservice.login",
    ));

    let cmd = format!(
        "gcloud auth application-default login --client-id-file={}",
        client_path.display()
    );
    let login = RunningLogin::start(home.command(&cmd, &base));

    let state = query_param(&login.url, "state").expect("missing state");
    let challenge = query_param(&login.url, "code_challenge").expect("missing code_challenge");
    assert_eq!(
        query_param(&login.url, "code_challenge_method").as_deref(),
        Some("S256")
    );
    assert_eq!(
        query_param(&login.url, "client_id").as_deref(),
        Some(FAKE_CLIENT_ID)
    );
    let redirect = query_param(&login.url, "redirect_uri").expect("missing redirect_uri");
    assert!(redirect.starts_with("http://localhost:"), "{redirect}");

    // Mismatched state must be rejected with 400 and must NOT terminate the wait.
    let bad_reply = send_callback(
        &redirect,
        &format!("state=wrong-state&code={FAKE_AUTH_CODE}"),
    );
    assert!(bad_reply.starts_with("HTTP/1.1 400"), "{bad_reply}");

    // Valid callback completes the login.
    let ok_reply = send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    assert!(ok_reply.starts_with("HTTP/1.1 200"), "{ok_reply}");

    let out = login.finish();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr:\n{err}");

    // Inspect token exchange POST body: PKCE verifier matches challenge, client_secret omitted.
    let reqs = log.lock().unwrap();
    let token_req = reqs
        .iter()
        .find(|r| r.method == "POST" && r.target == "/token")
        .expect("no POST /token request");
    let form = parse_form(&token_req.body);
    assert_eq!(
        form.get("grant_type").map(String::as_str),
        Some("authorization_code")
    );
    assert_eq!(
        form.get("client_id").map(String::as_str),
        Some(FAKE_CLIENT_ID)
    );
    assert!(
        !form.contains_key("client_secret"),
        "must omit empty client_secret in pure PKCE token POST: {form:?}"
    );
    let verifier = form.get("code_verifier").expect("missing code_verifier");
    let computed = b64url_nopad(digest(&SHA256, verifier.as_bytes()).as_ref());
    assert_eq!(computed, challenge, "PKCE S256 mismatch");
    assert_no_secrets("adc_login_pkce", &out, Some(verifier));

    // Verify ADC JSON written with 0o600 and SDK-compatible fields (including client_secret: "").
    let adc_path = home
        .config_dir()
        .join("application_default_credentials.json");
    let meta = fs::metadata(&adc_path).expect("ADC file not created");
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let adc_text = fs::read_to_string(&adc_path).unwrap();
    assert!(
        adc_text.contains(r#""type": "authorized_user""#),
        "{adc_text}"
    );
    assert!(adc_text.contains(r#""client_secret": """#), "{adc_text}");
    assert!(
        adc_text.contains(&format!(r#""refresh_token": "{FAKE_REFRESH_TOKEN}""#)),
        "{adc_text}"
    );
    assert!(
        adc_text.contains(&format!(r#""account": "{FAKE_EMAIL}""#)),
        "{adc_text}"
    );

    // CLI account isolation: credentials.db, access_tokens.db, and configurations must NOT exist.
    assert!(!home.config_dir().join("credentials.db").exists());
    assert!(!home.config_dir().join("access_tokens.db").exists());
    assert!(!home.config_dir().join("configurations").exists());
}

#[test]
fn adc_login_sends_client_secret_when_present_and_redacts_on_error() {
    let home = TempHome::new("adc-secret-redact");
    let client_path = home.write_client_json("client.json", true);
    let (base, log) = fake_oauth(|req| {
        if req.target == "/token" {
            let reply = format!(
                r#"{{"error":"invalid_grant","error_description":"bad code {FAKE_AUTH_CODE} secret {FAKE_CLIENT_SECRET} token {FAKE_ACCESS_TOKEN}"}}"#
            );
            (400, reply)
        } else {
            (404, "{}".into())
        }
    });

    let existing = home.write_file(
        ".config/gcloud/application_default_credentials.json",
        r#"{"type":"authorized_user","marker":"keep"}"#,
        0o600,
    );
    let before = fs::read_to_string(&existing).unwrap();

    let cmd = format!(
        "gcloud auth application-default login --client-id-file={}",
        client_path.display()
    );
    let login = RunningLogin::start(home.command(&cmd, &base));
    let state = query_param(&login.url, "state").unwrap();
    let redirect = query_param(&login.url, "redirect_uri").unwrap();
    send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    let out = login.finish();

    assert_ne!(out.status.code(), Some(0));
    assert_ne!(out.status.code(), Some(3), "rejected login must not exit 3");
    let reqs = log.lock().unwrap();
    let form = parse_form(&reqs[0].body);
    assert_eq!(
        form.get("client_secret").map(String::as_str),
        Some(FAKE_CLIENT_SECRET)
    );
    assert_no_secrets(
        "adc_login_secret_redact",
        &out,
        form.get("code_verifier").map(String::as_str),
    );
    assert_eq!(fs::read_to_string(&existing).unwrap(), before);
}

#[test]
fn login_failures_preserve_existing_credentials_and_classify_errors() {
    let home = TempHome::new("failures");
    let client_path = home.write_client_json("client.json", false);
    let existing = home.write_file(
        ".config/gcloud/application_default_credentials.json",
        r#"{"type":"authorized_user","marker":"keep"}"#,
        0o600,
    );
    let before = fs::read_to_string(&existing).unwrap();

    // 1. Timeout
    let mut cmd = home.command(
        &format!(
            "gcloud auth application-default login --client-id-file={}",
            client_path.display()
        ),
        DEAD,
    );
    cmd.env("RUSH_GCLOUD_LOGIN_TIMEOUT_MS", "250");
    let out = run_with_timeout(cmd, "login timeout");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0));
    assert_ne!(out.status.code(), Some(3));
    assert!(err.to_lowercase().contains("timed out"), "stderr:\n{err}");
    assert_eq!(fs::read_to_string(&existing).unwrap(), before);

    // 2. Access denied callback
    let login = RunningLogin::start(home.command(
        &format!(
            "gcloud auth application-default login --client-id-file={}",
            client_path.display()
        ),
        DEAD,
    ));
    let state = query_param(&login.url, "state").unwrap();
    let redirect = query_param(&login.url, "redirect_uri").unwrap();
    send_callback(&redirect, &format!("state={state}&error=access_denied"));
    let out = login.finish();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0));
    assert_ne!(out.status.code(), Some(3));
    assert!(err.contains("access_denied"), "stderr:\n{err}");
    assert_eq!(fs::read_to_string(&existing).unwrap(), before);

    // 3. Network error (dead token endpoint)
    let login = RunningLogin::start(home.command(
        &format!(
            "gcloud auth application-default login --client-id-file={}",
            client_path.display()
        ),
        DEAD,
    ));
    let state = query_param(&login.url, "state").unwrap();
    let redirect = query_param(&login.url, "redirect_uri").unwrap();
    send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    let out = login.finish();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0));
    assert_ne!(out.status.code(), Some(3));
    assert!(
        err.to_lowercase().contains("network") || err.to_lowercase().contains("failed to reach"),
        "expected network error classification, got:\n{err}"
    );
    assert_eq!(fs::read_to_string(&existing).unwrap(), before);

    // 4. Wrong account
    let (base, _) = fake_oauth(ok_token_handler(FAKE_OTHER_EMAIL, CLOUD_SCOPE));
    let login = RunningLogin::start(home.command(
        &format!(
            "gcloud auth application-default login {FAKE_EMAIL} --client-id-file={}",
            client_path.display()
        ),
        &base,
    ));
    let state = query_param(&login.url, "state").unwrap();
    let redirect = query_param(&login.url, "redirect_uri").unwrap();
    send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    let out = login.finish();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0));
    assert_ne!(out.status.code(), Some(3));
    assert!(err.contains(FAKE_OTHER_EMAIL), "stderr:\n{err}");
    assert_eq!(fs::read_to_string(&existing).unwrap(), before);

    // 5. Missing cloud-platform scope in granted scopes
    let (base, _) = fake_oauth(ok_token_handler(
        FAKE_EMAIL,
        "openid https://www.googleapis.com/auth/userinfo.email",
    ));
    let login = RunningLogin::start(home.command(
        &format!(
            "gcloud auth application-default login --client-id-file={}",
            client_path.display()
        ),
        &base,
    ));
    let state = query_param(&login.url, "state").unwrap();
    let redirect = query_param(&login.url, "redirect_uri").unwrap();
    send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    let out = login.finish();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0));
    assert_ne!(out.status.code(), Some(3));
    assert!(err.contains("cloud-platform"), "stderr:\n{err}");
    assert_eq!(fs::read_to_string(&existing).unwrap(), before);
}

#[test]
fn sigint_cancels_login_without_modifying_files() {
    let home = TempHome::new("sigint");
    let client_path = home.write_client_json("client.json", false);
    let before = home.files_snapshot();

    let login = RunningLogin::start(home.command(
        &format!(
            "gcloud auth application-default login --client-id-file={}",
            client_path.display()
        ),
        DEAD,
    ));
    unsafe {
        libc::kill(login.child.id() as libc::pid_t, libc::SIGINT);
    }
    let out = login.finish();
    assert_ne!(out.status.code(), Some(0));
    assert_ne!(out.status.code(), Some(3));
    assert_eq!(home.files_snapshot(), before);
}

#[test]
fn no_launch_browser_accepts_pasted_callback_url() {
    let home = TempHome::new("no-launch");
    let client_path = home.write_client_json("client.json", false);
    let browser_log = home.0.join("browser.log");
    let browser = home.install_fake_browser(&browser_log);
    let (base, _) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));

    // CLI `--no-launch-browser` retains loopback + paste support per §4.6.
    let mut cmd = home.command_with_browser(
        &format!(
            "gcloud auth login --no-launch-browser --client-id-file={}",
            client_path.display()
        ),
        &base,
        &browser,
    );
    cmd.stdin(Stdio::piped());
    let mut login = RunningLogin::start(cmd);
    let state = query_param(&login.url, "state").unwrap();
    let redirect = query_param(&login.url, "redirect_uri").unwrap();
    let mut stdin = login.child.stdin.take().unwrap();
    writeln!(stdin, "{redirect}?state={state}&code={FAKE_AUTH_CODE}").unwrap();
    drop(stdin);

    let out = login.finish();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr:\n{err}");
    assert!(
        !browser_log.exists(),
        "--no-launch-browser must not invoke browser launcher"
    );
    assert!(home.config_dir().join("credentials.db").exists());
}

#[test]
fn no_browser_and_remote_bootstrap_two_step_flow() {
    let home = TempHome::new("no-browser");
    let client_path = home.write_client_json("client.json", false);
    let browser_log = home.0.join("browser.log");
    let browser = home.install_fake_browser(&browser_log);
    let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));

    // Step 1: start --no-browser on headless machine.
    let mut headless_cmd = home.command_with_browser(
        &format!(
            "gcloud auth application-default login --no-browser --client-id-file={}",
            client_path.display()
        ),
        &base,
        &browser,
    );
    headless_cmd.stdin(Stdio::piped());
    let mut headless = RunningLogin::start(headless_cmd);
    let partial_url = headless.url.clone();
    assert!(
        query_param(&partial_url, "redirect_uri").is_none(),
        "partial URL must omit redirect_uri: {partial_url}"
    );
    let state = query_param(&partial_url, "state").expect("missing state");
    assert_eq!(
        query_param(&partial_url, "code_challenge_method").as_deref(),
        Some("S256")
    );

    // Step 2: run --remote-bootstrap on machine with browser, confirming interactively with `y`.
    let helper_cmd =
        format!("gcloud auth application-default login --remote-bootstrap=\"{partial_url}\"");
    let mut hcmd = home.command_with_browser(&helper_cmd, &base, &browser);
    hcmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut h_child = hcmd.spawn().expect("spawn helper");
    let mut h_stdin = h_child.stdin.take().unwrap();
    writeln!(h_stdin, "y").unwrap();
    drop(h_stdin);
    let helper = RunningLogin::from_child(h_child);
    assert_eq!(
        query_param(&helper.url, "state").as_deref(),
        Some(state.as_str())
    );
    let redirect = query_param(&helper.url, "redirect_uri").expect("helper missing redirect_uri");
    send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    let helper_out = helper.finish();
    let helper_err = String::from_utf8_lossy(&helper_out.stderr);
    assert_eq!(
        helper_out.status.code(),
        Some(0),
        "helper stderr:\n{helper_err}"
    );
    assert!(
        helper_out.stdout.is_empty(),
        "helper must print callback URL on stderr (matching SDK log.status), not stdout:\n{}",
        String::from_utf8_lossy(&helper_out.stdout)
    );
    let callback_line = helper_err
        .lines()
        .find(|l| l.starts_with("https://localhost:"))
        .unwrap_or_else(|| {
            panic!("helper did not print https:// callback URL to stderr:\n{helper_err}")
        })
        .to_string();

    // Step 3: paste SDK-style https:// callback URL back into headless --no-browser process.
    let mut stdin = headless.child.stdin.take().unwrap();
    writeln!(stdin, "{callback_line}").unwrap();
    drop(stdin);
    let out = headless.finish();
    assert_eq!(
        out.status.code(),
        Some(0),
        "headless stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(log.lock().unwrap().iter().any(|r| r.target == "/token"));
    assert!(home
        .config_dir()
        .join("application_default_credentials.json")
        .exists());
}

struct DaemonGuard {
    child: Child,
}

impl DaemonGuard {
    fn start(dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = common::command(RUSH);
        common::isolated(&mut cmd)
            .args(["--daemon", "--dir"])
            .arg(dir)
            .args(["--gate-limit", "4"])
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn rush --daemon");
        let sock = dir.join("rpc.sock");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&sock) {
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                if stream.write_all(b"{\"op\":\"status\"}\n").is_ok() {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) > 0 && line.contains("\"ok\":true")
                    {
                        return Self { child };
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let out = child.wait_with_output().unwrap();
        panic!(
            "rush --daemon did not start in time (sock={})\nstderr:\n{}",
            sock.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

type HeaderLog = Arc<Mutex<Vec<(RecordedRequest, String)>>>;

fn fake_server_with_headers(
    handler: impl Fn(&RecordedRequest, &str) -> (u16, String) + Send + Sync + 'static,
) -> (String, HeaderLog) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let records = log.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(&stream);
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                continue;
            }
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let target = parts.next().unwrap_or("").to_string();
            let mut content_len = 0usize;
            let mut auth = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(n) = lower.strip_prefix("content-length:") {
                    content_len = n.trim().parse().unwrap_or(0);
                } else if let Some(v) = lower.strip_prefix("authorization:") {
                    let prefix_len = line.len() - v.len();
                    auth = line[prefix_len..].trim().to_string();
                }
            }
            let mut body_buf = vec![0u8; content_len];
            let _ = reader.read_exact(&mut body_buf);
            let req = RecordedRequest {
                method,
                target,
                body: String::from_utf8_lossy(&body_buf).into_owned(),
            };
            let (status, reply) = handler(&req, &auth);
            records.lock().unwrap().push((req, auth));
            let _ = write!(
                stream,
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (base, log)
}

#[test]
fn cli_login_end_to_end_reads_fake_api_without_and_with_daemon() {
    let home = TempHome::new("e2e");
    let client_path = home.write_client_json("client.json", false);
    let (oauth_base, oauth_log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
    let (api_base, api_log) = fake_server_with_headers(|req, auth| {
        if req.target.starts_with("/v1/projects") {
            if auth != format!("Bearer {FAKE_ACCESS_TOKEN}") {
                return (
                    401,
                    r#"{"error":{"code":401,"message":"bad token"}}"#.into(),
                );
            }
            (
                200,
                r#"{"projects":[{"projectId":"demo-proj","name":"Demo Project","lifecycleState":"ACTIVE"}]}"#.into(),
            )
        } else {
            (404, "{}".into())
        }
    });

    // 1. Browser login (no original gcloud, pure PKCE without client_secret).
    let login_cmd = format!(
        "gcloud auth login --project=demo-proj --client-id-file={}",
        client_path.display()
    );
    let login = RunningLogin::start(home.command(&login_cmd, &oauth_base));
    let state = query_param(&login.url, "state").expect("missing state");
    let redirect = query_param(&login.url, "redirect_uri").expect("missing redirect_uri");
    let reply = send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let out = login.finish();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "login stderr:\n{err}");
    assert_no_secrets("e2e_login", &out, None);

    // Check credentials.db, access_tokens.db, legacy_credentials, active_config, permissions.
    let cfg = home.config_dir();
    for db in ["credentials.db", "access_tokens.db"] {
        let meta = fs::metadata(cfg.join(db)).unwrap_or_else(|e| panic!("missing {db}: {e}"));
        assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{db} mode");
    }
    assert_eq!(
        fs::read_to_string(cfg.join("active_config")).unwrap(),
        "default"
    );
    let ini = fs::read_to_string(cfg.join("configurations/config_default")).unwrap();
    assert!(ini.contains(&format!("account = {FAKE_EMAIL}")), "{ini}");
    assert!(ini.contains("project = demo-proj"), "{ini}");
    let legacy_adc = cfg
        .join("legacy_credentials")
        .join(FAKE_EMAIL)
        .join("adc.json");
    assert_eq!(
        fs::metadata(&legacy_adc).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let legacy_text = fs::read_to_string(&legacy_adc).unwrap();
    assert!(
        legacy_text.contains(r#""type": "authorized_user""#)
            && legacy_text.contains(r#""client_secret": """#),
        "unexpected legacy adc.json:\n{legacy_text}"
    );
    let db_check = common::command("/usr/bin/python3")
        .args([
            "-c",
            "import json, sqlite3, sys; con=sqlite3.connect(sys.argv[1]); row=con.execute('SELECT value FROM credentials WHERE account_id=?', (sys.argv[2],)).fetchone(); data=json.loads(row[0].decode() if isinstance(row[0], bytes) else row[0]); assert data['token_uri']=='https://oauth2.googleapis.com/token', data",
        ])
        .arg(cfg.join("credentials.db"))
        .arg(FAKE_EMAIL)
        .output()
        .unwrap();
    assert!(
        db_check.status.success(),
        "credentials.db check failed: {}",
        String::from_utf8_lossy(&db_check.stderr)
    );
    assert!(
        !cfg.join("application_default_credentials.json").exists(),
        "CLI login without --update-adc must not write ADC"
    );
    assert!(oauth_log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.target == "/token"));

    // 2. Read fake API WITHOUT daemon (no original gcloud, no CLOUDSDK_AUTH_ACCESS_TOKEN).
    let mut tok_cmd = home.command("gcloud auth print-access-token", &oauth_base);
    tok_cmd.env("RUSH_GCLOUD_API_BASE", &api_base);
    let tok_out = run_with_timeout(tok_cmd, "e2e print-access-token no daemon");
    assert_eq!(
        tok_out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&tok_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&tok_out.stdout).trim(),
        FAKE_ACCESS_TOKEN
    );

    let mut read_cmd = home.command("gcloud projects list --format=json", &oauth_base);
    read_cmd.env("RUSH_GCLOUD_API_BASE", &api_base);
    let read_out = run_with_timeout(read_cmd, "e2e projects list no daemon");
    assert_eq!(
        read_out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&read_out.stderr)
    );
    let read_stdout = String::from_utf8_lossy(&read_out.stdout);
    assert!(read_stdout.contains("demo-proj"), "stdout:\n{read_stdout}");

    // 3. Read fake API WITH daemon (no original gcloud on either client or daemon PATH).
    let daemon_dir = home.0.join("daemon");
    let _daemon = DaemonGuard::start(
        &daemon_dir,
        &[
            ("RUSH_GCLOUD_API_BASE", &api_base),
            ("RUSH_GCLOUD_OAUTH_BASE", &oauth_base),
        ],
    );
    let mut d_read_cmd = home.command("gcloud projects list --format=json", &oauth_base);
    d_read_cmd
        .env("RUSH_DAEMON_DIR", &daemon_dir)
        .env("RUSH_GCLOUD_API_BASE", &api_base);
    let d_read_out = run_with_timeout(d_read_cmd, "e2e projects list with daemon");
    assert_eq!(
        d_read_out.status.code(),
        Some(0),
        "daemon read stderr:\n{}",
        String::from_utf8_lossy(&d_read_out.stderr)
    );
    let d_stdout = String::from_utf8_lossy(&d_read_out.stdout);
    assert!(d_stdout.contains("demo-proj"), "daemon stdout:\n{d_stdout}");

    let calls = api_log.lock().unwrap();
    assert!(
        calls.len() >= 2,
        "expected fake API calls both without and with daemon, got {}",
        calls.len()
    );
    assert!(calls
        .iter()
        .all(|(_, auth)| auth == &format!("Bearer {FAKE_ACCESS_TOKEN}")));
}

fn sqlite_exec(db: &Path, sql: &str) {
    let out = common::command("/usr/bin/python3")
        .args([
            "-c",
            "import sqlite3, sys; con=sqlite3.connect(sys.argv[1]); con.executescript(sys.argv[2]); con.commit(); con.close()",
        ])
        .arg(db)
        .arg(sql)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "sqlite_exec failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn sqlite_query(db: &Path, sql: &str) -> String {
    let out = common::command("/usr/bin/python3")
        .args([
            "-c",
            "import json, sqlite3, sys; con=sqlite3.connect(sys.argv[1]); rows=con.execute(sys.argv[2]).fetchall(); print(json.dumps(rows)); con.close()",
        ])
        .arg(db)
        .arg(sql)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "sqlite_query failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn seed_account(cfg: &Path, account: &str, refresh: &str, cached_token: Option<&str>) {
    fs::create_dir_all(cfg.join("configurations")).unwrap();
    let cred = format!(
        r#"{{"client_id":"{FAKE_CLIENT_ID}","client_secret":"","refresh_token":"{refresh}","revoke_uri":"https://oauth2.googleapis.com/revoke","scopes":["{CLOUD_SCOPE}"],"token_uri":"https://oauth2.googleapis.com/token","type":"authorized_user","universe_domain":"googleapis.com"}}"#
    );
    let sql = format!(
        "CREATE TABLE IF NOT EXISTS credentials (account_id TEXT PRIMARY KEY, value BLOB);\n\
         REPLACE INTO credentials (account_id, value) VALUES ('{account}', '{cred}');\n"
    );
    sqlite_exec(&cfg.join("credentials.db"), &sql);
    fs::set_permissions(
        cfg.join("credentials.db"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();

    let tok_sql = if let Some(tok) = cached_token {
        format!(
            "CREATE TABLE IF NOT EXISTS access_tokens (account_id TEXT PRIMARY KEY, access_token TEXT, token_expiry TIMESTAMP, rapt_token TEXT, id_token TEXT, regional_access_boundary TEXT, regional_access_boundary_expiry TIMESTAMP);\n\
             REPLACE INTO access_tokens (account_id, access_token, token_expiry) VALUES ('{account}', '{tok}', '2099-01-01 00:00:00');\n"
        )
    } else {
        "CREATE TABLE IF NOT EXISTS access_tokens (account_id TEXT PRIMARY KEY, access_token TEXT, token_expiry TIMESTAMP, rapt_token TEXT, id_token TEXT, regional_access_boundary TEXT, regional_access_boundary_expiry TIMESTAMP);\n".to_string()
    };
    sqlite_exec(&cfg.join("access_tokens.db"), &tok_sql);
    fs::set_permissions(
        cfg.join("access_tokens.db"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
}

#[test]
fn login_step0_failures_stop_before_browser_network_or_file_changes() {
    // 1. Read-only credentials.db
    {
        let home = TempHome::new("s0-ro-cred");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        seed_account(&cfg, FAKE_EMAIL, "1//old-ref", Some("old-tok"));
        fs::set_permissions(
            cfg.join("credentials.db"),
            fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let before = home.files_snapshot();
        let out = run_with_timeout(
            home.command(
                &format!(
                    "gcloud auth login --client-id-file={}",
                    client_path.display()
                ),
                &base,
            ),
            "step0 ro credentials.db",
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(log.lock().unwrap().is_empty(), "must not hit OAuth server");
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains("http://localhost:"),
            "must not start browser flow:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(home.files_snapshot(), before);
    }

    // 2. NONE configuration with --activate
    {
        let home = TempHome::new("s0-none");
        let client_path = home.write_client_json("client.json", false);
        home.write_file(".config/gcloud/active_config", "NONE", 0o600);
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let before = home.files_snapshot();
        let out = run_with_timeout(
            home.command(
                &format!(
                    "gcloud auth login --client-id-file={}",
                    client_path.display()
                ),
                &base,
            ),
            "step0 NONE config",
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(home.files_snapshot(), before);
    }

    // 3. Invalid --project value
    {
        let home = TempHome::new("s0-bad-proj");
        let client_path = home.write_client_json("client.json", false);
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let before = home.files_snapshot();
        let out = run_with_timeout(
            home.command(
                &format!(
                    "gcloud auth login --project='BAD PROJECT!' --client-id-file={}",
                    client_path.display()
                ),
                &base,
            ),
            "step0 invalid project",
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(home.files_snapshot(), before);
    }

    // 4. Known [ACCOUNT] whose legacy_credentials/<account>/adc.json is a directory
    {
        let home = TempHome::new("s0-legacy-dir");
        let client_path = home.write_client_json("client.json", false);
        let bad_adc = home
            .config_dir()
            .join("legacy_credentials")
            .join(FAKE_EMAIL)
            .join("adc.json");
        fs::create_dir_all(&bad_adc).unwrap();
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let before = home.files_snapshot();
        let out = run_with_timeout(
            home.command(
                &format!(
                    "gcloud auth login {FAKE_EMAIL} --force --client-id-file={}",
                    client_path.display()
                ),
                &base,
            ),
            "step0 legacy dir",
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(home.files_snapshot(), before);
    }

    // 5. --update-adc with ADC path as directory
    {
        let home = TempHome::new("s0-adc-dir");
        let client_path = home.write_client_json("client.json", false);
        fs::create_dir_all(
            home.config_dir()
                .join("application_default_credentials.json"),
        )
        .unwrap();
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let before = home.files_snapshot();
        let out = run_with_timeout(
            home.command(
                &format!(
                    "gcloud auth login --update-adc --client-id-file={}",
                    client_path.display()
                ),
                &base,
            ),
            "step0 update-adc dir",
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(home.files_snapshot(), before);
    }

    // 6. application-default login with ADC path as directory
    {
        let home = TempHome::new("s0-adc-login-dir");
        let client_path = home.write_client_json("client.json", false);
        fs::create_dir_all(
            home.config_dir()
                .join("application_default_credentials.json"),
        )
        .unwrap();
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let before = home.files_snapshot();
        let out = run_with_timeout(
            home.command(
                &format!(
                    "gcloud auth application-default login --client-id-file={}",
                    client_path.display()
                ),
                &base,
            ),
            "step0 adc login dir",
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(log.lock().unwrap().is_empty());
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains("http://localhost:"),
            "must not start browser flow"
        );
        assert_eq!(home.files_snapshot(), before);
    }

    // 7. CLI DB read-only must NOT block `application-default login` (identity isolation).
    {
        let home = TempHome::new("s0-adc-isolated");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        seed_account(&cfg, FAKE_EMAIL, "1//old-ref", Some("old-tok"));
        fs::set_permissions(
            cfg.join("credentials.db"),
            fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        home.write_file(".config/gcloud/active_config", "NONE", 0o600);
        let (base, _) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth application-default login --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        assert_eq!(
            out.status.code(),
            Some(0),
            "stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(cfg.join("application_default_credentials.json").is_file());
    }
}

#[test]
fn login_steps_1_through_6_partial_failures_and_remediation() {
    // Unknown account legacy dir fails BEFORE Step 1 (old token & DB untouched).
    {
        let home = TempHome::new("unknown-acct-legacy");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        seed_account(&cfg, FAKE_EMAIL, "1//old-ref", Some("old-tok"));
        let bad_adc = cfg
            .join("legacy_credentials")
            .join(FAKE_EMAIL)
            .join("adc.json");
        let (base, _) = fake_oauth(move |req| {
            if req.target == "/token" {
                fs::create_dir_all(&bad_adc).unwrap();
                let id = fake_id_token(FAKE_EMAIL);
                (
                    200,
                    format!(
                        r#"{{"access_token":"{FAKE_ACCESS_TOKEN}","refresh_token":"{FAKE_REFRESH_TOKEN}","id_token":"{id}","expires_in":3600,"token_type":"Bearer","scope":"openid {CLOUD_SCOPE}"}}"#
                    ),
                )
            } else {
                (404, "{}".into())
            }
        });
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        assert_eq!(out.status.code(), Some(1));
        assert_no_secrets("unknown-acct-legacy", &out, None);
        assert!(
            sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")
                .contains("1//old-ref")
        );
        assert!(sqlite_query(
            &cfg.join("access_tokens.db"),
            "SELECT access_token FROM access_tokens"
        )
        .contains("old-tok"));
    }

    // Step 1 fail: trigger blocks DELETE on access_tokens.
    {
        let home = TempHome::new("step1-fail");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        seed_account(&cfg, FAKE_EMAIL, "1//old-ref", Some("old-tok"));
        home.write_file(".config/gcloud/active_config", "default", 0o600);
        home.write_file(
            ".config/gcloud/configurations/config_default",
            "[core]\naccount = prev@example.invalid\n",
            0o600,
        );
        sqlite_exec(
            &cfg.join("access_tokens.db"),
            "CREATE TRIGGER block_del BEFORE DELETE ON access_tokens BEGIN SELECT RAISE(ABORT, 'blocked-del'); END;",
        );
        let (base, _) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login {FAKE_EMAIL} --force --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        assert_eq!(out.status.code(), Some(1));
        assert_no_secrets("step1-fail", &out, None);
        assert!(
            sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")
                .contains("1//old-ref")
        );
        assert!(sqlite_query(
            &cfg.join("access_tokens.db"),
            "SELECT access_token FROM access_tokens"
        )
        .contains("old-tok"));
        assert!(
            fs::read_to_string(cfg.join("configurations/config_default"))
                .unwrap()
                .contains("prev@example.invalid")
        );
        // Rerun after removing the Step 1 failure cause must succeed and be usable.
        sqlite_exec(&cfg.join("access_tokens.db"), "DROP TRIGGER block_del;");
        let retry = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login {FAKE_EMAIL} --force --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let rs = query_param(&retry.url, "state").unwrap();
        let rr = query_param(&retry.url, "redirect_uri").unwrap();
        send_callback(&rr, &format!("state={rs}&code={FAKE_AUTH_CODE}"));
        let retry_out = retry.finish();
        assert_eq!(
            retry_out.status.code(),
            Some(0),
            "step1 retry stderr:\n{}",
            String::from_utf8_lossy(&retry_out.stderr)
        );
        let tok_out = run_with_timeout(
            home.command("gcloud auth print-access-token", &base),
            "step1 retry print-access-token",
        );
        assert_eq!(tok_out.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&tok_out.stdout).trim(),
            FAKE_ACCESS_TOKEN
        );
    }

    // Step 2 fail: trigger blocks REPLACE/INSERT on credentials.
    {
        let home = TempHome::new("step2-fail");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        seed_account(&cfg, FAKE_EMAIL, "1//old-ref", Some("old-tok"));
        home.write_file(".config/gcloud/active_config", "default", 0o600);
        home.write_file(
            ".config/gcloud/configurations/config_default",
            "[core]\naccount = prev@example.invalid\n",
            0o600,
        );
        sqlite_exec(
            &cfg.join("credentials.db"),
            "CREATE TRIGGER block_ins BEFORE INSERT ON credentials BEGIN SELECT RAISE(ABORT, 'blocked-ins'); END;",
        );
        let (base, _) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login {FAKE_EMAIL} --force --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        assert_eq!(out.status.code(), Some(1));
        assert_no_secrets("step2-fail", &out, None);
        assert_eq!(
            sqlite_query(
                &cfg.join("access_tokens.db"),
                "SELECT access_token FROM access_tokens"
            ),
            "[]",
            "old token cache must already be cleared in step 1"
        );
        assert!(
            sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")
                .contains("1//old-ref")
        );
        assert!(
            fs::read_to_string(cfg.join("configurations/config_default"))
                .unwrap()
                .contains("prev@example.invalid")
        );
        // Rerun after removing the Step 2 failure cause must succeed and be usable.
        sqlite_exec(&cfg.join("credentials.db"), "DROP TRIGGER block_ins;");
        let retry = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login {FAKE_EMAIL} --force --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let rs = query_param(&retry.url, "state").unwrap();
        let rr = query_param(&retry.url, "redirect_uri").unwrap();
        send_callback(&rr, &format!("state={rs}&code={FAKE_AUTH_CODE}"));
        let retry_out = retry.finish();
        assert_eq!(
            retry_out.status.code(),
            Some(0),
            "step2 retry stderr:\n{}",
            String::from_utf8_lossy(&retry_out.stderr)
        );
        let tok_out = run_with_timeout(
            home.command("gcloud auth print-access-token", &base),
            "step2 retry print-access-token",
        );
        assert_eq!(tok_out.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&tok_out.stdout).trim(),
            FAKE_ACCESS_TOKEN
        );
    }

    // Step 3 fail: legacy dir created after token exchange fails -> cred saved, config unchanged, remediation says --force.
    {
        let home = TempHome::new("step3-fail");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        seed_account(&cfg, FAKE_EMAIL, "1//old-ref", Some("old-tok"));
        home.write_file(".config/gcloud/active_config", "default", 0o600);
        home.write_file(
            ".config/gcloud/configurations/config_default",
            "[core]\naccount = prev@example.invalid\n",
            0o600,
        );
        let legacy_dir = cfg.join("legacy_credentials").join(FAKE_EMAIL);
        fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_adc_for_cb = legacy_dir.join("adc.json");
        let (base, oauth_log) = fake_oauth(move |req| {
            if req.target == "/token" {
                fs::create_dir_all(&legacy_adc_for_cb).unwrap();
                let id = fake_id_token(FAKE_EMAIL);
                (
                    200,
                    format!(
                        r#"{{"access_token":"{FAKE_ACCESS_TOKEN}","refresh_token":"{FAKE_REFRESH_TOKEN}","id_token":"{id}","expires_in":3600,"token_type":"Bearer","scope":"openid {CLOUD_SCOPE}"}}"#
                    ),
                )
            } else {
                (404, "{}".into())
            }
        });
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login {FAKE_EMAIL} --force --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "stderr:\n{err}");
        assert_no_secrets("step3-fail", &out, None);
        assert!(
            err.contains(&format!("gcloud config set account {FAKE_EMAIL}"))
                && err.contains("--force"),
            "expected remediation with --force, got:\n{err}"
        );
        assert!(
            sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")
                .contains(FAKE_REFRESH_TOKEN)
        );
        assert!(
            fs::read_to_string(cfg.join("configurations/config_default"))
                .unwrap()
                .contains("prev@example.invalid")
        );
        let auth_code_calls_before = oauth_log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| {
                parse_form(&r.body).get("grant_type").map(String::as_str)
                    == Some("authorization_code")
            })
            .count();
        let fix = run_with_timeout(
            home.command(&format!("gcloud config set account {FAKE_EMAIL}"), &base),
            "step3 remediation",
        );
        assert_eq!(fix.status.code(), Some(0));
        let tok = run_with_timeout(
            home.command("gcloud auth print-access-token", &base),
            "step3 print-access-token",
        );
        assert_eq!(tok.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&tok.stdout).trim(),
            FAKE_ACCESS_TOKEN
        );
        let auth_code_calls_after = oauth_log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| {
                parse_form(&r.body).get("grant_type").map(String::as_str)
                    == Some("authorization_code")
            })
            .count();
        assert_eq!(
            auth_code_calls_after, auth_code_calls_before,
            "step3 remediation + token read must not trigger a new OAuth login"
        );
    }

    // Step 4 fail: --update-adc fails after credentials.db saved -> old ADC preserved byte-for-byte & config unchanged.
    {
        let home = TempHome::new("step4-fail");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        let old_adc_bytes = br#"{"type":"authorized_user","marker":"keep-adc"}"#;
        let old_adc = home.write_file(
            ".config/gcloud/application_default_credentials.json",
            old_adc_bytes,
            0o600,
        );
        home.write_file(".config/gcloud/active_config", "default", 0o600);
        home.write_file(
            ".config/gcloud/configurations/config_default",
            "[core]\naccount = prev@example.invalid\n",
            0o600,
        );
        let (base, oauth_log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login --update-adc --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        // Block `write_adc`'s temp file creation without touching the existing ADC file.
        let pid = login.child.id();
        let mut temp_obstacles = Vec::new();
        for seq in 0..5 {
            let obs = cfg.join(format!(
                ".application_default_credentials.json.rush-tmp-{pid}-{seq}"
            ));
            fs::create_dir_all(&obs).unwrap();
            temp_obstacles.push(obs);
        }
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        for obs in &temp_obstacles {
            let _ = fs::remove_dir_all(obs);
        }
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "stderr:\n{err}");
        assert_no_secrets("step4-fail", &out, None);
        assert!(
            err.contains(&format!("gcloud config set account {FAKE_EMAIL}"))
                && err.contains("--force"),
            "expected remediation with --force, got:\n{err}"
        );
        assert_eq!(
            fs::read(&old_adc).unwrap(),
            old_adc_bytes,
            "old ADC must remain byte-for-byte intact on disk"
        );
        assert!(
            sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")
                .contains(FAKE_REFRESH_TOKEN)
        );
        assert!(
            fs::read_to_string(cfg.join("configurations/config_default"))
                .unwrap()
                .contains("prev@example.invalid")
        );
        let auth_code_calls_before = oauth_log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| {
                parse_form(&r.body).get("grant_type").map(String::as_str)
                    == Some("authorization_code")
            })
            .count();
        let fix = run_with_timeout(
            home.command(&format!("gcloud config set account {FAKE_EMAIL}"), &base),
            "step4 remediation",
        );
        assert_eq!(fix.status.code(), Some(0));
        let tok = run_with_timeout(
            home.command("gcloud auth print-access-token", &base),
            "step4 print-access-token",
        );
        assert_eq!(tok.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&tok.stdout).trim(),
            FAKE_ACCESS_TOKEN
        );
        let auth_code_calls_after = oauth_log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| {
                parse_form(&r.body).get("grant_type").map(String::as_str)
                    == Some("authorization_code")
            })
            .count();
        assert_eq!(
            auth_code_calls_after, auth_code_calls_before,
            "step4 remediation + token read must not trigger a new OAuth login"
        );
    }

    // Step 5 fail: non-default --configuration=work + --project=new-proj fails on config write.
    {
        let home = TempHome::new("step5-fail");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        home.write_file(".config/gcloud/active_config", "default", 0o600);
        home.write_file(
            ".config/gcloud/configurations/config_default",
            "[core]\naccount = def@example.invalid\n",
            0o600,
        );
        home.write_file(
            ".config/gcloud/configurations/config_work",
            "[core]\naccount = old-work@example.invalid\nproject = old-proj\n",
            0o600,
        );
        let cfg_dir_for_cb = cfg.join("configurations");
        let (base, oauth_log) = fake_oauth(move |req| {
            if req.target == "/token" {
                let _ = fs::set_permissions(&cfg_dir_for_cb, fs::Permissions::from_mode(0o500));
                let id = fake_id_token(FAKE_EMAIL);
                (
                    200,
                    format!(
                        r#"{{"access_token":"{FAKE_ACCESS_TOKEN}","refresh_token":"{FAKE_REFRESH_TOKEN}","id_token":"{id}","expires_in":3600,"token_type":"Bearer","scope":"openid {CLOUD_SCOPE}"}}"#
                    ),
                )
            } else {
                (404, "{}".into())
            }
        });
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login --configuration=work --project=new-proj --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        let _ = fs::set_permissions(
            cfg.join("configurations"),
            fs::Permissions::from_mode(0o700),
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "stderr:\n{err}");
        assert_no_secrets("step5-fail", &out, None);
        assert!(
            err.contains(&format!(
                "gcloud config set account {FAKE_EMAIL} --configuration work"
            )) && err.contains("gcloud config set project new-proj --configuration work"),
            "expected remediation with --configuration work, got:\n{err}"
        );
        assert!(
            sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")
                .contains(FAKE_REFRESH_TOKEN)
        );
        let work_ini = fs::read_to_string(cfg.join("configurations/config_work")).unwrap();
        assert!(work_ini.contains("old-work@example.invalid"), "{work_ini}");
        assert!(work_ini.contains("old-proj"), "{work_ini}");

        // Running the printed remediation commands must work with 0 extra OAuth calls.
        let auth_code_calls_before = oauth_log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| {
                parse_form(&r.body).get("grant_type").map(String::as_str)
                    == Some("authorization_code")
            })
            .count();
        let r1 = run_with_timeout(
            home.command(
                &format!("gcloud config set account {FAKE_EMAIL} --configuration work"),
                &base,
            ),
            "step5 remediation account",
        );
        let r2 = run_with_timeout(
            home.command(
                "gcloud config set project new-proj --configuration work",
                &base,
            ),
            "step5 remediation project",
        );
        assert_eq!(r1.status.code(), Some(0));
        assert_eq!(r2.status.code(), Some(0));
        let work_acct = run_with_timeout(
            home.command(
                "gcloud config get-value account --configuration work",
                &base,
            ),
            "step5 get account work",
        );
        assert_eq!(
            String::from_utf8_lossy(&work_acct.stdout).trim(),
            FAKE_EMAIL
        );
        let work_proj = run_with_timeout(
            home.command(
                "gcloud config get-value project --configuration work",
                &base,
            ),
            "step5 get project work",
        );
        assert_eq!(
            String::from_utf8_lossy(&work_proj.stdout).trim(),
            "new-proj"
        );
        let def_acct = run_with_timeout(
            home.command("gcloud config get-value account", &base),
            "step5 default unchanged",
        );
        assert_eq!(
            String::from_utf8_lossy(&def_acct.stdout).trim(),
            "def@example.invalid"
        );
        let work_tok = run_with_timeout(
            home.command("gcloud auth print-access-token --configuration work", &base),
            "step5 print-access-token work",
        );
        assert_eq!(work_tok.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&work_tok.stdout).trim(),
            FAKE_ACCESS_TOKEN
        );
        let auth_code_calls_after = oauth_log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| {
                parse_form(&r.body).get("grant_type").map(String::as_str)
                    == Some("authorization_code")
            })
            .count();
        assert_eq!(
            auth_code_calls_after, auth_code_calls_before,
            "step5 remediation + token read must not trigger a new OAuth login"
        );
    }

    // Step 6 fail: trigger blocks INSERT on access_tokens while DELETE succeeds -> exit 0 + WARNING, next read re-fetches.
    {
        let home = TempHome::new("step6-fail");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        seed_account(&cfg, FAKE_EMAIL, "1//old-ref", Some("old-tok"));
        home.write_file(".config/gcloud/active_config", "default", 0o600);
        home.write_file(
            ".config/gcloud/configurations/config_default",
            "[core]\naccount = prev@example.invalid\n",
            0o600,
        );
        sqlite_exec(
            &cfg.join("access_tokens.db"),
            "CREATE TRIGGER block_ins_tok BEFORE INSERT ON access_tokens BEGIN SELECT RAISE(ABORT, 'blocked-tok-ins'); END;",
        );
        let (base, oauth_log) = fake_oauth(|req| {
            if req.target == "/token" {
                let form = parse_form(&req.body);
                if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
                    return (
                        200,
                        r#"{"access_token":"ya29.step6-refetched","expires_in":3600,"token_type":"Bearer"}"#
                            .into(),
                    );
                }
                let id = fake_id_token(FAKE_EMAIL);
                return (
                    200,
                    format!(
                        r#"{{"access_token":"{FAKE_ACCESS_TOKEN}","refresh_token":"{FAKE_REFRESH_TOKEN}","id_token":"{id}","expires_in":3600,"token_type":"Bearer","scope":"openid {CLOUD_SCOPE}"}}"#
                    ),
                );
            }
            (404, "{}".into())
        });
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login {FAKE_EMAIL} --force --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "step 6 must exit 0:\n{err}");
        assert!(err.contains("WARNING"), "step 6 must warn:\n{err}");
        assert_no_secrets("step6-fail", &out, None);
        assert!(
            sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")
                .contains(FAKE_REFRESH_TOKEN)
        );
        assert_eq!(
            sqlite_query(
                &cfg.join("access_tokens.db"),
                "SELECT access_token FROM access_tokens"
            ),
            "[]",
            "old token cache must be cleared and failed insert leaves no stale entry"
        );
        assert!(
            fs::read_to_string(cfg.join("configurations/config_default"))
                .unwrap()
                .contains(FAKE_EMAIL)
        );
        // Next read must re-fetch from `/token` using the new credential.
        sqlite_exec(&cfg.join("access_tokens.db"), "DROP TRIGGER block_ins_tok;");
        let next_tok = run_with_timeout(
            home.command("gcloud auth print-access-token", &base),
            "step6 next read re-fetches",
        );
        assert_eq!(next_tok.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&next_tok.stdout).trim(),
            "ya29.step6-refetched"
        );
        assert!(
            oauth_log.lock().unwrap().iter().any(|r| parse_form(&r.body)
                .get("grant_type")
                .map(String::as_str)
                == Some("refresh_token")),
            "step6 next read must hit /token refresh"
        );
    }
}

#[test]
fn login_without_expires_in_clears_old_token_cache_with_and_without_daemon() {
    let home = TempHome::new("no-expires");
    let client_path = home.write_client_json("client.json", false);
    let cfg = home.config_dir();
    seed_account(&cfg, FAKE_EMAIL, "1//old-ref", Some("old-stale-token"));
    home.write_file(".config/gcloud/active_config", "default", 0o600);
    home.write_file(
        ".config/gcloud/configurations/config_default",
        format!("[core]\naccount = {FAKE_EMAIL}\nproject = demo-proj\n"),
        0o600,
    );

    let (oauth_base, _) = fake_oauth(|req| {
        if req.target == "/token" {
            let form = parse_form(&req.body);
            if form.get("grant_type").map(String::as_str) == Some("authorization_code") {
                let id = fake_id_token(FAKE_EMAIL);
                // Intentionally omit `expires_in`.
                return (
                    200,
                    format!(
                        r#"{{"access_token":"ya29.login-no-exp","refresh_token":"1//new-ref","id_token":"{id}","token_type":"Bearer","scope":"openid {CLOUD_SCOPE}"}}"#
                    ),
                );
            }
            if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
                assert_eq!(
                    form.get("refresh_token").map(String::as_str),
                    Some("1//new-ref"),
                    "refresh must use the new credential"
                );
                return (
                    200,
                    r#"{"access_token":"ya29.refreshed-fresh","expires_in":3600,"token_type":"Bearer"}"#
                        .into(),
                );
            }
        }
        (404, "{}".into())
    });
    let (api_base, api_log) = fake_server_with_headers(|req, auth| {
        if req.target.starts_with("/v1/projects") {
            if auth != "Bearer ya29.refreshed-fresh" {
                return (
                    401,
                    r#"{"error":{"code":401,"message":"stale token"}}"#.into(),
                );
            }
            (
                200,
                r#"{"projects":[{"projectId":"demo-proj","name":"Demo","lifecycleState":"ACTIVE"}]}"#
                    .into(),
            )
        } else {
            (404, "{}".into())
        }
    });

    // Warm daemon RAM cache with the old stale token before login.
    let daemon_dir = home.0.join("daemon");
    let _daemon = DaemonGuard::start(
        &daemon_dir,
        &[
            ("RUSH_GCLOUD_API_BASE", &api_base),
            ("RUSH_GCLOUD_OAUTH_BASE", &oauth_base),
        ],
    );
    let mut warm_cmd = home.command("gcloud auth print-access-token", &oauth_base);
    warm_cmd
        .env("RUSH_DAEMON_DIR", &daemon_dir)
        .env("RUSH_GCLOUD_API_BASE", &api_base);
    let warm_out = run_with_timeout(warm_cmd, "warm daemon cache");
    assert_eq!(
        String::from_utf8_lossy(&warm_out.stdout).trim(),
        "old-stale-token"
    );

    // Login with --force and NO expires_in in response.
    let mut login_cmd = home.command(
        &format!(
            "gcloud auth login --force --client-id-file={}",
            client_path.display()
        ),
        &oauth_base,
    );
    login_cmd.env("RUSH_DAEMON_DIR", &daemon_dir);
    let login = RunningLogin::start(login_cmd);
    let state = query_param(&login.url, "state").unwrap();
    let redirect = query_param(&login.url, "redirect_uri").unwrap();
    send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    let out = login.finish();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        sqlite_query(
            &cfg.join("access_tokens.db"),
            "SELECT access_token FROM access_tokens"
        ),
        "[]",
        "old token cache must be cleared even when login returns no expires_in"
    );

    // Read WITH daemon must NOT serve old-stale-token.
    let mut d_read = home.command("gcloud projects list --format=json", &oauth_base);
    d_read
        .env("RUSH_DAEMON_DIR", &daemon_dir)
        .env("RUSH_GCLOUD_API_BASE", &api_base);
    let d_out = run_with_timeout(d_read, "read with daemon after no-expires login");
    assert_eq!(
        d_out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&d_out.stderr)
    );

    // Read WITHOUT daemon must also use the refreshed token.
    let mut n_read = home.command("gcloud projects list --format=json", &oauth_base);
    n_read
        .env("RUSH_DAEMON_DIR", home.0.join("no-d"))
        .env("RUSH_GCLOUD_API_BASE", &api_base);
    let n_out = run_with_timeout(n_read, "read without daemon after no-expires login");
    assert_eq!(
        n_out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&n_out.stderr)
    );

    let calls = api_log.lock().unwrap();
    assert!(calls.len() >= 2);
    assert!(calls
        .iter()
        .all(|(_, auth)| auth == "Bearer ya29.refreshed-fresh"));
}

#[test]
fn browser_launcher_stub_positive_control_records_url_without_secrets() {
    let home = TempHome::new("browser-ctrl");
    let client_path = home.write_client_json("client.json", true);
    let browser_log = home.0.join("browser.log");
    let browser = home.install_fake_browser(&browser_log);
    let (base, _) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));

    let login = RunningLogin::start(home.command_with_browser(
        &format!(
            "gcloud auth login --client-id-file={}",
            client_path.display()
        ),
        &base,
        &browser,
    ));
    let state = query_param(&login.url, "state").unwrap();
    let redirect = query_param(&login.url, "redirect_uri").unwrap();
    let reply = send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let out = login.finish();
    assert_eq!(out.status.code(), Some(0));

    let launched = fs::read_to_string(&browser_log).expect("browser launcher must be invoked");
    assert!(
        launched.contains(&format!("state={state}"))
            && launched.contains("code_challenge_method=S256"),
        "unexpected launcher args:\n{launched}"
    );
    for secret in [
        FAKE_CLIENT_SECRET,
        FAKE_ACCESS_TOKEN,
        FAKE_REFRESH_TOKEN,
        FAKE_AUTH_CODE,
    ] {
        assert!(!launched.contains(secret), "launcher arg leaked {secret}");
    }
    assert!(
        !launched.contains("code_verifier"),
        "launcher arg leaked code_verifier"
    );
}

#[test]
fn group1_transfer_limits_scrubbing_and_remote_bootstrap_checks() {
    // (a) Self-provided client token_uri outside allowed token endpoints must be rejected.
    {
        let home = TempHome::new("g1-host");
        let bad = home.write_file(
            "bad-token-uri.json",
            format!(
                r#"{{"installed":{{"client_id":"{FAKE_CLIENT_ID}","auth_uri":"https://accounts.google.com/o/oauth2/auth","token_uri":"https://example.googleapis.com/token"}}}}"#
            ),
            0o600,
        );
        let browser_log = home.0.join("browser.log");
        let browser = home.install_fake_browser(&browser_log);
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let out = run_with_timeout(
            home.command_with_browser(
                &format!("gcloud auth login --client-id-file={}", bad.display()),
                &base,
                &browser,
            ),
            "g1 disallowed token host",
        );
        assert_eq!(out.status.code(), Some(1));
        assert!(log.lock().unwrap().is_empty());
        assert!(!browser_log.exists());
    }

    // (a) HTTP 302 redirect on /token must NOT be followed.
    {
        let home = TempHome::new("g1-redir");
        let client_path = home.write_client_json("client.json", true);
        let (target_base, target_log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let redir_base = format!("http://{}", listener.local_addr().unwrap());
        let loc = format!("{target_base}/token");
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 302 Found\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login --client-id-file={}",
                client_path.display()
            ),
            &redir_base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "stderr:\n{err}");
        assert!(
            target_log.lock().unwrap().is_empty(),
            "redirect target must receive 0 requests"
        );
        assert_no_secrets("g1-redir", &out, None);
    }

    // (b) Secret patterns echoed in token error_description must be scrubbed.
    {
        let home = TempHome::new("g1-scrub");
        let client_path = home.write_client_json("client.json", true);
        let (base, _) = fake_oauth(|req| {
            if req.target == "/token" {
                (
                    400,
                    r#"{"error":"invalid_grant","error_description":"bad 1//0gechoed-refresh and GOCSPX-echoed-secret"}"#
                        .into(),
                )
            } else {
                (404, "{}".into())
            }
        });
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "stderr:\n{err}");
        assert!(
            !err.contains("1//0gechoed-refresh"),
            "leaked refresh token pattern:\n{err}"
        );
        assert!(
            !err.contains("GOCSPX-echoed-secret"),
            "leaked client secret pattern:\n{err}"
        );
    }

    // (c) --remote-bootstrap rejects plain PKCE, unknown query fields, and defaults to cancel under --quiet.
    {
        let home = TempHome::new("g1-rb");
        let browser_log = home.0.join("browser.log");
        let browser = home.install_fake_browser(&browser_log);
        let (base, _) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));

        let plain_url = "https://accounts.google.com/o/oauth2/auth?response_type=code&client_id=cid&scope=openid&state=st1&code_challenge=cc&code_challenge_method=plain";
        let out_plain = run_with_timeout(
            home.command_with_browser(
                &format!("gcloud auth login --remote-bootstrap=\"{plain_url}\""),
                &base,
                &browser,
            ),
            "g1 remote-bootstrap plain PKCE",
        );
        assert_eq!(out_plain.status.code(), Some(1));
        assert!(!browser_log.exists());

        let extra_url = "https://accounts.google.com/o/oauth2/auth?response_type=code&client_id=cid&scope=openid&state=st1&code_challenge=cc&code_challenge_method=S256&unexpected_param=evil";
        let out_extra = run_with_timeout(
            home.command_with_browser(
                &format!("gcloud auth login --remote-bootstrap=\"{extra_url}\""),
                &base,
                &browser,
            ),
            "g1 remote-bootstrap unknown param",
        );
        assert_eq!(out_extra.status.code(), Some(1));
        assert!(!browser_log.exists());

        let valid_url = "https://accounts.google.com/o/oauth2/auth?response_type=code&client_id=cid&scope=openid&state=st1&code_challenge=cc&code_challenge_method=S256&access_type=offline&token_usage=remote";
        let out_quiet = run_with_timeout(
            home.command_with_browser(
                &format!("gcloud auth login --quiet --remote-bootstrap=\"{valid_url}\""),
                &base,
                &browser,
            ),
            "g1 remote-bootstrap quiet cancels",
        );
        assert_eq!(
            out_quiet.status.code(),
            Some(1),
            "--quiet must default to NOT proceeding:\n{}",
            String::from_utf8_lossy(&out_quiet.stderr)
        );
        assert!(!browser_log.exists());
    }
}

#[test]
fn group2_unknown_account_checks_shared_legacy_parent_before_browser() {
    let home = TempHome::new("g2-legacy-file");
    let client_path = home.write_client_json("client.json", false);
    home.write_file(".config/gcloud/legacy_credentials", "not-a-dir", 0o600);
    let browser_log = home.0.join("browser.log");
    let browser = home.install_fake_browser(&browser_log);
    let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
    let before = home.files_snapshot();

    let out = run_with_timeout(
        home.command_with_browser(
            &format!(
                "gcloud auth login --client-id-file={}",
                client_path.display()
            ),
            &base,
            &browser,
        ),
        "g2 unknown account legacy_credentials is file",
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(log.lock().unwrap().is_empty(), "must make 0 OAuth requests");
    assert!(!browser_log.exists(), "must open 0 browsers");
    assert_eq!(home.files_snapshot(), before);
}

#[test]
fn group3_missing_flag_values_and_custom_transport_before_login() {
    let home = TempHome::new("g3-flags-transport");
    let client_path = home.write_client_json("client.json", false);
    let browser_log = home.0.join("browser.log");
    let browser = home.install_fake_browser(&browser_log);
    let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));

    // Missing value followed by another flag must fail parsing before auth.
    let miss = run_with_timeout(
        home.command_with_browser(
            &format!(
                "gcloud auth login --account --unknown-flag --client-id-file={}",
                client_path.display()
            ),
            &base,
            &browser,
        ),
        "g3 missing flag value",
    );
    assert_eq!(
        miss.status.code(),
        Some(2),
        "stderr:\n{}",
        String::from_utf8_lossy(&miss.stderr)
    );
    assert!(log.lock().unwrap().is_empty());
    assert!(!browser_log.exists());

    // Custom proxy/CA via Cloud SDK env vars and INI must exit 3 without original, hand over once with original.
    let env_cases = [
        ("CLOUDSDK_PROXY_ADDRESS", "127.0.0.1:8888"),
        ("CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE", "/tmp/ca.pem"),
        ("CLOUDSDK_AUTH_DISABLE_SSL_VALIDATION", "true"),
    ];
    for (k, v) in env_cases {
        let mut c = home.command_with_browser(
            &format!(
                "gcloud auth login --client-id-file={}",
                client_path.display()
            ),
            &base,
            &browser,
        );
        c.env(k, v);
        let out = run_with_timeout(c, &format!("g3 {k}"));
        assert_eq!(
            out.status.code(),
            Some(3),
            "{k}: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // INI [proxy] address
    home.write_file(".config/gcloud/active_config", "default", 0o600);
    home.write_file(
        ".config/gcloud/configurations/config_default",
        "[proxy]\naddress = 127.0.0.1\n",
        0o600,
    );
    let ini_out = run_with_timeout(
        home.command_with_browser(
            &format!(
                "gcloud auth login --client-id-file={}",
                client_path.display()
            ),
            &base,
            &browser,
        ),
        "g3 ini proxy",
    );
    assert_eq!(
        ini_out.status.code(),
        Some(3),
        "stderr:\n{}",
        String::from_utf8_lossy(&ini_out.stderr)
    );

    let marker = home.0.join("orig.log");
    home.install_fake_gcloud(&marker);
    let ho_out = run_with_timeout(
        home.command_with_browser(
            &format!(
                "gcloud auth login --client-id-file={}",
                client_path.display()
            ),
            &base,
            &browser,
        ),
        "g3 ini proxy handoff",
    );
    assert_eq!(ho_out.status.code(), Some(42));
    assert!(log.lock().unwrap().is_empty());
    assert!(!browser_log.exists());
}

#[test]
fn group4_adc_client_id_file_with_no_launch_browser_rejected_before_auth() {
    let home = TempHome::new("g4-adc-nlb");
    let client_path = home.write_client_json("client.json", false);
    let browser_log = home.0.join("browser.log");
    let browser = home.install_fake_browser(&browser_log);
    let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));

    let out = run_with_timeout(
        home.command_with_browser(
            &format!(
                "gcloud auth application-default login --client-id-file={} --no-launch-browser",
                client_path.display()
            ),
            &base,
            &browser,
        ),
        "g4 adc client-id-file + no-launch-browser",
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr:\n{err}");
    assert!(
        err.contains("--no-browser"),
        "must suggest --no-browser:\n{err}"
    );
    assert!(log.lock().unwrap().is_empty());
    assert!(!browser_log.exists());
}

#[test]
fn group5_cli_reuse_validates_cred_and_runs_update_adc_before_activate() {
    // 1. Valid credential + --update-adc + --no-activate updates ADC without changing core/account.
    {
        let home = TempHome::new("g5-reuse-adc");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        seed_account(&cfg, FAKE_EMAIL, "1//cached-ref", Some("old-tok"));
        home.write_file(".config/gcloud/active_config", "default", 0o600);
        home.write_file(
            ".config/gcloud/configurations/config_default",
            "[core]\naccount = prev@example.invalid\n",
            0o600,
        );
        let old_adc = home.write_file(
            ".config/gcloud/application_default_credentials.json",
            r#"{"type":"authorized_user","refresh_token":"1//old-adc","client_id":"old","client_secret":""}"#,
            0o600,
        );
        let browser_log = home.0.join("browser.log");
        let browser = home.install_fake_browser(&browser_log);
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));

        let out = run_with_timeout(
            home.command_with_browser(
                &format!(
                    "gcloud auth login {FAKE_EMAIL} --update-adc --no-activate --client-id-file={}",
                    client_path.display()
                ),
                &base,
                &browser,
            ),
            "g5 reuse --update-adc --no-activate",
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(log.lock().unwrap().is_empty());
        assert!(!browser_log.exists());
        assert!(
            fs::read_to_string(&old_adc)
                .unwrap()
                .contains("1//cached-ref"),
            "reuse with --update-adc must update ADC"
        );
        assert!(
            fs::read_to_string(cfg.join("configurations/config_default"))
                .unwrap()
                .contains("prev@example.invalid"),
            "--no-activate must leave core/account unchanged"
        );
    }

    // 2. Incomplete credential row must NOT be reused as a valid login.
    {
        let home = TempHome::new("g5-invalid-row");
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        fs::create_dir_all(&cfg).unwrap();
        sqlite_exec(
            &cfg.join("credentials.db"),
            &format!(
                r#"CREATE TABLE IF NOT EXISTS credentials (account_id TEXT PRIMARY KEY, value BLOB); INSERT INTO credentials VALUES ('{FAKE_EMAIL}', '{{"type":"authorized_user"}}');"#
            ),
        );
        home.write_file(".config/gcloud/active_config", "default", 0o600);
        home.write_file(
            ".config/gcloud/configurations/config_default",
            "[core]\naccount = prev@example.invalid\n",
            0o600,
        );
        let (base, _) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth login {FAKE_EMAIL} --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        // If it starts the OAuth flow instead of reusing the broken row, cancel it cleanly.
        assert!(
            login.url.contains("code_challenge_method=S256"),
            "broken row must trigger fresh login instead of reuse"
        );
        let mut child = login.child;
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn group6_adc_reuse_no_email_and_env_var_warning() {
    // 1. Existing valid ADC for same account without --scopes is reused without opening browser.
    {
        let home = TempHome::new("g6-reuse");
        let client_path = home.write_client_json("client.json", false);
        let adc_content = format!(
            r#"{{"account":"{FAKE_EMAIL}","client_id":"{FAKE_CLIENT_ID}","client_secret":"","refresh_token":"1//adc-reuse","type":"authorized_user"}}"#
        );
        let adc_path = home.write_file(
            ".config/gcloud/application_default_credentials.json",
            &adc_content,
            0o600,
        );
        let browser_log = home.0.join("browser.log");
        let browser = home.install_fake_browser(&browser_log);
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let out = run_with_timeout(
            home.command_with_browser(
                &format!(
                    "gcloud auth application-default login {FAKE_EMAIL} --client-id-file={}",
                    client_path.display()
                ),
                &base,
                &browser,
            ),
            "g6 adc reuse",
        );
        assert_eq!(out.status.code(), Some(0));
        assert!(log.lock().unwrap().is_empty());
        assert!(!browser_log.exists());
        assert_eq!(fs::read_to_string(&adc_path).unwrap(), adc_content);
    }

    // 2. Omitting [ACCOUNT] with cloud-platform only and no email/userinfo still writes ADC.
    {
        let home = TempHome::new("g6-no-email");
        let client_path = home.write_client_json("client.json", false);
        let (base, _) = fake_oauth(|req| {
            if req.target == "/token" {
                (
                    200,
                    format!(
                        r#"{{"access_token":"{FAKE_ACCESS_TOKEN}","refresh_token":"{FAKE_REFRESH_TOKEN}","expires_in":3600,"token_type":"Bearer","scope":"{CLOUD_SCOPE}"}}"#
                    ),
                )
            } else {
                (404, "{}".into())
            }
        });
        let login = RunningLogin::start(home.command(
            &format!(
                "gcloud auth application-default login --scopes={CLOUD_SCOPE} --client-id-file={}",
                client_path.display()
            ),
            &base,
        ));
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        assert_eq!(
            out.status.code(),
            Some(0),
            "ADC without email must succeed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let adc = fs::read_to_string(
            home.config_dir()
                .join("application_default_credentials.json"),
        )
        .unwrap();
        assert!(adc.contains(FAKE_REFRESH_TOKEN));
    }

    // 3. GOOGLE_APPLICATION_CREDENTIALS warns and cancels when user answers `n`.
    {
        let home = TempHome::new("g6-gac-warn");
        let client_path = home.write_client_json("client.json", false);
        let gac = home.write_file("sa.json", r#"{"type":"service_account"}"#, 0o600);
        let browser_log = home.0.join("browser.log");
        let browser = home.install_fake_browser(&browser_log);
        let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
        let mut cmd = home.command_with_browser(
            &format!(
                "gcloud auth application-default login --client-id-file={}",
                client_path.display()
            ),
            &base,
            &browser,
        );
        cmd.env("GOOGLE_APPLICATION_CREDENTIALS", &gac)
            .stdin(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "n").unwrap();
        drop(stdin);
        let out = wait_output_with_timeout(child, "g6 GOOGLE_APPLICATION_CREDENTIALS declined");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "stderr:\n{err}");
        assert!(
            err.contains("GOOGLE_APPLICATION_CREDENTIALS"),
            "stderr:\n{err}"
        );
        assert!(log.lock().unwrap().is_empty());
        assert!(!browser_log.exists());
    }
}

#[test]
fn group7_quota_project_and_billing_project_flags_unsupported() {
    let home = TempHome::new("g7-quota-unsup");
    let client_path = home.write_client_json("client.json", false);
    let browser_log = home.0.join("browser.log");
    let browser = home.install_fake_browser(&browser_log);
    let (base, log) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));
    let cases = [
        format!(
            "gcloud auth login --update-adc --add-quota-project-to-adc --client-id-file={}",
            client_path.display()
        ),
        format!(
            "gcloud auth application-default login --disable-quota-project --client-id-file={}",
            client_path.display()
        ),
        format!(
            "gcloud auth login --billing-project=my-proj --client-id-file={}",
            client_path.display()
        ),
        format!(
            "gcloud auth application-default login --billing-project=my-proj --client-id-file={}",
            client_path.display()
        ),
    ];
    for cmd in &cases {
        let out = run_with_timeout(home.command_with_browser(cmd, &base, &browser), cmd);
        assert_eq!(
            out.status.code(),
            Some(3),
            "{cmd}: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let marker = home.0.join("orig.log");
    home.install_fake_gcloud(&marker);
    for cmd in &cases {
        let out = run_with_timeout(home.command_with_browser(cmd, &base, &browser), cmd);
        assert_eq!(out.status.code(), Some(42), "{cmd}");
    }
    assert!(log.lock().unwrap().is_empty());
    assert!(!browser_log.exists());
}

#[test]
fn group10_landing_page_is_neutral_and_unstyled() {
    let home = TempHome::new("g10-landing");
    let client_path = home.write_client_json("client.json", false);
    let (base, _) = fake_oauth(ok_token_handler(FAKE_EMAIL, CLOUD_SCOPE));

    let login = RunningLogin::start(home.command(
        &format!(
            "gcloud auth login --client-id-file={}",
            client_path.display()
        ),
        &base,
    ));
    let state = query_param(&login.url, "state").unwrap();
    let redirect = query_param(&login.url, "redirect_uri").unwrap();
    let reply = send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
    let _ = login.finish();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(
        !reply.contains("You are now authenticated")
            && !reply.contains("Authentication Successful"),
        "landing page must not claim authentication succeeded before token exchange:\n{reply}"
    );
    assert!(
        !reply.contains("<style"),
        "landing page must remain unstyled:\n{reply}"
    );
    assert!(
        reply.to_ascii_lowercase().contains("terminal"),
        "landing page should instruct user to return to terminal:\n{reply}"
    );
}

#[test]
fn ac4_matrix_four_independent_combinations() {
    for (with_daemon, include_expires_in) in
        [(false, true), (false, false), (true, true), (true, false)]
    {
        let label = format!(
            "ac4-d{}-e{}",
            usize::from(with_daemon),
            usize::from(include_expires_in)
        );
        let home = TempHome::new(&label);
        let client_path = home.write_client_json("client.json", false);
        let cfg = home.config_dir();
        seed_account(&cfg, FAKE_EMAIL, "1//old-ref", Some("old-stale-token"));
        home.write_file(".config/gcloud/active_config", "default", 0o600);
        home.write_file(
            ".config/gcloud/configurations/config_default",
            format!("[core]\naccount = {FAKE_EMAIL}\nproject = demo-proj\n"),
            0o600,
        );
        let label_for_cb = label.clone();
        let (oauth_base, _) = fake_oauth(move |req| {
            if req.target == "/token" {
                let form = parse_form(&req.body);
                if form.get("grant_type").map(String::as_str) == Some("authorization_code") {
                    let id = fake_id_token(FAKE_EMAIL);
                    let exp = if include_expires_in {
                        r#","expires_in":3600"#
                    } else {
                        ""
                    };
                    return (
                        200,
                        format!(
                            r#"{{"access_token":"ya29.new-login","refresh_token":"1//new-ref","id_token":"{id}"{exp},"token_type":"Bearer","scope":"openid {CLOUD_SCOPE}"}}"#
                        ),
                    );
                }
                if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
                    assert_eq!(
                        form.get("refresh_token").map(String::as_str),
                        Some("1//new-ref"),
                        "{label_for_cb}: refresh must use only the new credential"
                    );
                    return (
                        200,
                        r#"{"access_token":"ya29.new-refreshed","expires_in":3600,"token_type":"Bearer"}"#
                            .into(),
                    );
                }
            }
            (404, "{}".into())
        });
        let daemon_dir = if with_daemon {
            home.0.join("daemon")
        } else {
            home.0.join("no-daemon")
        };
        let _daemon = if with_daemon {
            let d = DaemonGuard::start(&daemon_dir, &[("RUSH_GCLOUD_OAUTH_BASE", &oauth_base)]);
            let mut warm = home.command("gcloud auth print-access-token", &oauth_base);
            warm.env("RUSH_DAEMON_DIR", &daemon_dir);
            let wo = run_with_timeout(warm, &format!("{label} warm daemon"));
            assert_eq!(
                String::from_utf8_lossy(&wo.stdout).trim(),
                "old-stale-token"
            );
            Some(d)
        } else {
            None
        };

        let mut login_cmd = home.command(
            &format!(
                "gcloud auth login --force --client-id-file={}",
                client_path.display()
            ),
            &oauth_base,
        );
        login_cmd.env("RUSH_DAEMON_DIR", &daemon_dir);
        let login = RunningLogin::start(login_cmd);
        let state = query_param(&login.url, "state").unwrap();
        let redirect = query_param(&login.url, "redirect_uri").unwrap();
        send_callback(&redirect, &format!("state={state}&code={FAKE_AUTH_CODE}"));
        let out = login.finish();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{label} login stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let mut read_cmd = home.command("gcloud auth print-access-token", &oauth_base);
        read_cmd.env("RUSH_DAEMON_DIR", &daemon_dir);
        let read_out = run_with_timeout(read_cmd, &format!("{label} first read"));
        assert_eq!(read_out.status.code(), Some(0));
        let tok = String::from_utf8_lossy(&read_out.stdout).trim().to_string();
        let expected = if include_expires_in {
            "ya29.new-login"
        } else {
            "ya29.new-refreshed"
        };
        assert_eq!(
            tok, expected,
            "{label}: first read must use new credential only"
        );
    }
}
