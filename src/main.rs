//! rush: a small, fast shell for a common subset of POSIX sh.

#![cfg_attr(not(test), no_main)]

mod agent;
mod agent_find;
mod agent_forms;
mod agent_grep;
mod agent_ignore;
mod agent_outer;
mod agent_reads;
mod arith;
mod ast;
mod awk_xargs;
mod builtins;
mod captools;
mod cmd_history;
mod complete;
#[cfg(target_os = "macos")]
mod curl_ffi;
mod daemon;
mod editor;
mod env_boot;
mod expand;
mod forge;
pub mod form;
mod forward;
mod fs_tools;
mod gcloud;
mod gh;
mod git;
mod glab;
mod google;
mod guard;
mod interactive;
mod ipc;
mod jq;
#[cfg(target_os = "macos")]
mod lighthouse;
mod parser;
mod pattern;
mod raw;
mod regex;
mod rollout;
mod shell;
mod signal;
mod sys;
mod sysgrep;
mod text;
mod tools;
mod zlib_ffi;
mod zsh;

use shell::{flow_status, Shell};

/// `rush --licenses`: rush's license, then the notices of the linked third-party packages.
/// Both texts are compiled into the executable. Nothing is read at run time.
const LICENSES: &str = concat!(
    include_str!("../LICENSE"),
    "\n",
    include_str!("../THIRD_PARTY_NOTICES")
);

const HELP: &str = "usage: rush [options] [script [args...]]
       rush [options] -c command [name [args...]]

options:
  -c command   run the command string
  -s           read commands from standard input
  -i           interactive mode
  -l           login shell (initialize PATH/locale and read ~/.rush_profile)
  -e -u -x -f  same as `set -e`, `set -u`, `set -x`, `set -f`
  -o name      same as `set -o name` (errexit, nounset, xtrace, noglob, pipefail)
  --version    print the version
  --licenses   print rush's license and the third-party notices
  --agent-prefix invocation
               run one invocation of a coding agent (see README, Agent prefix mode);
               the name `rush-agent` for the program does the same
  --agent-grep-hash snapshot
               print the hash of the `function grep` of a snapshot of Claude Code
  agent on|off|status [--apply] [--settings <path>]
               manage CLAUDE_CODE_SHELL_PREFIX rollout safely (dry-run by default)
  stats [--dir <path>] [--json] [--reset]
               show rush daemon telemetry and fallback statistics
  --help       print this text

environment:
  RUSH_EXTERNAL=1   do not run cat, wc, head, tail, grep, ls and similar commands in-process
";

#[cfg_attr(test, allow(dead_code))]
fn finish(sh: &mut Shell, st: i32) -> ! {
    sh.last_status = st;
    sh.run_exit_trap();
    sh.finish_telem(st);
    sys::exit_process(st & 0xff)
}

#[cfg_attr(test, allow(dead_code))]
fn usage_error(msg: &str) -> ! {
    sys::err(msg);
    sys::exit_process(2)
}

/// The C entry point. Rust's own start-up code is skipped: it costs about a third
/// of a millisecond in every start, and rush needs none of what it sets up.
#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn main(_argc: libc::c_int, _argv: *const *const libc::c_char) -> libc::c_int {
    real_main();
    0
}

#[cfg_attr(test, allow(dead_code))]
fn real_main() {
    unsafe {
        // Rust starts with SIGPIPE ignored; a shell and its children need the default.
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let raw: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let by_name = raw
        .first()
        .is_some_and(|a| a.to_string_lossy().rsplit('/').next() == Some("rush-agent"));
    if by_name || raw.get(1).is_some_and(|a| a == "--agent-prefix") {
        let at = if by_name { 1 } else { 2 };
        if raw.len() != at + 1 {
            usage_error("agent prefix mode: exactly one argument (the invocation) is required");
        }
        agent::run(&raw[at]);
    }
    if let Some(dialect) = raw
        .first()
        .and_then(|a| agent::Dialect::from_argv0(&a.to_string_lossy()))
    {
        agent::run_shim(dialect, &raw);
    }
    if raw.get(1).is_some_and(|a| a == "--agent-coverage") {
        if raw.len() != 3 {
            usage_error("agent coverage mode: exactly one argument (the invocation) is required");
        }
        sys::exit_process(agent::coverage(&raw[2]) & 0xff)
    }
    let args: Vec<String> = raw.iter().map(raw::os_string).collect();
    if args.get(1).map(|s| s.as_str()) == Some("--daemon") {
        sys::exit_process(daemon::run_daemon(&args[2..]) & 0xff)
    }
    if args.get(1).map(|s| s.as_str()) == Some("stats") {
        sys::exit_process(ipc::run_stats_cli(&args[2..]) & 0xff)
    }
    if args.get(1).map(|s| s.as_str()) == Some("agent") {
        sys::exit_process(rollout::run_agent_cli(&args[2..]) & 0xff)
    }
    if args.len() == 3 && args[1] == "--agent-grep-hash" {
        std::process::exit(agent::print_grep_hash(&args[2]));
    }
    let mut sh = Shell::new();
    let mut command = false;
    let mut interactive = false;
    let mut stdin = false;
    let mut login = args.first().is_some_and(|a0| {
        a0.starts_with('-') || a0.rsplit('/').next().is_some_and(|b| b.starts_with('-'))
    });
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if a == "--version" {
            if args.get(i + 1).is_some_and(|a| a == "--json") {
                sys::write_all(
                    1,
                    format!("{}\n", ipc::identity().to_json_string()).as_bytes(),
                );
                return;
            }
            sys::write_all(
                1,
                format!("rush {}\n", env!("CARGO_PKG_VERSION")).as_bytes(),
            );
            return;
        }
        if a == "--licenses" {
            sys::write_all(1, LICENSES.as_bytes());
            return;
        }
        if a == "--help" {
            sys::write_all(1, HELP.as_bytes());
            return;
        }
        let on = a.starts_with('-');
        if !(on || a.starts_with('+')) || a.len() < 2 {
            break;
        }
        i += 1;
        for c in a[1..].chars() {
            match c {
                'c' => command = true,
                'i' => interactive = true,
                's' => stdin = true,
                'l' => login = on,
                'o' => {
                    let name = match args.get(i) {
                        Some(n) => n,
                        None => usage_error("-o: option name required"),
                    };
                    if !builtins::set_named(&mut sh, name, on) {
                        usage_error(&format!("-o {name}: option not supported"));
                    }
                    i += 1;
                }
                c => {
                    if !builtins::set_flag(&mut sh, c, on) {
                        usage_error(&format!("-{c}: option not supported (see rush --help)"));
                    }
                }
            }
        }
    }
    if command {
        let src = match args.get(i) {
            Some(s) => s,
            None => usage_error("-c: command string required"),
        };
        if let Some(name) = args.get(i + 1) {
            sh.arg0 = name.clone();
            sh.positional = args[i + 2..].to_vec();
        }
        let prog = match parser::parse(src) {
            Ok(p) => p,
            Err(e) => {
                sys::err(&e.msg);
                sys::exit_process(2)
            }
        };
        if interactive {
            sh.interactive = true;
            signal::shrug(libc::SIGTERM);
        }
        if login {
            env_boot::bootstrap_env(&mut sh, true, interactive);
        }
        let st = if interactive {
            flow_status(sh.run_program(&prog))
        } else {
            let f = form::classify_program(&prog);
            sh.start_telem("rush_inproc", "", &f);
            flow_status(sh.run_program_tail(&prog))
        };
        finish(&mut sh, st);
    }
    if !stdin && i < args.len() {
        let path = &args[i];
        sh.arg0 = path.clone();
        sh.positional = args[i + 1..].to_vec();
        let src = match std::fs::read(raw::os(path)) {
            Ok(b) => raw::string(b),
            Err(e) => {
                sys::err(&format!(
                    "{path}: {}",
                    sys::strerror(e.raw_os_error().unwrap_or(0))
                ));
                sys::exit_process(127)
            }
        };
        let prog = match parser::parse(&src) {
            Ok(p) => p,
            Err(e) => {
                sys::err(&format!("{path}: {}", e.msg));
                sys::exit_process(2)
            }
        };
        if login {
            env_boot::bootstrap_env(&mut sh, true, interactive);
        }
        let st = flow_status(sh.run_program_tail(&prog));
        finish(&mut sh, st);
    }
    sh.positional = args[i.min(args.len())..].to_vec();
    let st = if interactive || (sys::isatty(0) && sys::isatty(2)) {
        interactive::run(&mut sh, login)
    } else {
        if login {
            env_boot::bootstrap_env(&mut sh, true, false);
        }
        interactive::run_stream(&mut sh)
    };
    finish(&mut sh, st);
}
