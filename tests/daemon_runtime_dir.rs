//! The daemon runtime directory must belong to this user, and only this
//! user may change its entries. Otherwise the client does not use the
//! daemon and the daemon does not start.

mod common;
use std::io::{Read, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

fn rush_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rush")
}

/// Short paths: a Unix socket path is limited to about 100 bytes.
fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = PathBuf::from(format!("/tmp/rdt-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn rush(dir: &Path, bin: &Path) -> Command {
    let mut cmd = common::command(rush_bin());
    for k in [
        "RUSH_SHIM_BYPASS",
        "RUSH_SHIM_DIR",
        "RUSH_LOGIN_SHELL",
        "RUSH_EXTERNAL",
        "RUSH_AGENT_TRACE",
        "GH_HOST",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
    ] {
        cmd.env_remove(k);
    }
    cmd.env("RUSH_DAEMON_DIR", dir)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("GH_TOKEN", "FAKE-test-token-0001")
        .env("RUSH_TEST_NATIVE_STUB_DIR", bin)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// A stand-in `gh` on PATH, so a fallback never reaches the real program.
fn stand_in_gh(root: &Path) -> PathBuf {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, "#!/bin/sh\necho stand-in-gh\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// A listener at `<dir>/rpc.sock` that records any bytes it receives and
/// answers with a reply that the client must not print.
fn listen(dir: &Path) -> (Arc<AtomicBool>, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = UnixListener::bind(dir.join("rpc.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let got = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let (got_bg, stop_bg) = (Arc::clone(&got), Arc::clone(&stop));
    let h = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut buf = [0u8; 4096];
                    if s.read(&mut buf).unwrap_or(0) > 0 {
                        got_bg.store(true, Ordering::Relaxed);
                    }
                    let _ = s.write_all(
                        b"{\"ok\":true,\"exit_code\":0,\"stdout\":\"listener-reply\\n\",\"stderr\":\"\"}\n",
                    );
                }
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
    });
    (got, stop, h)
}

#[test]
fn client_does_not_use_a_directory_that_other_users_can_change() {
    let root = unique_dir("shared");
    let bin = stand_in_gh(&root);
    let dir = root.join("d");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let (got, stop, h) = listen(&dir);

    let out = rush(&dir, &bin)
        .args(["-c", "gh api user"])
        .output()
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    h.join().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !got.load(Ordering::Relaxed),
        "request reached the listener; stdout={stdout}"
    );
    assert!(!stdout.contains("listener-reply"), "{stdout}");
    assert!(stdout.contains("stand-in-gh"), "{stdout}");
    assert_eq!(out.status.code(), Some(0));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn client_does_not_follow_a_symlinked_directory() {
    let root = unique_dir("link");
    let bin = stand_in_gh(&root);
    let real = root.join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    let link = root.join("l");
    symlink(&real, &link).unwrap();
    let (got, stop, h) = listen(&real);

    let out = rush(&link, &bin)
        .args(["-c", "gh api user"])
        .output()
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    h.join().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!got.load(Ordering::Relaxed), "stdout={stdout}");
    assert!(stdout.contains("stand-in-gh"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn client_uses_a_private_directory() {
    // The same listener in a private directory is used: the checks above
    // reject only the directory, not the transport.
    let root = unique_dir("private");
    let bin = stand_in_gh(&root);
    let dir = root.join("d");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (got, stop, h) = listen(&dir);

    let out = rush(&dir, &bin)
        .args(["-c", "gh api user"])
        .output()
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    h.join().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(got.load(Ordering::Relaxed), "stdout={stdout}");
    assert!(stdout.contains("listener-reply"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Start `rush --daemon` and return its exit status, or `None` (after
/// stopping it) when it is still running after the deadline.
fn daemon_exit(dir: &Path) -> (Option<i32>, String) {
    let mut child = common::command(rush_bin())
        .args(["--daemon", "--dir"])
        .arg(dir)
        .env_remove("RUSH_DAEMON_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(st) = child.try_wait().unwrap() {
            let mut err = String::new();
            let _ = child.stderr.take().unwrap().read_to_string(&mut err);
            return (st.code(), err);
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    (None, String::new())
}

#[test]
fn daemon_refuses_a_directory_that_other_users_can_change() {
    let root = unique_dir("dshared");
    let dir = root.join("d");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let (code, err) = daemon_exit(&dir);
    assert_eq!(code, Some(1), "daemon must not start; stderr={err}");
    assert!(err.contains("--daemon:"), "{err}");
    assert!(!dir.join("rpc.sock").exists());
    assert!(!dir.join("daemon.lock").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn daemon_refuses_a_symlinked_directory() {
    let root = unique_dir("dlink");
    let real = root.join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    let link = root.join("l");
    symlink(&real, &link).unwrap();
    let (code, err) = daemon_exit(&link);
    assert_eq!(code, Some(1), "daemon must not start; stderr={err}");
    assert!(!real.join("rpc.sock").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn daemon_creates_a_missing_directory_private() {
    let root = unique_dir("dnew");
    let dir = root.join("d");
    let mut child = common::command(rush_bin())
        .args(["--daemon", "--dir"])
        .arg(&dir)
        .env_remove("RUSH_DAEMON_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !dir.join("rpc.sock").exists() {
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn build_gate_does_not_use_a_directory_that_other_users_can_change() {
    let root = unique_dir("gate");
    let bin = stand_in_gh(&root);
    let cargo = bin.join("cargo");
    std::fs::write(&cargo, "#!/bin/sh\necho stand-in-cargo\n").unwrap();
    std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dir = root.join("d");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let (got, stop, h) = listen(&dir);

    let out = rush(&dir, &bin)
        .env_remove("RUSH_GATE_HELD")
        .args(["-c", "cargo build"])
        .output()
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    h.join().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!got.load(Ordering::Relaxed), "stdout={stdout}");
    assert!(stdout.contains("stand-in-cargo"), "{stdout}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stats_ignore_files_in_a_directory_that_other_users_can_change() {
    let root = unique_dir("stats");
    let dir = root.join("d");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("stats.json"), "{\"planted\":true}").unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let stats = |extra: &[&str]| {
        let mut args = vec!["stats", "--json", "--dir", dir.to_str().unwrap()];
        args.extend_from_slice(extra);
        common::command(rush_bin())
            .args(&args)
            .env_remove("RUSH_DAEMON_DIR")
            .output()
            .unwrap()
    };
    let out = stats(&[]);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("planted"));
    let _ = stats(&["--reset"]);
    assert!(
        dir.join("stats.json").exists(),
        "reset changed a shared directory"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn daemon_reports_a_directory_it_cannot_create() {
    let root = unique_dir("dfail");
    let file = root.join("f");
    std::fs::write(&file, "").unwrap();
    let (code, err) = daemon_exit(&file.join("d"));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("--daemon: cannot use"), "{err}");

    let locked = root.join("ro");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let (code, err) = daemon_exit(&locked.join("d"));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(code, Some(1), "{err}");
    assert!(!locked.join("d").exists());
    let _ = std::fs::remove_dir_all(&root);
}
