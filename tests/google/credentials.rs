//! Native Workspace reads obtaining their own access token (#38). The token
//! endpoint and the API are both the loopback mock. All secrets are fake and
//! the key backend is always `file`.
use super::Mock;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SCOPE: &str = "https://www.googleapis.com/auth/drive";
const DOC: &str = r#"{"name":"drive","version":"v3","rootUrl":"https://www.googleapis.com/","baseUrl":"https://www.googleapis.com/drive/v3/","resources":{"files":{"methods":{"list":{"id":"drive.files.list","httpMethod":"GET","path":"files","scopes":["https://www.googleapis.com/auth/drive"],"parameters":{"pageSize":{"location":"query"}}}}}}}"#;
const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/google/gws-auth"
);
const LIST: &str = "gws drive files list";

const KEY: &[u8; 32] = b"0123456789abcdef0123456789abcdef";
const KEY_B64: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";

fn aes(key: &[u8]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).unwrap())
}

fn encrypt(plain: &[u8]) -> Vec<u8> {
    let nonce = [7u8; 12];
    let mut data = plain.to_vec();
    aes(KEY)
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut data)
        .unwrap();
    [nonce.to_vec(), data].concat()
}

/// The key file holds base64; decode it with the system tool.
fn decrypt(key_b64: &str, data: &[u8]) -> String {
    let file = std::env::temp_dir().join(format!("rush-gws38-key-{}", std::process::id()));
    fs::write(&file, key_b64).unwrap();
    let key = openssl(&["base64", "-d", "-A", "-in", file.to_str().unwrap()]);
    fs::remove_file(file).unwrap();
    let nonce: [u8; 12] = data[..12].try_into().unwrap();
    let mut body = data[12..].to_vec();
    let plain = aes(&key)
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut body)
        .unwrap();
    String::from_utf8(plain.to_vec()).unwrap()
}

fn answer(target: &str) -> (u16, String) {
    match target {
        "/o/oauth2/token" | "/token" => (
            200,
            r#"{"access_token":"minted-token","expires_in":3599,"token_type":"Bearer"}"#.into(),
        ),
        "/rejected/token" => (400, r#"{"error":"invalid_grant"}"#.into()),
        _ => super::answer(target),
    }
}

struct Account {
    mock: Mock,
}

impl Account {
    fn new(tag: &str) -> Option<Self> {
        let account = Account {
            mock: Mock::with_replies(tag, answer)?,
        };
        account.put("cache/drive_v3.json", DOC);
        Some(account)
    }

    fn config(&self) -> PathBuf {
        self.mock.dir.join(".config/gws")
    }

    fn put(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let path = self.config().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path
    }

    fn command(&self, cmd: &str) -> Command {
        let base = self.base();
        let mut c = self.mock.client(env!("CARGO_BIN_EXE_rush"));
        c.env_remove("GOOGLE_WORKSPACE_CLI_TOKEN")
            .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
            .env("RUSH_GWS_OAUTH_BASE", base)
            .args(["-c", cmd]);
        c
    }

    fn base(&self) -> String {
        let kube = fs::read_to_string(self.mock.dir.join("kube")).unwrap();
        kube.split("server: ").nth(1).unwrap().trim().to_string()
    }

    fn requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.mock.log.lock().unwrap())
    }

    /// One successful list. Returns the token request body, if any, and the
    /// bearer token the API received.
    fn list(&self) -> (Option<String>, String) {
        success(self.command(LIST).output().unwrap());
        let requests = self.requests();
        let refresh = requests
            .iter()
            .find(|r| r.starts_with("POST "))
            .map(|r| r.lines().last().unwrap().to_string());
        let bearer = requests
            .last()
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("Authorization: Bearer "))
            .unwrap()
            .to_string();
        (refresh, bearer)
    }

    fn forget_tokens(&self) {
        for name in ["token_cache.json", "sa_token_cache.json"] {
            let _ = fs::remove_file(self.config().join(name));
        }
    }
}

fn success(out: Output) {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("\"files\""),
        "{out:?}"
    );
}

fn user(name: &str) -> String {
    format!(
        r#"{{"type":"authorized_user","client_id":"id","client_secret":"sec","refresh_token":"{name}"}}"#
    )
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn openssl(args: &[&str]) -> Vec<u8> {
    let out = crate::common::command("/usr/bin/openssl")
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    out.stdout
}

fn service_account(dir: &Path, token_uri: &str) -> PathBuf {
    let pem = dir.join("fake-sa.pem");
    openssl(&[
        "genpkey",
        "-algorithm",
        "RSA",
        "-pkeyopt",
        "rsa_keygen_bits:2048",
        "-out",
        pem.to_str().unwrap(),
    ]);
    let key = fs::read_to_string(pem).unwrap().replace('\n', "\\n");
    let path = dir.join("sa.json");
    fs::write(&path, format!(r#"{{"type":"service_account","private_key_id":"k","private_key":"{key}","client_email":"sa@fake.iam.gserviceaccount.com","token_uri":"{token_uri}"}}"#)).unwrap();
    path
}

#[test]
fn sources_are_tried_in_the_original_order() {
    let Some(account) = Account::new("038-order") else {
        return;
    };
    let dir = account.mock.dir.clone();
    let env_file = dir.join("env.json");
    let adc_file = dir.join("adc.json");
    let well_known = dir.join(".config/gcloud/application_default_credentials.json");
    fs::create_dir_all(well_known.parent().unwrap()).unwrap();
    fs::write(&env_file, user("from-env-file")).unwrap();
    fs::write(&adc_file, user("from-adc-env")).unwrap();
    fs::write(&well_known, user("from-adc-home")).unwrap();
    account.put("credentials.json", user("from-plain"));
    account.put(".encryption_key", KEY_B64);
    account.put("credentials.enc", encrypt(user("from-enc").as_bytes()));

    let vars = format!(
        "export GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE={} GOOGLE_APPLICATION_CREDENTIALS={}",
        env_file.display(),
        adc_file.display()
    );
    let posted = |cmd: &str| {
        account.forget_tokens();
        success(account.command(cmd).output().unwrap());
        account
            .requests()
            .iter()
            .filter(|r| r.starts_with("POST "))
            .map(|r| {
                let body = r.lines().last().unwrap();
                body.split("refresh_token=")
                    .nth(1)
                    .unwrap()
                    .split('&')
                    .next()
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>()
    };
    assert!(posted(&format!("{vars}; GOOGLE_WORKSPACE_CLI_TOKEN=t {LIST}")).is_empty());
    assert_eq!(posted(&format!("{vars}; {LIST}")), ["from-env-file"]);
    let vars = format!(
        "export GOOGLE_APPLICATION_CREDENTIALS={}",
        adc_file.display()
    );
    assert_eq!(posted(&format!("{vars}; {LIST}")), ["from-enc"]);
    fs::remove_file(account.config().join("credentials.enc")).unwrap();
    assert_eq!(posted(&format!("{vars}; {LIST}")), ["from-plain"]);
    fs::remove_file(account.config().join("credentials.json")).unwrap();
    assert_eq!(posted(&format!("{vars}; {LIST}")), ["from-adc-env"]);
    assert_eq!(posted(LIST), ["from-adc-home"]);
}

#[test]
fn refreshed_user_tokens_are_cached_encrypted() {
    let Some(account) = Account::new("038-user") else {
        return;
    };
    account.put("credentials.json", user("plain-refresh"));
    let (refresh, bearer) = account.list();
    assert_eq!(
        refresh.as_deref(),
        Some("client_id=id&client_secret=sec&refresh_token=plain-refresh&grant_type=refresh_token")
    );
    assert_eq!(bearer, "minted-token");

    let cache = account.config().join("token_cache.json");
    let key = account.config().join(".encryption_key");
    assert_eq!((mode(&cache), mode(&key)), (0o600, 0o600));
    let data = fs::read(&cache).unwrap();
    let plain = decrypt(&fs::read_to_string(&key).unwrap(), &data);
    assert!(
        plain.starts_with(&format!(
            r#"{{"{SCOPE}":{{"access_token":"minted-token","refresh_token":null,"expires_at":["#
        )),
        "{plain}"
    );
    assert!(plain.ends_with(r#",0,0,0],"id_token":null}}"#), "{plain}");

    assert_eq!(account.list(), (None, "minted-token".into()), "cache hit");
    let mut names: Vec<_> = fs::read_dir(account.config())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            ".encryption_key",
            "cache",
            "credentials.json",
            "token_cache.json"
        ]
    );
}

#[test]
fn a_token_refresh_adds_no_plaintext_credential_file() {
    let Some(account) = Account::new("038-no-plaintext") else {
        return;
    };
    let sa = service_account(&account.mock.dir, &format!("{}/token", account.base()));
    let with_sa = format!(
        "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE={} {LIST}",
        sa.display()
    );
    account.put("credentials.json", user("plain-refresh"));
    let existing = |dir: &Path| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    assert_eq!(existing(&account.config()), ["cache", "credentials.json"]);
    success(account.command(LIST).output().unwrap());
    success(account.command(&with_sa).output().unwrap());
    assert_eq!(
        existing(&account.config()),
        [
            ".encryption_key",
            "cache",
            "credentials.json",
            "sa_token_cache.json",
            "token_cache.json"
        ]
    );
    assert_eq!(existing(&account.config().join("cache")), ["drive_v3.json"]);
    for name in [".encryption_key", "sa_token_cache.json", "token_cache.json"] {
        let path = account.config().join(name);
        assert_eq!(mode(&path), 0o600, "{name}");
        let data = fs::read(path).unwrap();
        let text = String::from_utf8_lossy(&data);
        for secret in ["minted-token", "plain-refresh", "PRIVATE KEY"] {
            assert!(!text.contains(secret), "{name} holds {secret}");
        }
    }
}

#[test]
fn an_unreadable_token_cache_is_reported_and_kept() {
    let Some(account) = Account::new("038-bad-cache") else {
        return;
    };
    account.put("credentials.json", user("plain"));
    account.put(".encryption_key", KEY_B64);
    let cache = account.put("token_cache.json", [3u8; 64]);
    let out = account.command(LIST).output().unwrap();
    let warning = format!(
        "warning: failed to decrypt token cache ({}): Decryption failed.",
        cache.display()
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains(&warning), "{stderr}");
    assert!(stderr.contains("hint: you may need to re-authenticate with `gws auth login`\n"));
    success(out);
    assert_eq!(fs::read(cache).unwrap(), [3u8; 64]);
}

#[test]
fn a_token_cache_written_by_the_original_is_used() {
    let Some(account) = Account::new("038-reference") else {
        return;
    };
    let sa = service_account(&account.mock.dir, "https://oauth2.googleapis.com/token");
    let key = fs::read(format!("{FIXTURES}/encryption_key.b64")).unwrap();
    let cache = fs::read(format!("{FIXTURES}/sa_token_cache.json")).unwrap();
    account.put(".encryption_key", key);
    let path = account.put("sa_token_cache.json", &cache);
    let cmd = format!(
        "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE={} {LIST}",
        sa.display()
    );
    success(account.command(&cmd).output().unwrap());
    let requests = account.requests();
    assert_eq!(requests.len(), 1, "no token request: {requests:?}");
    assert!(requests[0].contains("Authorization: Bearer fake-access"));
    assert_eq!(fs::read(path).unwrap(), cache);
}

#[test]
fn service_accounts_sign_a_jwt_grant() {
    let Some(account) = Account::new("038-sa") else {
        return;
    };
    let dir = account.mock.dir.clone();
    let sa = service_account(&dir, &format!("{}/token", account.base()));
    let cmd = format!(
        "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE={} {LIST}",
        sa.display()
    );
    success(account.command(&cmd).output().unwrap());
    let requests = account.requests();
    let body = requests[0].lines().last().unwrap();
    let jwt = body
        .strip_prefix("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=")
        .unwrap()
        .replace("%3D", "=");
    let parts: Vec<&str> = jwt.split('.').collect();
    let decode = |part: &str| {
        let file = dir.join("part.b64");
        fs::write(&file, part.replace('-', "+").replace('_', "/")).unwrap();
        openssl(&["base64", "-d", "-A", "-in", file.to_str().unwrap()])
    };
    assert_eq!(decode(parts[0]), br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = String::from_utf8(decode(parts[1])).unwrap();
    assert!(claims.starts_with(&format!(
        r#"{{"iss":"sa@fake.iam.gserviceaccount.com","aud":"{}/token","exp":"#,
        account.base()
    )));
    assert!(
        claims.ends_with(&format!(r#","sub":null,"scope":"{SCOPE}"}}"#)),
        "{claims}"
    );

    let public = dir.join("public.pem");
    fs::write(
        &public,
        openssl(&[
            "pkey",
            "-in",
            dir.join("fake-sa.pem").to_str().unwrap(),
            "-pubout",
        ]),
    )
    .unwrap();
    fs::write(dir.join("signature"), decode(parts[2])).unwrap();
    fs::write(dir.join("signed"), format!("{}.{}", parts[0], parts[1])).unwrap();
    openssl(&[
        "dgst",
        "-sha256",
        "-verify",
        public.to_str().unwrap(),
        "-signature",
        dir.join("signature").to_str().unwrap(),
        dir.join("signed").to_str().unwrap(),
    ]);
    assert_eq!(mode(&account.config().join("sa_token_cache.json")), 0o600);
    original_reuses_the_token(&account, &sa);
    assert!(!account.config().join("token_cache.json").exists());
}

/// The reverse direction: the original takes the token Rush cached instead of
/// asking for one. Runs only when RUSH_GWS_REFERENCE names gws 0.22.5.
fn original_reuses_the_token(account: &Account, sa: &Path) {
    let Some(gws) = std::env::var_os("RUSH_GWS_REFERENCE") else {
        eprintln!("SKIPPED: RUSH_GWS_REFERENCE does not name gws 0.22.5");
        return;
    };
    let base = account.base();
    let doc = DOC.replace("https://www.googleapis.com/drive", &format!("{base}/drive"));
    let doc = doc.replace("https://www.googleapis.com/\"", &format!("{base}/\""));
    account.put("cache/drive_v3.json", doc);
    account.requests();
    let out = crate::common::command(gws)
        .env_clear()
        .env("HOME", &account.mock.dir)
        .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
        .env("GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE", sa)
        .current_dir(&account.mock.dir)
        .args(["drive", "files", "list"])
        .output()
        .unwrap();
    success(out);
    let requests = account.requests();
    assert_eq!(requests.len(), 1, "no token request: {requests:?}");
    assert!(requests[0].contains("Bearer minted-token"), "{requests:?}");
}

#[test]
fn tokens_are_requested_only_from_allowed_hosts() {
    let Some(account) = Account::new("038-hosts") else {
        return;
    };
    for uri in [
        "https://example.invalid/token",
        "http://oauth2.googleapis.com/token",
        "https://oauth2.googleapis.com.example.invalid/token",
        "https://user@oauth2.googleapis.com/token",
        "https://example.invalid\\\\@oauth2.googleapis.com/token",
    ] {
        let sa = service_account(&account.mock.dir, uri);
        let cmd = format!(
            "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE={} {LIST}",
            sa.display()
        );
        let out = account.command(&cmd).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{uri}: {out:?}");
    }
    assert!(account.requests().is_empty());
}

#[test]
fn unusable_credentials_are_kept() {
    let Some(account) = Account::new("038-unusable") else {
        return;
    };
    let fail = |cmd: &str| {
        let out = account.command(cmd).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{cmd}: {out:?}");
        assert!(account.requests().iter().all(|r| !r.contains("Bearer")));
    };
    // With no credential at all, gws sends the read without one.
    let out = account.command(LIST).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(account.requests().iter().all(|r| !r.contains("Bearer")));
    account.put("credentials.json", user("fallback"));
    fail(&format!(
        "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE=/nonexistent {LIST}"
    ));
    fail(&format!("HTTPS_PROXY=http://127.0.0.1:1 {LIST}"));
    account.put(".encryption_key", KEY_B64);
    let enc = account.put("credentials.enc", [9u8; 64]);
    // The original would delete this file, so the call is not handed to it.
    let out = account.command(LIST).output().unwrap();
    let message = "Failed to decrypt credentials: Decryption failed. Credentials may have been created on a different machine. Run `gws auth logout` and `gws auth login` to re-authenticate.. May have been created on a different machine.";
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{{\n  \"error\": {{\n    \"code\": 401,\n    \"message\": \"{message}\",\n    \"reason\": \"authError\"\n  }}\n}}\n")
    );
    assert!(String::from_utf8_lossy(&out.stderr).ends_with(&format!("error[auth]: {message}\n")));
    assert!(account.requests().is_empty());
    assert_eq!(
        fs::read(&enc).unwrap(),
        [9u8; 64],
        "kept, no lower source used"
    );
    fs::remove_file(account.config().join("credentials.enc")).unwrap();
    let sa = service_account(
        &account.mock.dir,
        &format!("{}/rejected/token", account.base()),
    );
    fail(&format!(
        "GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE={} {LIST}",
        sa.display()
    ));
}
