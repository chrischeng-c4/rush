//! Read-only Google CLI adapters. Parsing is shared with --agent-coverage and
//! never reads credentials, configuration or the network.
use std::collections::HashMap;
use std::path::Path;

use crate::gcloud;
use crate::ipc::{self, Json};
use crate::shell::Var;

#[cfg(target_os = "macos")]
pub(crate) mod credentials;
#[cfg(target_os = "macos")]
pub(crate) mod http;
mod kube;
pub(crate) use kube::known_resource as kube_word;
mod kustomize;
pub(crate) mod storage;
#[cfg(target_os = "macos")]
mod workspace;
mod yaml;
pub(crate) use yaml::render_with as render_yaml_with;

/// The gws words which may appear in telemetry.
pub(crate) fn workspace_word(word: &str) -> bool {
    const WORDS: &str = "activities admin-reports auth calendar chat classroom conferenceRecords connections courses create customerUsageReports delete docs documents drive events export files forms get getContent gmail keep list logout meet messages modelarmor notes pages people permissions presentations projects reports responses schema script send sheets slides spaces spreadsheets status subscriptions tasklists tasks update users values versions workspaceevents +read";
    WORDS.split(' ').any(|w| w == word)
}

pub(crate) fn stream_marker(name: &str) -> Option<&'static str> {
    match name.rsplit('/').next()? {
        "gws" => Some("--page-all"),
        "gsutil" => Some("cat"),
        _ => None,
    }
}

pub fn is_cli(name: &str) -> bool {
    matches!(name, "gcloud" | "gsutil" | "gws" | "kubectl" | "kustomize")
}

/// Never intercept a local wrapper, even when invoked by absolute path.
/// An absent binary is fine for a bare name (including an empty test PATH).
pub fn standard_path(resolved: Option<&str>, home: &str) -> bool {
    let Some(path) = resolved else { return true };
    let Some(dir) = Path::new(path).parent().and_then(Path::to_str) else {
        return false;
    };
    matches!(
        dir,
        "/usr/bin"
            | "/opt/homebrew/bin"
            | "/usr/local/bin"
            | "/opt/homebrew/share/google-cloud-sdk/bin"
            | "/usr/local/share/google-cloud-sdk/bin"
            | "/usr/lib/google-cloud-sdk/bin"
            | "/opt/google-cloud-sdk/bin"
    ) || (!home.is_empty() && dir.strip_prefix(home) == Some("/google-cloud-sdk/bin"))
}

// A persistent curl handle does not share the invoking shell's environment.
// Never send credentials via a daemon-selected proxy or silently ignore the
// caller's custom trust store. The original client owns these configurations.
const TRANSPORT: &[&str] = &[
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SSLKEYLOGFILE",
];

#[cfg(target_os = "macos")]
pub(crate) fn daemon_transport_supported() -> bool {
    !TRANSPORT
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

pub(crate) struct Env<'a> {
    pub vars: &'a HashMap<String, Var>,
    pub temp: &'a [(String, String)],
}

impl Env<'_> {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.temp
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .or_else(|| {
                self.vars
                    .get(name)
                    .filter(|v| v.exported)
                    .map(|v| v.val.as_str())
            })
    }

    pub(crate) fn daemon_dir(&self) -> std::path::PathBuf {
        self.nonempty("RUSH_DAEMON_DIR").map_or_else(
            || ipc::runtime_dir(self.get("TMPDIR")),
            std::path::PathBuf::from,
        )
    }

    pub(crate) fn transport_setting(&self) -> Option<&'static str> {
        TRANSPORT
            .iter()
            .copied()
            .find(|key| self.nonempty(key).is_some())
    }

    pub(crate) fn standard_transport(&self) -> bool {
        self.transport_setting().is_none()
    }

    pub fn nonempty(&self, name: &str) -> Option<&str> {
        self.get(name).filter(|v| !v.is_empty())
    }
}

/// A deliberately small option grammar. An unrecognized/duplicate flag or
/// a missing value rejects the entire form before any side effect.
#[derive(Default)]
pub(crate) struct Args<'a> {
    pub words: Vec<&'a str>,
    flags: Vec<(&'a str, &'a str)>,
}

impl<'a> Args<'a> {
    pub fn parse(args: &'a [String], valued: &[&str], switches: &[&str]) -> Option<Self> {
        Self::parse_bools(args, valued, switches, &[])
    }

    // Some CLIs (notably kubectl) allow a bare boolean or --flag=false,
    // but not a separate false token. Only selected flags opt in.
    pub(crate) fn parse_bools(
        args: &'a [String],
        valued: &[&str],
        switches: &[&str],
        bools: &[&str],
    ) -> Option<Self> {
        let mut parsed = Self::default();
        let mut iter = args.iter().map(String::as_str);
        while let Some(word) = iter.next() {
            if !word.starts_with('-') {
                parsed.words.push(word);
                continue;
            }
            let (key, inline) = word
                .split_once('=')
                .map_or((word, None), |(k, v)| (k, Some(v)));
            let val = if valued.contains(&key) {
                let s = inline.or_else(|| iter.next())?;
                if s.is_empty() || s.starts_with('-') {
                    return None;
                }
                s
            } else if bools.contains(&key) {
                match inline {
                    None | Some("true") => "true",
                    Some("false") => "false",
                    _ => return None,
                }
            } else if inline.is_none() && switches.contains(&key) {
                "true"
            } else {
                return None;
            };
            if parsed.get(key).is_some() {
                return None;
            }
            parsed.flags.push((key, val));
        }
        Some(parsed)
    }

    pub fn get(&self, name: &str) -> Option<&'a str> {
        self.flags.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
    }

    /// Reject forms which set multiple spellings of an option.
    pub fn take(&mut self, names: &[&str]) -> Option<&'a str> {
        let i = self.flags.iter().position(|(k, _)| names.contains(k))?;
        Some(self.flags.swap_remove(i).1)
    }

    pub fn done(&self) -> bool {
        self.flags.is_empty()
    }
}

pub struct CliOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub route: &'static str,
}

pub(crate) fn rpc(req_fields: Vec<(String, Json)>, env: &Env<'_>) -> Option<CliOutput> {
    if !cfg!(target_os = "macos") || !env.standard_transport() {
        return None;
    }
    let req = Json::Object(req_fields);
    let dir = env.daemon_dir();
    let resp = match ipc::rpc_once(&dir, &req, 45_000)? {
        Ok(resp) => resp,
        Err(_) => {
            return Some(CliOutput {
                status: 1,
                stdout: Vec::new(),
                stderr: b"rush: incomplete daemon reply\n".to_vec(),
                route: "rush_daemon",
            })
        }
    };
    let status = resp.get_i64("exit_code").unwrap_or(1) as i32;
    let stdout = resp.get_str("stdout").unwrap_or("").as_bytes().to_vec();
    let stderr = resp.get_str("stderr").unwrap_or("").as_bytes().to_vec();
    Some(CliOutput {
        status,
        stdout,
        stderr,
        route: if resp.get_bool("auth_helper") == Some(true) {
            "rush_daemon_auth"
        } else {
            "rush_daemon"
        },
    })
}

pub fn local(status: i32, stdout: String, stderr: String) -> CliOutput {
    CliOutput {
        status,
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
        route: "rush_inproc",
    }
}

#[cfg(target_os = "macos")]
fn sort_keys(v: &mut Json) {
    match v {
        Json::Object(m) => {
            m.sort_by(|a, b| a.0.cmp(&b.0));
            for (_, value) in m {
                sort_keys(value);
            }
        }
        Json::Array(a) => a.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn pretty(mut v: Json) -> String {
    sort_keys(&mut v);
    let mut output = String::new();
    crate::gcloud::write_json_pretty(&v, 0, &mut output);
    output.push('\n');
    output
}

pub(crate) fn read_text(file: &Path, limit: u64) -> Option<String> {
    let data = read_bytes(file, limit)?;
    if data.contains(&0) {
        return None;
    }
    String::from_utf8(data).ok()
}

fn read_bytes(file: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(file)
        .ok()?;
    let m = f.metadata().ok()?;
    if !m.is_file() || m.len() > limit {
        return None;
    }
    let mut data = Vec::with_capacity(m.len() as usize);
    f.take(limit.checked_add(1)?).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= limit).then_some(data)
}

/// `gws auth login` and `setup` write while they wait for the user, so a
/// pipeline or command substitution must give them a process of their own.
pub(crate) fn streams(argv: &[String]) -> bool {
    matches!(argv, [name, auth, verb, ..]
        if name.rsplit('/').next() == Some("gws")
            && auth == "auth"
            && matches!(verb.as_str(), "login" | "setup"))
}

pub fn status(name: &str, args: &[String]) -> Option<&'static str> {
    match name {
        "gcloud" => gcloud::classify(args),
        "gsutil" if storage::hash::parse(args).is_some() => Some("in-process"),
        "gsutil" if storage::cat::command(args).is_some() => Some("daemon"),
        "gsutil" => storage::gsutil(args).map(|_| "daemon"),
        #[cfg(target_os = "macos")]
        "gws" => workspace::status(args),
        "kubectl" if args.first().map(String::as_str) != Some("kustomize") => {
            kube::parse(args).map(|q| q.status())
        }
        "kubectl" | "kustomize" => kustomize::directory(name, args).map(|_| "in-process"),
        _ => None,
    }
}

pub fn execute(argv: &[String], env: &Env<'_>) -> Option<CliOutput> {
    let name = argv.first()?.rsplit('/').next()?;
    let args = &argv[1..];
    if name == "kubectl"
        && env.get("KUBECTL_KUBERC") != Some("false")
        && (env.nonempty("KUBERC").is_some()
            || env.nonempty("HOME").is_some_and(|home| {
                Path::new(home)
                    .join(".kube/kuberc")
                    .try_exists()
                    .unwrap_or(true)
            }))
    {
        return None;
    }
    match name {
        "gcloud" => gcloud::try_run_gcloud(argv, env.vars, env.temp),
        "gsutil" => {
            gcloud::standard_boto(env)?;
            if let Some(hash) = storage::hash::parse(args) {
                return hash.run();
            }
            gcloud::run_gsutil(&argv[0], args, env)
        }
        #[cfg(target_os = "macos")]
        "gws" => workspace::execute(&argv[0], args, env),
        "kubectl" if args.first().map(String::as_str) != Some("kustomize") => {
            kube::run(kube::parse(args)?, env)
        }
        "kubectl" | "kustomize" => kustomize::build(kustomize::directory(name, args)?),
        _ => None,
    }
}

pub(crate) type Fields = Vec<(String, Json)>;

pub(crate) fn field(fields: &mut Fields, key: &str, value: &str) {
    fields.push((key.to_string(), Json::Str(value.to_string())));
}

#[cfg(target_os = "macos")]
pub fn handle_read(req: &Json, client: Option<&mut crate::curl_ffi::CurlClient>) -> Json {
    let Some(c) = client else {
        return http::fallback();
    };
    let result = match req.get_str("op") {
        Some("gws_read") => workspace::serve(req, c),
        Some("kubectl_read") => kube::request(req, c),
        _ => None,
    };
    result.unwrap_or_else(http::fallback)
}

#[cfg(target_os = "macos")]
pub fn handle_write(req: &Json, client: Option<&mut crate::curl_ffi::CurlClient>) -> Json {
    let Some(c) = client else {
        return http::fallback();
    };
    match req.get_str("op") {
        Some("gws_write") => workspace::serve_write(req, c).unwrap_or_else(http::fallback),
        _ => http::fallback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_flag_grammar_rejects_ambiguous_forms() {
        for values in [
            &["gcloud", "projects", "list", "--project", "--format=json"][..],
            &[
                "gcloud",
                "run",
                "services",
                "list",
                "--format=json",
                "--region=../other",
            ],
            &[
                "gcloud",
                "container",
                "clusters",
                "list",
                "--format=json",
                "--zone=x",
                "--region=y",
            ],
            &[
                "gcloud",
                "container",
                "clusters",
                "describe",
                "..",
                "--format=json",
            ],
            &["gcloud", "config", "list", "--format="],
            &["gsutil", "ls", "gs://b", "gs://c"],
            &["kubectl", "get", "pods", "--output", "json", "-o", "json"],
            &[
                "kubectl", "get", "pods", "--output", "json", "--output", "yaml",
            ],
            &["kubectl", "get", "pods/a", "b", "-o", "json"],
            &["kubectl", "config", "get-contexts", "--output=json"],
            &["kubectl", "get", "pods", "-o", "custom-columns"],
            &["other", "build"],
        ] {
            let words: Vec<_> = values.iter().map(|s| s.to_string()).collect();
            assert_eq!(status(&words[0], &words[1..]), None, "{values:?}");
        }
        assert!(standard_path(
            Some("/home/test/google-cloud-sdk/bin/gcloud"),
            "/home/test"
        ));
        assert!(!standard_path(
            Some("/other/google-cloud-sdk/bin/gcloud"),
            "/home/test"
        ));
        assert!(!standard_path(Some("/"), ""));
        assert_eq!(local(1, "out".into(), "err".into()).stderr, b"err");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rpc_does_not_accept_arbitrary_operations() {
        let mut curl = crate::curl_ffi::CurlClient::new().unwrap();
        for raw in [
            r#"{"op":"other"}"#,
            r#"{"op":"kubectl_read","format":"json","server":"http://example.invalid","resource":"pods"}"#,
            r#"{"op":"kubectl_read","format":"json","server":"http://127.0.0.1:1","resource":"pods","token":"private"}"#,
            r#"{"op":"gws_read","method":"drive.files.delete","token":"private"}"#,
            r#"{"op":"gws_read","method":"drive.files.get","params":{},"token":"private"}"#,
        ] {
            let req = Json::parse(raw).unwrap();
            assert_eq!(handle_read(&req, None).get_bool("fallback"), Some(true));
            assert_eq!(
                handle_read(&req, Some(&mut curl)).get_bool("fallback"),
                Some(true)
            );
        }
    }
}
