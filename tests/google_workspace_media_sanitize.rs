//! Stage d (#41) Part 2: client-side streaming multipart uploads (`--upload`,
//! `--upload-content-type`, including > 16 MiB files), streaming binary
//! downloads (`--output` / `alt=media`, including > 16 MiB files), and global
//! Model Armor sanitization (`--sanitize`, `GOOGLE_WORKSPACE_CLI_SANITIZE_*`).
//!
//! All tests talk exclusively to loopback mock servers with fake tokens and
//! isolated temporary directories.

mod common;

use common::RUSH;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
struct RequestSummary {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body_len: usize,
    /// Full body when <= 256 KiB; for larger bodies, preamble/postamble + checksum.
    small_body: Option<Vec<u8>>,
    /// First 2 KiB and last 2 KiB of the body for multipart framing checks.
    head: Vec<u8>,
    tail: Vec<u8>,
    /// Extracted media bytes hash + length when multipart.
    media_len: usize,
    media_checksum: u64,
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn pattern_byte(index: usize) -> u8 {
    (((index.wrapping_mul(31)) ^ (index >> 8)) & 0xff) as u8
}

enum ReplyKind {
    Json(u16, Vec<u8>),
    DropAfterRead,
    StreamBinary { content_type: String, size: usize },
}

struct MockServer {
    base: String,
    requests: Arc<Mutex<Vec<RequestSummary>>>,
}

impl MockServer {
    fn start(
        handler: impl Fn(&RequestSummary) -> ReplyKind + Send + Sync + 'static,
    ) -> Option<Self> {
        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(e) => {
                common::skipped(&format!("loopback unavailable: {e}"));
                return None;
            }
        };
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let log = Arc::clone(&log);
                let handler = Arc::clone(&handler);
                thread::spawn(move || handle_conn(stream, log, handler));
            }
        });
        Some(MockServer { base, requests })
    }

    fn take(&self) -> Vec<RequestSummary> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

fn handle_conn(
    mut stream: TcpStream,
    log: Arc<Mutex<Vec<RequestSummary>>>,
    handler: Arc<dyn Fn(&RequestSummary) -> ReplyKind + Send + Sync>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut first = String::new();
    if reader.read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    let mut boundary: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.trim_end().split_once(':') {
            let k_low = k.trim().to_ascii_lowercase();
            let v_trim = v.trim().to_string();
            if k_low == "content-length" {
                content_length = v_trim.parse().unwrap_or(0);
            } else if k_low == "content-type" {
                if let Some(b) = v_trim.split("boundary=").nth(1) {
                    boundary = Some(b.trim().to_string());
                }
            }
            headers.push((k_low, v_trim));
        }
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();

    let mut remaining = content_length;
    let mut body_len = 0usize;
    let mut small_body = (content_length <= 256 * 1024).then(|| Vec::with_capacity(content_length));
    let mut head = Vec::new();
    let mut tail = Vec::new();
    // For large multipart bodies, stream directly to compute media checksum without
    // holding all 17 MiB twice in memory.
    let mut stream_buf = Vec::new();
    let mut media_started = false;
    let mut media_checksum: u64 = 0xcbf29ce484222325;
    let mut media_len = 0usize;
    let closing = boundary.as_ref().map(|b| format!("\r\n--{b}--\r\n"));

    let mut chunk = vec![0u8; 64 * 1024];
    while remaining > 0 {
        let want = remaining.min(chunk.len());
        let Ok(n) = reader.read(&mut chunk[..want]) else {
            return;
        };
        if n == 0 {
            return;
        }
        let data = &chunk[..n];
        body_len += n;
        remaining -= n;
        if let Some(sb) = &mut small_body {
            sb.extend_from_slice(data);
        }
        if head.len() < 2048 {
            let take = (2048 - head.len()).min(n);
            head.extend_from_slice(&data[..take]);
        }
        if n >= 2048 {
            tail.clear();
            tail.extend_from_slice(&data[n - 2048..]);
        } else {
            tail.extend_from_slice(data);
            if tail.len() > 2048 {
                let drop_n = tail.len() - 2048;
                tail.drain(..drop_n);
            }
        }
        if let Some(close_marker) = &closing {
            stream_buf.extend_from_slice(data);
            if !media_started {
                // Find the second "\r\n\r\n" (end of media part headers).
                if let Some(first_end) = find_subslice(&stream_buf, b"\r\n\r\n") {
                    let after_first = first_end + 4;
                    if let Some(second_rel) = find_subslice(&stream_buf[after_first..], b"\r\n\r\n")
                    {
                        let media_start = after_first + second_rel + 4;
                        stream_buf.drain(..media_start);
                        media_started = true;
                    }
                }
            }
            if media_started {
                let keep = close_marker.len();
                if remaining == 0 {
                    if let Some(end_pos) = find_subslice(&stream_buf, close_marker.as_bytes()) {
                        media_checksum = fnv1a_update(media_checksum, &stream_buf[..end_pos]);
                        media_len += end_pos;
                    }
                    stream_buf.clear();
                } else if stream_buf.len() > keep {
                    let safe = stream_buf.len() - keep;
                    media_checksum = fnv1a_update(media_checksum, &stream_buf[..safe]);
                    media_len += safe;
                    stream_buf.drain(..safe);
                }
            }
        }
    }

    let summary = RequestSummary {
        method,
        target,
        headers,
        body_len,
        small_body,
        head,
        tail,
        media_len,
        media_checksum,
    };
    log.lock().unwrap().push(summary.clone());

    match handler(&summary) {
        ReplyKind::DropAfterRead => {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        ReplyKind::Json(status, body) => {
            let head = format!(
                "HTTP/1.1 {status} x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
        ReplyKind::StreamBinary { content_type, size } => {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            let mut buf = vec![0u8; 64 * 1024];
            let mut sent = 0usize;
            while sent < size {
                let n = (size - sent).min(buf.len());
                for (i, b) in buf[..n].iter_mut().enumerate() {
                    *b = pattern_byte(sent + i);
                }
                if stream.write_all(&buf[..n]).is_err() {
                    return;
                }
                sent += n;
            }
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

struct Home {
    root: PathBuf,
    original_log: PathBuf,
}

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rush-gws41-p2-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("work")).unwrap();
        fs::create_dir_all(dir.join(".config/gws/cache")).unwrap();
        let root = fs::canonicalize(dir).unwrap();
        let original_log = root.join("original.log");
        let home = Home { root, original_log };
        home.write_discovery_docs();
        home
    }

    fn cache(&self) -> PathBuf {
        self.root.join(".config/gws/cache")
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn write_discovery_docs(&self) {
        let drive = r#"{
  "name": "drive",
  "version": "v3",
  "rootUrl": "https://www.googleapis.com/",
  "servicePath": "drive/v3/",
  "resources": {
    "files": {
      "methods": {
        "list": {
          "id": "drive.files.list",
          "httpMethod": "GET",
          "path": "files",
          "parameters": {
            "pageToken": {"location": "query", "type": "string"}
          },
          "scopes": ["https://www.googleapis.com/auth/drive"]
        },
        "get": {
          "id": "drive.files.get",
          "httpMethod": "GET",
          "path": "files/{fileId}",
          "parameterOrder": ["fileId"],
          "parameters": {
            "fileId": {"location": "path", "required": true, "type": "string"},
            "alt": {"location": "query", "type": "string"}
          },
          "supportsMediaDownload": true,
          "scopes": ["https://www.googleapis.com/auth/drive"]
        },
        "create": {
          "id": "drive.files.create",
          "httpMethod": "POST",
          "path": "files",
          "request": {"$ref": "File"},
          "response": {"$ref": "File"},
          "supportsMediaUpload": true,
          "mediaUpload": {"protocols": {"simple": {"path": "/upload/drive/v3/files"}}},
          "scopes": ["https://www.googleapis.com/auth/drive"]
        },
        "update": {
          "id": "drive.files.update",
          "httpMethod": "PATCH",
          "path": "files/{fileId}",
          "parameterOrder": ["fileId"],
          "parameters": {
            "fileId": {"location": "path", "required": true, "type": "string"}
          },
          "request": {"$ref": "File"},
          "supportsMediaUpload": true,
          "mediaUpload": {"protocols": {"simple": {"path": "/upload/drive/v3/files/{fileId}"}}},
          "scopes": ["https://www.googleapis.com/auth/drive"]
        }
      }
    }
  },
  "schemas": {
    "File": {
      "type": "object",
      "properties": {
        "id": {"type": "string"},
        "name": {"type": "string"},
        "mimeType": {"type": "string"}
      }
    }
  }
}"#;
        fs::write(self.cache().join("drive_v3.json"), drive).unwrap();
    }

    fn install_original(&self) {
        let dir = self.root.join("google-cloud-sdk/bin");
        fs::create_dir_all(&dir).unwrap();
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nexit 99\n",
            self.original_log.display()
        );
        let path = dir.join("gws");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn original_invocations(&self) -> usize {
        fs::read_to_string(&self.original_log)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn command(&self, script: &str, base: &str) -> Command {
        let mut c = common::command(RUSH);
        common::isolated(&mut c)
            .env("HOME", &self.root)
            .env("USER", "probe")
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin",
                    self.root.join("google-cloud-sdk/bin").display()
                ),
            )
            .env("LC_ALL", "C")
            .env("RUSH_DAEMON_DIR", self.root.join("daemon"))
            .env("RUSH_GWS_API_BASE", base)
            .env("GOOGLE_WORKSPACE_CLI_TOKEN", "ya29.fake-media-token")
            .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
            .current_dir(self.work())
            .stdin(Stdio::null())
            .args(["-c", script]);
        c
    }

    fn run(&self, script: &str, base: &str) -> Output {
        self.command(script, base).output().unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Daemon(Child);

impl Daemon {
    fn start(home: &Home, base: &str) -> Self {
        let dir = home.root.join("daemon");
        let mut c = common::command(RUSH);
        common::isolated(&mut c)
            .env("HOME", &home.root)
            .env("PATH", "")
            .env("RUSH_GWS_API_BASE", base)
            .args(["--daemon", "--dir"])
            .arg(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = c.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::os::unix::net::UnixStream::connect(dir.join("rpc.sock")).is_err() {
            assert!(Instant::now() < deadline, "daemon did not start");
            thread::sleep(Duration::from_millis(10));
        }
        Daemon(child)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn multipart_upload_handles_metadata_mime_priority_dry_run_and_path_restrictions() {
    let Some(server) = MockServer::start(|_| ReplyKind::Json(200, br#"{"id":"up1"}"#.to_vec()))
    else {
        return;
    };
    let home = Home::new();
    fs::write(home.work().join("notes.md"), b"# Hello\nworld\n").unwrap();
    fs::write(home.work().join("blob.unknownext"), b"RAWBYTES").unwrap();

    // 1. Extension MIME (`text/markdown`) beats metadata `mimeType` (`application/vnd.google-apps.document`).
    let out = home.run(
        r#"gws drive files create --json '{"name":"Notes","mimeType":"application/vnd.google-apps.document"}' --upload notes.md"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let reqs = server.take();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(
        reqs[0].target,
        "/upload/drive/v3/files?uploadType=multipart"
    );
    let ct = reqs[0]
        .headers
        .iter()
        .find(|(k, _)| k == "content-type")
        .unwrap()
        .1
        .clone();
    assert!(
        ct.starts_with("multipart/related; boundary=gws_boundary_"),
        "{ct}"
    );
    let body = String::from_utf8(reqs[0].small_body.clone().unwrap()).unwrap();
    assert!(body.contains("Content-Type: application/json; charset=UTF-8\r\n\r\n"));
    assert!(body.contains("\"mimeType\":\"application/vnd.google-apps.document\""));
    assert!(body.contains("Content-Type: text/markdown\r\n\r\n# Hello\nworld\n"));

    // 2. Explicit `--upload-content-type` takes top priority.
    let out = home.run(
        "gws drive files create --upload notes.md --upload-content-type text/x-custom",
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let reqs = server.take();
    let body = String::from_utf8(reqs[0].small_body.clone().unwrap()).unwrap();
    assert!(body.contains("Content-Type: text/x-custom\r\n\r\n# Hello\nworld\n"));

    // 3. Unknown extension falls back to metadata `mimeType`, then `application/octet-stream`.
    let out = home.run(
        r#"gws drive files create --json '{"name":"b","mimeType":"text/plain"}' --upload blob.unknownext"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let body = String::from_utf8(server.take()[0].small_body.clone().unwrap()).unwrap();
    assert!(body.contains("Content-Type: text/plain\r\n\r\nRAWBYTES"));

    let out = home.run(
        "gws drive files create --upload blob.unknownext",
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let body = String::from_utf8(server.take()[0].small_body.clone().unwrap()).unwrap();
    assert!(body.contains("Content-Type: application/octet-stream\r\n\r\nRAWBYTES"));

    // 4. `--dry-run` with `--upload` reports `is_multipart_upload: true` and sends zero HTTP.
    let out = home.run(
        r#"gws drive files create --json '{"name":"Notes"}' --upload notes.md --dry-run"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"dry_run\": true"), "{stdout}");
    assert!(stdout.contains("\"is_multipart_upload\": true"), "{stdout}");
    assert!(
        stdout.contains("\"url\": \"https://www.googleapis.com/upload/drive/v3/files\""),
        "{stdout}"
    );
    assert!(server.take().is_empty());

    // 5. Path restrictions: traversal, symlink escaping cwd, and directory are rejected (exit 3).
    let outside = home.root.join("secret.txt");
    fs::write(&outside, "secret").unwrap();
    symlink(&outside, home.work().join("escape_link.txt")).unwrap();
    fs::create_dir_all(home.work().join("adir")).unwrap();
    for bad in ["../secret.txt", "escape_link.txt", "adir", "missing.txt"] {
        let out = home.run(
            &format!("gws drive files create --upload {bad}"),
            &server.base,
        );
        assert_eq!(out.status.code(), Some(3), "{bad}: {out:?}");
    }
    assert!(server.take().is_empty());
}

#[test]
fn multipart_upload_streams_file_larger_than_16_mib_once() {
    let Some(server) = MockServer::start(|_| ReplyKind::Json(200, br#"{"id":"big1"}"#.to_vec()))
    else {
        return;
    };
    let home = Home::new();
    // Even with daemon running, multipart uploads run in the client process so
    // files larger than the 16 MiB daemon RPC limit stream cleanly.
    let _daemon = Daemon::start(&home, &server.base);

    let size = 17 * 1024 * 1024 + 123;
    let file_path = home.work().join("big.bin");
    let mut expected_hash: u64 = 0xcbf29ce484222325;
    {
        let mut f = fs::File::create(&file_path).unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let mut written = 0usize;
        while written < size {
            let n = (size - written).min(buf.len());
            for (i, b) in buf[..n].iter_mut().enumerate() {
                *b = pattern_byte(written + i);
            }
            expected_hash = fnv1a_update(expected_hash, &buf[..n]);
            f.write_all(&buf[..n]).unwrap();
            written += n;
        }
    }

    let out = home.run(
        r#"gws drive files create --json '{"name":"big.bin"}' --upload big.bin"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let reqs = server.take();
    assert_eq!(reqs.len(), 1, "large upload must be sent exactly once");
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(
        reqs[0].target,
        "/upload/drive/v3/files?uploadType=multipart"
    );
    assert!(reqs[0].body_len > size);
    assert_eq!(
        reqs[0].media_len, size,
        "uploaded media byte count must match"
    );
    assert_eq!(
        reqs[0].media_checksum, expected_hash,
        "uploaded media bytes must match bit-for-bit"
    );
    let head = String::from_utf8_lossy(&reqs[0].head);
    assert!(head.contains("\"name\":\"big.bin\""), "{head}");
    assert!(
        head.contains("Content-Type: application/octet-stream\r\n\r\n"),
        "{head}"
    );
    let tail = String::from_utf8_lossy(&reqs[0].tail);
    assert!(tail.ends_with("--\r\n"), "{tail:?}");
}

#[test]
fn multipart_upload_never_retries_or_falls_back_on_429_or_disconnect() {
    let Some(server) = MockServer::start(|req| {
        if req.target.contains("ratelimit") {
            ReplyKind::Json(
                429,
                br#"{"error":{"code":429,"message":"Rate limited","errors":[{"reason":"rateLimitExceeded"}]}}"#.to_vec(),
            )
        } else {
            ReplyKind::DropAfterRead
        }
    }) else {
        return;
    };
    let home = Home::new();
    home.install_original();
    fs::write(home.work().join("a.txt"), "payload").unwrap();

    let out = home.run(
        r#"gws drive files update --params '{"fileId":"ratelimit"}' --upload a.txt"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(server.take().len(), 1);
    assert_eq!(home.original_invocations(), 0);

    let out = home.run(
        r#"gws drive files update --params '{"fileId":"drop"}' --upload a.txt"#,
        &server.base,
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert!(stderr.contains("may already have happened"), "{stderr:?}");
    assert_eq!(server.take().len(), 1);
    assert_eq!(home.original_invocations(), 0);
}

#[test]
fn streaming_download_handles_file_larger_than_16_mib_with_path_and_mode_checks() {
    let size = 17 * 1024 * 1024 + 77;
    let Some(server) = MockServer::start(move |_| ReplyKind::StreamBinary {
        content_type: "application/pdf".into(),
        size,
    }) else {
        return;
    };
    let home = Home::new();

    // 1. Download > 16 MiB to explicit `--output`.
    let out = home.run(
        r#"gws drive files get --params '{"fileId":"bigpdf","alt":"media"}' --output saved.pdf"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(&format!("\"bytes\": {size}")), "{stdout}");
    assert!(
        stdout.contains("\"mimeType\": \"application/pdf\""),
        "{stdout}"
    );
    let saved = home.work().join("saved.pdf");
    let meta = fs::metadata(&saved).unwrap();
    assert_eq!(meta.len() as usize, size);
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let mut f = fs::File::open(&saved).unwrap();
    let mut buf = vec![0u8; 64 * 1024];
    let mut checked = 0usize;
    while checked < size {
        let n = f.read(&mut buf).unwrap();
        assert!(n > 0);
        for (i, &b) in buf[..n].iter().enumerate() {
            assert_eq!(
                b,
                pattern_byte(checked + i),
                "mismatch at byte {}",
                checked + i
            );
        }
        checked += n;
    }
    assert_eq!(server.take().len(), 1);

    // 2. Path traversal and symlink are refused without overwriting outside files.
    let outside = home.root.join("outside.pdf");
    fs::write(&outside, b"keep").unwrap();
    symlink(&outside, home.work().join("link.pdf")).unwrap();

    let out = home.run(
        r#"gws drive files get --params '{"fileId":"bigpdf","alt":"media"}' --output ../outside.pdf"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(server.take().is_empty());

    let out = home.run(
        r#"gws drive files get --params '{"fileId":"bigpdf","alt":"media"}' --output link.pdf"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(fs::read(&outside).unwrap(), b"keep");
}

#[test]
fn model_armor_sanitize_supports_no_match_warn_block_fail_open_and_writes() {
    let Some(server) = MockServer::start(|req| {
        if req.target.ends_with(":sanitizeUserPrompt") {
            let body =
                String::from_utf8(req.small_body.clone().unwrap_or_default()).unwrap_or_default();
            if req.target.contains("/templates/broken:") {
                return ReplyKind::Json(500, br#"{"error":"armor down"}"#.to_vec());
            }
            if body.contains("INJECTION_PAYLOAD") {
                return ReplyKind::Json(
                    200,
                    br#"{"sanitizationResult":{"filterMatchState":"MATCH_FOUND","filterResults":{"pi_and_jailbreak":{"matchState":"MATCH_FOUND"}},"invocationResult":"SUCCESS"}}"#.to_vec(),
                );
            }
            return ReplyKind::Json(
                200,
                br#"{"sanitizationResult":{"filterMatchState":"NO_MATCH_FOUND","filterResults":{},"invocationResult":"SUCCESS"}}"#.to_vec(),
            );
        }
        if req.target.contains("pageToken=p2") {
            return ReplyKind::Json(200, br#"{"files":[{"name":"INJECTION_PAYLOAD"}]}"#.to_vec());
        }
        if req.method == "POST" {
            return ReplyKind::Json(200, br#"{"id":"w1","name":"safe"}"#.to_vec());
        }
        if req.target.contains("/files/evil") {
            return ReplyKind::Json(
                200,
                br#"{"id":"evil","content":"INJECTION_PAYLOAD SECRET_TEXT"}"#.to_vec(),
            );
        }
        if req.target == "/drive/v3/files" {
            return ReplyKind::Json(
                200,
                br#"{"files":[{"name":"clean"}],"nextPageToken":"p2"}"#.to_vec(),
            );
        }
        ReplyKind::Json(200, br#"{"id":"ok","name":"clean"}"#.to_vec())
    }) else {
        return;
    };
    let home = Home::new();
    let tpl = "projects/p/locations/us-central1/templates/t1";

    // 1. Clean response: NO_MATCH_FOUND attaches `_sanitization`, no warning, exit 0.
    let out = home.run(
        &format!(r#"gws drive files get --params '{{"fileId":"clean"}}' --sanitize {tpl}"#),
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"_sanitization\""), "{stdout}");
    assert!(
        stdout.contains("\"filterMatchState\": \"NO_MATCH_FOUND\""),
        "{stdout}"
    );
    assert!(out.stderr.is_empty(), "{out:?}");
    let reqs = server.take();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1].method, "POST");
    assert_eq!(
        reqs[1].target,
        "/v1/projects/p/locations/us-central1/templates/t1:sanitizeUserPrompt"
    );

    // 2. Prompt injection with default warn mode: stderr warns, output annotated, exit 0.
    let out = home.run(
        &format!(r#"gws drive files get --params '{{"fileId":"evil"}}' --sanitize {tpl}"#),
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("prompt injection detected"), "{stderr:?}");
    assert!(
        stdout.contains("\"filterMatchState\": \"MATCH_FOUND\""),
        "{stdout}"
    );
    assert!(stdout.contains("INJECTION_PAYLOAD"), "{stdout}");
    server.take();

    // 3. Prompt injection with env template + block mode: output blocked, no secret leaked, exit 5.
    let out = home
        .command(
            r#"gws drive files get --params '{"fileId":"evil"}'"#,
            &server.base,
        )
        .env("GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE", tpl)
        .env("GOOGLE_WORKSPACE_CLI_SANITIZE_MODE", "block")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("prompt injection detected"), "{stderr:?}");
    assert!(
        stdout.contains("Content blocked by Model Armor"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("SECRET_TEXT"),
        "blocked response must not leak: {stdout}"
    );
    server.take();

    // 4. Model Armor API error fails open (matching gws 0.22.5), even in block mode.
    let out = home
        .command(
            r#"gws drive files get --params '{"fileId":"clean"}'"#,
            &server.base,
        )
        .env(
            "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE",
            "projects/p/locations/us-central1/templates/broken",
        )
        .env("GOOGLE_WORKSPACE_CLI_SANITIZE_MODE", "block")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stderr.contains("Model Armor sanitization failed"),
        "{stderr:?}"
    );
    assert!(stdout.contains("\"name\": \"clean\""), "{stdout}");
    server.take();

    // 5. Write with `--sanitize` sends the write once and sanitizes its response.
    let out = home.run(
        &format!(r#"gws drive files create --json '{{"name":"safe"}}' --sanitize {tpl}"#),
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"_sanitization\""), "{stdout}");
    assert_eq!(server.take().len(), 2);

    // 6. Malicious location in template cannot direct requests outside *.googleapis.com.
    let out = home.run(
        r#"gws drive files get --params '{"fileId":"clean"}' --sanitize 'projects/p/locations/evil.example#x/templates/t1'"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Model Armor sanitization failed"),
        "{stderr:?}"
    );
    // Only the original Drive GET ran; zero Model Armor requests were sent.
    assert_eq!(server.take().len(), 1);

    // 7. `--page-all` sanitizes each page; block mode blocks page 2 on injection.
    let out = home
        .command(
            &format!("gws drive files list --page-all --page-delay 0 --sanitize {tpl}"),
            &server.base,
        )
        .env("GOOGLE_WORKSPACE_CLI_SANITIZE_MODE", "block")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"name\":\"clean\""), "{stdout}");
    assert!(
        stdout.contains("Content blocked by Model Armor"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("INJECTION_PAYLOAD"),
        "blocked page 2 must not leak: {stdout}"
    );
    // Page 1 GET + page 1 sanitize + page 2 GET + page 2 sanitize = 4 requests.
    assert_eq!(server.take().len(), 4);
}
