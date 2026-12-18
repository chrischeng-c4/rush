//! Issue 022. The caller can opt in to a few structured Rush diagnostics.
//! No JSON framing is promised for stderr from other sources.
mod common;

use common::{isolated, Fixture, RUSH};
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Stdio;

#[derive(Debug, PartialEq)]
struct Seen {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
    cwd: Option<Vec<u8>>,
}

fn run(fx: &Fixture, mode: &str, script: &str, format: &str) -> Seen {
    let dir = &fx.dir;
    let cwd = dir.join("cwd");
    let _ = fs::remove_file(&cwd);
    let invocation = format!(
        "eval '{}' < /dev/null && pwd -P >| {}",
        script.replace('\'', "'\"'\"'"),
        cwd.display()
    );
    let mut cmd = match mode {
        "shim" => common::command(dir.join("zsh")),
        "zsh" => common::command("/bin/zsh"),
        _ => common::command(RUSH),
    };
    isolated(&mut cmd)
        .current_dir(dir)
        .env("HOME", dir)
        .env("ZDOTDIR", dir)
        .env("PWD", dir)
        .env("TMPDIR", dir)
        .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
        .env("LC_ALL", "C")
        .env("RUSH_DAEMON_DIR", dir.join("inactive"))
        .stdin(Stdio::null());
    if !format.is_empty() {
        cmd.env("RUSH_AGENT_ERRORS", format);
    }
    if mode == "compare" {
        cmd.env("RUSH_AGENT_COMPARE", "1");
    }
    match mode {
        "plain" => cmd.args(["-c", script]),
        "shim" | "zsh" => cmd.args(["-c", &invocation]),
        _ => cmd.args(["--agent-prefix", &invocation]),
    };
    let out = cmd.output().unwrap();
    Seen {
        code: out.status.code(),
        stdout: out.stdout,
        stderr: String::from_utf8(out.stderr).unwrap(),
        cwd: fs::read(cwd).ok(),
    }
}

#[test]
fn errors_identify_the_failing_step_without_changing_control_flow() {
    let fx = Fixture::new("022-errors");
    symlink(RUSH, fx.dir.join("zsh")).unwrap();
    fs::write(fx.dir.join("cannot-execute"), "not executable\n").unwrap();
    for (script, diagnostic) in [
        (
            "jq -r .name data/*.json || echo recovered",
            r#"{"source":"rush","error":"glob_no_match","line":1,"pattern":"data/*.json"}"#,
        ),
        (
            "echo ready\nmissing-tool-022 --token secret",
            r#"{"source":"rush","error":"command_not_found","line":2,"command":"missing-tool-022"}"#,
        ),
        (
            "cannot-execute",
            r#"{"source":"rush","error":"permission_denied","line":1,"command":"cannot-execute"}"#,
        ),
        (
            "echo *.missing; echo unreachable",
            r#"{"source":"rush","error":"glob_no_match","line":1,"pattern":"*.missing"}"#,
        ),
    ] {
        let expected = run(&fx, "zsh", script, "");
        for mode in ["prefix", "shim"] {
            assert_eq!(run(&fx, mode, script, ""), expected, "{script}");
            assert_eq!(run(&fx, mode, script, "unknown"), expected, "{script}");
            let got = run(&fx, mode, script, "json");
            assert_eq!(got.code, expected.code);
            assert_eq!(got.stdout, expected.stdout);
            assert_eq!(got.cwd, expected.cwd);
            assert_eq!(got.stderr, format!("{diagnostic}\n"), "{mode} {script}");
        }
    }
}

#[test]
fn json_is_one_line_and_does_not_copy_arguments_or_known_token_prefixes() {
    let fx = Fixture::new("022-escape");
    let o = run(&fx, "prefix", "echo 'a\"b\\c'*.zzz", "json");
    assert_eq!(
        o.stderr,
        "{\"source\":\"rush\",\"error\":\"glob_no_match\",\"line\":1,\"pattern\":\"a\\\"b\\\\c*.zzz\"}\n"
    );
    let o = run(&fx, "prefix", "ghp_not_a_real_token secret-arg", "json");
    assert!(o.stderr.contains("\"command\":\"[REDACTED]\""));
    assert!(!o.stderr.contains("secret-arg"));
    let stand = common::StandIns::install(&fx.dir, &["sudo"]);
    let o = run(&fx, "prefix", "sudo true", "json");
    stand.assert_not_run();
    assert_eq!(o.code, Some(126));
    assert!(o.stdout.is_empty() && o.cwd.is_none());
    assert!(o
        .stderr
        .starts_with("{\"source\":\"rush\",\"error\":\"guard_denied\",\"reason\":"));
    assert!(o.stderr.contains("sudo") && o.stderr.ends_with("}\n"));
}

#[test]
fn tool_errors_merged_streams_and_other_entry_points_keep_original_text() {
    let fx = Fixture::new("022-compatible");
    fs::write(fx.dir.join("bad.json"), "{bad\n").unwrap();
    for (mode, script) in [
        ("prefix", "jq -r .name bad.json"),
        ("prefix", "jq -r --arg k name '.[$k]' bad.json"),
        ("prefix", "grep -l absent f.txt"),
        ("prefix", "missing-tool-022 2>&1 | cat"),
        ("prefix", "missing-tool-022 2>&1"),
        ("prefix", "arr=(a b); echo *.missing"),
        ("compare", "echo *.missing"),
        ("plain", "missing-tool-022"),
    ] {
        let normal = run(&fx, mode, script, "");
        assert_eq!(run(&fx, mode, script, "json"), normal, "{mode} {script}");
    }
}
