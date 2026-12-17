//! `gws auth login` and `gws auth setup` (#39). Expected texts were captured
//! from gws 0.22.5 in a throwaway HOME with a fake `gcloud`. Accounts, clients
//! and tokens are fake, the key backend is `file`, every endpoint is a loopback
//! stand-in, and nothing opens a browser.
#![cfg(target_os = "macos")]
mod common;
use common::RUSH;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const DEAD: &str = "http://127.0.0.1:1";
const CLIENT_ID: &str = "id.apps.example";
const CLIENT_SECRET: &str = "fake-client-secret";
const AUTH: &str = "https://www.googleapis.com/auth/";

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rush-gws39-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Home(fs::canonicalize(dir).unwrap())
    }

    fn config(&self) -> PathBuf {
        self.0.join(".config/gws")
    }

    fn put(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let path = self.config().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        if name == ".encryption_key" {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        path
    }

    fn program(&self, name: &str, script: &str) {
        let bin = self.0.join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join(name), script).unwrap();
        fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn command(&self, script: &str, base: &str) -> Command {
        let mut c = Command::new(RUSH);
        common::isolated(&mut c)
            .env("HOME", &self.0)
            .env("USER", "probe")
            .env("PATH", self.0.join("bin"))
            .env("LC_ALL", "C")
            .env("RUSH_TOOL_STRICT", "1")
            .env("RUSH_DAEMON_DIR", self.0.join("daemon"))
            .env("RUSH_GWS_OAUTH_BASE", base)
            .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args(["-c", script]);
        c
    }

    /// Every file below HOME outside `bin`, with its mode.
    fn files(&self) -> BTreeMap<String, u32> {
        fn walk(root: &PathBuf, dir: PathBuf, out: &mut BTreeMap<String, u32>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.is_dir() {
                    walk(root, path, out);
                } else {
                    let name = path.strip_prefix(root).unwrap().display().to_string();
                    if !name.starts_with("bin/") && !name.starts_with("daemon") {
                        out.insert(name, meta.permissions().mode() & 0o777);
                    }
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.0, self.0.clone(), &mut out);
        out
    }

    fn decrypt(&self, name: &str) -> String {
        let key = fs::read_to_string(self.config().join(".encryption_key")).unwrap();
        let key = unbase64(key.trim());
        let data = fs::read(self.config().join(name)).unwrap();
        let mut body = data[12..].to_vec();
        let plain = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap())
            .open_in_place(
                Nonce::try_assume_unique_for_key(&data[..12]).unwrap(),
                Aad::empty(),
                &mut body,
            )
            .unwrap();
        String::from_utf8(plain.to_vec()).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn unbase64(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for b in text.trim_end_matches('=').bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            _ => 63,
        };
        acc = (acc << 6 | u32::from(v)) & 0xffffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// A loopback stand-in for Google. `route` answers by request target.
fn fake(
    route: impl Fn(&str) -> (u16, String) + Send + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let records = log.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                request.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            request.push('\n');
            request.push_str(&String::from_utf8_lossy(&body));
            let target = request.split_whitespace().nth(1).unwrap_or("").to_string();
            records.lock().unwrap().push(request);
            let (status, reply) = route(&target);
            let _ = write!(stream, "HTTP/1.1 {status} R\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
        }
    });
    (base, log)
}

fn google(target: &str) -> (u16, String) {
    let reply = match target {
        "/token" => {
            r#"{"access_token":"fake-access","refresh_token":"1//fake-refresh","expires_in":3599,"token_type":"Bearer"}"#
        }
        "/oauth2/v2/userinfo" => r#"{"email":"fake@example.com"}"#,
        _ => "{}",
    };
    (200, reply.into())
}

/// A running `gws auth login`, read up to the authorization URL.
struct Login {
    child: Child,
    stderr: BufReader<ChildStderr>,
    seen: String,
    url: String,
}

impl Login {
    fn start(mut command: Command) -> Self {
        Self::read(command.spawn().unwrap())
    }

    fn read(mut child: Child) -> Self {
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let (mut seen, mut url) = (String::new(), String::new());
        while url.is_empty() {
            let mut line = String::new();
            assert!(
                stderr.read_line(&mut line).unwrap() > 0,
                "no URL: {seen:?} {:?}",
                child.wait()
            );
            seen.push_str(&line);
            if let Some(found) = line.trim().strip_prefix("https://") {
                url = format!("https://{found}");
            }
        }
        // the blank line after the URL
        stderr.read_line(&mut seen).unwrap();
        Login {
            child,
            stderr,
            seen,
            url,
        }
    }

    fn param(&self, name: &str) -> String {
        let query = self.url.split_once('?').unwrap().1;
        query
            .split('&')
            .find_map(|p| p.strip_prefix(&format!("{name}=")))
            .unwrap_or_else(|| panic!("no {name} in {}", self.url))
            .to_string()
    }

    fn port(&self) -> u16 {
        let uri = self.param("redirect_uri");
        uri.strip_prefix("http://localhost:")
            .unwrap()
            .parse()
            .unwrap()
    }

    fn scopes(&self) -> Vec<String> {
        self.param("scope").split("%20").map(String::from).collect()
    }

    /// Send one request to the loopback listener and return its reply.
    fn visit(&self, target: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port())).unwrap();
        write!(stream, "GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    }

    fn approve(&self) -> String {
        self.visit(&format!("/?state={}&code=fake%2Fcode", self.param("state")))
    }

    /// Exit code, stdout, everything on stderr.
    fn finish(mut self) -> (i32, String, String) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("login did not end: {}", self.seen);
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.stderr.read_to_string(&mut self.seen).unwrap();
        let out = self.child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            self.seen,
        )
    }

    /// Refuse, so the process ends by itself (and records its coverage).
    fn stop(self) {
        let state = self.param("state");
        self.visit(&format!("/?error=access_denied&state={state}"));
        self.finish();
    }
}

fn with_client(home: &Home, script: &str, base: &str) -> Command {
    let mut c = home.command(script, base);
    c.env("GOOGLE_WORKSPACE_CLI_CLIENT_ID", CLIENT_ID)
        .env("GOOGLE_WORKSPACE_CLI_CLIENT_SECRET", CLIENT_SECRET);
    c
}

fn saved_client(id: &str, secret: &str, project: &str) -> String {
    format!(
        r#"{{
  "installed": {{
    "client_id": "{id}",
    "client_secret": "{secret}",
    "project_id": "{project}",
    "auth_uri": "https://accounts.google.com/o/oauth2/auth",
    "token_uri": "https://oauth2.googleapis.com/token",
    "auth_provider_x509_cert_url": "https://www.googleapis.com/oauth2/v1/certs",
    "redirect_uris": [
      "http://localhost"
    ]
  }}
}}"#
    )
}

fn scopes(names: &[&str]) -> Vec<String> {
    names
        .iter()
        .map(|n| match *n {
            "openid" => n.to_string(),
            n if n.contains(':') => n.to_string(),
            n => format!("{AUTH}{n}"),
        })
        .collect()
}

const IDENTITY: [&str; 3] = ["openid", "userinfo.email", "userinfo.profile"];
const MINIMAL: [&str; 7] = [
    "drive",
    "spreadsheets",
    "gmail.modify",
    "calendar",
    "documents",
    "presentations",
    "tasks",
];

fn with_identity(names: &[&str]) -> Vec<String> {
    scopes(&[names, &IDENTITY[..]].concat())
}

fn success(home: &Home, scopes: &[String]) -> String {
    let list: Vec<String> = scopes.iter().map(|s| format!("    \"{s}\"")).collect();
    format!(
        "{{\n  \"account\": \"fake@example.com\",\n  \"credentials_file\": \"{}\",\n  \"encryption\": \"AES-256-GCM (key in OS keyring or local `.encryption_key`; set GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=file for headless)\",\n  \"message\": \"Authentication successful. Encrypted credentials saved.\",\n  \"scopes\": [\n{}\n  ],\n  \"status\": \"success\"\n}}\n",
        home.config().join("credentials.enc").display(),
        list.join(",\n")
    )
}

fn error(code: u16, reason: &str, message: &str) -> String {
    let message = message.replace('\n', "\\n").replace('"', "\\\"");
    format!(
        "{{\n  \"error\": {{\n    \"code\": {code},\n    \"message\": \"{message}\",\n    \"reason\": \"{reason}\"\n  }}\n}}\n"
    )
}

const CREDENTIALS: &str = "{\n  \"client_id\": \"id.apps.example\",\n  \"client_secret\": \"fake-client-secret\",\n  \"refresh_token\": \"1//fake-refresh\",\n  \"type\": \"authorized_user\"\n}";

#[test]
fn login_saves_what_the_original_saves() {
    let home = Home::new();
    let (base, log) = fake(google);
    home.put("token_cache.json", "stale");
    home.put("sa_token_cache.json", "stale");
    let login = Login::start(with_client(&home, "gws auth login", &base));
    let url = format!(
        "https://accounts.google.com/o/oauth2/auth?scope={}&access_type=offline&redirect_uri=http://localhost:{}&response_type=code&client_id={CLIENT_ID}&prompt=select_account+consent&state={}&code_challenge={}&code_challenge_method=S256",
        with_identity(&MINIMAL).join("%20"),
        login.port(),
        login.param("state"),
        login.param("code_challenge"),
    );
    assert_eq!(login.url, url);
    assert!(login.param("state").len() >= 32);
    assert!(
        !home.config().join("credentials.enc").exists(),
        "nothing before the callback"
    );
    let (challenge, port) = (login.param("code_challenge"), login.port());
    let reply = login.approve();
    assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{reply}");
    assert!(reply.ends_with(
        "<html><body><h1>Success!</h1><p>You may now close this window.</p></body></html>"
    ));
    let (code, stdout, stderr) = login.finish();
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout, success(&home, &with_identity(&MINIMAL)));
    assert_eq!(
        stderr,
        format!("Open this URL in your browser to authenticate:\n\n  {url}\n\nUsing keyring backend: file\n")
    );
    assert_eq!(home.decrypt("credentials.enc"), CREDENTIALS);
    assert_eq!(
        fs::read_to_string(home.config().join("client_secret.json")).unwrap(),
        saved_client(CLIENT_ID, CLIENT_SECRET, "")
    );
    let files: Vec<(String, u32)> = home.files().into_iter().collect();
    assert_eq!(
        files,
        [
            ".config/gws/.encryption_key",
            ".config/gws/client_secret.json",
            ".config/gws/credentials.enc",
        ]
        .map(|n| (n.to_string(), 0o600))
    );

    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[0].starts_with("POST /token "), "{}", log[0]);
    let body = log[0].split_once("\n\n").unwrap().1;
    let fields: BTreeMap<&str, &str> = body
        .split('&')
        .map(|p| p.split_once('=').unwrap())
        .collect();
    assert_eq!(fields["client_id"], CLIENT_ID);
    assert_eq!(fields["client_secret"], CLIENT_SECRET);
    assert_eq!(fields["code"], "fake%2Fcode");
    assert_eq!(fields["grant_type"], "authorization_code");
    assert_eq!(
        fields["redirect_uri"],
        format!("http%3A%2F%2Flocalhost%3A{port}")
    );
    let verifier = fields["code_verifier"];
    assert!(verifier.len() >= 43);
    let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
    assert_eq!(unbase64(&challenge), digest.as_ref());
    assert!(!challenge.contains(['=', '+', '/']));
    assert!(log[1].starts_with("GET /oauth2/v2/userinfo "));
    assert!(log[1].contains("Authorization: Bearer fake-access"));
}

/// Both directions: the original reads what Rush saved. Runs only when
/// RUSH_GWS_REFERENCE names a gws 0.22.5 binary.
#[test]
fn the_original_reads_the_login() {
    let Some(gws) = std::env::var_os("RUSH_GWS_REFERENCE") else {
        common::skipped("RUSH_GWS_REFERENCE does not name gws 0.22.5");
        return;
    };
    let home = Home::new();
    let (base, _) = fake(google);
    let login = Login::start(with_client(&home, "gws auth login", &base));
    login.approve();
    assert_eq!(login.finish().0, 0);
    let out = Command::new(gws)
        .env_clear()
        .env("HOME", &home.0)
        .env("PATH", "")
        .env("HTTPS_PROXY", DEAD)
        .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
        .current_dir(&home.0)
        .args(["auth", "export", "--unmasked"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{CREDENTIALS}\n")
    );
}

#[test]
fn scope_flags_choose_what_the_original_chooses() {
    let full = [&MINIMAL[..], &["pubsub", "cloud-platform"]].concat();
    for (args, expected) in [
        ("", with_identity(&MINIMAL)),
        ("--full", with_identity(&full)),
        (
            "--readonly -s drive,sheets",
            with_identity(&["drive.readonly", "spreadsheets.readonly"]),
        ),
        ("--services=Drive", with_identity(&["drive"])),
        (
            "--full --services docs",
            with_identity(&["documents", "cloud-platform"]),
        ),
        (
            "--scopes 'a:x, b:y ,,https://www.googleapis.com/auth/gmail.metadata,https://mail.google.com/'",
            with_identity(&["a:x", "b:y", "https://mail.google.com/"]),
        ),
        ("--scopes=openid", scopes(&["openid", "userinfo.email", "userinfo.profile"])),
    ] {
        let home = Home::new();
        let login = Login::start(with_client(&home, &format!("gws auth login {args}"), DEAD));
        assert_eq!(login.scopes(), expected, "{args}");
        login.stop();
    }
}

#[test]
fn scope_text_cannot_add_url_parameters() {
    let home = Home::new();
    let login = Login::start(with_client(
        &home,
        "gws auth login --scopes 'x:a&redirect_uri=http://evil.invalid#'",
        DEAD,
    ));
    assert_eq!(
        login.url.matches("redirect_uri=").count(),
        1,
        "{}",
        login.url
    );
    assert!(!login.url.contains('#'));
    login.stop();
}

#[test]
fn services_outside_the_fixed_list_use_their_discovery_scopes() {
    let home = Home::new();
    let (base, log) = fake(|target| match target {
        "/discovery/v1/apis/people/v1/rest" => (
            200,
            format!(
                r#"{{"auth":{{"oauth2":{{"scopes":{{"{AUTH}contacts":{{}},"{AUTH}contacts.readonly":{{}},"{AUTH}chat.bot":{{}}}}}}}}}}"#
            ),
        ),
        "/$discovery/rest?version=v1" => (
            200,
            format!(r#"{{"auth":{{"oauth2":{{"scopes":{{"{AUTH}forms.body":{{}}}}}}}}}}"#),
        ),
        _ => (404, "{}".into()),
    });
    let login = Login::start(with_client(
        &home,
        "gws auth login --readonly -s people,nonsense",
        &base,
    ));
    assert_eq!(login.scopes(), with_identity(&["contacts.readonly"]));
    login.stop();
    assert!(home.config().join("cache/people_v1.json").exists());

    // The cache answers now; `forms` needs the second address.
    log.lock().unwrap().clear();
    let login = Login::start(with_client(&home, "gws auth login -s people,forms", &base));
    assert_eq!(
        login.scopes(),
        with_identity(&["contacts", "contacts.readonly", "forms.body"])
    );
    login.stop();
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log.iter().all(|r| !r.contains("Authorization")));
}

#[test]
fn a_saved_client_needs_no_environment() {
    let home = Home::new();
    let text = saved_client("saved-id", "saved-secret", "proj");
    home.put("client_secret.json", &text);
    let login = Login::start(home.command("gws auth login", DEAD));
    assert_eq!(login.param("client_id"), "saved-id");
    login.stop();
    assert_eq!(
        fs::read_to_string(home.config().join("client_secret.json")).unwrap(),
        text
    );
}

#[test]
fn login_without_a_client_says_how_to_get_one() {
    for broken in [None, Some(r#"{"installed":{}}"#)] {
        let home = Home::new();
        if let Some(text) = broken {
            home.put("client_secret.json", text);
        }
        let message = format!(
            "No OAuth client configured.\n\nEither:\n  1. Run `gws auth setup` to configure a GCP project and OAuth client\n  2. Download client_secret.json from Google Cloud Console and save it to:\n     {}\n  3. Set env vars: GOOGLE_WORKSPACE_CLI_CLIENT_ID and GOOGLE_WORKSPACE_CLI_CLIENT_SECRET",
            home.config().join("client_secret.json").display()
        );
        let out = home.command("gws auth login", DEAD).output().unwrap();
        check(
            &out,
            2,
            &error(401, "authError", &message),
            &format!("error[auth]: {message}\n"),
        );
    }
}

fn check(out: &Output, code: i32, stdout: &str, stderr: &str) {
    assert_eq!(
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).as_ref(),
            String::from_utf8_lossy(&out.stderr).as_ref()
        ),
        (Some(code), stdout, stderr)
    );
}

#[test]
fn the_listener_is_local_only_and_waits_for_the_right_state() {
    let home = Home::new();
    let (base, log) = fake(google);
    let login = Login::start(with_client(&home, "gws auth login", &base));
    let lsof = Command::new("/usr/sbin/lsof")
        .args(["-a", "-nP", "-iTCP", "-sTCP:LISTEN", "-p"])
        .arg(login.child.id().to_string())
        .output()
        .unwrap();
    let listening = String::from_utf8_lossy(&lsof.stdout);
    let port = login.port();
    let mut names: Vec<&str> = listening
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().rev().nth(1))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [format!("127.0.0.1:{port}"), format!("[::1]:{port}")],
        "{listening}"
    );
    let state = login.param("state");
    for target in [
        "/favicon.ico".to_string(),
        "/?code=stolen".into(),
        "/?code=stolen&state=wrong".into(),
        format!("/?code=stolen&state={state}x"),
        format!("/other?code=stolen&state={state}"),
        format!("/?state={state}"),
        "/?error=access_denied&state=wrong".into(),
    ] {
        let reply = login.visit(&target);
        assert!(
            reply.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "{target}: {reply}"
        );
    }
    // A connection that says nothing does not end the wait either.
    drop(TcpStream::connect(("::1", port)).unwrap());
    assert!(log.lock().unwrap().is_empty());
    login.approve();
    let (code, _, stderr) = login.finish();
    assert_eq!(code, 0, "{stderr}");
}

fn failed_login(token: (u16, &'static str)) -> (Home, i32, String, String) {
    let home = Home::new();
    let (base, _) = fake(move |_| (token.0, token.1.into()));
    let login = Login::start(with_client(&home, "gws auth login", &base));
    login.approve();
    let (code, stdout, stderr) = login.finish();
    (home, code, stdout, stderr)
}

#[test]
fn a_failed_exchange_saves_no_credentials() {
    for (token, message) in [
        (
            (400, r#"{"error":"invalid_grant"}"#),
            r#"Token exchange failed with status 400 Bad Request: {"error":"invalid_grant"}"#,
        ),
        (
            (401, "no"),
            "Token exchange failed with status 401 Unauthorized: no",
        ),
        (
            (200, r#"{"access_token":"fake-access"}"#),
            "OAuth flow completed but no refresh token was returned. Ensure the OAuth consent screen includes 'offline' access.",
        ),
        (
            (200, "not json"),
            "Failed to parse token response: error decoding response body",
        ),
    ] {
        let (home, code, stdout, stderr) = failed_login(token);
        assert_eq!(code, 2, "{stderr}");
        assert_eq!(stdout, error(401, "authError", message));
        assert!(stderr.ends_with(&format!("error[auth]: {message}\n")), "{stderr}");
        let left: Vec<String> = home.files().into_keys().collect();
        assert_eq!(left, [".config/gws/client_secret.json"]);
    }

    let home = Home::new();
    let login = Login::start(with_client(&home, "gws auth login", DEAD));
    login.approve();
    let (code, stdout, _) = login.finish();
    let message = "Failed to send token request: error sending request for url (https://oauth2.googleapis.com/token)";
    assert_eq!((code, stdout), (2, error(401, "authError", message)));
}

#[test]
fn a_refusal_or_silence_ends_the_login_without_credentials() {
    let home = Home::new();
    let login = Login::start(with_client(&home, "gws auth login", DEAD));
    let state = login.param("state");
    login.visit(&format!("/?error=access_denied&state={state}"));
    let (code, stdout, _) = login.finish();
    let message = "OAuth flow failed: access_denied";
    assert_eq!((code, stdout), (2, error(401, "authError", message)));

    let home = Home::new();
    let mut command = with_client(&home, "gws auth login", DEAD);
    command.env("RUSH_GWS_LOGIN_TIMEOUT_MS", "300");
    let (code, stdout, _) = Login::start(command).finish();
    let message = "OAuth flow failed: timed out waiting for the browser";
    assert_eq!((code, stdout), (2, error(401, "authError", message)));
    let left: Vec<String> = home.files().into_keys().collect();
    assert_eq!(left, [".config/gws/client_secret.json"]);
}

#[test]
fn an_interrupted_login_leaves_no_credentials() {
    let home = Home::new();
    let login = Login::start(with_client(&home, "gws auth login", DEAD));
    let port = login.port();
    unsafe { libc::kill(login.child.id() as i32, libc::SIGINT) };
    let (code, stdout, _) = login.finish();
    assert_ne!(code, 0);
    assert_eq!(stdout, "");
    let left: Vec<String> = home.files().into_keys().collect();
    assert_eq!(left, [".config/gws/client_secret.json"]);
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
}

#[test]
fn an_unusable_key_file_is_kept_and_reported() {
    let home = Home::new();
    home.put(".encryption_key", "not a key");
    let (base, _) = fake(google);
    let login = Login::start(with_client(&home, "gws auth login", &base));
    login.approve();
    let (code, stdout, _) = login.finish();
    let message = "Failed to encrypt credentials: key file exists but is corrupt";
    assert_eq!((code, stdout), (2, error(401, "authError", message)));
    assert_eq!(
        fs::read_to_string(home.config().join(".encryption_key")).unwrap(),
        "not a key"
    );
    assert!(!home.config().join("credentials.enc").exists());
}

#[test]
fn the_url_is_shown_while_login_waits_in_pipelines_and_substitutions() {
    for script in [
        "gws auth login | /bin/cat",
        "x=$(gws auth login); printf '%s\\n' \"$x\"",
    ] {
        let home = Home::new();
        let (base, _) = fake(google);
        let login = Login::start(with_client(&home, script, &base));
        login.approve();
        let (code, stdout, stderr) = login.finish();
        assert_eq!(code, 0, "{script}: {stderr}");
        assert_eq!(stdout, success(&home, &with_identity(&MINIMAL)), "{script}");
    }
}

#[test]
fn unsupported_forms_are_left_to_the_original() {
    let home = Home::new();
    for script in [
        "gws auth login --bogus",
        "gws auth login --readonly --full",
        "gws auth login --scopes a --readonly",
        "gws auth login --full --full",
        "gws auth login --scopes",
        "gws auth login -s",
        "gws auth login extra",
        "gws auth login --help",
        "gws auth setup --bogus",
        "gws auth setup --project",
        "gws auth setup --dry-run --dry-run",
        "gws auth setup -h",
        "gws auth setup --project=-x",
        "gws auth setup --project -x",
        "gws auth setup extra",
        "HTTPS_PROXY=http://127.0.0.1:1 gws auth login",
        "HTTPS_PROXY=http://127.0.0.1:1 gws auth setup --dry-run",
        "GOOGLE_WORKSPACE_CLI_LOG=gws=debug gws auth login",
    ] {
        let out = with_client(&home, script, DEAD).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{script}: {out:?}");
    }
    fs::write(
        home.0.join(".env"),
        "GOOGLE_WORKSPACE_CLI_CONFIG_DIR=elsewhere\n",
    )
    .unwrap();
    let out = with_client(&home, "gws auth login", DEAD).output().unwrap();
    assert_eq!(out.status.code(), Some(125));
    assert!(!home.config().exists());
}

/// Records each call, and answers like the parts of `gcloud` that setup uses.
/// Marker files in HOME change the answers.
const GCLOUD: &str = r#"#!/bin/sh
echo "$CLOUDSDK_CORE_DISABLE_PROMPTS|$*" >> "$HOME/calls"
case "$1 $2" in
"config get-value")
  if [ "$3" = account ]; then
    if [ -e "$HOME/noacct" ]; then echo "(unset)"; else echo me@example.com; fi
  elif [ ! -e "$HOME/noproj" ]; then echo cur-proj; fi ;;
"auth login") echo LOGIN-OUT; [ -e "$HOME/badlogin" ] && exit 1; [ -e "$HOME/nologin" ] || /bin/mv "$HOME/noacct" "$HOME/was-noacct" ;;
"auth list") printf 'me@example.com\tACTIVE\nother@example.com\t\n' ;;
"auth print-access-token") [ -e "$HOME/notoken" ] && exit 1; echo fake-gcloud-token ;;
"projects list") [ -e "$HOME/nolist" ] && exit 1; printf 'cur-proj\tCurrent\nsecond-proj\tSecond\n' ;;
"projects create")
  case "$3" in
  tos-proj) echo "ERROR: Callers must accept Terms of Service" >&2; exit 1 ;;
  bad) echo "ERROR: argument PROJECT_ID: Bad value [bad]" >&2; exit 1 ;;
  taken-proj) echo "ERROR: project ID is already in use" >&2; exit 1 ;;
  other-proj) echo "ERROR: something else" >&2; exit 1 ;;
  plain-proj) echo "no marker" >&2; exit 1 ;;
  silent-proj) exit 1 ;;
  esac ;;
"services list") echo '[{"config":{"name":"drive.googleapis.com"}}]' ;;
"services enable")
  [ "$3" = vault.googleapis.com ] && { echo "ERROR: nope" >&2; exit 1; }
  [ "$3" = meet.googleapis.com ] && exit 2 ;;
"config set") [ -e "$HOME/badset" ] && exit 1; [ -e "$HOME/badaccount" ] && [ "$3" = account ] && exit 1 ;;
esac
exit 0
"#;

const APIS: [&str; 22] = [
    "drive",
    "sheets",
    "gmail",
    "calendar-json",
    "docs",
    "slides",
    "tasks",
    "people",
    "chat",
    "vault",
    "groupssettings",
    "reseller",
    "licensing",
    "script",
    "admin",
    "classroom",
    "cloudidentity",
    "alertcenter",
    "forms",
    "keep",
    "meet",
    "pubsub",
];

fn setup(args: &str, marks: &[&str], base: &str) -> (Home, Output, Vec<String>) {
    let home = Home::new();
    home.program("gcloud", GCLOUD);
    for mark in marks {
        fs::write(home.0.join(mark), "").unwrap();
    }
    let out = home
        .command(&format!("gws auth setup {args}"), base)
        .output()
        .unwrap();
    let calls = calls(&home);
    (home, out, calls)
}

fn calls(home: &Home) -> Vec<String> {
    fs::read_to_string(home.0.join("calls"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

fn dry_run_stdout(home: &Home, project: &str, login: bool) -> String {
    let apis: Vec<String> = APIS
        .iter()
        .map(|a| format!("    \"{a}.googleapis.com\""))
        .collect();
    let next = if login {
        "Setup complete! Starting `gws auth login`..."
    } else {
        "Setup complete! Run `gws auth login` to authenticate."
    };
    format!(
        "{{\n  \"account\": \"me@example.com\",\n  \"apis_would_enable\": [\n{}\n  ],\n  \"message\": \"No changes were made. Run `gws auth login` to authenticate.\",\n  \"project\": \"{project}\",\n  \"status\": \"dry_run\"\n}}\n{{\n  \"account\": \"me@example.com\",\n  \"apis_enabled\": 0,\n  \"apis_failed\": [],\n  \"apis_skipped\": 0,\n  \"client_config\": \"{}\",\n  \"message\": \"{next}\",\n  \"project\": \"{project}\",\n  \"status\": \"success\"\n}}\n",
        apis.join(",\n"),
        home.config().join("client_secret.json").display()
    )
}

const BANNER: &str = "\u{1f3c3} DRY RUN \u{2014} no changes will be made\n\n";
const STEP1: &str = "Step 1/6: Checking for gcloud CLI...\n  \u{2713} gcloud CLI found\n";
const STEP2: &str =
    "Step 2/6: Checking authentication...\n  \u{2713} Authenticated as me@example.com\n";

fn dry_run_tail(message: &str) -> String {
    let apis: String = APIS
        .iter()
        .map(|a| format!("  - {a}.googleapis.com\n"))
        .collect();
    format!("Step 4/5: Would enable 22 APIs:\n{apis}Step 5/5: Would configure OAuth credentials (Consent + Client)\n\n\n\u{2705} {message}\n")
}

#[test]
fn setup_dry_run_matches_and_changes_nothing() {
    let (home, out, calls) = setup("--dry-run", &[], DEAD);
    check(
        &out,
        0,
        &dry_run_stdout(&home, "cur-proj", false),
        &format!(
            "{BANNER}{STEP1}{STEP2}Step 3/6: Using current project: cur-proj\n{}",
            dry_run_tail("Setup complete! Run `gws auth login` to authenticate.")
        ),
    );
    assert_eq!(
        calls,
        [
            "|version",
            "1|config get-value account",
            "1|config get-value project"
        ]
    );
    assert!(!home.config().exists());

    let (home, out, calls) = setup("--project=abc --dry-run", &["noacct"], DEAD);
    check(
        &out,
        0,
        &format!("LOGIN-OUT\n{}", dry_run_stdout(&home, "abc", false)),
        &format!(
            "{BANNER}{STEP1}Step 2/6: Checking authentication...\n  \u{2192} Not logged in. Running gcloud auth login...\nStep 3/6: Project set to abc\n{}",
            dry_run_tail("Setup complete! Run `gws auth login` to authenticate.")
        ),
    );
    assert_eq!(
        calls,
        [
            "|version",
            "1|config get-value account",
            "1|auth login",
            "1|config get-value account"
        ]
    );
}

#[test]
fn setup_dry_run_with_login_goes_on_to_login() {
    let (home, out, _) = setup("--dry-run --project p-1 --login", &[], DEAD);
    let message = format!(
        "No OAuth client configured.\n\nEither:\n  1. Run `gws auth setup` to configure a GCP project and OAuth client\n  2. Download client_secret.json from Google Cloud Console and save it to:\n     {}\n  3. Set env vars: GOOGLE_WORKSPACE_CLI_CLIENT_ID and GOOGLE_WORKSPACE_CLI_CLIENT_SECRET",
        home.config().join("client_secret.json").display()
    );
    check(
        &out,
        2,
        &format!(
            "{}{}",
            dry_run_stdout(&home, "p-1", true),
            error(401, "authError", &message)
        ),
        &format!(
            "{BANNER}{STEP1}{STEP2}Step 3/6: Project set to p-1\n{}error[auth]: {message}\n",
            dry_run_tail("Setup complete! Starting `gws auth login`...")
        ),
    );
}

#[test]
fn setup_errors_match() {
    let (_h, out, _) = setup("--dry-run", &["noproj"], DEAD);
    let message =
        "No GCP project configured. Use --project <id> or run `gcloud config set project <id>`";
    check(
        &out,
        3,
        &error(400, "validationError", message),
        &format!("{BANNER}{STEP1}{STEP2}error[validation]: {message}\n"),
    );

    let home = Home::new();
    let out = home
        .command("gws auth setup --dry-run", DEAD)
        .output()
        .unwrap();
    let message = "gcloud CLI not found. Install it from https://cloud.google.com/sdk/docs/install";
    check(
        &out,
        3,
        &error(400, "validationError", message),
        &format!("{BANNER}error[validation]: {message}\n"),
    );

    let (_h, out, calls) = setup("--project=abc", &["badset"], DEAD);
    let message = "Failed to set project to 'abc'";
    check(
        &out,
        3,
        &error(400, "validationError", message),
        &format!("{STEP1}{STEP2}error[validation]: {message}\n"),
    );
    assert_eq!(calls.last().unwrap(), "1|config set project abc");

    let (_h, out, calls) = setup("", &["noacct", "nologin"], DEAD);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout)
        .contains("Authentication failed \u{2014} no active account"));
    assert_eq!(calls.len(), 4);

    let (_h, out, _) = setup("--project=abc", &["notoken"], DEAD);
    let message = "Failed to get gcloud access token. Run `gcloud auth login` first.";
    check(
        &out,
        2,
        &error(401, "authError", message),
        &format!("{STEP1}{STEP2}Step 3/6: Project set to abc\n\n  \u{26a0}  vault.googleapis.com \u{2014} ERROR: nope\n  \u{26a0}  meet.googleapis.com \u{2014} gcloud services enable failed (exit code Some(2))\n\nerror[auth]: {message}\n"),
    );
}

#[test]
fn setup_calls_gcloud_in_the_originals_order() {
    let (base, log) = fake(google);
    let (home, out, calls) = setup("--project=abc", &[], &base);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let creds = "https://console.cloud.google.com/apis/credentials";
    assert!(stdout.contains("OAuth client creation requires manual setup"));
    assert!(stdout.contains(&format!("{creds}/consent?project=abc")));
    assert!(stdout.contains(&format!(
        "and save it to: {}",
        home.config().join("client_secret.json").display()
    )));
    assert_eq!(
        &calls[..4],
        [
            "|version",
            "1|config get-value account",
            "1|config set project abc",
            "1|services list --enabled --project abc --format=json",
        ]
    );
    let mut enabled: Vec<&str> = calls[4..calls.len() - 1]
        .iter()
        .map(String::as_str)
        .collect();
    enabled.sort();
    let mut expected: Vec<String> = APIS[1..]
        .iter()
        .map(|a| format!("1|services enable {a}.googleapis.com --project abc"))
        .collect();
    expected.sort();
    assert_eq!(enabled, expected, "drive is already enabled");
    assert_eq!(calls.last().unwrap(), "1|auth print-access-token");

    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(
        log[0].starts_with("GET /v1/projects/abc/brands "),
        "{}",
        log[0]
    );
    assert!(
        log[1].starts_with("POST /v1/projects/abc/brands "),
        "{}",
        log[1]
    );
    assert!(log
        .iter()
        .all(|r| r.contains("Authorization: Bearer fake-gcloud-token")));
    assert!(log[1].ends_with(r#"{"applicationTitle":"gws CLI","supportEmail":"me@example.com"}"#));
}

#[test]
fn an_existing_consent_screen_is_not_created_again() {
    let (base, log) = fake(|_| (200, r#"{"brands":[{}]}"#.into()));
    let (_h, out, _) = setup("--project=abc", &[], &base);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(log.lock().unwrap().len(), 1);
}

/// An installed gws Rush recognizes as the original: only those in the usual
/// install directories are intercepted at all.
fn install_original(home: &Home, command: &mut Command) {
    let dir = home.0.join("google-cloud-sdk/bin");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("gws"), "#!/bin/sh\necho original \"$@\"\n").unwrap();
    fs::set_permissions(dir.join("gws"), fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", dir.display(), home.0.join("bin").display());
    command.env("PATH", path).env_remove("RUSH_TOOL_STRICT");
}

/// Setup or login with a caller at the terminal, stood in for by a debug
/// switch; answers come from `input`.
fn interactive(home: &Home, script: &str, base: &str, input: &str) -> Output {
    let mut child = home
        .command(script, base)
        .env("RUSH_GWS_INTERACTIVE", "1")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn interactive_setup_saves_the_typed_client() {
    let home = Home::new();
    home.program("gcloud", GCLOUD);
    let (base, _) = fake(google);
    // account 3 = other@, project 4 = second-proj, APIs 1 and 2,
    // client id and secret, then no login
    let out = interactive(
        &home,
        "gws auth setup",
        &base,
        "3\n4\n1 2\ntyped-id\ntyped-secret\nmaybe\nn\n",
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("\"account\": \"other@example.com\""),
        "{stdout}"
    );
    assert!(stdout.contains("\"project\": \"second-proj\""));
    assert!(stdout.contains("\"apis_enabled\": 1,\n"));
    assert!(stdout.contains("\"apis_skipped\": 1,\n"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Please answer 'y' or 'n'."));
    assert_eq!(
        fs::read_to_string(home.config().join("client_secret.json")).unwrap(),
        saved_client("typed-id", "typed-secret", "second-proj")
    );
    let calls = calls(&home);
    for expected in [
        "1|config set account other@example.com",
        "1|projects list --format=value(projectId,name) --sort-by=projectId",
        "1|config set project second-proj",
        "1|services enable sheets.googleapis.com --project second-proj",
    ] {
        assert!(calls.iter().any(|c| c == expected), "{expected}: {calls:?}");
    }
}

#[test]
fn interactive_setup_can_create_or_type_a_project() {
    // a new account, then "create": each refusal is explained, then success;
    // the current account's project list failing is not fatal
    let (base, _) = fake(google);
    let home = Home::new();
    home.program("gcloud", GCLOUD);
    fs::write(home.0.join("noacct"), "").unwrap();
    fs::write(home.0.join("nolist"), "").unwrap();
    let out = interactive(
        &home,
        "gws auth setup",
        &base,
        "1\n1\n\ntos-proj\nbad\ntaken-proj\nother-proj\nplain-proj\nsilent-proj\nnew-proj\n\ni\ns\nn\n",
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    for explained in [
        "has not accepted Google Cloud Terms of Service",
        "the project ID format is invalid",
        "the ID is already in use",
        "ERROR: something else",
        "gcloud error:\nno marker",
        "Failed to create project 'silent-proj'. Enter",
    ] {
        assert!(stderr.contains(explained), "{explained}: {stderr}");
    }
    assert!(calls(&home).contains(&"1|config set project new-proj".to_string()));

    let home = Home::new();
    home.program("gcloud", GCLOUD);
    let out = interactive(
        &home,
        "gws auth setup",
        &base,
        "2\n2\ntyped-proj\n\ni\ns\nn\n",
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(calls(&home).contains(&"1|config set project typed-proj".to_string()));
}

#[test]
fn interactive_setup_stops_when_cancelled() {
    for (input, message) in [
        ("q\n", "Setup cancelled"),
        ("", "Setup cancelled"),
        ("3\nq\n", "Setup cancelled"),
        ("3\n2\n\n", "Project entry cancelled by user"),
        ("3\n3\nq\n", "Setup cancelled"),
        ("3\n3\n\nq\n", "Setup cancelled"),
        ("3\n3\n\n\n", "Client ID cannot be empty"),
        ("3\n3\n\ni\n\n", "Client Secret cannot be empty"),
    ] {
        let (base, _) = fake(google);
        let home = Home::new();
        home.program("gcloud", GCLOUD);
        let out = interactive(&home, "gws auth setup", &base, input);
        assert_eq!(out.status.code(), Some(3), "{input:?}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(message),
            "{input:?}: {out:?}"
        );
        assert!(!home.config().join("client_secret.json").exists());
    }
}

#[test]
fn interactive_login_offers_the_scope_list() {
    for (input, expected) in [
        ("\n", vec!["drive", "cloud-platform"]),
        ("9x\n0\n2 8\n", vec!["spreadsheets", "pubsub"]),
        ("a\n", vec!["drive", "pubsub"]),
    ] {
        let home = Home::new();
        let mut command = with_client(&home, "gws auth login", DEAD);
        command
            .env("RUSH_GWS_INTERACTIVE", "1")
            .stdin(Stdio::piped());
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let login = Login::read(child);
        for name in expected {
            assert!(
                login.url.contains(&format!("{AUTH}{name}%20")),
                "{input:?}: {}",
                login.url
            );
        }
        login.stop();
    }
}

#[test]
fn interactive_screens_stay_with_an_installed_original() {
    let home = Home::new();
    home.program("gcloud", GCLOUD);
    for script in ["gws auth setup", "gws auth login"] {
        let mut command = with_client(&home, script, DEAD);
        command.env("RUSH_GWS_INTERACTIVE", "1");
        install_original(&home, &mut command);
        let out = command.output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("original {}\n", &script[4..]),
            "{out:?}"
        );
    }
    assert!(calls(&home).is_empty());
}

#[test]
fn a_dripping_connection_cannot_hold_up_the_browser() {
    let home = Home::new();
    let (base, _) = fake(google);
    let login = Login::start(with_client(&home, "gws auth login", &base));
    let mut slow = TcpStream::connect(("127.0.0.1", login.port())).unwrap();
    let drip = thread::spawn(move || {
        for _ in 0..40 {
            if slow.write_all(b"x").is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(500));
        }
    });
    let started = Instant::now();
    login.approve();
    assert_eq!(login.finish().0, 0);
    assert!(started.elapsed() < Duration::from_secs(10));
    drip.join().unwrap();
}

#[test]
fn cancelling_the_scope_list_cancels_the_login() {
    for input in ["q\n", ""] {
        let home = Home::new();
        // the client comes from a file: `interactive` sets no variables
        home.put("client_secret.json", saved_client("i", "s", "p"));
        let script = "RUSH_GWS_LOGIN_TIMEOUT_MS=2000 gws auth login";
        let out = interactive(&home, script, DEAD, input);
        assert_eq!(out.status.code(), Some(3), "{input:?}: {out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("Login cancelled"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("https://accounts.google.com"));
    }
}

#[test]
fn a_preview_that_would_ask_at_login_goes_to_the_original_whole() {
    let home = Home::new();
    home.program("gcloud", GCLOUD);
    let mut command = home.command("gws auth setup --dry-run --login", DEAD);
    command.env("RUSH_GWS_INTERACTIVE", "1");
    install_original(&home, &mut command);
    let out = command.output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "original auth setup --dry-run --login\n",
        "{out:?}"
    );
    assert!(calls(&home).is_empty());
}

#[test]
fn a_trapped_interrupt_ends_the_wait() {
    let home = Home::new();
    let script = "trap 'echo trapped' INT; gws auth login";
    let login = Login::start(with_client(&home, script, DEAD));
    thread::sleep(Duration::from_millis(100));
    unsafe { libc::kill(login.child.id() as i32, libc::SIGINT) };
    let (_, stdout, _) = login.finish();
    assert!(
        stdout.contains("OAuth flow failed: interrupted"),
        "{stdout}"
    );
    assert!(stdout.ends_with("trapped\n"), "{stdout}");
}

#[test]
fn a_piped_screen_still_reaches_the_original() {
    let home = Home::new();
    let mut command = with_client(&home, "gws auth login | /bin/cat", DEAD);
    command.env("RUSH_GWS_INTERACTIVE", "1");
    install_original(&home, &mut command);
    let out = command.output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "original auth login\n",
        "{out:?}"
    );
}

#[test]
fn interactive_setup_lists_the_apis_it_could_not_enable() {
    let home = Home::new();
    home.program("gcloud", GCLOUD);
    let (base, _) = fake(google);
    let out = interactive(&home, "gws auth setup", &base, "3\n3\na\ni\ns\nn\n");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("\"api\": \"vault.googleapis.com\""),
        "{stdout}"
    );
    assert!(stdout.contains("\"error\": \"ERROR: nope\""), "{stdout}");
}

#[test]
fn setup_reports_the_gcloud_step_that_failed() {
    for (marks, input, message) in [
        (
            &["noacct", "badlogin"][..],
            "1\n",
            "gcloud auth login failed",
        ),
        (
            &["badaccount"][..],
            "3\n",
            "Failed to set account to 'other@example.com'",
        ),
    ] {
        let home = Home::new();
        home.program("gcloud", GCLOUD);
        for mark in marks {
            fs::write(home.0.join(mark), "").unwrap();
        }
        let out = interactive(&home, "gws auth setup", DEAD, input);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(message),
            "{out:?}"
        );
    }
}

#[test]
fn a_project_name_cannot_change_the_consent_request_path() {
    let (base, log) = fake(google);
    let (_h, out, _) = setup("--project='a/../b?c'", &[], &base);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let log = log.lock().unwrap();
    assert!(
        log[0].starts_with("GET /v1/projects/a%2F..%2Fb%3Fc/brands "),
        "{}",
        log[0]
    );
}
