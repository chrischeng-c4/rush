//! Integration tests for Issue #393 Work A:
//! - `gcloud config set`, `unset`, `get`/`get-value`, `list` (including `--all` & YAML)
//! - `gcloud config configurations list|create|activate|describe|rename|delete`
//! - Concurrent config writes without INI corruption
//! - `gcloud --version` / `-v` / `version` without and with original `gcloud`
//! - Unsupported `gcloud` forms: hand over once when original `gcloud` is installed;
//!   explain why and exit 3 when original `gcloud` is absent (across `-c`, pipelines,
//!   command substitution, `--agent-prefix`, and `zsh`/`bash`/`sh` shims).

mod common;

use std::fs;
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const RUSH: &str = env!("CARGO_BIN_EXE_rush");

struct Home(common::Fixture);

impl Home {
    fn new(tag: &str) -> Self {
        let fx = common::Fixture::new(tag);
        fs::create_dir_all(fx.dir.join("work")).unwrap();
        Self(fx)
    }

    fn root(&self) -> &Path {
        &self.0.dir
    }

    fn cfg(&self) -> PathBuf {
        self.root().join(".config/gcloud")
    }

    fn work(&self) -> PathBuf {
        self.root().join("work")
    }

    /// Install a fake `gcloud` in `$HOME/google-cloud-sdk/bin/gcloud` (a standard
    /// SDK path recognized by `google::standard_path`), recording each invocation.
    fn install_standard_gcloud(&self, log: &Path, exit_code: i32) -> PathBuf {
        let bin = self.root().join("google-cloud-sdk/bin");
        fs::create_dir_all(&bin).unwrap();
        let path = bin.join("gcloud");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nprintf 'ORIGINAL_GCLOUD:%s\\n' \"$*\"\nexit {exit_code}\n",
            log.display()
        );
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    fn run_raw(
        &self,
        cmd_str: &str,
        path: &str,
        extra: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> Output {
        let mut cmd = common::command(RUSH);
        cmd.args(["-c", cmd_str])
            .current_dir(self.work())
            .env("HOME", self.root())
            .env("CLOUDSDK_CONFIG", self.cfg())
            .env("PATH", path)
            .env("LC_ALL", "C")
            .env_remove("CLOUDSDK_ACTIVE_CONFIG_NAME")
            .env_remove("CLOUDSDK_CORE_PROJECT")
            .env_remove("CLOUDSDK_CORE_ACCOUNT")
            .env_remove("CLOUDSDK_COMPUTE_REGION")
            .env_remove("CLOUDSDK_COMPUTE_ZONE")
            .env_remove("CLOUDSDK_BILLING_QUOTA_PROJECT")
            .env_remove("CLOUDSDK_AUTH_ACCESS_TOKEN")
            .env_remove("CLOUDSDK_CORE_DISABLE_PROMPTS")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        if let Some(input) = stdin {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().expect("spawn rush");
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            child.wait_with_output().expect("wait rush")
        } else {
            cmd.stdin(Stdio::null()).output().expect("run rush")
        }
    }

    fn run(&self, cmd_str: &str) -> (i32, String, String) {
        let out = self.run_raw(cmd_str, "/usr/bin:/bin", &[], None);
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn run_env(&self, cmd_str: &str, extra: &[(&str, &str)]) -> (i32, String, String) {
        let out = self.run_raw(cmd_str, "/usr/bin:/bin", extra, None);
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

#[test]
fn config_set_unset_get_list_without_original_gcloud() {
    let h = Home::new("393a-config-rw");

    // Fresh empty CLOUDSDK_CONFIG: `config set` auto-creates `default`.
    let (rc, out, err) = h.run("gcloud config set project demo-proj");
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(out, "");
    assert_eq!(err, "Updated property [core/project].\n");
    assert_eq!(
        fs::read_to_string(h.cfg().join("active_config")).unwrap(),
        "default"
    );
    assert!(h.cfg().join("config_sentinel").exists());

    let (rc, out, err) = h.run("gcloud config get project");
    assert_eq!((rc, out.as_str(), err.as_str()), (0, "demo-proj\n", ""));

    let (rc, out, err) = h.run("gcloud config set compute/zone us-central1-a");
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(out, "");
    assert_eq!(err, "Updated property [compute/zone].\n");

    let (rc, out, err) = h.run("gcloud config get-value compute/zone");
    assert_eq!((rc, out.as_str(), err.as_str()), (0, "us-central1-a\n", ""));

    // Boolean validation matches SDK 594.0.1.
    let (rc, _, err) = h.run("gcloud config set core/disable_prompts true");
    assert_eq!(rc, 0, "stderr={err}");
    let (rc, out, err) = h.run("gcloud config set core/disable_prompts notabool");
    assert_eq!(rc, 1, "out={out} err={err}");
    assert!(out.is_empty());
    assert!(
        err.contains("Possible values:") && err.contains("bool.html"),
        "err={err}"
    );

    // Percent sign escaping for Python ConfigParser compatibility, round-tripped cleanly.
    let (rc, _, err) = h.run("gcloud config set proxy/password 'p%w'");
    assert_eq!(rc, 0, "stderr={err}");
    let raw_ini = fs::read_to_string(h.cfg().join("configurations/config_default")).unwrap();
    assert!(raw_ini.contains("password = p%%w"), "ini=\n{raw_ini}");
    let (rc, out, err) = h.run("gcloud config get proxy/password");
    assert_eq!((rc, out.as_str(), err.as_str()), (0, "p%w\n", ""));

    // Environment variable override warning on `config set`.
    let (rc, out, err) = h.run_env(
        "gcloud config set project new-proj",
        &[("CLOUDSDK_CORE_PROJECT", "env-proj")],
    );
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(out, "");
    assert!(
        err.contains(
            "WARNING: Property [project] is overridden by environment setting [CLOUDSDK_CORE_PROJECT=env-proj]"
        ),
        "err={err}"
    );
    assert!(
        err.contains("Updated property [core/project]."),
        "err={err}"
    );

    // `config unset` removes property and is idempotent.
    let (rc, out, err) = h.run("gcloud config unset compute/zone");
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(out, "");
    assert_eq!(err, "Unset property [compute/zone].\n");
    let (rc, out, err) = h.run("gcloud config get compute/zone");
    assert_eq!((rc, out.as_str(), err.as_str()), (0, "", "(unset)\n"));
    let (rc, _, err) = h.run("gcloud config unset compute/zone");
    assert_eq!(rc, 0, "idempotent unset err={err}");

    // `config list --all` for a section shows unset properties too.
    let (rc, out, err) = h.run("gcloud config list compute/ --all");
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("[compute]\n"), "out={out}");
    assert!(out.contains("zone (unset)\n"), "out={out}");
    assert!(out.contains("region (unset)\n"), "out={out}");

    // `config list <prop> --all` is rejected like SDK 594.0.1.
    let (rc, out, err) = h.run("gcloud config list core/project --all");
    assert_eq!(rc, 1, "out={out} err={err}");
    assert!(err.contains("--all"), "err={err}");

    // `config list --format=yaml`.
    let (rc, out, err) = h.run("gcloud config list core/ --format=yaml");
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("core:\n"), "out={out}");
    assert!(out.contains("project: new-proj\n"), "out={out}");

    // Read-only `NONE` configuration and missing configuration errors.
    let (rc, out, err) = h.run("gcloud config set project x --configuration=NONE");
    assert_eq!(rc, 1, "out={out} err={err}");
    assert!(
        err.contains("Properties in configuration [NONE] cannot be set."),
        "err={err}"
    );
    let (rc, out, err) = h.run("gcloud config set project x --configuration=does-not-exist");
    assert_eq!(rc, 1, "out={out} err={err}");
    assert!(
        err.contains("Cannot set property in configuration [does-not-exist], it does not exist."),
        "err={err}"
    );

    // Unknown section / property & invalid syntax errors (exit 1, not exit 3).
    let (rc, _, err) = h.run("gcloud config set bogus_sec/prop val");
    assert_eq!(rc, 1, "err={err}");
    assert!(
        err.contains("Section \"bogus_sec\" does not exist."),
        "err={err}"
    );
    let (rc, _, err) = h.run("gcloud config set core/not_a_prop val");
    assert_eq!(rc, 1, "err={err}");
    assert!(
        err.contains("Section [core] has no property [not_a_prop]."),
        "err={err}"
    );
    let (rc, _, err) = h.run("gcloud config get core/");
    assert_eq!(rc, 1, "err={err}");
    assert!(err.contains("SECTION/"), "err={err}");
}

#[test]
fn config_configurations_lifecycle_without_original_gcloud() {
    let h = Home::new("393a-cfgs");

    // `configurations list` on empty config dir auto-creates `default`.
    let (rc, out, err) = h.run("gcloud config configurations list");
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("NAME"), "out={out}");
    assert!(out.contains("IS_ACTIVE"), "out={out}");
    assert!(out.contains("COMPUTE_DEFAULT_ZONE"), "out={out}");
    assert!(out.contains("default"), "out={out}");
    assert!(out.contains("True"), "out={out}");
    assert!(h.cfg().join("configurations/config_default").exists());

    // `create` activates by default.
    let (rc, out, err) = h.run("gcloud config configurations create staging");
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(out, "");
    assert!(err.contains("Created [staging]."), "err={err}");
    assert!(err.contains("Activated [staging]."), "err={err}");
    assert_eq!(
        fs::read_to_string(h.cfg().join("active_config")).unwrap(),
        "staging"
    );

    // `create --no-activate` keeps `staging` active.
    let (rc, out, err) = h.run("gcloud config configurations create dev --no-activate");
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(out, "");
    assert!(err.contains("Created [dev]."), "err={err}");
    assert!(
        err.contains("gcloud config configurations activate dev"),
        "err={err}"
    );
    assert_eq!(
        fs::read_to_string(h.cfg().join("active_config")).unwrap(),
        "staging"
    );

    // Duplicate & invalid names rejected (exit 1).
    let (rc, _, err) = h.run("gcloud config configurations create staging");
    assert_eq!(rc, 1);
    assert!(err.contains("already exists"), "err={err}");
    for bad in ["BadName", "1abc", "a_b", "NONE"] {
        let (rc, _, err) = h.run(&format!("gcloud config configurations create {bad}"));
        assert_eq!(rc, 1, "bad={bad} err={err}");
        assert!(err.contains("Invalid name"), "bad={bad} err={err}");
    }

    // Set properties on staging and dev.
    assert_eq!(h.run("gcloud config set project staging-proj").0, 0);
    assert_eq!(h.run("gcloud config set account bot@staging.invalid").0, 0);
    assert_eq!(
        h.run("gcloud config set project dev-proj --configuration=dev")
            .0,
        0
    );

    // `configurations list --format=json` shows file-only properties (env overrides do NOT leak).
    let (rc, out, err) = h.run_env(
        "gcloud config configurations list --format=json",
        &[("CLOUDSDK_CORE_PROJECT", "env-should-not-appear")],
    );
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("\"name\": \"default\""), "out={out}");
    assert!(out.contains("\"name\": \"dev\""), "out={out}");
    assert!(out.contains("\"name\": \"staging\""), "out={out}");
    assert!(out.contains("\"project\": \"staging-proj\""), "out={out}");
    assert!(!out.contains("env-should-not-appear"), "out={out}");
    // Sorted order: default < dev < staging.
    assert!(out.find("\"default\"").unwrap() < out.find("\"dev\"").unwrap());
    assert!(out.find("\"dev\"").unwrap() < out.find("\"staging\"").unwrap());

    // `configurations list --format=value(name,is_active)`.
    let (rc, out, err) =
        h.run("gcloud config configurations list --format='value(name,is_active)'");
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(out, "default\tFalse\ndev\tFalse\nstaging\tTrue\n");

    // `configurations describe` YAML, JSON, NONE, and missing.
    let (rc, out, err) = h.run("gcloud config configurations describe staging");
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("is_active: true\n"), "out={out}");
    assert!(out.contains("name: staging\n"), "out={out}");
    assert!(out.contains("project: staging-proj\n"), "out={out}");
    let (rc, out, err) = h.run("gcloud config configurations describe NONE --format=json");
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("\"name\": \"NONE\""), "out={out}");
    assert!(out.contains("\"is_active\": false"), "out={out}");
    let (rc, _, err) = h.run("gcloud config configurations describe ghost");
    assert_eq!(rc, 1);
    assert!(
        err.contains("The configuration [ghost] does not exist."),
        "err={err}"
    );

    // `activate` valid, NONE, and missing.
    let (rc, out, err) = h.run("gcloud config configurations activate default");
    assert_eq!(
        (rc, out.as_str(), err.as_str()),
        (0, "", "Activated [default].\n")
    );
    assert_eq!(
        fs::read_to_string(h.cfg().join("active_config")).unwrap(),
        "default"
    );
    let (rc, out, err) = h.run("gcloud config configurations activate NONE");
    assert_eq!(
        (rc, out.as_str(), err.as_str()),
        (0, "", "Activated [NONE].\n")
    );
    let (rc, _, err) = h.run("gcloud config configurations activate ghost");
    assert_eq!(rc, 1);
    assert!(err.contains("does not exist"), "err={err}");
    assert_eq!(h.run("gcloud config configurations activate default").0, 0);

    // `rename` inactive config preserves its properties.
    let (rc, out, err) = h.run("gcloud config configurations rename dev --new-name=qa");
    assert_eq!(
        (rc, out.as_str(), err.as_str()),
        (0, "", "Renamed [dev] to be [qa].\n")
    );
    assert!(!h.cfg().join("configurations/config_dev").exists());
    assert!(h.cfg().join("configurations/config_qa").exists());
    let (rc, out, _) = h.run("gcloud config get project --configuration=qa");
    assert_eq!((rc, out.as_str()), (0, "dev-proj\n"));

    // Cannot rename active config (even when overridden by --configuration).
    let (rc, _, err) =
        h.run("gcloud config configurations rename default --new-name=other --configuration=qa");
    assert_eq!(rc, 1);
    assert!(err.contains("active"), "err={err}");
    // Cannot rename onto existing name.
    let (rc, _, err) = h.run("gcloud config configurations rename qa --new-name=staging");
    assert_eq!(rc, 1);
    assert!(err.contains("already exists"), "err={err}");

    // `delete` prompts unless -q; answering "n" cancels without deleting.
    let out = h.run_raw(
        "gcloud config configurations delete qa",
        "/usr/bin:/bin",
        &[],
        Some("n\n"),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Aborted by user"), "stderr={stderr}");
    assert!(h.cfg().join("configurations/config_qa").exists());

    // `delete -q` deletes multiple inactive configurations.
    let (rc, out, err) = h.run("gcloud config configurations delete qa staging -q");
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(out, "");
    assert!(
        err.contains("The following configurations will be deleted:"),
        "err={err}"
    );
    assert!(err.contains("Deleted [qa]."), "err={err}");
    assert!(err.contains("Deleted [staging]."), "err={err}");
    assert!(!h.cfg().join("configurations/config_qa").exists());
    assert!(!h.cfg().join("configurations/config_staging").exists());

    // Cannot delete active configuration.
    let (rc, _, err) = h.run("gcloud config configurations delete default -q");
    assert_eq!(rc, 1);
    assert!(err.contains("is set as active"), "err={err}");
}

#[test]
fn concurrent_config_set_preserves_valid_ini_and_leaves_no_temp_files() {
    let h = Home::new("393a-concurrent");
    // Seed default configuration first.
    assert_eq!(h.run("gcloud config set project base-proj").0, 0);

    let pairs = [
        ("compute/zone", "us-central1-a"),
        ("compute/region", "us-central1"),
        ("run/region", "us-east1"),
        ("artifacts/location", "us"),
        ("builds/timeout", "600"),
        ("functions/region", "europe-west1"),
        ("dataproc/region", "asia-east1"),
        ("deploy/region", "us-west1"),
    ];
    let mut children = Vec::new();
    for (k, v) in pairs {
        let mut cmd = common::command(RUSH);
        cmd.args(["-c", &format!("gcloud config set {k} {v}")])
            .current_dir(h.work())
            .env("HOME", h.root())
            .env("CLOUDSDK_CONFIG", h.cfg())
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        children.push((k, v, cmd.spawn().expect("spawn concurrent config set")));
    }
    for (k, v, child) in children {
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{k}={v} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    for (k, v) in pairs {
        let (rc, out, err) = h.run(&format!("gcloud config get {k}"));
        assert_eq!(rc, 0, "{k} err={err}");
        assert_eq!(out, format!("{v}\n"), "lost write for {k}");
    }

    // No stray temporary files left in `configurations/`.
    let entries: Vec<String> = fs::read_dir(h.cfg().join("configurations"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["config_default".to_string()]);
}

#[test]
fn gcloud_version_without_and_with_original() {
    let h = Home::new("393a-version");

    // Without original gcloud on PATH: outputs SDK 594.0.1 + rush version.
    for cmd in ["gcloud --version", "gcloud -v", "gcloud version"] {
        let (rc, out, err) = h.run(cmd);
        assert_eq!(rc, 0, "{cmd}: err={err}");
        assert_eq!(err, "", "{cmd}: err={err}");
        assert!(
            out.starts_with("Google Cloud SDK 594.0.1\n"),
            "{cmd}: out={out:?}"
        );
        assert!(out.contains("rush "), "{cmd}: out={out:?}");
    }
    let (rc, out, err) = h.run("gcloud version --format=json");
    assert_eq!(rc, 0, "err={err}");
    assert!(
        out.contains("\"Google Cloud SDK\": \"594.0.1\""),
        "out={out}"
    );
    assert!(out.contains("\"rush\":"), "out={out}");

    // With original gcloud installed at a standard path: hands over once.
    let log = h.root().join("calls.log");
    let bin = h.install_standard_gcloud(&log, 0);
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let out = h.run_raw("gcloud --version", &path, &[], None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "ORIGINAL_GCLOUD:--version\n"
    );
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
}

#[test]
fn unsupported_gcloud_forms_without_original_report_reason_and_exit_3() {
    let h = Home::new("393a-unsupported");

    let cases = [
        ("gcloud run deploy my-svc", "run deploy"),
        (
            "gcloud compute instances create vm1",
            "compute instances create",
        ),
        ("gcloud storage cp a b", "storage cp"),
        (
            "gcloud config set project p --installation",
            "--installation",
        ),
        (
            "gcloud container clusters list --format=json --unknown-flag",
            "--unknown-flag",
        ),
        ("gcloud config list --format=csv", "--format=csv"),
        ("gcloud --help", "--help"),
        ("gcloud", "gcloud"),
    ];
    for (cmd, needle) in cases {
        let (rc, out, err) = h.run(cmd);
        assert_eq!(rc, 3, "{cmd}: out={out:?} err={err:?}");
        assert!(out.is_empty(), "{cmd}: stdout should be empty, got {out:?}");
        assert!(
            err.contains(needle),
            "{cmd}: stderr should mention {needle:?}, got {err:?}"
        );
        assert!(
            err.contains("original gcloud"),
            "{cmd}: stderr should mention original gcloud, got {err:?}"
        );
        assert!(
            !err.contains("command not found"),
            "{cmd}: stderr must not say command not found, got {err:?}"
        );
    }

    // Non-standard transport env var on API read without original -> exit 3 naming var.
    let (rc, out, err) = h.run_env(
        "gcloud projects list --format=json",
        &[("HTTPS_PROXY", "http://127.0.0.1:8080")],
    );
    assert_eq!(rc, 3, "out={out:?} err={err:?}");
    assert!(out.is_empty());
    assert!(err.contains("HTTPS_PROXY"), "err={err:?}");

    // RUSH_EXTERNAL=1 still bypasses native handling (exit 127 when absent).
    let (rc, _, err) = h.run_env("gcloud run deploy my-svc", &[("RUSH_EXTERNAL", "1")]);
    assert_eq!(rc, 127, "err={err:?}");

    // RUSH_TOOL_STRICT=1 still exits 125.
    let (rc, _, err) = h.run_env("gcloud run deploy my-svc", &[("RUSH_TOOL_STRICT", "1")]);
    assert_eq!(rc, 125, "err={err:?}");

    // Pipeline & command substitution.
    let (rc, out, err) = h.run("gcloud run deploy my-svc | cat; echo rc=${PIPESTATUS:-$?}");
    assert_eq!(rc, 0, "err={err}");
    assert!(err.contains("run deploy"), "err={err}");
    assert!(err.contains("original gcloud"), "err={err}");
    let _ = out;

    let (rc, out, err) =
        h.run(r#"out=$(gcloud run deploy my-svc); rc=$?; printf 'rc=%d out=%s\n' "$rc" "$out""#);
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(out, "rc=3 out=\n");
    assert!(err.contains("run deploy"), "err={err}");
    assert!(!err.contains("command not found"), "err={err}");

    // --agent-prefix and zsh/bash/sh shims.
    let snap_dir = h.root().join("shell-snapshots");
    fs::create_dir_all(&snap_dir).unwrap();
    let snapshot = snap_dir.join("snapshot-zsh-1-gcloud.sh");
    fs::write(&snapshot, "# Snapshot file\nexport PATH='/usr/bin:/bin'\n").unwrap();
    let cwd_file = h.root().join("cwd-out");
    let inv = format!(
        "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL \
         NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
         {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
         {{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; }} >/dev/null 2>&1 || true && \
         eval 'gcloud run deploy my-svc' < /dev/null && pwd -P >| {}",
        snapshot.display(),
        cwd_file.display()
    );
    let mut prefix_cmd = common::command(RUSH);
    common::isolated(&mut prefix_cmd)
        .env("HOME", h.root())
        .env("CLOUDSDK_CONFIG", h.cfg())
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .current_dir(h.work())
        .stdin(Stdio::null())
        .args(["--agent-prefix", &inv]);
    let prefix_out = prefix_cmd.output().unwrap();
    assert_eq!(prefix_out.status.code(), Some(3), "{prefix_out:?}");
    let p_err = String::from_utf8_lossy(&prefix_out.stderr);
    assert!(
        p_err.contains("run deploy") && p_err.contains("original gcloud"),
        "{p_err:?}"
    );

    let shim_dir = h.root().join("shims");
    fs::create_dir_all(&shim_dir).unwrap();
    for name in ["zsh", "bash", "sh"] {
        symlink(RUSH, shim_dir.join(name)).unwrap();
    }
    let shim_path = format!("{}:/usr/bin:/bin", shim_dir.display());
    for name in ["zsh", "bash", "sh"] {
        let mut c = common::command(shim_dir.join(name));
        common::isolated(&mut c)
            .env("HOME", h.root())
            .env("CLOUDSDK_CONFIG", h.cfg())
            .env("PATH", &shim_path)
            .env("RUSH_SHIM_DIR", &shim_dir)
            .env("LC_ALL", "C")
            .current_dir(h.work())
            .stdin(Stdio::null())
            .args(["-c", "gcloud run deploy my-svc"]);
        let out = c.output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{name} shim: {out:?}");
        let s_err = String::from_utf8_lossy(&out.stderr);
        assert!(
            s_err.contains("run deploy") && s_err.contains("original gcloud"),
            "{name} shim: {s_err:?}"
        );
    }
}

#[test]
fn unsupported_gcloud_forms_with_original_installed_hand_over_once() {
    let h = Home::new("393a-handover");
    let log = h.root().join("calls.log");
    let bin = h.install_standard_gcloud(&log, 7);
    let path = format!("{}:/usr/bin:/bin", bin.display());

    // Supported commands run natively without ever spawning original gcloud.
    let out = h.run_raw("gcloud config set project native-proj", &path, &[], None);
    assert_eq!(out.status.code(), Some(0));
    let out = h.run_raw("gcloud config get project", &path, &[], None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "native-proj\n");
    let out = h.run_raw("gcloud config configurations list", &path, &[], None);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        !log.exists(),
        "native config commands must not spawn original gcloud"
    );

    // Unsupported commands hand over to original gcloud exactly once.
    for (idx, cmd) in [
        "gcloud run deploy my-svc",
        "gcloud config set project p --installation",
        "gcloud compute instances create vm1",
    ]
    .iter()
    .enumerate()
    {
        let out = h.run_raw(cmd, &path, &[], None);
        assert_eq!(out.status.code(), Some(7), "{cmd}: {out:?}");
        let expected_args = cmd.strip_prefix("gcloud ").unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("ORIGINAL_GCLOUD:{expected_args}\n")
        );
        let calls = fs::read_to_string(&log).unwrap();
        assert_eq!(
            calls.lines().count(),
            idx + 1,
            "expected exactly 1 call for {cmd}, log:\n{calls}"
        );
    }
}

#[test]
fn sensitive_env_override_is_redacted_in_config_set_warning() {
    let h = Home::new("393a-redact");
    let (rc, out, err) = h.run_env(
        "gcloud config set auth/client_secret new-val",
        &[("CLOUDSDK_AUTH_CLIENT_SECRET", "super-secret-client-val")],
    );
    assert_eq!(rc, 0, "out={out:?} err={err:?}");
    assert!(
        !err.contains("super-secret-client-val"),
        "client_secret leaked in stderr: {err:?}"
    );
    assert!(err.contains("CLOUDSDK_AUTH_CLIENT_SECRET"), "err={err:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn tty_stdout_runs_supported_reads_natively_without_original_gcloud() {
    use std::io::Read;
    use std::net::TcpListener;
    use std::os::fd::FromRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    let h = Home::new("393a-tty");
    assert_eq!(h.run("gcloud config set project tty-proj").0, 0);

    // Loopback mock API server serving `projects list`.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let srv = thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            if stop_srv.load(Ordering::Relaxed) {
                break;
            }
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let body =
                r#"{"projects":[{"projectId":"tty-proj","name":"TTY Proj","projectNumber":"42"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });

    // Start isolated rush daemon with PATH lacking gcloud.
    let ddir = h.root().join("daemon");
    fs::create_dir_all(&ddir).unwrap();
    let mut dcmd = common::command(RUSH);
    dcmd.args(["--daemon", "--dir"])
        .arg(&ddir)
        .env("HOME", h.root())
        .env("CLOUDSDK_CONFIG", h.cfg())
        .env("PATH", "/usr/bin:/bin")
        .env("RUSH_GCLOUD_API_BASE", &base)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut daemon = dcmd.spawn().unwrap();
    let sock = ddir.join("rpc.sock");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && UnixStream::connect(&sock).is_err() {
        thread::sleep(Duration::from_millis(20));
    }

    // Run `gcloud projects list --format=json` with stdout attached to a real PTY.
    let (mut master, mut slave) = (-1, -1);
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        0
    );
    let stdout_tty = unsafe { Stdio::from_raw_fd(slave) };
    let mut cmd = common::command(RUSH);
    cmd.args(["-c", "gcloud projects list --format=json"])
        .current_dir(h.work())
        .env("HOME", h.root())
        .env("CLOUDSDK_CONFIG", h.cfg())
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("RUSH_DAEMON_DIR", &ddir)
        .env("CLOUDSDK_AUTH_ACCESS_TOKEN", "ya29.fake-tty-tok")
        .stdin(Stdio::null())
        .stdout(stdout_tty)
        .stderr(Stdio::piped());
    let child = cmd.spawn().unwrap();
    drop(cmd);
    let mut master_file = unsafe { fs::File::from_raw_fd(master) };
    let mut pty_out = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match master_file.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => pty_out.extend_from_slice(&tmp[..n]),
        }
    }
    let out = child.wait_with_output().unwrap();
    unsafe {
        libc::kill(daemon.id() as libc::pid_t, libc::SIGTERM);
    }
    let _ = daemon.wait();
    stop.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    srv.join().unwrap();

    let pty_text = String::from_utf8_lossy(&pty_out);
    let err_text = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "expected TTY read to succeed without original gcloud: pty={pty_text:?} err={err_text:?}"
    );
    assert!(
        pty_text.contains("\"projectId\": \"tty-proj\""),
        "pty={pty_text:?}"
    );
}

#[test]
fn config_set_and_rename_preserve_restrictive_permissions() {
    let h = Home::new("393a-perms");
    assert_eq!(h.run("gcloud config set project perm-proj").0, 0);
    let cfg_file = h.cfg().join("configurations/config_default");
    fs::set_permissions(&cfg_file, fs::Permissions::from_mode(0o600)).unwrap();

    // Updating an existing 0600 file must not widen its permissions.
    assert_eq!(h.run("gcloud config set compute/region us-central1").0, 0);
    let mode = fs::metadata(&cfg_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "config_default mode widened to {mode:o}");

    // Renaming a 0600 inactive config must preserve 0600 on the destination.
    assert_eq!(
        h.run("gcloud config configurations create secret-cfg --no-activate")
            .0,
        0
    );
    let old_file = h.cfg().join("configurations/config_secret-cfg");
    fs::set_permissions(&old_file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        h.run("gcloud config configurations rename secret-cfg --new-name=renamed-cfg")
            .0,
        0
    );
    let new_file = h.cfg().join("configurations/config_renamed-cfg");
    let new_mode = fs::metadata(&new_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(new_mode, 0o600, "renamed mode widened to {new_mode:o}");
}

#[test]
fn config_set_validates_project_before_lock_or_creating_default() {
    // 1. Fresh empty config dir: invalid values MUST NOT create any config files.
    let fresh = Home::new("393a-proj-fresh");
    for cmd in [
        "gcloud config set project 'bad project!'",
        "gcloud config set core/project BadCaps",
        "gcloud config set project My-Project",
        "gcloud config set project ''",
    ] {
        let (rc, out, err) = fresh.run(cmd);
        assert_eq!(rc, 1, "{cmd}: out={out:?} err={err:?}");
        assert!(out.is_empty(), "{cmd}: out={out:?}");
        assert!(
            err.contains("Invalid value for property [core/project]:"),
            "{cmd}: err={err:?}"
        );
        assert!(
            err.contains("gcloud config set project PROJECT_ID"),
            "{cmd}: missing help text in err={err:?}"
        );
        assert!(
            !fresh.cfg().join("active_config").exists(),
            "{cmd} created active_config"
        );
        assert!(
            !fresh.cfg().join("configurations").exists(),
            "{cmd} created configurations/"
        );
        assert!(
            !fresh.cfg().join("config_sentinel").exists(),
            "{cmd} created config_sentinel"
        );
    }

    // 2. Existing valid config: failed writes leave the file byte-for-byte identical.
    let h = Home::new("393a-proj-existing");
    let (rc, _, err) = h.run("gcloud config set project demo-123");
    assert_eq!(rc, 0, "err={err}");
    let cfg_file = h.cfg().join("configurations/config_default");
    let before = fs::read(&cfg_file).unwrap();

    for bad in [
        "bad project!",
        "BadCaps",
        "bad-",
        "google.com:Bad",
        "a".repeat(64).as_str(),
    ] {
        let cmd = format!("gcloud config set project '{bad}'");
        let (rc, out, err) = h.run(&cmd);
        assert_eq!(rc, 1, "{cmd}: out={out:?} err={err:?}");
        assert!(out.is_empty());
        assert!(
            err.contains("Invalid value for property [core/project]:"),
            "{cmd}: err={err:?}"
        );
        assert_eq!(
            fs::read(&cfg_file).unwrap(),
            before,
            "{cmd} modified config_default"
        );
    }
    let (rc, out, _) = h.run("gcloud config get project");
    assert_eq!((rc, out.as_str()), (0, "demo-123\n"));

    // Legacy leading-digit IDs, domain prefixes, and pure-numeric IDs are all
    // accepted by SDK 594.0.1's actual `_VALID_PROJECT_REGEX`.
    for ok in ["123-legacy", "123456789101", "google.com:my-proj", "a"] {
        let (rc, _, err) = h.run(&format!("gcloud config set project {ok}"));
        assert_eq!(rc, 0, "{ok}: err={err}");
        let (rc, out, _) = h.run("gcloud config get project");
        assert_eq!((rc, out.as_str()), (0, format!("{ok}\n").as_str()));
    }
}

#[test]
fn config_set_enforces_all_sdk_local_validators_and_choices() {
    let h = Home::new("393a-validators");
    let existing_file = h.root().join("ca.pem");
    fs::write(&existing_file, "fake-ca").unwrap();
    // Seed a valid config file to verify every rejection preserves bytes exactly.
    assert_eq!(h.run("gcloud config set project valid-proj").0, 0);
    let cfg_file = h.cfg().join("configurations/config_default");
    let before = fs::read(&cfg_file).unwrap();

    let bad_cases: &[(&str, &str, &str)] = &[
        // BooleanValidator
        ("core/disable_prompts", "notabool", "Possible values:"),
        // EndpointOverrideValidator
        (
            "api_endpoint_overrides/run",
            "https://run.googleapis.com",
            "ending with a trailing '/'",
        ),
        (
            "api_endpoint_overrides/run",
            "ftp://run.googleapis.com/",
            "http:// or https://",
        ),
        // StorageGrpcEndpointOverrideValidator
        (
            "api_endpoint_overrides/storage_grpc",
            "not-an-endpoint",
            "hostname:port",
        ),
        // AccessPolicyValidator / AccessContextManagerOrganizationValidator
        ("access_context_manager/policy", "abc", "policy number"),
        (
            "access_context_manager/organization",
            "org-1",
            "organization ID number",
        ),
        // IntegerValidator (>= 0)
        ("core/max_log_days", "-1", "greater than or equal to 0"),
        ("grpc/http2_lookahead_bytes", "abc", "integer values"),
        // PositiveIntegerValidator (> 0)
        ("grpc/max_metadata_size", "0", "positive integer"),
        (
            "storage/task_graph_debugging_snapshot_duration",
            "-5",
            "positive integer",
        ),
        // BuildTimeoutValidator
        ("builds/timeout", "0s", "positive time duration"),
        ("app/cloud_build_timeout", "notaduration", "duration"),
        ("container/build_timeout", "-10s", "positive time duration"),
        // HumanReadableByteAmountValidator
        ("storage/copy_chunk_size", "10XB", "Invalid"),
        ("storage/multipart_threshold", "abc", "INTEGER[UNIT]"),
        // ExistingAbsoluteFilepathValidator
        (
            "core/custom_ca_certs_file",
            "/nonexistent/path/ca.pem",
            "must exist",
        ),
        (
            "context_aware/auto_discovery_file_path",
            "ca.pem",
            "must exist",
        ),
        // UserAgentHeaderValueValidator
        ("metrics/environment", "   ", "whitespace only"),
        ("metrics/request_attribution", "café", "ASCII"),
        // Choices (representative set across sections)
        ("proxy/type", "ftp", "is not one of"),
        ("run/platform", "ecs", "is not one of"),
        ("core/format", "xml", "is not one of"),
        ("core/show_structured_logs", "sometimes", "is not one of"),
        ("core/console_log_format", "fancy", "is not one of"),
        ("core/interactive_ux_style", "normal", "is not one of"),
        ("core/color_theme", "NORMAL", "is not one of"),
        ("core/assert", "write", "is not one of"),
        ("core/command_impl", "rust", "is not one of"),
        ("core/resource_completion_style", "auto", "is not one of"),
        ("declarative/client_type", "tf", "is not one of"),
        ("declarative/format", "json", "is not one of"),
        ("metastore/tier", "free", "is not one of"),
        ("regional/endpoint_mode", "local", "is not one of"),
        ("regional/endpoint_compatibility", "maybe", "is not one of"),
        ("secrets/replication-policy", "manual", "is not one of"),
        ("storage/check_hashes", "crc", "is not one of"),
        (
            "storage/multiprocessing_default_method",
            "thread",
            "is not one of",
        ),
        ("storage/preferred_api", "xml", "is not one of"),
    ];
    for &(prop, val, needle) in bad_cases {
        let cmd = format!("gcloud config set {prop} '{val}'");
        let (rc, out, err) = h.run(&cmd);
        assert_eq!(rc, 1, "{cmd}: out={out:?} err={err:?}");
        assert!(out.is_empty(), "{cmd}: out={out:?}");
        assert!(
            err.contains(&format!("Invalid value for property [{prop}]:")),
            "{cmd}: err={err:?}"
        );
        assert!(
            err.contains(needle),
            "{cmd}: expected {needle:?} in err={err:?}"
        );
        assert_eq!(
            fs::read(&cfg_file).unwrap(),
            before,
            "{cmd} modified config_default"
        );
    }

    // Valid values across every validator class succeed.
    let ok_cases = [
        ("core/disable_prompts", ""),
        ("core/disable_prompts", "none"),
        ("core/disable_prompts", "yes"),
        ("api_endpoint_overrides/run", "https://run.googleapis.com/"),
        ("api_endpoint_overrides/storage_grpc", "localhost:8080"),
        (
            "api_endpoint_overrides/storage_grpc",
            "dns:///storage.googleapis.com",
        ),
        ("access_context_manager/policy", "12345"),
        ("access_context_manager/organization", "67890"),
        ("core/max_log_days", "0"),
        ("core/max_log_days", " 10 "),
        ("grpc/max_metadata_size", "4096"),
        ("builds/timeout", "600"),
        ("builds/timeout", " 600 "),
        ("builds/timeout", "10m"),
        ("builds/timeout", "PT1H30M"),
        ("storage/copy_chunk_size", "16MiB"),
        ("storage/multipart_threshold", "100M"),
        ("core/custom_ca_certs_file", existing_file.to_str().unwrap()),
        ("metrics/environment", "my-agent/1.0"),
        ("proxy/type", "socks5"),
        ("run/platform", "managed"),
        ("storage/check_hashes", "if_fast_else_fail"),
    ];
    for (prop, val) in ok_cases {
        let cmd = format!("gcloud config set {prop} '{val}'");
        let (rc, _, err) = h.run(&cmd);
        assert_eq!(rc, 0, "{cmd}: err={err}");
    }
}

#[test]
fn classify_rejects_unsupported_flags_on_config_commands() {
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
        "gcloud config set core/project val --installation",
        "gcloud config unset core/project --installation",
        "gcloud config set core/project val --verbosity=warning",
        "gcloud config set core/project val --impersonate-service-account=a@b.invalid",
        "gcloud config set core/project val --all",
        "gcloud config configurations list --filter=name=default",
        "gcloud config configurations list --new-name=x",
        "gcloud config configurations list --format=table",
        "gcloud config configurations describe default --format=table",
        "gcloud config configurations activate dev --activate",
        "gcloud config configurations create dev --all",
        "gcloud config configurations delete dev --all",
        "gcloud config configurations rename dev --all",
    ] {
        assert_eq!(
            classify(unsupported),
            "external",
            "must classify unsupported `{unsupported}` as external"
        );
    }

    for supported in [
        "gcloud config set core/project val --project=demo-proj",
        "gcloud config unset core/project --quiet",
        "gcloud config configurations list --format=json",
        "gcloud config configurations create dev --activate",
        "gcloud config configurations create dev --no-activate",
        "gcloud config configurations describe dev --all --format=yaml",
        "gcloud config configurations rename dev --new-name=prod",
        "gcloud config configurations activate dev",
        "gcloud config configurations delete dev",
    ] {
        assert_eq!(
            classify(supported),
            "in-process",
            "must classify supported `{supported}` as in-process"
        );
    }
}

#[test]
fn isolated_path_has_no_non_stub_gcloud_gsutil_or_bq() {
    for dir in "/usr/bin:/bin".split(':') {
        for bin in ["gcloud", "gsutil", "bq"] {
            assert!(
                !Path::new(dir).join(bin).exists(),
                "isolated PATH unexpectedly contains {bin} in {dir}"
            );
        }
    }
}
