//! Stage d (#41) Part 1: native Discovery writes (`POST`/`PUT`/`PATCH`/`DELETE`),
//! `--json` schema validation, `--dry-run`, independent `gws_write` RPC,
//! exactly-once / no-retry / no-fallback-after-send guarantees, guard visibility,
//! and `RUSH_AGENT_COMPARE=1` non-replay.
//!
//! All tests talk exclusively to loopback mock servers with fake tokens and
//! isolated temporary directories. No real Google service or user credentials
//! are ever touched.

mod common;

use common::RUSH;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

enum MockReply {
    Http {
        status: u16,
        content_type: String,
        extra_headers: Vec<String>,
        body: Vec<u8>,
    },
    /// Read the request, then drop the TCP connection without writing a response.
    DropAfterRead,
    /// Read the request, sleep, then send a response.
    Delay {
        duration: Duration,
        status: u16,
        body: Vec<u8>,
    },
}

impl MockReply {
    fn json(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self::Http {
            status,
            content_type: "application/json".into(),
            extra_headers: Vec::new(),
            body: body.into(),
        }
    }
}

struct MockServer {
    base: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

impl MockServer {
    fn start(
        handler: impl Fn(&RecordedRequest) -> MockReply + Send + Sync + 'static,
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
                let Ok(mut stream) = stream else { break };
                let log = Arc::clone(&log);
                let handler = Arc::clone(&handler);
                thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut headers = Vec::new();
                    let mut content_length: usize = 0;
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
                            }
                            headers.push((k_low, v_trim));
                        }
                    }
                    let mut body = vec![0u8; content_length];
                    if content_length > 0 && reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_string();
                    let target = parts.next().unwrap_or_default().to_string();
                    let req = RecordedRequest {
                        method,
                        target,
                        headers,
                        body,
                    };
                    log.lock().unwrap().push(req.clone());
                    match handler(&req) {
                        MockReply::DropAfterRead => {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                        }
                        MockReply::Delay {
                            duration,
                            status,
                            body,
                        } => {
                            thread::sleep(duration);
                            let head = format!(
                                "HTTP/1.1 {status} x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(&body);
                        }
                        MockReply::Http {
                            status,
                            content_type,
                            extra_headers,
                            body,
                        } => {
                            let mut head = format!(
                                "HTTP/1.1 {status} x\r\nContent-Length: {}\r\n",
                                body.len()
                            );
                            if !content_type.is_empty() {
                                head.push_str(&format!("Content-Type: {content_type}\r\n"));
                            }
                            for h in extra_headers {
                                head.push_str(&format!("{h}\r\n"));
                            }
                            head.push_str("Connection: close\r\n\r\n");
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(&body);
                        }
                    }
                });
            }
        });
        Some(MockServer { base, requests })
    }

    fn take(&self) -> Vec<RecordedRequest> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

struct Home {
    root: PathBuf,
    original_log: PathBuf,
}

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rush-gws41-{}-{n}", std::process::id()));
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
          "response": {"$ref": "File"},
          "supportsMediaUpload": true,
          "mediaUpload": {"protocols": {"simple": {"path": "/upload/drive/v3/files/{fileId}"}}},
          "scopes": ["https://www.googleapis.com/auth/drive"]
        },
        "copy": {
          "id": "drive.files.copy",
          "httpMethod": "POST",
          "path": "files/{fileId}/copy",
          "parameterOrder": ["fileId"],
          "parameters": {
            "fileId": {"location": "path", "required": true, "type": "string"}
          },
          "request": {"$ref": "File"},
          "scopes": ["https://www.googleapis.com/auth/drive"]
        },
        "delete": {
          "id": "drive.files.delete",
          "httpMethod": "DELETE",
          "path": "files/{fileId}",
          "parameterOrder": ["fileId"],
          "parameters": {
            "fileId": {"location": "path", "required": true, "type": "string"}
          },
          "scopes": ["https://www.googleapis.com/auth/drive"]
        },
        "emptyTrash": {
          "id": "drive.files.emptyTrash",
          "httpMethod": "DELETE",
          "path": "files/trash",
          "scopes": ["https://www.googleapis.com/auth/drive"]
        }
      }
    },
    "permissions": {
      "methods": {
        "create": {
          "id": "drive.permissions.create",
          "httpMethod": "POST",
          "path": "files/{fileId}/permissions",
          "parameterOrder": ["fileId"],
          "parameters": {
            "fileId": {"location": "path", "required": true, "type": "string"},
            "sendNotificationEmail": {"location": "query", "type": "boolean"}
          },
          "request": {"$ref": "Permission"},
          "response": {"$ref": "Permission"},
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
        "mimeType": {"type": "string"},
        "parents": {"type": "array", "items": {"type": "string"}},
        "trashed": {"type": "boolean"},
        "count": {"type": "integer"},
        "status": {"type": "string", "enum": ["ACTIVE", "ARCHIVED"]},
        "meta": {"$ref": "Meta"}
      }
    },
    "Meta": {
      "type": "object",
      "required": ["owner"],
      "properties": {
        "owner": {"type": "string"}
      }
    },
    "Permission": {
      "type": "object",
      "required": ["role", "type"],
      "properties": {
        "role": {"type": "string", "enum": ["owner", "organizer", "fileOrganizer", "writer", "commenter", "reader"]},
        "type": {"type": "string", "enum": ["user", "group", "domain", "anyone"]},
        "emailAddress": {"type": "string"}
      }
    }
  }
}"#;
        let gmail = r#"{
  "name": "gmail",
  "version": "v1",
  "rootUrl": "https://gmail.googleapis.com/",
  "servicePath": "",
  "resources": {
    "users": {
      "resources": {
        "messages": {
          "methods": {
            "send": {
              "id": "gmail.users.messages.send",
              "httpMethod": "POST",
              "path": "gmail/v1/users/{userId}/messages/send",
              "parameterOrder": ["userId"],
              "parameters": {
                "userId": {"location": "path", "required": true, "type": "string"}
              },
              "request": {"$ref": "Message"},
              "response": {"$ref": "Message"},
              "supportsMediaUpload": true,
              "mediaUpload": {"protocols": {"simple": {"path": "/upload/gmail/v1/users/{userId}/messages/send"}}},
              "scopes": ["https://mail.google.com/"]
            }
          }
        }
      }
    }
  },
  "schemas": {
    "Message": {
      "type": "object",
      "properties": {
        "id": {"type": "string"},
        "raw": {"type": "string"},
        "threadId": {"type": "string"}
      }
    }
  }
}"#;
        let sheets = r#"{
  "name": "sheets",
  "version": "v4",
  "rootUrl": "https://sheets.googleapis.com/",
  "servicePath": "",
  "resources": {
    "spreadsheets": {
      "resources": {
        "values": {
          "methods": {
            "update": {
              "id": "sheets.spreadsheets.values.update",
              "httpMethod": "PUT",
              "path": "v4/spreadsheets/{spreadsheetId}/values/{range}",
              "parameterOrder": ["spreadsheetId", "range"],
              "parameters": {
                "spreadsheetId": {"location": "path", "required": true, "type": "string"},
                "range": {"location": "path", "required": true, "type": "string"},
                "valueInputOption": {"location": "query", "required": true, "type": "string"}
              },
              "request": {"$ref": "ValueRange"},
              "scopes": ["https://www.googleapis.com/auth/spreadsheets"]
            }
          }
        }
      }
    }
  },
  "schemas": {
    "ValueRange": {
      "type": "object",
      "properties": {
        "range": {"type": "string"},
        "values": {"type": "array", "items": {"type": "array", "items": {"type": "any"}}}
      }
    }
  }
}"#;
        fs::write(self.cache().join("drive_v3.json"), drive).unwrap();
        fs::write(self.cache().join("gmail_v1.json"), gmail).unwrap();
        fs::write(self.cache().join("sheets_v4.json"), sheets).unwrap();
    }

    /// Installs a stand-in original `gws` in the standard `google-cloud-sdk/bin`
    /// directory. Every invocation is logged and exits 99.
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
            .env("GOOGLE_WORKSPACE_CLI_TOKEN", "ya29.fake-write-token")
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

struct Daemon {
    child: Child,
    dir: PathBuf,
}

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
        Daemon { child, dir }
    }

    fn rpc(&self, raw: &str) -> String {
        let mut s = std::os::unix::net::UnixStream::connect(self.dir.join("rpc.sock")).unwrap();
        s.write_all(format!("{raw}\n").as_bytes()).unwrap();
        let mut out = String::new();
        BufReader::new(s).read_line(&mut out).unwrap();
        out
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn writes_cover_post_patch_put_delete_mail_and_sharing_direct_and_via_daemon() {
    let Some(server) = MockServer::start(|req| {
        if req.method == "DELETE" {
            MockReply::Http {
                status: 204,
                content_type: String::new(),
                extra_headers: Vec::new(),
                body: Vec::new(),
            }
        } else {
            let body = format!(
                r#"{{"method":"{}","target":"{}","echo":{}}}"#,
                req.method,
                req.target,
                if req.body.is_empty() {
                    "null".to_string()
                } else {
                    String::from_utf8_lossy(&req.body).into_owned()
                }
            );
            MockReply::json(200, body)
        }
    }) else {
        return;
    };

    for use_daemon in [false, true] {
        let home = Home::new();
        let daemon = use_daemon.then(|| Daemon::start(&home, &server.base));

        // POST with JSON body (Drive files create)
        let out = home.run(
            r#"gws drive files create --json '{"name":"report.txt","parents":["p1"]}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(0), "daemon={use_daemon}: {out:?}");
        let reqs = server.take();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].target, "/drive/v3/files");
        assert!(reqs[0]
            .headers
            .iter()
            .any(|(k, v)| k == "content-type" && v.contains("application/json")));
        assert!(reqs[0]
            .headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer ya29.fake-write-token"));
        assert!(String::from_utf8_lossy(&reqs[0].body).contains("report.txt"));

        // PATCH with path param and JSON body (Drive files update)
        let out = home.run(
            r#"gws drive files update --params '{"fileId":"f1"}' --json '{"name":"renamed.txt"}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(0), "daemon={use_daemon}: {out:?}");
        let reqs = server.take();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "PATCH");
        assert_eq!(reqs[0].target, "/drive/v3/files/f1");

        // Sharing (Drive permissions create)
        let out = home.run(
            r#"gws drive permissions create --params '{"fileId":"f1","sendNotificationEmail":false}' --json '{"role":"reader","type":"user","emailAddress":"alice@example.com"}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(0), "daemon={use_daemon}: {out:?}");
        let reqs = server.take();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(
            reqs[0].target,
            "/drive/v3/files/f1/permissions?sendNotificationEmail=false"
        );
        assert!(String::from_utf8_lossy(&reqs[0].body).contains("alice@example.com"));

        // Mail send (Gmail users messages send)
        let out = home.run(
            r#"gws gmail users messages send --params '{"userId":"me"}' --json '{"raw":"SGVsbG8="}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(0), "daemon={use_daemon}: {out:?}");
        let reqs = server.take();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].target, "/gmail/v1/users/me/messages/send");
        assert!(String::from_utf8_lossy(&reqs[0].body).contains("SGVsbG8="));

        // PUT with path and query params (Sheets values update)
        let out = home.run(
            r#"gws sheets spreadsheets values update --params '{"spreadsheetId":"s1","range":"Sheet1!A1","valueInputOption":"RAW"}' --json '{"values":[["a",1]]}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(0), "daemon={use_daemon}: {out:?}");
        let reqs = server.take();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "PUT");
        assert_eq!(
            reqs[0].target,
            "/v4/spreadsheets/s1/values/Sheet1%21A1?valueInputOption=RAW"
        );

        // POST with empty body sends Content-Length: 0
        let out = home.run(
            r#"gws drive files copy --params '{"fileId":"f1"}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(0), "daemon={use_daemon}: {out:?}");
        let reqs = server.take();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert!(reqs[0].body.is_empty());
        assert!(reqs[0]
            .headers
            .iter()
            .any(|(k, v)| k == "content-length" && v == "0"));

        // DELETE returning 204 No Content
        let out = home.run(
            r#"gws drive files delete --params '{"fileId":"f1"}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(0), "daemon={use_daemon}: {out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        let reqs = server.take();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "DELETE");
        assert_eq!(reqs[0].target, "/drive/v3/files/f1");

        if let Some(d) = &daemon {
            let stats = d.rpc(r#"{"op":"status"}"#);
            assert!(!stats.contains("fake-write-token"), "{stats}");
            assert!(!stats.contains("alice@example.com"), "{stats}");
        }
    }
}

#[test]
fn json_schema_validation_rejects_bad_bodies_before_any_request() {
    let Some(server) = MockServer::start(|_| MockReply::json(200, br#"{"ok":true}"#)) else {
        return;
    };
    let home = Home::new();

    for (cmd, expected_err) in [
        (
            r#"gws drive files create --json '{bad'"#,
            "Invalid --json body",
        ),
        (r#"gws drive files create --json '[]'"#, "Expected object"),
        (
            r#"gws drive files create --json '{"unknownField":1}'"#,
            "Unknown property",
        ),
        (
            r#"gws drive files create --json '{"name":123}'"#,
            "Expected type 'string'",
        ),
        (
            r#"gws drive files create --json '{"count":"ten"}'"#,
            "Expected type 'integer'",
        ),
        (
            r#"gws drive files create --json '{"status":"BOGUS"}'"#,
            "not a valid enum member",
        ),
        (
            r#"gws drive files create --json '{"parents":[123]}'"#,
            "Expected type 'string'",
        ),
        (
            r#"gws drive files create --json '{"meta":{}}'"#,
            "Missing required property 'owner'",
        ),
        (
            r#"gws drive permissions create --params '{"fileId":"f1"}' --json '{"role":"reader"}'"#,
            "Missing required property 'type'",
        ),
    ] {
        let out = home.run(cmd, &server.base);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{cmd}: {out:?}");
        assert!(
            stderr.contains(expected_err),
            "{cmd}: expected {expected_err:?} in stderr: {stderr:?}"
        );
    }
    assert!(server.take().is_empty(), "invalid bodies must send no HTTP");
}

#[test]
fn dry_run_on_writes_sends_nothing_and_prints_request_preview() {
    let Some(server) = MockServer::start(|_| MockReply::json(200, br#"{"ok":true}"#)) else {
        return;
    };
    let home = Home::new();

    let out = home.run(
        r#"gws drive files create --dry-run --json '{"name":"preview.txt"}'"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"dry_run\": true"), "{stdout}");
    assert!(
        stdout.contains("\"is_multipart_upload\": false"),
        "{stdout}"
    );
    assert!(stdout.contains("\"method\": \"POST\""), "{stdout}");
    assert!(
        stdout.contains("\"url\": \"https://www.googleapis.com/drive/v3/files\""),
        "{stdout}"
    );
    assert!(stdout.contains("\"name\": \"preview.txt\""), "{stdout}");

    let out = home.run(
        r#"gws drive files delete --params '{"fileId":"f1"}' --dry-run"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"body\": null"), "{stdout}");
    assert!(stdout.contains("\"method\": \"DELETE\""), "{stdout}");
    assert!(
        stdout.contains("\"url\": \"https://www.googleapis.com/drive/v3/files/f1\""),
        "{stdout}"
    );

    let out = home.run(
        r#"gws drive permissions create --params '{"fileId":"f1","sendNotificationEmail":false}' --json '{"role":"reader","type":"user"}' --dry-run --format yaml"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("dry_run: true"), "{stdout}");
    assert!(stdout.contains("method: \"POST\""), "{stdout}");

    // Dry run still validates --json schema locally.
    let bad = home.run(
        r#"gws drive files create --dry-run --json '{"bogus":1}'"#,
        &server.base,
    );
    assert_eq!(bad.status.code(), Some(3), "{bad:?}");

    assert!(server.take().is_empty(), "dry-run must send zero HTTP");
}

#[test]
fn writes_are_sent_once_and_never_retried_or_handed_back_on_429_disconnect_timeout_or_format_error()
{
    let Some(server) = MockServer::start(|req| {
        match req.target.as_str() {
        "/drive/v3/files/ratelimit" => MockReply::json(
            429,
            br#"{"error":{"code":429,"message":"Rate limit exceeded","errors":[{"reason":"rateLimitExceeded"}]}}"#,
        ),
        "/drive/v3/files/servererr" => MockReply::json(
            500,
            br#"{"error":{"code":500,"message":"Internal error"}}"#,
        ),
        "/drive/v3/files/disconnect" => MockReply::DropAfterRead,
        "/drive/v3/files/slow" => MockReply::Delay {
            duration: Duration::from_secs(2),
            status: 200,
            body: br#"{"id":"slow"}"#.to_vec(),
        },
        "/drive/v3/files/redirect" => MockReply::Http {
            status: 302,
            content_type: "text/plain".into(),
            extra_headers: vec!["Location: /stolen".into()],
            body: b"moved".to_vec(),
        },
        "/drive/v3/files/leak" => MockReply::json(
            403,
            br#"{"error":{"code":403,"message":"denied for ya29.fake-write-token"}}"#,
        ),
        "/drive/v3/files/hugetable" => {
            let wide: Vec<String> = (0..2001).map(|i| format!("\"k{i}\":1")).collect();
            let mut rows = vec![format!("{{{}}}", wide.join(","))];
            rows.extend((0..2000).map(|_| "{}".to_string()));
            MockReply::json(200, format!("{{\"files\":[{}]}}", rows.join(",")))
        }
        _ => MockReply::json(200, br#"{"ok":true}"#),
    }
    }) else {
        return;
    };

    for use_daemon in [false, true] {
        let home = Home::new();
        home.install_original();
        let _daemon = use_daemon.then(|| Daemon::start(&home, &server.base));

        // 429: exit 1, sent once, original never called.
        let out = home.run(
            r#"gws drive files delete --params '{"fileId":"ratelimit"}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(1), "daemon={use_daemon}: {out:?}");
        assert_eq!(server.take().len(), 1, "429 must not retry");
        assert_eq!(home.original_invocations(), 0, "429 must not fall back");

        // 500: exit 1, sent once, original never called.
        let out = home.run(
            r#"gws drive files delete --params '{"fileId":"servererr"}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(1), "daemon={use_daemon}: {out:?}");
        assert_eq!(server.take().len(), 1, "500 must not retry");
        assert_eq!(home.original_invocations(), 0);

        // 302 redirect: not followed, exit 1, sent once, original never called.
        let out = home.run(
            r#"gws drive files delete --params '{"fileId":"redirect"}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(1), "daemon={use_daemon}: {out:?}");
        assert_eq!(server.take().len(), 1, "redirect must not be followed");
        assert_eq!(home.original_invocations(), 0);

        // Token reflected by server error is redacted in both stdout and stderr.
        let out = home.run(
            r#"gws drive files delete --params '{"fileId":"leak"}'"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(1), "daemon={use_daemon}: {out:?}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("fake-write-token"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("fake-write-token"));
        assert_eq!(server.take().len(), 1);
        assert_eq!(home.original_invocations(), 0);

        // Disconnect (EOF mid-response): exit 5, warns write may have happened,
        // sent once, original never called.
        let out = home.run(
            r#"gws drive files delete --params '{"fileId":"disconnect"}'"#,
            &server.base,
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(5), "daemon={use_daemon}: {out:?}");
        assert!(
            stderr.contains("may already have happened"),
            "daemon={use_daemon}: {stderr:?}"
        );
        assert_eq!(server.take().len(), 1, "disconnect must not retry");
        assert_eq!(
            home.original_invocations(),
            0,
            "disconnect must not fall back"
        );

        // Timeout: exit 5, warns write may have happened, sent once, original never called.
        let out = home
            .command(
                r#"gws drive files delete --params '{"fileId":"slow"}'"#,
                &server.base,
            )
            .env("RUSH_TEST_RPC_TIMEOUT_MS", "250")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(5), "daemon={use_daemon}: {out:?}");
        assert!(
            stderr.contains("may already have happened"),
            "daemon={use_daemon}: {stderr:?}"
        );
        assert_eq!(server.take().len(), 1, "timeout must not retry");
        assert_eq!(home.original_invocations(), 0, "timeout must not fall back");

        // Huge response after a 2xx write cannot be formatted as CSV -> exit 5,
        // NEVER handed back to original gws to re-run the write!
        let out = home.run(
            r#"gws drive files update --params '{"fileId":"hugetable"}' --json '{"name":"x"}' --format csv"#,
            &server.base,
        );
        assert_eq!(out.status.code(), Some(5), "daemon={use_daemon}: {out:?}");
        assert_eq!(server.take().len(), 1);
        assert_eq!(
            home.original_invocations(),
            0,
            "format failure after write must never re-run original"
        );
    }
}

#[test]
fn write_cannot_leave_google_hosts_and_daemon_rpc_rejects_bad_ops() {
    let Some(server) = MockServer::start(|_| MockReply::json(200, br#"{"ok":true}"#)) else {
        return;
    };
    let home = Home::new();
    let daemon = Daemon::start(&home, &server.base);

    // Non-Google host in Discovery document -> exit 4, zero requests.
    let path = home.cache().join("drive_v3.json");
    let bad_doc = fs::read_to_string(&path)
        .unwrap()
        .replace("https://www.googleapis.com/", "https://evil.example/");
    fs::write(&path, bad_doc).unwrap();
    let out = home.run(
        r#"gws drive files create --json '{"name":"x"}'"#,
        &server.base,
    );
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    assert!(server.take().is_empty());

    // Direct daemon RPC validation: gws_write rejects GET and non-Google URLs.
    for raw in [
        r#"{"op":"gws_write","method":"GET","url":"https://www.googleapis.com/drive/v3/files"}"#,
        r#"{"op":"gws_write","method":"POST","url":"https://evil.example/drive/v3/files"}"#,
        r#"{"op":"gws_write","method":"TRACE","url":"https://www.googleapis.com/drive/v3/files"}"#,
    ] {
        let resp = daemon.rpc(raw);
        assert!(resp.contains("\"fallback\":true"), "{raw} -> {resp}");
    }
    assert!(server.take().is_empty());
}

#[test]
fn guard_sees_gws_writes_and_agent_compare_never_replays_writes() {
    let Some(server) = MockServer::start(|_| MockReply::json(200, br#"{"id":"created"}"#)) else {
        return;
    };
    let home = Home::new();
    let snap_dir = home.root.join("shell-snapshots");
    fs::create_dir_all(&snap_dir).unwrap();
    let snapshot = snap_dir.join("snapshot-zsh-1-gws.sh");
    fs::write(&snapshot, "# Snapshot file\nexport PATH='/usr/bin:/bin'\n").unwrap();
    let cwd_file = home.root.join("cwd-out");
    let wrap = |cmd: &str| {
        format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL \
             NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
             {{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; }} >/dev/null 2>&1 || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            snapshot.display(),
            cmd.replace('\'', "'\"'\"'"),
            cwd_file.display()
        )
    };

    // 1. Compound command containing a guarded command (`sudo`) alongside a gws write:
    // guard blocks the whole command (exit 126) BEFORE gws sends any write!
    let guarded_inv = wrap(r#"gws drive files create --json '{"name":"x"}' && sudo echo nope"#);
    let mut c = common::command(RUSH);
    common::isolated(&mut c)
        .env("HOME", &home.root)
        .env("USER", "probe")
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("RUSH_GWS_API_BASE", &server.base)
        .env("GOOGLE_WORKSPACE_CLI_TOKEN", "ya29.fake-write-token")
        .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
        .current_dir(home.work())
        .stdin(Stdio::null())
        .args(["--agent-prefix", &guarded_inv]);
    let blocked = c.output().unwrap();
    assert_eq!(blocked.status.code(), Some(126), "{blocked:?}");
    assert!(
        server.take().is_empty(),
        "guard must block before gws write runs"
    );

    // 2. RUSH_AGENT_COMPARE=1 must skip shadow replay and execute the write exactly ONCE.
    let compare_log = home.root.join("compare.log");
    let trace_log = home.root.join("trace.log");
    let write_inv = wrap(r#"gws drive files create --json '{"name":"once.txt"}'"#);
    let mut c = common::command(RUSH);
    common::isolated(&mut c)
        .env("HOME", &home.root)
        .env("USER", "probe")
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("RUSH_GWS_API_BASE", &server.base)
        .env("RUSH_AGENT_COMPARE", "1")
        .env("RUSH_AGENT_COMPARE_LOG", &compare_log)
        .env("RUSH_AGENT_TRACE", &trace_log)
        .env("GOOGLE_WORKSPACE_CLI_TOKEN", "ya29.fake-write-token")
        .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
        .current_dir(home.work())
        .stdin(Stdio::null())
        .args(["--agent-prefix", &write_inv]);
    let out = c.output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        server.take().len(),
        1,
        "RUSH_AGENT_COMPARE=1 must never replay a write"
    );
    let log = fs::read_to_string(&compare_log).unwrap();
    assert!(log.contains("compare_skip"), "{log}");
    assert!(log.contains("reason=not_readonly"), "{log}");
    assert!(!log.contains("once.txt"), "{log}");

    // 3. Shims (zsh/bash/sh) also see guard before writes and run writes natively once.
    let shim_dir = home.root.join("shims");
    fs::create_dir_all(&shim_dir).unwrap();
    for sh in ["zsh", "bash", "sh"] {
        symlink(RUSH, shim_dir.join(sh)).unwrap();
    }
    let shim_path = format!("{}:/usr/bin:/bin", shim_dir.display());
    for sh in ["zsh", "bash", "sh"] {
        let shim_bin = shim_dir.join(sh);
        let mut c = common::command(&shim_bin);
        common::isolated(&mut c)
            .env("HOME", &home.root)
            .env("USER", "probe")
            .env("PATH", &shim_path)
            .env("RUSH_SHIM_DIR", &shim_dir)
            .env("LC_ALL", "C")
            .env("RUSH_GWS_API_BASE", &server.base)
            .env("GOOGLE_WORKSPACE_CLI_TOKEN", "ya29.fake-write-token")
            .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
            .current_dir(home.work())
            .stdin(Stdio::null())
            .args([
                "-c",
                r#"gws drive files create --json '{"name":"shim.txt"}' && sudo echo nope"#,
            ]);
        let blocked = c.output().unwrap();
        assert_eq!(blocked.status.code(), Some(126), "{sh} shim: {blocked:?}");
        assert!(
            server.take().is_empty(),
            "{sh} shim must block before write"
        );
    }
}
