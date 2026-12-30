//! Comprehensive differential tests for Issue 006 (`jq` subset + `gh --jq`).
//!
//! Compares in-process `jq` against the external `jq` binary (via `/bin/sh`)
//! on stdout, stderr, and exit status across `LC_ALL=C` and `LC_ALL=en_US.UTF-8`,
//! verifies `RUSH_TOOL_STRICT=1` in-process vs fallback boundaries, and tests
//! `gh ... --json ... --jq ...` against a localhost mock GitHub API server.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::{run_in, Fixture, RUSH};

struct JqCase {
    script: &'static str,
    stdin: &'static str,
}

const PARITY_CASES: &[JqCase] = &[
    // Basic identity, field access, missing keys, quoted keys, chaining
    JqCase {
        script: "jq '.'",
        stdin: r#"{"b":1,"a":2,"c":{"z":true,"y":null}}"#,
    },
    JqCase {
        script: "jq -c '.'",
        stdin: r#"{"b":1,"a":2,"c":[],"d":{},"e":[1,{"x":true}]}"#,
    },
    JqCase {
        script: "jq '.a'",
        stdin: r#"{"a":42,"b":99}"#,
    },
    JqCase {
        script: "jq '.missing'",
        stdin: r#"{"a":42}"#,
    },
    JqCase {
        script: "jq '.a.b.c'",
        stdin: r#"{"a":{"b":{"c":"deep"}}}"#,
    },
    JqCase {
        script: "jq '.a.b.missing'",
        stdin: r#"{"a":{"b":{"c":"deep"}}}"#,
    },
    JqCase {
        script: "jq '.a.b'",
        stdin: "null",
    },
    JqCase {
        script: r#"jq '."foo-bar"."a.b"'"#,
        stdin: r#"{"foo-bar":{"a.b":123}}"#,
    },
    JqCase {
        script: r#"jq '.["foo-bar"]'"#,
        stdin: r#"{"foo-bar":"ok"}"#,
    },
    JqCase {
        script: "jq '.type, .length, .first'",
        stdin: r#"{"type":"t","length":5,"first":true}"#,
    },
    // Default filter (no filter arg)
    JqCase {
        script: "jq",
        stdin: r#"{"k":"v"}"#,
    },
    JqCase {
        script: "jq -c",
        stdin: r#"{"k":"v"}"#,
    },
    // Duplicate keys (first-seen order preserved, last value wins)
    JqCase {
        script: "jq -c '.'",
        stdin: r#"{"b":1,"a":2,"b":3}"#,
    },
    // Exact number representation & decNumberToString parity
    JqCase {
        script: "jq -c '.'",
        stdin: "[1,1.0,1.00,-0,-0.0,1.500,1e0,1e1,1e5,1E+5,1e-5,1e-6,1e-7,0.000001,0.0000001,-0.0000001,1.2e3,100e-2,1234567890123456789012345]",
    },
    JqCase {
        script: "jq -c '1 == 1.0, -0 == 0, 1e5 == 100000, 1.2 > 1.19'",
        stdin: "null",
    },
    JqCase {
        script: "jq -c 'unique'",
        stdin: "[1.0, 1, 2]",
    },
    JqCase {
        script: "jq -c 'unique'",
        stdin: "[1, 1.0, 2]",
    },
    // Unicode & string escaping
    JqCase {
        script: "jq -c '.'",
        stdin: r#""a\/b\n\t\b\f\r\u0000\u001f\u007f\u4e2d\ud83d\ude00""#,
    },
    JqCase {
        script: "jq -r '.'",
        stdin: r#""hello\n中文😀\tworld""#,
    },
    JqCase {
        script: "jq -c 'length'",
        stdin: r#""中文😀""#,
    },
    JqCase {
        script: "jq -c '.'",
        stdin: r#"{"中文":"值","emoji":"🚀","ctrl":"\u0001\u001f\u007f"}"#,
    },
    // Flags: -r, -c, -S, -e, -n, combined flags, long flags
    JqCase {
        script: "jq -r '.a'",
        stdin: r#"{"a":"raw text"}"#,
    },
    JqCase {
        script: "jq -r '.'",
        stdin: r#"{"a":1}"#,
    },
    JqCase {
        script: "jq -rc '.'",
        stdin: r#"{"a":1}"#,
    },
    JqCase {
        script: "jq --raw-output --compact-output '.[]'",
        stdin: r#"["hello",1,true,{"x":2}]"#,
    },
    JqCase {
        script: "jq -Sc '.'",
        stdin: r#"{"b":1,"a":2,"c":{"z":1,"a":2}}"#,
    },
    JqCase {
        script: "jq --sort-keys '.'",
        stdin: r#"{"z":1,"a":2}"#,
    },
    JqCase {
        script: "jq -n '[1, 2, 3] | length'",
        stdin: "",
    },
    JqCase {
        script: "jq -nc '{a: 1, b: true}'",
        stdin: "",
    },
    // Exit status (-e / --exit-status)
    JqCase {
        script: "jq -e '.'",
        stdin: "true",
    },
    JqCase {
        script: "jq -e '.'",
        stdin: "false",
    },
    JqCase {
        script: "jq -e '.'",
        stdin: "null",
    },
    JqCase {
        script: "jq -e '.'",
        stdin: "0",
    },
    JqCase {
        script: "jq -e '.'",
        stdin: r#""""#,
    },
    JqCase {
        script: "jq -e 'empty'",
        stdin: "1",
    },
    JqCase {
        script: "jq -e '.'",
        stdin: "",
    },
    JqCase {
        script: "jq -re '.a'",
        stdin: r#"{"a":"ok"}"#,
    },
    JqCase {
        script: "jq -re '.missing'",
        stdin: r#"{"a":"ok"}"#,
    },
    // Indexing, negative indexing, slicing, iteration, optional `?`
    JqCase {
        script: "jq -c '.[0], .[-1], .[5], .[-5]'",
        stdin: "[10,20,30]",
    },
    JqCase {
        script: "jq -c '.[1:3], .[:2], .[-2:], .[2:]'",
        stdin: "[10,20,30,40]",
    },
    JqCase {
        script: "jq -c '.[1:3]'",
        stdin: r#""abcdef""#,
    },
    JqCase {
        script: "jq -c '.items[].name'",
        stdin: r#"{"items":[{"name":"a"},{"name":"b"}]}"#,
    },
    JqCase {
        script: "jq -c '.[]'",
        stdin: r#"{"b":2,"a":1}"#,
    },
    JqCase {
        script: "jq -c '.a?, .[0]?, .[]?'",
        stdin: "42",
    },
    // Builtins: length, keys, keys_unsorted, values, type, empty, not
    JqCase {
        script: "jq -c 'length'",
        stdin: "[1,2,3]",
    },
    JqCase {
        script: "jq -c 'length'",
        stdin: r#"{"a":1,"b":2}"#,
    },
    JqCase {
        script: "jq -c 'length'",
        stdin: "null",
    },
    JqCase {
        script: "jq -c 'length'",
        stdin: "-42",
    },
    JqCase {
        script: "jq -c 'length'",
        stdin: "-1.50",
    },
    JqCase {
        script: "jq -c 'length'",
        stdin: "-0.0",
    },
    JqCase {
        script: "jq -c 'keys'",
        stdin: r#"{"b":1,"a":2}"#,
    },
    JqCase {
        script: "jq -c 'keys_unsorted'",
        stdin: r#"{"b":1,"a":2}"#,
    },
    JqCase {
        script: "jq -c 'keys'",
        stdin: "[10,20,30]",
    },
    JqCase {
        script: "jq -c '.[] | values'",
        stdin: "[1,null,2,false,null,0]",
    },
    JqCase {
        script: "jq -c '.[] | type'",
        stdin: r#"[null,true,1.5,"s",[],{}]"#,
    },
    JqCase {
        script: "jq -c '.[] | not'",
        stdin: r#"[false,null,true,0,"",[],{}]"#,
    },
    // first, last, reverse, unique, add, has
    JqCase {
        script: "jq -c 'first, last'",
        stdin: "[10,20,30]",
    },
    JqCase {
        script: "jq -c 'first, last'",
        stdin: "[]",
    },
    JqCase {
        script: "jq -c 'first(.[] | select(. > 2)), last(.[] | select(. < 4))'",
        stdin: "[1,2,3,4]",
    },
    JqCase {
        script: "jq -c 'first(empty)'",
        stdin: "null",
    },
    JqCase {
        script: "jq -c 'reverse'",
        stdin: "[1,2,3]",
    },
    JqCase {
        script: "jq -c 'unique'",
        stdin: r#"[3,1,2,1,"a",null,true,false,[1],{}]"#,
    },
    JqCase {
        script: "jq -c 'add'",
        stdin: "[1,2,3]",
    },
    JqCase {
        script: "jq -c 'add'",
        stdin: "[1.0,2.0]",
    },
    JqCase {
        script: "jq -c 'add'",
        stdin: "[0.1,0.2]",
    },
    JqCase {
        script: "jq -c 'add'",
        stdin: r#"["a",null,"b"]"#,
    },
    JqCase {
        script: "jq -c 'add'",
        stdin: "[[1],null,[2]]",
    },
    JqCase {
        script: "jq -c 'add'",
        stdin: r#"[{"a":1},{"b":2,"a":3}]"#,
    },
    JqCase {
        script: "jq -c 'add'",
        stdin: "[]",
    },
    JqCase {
        script: "jq -c 'add'",
        stdin: "[null,null]",
    },
    JqCase {
        script: r#"jq -c 'has("a"), has("b")'"#,
        stdin: r#"{"a":null}"#,
    },
    JqCase {
        script: "jq -c 'has(0), has(1), has(2), has(-1), has(1.5)'",
        stdin: "[10,20]",
    },
    // select, map, comparisons, and/or, alternative `//`
    JqCase {
        script: r#"jq -c '.[] | select(.score >= 80 and .active) | .name'"#,
        stdin: r#"[{"name":"a","score":90,"active":true},{"name":"b","score":70,"active":true},{"name":"c","score":95,"active":false}]"#,
    },
    JqCase {
        script: r#"jq -c '.[] | select(.k == "x" or .k == "z")'"#,
        stdin: r#"[{"k":"x"},{"k":"y"},{"k":"z"}]"#,
    },
    JqCase {
        script: "jq -c 'map(select(. > 2))'",
        stdin: "[1,2,3,4,5]",
    },
    JqCase {
        script: "jq -c 'map(.name)'",
        stdin: r#"[{"name":"a"},{"name":"b"}]"#,
    },
    JqCase {
        script: "jq -c 'map(.)'",
        stdin: r#"{"b":2,"a":1}"#,
    },
    JqCase {
        script: r#"jq -c '.a // .b // "def"'"#,
        stdin: r#"{"a":false,"b":null}"#,
    },
    JqCase {
        script: r#"jq -c '.a // .b // "def"'"#,
        stdin: r#"{"a":0,"b":1}"#,
    },
    JqCase {
        script: "jq -c '(null, 1, false, 2) // 9'",
        stdin: "null",
    },
    JqCase {
        script: "jq -c 'empty // 9'",
        stdin: "null",
    },
    // Array & object constructions
    JqCase {
        script: "jq -c '[.a, .b]'",
        stdin: r#"{"a":1,"b":2}"#,
    },
    JqCase {
        script: "jq -c '[]'",
        stdin: "null",
    },
    JqCase {
        script: "jq -c '{}'",
        stdin: "null",
    },
    JqCase {
        script: "jq -c '{a, b: .x}'",
        stdin: r#"{"a":1,"x":2}"#,
    },
    JqCase {
        script: "jq -c '{a: .x | length, b: .y}'",
        stdin: r#"{"x":"hello","y":3}"#,
    },
    JqCase {
        script: "jq -c '{a: (1, 2), b: 3}'",
        stdin: "null",
    },
    JqCase {
        script: "jq -c '{a:1,b:2} == {b:2,a:1}, {a:1} < {b:1}'",
        stdin: "null",
    },
    // Multi-document streams (NDJSON & adjacent)
    JqCase {
        script: "jq -c '.a'",
        stdin: "{\"a\":1}\n{\"a\":2}\n{\"a\":3}\n",
    },
    JqCase {
        script: "jq -c '.[]'",
        stdin: "[1][2]",
    },
    JqCase {
        script: "jq '.'",
        stdin: "",
    },
    // JSON parse errors (exact stdout, stderr, exit code 5)
    JqCase {
        script: "jq -c 'map(select(.n < 0))'",
        stdin: r#"[{"n":-11},{"n":23},{"n":-0.125}]"#,
    },
    JqCase {
        script: "jq -c 'unique'",
        stdin: "[10, -2, 5, -2, 3, -12]",
    },
    JqCase { script: "jq '.'", stdin: "{bad\n" },
    JqCase { script: "jq '.'", stdin: "true\nbad\n" },
    JqCase { script: "jq '.'", stdin: "tr\n" },
    JqCase { script: "jq '.'", stdin: "truez\n" },
    JqCase { script: "jq '.'", stdin: "[2e+\n" },
    JqCase {
        script: "jq '.'",
        stdin: "{",
    },
    JqCase {
        script: "jq '.'",
        stdin: "}",
    },
    JqCase {
        script: "jq '.'",
        stdin: "]",
    },
    JqCase {
        script: "jq '.'",
        stdin: "[1,]",
    },
    JqCase {
        script: "jq '.'",
        stdin: r#"{"a":}"#,
    },
    JqCase {
        script: "jq '.'",
        stdin: r#"{"a":1"#,
    },
    JqCase {
        script: "jq '.'",
        stdin: "[1 2]",
    },
    JqCase {
        script: "jq '.'",
        stdin: "[1 234]",
    },
    JqCase {
        script: "jq '.'",
        stdin: r#"{"a" 123}"#,
    },
    JqCase {
        script: "jq '.'",
        stdin: "tru",
    },
    JqCase {
        script: "jq '.'",
        stdin: r#""unterm"#,
    },
    JqCase {
        script: "jq '.'",
        stdin: r#""abc\x""#,
    },
    JqCase {
        script: "jq '.'",
        stdin: r#""abc\xdef""#,
    },
    JqCase {
        script: "jq '.'",
        stdin: "1e",
    },
    JqCase {
        script: "jq '.'",
        stdin: "123 bad",
    },
    // Runtime errors (exact stderr & exit code 5)
    JqCase {
        script: "jq '.a'",
        stdin: "1",
    },
    JqCase {
        script: "jq '.a'",
        stdin: "1\n",
    },
    JqCase {
        script: "jq '.[0]'",
        stdin: r#"{"a":1}"#,
    },
    JqCase {
        script: "jq '.[]'",
        stdin: "1",
    },
    JqCase {
        script: "jq 'length'",
        stdin: "true",
    },
    JqCase {
        script: "jq 'keys'",
        stdin: "1",
    },
    JqCase {
        script: "jq 'add'",
        stdin: r#"[1,"a"]"#,
    },
    JqCase {
        script: "jq 'reverse'",
        stdin: "1",
    },
    JqCase {
        script: "jq 'unique'",
        stdin: "1",
    },
    JqCase {
        script: r#"jq 'has("a")'"#,
        stdin: "1",
    },
];

fn has_real_jq() -> bool {
    common::command("jq")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn jq_differential_parity_c_and_utf8_locales() {
    if !has_real_jq() {
        common::skipped("real jq not found in PATH");
        return;
    }

    for locale in ["C", "en_US.UTF-8"] {
        let env = [("LC_ALL", locale)];
        let mut failures = Vec::new();
        for case in PARITY_CASES {
            let fa = Fixture::new("jq-a");
            let fb = Fixture::new("jq-b");
            let a = run_in(&fa.dir, RUSH, &["-c", case.script], Some(case.stdin), &env);
            let b = run_in(
                &fb.dir,
                "/bin/sh",
                &["-c", case.script],
                Some(case.stdin),
                &env,
            );
            if a.stdout != b.stdout || a.stderr != b.stderr || a.code != b.code {
                failures.push(format!(
                    "[{locale}] script={} stdin={:?}\n  rush: code={} stdout={:?} stderr={:?}\n  jq:   code={} stdout={:?} stderr={:?}",
                    case.script, case.stdin, a.code, a.stdout, a.stderr, b.code, b.stdout, b.stderr
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "[{locale}] {} of {} jq cases differ:\n{}",
            failures.len(),
            PARITY_CASES.len(),
            failures.join("\n")
        );
    }
}

#[test]
fn jq_deep_nesting_and_files_parity() {
    if !has_real_jq() {
        common::skipped("real jq not found in PATH");
        return;
    }

    let fa = Fixture::new("jq-deep-a");
    let fb = Fixture::new("jq-deep-b");

    // Depth 200 & 256 succeed; depth 257 fails with exact jq error!
    for depth in [200usize, 256, 257] {
        let mut doc = String::with_capacity(depth * 2 + 1);
        for _ in 0..depth {
            doc.push('[');
        }
        doc.push('1');
        for _ in 0..depth {
            doc.push(']');
        }
        let a = run_in(&fa.dir, RUSH, &["-c", "jq -c '.'"], Some(&doc), &[]);
        let b = run_in(&fb.dir, "/bin/sh", &["-c", "jq -c '.'"], Some(&doc), &[]);
        assert_eq!(
            (a.stdout, a.stderr, a.code),
            (b.stdout, b.stderr, b.code),
            "depth {depth} mismatch"
        );
    }

    // Files: single, multiple, stdin `-`, missing file, pipeline & cmdsubst
    for f in [&fa, &fb] {
        std::fs::write(f.dir.join("a.json"), "{\"x\":1}\n").unwrap();
        std::fs::write(f.dir.join("b.json"), "{\"x\":2}\n").unwrap();
    }
    let file_scripts = [
        "jq -c '.x' a.json",
        "jq -c '.x' a.json b.json",
        "jq -c '.x' a.json - b.json",
        "jq '.x' nonexistent_xyz.json",
        "jq -r '.x' a.json | wc -l",
        "v=$(jq -r '.x' a.json); echo \"v=$v\"",
    ];
    for s in file_scripts {
        let a = run_in(&fa.dir, RUSH, &["-c", s], Some("{\"x\":99}\n"), &[]);
        let b = run_in(&fb.dir, "/bin/sh", &["-c", s], Some("{\"x\":99}\n"), &[]);
        assert_eq!(
            (a.stdout, a.stderr, a.code),
            (b.stdout, b.stderr, b.code),
            "file script: {s}"
        );
    }
}

#[test]
fn jq_strict_in_process_and_transparent_fallback() {
    if !has_real_jq() {
        common::skipped("real jq not found in PATH");
        return;
    }

    let f = Fixture::new("jq-strict");

    // Proven subset forms MUST run in-process (never exit 125 under RUSH_TOOL_STRICT=1)
    let in_proc_cases = [
        ("jq '.'", r#"{"a":1}"#),
        ("jq -r '.a'", r#"{"a":"hi"}"#),
        (
            "jq -rc '.items[] | select(.n > 1) | .k'",
            r#"{"items":[{"n":1,"k":"a"},{"n":2,"k":"b"}]}"#,
        ),
        ("jq -Sc 'map({k: .a})'", r#"[{"a":1}]"#),
        ("jq -e '.ok'", r#"{"ok":true}"#),
        ("jq -n '[1,2,3] | reverse | unique | add'", ""),
        ("jq -c '.a // .b'", r#"{"a":null,"b":42}"#),
        (
            r#"jq -c 'has("a"), keys, keys_unsorted, length, type, first, last'"#,
            r#"{"a":1}"#,
        ),
    ];
    for (script, inp) in in_proc_cases {
        let res = run_in(
            &f.dir,
            RUSH,
            &["-c", script],
            Some(inp),
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert!(
            res.code != 125 && !res.stderr.contains("not an in-process form"),
            "expected in-process for `{script}`, got code={} stderr={:?}",
            res.code,
            res.stderr
        );
    }

    // Unsupported flags & syntax MUST return None (exit 125 under RUSH_TOOL_STRICT=1)
    // AND match real jq transparently when RUSH_TOOL_STRICT is unset!
    let fallback_cases = [
        ("jq -n", ""),
        ("jq -n '.' ignored.json", ""),
        ("jq '.[.index]'", "{}"),
        ("jq 'length-1'", "[]"),
        ("jq '.foo .bar .baz? missing'", "{}"),
        ("jq 'first(.items[]'", "{}"),
        ("jq 'last(.items[]'", "{}"),
        ("jq 'select'", "true"),
        ("jq 'select(.name'", "{}"),
        ("jq 'map'", "[]"),
        ("jq 'map(.name'", "[]"),
        ("jq 'has'", "{}"),
        ("jq 'has(\"key\"'", "{}"),
        ("jq --stream '.'", r#"{"a":1}"#),
        ("jq -s '.'", "1\n2\n"),
        ("jq --slurp '.'", "1\n2\n"),
        ("jq --arg k v '{($k): .}'", "1"),
        ("jq 'if . > 0 then \"pos\" else \"nonpos\" end'", "1"),
        ("jq 'reduce .[] as $x (0; . + $x)'", "[1,2,3]"),
        ("jq 'def dbl: . * 2; dbl'", "3"),
        ("jq -r '@base64'", r#""hello""#),
        ("jq '..'", r#"{"a":[1]}"#),
        ("jq '. + 1'", "1"),
        (r#"jq '"val=\(.a)"'"#, r#"{"a":1}"#),
    ];
    for (script, inp) in fallback_cases {
        let strict = run_in(
            &f.dir,
            RUSH,
            &["-c", script],
            Some(inp),
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert!(
            strict.code == 125 && strict.stderr.contains("not an in-process form"),
            "expected fallback (125) for `{script}`, got code={} stderr={:?}",
            strict.code,
            strict.stderr
        );

        // Without RUSH_TOOL_STRICT, fallback must match real jq identically!
        let a = run_in(&f.dir, RUSH, &["-c", script], Some(inp), &[]);
        let b = run_in(&f.dir, "/bin/sh", &["-c", script], Some(inp), &[]);
        assert_eq!(
            (a.stdout, a.stderr, a.code),
            (b.stdout, b.stderr, b.code),
            "fallback parity mismatch for `{script}`"
        );
    }
}

// ---------------------------------------------------------------------------
// `gh ... --json ... --jq ...` Integration Test via Mock GitHub Server
// ---------------------------------------------------------------------------

fn unique_dir() -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let mut template = b"/tmp/rd-jq-XXXXXX\0".to_vec();
    assert!(!unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) }.is_null());
    template.pop();
    PathBuf::from(std::ffi::OsString::from_vec(template))
}

struct DaemonGuard {
    child: Child,
    dir: PathBuf,
}

impl DaemonGuard {
    fn start(dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = common::command(RUSH);
        common::isolated(&mut cmd);
        cmd.args(["--daemon", "--dir"])
            .arg(dir)
            .args(["--gate-limit", "4"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            // no `gh` on PATH: the daemon and the client never start the real one
            .env("PATH", "/usr/bin:/bin");
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn rush --daemon");
        let sock = dir.join("rpc.sock");
        let fifo = dir.join("rpc.fifo");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if (sock.exists() && UnixStream::connect(&sock).is_ok()) || fifo.exists() {
                let guard = DaemonGuard {
                    child,
                    dir: dir.to_path_buf(),
                };
                let resp = guard.rpc("{\"op\":\"status\"}");
                if resp.contains("\"ok\":true") {
                    return guard;
                }
                panic!("isolated daemon did not answer status: {resp}");
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("rush --daemon did not start in time");
    }

    fn rpc(&self, req_line: &str) -> String {
        if let Ok(mut stream) = UnixStream::connect(self.dir.join("rpc.sock")) {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream.write_all(req_line.as_bytes()).unwrap();
            stream.write_all(b"\n").unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            return line;
        }
        static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let reply_name = format!("reply-jqtest-{}-{seq}.fifo", std::process::id());
        let reply_path = self.dir.join(&reply_name);
        let c_reply = std::ffi::CString::new(reply_path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_reply.as_ptr(), 0o600) }, 0);
        let rfd = unsafe {
            libc::open(
                c_reply.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        assert!(rfd >= 0);

        let trimmed = req_line.trim();
        let injected = format!(
            "{},\"reply\":\"{}\"}}\n",
            trimmed.trim_end_matches('}'),
            reply_name
        );
        let c_rpc = std::ffi::CString::new(self.dir.join("rpc.fifo").to_str().unwrap()).unwrap();
        let wfd = unsafe {
            libc::open(
                c_rpc.as_ptr(),
                libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        assert!(wfd >= 0);
        let wrote = unsafe {
            libc::write(
                wfd,
                injected.as_ptr() as *const libc::c_void,
                injected.len(),
            )
        };
        unsafe { libc::close(wfd) };
        assert_eq!(wrote as usize, injected.len());

        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let n = unsafe { libc::read(rfd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n > 0 {
                let chunk = &buf[..n as usize];
                if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                    out.extend_from_slice(&chunk[..pos]);
                    break;
                }
                out.extend_from_slice(chunk);
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        unsafe { libc::close(rfd) };
        let _ = std::fs::remove_file(&reply_path);
        String::from_utf8(out).unwrap()
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

#[test]
fn gh_json_jq_integration_against_mock_server() {
    let loopback_listener = TcpListener::bind("127.0.0.1:0").ok().filter(|l| {
        let addr = l.local_addr().ok();
        addr.is_some_and(|a| std::net::TcpStream::connect(a).is_ok())
    });
    let Some(listener) = loopback_listener else {
        common::skipped("loopback TCP blocked by sandbox");
        return;
    };

    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let base_url = format!("http://{addr}");
    let base_url_bg = base_url.clone();

    let server = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let (status, extra_hdr, body) = match (method, path) {
                        ("GET", "/repos/acme/demo/issues/42") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"{"number":42,"title":"Fix jq bug","state":"open","html_url":"https://github.com/acme/demo/issues/42","user":{"login":"alice"},"labels":[{"name":"bug","color":"f00"}]}"#.to_string(),
                        ),
                        ("GET", p) if p.starts_with("/repos/acme/demo/issues") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"[{"number":1,"title":"Alpha","state":"open","html_url":"https://github.com/acme/demo/issues/1","user":{"login":"bob"},"labels":[]},{"number":3,"title":"Beta","state":"open","html_url":"https://github.com/acme/demo/issues/3","user":{"login":"carol"},"labels":[]}]"#.to_string(),
                        ),
                        ("GET", p) if p.starts_with("/repos/acme/demo/pulls") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"[{"number":7,"title":"Fast PR","state":"open","draft":false,"html_url":"https://github.com/acme/demo/pull/7","user":{"login":"carol"},"base":{"ref":"main"},"head":{"ref":"feat-jq","sha":"deadbeef"},"labels":[]}]"#.to_string(),
                        ),
                        ("GET", "/page1") => (
                            "200 OK",
                            format!(
                                "Content-Type: application/json\r\nLink: <{base_url_bg}/page2>; rel=\"next\"\r\n"
                            ),
                            "[10,20]".to_string(),
                        ),
                        ("GET", "/page2") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            "[30]".to_string(),
                        ),
                        ("POST", "/graphql") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"{"data":{"viewer":{"login":"alice"}}}"#.to_string(),
                        ),
                        _ => (
                            "404 Not Found",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"{"message":"Not Found"}"#.to_string(),
                        ),
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let root = unique_dir();
    let dir = root.join("daemon");
    let home = root.join("home");
    let tmp = root.join("tmp");
    let xdg = root.join("xdg");
    let config = root.join("gh");
    let trash = root.join("trash");
    for path in [&home, &tmp, &xdg, &config, &trash] {
        std::fs::create_dir(path).unwrap();
    }
    let client = common::mock::MockServer::start(|_| {
        common::mock::Reply::new("500 Internal Server Error", "unexpected client request")
    })
    .expect("isolated client endpoint");
    let daemon = DaemonGuard::start(
        &dir,
        &[
            ("HOME", home.to_str().unwrap()),
            ("TMPDIR", tmp.to_str().unwrap()),
            ("XDG_CONFIG_HOME", xdg.to_str().unwrap()),
            ("GH_CONFIG_DIR", config.to_str().unwrap()),
            ("RUSH_TRASH_DIR", trash.to_str().unwrap()),
            ("RUSH_GH_API_BASE", &base_url),
            ("RUSH_GLAB_API_BASE", &base_url),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ],
    );

    let run_gh = |script: &str| {
        let mut command = common::command(RUSH);
        common::isolated(&mut command);
        command
            .args(["-c", script])
            .current_dir(&root)
            .stdin(Stdio::null())
            .env("HOME", &home)
            .env("TMPDIR", &tmp)
            .env("XDG_CONFIG_HOME", &xdg)
            .env("GH_CONFIG_DIR", &config)
            .env("RUSH_TRASH_DIR", &trash)
            .env("RUSH_DAEMON_DIR", &dir)
            .env("RUSH_GH_API_BASE", &client.base_url)
            .env("RUSH_GLAB_API_BASE", &client.base_url)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("PATH", "/usr/bin:/bin")
            .env("GH_TOKEN", "ghp_MOCKTOKEN_JQ")
            .output()
            .unwrap()
    };

    // 1. `gh issue view ... --json ... --jq .title` (raw string output)
    let r1 = run_gh("gh issue view 42 --repo acme/demo --json number,title,state --jq .title");
    assert!(
        r1.status.success(),
        "r1 failed: {}",
        String::from_utf8_lossy(&r1.stderr)
    );
    assert_eq!(String::from_utf8(r1.stdout).unwrap(), "Fix jq bug\n");

    // 2. `gh issue view ... -q '.labels[0].name'`
    let r2 = run_gh("gh issue view 42 --repo acme/demo --json labels -q '.labels[0].name'");
    assert!(r2.status.success());
    assert_eq!(String::from_utf8(r2.stdout).unwrap(), "bug\n");

    // 3. `gh issue list ... --json ... --jq '.[].title'`
    let r3 = run_gh("gh issue list --repo acme/demo --json number,title --jq '.[].title'");
    assert!(r3.status.success());
    assert_eq!(String::from_utf8(r3.stdout).unwrap(), "Alpha\nBeta\n");

    // 4. `gh pr list ... --json ... --jq=...` with select + pipe
    let r4 = run_gh(
        "gh pr list --repo acme/demo --json number,title,headRefName --jq='.[] | select(.number == 7) | .headRefName'",
    );
    assert!(r4.status.success());
    assert_eq!(String::from_utf8(r4.stdout).unwrap(), "feat-jq\n");

    // 5. `gh api /page1 --paginate --jq '.[]'`
    let r5 = run_gh("gh api /page1 --paginate --jq '.[]'");
    assert!(r5.status.success());
    assert_eq!(String::from_utf8(r5.stdout).unwrap(), "10\n20\n30\n");

    // 6. `gh api graphql ... --jq '.data.viewer.login'`
    let r6 =
        run_gh("gh api graphql -f query='query { viewer { login } }' --jq '.data.viewer.login'");
    assert!(r6.status.success());
    assert_eq!(String::from_utf8(r6.stdout).unwrap(), "alice\n");

    // 7. Unsupported `--jq` filter on daemon RPC must return fallback:true!
    let fb = daemon.rpc(
        r#"{"op":"gh_read","kind":"issue_view","host":"github.com","repo":"acme/demo","number":"42","json_fields":"title","jq":"@base64"}"#,
    );
    assert!(
        fb.contains("\"fallback\":true"),
        "unsupported --jq must fallback: {fb}"
    );

    assert!(
        client.take_recorded().is_empty(),
        "read was repeated in the client"
    );
    drop(daemon);
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    let _ = std::fs::remove_dir_all(&root);
}
