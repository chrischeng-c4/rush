//! Integration tests for Issue #393 Work B (`gcloud` credentials, tokens,
//! `auth` commands, and native token resolution for all existing reads
//! including daemon and #345).
//!
//! Rules enforced by every test here:
//! - Loopback mock OAuth & API servers only; no test reaches Google.
//! - Temporary `HOME` / `CLOUDSDK_CONFIG`; never reads or writes `~/.config/gcloud`.
//! - Fake accounts, fake tokens, and freshly generated throwaway RSA keys.
//! - Every child process starts through `common::command`.
//! - No original `gcloud` binary on client or daemon `PATH`.
#![cfg(target_os = "macos")]

mod common;

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::RUSH;

// ---------------------------------------------------------------------------
// Test Harness Helpers
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = PathBuf::from(format!("/tmp/rgc-auth-{}-{tag}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Debug)]
struct CapturedReq {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

struct MockServer {
    base: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    requests: Arc<Mutex<Vec<CapturedReq>>>,
}

impl MockServer {
    fn start<F>(handler: F) -> Option<Self>
    where
        F: Fn(&CapturedReq) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(_) => {
                common::skipped("loopback TCP bind unavailable in sandbox");
                return None;
            }
        };
        let addr = listener.local_addr().ok()?;
        if std::net::TcpStream::connect(addr).is_err() {
            common::skipped("loopback TCP connect unavailable in sandbox");
            return None;
        }
        listener.set_nonblocking(true).ok()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_bg = Arc::clone(&requests);
        let handler = Arc::new(handler);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let Some(req) = read_http_request(&mut stream) else {
                            continue;
                        };
                        let (status, body) = handler(&req);
                        reqs_bg.lock().unwrap().push(req);
                        let reason = match status {
                            200 => "OK",
                            400 => "Bad Request",
                            401 => "Unauthorized",
                            403 => "Forbidden",
                            404 => "Not Found",
                            500 => "Internal Server Error",
                            _ => "Status",
                        };
                        let resp = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Some(Self {
            base: format!("http://{addr}"),
            stop,
            handle: Some(handle),
            requests,
        })
    }

    fn take_requests(&self) -> Vec<CapturedReq> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn read_http_request(stream: &mut std::net::TcpStream) -> Option<CapturedReq> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if header_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let head = String::from_utf8_lossy(&raw[..pos]);
                for line in head.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if raw.len() >= end + content_len {
                break;
            }
        }
    }
    let end = header_end?;
    let head = String::from_utf8_lossy(&raw[..end - 4]);
    let mut lines = head.lines();
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let body_end = (end + content_len).min(raw.len());
    let body = String::from_utf8_lossy(&raw[end..body_end]).into_owned();
    Some(CapturedReq {
        method,
        path,
        headers,
        body,
    })
}

struct DaemonGuard {
    child: Child,
    dir: PathBuf,
}

impl DaemonGuard {
    fn start(dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = common::command(RUSH);
        cmd.args(["--daemon", "--dir"])
            .arg(dir)
            .args(["--gate-limit", "4"])
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn rush --daemon");
        let sock = dir.join("rpc.sock");
        let fifo = dir.join("rpc.fifo");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if (sock.exists() && UnixStream::connect(&sock).is_ok()) || fifo.exists() {
                let guard = Self {
                    child,
                    dir: dir.to_path_buf(),
                };
                if guard.rpc("{\"op\":\"status\"}").contains("\"ok\":true") {
                    return guard;
                }
                std::mem::forget(guard);
                unreachable!();
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("rush --daemon did not start in time");
    }

    fn rpc(&self, req_line: &str) -> String {
        if let Ok(mut stream) = UnixStream::connect(self.dir.join("rpc.sock")) {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream.write_all(req_line.as_bytes()).unwrap();
            stream.write_all(b"\n").unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            return line;
        }
        String::new()
    }

    fn stop(mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

fn rush_gcloud(
    home: &Path,
    cfg_dir: &Path,
    daemon_dir: &Path,
    cmd_str: &str,
    extra_env: &[(&str, &str)],
) -> Output {
    let mut cmd = common::command(RUSH);
    cmd.env_clear()
        .env("HOME", home)
        .env("CLOUDSDK_CONFIG", cfg_dir)
        .env("RUSH_DAEMON_DIR", daemon_dir)
        .env("PATH", "")
        .env("LC_ALL", "C")
        .current_dir(home)
        .args(["-c", cmd_str]);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("run rush")
}

fn out_tuple(o: &Output) -> (i32, String, String) {
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn run_python(script: &str, args: &[&str]) -> Output {
    let mut cmd = common::command("/usr/bin/python3");
    cmd.args(["-c", script]).args(args);
    cmd.output().expect("run python3")
}

fn openssl(args: &[&str]) -> Vec<u8> {
    let out = common::command("/usr/bin/openssl")
        .args(args)
        .output()
        .expect("run openssl");
    assert!(out.status.success(), "openssl failed: {out:?}");
    out.stdout
}

fn make_service_account_key(dir: &Path, email: &str, token_uri: &str) -> (PathBuf, PathBuf) {
    let pem = dir.join(format!("{email}.pem"));
    openssl(&[
        "genpkey",
        "-algorithm",
        "RSA",
        "-pkeyopt",
        "rsa_keygen_bits:2048",
        "-out",
        pem.to_str().unwrap(),
    ]);
    let key = fs::read_to_string(&pem).unwrap().replace('\n', "\\n");
    let json_path = dir.join(format!("{email}.json"));
    let body = format!(
        r#"{{
  "type": "service_account",
  "project_id": "demo-proj",
  "private_key_id": "fake-key-id-001",
  "private_key": "{key}",
  "client_email": "{email}",
  "client_id": "100000000000000000001",
  "auth_uri": "https://accounts.google.com/o/oauth2/auth",
  "token_uri": "{token_uri}"
}}"#
    );
    fs::write(&json_path, body).unwrap();
    (json_path, pem)
}

/// Seed a credential into `credentials.db` using Python `sqlite3` (exact SDK 594.0.1 schema).
fn seed_sqlite_credential(cfg_dir: &Path, account: &str, cred_json: &str) {
    fs::create_dir_all(cfg_dir).unwrap();
    let db = cfg_dir.join("credentials.db");
    let out = run_python(
        r#"
import os, sqlite3, sys
db_path, account, value = sys.argv[1], sys.argv[2], sys.argv[3]
if not os.path.exists(db_path):
    fd = os.open(db_path, os.O_RDWR | os.O_CREAT, 0o600)
    os.close(fd)
conn = sqlite3.connect(db_path, isolation_level=None)
conn.execute('CREATE TABLE IF NOT EXISTS "credentials" (account_id TEXT PRIMARY KEY, value BLOB)')
conn.execute('REPLACE INTO "credentials" (account_id, value) VALUES (?, ?)', (account, value))
conn.close()
os.chmod(db_path, 0o600)
"#,
        &[db.to_str().unwrap(), account, cred_json],
    );
    assert!(out.status.success(), "{out:?}");
}

/// Seed an access token row into `access_tokens.db` using Python `sqlite3` (exact SDK 594.0.1 schema).
fn seed_sqlite_access_token(
    cfg_dir: &Path,
    account: &str,
    access_token: &str,
    expiry_utc: &str,
    id_token: Option<&str>,
) {
    fs::create_dir_all(cfg_dir).unwrap();
    let db = cfg_dir.join("access_tokens.db");
    let out = run_python(
        r#"
import os, sqlite3, sys
db_path, account, tok, exp, idt = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
if not os.path.exists(db_path):
    fd = os.open(db_path, os.O_RDWR | os.O_CREAT, 0o600)
    os.close(fd)
conn = sqlite3.connect(db_path, isolation_level=None)
conn.execute('''CREATE TABLE IF NOT EXISTS "access_tokens" (
    account_id TEXT PRIMARY KEY,
    access_token TEXT,
    token_expiry TIMESTAMP,
    rapt_token TEXT,
    id_token TEXT,
    regional_access_boundary TEXT,
    regional_access_boundary_expiry TIMESTAMP
)''')
conn.execute(
    'REPLACE INTO "access_tokens" (account_id, access_token, token_expiry, rapt_token, id_token, regional_access_boundary, regional_access_boundary_expiry) VALUES (?,?,?,?,?,?,?)',
    (account, tok, exp, None, idt if idt else None, None, None),
)
conn.close()
os.chmod(db_path, 0o600)
"#,
        &[
            db.to_str().unwrap(),
            account,
            access_token,
            expiry_utc,
            id_token.unwrap_or(""),
        ],
    );
    assert!(out.status.success(), "{out:?}");
}

fn write_active_config(cfg_dir: &Path, account: Option<&str>, project: Option<&str>) {
    let cfgs = cfg_dir.join("configurations");
    fs::create_dir_all(&cfgs).unwrap();
    fs::write(cfg_dir.join("active_config"), "default").unwrap();
    let mut ini = String::from("[core]\n");
    if let Some(a) = account {
        ini.push_str(&format!("account = {a}\n"));
    }
    if let Some(p) = project {
        ini.push_str(&format!("project = {p}\n"));
    }
    fs::write(cfgs.join("config_default"), ini).unwrap();
}

fn user_cred_json(client_id: &str, client_secret: &str, refresh_token: &str) -> String {
    format!(
        r#"{{
  "client_id": "{client_id}",
  "client_secret": "{client_secret}",
  "refresh_token": "{refresh_token}",
  "revoke_uri": "https://oauth2.googleapis.com/revoke",
  "scopes": [
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/cloud-platform"
  ],
  "token_uri": "https://oauth2.googleapis.com/token",
  "type": "authorized_user",
  "universe_domain": "googleapis.com"
}}"#
    )
}

fn assert_no_secrets_in_text(label: &str, text: &str, secrets: &[&str]) {
    for secret in secrets {
        assert!(
            !text.contains(secret),
            "secret {secret:?} leaked into {label}: {text}"
        );
    }
}

// ---------------------------------------------------------------------------
// 1. SQLite store compatibility, legacy_credentials, permissions & locking
// ---------------------------------------------------------------------------

#[test]
fn activate_service_account_writes_sdk_compatible_sqlite_legacy_and_permissions() {
    let Some(oauth) = MockServer::start(|req| {
        match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/token") => (
            200,
            r#"{"access_token":"ya29.fake-sa-access-001","expires_in":3600,"token_type":"Bearer","id_token":"eyJhbGciOiJSUzI1NiJ9.eyJlbWFpbCI6InNhQGV4YW1wbGUuY29tIn0.sig"}"#.into(),
        ),
        _ => (404, "{}".into()),
    }
    }) else {
        return;
    };

    let tmp = TempDir::new("sa-store");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon = tmp.path().join("no-daemon");
    fs::create_dir_all(&home).unwrap();
    let email = "worker-bot@demo-proj.iam.gserviceaccount.com";
    let (sa_json, sa_pem) =
        make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");

    let cmd_str = format!(
        "gcloud auth activate-service-account --key-file={} --project=demo-proj",
        sa_json.display()
    );
    let (rc, stdout, stderr) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &cmd_str,
        &[("RUSH_GCLOUD_OAUTH_BASE", &oauth.base)],
    ));
    assert_eq!(rc, 0, "stdout={stdout}\nstderr={stderr}");
    assert_eq!(stdout, "");
    assert!(
        stderr.contains(&format!(
            "Activated service account credentials for: [{email}]"
        )),
        "stderr={stderr}"
    );

    // Verify JWT RS256 signature was actually signed with the RSA private key.
    let reqs = oauth.take_requests();
    assert_eq!(reqs.len(), 1, "expected 1 token exchange: {reqs:?}");
    let jwt = reqs[0]
        .body
        .split("assertion=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .replace("%2E", ".")
        .replace("%3D", "=");
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3, "invalid jwt: {jwt}");
    let pub_pem = tmp.path().join("pub.pem");
    fs::write(
        &pub_pem,
        openssl(&["pkey", "-in", sa_pem.to_str().unwrap(), "-pubout"]),
    )
    .unwrap();
    let sig_b64 = tmp.path().join("sig.b64");
    let mut padded = parts[2].replace('-', "+").replace('_', "/");
    while !padded.len().is_multiple_of(4) {
        padded.push('=');
    }
    fs::write(&sig_b64, padded).unwrap();
    let sig_bin = openssl(&["base64", "-d", "-A", "-in", sig_b64.to_str().unwrap()]);
    let sig_file = tmp.path().join("sig.bin");
    let signed_file = tmp.path().join("signed.txt");
    fs::write(&sig_file, sig_bin).unwrap();
    fs::write(&signed_file, format!("{}.{}", parts[0], parts[1])).unwrap();
    openssl(&[
        "dgst",
        "-sha256",
        "-verify",
        pub_pem.to_str().unwrap(),
        "-signature",
        sig_file.to_str().unwrap(),
        signed_file.to_str().unwrap(),
    ]);

    // Verify credentials.db and access_tokens.db via Python sqlite3 (PARSE_DECLTYPES)
    let py = run_python(
        r#"
import datetime, json, sqlite3, sys
cfg, email = sys.argv[1], sys.argv[2]
c1 = sqlite3.connect(cfg + "/credentials.db")
assert c1.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
row = c1.execute('SELECT value FROM "credentials" WHERE account_id = ?', (email,)).fetchone()
assert row is not None, "missing credential row"
cred = json.loads(row[0])
assert cred["type"] == "service_account"
assert cred["client_email"] == email
assert cred["project_id"] == "demo-proj"
c1.close()

c2 = sqlite3.connect(cfg + "/access_tokens.db", detect_types=sqlite3.PARSE_DECLTYPES)
assert c2.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
cols = [r[1] for r in c2.execute('PRAGMA table_info("access_tokens")').fetchall()]
for expected in ["account_id", "access_token", "token_expiry", "rapt_token", "id_token", "regional_access_boundary", "regional_access_boundary_expiry"]:
    assert expected in cols, f"missing column {expected}: {cols}"
trow = c2.execute('SELECT access_token, token_expiry FROM "access_tokens" WHERE account_id = ?', (email,)).fetchone()
assert trow is not None, "missing access_token row"
assert trow[0] == "ya29.fake-sa-access-001", trow
assert isinstance(trow[1], datetime.datetime), f"expiry not datetime: {type(trow[1])} {trow[1]!r}"
c2.close()
print("SQLITE_OK")
"#,
        &[cfg.to_str().unwrap(), email],
    );
    assert!(
        py.status.success() && String::from_utf8_lossy(&py.stdout).contains("SQLITE_OK"),
        "{py:?}"
    );

    // Verify file permissions (0600 files, 0700 legacy dir) & legacy_credentials contents
    assert_eq!(mode(&cfg.join("credentials.db")), 0o600);
    assert_eq!(mode(&cfg.join("access_tokens.db")), 0o600);
    let legacy_dir = cfg.join("legacy_credentials").join(email);
    let legacy_adc = legacy_dir.join("adc.json");
    let legacy_boto = legacy_dir.join(".boto");
    assert_eq!(mode(&legacy_dir), 0o700);
    assert_eq!(mode(&legacy_adc), 0o600);
    assert_eq!(mode(&legacy_boto), 0o600);
    assert!(fs::read_to_string(&legacy_adc).unwrap().contains(email));
    assert!(fs::read_to_string(&legacy_boto)
        .unwrap()
        .contains("gs_service_key_file"));

    // Verify active account & project were persisted
    let (rc_a, out_a, _) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud config get-value account",
        &[],
    ));
    assert_eq!((rc_a, out_a.trim()), (0, email));
    let (rc_p, out_p, _) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud config get-value project",
        &[],
    ));
    assert_eq!((rc_p, out_p.trim()), (0, "demo-proj"));

    // Subsequent print-access-token uses cached token without hitting OAuth server
    let (rc_t, out_t, err_t) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-access-token",
        &[("RUSH_GCLOUD_OAUTH_BASE", &oauth.base)],
    ));
    assert_eq!(rc_t, 0, "stderr={err_t}");
    assert_eq!(out_t, "ya29.fake-sa-access-001\n");
    assert!(
        oauth.take_requests().is_empty(),
        "should hit access_tokens.db cache"
    );
}

#[test]
fn concurrent_sqlite_writes_with_python_and_coalesced_token_refresh() {
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_bg = Arc::clone(&counter);
    let Some(oauth) = MockServer::start(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/token") => {
                let n = counter_bg.fetch_add(1, Ordering::SeqCst) + 1;
                thread::sleep(Duration::from_millis(60));
                (
                    200,
                    format!(
                        r#"{{"access_token":"ya29.coalesced-tok-{n}","expires_in":3600,"token_type":"Bearer"}}"#
                    ),
                )
            }
            _ => (404, "{}".into()),
        }
    }) else {
        return;
    };

    let tmp = TempDir::new("concurrent");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon = tmp.path().join("no-daemon");
    fs::create_dir_all(&home).unwrap();
    let acct = "alice@example.com";
    write_active_config(&cfg, Some(acct), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        acct,
        &user_cred_json(
            "cid-recorded",
            "csec-recorded",
            "1//fake-refresh-concurrent",
        ),
    );
    // Seed an already-expired token so all processes need a refresh.
    seed_sqlite_access_token(&cfg, acct, "ya29.expired-old", "2020-01-01 00:00:00", None);

    // Concurrent Python sqlite3 writer simulating official gcloud writing another account
    let cfg_py = cfg.clone();
    let py_writer = thread::spawn(move || {
        let out = run_python(
            r#"
import sqlite3, sys, time
cfg = sys.argv[1]
for i in range(15):
    c = sqlite3.connect(cfg + "/access_tokens.db", timeout=5.0, isolation_level=None)
    c.execute('REPLACE INTO "access_tokens" (account_id, access_token, token_expiry, rapt_token, id_token, regional_access_boundary, regional_access_boundary_expiry) VALUES (?,?,?,?,?,?,?)',
              (f"other-{i%3}@example.com", f"ya29.py-{i}", "2099-01-01 00:00:00", None, None, None, None))
    c.close()
    time.sleep(0.01)
"#,
            &[cfg_py.to_str().unwrap()],
        );
        assert!(out.status.success(), "python writer failed: {out:?}");
    });

    let mut handles = Vec::new();
    for _ in 0..8 {
        let h = home.clone();
        let c = cfg.clone();
        let d = daemon.clone();
        let base = oauth.base.clone();
        handles.push(thread::spawn(move || {
            out_tuple(&rush_gcloud(
                &h,
                &c,
                &d,
                "gcloud auth print-access-token",
                &[("RUSH_GCLOUD_OAUTH_BASE", &base)],
            ))
        }));
    }

    py_writer.join().unwrap();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    for (rc, stdout, stderr) in &results {
        assert_eq!(*rc, 0, "stderr={stderr}");
        assert_eq!(
            stdout, "ya29.coalesced-tok-1\n",
            "all 8 callers share single refresh"
        );
    }
    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "expected exactly 1 OAuth refresh across 8 concurrent processes"
    );
    assert_eq!(mode(&cfg.join("access_tokens.db")), 0o600);
    // Verify Python's concurrent writes for other accounts were not overwritten
    let py_check = run_python(
        r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1] + "/access_tokens.db")
assert c.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
rows = dict(c.execute('SELECT account_id, access_token FROM "access_tokens"').fetchall())
assert rows.get("alice@example.com") == "ya29.coalesced-tok-1", rows
for i in range(3):
    assert f"other-{i}@example.com" in rows, f"missing other-{i}: {rows}"
c.close()
print("ALL_OK")
"#,
        &[cfg.to_str().unwrap()],
    );
    assert!(
        py_check.status.success() && String::from_utf8_lossy(&py_check.stdout).contains("ALL_OK"),
        "{py_check:?}"
    );
}

// ---------------------------------------------------------------------------
// 2. Strict CLI vs ADC vs explicit token isolation (040 §4.2)
// ---------------------------------------------------------------------------

#[test]
fn cli_account_adc_and_env_token_are_strictly_isolated() {
    let Some(mock) = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/token") => {
            if req.body.contains("refresh_token=1%2F%2Fcli-a-refresh")
                || req.body.contains("refresh_token=1//cli-a-refresh")
            {
                (
                    200,
                    r#"{"access_token":"ya29.token-from-cli-A","expires_in":3600,"token_type":"Bearer"}"#.into(),
                )
            } else if req.body.contains("refresh_token=1%2F%2Fadc-b-refresh")
                || req.body.contains("refresh_token=1//adc-b-refresh")
            {
                (
                    200,
                    r#"{"access_token":"ya29.token-from-adc-B","expires_in":3600,"token_type":"Bearer"}"#.into(),
                )
            } else {
                (400, r#"{"error":"invalid_grant"}"#.into())
            }
        }
        ("GET", p) if p.starts_with("/v1/projects") => {
            let auth = req
                .headers
                .get("authorization")
                .cloned()
                .unwrap_or_default();
            (
                200,
                format!(
                    r#"{{"projects":[{{"projectId":"seen-{}","name":"n"}}]}}"#,
                    auth.replace("Bearer ", "")
                ),
            )
        }
        _ => (404, "{}".into()),
    }) else {
        return;
    };

    let tmp = TempDir::new("isolation");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon = tmp.path().join("no-daemon");
    fs::create_dir_all(&cfg).unwrap();

    // CLI account A
    write_active_config(&cfg, Some("cli-a@example.com"), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        "cli-a@example.com",
        &user_cred_json("cli-client-id", "cli-client-secret", "1//cli-a-refresh"),
    );

    // ADC B
    let adc_file = cfg.join("application_default_credentials.json");
    fs::write(
        &adc_file,
        r#"{"type":"authorized_user","client_id":"adc-cid","client_secret":"adc-sec","refresh_token":"1//adc-b-refresh"}"#,
    )
    .unwrap();
    fs::set_permissions(&adc_file, fs::Permissions::from_mode(0o600)).unwrap();

    // Case 1: CLI A + ADC B + explicit token C
    let env_with_c = [
        ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
        ("RUSH_GCLOUD_API_BASE", mock.base.as_str()),
        ("CLOUDSDK_AUTH_ACCESS_TOKEN", "ya29.explicit-C"),
    ];
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-access-token",
        &env_with_c,
    ));
    assert_eq!((rc, out.as_str()), (0, "ya29.explicit-C\n"), "err={err}");

    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud projects list --format=json",
        &env_with_c,
    ));
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("seen-ya29.explicit-C"), "out={out}");

    // ADC command MUST still use ADC B even when explicit token C & CLI A exist
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth application-default print-access-token",
        &env_with_c,
    ));
    assert_eq!(
        (rc, out.as_str()),
        (0, "ya29.token-from-adc-B\n"),
        "err={err}"
    );

    // Case 2: CLI A + ADC B (no C)
    let env_no_c = [
        ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
        ("RUSH_GCLOUD_API_BASE", mock.base.as_str()),
    ];
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud projects list --format=json",
        &env_no_c,
    ));
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("seen-ya29.token-from-cli-A"), "out={out}");

    // Verify stored client_id/client_secret were used for CLI A refresh
    let reqs = mock.take_requests();
    assert!(
        reqs.iter()
            .any(|r| r.body.contains("client_id=cli-client-id")
                && r.body.contains("client_secret=cli-client-secret")),
        "expected stored client in refresh body: {reqs:?}"
    );

    // Case 3: Remove CLI A (only ADC B + GOOGLE_APPLICATION_CREDENTIALS exist) -> CLI must NOT use ADC B
    let gac = tmp.path().join("gac-adc.json");
    fs::write(
        &gac,
        r#"{"type":"authorized_user","client_id":"adc-cid","client_secret":"adc-sec","refresh_token":"1//adc-b-refresh"}"#,
    )
    .unwrap();
    write_active_config(&cfg, None, Some("demo-proj"));
    let _ = fs::remove_file(cfg.join("credentials.db"));
    let _ = fs::remove_file(cfg.join("access_tokens.db"));

    let env_gac = [
        ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
        ("RUSH_GCLOUD_API_BASE", mock.base.as_str()),
        ("GOOGLE_APPLICATION_CREDENTIALS", gac.to_str().unwrap()),
    ];
    let (rc, _out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-access-token",
        &env_gac,
    ));
    assert_eq!(rc, 1, "CLI must fail when no active account, err={err}");
    assert!(
        !err.contains("not supported"),
        "missing account is not unsupported: {err}"
    );
    let (rc, _out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud projects list --format=json",
        &env_gac,
    ));
    assert_eq!(rc, 1, "CLI read must NOT use ADC, err={err}");

    // ADC still works via GOOGLE_APPLICATION_CREDENTIALS
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth application-default print-access-token",
        &env_gac,
    ));
    assert_eq!(
        (rc, out.as_str()),
        (0, "ya29.token-from-adc-B\n"),
        "err={err}"
    );

    // Case 4: Remove ADC, restore CLI A -> ADC must NOT use CLI A
    fs::remove_file(&adc_file).unwrap();
    write_active_config(&cfg, Some("cli-a@example.com"), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        "cli-a@example.com",
        &user_cred_json("cli-client-id", "cli-client-secret", "1//cli-a-refresh"),
    );
    let (rc, _out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth application-default print-access-token",
        &env_no_c,
    ));
    assert_eq!(rc, 1, "ADC must NOT fall back to CLI account, err={err}");
    assert!(
        err.contains("Application Default Credentials") || err.contains("default credentials"),
        "err={err}"
    );
}

// ---------------------------------------------------------------------------
// 3. auth list, revoke, print-identity-token, application-default commands
// ---------------------------------------------------------------------------

#[test]
fn auth_list_identity_token_revoke_and_adc_commands() {
    let revoked_tokens: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let revoked_bg = Arc::clone(&revoked_tokens);
    let allow_quota = Arc::new(AtomicBool::new(true));
    let allow_quota_bg = Arc::clone(&allow_quota);

    let Some(mock) = MockServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/token") => {
            if req.body.contains("jwt-bearer") {
                (
                    200,
                    r#"{"access_token":"ya29.sa-tok","id_token":"eyJ.sa-id-token.sig","expires_in":3600,"token_type":"Bearer"}"#.into(),
                )
            } else {
                (
                    200,
                    r#"{"access_token":"ya29.user-tok","id_token":"eyJ.user-id-token.sig","expires_in":3600,"token_type":"Bearer"}"#.into(),
                )
            }
        }
        ("POST", p) if p.starts_with("/revoke") => {
            let tok = p
                .split("token=")
                .nth(1)
                .or_else(|| req.body.split("token=").nth(1))
                .unwrap_or("")
                .to_string();
            revoked_bg.lock().unwrap().push(tok);
            (200, "{}".into())
        }
        ("POST", "/v1/projects/quota-ok:testIamPermissions") => {
            if allow_quota_bg.load(Ordering::SeqCst) {
                (
                    200,
                    r#"{"permissions":["serviceusage.services.use"]}"#.into(),
                )
            } else {
                (200, r#"{}"#.into())
            }
        }
        _ => (404, "{}".into()),
    }) else {
        return;
    };

    let tmp = TempDir::new("auth-cmds");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon = tmp.path().join("no-daemon");
    fs::create_dir_all(&home).unwrap();
    let env = [
        ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
        ("RUSH_GCLOUD_API_BASE", mock.base.as_str()),
    ];

    // Empty `auth list`
    let (rc, out, err) = out_tuple(&rush_gcloud(&home, &cfg, &daemon, "gcloud auth list", &env));
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(out, "");
    assert!(err.contains("No credentialed accounts."), "err={err}");

    // Seed user + service account
    let user_acct = "alice@example.com";
    let sa_acct = "svc@demo-proj.iam.gserviceaccount.com";
    write_active_config(&cfg, Some(user_acct), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        user_acct,
        &user_cred_json("cid", "csec", "1//alice-refresh"),
    );
    let (sa_json, _) =
        make_service_account_key(tmp.path(), sa_acct, "https://oauth2.googleapis.com/token");
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!(
            "gcloud auth activate-service-account --key-file={}",
            sa_json.display()
        ),
        &env,
    ));
    assert_eq!(rc, 0, "err={err}");

    // `auth list` default table, --format=json, --filter=status:ACTIVE --format="value(account)", --filter-account
    let (rc, out, err) = out_tuple(&rush_gcloud(&home, &cfg, &daemon, "gcloud auth list", &env));
    assert_eq!(rc, 0, "err={err}");
    assert!(
        out.contains(user_acct) && out.contains(sa_acct) && out.contains("*"),
        "out={out}"
    );
    assert!(err.contains("To set the active account"), "err={err}");

    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        r#"gcloud auth list --filter=status:ACTIVE --format="value(account)""#,
        &env,
    ));
    assert_eq!((rc, out.trim()), (0, sa_acct), "err={err}");

    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth list --format=json",
        &env,
    ));
    assert_eq!(rc, 0, "err={err}");
    assert!(
        out.contains(r#""status": "ACTIVE""#) && out.contains(user_acct),
        "out={out}"
    );

    // `auth print-identity-token` for service account with --audiences and for user account
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-identity-token --audiences=https://svc.example.run.app",
        &env,
    ));
    assert_eq!(
        (rc, out.as_str()),
        (0, "eyJ.sa-id-token.sig\n"),
        "err={err}"
    );

    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!("gcloud auth print-identity-token {user_acct}"),
        &env,
    ));
    assert_eq!(
        (rc, out.as_str()),
        (0, "eyJ.user-id-token.sig\n"),
        "err={err}"
    );

    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!("gcloud auth print-identity-token {user_acct} --audiences=https://bad.example"),
        &env,
    ));
    assert_eq!(rc, 1, "user account cannot use --audiences");
    assert!(err.contains("--audiences"), "err={err}");

    // Set up ADC and test set-quota-project (allowed + denied) and revoke
    let adc_path = cfg.join("application_default_credentials.json");
    fs::write(
        &adc_path,
        r#"{"client_id":"adc-cid","client_secret":"adc-sec","refresh_token":"1//adc-refresh","type":"authorized_user"}"#,
    )
    .unwrap();
    fs::set_permissions(&adc_path, fs::Permissions::from_mode(0o600)).unwrap();

    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth application-default set-quota-project quota-ok",
        &env,
    ));
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(mode(&adc_path), 0o600);
    let adc_after = fs::read_to_string(&adc_path).unwrap();
    assert!(
        adc_after.contains(r#""quota_project_id": "quota-ok""#),
        "adc={adc_after}"
    );

    allow_quota.store(false, Ordering::SeqCst);
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth application-default set-quota-project quota-ok",
        &env,
    ));
    assert_eq!(rc, 1, "missing permission must fail");
    assert!(err.contains("serviceusage.services.use"), "err={err}");
    // Previous quota_project_id preserved on failure
    assert!(fs::read_to_string(&adc_path)
        .unwrap()
        .contains(r#""quota_project_id": "quota-ok""#));

    // `auth revoke` user account: revokes remotely, removes local files, warns about ADC
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!("gcloud auth revoke {user_acct}"),
        &env,
    ));
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains(user_acct), "out={out}");
    assert!(
        err.contains("application-default revoke"),
        "should warn about ADC: {err}"
    );
    assert!(
        !revoked_tokens.lock().unwrap().is_empty(),
        "expected /revoke call"
    );

    // `auth revoke` service account: local only with SA warning
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!("gcloud auth revoke {sa_acct}"),
        &env,
    ));
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains(sa_acct), "out={out}");
    assert!(err.contains("appears to be a service account"), "err={err}");
    assert!(!cfg.join("legacy_credentials").join(sa_acct).exists());

    // `auth application-default revoke` without --quiet in non-TTY refuses without deleting
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth application-default revoke",
        &env,
    ));
    assert_eq!(
        rc, 1,
        "unattended revoke without --quiet must fail, err={err}"
    );
    assert!(adc_path.exists(), "ADC file must remain untouched");

    // With --quiet: revokes and deletes ADC file
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth application-default revoke --quiet",
        &env,
    ));
    assert_eq!(rc, 0, "err={err}");
    assert!(err.contains("Credentials revoked."), "err={err}");
    assert!(!adc_path.exists(), "ADC file must be deleted");

    // Second revoke is a clean no-op
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth application-default revoke --quiet",
        &env,
    ));
    assert_eq!(rc, 0, "err={err}");
    assert!(err.contains("nothing to revoke"), "err={err}");
}

// ---------------------------------------------------------------------------
// 4. Error classification & zero secret leakage
// ---------------------------------------------------------------------------

#[test]
fn auth_errors_are_distinct_and_never_leak_secrets() {
    let Some(mock) = MockServer::start(|req| match req.path.as_str() {
        "/token" => {
            if req.body.contains("revoked-refresh") {
                (
                    400,
                    r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked. 1//revoked-refresh GOCSPX-secret-val"}"#.into(),
                )
            } else {
                (
                    500,
                    r#"{"error":"server_error","error_description":"backend failed for GOCSPX-secret-val"}"#.into(),
                )
            }
        }
        _ => (404, "{}".into()),
    }) else {
        return;
    };

    let tmp = TempDir::new("errors");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon = tmp.path().join("no-daemon");
    fs::create_dir_all(&home).unwrap();

    let secrets = [
        "1//revoked-refresh",
        "GOCSPX-secret-val",
        "1//server-err-refresh",
    ];

    // 1. Revoked / invalid_grant
    write_active_config(&cfg, Some("revoked@example.com"), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        "revoked@example.com",
        &user_cred_json("cid", "GOCSPX-secret-val", "1//revoked-refresh"),
    );
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-access-token",
        &[("RUSH_GCLOUD_OAUTH_BASE", &mock.base)],
    ));
    assert_eq!(rc, 1, "expected exit 1, not 3: err={err}");
    assert_eq!(out, "");
    assert!(
        err.contains("invalid_grant")
            || err.contains("revoked")
            || err.contains("gcloud auth login"),
        "expected revoked/relogin message: {err}"
    );
    assert!(
        !err.contains("not supported"),
        "must not claim unsupported: {err}"
    );
    assert_no_secrets_in_text("revoked stderr", &err, &secrets);

    // 2. Server refresh error (500)
    write_active_config(&cfg, Some("err500@example.com"), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        "err500@example.com",
        &user_cred_json("cid", "GOCSPX-secret-val", "1//server-err-refresh"),
    );
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-access-token",
        &[("RUSH_GCLOUD_OAUTH_BASE", &mock.base)],
    ));
    assert_eq!(rc, 1);
    assert!(!err.contains("not supported"));
    assert_no_secrets_in_text("500 stderr", &err, &secrets);

    // 3. Network error (connection refused)
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-access-token",
        &[("RUSH_GCLOUD_OAUTH_BASE", "http://127.0.0.1:1")],
    ));
    assert_eq!(rc, 1);
    assert!(
        err.to_ascii_lowercase().contains("network")
            || err.to_ascii_lowercase().contains("connect"),
        "expected network error: {err}"
    );
    assert!(!err.contains("not supported"));
    assert_no_secrets_in_text("network stderr", &err, &secrets);

    // 4. Disallowed token_uri host in SA key
    let (bad_sa, _) = make_service_account_key(
        tmp.path(),
        "evil@demo-proj.iam.gserviceaccount.com",
        "https://attacker.example.invalid/token",
    );
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!(
            "gcloud auth activate-service-account --key-file={}",
            bad_sa.display()
        ),
        &[],
    ));
    assert_eq!(rc, 1);
    assert!(
        !err.contains("BEGIN PRIVATE KEY"),
        "private key leaked: {err}"
    );
}

// ---------------------------------------------------------------------------
// 5. All existing reads without original gcloud (with daemon & without daemon) + #345
// ---------------------------------------------------------------------------

#[test]
fn all_reads_work_without_gcloud_with_and_without_daemon_and_issue_345() {
    let token_seq = Arc::new(AtomicUsize::new(0));
    let token_seq_bg = Arc::clone(&token_seq);

    let Some(mock) = MockServer::start(move |req| {
        let path_only = req.path.split('?').next().unwrap_or("");
        if req.method == "POST" && path_only == "/token" {
            let n = token_seq_bg.fetch_add(1, Ordering::SeqCst) + 1;
            let acct_tag = if req.body.contains("alice-r") {
                "alice"
            } else {
                "bob"
            };
            return (
                200,
                format!(
                    r#"{{"access_token":"ya29.{acct_tag}-mint-{n}","expires_in":3600,"token_type":"Bearer"}}"#
                ),
            );
        }
        if req.method == "POST" && path_only == "/revoke" {
            return (200, "{}".into());
        }
        // Require Bearer header on every API call
        let auth = req
            .headers
            .get("authorization")
            .map(String::as_str)
            .unwrap_or("");
        if !auth.starts_with("Bearer ya29.") {
            return (
                401,
                r#"{"error":{"code":401,"message":"missing bearer"}}"#.into(),
            );
        }
        match (req.method.as_str(), path_only) {
            ("GET", "/v1/projects") => (
                200,
                r#"{"projects":[{"projectId":"demo-proj","name":"Demo","lifecycleState":"ACTIVE"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj") => (
                200,
                r#"{"projectId":"demo-proj","name":"Demo","lifecycleState":"ACTIVE"}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/locations/-/services") => (
                200,
                r#"{"items":[{"metadata":{"name":"web-svc","namespace":"demo-proj"}}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/locations/-/clusters") => (
                200,
                r#"{"clusters":[{"name":"gke-1","zone":"us-central1-a"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/locations/us-central1-a/clusters/gke-1/nodePools") => (
                200,
                r#"{"nodePools":[{"name":"pool-1"}]}"#.into(),
            ),
            ("GET", "/compute/v1/projects/demo-proj/aggregated/instances") => (
                200,
                r#"{"items":{"zones/us-central1-a":{"instances":[{"selfLink":"vm/1","name":"vm-1"}]}}}"#.into(),
            ),
            ("GET", "/storage/v1/b") => (
                200,
                r#"{"items":[{"name":"bucket-1","id":"bucket-1"}]}"#.into(),
            ),
            ("POST", "/v2/entries:list") => (
                200,
                r#"{"entries":[{"textPayload":"hello-log"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/serviceAccounts") => (
                200,
                r#"{"accounts":[{"email":"sa@demo-proj.iam.gserviceaccount.com"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/locations/global/builds") => (
                200,
                r#"{"builds":[{"id":"build-1"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/locations/us-central1/repositories") => (
                200,
                r#"{"repositories":[{"name":"repo-1"}]}"#.into(),
            ),
            ("GET", "/sql/v1beta4/projects/demo-proj/instances") => (
                200,
                r#"{"items":[{"name":"sql-1"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/topics") => (
                200,
                r#"{"topics":[{"name":"projects/demo-proj/topics/t1"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/subscriptions") => (
                200,
                r#"{"subscriptions":[{"name":"projects/demo-proj/subscriptions/s1"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/locations") => (
                200,
                r#"{"locations":[{"locationId":"us-central1"}]}"#.into(),
            ),
            (
                "GET",
                "/v1/projects/demo-proj/locations/-/functions"
                | "/v1/projects/demo-proj/locations/us-central1/functions"
                | "/v2/projects/demo-proj/locations/-/functions"
                | "/v2/projects/demo-proj/locations/us-central1/functions",
            ) => (200, r#"{"functions":[{"name":"fn-1"}]}"#.into()),
            ("GET", "/v1/projects/demo-proj/secrets") => (
                200,
                r#"{"secrets":[{"name":"sec-1"}]}"#.into(),
            ),
            ("GET", "/dns/v1/projects/demo-proj/managedZones") => (
                200,
                r#"{"managedZones":[{"name":"zone-1"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/locations/us-central1/jobs") => (
                200,
                r#"{"jobs":[{"name":"job-1"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/locations/us-central1/models") => (
                200,
                r#"{"models":[{"name":"model-1"}]}"#.into(),
            ),
            ("GET", "/v1/projects/demo-proj/services") => (
                200,
                r#"{"services":[{"config":{"name":"compute.googleapis.com"}}]}"#.into(),
            ),
            _ => (404, format!(r#"{{"error":{{"message":"unhandled {}"}}}}"#, req.path)),
        }
    }) else {
        return;
    };

    let tmp = TempDir::new("reads-no-gcloud");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    fs::create_dir_all(&home).unwrap();
    write_active_config(&cfg, Some("alice@example.com"), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        "alice@example.com",
        &user_cred_json("cid", "csec", "1//alice-r"),
    );
    seed_sqlite_credential(
        &cfg,
        "bob@example.com",
        &user_cred_json("cid", "csec", "1//bob-r"),
    );

    let read_cases: &[(&str, &str)] = &[
        ("gcloud projects list --format=json", "demo-proj"),
        (
            "gcloud projects describe demo-proj --format=json",
            "demo-proj",
        ),
        ("gcloud run services list --format=json", "web-svc"),
        ("gcloud container clusters list --format=json", "gke-1"),
        (
            "gcloud container node-pools list --cluster gke-1 --zone us-central1-a --format=json",
            "pool-1",
        ),
        ("gcloud compute instances list --format=json", "vm-1"),
        ("gcloud storage buckets list --format=json", "bucket-1"),
        ("gcloud storage ls", "gs://bucket-1/"),
        (
            "gcloud logging read 'severity>=INFO' --format=json",
            "hello-log",
        ),
        (
            "gcloud iam service-accounts list --format=json",
            "sa@demo-proj",
        ),
        ("gcloud builds list --format=json", "build-1"),
        (
            "gcloud artifacts repositories list --location=us-central1 --format=json",
            "repo-1",
        ),
        ("gcloud sql instances list --format=json", "sql-1"),
        ("gcloud pubsub topics list --format=json", "t1"),
        ("gcloud pubsub subscriptions list --format=json", "s1"),
        ("gcloud functions list --format=json", "fn-1"),
        ("gcloud secrets list --format=json", "sec-1"),
        ("gcloud dns managed-zones list --format=json", "zone-1"),
        (
            "gcloud scheduler jobs list --location=us-central1 --format=json",
            "job-1",
        ),
        (
            "gcloud ai models list --region=us-central1 --format=json",
            "model-1",
        ),
        (
            "gcloud services list --enabled --format=json",
            "compute.googleapis.com",
        ),
        ("gsutil ls", "gs://bucket-1/"),
    ];

    // Part A: WITH daemon (system-only PATH = /usr/bin:/bin:/usr/sbin:/sbin, #345!)
    let daemon_dir = tmp.path().join("daemon");
    fs::create_dir_all(&daemon_dir).unwrap();
    let daemon = DaemonGuard::start(
        &daemon_dir,
        &[
            ("RUSH_GCLOUD_API_BASE", &mock.base),
            ("RUSH_GCLOUD_OAUTH_BASE", &mock.base),
        ],
    );
    let _ = daemon.rpc("{\"op\":\"set_debug\",\"session_id\":\"gc393\",\"enabled\":true}");

    let env_daemon = [
        ("RUSH_GCLOUD_API_BASE", mock.base.as_str()),
        ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
        ("HANGAR_SESSION_ID", "gc393"),
    ];
    for &(cmd, needle) in read_cases {
        let (rc, out, err) = out_tuple(&rush_gcloud(&home, &cfg, &daemon_dir, cmd, &env_daemon));
        assert_eq!(rc, 0, "[daemon] {cmd} failed:\nstdout={out}\nstderr={err}");
        assert!(
            out.contains(needle),
            "[daemon] {cmd} missing {needle:?}:\nstdout={out}"
        );
    }

    // Account switch immediately uses bob's credential
    write_active_config(&cfg, Some("bob@example.com"), Some("demo-proj"));
    mock.take_requests();
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon_dir,
        "gcloud projects list --format=json",
        &env_daemon,
    ));
    assert_eq!(rc, 0, "bob switch failed: {err}");
    let reqs = mock.take_requests();
    assert!(
        reqs.iter().any(|r| r
            .headers
            .get("authorization")
            .is_some_and(|v| v.contains("ya29.bob-mint-"))),
        "expected bob's token after switch: {reqs:?}"
    );

    // Revoking bob invalidates both daemon RAM cache and access_tokens.db
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon_dir,
        "gcloud auth revoke bob@example.com",
        &env_daemon,
    ));
    assert_eq!(rc, 0, "revoke bob failed: {err}");
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon_dir,
        "gcloud projects list --format=json",
        &env_daemon,
    ));
    assert_eq!(rc, 1, "read after revoke must fail, err={err}");

    let status_json = daemon.rpc("{\"op\":\"status\"}");
    daemon.stop();
    assert_no_secrets_in_text(
        "daemon status",
        &status_json,
        &["ya29.", "1//alice-r", "1//bob-r", "csec"],
    );

    // Part B: WITHOUT daemon (unreachable daemon dir, PATH="" everywhere!)
    write_active_config(&cfg, Some("alice@example.com"), Some("demo-proj"));
    let no_daemon = tmp.path().join("no-daemon");
    let env_direct = [
        ("RUSH_GCLOUD_API_BASE", mock.base.as_str()),
        ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
    ];
    for &(cmd, needle) in read_cases {
        let (rc, out, err) = out_tuple(&rush_gcloud(&home, &cfg, &no_daemon, cmd, &env_direct));
        assert_eq!(
            rc, 0,
            "[no-daemon] {cmd} failed:\nstdout={out}\nstderr={err}"
        );
        assert!(
            out.contains(needle),
            "[no-daemon] {cmd} missing {needle:?}:\nstdout={out}"
        );
    }
}

#[test]
fn issue_345_no_login_telemetry_and_offline_auth_list() {
    let tmp = TempDir::new("issue-345");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon_dir = tmp.path().join("daemon");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&daemon_dir).unwrap();

    // Seed an account in credentials.db without network and check `auth list`
    write_active_config(&cfg, Some("offline@example.com"), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        "offline@example.com",
        &user_cred_json("cid", "csec", "1//offline-refresh"),
    );
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &tmp.path().join("no-daemon"),
        "gcloud auth list --format=json",
        &[],
    ));
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("offline@example.com"), "out={out}");

    // Daemon with short PATH (/usr/bin:/bin:/usr/sbin:/sbin) and empty credentials.db:
    // RPC for gcloud_read when no credentials exist reports fallback reason "login"
    let empty_cfg = tmp.path().join("empty-cfg");
    write_active_config(&empty_cfg, Some("nobody@example.com"), Some("demo-proj"));
    let daemon = DaemonGuard::start(&daemon_dir, &[]);
    let resp = daemon.rpc(&format!(
        r#"{{"op":"gcloud_read","kind":"projects_list","config_dir":"{}","config_name":"default","account":"nobody@example.com","config_sig":"none;"}}"#,
        empty_cfg.display()
    ));
    assert!(
        resp.contains("\"fallback\":true") && resp.contains("\"reason\":\"login\""),
        "expected login fallback reason for #345 telemetry, got: {resp}"
    );
    daemon.stop();
}

// ---------------------------------------------------------------------------
// 6. PR #397 review fixes: expiry-aware daemon RAM cache, strict OAuth hosts,
//    no redirects, exit 3 for unsupported types, config_write failure safety,
//    ps secrecy, and SIGKILL integrity
// ---------------------------------------------------------------------------

#[test]
fn daemon_ram_cache_respects_token_expiry() {
    let refresh_count = Arc::new(AtomicUsize::new(0));
    let refresh_bg = Arc::clone(&refresh_count);
    let seen_bearers: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen_bearers);

    let Some(mock) = MockServer::start(move |req| {
        let path_only = req.path.split('?').next().unwrap_or("");
        match (req.method.as_str(), path_only) {
            ("POST", "/token") => {
                let n = refresh_bg.fetch_add(1, Ordering::SeqCst) + 1;
                (
                    200,
                    format!(
                        r#"{{"access_token":"ya29.short-lived-{n}","expires_in":1,"token_type":"Bearer"}}"#
                    ),
                )
            }
            ("GET", "/v1/projects") => {
                let auth = req
                    .headers
                    .get("authorization")
                    .cloned()
                    .unwrap_or_default();
                seen_bg.lock().unwrap().push(auth);
                (
                    200,
                    r#"{"projects":[{"projectId":"demo-proj","lifecycleState":"ACTIVE"}]}"#.into(),
                )
            }
            _ => (404, "{}".into()),
        }
    }) else {
        return;
    };

    let tmp = TempDir::new("daemon-expiry");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon_dir = tmp.path().join("daemon");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&daemon_dir).unwrap();
    write_active_config(&cfg, Some("short@example.com"), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        "short@example.com",
        &user_cred_json("cid", "csec", "1//short-refresh"),
    );

    let daemon = DaemonGuard::start(
        &daemon_dir,
        &[
            ("RUSH_GCLOUD_API_BASE", &mock.base),
            ("RUSH_GCLOUD_OAUTH_BASE", &mock.base),
        ],
    );
    let env = [
        ("RUSH_GCLOUD_API_BASE", mock.base.as_str()),
        ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
    ];

    let (rc1, out1, err1) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon_dir,
        "gcloud projects list --format=json",
        &env,
    ));
    assert_eq!(rc1, 0, "first read failed: {err1}");
    assert!(out1.contains("demo-proj"));

    thread::sleep(Duration::from_millis(1500));

    let (rc2, out2, err2) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon_dir,
        "gcloud projects list --format=json",
        &env,
    ));
    assert_eq!(rc2, 0, "second read failed: {err2}");
    assert!(out2.contains("demo-proj"));

    daemon.stop();

    assert_eq!(
        refresh_count.load(Ordering::SeqCst),
        2,
        "daemon RAM cache must NOT reuse a token past expiry"
    );
    let bearers = seen_bearers.lock().unwrap();
    assert_eq!(bearers.len(), 2);
    assert_ne!(
        bearers[0], bearers[1],
        "second call must use refreshed token"
    );
}

#[test]
fn oauth_host_allowlist_no_redirect_and_unsupported_exit_3() {
    let redirect_hits = Arc::new(AtomicUsize::new(0));
    let redirect_hits_bg = Arc::clone(&redirect_hits);
    let Some(target) = MockServer::start(move |_| {
        redirect_hits_bg.fetch_add(1, Ordering::SeqCst);
        (
            200,
            r#"{"access_token":"ya29.redirected","expires_in":3600}"#.into(),
        )
    }) else {
        return;
    };
    let redirect_url = format!("{}/stolen-token", target.base);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    listener.set_nonblocking(true).unwrap();
    let redir_srv = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = read_http_request(&mut stream);
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: {redirect_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    let redir_base = format!("http://{addr}");

    let tmp = TempDir::new("oauth-security");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon = tmp.path().join("no-daemon");
    fs::create_dir_all(&home).unwrap();
    write_active_config(&cfg, Some("alice@example.com"), Some("demo-proj"));

    // 1. 302 redirect on OAuth token endpoint must NOT be followed
    seed_sqlite_credential(
        &cfg,
        "alice@example.com",
        &user_cred_json("cid", "csec", "1//redir-secret"),
    );
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-access-token",
        &[("RUSH_GCLOUD_OAUTH_BASE", &redir_base)],
    ));
    assert_eq!(rc, 1, "redirect must fail, stdout={out} stderr={err}");
    assert_eq!(out, "");
    assert_eq!(
        redirect_hits.load(Ordering::SeqCst),
        0,
        "OAuth redirect must NEVER be followed"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = redir_srv.join();

    // 2. Credential file specifying a loopback token_uri must be rejected even with RUSH_GCLOUD_OAUTH_BASE set
    let (loop_sa, _) = make_service_account_key(
        tmp.path(),
        "loop@demo-proj.iam.gserviceaccount.com",
        &format!("{}/token", target.base),
    );
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!(
            "gcloud auth activate-service-account --key-file={}",
            loop_sa.display()
        ),
        &[("RUSH_GCLOUD_OAUTH_BASE", &target.base)],
    ));
    assert_eq!(
        rc, 1,
        "credential file must not specify loopback token_uri: {err}"
    );
    assert_eq!(
        target.take_requests().len(),
        0,
        "disallowed token_uri must be rejected before sending"
    );

    // 3. external_account credential type exits 3 (unsupported), not 1
    write_active_config(&cfg, Some("ext@example.com"), Some("demo-proj"));
    seed_sqlite_credential(
        &cfg,
        "ext@example.com",
        r#"{"type":"external_account","audience":"//iam.googleapis.com/projects/1"}"#,
    );
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-access-token",
        &[],
    ));
    assert_eq!(
        rc, 3,
        "external_account must exit 3, stdout={out} stderr={err}"
    );
    assert!(
        err.to_ascii_lowercase().contains("not supported"),
        "expected unsupported message: {err}"
    );

    // 4. --impersonate-service-account exits 3 without original gcloud
    let (rc, out, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        "gcloud auth print-access-token --impersonate-service-account=sa@demo-proj.iam.gserviceaccount.com",
        &[],
    ));
    assert_eq!(
        rc, 3,
        "impersonation must exit 3, stdout={out} stderr={err}"
    );
    assert!(
        err.to_ascii_lowercase().contains("not supported"),
        "err={err}"
    );
}

#[test]
fn ps_hides_secrets_and_sigkill_preserves_sqlite_and_unreadable_config_stays_intact() {
    let arrived = Arc::new(AtomicBool::new(false));
    let arrived_bg = Arc::clone(&arrived);
    let Some(slow_oauth) = MockServer::start(move |_| {
        arrived_bg.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_secs(2));
        (
            200,
            r#"{"access_token":"ya29.never-committed","expires_in":3600,"token_type":"Bearer"}"#
                .into(),
        )
    }) else {
        return;
    };

    let tmp = TempDir::new("ps-sigkill");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon = tmp.path().join("no-daemon");
    fs::create_dir_all(&home).unwrap();
    let acct = "killtest@example.com";
    let secret_rt = "1//super-secret-refresh-ps-check";
    let secret_cs = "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";
    write_active_config(&cfg, Some(acct), Some("demo-proj"));
    seed_sqlite_credential(&cfg, acct, &user_cred_json("cid", secret_cs, secret_rt));
    seed_sqlite_access_token(&cfg, acct, "ya29.old-valid", "2020-01-01 00:00:00", None);

    let mut cmd = common::command(RUSH);
    cmd.env_clear()
        .env("HOME", &home)
        .env("CLOUDSDK_CONFIG", &cfg)
        .env("RUSH_DAEMON_DIR", &daemon)
        .env("PATH", "")
        .env("LC_ALL", "C")
        .env("RUSH_GCLOUD_OAUTH_BASE", &slow_oauth.base)
        .args(["-c", "gcloud auth print-access-token"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn rush");

    let deadline = Instant::now() + Duration::from_secs(3);
    while !arrived.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        arrived.load(Ordering::SeqCst),
        "OAuth request did not arrive"
    );

    // Inspect process command line via `ps` while refresh is in flight
    let ps_out = common::command("/bin/ps")
        .args(["-ww", "-o", "args=", "-p", &child.id().to_string()])
        .output()
        .expect("run ps");
    let ps_text = String::from_utf8_lossy(&ps_out.stdout);
    assert_no_secrets_in_text("ps args", &ps_text, &[secret_rt, secret_cs, "ya29."]);

    // Kill process mid-refresh with SIGKILL
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGKILL);
    }
    let _ = child.wait();

    // Old credential must remain readable and both SQLite databases must pass integrity_check
    let py = run_python(
        r#"
import json, sqlite3, sys
cfg, acct = sys.argv[1], sys.argv[2]
c1 = sqlite3.connect(cfg + "/credentials.db")
assert c1.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
row = c1.execute('SELECT value FROM "credentials" WHERE account_id = ?', (acct,)).fetchone()
assert row is not None and json.loads(row[0])["type"] == "authorized_user"
c1.close()
c2 = sqlite3.connect(cfg + "/access_tokens.db")
assert c2.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
trow = c2.execute('SELECT access_token FROM "access_tokens" WHERE account_id = ?', (acct,)).fetchone()
assert trow is not None and trow[0] == "ya29.old-valid", trow
c2.close()
print("INTEGRITY_OK")
"#,
        &[cfg.to_str().unwrap(), acct],
    );
    assert!(
        py.status.success() && String::from_utf8_lossy(&py.stdout).contains("INTEGRITY_OK"),
        "{py:?}"
    );

    // Corrupt/unparseable config file must NOT be overwritten with an empty map on auth revoke
    // Use a service account so revoke reaches config persistence without needing OAuth network.
    let sa_corrupt = "corrupt@demo-proj.iam.gserviceaccount.com";
    seed_sqlite_credential(
        &cfg,
        sa_corrupt,
        r#"{"type":"service_account","client_email":"corrupt@demo-proj.iam.gserviceaccount.com"}"#,
    );
    let bad_cfg = cfg.join("configurations/config_default");
    let corrupt_content = "NOT VALID INI {{{[\n";
    fs::write(&bad_cfg, corrupt_content).unwrap();
    fs::set_permissions(&bad_cfg, fs::Permissions::from_mode(0o600)).unwrap();
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!("gcloud auth revoke {sa_corrupt}"),
        &[("CLOUDSDK_CORE_ACCOUNT", sa_corrupt)],
    ));
    assert_ne!(
        rc, 0,
        "revoke with corrupt config must not succeed silently: {err}"
    );
    assert_eq!(
        fs::read_to_string(&bad_cfg).unwrap(),
        corrupt_content,
        "corrupt config file must remain intact"
    );
    assert_eq!(mode(&bad_cfg), 0o600, "config file permissions preserved");
}

#[test]
fn activate_service_account_validates_before_writing_no_partial_state() {
    let Some(oauth) = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/token") => (
            200,
            r#"{"access_token":"ya29.should-not-save","expires_in":3600,"token_type":"Bearer"}"#
                .into(),
        ),
        _ => (404, "{}".into()),
    }) else {
        return;
    };

    let tmp = TempDir::new("sa-no-partial");
    let home = tmp.path().join("home");
    let cfg = home.join(".config/gcloud");
    let daemon = tmp.path().join("no-daemon");
    fs::create_dir_all(&home).unwrap();
    let email = "partial@demo-proj.iam.gserviceaccount.com";
    let (sa_json, _) =
        make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
    let env = [("RUSH_GCLOUD_OAUTH_BASE", oauth.base.as_str())];

    // 1. Invalid --project flag must fail BEFORE exchanging token or writing any credential/config
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!(
            "gcloud auth activate-service-account --key-file={} --project=BAD_PROJECT!",
            sa_json.display()
        ),
        &env,
    ));
    assert_ne!(rc, 0, "invalid --project must fail: {err}");
    assert!(
        oauth.take_requests().is_empty(),
        "must not send OAuth exchange when --project is invalid"
    );
    assert!(
        !cfg.join("credentials.db").exists(),
        "must not create credentials.db on validation failure"
    );
    assert!(
        !cfg.join("access_tokens.db").exists(),
        "must not create access_tokens.db on validation failure"
    );
    assert!(
        !cfg.join("legacy_credentials").join(email).exists(),
        "must not create legacy_credentials on validation failure"
    );
    assert!(
        !cfg.join("configurations/config_default").exists(),
        "must not write config_default on validation failure"
    );

    // 2. Read-only configuration NONE must fail BEFORE exchanging token or writing any credential
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!(
            "gcloud auth activate-service-account --key-file={} --configuration=NONE",
            sa_json.display()
        ),
        &env,
    ));
    assert_ne!(rc, 0, "NONE configuration must fail: {err}");
    assert!(
        oauth.take_requests().is_empty(),
        "must not send OAuth exchange for read-only NONE configuration"
    );
    assert!(
        !cfg.join("credentials.db").exists(),
        "must not create credentials.db for NONE configuration"
    );
    assert!(
        !cfg.join("legacy_credentials").join(email).exists(),
        "must not create legacy_credentials for NONE configuration"
    );

    // 3. Invalid project_id inside existing config_default still untouched on failure
    write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
    let orig_cfg = fs::read_to_string(cfg.join("configurations/config_default")).unwrap();
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!(
            "gcloud auth activate-service-account --key-file={} --project=BAD_PROJECT!",
            sa_json.display()
        ),
        &env,
    ));
    assert_ne!(rc, 0, "invalid --project must fail: {err}");
    assert_eq!(
        fs::read_to_string(cfg.join("configurations/config_default")).unwrap(),
        orig_cfg,
        "existing config_default must remain untouched"
    );
    assert!(
        !cfg.join("credentials.db").exists(),
        "credentials.db must not be written when --project validation fails"
    );

    // 4. Nonexistent named configuration must fail BEFORE writing credentials
    let (rc, _, err) = out_tuple(&rush_gcloud(
        &home,
        &cfg,
        &daemon,
        &format!(
            "gcloud auth activate-service-account --key-file={} --configuration=missing-cfg",
            sa_json.display()
        ),
        &env,
    ));
    assert_ne!(rc, 0, "missing named config must fail: {err}");
    assert!(
        !cfg.join("credentials.db").exists(),
        "credentials.db must not be written for nonexistent named configuration"
    );
}

#[test]
fn classify_rejects_unsupported_flags_and_forms_on_auth_commands() {
    let classify = |cmd: &str| -> String {
        let mut c = common::command(RUSH);
        common::isolated(&mut c)
            .env("PATH", "")
            .env("RUSH_TOOL_STRICT", "1")
            .stdin(Stdio::null())
            .args(["--agent-coverage", cmd]);
        let out = c.output().unwrap();
        assert!(
            out.status.success(),
            "{cmd}: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        stdout
            .lines()
            .find_map(|l| {
                l.strip_prefix("cmd=gcloud\t")
                    .and_then(|r| r.rsplit_once("\tstatus="))
                    .map(|(_, s)| s.to_string())
            })
            .unwrap_or_else(|| panic!("no cmd=gcloud status line for {cmd:?} in {stdout:?}"))
    };

    for unsupported in [
        "gcloud auth list --billing-project=demo-proj",
        "gcloud auth list --filter=name=a",
        "gcloud auth list --filter='(status:ACTIVE)'",
        "gcloud auth list --filter='status:ACTIVE OR account:a'",
        "gcloud auth list --limit=1",
        "gcloud auth list --sort-by=account",
        "gcloud auth list --format=table",
        "gcloud auth list extra",
        "gcloud auth list --verbosity=warning",
        "gcloud auth revoke --billing-project=demo-proj",
        "gcloud auth revoke --all alice@example.invalid",
        "gcloud auth revoke --format=json",
        "gcloud auth activate-service-account --key-file=key.json --billing-project=demo-proj",
        "gcloud auth activate-service-account --key-file=key.json --password-file=pw.txt",
        "gcloud auth activate-service-account --key-file=key.json --prompt-for-password",
        "gcloud auth activate-service-account --key-file=key.json --format=json",
        "gcloud auth activate-service-account a b --key-file=key.json",
        "gcloud auth print-access-token --billing-project=demo-proj",
        "gcloud auth print-access-token --lifetime=60s",
        "gcloud auth print-access-token --scopes=https://www.googleapis.com/auth/cloud-platform",
        "gcloud auth print-access-token --impersonate-service-account=a@b.invalid",
        "gcloud auth print-access-token --format=json",
        "gcloud auth print-access-token a b",
        "gcloud auth print-identity-token --billing-project=demo-proj",
        "gcloud auth print-identity-token --token-format=full",
        "gcloud auth print-identity-token --include-license",
        "gcloud auth print-identity-token --include-email",
        "gcloud auth print-identity-token --format=json",
        "gcloud auth print-identity-token a b",
        "gcloud auth application-default print-access-token --billing-project=demo-proj",
        "gcloud auth application-default print-access-token --lifetime=60s",
        "gcloud auth application-default print-access-token --format=json",
        "gcloud auth application-default print-access-token extra",
        "gcloud auth application-default revoke --billing-project=demo-proj",
        "gcloud auth application-default revoke --all",
        "gcloud auth application-default revoke --format=json",
        "gcloud auth application-default revoke extra",
        "gcloud auth application-default set-quota-project demo-proj --billing-project=demo-proj",
        "gcloud auth application-default set-quota-project p1 p2",
        "gcloud auth application-default set-quota-project --format=json",
        "gcloud auth login --cred-file=cred.json",
    ] {
        assert_eq!(
            classify(unsupported),
            "external",
            "must classify unsupported `{unsupported}` as external"
        );
    }

    for (supported, expected) in [
        ("gcloud auth list", "in-process"),
        ("gcloud auth list --format=json", "in-process"),
        (
            "gcloud auth list --filter=status:ACTIVE --format='value(account)'",
            "in-process",
        ),
        (
            "gcloud auth list --filter-account=alice@example.invalid",
            "in-process",
        ),
        ("gcloud auth revoke", "in-process"),
        ("gcloud auth revoke --all", "in-process"),
        ("gcloud auth revoke alice@example.invalid", "in-process"),
        (
            "gcloud auth activate-service-account --key-file=key.json --project=demo-proj",
            "in-process",
        ),
        ("gcloud auth print-access-token", "daemon"),
        (
            "gcloud auth print-access-token --format='value(token)'",
            "in-process",
        ),
        (
            "gcloud auth print-identity-token --audiences=https://svc.example.invalid",
            "in-process",
        ),
        (
            "gcloud auth application-default print-access-token --scopes=https://www.googleapis.com/auth/cloud-platform",
            "in-process",
        ),
        ("gcloud auth application-default revoke --quiet", "in-process"),
        (
            "gcloud auth application-default set-quota-project demo-proj",
            "in-process",
        ),
    ] {
        assert_eq!(
            classify(supported),
            expected,
            "must classify `{supported}` as {expected}"
        );
    }
}

fn sqlite_query(db: &Path, sql: &str) -> Vec<Vec<String>> {
    if !db.exists() {
        return Vec::new();
    }
    let script = r#"
import sqlite3, sys
con = sqlite3.connect(sys.argv[1])
try:
    for r in con.execute(sys.argv[2]).fetchall():
        print("\t".join("" if c is None else str(c).replace("\n", "\\n") for c in r))
except sqlite3.OperationalError as e:
    if "no such table" not in str(e):
        raise
finally:
    con.close()
"#;
    let out = run_python(script, &[db.to_str().unwrap(), sql]);
    assert!(
        out.status.success(),
        "sqlite_query failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.split('\t').map(str::to_string).collect())
        .collect()
}

type MockHook = Arc<Mutex<Option<Box<dyn Fn(&str) + Send>>>>;

#[test]
fn partial_failure_fixed_order_for_activate_revoke_and_adc_revoke() {
    let hook_slot: MockHook = Arc::new(Mutex::new(None));
    let hook_bg = Arc::clone(&hook_slot);
    let Some(mock) = MockServer::start(move |req| {
        if let Some(cb) = hook_bg.lock().unwrap().take() {
            cb(req.path.as_str());
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/token") => (
                200,
                r#"{"access_token":"ya29.new-sa-tok","expires_in":3600,"token_type":"Bearer"}"#
                    .into(),
            ),
            ("POST", "/revoke") => (200, "{}".into()),
            _ => (404, "{}".into()),
        }
    }) else {
        return;
    };

    // Case A: activate-service-account when legacy_credentials cannot be created (no prior cred)
    {
        let tmp = TempDir::new("rollback-act-new");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
        // Make legacy_credentials a regular file so mkdir fails.
        fs::write(cfg.join("legacy_credentials"), b"not-a-dir").unwrap();

        let email = "new-sa@demo-proj.iam.gserviceaccount.com";
        let (sa_json, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            &format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
            &env,
        ));
        assert_eq!(rc, 1, "must fail when legacy_credentials is blocked: {err}");
        assert!(
            mock.take_requests().iter().all(|r| r.path != "/token"),
            "Case A must not send /token request before step 0 check"
        );
        let accounts = sqlite_query(
            &cfg.join("credentials.db"),
            "SELECT account_id FROM credentials",
        );
        assert!(
            accounts.is_empty(),
            "credentials.db must NOT keep new row when legacy_credentials fails: {accounts:?}"
        );
        let tokens = sqlite_query(
            &cfg.join("access_tokens.db"),
            "SELECT account_id FROM access_tokens",
        );
        assert!(
            tokens.is_empty(),
            "access_tokens.db must NOT have stray row when legacy_credentials fails: {tokens:?}"
        );
        let active_ini = fs::read_to_string(cfg.join("configurations/config_default")).unwrap();
        assert!(
            active_ini.contains("account = old@example.com"),
            "core/account must stay old@example.com: {active_ini}"
        );
    }

    // Case B: activate-service-account when account HAD old credential and NO old token cache,
    // and legacy_credentials path is blocked -> old credential stays, NO stray token cache row.
    {
        let tmp = TempDir::new("rollback-act-old-nocache");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "same-sa@demo-proj.iam.gserviceaccount.com";
        let old_cred = r#"{"type":"authorized_user","client_id":"old-cid","client_secret":"old-csec","refresh_token":"1//old-refresh"}"#;
        write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
        seed_sqlite_credential(&cfg, email, old_cred);
        fs::write(cfg.join("legacy_credentials"), b"not-a-dir").unwrap();

        let (sa_json, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            &format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
            &env,
        ));
        assert_eq!(rc, 1, "must fail when legacy_credentials is blocked: {err}");
        assert!(
            mock.take_requests().iter().all(|r| r.path != "/token"),
            "Case B must not send /token request before step 0 check"
        );
        let rows = sqlite_query(
            &cfg.join("credentials.db"),
            "SELECT value FROM credentials WHERE account_id='same-sa@demo-proj.iam.gserviceaccount.com'",
        );
        assert_eq!(rows.len(), 1, "old credential row must remain");
        assert!(
            rows[0][0].contains("old-cid"),
            "old credential MUST be preserved (not replaced): {:?}",
            rows[0][0]
        );
        let tokens = sqlite_query(
            &cfg.join("access_tokens.db"),
            "SELECT account_id FROM access_tokens WHERE account_id='same-sa@demo-proj.iam.gserviceaccount.com'",
        );
        assert!(
            tokens.is_empty(),
            "NO stray token cache row may exist when rollback runs: {tokens:?}"
        );
    }

    // Case C: activate-service-account when account HAD old credential and NO old token cache,
    // and config write fails (config_default read-only) -> old credential restored AND NO stray token cache row.
    {
        let tmp = TempDir::new("rollback-act-cfg-fail");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "cfgfail-sa@demo-proj.iam.gserviceaccount.com";
        let old_cred = r#"{"type":"authorized_user","client_id":"old-cid2","client_secret":"old-csec2","refresh_token":"1//old-refresh2"}"#;
        write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
        seed_sqlite_credential(&cfg, email, old_cred);
        // Make legacy dir exist with old marker file.
        let leg = cfg.join("legacy_credentials").join(email);
        fs::create_dir_all(&leg).unwrap();
        fs::write(leg.join("adc.json"), old_cred).unwrap();
        // Make configurations directory unwritable so atomic temp file creation fails.
        let cfgs_dir = cfg.join("configurations");
        fs::set_permissions(&cfgs_dir, fs::Permissions::from_mode(0o500)).unwrap();

        let (sa_json, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            &format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
            &env,
        ));
        fs::set_permissions(&cfgs_dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            rc, 1,
            "must fail when configurations dir is read-only: {err}"
        );
        assert!(
            mock.take_requests().iter().all(|r| r.path != "/token"),
            "Case C must not send /token request before step 0 check"
        );
        let rows = sqlite_query(
            &cfg.join("credentials.db"),
            "SELECT value FROM credentials WHERE account_id='cfgfail-sa@demo-proj.iam.gserviceaccount.com'",
        );
        assert_eq!(rows.len(), 1, "old credential row must be restored");
        assert!(
            rows[0][0].contains("old-cid2"),
            "old credential MUST be restored identically: {:?}",
            rows[0][0]
        );
        let tokens = sqlite_query(
            &cfg.join("access_tokens.db"),
            "SELECT account_id FROM access_tokens WHERE account_id='cfgfail-sa@demo-proj.iam.gserviceaccount.com'",
        );
        assert!(
            tokens.is_empty(),
            "NO stray token cache row may remain after config-write rollback: {tokens:?}"
        );
        let restored_adc = fs::read_to_string(leg.join("adc.json")).unwrap();
        assert!(
            restored_adc.contains("old-cid2"),
            "legacy adc.json must be restored identically: {restored_adc}"
        );
    }

    // Case D: revoke service account when credentials.db is read-only (0o400) ->
    // credential remains AND core/account must NOT be cleared.
    {
        let tmp = TempDir::new("rollback-revoke-sa");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "ro-sa@demo-proj.iam.gserviceaccount.com";
        let sa_cred = format!(
            r#"{{"type":"service_account","client_email":"{email}","private_key":"k","token_uri":"https://oauth2.googleapis.com/token"}}"#
        );
        write_active_config(&cfg, Some(email), Some("demo-proj"));
        seed_sqlite_credential(&cfg, email, &sa_cred);
        fs::set_permissions(
            cfg.join("credentials.db"),
            fs::Permissions::from_mode(0o400),
        )
        .unwrap();

        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth revoke",
            &env,
        ));
        fs::set_permissions(
            cfg.join("credentials.db"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert_eq!(rc, 1, "must fail when credentials.db is read-only: {err}");
        let active_ini = fs::read_to_string(cfg.join("configurations/config_default")).unwrap();
        assert!(
            active_ini.contains(&format!("account = {email}")),
            "core/account must NOT be cleared when SQLite delete fails: {active_ini}"
        );
        let rows = sqlite_query(
            &cfg.join("credentials.db"),
            "SELECT account_id FROM credentials",
        );
        assert_eq!(rows.len(), 1, "credential row must still exist");
    }

    // Case E: revoke authorized_user when Google /revoke returns 200 but credentials.db is read-only ->
    // core/account NOT cleared AND stderr explicitly says token was already revoked at Google.
    {
        let tmp = TempDir::new("rollback-revoke-user");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "ro-user@example.com";
        write_active_config(&cfg, Some(email), Some("demo-proj"));
        seed_sqlite_credential(&cfg, email, &user_cred_json("cid", "csec", "1//revoke-ro"));
        let cred_db_for_hook = cfg.join("credentials.db");
        *hook_slot.lock().unwrap() = Some(Box::new(move |path| {
            if path == "/revoke" {
                let _ = fs::set_permissions(&cred_db_for_hook, fs::Permissions::from_mode(0o400));
            }
        }));

        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth revoke",
            &env,
        ));
        fs::set_permissions(
            cfg.join("credentials.db"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert_eq!(rc, 1, "must fail when credentials.db is read-only: {err}");
        let active_ini = fs::read_to_string(cfg.join("configurations/config_default")).unwrap();
        assert!(
            active_ini.contains(&format!("account = {email}")),
            "core/account must NOT be cleared when SQLite delete fails: {active_ini}"
        );
        let err_lower = err.to_ascii_lowercase();
        assert!(
            err_lower.contains("already revoked at google") && err_lower.contains("unchanged"),
            "error must explain token was revoked at Google and config left unchanged: {err}"
        );
    }

    // Case F: application-default revoke when Google /revoke returns 200 but ADC removal fails ->
    // stderr explicitly states credentials were already revoked at Google.
    {
        let tmp = TempDir::new("rollback-adc-revoke");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cfg).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let adc_path = cfg.join("application_default_credentials.json");
        fs::write(&adc_path, user_cred_json("cid", "csec", "1//adc-revoke-ro")).unwrap();
        fs::set_permissions(&adc_path, fs::Permissions::from_mode(0o600)).unwrap();
        let cfg_for_hook = cfg.clone();
        *hook_slot.lock().unwrap() = Some(Box::new(move |path| {
            if path == "/revoke" {
                let _ = fs::set_permissions(&cfg_for_hook, fs::Permissions::from_mode(0o500));
            }
        }));

        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth application-default revoke --quiet",
            &env,
        ));
        fs::set_permissions(&cfg, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(rc, 1, "must fail when ADC dir is read-only: {err}");
        let err_lower = err.to_ascii_lowercase();
        assert!(
            err_lower.contains("already revoked at google"),
            "error must explain ADC was already revoked at Google: {err}"
        );
    }

    // Case G: revoke authorized_user when Google /revoke returns 200 and local removal succeeds,
    // but final unset_property(core/account) fails -> stderr must explain BOTH remote revocation
    // and local removal + config clear failure.
    {
        let tmp = TempDir::new("rollback-revoke-unset-fail");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "unset-fail@example.com";
        write_active_config(&cfg, Some(email), Some("demo-proj"));
        seed_sqlite_credential(
            &cfg,
            email,
            &user_cred_json("cid", "csec", "1//revoke-unset-fail"),
        );
        let cfgs_dir = cfg.join("configurations");
        let cfgs_for_hook = cfgs_dir.clone();
        *hook_slot.lock().unwrap() = Some(Box::new(move |path| {
            if path == "/revoke" {
                let _ = fs::set_permissions(&cfgs_for_hook, fs::Permissions::from_mode(0o500));
            }
        }));

        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth revoke",
            &env,
        ));
        fs::set_permissions(&cfgs_dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(rc, 1, "must fail when clearing core/account fails: {err}");
        let err_lower = err.to_ascii_lowercase();
        assert!(
            err_lower.contains("already revoked at google")
                && err_lower.contains("removed locally")
                && err_lower.contains("core/account"),
            "error must state Google revoked, local removed, and core/account clear failed: {err}"
        );
        assert!(
            sqlite_query(
                &cfg.join("credentials.db"),
                "SELECT account_id FROM credentials"
            )
            .is_empty(),
            "local credential should already be removed"
        );
    }

    // Case H: activate-service-account rollback MUST preserve unrecorded files, subdirectories,
    // and symlinks inside existing legacy_credentials/<account>/ (never remove_dir_all).
    {
        let tmp = TempDir::new("rollback-preserve-extra");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "extra-sa@demo-proj.iam.gserviceaccount.com";
        let old_cred = r#"{"type":"authorized_user","client_id":"keep-cid","client_secret":"keep-csec","refresh_token":"1//keep"}"#;
        write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
        seed_sqlite_credential(&cfg, email, old_cred);
        let leg = cfg.join("legacy_credentials").join(email);
        fs::create_dir_all(leg.join("sub")).unwrap();
        fs::write(leg.join("adc.json"), old_cred).unwrap();
        fs::write(leg.join("sub/data"), b"user-data-must-survive").unwrap();
        fs::write(leg.join("notes.txt"), b"user-notes-must-survive").unwrap();
        std::os::unix::fs::symlink(leg.join("notes.txt"), leg.join("notes-link")).unwrap();

        let cfgs_dir = cfg.join("configurations");
        fs::set_permissions(&cfgs_dir, fs::Permissions::from_mode(0o500)).unwrap();

        let (sa_json, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            &format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
            &env,
        ));
        fs::set_permissions(&cfgs_dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            rc, 1,
            "must fail when configurations dir is read-only: {err}"
        );
        assert!(
            mock.take_requests().iter().all(|r| r.path != "/token"),
            "Case H must not send /token request before step 0 check"
        );
        assert_eq!(
            fs::read(leg.join("sub/data")).ok().as_deref(),
            Some(&b"user-data-must-survive"[..]),
            "unrecorded subdirectory data MUST NOT be deleted on rollback"
        );
        assert_eq!(
            fs::read(leg.join("notes.txt")).ok().as_deref(),
            Some(&b"user-notes-must-survive"[..]),
            "unrecorded file MUST NOT be deleted on rollback"
        );
        assert!(
            fs::symlink_metadata(leg.join("notes-link")).is_ok_and(|m| m.file_type().is_symlink()),
            "unrecorded symlink MUST NOT be deleted on rollback"
        );
        assert!(
            fs::read_to_string(leg.join("adc.json"))
                .unwrap()
                .contains("keep-cid"),
            "old adc.json must be restored"
        );
    }

    // Case I: revoke MUST only remove known legacy files and leave extra files, subdirectories,
    // and symlinks untouched (never remove_dir_all).
    {
        let tmp = TempDir::new("revoke-preserve-extra");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "keep-extra-rev@demo-proj.iam.gserviceaccount.com";
        let sa_cred = format!(
            r#"{{"type":"service_account","client_email":"{email}","private_key":"k","token_uri":"https://oauth2.googleapis.com/token"}}"#
        );
        write_active_config(&cfg, Some(email), Some("demo-proj"));
        seed_sqlite_credential(&cfg, email, &sa_cred);
        let leg = cfg.join("legacy_credentials").join(email);
        fs::create_dir_all(leg.join("sub")).unwrap();
        fs::write(leg.join("adc.json"), &sa_cred).unwrap();
        fs::write(leg.join(".boto"), b"[Credentials]\n").unwrap();
        fs::write(leg.join("sub/data"), b"user-data-must-survive").unwrap();
        fs::write(leg.join("notes.txt"), b"user-notes-must-survive").unwrap();
        std::os::unix::fs::symlink(leg.join("notes.txt"), leg.join("notes-link")).unwrap();

        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth revoke",
            &env,
        ));
        assert_eq!(
            rc, 0,
            "revoke should succeed leaving user files intact: {err}"
        );
        assert!(
            !leg.join("adc.json").exists(),
            "known adc.json must be removed"
        );
        assert!(!leg.join(".boto").exists(), "known .boto must be removed");
        assert_eq!(
            fs::read(leg.join("sub/data")).ok().as_deref(),
            Some(&b"user-data-must-survive"[..]),
            "unrecorded subdirectory data MUST NOT be deleted by revoke"
        );
        assert_eq!(
            fs::read(leg.join("notes.txt")).ok().as_deref(),
            Some(&b"user-notes-must-survive"[..]),
            "unrecorded file MUST NOT be deleted by revoke"
        );
        assert!(
            fs::symlink_metadata(leg.join("notes-link")).is_ok_and(|m| m.file_type().is_symlink()),
            "unrecorded symlink MUST NOT be deleted by revoke"
        );
    }
}

fn sqlite_exec(db: &Path, sql: &str) {
    let script = r#"
import sqlite3, sys
con = sqlite3.connect(sys.argv[1])
con.executescript(sys.argv[2])
con.commit()
con.close()
"#;
    let out = run_python(script, &[db.to_str().unwrap(), sql]);
    assert!(
        out.status.success(),
        "sqlite_exec failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn fixed_order_step0_and_step_failures_and_remediation() {
    let hook_slot: MockHook = Arc::new(Mutex::new(None));
    let hook_bg = Arc::clone(&hook_slot);
    let token_val: Arc<Mutex<String>> = Arc::new(Mutex::new("ya29.NEW_FIXED_ORDER_TOK".into()));
    let tok_bg = Arc::clone(&token_val);
    let revoke_status: Arc<Mutex<u16>> = Arc::new(Mutex::new(200));
    let rev_bg = Arc::clone(&revoke_status);
    let Some(mock) = MockServer::start(move |req| {
        if let Some(cb) = hook_bg.lock().unwrap().take() {
            cb(req.path.as_str());
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/token") => {
                let t = tok_bg.lock().unwrap().clone();
                (
                    200,
                    format!(r#"{{"access_token":"{t}","expires_in":3600,"token_type":"Bearer"}}"#),
                )
            }
            ("POST", "/revoke") => {
                let st = *rev_bg.lock().unwrap();
                (st, "{}".into())
            }
            _ => (404, "{}".into()),
        }
    }) else {
        return;
    };

    let assert_no_secrets = |text: &str, extra: &[&str]| {
        for s in [
            "ya29.NEW_FIXED_ORDER_TOK",
            "ya29.OLD_CACHED_TOK",
            "1//secret-refresh",
            "csec-secret-val",
            "PRIVATE KEY",
        ]
        .iter()
        .chain(extra.iter())
        {
            assert!(!text.contains(s), "secret leaked in message: {text}");
        }
    };

    // --- AC1: Step 0 checks (zero network requests, zero modifications) ---
    {
        let tmp = TempDir::new("step0-activate");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "s0-sa@demo-proj.iam.gserviceaccount.com";
        let (sa_json, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];

        // 1a. known legacy filename (`adc.json`) is a directory
        write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
        seed_sqlite_credential(
            &cfg,
            email,
            &user_cred_json("c", "csec-secret-val", "1//secret-refresh"),
        );
        let leg = cfg.join("legacy_credentials").join(email);
        fs::create_dir_all(leg.join("adc.json")).unwrap();
        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            &format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
            &env,
        ));
        assert_eq!(rc, 1, "adc.json directory must fail step 0: {err}");
        assert!(
            mock.take_requests().is_empty(),
            "step 0 must make 0 requests"
        );
        assert_no_secrets(&err, &[]);
        let _ = fs::remove_dir(leg.join("adc.json"));

        // 1b. read-only access_tokens.db must fail step 0 before /token
        seed_sqlite_access_token(
            &cfg,
            email,
            "ya29.OLD_CACHED_TOK",
            "2030-01-01 00:00:00",
            None,
        );
        fs::set_permissions(
            cfg.join("access_tokens.db"),
            fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            &format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
            &env,
        ));
        fs::set_permissions(
            cfg.join("access_tokens.db"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert_eq!(rc, 1, "read-only access_tokens.db must fail step 0: {err}");
        assert!(
            mock.take_requests().is_empty(),
            "step 0 must make 0 requests"
        );
        assert_no_secrets(&err, &[]);

        // 1c. revoke with read-only access_tokens.db must fail step 0 before /revoke
        write_active_config(&cfg, Some(email), Some("old-proj"));
        fs::set_permissions(
            cfg.join("access_tokens.db"),
            fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth revoke",
            &env,
        ));
        fs::set_permissions(
            cfg.join("access_tokens.db"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert_eq!(
            rc, 1,
            "revoke read-only access_tokens.db must fail step 0: {err}"
        );
        assert!(
            mock.take_requests().is_empty(),
            "revoke step 0 must send 0 /revoke requests"
        );
        assert_no_secrets(&err, &[]);

        // 1d. application-default revoke with unwritable config dir must fail step 0 before /revoke
        let adc = cfg.join("application_default_credentials.json");
        fs::write(
            &adc,
            user_cred_json("c", "csec-secret-val", "1//secret-refresh"),
        )
        .unwrap();
        fs::set_permissions(&adc, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&cfg, fs::Permissions::from_mode(0o500)).unwrap();
        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth application-default revoke --quiet",
            &env,
        ));
        fs::set_permissions(&cfg, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(rc, 1, "adc revoke unwritable dir must fail step 0: {err}");
        assert!(
            mock.take_requests().is_empty(),
            "adc revoke step 0 must send 0 /revoke requests"
        );
        assert!(adc.is_file(), "adc file must remain untouched");
        assert_no_secrets(&err, &[]);
    }

    // --- AC2 & AC3: activate-service-account failures at steps 1, 2, 3, 5, 6 + remediation ---
    {
        let email = "steps-sa@demo-proj.iam.gserviceaccount.com";

        // Step 1: deleting old token cache fails -> exit 1, old credential and config unchanged
        {
            let tmp = TempDir::new("act-step1");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
            seed_sqlite_credential(
                &cfg,
                email,
                &user_cred_json("old-c", "csec-secret-val", "1//secret-refresh"),
            );
            seed_sqlite_access_token(
                &cfg,
                email,
                "ya29.OLD_CACHED_TOK",
                "2030-01-01 00:00:00",
                None,
            );
            sqlite_exec(
                &cfg.join("access_tokens.db"),
                "CREATE TRIGGER fail_del BEFORE DELETE ON access_tokens BEGIN SELECT RAISE(ABORT, 'inj_step1'); END;",
            );
            let (sa_json, _) =
                make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
            let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &format!(
                    "gcloud auth activate-service-account --key-file={}",
                    sa_json.display()
                ),
                &env,
            ));
            assert_eq!(rc, 1, "step 1 failure must exit 1: {err}");
            assert!(
                sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")[0][0]
                    .contains("old-c"),
                "old credential must remain unchanged after step 1 failure"
            );
            assert!(
                fs::read_to_string(cfg.join("configurations/config_default"))
                    .unwrap()
                    .contains("old@example.com"),
                "core/account must remain unchanged after step 1 failure"
            );
            assert_no_secrets(&err, &[]);
        }

        // Step 2: writing credentials.db fails -> exit 1, old credential and legacy unchanged, old token cleared
        {
            let tmp = TempDir::new("act-step2");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
            seed_sqlite_credential(
                &cfg,
                email,
                &user_cred_json("old-c2", "csec-secret-val", "1//secret-refresh"),
            );
            seed_sqlite_access_token(
                &cfg,
                email,
                "ya29.OLD_CACHED_TOK",
                "2030-01-01 00:00:00",
                None,
            );
            sqlite_exec(
                &cfg.join("credentials.db"),
                "CREATE TRIGGER fail_ins BEFORE INSERT ON credentials BEGIN SELECT RAISE(ABORT, 'inj_step2'); END;",
            );
            let (sa_json, _) =
                make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
            let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &format!(
                    "gcloud auth activate-service-account --key-file={}",
                    sa_json.display()
                ),
                &env,
            ));
            assert_eq!(rc, 1, "step 2 failure must exit 1: {err}");
            assert!(
                sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")[0][0]
                    .contains("old-c2"),
                "old credential must remain after step 2 failure"
            );
            assert!(
                sqlite_query(
                    &cfg.join("access_tokens.db"),
                    "SELECT account_id FROM access_tokens"
                )
                .is_empty(),
                "old token cache must already be cleared in step 1"
            );
            assert_no_secrets(&err, &[]);
        }

        // Step 3: legacy dir blocked during /token -> exit 1, NEW cred saved, core/account unchanged, remediation works
        {
            let tmp = TempDir::new("act-step3");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
            let cfg_hook = cfg.clone();
            *hook_slot.lock().unwrap() = Some(Box::new(move |path| {
                if path == "/token" {
                    let _ = fs::write(cfg_hook.join("legacy_credentials"), b"blocked");
                }
            }));
            let (sa_json, _) =
                make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
            let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &format!(
                    "gcloud auth activate-service-account --key-file={}",
                    sa_json.display()
                ),
                &env,
            ));
            assert_eq!(rc, 1, "step 3 failure must exit 1: {err}");
            assert!(
                sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")[0][0]
                    .contains("service_account"),
                "new credential must remain saved in credentials.db after step 3 failure"
            );
            assert!(
                fs::read_to_string(cfg.join("configurations/config_default"))
                    .unwrap()
                    .contains("old@example.com"),
                "core/account must remain unchanged after step 3 failure"
            );
            assert!(
                err.contains(&format!("gcloud config set account {email}")),
                "step 3 must print remediation command: {err}"
            );
            assert_no_secrets(&err, &[]);
            // Execute remediation command -> account becomes active and usable!
            let _ = fs::remove_file(cfg.join("legacy_credentials"));
            let (rc_rem, _, err_rem) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &format!("gcloud config set account {email}"),
                &env,
            ));
            assert_eq!(rc_rem, 0, "remediation failed: {err_rem}");
            let (rc_tok, out_tok, err_tok) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                "gcloud auth print-access-token",
                &env,
            ));
            assert_eq!(
                rc_tok, 0,
                "token after step 3 remediation failed: {err_tok}"
            );
            assert!(out_tok.contains("ya29.NEW_FIXED_ORDER_TOK"));
        }

        // Step 5: configurations dir blocked during /token (non-active named config + --project) ->
        // exit 1, NEW cred + legacy saved, core/account AND core/project BOTH unchanged,
        // remediation prints --configuration and needs 0 /token requests!
        {
            let tmp = TempDir::new("act-step5");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
            fs::write(
                cfg.join("configurations/config_alt"),
                "[core]\naccount = alt@example.com\nproject = alt-proj\n",
            )
            .unwrap();
            let cfgs_dir = cfg.join("configurations");
            let cfgs_hook = cfgs_dir.clone();
            *hook_slot.lock().unwrap() = Some(Box::new(move |path| {
                if path == "/token" {
                    let _ = fs::set_permissions(&cfgs_hook, fs::Permissions::from_mode(0o500));
                }
            }));
            let (sa_json, _) =
                make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
            let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &format!(
                    "gcloud auth activate-service-account --key-file={} --project=new-proj --configuration=alt",
                    sa_json.display()
                ),
                &env,
            ));
            fs::set_permissions(&cfgs_dir, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(rc, 1, "step 5 failure must exit 1: {err}");
            assert!(
                sqlite_query(&cfg.join("credentials.db"), "SELECT value FROM credentials")[0][0]
                    .contains("service_account"),
                "new credential must remain saved after step 5 failure"
            );
            assert!(
                cfg.join("legacy_credentials")
                    .join(email)
                    .join("adc.json")
                    .is_file(),
                "legacy adc.json must remain saved after step 5 failure"
            );
            let alt_ini = fs::read_to_string(cfg.join("configurations/config_alt")).unwrap();
            assert!(
                alt_ini.contains("alt@example.com") && alt_ini.contains("alt-proj"),
                "BOTH core/account and core/project must remain unchanged: {alt_ini}"
            );
            assert!(
                err.contains(&format!(
                    "gcloud config set account {email} --configuration=alt"
                )) && err.contains("gcloud config set project new-proj --configuration=alt"),
                "step 5 must print remediation with --configuration=alt: {err}"
            );
            assert_no_secrets(&err, &[]);
            // Execute remediation without any /token request!
            mock.take_requests();
            let (r1, _, e1) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &format!("gcloud config set account {email} --configuration=alt"),
                &env,
            ));
            let (r2, _, e2) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                "gcloud config set project new-proj --configuration=alt",
                &env,
            ));
            assert_eq!((r1, r2), (0, 0), "remediation failed: {e1} {e2}");
            assert!(
                mock.take_requests().iter().all(|r| r.path != "/token"),
                "step 5 remediation must NOT require a new /token login"
            );
        }

        // Step 6: writing new token cache fails -> exit 0 WITH WARNING, cred + legacy + config ALL saved!
        {
            let tmp = TempDir::new("act-step6");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
            seed_sqlite_access_token(
                &cfg,
                email,
                "ya29.OLD_CACHED_TOK",
                "2030-01-01 00:00:00",
                None,
            );
            sqlite_exec(
                &cfg.join("access_tokens.db"),
                "CREATE TRIGGER fail_tok_ins BEFORE INSERT ON access_tokens BEGIN SELECT RAISE(ABORT, 'inj_step6'); END;",
            );
            let (sa_json, _) =
                make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
            let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &format!(
                    "gcloud auth activate-service-account --key-file={}",
                    sa_json.display()
                ),
                &env,
            ));
            assert_eq!(rc, 0, "step 6 cache write failure MUST exit 0: {err}");
            assert!(
                err.to_ascii_lowercase().contains("warning"),
                "step 6 must emit a warning: {err}"
            );
            assert!(
                fs::read_to_string(cfg.join("configurations/config_default"))
                    .unwrap()
                    .contains(email),
                "core/account must be updated even when step 6 fails"
            );
            assert_no_secrets(&err, &[]);
        }
    }

    // --- AC5: revoke steps 1, 2, 4 + --all stops on 2nd account ---
    {
        // Step 1: Google /revoke returns 500 -> exit 1, local cred/cache/config unchanged
        {
            let tmp = TempDir::new("rev-step1");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            let email = "rev1@example.com";
            write_active_config(&cfg, Some(email), Some("demo-proj"));
            seed_sqlite_credential(
                &cfg,
                email,
                &user_cred_json("c", "csec-secret-val", "1//secret-refresh"),
            );
            seed_sqlite_access_token(
                &cfg,
                email,
                "ya29.OLD_CACHED_TOK",
                "2030-01-01 00:00:00",
                None,
            );
            *revoke_status.lock().unwrap() = 500;
            let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                "gcloud auth revoke",
                &env,
            ));
            *revoke_status.lock().unwrap() = 200;
            assert_eq!(rc, 1, "revoke step 1 failure must exit 1: {err}");
            assert_eq!(
                sqlite_query(
                    &cfg.join("credentials.db"),
                    "SELECT account_id FROM credentials"
                )
                .len(),
                1
            );
            assert_eq!(
                sqlite_query(
                    &cfg.join("access_tokens.db"),
                    "SELECT account_id FROM access_tokens"
                )
                .len(),
                1
            );
            assert!(
                fs::read_to_string(cfg.join("configurations/config_default"))
                    .unwrap()
                    .contains(email)
            );
            assert_no_secrets(&err, &[]);
        }

        // Step 2: access_tokens.db DELETE fails -> exit 1, cred & config unchanged, Google revoked noted
        {
            let tmp = TempDir::new("rev-step2");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            let email = "rev2@example.com";
            write_active_config(&cfg, Some(email), Some("demo-proj"));
            seed_sqlite_credential(
                &cfg,
                email,
                &user_cred_json("c", "csec-secret-val", "1//secret-refresh"),
            );
            seed_sqlite_access_token(
                &cfg,
                email,
                "ya29.OLD_CACHED_TOK",
                "2030-01-01 00:00:00",
                None,
            );
            sqlite_exec(
                &cfg.join("access_tokens.db"),
                "CREATE TRIGGER fail_rev_del BEFORE DELETE ON access_tokens BEGIN SELECT RAISE(ABORT, 'inj_rev_step2'); END;",
            );
            let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                "gcloud auth revoke",
                &env,
            ));
            assert_eq!(rc, 1, "revoke step 2 failure must exit 1: {err}");
            assert_eq!(
                sqlite_query(
                    &cfg.join("credentials.db"),
                    "SELECT account_id FROM credentials"
                )
                .len(),
                1
            );
            assert!(
                fs::read_to_string(cfg.join("configurations/config_default"))
                    .unwrap()
                    .contains(email)
            );
            assert!(err
                .to_ascii_lowercase()
                .contains("already revoked at google"));
            assert_no_secrets(&err, &[]);
        }

        // Step 4: legacy dir made 0o500 during /revoke -> exit 1, DB rows removed, leftover path listed
        {
            let tmp = TempDir::new("rev-step4");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            let email = "rev4@example.com";
            write_active_config(&cfg, Some(email), Some("demo-proj"));
            seed_sqlite_credential(
                &cfg,
                email,
                &user_cred_json("c", "csec-secret-val", "1//secret-refresh"),
            );
            let leg = cfg.join("legacy_credentials").join(email);
            fs::create_dir_all(&leg).unwrap();
            fs::write(leg.join("adc.json"), b"{}").unwrap();
            let leg_hook = leg.clone();
            *hook_slot.lock().unwrap() = Some(Box::new(move |path| {
                if path == "/revoke" {
                    let _ = fs::set_permissions(&leg_hook, fs::Permissions::from_mode(0o500));
                }
            }));
            let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                "gcloud auth revoke",
                &env,
            ));
            fs::set_permissions(&leg, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(rc, 1, "revoke step 4 failure must exit 1: {err}");
            assert!(sqlite_query(
                &cfg.join("credentials.db"),
                "SELECT account_id FROM credentials"
            )
            .is_empty());
            assert!(
                err.contains("adc.json"),
                "must list leftover legacy path: {err}"
            );
            assert!(err
                .to_ascii_lowercase()
                .contains("already revoked at google"));
            assert_no_secrets(&err, &[]);
        }
    }

    // --- AC5: revoke --all stops on 2nd account and lists completed & remaining ---
    {
        let tmp = TempDir::new("revoke-all-stop");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        write_active_config(&cfg, Some("b@example.com"), Some("demo-proj"));
        seed_sqlite_credential(
            &cfg,
            "a@example.com",
            &user_cred_json("c", "csec-secret-val", "1//secret-refresh"),
        );
        seed_sqlite_credential(
            &cfg,
            "b@example.com",
            &user_cred_json("c", "csec-secret-val", "1//secret-refresh"),
        );
        sqlite_exec(
            &cfg.join("credentials.db"),
            "CREATE TRIGGER stop_b BEFORE DELETE ON credentials WHEN OLD.account_id = 'b@example.com' BEGIN SELECT RAISE(ABORT, 'inj_rev_b'); END;",
        );
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth revoke --all",
            &env,
        ));
        assert_eq!(
            rc, 1,
            "revoke --all must exit 1 on 2nd account failure: {err}"
        );
        assert!(
            err.contains("a@example.com") && err.contains("b@example.com"),
            "must list completed and unprocessed accounts: {err}"
        );
        assert!(
            err.to_ascii_lowercase()
                .contains("already revoked at google"),
            "must state Google revocation status for b@example.com: {err}"
        );
        assert_no_secrets(&err, &[]);
    }

    // --- AC9 (restored from 244ff21): CLOUDSDK_CONFIG is a regular file (ENOTDIR) ---
    {
        let tmp = TempDir::new("uninspectable-paths");
        let home = tmp.path().join("home");
        let cfg = home.join("not-a-dir");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        fs::write(&cfg, b"block").unwrap();
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];

        let (rc_list, _, err_list) =
            out_tuple(&rush_gcloud(&home, &cfg, &daemon, "gcloud auth list", &env));
        assert_eq!(rc_list, 1, "auth list on ENOTDIR must exit 1: {err_list}");
        assert!(
            !err_list.contains("No credentialed accounts"),
            "must not claim no accounts when store cannot be inspected: {err_list}"
        );
        assert!(
            err_list.contains("credentials.db"),
            "must name path: {err_list}"
        );

        let (rc_adc, _, err_adc) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth application-default revoke --quiet",
            &env,
        ));
        assert_eq!(rc_adc, 1, "adc revoke on ENOTDIR must exit 1: {err_adc}");
        assert!(
            !err_adc.contains("have not been set up"),
            "must not claim ADC not set up when path cannot be inspected: {err_adc}"
        );
        assert!(
            err_adc.contains("application_default_credentials.json"),
            "must name ADC path: {err_adc}"
        );
    }

    // --- AC9 (ELOOP): uninspectable store paths report error (exit 1) naming path, NOT missing ---
    {
        let tmp = TempDir::new("uninspectable-paths-eloop");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        write_active_config(&cfg, Some("u@example.com"), Some("demo-proj"));
        // Symlink self-loop triggers ELOOP on fs::metadata (non-NotFound error).
        let cred_loop = cfg.join("credentials.db");
        std::os::unix::fs::symlink(&cred_loop, &cred_loop).unwrap();
        let adc_loop = cfg.join("application_default_credentials.json");
        std::os::unix::fs::symlink(&adc_loop, &adc_loop).unwrap();
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];

        let (rc_list, _, err_list) =
            out_tuple(&rush_gcloud(&home, &cfg, &daemon, "gcloud auth list", &env));
        assert_eq!(rc_list, 1, "auth list on ELOOP must exit 1: {err_list}");
        assert!(
            !err_list.contains("No credentialed accounts"),
            "must not claim no accounts when store cannot be inspected: {err_list}"
        );
        assert!(
            err_list.contains("credentials.db"),
            "must name credentials.db path: {err_list}"
        );

        let (rc_rev, _, err_rev) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth revoke",
            &env,
        ));
        assert_eq!(rc_rev, 1, "auth revoke on ELOOP must exit 1: {err_rev}");
        assert!(
            err_rev.contains("credentials.db"),
            "revoke must name credentials.db path: {err_rev}"
        );

        let (rc_adc, _, err_adc) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth application-default revoke --quiet",
            &env,
        ));
        assert_eq!(rc_adc, 1, "adc revoke on ELOOP must exit 1: {err_adc}");
        assert!(
            !err_adc.contains("have not been set up"),
            "must not claim ADC not set up when path cannot be inspected: {err_adc}"
        );
        assert!(
            err_adc.contains("application_default_credentials.json"),
            "must name ADC path: {err_adc}"
        );
    }

    // --- AC8: valid cached token works while another process holds .rush_token_refresh.lock ---
    {
        let tmp = TempDir::new("lock-held-cached");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "cached@example.com";
        write_active_config(&cfg, Some(email), Some("demo-proj"));
        seed_sqlite_credential(
            &cfg,
            email,
            &user_cred_json("c", "csec-secret-val", "1//secret-refresh"),
        );
        seed_sqlite_access_token(
            &cfg,
            email,
            "ya29.VALID_LOCK_FREE",
            "2030-01-01 00:00:00",
            None,
        );

        let lock_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(cfg.join(".rush_token_refresh.lock"))
            .unwrap();
        use std::os::fd::AsRawFd;
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX) },
            0
        );

        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let (rc, out, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth print-access-token",
            &env,
        ));
        assert_eq!(
            rc, 0,
            "valid cached token must succeed while lock is held: {err}"
        );
        assert_eq!(out.trim(), "ya29.VALID_LOCK_FREE");
        drop(lock_file);
    }

    // --- AC6: two concurrent activate-service-account on same account, different configs ---
    {
        let tmp = TempDir::new("conc-activate");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
        fs::write(
            cfg.join("configurations/config_a"),
            "[core]\naccount = a@example.com\n",
        )
        .unwrap();
        fs::write(
            cfg.join("configurations/config_b"),
            "[core]\naccount = b@example.com\n",
        )
        .unwrap();
        let email = "shared-sa@demo-proj.iam.gserviceaccount.com";
        let (sa_a, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let mut key_b = fs::read_to_string(&sa_a)
            .unwrap()
            .replace("fake-key-id-001", "fake-key-id-002");
        let sa_b = tmp.path().join("shared-sa-b.json");
        fs::write(&sa_b, &mut key_b).unwrap();

        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let h1 = {
            let (h, c, d, s) = (home.clone(), cfg.clone(), daemon.clone(), sa_a.clone());
            let base = mock.base.clone();
            thread::spawn(move || {
                out_tuple(&rush_gcloud(
                    &h,
                    &c,
                    &d,
                    &format!(
                        "gcloud auth activate-service-account --key-file={} --configuration=a",
                        s.display()
                    ),
                    &[("RUSH_GCLOUD_OAUTH_BASE", base.as_str())],
                ))
            })
        };
        let h2 = {
            let (h, c, d, s) = (home.clone(), cfg.clone(), daemon.clone(), sa_b.clone());
            let base = mock.base.clone();
            thread::spawn(move || {
                out_tuple(&rush_gcloud(
                    &h,
                    &c,
                    &d,
                    &format!(
                        "gcloud auth activate-service-account --key-file={} --configuration=b",
                        s.display()
                    ),
                    &[("RUSH_GCLOUD_OAUTH_BASE", base.as_str())],
                ))
            })
        };
        let (r1, _, e1) = h1.join().unwrap();
        let (r2, _, e2) = h2.join().unwrap();
        assert_eq!(r1, 0, "config a activate failed: {e1}");
        assert_eq!(r2, 0, "config b activate failed: {e2}");
        assert_ac6_store_consistency(&cfg, email, &["fake-key-id-001", "fake-key-id-002"]);
        let _ = env;
    }

    // --- AC4: updating existing account with old credential & old token uses ONLY new token ---
    {
        let tmp = TempDir::new("ac4-update-new-tok");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "upd-sa@demo-proj.iam.gserviceaccount.com";
        write_active_config(&cfg, Some(email), Some("demo-proj"));
        seed_sqlite_credential(
            &cfg,
            email,
            &user_cred_json("old-cid", "csec-secret-val", "1//secret-refresh"),
        );
        seed_sqlite_access_token(
            &cfg,
            email,
            "ya29.OLD_CACHED_TOK",
            "2030-01-01 00:00:00",
            None,
        );
        *token_val.lock().unwrap() = "ya29.NEW_FIXED_ORDER_TOK".into();
        let (sa_json, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            &format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
            &env,
        ));
        assert_eq!(rc, 0, "update activate failed: {err}");
        let (rt, ot, et) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth print-access-token",
            &env,
        ));
        assert_eq!(rt, 0, "print-access-token failed: {et}");
        assert_eq!(ot.trim(), "ya29.NEW_FIXED_ORDER_TOK");
    }
}

#[test]
fn round5_step0_remediation_revoke_and_concurrency() {
    use std::sync::Barrier;

    let hook_slot: MockHook = Arc::new(Mutex::new(None));
    let hook_bg = Arc::clone(&hook_slot);
    let token_val: Arc<Mutex<String>> = Arc::new(Mutex::new("ya29.R5_NEW_TOK".into()));
    let tok_bg = Arc::clone(&token_val);
    let Some(mock) = MockServer::start(move |req| {
        if let Some(cb) = hook_bg.lock().unwrap().take() {
            cb(req.path.as_str());
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/token") => {
                let t = tok_bg.lock().unwrap().clone();
                (
                    200,
                    format!(
                        r#"{{"access_token":"{t}","expires_in":3600,"token_type":"Bearer","id_token":"fake.empty.idtok"}}"#
                    ),
                )
            }
            ("POST", "/revoke") => (200, "{}".into()),
            ("GET", p)
                if p.starts_with("/v1/projects/") && p.ends_with("/locations/-/clusters") =>
            {
                (
                    200,
                    format!(
                        r#"{{"clusters":[{{"name":"seen-path-{p}","zone":"us-central1-a"}}]}}"#
                    ),
                )
            }
            ("GET", p) if p.starts_with("/v1/projects") => {
                let auth = req
                    .headers
                    .get("authorization")
                    .cloned()
                    .unwrap_or_default();
                let tok = auth.strip_prefix("Bearer ").unwrap_or(&auth);
                (
                    200,
                    format!(
                        r#"{{"projects":[{{"projectId":"seen-{tok}","name":"Demo","lifecycleState":"ACTIVE"}}]}}"#
                    ),
                )
            }
            _ => (404, "{}".into()),
        }
    }) else {
        return;
    };

    let assert_no_secrets = |text: &str| {
        for s in [
            "ya29.R5_NEW_TOK",
            "ya29.R5_OLD_TOK",
            "ya29.R5_LOCKED_TOK",
            "1//r5-secret-refresh",
            "r5-csec-secret-val",
            "PRIVATE KEY",
        ] {
            assert!(!text.contains(s), "secret leaked in message: {text}");
        }
    };

    // --- 1b. Unreadable / malformed config dir or config files exit 1 (never 3) ---
    {
        let tmp = TempDir::new("r5-config-errors");
        let home = tmp.path().join("home");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        let email = "r5-cfg@demo-proj.iam.gserviceaccount.com";
        let (sa_json, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];

        // Case i: CLOUDSDK_CONFIG is a regular file (ENOTDIR) -> revoke & activate also exit 1
        let cfg_file = home.join("cfg-is-file");
        fs::write(&cfg_file, b"block").unwrap();
        mock.take_requests();
        for cmd in [
            "gcloud auth revoke".to_string(),
            format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
        ] {
            let (rc, _, err) = out_tuple(&rush_gcloud(&home, &cfg_file, &daemon, &cmd, &env));
            assert_eq!(rc, 1, "ENOTDIR for `{cmd}` must exit 1 (not 3): {err}");
            assert!(
                err.contains("cfg-is-file"),
                "must name blocking path for `{cmd}`: {err}"
            );
            assert_no_secrets(&err);
        }
        assert!(
            mock.take_requests().is_empty(),
            "ENOTDIR cases must send 0 requests"
        );

        // Case ii: active_config is a directory -> all 4 commands exit 1 naming active_config
        let cfg_ac = home.join("cfg-bad-active");
        fs::create_dir_all(cfg_ac.join("active_config")).unwrap();
        mock.take_requests();
        for cmd in [
            "gcloud auth list".to_string(),
            "gcloud auth revoke".to_string(),
            "gcloud auth application-default revoke --quiet".to_string(),
            format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
        ] {
            let (rc, _, err) = out_tuple(&rush_gcloud(&home, &cfg_ac, &daemon, &cmd, &env));
            assert_eq!(
                rc, 1,
                "unreadable active_config for `{cmd}` must exit 1 (not 3): {err}"
            );
            assert!(
                err.contains("active_config"),
                "must name active_config path for `{cmd}`: {err}"
            );
            assert_no_secrets(&err);
        }
        assert!(
            mock.take_requests().is_empty(),
            "unreadable active_config cases must send 0 requests"
        );

        // Case iii: config_default is malformed INI -> all 4 commands exit 1 naming config_default
        let cfg_ini = home.join("cfg-bad-ini");
        fs::create_dir_all(cfg_ini.join("configurations")).unwrap();
        fs::write(cfg_ini.join("active_config"), "default").unwrap();
        fs::write(
            cfg_ini.join("configurations/config_default"),
            "[core\nbroken ini\n",
        )
        .unwrap();
        mock.take_requests();
        for cmd in [
            "gcloud auth list".to_string(),
            "gcloud auth revoke".to_string(),
            "gcloud auth application-default revoke --quiet".to_string(),
            format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
        ] {
            let (rc, _, err) = out_tuple(&rush_gcloud(&home, &cfg_ini, &daemon, &cmd, &env));
            assert_eq!(
                rc, 1,
                "malformed config_default for `{cmd}` must exit 1 (not 3): {err}"
            );
            assert!(
                err.contains("config_default"),
                "must name config_default path for `{cmd}`: {err}"
            );
            assert_no_secrets(&err);
        }
        assert!(
            mock.take_requests().is_empty(),
            "malformed config_default cases must send 0 requests"
        );

        // Case iv: uninspectable legacy_credentials (ELOOP) on revoke exits 1 naming path
        let cfg_leg = home.join("cfg-leg-eloop");
        fs::create_dir_all(&cfg_leg).unwrap();
        write_active_config(&cfg_leg, Some("u@example.com"), Some("demo-proj"));
        seed_sqlite_credential(
            &cfg_leg,
            "u@example.com",
            &user_cred_json("c", "r5-csec-secret-val", "1//r5-secret-refresh"),
        );
        let leg_loop = cfg_leg.join("legacy_credentials");
        std::os::unix::fs::symlink(&leg_loop, &leg_loop).unwrap();
        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg_leg,
            &daemon,
            "gcloud auth revoke",
            &env,
        ));
        assert_eq!(
            rc, 1,
            "revoke on legacy_credentials ELOOP must exit 1: {err}"
        );
        assert!(
            mock.take_requests().is_empty(),
            "revoke step 0 must not contact /revoke on legacy ELOOP"
        );
        assert!(
            err.contains("legacy_credentials"),
            "must name legacy_credentials path: {err}"
        );
        assert_no_secrets(&err);

        // Case v: explicit empty `project =` in config (default and trial) vs unset project
        for cfg_name in ["default", "trial"] {
            let cfg_empty = home.join(format!("cfg-empty-proj-{cfg_name}"));
            fs::create_dir_all(cfg_empty.join("configurations")).unwrap();
            fs::write(cfg_empty.join("active_config"), cfg_name).unwrap();
            let ini_path = cfg_empty
                .join("configurations")
                .join(format!("config_{cfg_name}"));
            fs::write(&ini_path, "[core]\naccount = u@example.com\nproject =\n").unwrap();
            seed_sqlite_credential(
                &cfg_empty,
                "u@example.com",
                &user_cred_json("c", "r5-csec-secret-val", "1//r5-secret-refresh"),
            );
            seed_sqlite_access_token(
                &cfg_empty,
                "u@example.com",
                "ya29.R5_EMPTY_PROJ_TOK",
                "2030-01-01 00:00:00",
                Some("fake.empty.idtok"),
            );
            let adc = cfg_empty.join("application_default_credentials.json");
            fs::write(
                &adc,
                user_cred_json("c", "r5-csec-secret-val", "1//r5-secret-refresh"),
            )
            .unwrap();
            fs::set_permissions(&adc, fs::Permissions::from_mode(0o600)).unwrap();

            // Write (revoke) commands must still exit 1, name config file, send 0 requests, leave files intact.
            mock.take_requests();
            for cmd in [
                "gcloud auth revoke",
                "gcloud auth revoke --all",
                "gcloud auth application-default revoke --quiet",
            ] {
                let (rc, _, err) = out_tuple(&rush_gcloud(&home, &cfg_empty, &daemon, cmd, &env));
                assert_eq!(
                    rc, 1,
                    "empty project= in {cfg_name} for `{cmd}` must exit 1 (not 3): {err}"
                );
                assert!(
                    err.to_ascii_lowercase().contains("project")
                        && err.to_ascii_lowercase().contains("empty"),
                    "empty project= error for `{cmd}` must explain empty project: {err}"
                );
                assert!(
                    err.contains(&format!("config_{cfg_name}")),
                    "empty project= error for `{cmd}` must name config_{cfg_name}: {err}"
                );
                assert_no_secrets(&err);
            }
            assert!(
                mock.take_requests().is_empty(),
                "empty project= in {cfg_name} must send 0 requests on revoke commands"
            );
            assert_eq!(
                sqlite_query(
                    &cfg_empty.join("credentials.db"),
                    "SELECT account_id FROM credentials"
                )
                .len(),
                1,
                "credentials.db must remain untouched on empty project= in {cfg_name}"
            );
            assert!(
                adc.is_file(),
                "ADC must remain untouched on empty project= in {cfg_name}"
            );

            // Read-only auth & config commands do NOT use core/project and must exit 0 (matching SDK 594.0.1).
            for (cmd, expected) in [
                ("gcloud auth list", "u@example.com"),
                ("gcloud auth list --format=json", "u@example.com"),
                ("gcloud auth print-access-token", "ya29.R5_EMPTY_PROJ_TOK"),
                (
                    "gcloud auth print-access-token --format='value(token)'",
                    "ya29.R5_EMPTY_PROJ_TOK",
                ),
                ("gcloud auth print-identity-token", "fake.empty.idtok"),
                (
                    "gcloud auth application-default print-access-token",
                    "ya29.R5_NEW_TOK",
                ),
                ("gcloud config get-value account", "u@example.com"),
                ("gcloud config configurations list", cfg_name),
            ] {
                let (rc, out, err) = out_tuple(&rush_gcloud(&home, &cfg_empty, &daemon, cmd, &env));
                assert_eq!(
                    rc, 0,
                    "empty project= in {cfg_name} for read-only `{cmd}` must exit 0: {err}"
                );
                assert!(
                    out.contains(expected),
                    "read-only `{cmd}` output must contain `{expected}`: out={out:?} err={err:?}"
                );
            }

            // `config list` parity with SDK 594.0.1 when `project =` is explicitly empty:
            // default INI / `account` / `--quiet` print content including empty `project =` then exit 1;
            // single `project` query (INI/JSON) exits 1 with empty stdout;
            // full JSON/YAML exit 0 and preserve empty string.
            for cmd in [
                "gcloud config list",
                "gcloud config list account",
                "gcloud config list --quiet",
            ] {
                let (rc, out, err) = out_tuple(&rush_gcloud(&home, &cfg_empty, &daemon, cmd, &env));
                assert_eq!(
                    rc, 1,
                    "empty project= in {cfg_name} for `{cmd}` must exit 1: out={out:?} err={err:?}"
                );
                if cmd != "gcloud config list account" {
                    assert!(
                        out.contains("project ="),
                        "`{cmd}` must print empty project line before exiting 1: out={out:?}"
                    );
                } else {
                    assert!(out.contains("u@example.com"), "`{cmd}`: out={out:?}");
                }
                assert!(
                    err.to_ascii_lowercase().contains("empty"),
                    "`{cmd}` stderr must explain empty project: err={err:?}"
                );
            }
            for cmd in [
                "gcloud config list project",
                "gcloud config list project --format=json",
            ] {
                let (rc, out, err) = out_tuple(&rush_gcloud(&home, &cfg_empty, &daemon, cmd, &env));
                assert_eq!(
                    rc, 1,
                    "empty project= in {cfg_name} for `{cmd}` must exit 1: out={out:?} err={err:?}"
                );
                assert!(
                    out.trim().is_empty(),
                    "`{cmd}` must not print (unset) or null: out={out:?}"
                );
                assert!(
                    err.to_ascii_lowercase().contains("empty"),
                    "`{cmd}` stderr must explain empty project: err={err:?}"
                );
            }
            let (rj, oj, ej) = out_tuple(&rush_gcloud(
                &home,
                &cfg_empty,
                &daemon,
                "gcloud config list --format=json",
                &env,
            ));
            assert_eq!(rj, 0, "config list --format=json must exit 0: {ej}");
            assert!(
                oj.contains(r#""project": """#) && oj.contains("u@example.com"),
                "config list --format=json must preserve empty project string: {oj}"
            );
            let (ry, oy, ey) = out_tuple(&rush_gcloud(
                &home,
                &cfg_empty,
                &daemon,
                "gcloud config list --format=yaml",
                &env,
            ));
            assert_eq!(ry, 0, "config list --format=yaml must exit 0: {ey}");
            assert!(
                oy.contains("project: ''") && oy.contains("u@example.com"),
                "config list --format=yaml must preserve empty project string: {oy}"
            );
            if cfg_name == "trial" {
                seed_sqlite_access_token(
                    &cfg_empty,
                    "u@example.com",
                    "ya29.R5_EMPTY_PROJ_TOK",
                    "2030-01-01 00:00:00",
                    Some("fake.empty.idtok"),
                );
                fs::write(cfg_empty.join("active_config"), "default").unwrap();
                fs::write(
                    cfg_empty.join("configurations/config_default"),
                    "[core]\naccount = def@example.com\nproject = def-proj\n",
                )
                .unwrap();
                for (cmd, expected) in [
                    (
                        "gcloud auth list --configuration=trial",
                        "u@example.com",
                    ),
                    (
                        "gcloud auth print-access-token --configuration=trial",
                        "ya29.R5_EMPTY_PROJ_TOK",
                    ),
                    (
                        "gcloud auth print-access-token --format='value(token)' --configuration=trial",
                        "ya29.R5_EMPTY_PROJ_TOK",
                    ),
                ] {
                    let (rc, out, err) =
                        out_tuple(&rush_gcloud(&home, &cfg_empty, &daemon, cmd, &env));
                    assert_eq!(rc, 0, "`{cmd}` must exit 0: {err}");
                    assert!(out.contains(expected), "`{cmd}`: out={out:?}");
                }
                fs::write(cfg_empty.join("active_config"), "trial").unwrap();
            }

            // Contrast: UNSET project (key omitted) must succeed normally.
            fs::write(&ini_path, "[core]\naccount = u@example.com\n").unwrap();
            let (rc_cfg, out_cfg, err_cfg) = out_tuple(&rush_gcloud(
                &home,
                &cfg_empty,
                &daemon,
                "gcloud config list",
                &env,
            ));
            assert_eq!(
                rc_cfg, 0,
                "unset project config list must succeed: {err_cfg}"
            );
            assert!(
                !out_cfg.contains("project ="),
                "unset project config list must not emit empty project line: {out_cfg}"
            );
            let (rc_list, _, err_list) = out_tuple(&rush_gcloud(
                &home,
                &cfg_empty,
                &daemon,
                "gcloud auth list",
                &env,
            ));
            assert_eq!(
                rc_list, 0,
                "unset project auth list must succeed: {err_list}"
            );
            let (rc_rev, _, err_rev) = out_tuple(&rush_gcloud(
                &home,
                &cfg_empty,
                &daemon,
                "gcloud auth revoke",
                &env,
            ));
            assert_eq!(
                rc_rev, 0,
                "unset project auth revoke must succeed: {err_rev}"
            );
            let (rc_adc, _, err_adc) = out_tuple(&rush_gcloud(
                &home,
                &cfg_empty,
                &daemon,
                "gcloud auth application-default revoke --quiet",
                &env,
            ));
            assert_eq!(
                rc_adc, 0,
                "unset project adc revoke must succeed: {err_adc}"
            );
        }
    }

    // --- 1c. activate validates EFFECTIVE core/project (existing invalid project stops at step 0) ---
    {
        let tmp = TempDir::new("r5-effective-project");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        write_active_config(&cfg, Some("old@example.com"), Some("INVALID_PROJ!"));
        let email = "r5-proj@demo-proj.iam.gserviceaccount.com";
        let (sa_json, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];

        mock.take_requests();
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            &format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
            &env,
        ));
        assert_eq!(
            rc, 1,
            "invalid stored core/project without --project must fail step 0: {err}"
        );
        assert!(
            mock.take_requests().is_empty(),
            "must send 0 /token requests when stored core/project is invalid"
        );
        assert!(
            !cfg.join("credentials.db").exists(),
            "credentials.db must not be created on step 0 failure"
        );
        assert_no_secrets(&err);

        // Passing a valid --project overrides the invalid stored project and succeeds.
        let (rc_ok, _, err_ok) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            &format!(
                "gcloud auth activate-service-account --key-file={} --project=valid-proj",
                sa_json.display()
            ),
            &env,
        ));
        assert_eq!(
            rc_ok, 0,
            "valid --project override should succeed: {err_ok}"
        );
    }

    // --- 2. Remediation commands preserve --configuration for CLOUDSDK_ACTIVE_CONFIG_NAME and revoke ---
    {
        let email = "r5-rem@demo-proj.iam.gserviceaccount.com";

        // 2a. CLOUDSDK_ACTIVE_CONFIG_NAME=trial activate step 3
        {
            let tmp = TempDir::new("r5-rem-act-step3");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            write_active_config(&cfg, Some("default@example.com"), Some("default-proj"));
            fs::write(
                cfg.join("configurations/config_trial"),
                "[core]\naccount = trial-old@example.com\nproject = trial-proj\n",
            )
            .unwrap();
            let cfg_hook = cfg.clone();
            *hook_slot.lock().unwrap() = Some(Box::new(move |path| {
                if path == "/token" {
                    let _ = fs::write(cfg_hook.join("legacy_credentials"), b"blocked");
                }
            }));
            let (sa_json, _) =
                make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
            let env_trial = [
                ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
                ("CLOUDSDK_ACTIVE_CONFIG_NAME", "trial"),
            ];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &format!(
                    "gcloud auth activate-service-account --key-file={}",
                    sa_json.display()
                ),
                &env_trial,
            ));
            assert_eq!(rc, 1, "activate step 3 must exit 1: {err}");
            let expected_cmd = format!("gcloud config set account {email} --configuration=trial");
            assert!(
                err.contains(&expected_cmd),
                "step 3 remediation must include --configuration=trial: {err}"
            );
            let _ = fs::remove_file(cfg.join("legacy_credentials"));
            let env_clean = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rr, _, er) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &expected_cmd,
                &env_clean,
            ));
            assert_eq!(rr, 0, "printed remediation failed: {er}");
            assert!(fs::read_to_string(cfg.join("configurations/config_trial"))
                .unwrap()
                .contains(email));
            assert!(
                fs::read_to_string(cfg.join("configurations/config_default"))
                    .unwrap()
                    .contains("default@example.com")
            );
        }

        // 2b. CLOUDSDK_ACTIVE_CONFIG_NAME=trial activate step 5 (with --project)
        {
            let tmp = TempDir::new("r5-rem-act-step5");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            write_active_config(&cfg, Some("default@example.com"), Some("default-proj"));
            fs::write(
                cfg.join("configurations/config_trial"),
                "[core]\naccount = trial-old@example.com\nproject = trial-proj\n",
            )
            .unwrap();
            let cfgs_dir = cfg.join("configurations");
            let cfgs_hook = cfgs_dir.clone();
            *hook_slot.lock().unwrap() = Some(Box::new(move |path| {
                if path == "/token" {
                    let _ = fs::set_permissions(&cfgs_hook, fs::Permissions::from_mode(0o500));
                }
            }));
            let (sa_json, _) =
                make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
            let env_trial = [
                ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
                ("CLOUDSDK_ACTIVE_CONFIG_NAME", "trial"),
            ];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                &format!(
                    "gcloud auth activate-service-account --key-file={} --project=new-trial-proj",
                    sa_json.display()
                ),
                &env_trial,
            ));
            fs::set_permissions(&cfgs_dir, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(rc, 1, "activate step 5 must exit 1: {err}");
            let cmd_acct = format!("gcloud config set account {email} --configuration=trial");
            let cmd_proj = "gcloud config set project new-trial-proj --configuration=trial";
            assert!(
                err.contains(&cmd_acct) && err.contains(cmd_proj),
                "step 5 remediation must include --configuration=trial on both commands: {err}"
            );
            mock.take_requests();
            let env_clean = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (r1, _, e1) = out_tuple(&rush_gcloud(&home, &cfg, &daemon, &cmd_acct, &env_clean));
            let (r2, _, e2) = out_tuple(&rush_gcloud(&home, &cfg, &daemon, cmd_proj, &env_clean));
            assert_eq!((r1, r2), (0, 0), "step 5 remediation failed: {e1} {e2}");
            assert!(mock.take_requests().iter().all(|r| r.path != "/token"));
            let trial_ini = fs::read_to_string(cfg.join("configurations/config_trial")).unwrap();
            assert!(trial_ini.contains(email) && trial_ini.contains("new-trial-proj"));
            let def_ini = fs::read_to_string(cfg.join("configurations/config_default")).unwrap();
            assert!(def_ini.contains("default@example.com") && def_ini.contains("default-proj"));
        }

        // 2c. --configuration=trial revoke step 5
        {
            let tmp = TempDir::new("r5-rem-rev-step5");
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            write_active_config(&cfg, Some("default@example.com"), Some("default-proj"));
            fs::write(
                cfg.join("configurations/config_trial"),
                "[core]\naccount = trial-user@example.com\nproject = trial-proj\n",
            )
            .unwrap();
            seed_sqlite_credential(
                &cfg,
                "trial-user@example.com",
                &user_cred_json("c", "r5-csec-secret-val", "1//r5-secret-refresh"),
            );
            let cfgs_dir = cfg.join("configurations");
            let cfgs_hook = cfgs_dir.clone();
            *hook_slot.lock().unwrap() = Some(Box::new(move |path| {
                if path == "/revoke" {
                    let _ = fs::set_permissions(&cfgs_hook, fs::Permissions::from_mode(0o500));
                }
            }));
            let env_clean = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) = out_tuple(&rush_gcloud(
                &home,
                &cfg,
                &daemon,
                "gcloud auth revoke --configuration=trial",
                &env_clean,
            ));
            fs::set_permissions(&cfgs_dir, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(rc, 1, "revoke step 5 must exit 1: {err}");
            let expected_cmd = "gcloud config unset account --configuration=trial";
            assert!(
                err.contains(expected_cmd),
                "revoke step 5 must print --configuration=trial: {err}"
            );
            let (rr, _, er) =
                out_tuple(&rush_gcloud(&home, &cfg, &daemon, expected_cmd, &env_clean));
            assert_eq!(rr, 0, "revoke remediation failed: {er}");
            let trial_ini = fs::read_to_string(cfg.join("configurations/config_trial")).unwrap();
            assert!(!trial_ini.contains("trial-user@example.com"));
            let def_ini = fs::read_to_string(cfg.join("configurations/config_default")).unwrap();
            assert!(def_ini.contains("default@example.com"));
        }
    }

    // --- 3a. Service account revoke step 2 and step 3 explicitly state NO Google revocation ---
    {
        for (label, db_name, trigger_sql) in [
            (
                "sa-rev-step2",
                "access_tokens.db",
                "CREATE TRIGGER fail_sa_tok BEFORE DELETE ON access_tokens BEGIN SELECT RAISE(ABORT, 'inj_sa2'); END;",
            ),
            (
                "sa-rev-step3",
                "credentials.db",
                "CREATE TRIGGER fail_sa_cred BEFORE DELETE ON credentials BEGIN SELECT RAISE(ABORT, 'inj_sa3'); END;",
            ),
        ] {
            let tmp = TempDir::new(label);
            let home = tmp.path().join("home");
            let cfg = home.join(".config/gcloud");
            let daemon = tmp.path().join("daemon");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&daemon).unwrap();
            let sa = "r5-sa@demo-proj.iam.gserviceaccount.com";
            write_active_config(&cfg, Some(sa), Some("demo-proj"));
            let (sa_json, _) =
                make_service_account_key(tmp.path(), sa, "https://oauth2.googleapis.com/token");
            let key_body = fs::read_to_string(&sa_json).unwrap();
            seed_sqlite_credential(&cfg, sa, &key_body);
            seed_sqlite_access_token(
                &cfg,
                sa,
                "ya29.R5_OLD_TOK",
                "2030-01-01 00:00:00",
                None,
            );
            sqlite_exec(&cfg.join(db_name), trigger_sql);
            mock.take_requests();
            let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
            let (rc, _, err) =
                out_tuple(&rush_gcloud(&home, &cfg, &daemon, "gcloud auth revoke", &env));
            assert_eq!(rc, 1, "{label} must exit 1: {err}");
            assert!(
                mock.take_requests().is_empty(),
                "{label} must send 0 /revoke requests for service account"
            );
            let lower = err.to_ascii_lowercase();
            assert!(
                lower.contains("no remote revocation") || lower.contains("not revoked at google"),
                "{label} must state no revocation was sent to Google: {err}"
            );
            assert!(
                !lower.contains("already revoked at google"),
                "{label} must not claim Google revocation occurred: {err}"
            );
            assert_no_secrets(&err);
        }
    }

    // --- 3b. revoke --all with 3 accounts (a, b, c) failing on b separates completed / failed / unprocessed ---
    {
        let tmp = TempDir::new("r5-revoke-all-3");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        write_active_config(&cfg, Some("b@example.com"), Some("demo-proj"));
        for acct in ["a@example.com", "b@example.com", "c@example.com"] {
            seed_sqlite_credential(
                &cfg,
                acct,
                &user_cred_json("c", "r5-csec-secret-val", "1//r5-secret-refresh"),
            );
        }
        sqlite_exec(
            &cfg.join("credentials.db"),
            "CREATE TRIGGER stop_b3 BEFORE DELETE ON credentials WHEN OLD.account_id = 'b@example.com' BEGIN SELECT RAISE(ABORT, 'inj_rev_b3'); END;",
        );
        let env = [("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str())];
        let (rc, _, err) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth revoke --all",
            &env,
        ));
        assert_eq!(rc, 1, "revoke --all must exit 1: {err}");
        let completed_idx = err.find("Completed: [a@example.com]").expect(&err);
        let failed_idx = err.find("failed account [b@example.com]:").expect(&err);
        let unproc_idx = err.find("unprocessed: [c@example.com]").expect(&err);
        assert!(
            completed_idx < failed_idx && failed_idx < unproc_idx,
            "{err}"
        );
        assert!(
            !err.contains("unprocessed: [b@example.com"),
            "revoked-at-Google account b must NOT be listed as unprocessed: {err}"
        );
        assert!(err
            .to_ascii_lowercase()
            .contains("already revoked at google"));
        assert_no_secrets(&err);
    }

    // --- 4 / AC6: two concurrent activates on same account, ONE fails at step 5 ---
    {
        let tmp = TempDir::new("r5-conc-one-fails");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon).unwrap();
        write_active_config(&cfg, Some("old@example.com"), Some("old-proj"));
        fs::write(
            cfg.join("configurations/config_a"),
            "[core]\naccount = a@example.com\n",
        )
        .unwrap();
        fs::write(
            cfg.join("configurations/config_b"),
            "[core]\naccount = b@example.com\n",
        )
        .unwrap();
        let email = "conc-sa@demo-proj.iam.gserviceaccount.com";
        let (sa_a, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let mut key_b = fs::read_to_string(&sa_a)
            .unwrap()
            .replace("fake-key-id-001", "fake-key-id-002");
        let sa_b = tmp.path().join("conc-sa-b.json");
        fs::write(&sa_b, &mut key_b).unwrap();

        // Dedicated 2-thread TCP barrier mock so both commands provably pass step 0
        // before `config_b` is turned into a directory (forcing step 5 failure on `b`).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        listener.set_nonblocking(true).unwrap();
        let stop_srv = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_srv);
        let barrier = Arc::new(Barrier::new(2));
        let cfg_b_path = cfg.join("configurations/config_b");
        let srv = thread::spawn(move || {
            let mut handlers = Vec::new();
            let mut seen = 0usize;
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        seen += 1;
                        let is_race = seen <= 2;
                        let br = Arc::clone(&barrier);
                        let cb = cfg_b_path.clone();
                        handlers.push(thread::spawn(move || {
                            let _ = read_http_request(&mut stream);
                            if is_race && br.wait().is_leader() {
                                let _ = fs::remove_file(&cb);
                                let _ = fs::create_dir(&cb);
                            }
                            let body = r#"{"access_token":"ya29.R5_CONC_TOK","expires_in":3600,"token_type":"Bearer"}"#;
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                        }));
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for h in handlers {
                h.join().unwrap();
            }
        });

        let h1 = {
            let (h, c, d, s, b) = (
                home.clone(),
                cfg.clone(),
                daemon.clone(),
                sa_a.clone(),
                base.clone(),
            );
            thread::spawn(move || {
                out_tuple(&rush_gcloud(
                    &h,
                    &c,
                    &d,
                    &format!(
                        "gcloud auth activate-service-account --key-file={} --configuration=a",
                        s.display()
                    ),
                    &[("RUSH_GCLOUD_OAUTH_BASE", b.as_str())],
                ))
            })
        };
        let h2 = {
            let (h, c, d, s, b) = (
                home.clone(),
                cfg.clone(),
                daemon.clone(),
                sa_b.clone(),
                base.clone(),
            );
            thread::spawn(move || {
                out_tuple(&rush_gcloud(
                    &h,
                    &c,
                    &d,
                    &format!(
                        "gcloud auth activate-service-account --key-file={} --configuration=b",
                        s.display()
                    ),
                    &[("RUSH_GCLOUD_OAUTH_BASE", b.as_str())],
                ))
            })
        };
        let (r1, _, e1) = h1.join().unwrap();
        let (r2, _, e2) = h2.join().unwrap();
        assert_eq!(r1, 0, "config a must succeed: {e1}");
        assert_eq!(r2, 1, "config b must fail at step 5: {e2}");
        assert!(
            e2.contains("--configuration=b"),
            "config b step 5 error must print --configuration=b: {e2}"
        );
        assert_ac6_store_consistency(&cfg, email, &["fake-key-id-001", "fake-key-id-002"]);
        let (rt, ot, et) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon,
            "gcloud auth print-access-token --configuration=a",
            &[("RUSH_GCLOUD_OAUTH_BASE", base.as_str())],
        ));
        stop_srv.store(true, Ordering::Relaxed);
        srv.join().unwrap();
        assert_eq!(rt, 0, "winning config a must remain usable: {et}");
        assert_eq!(ot.trim(), "ya29.R5_CONC_TOK");
    }

    // --- 4 / AC4 (with real daemon) & AC8 (general read while lock is held) ---
    {
        let tmp = TempDir::new("r5-ac4-ac8-daemon");
        let home = tmp.path().join("home");
        let cfg = home.join(".config/gcloud");
        let daemon_dir = tmp.path().join("daemon");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&daemon_dir).unwrap();
        let email = "r5-daemon-sa@demo-proj.iam.gserviceaccount.com";
        write_active_config(&cfg, Some(email), Some("demo-proj"));
        seed_sqlite_credential(
            &cfg,
            email,
            &user_cred_json("old-cid", "r5-csec-secret-val", "1//r5-secret-refresh"),
        );
        seed_sqlite_access_token(&cfg, email, "ya29.R5_OLD_TOK", "2030-01-01 00:00:00", None);

        let daemon = DaemonGuard::start(
            &daemon_dir,
            &[
                ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
                ("RUSH_GCLOUD_API_BASE", mock.base.as_str()),
            ],
        );
        let env = [
            ("RUSH_GCLOUD_OAUTH_BASE", mock.base.as_str()),
            ("RUSH_GCLOUD_API_BASE", mock.base.as_str()),
        ];

        // Warm daemon RAM cache with old token.
        let (r0, o0, e0) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon_dir,
            "gcloud auth print-access-token",
            &env,
        ));
        assert_eq!(r0, 0, "warmup token failed: {e0}");
        assert_eq!(o0.trim(), "ya29.R5_OLD_TOK");

        // AC4: update SAME account via activate-service-account while daemon is running.
        *token_val.lock().unwrap() = "ya29.R5_NEW_TOK".into();
        let (sa_json, _) =
            make_service_account_key(tmp.path(), email, "https://oauth2.googleapis.com/token");
        let (ra, _, ea) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon_dir,
            &format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_json.display()
            ),
            &env,
        ));
        assert_eq!(ra, 0, "activate with daemon failed: {ea}");

        // Both daemon-backed print-access-token AND daemon API read must use ONLY new token.
        let (rt, ot, et) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon_dir,
            "gcloud auth print-access-token",
            &env,
        ));
        assert_eq!(rt, 0, "daemon token read failed: {et}");
        assert_eq!(ot.trim(), "ya29.R5_NEW_TOK");
        let (rp, op, ep) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon_dir,
            "gcloud projects list --format=json",
            &env,
        ));
        assert_eq!(rp, 0, "daemon projects list failed: {ep}");
        assert!(
            op.contains("seen-ya29.R5_NEW_TOK"),
            "must use new token: {op}"
        );
        assert!(!op.contains("ya29.R5_OLD_TOK"));

        // Without daemon: also returns ONLY new token.
        let no_daemon = tmp.path().join("no-daemon");
        fs::create_dir_all(&no_daemon).unwrap();
        let (rn, on, en) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &no_daemon,
            "gcloud auth print-access-token",
            &env,
        ));
        assert_eq!(rn, 0, "no-daemon token read failed: {en}");
        assert_eq!(on.trim(), "ya29.R5_NEW_TOK");

        // AC8: hold .rush_token_refresh.lock in this process; both print-access-token
        // AND general daemon read (`gcloud projects list`) must still succeed.
        let lock_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(cfg.join(".rush_token_refresh.lock"))
            .unwrap();
        use std::os::fd::AsRawFd;
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX) },
            0
        );
        let (rl1, ol1, el1) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon_dir,
            "gcloud auth print-access-token",
            &env,
        ));
        assert_eq!(rl1, 0, "AC8 print-access-token while locked failed: {el1}");
        assert_eq!(ol1.trim(), "ya29.R5_NEW_TOK");
        let (rl2, ol2, el2) = out_tuple(&rush_gcloud(
            &home,
            &cfg,
            &daemon_dir,
            "gcloud projects list --format=json",
            &env,
        ));
        assert_eq!(rl2, 0, "AC8 general read while locked failed: {el2}");
        assert!(ol2.contains("seen-ya29.R5_NEW_TOK"), "{ol2}");
        drop(lock_file);

        // Explicit --project validation on a project-requiring read (`container clusters list`),
        // BOTH with daemon and without daemon: valid IDs (normal, domain-scoped, numeric) hit
        // the exact requested project; invalid ID sends ZERO requests and exits 1.
        let cfg_ini_path = cfg.join("configurations/config_default");
        let saved_ini = fs::read_to_string(&cfg_ini_path).unwrap();
        fs::write(
            &cfg_ini_path,
            format!("[core]\naccount = {email}\nproject =\n"),
        )
        .unwrap();
        for (mode_label, d_dir) in [("with-daemon", &daemon_dir), ("no-daemon", &no_daemon)] {
            for (valid_proj, encoded_proj) in [
                ("chosen-proj", "chosen-proj"),
                ("example.com:proj", "example.com%3Aproj"),
                ("123456789101", "123456789101"),
            ] {
                mock.take_requests();
                let cmd =
                    format!("gcloud container clusters list --format=json --project={valid_proj}");
                let (rc, out, err) = out_tuple(&rush_gcloud(&home, &cfg, d_dir, &cmd, &env));
                assert_eq!(
                    rc, 0,
                    "{mode_label} valid project `{valid_proj}` must exit 0: {err}"
                );
                let expected_path = format!("/v1/projects/{encoded_proj}/locations/-/clusters");
                let reqs = mock.take_requests();
                assert!(
                    reqs.iter().any(|r| r.path == expected_path),
                    "{mode_label} must request {expected_path}, got: {:?}",
                    reqs.iter().map(|r| &r.path).collect::<Vec<_>>()
                );
                assert!(out.contains(&expected_path), "{mode_label} out={out}");
            }
            for bad_proj in ["BAD_PROJECT", "example.com:BAD!", "a/b"] {
                mock.take_requests();
                let cmd =
                    format!("gcloud container clusters list --format=json --project={bad_proj}");
                let (rc, _, err) = out_tuple(&rush_gcloud(&home, &cfg, d_dir, &cmd, &env));
                assert_eq!(
                    rc, 1,
                    "{mode_label} invalid project `{bad_proj}` must exit 1: {err}"
                );
                assert!(
                    mock.take_requests().is_empty(),
                    "{mode_label} invalid project `{bad_proj}` must send 0 requests"
                );
            }
        }
        fs::write(&cfg_ini_path, saved_ini).unwrap();

        daemon.stop();
    }
}

fn assert_ac6_store_consistency(cfg: &Path, email: &str, allowed_key_ids: &[&str]) {
    let db_path = cfg.join("credentials.db");
    let adc_path = cfg.join("legacy_credentials").join(email).join("adc.json");
    let boto_path = cfg.join("legacy_credentials").join(email).join(".boto");
    let out = run_python(
        r#"
import json, sqlite3, sys
db_path, account, adc_path, boto_path = sys.argv[1:5]
conn = sqlite3.connect(db_path)
rows = conn.execute("SELECT value FROM credentials WHERE account_id = ?", (account,)).fetchall()
conn.close()
assert len(rows) == 1, f"expected 1 credential row for {account}, got {len(rows)}"
db_val = rows[0][0]
if isinstance(db_val, bytes):
    db_val = db_val.decode("utf-8")
db_key_id = json.loads(db_val)["private_key_id"]
with open(adc_path, encoding="utf-8") as f:
    adc_key_id = json.load(f)["private_key_id"]
boto_key_file = None
with open(boto_path, encoding="utf-8") as f:
    for line in f:
        s = line.strip()
        if s.startswith("gs_service_key_file"):
            boto_key_file = s.split("=", 1)[1].strip()
print(json.dumps({"db": db_key_id, "adc": adc_key_id, "boto": boto_key_file}))
"#,
        &[
            db_path.to_str().unwrap(),
            email,
            adc_path.to_str().unwrap(),
            boto_path.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "AC6 consistency python check failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed = String::from_utf8_lossy(&out.stdout);
    let info = parsed.trim();
    let matched_id = allowed_key_ids
        .iter()
        .copied()
        .find(|id| info.contains(&format!(r#""db": "{id}""#)))
        .unwrap_or_else(|| {
            panic!("credentials.db row for {email} must have one of {allowed_key_ids:?}: {info}")
        });
    assert!(
        info.contains(&format!(r#""adc": "{matched_id}""#)),
        "adc.json private_key_id must match credentials.db ({matched_id}): {info}"
    );
    let boto_out = fs::read_to_string(&boto_path).unwrap();
    let boto_target = boto_out
        .lines()
        .find_map(|l| l.trim().strip_prefix("gs_service_key_file"))
        .and_then(|r| r.trim_start().strip_prefix('='))
        .map(str::trim)
        .unwrap_or_else(|| panic!(".boto missing gs_service_key_file: {boto_out}"));
    assert_eq!(
        boto_target,
        adc_path.to_str().unwrap(),
        ".boto gs_service_key_file must point to {adc_path:?}: {boto_out}"
    );
}
