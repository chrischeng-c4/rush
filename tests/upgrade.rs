use std::process::Command;
const BIN: &str = env!("CARGO_BIN_EXE_rush");
#[test]
fn identity() {
    let out = Command::new(BIN)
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
                Command::new(BIN)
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
        let cli = Command::new(BIN)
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
        let result = Command::new(BIN)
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
            let out = Command::new(BIN)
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
}
