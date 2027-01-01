//! Non-interactive credential helpers. Only a fixed SDK command may be
//! executed. A kubeconfig never supplies a program, environment or argv to
//! the daemon. The client passes only the short-lived token in the read RPC.
use super::Env;
use crate::ipc::Json;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) fn output(cmd: &mut Command, timeout: Duration) -> Option<String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = Instant::now() + timeout;
    let result = (|| {
        let mut reader = child.stdout.take()?;
        let mut fd = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut bytes = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            let left = until.checked_duration_since(Instant::now())?;
            if unsafe { libc::poll(&mut fd, 1, left.as_millis().min(10000) as i32) } <= 0 {
                return None;
            }
            let n = reader.read(&mut chunk).ok()?;
            if n == 0 {
                break;
            }
            if bytes.len() + n > 64 * 1024 {
                return None;
            }
            bytes.extend_from_slice(&chunk[..n]);
        }
        loop {
            if let Some(status) = child.try_wait().ok()? {
                return if status.success() {
                    String::from_utf8(bytes).ok()
                } else {
                    None
                };
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    })();
    if result.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

const PLUGIN: &str = "gke-gcloud-auth-plugin";
const V1: &str = "client.authentication.k8s.io/v1";
const BETA: &str = "client.authentication.k8s.io/v1beta1";

fn valid_expiry(s: &str) -> bool {
    let Some(utc) = s.strip_suffix('Z') else {
        return false;
    };
    let (stamp, fraction) = utc.split_once('.').unwrap_or((utc, "0"));
    if stamp.len() != 19
        || !stamp.is_ascii()
        || fraction.is_empty()
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    let fmt = c"%Y-%m-%dT%H:%M:%S";
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let Ok(input) = std::ffi::CString::new(stamp) else {
        return false;
    };
    unsafe {
        let end = libc::strptime(input.as_ptr(), fmt.as_ptr(), &mut tm);
        !end.is_null() && *end == 0 && libc::timegm(&mut tm) > libc::time(std::ptr::null_mut())
    }
}

fn parse_reply(raw: &str, version: &str) -> Option<String> {
    let response = Json::parse_exact(raw).ok()?;
    if response.get_str("kind") != Some("ExecCredential")
        || response.get_str("apiVersion") != Some(version)
    {
        return None;
    }
    let status = response.get("status")?;
    if status.get("clientCertificateData").is_some()
        || status.get("clientKeyData").is_some()
        || status
            .get("expirationTimestamp")
            .is_some_and(|v| !v.as_str().is_some_and(valid_expiry))
    {
        return None;
    }
    status
        .get_str("token")
        .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control()))
        .map(str::to_owned)
}

pub(super) fn gke(exec: &Json, cluster: &Json, env: &Env<'_>) -> Option<String> {
    let version = exec.get_str("apiVersion")?;
    if !matches!(version, V1 | BETA)
        || exec.get_bool("provideClusterInfo") != Some(true)
        || exec.as_object()?.iter().any(|(k, _)| {
            !matches!(
                k.as_str(),
                "command"
                    | "apiVersion"
                    | "installHint"
                    | "provideClusterInfo"
                    | "args"
                    | "interactiveMode"
                    | "env"
            )
        })
        || exec
            .get("env")
            .is_some_and(|v| *v != Json::Null && !v.as_array().is_some_and(|a| a.is_empty()))
        || !matches!(
            (version, exec.get_str("interactiveMode")),
            (BETA, None) | (_, Some("Never" | "IfAvailable"))
        )
    {
        return None;
    }
    let adc = match exec.get("args") {
        None | Some(Json::Null) => false,
        Some(Json::Array(a)) if a.is_empty() => false,
        Some(Json::Array(a))
            if a.len() == 1 && a[0].as_str() == Some("--use_application_default_credentials") =>
        {
            true
        }
        _ => return None,
    };
    let bin = match exec.get_str("command")? {
        PLUGIN => match env
            .nonempty("PATH")
            .and_then(|p| crate::shell::Shell::search_path(p, PLUGIN))
        {
            Some(found) => Some(found),
            None => return native_gke_token(adc, env),
        },
        path if path.ends_with("/gke-gcloud-auth-plugin") => Some(path.to_owned()),
        _ => return None,
    };
    let bin = bin?;
    if !super::standard_path(Some(&bin), env.get("HOME").unwrap_or_default()) {
        return None;
    }
    let info = Json::Object(vec![
        ("apiVersion".into(), Json::Str(version.into())),
        ("kind".into(), Json::Str("ExecCredential".into())),
        (
            "spec".into(),
            Json::Object(vec![
                ("interactive".into(), Json::Bool(false)),
                ("cluster".into(), cluster.clone()),
            ]),
        ),
    ]);
    let mut cmd = Command::new(bin);
    cmd.env_clear();
    for (k, v) in env.vars.iter().filter(|(_, v)| v.exported) {
        cmd.env(k, &v.val);
    }
    for (k, v) in env.temp {
        cmd.env(k, v);
    }
    cmd.env("KUBERNETES_EXEC_INFO", info.to_json_string());
    if adc {
        cmd.arg("--use_application_default_credentials");
    }
    parse_reply(&output(&mut cmd, Duration::from_secs(10))?, version)
}

/// Native fallback when `gke-gcloud-auth-plugin` is not installed on `PATH`:
/// uses Rush's own `gcloud` credential store and token refresh, preserving
/// strict CLI vs ADC isolation (`--use_application_default_credentials`).
fn native_gke_token(adc: bool, env: &Env<'_>) -> Option<String> {
    if !env.standard_transport() {
        return None;
    }
    let config_dir = env
        .nonempty("CLOUDSDK_CONFIG")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            env.nonempty("HOME")
                .map(|h| std::path::PathBuf::from(h).join(".config").join("gcloud"))
        })?;
    let oauth_base = env.nonempty(crate::gcloud::token::TEST_OAUTH_BASE_ENV);
    if adc {
        let gac = env.nonempty("GOOGLE_APPLICATION_CREDENTIALS");
        crate::gcloud::token::get_adc_access_token(&config_dir, gac, None, oauth_base)
            .ok()
            .map(|c| c.token)
    } else {
        if let Some(tok) = env.nonempty("CLOUDSDK_AUTH_ACCESS_TOKEN") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() && !trimmed.chars().any(char::is_whitespace) {
                return Some(trimmed.to_string());
            }
        }
        let account = env
            .nonempty("CLOUDSDK_CORE_ACCOUNT")
            .map(str::to_string)
            .or_else(|| {
                let active_name = env
                    .nonempty("CLOUDSDK_ACTIVE_CONFIG_NAME")
                    .map(str::to_string)
                    .or_else(|| {
                        crate::google::read_text(&config_dir.join("active_config"), 4096)
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| "default".to_string());
                let ini = crate::google::read_text(
                    &config_dir
                        .join("configurations")
                        .join(format!("config_{active_name}")),
                    1024 * 1024,
                )?;
                let mut in_core = false;
                for line in ini.lines() {
                    let t = line.trim();
                    if let Some(sec) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                        in_core = sec.trim().eq_ignore_ascii_case("core");
                    } else if in_core {
                        if let Some((k, v)) = t.split_once(['=', ':']) {
                            if k.trim().eq_ignore_ascii_case("account") {
                                let acct = v.trim();
                                if !acct.is_empty() {
                                    return Some(acct.to_string());
                                }
                            }
                        }
                    }
                }
                None
            })?;
        crate::gcloud::token::get_cli_access_token(
            &config_dir,
            Some(&account),
            None,
            oauth_base,
            None,
        )
        .ok()
        .map(|c| c.token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn bounded_helper_output_reaps_children() {
        for script in [
            "exit 3",
            "printf '\\377'",
            "exec /bin/sleep 1",
            "exec /usr/bin/yes fake",
        ] {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", script]);
            assert_eq!(output(&mut cmd, Duration::from_millis(100)), None);
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf ok; exec 1>&-; /bin/sleep 0.03"]);
        assert_eq!(
            output(&mut cmd, Duration::from_secs(2)).as_deref(),
            Some("ok")
        );
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "exec 1>&-; exec /bin/sleep 1"]);
        assert!(output(&mut cmd, Duration::from_millis(100)).is_none());
    }

    #[test]
    fn exec_credential_version_and_expiration() {
        for invalid in [
            "",
            "not-a-timestamp",
            "2020-01-01T09:10:00Z",
            "2099-01-01T09:10:00+0800",
            "2099-01-01T09:10:00.badZ",
            "2099-01-01T09:10:0\0Z",
            "2099-02-01X09:10:00Z",
        ] {
            assert!(!valid_expiry(invalid), "{invalid}");
        }
        assert!(valid_expiry("2099-01-01T00:01:00.123Z"));
        let ok = format!(
            r#"{{"kind":"ExecCredential","apiVersion":"{V1}","status":{{"token":"demo"}}}}"#
        );
        assert_eq!(parse_reply(&ok, V1).as_deref(), Some("demo"));
        assert!(parse_reply(&ok, BETA).is_none());
        for bad in [
            r#""token":"hello\nworld""#,
            r#""token":"""#,
            r#""clientKeyData":"private","token":"x""#,
            r#""expirationTimestamp":"2001-01-01T01:02:03Z","token":"expired""#,
        ] {
            let s = ok.replace(r#""token":"demo""#, bad);
            assert!(parse_reply(&s, V1).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_the_non_interactive_sdk_plugin_may_run() {
        let home = std::env::temp_dir().join(format!("rush-022-gke-{}", std::process::id()));
        let bin = home.join("google-cloud-sdk/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let tool = bin.join(PLUGIN);
        let script = format!(
            r#"#!/bin/sh
test -n "$KUBERNETES_EXEC_INFO" || exit 2
test "$AUTH_FIXTURE" = "temp" || exit 3
case "$1" in --use_application_default_credentials) token=adc;; "") token=default;; *) exit 4;; esac
printf '{{"kind":"ExecCredential","apiVersion":"{BETA}","status":{{"token":"%s"}}}}' "$token"
"#
        );
        std::fs::write(&tool, script).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let vars = std::collections::HashMap::from([(
            "AUTH_FIXTURE".into(),
            crate::shell::Var {
                val: "old".into(),
                exported: true,
                readonly: false,
            },
        )]);
        let tmp = [
            ("HOME".into(), home.display().to_string()),
            ("PATH".into(), bin.display().to_string()),
            ("AUTH_FIXTURE".into(), "temp".into()),
        ];
        let env = Env {
            vars: &vars,
            temp: &tmp,
        };
        let cluster = Json::parse(r#"{"server":"https://cluster.invalid"}"#).unwrap();
        let run = |program: &str, extra: &str| {
            let raw = format!(
                r#"{{"command":"{program}","apiVersion":"{BETA}","provideClusterInfo":true{extra}}}"#
            );
            gke(&Json::parse(&raw).unwrap(), &cluster, &env)
        };
        assert_eq!(run(PLUGIN, "").as_deref(), Some("default"));
        assert_eq!(
            run(
                tool.to_str().unwrap(),
                r#","args":["--use_application_default_credentials"]"#
            )
            .as_deref(),
            Some("adc")
        );
        assert_eq!(
            run(PLUGIN, r#","args":[],"env":null"#).as_deref(),
            Some("default")
        );
        for (program, extra) in [
            ("other", ""),
            ("/tmp/gke-gcloud-auth-plugin", ""),
            (PLUGIN, r#","env":[{"name":"A","value":"B"}]"#),
            (PLUGIN, r#","args":["--unknown"]"#),
            (PLUGIN, r#","interactiveMode":"Always""#),
            (PLUGIN, r#","custom":"no""#),
        ] {
            assert!(run(program, extra).is_none())
        }
        std::fs::remove_dir_all(home).unwrap();
    }
}
