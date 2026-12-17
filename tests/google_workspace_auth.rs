//! `gws auth status|export|logout` (#38). The expected bytes were captured from
//! gws 0.22.5 running in a throwaway HOME. Every account, token and key here
//! is fake, the key backend is always `file`, and no test reaches Google.
#![cfg(target_os = "macos")]
mod common;
use common::RUSH;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::thread;

const USER: &str = r#"{"type":"authorized_user","client_id":"123456789012-abc.apps.googleusercontent.com","client_secret":"GOCSPX-fakesecretvalue","refresh_token":"1//fake-refresh-token"}"#;
const CLIENT: &str = r#"{"installed":{"client_id":"987654321098-xyz.apps.googleusercontent.com","client_secret":"s","project_id":"fake-proj","auth_uri":"a","token_uri":"t"}}"#;
const KEY: &[u8; 32] = b"0123456789abcdef0123456789abcdef";
const KEY_B64: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const DEAD: &str = "http://127.0.0.1:1";

struct Home(PathBuf);

impl Home {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rush-gws38-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Home(dir)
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

    fn command(&self, args: &str) -> Command {
        let mut c = Command::new(RUSH);
        c.env_clear()
            .env("HOME", &self.0)
            .env("USER", "probe")
            .env("PATH", "")
            .env("LC_ALL", "C")
            .env("RUSH_TOOL_STRICT", "1")
            .env("RUSH_DAEMON_DIR", self.0.join("daemon"))
            .env("RUSH_GWS_OAUTH_BASE", DEAD)
            .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
            .current_dir(&self.0)
            .args(["-c", args]);
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            c.env("LLVM_PROFILE_FILE", profile);
        }
        c
    }

    fn run(&self, args: &str) -> Output {
        self.command(args).output().unwrap()
    }

    fn path(&self, name: &str) -> String {
        self.config().join(name).display().to_string()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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

fn stdout(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn encrypt(plain: &[u8]) -> Vec<u8> {
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, KEY).unwrap());
    let nonce = [7u8; 12];
    let mut data = plain.to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut data)
        .unwrap();
    [nonce.to_vec(), data].concat()
}

/// The JSON `status` prints, with the fields that only some states have.
fn status_json(home: &Home, fields: &[(&str, &str)]) -> String {
    let mut all: Vec<(String, String)> = [
        ("auth_method", r#""none""#.to_string()),
        (
            "client_config",
            format!("\"{}\"", home.path("client_secret.json")),
        ),
        ("client_config_exists", "false".into()),
        ("credential_source", r#""none""#.into()),
        (
            "encrypted_credentials",
            format!("\"{}\"", home.path("credentials.enc")),
        ),
        ("encrypted_credentials_exists", "false".into()),
        ("keyring_backend", r#""file""#.into()),
        (
            "plain_credentials",
            format!("\"{}\"", home.path("credentials.json")),
        ),
        ("plain_credentials_exists", "false".into()),
        ("storage", r#""none""#.into()),
        ("token_cache_exists", "false".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    for (k, v) in fields {
        all.retain(|(name, _)| name != k);
        all.push((k.to_string(), v.to_string()));
    }
    all.sort();
    let lines: Vec<String> = all.iter().map(|(k, v)| format!("  \"{k}\": {v}")).collect();
    format!("{{\n{}\n}}\n", lines.join(",\n"))
}

const PLAIN: &[(&str, &str)] = &[
    ("auth_method", r#""oauth2""#),
    ("client_config_exists", "true"),
    ("client_id", r#""12345678....com""#),
    ("config_client_id", r#""98765432....com""#),
    ("credential_source", r#""client_secret.json""#),
    ("has_refresh_token", "true"),
    ("plain_credentials_exists", "true"),
    ("project_id", r#""fake-proj""#),
    ("storage", r#""plaintext""#),
];

fn error_json(code: u16, message: &str, reason: &str) -> String {
    format!(
        "{{\n  \"error\": {{\n    \"code\": {code},\n    \"message\": \"{message}\",\n    \"reason\": \"{reason}\"\n  }}\n}}\n"
    )
}

#[test]
fn status_without_credentials() {
    let home = Home::new("status-none");
    check(
        &home.run("gws auth status"),
        0,
        &status_json(&home, &[]),
        "",
    );
    assert!(!home.0.join(".config").exists(), "status creates nothing");
}

#[test]
fn status_reports_plaintext_credentials_and_their_source() {
    let home = Home::new("status-plain");
    home.put("credentials.json", USER);
    home.put("client_secret.json", CLIENT);
    check(
        &home.run("gws auth status"),
        0,
        &status_json(&home, PLAIN),
        "",
    );

    let mut with_token = PLAIN.to_vec();
    with_token.push(("credential_source", r#""token_env_var""#));
    with_token.push(("token_env_var", "true"));
    check(
        &home.run("GOOGLE_WORKSPACE_CLI_TOKEN=fake gws auth status"),
        0,
        &status_json(&home, &with_token),
        "",
    );

    let mut with_client = PLAIN.to_vec();
    with_client.push(("credential_source", r#""environment_variables""#));
    check(
        &home.run(
            "GOOGLE_WORKSPACE_CLI_CLIENT_ID=a GOOGLE_WORKSPACE_CLI_CLIENT_SECRET=b gws auth status",
        ),
        0,
        &status_json(&home, &with_client),
        "",
    );
}

#[test]
fn status_config_directory_follows_the_original() {
    let home = Home::new("status-dirs");
    let out = stdout(&home.run("GOOGLE_WORKSPACE_CLI_CONFIG_DIR= gws auth status"));
    assert!(out.contains(r#""client_config": "client_secret.json""#));
    assert!(out.contains(r#""encrypted_credentials": "credentials.enc""#));

    let legacy = home.0.join("Library/Application Support/gws");
    fs::create_dir_all(&legacy).unwrap();
    let out = stdout(&home.run("gws auth status"));
    assert!(out.contains(&format!("{}/credentials.enc", legacy.display())));
}

#[test]
fn status_unreadable_plaintext_and_unknown_backend() {
    let home = Home::new("status-odd");
    fs::create_dir_all(home.config().join("credentials.json")).unwrap();
    let out = home.run("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=bogus gws auth status");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Warning: unknown GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=\"bogus\", defaulting to \"keyring\". Valid values: \"keyring\", \"file\".\n"
    );
    let out = stdout(&out);
    assert!(out.contains(r#""credentials_readable": false"#));
    assert!(out.contains(r#""keyring_backend": "keyring""#));
}

#[test]
fn status_keeps_credentials_it_cannot_decrypt() {
    let home = Home::new("status-enc");
    let enc = home.put("credentials.enc", [9u8; 80]);
    let out = home.run("gws auth status");
    check(
        &out,
        0,
        &status_json(
            &home,
            &[
                ("auth_method", r#""oauth2""#),
                ("encrypted_credentials_exists", "true"),
                (
                    "encryption_error",
                    r#""Could not decrypt. May have been created on a different machine.""#,
                ),
                ("encryption_valid", "false"),
                ("storage", r#""encrypted""#),
            ],
        ),
        "Using keyring backend: file\n",
    );
    assert_eq!(fs::read(enc).unwrap(), [9u8; 80]);
    assert!(!home.config().join(".encryption_key").exists());
}

#[test]
fn export_and_status_read_encrypted_credentials() {
    let home = Home::new("export");
    let enc = home.put("credentials.enc", encrypt(USER.as_bytes()));
    home.put(".encryption_key", KEY_B64);
    check(
        &home.run("gws auth export --unmasked"),
        0,
        &format!("{USER}\n"),
        "Using keyring backend: file\n",
    );
    check(
        &home.run("gws auth export"),
        0,
        "{\n  \"client_id\": \"123456789012-abc.apps.googleusercontent.com\",\n  \"client_secret\": \"GOCS...alue\",\n  \"refresh_token\": \"1//f...oken\",\n  \"type\": \"authorized_user\"\n}\n",
        "Using keyring backend: file\n",
    );
    let out = stdout(&home.run("gws auth status"));
    for field in [
        r#""encryption_valid": true"#,
        r#""has_refresh_token": true"#,
        r#""client_id": "12345678....com""#,
        r#""storage": "encrypted""#,
    ] {
        assert!(out.contains(field), "{field}: {out}");
    }
    assert!(!out.contains("fake-refresh-token") && !out.contains("fakesecret"));
    assert_eq!(fs::read(enc).unwrap(), encrypt(USER.as_bytes()));
    assert_eq!(
        fs::read_to_string(home.config().join(".encryption_key")).unwrap(),
        KEY_B64
    );
}

#[test]
fn export_errors_match_and_preserve_the_file() {
    let home = Home::new("export-errors");
    let missing = "No encrypted credentials found. Run 'gws auth login' first.";
    check(
        &home.run("gws auth export"),
        2,
        &error_json(401, missing, "authError"),
        &format!("error[auth]: {missing}\n"),
    );

    home.put(".encryption_key", KEY_B64);
    for (data, detail, notice) in [
        (&[9u8; 80][..], "Decryption failed. Credentials may have been created on a different machine. Run `gws auth logout` and `gws auth login` to re-authenticate.", "Using keyring backend: file\n"),
        (&b"short"[..], "Encrypted data too short", ""),
    ] {
        let enc = home.put("credentials.enc", data);
        let message = format!(
            "Failed to decrypt credentials: {detail}. May have been created on a different machine."
        );
        check(
            &home.run("gws auth export"),
            2,
            &error_json(401, &message, "authError"),
            &format!("{notice}error[auth]: {message}\n"),
        );
        assert_eq!(fs::read(enc).unwrap(), data);
    }
}

#[test]
fn a_key_file_others_can_read_is_reported() {
    let home = Home::new("exposed-key");
    home.put("credentials.enc", encrypt(USER.as_bytes()));
    let key = home.put(".encryption_key", KEY_B64);
    fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
    let key = key.display();
    check(
        &home.run("gws auth export --unmasked"),
        0,
        &format!("{USER}\n"),
        &format!("Using keyring backend: file\nWarning: encryption key file {key} has overly permissive mode 0640. Expected 0600. Run: chmod 600 {key}\n"),
    );
}

#[test]
fn logout_removes_credentials_and_token_caches_only() {
    let home = Home::new("logout");
    let empty =
        "{\n  \"message\": \"No credentials found to remove.\",\n  \"status\": \"success\"\n}\n";
    check(&home.run("gws auth logout"), 0, empty, "");

    for name in [
        "credentials.enc",
        "token_cache.json",
        "sa_token_cache.json",
        "client_secret.json",
        ".encryption_key",
        "cache/account_timezone",
        "cache/drive_v3.json",
    ] {
        home.put(name, "x");
    }
    let plain = home.0.join("env-creds.json");
    fs::write(&plain, USER).unwrap();
    let removed = [
        home.path("credentials.enc"),
        plain.display().to_string(),
        home.path("token_cache.json"),
        home.path("sa_token_cache.json"),
    ]
    .map(|p| format!("    \"{p}\""))
    .join(",\n");
    check(
        &home.run(&format!(
            "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE={} gws auth logout",
            plain.display()
        )),
        0,
        &format!("{{\n  \"message\": \"Logged out. All credentials and token caches removed.\",\n  \"removed\": [\n{removed}\n  ],\n  \"status\": \"success\"\n}}\n"),
        "",
    );
    assert!(!plain.exists() && !home.config().join("credentials.enc").exists());
    assert!(!home.config().join("cache/account_timezone").exists());
    for kept in [
        "client_secret.json",
        ".encryption_key",
        "cache/drive_v3.json",
    ] {
        assert!(home.config().join(kept).exists(), "{kept}");
    }
}

#[test]
fn logout_reports_a_file_it_cannot_remove() {
    let home = Home::new("logout-error");
    fs::create_dir_all(home.config().join("credentials.json")).unwrap();
    let message = format!(
        "Failed to remove {}: Operation not permitted (os error 1)",
        home.path("credentials.json")
    );
    check(
        &home.run("gws auth logout"),
        3,
        &error_json(400, &message, "validationError"),
        &format!("error[validation]: {message}\n"),
    );
}

#[test]
fn other_forms_are_left_to_the_original() {
    let home = Home::new("unsupported");
    home.put("credentials.json", USER);
    for cmd in [
        "gws auth",
        "gws auth login",
        "gws auth status --bogus",
        "gws auth export --unmasked x",
        "gws auth export --unmasked --unmasked",
        "gws auth logout extra",
        "GOOGLE_WORKSPACE_CLI_LOG=gws=debug gws auth status",
        "HTTPS_PROXY=http://127.0.0.1:1 gws auth status",
    ] {
        let out = home.run(cmd);
        assert_eq!(out.status.code(), Some(125), "{cmd}: {out:?}");
    }
    assert!(home.config().join("credentials.json").exists());

    home.put("client_secret.json", r#"{"installed":{}}"#);
    assert_eq!(home.run("gws auth status").status.code(), Some(125));

    // A .env that gws would load may move the configuration directory.
    fs::write(
        home.0.join(".env"),
        "GOOGLE_WORKSPACE_CLI_CONFIG_DIR=elsewhere\n",
    )
    .unwrap();
    assert_eq!(home.run("gws auth logout").status.code(), Some(125));
    assert!(home.config().join("credentials.json").exists());
}

/// Token, user-info and token-info endpoints. Returns the base URL and the
/// requests received.
fn oauth_fake(token: (u16, &'static str)) -> (String, Arc<Mutex<Vec<String>>>) {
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
            request.push_str(&String::from_utf8_lossy(&body));
            let target = request.split_whitespace().nth(1).unwrap_or("").to_string();
            records.lock().unwrap().push(request);
            let (status, reply) = if target == "/token" {
                token
            } else if target == "/oauth2/v1/userinfo" {
                (200, r#"{"email":"fake@example.com"}"#)
            } else {
                (
                    200,
                    r#"{"scope":"openid https://www.googleapis.com/auth/drive"}"#,
                )
            };
            let _ = write!(stream, "HTTP/1.1 {status} R\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
        }
    });
    (base, log)
}

#[test]
fn status_checks_the_token_account_scopes_and_enabled_apis() {
    let home = Home::new("status-live");
    home.put("credentials.json", USER);
    home.put("client_secret.json", CLIENT);
    let bin = home.0.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(
        bin.join("gcloud"),
        "#!/bin/sh\necho \"$*\" > \"$HOME/gcloud-args\"\necho '[{\"config\":{\"name\":\"drive.googleapis.com\"}}]'\n",
    )
    .unwrap();
    fs::set_permissions(bin.join("gcloud"), fs::Permissions::from_mode(0o700)).unwrap();
    let (base, log) = oauth_fake((200, r#"{"access_token":"fake-access","expires_in":3599}"#));
    let out = stdout(
        &home
            .command("gws auth status")
            .env("RUSH_GWS_OAUTH_BASE", &base)
            .env("PATH", &bin)
            .output()
            .unwrap(),
    );
    let mut expected = PLAIN.to_vec();
    expected.extend([
        ("enabled_api_count", "1"),
        ("enabled_apis", "[\n    \"drive.googleapis.com\"\n  ]"),
        ("scope_count", "2"),
        (
            "scopes",
            "[\n    \"openid\",\n    \"https://www.googleapis.com/auth/drive\"\n  ]",
        ),
        ("token_valid", "true"),
        ("user", r#""fake@example.com""#),
    ]);
    assert_eq!(out, status_json(&home, &expected));
    assert_eq!(
        fs::read_to_string(home.0.join("gcloud-args")).unwrap(),
        "services list --enabled --project fake-proj --format=json\n"
    );
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 3, "{log:?}");
    assert!(log[0].starts_with("POST /token "));
    assert!(log[0].ends_with("client_id=123456789012-abc.apps.googleusercontent.com&client_secret=GOCSPX-fakesecretvalue&refresh_token=1%2F%2Ffake-refresh-token&grant_type=refresh_token"));
    assert!(log[1].contains("Authorization: Bearer fake-access"));
    assert!(log[2].starts_with("GET /tokeninfo?access_token=fake-access "));
}

#[test]
fn status_reports_a_rejected_refresh_token() {
    let home = Home::new("status-rejected");
    home.put("credentials.json", USER);
    let (base, _) = oauth_fake((
        400,
        r#"{"error":"invalid_grant","error_description":"Token has been revoked."}"#,
    ));
    let out = stdout(
        &home
            .command("gws auth status")
            .env("RUSH_GWS_OAUTH_BASE", &base)
            .output()
            .unwrap(),
    );
    assert!(out.contains(r#""token_valid": false"#), "{out}");
    assert!(out.contains(r#""token_error": "Token has been revoked.""#));
}

/// Run the same command in the same state with both programs. Runs only when
/// RUSH_GWS_REFERENCE names a gws 0.22.5 binary.
#[test]
fn matches_the_original_side_by_side() {
    let Some(gws) = std::env::var_os("RUSH_GWS_REFERENCE") else {
        common::skipped("RUSH_GWS_REFERENCE does not name gws 0.22.5");
        return;
    };
    type State = fn(&Home);
    let none: State = |_| {};
    let plain: State = |home| {
        home.put("credentials.json", USER);
        home.put("client_secret.json", CLIENT);
    };
    let encrypted: State = |home| {
        home.put("credentials.enc", encrypt(USER.as_bytes()));
        home.put(".encryption_key", KEY_B64);
        home.put("token_cache.json", "x");
    };
    let damaged: State = |home| {
        home.put("credentials.enc", [9u8; 80]);
        home.put(".encryption_key", KEY_B64);
    };
    let exposed: State = |home| {
        home.put("credentials.enc", encrypt(USER.as_bytes()));
        let key = home.put(".encryption_key", KEY_B64);
        fs::set_permissions(key, fs::Permissions::from_mode(0o644)).unwrap();
    };
    let stuck: State = |home| {
        fs::create_dir_all(home.config().join("credentials.json")).unwrap();
    };
    let home = Home::new("reference");
    for (i, state) in [none, plain, encrypted, damaged, stuck, exposed]
        .iter()
        .enumerate()
    {
        for args in [
            "auth status",
            "auth export",
            "auth export --unmasked",
            "auth logout",
        ] {
            // gws looks for the account online while reporting status; a dead
            // proxy keeps it on this machine. Rush's stand-in does the same.
            let run = |program: &dyn Fn() -> Output| {
                let _ = fs::remove_dir_all(&home.0);
                fs::create_dir_all(&home.0).unwrap();
                state(&home);
                let out = program();
                let mut left: Vec<String> = fs::read_dir(home.config())
                    .map(|d| {
                        d.map(|e| e.unwrap().file_name().into_string().unwrap())
                            .collect()
                    })
                    .unwrap_or_default();
                left.sort();
                (out, left)
            };
            let original = run(&|| {
                Command::new(&gws)
                    .env_clear()
                    .env("HOME", &home.0)
                    .env("PATH", "")
                    .env("LC_ALL", "C")
                    .env("HTTPS_PROXY", DEAD)
                    .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
                    .current_dir(&home.0)
                    .args(args.split(' '))
                    .output()
                    .unwrap()
            });
            let ours = run(&|| home.run(&format!("gws {args}")));
            assert_eq!(ours, original, "state {i}: gws {args}");
        }
    }
}

/// Every entry below `dir`: the mode and, for a file, its bytes.
fn tree(dir: &std::path::Path, out: &mut BTreeMap<PathBuf, (u32, Option<Vec<u8>>)>) {
    for entry in fs::read_dir(dir).into_iter().flatten() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        let mode = meta.permissions().mode() & 0o777;
        let data = meta.is_file().then(|| fs::read(&path).unwrap());
        if meta.is_dir() {
            tree(&path, out);
        }
        out.insert(path, (mode, data));
    }
}

#[test]
fn auth_commands_add_no_plaintext_credential_file() {
    const SECRETS: &[&str] = &["fake-refresh-token", "fakesecretvalue", "fake-access"];
    let (base, _) = oauth_fake((200, r#"{"access_token":"fake-access","expires_in":3599}"#));
    for (i, encrypted) in [false, true].into_iter().enumerate() {
        for args in [
            "gws auth status",
            "gws auth export",
            "gws auth export --unmasked",
            "gws auth logout",
        ] {
            let home = Home::new(&format!("no-plaintext-{i}"));
            if encrypted {
                home.put("credentials.enc", encrypt(USER.as_bytes()));
                home.put(".encryption_key", KEY_B64);
            } else {
                home.put("credentials.json", USER);
            }
            let mut before = BTreeMap::new();
            tree(&home.0, &mut before);
            let out = home
                .command(args)
                .env("RUSH_GWS_OAUTH_BASE", &base)
                .output()
                .unwrap();
            assert_ne!(out.status.code(), Some(125), "{args}: {out:?}");
            let mut after = BTreeMap::new();
            tree(&home.0, &mut after);
            for (path, entry) in &after {
                if before.get(path) == Some(entry) {
                    continue;
                }
                let (mode, data) = entry;
                let path = path.display();
                let Some(data) = data else {
                    assert_eq!(*mode, 0o700, "{args}: {path}");
                    continue;
                };
                assert_eq!(*mode, 0o600, "{args}: {path}");
                let text = String::from_utf8_lossy(data);
                for secret in SECRETS {
                    assert!(!text.contains(secret), "{args}: {path} holds {secret}");
                }
            }
        }
    }
}
