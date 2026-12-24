//! Issue #170: `rush` as `lighthouse`: output, errors, exit status and routing.
//! No test here starts Chrome or opens a window: `common::command` names a Chrome that
//! only fails, and the `lighthouse` programs on `PATH` are stand-in scripts.
#![cfg(target_os = "macos")]

mod common;

use common::{command, Fixture, RUSH};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const CLI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/lighthouse/official/cli"
);

fn official(name: &str) -> String {
    std::fs::read_to_string(Path::new(CLI).join(name)).unwrap()
}

struct Env {
    fx: Fixture,
}

impl Env {
    fn new(name: &str) -> Env {
        let fx = Fixture::new(name);
        std::fs::create_dir_all(fx.dir.join("bin")).unwrap();
        Env { fx }
    }

    fn bin(&self) -> PathBuf {
        self.fx.dir.join("bin")
    }

    /// A program in the `PATH` of the test.
    fn program(&self, name: &str, text: &str) -> PathBuf {
        let path = self.bin().join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn sh(&self, script: &str) -> Output {
        let path = format!("{}:/usr/bin:/bin", self.bin().display());
        command(RUSH)
            .args(["-c", script])
            .current_dir(&self.fx.dir)
            .env("PATH", path)
            .env("HOME", &self.fx.dir)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[track_caller]
fn is(out: &Output, status: i32, stdout: &str, stderr: &str) {
    assert_eq!(
        (out.status.code(), text(&out.stdout), text(&out.stderr)),
        (Some(status), stdout.to_string(), stderr.to_string())
    );
}

/// Nothing on stdout, and stderr says `needle`.
#[track_caller]
fn refuses(out: &Output, status: i32, needle: &str) {
    assert_eq!(out.status.code(), Some(status), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert!(text(&out.stderr).contains(needle), "{}", text(&out.stderr));
}

#[test]
fn version_lists_and_piped_help_are_the_official_bytes() {
    let e = Env::new("lh-lists");
    is(
        &e.sh("lighthouse --version"),
        0,
        &official("version.txt"),
        "",
    );
    for (flag, file) in [
        ("--list-all-audits", "list-all-audits.json"),
        ("--list-locales", "list-locales.txt"),
        ("--list-trace-categories", "list-trace-categories.txt"),
        ("--help", "help-pipe.txt"),
        ("help", "help-pipe.txt"),
    ] {
        is(&e.sh(&format!("lighthouse {flag}")), 0, &official(file), "");
    }
}

#[test]
fn help_on_a_terminal_is_the_official_80_columns() {
    let e = Env::new("lh-tty");
    assert_eq!(on_terminal(&e, "lighthouse --help"), official("help.txt"));
}

/// The output of a script whose stdout is a terminal.
fn on_terminal(e: &Env, script: &str) -> String {
    use std::io::Read;
    use std::os::fd::{FromRawFd, OwnedFd};
    let (mut leader, mut follower) = (0, 0);
    let mut size = libc::winsize {
        ws_row: 50,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let done = unsafe {
        libc::openpty(
            &mut leader,
            &mut follower,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    assert_eq!(done, 0);
    let follower = unsafe { OwnedFd::from_raw_fd(follower) };
    let mut leader = unsafe { std::fs::File::from_raw_fd(leader) };
    let mut child = command(RUSH)
        .args(["-c", script])
        .current_dir(&e.fx.dir)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(follower.try_clone().unwrap())
        .stderr(follower)
        .spawn()
        .unwrap();
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = leader.read(&mut chunk) {
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
    }
    assert!(child.wait().unwrap().success());
    text(&out).replace("\r\n", "\n")
}

/// `errors.json` was recorded from official Lighthouse. rush starts no Chrome for them.
#[test]
fn recorded_errors_are_the_official_ones() {
    let e = Env::new("lh-errors");
    let cases = serde_like(&official("errors.json"));
    assert_eq!(cases.len(), 2);
    for (args, status, stderr) in cases {
        let line: Vec<String> = args.iter().map(|a| format!("'{a}'")).collect();
        is(
            &e.sh(&format!("lighthouse {}", line.join(" "))),
            status,
            "",
            &stderr,
        );
    }
}

/// `(args, status, stderr)` of `errors.json`; python reads the JSON.
fn serde_like(json: &str) -> Vec<(Vec<String>, i32, String)> {
    let script = "import json,sys\nfor c in json.load(sys.stdin):\n  sys.stdout.write('\\x1f'.join([*c['args'], str(c['status']), c['stderr']]) + '\\x1e')";
    let mut child = command("python3")
        .args(["-I", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), json.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    text(&out.stdout)
        .split_terminator('\x1e')
        .map(|record| {
            let mut parts: Vec<String> = record.split('\x1f').map(str::to_string).collect();
            let stderr = parts.pop().unwrap();
            let status = parts.pop().unwrap().parse().unwrap();
            (parts, status, stderr)
        })
        .collect()
}

#[test]
fn usage_and_config_errors() {
    let e = Env::new("lh-usage");
    is(
        &e.sh("lighthouse http://a.test/ --preset=x"),
        1,
        "",
        "Invalid values:\n  Argument: preset, Given: \"x\", Choices: \"perf\", \"experimental\", \"desktop\"\n\nSpecify --help for available options\n",
    );
    is(
        &e.sh("lighthouse http://a.test/ --only-categories=pwa"),
        1,
        "",
        "Runtime error encountered: unrecognized category in 'onlyCategories': pwa\n",
    );
}

#[test]
fn a_run_names_the_missing_categories_and_writes_no_report() {
    let e = Env::new("lh-missing");
    let out = e.sh("lighthouse http://a.test/ --output=json --output-path=out.json --chrome-flags=--headless=new --no-enable-error-reporting --quiet");
    refuses(
        &out,
        1,
        "performance, accessibility, best-practices, seo, agentic-browsing",
    );
    assert!(!e.fx.dir.join("out.json").exists());
    let out = e.sh("lighthouse http://a.test/ --only-categories=seo,accessibility");
    refuses(&out, 1, "accessibility, seo");
    assert!(!text(&out.stderr).contains("performance"));
}

#[test]
fn refused_forms() {
    let e = Env::new("lh-refused");
    for (args, needle) in [
        ("--port=9222", "--port"),
        ("--hostname=example.com", "--hostname"),
        ("--debug-navigation", "--debug-navigation"),
        ("--plugins=lighthouse-plugin-x", "--plugins"),
        ("--config-path=x.js", ".js"),
    ] {
        refuses(
            &e.sh(&format!("lighthouse http://a.test/ {args}")),
            1,
            needle,
        );
    }
}

#[test]
fn an_installed_lighthouse_runs_instead() {
    let e = Env::new("lh-installed");
    e.program("lighthouse", "#!/bin/sh\necho \"OFFICIAL $*\"\nexit 7\n");
    is(&e.sh("lighthouse --version"), 7, "OFFICIAL --version\n", "");
    is(
        &e.sh("x=$(lighthouse a); echo \"$x\"; lighthouse b | cat"),
        0,
        "OFFICIAL a\nOFFICIAL b\n",
        "",
    );
}

#[test]
fn the_path_of_the_command_decides() {
    let e = Env::new("lh-path");
    let program = e.program("lighthouse", "#!/bin/sh\necho \"OFFICIAL $*\"\n");
    is(
        &e.sh("PATH=/usr/bin:/bin lighthouse --version"),
        0,
        &official("version.txt"),
        "",
    );
    is(
        &e.sh(&format!("PATH=/usr/bin:/bin {} a", program.display())),
        0,
        "OFFICIAL a\n",
        "",
    );
    std::fs::remove_file(&program).unwrap();
    // A name with a slash is a path, never the native tool.
    let out = e.sh("./bin/lighthouse --version");
    assert_eq!(out.status.code(), Some(127), "{}", text(&out.stderr));
}

#[test]
fn a_node_script_without_node_does_not_stop_rush() {
    let e = Env::new("lh-node");
    let path = e.program("lighthouse", "#!/usr/bin/env node\nprocess.exit(3)\n");
    let out = e.sh("lighthouse --version");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), official("version.txt"));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("node"), "{stderr}");
    assert!(stderr.contains(path.to_str().unwrap()), "{stderr}");
    // With a `node` in PATH the installed one runs.
    e.program("node", "#!/bin/sh\necho NODE\n");
    is(&e.sh("lighthouse --version"), 0, "NODE\n", "");
    // An interpreter given by its path.
    e.program("lighthouse", "#!/nonexistent/bin/node\nprocess.exit(3)\n");
    let out = e.sh("lighthouse --version");
    assert_eq!(text(&out.stdout), official("version.txt"));
}

#[test]
fn rush_external_does_not_answer() {
    let e = Env::new("lh-external");
    refuses(
        &e.sh("RUSH_EXTERNAL=1 lighthouse --version"),
        127,
        "lighthouse",
    );
    refuses(
        &e.sh("export RUSH_EXTERNAL=1; lighthouse --version"),
        127,
        "RUSH_EXTERNAL",
    );
}

#[test]
fn rush_external_runs_the_installed_one() {
    let e = Env::new("lh-external-there");
    e.program("lighthouse", "#!/bin/sh\necho \"OFFICIAL $*\"\n");
    is(&e.sh("RUSH_EXTERNAL=1 lighthouse a"), 0, "OFFICIAL a\n", "");
}

/// The installed one is there, but it cannot start: say that, not "not found".
#[test]
fn rush_external_with_a_script_without_node() {
    let e = Env::new("lh-external-node");
    let path = e.program("lighthouse", "#!/usr/bin/env node\n");
    let out = e.sh("RUSH_EXTERNAL=1 lighthouse --version");
    refuses(&out, 127, "needs node");
    let stderr = text(&out.stderr);
    assert!(stderr.contains(path.to_str().unwrap()), "{stderr}");
    assert!(stderr.contains("RUSH_EXTERNAL"), "{stderr}");
    assert!(!stderr.contains("not found in PATH"), "{stderr}");
}

#[test]
fn the_forms_of_a_node_shebang() {
    let e = Env::new("lh-shebang");
    for line in [
        "#!/usr/bin/env -S node --no-warnings",
        "#! /usr/bin/env node",
        "#!/usr/bin/env NODE_OPTIONS=x node",
    ] {
        e.program("lighthouse", &format!("{line}\n"));
        let out = e.sh("lighthouse --version");
        assert_eq!(text(&out.stdout), official("version.txt"), "{line}");
        assert!(text(&out.stderr).contains("needs node"), "{line}");
    }
}

/// `node` is looked for in the `PATH` of the command, not in that of the shell.
#[test]
fn node_is_found_in_the_path_of_the_command() {
    let e = Env::new("lh-node-path");
    e.program("lighthouse", "#!/usr/bin/env node\n");
    let other = e.fx.dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("node"), "#!/bin/sh\necho NODE\n").unwrap();
    std::fs::set_permissions(other.join("node"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = format!(
        "PATH={}:{}:/usr/bin:/bin lighthouse a",
        e.bin().display(),
        other.display()
    );
    is(&e.sh(&script), 0, "NODE\n", "");
}

/// `RUSH_EXTERNAL` in the environment turns the tools of rush off at startup. The
/// reason is still given, and `0` does not ask for the original.
#[test]
fn rush_external_from_the_environment() {
    let e = Env::new("lh-external-env");
    let run = |value: &str, script: &str| {
        command(RUSH)
            .args(["-c", script])
            .current_dir(&e.fx.dir)
            .env("PATH", "/usr/bin:/bin")
            .env("RUSH_EXTERNAL", value)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    for script in ["lighthouse --version", "x=$(lighthouse --version)"] {
        refuses(&run("1", script), 127, "RUSH_EXTERNAL");
    }
    is(
        &run("0", "lighthouse --version"),
        0,
        &official("version.txt"),
        "",
    );
}

#[test]
fn the_output_goes_where_the_shell_sends_it() {
    let e = Env::new("lh-shell");
    let version = official("version.txt");
    is(
        &e.sh("x=$(lighthouse --version); echo \"$x\""),
        0,
        &version,
        "",
    );
    is(&e.sh("lighthouse --version | cat"), 0, &version, "");
    is(&e.sh("lighthouse --version > v; cat v"), 0, &version, "");
    is(&e.sh("lighthouse --version & wait"), 0, &version, "");
    is(
        &e.sh("lighthouse 2>&1 >/dev/null | head -1"),
        0,
        "Please provide a url\n",
        "",
    );
    is(
        &e.sh("lighthouse --version && echo ok"),
        0,
        &format!("{version}ok\n"),
        "",
    );
    is(
        &e.sh("lighthouse || echo $?"),
        0,
        "1\n",
        "Please provide a url\n\nSpecify --help for available options\n",
    );
}
