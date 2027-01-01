//! Integration & parity tests for Issue 017 (`gcloud` CLI integration):
//! - In-process `gcloud config get-value` / `config get` and `gcloud config list`
//!   (default INI, `--format=json`, `--format=value(...)`, section/property filters)
//! - Exact precedence: CLI flags (`--project`/`--account`/`--billing-project`/`--quiet`) >
//!   `CLOUDSDK_<SECTION>_<PROP>` env vars > `--configuration` > `CLOUDSDK_ACTIVE_CONFIG_NAME` >
//!   `$CLOUDSDK_CONFIG/active_config` > INI file
//! - Byte-for-byte stdout/stderr/exit parity against real `gcloud` (when installed)
//!   under both `LC_ALL=C` and `LC_ALL=en_US.UTF-8`, using isolated temp `CLOUDSDK_CONFIG` dirs
//! - Daemon-accelerated (`rush --daemon` + `op: "gcloud_read"` + `RUSH_GCLOUD_API_BASE`) tests:
//!   - `gcloud container clusters list --format=json` (sorting, location, auth & billing headers)
//!   - `gcloud container node-pools list --cluster <c> --format=json`
//!   - `gcloud storage buckets list --format=json` (multi-page `nextPageToken` pagination)
//!   - `gcloud auth print-access-token` (RAM caching, config-change invalidation, and zero
//!     secret leakage of `ya29.TEST_SECRET_TOKEN` into `stats.json` or `debug-*.log`)
//!   - Transparent fallback on unrecognized flags, non-JSON formats, write commands, `RUSH_EXTERNAL=1`

mod common;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
// only the macOS module `reads` uses this
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

fn rush_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rush")
}

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = PathBuf::from(format!("/tmp/rgc-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn create_test_gcloud_config(tag: &str) -> PathBuf {
    let base = unique_dir(tag);
    let cfgs = base.join("configurations");
    std::fs::create_dir_all(&cfgs).unwrap();
    // Note: gcloud writes active_config without a trailing newline.
    std::fs::write(base.join("active_config"), "default").unwrap();
    std::fs::write(
        cfgs.join("config_default"),
        "[core]\naccount = alice@example.com\nproject = demo-proj\n\n[compute]\nregion = us-central1\nzone = us-central1-a\n",
    )
    .unwrap();
    std::fs::write(
        cfgs.join("config_staging"),
        "[core]\naccount = bot@staging.iam.gserviceaccount.com\nproject = staging-proj\n\n[container]\ncluster = staging-gke\n",
    )
    .unwrap();
    std::fs::write(cfgs.join("config_empty"), "").unwrap();
    base
}

const ISOLATED_PATH: &str = "/usr/bin:/bin";

/// Trap executables named `gcloud`, `gsutil`, and `bq` placed under
/// `<home>/google-cloud-sdk/bin` (a directory recognized by
/// `google::standard_path`). Rush runs supported forms natively, and if any
/// code path falls back to executing `gcloud`, `gsutil`, or `bq`, the trap
/// logs the call and exits 99 instead of touching any real installation.
struct TrapBin {
    home: PathBuf,
    bin: PathBuf,
    log: PathBuf,
}

impl TrapBin {
    fn new(tag: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let home = unique_dir(tag);
        let bin = home.join("google-cloud-sdk/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log = home.join("trapped.log");
        for name in ["gcloud", "gsutil", "bq"] {
            let path = bin.join(name);
            let script = format!(
                "#!/bin/sh\nprintf '%s %s\\n' \"$0\" \"$*\" >> '{}'\nprintf 'ERROR: non-stub %s executed during test\\n' \"$0\" >&2\nexit 99\n",
                log.display()
            );
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { home, bin, log }
    }

    fn path(&self) -> String {
        format!("{}:{ISOLATED_PATH}", self.bin.display())
    }

    fn assert_clean(&self) {
        if self.log.exists() {
            let calls = std::fs::read_to_string(&self.log).unwrap_or_default();
            panic!("test executed non-stub gcloud/gsutil/bq:\n{calls}");
        }
    }
}

impl Drop for TrapBin {
    fn drop(&mut self) {
        let triggered = self.log.exists();
        let calls = if triggered {
            std::fs::read_to_string(&self.log).unwrap_or_default()
        } else {
            String::new()
        };
        let _ = std::fs::remove_dir_all(&self.home);
        if triggered && !std::thread::panicking() {
            panic!("test executed non-stub gcloud/gsutil/bq:\n{calls}");
        }
    }
}

/// Only allow explicit opt-in reference comparison (`RUSH_GCLOUD_REFERENCE`),
/// never searching the inherited `PATH`.
fn real_gcloud_reference() -> Option<PathBuf> {
    let raw = std::env::var_os("RUSH_GCLOUD_REFERENCE")?;
    let path = PathBuf::from(raw);
    if !path.is_absolute() || !path.is_file() {
        panic!(
            "RUSH_GCLOUD_REFERENCE must be an absolute path to an executable gcloud: {}",
            path.display()
        );
    }
    Some(path)
}

fn run_rush_gcloud(
    cmd_str: &str,
    cfg_dir: &Path,
    extra_env: &[(&str, &str)],
) -> (i32, String, String) {
    let mut cmd = common::command(rush_bin());
    cmd.args(["-c", cmd_str])
        .env("HOME", cfg_dir)
        .env("PATH", ISOLATED_PATH)
        .env("CLOUDSDK_CONFIG", cfg_dir)
        .env_remove("CLOUDSDK_ACTIVE_CONFIG_NAME")
        .env_remove("CLOUDSDK_CORE_PROJECT")
        .env_remove("CLOUDSDK_CORE_ACCOUNT")
        .env_remove("CLOUDSDK_COMPUTE_REGION")
        .env_remove("CLOUDSDK_COMPUTE_ZONE")
        .env_remove("CLOUDSDK_BILLING_QUOTA_PROJECT")
        .env_remove("CLOUDSDK_AUTH_ACCESS_TOKEN")
        .env_remove("GOOGLE_APPLICATION_CREDENTIALS")
        .env_remove("RUSH_EXTERNAL");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run rush");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_real_gcloud(
    ref_bin: &Path,
    args: &[&str],
    home_dir: &Path,
    cfg_dir: &Path,
    extra_env: &[(&str, &str)],
) -> (i32, String, String) {
    let mut cmd = common::command(ref_bin);
    cmd.args(args)
        .env("HOME", home_dir)
        .env("PATH", ISOLATED_PATH)
        .env("CLOUDSDK_CONFIG", cfg_dir)
        .env("CLOUDSDK_CORE_DISABLE_USAGE_REPORTING", "true")
        .env("CLOUDSDK_COMPONENT_MANAGER_DISABLE_UPDATE_CHECK", "true")
        .env("CLOUDSDK_CORE_DISABLE_PROMPTS", "true")
        .env_remove("CLOUDSDK_ACTIVE_CONFIG_NAME")
        .env_remove("CLOUDSDK_CORE_PROJECT")
        .env_remove("CLOUDSDK_CORE_ACCOUNT")
        .env_remove("CLOUDSDK_COMPUTE_REGION")
        .env_remove("CLOUDSDK_COMPUTE_ZONE")
        .env_remove("CLOUDSDK_BILLING_QUOTA_PROJECT")
        .env_remove("CLOUDSDK_AUTH_ACCESS_TOKEN")
        .env_remove("GOOGLE_APPLICATION_CREDENTIALS");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run reference gcloud");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

struct DaemonGuard {
    child: Child,
    dir: PathBuf,
}

impl DaemonGuard {
    fn start(dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        Self::start_limited(dir, extra_env, None)
    }

    fn start_limited(dir: &Path, extra_env: &[(&str, &str)], limit: Option<libc::rlim_t>) -> Self {
        use std::os::unix::process::CommandExt;
        let mut cmd = common::command(rush_bin());
        if let Some(max) = limit {
            // Only the child daemon is constrained, never the test runner.
            unsafe {
                cmd.pre_exec(move || {
                    let value = libc::rlimit {
                        rlim_cur: max,
                        rlim_max: max,
                    };
                    if libc::setrlimit(libc::RLIMIT_NOFILE, &value) == 0 {
                        Ok(())
                    } else {
                        Err(std::io::Error::last_os_error())
                    }
                });
            }
        }
        cmd.args(["--daemon", "--dir"])
            .arg(dir)
            .args(["--gate-limit", "4"])
            .env("HOME", dir)
            .env("PATH", ISOLATED_PATH)
            .env("CLOUDSDK_CONFIG", dir.join("gcloud-unused"))
            .env_remove("CLOUDSDK_AUTH_ACCESS_TOKEN")
            .env_remove("GOOGLE_APPLICATION_CREDENTIALS")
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
                let guard = DaemonGuard {
                    child,
                    dir: dir.to_path_buf(),
                };
                let resp = guard.rpc("{\"op\":\"status\"}");
                if resp.contains("\"ok\":true") {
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
        static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let reply_name = format!("reply-gcloud-{}-{seq}.fifo", std::process::id());
        let reply_path = self.dir.join(&reply_name);
        let _ = std::fs::remove_file(&reply_path);
        let c_reply = std::ffi::CString::new(reply_path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_reply.as_ptr(), 0o600) }, 0);
        let rfd = unsafe {
            libc::open(
                c_reply.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        assert!(rfd >= 0);

        let trimmed = req_line.trim();
        let injected = format!(
            "{},\"reply\":\"{}\"}}\n",
            trimmed.trim_end_matches('}'),
            reply_name
        );
        let c_rpc = std::ffi::CString::new(self.dir.join("rpc.fifo").to_str().unwrap()).unwrap();
        let wfd = unsafe {
            libc::open(
                c_rpc.as_ptr(),
                libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        assert!(wfd >= 0);
        let wrote = unsafe {
            libc::write(
                wfd,
                injected.as_ptr() as *const libc::c_void,
                injected.len(),
            )
        };
        unsafe { libc::close(wfd) };
        assert_eq!(wrote as usize, injected.len());

        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let n = unsafe { libc::read(rfd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n > 0 {
                let chunk = &buf[..n as usize];
                if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                    out.extend_from_slice(&chunk[..pos]);
                    break;
                }
                out.extend_from_slice(chunk);
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        unsafe { libc::close(rfd) };
        let _ = std::fs::remove_file(&reply_path);
        String::from_utf8(out).unwrap()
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

// ---------------------------------------------------------------------------
// 1. In-Process `config get-value` & `config list` Deterministic + Zero-Spawn Tests
// ---------------------------------------------------------------------------

#[test]
fn config_get_value_and_list_inproc_zero_spawn_and_precedence() {
    let cfg = create_test_gcloud_config("inproc");

    // Empty PATH proves `config get-value` and `config list` run 100% in-process with ZERO spawns!
    let (rc, out, err) = run_rush_gcloud("gcloud config get-value project", &cfg, &[("PATH", "")]);
    assert_eq!(rc, 0);
    assert_eq!(out, "demo-proj\n");
    assert_eq!(err, "");

    let (rc, out, err) = run_rush_gcloud(
        "gcloud config get-value core/project",
        &cfg,
        &[("PATH", "")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "demo-proj\n");
    assert_eq!(err, "");

    let (rc, out, err) = run_rush_gcloud("gcloud config get compute/region", &cfg, &[("PATH", "")]);
    assert_eq!(rc, 0);
    assert_eq!(out, "us-central1\n");
    assert_eq!(err, "");

    // Unset known property -> empty stdout, "(unset)\n" on stderr, exit 0
    let (rc, out, err) = run_rush_gcloud(
        "gcloud config get-value project --configuration=empty",
        &cfg,
        &[("PATH", "")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "");
    assert_eq!(err, "Your active configuration is: [empty]\n(unset)\n");

    // Built-in default: billing/quota_project -> CURRENT_PROJECT
    let (rc, out, err) = run_rush_gcloud(
        "gcloud config get-value billing/quota_project",
        &cfg,
        &[("PATH", "")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "CURRENT_PROJECT\n");
    assert_eq!(err, "");

    // Precedence chain:
    // 1. active_config file ("default") -> demo-proj
    // 2. CLOUDSDK_ACTIVE_CONFIG_NAME=staging -> staging-proj
    let (rc, out, err) = run_rush_gcloud(
        "gcloud config get-value project",
        &cfg,
        &[("PATH", ""), ("CLOUDSDK_ACTIVE_CONFIG_NAME", "staging")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "staging-proj\n");
    assert_eq!(err, "Your active configuration is: [staging]\n");

    // 3. --configuration beats CLOUDSDK_ACTIVE_CONFIG_NAME
    let (rc, out, err) = run_rush_gcloud(
        "gcloud config get-value project --configuration=default",
        &cfg,
        &[("PATH", ""), ("CLOUDSDK_ACTIVE_CONFIG_NAME", "staging")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "demo-proj\n");
    assert_eq!(err, "");

    // 4. CLOUDSDK_CORE_PROJECT beats config file
    let (rc, out, err) = run_rush_gcloud(
        "gcloud config get-value project --configuration=staging",
        &cfg,
        &[("PATH", ""), ("CLOUDSDK_CORE_PROJECT", "env-proj")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "env-proj\n");
    assert_eq!(err, "Your active configuration is: [staging]\n");

    // 5. --project CLI flag beats CLOUDSDK_CORE_PROJECT
    let (rc, out, err) = run_rush_gcloud(
        "gcloud config get-value project --project=flag-proj",
        &cfg,
        &[("PATH", ""), ("CLOUDSDK_CORE_PROJECT", "env-proj")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "flag-proj\n");
    assert_eq!(err, "");

    // 6. --account and --billing-project flags override
    let (rc, out, _) = run_rush_gcloud(
        "gcloud config get-value account --account=cli@example.com",
        &cfg,
        &[("PATH", "")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "cli@example.com\n");

    let (rc, out, _) = run_rush_gcloud(
        "gcloud config get-value billing/quota_project --billing-project=bp-999",
        &cfg,
        &[("PATH", "")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "bp-999\n");

    // 7. In-shell export and per-command temp assignment work properly
    let (rc, out, _) = run_rush_gcloud(
        "CLOUDSDK_CORE_PROJECT=inline-proj gcloud config get-value project",
        &cfg,
        &[("PATH", "")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "inline-proj\n");

    let (rc, out, _) = run_rush_gcloud(
        "export CLOUDSDK_COMPUTE_ZONE=asia-east1-b; gcloud config get-value compute/zone",
        &cfg,
        &[("PATH", "")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "asia-east1-b\n");

    // 8. `gcloud config list` default INI, --format=json, --format=value(...)
    let (rc, out, err) = run_rush_gcloud("gcloud config list", &cfg, &[("PATH", "")]);
    assert_eq!(rc, 0);
    assert_eq!(
        out,
        "[compute]\nregion = us-central1\nzone = us-central1-a\n[core]\naccount = alice@example.com\nproject = demo-proj\n"
    );
    assert_eq!(err, "\nYour active configuration is: [default]\n");

    let (rc, out, err) = run_rush_gcloud("gcloud config list --format=json", &cfg, &[("PATH", "")]);
    assert_eq!(rc, 0);
    assert_eq!(
        out,
        "{\n  \"compute\": {\n    \"region\": \"us-central1\",\n    \"zone\": \"us-central1-a\"\n  },\n  \"core\": {\n    \"account\": \"alice@example.com\",\n    \"project\": \"demo-proj\"\n  }\n}\n"
    );
    assert_eq!(err, "");

    let (rc, out, err) = run_rush_gcloud(
        "gcloud config list --format='value(core.project,compute.region)'",
        &cfg,
        &[("PATH", "")],
    );
    assert_eq!(rc, 0);
    assert_eq!(out, "demo-proj\tus-central1\n");
    assert_eq!(err, "");

    let _ = std::fs::remove_dir_all(&cfg);
}

// ---------------------------------------------------------------------------
// 2. Exact Parity Against Real `gcloud` (LC_ALL=C and LC_ALL=en_US.UTF-8)
// ---------------------------------------------------------------------------

#[test]
fn config_parity_against_real_gcloud_both_locales() {
    let Some(ref_bin) = real_gcloud_reference() else {
        eprintln!(
            "SKIPPED: RUSH_GCLOUD_REFERENCE is not set (expected explicit path to gcloud 594.0.1)"
        );
        return;
    };

    let cfg = create_test_gcloud_config("parity");
    let ref_home = unique_dir("parity-ref-home");
    let (_, ver_out, _) = run_real_gcloud(&ref_bin, &["--version"], &ref_home, &cfg, &[]);
    if !ver_out.contains("Google Cloud SDK 594.0.1") {
        eprintln!(
            "NOTE: RUSH_GCLOUD_REFERENCE version differs from spec 594.0.1:\n{}",
            ver_out.lines().next().unwrap_or("")
        );
    }

    type ParityCase<'a> = (&'a str, Vec<&'a str>, Vec<(&'a str, &'a str)>);
    let cases: Vec<ParityCase<'_>> = vec![
        (
            "gcloud config get-value project",
            vec!["config", "get-value", "project"],
            vec![],
        ),
        (
            "gcloud config get-value core/project",
            vec!["config", "get-value", "core/project"],
            vec![],
        ),
        (
            "gcloud config get-value compute/region",
            vec!["config", "get-value", "compute/region"],
            vec![],
        ),
        (
            "gcloud config get-value billing/quota_project",
            vec!["config", "get-value", "billing/quota_project"],
            vec![],
        ),
        (
            "gcloud config get-value project --project=flag-proj",
            vec!["config", "get-value", "project", "--project=flag-proj"],
            vec![("CLOUDSDK_CORE_PROJECT", "env-proj")],
        ),
        (
            "gcloud config get-value project",
            vec!["config", "get-value", "project"],
            vec![("CLOUDSDK_CORE_PROJECT", "env-proj")],
        ),
        (
            "gcloud config get-value project --configuration=staging",
            vec!["config", "get-value", "project", "--configuration=staging"],
            vec![("CLOUDSDK_ACTIVE_CONFIG_NAME", "default")],
        ),
        (
            "gcloud config get-value project --configuration=empty",
            vec!["config", "get-value", "project", "--configuration=empty"],
            vec![],
        ),
        ("gcloud config list", vec!["config", "list"], vec![]),
        (
            "gcloud config list --format=json",
            vec!["config", "list", "--format=json"],
            vec![],
        ),
        (
            "gcloud config list --format='value(core.project,compute.region)'",
            vec![
                "config",
                "list",
                "--format=value(core.project,compute.region)",
            ],
            vec![],
        ),
        (
            "gcloud config list --configuration=staging --format=json",
            vec!["config", "list", "--configuration=staging", "--format=json"],
            vec![],
        ),
        (
            "gcloud config list --project=override-proj",
            vec!["config", "list", "--project=override-proj"],
            vec![("CLOUDSDK_COMPUTE_ZONE", "europe-west1-b")],
        ),
        (
            "gcloud config list core/",
            vec!["config", "list", "core/"],
            vec![],
        ),
        (
            "gcloud config list compute/region",
            vec!["config", "list", "compute/region"],
            vec![],
        ),
        (
            "gcloud config list compute/region --configuration=empty",
            vec!["config", "list", "compute/region", "--configuration=empty"],
            vec![],
        ),
    ];

    for locale in ["C", "en_US.UTF-8"] {
        for (rush_cmd, gcloud_args, extra) in &cases {
            let mut env = extra.clone();
            env.push(("LC_ALL", locale));
            let (r_rc, r_out, r_err) = run_rush_gcloud(rush_cmd, &cfg, &env);
            let (g_rc, g_out, g_err) =
                run_real_gcloud(&ref_bin, gcloud_args, &ref_home, &cfg, &env);
            assert_eq!(
                r_rc, g_rc,
                "exit code mismatch for `{rush_cmd}` (LC_ALL={locale})"
            );
            assert_eq!(
                r_out, g_out,
                "stdout mismatch for `{rush_cmd}` (LC_ALL={locale})"
            );
            assert_eq!(
                r_err, g_err,
                "stderr mismatch for `{rush_cmd}` (LC_ALL={locale})"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&ref_home);
    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn test_helpers_isolate_path_home_and_trap_google_binaries() {
    for dir in ISOLATED_PATH.split(':') {
        for bin in ["gcloud", "gsutil", "bq"] {
            assert!(
                !Path::new(dir).join(bin).exists(),
                "ISOLATED_PATH unexpectedly contains {bin} in {dir}"
            );
        }
    }
    let trap = TrapBin::new("trap-self-test");
    let cfg = create_test_gcloud_config("trap-cfg");
    let trap_path = trap.path();
    // Default isolated PATH (no extra_env) must not inherit real gcloud from test runner.
    let (rc, out, err) = run_rush_gcloud("gcloud config get project", &cfg, &[]);
    assert_eq!((rc, out.as_str(), err.as_str()), (0, "demo-proj\n", ""));
    // Native config command with standard-path TrapBin must stay in-process and never hit the trap.
    let (rc, out, err) = run_rush_gcloud(
        "gcloud config get project",
        &cfg,
        &[("HOME", trap.home.to_str().unwrap()), ("PATH", &trap_path)],
    );
    assert_eq!((rc, out.as_str(), err.as_str()), (0, "demo-proj\n", ""));
    trap.assert_clean();

    // Executing a non-stub gcloud/gsutil/bq via TrapBin must record and fail (exit 99).
    for name in ["gcloud", "gsutil", "bq"] {
        let out = common::command(trap.bin.join(name))
            .env("HOME", &trap.home)
            .env("CLOUDSDK_CONFIG", &cfg)
            .env("PATH", &trap_path)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(99), "{name} trap should exit 99");
    }
    let calls = std::fs::read_to_string(&trap.log).unwrap();
    for name in ["gcloud", "gsutil", "bq"] {
        assert!(calls.contains(name), "trap log missing {name}: {calls}");
    }
    // Clear log before Drop so the self-test itself passes cleanly.
    let _ = std::fs::remove_file(&trap.log);
    let _ = std::fs::remove_dir_all(&cfg);
}

// ---------------------------------------------------------------------------
// 3. Daemon-Accelerated API Commands + Auth Token Caching & Secret Redaction
// ---------------------------------------------------------------------------

#[test]
fn gcloud_daemon_api_mock_server_and_token_redaction() {
    let cfg = create_test_gcloud_config("api");

    // Check if loopback TCP bind+connect is permitted in this environment (Seatbelt fallback)
    let loopback_listener = TcpListener::bind("127.0.0.1:0").ok().filter(|l| {
        let addr = l.local_addr().ok();
        addr.is_some_and(|a| std::net::TcpStream::connect(a).is_ok())
    });

    if loopback_listener.is_none() {
        // Under strict Seatbelt no-network, still verify daemon `gcloud_read` auth_token,
        // fallback on unknown kind, and zero secret leakage into stats.json / debug-*.log.
        let dir = unique_dir("daemon-sandbox");
        let daemon = DaemonGuard::start(&dir, &[("RUSH_GCLOUD_API_BASE", "http://127.0.0.1:1")]);
        let _ = daemon.rpc("{\"op\":\"set_debug\",\"session_id\":\"gc-dbg\",\"enabled\":true}");

        let (rc, out, err) = run_rush_gcloud(
            "gcloud auth print-access-token",
            &cfg,
            &[
                ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
                ("HANGAR_SESSION_ID", "gc-dbg"),
                ("CLOUDSDK_AUTH_ACCESS_TOKEN", "ya29.TEST_SECRET_TOKEN"),
            ],
        );
        assert_eq!(rc, 0, "stderr={err}");
        assert_eq!(out, "ya29.TEST_SECRET_TOKEN\n");

        let unk = daemon.rpc(r#"{"op":"gcloud_read","kind":"compute_instances_delete"}"#);
        assert!(unk.contains("\"fallback\":true"), "got: {unk}");

        thread::sleep(Duration::from_millis(120));
        let st = daemon.rpc("{\"op\":\"status\"}");
        daemon.stop();
        assert_no_token_leak(&dir, &st, "ya29.TEST_SECRET_TOKEN");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&cfg);
        return;
    }

    let listener = loopback_listener.unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let captured_reqs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured_reqs);

    let server = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                    captured_bg.lock().unwrap().push(req.clone());
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let (status, body) = match (method, path) {
                        ("GET", "/v1/projects/demo-proj/locations/-/clusters") => (
                            "200 OK",
                            r#"{"clusters":[{"name":"z-cluster","zone":"us-east1-b","status":"RUNNING"},{"name":"a-cluster","zone":"us-central1-a","status":"RUNNING"}]}"#,
                        ),
                        ("GET", "/v1/projects/demo-proj/locations/us-central1-a/clusters") => (
                            "200 OK",
                            r#"{"clusters":[{"name":"a-cluster","zone":"us-central1-a","status":"RUNNING"}]}"#,
                        ),
                        (
                            "GET",
                            "/v1/projects/demo-proj/locations/us-central1-a/clusters/a-cluster/nodePools",
                        ) => (
                            "200 OK",
                            r#"{"nodePools":[{"name":"default-pool","initialNodeCount":3,"status":"RUNNING"}]}"#,
                        ),
                        ("GET", "/storage/v1/b?project=demo-proj&projection=full") => (
                            "200 OK",
                            r#"{"kind":"storage#buckets","items":[{"name":"bucket-alpha","location":"US"}],"nextPageToken":"page2tok"}"#,
                        ),
                        (
                            "GET",
                            "/storage/v1/b?project=demo-proj&projection=full&pageToken=page2tok",
                        ) => (
                            "200 OK",
                            r#"{"kind":"storage#buckets","items":[{"name":"bucket-beta","location":"ASIA"}]}"#,
                        ),
                        ("GET", "/v1/projects/forbidden-proj/locations/-/clusters") => (
                            "403 Forbidden",
                            r#"{"error":{"code":403,"message":"Permission denied for ya29.TEST_SECRET_TOKEN"}}"#,
                        ),
                        _ => (
                            "404 Not Found",
                            r#"{"error":{"code":404,"message":"Not Found"}}"#,
                        ),
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let trap = TrapBin::new("daemon-api-trap");
    let trap_path = trap.path();
    let base_url = format!("http://{addr}");
    let dir = unique_dir("daemon-api");
    let daemon = DaemonGuard::start(
        &dir,
        &[
            ("HOME", trap.home.to_str().unwrap()),
            ("PATH", &trap_path),
            ("RUSH_GCLOUD_API_BASE", &base_url),
            ("NO_PROXY", "127.0.0.1,localhost"),
            ("no_proxy", "127.0.0.1,localhost"),
        ],
    );
    let _ = daemon.rpc("{\"op\":\"set_debug\",\"session_id\":\"gc-dbg\",\"enabled\":true}");

    let common_env = [
        ("HOME", trap.home.to_str().unwrap()),
        ("PATH", trap_path.as_str()),
        ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
        ("HANGAR_SESSION_ID", "gc-dbg"),
        ("CLOUDSDK_AUTH_ACCESS_TOKEN", "ya29.TEST_SECRET_TOKEN"),
    ];

    // 1. `gcloud container clusters list --format=json` (all locations `-`, sorted by (zone, name))
    let (rc, out, err) = run_rush_gcloud(
        "gcloud container clusters list --format=json --billing-project=quota-p1",
        &cfg,
        &common_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(err, "");
    let pos_a = out.find("\"a-cluster\"").expect("missing a-cluster");
    let pos_z = out.find("\"z-cluster\"").expect("missing z-cluster");
    assert!(
        pos_a < pos_z,
        "expected clusters sorted by (zone, name), got:\n{out}"
    );

    // 2. `gcloud container clusters list --zone=us-central1-a --format=json`
    let (rc, out, err) = run_rush_gcloud(
        "gcloud container clusters list --zone=us-central1-a --format=json",
        &cfg,
        &common_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("\"a-cluster\"") && !out.contains("\"z-cluster\""));

    // 3. `gcloud container node-pools list --cluster a-cluster --format=json` (zone from config)
    let (rc, out, err) = run_rush_gcloud(
        "gcloud container node-pools list --cluster a-cluster --format=json",
        &cfg,
        &common_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(
        out.contains("\"default-pool\"") && out.contains("\"initialNodeCount\": 3"),
        "got:\n{out}"
    );

    // 4. `gcloud storage buckets list --format=json` (multi-page pagination!)
    let (rc, out, err) = run_rush_gcloud(
        "gcloud storage buckets list --format=json",
        &cfg,
        &common_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(
        out.contains("\"bucket-alpha\"") && out.contains("\"bucket-beta\""),
        "expected paginated buckets, got:\n{out}"
    );

    // 5. HTTP 403 error redacts any leaked token in error body!
    let (rc, _out, err) = run_rush_gcloud(
        "gcloud container clusters list --project=forbidden-proj --format=json",
        &cfg,
        &common_env,
    );
    assert_eq!(rc, 1);
    assert!(
        err.contains("ResponseError: code=403") && err.contains("[REDACTED]"),
        "expected redacted 403 error, got: {err}"
    );
    assert!(
        !err.contains("ya29.TEST_SECRET_TOKEN"),
        "secret token leaked into stderr: {err}"
    );

    // 6. `gcloud auth print-access-token` via daemon respects CLOUDSDK_AUTH_ACCESS_TOKEN
    let (rc, out, err) = run_rush_gcloud("gcloud auth print-access-token", &cfg, &common_env);
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(out, "ya29.TEST_SECRET_TOKEN\n");

    // Verify mock server saw Authorization: Bearer ya29.TEST_SECRET_TOKEN and X-Goog-User-Project
    {
        let reqs = captured_reqs.lock().unwrap();
        assert!(
            reqs.iter()
                .any(|r| r.contains("Authorization: Bearer ya29.TEST_SECRET_TOKEN")),
            "expected Bearer auth header in requests"
        );
        assert!(
            reqs.iter()
                .any(|r| r.contains("X-Goog-User-Project: quota-p1")),
            "expected X-Goog-User-Project header in requests"
        );
    }

    // 7. Verify `rush_daemon_calls > 0` and ZERO token leakage in stats.json, debug-*.log, or RPC status!
    thread::sleep(Duration::from_millis(120));
    trap.assert_clean();
    let st = daemon.rpc("{\"op\":\"status\"}");
    assert!(
        !st.contains("\"rush_daemon_calls\":0"),
        "expected rush_daemon_calls > 0, got: {st}"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    daemon.stop();

    assert!(
        dir.join("debug-gc-dbg.log").exists(),
        "expected debug-gc-dbg.log to exist for redaction check"
    );
    assert!(dir.join("stats.json").exists(), "expected stats.json");
    assert_no_token_leak(&dir, &st, "ya29.TEST_SECRET_TOKEN");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&cfg);
}

fn assert_no_token_leak(dir: &Path, status_json: &str, secret: &str) {
    assert!(
        !status_json.contains(secret),
        "secret {secret} leaked into status JSON"
    );
    assert!(
        !status_json.contains("Bearer "),
        "Bearer header leaked into status JSON"
    );
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(
                !content.contains(secret),
                "secret {secret} leaked into {}",
                path.display()
            );
            assert!(
                !content.contains("ya29."),
                "ya29.* token prefix leaked into {}",
                path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Daemon RAM Token Cache Hit + Account/Config Invalidation + Transparent Fallbacks
// ---------------------------------------------------------------------------

#[test]
fn auth_token_ram_cache_invalidation_and_transparent_fallbacks() {
    let cfg = create_test_gcloud_config("cache");
    let dir = unique_dir("daemon-cache");
    let bin_dir = dir.join("fakebin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let count_file = dir.join("gcloud-auth-calls.log");
    let fake_gcloud = bin_dir.join("gcloud");
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = \"auth\" ] && [ \"$2\" = \"print-access-token\" ]; then\n\
           echo \"call:${{CLOUDSDK_ACTIVE_CONFIG_NAME:-default}}:$3\" >> \"{}\"\n\
           n=$(/usr/bin/wc -l < \"{}\" | /usr/bin/tr -d ' ')\n\
           echo \"ya29.CACHED_TOKEN_${{CLOUDSDK_ACTIVE_CONFIG_NAME:-default}}_$n\"\n\
           exit 0\n\
         fi\n\
         echo \"FALLBACK_GCLOUD:$*\"\n",
        count_file.display(),
        count_file.display()
    );
    std::fs::write(&fake_gcloud, script).unwrap();
    unsafe {
        let c = std::ffi::CString::new(fake_gcloud.to_str().unwrap()).unwrap();
        libc::chmod(c.as_ptr(), 0o755);
    }
    let path_env = format!("{}:/usr/bin:/bin", bin_dir.display());

    let daemon = DaemonGuard::start(&dir, &[("PATH", &path_env)]);
    let _ = daemon.rpc("{\"op\":\"set_debug\",\"session_id\":\"cache-dbg\",\"enabled\":true}");

    // Only the daemon gets the fake token provider. An actual PATH shadow
    // in the client must take precedence over native dispatch.
    let mut run_env = [
        ("PATH", ""),
        ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
        ("HANGAR_SESSION_ID", "cache-dbg"),
    ];

    // First call populates RAM cache
    let (rc1, out1, err1) = run_rush_gcloud("gcloud auth print-access-token", &cfg, &run_env);
    assert_eq!(rc1, 0, "stderr={err1}");
    assert_eq!(out1, "ya29.CACHED_TOKEN_default_1\n");

    // Second call with same active config/account hits daemon RAM cache (same token, no second spawn!)
    let (rc2, out2, _) = run_rush_gcloud("gcloud auth print-access-token", &cfg, &run_env);
    assert_eq!(rc2, 0);
    assert_eq!(out2, "ya29.CACHED_TOKEN_default_1\n");
    let calls_so_far = std::fs::read_to_string(&count_file).unwrap();
    assert_eq!(
        calls_so_far.lines().count(),
        1,
        "expected exactly 1 real gcloud auth spawn (cached on 2nd call), got:\n{calls_so_far}"
    );

    // Switching --configuration=staging invalidates / misses cache and fetches a fresh token
    let (rc3, out3, _) = run_rush_gcloud(
        "gcloud auth print-access-token --configuration=staging",
        &cfg,
        &run_env,
    );
    assert_eq!(rc3, 0);
    assert_eq!(out3, "ya29.CACHED_TOKEN_staging_2\n");

    // Switching --account also uses a separate cache entry
    let (rc4, out4, _) = run_rush_gcloud(
        "gcloud auth print-access-token --account=other@example.com",
        &cfg,
        &run_env,
    );
    assert_eq!(rc4, 0);
    assert_eq!(out4, "ya29.CACHED_TOKEN_default_3\n");

    run_env[0].1 = path_env.as_str();
    // Transparent fallbacks hit our fake `gcloud` sentinel:
    // 1. Non-JSON format on container clusters list
    let (rc_fb1, out_fb1, _) = run_rush_gcloud("gcloud container clusters list", &cfg, &run_env);
    assert_eq!(rc_fb1, 0);
    assert_eq!(out_fb1, "FALLBACK_GCLOUD:container clusters list\n");

    // 2. Unrecognized flag (--filter) on container clusters list
    let (rc_fb2, out_fb2, _) = run_rush_gcloud(
        "gcloud container clusters list --format=json --filter=status=RUNNING",
        &cfg,
        &run_env,
    );
    assert_eq!(rc_fb2, 0);
    assert!(out_fb2.starts_with("FALLBACK_GCLOUD:"));

    // 3. Write command (`container clusters create`) always falls back
    let (rc_fb3, out_fb3, _) = run_rush_gcloud(
        "gcloud container clusters create my-cluster --format=json",
        &cfg,
        &run_env,
    );
    assert_eq!(rc_fb3, 0);
    assert!(out_fb3.starts_with("FALLBACK_GCLOUD:"));

    // 4. `RUSH_EXTERNAL=1` bypasses in-process config get-value too
    let (rc_fb4, out_fb4, _) = run_rush_gcloud(
        "RUSH_EXTERNAL=1 gcloud config get-value project",
        &cfg,
        &run_env,
    );
    assert_eq!(rc_fb4, 0);
    assert_eq!(out_fb4, "FALLBACK_GCLOUD:config get-value project\n");

    thread::sleep(Duration::from_millis(120));
    let st = daemon.rpc("{\"op\":\"status\"}");
    daemon.stop();

    assert!(
        st.contains("\"route\":\"rush_daemon_auth\""),
        "helper missing: {st}"
    );
    assert!(
        st.contains("\"route\":\"rush_daemon\""),
        "cache hit missing: {st}"
    );

    // Cached tokens must NEVER leak to disk or status JSON
    assert_no_token_leak(&dir, &st, "ya29.CACHED_TOKEN_default_1");
    assert_no_token_leak(&dir, &st, "ya29.CACHED_TOKEN_staging_2");
    assert_no_token_leak(&dir, &st, "ya29.CACHED_TOKEN_default_3");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&cfg);
}

// Share the isolated daemon and FIFO test harness with Issue 022.
#[cfg(target_os = "macos")]
#[path = "google/reads.rs"]
mod reads;
