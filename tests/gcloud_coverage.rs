//! Epic #391 階段 0：gcloud 指令覆蓋表驗證測試。
//!
//! 驗證項目：
//! 1. 產生的資料記錄固定版本 SDK 594.0.1、SHA-256 與 Apache-2.0 授權聲明。
//! 2. GA、beta、alpha 清單完整、欄位合法、排序可重現。
//! 3. 每個指令的 native / partial / unsupported 狀態完全以 rush 自己的
//!    `gcloud::classify`（透過 `rush --agent-coverage`）核對，不靠手寫清單。
//! 4. 核對器能抓出「宣稱支援但實際交給原版」以及「實際支援但覆蓋表漏列」。
//! 5. 執行期陷阱測試：已宣稱支援的指令在暫存 HOME 與假服務下不落入 PATH 上的假 gcloud。
//! 6. 產生器對合成 SDK 只讀檔不執行 SDK，且設定 `RUSH_GCLOUD_SDK_DIR` 時可逐位元組重現。

mod common;
#[allow(dead_code)]
mod gcloud_suite;

use gcloud_suite::{
    classify_all, generate_from_sdk, load_all_commands, load_global_flags, load_metadata,
    load_status, load_track, report, root, sha256_hex, verify_status, CommandEntry, FlagSpec,
    StatusEntry, SDK_LICENSE, SDK_TARBALL_SHA256, SDK_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

fn rush_bin() -> &'static Path {
    Path::new(common::RUSH)
}

fn new_cmd(program: &Path) -> std::process::Command {
    common::command(program)
}

fn temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("rush-gcloud-cov-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn sha256_matches_standard_test_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn metadata_records_pinned_sdk_version_sha256_and_apache_license() {
    let dir = root();
    let meta = load_metadata(&dir).expect("load metadata.tsv");
    assert_eq!(
        meta.get("sdk_version").map(String::as_str),
        Some(SDK_VERSION)
    );
    assert_eq!(
        meta.get("sdk_tarball_sha256").map(String::as_str),
        Some(SDK_TARBALL_SHA256)
    );
    assert_eq!(meta.get("license").map(String::as_str), Some(SDK_LICENSE));
    let comp_sha = meta
        .get("completions_sha256")
        .expect("completions_sha256 present");
    assert_eq!(comp_sha.len(), 64, "completions_sha256 must be 64 hex");
    assert!(comp_sha
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

    let license =
        std::fs::read_to_string(dir.join("LICENSE")).expect("LICENSE file must be present");
    assert!(
        license.contains("Apache") && license.contains("2.0"),
        "LICENSE must retain Apache-2.0 notice"
    );
    assert!(
        license.contains(SDK_VERSION) && license.contains(SDK_TARBALL_SHA256),
        "LICENSE must record pinned SDK version and tarball sha256"
    );
}

#[test]
fn inventory_covers_ga_beta_alpha_and_is_deterministically_sorted() {
    let dir = root();
    let globals = load_global_flags(&dir).expect("load global_flags.tsv");
    assert!(
        globals.len() >= 15,
        "expected SDK root global flags, got {}",
        globals.len()
    );
    for required in ["--project", "--account", "--format", "--quiet", "--help"] {
        assert!(
            globals.iter().any(|f| f.name == required),
            "missing global flag {required}"
        );
    }

    for (track, min_public) in [("ga", 5_500usize), ("beta", 4_500), ("alpha", 5_500)] {
        let cmds = load_track(&dir, track).expect("load track");
        let public: Vec<&CommandEntry> = cmds.iter().filter(|c| c.visibility == "public").collect();
        assert!(
            public.len() >= min_public,
            "{track}: expected >= {min_public} public commands, got {}",
            public.len()
        );
        // Sorted strictly by command name with no duplicates within a track.
        let mut prev: Option<&str> = None;
        for c in &cmds {
            assert_eq!(c.track, track);
            if let Some(p) = prev {
                assert!(
                    p < c.command.as_str(),
                    "{track}: not strictly sorted: {p:?} >= {:?}",
                    c.command
                );
            }
            prev = Some(&c.command);
            assert!(
                matches!(c.impl_kind.as_str(), "declarative" | "python"),
                "{track} {}: bad impl_kind {}",
                c.command,
                c.impl_kind
            );
            if c.impl_kind == "python" {
                assert!(
                    !c.has_hooks,
                    "{track} {}: python command should not have declarative hooks",
                    c.command
                );
            }
            assert!(
                matches!(c.read_only.as_str(), "true" | "false" | "unknown"),
                "{track} {}: bad read_only {}",
                c.command,
                c.read_only
            );
            assert!(
                matches!(c.visibility.as_str(), "public" | "hidden"),
                "{track} {}: bad visibility {}",
                c.command,
                c.visibility
            );
            for f in &c.flags {
                assert!(
                    f.name.starts_with("--"),
                    "{track} {}: bad flag {}",
                    c.command,
                    f.name
                );
                assert!(
                    matches!(f.kind.as_str(), "bool" | "value" | "dynamic" | "choices"),
                    "{track} {} {}: bad flag kind {}",
                    c.command,
                    f.name,
                    f.kind
                );
            }
        }
    }

    // Spot-check key GA commands: Python, hidden alias, declarative pure & with hooks.
    let ga = load_track(&dir, "ga").unwrap();
    let find_ga = |name: &str| {
        ga.iter()
            .find(|c| c.command == name)
            .unwrap_or_else(|| panic!("missing GA command {name}"))
    };
    let get_val = find_ga("config get-value");
    assert_eq!(get_val.visibility, "hidden");
    assert_eq!(get_val.impl_kind, "python");
    assert_eq!(get_val.read_only, "true");

    let cfg_get = find_ga("config get");
    assert_eq!(cfg_get.visibility, "public");
    assert_eq!(cfg_get.impl_kind, "python");
    assert_eq!(cfg_get.read_only, "true");

    let comp_list = find_ga("compute instances list");
    assert_eq!(comp_list.impl_kind, "python");
    assert_eq!(comp_list.read_only, "true");
    assert!(comp_list.flags.iter().any(|f| f.name == "--zones"));

    let run_list = find_ga("run services list");
    assert_eq!(run_list.impl_kind, "python");
    assert_eq!(run_list.read_only, "true");

    let storage_ls = find_ga("storage ls");
    assert_eq!(storage_ls.impl_kind, "python");
    assert!(storage_ls.flags.iter().any(|f| f.name == "--recursive"));

    // Declarative commands exist in both pure and hook-bearing forms.
    assert!(ga
        .iter()
        .any(|c| c.impl_kind == "declarative" && !c.has_hooks));
    assert!(ga
        .iter()
        .any(|c| c.impl_kind == "declarative" && c.has_hooks));
    // `topic` help pages and `preview` track must not leak into GA.
    assert!(!ga.iter().any(|c| c.command.starts_with("topic ")));
    assert!(!ga.iter().any(|c| c.command.starts_with("preview ")));
}

#[test]
fn coverage_status_matches_live_rush_classify() {
    let dir = root();
    let commands = load_all_commands(&dir).expect("load_all_commands");
    let globals = load_global_flags(&dir).expect("load_global_flags");
    let claimed = load_status(&dir).expect("load_status");
    assert_eq!(
        claimed.len(),
        commands.len(),
        "status.tsv must have one row per inventory command"
    );

    if let Err(errors) = verify_status(rush_bin(), new_cmd, &commands, &globals, &claimed) {
        panic!(
            "coverage status does not match live rush gcloud::classify ({} mismatches):\n{}",
            errors.len(),
            errors.join("\n")
        );
    }

    // Sanity check: Rush currently handles at least the 017/022c commands as partial.
    let supported: BTreeSet<&str> = claimed
        .iter()
        .filter(|s| s.track == "ga" && matches!(s.status.as_str(), "native" | "partial"))
        .map(|s| s.command.as_str())
        .collect();
    for must_have in [
        "config get-value",
        "config get",
        "config list",
        "auth print-access-token",
        "projects list",
        "container clusters list",
        "compute instances list",
        "run services list",
        "storage ls",
        "storage buckets list",
        "scheduler jobs list",
    ] {
        assert!(
            supported.contains(must_have),
            "expected {must_have} to be supported by rush"
        );
    }
}

#[test]
fn verifier_catches_false_support_claim_and_overclaim() {
    let globals = vec![
        FlagSpec {
            name: "--project".into(),
            kind: "dynamic".into(),
        },
        FlagSpec {
            name: "--verbosity".into(),
            kind: "choices".into(),
        },
    ];
    let commands = vec![
        CommandEntry {
            track: "ga".into(),
            command: "compute instances create".into(),
            impl_kind: "python".into(),
            has_hooks: false,
            read_only: "false".into(),
            visibility: "public".into(),
            flags: vec![FlagSpec {
                name: "--zone".into(),
                kind: "dynamic".into(),
            }],
        },
        CommandEntry {
            track: "ga".into(),
            command: "projects list".into(),
            impl_kind: "python".into(),
            has_hooks: false,
            read_only: "true".into(),
            visibility: "public".into(),
            flags: vec![
                FlagSpec {
                    name: "--limit".into(),
                    kind: "value".into(),
                },
                FlagSpec {
                    name: "--uri".into(),
                    kind: "bool".into(),
                },
            ],
        },
    ];

    // 1. False claim: claiming an unsupported command (`compute instances create`) is partial.
    let poisoned_unsupported = vec![
        StatusEntry {
            track: "ga".into(),
            command: "compute instances create".into(),
            status: "partial".into(),
            route: "daemon".into(),
            example: "compute instances create item".into(),
            supported_flags: 1,
            total_flags: 3,
        },
        StatusEntry {
            track: "ga".into(),
            command: "projects list".into(),
            status: "partial".into(),
            route: "daemon".into(),
            example: "projects list".into(),
            supported_flags: 2,
            total_flags: 4,
        },
    ];
    let err = verify_status(
        rush_bin(),
        new_cmd,
        &commands,
        &globals,
        &poisoned_unsupported,
    )
    .expect_err("must reject false support claim for unsupported command");
    assert!(
        err.iter()
            .any(|m| m.contains("compute instances create") && m.contains("unsupported")),
        "expected error naming `compute instances create`, got: {err:#?}"
    );

    // 2. Over-claim: claiming a partial command (`projects list`) is fully native.
    let poisoned_native = vec![
        StatusEntry {
            track: "ga".into(),
            command: "compute instances create".into(),
            status: "unsupported".into(),
            route: "-".into(),
            example: String::new(),
            supported_flags: 0,
            total_flags: 3,
        },
        StatusEntry {
            track: "ga".into(),
            command: "projects list".into(),
            status: "native".into(),
            route: "daemon".into(),
            example: "projects list".into(),
            supported_flags: 4,
            total_flags: 4,
        },
    ];
    let err = verify_status(rush_bin(), new_cmd, &commands, &globals, &poisoned_native)
        .expect_err("must reject over-claim of native for partial command");
    assert!(
        err.iter()
            .any(|m| m.contains("projects list") && m.contains("partial")),
        "expected error naming `projects list`, got: {err:#?}"
    );

    // 3. Reverse check: claiming a supported command (`projects list`) is unsupported.
    let missing_claim = vec![
        StatusEntry {
            track: "ga".into(),
            command: "compute instances create".into(),
            status: "unsupported".into(),
            route: "-".into(),
            example: String::new(),
            supported_flags: 0,
            total_flags: 3,
        },
        StatusEntry {
            track: "ga".into(),
            command: "projects list".into(),
            status: "unsupported".into(),
            route: "-".into(),
            example: String::new(),
            supported_flags: 0,
            total_flags: 4,
        },
    ];
    let err = verify_status(rush_bin(), new_cmd, &commands, &globals, &missing_claim)
        .expect_err("must catch unclaimed supported command");
    assert!(
        err.iter().any(|m| m.contains("projects list")),
        "expected error naming `projects list`, got: {err:#?}"
    );
}

#[test]
fn claimed_commands_do_not_delegate_to_original_gcloud_at_runtime() {
    let dir = root();
    let claimed = load_status(&dir).expect("load_status");
    let fx = temp_dir("runtime-trap");
    let home = fx.join("home");
    // Place the trap at `$HOME/google-cloud-sdk/bin/gcloud` so `google::standard_path`
    // treats it as a standard gcloud installation path.
    let fake_bin = home.join("google-cloud-sdk/bin");
    let gcloud_cfg = home.join(".config/gcloud");
    let cfgs = gcloud_cfg.join("configurations");
    std::fs::create_dir_all(&fake_bin).unwrap();
    std::fs::create_dir_all(&cfgs).unwrap();

    // Trap `gcloud` script on PATH: fails loud with exit 99 if Rush delegates to it.
    let trap = fake_bin.join("gcloud");
    std::fs::write(
        &trap,
        "#!/bin/sh\necho DELEGATED_TO_ORIGINAL_GCLOUD >&2\nexit 99\n",
    )
    .unwrap();
    std::fs::set_permissions(&trap, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(gcloud_cfg.join("active_config"), "default").unwrap();
    std::fs::write(
        cfgs.join("config_default"),
        "[core]\naccount = bot@example.invalid\nproject = demo-proj\n\n\
         [compute]\nregion = us-central1\nzone = us-central1-a\n\n\
         [container]\ncluster = c\n\n\
         [run]\nregion = us-central1\n\n\
         [ai]\nregion = us-central1\n\n\
         [functions]\nregion = us-central1\n",
    )
    .unwrap();

    let trap_path = format!("{}:/usr/bin:/bin", fake_bin.display());
    let run_one = |cmd_line: &str, extra: &[(&str, &str)]| {
        let mut c = common::command(rush_bin());
        c.args(["-c", cmd_line])
            .env("HOME", &home)
            .env("CLOUDSDK_CONFIG", &gcloud_cfg)
            .env("PATH", &trap_path)
            .env_remove("CLOUDSDK_ACTIVE_CONFIG_NAME")
            .env_remove("CLOUDSDK_CORE_PROJECT")
            .env_remove("CLOUDSDK_CORE_ACCOUNT")
            .env_remove("CLOUDSDK_AUTH_ACCESS_TOKEN")
            .stdin(Stdio::null());
        for (k, v) in extra {
            c.env(k, v);
        }
        c.output().unwrap()
    };

    // First prove the trap works: an unsupported command MUST hit the fake gcloud trap.
    let un = run_one("gcloud compute instances create vm1", &[]);
    assert_eq!(
        un.status.code(),
        Some(99),
        "trap must trigger for unsupported command"
    );
    assert!(
        String::from_utf8_lossy(&un.stderr).contains("DELEGATED_TO_ORIGINAL_GCLOUD"),
        "trap marker missing"
    );

    // Every claimed `in-process` command must execute natively without hitting the trap.
    let inproc: Vec<&StatusEntry> = claimed
        .iter()
        .filter(|s| matches!(s.status.as_str(), "native" | "partial") && s.route == "in-process")
        .collect();
    assert!(!inproc.is_empty(), "expected at least one in-process claim");
    let orig_active = std::fs::read(gcloud_cfg.join("active_config")).unwrap();
    let orig_default = std::fs::read(cfgs.join("config_default")).unwrap();
    for entry in inproc {
        let line = format!("gcloud {}", entry.example);
        let out = run_one(&line, &[]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(
            out.status.code(),
            Some(99),
            "claimed in-process `{line}` delegated to original gcloud! stderr={stderr:?}"
        );
        assert!(
            !stderr.contains("DELEGATED_TO_ORIGINAL_GCLOUD"),
            "claimed in-process `{line}` hit trap: {stderr:?}"
        );
        let is_config_write_or_named = matches!(
            entry.command.as_str(),
            "config configurations activate"
                | "config configurations create"
                | "config configurations delete"
                | "config configurations describe"
                | "config configurations rename"
        );
        let auth_err_prefix = match entry.command.as_str() {
            "auth activate-service-account" => {
                Some("ERROR: (gcloud.auth.activate-service-account)")
            }
            "auth application-default print-access-token" => {
                Some("ERROR: (gcloud.auth.application-default.print-access-token)")
            }
            "auth application-default login" | "auth login" => {
                Some("No Rush OAuth client ID is configured in this build yet")
            }
            "auth application-default set-quota-project" => {
                Some("ERROR: (gcloud.auth.application-default.set-quota-project)")
            }
            "auth print-identity-token" => Some("ERROR: (gcloud.auth.print-identity-token)"),
            "auth revoke" => Some("ERROR: (gcloud.auth.revoke)"),
            _ => None,
        };
        if is_config_write_or_named {
            // Auto-generated probe examples may pass an invalid name (`core/project`), a missing
            // configuration, or omit `--new-name`; assert Rush handled the error in-process.
            assert!(
                out.status.code() == Some(0)
                    || stderr.contains("ERROR: (gcloud.config.configurations."),
                "claimed in-process `{line}` exited {:?} with unexpected stderr={stderr:?}",
                out.status.code()
            );
        } else if let Some(prefix) = auth_err_prefix {
            // Bare fixture lacks `key.json`, credentials, and ADC, and probe uses `core/project`
            // as a placeholder; verify in-process error handling here and run valid exit-0
            // invocations against synthetic keys/credentials + loopback mock below.
            assert!(
                out.status.code() == Some(0) || stderr.contains(prefix),
                "claimed in-process `{line}` exited {:?} with unexpected stderr={stderr:?}",
                out.status.code()
            );
        } else {
            assert_eq!(
                out.status.code(),
                Some(0),
                "claimed in-process `{line}` failed: stderr={stderr:?}"
            );
        }
    }
    // Restore default config after `config set`/`config unset` probes before lifecycle & daemon checks.
    std::fs::write(gcloud_cfg.join("active_config"), &orig_active).unwrap();
    std::fs::write(cfgs.join("config_default"), &orig_default).unwrap();

    // Also verify the full valid `config configurations` lifecycle executes natively (exit 0).
    for line in [
        "gcloud config configurations create cov-tmp --no-activate",
        "gcloud config configurations describe cov-tmp",
        "gcloud config configurations activate cov-tmp",
        "gcloud config configurations activate default",
        "gcloud config configurations rename cov-tmp --new-name=cov-renamed",
        "gcloud config configurations delete --quiet cov-renamed",
    ] {
        let out = run_one(line, &[]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(
            out.status.code(),
            Some(99),
            "lifecycle `{line}` delegated to original gcloud! stderr={stderr:?}"
        );
        assert!(
            !stderr.contains("DELEGATED_TO_ORIGINAL_GCLOUD"),
            "lifecycle `{line}` hit trap: {stderr:?}"
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "lifecycle `{line}` failed: stderr={stderr:?}"
        );
    }

    // On macOS, also spin up an isolated local mock API + local rush daemon and verify
    // every claimed `daemon` command runs through Rush without hitting the trap.
    #[cfg(target_os = "macos")]
    {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        // Check if loopback TCP bind+connect is permitted (Seatbelt sandbox may restrict it).
        let loopback = TcpListener::bind("127.0.0.1:0").ok().filter(|l| {
            l.local_addr()
                .ok()
                .is_some_and(|a| std::net::TcpStream::connect(a).is_ok())
        });

        let stop = Arc::new(AtomicBool::new(false));
        let (api_base, server) = if let Some(listener) = loopback {
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop_bg = Arc::clone(&stop);
            let default_body = r#"{"items":[],"clusters":[],"nodePools":[],"projects":[],"services":[],"builds":[],"locations":[],"repositories":[],"accounts":[],"entries":[],"topics":[],"subscriptions":[],"secrets":[],"versions":[],"managedZones":[],"jobs":[],"models":[],"functions":[],"name":"item","projectId":"item","selfLink":"https://compute.googleapis.com/item","environment":"GEN_2","bucket":"bucket"}"#;
            let agg_body = r#"{"items":{}}"#;
            let obj_body = r#"{"bucket":"bucket","name":"object","size":"1","generation":"1","metageneration":"1","storageClass":"STANDARD","timeCreated":"2026-01-01T00:00:00.000Z","updated":"2026-01-01T00:00:00.000Z","etag":"x"}"#;
            let handle = std::thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut sock, _)) => {
                            let _ = sock.set_nonblocking(false);
                            let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
                            let mut buf = [0u8; 4096];
                            let n = sock.read(&mut buf).unwrap_or(0);
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let body = if req.contains("/token") {
                                r#"{"access_token":"ya29.FAKE_COV_OAUTH_DO_NOT_LOG","expires_in":3600,"id_token":"fake.cov.id.token","token_type":"Bearer"}"#
                            } else if req.contains("/revoke") {
                                "{}"
                            } else if req.contains(":testIamPermissions") {
                                r#"{"permissions":["serviceusage.services.use"]}"#
                            } else if req.contains("/aggregated/instances") {
                                agg_body
                            } else if req.contains("/b/bucket/o/object") {
                                obj_body
                            } else {
                                default_body
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = sock.write_all(resp.as_bytes());
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            (format!("http://{addr}"), Some(handle))
        } else {
            ("http://127.0.0.1:1".to_string(), None)
        };

        if server.is_some() {
            // Verify every claimed `in-process` `auth` command genuinely succeeds (exit 0)
            // with synthetic throwaway keys, ADC, and loopback mock OAuth/API endpoints.
            let sa_pem = fx.join("cov-sa.pem");
            let gen = common::command("/usr/bin/openssl")
                .args([
                    "genpkey",
                    "-algorithm",
                    "RSA",
                    "-pkeyopt",
                    "rsa_keygen_bits:2048",
                    "-out",
                ])
                .arg(&sa_pem)
                .output()
                .expect("run openssl");
            assert!(gen.status.success(), "openssl genpkey failed: {gen:?}");
            let pem_text = std::fs::read_to_string(&sa_pem)
                .unwrap()
                .replace('\n', "\\n");
            let sa_email = "cov-bot@demo-proj.iam.gserviceaccount.com";
            let sa_key = fx.join("cov-sa.json");
            std::fs::write(
                &sa_key,
                format!(
                    r#"{{"type":"service_account","project_id":"demo-proj","private_key_id":"cov-k1","private_key":"{pem_text}","client_email":"{sa_email}","client_id":"123","token_uri":"https://oauth2.googleapis.com/token"}}"#
                ),
            )
            .unwrap();
            std::fs::set_permissions(&sa_key, std::fs::Permissions::from_mode(0o600)).unwrap();

            let adc_path = gcloud_cfg.join("application_default_credentials.json");
            std::fs::write(
                &adc_path,
                r#"{"type":"authorized_user","client_id":"cov-cid","client_secret":"cov-csec","refresh_token":"1//cov-adc-refresh"}"#,
            )
            .unwrap();
            std::fs::set_permissions(&adc_path, std::fs::Permissions::from_mode(0o600)).unwrap();

            let auth_env = [
                ("RUSH_GCLOUD_API_BASE", api_base.as_str()),
                ("RUSH_GCLOUD_OAUTH_BASE", api_base.as_str()),
            ];
            let sa_key_arg = format!(
                "gcloud auth activate-service-account --key-file={}",
                sa_key.display()
            );
            let revoke_arg = format!("gcloud auth revoke {sa_email}");
            for line in [
                sa_key_arg.as_str(),
                "gcloud auth list",
                "gcloud auth print-identity-token",
                "gcloud auth application-default print-access-token",
                "gcloud auth application-default set-quota-project demo-proj",
                "gcloud auth application-default revoke --quiet",
                revoke_arg.as_str(),
            ] {
                let out = run_one(line, &auth_env);
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert_ne!(
                    out.status.code(),
                    Some(99),
                    "auth lifecycle `{line}` delegated to original gcloud! stderr={stderr:?}"
                );
                assert!(
                    !stderr.contains("DELEGATED_TO_ORIGINAL_GCLOUD"),
                    "auth lifecycle `{line}` hit trap: {stderr:?}"
                );
                assert!(
                    !stderr.contains("ya29.FAKE_COV_OAUTH_DO_NOT_LOG"),
                    "oauth token leaked into stderr for `{line}`"
                );
                assert_eq!(
                    out.status.code(),
                    Some(0),
                    "auth lifecycle `{line}` failed: stderr={stderr:?}"
                );
            }

            // Restore clean config/store state before the daemon checks below.
            std::fs::write(gcloud_cfg.join("active_config"), &orig_active).unwrap();
            std::fs::write(cfgs.join("config_default"), &orig_default).unwrap();
            let _ = std::fs::remove_file(gcloud_cfg.join("credentials.db"));
            let _ = std::fs::remove_file(gcloud_cfg.join("access_tokens.db"));
            let _ = std::fs::remove_dir_all(gcloud_cfg.join("legacy_credentials"));
        }

        struct DaemonGuard(std::process::Child, PathBuf);
        impl Drop for DaemonGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }

        // Short path under /tmp so macOS Unix socket `sun_path` stays under 104 bytes.
        let daemon_dir = PathBuf::from(format!("/tmp/rgcov-d-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&daemon_dir);
        std::fs::create_dir_all(&daemon_dir).unwrap();
        let mut dcmd = common::command(rush_bin());
        dcmd.args(["--daemon", "--dir"])
            .arg(&daemon_dir)
            .env("RUSH_GCLOUD_API_BASE", &api_base)
            .env("HOME", &home)
            .env("CLOUDSDK_CONFIG", &gcloud_cfg)
            .env("PATH", &trap_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _daemon = DaemonGuard(
            dcmd.spawn().expect("spawn local rush daemon"),
            daemon_dir.clone(),
        );

        let sock_path = daemon_dir.join("rpc.sock");
        let fifo_path = daemon_dir.join("rpc.fifo");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sock_path.exists() && !fifo_path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            sock_path.exists() || fifo_path.exists(),
            "local daemon socket did not appear"
        );

        let fake_token = "ya29.FAKE_COVERAGE_TRAP_TOKEN_DO_NOT_LOG";
        let daemon_claims: Vec<&StatusEntry> = claimed
            .iter()
            .filter(|s| matches!(s.status.as_str(), "native" | "partial") && s.route == "daemon")
            .filter(|s| server.is_some() || s.command == "auth print-access-token")
            .collect();
        assert!(
            !daemon_claims.is_empty(),
            "expected at least one daemon claim"
        );
        let ddir_s = daemon_dir.to_string_lossy().into_owned();
        for entry in daemon_claims {
            let line = format!("gcloud {}", entry.example);
            let out = run_one(
                &line,
                &[
                    ("RUSH_DAEMON_DIR", &ddir_s),
                    ("CLOUDSDK_AUTH_ACCESS_TOKEN", fake_token),
                ],
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_ne!(
                out.status.code(),
                Some(99),
                "claimed daemon `{line}` delegated to original gcloud! stderr={stderr:?}"
            );
            assert!(
                !stderr.contains("DELEGATED_TO_ORIGINAL_GCLOUD"),
                "claimed daemon `{line}` hit trap: {stderr:?}"
            );
            assert!(
                !stderr.contains(fake_token),
                "fake token leaked into stderr for `{line}`"
            );
        }

        // Verify token never appeared in any file in daemon_dir.
        for e in std::fs::read_dir(&daemon_dir).unwrap().flatten() {
            if e.path().is_file() {
                if let Ok(text) = std::fs::read_to_string(e.path()) {
                    assert!(
                        !text.contains(fake_token),
                        "fake token leaked into {}",
                        e.path().display()
                    );
                }
            }
        }

        stop.store(true, Ordering::Relaxed);
        if let Some(handle) = server {
            let _ = handle.join();
        }
    }

    let _ = std::fs::remove_dir_all(&fx);
}

#[test]
fn report_prints_summary_and_data_sizes() {
    let dir = root();
    let status = load_status(&dir).expect("load_status");
    let text = report(&dir, &status).expect("report");
    for needle in [
        SDK_VERSION,
        "ga",
        "beta",
        "alpha",
        "declarative",
        "python",
        "partial",
        "unsupported",
        "bytes",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
    }
}

#[test]
fn generator_reads_synthetic_sdk_without_executing_anything() {
    let fx = temp_dir("synthetic-sdk");
    std::fs::write(fx.join("VERSION"), format!("{SDK_VERSION}\n")).unwrap();
    std::fs::write(
        fx.join("LICENSE"),
        "The Google Cloud CLI and its source code are licensed under Apache\nLicense v. 2.0.\n",
    )
    .unwrap();
    std::fs::create_dir_all(fx.join("data/cli")).unwrap();
    std::fs::write(
        fx.join("data/cli/gcloud_completions.py"),
        r#"# -*- coding: utf-8 -*- #
"""Cloud SDK static completion CLI tree."""
STATIC_COMPLETION_CLI_TREE = {
  "commands": {
    "alpha": {
      "commands": {
        "demo": {
          "commands": {
            "get": {
              "commands": {},
              "flags": {"--format": "value"}
            }
          },
          "flags": {}
        }
      },
      "flags": {}
    },
    "beta": {
      "commands": {
        "demo": {
          "commands": {
            "get": {
              "commands": {},
              "flags": {"--format": "value"}
            }
          },
          "flags": {}
        }
      },
      "flags": {}
    },
    "config": {
      "commands": {
        "get": {
          "commands": {},
          "flags": {}
        }
      },
      "flags": {}
    },
    "demo": {
      "commands": {
        "create": {
          "commands": {},
          "flags": {"--async": "bool", "--region": "dynamic"}
        },
        "list": {
          "commands": {},
          "flags": {"--limit": "value", "--order": ["asc", "desc"]}
        }
      },
      "flags": {}
    },
    "preview": {
      "commands": {
        "ignored": {"commands": {}, "flags": {}}
      },
      "flags": {}
    },
    "topic": {
      "commands": {
        "filters": {"commands": {}, "flags": {}}
      },
      "flags": {}
    }
  },
  "flags": {
    "--format": "value",
    "--help": "bool",
    "--project": "dynamic"
  }
}
"#,
    )
    .unwrap();

    // Surface files:
    // 1. config/get.py + sidecar yaml (python, public, read_only=true)
    // 2. config/get_value.py + sidecar yaml (python, hidden, read_only=true)
    // 3. demo/list.yaml (pure declarative, read_only=true)
    // 4. demo/create.yaml (declarative with Python hook, read_only=false)
    // 5. demo/get.yaml with _PARTIALS_: true -> _partials/_get_alpha.yaml & _get_beta.yaml
    let surf = fx.join("lib/surface");
    std::fs::create_dir_all(surf.join("config")).unwrap();
    std::fs::create_dir_all(surf.join("demo/_partials")).unwrap();
    std::fs::write(surf.join("config/get.py"), "class Get: pass\n").unwrap();
    std::fs::write(
        surf.join("config/get.yaml"),
        "- release_tracks: [ALPHA, BETA, GA]\n  is_python_command: true\n  hints:\n    read_only: true\n",
    )
    .unwrap();
    std::fs::write(
        surf.join("config/get_value.py"),
        "@base.Hidden\nclass GetValue: pass\n",
    )
    .unwrap();
    std::fs::write(
        surf.join("config/get_value.yaml"),
        "- release_tracks: [GA]\n  is_python_command: true\n  hints:\n    read_only: true\n",
    )
    .unwrap();
    std::fs::write(
        surf.join("demo/list.yaml"),
        "- release_tracks: [GA]\n  hints:\n    read_only: true\n  request:\n    collection: demo.items\n",
    )
    .unwrap();
    std::fs::write(
        surf.join("demo/create.yaml"),
        "- release_tracks: [GA]\n  hints:\n    read_only: false\n  request:\n    collection: demo.items\n    modify_request_hooks:\n    - googlecloudsdk.command_lib.demo.hooks:Modify\n",
    )
    .unwrap();
    std::fs::write(surf.join("demo/get.yaml"), "_PARTIALS_: true\n").unwrap();
    std::fs::write(
        surf.join("demo/_partials/_get_alpha.yaml"),
        "- release_tracks:\n  - ALPHA\n  hints:\n    read_only: true\n  request:\n    collection: demo.items\n",
    )
    .unwrap();
    std::fs::write(
        surf.join("demo/_partials/_get_beta.yaml"),
        "- release_tracks:\n  - BETA\n  hints:\n    read_only: true\n  request:\n    collection: demo.items\n",
    )
    .unwrap();

    let first = generate_from_sdk(&fx, Some(SDK_TARBALL_SHA256)).expect("generate first");
    let second = generate_from_sdk(&fx, Some(SDK_TARBALL_SHA256)).expect("generate second");
    assert_eq!(
        first, second,
        "generator must be byte-for-byte reproducible"
    );

    assert!(first
        .ga
        .contains("ga\tconfig get\tpython\tfalse\ttrue\tpublic\t\n"));
    assert!(first
        .ga
        .contains("ga\tconfig get-value\tpython\tfalse\ttrue\thidden\t\n"));
    assert!(first.ga.contains(
        "ga\tdemo list\tdeclarative\tfalse\ttrue\tpublic\t--limit:value,--order:choices\n"
    ));
    assert!(first.ga.contains(
        "ga\tdemo create\tdeclarative\ttrue\tfalse\tpublic\t--async:bool,--region:dynamic\n"
    ));
    assert!(first
        .beta
        .contains("beta\tdemo get\tdeclarative\tfalse\ttrue\tpublic\t--format:value\n"));
    assert!(first
        .alpha
        .contains("alpha\tdemo get\tdeclarative\tfalse\ttrue\tpublic\t--format:value\n"));
    assert!(!first.ga.contains("topic filters"));
    assert!(!first.ga.contains("preview ignored"));

    // Wrong SDK version must be rejected.
    std::fs::write(fx.join("VERSION"), "999.0.0\n").unwrap();
    assert!(
        generate_from_sdk(&fx, None).is_err(),
        "generator must reject wrong SDK version"
    );

    let _ = std::fs::remove_dir_all(&fx);
}

#[test]
fn committed_data_has_no_local_paths_or_tokens() {
    let dir = root();
    let mut checked = 0usize;
    for entry in std::fs::read_dir(&dir).unwrap().flatten() {
        let p = entry.path();
        if p.extension().is_some_and(|e| e == "rs") || p.is_dir() {
            continue;
        }
        let text = std::fs::read_to_string(&p).unwrap();
        for forbidden in ["/Users/", "/private/tmp/", "ya29.", "ghp_", "glpat-"] {
            assert!(
                !text.contains(forbidden),
                "{} contains forbidden string {forbidden:?}",
                p.display()
            );
        }
        checked += 1;
    }
    assert!(checked >= 6, "expected committed data files, got {checked}");
}

#[test]
fn generator_reproduces_committed_inventory_when_sdk_is_provided() {
    let Some(sdk_dir) = std::env::var_os("RUSH_GCLOUD_SDK_DIR") else {
        return;
    };
    let sdk = PathBuf::from(sdk_dir);
    let fresh = generate_from_sdk(&sdk, Some(SDK_TARBALL_SHA256)).expect("generate from real SDK");
    let dir = root();
    let checks: BTreeMap<&str, &str> = BTreeMap::from([
        ("ga.tsv", fresh.ga.as_str()),
        ("beta.tsv", fresh.beta.as_str()),
        ("alpha.tsv", fresh.alpha.as_str()),
        ("global_flags.tsv", fresh.global_flags.as_str()),
        ("metadata.tsv", fresh.metadata.as_str()),
        ("LICENSE", fresh.license.as_str()),
    ]);
    for (name, expected) in checks {
        let saved = std::fs::read_to_string(dir.join(name))
            .unwrap_or_else(|e| panic!("missing {}: {e}", name));
        assert!(
            saved == expected,
            "{name} is stale relative to SDK {SDK_VERSION}: re-run `cargo run --example gcloud_coverage -- generate`"
        );
    }
    // Also verify classify_all matches committed status.tsv directly.
    let commands = load_all_commands(&dir).unwrap();
    let globals = load_global_flags(&dir).unwrap();
    let live = classify_all(rush_bin(), new_cmd, &commands, &globals).unwrap();
    let saved = load_status(&dir).unwrap();
    assert_eq!(live, saved, "status.tsv is stale: run `refresh`");
}
