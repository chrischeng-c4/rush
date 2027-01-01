//! Issues 003a-003e: Comprehensive C and en_US.UTF-8 differential parity tests vs `/bin/zsh`
//! (and bash/sh dialect checks for 003e LASTPIPE) plus negative fallback and guard tests.

mod common;
use common::zsh::{have_zsh, Env as ZshEnv, ZSH};
use common::{run_in, Fixture, Out, RUSH};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

const LOCALES: &[&str] = &["C", "en_US.UTF-8"];

fn route_of(trace: &str) -> &str {
    trace
        .lines()
        .next()
        .unwrap_or("")
        .split('\t')
        .next()
        .unwrap_or("")
}

fn fixture_text(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

fn instantiate_grep_fixture(name: &str, home: &Path, claude1: &str, claude2: &str) -> String {
    let home_s = home.to_str().unwrap();
    let cut = home_s.rfind('/').unwrap();
    fixture_text(name)
        .replace("@CLAUDE1@", claude1)
        .replace("@CLAUDE2@", claude2)
        .replace("@HOME@", home_s)
        .replace("@BASE@", &home_s[cut..])
        .replace("@PARENT@", &home_s[..cut])
}

/// Assert `rush` handles every command directly (trace starts with `rush`) and matches `/bin/zsh`
/// on stdout, stderr, exit status, cwd file, and left-behind files across both C and en_US.UTF-8.
fn assert_rush_matches_zsh(env: &ZshEnv, commands: &[&str]) {
    for locale in LOCALES {
        env.rush_as_zsh(commands, &[("LC_ALL", locale), ("LANG", locale)]);
    }
}

/// Assert `rush` falls back to `zsh` (trace starts with `zsh` and contains `reason_needle`)
/// and matches `/bin/zsh` output identically.
fn assert_falls_back_to_zsh(env: &ZshEnv, cases: &[(&str, &str)]) {
    let mut bad = Vec::new();
    for locale in LOCALES {
        let vars = [("LC_ALL", *locale), ("LANG", *locale)];
        for (cmd, needle) in cases {
            let (z, _) = env.run(ZSH, cmd, &vars);
            let (r, trace) = env.run(RUSH, cmd, &vars);
            if route_of(&trace) != "zsh" {
                bad.push(format!(
                    "[{locale}] {cmd:?}: expected fallback to zsh, got trace={trace:?}"
                ));
            } else if !needle.is_empty() && !trace.contains(needle) {
                bad.push(format!(
                    "[{locale}] {cmd:?}: trace {trace:?} does not contain {needle:?}"
                ));
            } else if z != r {
                bad.push(format!(
                    "[{locale}] {cmd:?}: output mismatch on fallback\n  zsh:  {z:?}\n  rush: {r:?}"
                ));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} failures:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

// ==================== 003a: zsh syntax ====================

#[test]
fn issue_003a_param_modifiers_replace_and_substr() {
    if !have_zsh() {
        return;
    }
    let env = ZshEnv::new("003a-params", "");
    assert_rush_matches_zsh(
        &env,
        &[
            // :l, :u, :t, :h, :e, :r and chains
            "v='Hello/World/Foo.tar.gz'; echo \"${v:l}|${v:u}|${v:t}|${v:h}|${v:e}|${v:r}\"",
            "v='Hello/World/Foo.tar.gz'; echo \"${v:t:r}|${v:h:t}|${v:t:l}|${v:e:u}\"",
            "for s in '' '/' '//' 'foo' 'foo.txt' '.bashrc' '.a.b' 'dir.d/file' 'dir.d/.file' 'a/b/' 'a//b//' '///a///' 'foo.' 'a/b/.' 'a/b/..' '.'; do printf '<%s|%s|%s|%s>\n' \"${s:h}\" \"${s:t}\" \"${s:e}\" \"${s:r}\"; done",
            "echo \"<${UNSET_ZZ:h}|${UNSET_ZZ:t}|${UNSET_ZZ:l}|${UNSET_ZZ:u}|${UNSET_ZZ:e}|${UNSET_ZZ:r}>\"",
            "set -u; echo \"${UNSET_ZZ:l}\"; echo after",
            // ${var/pat/rep}, ${var//pat/rep}, anchored # and %
            "v='ababa'; echo \"${v/a/X}|${v//a/X}|${v/#a/X}|${v/%a/X}|${v/b}|${v//b}\"",
            "v='a.b.c'; echo \"${v/a*b/Z}|${v//./-}|${v/#/PRE-}|${v/%/-SUF}\"",
            "v='abc'; echo \"${v/\\#a/X}|${v/\\%c/X}\"",
            // ${var:offset[:len]}
            "v='abcdef'; echo \"${v:0:3}|${v:1:3}|${v:2}|${v: -2}|${v:(-2):1}|${v:1:-1}|${v:10}\"",
            "v='abcdef'; n=2; echo \"${v:$n:2}|${v: $n:3}\"",
            "x=5; echo ${x:0:-9}; echo after",
        ],
    );
    // Unicode case conversion parity specifically in en_US.UTF-8 and byte-case in C
    let utf8_cmd = "v='Caf\u{00e9} \u{00c4}\u{00d6}\u{00dc} AbC'; echo \"${v:l}|${v:u}\"";
    env.rush_as_zsh(&[utf8_cmd], &[("LC_ALL", "C"), ("LANG", "C")]);
    env.rush_as_zsh(
        &[utf8_cmd],
        &[("LC_ALL", "en_US.UTF-8"), ("LANG", "en_US.UTF-8")],
    );
    // UTF-8 char substring in en_US.UTF-8
    env.rush_as_zsh(
        &["v='a\u{00e9}\u{4e2d}z'; echo \"${v:1:2}|${v: -2}\""],
        &[("LC_ALL", "en_US.UTF-8"), ("LANG", "en_US.UTF-8")],
    );
}

#[test]
fn issue_003a_cond_brace_and_globstar() {
    if !have_zsh() {
        return;
    }
    let env = ZshEnv::new("003a-syntax", "");
    assert_rush_matches_zsh(
        &env,
        &[
            // [[ ... ]] pattern matching, quoting, file tests, numeric, logical ops
            "x='hello world'; [[ $x == hello* ]] && echo y1",
            "x='hello world'; [[ $x == \"hello*\" ]] && echo bad || echo y2",
            "p='h*'; x='hello'; [[ $x == $p ]] && echo bad || echo y3",
            "x='foo.rs'; [[ $x == *.rs && $x != bar* ]] && echo y4",
            "[[ -f a.txt && -d sub && ! -f nosuch ]] && echo y5",
            "[[ -z '' || ( 1 -eq 2 ) ]] && echo y6",
            "a=5; [[ a -eq 5 && 3 -lt 10 && 10 -ge 10 ]] && echo y7",
            "[[ abc < def && ! ( abc > def ) ]] && echo y8",
            "[[ -f == -f ]] && echo y9",
            "x=nonempty; [[ $x ]] && echo y10; y=''; [[ $y ]] || echo y11",
            "[[ ! -z nonempty ]] && echo y12",
            // Brace expansion {a,b}, {1..N}, padding, nested, with vars and globs
            "echo {a,b} pre{x,y}post {a,{b,c}}",
            "printf '<%s>' {a,} {,b}; echo",
            "echo {1..5} {5..1} {01..03} {-2..2} {1..7..2}",
            "echo {a..d} {d..a}",
            "x=hi; echo {$x,bye} ${x}{1,2}",
            "echo {a,c}.txt",
            "echo {a} {}",
            "v={a,b}; echo \"$v\"",
            "for i in {1..3}; do printf '<%s>' \"$i\"; done; echo",
            // Recursive glob ** (does not follow symlinks, skips hidden dirs)
            "mkdir -p g/a/b g/.hid; touch g/top.rs g/a/one.rs g/a/b/two.rs g/.hid/h.rs; ln -s a/b g/sym; echo g/**/*.rs",
            "echo sub/**/*",
            "echo **/*.log",
            "echo sub/**/",
            "echo **",
        ],
    );
}

#[test]
fn issue_003a_negative_fallbacks_go_to_zsh() {
    if !have_zsh() {
        return;
    }
    let env = ZshEnv::new("003a-fallbacks", "");
    assert_falls_back_to_zsh(
        &env,
        &[
            // MULTIOS must stay on zsh
            ("echo x > out1 > out2; cat out1 out2", "MULTIOS"),
            ("echo x | cat < a.txt", "MULTIOS"),
            // Unproven zsh syntax
            ("[[ hello =~ ^h.*o$ ]] && echo matched", ""),
            ("v='a b'; echo ${v:q}", "modifier"),
            ("echo {a..e..2}", "brace"),
            ("echo {1..5..-2}", "brace"),
            ("echo {a..1}", "brace"),
            ("echo ***/*.log", "***"),
            ("cat <(echo from-procsub)", ""),
            ("a=(1 2 3); echo ${a[2]}", ""),
        ],
    );
}

// ==================== 003b: command name from variable ====================

#[test]
fn issue_003b_literal_variable_command_names_and_fallbacks() {
    if !have_zsh() {
        return;
    }
    let env = ZshEnv::new("003b-varcmd", "");
    assert_rush_matches_zsh(
        &env,
        &[
            "cmd=echo; $cmd hi there",
            "cmd=printf; \"$cmd\" '<%s>\n' one two",
            "cmd=echo && $cmd chained",
            "dir=/bin; $dir/echo from-path",
            "export cmd=echo; $cmd exported",
            "cmd=cat; $cmd a.txt | wc -l",
            "cmd=echo; $cmd first; cmd=printf; $cmd '%s\n' second",
        ],
    );
    // Negative fallbacks: non-literal, command substitution, external env, branch-mutated
    assert_falls_back_to_zsh(
        &env,
        &[
            ("cmd=$(echo echo); $cmd hi", "not literal"),
            (
                "cmd=echo; cmd=$(echo printf); $cmd '%s\n' hi",
                "not literal",
            ),
            ("if true; then cmd=echo; fi; $cmd hi", "not literal"),
            ("cmd=echo; unset cmd; echo ok; $cmd", "not literal"),
            ("$UNSET_EXT_CMD hi; echo $?", "not literal"),
        ],
    );
    // External env variable as command name must fall back to zsh
    for locale in LOCALES {
        let vars = [("LC_ALL", *locale), ("LANG", *locale), ("EXT_CMD", "echo")];
        let (z, _) = env.run(ZSH, "$EXT_CMD from-env", &vars);
        let (r, trace) = env.run(RUSH, "$EXT_CMD from-env", &vars);
        assert_eq!(route_of(&trace), "zsh", "[{locale}] expected zsh fallback");
        assert_eq!(r, z);
    }
}

#[test]
fn issue_003b_guard_blocks_expanded_variable_commands() {
    let fx = Fixture::new("003b-guard");
    let bin = fx.dir.join("stubs");
    std::fs::create_dir_all(&bin).unwrap();
    for s in ["rm", "sudo", "echo"] {
        let p = bin.join(s);
        std::fs::write(
            &p,
            "#!/bin/sh\necho \"RAN ${0##*/} $*\" >> \"$GUARD_LOG\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let nested = fx.dir.join("repo/nested");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(fx.dir.join("repo/.git")).unwrap();
    std::fs::write(nested.join("victim"), "keep").unwrap();
    std::fs::write(fx.dir.join("outside"), "keep").unwrap();
    let snap_dir = fx.dir.join("shell-snapshots");
    std::fs::create_dir_all(&snap_dir).unwrap();
    let snapshot = snap_dir.join("snapshot-zsh-1-003b.sh");
    std::fs::write(
        &snapshot,
        format!(
            "unalias -a 2>/dev/null || true\nexport PATH='{}'\n",
            bin.display()
        ),
    )
    .unwrap();

    let run_guard = |cmd: &str| -> (Out, String, String) {
        let cwd_file = fx.dir.join("cwd-out");
        let trace = fx.dir.join("trace-out");
        let log = fx.dir.join("ran.log");
        let _ = std::fs::remove_file(&log);
        let _ = std::fs::remove_file(&trace);
        let inv = format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            snapshot.display(),
            cmd.replace('\'', "'\"'\"'"),
            cwd_file.display()
        );
        let o = run_in(
            &nested,
            RUSH,
            &["--agent-prefix", &inv],
            None,
            &[
                ("RUSH_AGENT_TRACE", trace.to_str().unwrap()),
                ("GUARD_LOG", log.to_str().unwrap()),
                ("RUSH_GUARD_TRASH", "0"),
            ],
        );
        (
            o,
            std::fs::read_to_string(&log).unwrap_or_default(),
            std::fs::read_to_string(&trace).unwrap_or_default(),
        )
    };

    // Dangerous expanded commands targeting protected paths MUST be blocked with 126 and never run
    for denied in [
        "cmd=rm; $cmd -rf \"$HOME/.Trash/x\"",
        "cmd=rm; \"$cmd\" ..",
        "cmd=sudo; $cmd true",
        "cmd=$(echo rm); $cmd -rf \"$HOME/.Trash/x\"",
    ] {
        let (o, log, trace) = run_guard(denied);
        assert_eq!(
            o.code, 126,
            "{denied}: stderr={:?} trace={trace:?}",
            o.stderr
        );
        assert!(
            o.stderr.contains("guard: not run:"),
            "{denied}: {}",
            o.stderr
        );
        assert!(trace.contains("blocked\t"), "{denied}: trace={trace:?}");
        assert!(
            log.is_empty(),
            "{denied}: program ran unexpectedly: {log:?}"
        );
    }

    // Safe in-repo deletion via variable runs in rush and passes guard
    let (o, log, trace) = run_guard("cmd=rm; $cmd victim");
    assert_eq!(o.code, 0, "stderr={:?} trace={trace:?}", o.stderr);
    assert_eq!(route_of(&trace), "rush");
    assert_eq!(log, "RAN rm victim\n");
}

// ==================== 003c: versioned fixtures, diff aliases, .zshrc ====================

#[test]
fn issue_003c_versioned_claude_grep_fixtures_and_unknown_fallback() {
    if !have_zsh() {
        return;
    }
    let fx = Fixture::new("003c-versions");
    let home = fx.dir.clone();
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("sample.txt"), "alpha\nbeta foo\ngamma\n").unwrap();

    // Stand-in executable for ugrep so `-x` succeeds and zsh runs system grep on single file
    let standin = home.join("fake-claude");
    std::fs::write(
        &standin,
        "#!/bin/sh\nshift 11\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    -J1|--directories=read|-Y) shift ;;\n    *) break ;;\n  esac\ndone\nexec /usr/bin/grep \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&standin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let claude_s = standin.to_str().unwrap();

    let snap_dir = home.join("shell-snapshots");
    std::fs::create_dir_all(&snap_dir).unwrap();

    // 1. All versioned fixtures (v2.1.346, v2.1.350, v2.1.358) MUST be recognized and run in rush
    for (label, fixture_name) in [
        ("v2.1.346", "claude_grep_function_v2.1.346.txt"),
        ("v2.1.350", "claude_grep_function_v2.1.350.txt"),
        ("v2.1.358", "claude_grep_function_v2.1.358.txt"),
    ] {
        let snap = snap_dir.join(format!("snapshot-zsh-{label}.sh"));
        let body = instantiate_grep_fixture(fixture_name, &home, "/nonexistent/claude", claude_s);
        std::fs::write(
            &snap,
            format!(
                "# Snapshot {label}\nunalias -a 2>/dev/null || true\n{body}\nexport PATH='/usr/bin:/bin'\n"
            ),
        )
        .unwrap();

        // --agent-grep-hash reports known
        let hash_out = run_in(
            &work,
            RUSH,
            &["--agent-grep-hash", snap.to_str().unwrap()],
            None,
            &[("HOME", home.to_str().unwrap())],
        );
        assert_eq!(hash_out.code, 0, "{label}: {}", hash_out.stderr);
        assert!(
            hash_out.stdout.contains("known ("),
            "{label}: expected known in {:?}",
            hash_out.stdout
        );

        let cwd_file = home.join(format!("cwd-{label}"));
        let trace_file = home.join(format!("trace-{label}"));
        let inv = format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             eval 'grep foo sample.txt' < /dev/null && pwd -P >| {}",
            snap.display(),
            cwd_file.display()
        );
        for locale in LOCALES {
            let _ = std::fs::remove_file(&trace_file);
            let tmp_dir = home.join("tmp");
            let daemon_dir = home.join("disabled-daemon");
            std::fs::create_dir_all(&tmp_dir).unwrap();
            let env_vars = [
                ("HOME", home.to_str().unwrap()),
                ("TMPDIR", tmp_dir.to_str().unwrap()),
                ("RUSH_DAEMON_DIR", daemon_dir.to_str().unwrap()),
                ("RUSH_AGENT_TRACE", trace_file.to_str().unwrap()),
                ("LC_ALL", *locale),
                ("LANG", *locale),
            ];
            let r = run_in(&work, RUSH, &["--agent-prefix", &inv], None, &env_vars);
            let z = run_in(&work, ZSH, &["-c", &inv], None, &env_vars);
            let trace = std::fs::read_to_string(&trace_file).unwrap_or_default();
            assert_eq!(
                route_of(&trace),
                "rush",
                "{label} [{locale}]: expected rush, got trace={trace:?}"
            );
            assert_eq!(r.code, z.code, "{label} [{locale}]");
            assert_eq!(r.stdout, z.stdout, "{label} [{locale}]");
            assert_eq!(r.stderr, z.stderr, "{label} [{locale}]");
        }
    }

    // 2. Unknown/mutated version MUST fall back to zsh with trace reason `function not known`
    let unknown_snap = snap_dir.join("snapshot-zsh-unknown.sh");
    let mut unknown_body = instantiate_grep_fixture(
        "claude_grep_function_v2.1.350.txt",
        &home,
        "/nonexistent/claude",
        claude_s,
    );
    unknown_body = unknown_body.replace("v2.1.350", "v9.9.999-unverified");
    std::fs::write(
        &unknown_snap,
        format!(
            "# Snapshot unknown\nunalias -a 2>/dev/null || true\n{unknown_body}\nexport PATH='/usr/bin:/bin'\n"
        ),
    )
    .unwrap();

    let hash_out = run_in(
        &work,
        RUSH,
        &["--agent-grep-hash", unknown_snap.to_str().unwrap()],
        None,
        &[("HOME", home.to_str().unwrap())],
    );
    assert_eq!(hash_out.code, 0);
    assert!(
        hash_out.stdout.contains("function not known"),
        "expected function not known in {:?}",
        hash_out.stdout
    );

    let cwd_file = home.join("cwd-unknown");
    let trace_file = home.join("trace-unknown");
    let inv = format!(
        "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
         NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
         eval 'grep foo sample.txt' < /dev/null && pwd -P >| {}",
        unknown_snap.display(),
        cwd_file.display()
    );
    let _ = std::fs::remove_file(&trace_file);
    let tmp_dir = home.join("tmp");
    let daemon_dir = home.join("disabled-daemon");
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let env_vars = [
        ("HOME", home.to_str().unwrap()),
        ("TMPDIR", tmp_dir.to_str().unwrap()),
        ("RUSH_DAEMON_DIR", daemon_dir.to_str().unwrap()),
        ("RUSH_AGENT_TRACE", trace_file.to_str().unwrap()),
    ];
    let r = run_in(&work, RUSH, &["--agent-prefix", &inv], None, &env_vars);
    let z = run_in(&work, ZSH, &["-c", &inv], None, &env_vars);
    let trace = std::fs::read_to_string(&trace_file).unwrap_or_default();
    assert_eq!(
        route_of(&trace),
        "zsh",
        "unknown version must fall back to zsh"
    );
    assert!(
        trace.contains("function not known"),
        "trace must say `function not known`, got: {trace:?}"
    );
    assert_eq!(r.code, z.code);
    assert_eq!(r.stdout, z.stdout);
    assert_eq!(r.stderr, z.stderr);
}

#[test]
fn issue_003c_diff_aliases_and_zshrc_fixture() {
    if !have_zsh() {
        return;
    }
    // Harmless diff alias (`--color=auto`) + synthetic `.zshrc` functions and aliases
    let env_harmless = ZshEnv::new(
        "003c-diff-ok",
        "alias -- diff='diff --color=auto'\n\
         alias -- ls='ls -G'\n\
         alias -- g='echo aliased-g'\n\
         zshrc_helper () {\n\techo \"from-zshrc:$1\"\n}\n",
    );
    assert_rush_matches_zsh(
        &env_harmless,
        &[
            "diff a.txt B.txt; echo $?",
            "diff a.txt a.txt; echo $?",
            "diff -u a.txt c.txt | tail -n +3",
            "ls sub",
        ],
    );
    assert_falls_back_to_zsh(
        &env_harmless,
        &[
            ("g arg", "alias or a function"),
            ("zshrc_helper hi", "function not known"),
            ("CLICOLOR_FORCE=1 diff a.txt c.txt; echo $?", ""),
        ],
    );

    // Non-harmless diff alias (`diff -u`) MUST fall back to zsh and match zsh
    let env_diff_u = ZshEnv::new("003c-diff-u", "alias -- diff='diff -u'\n");
    assert_falls_back_to_zsh(
        &env_diff_u,
        &[("diff a.txt c.txt | tail -n +3", "alias or a function")],
    );

    // Non-harmless diff alias (`--color=always`) MUST fall back to zsh and match zsh
    let env_diff_always = ZshEnv::new("003c-diff-always", "alias -- diff='diff --color=always'\n");
    assert_falls_back_to_zsh(
        &env_diff_always,
        &[("diff a.txt c.txt; echo $?", "alias or a function")],
    );
}

// ==================== 003d: zsh builtins ====================

#[test]
fn issue_003d_which_and_safe_builtins() {
    if !have_zsh() {
        return;
    }
    let env = ZshEnv::new("003d-builtins", "alias -- ll='ls -l'\n");
    // `which` without snapshot alias/function runs in rush and matches zsh in C & en_US.UTF-8
    assert_rush_matches_zsh(
        &env,
        &[
            "which cat",
            "which -a cat",
            "which -- cat",
            "which echo",
            "which if",
            "which true",
            "which -a true",
            "which nosuchcmd_zz; echo $?",
            "which cat nosuchcmd_zz; echo $?",
            "which /bin/cat; echo $?",
            "which /nosuch/x; echo $?",
            "p=$(which cat); echo \"p=$p\"",
            // Safe `typeset` and `setopt`
            "typeset x=42 y=hello; echo \"$x|$y\"",
            "x=outer; f() { typeset x=inner; echo \"in=$x\"; }; f; echo \"out=$x\"",
            "setopt pipefail; false | true; echo $?",
            "setopt PIPE_FAIL; false | true; echo $?",
            "setopt NO_PIPEFAIL; false | true; echo $?",
        ],
    );
    // Negative fallbacks: `which` with alias/function, unsupported `typeset`/`setopt`, `source`/`.`, `time`
    assert_falls_back_to_zsh(
        &env,
        &[
            ("which ll", "alias or function"),
            ("which myfn", "alias or function"),
            ("f() { echo hi; }; which f", "alias or function"),
            ("which -p cat", "not the same in zsh"),
            ("typeset -i n=3; echo $n", "command of zsh"),
            ("setopt extended_glob; echo ok", "command of zsh"),
            (
                "source ./nosuch_file_zz 2>/dev/null; echo $?",
                "command of zsh",
            ),
            (". ./nosuch_file_zz 2>/dev/null; echo $?", "command of zsh"),
            ("time true 2>/dev/null", "command of zsh"),
        ],
    );
}

// ==================== 003e: last pipeline command (LASTPIPE) ====================

#[test]
fn issue_003e_zsh_lastpipe_mutations_match_zsh() {
    if !have_zsh() {
        return;
    }
    let env = ZshEnv::new("003e-lastpipe", "");
    assert_rush_matches_zsh(
        &env,
        &[
            "echo hello | read v; echo \"v=$v\"",
            "echo x | { export FOO=bar; V=1; }; sh -c 'echo \"FOO=$FOO\"' && echo \"V=$V\"",
            "echo x | cd sub; pwd",
            "echo x | cd sub/deep && pwd",
            "printf 'a\nb\nc\n' | { n=0; while read l; do n=$((n+1)); done; }; echo \"n=$n\"",
            "printf '1\n2\n' | while read l; do last=$l; done; echo \"last=$last\"",
            "echo x | X=99; echo \"X=$X\"",
            "set -o pipefail; false | { export PF=yes; true; }; echo \"rc=$? PF=$PF\"",
            // Subshell at end of pipeline must NOT mutate parent shell
            "echo x | (export SUB=no; cd sub); echo \"SUB=$SUB\"; pwd",
            // Exit in last stage aborts command list
            "echo x | { read v; exit 7; }; echo after",
        ],
    );
}

#[test]
fn issue_003e_bash_and_sh_preserve_subshell_pipeline_semantics() {
    let fx = Fixture::new("003e-dialects");
    let shim_dir = fx.dir.join("shims");
    std::fs::create_dir_all(&shim_dir).unwrap();
    for s in ["sh", "bash", "zsh"] {
        symlink(RUSH, shim_dir.join(s)).unwrap();
    }
    let path_val = format!("{}:/usr/bin:/bin", shim_dir.display());
    let trace_file = fx.dir.join("shim-trace");
    let script = "echo x | { export LP_VAR=mutated; }; printf 'LP_VAR=%s\\n' \"$LP_VAR\"";

    for (dialect, real_shell, expected_stdout) in [
        ("sh", "/bin/sh", "LP_VAR=\n"),
        ("bash", "/bin/bash", "LP_VAR=\n"),
        ("zsh", "/bin/zsh", "LP_VAR=mutated\n"),
    ] {
        if !Path::new(real_shell).exists() {
            continue;
        }
        let _ = std::fs::remove_file(&trace_file);
        let shim_bin: PathBuf = shim_dir.join(dialect);
        let env = [
            ("PATH", path_val.as_str()),
            ("RUSH_SHIM_DIR", shim_dir.to_str().unwrap()),
            ("RUSH_AGENT_TRACE", trace_file.to_str().unwrap()),
        ];
        let r = run_in(
            &fx.dir,
            shim_bin.to_str().unwrap(),
            &["-c", script],
            None,
            &env,
        );
        let ref_out = run_in(&fx.dir, real_shell, &["-c", script], None, &[]);
        let trace = std::fs::read_to_string(&trace_file).unwrap_or_default();
        assert_eq!(
            route_of(&trace),
            "rush",
            "{dialect}: expected rush to run script directly, got trace={trace:?}"
        );
        assert_eq!(r.code, ref_out.code, "{dialect}: exit code mismatch");
        assert_eq!(r.stdout, expected_stdout, "{dialect}: unexpected stdout");
        assert_eq!(
            r.stdout, ref_out.stdout,
            "{dialect}: stdout mismatch vs {real_shell}"
        );
        assert_eq!(
            r.stderr, ref_out.stderr,
            "{dialect}: stderr mismatch vs {real_shell}"
        );
    }
}
