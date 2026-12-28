//! Builtin commands that need the shell state.

use crate::arith::parse_int;
use crate::parser;
use crate::raw;
use crate::shell::{Flow, Shell, Var, R};
use crate::signal;
use crate::sys::{self, Io};
use crate::zsh;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};

pub const NAMES: &[&str] = &[
    ".", ":", "[", "alias", "bg", "break", "builtin", "cd", "command", "continue", "declare",
    "dirs", "echo", "eval", "exec", "exit", "export", "false", "fg", "getopts", "hash", "history",
    "jobs", "kill", "let", "local", "popd", "printf", "pushd", "pwd", "read", "readonly", "return",
    "set", "shift", "shopt", "source", "test", "trap", "true", "type", "typeset", "umask",
    "unalias", "unset", "wait",
];

const UNSUPPORTED: &[&str] = &["declare", "let", "shopt", "typeset"];

pub fn is_builtin(name: &str) -> bool {
    let b = name.as_bytes();
    if b.is_empty() || b.len() > 8 {
        return false;
    }
    NAMES.binary_search(&name).is_ok()
}

pub fn is_special(name: &str) -> bool {
    matches!(
        name,
        ":" | "."
            | "eval"
            | "exec"
            | "exit"
            | "export"
            | "readonly"
            | "return"
            | "set"
            | "shift"
            | "trap"
            | "unset"
            | "break"
            | "continue"
            | "source"
    )
}

fn fail(name: &str, msg: &str) -> R {
    sys::err(&format!("{name}: {msg}"));
    Ok(1)
}

fn num_arg(name: &str, args: &[String], default: i64) -> Result<i64, i32> {
    match args.first() {
        None => Ok(default),
        Some(a) => match a.parse::<i64>() {
            Ok(n) => Ok(n),
            Err(_) => {
                sys::err(&format!("{name}: {a}: numeric argument required"));
                Err(2)
            }
        },
    }
}

pub fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    b'_' | b'/' | b'.' | b'-' | b':' | b',' | b'+' | b'@' | b'%'
                )
        })
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// True if zsh has to run this builtin: it ends in an error, whose text and status are
/// those of zsh, or it has a form that rush does not have.
pub fn needs_zsh(name: &str, args: &[String]) -> bool {
    match name {
        "test" => test_eval(args).is_err(),
        "[" => match args.split_last() {
            Some((last, rest)) if last == "]" => test_eval(rest).is_err(),
            _ => true,
        },
        "printf" => !plain_printf(args),
        // zsh asks the locale about the character
        "echo" => args.iter().any(|a| a.contains("\\u") || a.contains("\\U")),
        _ => false,
    }
}

/// Each conversion is one that rush has, and each argument of a number is a number.
fn plain_printf(args: &[String]) -> bool {
    let args = match args.first() {
        Some(a) if a == "--" => &args[1..],
        _ => args,
    };
    let (format, values) = match args.split_first() {
        Some(x) => x,
        None => return false,
    };
    let mut conversions = Vec::new();
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        match chars.find(|c| !matches!(c, '-' | '+' | ' ' | '#' | '.' | '0'..='9')) {
            Some('%') => {}
            Some(c) if "sdiouxXfeEgGcb".contains(c) => conversions.push(c),
            _ => return false,
        }
    }
    if conversions.is_empty() {
        return true;
    }
    values.iter().zip(conversions.iter().cycle()).all(|(v, c)| {
        let whole = |v: &str| {
            let v = v.strip_prefix('-').unwrap_or(v);
            v == "0"
                || (!v.starts_with('0') && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        };
        match c {
            'd' | 'i' => whole(v),
            'o' | 'u' | 'x' | 'X' => whole(v) && !v.starts_with('-'),
            'f' | 'e' | 'E' | 'g' | 'G' => {
                let (a, b) = v.split_once('.').unwrap_or((v, "0"));
                whole(a) && !b.is_empty() && b.bytes().all(|b| b.is_ascii_digit())
            }
            _ => true,
        }
    })
}

/// The mask, as the shell writes it.
fn umask_text(sh: &Shell, mask: libc::mode_t) -> String {
    if sh.opts.zsh {
        format!("{mask:03o}\n")
    } else {
        format!("{mask:04o}\n")
    }
}

pub fn run(sh: &mut Shell, name: &str, args: &[String], io: &mut Io) -> R {
    if sh.opts.zsh && needs_zsh(name, args) {
        io.flush();
        let script = format!("'{name}' \"$@\"");
        return Ok(sh.in_zsh(&script, args, &[]));
    }
    match name {
        ":" | "true" => Ok(0),
        "false" => Ok(1),
        "echo" => {
            if sh.opts.sh_echo {
                echo_sh(args, io)
            } else {
                echo(args, io, sh.opts.zsh)
            }
        }
        "printf" => printf(args, io),
        "test" => Ok(test(args)),
        "[" => {
            if args.last().map(|s| s.as_str()) != Some("]") {
                sys::err("[: missing `]'");
                return Ok(2);
            }
            Ok(test(&args[..args.len() - 1]))
        }
        "cd" => cd(sh, args, io),
        "pushd" => pushd(sh, args, io),
        "popd" => popd(sh, args, io),
        "dirs" => dirs(sh, args, io),
        "history" => history_cmd(sh, args, io),
        "pwd" => {
            if args.first().map(|s| s.as_str()) == Some("-P") {
                match std::env::current_dir() {
                    Ok(d) => io.write(d.as_os_str().as_bytes()),
                    Err(e) => return fail("pwd", &e.to_string()),
                }
            } else {
                let p = sh.var_str("PWD").to_string();
                io.text(&p);
            }
            io.text("\n");
            Ok(0)
        }
        "export" | "readonly" => export(sh, name, args, io),
        "unset" => {
            let mut func = false;
            let mut st = 0;
            for a in args {
                match a.as_str() {
                    "-f" => func = true,
                    "-v" => func = false,
                    _ => {
                        if func {
                            sh.funcs.remove(a.as_str());
                        } else if !sh.unset_var(a) {
                            st = 1;
                        }
                    }
                }
            }
            Ok(st)
        }
        "set" => set(sh, args, io),
        "shift" => {
            let n = match num_arg(name, args, 1) {
                Ok(n) => n,
                Err(s) => return Ok(s),
            };
            if n < 0 || n as usize > sh.positional.len() {
                zsh::err(
                    Some("shift"),
                    "shift count must be <= $#",
                    "shift: shift count out of range",
                );
                return Ok(1);
            }
            sh.positional.drain(..n as usize);
            Ok(0)
        }
        "exit" => {
            io.flush();
            match num_arg(name, args, sh.last_status as i64) {
                Ok(n) => Err(Flow::Exit((n & 0xff) as i32)),
                Err(s) => Err(Flow::Exit(s)),
            }
        }
        "return" => match num_arg(name, args, sh.last_status as i64) {
            Ok(n) => Err(Flow::Return((n & 0xff) as i32)),
            Err(s) => Err(Flow::Return(s)),
        },
        "break" | "continue" => {
            let n = match num_arg(name, args, 1) {
                Ok(n) if n >= 1 => n as u32,
                Ok(_) => return fail(name, "loop count out of range"),
                Err(s) => return Ok(s),
            };
            if name == "break" {
                Err(Flow::Break(n))
            } else {
                Err(Flow::Continue(n))
            }
        }
        "." | "source" => source(sh, name, args, io),
        "eval" => {
            io.flush();
            let src = args.join(" ");
            sh.eval_str(&src)
        }
        "exec" => fail("exec", "cannot be used through `command' or `builtin'"),
        "wait" => {
            io.flush();
            if args.is_empty() {
                // zsh waits for one job after the other. A signal ends the wait for one
                // job only, and the status is that of the last job that it waited for.
                let mut st = 0;
                for pid in sh.jobs.clone() {
                    let over = signal::has_ended(pid);
                    match sh.wait_job(pid) {
                        Ok(_) if !over => st = 0,
                        Ok(_) => {}
                        Err(sig) => {
                            trap_inside_wait(sh)?;
                            if !sh.opts.zsh {
                                return Ok(128 + sig);
                            }
                            st = 128 + sig;
                        }
                    }
                }
                return Ok(st);
            }
            let mut st = 0;
            for a in args {
                match a.parse::<i32>() {
                    Ok(pid) if sh.jobs.contains(&pid) => match sh.wait_job(pid) {
                        Ok(done) => st = done,
                        Err(sig) => {
                            trap_inside_wait(sh)?;
                            return Ok(128 + sig);
                        }
                    },
                    Ok(pid) => {
                        zsh::say(
                            Some("wait"),
                            &format!("pid {pid} is not a child of this shell"),
                        );
                        st = 127;
                    }
                    Err(_) => return fail("wait", &format!("{a}: not a pid")),
                }
            }
            Ok(st)
        }
        "local" => local_builtin(sh, args),
        "typeset" if sh.opts.zsh => typeset_zsh(sh, args),
        "setopt" if sh.opts.zsh => setopt_zsh(sh, args),
        "type" => {
            let mut st = 0;
            for a in args {
                if !describe(sh, a, true, io) {
                    io.flush();
                    sys::err(&format!("type: {a}: not found"));
                    st = 1;
                }
            }
            Ok(st)
        }
        "command" => command(sh, args, io),
        "builtin" => match args.first() {
            None => Ok(0),
            Some(n) if is_builtin(n) => run(sh, n, &args[1..], io),
            Some(n) => fail("builtin", &format!("{n}: not a shell builtin")),
        },
        "read" => read(sh, args, io),
        "umask" => match args.first() {
            None => {
                let m = unsafe {
                    let m = libc::umask(0);
                    libc::umask(m);
                    m
                };
                io.text(&umask_text(sh, m));
                Ok(0)
            }
            Some(a) => match u32::from_str_radix(a, 8) {
                Ok(m) if m <= 0o777 => {
                    unsafe {
                        libc::umask(m as libc::mode_t);
                    }
                    Ok(0)
                }
                _ => fail("umask", &format!("{a}: only octal modes are supported")),
            },
        },
        "trap" => trap(sh, args, io),
        "alias" => {
            if args.is_empty() {
                let mut names: Vec<&String> = sh.aliases.keys().collect();
                names.sort();
                for n in names {
                    io.text(&format!("alias {n}={}\n", quote(&sh.aliases[n])));
                }
                return Ok(0);
            }
            let mut st = 0;
            for a in args {
                match a.split_once('=') {
                    Some((n, v)) if !n.is_empty() => {
                        sh.aliases.insert(n.to_string(), v.to_string());
                    }
                    _ => match sh.aliases.get(a.as_str()) {
                        Some(v) => io.text(&format!("alias {a}={}\n", quote(v))),
                        None => {
                            sys::err(&format!("alias: {a}: not found"));
                            st = 1;
                        }
                    },
                }
            }
            Ok(st)
        }
        "unalias" => {
            for a in args {
                if a == "-a" {
                    sh.aliases.clear();
                } else {
                    sh.aliases.remove(a.as_str());
                }
            }
            Ok(0)
        }
        "hash" => {
            if args.first().map(|s| s.as_str()) == Some("-r") {
                sh.path_cache.clear();
            } else if args.is_empty() {
                let mut v: Vec<&String> = sh.path_cache.values().collect();
                v.sort();
                for p in v {
                    io.text(p);
                    io.text("\n");
                }
            } else {
                for a in args {
                    if sh.resolve(a).is_none() {
                        return fail("hash", &format!("{a}: not found"));
                    }
                }
            }
            Ok(0)
        }
        "getopts" => getopts(sh, args),
        "jobs" => {
            if sh.job_ctl {
                sh.reap_jobs();
                for j in &sh.job_table {
                    let state = if j.stopped { "Stopped" } else { "Running" };
                    io.text(&format!("[{}]  {state:<9} {}\n", j.id, j.cmd));
                }
                return Ok(0);
            }
            for (i, pid) in sh.jobs.iter().enumerate() {
                io.text(&format!("[{}] {pid}\n", i + 1));
            }
            Ok(0)
        }
        "fg" => {
            io.flush();
            Ok(sh.fg(args.first().map(|s| s.as_str())))
        }
        "bg" => {
            io.flush();
            Ok(sh.bg(args.first().map(|s| s.as_str())))
        }
        "kill" => {
            io.flush();
            if sh.opts.zsh {
                return Ok(zsh_kill(sh, args));
            }
            if args.first().is_some_and(|a| a == "-l") {
                return Ok(kill_list(&args[1..], sh.opts.sh_echo, io));
            }
            let (sig, rest) = match kill_signal(args, sh.opts.sh_echo) {
                Ok(found) => found,
                Err(e) => return fail("kill", &e),
            };
            if !rest.iter().any(|a| a.starts_with('%')) {
                // no job is named: the system program does the work
                let mut argv = vec!["kill".to_string()];
                argv.extend(sig.map(|n| format!("-{n}")));
                argv.extend(rest.iter().cloned());
                return Ok(
                    match sh.spawn_external(&argv, &[], crate::shell::Mode::Wait) {
                        crate::shell::Launch::Done(s) => s,
                        crate::shell::Launch::Pid(p) => sh.wait_pid(p),
                    },
                );
            }
            let sig = sig.unwrap_or(libc::SIGTERM);
            let mut st = 0;
            for t in rest {
                let r = if t.starts_with('%') {
                    sh.signal_job(t, sig)
                } else {
                    match t.parse::<i32>() {
                        Ok(pid) if unsafe { libc::kill(pid, sig) } == 0 => Ok(()),
                        Ok(_) => Err(format!("{t}: {}", sys::strerror(sys::errno()))),
                        Err(_) => Err(format!("{t}: not a process or job")),
                    }
                };
                if let Err(e) = r {
                    sys::err(&format!("kill: {e}"));
                    st = 1;
                }
            }
            Ok(st)
        }
        _ if UNSUPPORTED.contains(&name) => {
            sys::err(&format!("{name}: not supported by rush"));
            Ok(2)
        }
        _ => {
            sys::err(&format!("{name}: not a builtin"));
            Ok(2)
        }
    }
}

/// `kill -l` and `trap -l` of bash.
fn signal_table() -> String {
    let mut table = String::new();
    for n in (1..32).filter(|&n| signal::name(n) != n.to_string()) {
        table += &format!("{n:>2}) SIG{}", signal::name(n));
        table.push(if n % 4 == 0 { '\n' } else { '\t' });
    }
    table.push('\n');
    table
}

/// `kill -l` of bash and sh: a number gives the name, and a name gives the number.
fn kill_list(args: &[String], sh: bool, io: &mut Io) -> i32 {
    if args.is_empty() {
        io.text(&signal_table());
        return 0;
    }
    let mut st = 0;
    for spec in args {
        let found = match spec.parse::<i32>() {
            // the status of a command that a signal ended
            Ok(n) => Some(if n > 128 { n - 128 } else { n })
                .filter(|n| (0..32).contains(n))
                .map(signal::name),
            Err(_) => {
                let upper = spec.to_ascii_uppercase();
                let name = match upper.strip_prefix("SIG") {
                    Some(name) if !sh => name,
                    _ => &upper,
                };
                signal::number(name).map(|n| n.to_string())
            }
        };
        match found {
            Some(line) => io.text(&format!("{line}\n")),
            None => {
                io.flush();
                sys::err(&format!("kill: {spec}: invalid signal specification"));
                st = 1;
            }
        }
    }
    st
}

/// The signal of `kill` as bash reads it, and the other arguments. `None`: no signal is
/// named. `sh`: a name cannot have `SIG`.
fn kill_signal(args: &[String], sh: bool) -> Result<(Option<i32>, &[String]), String> {
    let (spec, rest) = match args {
        [option, rest @ ..] if option == "-s" || option == "-n" => match rest {
            [spec, rest @ ..] => (spec.as_str(), rest),
            [] => return Err(format!("{option}: option requires an argument")),
        },
        [first, rest @ ..] if first != "-l" && first != "--" => match first.strip_prefix('-') {
            Some(spec) => (spec, rest),
            None => return Ok((None, args)),
        },
        _ => return Ok((None, args)),
    };
    let upper = spec.to_ascii_uppercase();
    let name = match upper.strip_prefix("SIG") {
        Some(name) if !sh => name,
        _ => &upper,
    };
    let found = match upper.as_str() {
        "EXIT" => Some(0),
        _ => signal::digits(spec).or_else(|| signal::number(name)),
    };
    match found {
        Some(n) => Ok((Some(n), rest)),
        None => Err(format!("{spec}: invalid signal specification")),
    }
}

/// The signal of `kill` as zsh reads it, and the other arguments. The number can be one that
/// does not exist: the system tells that for each process.
fn zsh_kill_signal(args: &[String]) -> Result<(i32, &[String]), String> {
    let number = |digits: &str| {
        let plain = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| digits.parse().unwrap_or(i32::MAX))
    };
    let (name, rest) = match args {
        [option, rest @ ..] if option == "-s" || option == "-n" => {
            let Some((value, rest)) = rest.split_first() else {
                return Err(format!("{option}: argument expected"));
            };
            if option == "-n" {
                let text = value.trim_start();
                let sent = match text.strip_prefix('-') {
                    // no signal has a number below 0
                    Some(digits) => number(digits).map(|n| -n),
                    None if text.is_empty() => Some(0),
                    None => number(text.strip_prefix('+').unwrap_or(text)),
                };
                return match sent {
                    Some(n) => Ok((n, rest)),
                    None => Err(format!("invalid signal number: {value}")),
                };
            }
            (value.as_str(), rest)
        }
        [first, rest @ ..] if first != "--" => match first.strip_prefix('-') {
            Some(digits) if digits.starts_with(|c: char| c.is_ascii_digit()) => {
                return match number(digits) {
                    Some(n) => Ok((n, rest)),
                    None => Err(format!("invalid signal number: {first}")),
                };
            }
            Some(name) => (name, rest),
            None => return Ok((libc::SIGTERM, args)),
        },
        _ => return Ok((libc::SIGTERM, args)),
    };
    if name.is_empty() {
        return Err("-: signal name expected".into());
    }
    let upper = name.to_ascii_uppercase();
    let name = upper.strip_prefix("SIG").unwrap_or(&upper);
    match name {
        "0" => Ok((0, rest)),
        _ => match signal::number(name) {
            Some(n) => Ok((n, rest)),
            None => Err(format!("unknown signal: SIG{name}")),
        },
    }
}

/// `kill` as the builtin of zsh, with no job: Check gives `%n` to zsh.
fn zsh_kill(sh: &mut Shell, args: &[String]) -> i32 {
    let say = |m: String| zsh::err(Some("kill"), &m, &format!("kill: {m}"));
    let (sig, mut rest) = match zsh_kill_signal(args) {
        Ok(found) => found,
        Err(e) => {
            let unknown = e.starts_with("unknown signal");
            say(e);
            if unknown {
                say("type kill -l for a list of signals".into());
            }
            return 1;
        }
    };
    if rest.first().is_some_and(|a| a == "--" || a == "-") {
        rest = &rest[1..];
    }
    if rest.is_empty() {
        say("not enough arguments".into());
        return 1;
    }
    let mut failed = 0;
    for t in rest {
        let digits = t.strip_prefix('-').unwrap_or(t);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            say(format!("illegal pid: {t}"));
            failed += 1;
            continue;
        }
        let error = match t.parse::<i32>() {
            Ok(pid) if unsafe { libc::kill(pid, sig) } == 0 => {
                if pid == std::process::id() as i32 {
                    sh.sent_to_itself(sig);
                }
                continue;
            }
            Ok(_) => sys::errno(),
            // no process has a number that is so large
            Err(_) => libc::ESRCH,
        };
        say(format!("kill {t} failed: {}", zsh::errno_text(error)));
        failed += 1;
    }
    failed
}

// ---------- echo and printf ----------

/// Decode backslash escapes. Returns false if `\c` asked to stop the output.
fn unescape(b: &[u8], out: &mut Vec<u8>, echo_style: bool) -> bool {
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        let c = b[i];
        i += 1;
        match c {
            b'a' => out.push(7),
            b'b' => out.push(8),
            b'e' | b'E' => out.push(27),
            b'f' => out.push(12),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'v' => out.push(11),
            b'\\' => out.push(b'\\'),
            b'c' if echo_style => return false,
            b'x' => {
                let start = i;
                let mut v = 0u32;
                while i < b.len() && i < start + 2 && b[i].is_ascii_hexdigit() {
                    v = v * 16 + (b[i] as char).to_digit(16).unwrap();
                    i += 1;
                }
                if i == start {
                    out.extend_from_slice(b"\\x");
                } else {
                    out.push(v as u8);
                }
            }
            // `echo` reads an octal number only after `\0`
            b'1'..=b'7' if echo_style => {
                out.push(b'\\');
                out.push(c);
            }
            b'0'..=b'7' => {
                let mut v = 0u32;
                let mut n = 0;
                let max = if c == b'0' && echo_style { 3 } else { 2 };
                if c != b'0' || !echo_style {
                    v = (c - b'0') as u32;
                }
                while i < b.len() && n < max && (b'0'..=b'7').contains(&b[i]) {
                    v = v * 8 + (b[i] - b'0') as u32;
                    i += 1;
                    n += 1;
                }
                out.push(v as u8);
            }
            b'u' | b'U' => {
                let max = if c == b'u' { 4 } else { 8 };
                let start = i;
                let mut v = 0u32;
                while i < b.len() && i < start + max && b[i].is_ascii_hexdigit() {
                    v = v.wrapping_mul(16) + (b[i] as char).to_digit(16).unwrap();
                    i += 1;
                }
                match char::from_u32(v) {
                    Some(ch) if i > start => {
                        let mut tmp = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
                    }
                    _ => {
                        out.push(b'\\');
                        out.push(c);
                    }
                }
            }
            _ => {
                out.push(b'\\');
                out.push(c);
            }
        }
    }
    true
}

/// Match macOS `/bin/sh` builtin `echo` (POSIX/XSI mode): no flag parsing (`-n`, `-e`, `-E`
/// are printed literally) and backslash escapes (`\a \b \c \f \n \r \t \v \\ \0NNN \xHH`).
fn echo_sh(args: &[String], io: &mut Io) -> R {
    let mut out = Vec::new();
    let mut newline = true;
    for (k, a) in args.iter().enumerate() {
        if k > 0 {
            out.push(b' ');
        }
        let b = raw::bytes(a);
        let mut i = 0;
        while i < b.len() {
            if b[i] != b'\\' || i + 1 >= b.len() {
                out.push(b[i]);
                i += 1;
                continue;
            }
            i += 1;
            let c = b[i];
            i += 1;
            match c {
                b'a' => out.push(7),
                b'b' => out.push(8),
                b'c' => {
                    newline = false;
                    break;
                }
                b'f' => out.push(12),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'v' => out.push(11),
                b'\\' => out.push(b'\\'),
                b'0' => {
                    let mut v = 0u32;
                    let mut n = 0;
                    while i < b.len() && n < 3 && (b'0'..=b'7').contains(&b[i]) {
                        v = v * 8 + (b[i] - b'0') as u32;
                        i += 1;
                        n += 1;
                    }
                    out.push(v as u8);
                }
                b'x' => {
                    let start = i;
                    let mut v = 0u32;
                    while i < b.len() && i < start + 2 && b[i].is_ascii_hexdigit() {
                        v = v * 16 + (b[i] as char).to_digit(16).unwrap();
                        i += 1;
                    }
                    if i == start {
                        out.extend_from_slice(b"\\x");
                    } else {
                        out.push(v as u8);
                    }
                }
                _ => {
                    out.push(b'\\');
                    out.push(c);
                }
            }
        }
        if !newline {
            break;
        }
    }
    io.write(&out);
    if newline {
        io.write(b"\n");
    }
    Ok(0)
}

fn echo(args: &[String], io: &mut Io, zsh: bool) -> R {
    let mut newline = true;
    // zsh's echo reads backslash escapes unless -E is given
    let mut escapes = zsh;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_bytes();
        if a.len() < 2 || a[0] != b'-' || !a[1..].iter().all(|c| matches!(c, b'n' | b'e' | b'E')) {
            break;
        }
        for c in &a[1..] {
            match c {
                b'n' => newline = false,
                b'e' => escapes = true,
                _ => escapes = false,
            }
        }
        i += 1;
    }
    // for zsh a lone `-` ends the options
    if zsh && args.get(i).is_some_and(|a| a == "-") {
        i += 1;
    }
    let rest = &args[i..];
    if !escapes {
        for (k, a) in rest.iter().enumerate() {
            if k > 0 {
                io.write(b" ");
            }
            io.text(a);
        }
    } else {
        let mut out = Vec::new();
        for (k, a) in rest.iter().enumerate() {
            if k > 0 {
                out.push(b' ');
            }
            if !unescape(&raw::bytes(a), &mut out, true) {
                newline = false;
                break;
            }
        }
        io.write(&out);
    }
    if newline {
        io.write(b"\n");
    }
    Ok(0)
}

fn c_format(spec: &str, conv: u8, arg: &str, st: &mut i32) -> Vec<u8> {
    let mut buf = vec![0u8; 512];
    let is_float = matches!(conv, b'e' | b'E' | b'f' | b'F' | b'g' | b'G');
    let fmt = if is_float {
        format!("{spec}{}", conv as char)
    } else {
        format!("{spec}ll{}", conv as char)
    };
    let cfmt = sys::cstr(&fmt);
    let n = unsafe {
        if is_float {
            let v: f64 = if arg.is_empty() {
                0.0
            } else {
                match arg.trim().parse::<f64>() {
                    Ok(v) => v,
                    Err(_) => match parse_int(arg.trim()) {
                        Some(v) => v as f64,
                        None => {
                            sys::err(&format!("printf: {arg}: invalid number"));
                            *st = 1;
                            0.0
                        }
                    },
                }
            };
            libc::snprintf(
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                cfmt.as_ptr(),
                v,
            )
        } else {
            let v: i64 = if arg.is_empty() {
                0
            } else if let Some(rest) = arg.strip_prefix('\'').or_else(|| arg.strip_prefix('"')) {
                rest.chars()
                    .next()
                    .map(|c| raw::byte(c).map_or(c as i64, i64::from))
                    .unwrap_or(0)
            } else {
                match parse_int(arg.trim()) {
                    Some(v) => v,
                    None => match arg.trim().parse::<u64>() {
                        Ok(v) => v as i64,
                        Err(_) => {
                            sys::err(&format!("printf: {arg}: invalid number"));
                            *st = 1;
                            // use the leading digits, as other shells do
                            let t = arg.trim();
                            let end = t
                                .char_indices()
                                .find(|(i, c)| {
                                    !(c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+')))
                                })
                                .map(|(i, _)| i)
                                .unwrap_or(t.len());
                            t[..end].parse::<i64>().unwrap_or(0)
                        }
                    },
                }
            };
            libc::snprintf(
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                cfmt.as_ptr(),
                v as libc::c_longlong,
            )
        }
    };
    if n < 0 {
        return Vec::new();
    }
    buf.truncate((n as usize).min(511));
    buf
}

fn pad(s: &[u8], chars: usize, width: usize, left: bool, out: &mut Vec<u8>) {
    let fill = width.saturating_sub(chars);
    if !left {
        out.resize(out.len() + fill, b' ');
    }
    out.extend_from_slice(s);
    if left {
        out.resize(out.len() + fill, b' ');
    }
}

fn printf(args: &[String], io: &mut Io) -> R {
    let mut args = args;
    if args.first().map(|s| s.as_str()) == Some("--") {
        args = &args[1..];
    }
    let fmt = match args.first() {
        Some(f) => raw::bytes(f),
        None => {
            sys::err("printf: usage: printf format [arguments]");
            return Ok(2);
        }
    };
    let mut rest = &args[1..];
    let mut out: Vec<u8> = Vec::with_capacity(64);
    let mut st = 0;
    loop {
        let before = rest.len();
        let next = |rest: &mut &[String]| -> String {
            match rest.split_first() {
                Some((a, r)) => {
                    *rest = r;
                    a.clone()
                }
                None => String::new(),
            }
        };
        let mut i = 0;
        while i < fmt.len() {
            let c = fmt[i];
            if c == b'\\' {
                let start = i;
                i += 1;
                if i < fmt.len() {
                    // take one escape sequence
                    let mut end = i + 1;
                    match fmt[i] {
                        b'0'..=b'7' => {
                            while end < fmt.len()
                                && end < i + 3
                                && (b'0'..=b'7').contains(&fmt[end])
                            {
                                end += 1;
                            }
                        }
                        b'x' => {
                            while end < fmt.len() && end < i + 3 && fmt[end].is_ascii_hexdigit() {
                                end += 1;
                            }
                        }
                        b'u' => {
                            while end < fmt.len() && end < i + 5 && fmt[end].is_ascii_hexdigit() {
                                end += 1;
                            }
                        }
                        b'U' => {
                            while end < fmt.len() && end < i + 9 && fmt[end].is_ascii_hexdigit() {
                                end += 1;
                            }
                        }
                        _ => {}
                    }
                    unescape(&fmt[start..end], &mut out, false);
                    i = end;
                } else {
                    out.push(b'\\');
                }
                continue;
            }
            if c != b'%' {
                out.push(c);
                i += 1;
                continue;
            }
            i += 1;
            if i >= fmt.len() {
                out.push(b'%');
                break;
            }
            if fmt[i] == b'%' {
                out.push(b'%');
                i += 1;
                continue;
            }
            let mut spec = String::from("%");
            let mut left = false;
            while i < fmt.len() && matches!(fmt[i], b'-' | b'+' | b' ' | b'0' | b'#') {
                if fmt[i] == b'-' {
                    left = true;
                }
                spec.push(fmt[i] as char);
                i += 1;
            }
            let mut width = 0usize;
            if i < fmt.len() && fmt[i] == b'*' {
                let w = parse_int(next(&mut rest).trim()).unwrap_or(0);
                if w < 0 {
                    left = true;
                    spec.push('-');
                }
                width = w.unsigned_abs() as usize;
                spec.push_str(&width.to_string());
                i += 1;
            } else {
                while i < fmt.len() && fmt[i].is_ascii_digit() {
                    width = width * 10 + (fmt[i] - b'0') as usize;
                    spec.push(fmt[i] as char);
                    i += 1;
                }
            }
            let mut prec: Option<usize> = None;
            if i < fmt.len() && fmt[i] == b'.' {
                i += 1;
                let mut p = 0usize;
                if i < fmt.len() && fmt[i] == b'*' {
                    p = parse_int(next(&mut rest).trim()).unwrap_or(0).max(0) as usize;
                    i += 1;
                } else {
                    while i < fmt.len() && fmt[i].is_ascii_digit() {
                        p = p * 10 + (fmt[i] - b'0') as usize;
                        i += 1;
                    }
                }
                prec = Some(p);
                spec.push('.');
                spec.push_str(&p.to_string());
            }
            if i >= fmt.len() {
                sys::err("printf: missing format character");
                st = 1;
                break;
            }
            let conv = fmt[i];
            i += 1;
            match conv {
                b's' | b'b' | b'q' => {
                    let a = next(&mut rest);
                    let mut bytes: Vec<u8> = Vec::new();
                    let mut stop = false;
                    match conv {
                        b'b' => stop = !unescape(&raw::bytes(&a), &mut bytes, true),
                        b'q' => bytes = raw::bytes(&quote(&a)).into_owned(),
                        _ => bytes = raw::bytes(&a).into_owned(),
                    }
                    if let Some(p) = prec {
                        // the precision counts characters
                        let s = raw::text(&bytes);
                        if s.chars().count() > p {
                            let cut: String = s.chars().take(p).collect();
                            bytes = raw::bytes(&cut).into_owned();
                        }
                    }
                    let chars = raw::text(&bytes).chars().count();
                    pad(&bytes, chars, width, left, &mut out);
                    if stop {
                        io.write(&out);
                        return Ok(st);
                    }
                }
                b'c' => {
                    let a = next(&mut rest);
                    let s: String = a.chars().take(1).collect();
                    pad(&raw::bytes(&s), s.chars().count(), width, left, &mut out);
                }
                b'd' | b'i' | b'u' | b'o' | b'x' | b'X' | b'e' | b'E' | b'f' | b'F' | b'g'
                | b'G' => {
                    let a = next(&mut rest);
                    let conv = if conv == b'i' { b'd' } else { conv };
                    out.extend_from_slice(&c_format(&spec, conv, &a, &mut st));
                }
                _ => {
                    sys::err(&format!(
                        "printf: `{}': invalid format character",
                        conv as char
                    ));
                    io.write(&out);
                    return Ok(1);
                }
            }
        }
        if rest.is_empty() || rest.len() == before {
            break;
        }
    }
    io.write(&out);
    Ok(st)
}

// ---------- test ----------

fn file_test(op: u8, path: &str) -> bool {
    if op == b'L' || op == b'h' {
        return std::fs::symlink_metadata(raw::os(path))
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
    }
    if matches!(op, b'r' | b'w' | b'x') {
        let mode = match op {
            b'r' => libc::R_OK,
            b'w' => libc::W_OK,
            _ => libc::X_OK,
        };
        let c = sys::cstr(path);
        return unsafe { libc::access(c.as_ptr(), mode) == 0 };
    }
    let m = match std::fs::metadata(raw::os(path)) {
        Ok(m) => m,
        Err(_) => return false,
    };
    let ft = m.file_type();
    match op {
        b'e' => true,
        b'f' => ft.is_file(),
        b'd' => ft.is_dir(),
        b's' => m.len() > 0,
        b'p' => ft.is_fifo(),
        b'S' => ft.is_socket(),
        b'b' => ft.is_block_device(),
        b'c' => ft.is_char_device(),
        b'u' => m.permissions().mode() & 0o4000 != 0,
        b'g' => m.permissions().mode() & 0o2000 != 0,
        b'k' => m.permissions().mode() & 0o1000 != 0,
        b'O' => m.uid() == unsafe { libc::geteuid() },
        b'G' => m.gid() == unsafe { libc::getegid() },
        _ => false,
    }
}

pub(crate) fn is_unary(op: &str) -> bool {
    let b = op.as_bytes();
    b.len() == 2 && b[0] == b'-' && b"bcdefghkLnOGprsStuwxz".contains(&b[1])
}

pub(crate) fn unary(op: &str, arg: &str) -> bool {
    match op.as_bytes()[1] {
        b'n' => !arg.is_empty(),
        b'z' => arg.is_empty(),
        b't' => arg.parse::<i32>().map(sys::isatty).unwrap_or(false),
        c => file_test(c, arg),
    }
}

fn is_binary(op: &str) -> bool {
    matches!(
        op,
        "=" | "=="
            | "!="
            | "<"
            | ">"
            | "-eq"
            | "-ne"
            | "-lt"
            | "-le"
            | "-gt"
            | "-ge"
            | "-nt"
            | "-ot"
            | "-ef"
    )
}

pub(crate) fn binary(a: &str, op: &str, b: &str) -> Result<bool, String> {
    let num = |s: &str| -> Result<i64, String> {
        s.trim()
            .parse::<i64>()
            .map_err(|_| format!("{s}: integer expression expected"))
    };
    Ok(match op {
        "=" | "==" => a == b,
        "!=" => a != b,
        "<" => a < b,
        ">" => a > b,
        "-eq" => num(a)? == num(b)?,
        "-ne" => num(a)? != num(b)?,
        "-lt" => num(a)? < num(b)?,
        "-le" => num(a)? <= num(b)?,
        "-gt" => num(a)? > num(b)?,
        "-ge" => num(a)? >= num(b)?,
        "-nt" | "-ot" => {
            let ma = std::fs::metadata(raw::os(a))
                .and_then(|m| m.modified())
                .ok();
            let mb = std::fs::metadata(raw::os(b))
                .and_then(|m| m.modified())
                .ok();
            match (ma, mb) {
                (Some(x), Some(y)) => {
                    if op == "-nt" {
                        x > y
                    } else {
                        x < y
                    }
                }
                (Some(_), None) => op == "-nt",
                (None, Some(_)) => op == "-ot",
                _ => false,
            }
        }
        "-ef" => match (std::fs::metadata(raw::os(a)), std::fs::metadata(raw::os(b))) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        },
        _ => return Err(format!("{op}: unknown operator")),
    })
}

struct TestP<'a> {
    a: &'a [String],
    i: usize,
}

impl<'a> TestP<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.a.get(self.i).map(|s| s.as_str())
    }

    fn or(&mut self) -> Result<bool, String> {
        let mut v = self.and()?;
        while self.peek() == Some("-o") {
            self.i += 1;
            let r = self.and()?;
            v = v || r;
        }
        Ok(v)
    }

    fn and(&mut self) -> Result<bool, String> {
        let mut v = self.not()?;
        while self.peek() == Some("-a") {
            self.i += 1;
            let r = self.not()?;
            v = v && r;
        }
        Ok(v)
    }

    fn not(&mut self) -> Result<bool, String> {
        if self.peek() == Some("!") && self.i + 1 < self.a.len() {
            self.i += 1;
            return Ok(!self.not()?);
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<bool, String> {
        let t = self.peek().ok_or("argument expected")?;
        let left = self.a.len() - self.i;
        if left >= 3 && is_binary(&self.a[self.i + 1]) {
            let r = binary(t, &self.a[self.i + 1], &self.a[self.i + 2])?;
            self.i += 3;
            return Ok(r);
        }
        if t == "(" && left >= 3 {
            self.i += 1;
            let v = self.or()?;
            if self.peek() != Some(")") {
                return Err("`)' expected".into());
            }
            self.i += 1;
            return Ok(v);
        }
        if left >= 2 && is_unary(t) {
            let r = unary(t, &self.a[self.i + 1]);
            self.i += 2;
            return Ok(r);
        }
        self.i += 1;
        Ok(!t.is_empty())
    }
}

fn test_eval(a: &[String]) -> Result<bool, String> {
    match a.len() {
        0 => Ok(false),
        1 => Ok(!a[0].is_empty()),
        2 => {
            if a[0] == "!" {
                Ok(a[1].is_empty())
            } else if is_unary(&a[0]) {
                Ok(unary(&a[0], &a[1]))
            } else {
                Err(format!("{}: unary operator expected", a[0]))
            }
        }
        3 if is_binary(&a[1]) => binary(&a[0], &a[1], &a[2]),
        3 if a[0] == "!" => Ok(!test_eval(&a[1..])?),
        4 if a[0] == "!" => Ok(!test_eval(&a[1..])?),
        _ => {
            let mut p = TestP { a, i: 0 };
            let v = p.or()?;
            if p.i < a.len() {
                return Err("too many arguments".into());
            }
            Ok(v)
        }
    }
}

pub fn test(args: &[String]) -> i32 {
    match test_eval(args) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(m) => {
            sys::err(&format!("test: {m}"));
            2
        }
    }
}

// ---------- directories ----------

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(c),
        }
    }
    let mut s = String::with_capacity(path.len());
    for p in parts {
        s.push('/');
        s.push_str(p);
    }
    if s.is_empty() {
        s.push('/');
    }
    s
}

fn current_pwd(sh: &Shell) -> String {
    let p = sh.var_str("PWD");
    if !p.is_empty() {
        return p.to_string();
    }
    std::env::current_dir()
        .map(raw::os_string)
        .unwrap_or_default()
}

fn shorten_home(dir: &str, home: &str) -> String {
    if !home.is_empty() && dir == home {
        "~".to_string()
    } else if !home.is_empty()
        && dir.starts_with(home)
        && dir.as_bytes().get(home.len()) == Some(&b'/')
    {
        format!("~{}", &dir[home.len()..])
    } else {
        dir.to_string()
    }
}

fn chdir_to(
    sh: &mut Shell,
    target: &str,
    physical: bool,
    cmd: &str,
) -> Result<Result<String, i32>, Flow> {
    let old = sh.var_str("PWD").to_string();
    let logical = if target.starts_with('/') {
        normalize(target)
    } else {
        normalize(&format!("{old}/{target}"))
    };
    let try_dir = |p: &str| -> bool {
        let c = sys::cstr(p);
        unsafe { libc::chdir(c.as_ptr()) == 0 }
    };
    let mut new = logical.clone();
    if physical || !try_dir(&logical) {
        if !try_dir(target) {
            let e = sys::errno();
            if cmd == "cd" {
                zsh::err(
                    Some("cd"),
                    &format!("{}: {target}", zsh::errno_text(e)),
                    &format!("cd: {target}: {}", sys::strerror(e)),
                );
            } else {
                sys::err(&format!("{cmd}: {target}: {}", sys::strerror(e)));
            }
            return Ok(Err(1));
        }
        new = std::env::current_dir()
            .map(raw::os_string)
            .unwrap_or(logical);
    }
    sh.set_var("OLDPWD", old)?;
    sh.set_var("PWD", new.clone())?;
    Ok(Ok(new))
}

fn cd(sh: &mut Shell, args: &[String], io: &mut Io) -> R {
    let mut physical = false;
    let mut args = args;
    while let Some(a) = args.first() {
        match a.as_str() {
            "-P" => physical = true,
            "-L" => physical = false,
            "--" => {
                args = &args[1..];
                break;
            }
            _ => break,
        }
        args = &args[1..];
    }
    let mut print = false;
    // two words or more, such as a pattern with several files: zsh puts the second word
    // in place of the first in the name of the folder
    let replaced;
    if sh.opts.zsh && args.len() > 1 {
        let message = if args.len() > 2 {
            "too many arguments".to_string()
        } else if sh.var_str("PWD").contains(&args[0]) {
            replaced = [sh.var_str("PWD").replacen(&args[0], &args[1], 1)];
            args = &replaced;
            String::new()
        } else {
            format!("string not in pwd: {}", args[0])
        };
        if !message.is_empty() {
            zsh::say(Some("cd"), &message);
            return Ok(1);
        }
    }
    let target = match args.first().map(|s| s.as_str()) {
        None => match sh.get_var("HOME") {
            Some(h) if !h.is_empty() => h,
            _ => return fail("cd", "HOME not set"),
        },
        Some("-") => match sh.get_var("OLDPWD") {
            Some(o) => {
                // a zsh with no terminal does not name the folder
                print = !sh.opts.zsh;
                o
            }
            None => return fail("cd", "OLDPWD not set"),
        },
        Some(d) => d.to_string(),
    };
    match chdir_to(sh, &target, physical, "cd")? {
        Ok(new) => {
            if print {
                io.text(&new);
                io.text("\n");
            }
            Ok(0)
        }
        Err(st) => Ok(st),
    }
}

fn print_dir_stack(sh: &Shell, io: &mut Io, long: bool, per_line: bool, numbered: bool) {
    let home = sh.var_str("HOME");
    let pwd = current_pwd(sh);
    let mut all = Vec::with_capacity(1 + sh.dir_stack.len());
    all.push(pwd.as_str());
    for d in &sh.dir_stack {
        all.push(d.as_str());
    }
    for (i, d) in all.iter().enumerate() {
        let shown = if long {
            (*d).to_string()
        } else {
            shorten_home(d, home)
        };
        if numbered {
            io.text(&format!(" {i}  {shown}\n"));
        } else if per_line {
            io.text(&shown);
            io.text("\n");
        } else {
            if i > 0 {
                io.text(" ");
            }
            io.text(&shown);
        }
    }
    if !per_line && !numbered {
        io.text("\n");
    }
}

fn parse_stack_index(arg: &str, len: usize) -> Option<Result<usize, ()>> {
    if let Some(rest) = arg.strip_prefix('+') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Some(match rest.parse::<usize>() {
                Ok(n) if n < len => Ok(n),
                _ => Err(()),
            });
        }
    } else if let Some(rest) = arg.strip_prefix('-') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Some(match rest.parse::<usize>() {
                Ok(n) if n < len => Ok(len - 1 - n),
                _ => Err(()),
            });
        }
    }
    None
}

fn pushd(sh: &mut Shell, args: &[String], io: &mut Io) -> R {
    let (dashdash, rest) = if args.first().map(|s| s.as_str()) == Some("--") {
        (true, &args[1..])
    } else {
        (false, args)
    };
    if rest.len() > 1 {
        return fail("pushd", "too many arguments");
    }
    if rest.is_empty() {
        if sh.dir_stack.is_empty() {
            return fail("pushd", "no other directory");
        }
        let old = current_pwd(sh);
        let target = sh.dir_stack[0].clone();
        return match chdir_to(sh, &target, false, "pushd")? {
            Ok(_) => {
                sh.dir_stack[0] = old;
                print_dir_stack(sh, io, false, false, false);
                Ok(0)
            }
            Err(st) => Ok(st),
        };
    }
    let arg = &rest[0];
    let len = 1 + sh.dir_stack.len();
    if !dashdash {
        if let Some(idx_res) = parse_stack_index(arg, len) {
            let idx = match idx_res {
                Ok(i) => i,
                Err(()) => {
                    return fail(
                        "pushd",
                        &format!("{arg}: directory stack index out of range"),
                    )
                }
            };
            let mut stack = Vec::with_capacity(len);
            stack.push(current_pwd(sh));
            stack.extend(sh.dir_stack.iter().cloned());
            stack.rotate_left(idx);
            let target = stack[0].clone();
            return match chdir_to(sh, &target, false, "pushd")? {
                Ok(_) => {
                    sh.dir_stack = stack.into_iter().skip(1).collect();
                    print_dir_stack(sh, io, false, false, false);
                    Ok(0)
                }
                Err(st) => Ok(st),
            };
        }
    }
    let old = current_pwd(sh);
    match chdir_to(sh, arg, false, "pushd")? {
        Ok(_) => {
            sh.dir_stack.insert(0, old);
            print_dir_stack(sh, io, false, false, false);
            Ok(0)
        }
        Err(st) => Ok(st),
    }
}

fn popd(sh: &mut Shell, args: &[String], io: &mut Io) -> R {
    if args.len() > 1 {
        return fail("popd", "too many arguments");
    }
    let len = 1 + sh.dir_stack.len();
    let idx = if let Some(arg) = args.first() {
        match parse_stack_index(arg, len) {
            Some(Ok(i)) => i,
            Some(Err(())) => {
                return fail(
                    "popd",
                    &format!("{arg}: directory stack index out of range"),
                )
            }
            None => return fail("popd", &format!("{arg}: invalid number")),
        }
    } else {
        0
    };
    if idx == 0 {
        if sh.dir_stack.is_empty() {
            return fail("popd", "directory stack empty");
        }
        let target = sh.dir_stack[0].clone();
        return match chdir_to(sh, &target, false, "popd")? {
            Ok(_) => {
                sh.dir_stack.remove(0);
                print_dir_stack(sh, io, false, false, false);
                Ok(0)
            }
            Err(st) => Ok(st),
        };
    }
    sh.dir_stack.remove(idx - 1);
    print_dir_stack(sh, io, false, false, false);
    Ok(0)
}

fn dirs(sh: &mut Shell, args: &[String], io: &mut Io) -> R {
    let mut clear = false;
    let mut long = false;
    let mut per_line = false;
    let mut numbered = false;
    for a in args {
        if a == "--" {
            break;
        }
        if !a.starts_with('-') || a.len() < 2 {
            return fail("dirs", &format!("{a}: invalid option"));
        }
        for c in a[1..].chars() {
            match c {
                'c' => clear = true,
                'l' => long = true,
                'p' => per_line = true,
                'v' => numbered = true,
                _ => return fail("dirs", &format!("-{c}: invalid option")),
            }
        }
    }
    if clear {
        sh.dir_stack.clear();
        return Ok(0);
    }
    print_dir_stack(sh, io, long, per_line, numbered);
    Ok(0)
}

// ---------- history ----------

fn history_file_path(sh: &Shell) -> Option<String> {
    match sh.get_var("RUSH_HISTFILE") {
        Some(p) if !p.is_empty() => Some(p),
        Some(_) => None,
        None => sh
            .get_var("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| format!("{h}/.rush_history")),
    }
}

fn load_history_entries(sh: &Shell) -> Vec<String> {
    if let Some(p) = history_file_path(sh) {
        if let Ok(bytes) = std::fs::read(raw::os(&p)) {
            let text = raw::string(bytes);
            return text
                .lines()
                .filter(|l| !l.is_empty())
                .map(|s| s.to_string())
                .collect();
        }
    }
    sh.history_entries.clone()
}

fn history_cmd(sh: &mut Shell, args: &[String], io: &mut Io) -> R {
    if args.len() > 1 {
        return fail("history", "too many arguments");
    }
    if let Some(arg) = args.first() {
        if arg == "-c" {
            sh.history_entries.clear();
            if let Some(p) = history_file_path(sh) {
                crate::cmd_history::clear(&p);
            }
            return Ok(0);
        }
        if arg.starts_with('-') {
            return fail("history", &format!("{arg}: invalid option"));
        }
        let n: usize = match arg.parse() {
            Ok(n) => n,
            Err(_) => return fail("history", &format!("{arg}: numeric argument required")),
        };
        let entries = load_history_entries(sh);
        if n == 0 {
            return Ok(0);
        }
        let start = entries.len().saturating_sub(n);
        for (i, line) in entries[start..].iter().enumerate() {
            io.text(&format!("{:>5}  {line}\n", start + i + 1));
        }
        return Ok(0);
    }
    let entries = load_history_entries(sh);
    for (i, line) in entries.iter().enumerate() {
        io.text(&format!("{:>5}  {line}\n", i + 1));
    }
    Ok(0)
}

// ---------- variables ----------

fn export(sh: &mut Shell, name: &str, args: &[String], io: &mut Io) -> R {
    let ro = name == "readonly";
    let names: Vec<&String> = args
        .iter()
        .filter(|a| a.as_str() != "-p" && a.as_str() != "--")
        .collect();
    if names.is_empty() {
        let mut list: Vec<(&String, &Var)> = sh
            .vars
            .iter()
            .filter(|(_, v)| if ro { v.readonly } else { v.exported })
            .collect();
        list.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in list {
            io.text(&format!("{name} {k}={}\n", quote(&v.val)));
        }
        return Ok(0);
    }
    let mut st = 0;
    for a in names {
        let (n, v) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (a.as_str(), None),
        };
        if !parser::is_name(n) {
            sys::err(&format!("{name}: `{a}': not a valid identifier"));
            st = 1;
            continue;
        }
        if let Some(v) = v {
            sh.set_var(n, v.to_string())?;
        }
        if ro {
            match sh.vars.get_mut(n) {
                Some(var) => var.readonly = true,
                None => {
                    sh.vars.insert(
                        n.to_string(),
                        Var {
                            val: String::new(),
                            exported: false,
                            readonly: true,
                        },
                    );
                }
            }
        } else {
            sh.export_var(n);
        }
    }
    Ok(st)
}

fn set_option(sh: &mut Shell, name: &str, on: bool) -> bool {
    match name {
        "errexit" => sh.opts.errexit = on,
        "nounset" => sh.opts.nounset = on,
        "xtrace" => sh.opts.xtrace = on,
        "noglob" => sh.opts.noglob = on,
        "pipefail" => sh.opts.pipefail = on,
        _ => return false,
    }
    true
}

pub fn set_flag(sh: &mut Shell, c: char, on: bool) -> bool {
    match c {
        'e' => sh.opts.errexit = on,
        'u' => sh.opts.nounset = on,
        'x' => sh.opts.xtrace = on,
        'f' => sh.opts.noglob = on,
        _ => return false,
    }
    true
}

pub fn set_named(sh: &mut Shell, name: &str, on: bool) -> bool {
    set_option(sh, name, on)
}

fn set(sh: &mut Shell, args: &[String], io: &mut Io) -> R {
    if args.is_empty() {
        let mut list: Vec<(&String, &Var)> = sh.vars.iter().collect();
        list.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in list {
            io.text(&format!("{k}={}\n", quote(&v.val)));
        }
        return Ok(0);
    }
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            sh.positional = args[i + 1..].to_vec();
            return Ok(0);
        }
        if a == "-" {
            sh.opts.xtrace = false;
            if i + 1 < args.len() {
                sh.positional = args[i + 1..].to_vec();
            }
            return Ok(0);
        }
        let on = a.starts_with('-');
        if !(on || a.starts_with('+')) || a.len() < 2 {
            sh.positional = args[i..].to_vec();
            return Ok(0);
        }
        if &a[1..] == "o" {
            match args.get(i + 1) {
                Some(n) => {
                    if !set_option(sh, n, on) {
                        sys::err(&format!("set: {n}: option not supported"));
                        return Ok(2);
                    }
                    i += 2;
                }
                None => {
                    for (n, v) in [
                        ("errexit", sh.opts.errexit),
                        ("noglob", sh.opts.noglob),
                        ("nounset", sh.opts.nounset),
                        ("pipefail", sh.opts.pipefail),
                        ("xtrace", sh.opts.xtrace),
                    ] {
                        io.text(&format!("{n:<15}\t{}\n", if v { "on" } else { "off" }));
                    }
                    i += 1;
                }
            }
            continue;
        }
        // `-euo pipefail`: the `o` takes the next argument
        let mut flags = &a[1..];
        if let (Some(rest), Some(n)) = (flags.strip_suffix('o'), args.get(i + 1)) {
            if !set_option(sh, n, on) {
                sys::err(&format!("set: {n}: option not supported"));
                return Ok(2);
            }
            flags = rest;
            i += 1;
        }
        for c in flags.chars() {
            if !set_flag(sh, c, on) {
                sys::err(&format!("set: -{c}: option not supported"));
                return Ok(2);
            }
        }
        i += 1;
    }
    Ok(0)
}

fn source(sh: &mut Shell, name: &str, args: &[String], io: &mut Io) -> R {
    io.flush();
    let file = match args.first() {
        Some(f) => f,
        None => {
            sys::err(&format!("{name}: filename argument required"));
            return Ok(2);
        }
    };
    let mut path = file.clone();
    let search_cwd_first = !(sh.opts.zsh && name == ".");
    if !file.contains('/')
        && (!search_cwd_first
            || std::fs::metadata(raw::os(file))
                .map(|m| !m.is_file())
                .unwrap_or(true))
    {
        for dir in sh.var_str("PATH").split(':') {
            let p = format!("{dir}/{file}");
            if std::fs::metadata(raw::os(&p))
                .map(|m| m.is_file())
                .unwrap_or(false)
            {
                path = p;
                break;
            }
        }
    }
    let src = match std::fs::read(raw::os(&path)) {
        Ok(b) => raw::string(b),
        Err(e) => {
            sys::err(&format!(
                "{name}: {file}: {}",
                sys::strerror(e.raw_os_error().unwrap_or(0))
            ));
            return Ok(1);
        }
    };
    let prog = match if sh.opts.zsh {
        parser::parse_zsh(&src)
    } else {
        parser::parse(&src)
    } {
        Ok(p) => p,
        Err(e) => {
            sys::err(&format!("{file}: {}", e.msg));
            return Ok(2);
        }
    };
    let saved = if args.len() > 1 {
        Some(std::mem::replace(&mut sh.positional, args[1..].to_vec()))
    } else {
        None
    };
    sh.sourcing += 1;
    let r = match sh.run_program(&prog) {
        Err(Flow::Return(n)) => Ok(n),
        o => o,
    };
    sh.sourcing -= 1;
    if let Some(p) = saved {
        sh.positional = p;
    }
    r
}

/// Describe how a command name resolves. Returns false if it is not found.
fn describe(sh: &mut Shell, name: &str, verbose: bool, io: &mut Io) -> bool {
    if let Some(v) = sh.aliases.get(name) {
        if verbose {
            io.text(&format!("{name} is an alias for {v}\n"));
        } else {
            io.text(&format!("alias {name}={}\n", quote(v)));
        }
        return true;
    }
    if sh.funcs.contains_key(name) {
        io.text(&if verbose {
            format!("{name} is a function\n")
        } else {
            format!("{name}\n")
        });
        return true;
    }
    if is_builtin(name) {
        io.text(&if verbose {
            format!("{name} is a shell builtin\n")
        } else {
            format!("{name}\n")
        });
        return true;
    }
    if name.contains('/') {
        let c = sys::cstr(name);
        if unsafe { libc::access(c.as_ptr(), libc::X_OK) } != 0 {
            return false;
        }
        io.text(&if verbose {
            format!("{name} is {name}\n")
        } else {
            format!("{name}\n")
        });
        return true;
    }
    match sh.resolve(name) {
        Some(p) => {
            io.text(&if verbose {
                format!("{name} is {p}\n")
            } else {
                format!("{p}\n")
            });
            true
        }
        None => false,
    }
}

fn command(sh: &mut Shell, args: &[String], io: &mut Io) -> R {
    let mut args = args;
    let mut mode = 0;
    while let Some(a) = args.first() {
        match a.as_str() {
            "-v" => mode = 1,
            "-V" => mode = 2,
            "-p" => {}
            "--" => {
                args = &args[1..];
                break;
            }
            _ => break,
        }
        args = &args[1..];
    }
    if args.is_empty() {
        return Ok(0);
    }
    if mode > 0 {
        let mut st = 0;
        for a in args {
            if !describe(sh, a, mode == 2, io) {
                if mode == 2 {
                    io.flush();
                    sys::err(&format!("command: {a}: not found"));
                }
                st = 1;
            }
        }
        return Ok(st);
    }
    sh.run_argv_nofunc(args, io)
}

// ---------- read ----------

fn read(sh: &mut Shell, args: &[String], io: &mut Io) -> R {
    io.flush();
    let mut raw = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-r" => raw = true,
            "-p" => {
                i += 1;
                if let Some(p) = args.get(i) {
                    if sys::isatty(0) {
                        sys::write_all(2, &raw::bytes(p));
                    }
                }
            }
            "--" => {
                i += 1;
                break;
            }
            a if a.starts_with('-') && a.len() > 1 => {
                sys::err(&format!("read: {a}: option not supported"));
                return Ok(2);
            }
            _ => break,
        }
        i += 1;
    }
    let vars = &args[i.min(args.len())..];
    for v in vars {
        if !parser::is_name(v) {
            return fail("read", &format!("`{v}': not a valid identifier"));
        }
    }
    let mut line: Vec<u8> = Vec::new();
    let mut eof = false;
    let mut one = [0u8; 1];
    // one byte at a time: the rest of the input belongs to the next command
    loop {
        let n = sys::read_fd(0, &mut one);
        if n <= 0 {
            eof = true;
            break;
        }
        let c = one[0];
        if c == b'\\' && !raw {
            let n = sys::read_fd(0, &mut one);
            if n <= 0 {
                eof = true;
                break;
            }
            if one[0] != b'\n' {
                // 0x01 marks an escaped character so that it is not split
                line.push(1);
                line.push(one[0]);
            }
            continue;
        }
        if c == b'\n' {
            break;
        }
        if c == 1 && !raw {
            line.push(1);
        }
        line.push(c);
    }
    let text = raw::string(line);
    let ifs = match sh.vars.get("IFS") {
        Some(v) => v.val.clone(),
        None => " \t\n".to_string(),
    };
    let clean = |s: &str| -> String {
        if raw {
            return s.to_string();
        }
        let mut o = String::with_capacity(s.len());
        let mut it = s.chars();
        while let Some(c) = it.next() {
            if c == '\u{1}' {
                if let Some(n) = it.next() {
                    o.push(n);
                }
            } else {
                o.push(c);
            }
        }
        o
    };
    if vars.is_empty() {
        let is_ws = |c: char| ifs.contains(c) && (c == ' ' || c == '\t' || c == '\n');
        let v = clean(text.trim_matches(is_ws));
        sh.set_var("REPLY", v)?;
        return Ok(eof as i32);
    }
    let chars: Vec<char> = text.chars().collect();
    let is_ifs =
        |k: usize| -> bool { ifs.contains(chars[k]) && (raw || k == 0 || chars[k - 1] != '\u{1}') };
    let is_ws = |k: usize| -> bool { is_ifs(k) && matches!(chars[k], ' ' | '\t' | '\n') };
    let n = chars.len();
    let mut pos = 0;
    while pos < n && is_ws(pos) {
        pos += 1;
    }
    for (vi, var) in vars.iter().enumerate() {
        let last = vi + 1 == vars.len();
        if last {
            let mut end = n;
            while end > pos && is_ws(end - 1) {
                end -= 1;
            }
            // one trailing delimiter that is not white space is removed too
            if end > pos && is_ifs(end - 1) && !(pos..end - 1).any(&is_ifs) {
                end -= 1;
                while end > pos && is_ws(end - 1) {
                    end -= 1;
                }
            }
            let v: String = chars[pos..end].iter().collect();
            sh.set_var(var, clean(&v))?;
        } else {
            let start = pos;
            while pos < n && !is_ifs(pos) {
                pos += 1;
            }
            let v: String = chars[start..pos].iter().collect();
            sh.set_var(var, clean(&v))?;
            while pos < n && is_ws(pos) {
                pos += 1;
            }
            if pos < n && is_ifs(pos) && !is_ws(pos) {
                pos += 1;
                while pos < n && is_ws(pos) {
                    pos += 1;
                }
            }
        }
    }
    Ok(eof as i32)
}

/// zsh runs the trap while `wait` still waits, so `$?` in it is from before the `wait`.
/// bash and sh run it after, with the status of the `wait`.
fn trap_inside_wait(sh: &mut Shell) -> Result<(), Flow> {
    if sh.opts.zsh {
        sh.check_traps()?;
    }
    Ok(())
}

// ---------- trap ----------

/// The signal that `trap` names. zsh takes only capital letters.
pub(crate) fn trap_signal(s: &str, zsh: bool) -> Option<i32> {
    let upper = s.to_ascii_uppercase();
    let s = if zsh { s } else { &upper };
    match s {
        "EXIT" => Some(0),
        "SIGEXIT" if zsh => Some(0),
        _ => signal::digits(s).or_else(|| signal::number(s.strip_prefix("SIG").unwrap_or(s))),
    }
}

/// Make the system do with the signal what its trap says. `None`: there is no trap.
fn act_on_signal(sh: &Shell, n: i32, action: Option<&str>) {
    let zsh = sh.opts.zsh;
    match (n, action) {
        (0, _) => {
            signal::set_exit_trap(action.is_some());
            if action.is_some() && !zsh && !sh.interactive {
                signal::watch_end(true);
            }
        }
        // The shell must see its children end, and no trap runs for one that it waits for.
        (libc::SIGCHLD, _) => {}
        // the actions for the keys belong to the control of the jobs
        (_, _) if sh.interactive && signal::IGNORED_AT_THE_PROMPT[1..].contains(&n) => {}
        (_, Some("")) => signal::ignore(n),
        (libc::SIGWINCH, Some(_)) if zsh => {}
        (_, Some(_)) => signal::catch(n),
        (libc::SIGINT | libc::SIGWINCH, None) if sh.interactive => signal::catch(n),
        (libc::SIGQUIT, None) if sh.interactive => signal::ignore(n),
        (libc::SIGTERM, None) if sh.interactive => signal::shrug(n),
        (_, None) => signal::reset(n, zsh),
    }
}

fn trap(sh: &mut Shell, args: &[String], io: &mut Io) -> R {
    let mut args = args;
    if args.first().map(|s| s.as_str()) == Some("--") {
        args = &args[1..];
    }
    if !sh.opts.zsh && args.first().is_some_and(|a| a == "-l") {
        io.text(&signal_table());
        return Ok(0);
    }
    if args.is_empty() || args[0] == "-p" {
        let mut list: Vec<(&i32, &String)> = sh.traps.iter().collect();
        list.sort();
        // bash writes `SIG`, and zsh and sh do not
        let bash = !sh.opts.zsh && !sh.opts.sh_echo;
        for (n, c) in list {
            let sig = if bash && *n > 0 { "SIG" } else { "" };
            io.text(&format!("trap -- {} {sig}{}\n", quote(c), signal::name(*n)));
        }
        return Ok(0);
    }
    // a first operand that is a signal number means "reset"
    let (action, sigs): (Option<&str>, &[String]) = if args[0] == "-" {
        (None, &args[1..])
    } else if args.len() == 1 || args[0].parse::<u32>().is_ok() {
        (None, args)
    } else {
        (Some(args[0].as_str()), &args[1..])
    };
    let mut st = 0;
    for s in sigs {
        let Some(n) = trap_signal(s, sh.opts.zsh) else {
            if sh.opts.zsh {
                // zsh stops here
                let m = format!("undefined signal: {s}");
                zsh::err(Some("trap"), &m, &format!("trap: {m}"));
                return Ok(1);
            }
            sys::err(&format!("trap: {s}: invalid signal specification"));
            st = 1;
            continue;
        };
        if sh.cannot_trap(n) {
            continue;
        }
        match action {
            Some("") => sh.trap_ignored |= 1 << n,
            None => sh.trap_ignored &= !(1 << n),
            Some(_) => {}
        }
        match action {
            Some(cmd) => sh.traps.insert(n, cmd.to_string()),
            None => sh.traps.remove(&n),
        };
        sh.trap_replaced(n);
        act_on_signal(sh, n, action);
    }
    Ok(st)
}

// ---------- getopts ----------

fn getopts(sh: &mut Shell, args: &[String]) -> R {
    if args.len() < 2 {
        sys::err("getopts: usage: getopts optstring name [arg ...]");
        return Ok(2);
    }
    let optstring = args[0].as_str();
    let var = args[1].as_str();
    let list: Vec<String> = if args.len() > 2 {
        args[2..].to_vec()
    } else {
        sh.positional.clone()
    };
    let silent = optstring.starts_with(':');
    let mut optind: usize = sh.var_str("OPTIND").parse().unwrap_or(1).max(1);
    let done = |sh: &mut Shell, optind: usize| -> R {
        sh.set_var(var, "?".into())?;
        sh.set_var("OPTIND", optind.to_string())?;
        sh.optoff = 0;
        Ok(1)
    };
    if optind > list.len() {
        return done(sh, optind);
    }
    let arg: Vec<char> = list[optind - 1].chars().collect();
    if sh.optoff == 0 || sh.optoff >= arg.len() {
        if arg.len() < 2 || arg[0] != '-' {
            return done(sh, optind);
        }
        if arg.len() == 2 && arg[1] == '-' {
            return done(sh, optind + 1);
        }
        sh.optoff = 1;
    }
    let c = arg[sh.optoff];
    sh.optoff += 1;
    let at_end = sh.optoff >= arg.len();
    let spec = optstring.trim_start_matches(':');
    let found = if c == ':' { None } else { spec.find(c) };
    let advance = |sh: &mut Shell, optind: &mut usize, by: usize| {
        *optind += by;
        sh.optoff = 0;
    };
    match found {
        None => {
            if silent {
                sh.set_var("OPTARG", c.to_string())?;
            } else {
                sys::err(&format!("getopts: illegal option -- {c}"));
                sh.unset_var("OPTARG");
            }
            sh.set_var(var, "?".into())?;
            if at_end {
                advance(sh, &mut optind, 1);
            }
        }
        Some(k) => {
            let wants = spec[k + c.len_utf8()..].starts_with(':');
            if !wants {
                sh.unset_var("OPTARG");
                sh.set_var(var, c.to_string())?;
                if at_end {
                    advance(sh, &mut optind, 1);
                }
            } else if !at_end {
                let v: String = arg[sh.optoff..].iter().collect();
                sh.set_var("OPTARG", v)?;
                sh.set_var(var, c.to_string())?;
                advance(sh, &mut optind, 1);
            } else if optind < list.len() {
                sh.set_var("OPTARG", list[optind].clone())?;
                sh.set_var(var, c.to_string())?;
                advance(sh, &mut optind, 2);
            } else {
                if silent {
                    sh.set_var("OPTARG", c.to_string())?;
                    sh.set_var(var, ":".into())?;
                } else {
                    sys::err(&format!("getopts: option requires an argument -- {c}"));
                    sh.unset_var("OPTARG");
                    sh.set_var(var, "?".into())?;
                }
                advance(sh, &mut optind, 1);
            }
        }
    }
    sh.set_var("OPTIND", optind.to_string())?;
    Ok(0)
}

fn local_builtin(sh: &mut Shell, args: &[String]) -> R {
    if sh.locals.is_empty() {
        return fail("local", "can only be used in a function");
    }
    for a in args {
        let (n, v) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (a.as_str(), None),
        };
        if !parser::is_name(n) {
            return fail("local", &format!("`{a}': not a valid identifier"));
        }
        let old = sh.vars.get(n).cloned();
        let already = sh
            .locals
            .last()
            .map(|s| s.iter().any(|(k, _)| k == n))
            .unwrap_or(false);
        if !already {
            if let Some(scope) = sh.locals.last_mut() {
                scope.push((n.to_string(), old.clone()));
            }
        }
        match v {
            Some(v) => sh.set_var(n, v.to_string())?,
            None => {
                if old.is_none() {
                    sh.set_var(n, String::new())?;
                }
            }
        }
    }
    Ok(0)
}

fn typeset_zsh(sh: &mut Shell, args: &[String]) -> R {
    if !sh.locals.is_empty() {
        return local_builtin(sh, args);
    }
    for a in args {
        let Some((n, v)) = a.split_once('=') else {
            return fail("typeset", &format!("`{a}': not supported by rush"));
        };
        if !parser::is_name(n) {
            return fail("typeset", &format!("`{a}': not a valid identifier"));
        }
        sh.set_var(n, v.to_string())?;
    }
    Ok(0)
}

/// Normalize a zsh option name (lowercase, strip `_`) and return `(field, value)` if supported.
pub(crate) fn parse_zsh_setopt(raw: &str) -> Option<(&'static str, bool)> {
    let norm: String = raw
        .chars()
        .filter(|c| *c != '_')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match norm.as_str() {
        "pipefail" => Some(("pipefail", true)),
        "nopipefail" => Some(("pipefail", false)),
        "errexit" => Some(("errexit", true)),
        "noerrexit" => Some(("errexit", false)),
        "nounset" => Some(("nounset", true)),
        "unset" | "nonounset" => Some(("nounset", false)),
        "noglob" => Some(("noglob", true)),
        "glob" | "nonoglob" => Some(("noglob", false)),
        "xtrace" => Some(("xtrace", true)),
        "noxtrace" => Some(("xtrace", false)),
        _ => None,
    }
}

pub(crate) fn setopt_zsh(sh: &mut Shell, args: &[String]) -> R {
    for a in args {
        let Some((opt, on)) = parse_zsh_setopt(a) else {
            return fail("setopt", &format!("no such option: {a}"));
        };
        set_option(sh, opt, on);
    }
    Ok(0)
}

fn is_exec_file(path: &str) -> bool {
    let c = sys::cstr(path);
    if unsafe { libc::access(c.as_ptr(), libc::X_OK) } != 0 {
        return false;
    }
    match std::fs::metadata(raw::os(path)) {
        Ok(m) => m.is_file() && (unsafe { libc::getuid() } != 0 || m.mode() & 0o111 != 0),
        Err(_) => false,
    }
}

/// zsh `which` builtin for agent mode (called only when no target is a snapshot alias/function
/// or script-defined function).
pub(crate) fn zsh_which(sh: &Shell, args: &[String], io: &mut Io) -> R {
    let mut all = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-a" => {
                all = true;
                i += 1;
            }
            "--" => {
                i += 1;
                break;
            }
            _ => break,
        }
    }
    let names = &args[i..];
    if names.is_empty() {
        return Ok(1);
    }
    let path = sh.var_str("PATH");
    let mut status = 0;
    for name in names {
        let mut found = false;
        if name.contains('/') {
            if is_exec_file(name) {
                io.text(name);
                io.text("\n");
                found = true;
            }
        } else {
            if zsh::ZSH_RESERVED_WORDS.contains(&name.as_str()) {
                io.text(name);
                io.text(": shell reserved word\n");
                found = true;
                if !all {
                    continue;
                }
            }
            if zsh::BUILTINS.contains(&name.as_str())
                && !zsh::ZSH_RESERVED_WORDS.contains(&name.as_str())
            {
                io.text(name);
                io.text(": shell built-in command\n");
                found = true;
                if !all {
                    continue;
                }
            }
            if !path.is_empty() {
                for dir in path.split(':') {
                    let candidate = if dir.is_empty() {
                        name.clone()
                    } else if dir == "/" {
                        format!("/{name}")
                    } else {
                        format!("{dir}/{name}")
                    };
                    if is_exec_file(&candidate) {
                        io.text(&candidate);
                        io.text("\n");
                        found = true;
                        if !all {
                            break;
                        }
                    }
                }
            }
        }
        if !found {
            io.text(name);
            io.text(" not found\n");
            status = 1;
        }
    }
    Ok(status)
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
            "rush-unit-builtins-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    fn ok(r: R) -> i32 {
        r.ok().unwrap()
    }

    #[test]
    fn builtins_numeric_alias_hash_jobs_kill_umask_and_set() {
        let mut sh = Shell::new();
        let mut io = Io::capture();

        // Missing `]` and non-numeric args
        assert_eq!(ok(run(&mut sh, "[", &sv(&["a"]), &mut io)), 2);
        assert_eq!(ok(run(&mut sh, "shift", &sv(&["abc"]), &mut io)), 2);
        assert!(matches!(
            run(&mut sh, "exit", &sv(&["abc"]), &mut io),
            Err(Flow::Exit(2))
        ));
        assert!(matches!(
            run(&mut sh, "return", &sv(&["abc"]), &mut io),
            Err(Flow::Return(2))
        ));
        assert_eq!(ok(run(&mut sh, "break", &sv(&["0"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "break", &sv(&["abc"]), &mut io)), 2);
        assert_eq!(ok(run(&mut sh, "wait", &sv(&["abc"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "builtin", &sv(&[]), &mut io)), 0);
        assert_eq!(
            ok(run(&mut sh, "builtin", &sv(&["notabuiltin"]), &mut io)),
            1
        );
        assert_eq!(ok(run(&mut sh, "umask", &sv(&["u=rwx"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "not_a_builtin", &sv(&[]), &mut io)), 2);

        // `alias` & `unalias`
        assert_eq!(ok(run(&mut sh, "alias", &sv(&["ll=ls -l"]), &mut io)), 0);
        io.buf.clear();
        assert_eq!(ok(run(&mut sh, "alias", &sv(&[]), &mut io)), 0);
        assert!(String::from_utf8_lossy(&io.buf).contains("alias ll="));
        io.buf.clear();
        assert_eq!(
            ok(run(&mut sh, "alias", &sv(&["ll", "missing"]), &mut io)),
            1
        );
        assert!(String::from_utf8_lossy(&io.buf).contains("alias ll="));
        assert_eq!(ok(run(&mut sh, "unalias", &sv(&["ll"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "unalias", &sv(&["-a"]), &mut io)), 0);

        // `hash` & `jobs`
        sh.path_cache.insert("echo".into(), "/bin/echo".into());
        io.buf.clear();
        assert_eq!(ok(run(&mut sh, "hash", &sv(&[]), &mut io)), 0);
        assert!(String::from_utf8_lossy(&io.buf).contains("/bin/echo"));
        assert_eq!(
            ok(run(&mut sh, "hash", &sv(&["no_such_cmd_xyz_123"]), &mut io)),
            1
        );
        sh.jobs.push(4242);
        io.buf.clear();
        assert_eq!(ok(run(&mut sh, "jobs", &sv(&[]), &mut io)), 0);
        assert!(String::from_utf8_lossy(&io.buf).contains("[1] 4242"));

        // `kill` & `zsh_kill` (include `%99` to exercise internal job/signal parser too)
        let pid_s = std::process::id().to_string();
        assert_eq!(
            ok(run(&mut sh, "kill", &sv(&["-s", "0", &pid_s]), &mut io)),
            0
        );
        assert_eq!(ok(run(&mut sh, "kill", &sv(&["-0", &pid_s]), &mut io)), 0);
        assert_eq!(
            ok(run(
                &mut sh,
                "kill",
                &sv(&["-s", "CONT", &pid_s, "%99"]),
                &mut io
            )),
            1
        );
        assert_eq!(ok(run(&mut sh, "kill", &sv(&["-BOGUS", "%1"]), &mut io)), 1);
        assert_eq!(
            ok(run(&mut sh, "kill", &sv(&["notapid", "%1"]), &mut io)),
            1
        );
        assert_eq!(ok(run(&mut sh, "kill", &sv(&["999999", "%1"]), &mut io)), 1);
        assert_eq!(zsh_kill(&mut sh, &sv(&["-s", "CONT", &pid_s])), 0);
        assert_eq!(zsh_kill(&mut sh, &sv(&["-CONT", "--", &pid_s])), 0);

        // `export`, `readonly`, `set`, `local`, `typeset`, `setopt`
        assert_eq!(ok(run(&mut sh, "export", &sv(&["1bad=x"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "export", &sv(&["-p"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "readonly", &sv(&["RO_EMPTY"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "readonly", &sv(&["-p"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "set", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "set", &sv(&["-", "a", "b"]), &mut io)), 0);
        assert_eq!(sh.positional, sv(&["a", "b"]));
        assert_eq!(ok(run(&mut sh, "set", &sv(&["c", "d"]), &mut io)), 0);
        assert_eq!(sh.positional, sv(&["c", "d"]));
        assert_eq!(ok(run(&mut sh, "set", &sv(&["-o"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "set", &sv(&["-o", "bogus"]), &mut io)), 2);
        assert_eq!(ok(run(&mut sh, "set", &sv(&["+o", "bogus"]), &mut io)), 2);
        assert_eq!(ok(run(&mut sh, "set", &sv(&["-Z"]), &mut io)), 2);
        assert_eq!(ok(run(&mut sh, "local", &sv(&["x=1"]), &mut io)), 1);
        assert_eq!(ok(typeset_zsh(&mut sh, &sv(&["-a", "x"]))), 1);
        assert_eq!(ok(typeset_zsh(&mut sh, &sv(&["1bad"]))), 1);
        assert_eq!(ok(setopt_zsh(&mut sh, &sv(&["no_such_opt"]))), 1);
    }

    /// Forms that no test may run: read wrongly, they would name a group or every process.
    #[test]
    fn a_negative_number_is_a_signal_and_no_process() {
        let args = sv(&["-n", "-1", "1000000"]);
        assert_eq!(zsh_kill_signal(&args), Ok((-1, &args[2..])));
        assert_eq!(
            kill_signal(&args, false),
            Err("-1: invalid signal specification".into())
        );
        let args = sv(&["-s", "-9", "1000000"]);
        assert_eq!(zsh_kill_signal(&args), Err("unknown signal: SIG-9".into()));
        assert_eq!(
            kill_signal(&args, true),
            Err("-9: invalid signal specification".into())
        );
        let args = sv(&["-1", "1000000"]);
        assert_eq!(zsh_kill_signal(&args), Ok((1, &args[1..])));
        assert_eq!(kill_signal(&args, false), Ok((Some(1), &args[1..])));
        // without a signal every word is a process
        let args = sv(&["--", "-1000000"]);
        assert_eq!(zsh_kill_signal(&args), Ok((libc::SIGTERM, &args[..])));
        assert_eq!(kill_signal(&args, false), Ok((None, &args[..])));
    }

    #[test]
    fn builtins_printf_test_dirs_history_source_type_trap_getopts_and_which() {
        let dir = temp_dir("misc");
        let f1 = dir.join("f1");
        let f2 = dir.join("f2");
        std::fs::write(&f1, "a").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(15));
        std::fs::write(&f2, "b").unwrap();
        let f1_s = f1.to_string_lossy().into_owned();
        let f2_s = f2.to_string_lossy().into_owned();
        let missing_s = dir.join("nope").to_string_lossy().into_owned();

        let mut sh = Shell::new();
        let mut io = Io::capture();

        // `printf` escapes, dynamic width/precision, invalid numbers, invalid format
        assert_eq!(ok(printf(&sv(&[]), &mut io)), 2);
        io.buf.clear();
        assert_eq!(
            ok(printf(
                &sv(&["\\a\\b\\f\\r\\v\\x\\u0041\\U0001F600\\uZZ%"]),
                &mut io
            )),
            0
        );
        assert!(io.buf.contains(&7) && io.buf.contains(&b'A'));
        io.buf.clear();
        assert_eq!(
            ok(printf(
                &sv(&[
                    "%*.*s|%d|%d|%d|%f|%f|%b\\cSKIP",
                    "-5",
                    "2",
                    "abcd",
                    "'A",
                    "18446744073709551615",
                    "12abc",
                    "0x10",
                    "badf",
                    "hi\\cno"
                ]),
                &mut io
            )),
            1
        );
        assert_eq!(ok(printf(&sv(&["%z", "1"]), &mut io)), 1);
        assert_eq!(ok(printf(&sv(&["%10"]), &mut io)), 1);

        // `test` file tests, binary ops, parens, negation, errors
        for op in [
            "-w", "-p", "-S", "-b", "-c", "-u", "-g", "-k", "-O", "-G", "-t",
        ] {
            let _ = unary(op, &f1_s);
        }
        assert!(binary(&f2_s, "-nt", &f1_s).unwrap());
        assert!(binary(&f1_s, "-ot", &f2_s).unwrap());
        assert!(binary(&f1_s, "-nt", &missing_s).unwrap());
        assert!(binary(&missing_s, "-ot", &f1_s).unwrap());
        assert!(!binary(&missing_s, "-nt", &missing_s).unwrap());
        assert!(binary(&f1_s, "-ef", &f1_s).unwrap());
        assert!(!binary(&f1_s, "-ef", &missing_s).unwrap());
        assert!(binary("a", "-badop", "b").is_err());
        assert_eq!(test(&sv(&["!", ""])), 0);
        assert_eq!(test(&sv(&["(", "a", ")"])), 0);
        assert_eq!(test(&sv(&["(", "a"])), 2);
        assert_eq!(test(&sv(&["!", "-z", "x"])), 0);

        // `cd`, `pushd`, `popd`, `dirs`, `history`
        let saved_cwd = std::env::current_dir().unwrap();
        sh.unset_var("OLDPWD");
        assert_eq!(ok(run(&mut sh, "cd", &sv(&["-"]), &mut io)), 1);
        sh.unset_var("HOME");
        assert_eq!(ok(run(&mut sh, "cd", &sv(&[]), &mut io)), 1);
        assert_eq!(
            ok(run(&mut sh, "cd", &sv(&["--", "-P", &missing_s]), &mut io)),
            1
        );
        assert_eq!(
            ok(run(&mut sh, "cd", &sv(&["zzz_not_in_pwd", "y"]), &mut io)),
            1
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "pushd",
                &sv(&["--", &dir.to_string_lossy()]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "pushd", &sv(&["a", "b"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "pushd", &sv(&[&missing_s]), &mut io)), 1);
        assert_eq!(
            ok(run(
                &mut sh,
                "dirs",
                &sv(&["-l", "-p", "-v", "--"]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "dirs", &sv(&["-z"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "dirs", &sv(&["extra"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "popd", &sv(&["a", "b"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "popd", &sv(&["badnum"]), &mut io)), 1);
        let _ = std::env::set_current_dir(&saved_cwd);

        let _ = sh.set_var("HISTFILE", String::new());
        sh.history_entries.push("echo 1".into());
        assert_eq!(ok(run(&mut sh, "history", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "history", &sv(&["0"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "history", &sv(&["-z"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "history", &sv(&["abc"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "history", &sv(&["1", "2"]), &mut io)), 1);

        // `source` (missing arg, PATH search, parse error, positional args)
        assert_eq!(ok(run(&mut sh, "source", &sv(&[]), &mut io)), 2);
        let ok_script = dir.join("s_ok.sh");
        let bad_script = dir.join("s_bad.sh");
        std::fs::write(&ok_script, "SRC_ARG=$1\n").unwrap();
        std::fs::write(&bad_script, "if true; then\n").unwrap();
        let _ = sh.set_var("PATH", format!("{}:/bin:/usr/bin", dir.display()));
        assert_eq!(
            ok(run(&mut sh, "source", &sv(&["s_ok.sh", "hello"]), &mut io)),
            0
        );
        assert_eq!(sh.var_str("SRC_ARG"), "hello");
        assert_eq!(
            ok(run(
                &mut sh,
                "source",
                &sv(&[&bad_script.to_string_lossy()]),
                &mut io
            )),
            2
        );

        // `type` / `command` / `zsh_which`
        sh.aliases.insert("al".into(), "echo ok".into());
        assert_eq!(
            ok(run(
                &mut sh,
                "type",
                &sv(&["al", "/bin/sh", "/no/such/exe", "sh"]),
                &mut io
            )),
            1
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "command",
                &sv(&["-v", "al", "/bin/sh"]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "command", &sv(&["--"]), &mut io)), 0);
        assert_eq!(ok(zsh_which(&sh, &sv(&[]), &mut io)), 1);
        let _ = sh.set_var("PATH", ":/:/bin".into());
        assert_eq!(ok(zsh_which(&sh, &sv(&["sh"]), &mut io)), 0);

        // `trap` & `signal::name`
        for s in [
            0,
            libc::SIGHUP,
            libc::SIGINT,
            libc::SIGQUIT,
            libc::SIGTERM,
            libc::SIGUSR1,
            libc::SIGUSR2,
            libc::SIGPIPE,
            libc::SIGALRM,
            99,
        ] {
            assert!(!signal::name(s).is_empty());
        }
        assert_eq!(
            ok(run(
                &mut sh,
                "trap",
                &sv(&["echo bye", "EXIT", "USR1", "BOGUS"]),
                &mut io
            )),
            1
        );
        assert_eq!(ok(run(&mut sh, "trap", &sv(&["-p"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "trap", &sv(&["-", "USR1"]), &mut io)), 0);
        sh.interactive = true;
        assert_eq!(
            ok(run(&mut sh, "trap", &sv(&["echo i", "INT"]), &mut io)),
            0
        );
        assert_eq!(ok(run(&mut sh, "trap", &sv(&["INT"]), &mut io)), 0);
        sh.interactive = false;

        // `getopts` explicit args, `--`, non-silent illegal option, attached arg, missing arg
        let _ = sh.set_var("OPTIND", "1".into());
        assert_eq!(
            ok(run(
                &mut sh,
                "getopts",
                &sv(&["a:b", "OPT", "-aval", "-x", "-a", "--"]),
                &mut io
            )),
            0
        );
        assert_eq!(sh.var_str("OPTARG"), "val");
        assert_eq!(
            ok(run(
                &mut sh,
                "getopts",
                &sv(&["a:b", "OPT", "-aval", "-x", "-a", "--"]),
                &mut io
            )),
            0
        );
        assert_eq!(sh.var_str("OPT"), "?");
        assert_eq!(
            ok(run(
                &mut sh,
                "getopts",
                &sv(&["a:b", "OPT", "-aval", "-x", "-a", "--"]),
                &mut io
            )),
            0
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "getopts",
                &sv(&["a:b", "OPT", "-aval", "-x", "-a", "--"]),
                &mut io
            )),
            1
        );

        // `read` error options & invalid identifier
        assert_eq!(ok(run(&mut sh, "read", &sv(&["-Z", "x"]), &mut io)), 2);
        assert_eq!(
            ok(run(
                &mut sh,
                "read",
                &sv(&["-p", "p:", "--", "1bad"]),
                &mut io
            )),
            1
        );

        // Close split gaps & cover remaining `builtins.rs` happy paths in the unit-test binary:
        // `needs_zsh`, `plain_printf`, `umask_text`, `echo_sh`, `echo` zsh/sh modes, `unescape`
        assert!(!needs_zsh("echo", &sv(&["hi"])));
        assert!(needs_zsh("echo", &sv(&["\\u0041"])));
        assert!(!needs_zsh("test", &sv(&["-n", "a"])));
        assert!(needs_zsh("test", &sv(&["(", "a"])));
        assert!(!needs_zsh("[", &sv(&["-n", "a", "]"])));
        assert!(needs_zsh("[", &sv(&["-n", "a"])));
        assert!(needs_zsh("printf", &sv(&["%q", "a"])));
        assert!(!needs_zsh("cd", &sv(&[])));
        assert!(plain_printf(&sv(&[
            "--",
            "%s %d %x %o %f %c %%\\n",
            "a",
            "1",
            "2",
            "3",
            "4.5",
            "z"
        ])));
        assert!(!plain_printf(&sv(&[])));
        assert!(!plain_printf(&sv(&["%q", "a"])));
        assert!(plain_printf(&sv(&["plain"])));
        assert_eq!(umask_text(&sh, 0o022), "0022\n");
        sh.opts.zsh = true;
        assert_eq!(umask_text(&sh, 0o022), "022\n");
        sh.opts.zsh = false;
        assert_eq!(ok(echo_sh(&sv(&["-n", "hi", "there"]), &mut io)), 0);
        assert_eq!(ok(echo_sh(&sv(&["-e", "a\\nb"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "echo", &sv(&["-n", "a", "b"]), &mut io)), 0);
        assert_eq!(
            ok(run(
                &mut sh,
                "echo",
                &sv(&["-e", "a\\nb\\e\\x41\\0101\\q\\cZ"]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "echo", &sv(&["-E", "a\\nb"]), &mut io)), 0);
        sh.opts.zsh = true;
        assert_eq!(
            ok(run(
                &mut sh,
                "echo",
                &sv(&["-n", "a\\tb\\101\\x42"]),
                &mut io
            )),
            0
        );
        sh.opts.zsh = false;
        assert_eq!(
            ok(run(
                &mut sh,
                "printf",
                &sv(&[
                    "%%|%-5s|%.2s|%04x|%c|%u|%o",
                    "a",
                    "xyz",
                    "15",
                    "Z",
                    "7",
                    "8"
                ]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "pwd", &sv(&["-P"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "pwd", &sv(&["-L"]), &mut io)), 0);
        sh.funcs.insert(
            "myfn".into(),
            std::rc::Rc::new(crate::ast::Command::Simple(crate::ast::SimpleCmd::default())),
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "type",
                &sv(&["myfn", "echo", "if", "sh", "no_such_cmd_xyz"]),
                &mut io
            )),
            1
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "command",
                &sv(&["-v", "myfn", "echo", "sh"]),
                &mut io
            )),
            0
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "command",
                &sv(&["-V", "myfn", "echo", "sh"]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "unset", &sv(&["-f", "myfn"]), &mut io)), 0);
        assert_eq!(
            ok(run(&mut sh, "unset", &sv(&["-v", "UNSET_ME"]), &mut io)),
            0
        );
        sh.positional = sv(&["p1", "p2", "p3"]);
        assert_eq!(ok(run(&mut sh, "shift", &sv(&["1"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "shift", &sv(&["9"]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "umask", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "umask", &sv(&["022"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "jobs", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "wait", &sv(&[]), &mut io)), 0);
        assert_eq!(
            ok(run(
                &mut sh,
                "set",
                &sv(&[
                    "-e", "-u", "-x", "+e", "+u", "+x", "-o", "pipefail", "+o", "pipefail", "+o"
                ]),
                &mut io
            )),
            0
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "export",
                &sv(&["EX_TEST=1", "EX_BARE"]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "export", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "readonly", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "set", &sv(&[]), &mut io)), 0);
        // `test` happy paths: -e/-f/-d/-r/-x/-L, -a/-o, integer/string ops, `!`, `(`
        assert_eq!(
            test(&sv(&["-e", &f1_s, "-a", "-f", &f1_s, "-a", "-r", &f1_s])),
            0
        );
        assert_eq!(
            test(&sv(&["-d", &dir.to_string_lossy(), "-o", "-L", &f1_s])),
            0
        );
        assert_eq!(
            test(&sv(&[
                "10", "-gt", "2", "-a", "2", "-le", "2", "-a", "a", "=", "a", "-a", "a", "!=", "b"
            ])),
            0
        );
        assert_eq!(test(&sv(&["!", "-f", &missing_s])), 0);
        assert_eq!(test(&sv(&["!", "(", "-f", &missing_s, ")"])), 0);
        // `getopts` non-silent missing optarg + attached option + done
        let _ = sh.set_var("OPTIND", "1".into());
        assert_eq!(
            ok(run(
                &mut sh,
                "getopts",
                &sv(&["a:b", "OPT", "-b", "-a"]),
                &mut io
            )),
            0
        );
        assert_eq!(sh.var_str("OPT"), "b");
        assert_eq!(
            ok(run(
                &mut sh,
                "getopts",
                &sv(&["a:b", "OPT", "-b", "-a"]),
                &mut io
            )),
            0
        );
        assert_eq!(sh.var_str("OPT"), "?");
        let _ = sh.set_var("OPTIND", "1".into());
        assert_eq!(
            ok(run(
                &mut sh,
                "getopts",
                &sv(&[":a:b", "OPT", "-a"]),
                &mut io
            )),
            0
        );
        assert_eq!(sh.var_str("OPT"), ":");
        assert_eq!(sh.var_str("OPTARG"), "a");
        // `dirs -p` without `-v`, `cd -L`/`-P` with HOME/OLDPWD/replace
        let saved_cwd2 = std::env::current_dir().unwrap();
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let _ = sh.set_var("HOME", dir.to_string_lossy().into_owned());
        assert_eq!(
            ok(run(
                &mut sh,
                "cd",
                &sv(&["-P", &sub.to_string_lossy()]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "cd", &sv(&["-L", ".."]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "cd", &sv(&["-"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "cd", &sv(&[]), &mut io)), 0);
        assert_eq!(
            ok(run(&mut sh, "cd", &sv(&["nope_not_in_pwd", "x"]), &mut io)),
            1
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "pushd",
                &sv(&[&sub.to_string_lossy()]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "dirs", &sv(&["-p"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "dirs", &sv(&["-v"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "dirs", &sv(&["-l"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "pushd", &sv(&["+1"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "pushd", &sv(&["-0"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "popd", &sv(&["+0"]), &mut io)), 0);
        let _ = run(&mut sh, "popd", &sv(&[]), &mut io);
        let _ = std::env::set_current_dir(&saved_cwd2);
        // `history` with a real file
        let hist_file = dir.join("hist.txt");
        std::fs::write(&hist_file, "echo one\necho two\n").unwrap();
        let _ = sh.set_var("RUSH_HISTFILE", hist_file.to_string_lossy().into_owned());
        assert_eq!(ok(run(&mut sh, "history", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "history", &sv(&["1"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "history", &sv(&["-c"]), &mut io)), 0);
        // `alias` / `unalias` / `hash`
        assert_eq!(ok(run(&mut sh, "alias", &sv(&["ll=ls -l"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "alias", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "alias", &sv(&["ll"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "unalias", &sv(&["ll"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "hash", &sv(&["sh"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "hash", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "hash", &sv(&["-r"]), &mut io)), 0);

        // Wave H split closures in `builtins.rs`: `echo_sh` via `run`, `eval`, `wait` non-child pid,
        // `jobs` with entry, `fg`/`bg`, unsupported builtin, `printf --` octal/hex/`%q`,
        // `source` real file, `getopts` via `sh.positional`.
        sh.opts.sh_echo = true;
        assert_eq!(ok(run(&mut sh, "echo", &sv(&["-n", "shmode"]), &mut io)), 0);
        sh.opts.sh_echo = false;
        assert_eq!(ok(run(&mut sh, "eval", &sv(&["echo", "ev"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "wait", &sv(&["999999"]), &mut io)), 127);
        assert_eq!(ok(run(&mut sh, "jobs", &sv(&[]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "fg", &sv(&[]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "bg", &sv(&[]), &mut io)), 1);
        assert_eq!(ok(run(&mut sh, "ulimit", &sv(&[]), &mut io)), 2);
        assert_eq!(
            ok(printf(&sv(&["--", "\\0101\\x42%q\\n", "a b"]), &mut io)),
            0
        );
        let src_ok = dir.join("good_src.sh");
        std::fs::write(&src_ok, "SRC_OK=42\n").unwrap();
        assert_eq!(
            ok(run(
                &mut sh,
                "source",
                &sv(&[&src_ok.to_string_lossy()]),
                &mut io
            )),
            0
        );
        assert_eq!(sh.var_str("SRC_OK"), "42");
        assert_eq!(
            ok(run(
                &mut sh,
                "source",
                &sv(&[&dir.join("missing_src.sh").to_string_lossy()]),
                &mut io
            )),
            1
        );
        sh.positional = sv(&["-a", "val", "-b"]);
        let _ = sh.set_var("OPTIND", "1".into());
        assert_eq!(
            ok(run(&mut sh, "getopts", &sv(&["a:b", "GOPT"]), &mut io)),
            0
        );
        assert_eq!(sh.var_str("GOPT"), "a");
        assert_eq!(sh.var_str("OPTARG"), "val");
        assert_eq!(
            ok(run(&mut sh, "getopts", &sv(&["a:b", "GOPT"]), &mut io)),
            0
        );
        assert_eq!(sh.var_str("GOPT"), "b");
        assert_eq!(
            ok(run(&mut sh, "getopts", &sv(&["a:b", "GOPT"]), &mut io)),
            1
        );

        // Wave J: `set --`, `set -o noclobber`, `getopts` usage error, `trap --`
        assert_eq!(ok(run(&mut sh, "set", &sv(&["--", "x", "y"]), &mut io)), 0);
        assert_eq!(sh.positional, sv(&["x", "y"]));
        assert_eq!(
            ok(run(&mut sh, "set", &sv(&["-o", "noclobber"]), &mut io)),
            2
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "set",
                &sv(&["-o", "errexit", "+o", "errexit"]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "getopts", &sv(&[]), &mut io)), 2);
        assert_eq!(
            ok(run(
                &mut sh,
                "trap",
                &sv(&["--", "echo t", "EXIT"]),
                &mut io
            )),
            0
        );
        assert_eq!(ok(run(&mut sh, "trap", &sv(&["-", "EXIT"]), &mut io)), 0);
        // Wave O + P: `current_pwd` with `$PWD` unset, `jobs` with `job_ctl`, `kill` with `zsh`,
        // `UNSUPPORTED` builtin (`fc`), `wait` on real child, and `zsh_only` (`sh.opts.zsh = true` + `in_zsh`)
        let old_pwd = sh.vars.remove("PWD");
        assert!(!current_pwd(&sh).is_empty());
        if let Some(p) = old_pwd {
            sh.vars.insert("PWD".into(), p);
        }
        sh.job_ctl = true;
        assert_eq!(sh.eval_str("/bin/sleep 0.1 &").ok(), Some(0));
        assert_eq!(ok(run(&mut sh, "jobs", &[], &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "wait", &[], &mut io)), 0);
        sh.job_table.clear();
        sh.job_ctl = false;
        assert_eq!(ok(run(&mut sh, "shopt", &[], &mut io)), 2);
        sh.opts.zsh = true;
        let my_pid_s = std::process::id().to_string();
        assert_eq!(
            ok(run(&mut sh, "kill", &sv(&["-BOGUS", &my_pid_s]), &mut io)),
            1
        );
        assert_eq!(
            ok(run(
                &mut sh,
                "kill",
                &sv(&["-s", "CONT", &my_pid_s]),
                &mut io
            )),
            0
        );
        let _ = run(&mut sh, "echo", &sv(&["\\u0041"]), &mut io);
        sh.opts.zsh = false;
        // `wait` on a real background job pid
        assert_eq!(sh.eval_str("/bin/sleep 0.05 &").ok(), Some(0));
        if let Some(bg_pid) = sh.jobs.last().copied() {
            assert_eq!(
                ok(run(&mut sh, "wait", &sv(&[&bg_pid.to_string()]), &mut io)),
                0
            );
        }

        // Wave Q: `set -o pipefail`, `getopts` silent unknown opt & `--`, `trap "" USR1` (SIG_IGN), `dirs -c`
        assert_eq!(
            ok(run(
                &mut sh,
                "set",
                &sv(&["-o", "pipefail", "+o", "pipefail", "-u", "+u"]),
                &mut io
            )),
            0
        );
        sh.positional = sv(&["-x", "--", "rest"]);
        let _ = sh.set_var("OPTIND", "1".into());
        assert_eq!(
            ok(run(&mut sh, "getopts", &sv(&[":a", "GOPT"]), &mut io)),
            0
        );
        assert_eq!(sh.var_str("OPTARG"), "x");
        assert_eq!(
            ok(run(&mut sh, "getopts", &sv(&[":a", "GOPT"]), &mut io)),
            1
        );
        assert_eq!(ok(run(&mut sh, "trap", &sv(&["", "USR1"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "trap", &sv(&["-", "USR1"]), &mut io)), 0);
        assert_eq!(ok(run(&mut sh, "dirs", &sv(&["-c"]), &mut io)), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
