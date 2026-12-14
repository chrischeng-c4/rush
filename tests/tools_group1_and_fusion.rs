//! Issues 010, 004, and 009:
//! - 010: Tool safety (malformed UTF-8, missing files, invalid args never abort shell).
//! - 004: Small tools group 1 (`sleep`, `cp`, `date`, `base64`, `timeout`, `tee`, `shasum`)
//!   matching system programs and running in-process under `RUSH_TOOL_STRICT=1`.
//! - 009: Forkless pipeline fusion (`grep|head`, `cat|head`, `grep|cut`, `grep|grep|head`,
//!   `ls|head`, `...|wc`), preserving early-stop, `pipefail`, and `stderr`.

mod common;
use common::{run_in, Fixture, RUSH};

fn cmp_with_external(name: &str, script: &str, stdin: Option<&str>, locale: &str, strict: bool) {
    let fa = Fixture::new(&format!("{name}-inproc"));
    let fb = Fixture::new(&format!("{name}-ext"));
    let mut env_a = vec![("LC_ALL", locale), ("LANG", locale)];
    if strict {
        env_a.push(("RUSH_TOOL_STRICT", "1"));
    }
    let env_b = vec![("LC_ALL", locale), ("LANG", locale), ("RUSH_EXTERNAL", "1")];
    let a = run_in(&fa.dir, RUSH, &["-c", script], stdin, &env_a);
    let b = run_in(&fb.dir, RUSH, &["-c", script], stdin, &env_b);
    let fix = |t: &str, f: &Fixture| t.replace(&*f.dir.to_string_lossy(), "<DIR>");
    assert_eq!(
        a.code, b.code,
        "[{locale}] exit code mismatch for `{script}`\n  inproc stderr: {:?}\n  ext    stderr: {:?}",
        a.stderr, b.stderr
    );
    assert_eq!(
        fix(&a.stdout, &fa),
        fix(&b.stdout, &fb),
        "[{locale}] stdout mismatch for `{script}`"
    );
    assert_eq!(
        fix(&a.stderr, &fa),
        fix(&b.stderr, &fb),
        "[{locale}] stderr mismatch for `{script}`"
    );
}

#[test]
fn issue_010_malformed_utf8_and_missing_files_never_abort_shell() {
    let fx = Fixture::new("010-safety");
    std::fs::write(
        fx.dir.join("bad.bin"),
        b"\xff\xfe\xfdhello\n\x80\x81world\n",
    )
    .unwrap();
    for locale in ["C", "en_US.UTF-8"] {
        for script in [
            "cat missing_file_xyz; echo survived",
            "grep hello bad.bin; echo survived",
            "head -n 5 missing_file_xyz; echo survived",
            "tail -n 5 missing_file_xyz; echo survived",
            "wc -l missing_file_xyz; echo survived",
            "cp missing_file_xyz dst_xyz; echo survived",
            "shasum missing_file_xyz; echo survived",
        ] {
            let env_a = [("LC_ALL", locale), ("LANG", locale)];
            let env_b = [("LC_ALL", locale), ("LANG", locale), ("RUSH_EXTERNAL", "1")];
            let a = run_in(&fx.dir, RUSH, &["-c", script], None, &env_a);
            let b = run_in(&fx.dir, RUSH, &["-c", script], None, &env_b);
            assert!(
                a.stdout.contains("survived"),
                "[{locale}] shell aborted on `{script}`"
            );
            assert_eq!(a.code, b.code, "[{locale}] code mismatch on `{script}`");
        }
    }
}

#[test]
fn issue_004_group1_tools_are_registered_in_process() {
    let fx = Fixture::new("004-strict-registered");
    let has_sys_timeout = std::path::Path::new("/usr/bin/timeout").exists()
        || std::path::Path::new("/bin/timeout").exists();
    for (tool, unsupported) in [
        ("sleep", "sleep --bogus"),
        ("cp", "cp -R f.txt dst"),
        ("date", "date -u"),
        ("base64", "base64 --bogus"),
        ("timeout", "timeout -s KILL 1 true"),
        ("tee", "tee -i out.txt"),
        ("shasum", "shasum -a 512 f.txt"),
    ] {
        if tool == "timeout" && !has_sys_timeout {
            continue;
        }
        let o = run_in(
            &fx.dir,
            RUSH,
            &["-c", unsupported],
            None,
            &[("PATH", "/usr/bin:/bin"), ("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(
            o.code, 125,
            "expected {tool} to be registered in-process (exit 125 on unsupported form `{unsupported}`), got code={} stderr={:?}",
            o.code, o.stderr
        );
        assert!(
            o.stderr
                .contains(&format!("rush: {tool}: not an in-process form")),
            "expected strict fallback message for {tool}, got {:?}",
            o.stderr
        );
    }
}

#[test]
fn issue_004_sleep_in_process() {
    for locale in ["C", "en_US.UTF-8"] {
        cmp_with_external("004-sleep-0", "sleep 0", None, locale, true);
        cmp_with_external("004-sleep-frac", "sleep 0.01", None, locale, true);
    }
}

#[test]
fn issue_004_cp_in_process() {
    for locale in ["C", "en_US.UTF-8"] {
        cmp_with_external(
            "004-cp-file",
            "cp f.txt copied.txt && cat copied.txt",
            None,
            locale,
            true,
        );
        cmp_with_external(
            "004-cp-dir",
            "cp f.txt sub && cat sub/f.txt",
            None,
            locale,
            true,
        );
        cmp_with_external(
            "004-cp-miss",
            "cp no_such_file.txt dst.txt",
            None,
            locale,
            true,
        );
    }
}

#[test]
fn issue_004_date_in_process() {
    for locale in ["C", "en_US.UTF-8"] {
        cmp_with_external("004-date-ymd", "date +%Y-%m-%d", None, locale, true);
        cmp_with_external("004-date-fmt", "date '+%Y/%m/%d %Z'", None, locale, true);
        // No-arg date: check strict in-process runs and returns 0 with non-empty output
        let fx = Fixture::new("004-date-noarg");
        let o = run_in(
            &fx.dir,
            RUSH,
            &["-c", "date"],
            None,
            &[("LC_ALL", locale), ("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(o.code, 0, "date failed under strict mode: {:?}", o.stderr);
        assert!(!o.stdout.trim().is_empty());
    }
}

#[test]
fn issue_004_base64_in_process() {
    for locale in ["C", "en_US.UTF-8"] {
        cmp_with_external("004-b64-enc", "base64", Some("hello world\n"), locale, true);
        cmp_with_external("004-b64-empty", "base64", Some(""), locale, true);
        cmp_with_external(
            "004-b64-dec-d",
            "base64 -d",
            Some("aGVsbG8gd29ybGQK\n"),
            locale,
            true,
        );
        cmp_with_external(
            "004-b64-dec-D",
            "base64 -D",
            Some("aGVsbG8gd29ybGQK\n"),
            locale,
            true,
        );
        cmp_with_external("004-b64-file", "base64 -i f.txt", None, locale, true);
    }
}

#[test]
fn issue_004_tee_in_process() {
    for locale in ["C", "en_US.UTF-8"] {
        cmp_with_external(
            "004-tee-plain",
            "tee out1.txt out2.txt && cat out1.txt && cat out2.txt",
            Some("abc\n123\n"),
            locale,
            true,
        );
        cmp_with_external(
            "004-tee-append",
            "printf 'first\\n' > out.txt && printf 'second\\n' | tee -a out.txt && cat out.txt",
            None,
            locale,
            true,
        );
    }
}

#[test]
fn issue_004_shasum_in_process() {
    for locale in ["C", "en_US.UTF-8"] {
        cmp_with_external("004-sha-def", "shasum f.txt", None, locale, true);
        cmp_with_external("004-sha-1", "shasum -a 1 f.txt g.txt", None, locale, true);
        cmp_with_external(
            "004-sha-256",
            "shasum -a 256 f.txt empty.txt",
            None,
            locale,
            true,
        );
        cmp_with_external("004-sha-stdin1", "shasum", Some("hello\n"), locale, true);
        cmp_with_external(
            "004-sha-stdin256",
            "shasum -a 256",
            Some("hello\n"),
            locale,
            true,
        );
        cmp_with_external(
            "004-sha-miss",
            "shasum no_such_file.txt",
            None,
            locale,
            true,
        );
    }
}

#[test]
fn issue_004_timeout_in_process() {
    let has_sys_timeout = std::path::Path::new("/usr/bin/timeout").exists()
        || std::path::Path::new("/bin/timeout").exists();
    for locale in ["C", "en_US.UTF-8"] {
        cmp_with_external(
            "004-timeout-ok",
            "timeout 5 echo hello",
            None,
            locale,
            has_sys_timeout,
        );
        cmp_with_external(
            "004-timeout-exp",
            "timeout 0.05 sleep 5",
            None,
            locale,
            has_sys_timeout,
        );
    }
}

#[test]
fn issue_009_forkless_pipeline_fusion_parity() {
    let cases = [
        "grep foo f.txt | head -n 1",
        "grep line big.txt | head -n 5",
        "cat big.txt | head -n 5",
        "grep foo f.txt | cut -d' ' -f1",
        "grep line big.txt | grep '10' | head -n 3",
        "ls | head -n 3",
        "cat f.txt | wc -l",
        "grep foo f.txt | wc -l",
        "cat missing_file_xyz | head -n 2",
        "set -o pipefail; cat missing_file_xyz | head -n 2",
        "set -o pipefail; grep nonexistent f.txt | head -n 2",
        "set -o pipefail; grep line big.txt | head -n 5",
    ];
    for locale in ["C", "en_US.UTF-8"] {
        for (idx, script) in cases.iter().enumerate() {
            cmp_with_external(&format!("009-pipe-{idx}"), script, None, locale, false);
        }
    }

    // Verify forkless fusion actually fires for the core shapes
    let fx = Fixture::new("009-fuse-trace");
    let trace = fx.dir.join("fuse.trace");
    for script in [
        "grep foo f.txt | head -n 1",
        "cat big.txt | head -n 5",
        "grep foo f.txt | cut -d' ' -f1",
        "grep line big.txt | grep '10' | head -n 3",
        "ls | head -n 3",
        "grep foo f.txt | wc -l",
    ] {
        let _ = std::fs::remove_file(&trace);
        let o = run_in(
            &fx.dir,
            RUSH,
            &["-c", script],
            None,
            &[("RUSH_FUSE_TRACE", trace.to_str().unwrap())],
        );
        assert_eq!(
            o.code, 0,
            "fused pipeline failed: `{script}` stderr={:?}",
            o.stderr
        );
        let t = std::fs::read_to_string(&trace).unwrap_or_default();
        assert!(
            t.starts_with("fused\t"),
            "expected forkless fusion for `{script}`, got trace={t:?}"
        );
    }
}
