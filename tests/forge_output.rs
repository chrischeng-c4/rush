//! 輸出層的規則。終端機的偵測在背景 PTY 裡測，不開視窗。

mod common;
#[path = "../src/forge/output.rs"]
mod output;

use output::{display_width, relative_time, table, truncate, Term};
use std::io::Read;
use std::os::fd::FromRawFd;
use std::process::Stdio;

fn rows(rows: &[&[&str]]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|r| r.iter().map(|c| c.to_string()).collect())
        .collect()
}

const PIPE: Term = Term {
    tty: false,
    color: false,
    width: 80,
};

fn tty(width: usize) -> Term {
    Term {
        tty: true,
        color: false,
        width,
    }
}

#[test]
fn a_pipe_gets_tab_separated_rows_without_header_or_cuts() {
    let long = "x".repeat(200);
    let out = table(PIPE, &["ID", "TITLE"], &rows(&[&["1", &long], &["2", ""]]));
    assert_eq!(out, format!("1\t{long}\n2\t\n"));
    assert_eq!(table(PIPE, &["ID"], &[]), "");
}

#[test]
fn a_terminal_gets_padded_columns_that_fit() {
    let out = table(
        tty(80),
        &["ID", "TITLE"],
        &rows(&[&["1", "short"], &["200", "also short"]]),
    );
    assert_eq!(out, "ID   TITLE\n1    short\n200  also short\n");
    // The short column keeps its width; the long one gets the rest.
    let long = "abcdefghijklmnopqrstuvwxyz";
    let out = table(tty(20), &["ID", "TITLE"], &rows(&[&["1", long]]));
    assert_eq!(out, "ID  TITLE\n1   abcdefghijklm...\n");
}

#[test]
fn width_and_cuts_count_wide_characters() {
    assert_eq!(display_width("abc"), 3);
    assert_eq!(display_width("中文ａ"), 6);
    assert_eq!(display_width("e\u{301}"), 1);
    assert_eq!(truncate(10, "abc"), "abc");
    assert_eq!(truncate(6, "abcdefgh"), "abc...");
    // Too narrow for an ellipsis.
    assert_eq!(truncate(4, "abcdefgh"), "abcd");
    // A wide character that does not fit leaves one column, which is padded.
    assert_eq!(truncate(6, "中文中文中文"), "中... ");
}

#[test]
fn relative_time_uses_the_nearest_unit() {
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;
    for (ago, text) in [
        (-5, "less than a minute ago"),
        (59, "less than a minute ago"),
        (60, "about 1 minute ago"),
        (HOUR - 1, "about 59 minutes ago"),
        (HOUR, "about 1 hour ago"),
        (DAY, "about 1 day ago"),
        (29 * DAY, "about 29 days ago"),
        (30 * DAY, "about 1 month ago"),
        (364 * DAY, "about 12 months ago"),
        (365 * DAY, "about 1 year ago"),
        (800 * DAY, "about 2 years ago"),
    ] {
        assert_eq!(relative_time(ago), text, "{ago}");
    }
}

#[test]
fn color_and_forced_terminal_follow_the_environment() {
    // fd -1 is not a terminal.
    let detect = |vars: &[(&str, &str)]| {
        Term::detect(-1, |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        })
    };
    let plain = detect(&[]);
    assert_eq!((plain.tty, plain.color, plain.width), (false, false, 80));
    assert!(detect(&[("CLICOLOR_FORCE", "1")]).color);
    assert!(!detect(&[("CLICOLOR_FORCE", "0")]).color);
    // Forced colour wins over NO_COLOR.
    assert!(detect(&[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")]).color);
    let forced = detect(&[("GH_FORCE_TTY", "120")]);
    assert_eq!((forced.tty, forced.color, forced.width), (true, true, 120));
    assert!(!detect(&[("GH_FORCE_TTY", "1"), ("NO_COLOR", "1")]).color);
    assert!(!detect(&[("GH_FORCE_TTY", "1"), ("CLICOLOR", "0")]).color);
}

/// Run by `the_width_of_a_terminal_is_read_from_it` with a PTY as stdout.
#[test]
fn print_the_terminal() {
    if std::env::var_os("FORGE_PTY_CHILD").is_none() {
        return;
    }
    let term = Term::detect(1, |name| std::env::var(name).ok());
    // The test harness captures `println!`; write to the descriptor.
    let line = format!("TERM={} {} {}\n", term.tty, term.color, term.width);
    unsafe { libc::write(1, line.as_ptr().cast(), line.len()) };
}

#[test]
fn the_width_of_a_terminal_is_read_from_it() {
    let (mut master, mut slave) = (0, 0);
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 57,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let opened = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size as *mut libc::winsize,
        )
    };
    assert_eq!(opened, 0, "openpty");
    // Only the child gets these descriptors, as its stdout.
    for fd in [master, slave] {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let stdout = unsafe { Stdio::from_raw_fd(slave) };
    let mut cmd = common::command(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "print_the_terminal",
        "--test-threads=1",
        "--quiet",
    ])
    .env("FORGE_PTY_CHILD", "1")
    .env_remove("GH_FORCE_TTY")
    .env_remove("NO_COLOR")
    .env_remove("CLICOLOR")
    .env_remove("CLICOLOR_FORCE")
    .stdin(Stdio::null())
    .stdout(stdout)
    .stderr(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    // The command holds the slave side; without it the read ends with the child.
    drop(cmd);
    let mut master = unsafe { std::fs::File::from_raw_fd(master) };
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    while let Ok(n) = master.read(&mut buf) {
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    assert!(child.wait().unwrap().success());
    let out = String::from_utf8_lossy(&out);
    assert!(out.contains("TERM=true true 57"), "{out:?}");
}
