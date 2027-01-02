//! Issue 005: Differential parity, strict-mode, fallback, form-coverage, and
//! agent-guard tests for in-process `awk` and `xargs` subsets.

mod common;
use common::{run_in, Fixture, RUSH};
use std::path::PathBuf;

fn setup_extra_files(fx: &Fixture) {
    let w = |p: &str, text: &str| std::fs::write(fx.dir.join(p), text).unwrap();
    w(
        "cols.txt",
        "  alpha   beta\tgamma  \n\n   \none\none two\n1 2.500 007 1e10 -3.14\ncafé 日本語 42\n",
    );
    w("colon.txt", "a:b:c\n:x:\n::\n\nsingle\n");
    w("delim.txt", "a--b----c--\n\nx--y\n");
    w("tab.txt", "k1\tv1\tw1\nk2\tv2\nk3\n");
    w("nonl.txt", "first second third");
    w("slash.txt", "a/b 1\nc/d 2\nfoo bar 3\n");
    w("utf8.txt", "café\nfoo\nabcd\n");
    w("empty_line.txt", "\n");
    w("single_ws.txt", "  only  \n");
}

fn cmp_awk_xargs(name: &str, script: &str, stdin: Option<&str>, locale: &str, strict: bool) {
    let fa = Fixture::new(&format!("{name}-inproc"));
    let fb = Fixture::new(&format!("{name}-ext"));
    setup_extra_files(&fa);
    setup_extra_files(&fb);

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
        "[{locale}] exit code mismatch for `{script}`\n  inproc: code={} stdout={:?} stderr={:?}\n  ext:    code={} stdout={:?} stderr={:?}",
        a.code, a.stdout, a.stderr, b.code, b.stdout, b.stderr
    );
    assert_eq!(
        fix(&a.stdout, &fa),
        fix(&b.stdout, &fb),
        "[{locale}] stdout mismatch for `{script}`\n  inproc stderr={:?}\n  ext    stderr={:?}",
        a.stderr,
        b.stderr
    );
    assert_eq!(
        fix(&a.stderr, &fa),
        fix(&b.stderr, &fb),
        "[{locale}] stderr mismatch for `{script}`"
    );
    if strict {
        assert!(
            !a.stderr.contains("not an in-process form"),
            "[{locale}] unexpected strict fallback for `{script}`: {:?}",
            a.stderr
        );
    }
}

#[test]
fn awk_proven_shapes_parity_c_and_utf8() {
    let cases: &[(&str, Option<&str>)] = &[
        // Field projection & whitespace splitting
        ("awk '{print $1}' cols.txt", None),
        ("awk '{print $2}' cols.txt", None),
        ("awk '{print $0}' cols.txt", None),
        ("awk '{print}' cols.txt", None),
        ("awk '{print $NF}' cols.txt", None),
        ("awk '{print $1, $2}' cols.txt", None),
        ("awk '{print $1, $3, $99}' cols.txt", None),
        ("awk '{print $1 $2}' cols.txt", None),
        ("awk '{print $(NF-1)}' f.txt", None),
        ("awk '{print $(NF - 1)}' single_ws.txt", None),
        ("awk '{print $(NF-1)}' empty_line.txt", None),
        ("awk '{print $(NF-1)}' < empty_line.txt", None),
        ("awk '{print $(NF-2)}' f.txt", None),
        ("awk '{print $1, $2, $3, $4, $5}' cols.txt", None),
        // Line numbers & formatting
        ("awk '{print NR}' cols.txt", None),
        ("awk '{print NF}' cols.txt", None),
        ("awk '{print NR, $0}' f.txt", None),
        ("awk '{print NR \":\" $0}' f.txt", None),
        ("awk '{print NR \"\\t\" $1}' f.txt", None),
        ("awk '{print $1 \":\" $2}' f.txt", None),
        // -F separators
        ("awk -F: '{print $1}' colon.txt", None),
        ("awk -F : '{print $1, $2, $3, $4}' colon.txt", None),
        ("awk -F: '{print NF, $NF}' colon.txt", None),
        ("awk -F ' ' '{print $1, $2, $3}' cols.txt", None),
        ("awk -F '\\t' '{print $1, $2, $3}' tab.txt", None),
        ("awk -F '--' '{print NF, $1, $2, $3, $4}' delim.txt", None),
        ("awk -F '|' '{print $1, $2}'", Some("x|y|z\n")),
        ("awk -F '.' '{print $1, $2}'", Some("a.b\naxb\n")),
        // END {print NR}
        ("awk 'END{print NR}' f.txt", None),
        ("awk 'END { print NR }' cols.txt", None),
        ("awk 'END{print NR}' empty.txt", None),
        ("awk 'END{print NR}' nonl.txt", None),
        ("awk 'END{print NR}' f.txt g.txt nonl.txt", None),
        ("awk 'END{print NR}'", Some("")),
        ("awk 'END{print NR}'", Some("a\nb")),
        ("awk 'END{print NR}' big.txt", None),
        // Literal & regex filters
        ("awk '/foo/{print $1}' f.txt", None),
        ("awk '/foo/' f.txt", None),
        ("awk '/foo|zeta/{print NR \":\" $0}' f.txt", None),
        ("awk '/^....$/{print}' utf8.txt", None),
        ("awk '/^.....$/{print}' utf8.txt", None),
        ("awk '/café/{print}' utf8.txt", None),
        ("awk '/a\\/b/{print $2}' slash.txt", None),
        // Match counting idiom
        ("awk '/foo/{c++} END{print c+0}' f.txt", None),
        ("awk '/foo/{c++} END{print c}' f.txt", None),
        ("awk '/nomatch/{c++} END{print c+0}' f.txt", None),
        ("awk '/nomatch/{c++} END{print c}' f.txt", None),
        // NR line selection & range
        ("awk 'NR==2' f.txt", None),
        ("awk 'NR==2{print $1, $2}' f.txt", None),
        ("awk 'NR>=2 && NR<=4' f.txt", None),
        ("awk 'NR>=2 && NR<=4{print NR \":\" $0}' f.txt", None),
        ("awk 'NR<=2' g.txt", None),
        ("awk 'NR>2' g.txt", None),
        ("awk 'NR!=2{print $1}' g.txt", None),
        // Stdin & missing files & multiple files
        ("awk '{print $2}'", Some("hello world\nfoo bar\n")),
        ("awk '{print $2}' nonl.txt", None),
        ("awk '{print $1}' missing_file_xyz", None),
        ("awk '{print $1}' f.txt missing_file_xyz", None),
        ("awk 'END{print NR}' missing_file_xyz", None),
        ("awk 'NR==1' f.txt missing_file_xyz", None),
        // Pipelines (including forkless fusion)
        ("cat f.txt | awk '{print $1}'", None),
        ("cat f.txt | awk '/foo/{print $2}' | wc -l", None),
        ("awk '{print $1}' f.txt | wc -l", None),
    ];

    for locale in ["C", "en_US.UTF-8"] {
        for (idx, (script, stdin)) in cases.iter().enumerate() {
            cmp_awk_xargs(&format!("awk-{idx}"), script, *stdin, locale, true);
        }
    }
}

#[test]
fn awk_unsupported_forms_strict_and_fallback() {
    let fx = Fixture::new("awk-unsupported");
    setup_extra_files(&fx);

    let unsupported = [
        "awk -v x=42 'BEGIN{print x}'",
        "awk 'BEGIN{print 1}'",
        "awk '{print $1 + 1}' cols.txt",
        "awk '{printf \"%s\\n\", $1}' f.txt",
        "awk '{s += NR} END{print s}' f.txt",
        "awk -F '[0-9]+' '{print $1}' cols.txt",
        "awk -F '' '{print $1}' g.txt",
        "awk '{print $1}' x=1 f.txt",
        "awk -W version",
        "awk '{print $1}' sub",
    ];

    for script in unsupported {
        // Under RUSH_TOOL_STRICT=1 -> exit 125 + diagnostic
        let strict = run_in(
            &fx.dir,
            RUSH,
            &["-c", script],
            None,
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(
            strict.code, 125,
            "expected strict exit 125 for `{script}`, got code={} stderr={:?}",
            strict.code, strict.stderr
        );
        assert!(
            strict.stderr.contains("rush: awk: not an in-process form"),
            "expected strict diagnostic for `{script}`, got {:?}",
            strict.stderr
        );

        // Without RUSH_TOOL_STRICT -> transparent fallback matches external `/usr/bin/awk`
        for locale in ["C", "en_US.UTF-8"] {
            cmp_awk_xargs("awk-fb", script, None, locale, false);
        }
    }
}

#[test]
fn xargs_proven_shapes_parity_c_and_utf8() {
    let cases: &[(&str, Option<&str>)] = &[
        // Bare xargs (defaults to echo)
        ("xargs", Some("alpha beta\ngamma   delta\n")),
        ("xargs", Some("")),
        ("xargs", Some("   \t\n  \n")),
        // xargs echo
        ("xargs echo", Some("one two\nthree\n")),
        ("xargs echo prefix:", Some("a b c\n")),
        ("xargs echo -n", Some("hello world\n")),
        ("xargs echo", Some("-n hello\n")),
        ("xargs -r echo hi", Some("")),
        ("xargs -r echo hi", Some("a b\n")),
        ("xargs -0 echo", Some("a\0b\0")),
        ("xargs -0 echo", Some("a b\0a\\b\0a'b\0one\ntwo\0last")),
        ("xargs -0 echo", Some("a\0\0b\0")),
        ("xargs -0 -r echo prefix", Some("")),
        ("xargs -0 cat", Some("g.txt\0a.b\0")),
        // xargs with rush in-process tools
        ("xargs wc -l", Some("f.txt g.txt\n")),
        ("xargs cat", Some("g.txt a.b\n")),
        ("xargs head -n 1", Some("f.txt\n")),
        ("xargs tail -n 1", Some("f.txt\n")),
        ("xargs basename", Some("/a/b/c.txt\n")),
        ("xargs basename", Some("/a/b/c.txt .txt\n")),
        ("xargs dirname", Some("/a/b/c.txt\n")),
        ("xargs grep foo", Some("f.txt\n")),
        ("xargs grep -c foo", Some("f.txt g.txt\n")),
        // Quotes, backslashes, whitespace & error cases
        ("xargs echo", Some("a \"b c\" 'd e' f\\ g\n")),
        ("xargs echo", Some("a\"b\"c x'y'z\n")),
        ("xargs echo", Some("\"\" '' non_empty\n")),
        ("xargs echo", Some("a\\\\b c\\td\n")),
        ("xargs echo", Some("a\\\nb\n")),
        ("xargs echo", Some("café\t日本語\n")),
        ("xargs echo", Some("a\rb\x0cc\n")),
        ("xargs echo", Some("\"unterminated\n")),
        ("xargs echo", Some("'unterminated\n")),
        ("xargs echo", Some("trailing_backslash\\")),
        // Child failure exit status parity (macOS `/usr/bin/xargs` -> 1, GNU -> 123)
        ("xargs cat", Some("missing_file_xyz\n")),
        ("xargs wc -l", Some("f.txt missing_file_xyz\n")),
        ("xargs grep nomatch_xyz", Some("f.txt\n")),
        ("xargs head -n 1", Some("missing_file_xyz\n")),
        // Pipelines
        ("printf 'f.txt\\ng.txt\\n' | xargs wc -l", None),
        ("ls sub | xargs echo", None),
    ];

    for locale in ["C", "en_US.UTF-8"] {
        for (idx, (script, stdin)) in cases.iter().enumerate() {
            cmp_awk_xargs(&format!("xargs-{idx}"), script, *stdin, locale, true);
        }
    }
}

#[test]
fn xargs_child_failure_exit_code_matches_host_xargs() {
    let fx = Fixture::new("xargs-exit");
    for locale in ["C", "en_US.UTF-8"] {
        let a = run_in(
            &fx.dir,
            RUSH,
            &["-c", "xargs cat"],
            Some("no_such_file_xyz\n"),
            &[("LC_ALL", locale), ("RUSH_TOOL_STRICT", "1")],
        );
        let b = run_in(
            &fx.dir,
            "/usr/bin/xargs",
            &["cat"],
            Some("no_such_file_xyz\n"),
            &[("LC_ALL", locale)],
        );
        assert_eq!(a.code, b.code, "[{locale}] xargs exit code mismatch");
        assert_eq!(a.stdout, b.stdout, "[{locale}] xargs stdout mismatch");
        assert_eq!(a.stderr, b.stderr, "[{locale}] xargs stderr mismatch");
        #[cfg(target_os = "macos")]
        assert_eq!(a.code, 1);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(a.code, 123);
    }
}

#[test]
fn xargs_unsupported_forms_strict_and_fallback() {
    let fx = Fixture::new("xargs-unsupported");
    setup_extra_files(&fx);

    let unsupported = [
        ("xargs -P 2 echo", Some("a b\n")),
        ("xargs -I {} echo [{}]", Some("a\nb\n")),
        ("xargs -0 -n 1 echo", Some("a\0b\0")),
        ("xargs -n 1 echo", Some("a b c\n")),
        ("xargs -s 64 echo", Some("a b c\n")),
        ("xargs printf '[%s]\\n'", Some("a b\n")),
        ("xargs /bin/echo", Some("a b\n")),
    ];

    for (script, stdin) in unsupported {
        let strict = run_in(
            &fx.dir,
            RUSH,
            &["-c", script],
            stdin,
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(
            strict.code, 125,
            "expected strict exit 125 for `{script}`, got code={} stderr={:?}",
            strict.code, strict.stderr
        );
        assert!(
            strict
                .stderr
                .contains("rush: xargs: not an in-process form"),
            "expected strict diagnostic for `{script}`, got {:?}",
            strict.stderr
        );

        for locale in ["C", "en_US.UTF-8"] {
            cmp_awk_xargs("xargs-fb", script, stdin, locale, false);
        }
    }
}

#[test]
fn pipeline_fusion_fuses_cat_awk_and_ls_xargs() {
    let fx = Fixture::new("awk-xargs-fuse");
    let trace = fx.dir.join("fuse.trace");

    let o = run_in(
        &fx.dir,
        RUSH,
        &["-c", "cat f.txt | awk '{print $1}' | wc -l"],
        None,
        &[
            ("RUSH_TOOL_STRICT", "1"),
            ("RUSH_FUSE_TRACE", trace.to_str().unwrap()),
        ],
    );
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    let tr = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(
        tr.contains("fused\tcat|awk|wc"),
        "expected fused cat|awk|wc, got {tr:?}"
    );

    let _ = std::fs::remove_file(&trace);
    let o2 = run_in(
        &fx.dir,
        RUSH,
        &["-c", "ls sub | xargs echo"],
        None,
        &[
            ("RUSH_TOOL_STRICT", "1"),
            ("RUSH_FUSE_TRACE", trace.to_str().unwrap()),
        ],
    );
    assert_eq!(o2.code, 0, "stderr={:?}", o2.stderr);
    let tr2 = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(
        tr2.contains("fused\tls|xargs"),
        "expected fused ls|xargs, got {tr2:?}"
    );
}

struct AgentGuardEnv {
    fx: Fixture,
    snapshot: PathBuf,
    nested: PathBuf,
}

impl AgentGuardEnv {
    fn new(name: &str) -> Self {
        let fx = Fixture::new(name);
        let nested = fx.dir.join("repo/nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(fx.dir.join("repo/.git")).unwrap();
        std::fs::write(nested.join("victim.txt"), "keep-me\n").unwrap();
        std::fs::write(fx.dir.join("outside.txt"), "outside-keep\n").unwrap();

        let snap_dir = fx.dir.join("shell-snapshots");
        std::fs::create_dir_all(&snap_dir).unwrap();
        let snapshot = snap_dir.join("snapshot-zsh-1-xargs-guard.sh");
        // Real `/usr/bin:/bin` on PATH so in-process `xargs` is actually eligible & invoked!
        std::fs::write(
            &snapshot,
            "unalias -a 2>/dev/null || true\nexport PATH='/usr/bin:/bin'\n",
        )
        .unwrap();
        Self {
            fx,
            snapshot,
            nested,
        }
    }

    fn inv(&self, cmd: &str) -> String {
        format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            self.snapshot.display(),
            cmd.replace('\'', "'\"'\"'"),
            self.fx.dir.join("cwd-out").display()
        )
    }

    fn run(&self, cmd: &str) -> common::Out {
        run_in(
            &self.nested,
            RUSH,
            &["--agent-prefix", &self.inv(cmd)],
            None,
            &[("RUSH_TOOL_STRICT", "1")],
        )
    }
}

#[test]
fn xargs_inproc_enforces_agent_guard_on_constructed_child_argv() {
    let env = AgentGuardEnv::new("xargs-guard-real");

    // 1. Guarded command in xargs args directly
    let o = env.run("echo victim.txt | xargs rm");
    assert_eq!(o.code, 126, "stdout={:?} stderr={:?}", o.stdout, o.stderr);
    assert!(o.stderr.contains("guard: not run"), "stderr={:?}", o.stderr);

    // 2. Guarded flag delivered dynamically via stdin to an in-process tool (`find -delete`)!
    let o = env.run("printf '%s\\n' -delete | xargs find .");
    assert_eq!(o.code, 126, "stdout={:?} stderr={:?}", o.stdout, o.stderr);
    assert!(o.stderr.contains("guard: not run"), "stderr={:?}", o.stderr);

    // 3. Guarded helper delivered dynamically via stdin to `sort`!
    let o = env.run("printf '%s\\n' --compress-program=rm | xargs sort");
    assert_eq!(o.code, 126, "stdout={:?} stderr={:?}", o.stdout, o.stderr);
    assert!(o.stderr.contains("guard: not run"), "stderr={:?}", o.stderr);

    // 4. Guarded command delivered dynamically via stdin to `env`!
    // `AgentGuardEnv::run` sets `HOME` to `env.nested`, so `.Trash/saved` is protected.
    let trash_dir = env.nested.join(".Trash");
    std::fs::create_dir_all(&trash_dir).unwrap();
    let trash_saved = trash_dir.join("saved");
    std::fs::write(&trash_saved, "keep-trash\n").unwrap();
    let o = env.run("printf '%s\\n' rm .Trash/saved | xargs env");
    assert_eq!(o.code, 126, "stdout={:?} stderr={:?}", o.stdout, o.stderr);
    assert!(o.stderr.contains("guard: not run"), "stderr={:?}", o.stderr);
    assert_eq!(
        std::fs::read_to_string(&trash_saved).unwrap(),
        "keep-trash\n"
    );

    // Issue #330: non-protected file outside the workspace executes directly.
    let outside_ok = env.fx.dir.join("outside_ok.txt");
    std::fs::write(&outside_ok, "delete-me\n").unwrap();
    let ok_rm = env.run("printf '%s\\n' rm ../../outside_ok.txt | xargs env");
    assert_eq!(
        ok_rm.code, 0,
        "stdout={:?} stderr={:?}",
        ok_rm.stdout, ok_rm.stderr
    );
    assert!(
        !outside_ok.exists(),
        "expected outside_ok.txt to be deleted"
    );

    // Victim files MUST still exist intact!
    assert_eq!(
        std::fs::read_to_string(env.nested.join("victim.txt")).unwrap(),
        "keep-me\n"
    );
    assert_eq!(
        std::fs::read_to_string(env.fx.dir.join("outside.txt")).unwrap(),
        "outside-keep\n"
    );

    // 5. Benign in-process xargs command succeeds in guarded mode under RUSH_TOOL_STRICT=1
    let ok = env.run("printf '%s\\n' victim.txt | xargs wc -l");
    assert_eq!(ok.code, 0, "stdout={:?} stderr={:?}", ok.stdout, ok.stderr);
    assert!(ok.stdout.contains("victim.txt"), "stdout={:?}", ok.stdout);
}

#[test]
fn agent_coverage_classifies_awk_and_xargs_without_leaking_text() {
    let env = AgentGuardEnv::new("awk-xargs-cov");
    let cases = [
        (
            "awk -F : '{print $1, $2}' secret_file_ghp_SECRET123",
            "cmd=awk\tform=awk -F\tstatus=in-process",
        ),
        (
            "awk '/ghp_SECRET123/{print NR \":\" $0}'",
            "cmd=awk\tform=awk\tstatus=in-process",
        ),
        (
            "awk 'END{print NR}' /Users/alice/secret.log",
            "cmd=awk\tform=awk\tstatus=in-process",
        ),
        (
            "awk -v tok=ghp_SECRET123 'BEGIN{print tok}'",
            "cmd=awk\tform=awk -v\tstatus=external",
        ),
        (
            "awk '{s+=$1} END{print s}' /Users/alice/secret.log",
            "cmd=awk\tform=awk\tstatus=external",
        ),
        ("xargs wc -l", "cmd=xargs\tform=xargs -l\tstatus=in-process"),
        (
            "xargs -0 echo",
            "cmd=xargs\tform=xargs -0\tstatus=in-process",
        ),
        ("xargs -0 -n 1 echo", "status=external"),
        ("xargs", "cmd=xargs\tform=xargs\tstatus=in-process"),
        (
            "xargs -P 4 wc -l",
            "cmd=xargs\tform=xargs -P -l\tstatus=external",
        ),
        (
            "xargs -I {} echo {}",
            "cmd=xargs\tform=xargs -I\tstatus=external",
        ),
        (
            "xargs python3 /Users/alice/ghp_SECRET123.py",
            "cmd=xargs\tform=xargs\tstatus=external",
        ),
    ];

    for (cmd, expected) in cases {
        let o = run_in(
            &env.nested,
            RUSH,
            &["--agent-coverage", &env.inv(cmd)],
            None,
            &[("PATH", ""), ("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(o.code, 0, "cmd={cmd} stderr={:?}", o.stderr);
        assert!(
            o.stdout.contains(expected),
            "for `{cmd}`, expected {expected:?}, got:\n{}",
            o.stdout
        );
        assert!(
            !o.stdout.contains("ghp_SECRET123") && !o.stdout.contains("alice"),
            "leaked secret/path in coverage output for `{cmd}`:\n{}",
            o.stdout
        );
    }
}
