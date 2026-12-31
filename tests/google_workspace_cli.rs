//! The gws command surface and every Discovery read (#40). The expected texts
//! were recorded from gws 0.22.5 by `scripts/gws-cli-golden.py`, which runs the
//! same cases against the same loopback replies and trimmed public Discovery
//! documents. Tokens are fake and nothing leaves this machine.
mod common;
use common::RUSH;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/google/gws-cli");

type Reply = (u16, String, String, Vec<u8>);

fn unescape(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        match bytes.next().expect("escape") {
            b'n' => out.push(b'\n'),
            b'\\' => out.push(b'\\'),
            b'x' => {
                let hex = [bytes.next().unwrap(), bytes.next().unwrap()];
                out.push(u8::from_str_radix(std::str::from_utf8(&hex).unwrap(), 16).unwrap());
            }
            other => out.extend_from_slice(&[b'\\', other]),
        }
    }
    out
}

fn table() -> Vec<(String, Reply)> {
    fs::read_to_string(format!("{FIXTURES}/replies.txt"))
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.splitn(5, '|').collect();
            let reply = (
                f[1].parse().unwrap(),
                f[2].to_string(),
                f[3].to_string(),
                unescape(f[4]),
            );
            (f[0].to_string(), reply)
        })
        .collect()
}

struct Server {
    base: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn new(answer: impl Fn(&str) -> Option<Reply> + Send + 'static) -> Option<Server> {
        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(e) => {
                common::skipped(&format!("loopback unavailable: {e}"));
                return None;
            }
        };
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let records = log.clone();
        let replies = table();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let (mut first, mut headers) = (String::new(), Vec::new());
                if reader.read_line(&mut first).unwrap_or(0) == 0 {
                    continue;
                }
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.trim_end().split_once(':').unwrap();
                    if !name.eq_ignore_ascii_case("host") {
                        headers.push(format!("{}: {}", name.to_ascii_lowercase(), value.trim()));
                    }
                }
                headers.sort();
                let mut words = first.split_whitespace();
                let method = words.next().unwrap_or_default();
                let target = words.next().unwrap_or_default().to_string();
                records
                    .lock()
                    .unwrap()
                    .push(format!("{method} {target}\n{}\n\n", headers.join("\n")));
                let (status, kind, extra, body) = answer(&target)
                    .or_else(|| {
                        let found = replies.iter().find(|(m, _)| target.contains(m.as_str()));
                        found.map(|(_, r)| r.clone())
                    })
                    .unwrap_or_else(|| {
                        (
                            200,
                            "application/json".into(),
                            String::new(),
                            br#"{"ok":true}"#.to_vec(),
                        )
                    });
                let mut head = format!("HTTP/1.1 {status} x\r\nContent-Length: {}\r\n", body.len());
                if !kind.is_empty() {
                    head.push_str(&format!("Content-Type: {kind}\r\n"));
                }
                if !extra.is_empty() {
                    head.push_str(&format!("{extra}\r\n"));
                }
                head.push_str("Connection: close\r\n\r\n");
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        Some(Server { base, log })
    }

    fn take(&self) -> String {
        std::mem::take(&mut *self.log.lock().unwrap()).concat()
    }
}

/// A HOME with the Discovery cache, and an empty working directory.
struct Home(PathBuf);

impl Home {
    fn bare() -> Home {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rush-gws40-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("work/sub")).unwrap();
        fs::create_dir_all(dir.join("work/bin")).unwrap();
        Home(fs::canonicalize(dir).unwrap())
    }

    fn new() -> Home {
        let home = Home::bare();
        fs::create_dir_all(home.cache()).unwrap();
        for entry in fs::read_dir(format!("{FIXTURES}/docs")).unwrap() {
            let entry = entry.unwrap();
            fs::write(
                home.cache().join(entry.file_name()),
                fs::read(entry.path()).unwrap(),
            )
            .unwrap();
        }
        home
    }

    fn cache(&self) -> PathBuf {
        self.0.join(".config/gws/cache")
    }

    fn work(&self) -> PathBuf {
        self.0.join("work")
    }

    fn command(&self, script: &str, base: &str) -> Command {
        let (script, token) = match script.strip_prefix("NOTOKEN=1 ") {
            Some(rest) => (rest, false),
            None => (script, true),
        };
        let mut c = common::command(RUSH);
        common::isolated(&mut c)
            .env("HOME", &self.0)
            .env("USER", "probe")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.0.join("google-cloud-sdk/bin").display(),
                    self.work().join("bin").display()
                ),
            )
            .env("LC_ALL", "C")
            .env("RUSH_TOOL_STRICT", "1")
            .env("RUSH_DAEMON_DIR", self.0.join("daemon"))
            .env("RUSH_GWS_API_BASE", base)
            .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
            .current_dir(self.work())
            .stdin(Stdio::null())
            .args(["-c", script]);
        if token {
            c.env("GOOGLE_WORKSPACE_CLI_TOKEN", "fake-token");
        }
        c
    }

    fn run(&self, script: &str, base: &str) -> Output {
        self.command(script, base).output().unwrap()
    }

    /// Files a command left in the working directory.
    fn produced(&self) -> Vec<u8> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.work(), &mut files);
        files.sort();
        let mut out = Vec::new();
        for path in files {
            let name = path
                .strip_prefix(self.work())
                .unwrap()
                .display()
                .to_string();
            out.extend_from_slice(format!("{name}:").as_bytes());
            out.extend(fs::read(&path).unwrap());
            out.push(b'\n');
            fs::remove_file(path).unwrap();
        }
        out
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Daemon(Child);

impl Daemon {
    fn start(home: &Home, base: &str) -> Daemon {
        let dir = home.0.join("daemon");
        let mut c = common::command(RUSH);
        common::isolated(&mut c)
            .env("HOME", &home.0)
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

/// `@@name length\n<bytes>\n` blocks, in order.
fn blocks(file: &str) -> Vec<(String, Vec<u8>)> {
    let data = fs::read(format!("{FIXTURES}/{file}")).unwrap();
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let end = at + data[at..].iter().position(|&b| b == b'\n').unwrap();
        let head = std::str::from_utf8(&data[at + 2..end]).unwrap();
        let (name, length) = head.rsplit_once(' ').unwrap();
        let length: usize = length.parse().unwrap();
        out.push((name.to_string(), data[end + 1..end + 1 + length].to_vec()));
        at = end + 1 + length + 1;
    }
    out
}

fn cases(file: &str) -> Vec<BTreeMap<String, Vec<u8>>> {
    let mut out: Vec<BTreeMap<String, Vec<u8>>> = Vec::new();
    for (name, data) in blocks(file) {
        if name == "case" {
            out.push(BTreeMap::new());
        }
        out.last_mut().unwrap().insert(name, data);
    }
    assert!(!out.is_empty(), "{file}");
    out
}

/// Recordings name the loopback server where a document names Google.
fn normalize(data: &[u8], home: &Home, base: &str) -> String {
    let mut text = String::from_utf8_lossy(data)
        .replace(&home.work().display().to_string(), "WORK")
        .replace(&home.0.display().to_string(), "TEMP")
        .replace(base.trim_start_matches("http://"), "HOST");
    // A dry run prints the URL it would send.
    while let Some(start) = text.find("https://").filter(|_| text.contains("dry_run")) {
        let rest = &text[start + 8..];
        let host = rest.find('/').unwrap_or(rest.len());
        if !rest[..host].ends_with("googleapis.com") {
            break;
        }
        text.replace_range(start..start + 8 + host, "http://HOST");
    }
    text
}

fn replay(file: &str, daemon: bool) {
    let Some(server) = Server::new(|_| None) else {
        return;
    };
    let home = Home::new();
    let _daemon = daemon.then(|| Daemon::start(&home, &server.base));
    let mut failures = Vec::new();
    let all = cases(file);
    for case in &all {
        let script = std::str::from_utf8(&case["case"]).unwrap();
        server.take();
        let out = home.run(script, &server.base);
        let got = [
            ("exit", out.status.code().unwrap_or(-1).to_string()),
            ("stdout", normalize(&out.stdout, &home, &server.base)),
            ("stderr", normalize(&out.stderr, &home, &server.base)),
            ("files", normalize(&home.produced(), &home, &server.base)),
            ("requests", server.take()),
        ];
        for (name, value) in got {
            // The recorded documents name the server, Rush's name Google.
            let expected = String::from_utf8_lossy(&case[name]).into_owned();
            if value != expected {
                failures.push(format!(
                    "{script}\n  {name}\n  gws : {expected:?}\n  rush: {value:?}"
                ));
                break;
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases differ\n{}",
        failures.len(),
        all.len(),
        failures[..failures.len().min(8)].join("\n")
    );
}

#[test]
fn help_for_every_service_and_alias_matches() {
    replay("help.golden", false);
}

#[test]
fn argument_errors_match() {
    replay("errors.golden", false);
}

#[test]
fn schema_output_matches() {
    replay("schema.golden", false);
}

#[test]
fn reads_send_the_same_requests_and_print_the_same() {
    replay("exec.golden", false);
}

#[test]
fn reads_through_the_daemon_behave_the_same() {
    if cfg!(target_os = "macos") {
        replay("exec.golden", true);
    }
}

#[test]
fn generated_skills_match() {
    let home = Home::new();
    let out = home.run("gws generate-skills", "http://127.0.0.1:1");
    let recorded = blocks("skills.golden");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(out.stdout, b"", "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&recorded[0].1)
    );
    for (path, content) in &recorded[1..] {
        let got = fs::read(home.work().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert_eq!(
            String::from_utf8_lossy(&got),
            String::from_utf8_lossy(content),
            "{path}"
        );
    }
    let written = String::from_utf8_lossy(&home.produced())
        .matches("\nname: ")
        .count();
    assert_eq!(written, recorded.len() - 2, "extra skill files");
    for (args, files) in [
        ("--filter drive-upload --output-dir only", 1),
        ("--output-dir=ignored --filter shared", 1),
    ] {
        let home = Home::new();
        let out = home.run(&format!("gws generate-skills {args}"), "http://127.0.0.1:1");
        assert_eq!(out.status.code(), Some(0), "{args}: {out:?}");
        let got = String::from_utf8_lossy(&home.produced())
            .matches("\nname: ")
            .count();
        assert_eq!(got, files, "{args}");
    }
    let out = home.run(
        "gws generate-skills --output-dir ../out",
        "http://127.0.0.1:1",
    );
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(!home.0.join("out").exists());
}

fn discovery(doc: &str) -> Reply {
    (
        200,
        "application/json".into(),
        String::new(),
        doc.as_bytes().to_vec(),
    )
}

fn drive_doc() -> String {
    fs::read_to_string(format!("{FIXTURES}/docs/drive_v3.json")).unwrap()
}

fn missing() -> Reply {
    (404, "text/plain".into(), String::new(), b"no".to_vec())
}

fn paths(log: &str) -> Vec<&str> {
    log.lines().filter(|l| l.starts_with("GET ")).collect()
}

const MAIN: &str = "GET /discovery/v1/apis/drive/v3/rest";
const OTHER: &str = "GET /$discovery/rest?version=v3";

#[test]
fn an_empty_or_expired_cache_is_fetched_and_kept() {
    let doc = drive_doc();
    let Some(server) = Server::new(move |t| t.contains("discovery").then(|| discovery(&doc)))
    else {
        return;
    };
    let home = Home::bare();
    let out = home.run("gws drive files list", &server.base);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let log = server.take();
    assert_eq!(paths(&log), [MAIN, "GET /drive/v3/files"], "{log}");
    let first = log.split("\n\n").next().unwrap();
    assert!(!first.contains("authorization"), "{first}");
    let cached = home.cache().join("drive_v3.json");
    assert_eq!(fs::read_to_string(&cached).unwrap(), drive_doc());

    let out = home.run("gws drive files list", &server.base);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(paths(&server.take()), ["GET /drive/v3/files"]);

    fs::File::options()
        .write(true)
        .open(&cached)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(86401))
        .unwrap();
    let out = home.run("gws drive --help", &server.base);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(paths(&server.take()), [MAIN]);
    assert!(
        fs::metadata(&cached)
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap()
            < Duration::from_secs(3600)
    );
}

#[test]
fn the_second_discovery_url_is_tried_and_both_failing_is_exit_4() {
    let doc = drive_doc();
    let Some(server) = Server::new(move |t| {
        if t.contains("$discovery") {
            Some(discovery(&doc))
        } else if t.contains("/discovery/") {
            Some(missing())
        } else {
            None
        }
    }) else {
        return;
    };
    let home = Home::bare();
    let out = home.run("gws drive files list", &server.base);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(paths(&server.take()), [MAIN, OTHER, "GET /drive/v3/files"]);

    let Some(server) = Server::new(|t| t.contains("discovery").then(missing)) else {
        return;
    };
    let home = Home::bare();
    for command in [
        "gws drive files list",
        "gws drive --help",
        "gws schema drive.files.list",
    ] {
        let out = home.run(command, &server.base);
        assert_eq!(out.status.code(), Some(4), "{command}: {out:?}");
        // As gws 0.22.5 words it for an unknown version.
        let message = "Failed to fetch Discovery Document for drive/v3: HTTP 404 Not Found \
                       (tried both standard and $discovery URLs)";
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!(
                "{{\n  \"error\": {{\n    \"code\": 500,\n    \"message\": \"{message}\",\n    \"reason\": \"discoveryError\"\n  }}\n}}\n"
            )
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            format!("error[discovery]: {message}\n")
        );
    }
    assert!(!home.cache().join("drive_v3.json").exists());
}

#[test]
fn a_document_cannot_send_the_token_anywhere_else() {
    let Some(server) = Server::new(|_| None) else {
        return;
    };
    let port = server.base.rsplit(':').next().unwrap().to_string();
    let good = "\"https://www.googleapis.com/drive/v3/\"";
    let bases = [
        "https://evil.example/".to_string(),
        "https://www.googleapis.com.evil.example/".to_string(),
        "https://evilgoogleapis.com/".to_string(),
        "https://www.googleapis.com@evil.example/".to_string(),
        "https://evil.example\\\\@www.googleapis.com/".to_string(),
        "https://www.googleapis.com:8443/".to_string(),
        "https://evil.example?.googleapis.com/".to_string(),
        "https://evil.example#.googleapis.com/".to_string(),
        "http://www.googleapis.com/".to_string(),
        format!("http://127.0.0.1:{port}/"),
        // The method path would become the rest of the host.
        "https://www.googleapis.com".to_string(),
    ];
    for base in bases {
        let home = Home::new();
        let path = home.cache().join("drive_v3.json");
        let mut doc = fs::read_to_string(&path)
            .unwrap()
            .replace(good, &format!("\"{base}\""));
        if base == "https://www.googleapis.com" {
            doc = doc.replace("\"path\":\"files\"", "\"path\":\".evil.example/files\"");
        }
        fs::write(&path, doc).unwrap();
        for command in [
            "gws drive files list",
            "gws drive files list --page-all",
            "gws drive files list --dry-run",
        ] {
            let out = home.run(command, &server.base);
            assert_eq!(out.status.code(), Some(4), "{base} {command}: {out:?}");
            assert!(
                !String::from_utf8_lossy(&out.stdout).contains("fake-token"),
                "{out:?}"
            );
        }
        assert_eq!(server.take(), "", "{base}");
    }
}

#[test]
fn a_redirect_is_reported_and_not_followed() {
    let Some(server) = Server::new(|t| {
        t.contains("/files").then(|| {
            (
                302,
                "text/plain".into(),
                "Location: /stolen".into(),
                b"moved".to_vec(),
            )
        })
    }) else {
        return;
    };
    let home = Home::new();
    for command in [
        "gws drive files list",
        r#"gws drive files get --params '{"fileId":"a","alt":"media"}'"#,
    ] {
        let out = home.run(command, &server.base);
        assert_eq!(out.status.code(), Some(1), "{command}: {out:?}");
        let log = server.take();
        assert_eq!(paths(&log).len(), 1, "{log}");
        assert_eq!(home.produced(), b"");
    }
}

#[test]
fn writes_helpers_and_screening_stay_with_the_original() {
    let Some(server) = Server::new(|_| None) else {
        return;
    };
    let home = Home::new();
    for command in [
        r#"gws drive files delete --params '{"fileId":"1"}'"#,
        r#"gws drive files delete --params '{"fileId":"1"}' --dry-run"#,
        r#"gws drive files create --json '{"name":"x"}'"#,
        "gws drive +upload file.txt",
        "gws gmail +triage",
        "gws workflow +standup-report",
        "gws modelarmor +sanitize-prompt --template t --text x",
        "gws drive files list --sanitize projects/p/locations/l/templates/t",
        "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE=t gws drive files list",
        "GOOGLE_WORKSPACE_CLI_LOG=gws=debug gws drive files list",
        "HTTPS_PROXY=http://127.0.0.1:1 gws drive files list",
    ] {
        let out = home.run(command, &server.base);
        assert_eq!(out.status.code(), Some(125), "{command}: {out:?}");
        assert!(out.stdout.is_empty(), "{command}: {out:?}");
    }
    assert_eq!(server.take(), "");
    // Help needs no network, so a proxy does not matter to it.
    let out = home.run(
        "HTTPS_PROXY=http://127.0.0.1:1 gws drive --help",
        &server.base,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}

#[test]
fn a_download_never_writes_through_a_link_and_is_private() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let Some(server) = Server::new(|_| None) else {
        return;
    };
    let home = Home::new();
    let outside = home.0.join("outside");
    fs::write(&outside, "keep").unwrap();
    symlink(&outside, home.work().join("download.pdf")).unwrap();
    let get = r#"gws drive files get --params '{"fileId":"pdf","alt":"media"}'"#;
    let out = home.run(get, &server.base);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(fs::read(&outside).unwrap(), b"keep");
    fs::remove_file(home.work().join("download.pdf")).unwrap();
    let out = home.run(get, &server.base);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let mode = fs::metadata(home.work().join("download.pdf"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_request_that_cannot_be_made_is_exit_5() {
    let home = Home::new();
    let out = home.run("gws drive files list", "http://127.0.0.1:1");
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"reason\": \"internalError\""));
    assert!(
        String::from_utf8_lossy(&out.stderr).starts_with("error: "),
        "{out:?}"
    );
}

#[test]
fn skills_are_only_written_as_files_below_the_current_directory() {
    let home = Home::new();
    let fails = |args: &str, message: &str| {
        let out = home.run(&format!("gws generate-skills {args}"), "http://127.0.0.1:1");
        assert_eq!(out.status.code(), Some(3), "{args}: {out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(message), "{args}: {text}");
    };
    fails("--output-dir /tmp/x", "must be a relative path");
    fails("--output-dir absent/../../x", "Cannot resolve path");
    fails("--output-dir ../x", "outside the current directory");

    fs::write(home.work().join("taken"), "kept").unwrap();
    fails("--filter shared --output-dir taken", "Failed to create dir");

    let victim = home.0.join("victim");
    fs::write(&victim, "kept").unwrap();
    let skill = home.work().join("s/gws-shared");
    fs::create_dir_all(&skill).unwrap();
    std::os::unix::fs::symlink(&victim, skill.join("SKILL.md")).unwrap();
    fails("--filter shared --output-dir s", "symbolic link");
    assert_eq!(fs::read_to_string(&victim).unwrap(), "kept");

    fs::create_dir_all(home.work().join("d/gws-shared/SKILL.md")).unwrap();
    fails("--filter shared --output-dir d", "Failed to write");
}

#[test]
fn a_service_without_a_document_is_warned_about_and_skipped() {
    let Some(server) = Server::new(|t| t.contains("discovery").then(missing)) else {
        return;
    };
    let home = Home::bare();
    let out = home.run("gws generate-skills --filter drive", &server.base);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(
        log.contains("WARNING: Failed to fetch discovery doc for drive: "),
        "{log}"
    );
    assert!(!home.work().join("skills/gws-drive").exists());
}

#[test]
fn an_unreadable_document_is_exit_4() {
    let home = Home::new();
    for text in ["[]", "{"] {
        fs::write(home.cache().join("drive_v3.json"), text).unwrap();
        let out = home.run("gws drive files list", "http://127.0.0.1:1");
        assert_eq!(out.status.code(), Some(4), "{text}: {out:?}");
    }
}

#[test]
fn skills_never_leave_the_output_directory() {
    let home = Home::new();
    let outside = home.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let out_dir = home.work().join("skills");
    fs::create_dir_all(&out_dir).unwrap();
    std::os::unix::fs::symlink(&outside, out_dir.join("gws-shared")).unwrap();
    let out = home.run("gws generate-skills --filter shared", "http://127.0.0.1:1");
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(!outside.join("SKILL.md").exists());

    // A resource named like a helper must not become a path.
    let evil = r#"{"name":"drive","resources":{"+/../../../outside/esc":{"methods":{"get":{"httpMethod":"GET","path":"x"}}}}}"#;
    fs::write(home.cache().join("drive_v3.json"), evil).unwrap();
    let out = home.run(
        "gws generate-skills --filter drive --output-dir out",
        "http://127.0.0.1:1",
    );
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(!outside.join("esc").exists());

    // Nor may the index be written through a link.
    let target = home.0.join("index");
    let home = Home::new();
    fs::create_dir_all(home.work().join("docs")).unwrap();
    std::os::unix::fs::symlink(&target, home.work().join("docs/skills.md")).unwrap();
    let out = home.run("gws generate-skills", "http://127.0.0.1:1");
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(!target.exists());
}

#[test]
fn a_later_page_too_large_to_tabulate_is_not_run_again() {
    let Some(server) = Server::new(|t| {
        if !t.contains("/drive/v3/files") {
            return None;
        }
        let body = if t.contains("pageToken") {
            let wide: Vec<String> = (0..2001).map(|i| format!("\"k{i}\":1")).collect();
            let mut rows = vec![format!("{{{}}}", wide.join(","))];
            rows.extend((0..2000).map(|_| "{}".to_string()));
            format!("{{\"files\":[{}]}}", rows.join(","))
        } else {
            r#"{"files":[{"id":"PAGE1"}],"nextPageToken":"two"}"#.to_string()
        };
        Some(discovery(&body))
    }) else {
        return;
    };
    let home = Home::new();
    let out = home.run("gws drive files list --page-all --format csv", &server.base);
    // Not 125: that would hand the command over and print the first page twice.
    assert_eq!(out.status.code(), Some(5), "{:?}", out.status);
    assert_eq!(out.stdout.windows(5).filter(|w| w == b"PAGE1").count(), 1);
}

#[test]
fn an_unknown_version_is_exit_4_as_gws_reports_it() {
    let Some(server) = Server::new(|t| t.contains("discovery").then(missing)) else {
        return;
    };
    let out = Home::bare().run("gws drive:v999 files list", &server.base);
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    // Recorded from gws 0.22.5, which needs the real Discovery service here.
    let message = "Failed to fetch Discovery Document for drive/v999: HTTP 404 Not Found (tried both standard and $discovery URLs)";
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{{\n  \"error\": {{\n    \"code\": 500,\n    \"message\": \"{message}\",\n    \"reason\": \"discoveryError\"\n  }}\n}}\n")
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!("error[discovery]: {message}\n")
    );
}

impl Home {
    /// An original gws where an install puts one; only there does Rush answer
    /// in its place. It is never run under `RUSH_TOOL_STRICT`.
    fn with_original(self) -> Home {
        let path = self.0.join("google-cloud-sdk/bin/gws");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "#!/bin/sh\nexit 99\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        self
    }
}

#[test]
fn what_the_original_will_run_needs_no_document() {
    let Some(server) = Server::new(|_| None) else {
        return;
    };
    let home = Home::bare().with_original();
    for command in [
        r#"gws drive files delete --params '{"fileId":"1"}'"#,
        r#"gws drive files delete --params '{"fileId":"1"}' --dry-run"#,
        "gws --api-version v3 drive --format json files create",
        "gws gmail users messages send --params '{}'",
        "gws drive +upload file.txt",
        "gws gmail +triage",
        "gws workflow +standup-report",
        "gws drive files list --json '{}'",
        "gws drive files list --upload=x",
        "gws drive files list --sanitize t",
        "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE=t gws drive files list",
    ] {
        let out = home.run(command, &server.base);
        assert_eq!(out.status.code(), Some(125), "{command}: {out:?}");
    }
    assert_eq!(server.take(), "");
    assert!(!home.cache().exists());

    // Reads and help are still answered here.
    let home = Home::new().with_original();
    for command in [
        "gws drive files list",
        "gws drive files delete --help",
        "gws drive +upload -h",
    ] {
        let out = home.run(command, &server.base);
        assert_eq!(out.status.code(), Some(0), "{command}: {out:?}");
    }
}

/// Runs `command` with a terminal as stdout, and returns what reached it.
fn on_terminal(mut command: Command) -> Vec<u8> {
    let (mut master, mut slave) = (0, 0);
    let null = std::ptr::null_mut();
    // SAFETY: openpty fills the two descriptors, which are owned below.
    let opened = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            null,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0);
    // SAFETY: both were just returned by openpty.
    let (mut master, slave) = unsafe {
        libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
        (fs::File::from_raw_fd(master), fs::File::from_raw_fd(slave))
    };
    let mut child = command.stdout(slave).spawn().unwrap();
    // The command holds the slave until it is dropped.
    drop(command);
    let mut out = Vec::new();
    // Reading ends with an error once the last writer is gone.
    let _ = master.read_to_end(&mut out);
    child.wait().unwrap();
    out
}

#[test]
fn help_on_a_terminal_carries_no_control_characters() {
    let home = Home::new();
    let doc = r#"{"name":"drive","resources":{"files":{"methods":{"list":{"httpMethod":"GET","path":"files","description":"one\u001b]0;title\u0007 two\r\u009b31m three\u202e"}}}}}"#;
    fs::write(home.cache().join("drive_v3.json"), doc).unwrap();
    for script in ["gws drive files --help", "gws drive files list --help"] {
        let out = on_terminal(home.command(script, "refused"));
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("three"), "{script}: {text:?}");
        for c in ['\u{1b}', '\u{7}', '\u{9b}', '\u{202e}'] {
            assert!(!text.contains(c), "{script}: {text:?}");
        }
    }
}

#[test]
fn the_cache_is_private() {
    let doc = drive_doc();
    let Some(server) = Server::new(move |t| t.contains("discovery").then(|| discovery(&doc)))
    else {
        return;
    };
    let home = Home::bare();
    let out = home.run("gws drive files list", &server.base);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&home.cache()), 0o700);
    assert_eq!(mode(&home.cache().join("drive_v3.json")), 0o600);
    assert_eq!(fs::read_dir(home.cache()).unwrap().count(), 1);
}

#[test]
fn a_download_over_a_file_leaves_it_private() {
    let Some(server) = Server::new(|t| {
        t.contains("/files").then(|| {
            (
                200,
                "application/pdf".into(),
                String::new(),
                b"new".to_vec(),
            )
        })
    }) else {
        return;
    };
    let home = Home::new();
    let file = home.work().join("f");
    fs::write(&file, "a much longer old text").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let get = r#"gws drive files get --params '{"fileId":"a","alt":"media"}' --output"#;
    let out = home.run(&format!("{get} f"), &server.base);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(fs::read(&file).unwrap(), b"new");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Neither a pipe nor a directory is written to.
    let fifo = std::ffi::CString::new(home.work().join("p").to_str().unwrap()).unwrap();
    // SAFETY: a valid C string.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    for target in ["p", "sub"] {
        let out = home.run(&format!("{get} {target}"), &server.base);
        assert_ne!(out.status.code(), Some(0), "{target}: {out:?}");
    }
    fs::remove_file(home.work().join("p")).unwrap();
}

#[test]
fn a_generated_skill_replaces_the_file_and_does_not_write_into_it() {
    let home = Home::new();
    let victim = home.0.join("victim");
    fs::write(&victim, "kept").unwrap();
    let skill = home.work().join("s/gws-shared");
    fs::create_dir_all(&skill).unwrap();
    fs::hard_link(&victim, skill.join("SKILL.md")).unwrap();
    let out = home.run(
        "gws generate-skills --filter shared --output-dir s",
        "refused",
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(fs::read_to_string(&victim).unwrap(), "kept");
    assert!(fs::read_to_string(skill.join("SKILL.md"))
        .unwrap()
        .starts_with("---\nname: gws-shared"));
    assert_eq!(fs::read_dir(&skill).unwrap().count(), 1);
}

/// Every helper here which starts rush must say where gws requests may go, so
/// that a test which forgets cannot reach Google.
#[test]
fn no_gws_test_can_leave_this_machine() {
    let mut probe = common::command(RUSH);
    common::isolated(&mut probe);
    assert!(probe
        .get_envs()
        .any(|(name, value)| { name == "RUSH_GWS_API_BASE" && value == Some("refused".as_ref()) }));
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files = vec![];
    for dir in [root.clone(), root.join("google"), root.join("common")] {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    let mut unguarded = Vec::new();
    for path in files {
        let text = fs::read_to_string(&path).unwrap();
        if !text.contains("\"gws ") && !path.ends_with("common/mod.rs") {
            continue;
        }
        let lines: Vec<&str> = text.lines().collect();
        for (at, line) in lines.iter().enumerate() {
            let starts =
                [concat!("Command::", "new"), "common::command"]
                    .iter()
                    .any(|constructor| {
                        ["RUSH", "rush_bin()", "bin", "shell"]
                            .iter()
                            .any(|arg| line.contains(&format!("{constructor}({arg})")))
                    });
            let near = lines[at..lines.len().min(at + 30)].join("\n");
            let guarded = near.contains("RUSH_GWS_API_BASE") || near.contains("isolated(");
            if starts && !guarded {
                unguarded.push(format!("{}:{}", path.display(), at + 1));
            }
        }
    }
    assert!(unguarded.is_empty(), "{unguarded:#?}");
}

#[test]
fn unsupported_gws_without_original_reports_reason_and_exits_3() {
    let Some(server) = Server::new(|_| None) else {
        return;
    };
    let home = Home::new();
    let run = |script: &str| {
        home.command(script, &server.base)
            .env_remove("RUSH_TOOL_STRICT")
            .output()
            .unwrap()
    };

    for (script, expected_part) in [
        (
            r#"gws drive files create --dry-run --json '{"name":"x"}'"#,
            "drive.files.create",
        ),
        (
            r#"gws drive files delete --params '{"fileId":"1"}'"#,
            "drive.files.delete",
        ),
        (
            "gws gmail +send --to a@example.com --subject hi --body hello",
            "+send",
        ),
        ("gws workflow +standup-report", "+standup-report"),
        (
            "gws drive files list --sanitize projects/p/locations/l/templates/t",
            "--sanitize",
        ),
        (
            "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE=t gws drive files list",
            "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE",
        ),
        (
            "GOOGLE_WORKSPACE_CLI_LOG=gws=debug gws drive files list",
            "GOOGLE_WORKSPACE_CLI_LOG",
        ),
        (
            "HTTPS_PROXY=http://127.0.0.1:1 gws drive files list",
            "HTTPS_PROXY",
        ),
    ] {
        let out = run(script);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{script}: {out:?}");
        assert!(out.stdout.is_empty(), "{script}: {out:?}");
        assert!(
            stderr.contains(expected_part),
            "{script}: expected {expected_part:?} in stderr: {stderr:?}"
        );
        assert!(
            stderr.contains("original gws"),
            "{script}: expected original gws hint in stderr: {stderr:?}"
        );
        assert!(
            !stderr.contains("command not found"),
            "{script}: must not look like command not found: {stderr:?}"
        );
    }

    // `.env` with gws settings also explains why the original is needed.
    fs::write(
        home.work().join(".env"),
        "GWS_SANITIZE_TEMPLATE=projects/p/locations/l/templates/t\n",
    )
    .unwrap();
    let out = run("gws drive files list");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(stderr.contains(".env"), "{stderr:?}");
    assert!(stderr.contains("original gws"), "{stderr:?}");
    assert!(!stderr.contains("command not found"), "{stderr:?}");
    fs::remove_file(home.work().join(".env")).unwrap();

    // Even without a Discovery cache, known unsupported writes/helpers exit 3, not 127.
    let bare = Home::bare();
    for (script, expected_part) in [
        (
            r#"gws drive files create --dry-run --json '{"name":"x"}'"#,
            "drive.files.create",
        ),
        (
            "gws gmail +send --to a@example.com --subject hi --body hello",
            "+send",
        ),
    ] {
        let out = bare
            .command(script, "refused")
            .env_remove("RUSH_TOOL_STRICT")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{script}: {out:?}");
        assert!(stderr.contains(expected_part), "{script}: {stderr:?}");
        assert!(stderr.contains("original gws"), "{script}: {stderr:?}");
        assert!(
            !stderr.contains("command not found"),
            "{script}: {stderr:?}"
        );
    }

    // Supported forms are unchanged without the original.
    let help = run("gws gmail +send --help");
    assert_eq!(help.status.code(), Some(0), "{help:?}");
    let read = run("gws drive files list");
    assert_eq!(read.status.code(), Some(0), "{read:?}");

    // RUSH_EXTERNAL=1 still requires the original binary (127 when absent).
    let ext = home
        .command(
            r#"gws drive files create --dry-run --json '{"name":"x"}'"#,
            &server.base,
        )
        .env_remove("RUSH_TOOL_STRICT")
        .env("RUSH_EXTERNAL", "1")
        .output()
        .unwrap();
    assert_eq!(ext.status.code(), Some(127), "{ext:?}");
}

#[test]
fn unsupported_gws_with_original_installed_still_hands_over() {
    let Some(server) = Server::new(|_| None) else {
        return;
    };
    let home = Home::new().with_original();
    let run = |script: &str| {
        home.command(script, &server.base)
            .env_remove("RUSH_TOOL_STRICT")
            .output()
            .unwrap()
    };
    for script in [
        r#"gws drive files create --dry-run --json '{"name":"x"}'"#,
        "gws gmail +send --to a@example.com --subject hi --body hello",
        "GOOGLE_WORKSPACE_CLI_LOG=gws=debug gws drive files list",
        "HTTPS_PROXY=http://127.0.0.1:1 gws drive files list",
    ] {
        let out = run(script);
        assert_eq!(out.status.code(), Some(99), "{script}: {out:?}");
    }
    assert_eq!(server.take(), "");

    // Supported forms remain native even when original gws is on PATH.
    assert_eq!(run("gws drive files list").status.code(), Some(0));
    assert_eq!(run("gws gmail +send --help").status.code(), Some(0));
}

#[test]
fn unsupported_gws_without_original_covers_prefix_shims_pipeline_and_cmdsub() {
    use std::os::unix::fs::symlink;

    let Some(server) = Server::new(|_| None) else {
        return;
    };
    let home = Home::new();
    let cmd = r#"gws drive files create --dry-run --json '{"name":"x"}'"#;
    let check_err = |label: &str, out: &Output, expected_part: &str| {
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{label}: {out:?}");
        assert!(
            stderr.contains(expected_part),
            "{label}: expected {expected_part:?} in stderr: {stderr:?}"
        );
        assert!(
            stderr.contains("original gws"),
            "{label}: expected original gws hint in stderr: {stderr:?}"
        );
        assert!(
            !stderr.contains("command not found"),
            "{label}: must not report command not found: {stderr:?}"
        );
    };

    // 1. Pipeline (first stage with pipefail, and second stage).
    let pipe_first = home
        .command(&format!("set -o pipefail; {cmd} | cat"), &server.base)
        .env_remove("RUSH_TOOL_STRICT")
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    check_err("pipeline first stage", &pipe_first, "drive.files.create");
    assert!(pipe_first.stdout.is_empty(), "{pipe_first:?}");

    let pipe_second = home
        .command(
            "echo hi | gws gmail +send --to a@example.com --subject hi --body hello",
            &server.base,
        )
        .env_remove("RUSH_TOOL_STRICT")
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    check_err("pipeline second stage", &pipe_second, "+send");

    // 2. Command substitution (plain fast path and temp-env path).
    let cmdsub_plain = home
        .command(
            &format!(r#"out=$({cmd}); rc=$?; printf 'rc=%d out=%s\n' "$rc" "$out""#),
            &server.base,
        )
        .env_remove("RUSH_TOOL_STRICT")
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&cmdsub_plain.stderr);
    assert_eq!(cmdsub_plain.status.code(), Some(0), "{cmdsub_plain:?}");
    assert_eq!(
        String::from_utf8_lossy(&cmdsub_plain.stdout),
        "rc=3 out=\n",
        "{cmdsub_plain:?}"
    );
    assert!(stderr.contains("drive.files.create"), "{stderr:?}");
    assert!(stderr.contains("original gws"), "{stderr:?}");
    assert!(!stderr.contains("command not found"), "{stderr:?}");

    let cmdsub_env = home
        .command(
            r#"out=$(GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE=t gws drive files list); rc=$?; printf 'rc=%d out=%s\n' "$rc" "$out""#,
            &server.base,
        )
        .env_remove("RUSH_TOOL_STRICT")
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&cmdsub_env.stderr);
    assert_eq!(cmdsub_env.status.code(), Some(0), "{cmdsub_env:?}");
    assert_eq!(
        String::from_utf8_lossy(&cmdsub_env.stdout),
        "rc=3 out=\n",
        "{cmdsub_env:?}"
    );
    assert!(
        stderr.contains("GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE"),
        "{stderr:?}"
    );
    assert!(stderr.contains("original gws"), "{stderr:?}");

    // 3. --agent-prefix (Claude Code invocation wrapper).
    let snap_dir = home.0.join("shell-snapshots");
    fs::create_dir_all(&snap_dir).unwrap();
    let snapshot = snap_dir.join("snapshot-zsh-1-gws.sh");
    fs::write(&snapshot, "# Snapshot file\nexport PATH='/usr/bin:/bin'\n").unwrap();
    let cwd_file = home.0.join("cwd-out");
    let inv = format!(
        "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL \
         NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
         {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
         {{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; }} >/dev/null 2>&1 || true && \
         eval '{}' < /dev/null && pwd -P >| {}",
        snapshot.display(),
        cmd.replace('\'', "'\"'\"'"),
        cwd_file.display()
    );
    let trace = home.0.join("prefix-trace");
    let mut prefix_cmd = common::command(RUSH);
    common::isolated(&mut prefix_cmd)
        .env("HOME", &home.0)
        .env("USER", "probe")
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("RUSH_GWS_API_BASE", &server.base)
        .env("RUSH_AGENT_TRACE", &trace)
        .env("GOOGLE_WORKSPACE_CLI_TOKEN", "fake-token")
        .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
        .current_dir(home.work())
        .stdin(Stdio::null())
        .args(["--agent-prefix", &inv]);
    let prefix_out = prefix_cmd.output().unwrap();
    check_err("--agent-prefix", &prefix_out, "drive.files.create");
    let trace_text = fs::read_to_string(&trace).unwrap_or_default();
    assert!(
        trace_text.starts_with("rush\t"),
        "expected --agent-prefix to run in rush, trace={trace_text:?}"
    );

    // 4. zsh / bash / sh shims.
    let shim_dir = home.0.join("shims");
    fs::create_dir_all(&shim_dir).unwrap();
    for name in ["zsh", "bash", "sh"] {
        symlink(RUSH, shim_dir.join(name)).unwrap();
    }
    let shim_path = format!("{}:/usr/bin:/bin", shim_dir.display());
    for name in ["zsh", "bash", "sh"] {
        let shim_trace = home.0.join(format!("shim-{name}-trace"));
        let shim_bin = shim_dir.join(name);
        let mut c = common::command(&shim_bin);
        common::isolated(&mut c)
            .env("HOME", &home.0)
            .env("USER", "probe")
            .env("PATH", &shim_path)
            .env("RUSH_SHIM_DIR", &shim_dir)
            .env("RUSH_AGENT_TRACE", &shim_trace)
            .env("LC_ALL", "C")
            .env("RUSH_GWS_API_BASE", &server.base)
            .env("GOOGLE_WORKSPACE_CLI_TOKEN", "fake-token")
            .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
            .current_dir(home.work())
            .stdin(Stdio::null())
            .args(["-c", cmd]);
        let out = c.output().unwrap();
        check_err(&format!("{name} shim"), &out, "drive.files.create");
        let trace_text = fs::read_to_string(&shim_trace).unwrap_or_default();
        assert!(
            trace_text.starts_with("rush\t"),
            "{name} shim should stay in rush, trace={trace_text:?}"
        );
    }
}
