//! PTY integration tests for leaving Rush shims out of `PATH` when launching
//! `agy` in a Rusterm tab without sandbox read rules (#379).
//!
//! Uses a fake `agy` script that prints `PATH`, `SHELL`, and argv; never starts
//! the real `agy`.

mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const RUSH: &str = env!("CARGO_BIN_EXE_rush");
const P: &str = "PROMPT> ";
const READY: &str = "\x1b[?2004h";

const NEW_TAB: [(&str, &str); 2] = [
    ("RUSTERM_SESSION_ID", "7"),
    ("RUSTERM_SOCKET", "/tmp/rusterm-test.sock"),
];
const OLD_TAB: [(&str, &str); 2] = [
    ("HANGAR_SESSION_ID", "3"),
    ("HANGAR_SOCKET", "/tmp/hangar-test.sock"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    KeepRush,
    LeaveOutRush,
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rush-agy-path-{}-{}-{id}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        // Canonicalize so macOS `/var` -> `/private/var` matches canonical paths.
        let path = fs::canonicalize(&path).unwrap_or(path);
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, content).unwrap();
    }

    fn add_env_recorder(&self, dir_rel: &str, name: &str) {
        let rel = format!("{dir_rel}/{name}");
        let script = format!(
            "#!/bin/sh\nprintf '{name}|PATH=%s|SHELL=%s|ARGS=' \"$PATH\" \"$SHELL\" >> \"{dir}/calls\"\nprintf '<%s>' \"$@\" >> \"{dir}/calls\"\nprintf '\\n' >> \"{dir}/calls\"\n",
            dir = self.path.display()
        );
        self.write(&rel, &script);
        let p = self.path.join(&rel);
        let mut perm = fs::metadata(&p).unwrap().permissions();
        perm.set_mode(0o755);
        fs::set_permissions(&p, perm).unwrap();
    }

    /// Creates `<home>/.rusterm/rush/shims` (with `zsh` symlinked to
    /// `<home>/.rusterm/rush/bin/0.9.4/rush`), a symlink alias to `shims`,
    /// and returns `(rush_root, shims_dir, shims_alias, real_dir)`.
    fn setup_shims(&self) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let rush_root = self.path.join(".rusterm/rush");
        let shims = rush_root.join("shims");
        let real = rush_root.join("bin/0.9.4");
        let alias = self.path.join("shims-alias");
        fs::create_dir_all(&shims).unwrap();
        fs::create_dir_all(&real).unwrap();
        let rush_copy = real.join("rush");
        fs::write(&rush_copy, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perm = fs::metadata(&rush_copy).unwrap().permissions();
        perm.set_mode(0o755);
        fs::set_permissions(&rush_copy, perm).unwrap();
        symlink(&rush_copy, shims.join("rush")).unwrap();
        symlink(&shims, &alias).unwrap();
        (rush_root, shims, alias, real)
    }

    fn write_settings(&self, content: &str) -> PathBuf {
        let p = self.path.join(".gemini/antigravity-cli/settings.json");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, content).unwrap();
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let settings = self.path.join(".gemini/antigravity-cli/settings.json");
        if let Ok(meta) = fs::symlink_metadata(&settings) {
            if meta.is_file() {
                let mut perm = meta.permissions();
                perm.set_mode(0o644);
                let _ = fs::set_permissions(&settings, perm);
            }
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn isolated_command(dir: &Path, bin: impl AsRef<OsStr>) -> std::process::Command {
    let mut c = common::command(bin);
    c.current_dir(dir)
        .env("HOME", dir)
        .env("PWD", dir)
        .env("RUSH_DAEMON_DIR", dir.join("no-daemon"));
    c
}

struct Pty {
    master: i32,
    child: Option<Child>,
    seen: Vec<u8>,
}

impl Pty {
    fn spawn(dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        let (mut master, mut slave) = (0, 0);
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        ws.ws_col = 120;
        ws.ws_row = 24;
        let r = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(ws),
            )
        };
        assert_eq!(r, 0, "openpty failed");
        unsafe {
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let mut c = isolated_command(dir, RUSH);
        unsafe {
            c.pre_exec(move || {
                if libc::login_tty(slave) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        c.env("TERM", "xterm-256color")
            .env("PS1", P)
            .env("RUSH_NO_RC", "1");
        for (k, v) in extra_env {
            c.env(k, v);
        }
        let child = c.spawn().unwrap();
        unsafe {
            libc::close(slave);
        }
        let mut pty = Self {
            master,
            child: Some(child),
            seen: Vec::new(),
        };
        pty.expect(READY);
        pty
    }

    fn send(&self, text: &str) {
        let b = text.as_bytes();
        let n = unsafe { libc::write(self.master, b.as_ptr() as *const libc::c_void, b.len()) };
        assert_eq!(n as usize, b.len());
    }

    fn expect(&mut self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let nb = needle.as_bytes();
        loop {
            if let Some(pos) = self.seen.windows(nb.len()).position(|w| w == nb) {
                self.seen.drain(..pos + nb.len());
                return;
            }
            let now = Instant::now();
            assert!(
                now < deadline,
                "timed out waiting for {needle:?}; seen={:?}",
                String::from_utf8_lossy(&self.seen)
            );
            let rem_ms = (deadline - now).as_millis().min(200) as i32;
            let mut pfd = libc::pollfd {
                fd: self.master,
                events: libc::POLLIN,
                revents: 0,
            };
            let pr = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
            if pr > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let mut buf = [0u8; 4096];
                let n = unsafe {
                    libc::read(
                        self.master,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n > 0 {
                    self.seen.extend_from_slice(&buf[..n as usize]);
                }
            }
        }
    }

    fn wait(mut self) -> i32 {
        let start = Instant::now();
        let mut buf = [0u8; 4096];
        loop {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(st)) = child.try_wait() {
                    self.child = None;
                    unsafe {
                        libc::close(self.master);
                    }
                    self.master = -1;
                    return st.code().unwrap_or(-1);
                }
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "the shell did not exit"
            );
            let mut pfd = libc::pollfd {
                fd: self.master,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut pfd, 1, 20) } > 0 {
                let _ = unsafe {
                    libc::read(
                        self.master,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
            }
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if self.master >= 0 {
            unsafe {
                libc::close(self.master);
            }
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn run_interactive(d: &TempDir, vars: &[(&str, &str)], lines: &[&str]) -> String {
    let mut p = Pty::spawn(&d.path, vars);
    for line in lines {
        p.send(&format!("{line}\r"));
        p.expect(READY);
    }
    p.send("exit 0\r");
    assert_eq!(p.wait(), 0);
    fs::read_to_string(d.path.join("calls")).unwrap_or_default()
}

fn parse_path_from_line(line: &str) -> &str {
    let rest = line.split_once("|PATH=").expect("missing PATH=").1;
    rest.split_once("|SHELL=").expect("missing SHELL=").0
}

fn parse_shell_from_line(line: &str) -> &str {
    let rest = line.split_once("|SHELL=").expect("missing SHELL=").1;
    rest.split_once("|ARGS=").expect("missing ARGS=").0
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Same table of cases as Rusterm's `agy_shell::tests::decide_table`.
#[test]
fn decide_table_matches_rusterm() {
    let d = TempDir::new("decide-table");
    let (rush_root, shims, alias, _real) = d.setup_shims();
    d.add_env_recorder("first", "agy");
    let first = d.path.join("first");
    let last = d.path.join("last");
    fs::create_dir_all(&last).unwrap();

    let alice_prefix = "/Users/alice/.rusterm/rush";
    let home_prefix = "/Users/alice";
    let rush_root_str = rush_root.to_str().unwrap();
    let home_str = d.path.to_str().unwrap();

    let local_bin = d.path.join(".local/bin");
    let full_path = format!(
        "{}:{}:{}:{}:/usr/bin:/bin:{}",
        shims.display(),
        first.display(),
        alias.display(),
        last.display(),
        local_bin.display()
    );
    let stripped_path = format!(
        "{}:{}:/usr/bin:/bin:{}",
        first.display(),
        last.display(),
        local_bin.display()
    );

    let cases: Vec<(&str, Option<&str>, &[&str], Decision)> = vec![
        // --- permissions.allow ---
        (
            "both exact read_file",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shims)","read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
            ),
            &[],
            Decision::KeepRush,
        ),
        (
            "both exact write_file",
            Some(
                r#"{"permissions":{"allow":["write_file(/Users/alice/.rusterm/rush/shims)","write_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
            ),
            &[],
            Decision::KeepRush,
        ),
        (
            "mixed read_file and write_file",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shims)","write_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
            ),
            &[],
            Decision::KeepRush,
        ),
        (
            "parent folder on component border",
            Some(r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"]}}"#),
            &[],
            Decision::KeepRush,
        ),
        (
            "wildcard read_file(*)",
            Some(r#"{"permissions":{"allow":["read_file(*)"]}}"#),
            &[],
            Decision::KeepRush,
        ),
        (
            "wildcard write_file(*)",
            Some(r#"{"permissions":{"allow":["write_file(*)"]}}"#),
            &[],
            Decision::KeepRush,
        ),
        (
            "root slash covers both",
            Some(r#"{"permissions":{"allow":["read_file(/)"]}}"#),
            &[],
            Decision::KeepRush,
        ),
        (
            "sibling prefix not on border",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shim)","read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "only shims allowed",
            Some(r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shims)"]}}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "only real dir allowed",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "relative path does not count",
            Some(
                r#"{"permissions":{"allow":["read_file(.rusterm/rush/shims)","read_file(.rusterm/rush/bin/0.9.4)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "parent dir traversal in allow does not count",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shims/../shims)","read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "command rule does not count",
            Some(r#"{"permissions":{"allow":["command(*)"]}}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        // --- permissions.deny / ask ---
        (
            "deny read_file on shims",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/.rusterm/rush/shims)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file on real dir",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file on parent",
            Some(
                r#"{"permissions":{"allow":["read_file(*)"],"deny":["read_file(/Users/alice/.rusterm)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file inside shims",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/.rusterm/rush/shims/zsh)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file(*)",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(*)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "ask read_file on shims",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(/Users/alice/.rusterm/rush/shims)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "ask read_file inside real dir",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(/Users/alice/.rusterm/rush/bin/0.9.4/rush)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file with dotdot blocks conservatively",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/../alice/.rusterm/rush/shims)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file with tilde blocks conservatively",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(~/.rusterm)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "ask read_file with tilde blocks conservatively",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(~/other)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file with relative path blocks conservatively",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(.rusterm/rush)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "ask read_file with relative path blocks conservatively",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(foo/bar)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file with star glob blocks conservatively",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/*/rush)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "ask read_file with question glob blocks conservatively",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(/Users/alic?/rush)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file with bracket glob blocks conservatively",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/[a-z]*)"]}}"#,
            ),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny read_file on unrelated sibling keeps rush",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/.rusterm/rush-other)"]}}"#,
            ),
            &[],
            Decision::KeepRush,
        ),
        (
            "deny write_file does not block read",
            Some(
                r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["write_file(/Users/alice/.rusterm/rush/shims)"]}}"#,
            ),
            &[],
            Decision::KeepRush,
        ),
        // --- sandbox surely off ---
        (
            "sandbox false and agentMode empty",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":""}"#),
            &[],
            Decision::KeepRush,
        ),
        (
            "sandbox false and agentMode accept-edits",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"accept-edits"}"#),
            &[],
            Decision::KeepRush,
        ),
        (
            "sandbox false and agentMode plan",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
            &[],
            Decision::KeepRush,
        ),
        (
            "sandbox false and agentMode auto",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"auto"}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "sandbox false and agentMode missing",
            Some(r#"{"enableTerminalSandbox":false}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "sandbox true and agentMode plan",
            Some(r#"{"enableTerminalSandbox":true,"agentMode":"plan"}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "sandbox missing and agentMode plan",
            Some(r#"{"agentMode":"plan"}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "sandbox off overridden by --sandbox",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
            &["--sandbox"],
            Decision::LeaveOutRush,
        ),
        (
            "sandbox off overridden by --sandbox=true",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
            &["--sandbox=true"],
            Decision::LeaveOutRush,
        ),
        (
            "sandbox off overridden by --sandbox=false",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
            &["--sandbox=false"],
            Decision::LeaveOutRush,
        ),
        (
            "sandbox off overridden by --mode",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
            &["--mode", "auto"],
            Decision::LeaveOutRush,
        ),
        (
            "sandbox off overridden by --mode=auto",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
            &["--mode=auto"],
            Decision::LeaveOutRush,
        ),
        (
            "sandbox off keeps rush when flags are after --",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
            &["--", "--sandbox", "--mode", "auto"],
            Decision::KeepRush,
        ),
        // --- --settings ---
        (
            "--settings arg leaves rush out even with allow rules",
            Some(r#"{"permissions":{"allow":["read_file(*)"]}}"#),
            &["--settings", "/tmp/other.json"],
            Decision::LeaveOutRush,
        ),
        (
            "--settings= arg leaves rush out even with sandbox off",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
            &["--settings=/tmp/other.json"],
            Decision::LeaveOutRush,
        ),
        (
            "--settings after -- is ignored",
            Some(r#"{"permissions":{"allow":["read_file(*)"]}}"#),
            &["--", "--settings"],
            Decision::KeepRush,
        ),
        // --- missing, invalid, wrong types ---
        ("no file", None, &[], Decision::LeaveOutRush),
        ("empty file", Some(""), &[], Decision::LeaveOutRush),
        ("not json", Some("{bad"), &[], Decision::LeaveOutRush),
        ("top-level array", Some("[]"), &[], Decision::LeaveOutRush),
        (
            "permissions wrong type",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan","permissions":"bad"}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "allow wrong type",
            Some(r#"{"permissions":{"allow":"bad"}}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "allow entry wrong type",
            Some(r#"{"permissions":{"allow":["read_file(*)",123]}}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "deny wrong type",
            Some(r#"{"permissions":{"allow":["read_file(*)"],"deny":"bad"}}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "ask entry wrong type",
            Some(r#"{"permissions":{"allow":["read_file(*)"],"ask":[true]}}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "enableTerminalSandbox wrong type",
            Some(r#"{"enableTerminalSandbox":"false","agentMode":"plan"}"#),
            &[],
            Decision::LeaveOutRush,
        ),
        (
            "agentMode wrong type",
            Some(r#"{"enableTerminalSandbox":false,"agentMode":1}"#),
            &[],
            Decision::LeaveOutRush,
        ),
    ];

    let settings_file = d.path.join(".gemini/antigravity-cli/settings.json");
    let shims_str = shims.to_str().unwrap();
    let vars = [
        &NEW_TAB[..],
        &[("PATH", full_path.as_str()), ("RUSH_SHIM_DIR", shims_str)],
    ]
    .concat();
    let mut p = Pty::spawn(&d.path, &vars);

    for (i, (label, settings, argv, expected)) in cases.iter().enumerate() {
        let _ = fs::remove_file(&settings_file);
        if let Some(text) = settings {
            let rewritten = text
                .replace(alice_prefix, rush_root_str)
                .replace(home_prefix, home_str);
            d.write_settings(&rewritten);
        }
        let mut cmd = String::from("agy");
        for a in *argv {
            cmd.push(' ');
            cmd.push_str(&shell_quote(a));
        }
        p.send(&format!("{cmd}\r"));
        p.expect(READY);
        let calls = fs::read_to_string(d.path.join("calls")).unwrap_or_default();
        let line = calls.lines().nth(i).expect("missing recorder line");
        let got_path = parse_path_from_line(line);
        let want_path = match expected {
            Decision::KeepRush => full_path.as_str(),
            Decision::LeaveOutRush => stripped_path.as_str(),
        };
        assert_eq!(got_path, want_path, "case: {label}");
    }

    p.send("exit 0\r");
    assert_eq!(p.wait(), 0);
}

#[test]
fn only_agy_loses_shims_and_shell_is_restored_when_pointing_into_shims() {
    let d = TempDir::new("only-agy");
    let (_root, shims, alias, _real) = d.setup_shims();
    d.add_env_recorder("bin", "agy");
    d.add_env_recorder("bin", "claude");
    d.add_env_recorder("bin", "codex");

    let bin = d.path.join("bin");
    let local_bin = d.path.join(".local/bin");
    let full_path = format!(
        "{}:{}:{}:/usr/bin:/bin:{}",
        shims.display(),
        bin.display(),
        alias.display(),
        local_bin.display()
    );
    let stripped_path = format!("{}:/usr/bin:/bin:{}", bin.display(), local_bin.display());
    let shim_shell = shims.join("zsh");
    let shims_str = shims.to_str().unwrap();

    let vars = [
        &NEW_TAB[..],
        &[
            ("PATH", full_path.as_str()),
            ("RUSH_SHIM_DIR", shims_str),
            ("SHELL", shim_shell.to_str().unwrap()),
            ("RUSH_LOGIN_SHELL", "/bin/bash"),
        ],
    ]
    .concat();

    let calls = run_interactive(
        &d,
        &vars,
        &[
            r#"printf 'before|PATH=%s|SHELL=%s|ARGS=\n' "$PATH" "$SHELL" >> calls"#,
            "agy",
            r#"printf 'after|PATH=%s|SHELL=%s|ARGS=\n' "$PATH" "$SHELL" >> calls"#,
            "claude",
            "codex",
            "agy --conversation=abc",
        ],
    );
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 6, "calls={calls:?}");
    assert_eq!(parse_path_from_line(lines[0]), full_path);
    assert_eq!(
        parse_shell_from_line(lines[0]),
        shim_shell.to_str().unwrap()
    );
    assert_eq!(parse_path_from_line(lines[1]), stripped_path);
    assert_eq!(parse_shell_from_line(lines[1]), "/bin/bash");
    assert_eq!(parse_path_from_line(lines[2]), full_path);
    assert_eq!(
        parse_shell_from_line(lines[2]),
        shim_shell.to_str().unwrap()
    );
    assert_eq!(parse_path_from_line(lines[3]), full_path);
    assert_eq!(
        parse_shell_from_line(lines[3]),
        shim_shell.to_str().unwrap()
    );
    assert_eq!(parse_path_from_line(lines[4]), full_path);
    assert_eq!(
        parse_shell_from_line(lines[4]),
        shim_shell.to_str().unwrap()
    );
    assert_eq!(parse_path_from_line(lines[5]), stripped_path);
    assert_eq!(parse_shell_from_line(lines[5]), "/bin/bash");
}

#[test]
fn shell_defaults_to_bin_zsh_and_preserves_non_shim_shell() {
    let d = TempDir::new("shell-fallback");
    let (_root, shims, _alias, _real) = d.setup_shims();
    d.add_env_recorder("bin", "agy");
    let bin = d.path.join("bin");
    let local_bin = d.path.join(".local/bin");
    let full_path = format!(
        "{}:{}:/usr/bin:/bin:{}",
        shims.display(),
        bin.display(),
        local_bin.display()
    );
    let shim_shell = shims.join("zsh");
    let shims_str = shims.to_str().unwrap();

    // No RUSH_LOGIN_SHELL -> falls back to /bin/zsh
    let vars_default = [
        &NEW_TAB[..],
        &[
            ("PATH", full_path.as_str()),
            ("RUSH_SHIM_DIR", shims_str),
            ("SHELL", shim_shell.to_str().unwrap()),
        ],
    ]
    .concat();
    let calls1 = run_interactive(&d, &vars_default, &["agy"]);
    assert_eq!(
        parse_shell_from_line(calls1.lines().next().unwrap()),
        "/bin/zsh"
    );

    // Non-shim SHELL -> left alone
    let vars_keep = [
        &NEW_TAB[..],
        &[
            ("PATH", full_path.as_str()),
            ("RUSH_SHIM_DIR", shims_str),
            ("SHELL", "/bin/bash"),
            ("RUSH_LOGIN_SHELL", "/bin/zsh"),
        ],
    ]
    .concat();
    let calls2 = run_interactive(&d, &vars_keep, &["agy"]);
    assert_eq!(
        parse_shell_from_line(calls2.lines().last().unwrap()),
        "/bin/bash"
    );
}

#[test]
fn covered_and_uncovered_launch_forms() {
    let d = TempDir::new("launch-forms");
    let (_root, shims, _alias, _real) = d.setup_shims();
    d.add_env_recorder("bin", "agy");
    let bin = d.path.join("bin");
    let other = d.path.join("other");
    let local_bin = d.path.join(".local/bin");
    fs::create_dir_all(&other).unwrap();
    let full_path = format!(
        "{}:{}:/usr/bin:/bin:{}",
        shims.display(),
        bin.display(),
        local_bin.display()
    );
    let stripped_path = format!("{}:/usr/bin:/bin:{}", bin.display(), local_bin.display());
    let temp_path = format!(
        "{}:{}:{}:/usr/bin:/bin:{}",
        bin.display(),
        other.display(),
        shims.display(),
        local_bin.display()
    );
    let temp_stripped = format!(
        "{}:{}:/usr/bin:/bin:{}",
        bin.display(),
        other.display(),
        local_bin.display()
    );
    let shims_str = shims.to_str().unwrap();

    let vars = [
        &NEW_TAB[..],
        &[("PATH", full_path.as_str()), ("RUSH_SHIM_DIR", shims_str)],
    ]
    .concat();

    let calls = run_interactive(
        &d,
        &vars,
        &[
            "command agy",
            &format!("PATH={temp_path} agy"),
            "alias myagy='agy --continue'",
            "myagy",
            "RUSTERM_AGENT_CONTEXT=0 agy",
            "echo q | agy",
            "agy < /dev/null",
            "bin/agy",
        ],
    );
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 7, "calls={calls:?}");
    assert_eq!(parse_path_from_line(lines[0]), stripped_path, "command agy");
    assert_eq!(parse_path_from_line(lines[1]), temp_stripped, "temp PATH");
    assert_eq!(parse_path_from_line(lines[2]), stripped_path, "alias");
    assert_eq!(parse_path_from_line(lines[3]), stripped_path, "CONTEXT=0");
    assert_eq!(parse_path_from_line(lines[4]), stripped_path, "pipe stdin");
    assert_eq!(parse_path_from_line(lines[5]), stripped_path, "redir stdin");
    // Explicit path with `/` is not covered (matches #366)
    assert_eq!(parse_path_from_line(lines[6]), full_path, "explicit path");
}

#[test]
fn non_interactive_and_legacy_tabs_keep_path_and_do_not_read_settings() {
    let d = TempDir::new("non-interactive");
    let (_root, shims, _alias, _real) = d.setup_shims();
    d.add_env_recorder("bin", "agy");
    d.write("script.sh", "agy\n");
    let zsh_shim = d.path.join("shim-zsh/zsh");
    fs::create_dir_all(zsh_shim.parent().unwrap()).unwrap();
    symlink(RUSH, &zsh_shim).unwrap();

    // Put a FIFO at settings.json: if non-interactive paths ever try to open it
    // without protection, this check would hang or fail.
    let settings = d.path.join(".gemini/antigravity-cli/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let made = std::process::Command::new("/usr/bin/mkfifo")
        .arg(&settings)
        .status()
        .unwrap();
    assert!(made.success());

    let bin = d.path.join("bin");
    let local_bin = d.path.join(".local/bin");
    let full_path = format!(
        "{}:{}:/usr/bin:/bin:{}",
        shims.display(),
        bin.display(),
        local_bin.display()
    );
    let shims_str = shims.to_str().unwrap();

    for (bin_path, args) in [
        (Path::new(RUSH), &["-c", "agy"][..]),
        (Path::new(RUSH), &["script.sh"][..]),
        (Path::new(RUSH), &["--agent-prefix", "zsh -c 'agy'"][..]),
        (zsh_shim.as_path(), &["-c", "agy"][..]),
    ] {
        let st = isolated_command(&d.path, bin_path)
            .args(args)
            .env("PATH", &full_path)
            .env("RUSH_SHIM_DIR", shims_str)
            .envs(NEW_TAB)
            .status()
            .unwrap();
        assert!(st.success(), "bin={bin_path:?} args={args:?}");
    }

    // Legacy HANGAR_* tab
    let old_vars = [
        &OLD_TAB[..],
        &[("PATH", full_path.as_str()), ("RUSH_SHIM_DIR", shims_str)],
    ]
    .concat();
    let _ = run_interactive(&d, &old_vars, &["agy"]);

    let calls = fs::read_to_string(d.path.join("calls")).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 5, "calls={calls:?}");
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(parse_path_from_line(line), full_path, "line {i}");
    }
}

#[test]
fn settings_file_is_never_written_and_unreadable_leaves_out_rush() {
    let d = TempDir::new("settings-ro");
    let (rush_root, shims, _alias, _real) = d.setup_shims();
    d.add_env_recorder("bin", "agy");
    let bin = d.path.join("bin");
    let local_bin = d.path.join(".local/bin");
    let full_path = format!(
        "{}:{}:/usr/bin:/bin:{}",
        shims.display(),
        bin.display(),
        local_bin.display()
    );
    let stripped_path = format!("{}:/usr/bin:/bin:{}", bin.display(), local_bin.display());
    let shims_str = shims.to_str().unwrap();
    let vars = [
        &NEW_TAB[..],
        &[("PATH", full_path.as_str()), ("RUSH_SHIM_DIR", shims_str)],
    ]
    .concat();

    let allow_both = format!(
        r#"{{"permissions":{{"allow":["read_file({})"]}}}}"#,
        rush_root.display()
    );
    let settings = d.write_settings(&allow_both);
    let mtime_before = fs::metadata(&settings).unwrap().modified().unwrap();
    let calls1 = run_interactive(&d, &vars, &["agy"]);
    assert_eq!(
        parse_path_from_line(calls1.lines().next().unwrap()),
        full_path
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), allow_both);
    assert_eq!(
        fs::metadata(&settings).unwrap().modified().unwrap(),
        mtime_before
    );

    // Non-readable FIFO -> LeaveOutRush
    fs::remove_file(&settings).unwrap();
    let made = std::process::Command::new("/usr/bin/mkfifo")
        .arg(&settings)
        .status()
        .unwrap();
    assert!(made.success());
    let calls2 = run_interactive(&d, &vars, &["agy"]);
    assert_eq!(
        parse_path_from_line(calls2.lines().last().unwrap()),
        stripped_path
    );
}

#[test]
fn settings_symlink_is_followed_for_allow_and_rejected_when_non_regular() {
    let d = TempDir::new("settings-symlink");
    let (rush_root, shims, _alias, _real) = d.setup_shims();
    d.add_env_recorder("bin", "agy");
    let bin = d.path.join("bin");
    let local_bin = d.path.join(".local/bin");
    let full_path = format!(
        "{}:{}:/usr/bin:/bin:{}",
        shims.display(),
        bin.display(),
        local_bin.display()
    );
    let stripped_path = format!("{}:/usr/bin:/bin:{}", bin.display(), local_bin.display());
    let shims_str = shims.to_str().unwrap();
    let vars = [
        &NEW_TAB[..],
        &[("PATH", full_path.as_str()), ("RUSH_SHIM_DIR", shims_str)],
    ]
    .concat();

    let settings = d.path.join(".gemini/antigravity-cli/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let target = d.path.join("real-settings.json");
    let allow_both = format!(
        r#"{{"permissions":{{"allow":["read_file({})"]}}}}"#,
        rush_root.display()
    );
    fs::write(&target, &allow_both).unwrap();
    symlink(&target, &settings).unwrap();

    let calls1 = run_interactive(&d, &vars, &["agy"]);
    assert_eq!(
        parse_path_from_line(calls1.lines().last().unwrap()),
        full_path,
        "symlink to allowing settings must keep shims so deletion guard stays active"
    );

    fs::write(&target, "{}").unwrap();
    let calls2 = run_interactive(&d, &vars, &["agy"]);
    assert_eq!(
        parse_path_from_line(calls2.lines().last().unwrap()),
        stripped_path,
        "symlink to empty settings must leave out shims"
    );

    fs::remove_file(&settings).unwrap();
    symlink(d.path.join("missing.json"), &settings).unwrap();
    let calls3 = run_interactive(&d, &vars, &["agy"]);
    assert_eq!(
        parse_path_from_line(calls3.lines().last().unwrap()),
        stripped_path,
        "broken symlink must leave out shims"
    );
}

#[test]
fn forked_subshells_from_interactive_shell_strip_shims() {
    let d = TempDir::new("subshells");
    let (_root, shims, _alias, _real) = d.setup_shims();
    d.add_env_recorder("bin", "agy");
    let bin = d.path.join("bin");
    let local_bin = d.path.join(".local/bin");
    let full_path = format!(
        "{}:{}:/usr/bin:/bin:{}",
        shims.display(),
        bin.display(),
        local_bin.display()
    );
    let stripped_path = format!("{}:/usr/bin:/bin:{}", bin.display(), local_bin.display());
    let shims_str = shims.to_str().unwrap();
    let vars = [
        &NEW_TAB[..],
        &[("PATH", full_path.as_str()), ("RUSH_SHIM_DIR", shims_str)],
    ]
    .concat();

    let calls = run_interactive(
        &d,
        &vars,
        &[
            "agy &",
            "wait",
            "(agy)",
            "(cd . && agy)",
            "{ agy; } | cat",
            "f() { agy; }",
            "f | cat",
            "echo before_extra",
            "/usr/bin/time agy",
        ],
    );
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 6, "calls={calls:?}");
    for (i, label) in [
        "agy &",
        "(agy)",
        "(cd . && agy)",
        "{ agy; } | cat",
        "f | cat",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(parse_path_from_line(lines[i]), stripped_path, "{label}");
    }
    // `/usr/bin/time agy` is an indirect launch through an external binary.
    assert_eq!(
        parse_path_from_line(lines[5]),
        full_path,
        "/usr/bin/time agy"
    );
}
