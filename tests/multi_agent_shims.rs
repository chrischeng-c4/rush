//! Issue 019 + Hangar Shims: Multi-agent zero-config shell interception.
//!
//! Tests symlinked `sh`, `bash`, `zsh` -> `rush` inside `RUSH_SHIM_DIR`:
//! - Proven commands run directly in rush with the right dialect rules.
//! - Unproven constructs fall back via `RUSH_SHIM_BYPASS=1` to `/bin/sh`, `/bin/bash`, `/bin/zsh`.
//! - `RUSH_SHIM_BYPASS=1` or non-`-c` invocations (e.g. scripts) pass through without infinite loops.
//! - Guard blocks destructive commands even through shims.

mod common;
use common::{run_in, Fixture, Out, RUSH};
use std::os::unix::fs::symlink;
use std::path::PathBuf;

struct ShimEnv {
    fx: Fixture,
    shim_dir: PathBuf,
}

impl ShimEnv {
    fn new(name: &str) -> ShimEnv {
        let fx = Fixture::new(name);
        let shim_dir = fx.dir.join("shims");
        std::fs::create_dir_all(&shim_dir).unwrap();
        for s in ["sh", "bash", "zsh", "rush-agent"] {
            symlink(RUSH, shim_dir.join(s)).unwrap();
        }
        ShimEnv { fx, shim_dir }
    }

    fn path_with_shims(&self) -> String {
        format!("{}:/usr/bin:/bin", self.shim_dir.display())
    }

    fn trace_file(&self) -> PathBuf {
        self.fx.dir.join("shim-trace")
    }

    fn run_shim(&self, name: &str, args: &[&str], extra_env: &[(&str, &str)]) -> (Out, String) {
        let _ = std::fs::remove_file(self.trace_file());
        let trace = self.trace_file();
        let shim_bin = self.shim_dir.join(name);
        let path_val = self.path_with_shims();
        let shim_dir_s = self.shim_dir.to_string_lossy().to_string();
        let mut env = vec![
            ("PATH", path_val.as_str()),
            ("RUSH_SHIM_DIR", shim_dir_s.as_str()),
            ("RUSH_AGENT_TRACE", trace.to_str().unwrap()),
        ];
        env.extend_from_slice(extra_env);
        let o = run_in(&self.fx.dir, shim_bin.to_str().unwrap(), args, None, &env);
        let t = std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .trim_end()
            .to_string();
        (o, t)
    }
}

#[test]
fn proven_commands_run_in_rush_with_dialect_parity() {
    let e = ShimEnv::new("019-proven");
    let cases = [
        ("sh", &["-c", "x='a b'; printf '<%s>\\n' $x"][..], "/bin/sh"),
        (
            "bash",
            &["-c", "x='a b'; printf '<%s>\\n' $x"][..],
            "/bin/bash",
        ),
        (
            "bash",
            &["-lc", "x='a b'; printf '<%s>\\n' $x"][..],
            "/bin/bash",
        ),
        (
            "zsh",
            &["-c", "x='a b'; printf '<%s>\\n' $x"][..],
            "/bin/zsh",
        ),
        ("zsh", &["-lc", "echo hello world"][..], "/bin/zsh"),
        ("zsh", &["-c", "-l", "echo hello world"][..], "/bin/zsh"),
        ("zsh", &["-l", "-c", "echo hello world"][..], "/bin/zsh"),
        ("bash", &["-c", "-l", "echo hello world"][..], "/bin/bash"),
        ("bash", &["-c", "echo *.zzz"][..], "/bin/bash"),
        ("sh", &["-c", "echo *.zzz"][..], "/bin/sh"),
    ];
    for (shim, args, real_shell) in cases {
        let (r, trace) = e.run_shim(shim, args, &[]);
        let ref_out = run_in(&e.fx.dir, real_shell, args, None, &[]);
        assert_eq!(
            trace.split('\t').next().unwrap_or(""),
            "rush",
            "expected {shim} {args:?} to run in rush, got trace={trace:?}"
        );
        assert_eq!(r.code, ref_out.code, "code mismatch for {shim} {args:?}");
        assert_eq!(
            r.stdout, ref_out.stdout,
            "stdout mismatch for {shim} {args:?}"
        );
        assert_eq!(
            r.stderr, ref_out.stderr,
            "stderr mismatch for {shim} {args:?}"
        );
    }
}

#[test]
fn unproven_constructs_fallback_to_real_shell_without_loop() {
    let e = ShimEnv::new("019-fallback");
    let cases = [
        (
            "bash",
            &["-c", "a=(one two); echo ${a[1]}"][..],
            "/bin/bash",
        ),
        ("bash", &["-c", "echo {a,b,c}"][..], "/bin/bash"),
        ("zsh", &["-c", "a=(one two); echo $a[2]"][..], "/bin/zsh"),
        ("sh", &["-c", "cat <<< hi"][..], "/bin/sh"),
    ];
    for (shim, args, real_shell) in cases {
        let (r, trace) = e.run_shim(shim, args, &[]);
        let ref_out = run_in(&e.fx.dir, real_shell, args, None, &[]);
        assert_eq!(
            trace.split('\t').next().unwrap_or(""),
            shim,
            "expected {shim} {args:?} to fallback to {shim}, got trace={trace:?}"
        );
        assert_eq!(r.code, ref_out.code, "code mismatch for {shim} {args:?}");
        assert_eq!(
            r.stdout, ref_out.stdout,
            "stdout mismatch for {shim} {args:?}"
        );
    }
}

#[test]
fn bypass_env_and_non_c_scripts_pass_through_cleanly() {
    let e = ShimEnv::new("019-bypass");
    // RUSH_SHIM_BYPASS=1 must bypass rush and exec real shell directly
    let (r, trace) = e.run_shim(
        "bash",
        &["-c", "echo bypassed"],
        &[("RUSH_SHIM_BYPASS", "1")],
    );
    assert_eq!(r.code, 0);
    assert_eq!(r.stdout, "bypassed\n");
    assert_ne!(trace.split('\t').next().unwrap_or(""), "rush");

    // Script file (no -c) must pass through to real shell without infinite loop
    let script = e.fx.dir.join("hello.sh");
    std::fs::write(&script, "echo from-script\n").unwrap();
    let (r, _) = e.run_shim("sh", &[script.to_str().unwrap()], &[]);
    assert_eq!(r.code, 0);
    assert_eq!(r.stdout, "from-script\n");
}

#[test]
fn shim_runs_guard_on_destructive_commands() {
    let e = ShimEnv::new("019-guard");
    let (r, trace) = e.run_shim("bash", &["-c", "sudo rm -rf /"], &[]);
    assert_eq!(
        r.code, 126,
        "guard must block sudo rm -rf /: stderr={:?}",
        r.stderr
    );
    assert_eq!(trace.split('\t').next().unwrap_or(""), "blocked");
}

#[test]
fn shim_locale_parity_c_and_utf8() {
    let e = ShimEnv::new("010-locale");
    std::fs::write(e.fx.dir.join("a.txt"), "hello\n世界\nalpha\n").unwrap();
    std::fs::write(e.fx.dir.join("B.txt"), "beta\n").unwrap();
    let shell_shim = e.shim_dir.join("zsh").to_string_lossy().to_string();

    let cases = [
        ("zsh", &["-c", "echo *.txt; wc -l a.txt"][..], "/bin/zsh"),
        ("zsh", &["-lc", "printf '%s\\n' *.txt"][..], "/bin/zsh"),
        ("zsh", &["-l", "-c", "grep -n alpha a.txt"][..], "/bin/zsh"),
        (
            "bash",
            &["-c", "wc -l a.txt; grep -n alpha a.txt"][..],
            "/bin/bash",
        ),
        (
            "bash",
            &["-lc", "printf '%s\\n' hello 世界"][..],
            "/bin/bash",
        ),
        (
            "sh",
            &["-c", "wc -l a.txt; grep -n alpha a.txt"][..],
            "/bin/sh",
        ),
    ];

    for locale in ["C", "en_US.UTF-8"] {
        let extra = [
            ("LC_ALL", locale),
            ("LANG", locale),
            ("SHELL", shell_shim.as_str()),
        ];
        let ref_env = [("LC_ALL", locale), ("LANG", locale)];
        for (shim, args, real_shell) in cases {
            let (r, _) = e.run_shim(shim, args, &extra);
            let ref_out = run_in(&e.fx.dir, real_shell, args, None, &ref_env);
            assert_eq!(
                r.code, ref_out.code,
                "exit code mismatch for {shim} {args:?} under {locale}"
            );
            assert_eq!(
                r.stdout, ref_out.stdout,
                "stdout mismatch for {shim} {args:?} under {locale}"
            );
            assert_eq!(
                r.stderr, ref_out.stderr,
                "stderr mismatch for {shim} {args:?} under {locale}"
            );
        }
    }
}

/// Issue #14: `Dialect::Sh` shim `echo` with literal and non-literal arguments
/// runs in-process in `rush` and matches macOS `/bin/sh` byte-for-byte.
#[test]
fn sh_echo_non_literal_and_escape_parity() {
    let e = ShimEnv::new("014-sh-echo");
    let scripts = [
        "x=hello; echo \"$x\"",
        "x=-n; echo \"$x\" hi",
        "x=-n; echo $x",
        "x=-e; echo \"$x\" 'a\\nb'",
        "x=-E; echo \"$x\" 'a\\nb'",
        "x='a\\nb'; echo \"$x\"",
        "x='a\\\\b'; echo \"$x\"",
        "x='a\\tb\\rc\\a\\b\\f\\v'; echo \"$x\"",
        "x='before\\cafter'; echo \"$x\" tail",
        "x='\\0101\\01011\\x41\\x412\\xZZ\\e\\E\\u00e9\\101\\q\\\\'; echo \"$x\"",
        "x='\\0\\00\\08\\077\\0777\\0377\\x0\\x0g'; echo \"$x\"",
        "x=''; echo \"$x\"",
        "echo -n hi; echo -e 'a\\nb'; echo -E 'a\\nb'; echo 'a\\nb\\c'",
        "status=42; echo \"status=$status\"",
        "echo",
        "echo a 'b\\c' c",
    ];
    for locale in ["C", "en_US.UTF-8"] {
        let env = [("LC_ALL", locale), ("LANG", locale)];
        for script in scripts {
            let (r, trace) = e.run_shim("sh", &["-c", script], &env);
            let ref_out = run_in(&e.fx.dir, "/bin/sh", &["-c", script], None, &env);
            assert_eq!(
                trace.split('\t').next().unwrap_or(""),
                "rush",
                "[{locale}] expected sh `{script}` to run in rush, got trace={trace:?}"
            );
            assert_eq!(
                r.code, ref_out.code,
                "[{locale}] exit code mismatch for `{script}`"
            );
            assert_eq!(
                r.stdout, ref_out.stdout,
                "[{locale}] stdout mismatch for `{script}`"
            );
            assert_eq!(
                r.stderr, ref_out.stderr,
                "[{locale}] stderr mismatch for `{script}`"
            );
        }
    }
}

/// Issue #13: safe literal-path `source`/`.` scripts run in-process through `sh`/`zsh` shims
/// while zsh-only or missing sourced files defer cleanly to the real shell.
#[test]
fn shim_safe_literal_source_runs_in_rush_and_unsafe_falls_back() {
    let e = ShimEnv::new("013-shim-source");
    std::fs::write(e.fx.dir.join("env.sh"), "GREETING='hello from env'\n").unwrap();
    std::fs::write(e.fx.dir.join("zsh_arr.sh"), "a=(one two)\necho $a[2]\n").unwrap();

    for (shim, script, real_shell, want_route) in [
        ("sh", ". ./env.sh && echo \"$GREETING\"", "/bin/sh", "rush"),
        (
            "zsh",
            "source ./env.sh && echo \"$GREETING\"",
            "/bin/zsh",
            "rush",
        ),
        ("zsh", "source ./zsh_arr.sh", "/bin/zsh", "zsh"),
        (
            "sh",
            ". ./no_such_env.sh 2>/dev/null; echo $?",
            "/bin/sh",
            "sh",
        ),
    ] {
        let (r, trace) = e.run_shim(shim, &["-c", script], &[]);
        let ref_out = run_in(&e.fx.dir, real_shell, &["-c", script], None, &[]);
        assert_eq!(
            trace.split('\t').next().unwrap_or(""),
            want_route,
            "unexpected route for {shim} `{script}`: trace={trace:?}"
        );
        assert_eq!(r.code, ref_out.code, "code mismatch for {shim} `{script}`");
        assert_eq!(
            r.stdout, ref_out.stdout,
            "stdout mismatch for {shim} `{script}`"
        );
        assert_eq!(
            r.stderr, ref_out.stderr,
            "stderr mismatch for {shim} `{script}`"
        );
    }
}
