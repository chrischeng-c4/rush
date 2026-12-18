mod common;
const BIN: &str = env!("CARGO_BIN_EXE_rush");
#[test]
fn identity() {
    let out = common::command(BIN)
        .args(["--version", "--json"])
        .output()
        .unwrap();
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("\"protocol_version\":2") && s.contains("\"git_sha\":"));
}
#[cfg(target_os = "macos")]
mod service {
    use super::*;
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        os::unix::net::{UnixDatagram, UnixStream},
        path::PathBuf,
        process::Child,
        time::Duration,
    };
    struct Test(PathBuf, Option<Child>);
    impl Test {
        fn new(name: &str) -> Self {
            let dir = PathBuf::from(format!("/tmp/rv1-{}-{name}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir, None)
        }
        fn start(&mut self) {
            self.1 = Some(
                common::command(BIN)
                    .args(["--daemon", "--dir"])
                    .arg(&self.0)
                    .arg("--state-dir")
                    .arg(self.0.join("store"))
                    .spawn()
                    .unwrap(),
            );
            for _ in 0..200 {
                if UnixStream::connect(self.0.join("rpc.sock")).is_ok() {
                    return;
                }
                assert!(self.1.as_mut().unwrap().try_wait().unwrap().is_none());
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("startup timeout")
        }
        fn stop(&mut self) {
            if let Some(mut c) = self.1.take() {
                if c.try_wait().unwrap().is_none() {
                    unsafe {
                        libc::kill(c.id() as _, libc::SIGTERM);
                    }
                    c.wait().unwrap();
                }
            }
        }
        fn rpc(&self, s: &str) -> String {
            let mut fd = UnixStream::connect(self.0.join("rpc.sock")).unwrap();
            fd.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            writeln!(fd, "{s}").unwrap();
            let mut r = String::new();
            BufReader::new(fd).read_line(&mut r).unwrap();
            r
        }
        fn send(&self, s: &str) {
            UnixDatagram::unbound()
                .unwrap()
                .send_to(s.as_bytes(), self.0.join("telem.sock"))
                .unwrap();
        }
        fn sample(&self) {
            self.send(r#"{"ev":"start","pid":12345,"route":"rush_ext","build":"abc"}"#);
            self.send(r#"{"ev":"end","pid":12345,"cpu_us":37}"#);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    impl Drop for Test {
        fn drop(&mut self) {
            self.stop();
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn restore() {
        let mut t = Test::new("state");
        t.start();
        t.rpc(r#"{"op":"set_gate","limit":19}"#);
        t.sample();
        t.stop();
        t.start();
        let s = t.rpc(r#"{"op":"status"}"#);
        assert!(
            s.contains("\"gate_limit\":19") && s.contains("\"total_cpu_us\":37"),
            "{s}"
        );
    }
    #[test]
    fn history() {
        let mut t = Test::new("history");
        t.start();
        t.sample();
        t.rpc(r#"{"op":"reset_stats"}"#);
        t.stop();
        t.start();
        let cli = common::command(BIN)
            .args(["stats", "--since", "30m", "--json", "--dir"])
            .arg(&t.0)
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&cli.stdout).contains("\"current\""));
        let s = t.rpc(r#"{"op":"history","minutes":30}"#);
        assert!(s.contains("\"rush_ext\":1") && s.contains("abc"), "{s}");
    }
    #[test]
    fn busy() {
        let mut t = Test::new("busy");
        t.start();
        t.send(r#"{"ev":"start","pid":12345,"route":"rush_ext"}"#);
        std::thread::sleep(Duration::from_millis(100));
        assert!(t.rpc(r#"{"op":"prepare_upgrade"}"#).contains("busy"));
    }

    #[test]
    fn recover_checkpoint_and_reject_newer_schema() {
        let mut t = Test::new("crash");
        t.start();
        t.sample();
        let state = t.0.join("store/state.json");
        for _ in 0..80 {
            if fs::read_to_string(&state)
                .unwrap_or_default()
                .contains("\"total_cpu_us\":37")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(50))
        }
        t.1.as_mut().unwrap().kill().unwrap();
        t.stop();
        t.start();
        assert!(t.rpc(r#"{"op":"status"}"#).contains("\"total_cpu_us\":37"));
        t.stop();
        fs::write(&state, "{").unwrap();
        t.start();
        assert!(t.rpc(r#"{"op":"status"}"#).contains("\"total_cpu_us\":37"));
        t.stop();
        let future = r#"{"schema":999}"#;
        fs::write(&state, future).unwrap();
        let result = common::command(BIN)
            .args(["--daemon", "--dir"])
            .arg(&t.0)
            .arg("--state-dir")
            .arg(t.0.join("store"))
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert_eq!(fs::read_to_string(state).unwrap(), future);
    }
    #[test]
    fn upgrade_admission() {
        let mut t = Test::new("idle");
        t.start();
        std::thread::sleep(Duration::from_millis(10100));
        assert!(t.rpc(r#"{"op":"prepare_upgrade"}"#).contains("\"ok\":true"));
        assert!(t.rpc(r#"{"op":"gate_acquire"}"#).contains("upgrading"));
        assert!(t.rpc(r#"{"op":"cancel_upgrade"}"#).contains("\"ok\":true"));
        assert!(t.rpc(r#"{"op":"prepare_upgrade"}"#).contains("\"ok\":true"));
        let pid = t.1.as_ref().unwrap().id();
        assert!(t
            .rpc(&format!(r#"{{"op":"shutdown_for_upgrade","pid":{pid}}}"#))
            .contains("\"ok\":true"));
        for _ in 0..100 {
            if t.1.as_mut().unwrap().try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20))
        }
        assert!(t.1.as_mut().unwrap().try_wait().unwrap().is_some());
        t.start();
        assert!(!t.0.join("upgrading").exists());
    }
    #[test]
    fn clears_only_history() {
        let mut t = Test::new("clear");
        t.start();
        t.sample();
        assert!(t.rpc(r#"{"op":"clear_history"}"#).contains("\"ok\":true"));
        t.stop();
        t.start();
        assert!(t.rpc(r#"{"op":"history"}"#).contains("\"calls\":0"));
        assert!(t.rpc(r#"{"op":"status"}"#).contains("\"total_cpu_us\":37"));
    }

    #[test]
    fn legacy_and_mixed_clients() {
        let mut t = Test::new("legacy");
        t.start();
        t.sample();
        t.stop();
        fs::rename(t.0.join("store"), t.0.join("first")).unwrap();
        t.start();
        let s = t.rpc(r#"{"op":"status"}"#);
        assert!(s.contains("\"legacy\":true") && s.contains("\"total_cpu_us\":37"));
        assert!(t.rpc(r#"{"op":"history"}"#).contains("\"calls\":0"));
        t.sample();
        t.send(r#"{"ev":"start","pid":12345,"route":"fallback_zsh","reason":"old"}"#);
        t.send(r#"{"ev":"end","pid":12345}"#);
        std::thread::sleep(Duration::from_millis(100));
        for args in [
            ["--since", "30m"],
            ["--compare", "30m"],
            ["--since", "1h"],
            ["--since", "24h"],
            ["--since", "7d"],
            ["--since-upgrade", "--by-version"],
        ] {
            let out = common::command(BIN)
                .args(["stats", "--dir"])
                .arg(&t.0)
                .args(args)
                .output()
                .unwrap();
            let text = String::from_utf8(out.stdout).unwrap();
            assert!(
                out.status.success()
                    && text.contains("M1 50.0%")
                    && text.contains("unknown")
                    && text.contains("abc"),
                "{text}"
            );
        }
    }

    #[test]
    fn paired_auth_routes_match_live_status() {
        let mut t = Test::new("auth");
        t.start();
        for route in ["rush_daemon_auth", "rush_daemon_auth", "rush_daemon"] {
            t.send(&format!(
                r#"{{"ev":"start","pid":12345,"route":"{route}"}}"#
            ));
            t.send(r#"{"ev":"end","pid":12345}"#);
        }
        std::thread::sleep(Duration::from_millis(120));
        assert!(t
            .rpc(r#"{"op":"status"}"#)
            .contains("\"rush_daemon_calls\":3"));
        let h = t.rpc(r#"{"op":"history"}"#);
        assert!(
            h.contains("\"rush_daemon\":3") && h.contains("\"m2\":100"),
            "{h}"
        );
    }

    #[test]
    fn paired_large_responses_resume_and_other_clients_progress() {
        let mut t = Test::new("large");
        t.start();
        for i in 0..240 {
            t.send(&format!(r#"{{"ev":"start","pid":12345,"sid":"s{i}","build":"b{}","route":"fallback_zsh","reason":"unknown-invocation-format-{i}"}}"#,i%8));
            t.send(r#"{"ev":"end","pid":12345}"#);
            if i % 8 == 0 {
                std::thread::sleep(Duration::from_millis(4));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
        let mut slow = UnixStream::connect(t.0.join("rpc.sock")).unwrap();
        slow.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        slow.write_all(b"{\"op\":\"status\"}\n{\"op\":\"history\",\"minutes\":30}\n")
            .unwrap();
        std::thread::sleep(Duration::from_millis(80));
        assert!(t
            .rpc(r#"{"op":"set_gate","limit":11}"#)
            .contains("\"gate_limit\":11"));
        let mut client = BufReader::new(slow);
        for wanted in ["\"total_calls\":240", "\"calls\":240"] {
            let mut line = String::new();
            client.read_line(&mut line).unwrap();
            assert!(
                line.len() > 8192 && line.ends_with("}\n") && line.contains(wanted),
                "{} bytes",
                line.len()
            );
        }
        let result = common::command(BIN)
            .args(["stats", "--dir"])
            .arg(&t.0)
            .args(["--since", "30m", "--json"])
            .output()
            .unwrap();
        assert!(result.status.success() && result.stdout.len() > 8192);
    }

    #[test]
    fn paired_corrupt_history_keeps_valid_minutes() {
        let mut t = Test::new("row");
        t.start();
        t.sample();
        t.stop();
        let store = t.0.join("store");
        let date = common::command("/bin/date")
            .args(["-u", "+%Y-%m-%d"])
            .output()
            .unwrap();
        let path = store.join("history").join(format!(
            "{}.jsonl",
            String::from_utf8(date.stdout).unwrap().trim()
        ));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            / 60;
        let row =
            |m: u64| format!(r#"{{"minute":{m},"lanes":[["test","daemon",{{"rush_ext":2}}]]}}"#);
        fs::write(
            &path,
            format!("{}\ngarbage\n{}\n", row(now - 2), row(now - 1)),
        )
        .unwrap();
        t.start();
        let hist = t.rpc(r#"{"op":"history"}"#);
        assert!(hist.contains("\"calls\":5"), "{hist}");
        assert!(t
            .rpc(r#"{"op":"status"}"#)
            .contains("\"history_skipped\":1"));
    }

    #[test]
    fn paired_stale_handoff_marker_is_ignored() {
        use std::os::unix::fs::PermissionsExt;
        let t = Test::new("stale");
        let marker = t.0.join("upgrading");
        let f = fs::File::create(&marker).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1234))
            .unwrap();
        let stub = t.0.join("cargo");
        fs::write(&stub, "#!/bin/sh\necho fixture\n").unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let start = std::time::Instant::now();
        let out = common::command(BIN)
            .env_clear()
            .env("RUSH_DAEMON_DIR", &t.0)
            .env("PATH", &t.0)
            .args(["-c", "cargo build"])
            .output()
            .unwrap();
        assert_eq!(out.stdout, b"fixture\n");
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn paired_two_standalone_runtimes_can_share_a_home() {
        let home = Test::new("common-home");
        let mut one = Test::new("first-runtime");
        let mut two = Test::new("second-runtime");
        let start = |t: &mut Test| {
            t.1 = Some(
                common::command(BIN)
                    .env_clear()
                    .env("TMPDIR", &t.0)
                    .env("HOME", &home.0)
                    .arg("--daemon")
                    .spawn()
                    .unwrap(),
            );
            let socket =
                t.0.join(format!("rush-{}/rpc.sock", unsafe { libc::geteuid() }));
            for _ in 0..150 {
                if UnixStream::connect(&socket).is_ok() {
                    return;
                }
                assert!(
                    t.1.as_mut().unwrap().try_wait().unwrap().is_none(),
                    "daemon exited"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("daemon did not start")
        };
        start(&mut one);
        start(&mut two);
        assert!(one.1.as_mut().unwrap().try_wait().unwrap().is_none());
    }
}
