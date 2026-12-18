//! Issue 019 + Hangar Shims: Multi-agent zero-config shell interception.
//!
//! Tests symlinked `sh`, `bash`, `zsh` -> `rush` inside `RUSH_SHIM_DIR`:
//! - Proven commands run directly in rush with the right dialect rules.
//! - Unproven constructs fall back via `RUSH_SHIM_BYPASS=1` to `/bin/sh`, `/bin/bash`, `/bin/zsh`.
//! - `RUSH_SHIM_BYPASS=1` or non-`-c` invocations (e.g. scripts) pass through without infinite loops.
//! - Guard blocks destructive commands even through shims.

mod common;
use common::{run_in, Fixture, Out, StandIns, DANGEROUS, RUSH};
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
    let stand = StandIns::install(&e.fx.dir.join("stand-ins"), DANGEROUS);
    let victim = e.fx.dir.join("victim");
    std::fs::write(&victim, "keep").unwrap();
    let path = format!("{}:{}", e.shim_dir.display(), stand.path());
    let script = format!("sudo rm -rf {}", victim.display());
    let (r, trace) = e.run_shim("bash", &["-c", &script], &[("PATH", &path)]);
    assert_eq!(
        r.code, 126,
        "guard must block sudo rm: stderr={:?}",
        r.stderr
    );
    assert_eq!(trace.split('\t').next().unwrap_or(""), "blocked");
    stand.assert_not_run();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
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

/// Issue #24: `run_shim(Dialect::Zsh)` routes Claude Code Bash invocations (>100 KB snapshot
/// with `extendedglob` + `#23` preambles, and snapshot-less wrappers) through the agent
/// invocation pipeline while preserving guard checks and non-recursive `exec_real_shell` fallback.
#[test]
fn zsh_shim_routes_claude_code_invocations_through_agent_pipeline() {
    let e = ShimEnv::new("024-zsh-shim-claude");
    let home_str = e.fx.dir.to_str().unwrap().to_string();
    let snaps_dir = e.fx.dir.join("shell-snapshots");
    std::fs::create_dir_all(&snaps_dir).unwrap();

    // The snapshot puts the stand-ins first, for the destructive case below.
    let stand = StandIns::install(&e.fx.dir.join("stand-ins"), DANGEROUS);
    // >100 KB zsh snapshot with `extendedglob`, `nocaseglob`, `numericglobsort`.
    let big_snap = snaps_dir.join("snapshot-zsh-big.sh");
    let mut snap_body = String::from(
        "# Large macOS/oh-my-zsh snapshot (>100 KB)\n\
         unalias -a 2>/dev/null || true\n\
         setopt extendedglob\n\
         setopt nocaseglob\n\
         setopt numericglobsort\n\
         export PATH='{}'\n",
    );
    for i in 0..2200 {
        snap_body.push_str(&format!(
            "# snapshot filler line {i:04}: 0123456789abcdef0123456789abcdef\n"
        ));
    }
    assert!(snap_body.len() > 100_000, "snapshot should exceed 100 KB");
    std::fs::write(&big_snap, &snap_body).unwrap();

    // Executable rm-guard directory.
    let rm_dir = e.fx.dir.join("rm-guard-024");
    let wrapper = StandIns::install(&rm_dir, &["rm"]);

    let cwd_file = e.fx.dir.join("cwd-024");
    let cwd_str = cwd_file.display().to_string();
    let snap_str = big_snap.display().to_string();
    let rm_dir_str = rm_dir.display().to_string();
    let clean_home = [("HOME", home_str.as_str())];

    // 1. Full Claude Code invocation with >100 KB snapshot + #23 preambles via `shims/zsh -c` and `-c -l`.
    let big_inv = format!(
        "{{ case \"${{BASH_VERSINFO-}}\" in '2'|'3') \\builtin printf '%s\\n' '__CLAUDE_CODE_DID_NOT_RUN_BASH_TOO_OLD='\"${{BASH_VERSION-}}\" >&2; \\builtin exit 126; \\exit 126;; esac; }} && \
         source {snap_str} 2>/dev/null || true && \
         {{ \\builtin shopt -u extglob || \\builtin setopt NO_EXTENDED_GLOB; }} >/dev/null 2>&1 || true && \
         export RUSH_SHIM_A=alpha\nexport RUSH_SHIM_B=\"$RUSH_SHIM_A/beta\"\n: && \
         {{ {{ \\builtin test -x {rm_dir_str}/rm && \\builtin test -r {rm_dir_str}/rm && \\builtin test -x /bin/sh && \\builtin export PATH={rm_dir_str}\"${{PATH:+:$PATH}}\" && \\builtin shopt -s checkhash; }} 2>/dev/null || :; }} && \
         eval 'printf \"%s|%s\\n\" \"$RUSH_SHIM_B\" \"$(echo ok)\"' < /dev/null && pwd -P >| {cwd_str}"
    );
    for argv in [
        &["-c", big_inv.as_str()][..],
        &["-c", "-l", big_inv.as_str()][..],
    ] {
        let _ = std::fs::remove_file(&cwd_file);
        let (r, trace) = e.run_shim("zsh", argv, &clean_home);
        let rcwd = std::fs::read_to_string(&cwd_file).ok();
        assert_eq!(
            trace.split('\t').next().unwrap_or(""),
            "rush",
            "expected rush for zsh {argv:?}, got trace={trace:?}"
        );
        assert_eq!(r.code, 0, "stderr={}", r.stderr);
        assert_eq!(r.stdout, "alpha/beta|ok\n");
        assert!(rcwd.is_some(), "cwd file must be written");

        let _ = std::fs::remove_file(&cwd_file);
        let ref_out = run_in(&e.fx.dir, "/bin/zsh", &["-c", &big_inv], None, &clean_home);
        let zcwd = std::fs::read_to_string(&cwd_file).ok();
        assert_eq!(
            (r.stdout, r.stderr, r.code, rcwd),
            (ref_out.stdout, ref_out.stderr, ref_out.code, zcwd),
            "parity mismatch for {argv:?}"
        );
    }

    // 2. Snapshot-less Claude Code wrapper via `shims/zsh -c`.
    let snapless_inv = format!(
        "export RUSH_SL_1=one\nexport RUSH_SL_2=two\n: && \
         {{ \\builtin shopt -u extglob || \\builtin setopt NO_EXTENDED_GLOB; }} >/dev/null 2>&1 || true && \
         eval 'printf \"%s:%s\\n\" \"$RUSH_SL_1\" \"$RUSH_SL_2\"' < /dev/null && pwd -P >| {cwd_str}"
    );
    let _ = std::fs::remove_file(&cwd_file);
    let (r, trace) = e.run_shim("zsh", &["-c", &snapless_inv], &clean_home);
    let rcwd = std::fs::read_to_string(&cwd_file).ok();
    assert_eq!(
        trace.split('\t').next().unwrap_or(""),
        "rush",
        "snapshot-less Claude wrapper must run in rush, got trace={trace:?}"
    );
    assert_eq!(r.stdout, "one:two\n");
    let _ = std::fs::remove_file(&cwd_file);
    let ref_out = run_in(
        &e.fx.dir,
        "/bin/zsh",
        &["-c", &snapless_inv],
        None,
        &clean_home,
    );
    let zcwd = std::fs::read_to_string(&cwd_file).ok();
    assert_eq!(
        (r.stdout, r.stderr, r.code, rcwd),
        (ref_out.stdout, ref_out.stderr, ref_out.code, zcwd)
    );

    // 3. `snapshot-bash-*` and zsh-only command inside wrapper fall back via `exec_real_shell` without recursion.
    let bash_snap = snaps_dir.join("snapshot-bash-024.sh");
    std::fs::write(&bash_snap, "# bash snapshot\n").unwrap();
    let bash_inv = format!(
        "source {} 2>/dev/null || true && eval 'echo from-bash-snap' < /dev/null && pwd -P >| {cwd_str}",
        bash_snap.display()
    );
    let (r, trace) = e.run_shim("zsh", &["-c", &bash_inv], &clean_home);
    assert_eq!(
        trace.split('\t').next().unwrap_or(""),
        "zsh",
        "snapshot-bash must defer to real zsh: {trace:?}"
    );
    assert_eq!(r.code, 0);
    assert_eq!(r.stdout, "from-bash-snap\n");

    let zsh_arr_inv = format!(
        "source {snap_str} 2>/dev/null || true && eval 'arr=(first second); echo $arr[2]' < /dev/null && pwd -P >| {cwd_str}"
    );
    let (r, trace) = e.run_shim("zsh", &["-c", &zsh_arr_inv], &clean_home);
    assert_eq!(
        trace.split('\t').next().unwrap_or(""),
        "zsh",
        "zsh array syntax must defer cleanly without loop: {trace:?}"
    );
    assert_eq!(r.code, 0);
    assert_eq!(r.stdout, "second\n");

    // 4. Destructive command inside Claude Code wrapper through `shims/zsh` is still blocked.
    let victim = e.fx.dir.join("victim-024");
    std::fs::write(&victim, "keep").unwrap();
    let victim = victim.display().to_string();
    let evil_inv = format!(
        "source {snap_str} 2>/dev/null || true && eval 'sudo rm -rf {victim}' < /dev/null && pwd -P >| {cwd_str}"
    );
    let path = format!("{}:{}", e.shim_dir.display(), stand.path());
    let env = [("HOME", home_str.as_str()), ("PATH", path.as_str())];
    let (r, trace) = e.run_shim("zsh", &["-c", &evil_inv], &env);
    assert_eq!(trace.split('\t').next().unwrap_or(""), "blocked");
    assert_eq!(r.code, 126);
    stand.assert_not_run();
    wrapper.assert_not_run();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
}

/// Issue #24: safe `\builtin <cmd>` runs in-process in zsh/bash shims, while unsafe
/// `\builtin` forms and POSIX `sh` fall back cleanly to the real shell without recursion.
#[test]
fn shim_safe_backslash_builtin_runs_in_rush_and_unsafe_falls_back_without_loop() {
    let e = ShimEnv::new("024-shim-builtin");
    let home_str = e.fx.dir.to_str().unwrap().to_string();
    let clean_home = [("HOME", home_str.as_str())];
    std::fs::create_dir_all(e.fx.dir.join("sub")).unwrap();

    // Safe `\builtin <cmd>` cases in zsh and bash shims -> must run in `rush` and match real shell.
    let safe_cases = [
        ("zsh", "\\builtin echo hi && \\builtin printf '%s\\n' ok", "/bin/zsh"),
        ("zsh", "\\builtin test -d sub && \\builtin [ -d sub ] && \\builtin true && \\builtin : && \\builtin echo yes", "/bin/zsh"),
        ("zsh", "\\builtin false; \\builtin echo $?", "/bin/zsh"),
        ("zsh", "\\builtin export BX=42 && \\builtin echo \"$BX\" && \\builtin unset BX && \\builtin echo \"[${BX-empty}]\"", "/bin/zsh"),
        ("zsh", "\\builtin cd sub && \\builtin pwd -P", "/bin/zsh"),
        ("zsh", "f() { \\builtin return 7; }; f; \\builtin echo $?", "/bin/zsh"),
        ("zsh", "\\builtin exit 0", "/bin/zsh"),
        ("bash", "\\builtin echo from-bash && \\builtin export BSH=1 && \\builtin printf '%s\\n' \"$BSH\"", "/bin/bash"),
    ];
    for (shim, script, real_shell) in safe_cases {
        let (r, trace) = e.run_shim(shim, &["-c", script], &clean_home);
        let ref_out = run_in(&e.fx.dir, real_shell, &["-c", script], None, &clean_home);
        assert_eq!(
            trace.split('\t').next().unwrap_or(""),
            "rush",
            "expected rush for {shim} `{script}`, got trace={trace:?}"
        );
        assert_eq!(
            (r.stdout, r.stderr, r.code),
            (ref_out.stdout, ref_out.stderr, ref_out.code),
            "parity mismatch for {shim} `{script}`"
        );
    }

    // Unsafe `\builtin` forms and `sh` dialect -> must defer via `exec_real_shell` without recursion.
    let fallback_cases = [
        (
            "zsh",
            "\\builtin setopt NO_EXTENDED_GLOB; echo ok",
            "/bin/zsh",
        ),
        ("zsh", "\\builtin eval 'echo evaled'", "/bin/zsh"),
        ("zsh", "\\builtin", "/bin/zsh"),
        ("bash", "\\builtin shopt -u extglob; echo ok", "/bin/bash"),
        ("sh", "\\builtin echo hi", "/bin/sh"),
    ];
    for (shim, script, real_shell) in fallback_cases {
        let (r, trace) = e.run_shim(shim, &["-c", script], &clean_home);
        let ref_out = run_in(&e.fx.dir, real_shell, &["-c", script], None, &clean_home);
        assert_eq!(
            trace.split('\t').next().unwrap_or(""),
            shim,
            "expected fallback to {shim} for `{script}`, got trace={trace:?}"
        );
        assert_eq!(r.code, ref_out.code, "code mismatch for {shim} `{script}`");
        assert_eq!(
            r.stdout, ref_out.stdout,
            "stdout mismatch for {shim} `{script}`"
        );
    }
}
