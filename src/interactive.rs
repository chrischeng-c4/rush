//! The interactive loop, and reading a script from standard input.

use crate::editor::{Editor, Line};
use crate::env_boot;
use crate::parser;
use crate::shell::{Flow, Shell};
use crate::signal;
use crate::sys;

fn git_branch(pwd: &str) -> Option<String> {
    let mut dir = std::path::PathBuf::from(pwd);
    loop {
        let dot = dir.join(".git");
        if let Ok(meta) = std::fs::symlink_metadata(&dot) {
            let head = if meta.is_dir() {
                dot.join("HEAD")
            } else {
                // a worktree: `.git` is a file that names the real directory
                let text = std::fs::read_to_string(&dot).ok()?;
                let p = text.trim().strip_prefix("gitdir: ")?;
                let p = std::path::Path::new(p);
                if p.is_absolute() {
                    p.join("HEAD")
                } else {
                    dir.join(p).join("HEAD")
                }
            };
            let text = std::fs::read_to_string(head).ok()?;
            let t = text.trim();
            return Some(match t.strip_prefix("ref: refs/heads/") {
                Some(b) => b.to_string(),
                None => t.chars().take(7).collect(),
            });
        }
        if !dir.pop() {
            return None;
        }
    }
}

const OSC_PROMPT_START: &str = "\x1b]133;A\x07";
const OSC_PROMPT_END: &str = "\x1b]133;B\x07";
const OSC_CMD_START: &str = "\x1b]133;C\x07";

fn has_osc_133_mark(s: &str, mark: char) -> bool {
    let mut prefix = [0u8; 7];
    prefix[..6].copy_from_slice(b"\x1b]133;");
    prefix[6] = mark as u8;
    let prefix = std::str::from_utf8(&prefix).unwrap_or("");
    let mut rest = s;
    while let Some(pos) = rest.find(prefix) {
        let after = &rest[pos + prefix.len()..];
        if after.starts_with('\x07') || after.starts_with("\x1b\\") || after.starts_with(';') {
            return true;
        }
        rest = after;
    }
    false
}

fn prompt(sh: &mut Shell, continuation: bool) -> String {
    let var = if continuation { "PS2" } else { "PS1" };
    if let Some(ps) = sh.get_var(var) {
        let st = sh.last_status;
        let text = match parser::parse_dq_text(&ps) {
            Ok(w) => sh.expand_str(&w).unwrap_or(ps),
            Err(_) => ps,
        };
        sh.last_status = st;
        return text;
    }
    if continuation {
        return "> ".to_string();
    }
    let pwd = sh.var_str("PWD").to_string();
    let home = sh.var_str("HOME");
    let shown = if !home.is_empty() && pwd == home {
        "~".to_string()
    } else if !home.is_empty()
        && pwd.starts_with(home)
        && pwd.as_bytes().get(home.len()) == Some(&b'/')
    {
        format!("~{}", &pwd[home.len()..])
    } else {
        pwd.clone()
    };
    let mut p = format!("\x1b[34m{shown}\x1b[0m");
    if let Some(b) = git_branch(&pwd) {
        p.push_str(&format!(" \x1b[35m{b}\x1b[0m"));
    }
    let color = if sh.last_status == 0 { 32 } else { 31 };
    p.push_str(&format!(" \x1b[{color}m❯\x1b[0m "));
    p
}

fn reap_jobs(sh: &mut Shell) {
    if sh.job_ctl {
        sh.reap_jobs();
        return;
    }
    let mut done = Vec::new();
    for pid in &sh.jobs {
        let mut st = 0;
        if unsafe { libc::waitpid(*pid, &mut st, libc::WNOHANG) } != 0 {
            done.push(*pid);
        }
    }
    for pid in done {
        sh.jobs.retain(|p| *p != pid);
        sys::err_raw(&format!("[{pid}] done"));
    }
}

/// Run one complete piece of source. Returns `Some(status)` if the shell must exit.
fn run_source(sh: &mut Shell, src: &str, interactive: bool) -> Option<i32> {
    let prog = match parser::parse(src) {
        Ok(p) => p,
        Err(e) => {
            sys::err(&e.msg);
            sh.last_status = 2;
            return if interactive { None } else { Some(2) };
        }
    };
    match sh.run_program(&prog) {
        Ok(s) => {
            sh.last_status = s;
            None
        }
        Err(Flow::Exit(s)) => Some(s),
        Err(Flow::Abort(s)) | Err(Flow::Return(s)) => {
            sh.last_status = s;
            if interactive {
                None
            } else {
                Some(s)
            }
        }
        Err(_) => None,
    }
}

/// Take control of the terminal, so that each job can have its own process group.
/// Returns the group that had the terminal before, if this shell changed it.
fn start_job_control(sh: &mut Shell) -> Option<i32> {
    if !sys::isatty(0) {
        return None;
    }
    unsafe {
        let tty = sys::dup_cloexec(0);
        if tty < 0 {
            return None;
        }
        let before = libc::tcgetpgrp(tty);
        let me = libc::getpid();
        if libc::getpgrp() != me && libc::setpgid(0, 0) != 0 {
            sys::close(tty);
            return None;
        }
        let pg = libc::getpgrp();
        if libc::tcsetpgrp(tty, pg) != 0 {
            sys::close(tty);
            return None;
        }
        let mut t: libc::termios = std::mem::zeroed();
        sh.shell_tmodes = if libc::tcgetattr(tty, &mut t) == 0 {
            Some(t)
        } else {
            None
        };
        sh.tty_fd = tty;
        sh.shell_pgid = pg;
        sh.job_ctl = true;
        if before > 0 && before != pg {
            Some(before)
        } else {
            None
        }
    }
}

pub fn run(sh: &mut Shell, login: bool) -> i32 {
    sh.interactive = true;
    sh.capture_host_brief();
    sh.reset_sigs = true;
    // A person can interrupt or stop any command only if it is a process of its own.
    sh.opts.tools = false;
    signal::catch(libc::SIGINT);
    signal::catch(libc::SIGWINCH);
    // as zsh and bash
    signal::shrug(libc::SIGTERM);
    for sig in signal::IGNORED_AT_THE_PROMPT {
        signal::ignore(sig);
    }
    let before = start_job_control(sh);
    let st = run_loop(sh, login);
    sh.hangup_jobs();
    if let Some(pg) = before {
        unsafe {
            libc::tcsetpgrp(sh.tty_fd, pg);
        }
    }
    st
}

fn run_loop(sh: &mut Shell, login: bool) -> i32 {
    let lvl: i64 = sh.var_str("SHLVL").parse().unwrap_or(0);
    let _ = sh.set_var("SHLVL", (lvl + 1).to_string());
    sh.export_var("SHLVL");
    env_boot::bootstrap_env(sh, login, true);
    if sh.get_var("RUSH_NO_RC").is_none() {
        if let Some(home) = sh.get_var("HOME") {
            if let Ok(b) = std::fs::read(crate::raw::os(&format!("{home}/.rushrc"))) {
                let src = crate::raw::string(b);
                // a `return` in it ends the file, as in a `source`
                sh.sourcing += 1;
                let exit = run_source(sh, &src, true).filter(|_| false);
                sh.sourcing -= 1;
                if let Some(st) = exit {
                    return st;
                }
            }
        }
    }
    env_boot::pin_shim_dir(sh);
    let mut ed = Editor::new(sh);
    let mut buf = String::new();
    // the command starts with a blank, so no file keeps it
    let mut hidden = false;
    loop {
        signal::take(libc::SIGINT);
        reap_jobs(sh);
        let continuation = !buf.is_empty();
        let mut p = prompt(sh, continuation);
        if crate::raw::has(&p) {
            p = String::from_utf8_lossy(&crate::raw::bytes(&p)).into_owned();
        }
        let osc = sys::isatty(1);
        if osc && !continuation && !has_osc_133_mark(&p, 'A') {
            sys::write_all(1, OSC_PROMPT_START.as_bytes());
        }
        let prompt_end = if osc && !continuation && !has_osc_133_mark(&p, 'B') {
            Some(OSC_PROMPT_END)
        } else {
            None
        };
        match ed.read_line(&p, sh, prompt_end) {
            Line::Eof => {
                if buf.is_empty() {
                    return sh.last_status;
                }
                sys::err("unexpected end of input");
                buf.clear();
            }
            Line::Interrupt => {
                buf.clear();
                sh.last_status = 130;
            }
            Line::Text(l) => {
                if buf.is_empty() && l.trim().is_empty() {
                    continue;
                }
                if buf.is_empty() {
                    // a paste may start with empty lines, which are not a part of the command
                    hidden = l.trim_start_matches('\n').starts_with([' ', '\t']);
                }
                let line = if buf.is_empty() {
                    match l.trim_start().strip_prefix("! ") {
                        Some(rest) => rest,
                        None => l.as_str(),
                    }
                } else {
                    l.as_str()
                };
                if buf.is_empty() && line.trim().is_empty() {
                    continue;
                }
                buf.push_str(line);
                buf.push('\n');
                if let Err(e) = parser::parse(&buf) {
                    if e.incomplete {
                        continue;
                    }
                }
                let src = std::mem::take(&mut buf);
                if hidden {
                    ed.add_hidden(&src);
                } else {
                    ed.add_history(&src);
                    sh.record_history(&src);
                }
                sh.cur_line.clear();
                sh.cur_line.push_str(src.trim());
                let osc_cmd = sys::isatty(1);
                if osc_cmd {
                    sys::write_all(1, OSC_CMD_START.as_bytes());
                }
                let exit_status = run_source(sh, &src, true);
                let st = exit_status.unwrap_or(sh.last_status);
                if osc_cmd && sys::isatty(1) {
                    let done = format!("\x1b]133;D;{st}\x07");
                    sys::write_all(1, done.as_bytes());
                }
                if let Some(st) = exit_status {
                    return st;
                }
            }
        }
    }
}

/// Read commands from standard input, one complete command at a time.
/// The shell reads byte by byte so that the commands it runs can read the rest.
pub fn run_stream(sh: &mut Shell) -> i32 {
    let mut buf: Vec<u8> = Vec::new();
    let mut one = [0u8; 1];
    let mut eof = false;
    while !eof {
        loop {
            let n = sys::read_fd(0, &mut one);
            if n <= 0 {
                eof = true;
                break;
            }
            buf.push(one[0]);
            if one[0] == b'\n' {
                break;
            }
        }
        if buf.iter().all(|c| c.is_ascii_whitespace()) {
            buf.clear();
            continue;
        }
        let src = crate::raw::text(&buf).into_owned();
        if !eof {
            if let Err(e) = parser::parse(&src) {
                if e.incomplete {
                    continue;
                }
            }
        }
        buf.clear();
        if let Some(st) = run_source(sh, &src, false) {
            return st;
        }
    }
    sh.last_status
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rush-unit-interactive-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn interactive_git_branch_osc133_prompt_reap_and_run_source() {
        let dir = temp_dir("main");
        // Regular .git dir with symbolic ref + worktree .git file with detached SHA
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feat\n").unwrap();
        assert_eq!(git_branch(&repo.to_string_lossy()).as_deref(), Some("feat"));

        let wt = dir.join("wt");
        let gdir = dir.join("gdir");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&gdir).unwrap();
        std::fs::write(gdir.join("HEAD"), "abcdef1234567890\n").unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gdir.display())).unwrap();
        assert_eq!(
            git_branch(&wt.to_string_lossy()).as_deref(),
            Some("abcdef1")
        );

        let wt_rel = dir.join("wt_rel");
        std::fs::create_dir_all(&wt_rel).unwrap();
        std::fs::write(wt_rel.join(".git"), "gitdir: ../gdir\n").unwrap();
        assert_eq!(
            git_branch(&wt_rel.to_string_lossy()).as_deref(),
            Some("abcdef1")
        );

        // `has_osc_133_mark`
        assert!(has_osc_133_mark("\x1b]133;A\x07$ ", 'A'));
        assert!(has_osc_133_mark("\x1b]133;A;k=i\x1b\\$ ", 'A'));
        assert!(!has_osc_133_mark("\x1b]133;B\x07$ ", 'A'));

        // `prompt` with HOME subdir, outside HOME, git branch, continuation
        let mut sh = Shell::new();
        let _ = sh.set_var("HOME", dir.to_string_lossy().into_owned());
        let _ = sh.set_var("PWD", repo.to_string_lossy().into_owned());
        sh.unset_var("PS1");
        let p = prompt(&mut sh, false);
        assert!(p.contains("~/repo") && p.contains("feat"));
        let _ = sh.set_var("PWD", "/tmp".into());
        assert!(prompt(&mut sh, false).contains("/tmp"));
        let _ = sh.set_var("PS1", "$((".into());
        let _ = prompt(&mut sh, false);
        let _ = prompt(&mut sh, true);
        // Wave Q: `prompt` with `$PWD == $HOME` (`~`), valid expandable `PS1`, and `reap_jobs` with `job_ctl = true`
        sh.unset_var("PS1");
        let _ = sh.set_var("PWD", dir.to_string_lossy().into_owned());
        assert!(prompt(&mut sh, false).contains('~'));
        let _ = sh.set_var("PS1", "$PWD$ ".into());
        assert!(prompt(&mut sh, false).contains(&*dir.to_string_lossy()));

        // `reap_jobs` & `run_source`
        sh.job_ctl = true;
        reap_jobs(&mut sh);
        sh.job_ctl = false;
        sh.jobs.push(999_999);
        reap_jobs(&mut sh);
        assert!(sh.jobs.is_empty());
        assert_eq!(run_source(&mut sh, "exit 7", true), Some(7));
        assert_eq!(run_source(&mut sh, "true", false), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
