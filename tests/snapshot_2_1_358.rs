//! Integration tests for Rush #369: Claude Code 2.1.358 `grep` and `find`
//! snapshot functions, old-version regression, guard preservation, pipeline
//! non-rerun, `rush stats` unknown-function diagnostics, and real helper parity.

mod common;

use common::daemon::wait_for_reply;
use common::{Fixture, RUSH};
use std::ffi::CString;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};

const ZSH: &str = "/bin/zsh";
const LOCALES: &[&str] = &["C", "en_US.UTF-8"];

const GREP_358: &str = include_str!("fixtures/claude_grep_function_v2.1.358.txt");
const GREP_350: &str = include_str!("fixtures/claude_grep_function_v2.1.350.txt");
const GREP_346: &str = include_str!("fixtures/claude_grep_function_v2.1.346.txt");
const FIND_358: &str = include_str!("fixtures/claude_find_function_v2.1.358.txt");
const FIND_OLD: &str = include_str!("fixtures/claude_find_function.txt");

const PRUNE_DELETE_ERR: &str =
    "find: -prune does nothing with -delete, because -delete visits each folder's contents first. Nothing was deleted. Use -exec rm {} + in place of -delete.\n";

fn instantiate(tmpl: &str, home: &Path, claude1: &str, claude2: &str) -> String {
    let home_s = home.to_str().unwrap();
    let (parent, leaf) = home_s.rsplit_once('/').unwrap();
    let base = format!("/{leaf}");
    let mut out = String::with_capacity(tmpl.len() + 256);
    let mut rest = tmpl;
    while let Some(i) = rest.find('@') {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        let matched = [
            ("@HOME@", home_s),
            ("@PARENT@", parent),
            ("@BASE@", base.as_str()),
            ("@CLAUDE1@", claude1),
            ("@CLAUDE2@", claude2),
        ]
        .into_iter()
        .find_map(|(k, v)| after.strip_prefix(k).map(|r| (v, r)));
        if let Some((v, r)) = matched {
            out.push_str(v);
            rest = r;
        } else {
            out.push('@');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn make_exec(path: &Path, body: &str) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn fake_multicall_script(log_file: Option<&Path>) -> String {
    let log_find = match log_file {
        Some(p) => format!("printf 'find\\n' >> {}\n", quote(p.to_str().unwrap())),
        None => String::new(),
    };
    let log_grep = match log_file {
        Some(p) => format!("printf 'grep\\n' >> {}\n", quote(p.to_str().unwrap())),
        None => String::new(),
    };
    format!(
        r#"#!/bin/sh
case "$1" in
  -S)
    {log_find}[ "$2 $3 $4" = "dfs -regextype findutils-default" ] || exit 91
    shift 4
    while [ "$1" = "-exclude" ]; do
      shift
      while [ "$#" -gt 0 ] && [ "$1" != ")" ]; do
        shift
      done
      [ "$1" = ")" ] && shift
    done
    exec /usr/bin/find "$@"
    ;;
  -G)
    {log_grep}[ "$2 $3 $4 $5" = "--ignore-files --hidden -I --encoding=UTF-8" ] || exit 92
    shift 11
    while [ "$#" -gt 0 ]; do
      case "$1" in
        -J1|--directories=read|-Y) shift ;;
        *) break ;;
      esac
    done
    exec /usr/bin/grep "$@"
    ;;
  *)
    exit 93
    ;;
esac
"#
    )
}

fn fake_bfs_recorder_script(counter_file: &Path) -> String {
    format!(
        r#"#!/bin/sh
printf 'bfs\n' >> {}
for a in "$@"; do
  printf '%s\n' "$a"
done
exit 0
"#,
        quote(counter_file.to_str().unwrap())
    )
}

fn read_log(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

fn route_of(trace: &str) -> &str {
    trace
        .lines()
        .next()
        .and_then(|l| l.split('\t').next())
        .unwrap_or("")
}

#[derive(Debug, PartialEq, Eq)]
struct CmdResult {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    cwd: Option<Vec<u8>>,
}

struct RunOut {
    res: CmdResult,
    trace: String,
}

struct ExpectedLogs<'a> {
    zsh: &'a [&'a str],
    prefix: &'a [&'a str],
    shim: &'a [&'a str],
}

struct Env {
    _fx: Fixture,
    home: PathBuf,
    tmp: PathBuf,
    snap: PathBuf,
    trash: PathBuf,
    daemon: PathBuf,
    cwd_file: PathBuf,
    trace_file: PathBuf,
    zsh_shim: PathBuf,
}

impl Env {
    fn new(name: &str) -> Self {
        let fx = Fixture::new(name);
        let d = &fx.dir;
        let home = d.join("home");
        let tmp = d.join("tmp");
        let snap_dir = home.join("shell-snapshots");
        let trash = d.join("trash");
        let daemon = d.join("disabled-daemon");
        let shims = d.join("shims");
        for p in [&home, &tmp, &snap_dir, &trash, &shims] {
            fs::create_dir_all(p).unwrap();
        }
        let zsh_shim = shims.join("zsh");
        symlink(RUSH, &zsh_shim).unwrap();
        Self {
            home,
            tmp,
            snap: snap_dir.join("snapshot-zsh-358.sh"),
            trash,
            daemon,
            cwd_file: d.join("cwd"),
            trace_file: d.join("trace"),
            zsh_shim,
            _fx: fx,
        }
    }

    fn write_snap(&self, body: &str) {
        fs::write(
            &self.snap,
            format!(
                "# Snapshot fixture\nunalias -a 2>/dev/null || true\n{body}\nexport PATH='/usr/bin:/bin'\n"
            ),
        )
        .unwrap();
    }

    fn run_one(
        &self,
        bin: &Path,
        flag: &str,
        cwd: &Path,
        cmd: &str,
        locale: &str,
        daemon_dir: &Path,
    ) -> RunOut {
        let _ = fs::remove_file(&self.cwd_file);
        let _ = fs::remove_file(&self.trace_file);
        let inv = format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             eval {} < /dev/null && pwd -P >| {}",
            quote(self.snap.to_str().unwrap()),
            quote(cmd),
            quote(self.cwd_file.to_str().unwrap())
        );
        let out = common::isolated(&mut common::command(bin))
            .args([flag, &inv])
            .current_dir(cwd)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("ZDOTDIR", &self.home)
            .env("TMPDIR", &self.tmp)
            .env("PWD", cwd)
            .env("LC_ALL", locale)
            .env("LANG", locale)
            .env("RUSH_TRASH_DIR", &self.trash)
            .env("RUSH_DAEMON_DIR", daemon_dir)
            .env("RUSH_AGENT_TRACE", &self.trace_file)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let trace = fs::read_to_string(&self.trace_file).unwrap_or_default();
        RunOut {
            res: CmdResult {
                code: out.status.code(),
                stdout: out.stdout,
                stderr: out.stderr,
                cwd: fs::read(&self.cwd_file).ok(),
            },
            trace,
        }
    }

    fn compare(&self, cwd: &Path, cmd: &str, expected_route: &str, locale: &str) -> String {
        let want = self.run_one(Path::new(ZSH), "-c", cwd, cmd, locale, &self.daemon);
        let mut last_trace = String::new();
        for (bin, flag) in [
            (Path::new(RUSH), "--agent-prefix"),
            (self.zsh_shim.as_path(), "-c"),
        ] {
            let got = self.run_one(bin, flag, cwd, cmd, locale, &self.daemon);
            assert_eq!(
                got.res,
                want.res,
                "mismatch [{locale}] bin={} cmd={cmd:?} trace={:?}",
                bin.display(),
                got.trace
            );
            assert_eq!(
                route_of(&got.trace),
                expected_route,
                "route mismatch [{locale}] bin={} cmd={cmd:?} trace={:?}",
                bin.display(),
                got.trace
            );
            last_trace = got.trace;
        }
        last_trace
    }

    fn compare_with_log(
        &self,
        cwd: &Path,
        cmd: &str,
        expected_route: &str,
        locale: &str,
        log_file: &Path,
        logs: ExpectedLogs<'_>,
    ) {
        let sorted = |mut v: Vec<String>| {
            v.sort();
            v
        };
        let _ = fs::remove_file(log_file);
        let want = self.run_one(Path::new(ZSH), "-c", cwd, cmd, locale, &self.daemon);
        assert_eq!(
            sorted(read_log(log_file)),
            sorted(logs.zsh.iter().map(|s| s.to_string()).collect()),
            "zsh helper log mismatch [{locale}] cmd={cmd:?}"
        );
        for (bin, flag, want_log, entry) in [
            (Path::new(RUSH), "--agent-prefix", logs.prefix, "prefix"),
            (self.zsh_shim.as_path(), "-c", logs.shim, "zsh-shim"),
        ] {
            let _ = fs::remove_file(log_file);
            let got = self.run_one(bin, flag, cwd, cmd, locale, &self.daemon);
            assert_eq!(
                got.res, want.res,
                "mismatch [{locale}] entry={entry} cmd={cmd:?} trace={:?}",
                got.trace
            );
            assert_eq!(
                route_of(&got.trace),
                expected_route,
                "route mismatch [{locale}] entry={entry} cmd={cmd:?} trace={:?}",
                got.trace
            );
            assert_eq!(
                sorted(read_log(log_file)),
                sorted(want_log.iter().map(|s| s.to_string()).collect()),
                "{entry} helper log mismatch [{locale}] cmd={cmd:?} trace={:?}",
                got.trace
            );
        }
    }
}

#[test]
fn grep_hash_and_check_script_recognize_2_1_358_and_older() {
    let env = Env::new("hash-358");
    let helper = env.home.join("helper");
    make_exec(&helper, &fake_multicall_script(None));
    let body = instantiate(
        GREP_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&body);

    let out = common::isolated(&mut common::command(RUSH))
        .args(["--agent-grep-hash", env.snap.to_str().unwrap()])
        .env("HOME", &env.home)
        .env("TMPDIR", &env.tmp)
        .env("RUSH_DAEMON_DIR", &env.daemon)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stdout={stdout}");
    assert!(
        stdout.starts_with(
            "0x64b2f58f0b9d8778 known (2.1.358, tests/fixtures/claude_grep_function_v2.1.358.txt)"
        ),
        "unexpected hash output: {stdout:?}"
    );

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/check-claude-snapshot.sh");
    for fixture in [
        "tests/fixtures/claude_grep_function_v2.1.346.txt",
        "tests/fixtures/claude_grep_function_v2.1.350.txt",
        "tests/fixtures/claude_grep_function_v2.1.358.txt",
    ] {
        let o = common::command(&script)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture))
            .env("RUSH", RUSH)
            .env("HOME", &env.home)
            .env("TMPDIR", &env.tmp)
            .env("RUSH_DAEMON_DIR", &env.daemon)
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&o.stdout);
        assert_eq!(o.status.code(), Some(0), "{fixture}: stdout={s}");
        assert!(
            s.contains("known (") && !s.contains("not known"),
            "{fixture}: {s}"
        );
    }

    // Mutated 2.1.358 must still report not known (exit 1)
    let bad = env.home.join("mutated.sh");
    fs::write(&bad, body.replace("-*-decompress", "-*-otherflag")).unwrap();
    let o = common::command(&script)
        .arg(&bad)
        .env("RUSH", RUSH)
        .env("HOME", &env.home)
        .env("TMPDIR", &env.tmp)
        .env("RUSH_DAEMON_DIR", &env.daemon)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stdout).contains("not known"));
}

#[test]
fn grep_2_1_358_option_filename_collision_parity_and_old_regression() {
    let env = Env::new("grep-opt-guard");
    let work = env.home.join("work");
    let clean = work.join("clean");
    let dirty = work.join("dirty");
    fs::create_dir_all(work.join("-foo")).unwrap();
    fs::create_dir_all(work.join("-efoo")).unwrap();
    fs::create_dir_all(&clean).unwrap();
    fs::create_dir_all(&dirty).unwrap();

    for name in ["-n", "-r", "--include=x", "-e"] {
        fs::write(work.join(name), "x\n").unwrap();
    }
    symlink("/nonexistent-target-369", work.join("-b")).unwrap();
    symlink("/nonexistent-target-369", work.join("-c")).unwrap();
    fs::write(work.join("sample.txt"), "hello\nworld\n").unwrap();
    fs::write(clean.join("sample.txt"), "hello\nworld\n").unwrap();
    fs::write(dirty.join("-n"), "").unwrap();
    fs::write(dirty.join("sample.txt"), "hello\nworld\n").unwrap();

    let count_file = env.tmp.join("cat-count");
    let helper = env.home.join("helper");
    make_exec(&helper, &fake_multicall_script(None));
    let body358 = instantiate(
        GREP_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&body358);

    // Run twice to exercise both cold index build and warm index cache hit.
    for _pass in 0..2 {
        for locale in LOCALES {
            env.compare(&work, "grep -n hello sample.txt", "rush", locale);
            env.compare(&work, "grep -c hello sample.txt", "rush", locale);
            env.compare(&work, "grep -e hello sample.txt", "rush", locale);
            env.compare(&work, "grep -efoo/bar sample.txt", "rush", locale);
            env.compare(&work, "grep -i hello sample.txt", "rush", locale);
            env.compare(&work, "grep -in hello sample.txt", "rush", locale);
            env.compare(&work, "grep -- -n sample.txt", "zsh", locale);
            env.compare(&work, "grep -e -n sample.txt", "zsh", locale);
            env.compare(&work, "grep -A 1 -n sample.txt", "rush", locale);
            env.compare(&work, "grep -b hello sample.txt", "zsh", locale);
            env.compare(&work, "grep -foo/bar hello sample.txt", "zsh", locale);
            env.compare(&work, "grep --include=x hello .", "rush", locale);
            env.compare(
                &work,
                "cd clean && grep -n hello sample.txt",
                "rush",
                locale,
            );
            env.compare(
                &work,
                "cd dirty && grep -n hello sample.txt",
                "rush",
                locale,
            );
            // Newly delegated command-grep flags and empty-match pattern stay in zsh.
            env.compare(&work, "grep -efoo-fuzzy sample.txt", "zsh", locale);
            env.compare(&work, "grep --include=*-fuzzy hello .", "zsh", locale);
            env.compare(&work, "grep '^$' sample.txt", "zsh", locale);
        }
    }

    // Fused pipeline path: collision error must not re-run upstream producer (verified per entry).
    let fake_cat = env.tmp.join("mycat.sh");
    make_exec(
        &fake_cat,
        &format!(
            "#!/bin/sh\nprintf 'cat\\n' >> {}\nexec /bin/cat \"$@\"\n",
            quote(count_file.to_str().unwrap())
        ),
    );
    let pipe_cmd = format!(
        "{} sample.txt | grep -n hello",
        quote(fake_cat.to_str().unwrap())
    );
    env.compare_with_log(
        &work,
        &pipe_cmd,
        "rush",
        "C",
        &count_file,
        ExpectedLogs {
            zsh: &["cat"],
            prefix: &["cat"],
            shim: &["cat"],
        },
    );

    // Plain pipe with built-in cat (exercises fusion.rs plan_group bypass)
    // Verify with RUSH_FUSE_TRACE that clean fuses cat|grep and dirty does not skip collision.
    let fuse_clean = env.tmp.join("fuse-clean");
    let fuse_dirty = env.tmp.join("fuse-dirty");
    for (dir, fuse_file) in [(&clean, &fuse_clean), (&dirty, &fuse_dirty)] {
        let _ = fs::remove_file(fuse_file);
        let inv = format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             eval 'cat sample.txt | grep -n hello' < /dev/null && pwd -P >| {}",
            quote(env.snap.to_str().unwrap()),
            quote(env.cwd_file.to_str().unwrap())
        );
        let out = common::isolated(&mut common::command(RUSH))
            .args(["--agent-prefix", &inv])
            .current_dir(dir)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &env.home)
            .env("ZDOTDIR", &env.home)
            .env("TMPDIR", &env.tmp)
            .env("PWD", dir)
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .env("RUSH_TRASH_DIR", &env.trash)
            .env("RUSH_DAEMON_DIR", &env.daemon)
            .env("RUSH_FUSE_TRACE", fuse_file)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let want = env.run_one(
            Path::new(ZSH),
            "-c",
            dir,
            "cat sample.txt | grep -n hello",
            "C",
            &env.daemon,
        );
        assert_eq!(out.status.code(), want.res.code);
        assert_eq!(out.stdout, want.res.stdout);
        assert_eq!(out.stderr, want.res.stderr);
    }
    let clean_fused = fs::read_to_string(&fuse_clean).unwrap_or_default();
    let dirty_fused = fs::read_to_string(&fuse_dirty).unwrap_or_default();
    assert!(
        clean_fused.contains("fused\tcat|grep"),
        "expected clean pipe to fuse cat|grep, got: {clean_fused:?}"
    );
    assert_eq!(
        dirty_fused, "",
        "expected dirty pipe with ./-n not to fuse, got: {dirty_fused:?}"
    );

    // Old v2.1.346 snapshot in the exact same directory containing `-n`, `-c`, `-e`, `-efoo`
    // must NOT trigger 2.1.358's collision check, AND must preserve the 4 historical zsh fallbacks.
    let body346 = instantiate(
        GREP_346,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&body346);
    for locale in LOCALES {
        env.compare(&work, "grep -n hello sample.txt", "rush", locale);
        env.compare(&work, "grep -c hello sample.txt", "rush", locale);
        env.compare(&work, "grep -e hello sample.txt", "rush", locale);
        env.compare(&work, "grep -efoo/bar sample.txt", "rush", locale);
        // Confirm all 4 fallbacks from ead8f91 already routed to zsh under v2.1.346.
        env.compare(&work, "grep -- -n sample.txt", "zsh", locale);
        env.compare(&work, "grep -e -n sample.txt", "zsh", locale);
        env.compare(&work, "grep -b hello sample.txt", "zsh", locale);
        env.compare(&work, "grep -foo/bar hello sample.txt", "zsh", locale);
    }
}

#[test]
fn grep_multibyte_utf8_dash_args_and_version_scoped_delegation() {
    let env = Env::new("grep-utf8-gating");
    let work = env.home.join("work");
    let clean = work.join("clean_utf8");
    fs::create_dir_all(clean.join("sub")).unwrap();
    let sample = "hello\n-中文\n-中文z\nfoo-fuzzy\nfoo-filter\nfoo-pager\nfoo-view\nfoo-config\nfoo-decompress\nfoo-hexdump\n";
    fs::write(work.join("sample.txt"), sample).unwrap();
    fs::write(work.join("-中文"), "hello\n").unwrap();
    fs::write(clean.join("sample.txt"), sample).unwrap();
    // Recursive `.gitignore` divergence fixture: BSD `command grep` ignores `.gitignore`
    // and searches `sub/ign.txt`, while ugrep/agent_grep skips it.
    fs::write(clean.join("sub/.gitignore"), "ign.txt\n").unwrap();
    fs::write(clean.join("sub/ign.txt"), "foo-filter\n").unwrap();
    fs::write(clean.join("sub/ok.txt"), "foo-filter\n").unwrap();

    let helper = env.home.join("helper");
    make_exec(&helper, &fake_multicall_script(None));

    // All three known versions (2.1.346, 2.1.350, 2.1.358) must handle leading-dash
    // multi-byte UTF-8 args (including `false && grep -- '-中文' sample.txt`) without panicking.
    for (label, tmpl) in [
        ("v2.1.346", GREP_346),
        ("v2.1.350", GREP_350),
        ("v2.1.358", GREP_358),
    ] {
        let body = instantiate(
            tmpl,
            &env.home,
            "/nonexistent/claude",
            helper.to_str().unwrap(),
        );
        env.write_snap(&body);
        for locale in LOCALES {
            for dir in [&work, &clean] {
                for cmd in [
                    "grep -- '-中文' sample.txt",
                    "false && grep -- '-中文' sample.txt",
                    "grep -e '-中文' sample.txt",
                    "grep -e '-中文z' sample.txt",
                    "printf '%s\\n' '-中文' | grep -e '-中文'",
                    "printf '%s\\n' 'foo' | grep -- '-中文'",
                    "printf '%s\\n' '-中文' | grep -i -e '-中文'",
                ] {
                    let want = env.run_one(Path::new(ZSH), "-c", dir, cmd, locale, &env.daemon);
                    for (bin, flag) in [
                        (Path::new(RUSH), "--agent-prefix"),
                        (env.zsh_shim.as_path(), "-c"),
                    ] {
                        let got = env.run_one(bin, flag, dir, cmd, locale, &env.daemon);
                        assert_eq!(
                            got.res,
                            want.res,
                            "{label} [{locale}] dir={} cmd={cmd:?} trace={:?}",
                            dir.display(),
                            got.trace
                        );
                    }
                }
            }
            // Filename and multi-arg forms with leading-dash multi-byte UTF-8 name.
            for cmd in ["grep hello '-中文'", "grep -n hello sample.txt '-中文'"] {
                let want = env.run_one(Path::new(ZSH), "-c", &work, cmd, locale, &env.daemon);
                for (bin, flag) in [
                    (Path::new(RUSH), "--agent-prefix"),
                    (env.zsh_shim.as_path(), "-c"),
                ] {
                    let got = env.run_one(bin, flag, &work, cmd, locale, &env.daemon);
                    assert_eq!(
                        got.res, want.res,
                        "{label} [{locale}] cmd={cmd:?} trace={:?}",
                        got.trace
                    );
                }
            }
            // Baseline (aba32d7c) kept all 8 single-file / --include forms in `rush` on
            // v2.1.346 and v2.1.350; v2.1.358 stays conservatively in `zsh`.
            let expected_route = if label == "v2.1.358" { "zsh" } else { "rush" };
            for cmd in [
                "grep -efoo-fuzzy sample.txt",
                "grep -efoo-filter sample.txt",
                "grep -efoo-pager sample.txt",
                "grep -efoo-view sample.txt",
                "grep -efoo-config sample.txt",
                "grep --include=*-fuzzy hello .",
                "grep -efoo-decompress sample.txt",
                "grep -efoo-hexdump sample.txt",
            ] {
                env.compare(&clean, cmd, expected_route, locale);
            }
            // Recursive `.gitignore` counterexample MUST fall back to `zsh` on all versions
            // so `sub/ign.txt` is searched just like BSD `command grep`.
            env.compare(&clean, "grep -r -efoo-filter sub", "zsh", locale);
        }
    }
}

#[test]
fn find_2_1_358_prune_delete_guard_exclusions_and_old_regression() {
    let env = Env::new("find-358");
    let home = &env.home;
    for sub in [
        "Library/Containers",
        "Library/Group Containers",
        "data/nested",
    ] {
        fs::create_dir_all(home.join(sub)).unwrap();
    }
    fs::write(home.join("Library/Containers/secret.txt"), "needle\n").unwrap();
    fs::write(
        home.join("Library/Group Containers/secret2.txt"),
        "needle\n",
    )
    .unwrap();
    fs::write(home.join("data/one file.json"), "{\"name\":\"alpha\"}\n").unwrap();
    fs::write(home.join("data/nested/中文.json"), "{\"name\":\"beta\"}\n").unwrap();

    let count_file = env.tmp.join("bfs-count");
    let helper = home.join("helper");
    make_exec(&helper, &fake_bfs_recorder_script(&count_file));
    let grep_body = instantiate(
        GREP_358,
        home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    let find_body = instantiate(
        FIND_358,
        home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&format!("{find_body}\n{grep_body}"));

    // 1. Guard must still block real `find ... -delete` before helper runs.
    let _ = fs::remove_file(&count_file);
    let blocked = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        home,
        "find data -prune -delete",
        "C",
        &env.daemon,
    );
    assert_ne!(blocked.res.code, Some(0));
    assert!(
        blocked.trace.starts_with("blocked\t"),
        "expected guard block, got {:?}",
        blocked.trace
    );
    assert!(
        !count_file.exists(),
        "helper must not run on blocked find -delete"
    );
    assert!(home.join("data/one file.json").exists());
    assert!(String::from_utf8_lossy(&blocked.res.stderr).contains("-delete"));

    // 2. Read-only pattern containing " -prune " and " -delete " passes guard and is rejected by 2.1.358 find.
    for _pass in 0..2 {
        let _ = fs::remove_file(&count_file);
        for locale in LOCALES {
            let got = env.run_one(
                Path::new(RUSH),
                "--agent-prefix",
                home,
                "find data -name 'a -prune b -delete c'",
                locale,
                &env.daemon,
            );
            assert_eq!(route_of(&got.trace), "rush", "trace={:?}", got.trace);
            assert_eq!(got.res.code, Some(2));
            assert!(got.res.stdout.is_empty());
            assert_eq!(String::from_utf8_lossy(&got.res.stderr), PRUNE_DELETE_ERR);
            env.compare(
                home,
                "find data -name 'a -prune b -delete c'",
                "rush",
                locale,
            );
            env.compare(
                home,
                "find data -name 'a -prune b -delete c' | cat",
                "rush",
                locale,
            );
        }
        assert!(
            !count_file.exists(),
            "helper must not be executed on prune+delete rejection"
        );
    }

    // 3. Excluded folders & notice parity with recorder helper.
    for locale in LOCALES {
        env.compare(home, "find . -maxdepth 3 -type f", "rush", locale);
        env.compare(home, "find Library/Containers -type f", "rush", locale);
        env.compare(home, "find . -name -exec", "rush", locale);
    }

    // 4. When helper is NOT executable, `else command find` runs and prune+delete rejection does NOT fire.
    fs::remove_file(&helper).unwrap();
    for locale in LOCALES {
        let got = env.run_one(
            Path::new(RUSH),
            "--agent-prefix",
            home,
            "find data -name 'a -prune b -delete c'",
            locale,
            &env.daemon,
        );
        assert_eq!(route_of(&got.trace), "rush", "trace={:?}", got.trace);
        assert_eq!(got.res.code, Some(0));
        assert!(!String::from_utf8_lossy(&got.res.stderr).contains("does nothing with -delete"));
    }

    // 5. Old find wrapper must NOT reject `find data -name 'a -prune b -delete c'`.
    make_exec(&helper, &fake_bfs_recorder_script(&count_file));
    let old_find_body = instantiate(
        FIND_OLD,
        home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&old_find_body);
    env.compare_with_log(
        home,
        "find data -name 'a -prune b -delete c'",
        "rush",
        "C",
        &count_file,
        ExpectedLogs {
            zsh: &["bfs"],
            prefix: &["bfs"],
            shim: &["bfs"],
        },
    );

    // 6. Unknown / mutated 2.1.358 find and grep MUST fall back with `function not known`.
    let mut_find = find_body.replace("-S dfs", "-S bfs");
    let mut_grep = grep_body.replace("-*-decompress", "-*-unknown");
    env.write_snap(&format!("{mut_find}\n{mut_grep}"));
    let ft = env.compare(home, "find data -type f", "zsh", "C");
    assert!(ft.contains("function not known"), "find trace={ft:?}");
    let gt = env.compare(home, "grep -n a data/one\\ file.json", "zsh", "C");
    assert!(gt.contains("function not known"), "grep trace={gt:?}");
}

#[test]
fn pipelines_special_filenames_and_no_rerun_with_2_1_358() {
    let env = Env::new("pipe-358");
    let home = &env.home;
    let work = home.join("work");
    for sub in ["data", "src/deep"] {
        fs::create_dir_all(work.join(sub)).unwrap();
    }
    fs::write(work.join("data/one file.json"), "{\"name\":\"alpha\"}\n").unwrap();
    fs::write(work.join("data/中文.json"), "{\"name\":\"amy\"}\n").unwrap();
    fs::write(work.join("data/beta.json"), "{\"name\":\"beta\"}\n").unwrap();
    fs::write(work.join("src/a.rs"), "TODO one\nalpha\n").unwrap();
    fs::write(work.join("src/deep/b.rs"), "TODO two\nalpha\n").unwrap();

    let count_file = env.tmp.join("helper-count");
    let helper = home.join("helper");
    make_exec(&helper, &fake_multicall_script(Some(&count_file)));
    let grep_body = instantiate(
        GREP_358,
        home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    let find_body = instantiate(
        FIND_358,
        home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&format!(
        "setopt nocaseglob numericglobsort\n{find_body}\n{grep_body}"
    ));

    for locale in LOCALES {
        env.compare_with_log(
            &work,
            "find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a' | sort",
            "rush",
            locale,
            &count_file,
            ExpectedLogs {
                zsh: &["find", "grep"],
                prefix: &["find"],
                shim: &["find"],
            },
        );
        env.compare(&work, "grep -l TODO src/**/*.rs | sort", "rush", locale);
        env.compare(&work, "grep '^alpha$' src/a.rs", "rush", locale);
        env.compare(
            &work,
            "grep -n alpha src/a.rs src/deep/b.rs",
            "rush",
            locale,
        );
    }
}

struct DaemonGuard(Child);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_daemon(dir: &Path, state: &Path) -> DaemonGuard {
    fs::create_dir_all(dir).unwrap();
    fs::create_dir_all(state).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(state, fs::Permissions::from_mode(0o700)).unwrap();
    let child = common::command(RUSH)
        .args(["--daemon", "--dir", dir.to_str().unwrap()])
        .args(["--state-dir", state.to_str().unwrap()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut g = DaemonGuard(child);
    wait_for_reply(&mut g.0, dir);
    g
}

fn run_stats(dir: &Path, tmp: &Path, extra: &[&str]) -> String {
    let mut args = vec!["stats", "--dir", dir.to_str().unwrap()];
    args.extend_from_slice(extra);
    let out = common::command(RUSH)
        .env("TMPDIR", tmp)
        .env("RUSH_DAEMON_DIR", dir)
        .args(&args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

extern "C" {
    fn mkdtemp(template: *mut std::os::raw::c_char) -> *mut std::os::raw::c_char;
}

/// Atomically creates a unique 0700 directory under `/tmp` and only removes that directory.
struct UniqueShortDir(PathBuf);

impl UniqueShortDir {
    fn new(prefix: &str) -> Self {
        let tmpl = CString::new(format!("/tmp/{prefix}-XXXXXX")).unwrap();
        let mut buf = tmpl.into_bytes_with_nul();
        let ptr = unsafe { mkdtemp(buf.as_mut_ptr() as *mut std::os::raw::c_char) };
        assert!(!ptr.is_null(), "mkdtemp failed");
        let path_s = std::str::from_utf8(&buf[..buf.len() - 1]).unwrap();
        Self(PathBuf::from(path_s))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for UniqueShortDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn json_object_section<'a>(json: &'a str, key: &str) -> &'a str {
    let needle = format!("\"{key}\":{{");
    let rest = json
        .split(&needle)
        .nth(1)
        .unwrap_or_else(|| panic!("missing object {key} in: {json}"));
    let end = rest
        .find('}')
        .unwrap_or_else(|| panic!("unterminated object {key} in: {json}"));
    &rest[..end]
}

fn json_u64(json: &str, key: &str) -> u64 {
    let needle = format!("\"{key}\":");
    let rest = json
        .split(&needle)
        .nth(1)
        .unwrap_or_else(|| panic!("missing key {key} in: {json}"));
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|e| panic!("bad u64 for {key} in {json}: {e}"))
}

fn json_str_unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    let code = u32::from_str_radix(&hex, 16).unwrap();
                    out.push(char::from_u32(code).unwrap());
                }
                Some(other) => out.push(other),
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_top_fallbacks(json: &str) -> Vec<(String, u64)> {
    let rest = json
        .split("\"top_fallbacks\":[")
        .nth(1)
        .unwrap_or_else(|| panic!("missing top_fallbacks in: {json}"));
    let end = rest
        .find(']')
        .unwrap_or_else(|| panic!("unterminated top_fallbacks in: {json}"));
    let body = &rest[..end];
    if body.is_empty() {
        return Vec::new();
    }
    body.split("},{")
        .map(|item| {
            let trimmed = item.trim_matches(|c| c == '{' || c == '}');
            let reason_rest = trimmed
                .split("\"reason\":\"")
                .nth(1)
                .unwrap_or_else(|| panic!("missing reason in: {trimmed}"));
            let mut r_end = 0;
            let rb = reason_rest.as_bytes();
            while r_end < rb.len() {
                if rb[r_end] == b'\\' {
                    r_end += 2;
                    continue;
                }
                if rb[r_end] == b'"' {
                    break;
                }
                r_end += 1;
            }
            (
                json_str_unescape(&reason_rest[..r_end]),
                json_u64(trimmed, "count"),
            )
        })
        .collect()
}

#[test]
fn stats_reports_unknown_snapshot_functions_and_clears_when_known() {
    let short_root = UniqueShortDir::new("r369s");
    let d_unknown = short_root.path().join("du");
    let s_unknown = short_root.path().join("su");
    let d_known = short_root.path().join("dk");
    let s_known = short_root.path().join("sk");

    let env = Env::new("stats-358");
    let home = &env.home;
    fs::create_dir_all(home.join("work")).unwrap();
    fs::write(home.join("work/f.txt"), "hello\n").unwrap();
    let helper = home.join("helper");
    make_exec(&helper, &fake_multicall_script(None));

    // 1. Unknown grep & find -> rush stats shows both `function not known` entries
    let unknown_grep = instantiate(
        GREP_358,
        home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    )
    .replace("-*-decompress", "-*-unknown");
    let unknown_find = instantiate(
        FIND_358,
        home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    )
    .replace("-S dfs", "-S bfs");
    env.write_snap(&format!("{unknown_find}\n{unknown_grep}"));

    let _du = start_daemon(&d_unknown, &s_unknown);
    let t1 = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "grep -c hello f.txt",
        "C",
        &d_unknown,
    );
    let t2 = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "find . -name f.txt",
        "C",
        &d_unknown,
    );
    assert_eq!(route_of(&t1.trace), "zsh");
    assert_eq!(route_of(&t2.trace), "zsh");

    let mut u_json = String::new();
    let mut u_human = String::new();
    for _ in 0..40 {
        u_json = run_stats(&d_unknown, &env.tmp, &["--json"]);
        if json_u64(&u_json, "total_calls") == 2 {
            u_human = run_stats(&d_unknown, &env.tmp, &[]);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(json_u64(&u_json, "total_calls"), 2, "unknown: {u_json}");
    assert_eq!(json_u64(&u_json, "fallback_zsh_calls"), 2);
    assert_eq!(json_u64(&u_json, "rush_inproc_calls"), 0);
    let u_req = json_object_section(&u_json, "requests");
    assert_eq!(json_u64(u_req, "total"), 2);
    assert_eq!(json_u64(u_req, "fallback"), 2);
    let mut u_fbs = parse_top_fallbacks(&u_json);
    u_fbs.sort();
    assert_eq!(
        u_fbs,
        vec![
            (
                "`find' is an alias or a function of the snapshot: function not known".into(),
                1
            ),
            (
                "`grep' is an alias or a function of the snapshot: function not known".into(),
                1
            ),
        ],
        "unexpected unknown top_fallbacks: {u_json}"
    );
    assert!(
        u_human.contains("top fallbacks:")
            && u_human
                .contains("`grep' is an alias or a function of the snapshot: function not known")
            && u_human
                .contains("`find' is an alias or a function of the snapshot: function not known"),
        "stats human missing unknown functions: {u_human}"
    );

    // 2. Known 2.1.358 grep & find -> verify all 3 events arrived, including the 1 expected fallback
    let known_grep = instantiate(
        GREP_358,
        home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    let known_find = instantiate(
        FIND_358,
        home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&format!("{known_find}\n{known_grep}"));

    let _dk = start_daemon(&d_known, &s_known);
    let tk1 = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "grep -c hello f.txt",
        "C",
        &d_known,
    );
    let tk2 = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "find . -name f.txt",
        "C",
        &d_known,
    );
    let tk3 = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "find . -mtime -1",
        "C",
        &d_known,
    );
    assert_eq!(route_of(&tk1.trace), "rush");
    assert_eq!(route_of(&tk2.trace), "rush");
    assert_eq!(route_of(&tk3.trace), "zsh");

    let mut k_json = String::new();
    let mut k_human = String::new();
    for _ in 0..40 {
        k_json = run_stats(&d_known, &env.tmp, &["--json"]);
        if json_u64(&k_json, "total_calls") == 3 && json_u64(&k_json, "fallback_zsh_calls") == 1 {
            k_human = run_stats(&d_known, &env.tmp, &[]);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(
        json_u64(&k_json, "total_calls"),
        3,
        "known stats JSON did not record all 3 events: {k_json}"
    );
    assert_eq!(
        json_u64(&k_json, "rush_inproc_calls") + json_u64(&k_json, "rush_ext_calls"),
        2,
        "expected 2 rush calls: {k_json}"
    );
    assert_eq!(json_u64(&k_json, "fallback_zsh_calls"), 1);
    let k_req = json_object_section(&k_json, "requests");
    assert_eq!(json_u64(k_req, "total"), 3);
    assert_eq!(json_u64(k_req, "fallback"), 1);
    assert_eq!(
        parse_top_fallbacks(&k_json),
        vec![("`find' is an alias or a function of the snapshot".into(), 1)],
        "unexpected known top_fallbacks: {k_json}"
    );
    assert!(
        k_human.contains("top fallbacks:")
            && k_human.contains("`find' is an alias or a function of the snapshot")
            && !k_human.contains("function not known"),
        "stats human mismatch for known 2.1.358: {k_human}"
    );
}

#[test]
fn grep_32k_boundary_with_generated_flag_collision_does_not_drop_last_file() {
    let env = Env::new("grep-32k-collision");
    let work = env.home.join("work");
    fs::create_dir_all(&work).unwrap();
    let args_log = env.tmp.join("args.log");
    let helper = env.home.join("helper");
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "-G" ]; then
  shift 11
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -J1|--directories=read|-Y) shift ;;
      *) break ;;
    esac
  done
  printf 'call:%s\n' "$*" >> {}
  exec /usr/bin/grep "$@"
fi
exit 93
"#,
        quote(args_log.to_str().unwrap())
    );
    make_exec(&helper, &script);
    let body = instantiate(
        GREP_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&body);

    // 4096 lines of `a:hello\n` is 32,768 bytes (exact PIECE flush boundary).
    let a_4096 = "hello\n".repeat(4096);
    let a_4095 = "hello\n".repeat(4095);
    fs::write(work.join("a"), &a_4096).unwrap();
    // U+017F (LATIN SMALL LETTER LONG S) forces non-ASCII `-i` fallback to child function.
    fs::write(work.join("b"), "hello \u{017f}\n").unwrap();
    fs::write(work.join("-H"), "").unwrap();

    for locale in LOCALES {
        // Must NOT drop `b` after flushing 32 KiB: route whole command to zsh before writing.
        let trace = env.compare(&work, "grep -i hello a b", "rush", locale);
        assert!(
            trace.contains("grep\tzsh:"),
            "expected whole grep to fall back to zsh before output [{locale}], got: {trace:?}"
        );
    }

    // With 4095 lines (< 32 KiB), still falls back cleanly to zsh with no partial output.
    fs::write(work.join("a"), &a_4095).unwrap();
    for locale in LOCALES {
        env.compare(&work, "grep -i hello a b", "rush", locale);
    }

    // Without `./-H`, 4096 lines stays in rush and delegates only `b` with `-H`.
    fs::write(work.join("a"), &a_4096).unwrap();
    fs::remove_file(work.join("-H")).unwrap();
    let _ = fs::remove_file(&args_log);
    env.compare(&work, "grep -i hello a b", "rush", "C");
    let logged = read_log(&args_log);
    assert!(
        logged.iter().any(|l| l.contains("-H") && l.contains(" b")),
        "expected child delegation for b with -H when no ./-H exists, got: {logged:?}"
    );
}

#[test]
fn grep_function_single_mutation_always_unknown() {
    let env = Env::new("grep-mutation");
    let work = env.home.join("work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("sample.txt"), "hello\nHELLO\n").unwrap();
    let helper = env.home.join("helper");
    // Fake program honors `-i` (even when injected before `-G`) and forwards to /usr/bin/grep.
    make_exec(
        &helper,
        r#"#!/bin/sh
extra=""
if [ "$1" = "-i" ]; then
  extra="-i"
  shift
fi
if [ "$1" = "-G" ]; then
  shift 11
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -J1|--directories=read|-Y) shift ;;
      *) break ;;
    esac
  done
  if [ -n "$extra" ]; then
    exec /usr/bin/grep "$extra" "$@"
  fi
  exec /usr/bin/grep "$@"
fi
exit 93
"#,
    );
    let helper_s = helper.to_str().unwrap();

    // First verify the exact review counterexample: adding `-i` on line 87 of 2.1.358.
    let orig_358 = instantiate(GREP_358, &env.home, "/nonexistent/claude", helper_s);
    let mut_358_line87 = orig_358.replace(
        &format!("ARGV0=ugrep {helper_s} -G"),
        &format!("ARGV0=ugrep {helper_s} -i -G"),
    );
    // Only mutate the last occurrence (line 87), leaving earlier lines unchanged.
    let mut_358_once = {
        let needle = format!("ARGV0=ugrep {helper_s} -G");
        let idx = orig_358.rfind(&needle).expect("needle in 358");
        let mut s = orig_358.clone();
        s.replace_range(
            idx..idx + needle.len(),
            &format!("ARGV0=ugrep {helper_s} -i -G"),
        );
        s
    };
    assert_ne!(mut_358_once, orig_358);
    assert_ne!(mut_358_line87, orig_358);

    // Check hash CLI and runtime routing for the review counterexample.
    let mut_snap = env.home.join("mut358.sh");
    fs::write(&mut_snap, &mut_358_once).unwrap();
    let out = common::command(RUSH)
        .args(["--agent-grep-hash", mut_snap.to_str().unwrap()])
        .env("HOME", &env.home)
        .env("TMPDIR", &env.tmp)
        .output()
        .unwrap();
    let hash_s = String::from_utf8_lossy(&out.stdout);
    assert!(
        (out.status.code() == Some(1) || hash_s.contains("not known"))
            && !hash_s.contains("known ("),
        "expected mutated 2.1.358 line 87 to be unknown, got status={:?} stdout={hash_s:?}",
        out.status.code()
    );
    env.write_snap(&mut_358_once);
    for locale in LOCALES {
        env.compare(&work, "grep -c hello sample.txt", "zsh", locale);
    }

    // Systematic single-point mutations across ALL 3 known templates (2.1.346, 2.1.350, 2.1.358).
    let helper1 = env.home.join("helper1");
    let helper2 = env.home.join("helper2");
    let h1 = helper1.to_str().unwrap();
    let h2 = helper2.to_str().unwrap();
    for (label, tmpl) in [
        ("2.1.346", GREP_346),
        ("2.1.350", GREP_350),
        ("2.1.358", GREP_358),
    ] {
        let base = instantiate(tmpl, &env.home, h1, h2);
        let mut mutations: Vec<(&str, String)> = Vec::new();
        // Extra `-i` in first branch ugrep invocation
        {
            let needle = format!("ARGV0=ugrep {h1} -G");
            let idx = base.find(&needle).unwrap();
            let mut s = base.clone();
            s.replace_range(idx..idx + needle.len(), &format!("ARGV0=ugrep {h1} -i -G"));
            mutations.push(("branch1-extra-flag", s));
        }
        // Extra `-i` in second branch ugrep invocation
        {
            let needle = format!("ARGV0=ugrep {h2} -G");
            let idx = base.rfind(&needle).unwrap();
            let mut s = base.clone();
            s.replace_range(idx..idx + needle.len(), &format!("ARGV0=ugrep {h2} -i -G"));
            mutations.push(("branch2-extra-flag", s));
        }
        // Extra `-i` in exec -a ugrep line (branch 2)
        {
            let needle = format!("exec -a ugrep {h2} -G");
            let idx = base.rfind(&needle).unwrap();
            let mut s = base.clone();
            s.replace_range(
                idx..idx + needle.len(),
                &format!("exec -a ugrep {h2} -i -G"),
            );
            mutations.push(("branch2-exec-extra-flag", s));
        }
        // Swap h1 -> h2 on a branch1 ugrep line (-x check no longer matches invoked binary)
        {
            let needle = format!("ARGV0=ugrep {h1} -G");
            let idx = base.find(&needle).unwrap();
            let mut s = base.clone();
            s.replace_range(idx..idx + needle.len(), &format!("ARGV0=ugrep {h2} -G"));
            mutations.push(("branch1-mismatch-prog", s));
        }
        // Swap h2 -> h1 on a branch2 ugrep line
        {
            let needle = format!("ARGV0=ugrep {h2} -G");
            let idx = base.rfind(&needle).unwrap();
            let mut s = base.clone();
            s.replace_range(idx..idx + needle.len(), &format!("ARGV0=ugrep {h1} -G"));
            mutations.push(("branch2-mismatch-prog", s));
        }
        // Swap flag order inside UGREP_FLAGS
        mutations.push((
            "reordered-ugrep-flags",
            base.replacen(
                "-G --ignore-files --hidden",
                "-G --hidden --ignore-files",
                1,
            ),
        ));
        // Replace `-x` order (swap `if [[ -x h1 ]]` and `elif [[ -x h2 ]]` headers only)
        {
            let s = base
                .replacen(
                    &format!("if [[ -x {h1} ]]"),
                    &format!("if [[ -x {h2} ]]"),
                    1,
                )
                .replacen(
                    &format!("elif [[ -x {h2} ]]"),
                    &format!("elif [[ -x {h1} ]]"),
                    1,
                );
            mutations.push(("swapped-x-checks", s));
        }
        // Add a dummy option right before `UGREP_FLAGS` via different spacing
        mutations.push((
            "extra-space-before-flags",
            base.replacen(&format!("{h2} -G"), &format!("{h2}  -G"), 1),
        ));

        for (mname, mutated) in mutations {
            assert_ne!(mutated, base, "{label}/{mname} did not mutate template");
            let p = env.home.join(format!("mut-{label}-{mname}.sh"));
            fs::write(&p, &mutated).unwrap();
            let o = common::command(RUSH)
                .args(["--agent-grep-hash", p.to_str().unwrap()])
                .env("HOME", &env.home)
                .env("TMPDIR", &env.tmp)
                .output()
                .unwrap();
            let s = String::from_utf8_lossy(&o.stdout);
            assert!(
                (o.status.code() == Some(1) || s.contains("not known")) && !s.contains("known ("),
                "{label}/{mname} should be unknown, got stdout={s:?} status={:?}",
                o.status.code()
            );
        }
    }
}

#[test]
fn find_with_snapshot_ifs_override_falls_back_and_keeps_delete_guard() {
    let env = Env::new("find-ifs-358");
    let work = env.home.join("work");
    fs::create_dir_all(work.join("data")).unwrap();
    fs::write(work.join("data/keep.txt"), "keep\n").unwrap();

    let count_file = env.tmp.join("bfs-count");
    let helper = env.home.join("helper");
    make_exec(&helper, &fake_bfs_recorder_script(&count_file));
    let find_body = instantiate(
        FIND_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );

    // With IFS=: in the snapshot, zsh joins `$*` with `:`, so this read-only query MUST NOT be rejected.
    env.write_snap(&format!("IFS=:\n{find_body}"));
    for locale in LOCALES {
        env.compare_with_log(
            &work,
            "find data -name 'a -prune' -iname '-delete c'",
            "zsh",
            locale,
            &count_file,
            ExpectedLogs {
                zsh: &["bfs"],
                prefix: &["bfs"],
                shim: &["bfs"],
            },
        );
    }

    // Real delete MUST still be blocked by Rush's guard even when snapshot overrides IFS.
    let _ = fs::remove_file(&count_file);
    let out = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &work,
        "find data -prune -delete",
        "C",
        &env.daemon,
    );
    assert_eq!(out.res.code, Some(126));
    assert_eq!(read_log(&count_file), Vec::<String>::new());
    assert!(work.join("data/keep.txt").exists());

    // Additional snapshot IFS mutation forms at top level must fall back to zsh for `find`.
    for snippet in [
        "true && IFS=:",
        "false || IFS=:",
        "{ IFS=:; }",
        "read IFS < /dev/null",
        ": ${IFS:=:}",
        "IFS+=:",
        "a=1 IFS=:",
        "eval 'IFS=:'",
    ] {
        env.write_snap(&format!("{snippet}\n{find_body}"));
        let got = env.run_one(
            Path::new(RUSH),
            "--agent-prefix",
            &work,
            "find data -name 'a -prune' -iname '-delete c'",
            "C",
            &env.daemon,
        );
        assert_eq!(
            route_of(&got.trace),
            "zsh",
            "expected zsh fallback for IFS snippet {snippet:?}, got trace={:?}",
            got.trace
        );
    }

    // `IFS` inside an unexecuted user function body does NOT execute when sourcing the snapshot,
    // so `find` must stay in `rush` (corrected rule per review).
    env.write_snap(&format!("f() {{ typeset -g IFS=:; }}\n{find_body}"));
    let got_fn = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &work,
        "find data -name 'a -prune b -delete c'",
        "C",
        &env.daemon,
    );
    assert_eq!(
        route_of(&got_fn.trace),
        "rush",
        "expected rush for unexecuted function body containing IFS, got trace={:?}",
        got_fn.trace
    );

    // Without IFS=:, the exact same read-only query is rejected by 2.1.358's `-prune -delete` check.
    env.write_snap(&find_body);
    env.compare_with_log(
        &work,
        "find data -name 'a -prune' -iname '-delete c'",
        "rush",
        "C",
        &count_file,
        ExpectedLogs {
            zsh: &[],
            prefix: &[],
            shim: &[],
        },
    );
}

#[test]
fn snapshot_overridden_printf_or_echo_falls_back_to_zsh() {
    let env = Env::new("override-printf-echo");
    let work = env.home.join("work");
    fs::create_dir_all(work.join("data")).unwrap();
    fs::write(work.join("sample.txt"), "hello\n").unwrap();
    fs::write(work.join("-n"), "").unwrap();

    let count_file = env.tmp.join("helper-count");
    let helper = env.home.join("helper");
    make_exec(&helper, &fake_bfs_recorder_script(&count_file));
    let grep_body = instantiate(
        GREP_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    let find_body = instantiate(
        FIND_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );

    // Overridden `printf` before `function grep`
    env.write_snap(&format!(
        "function printf {{ builtin printf 'CUSTOM PRINTF\\n' }}\n{grep_body}"
    ));
    for locale in LOCALES {
        env.compare(&work, "grep -n hello sample.txt", "zsh", locale);
    }

    // Overridden `echo` before `function find`
    env.write_snap(&format!(
        "function echo {{ builtin printf 'CUSTOM ECHO\\n' }}\n{find_body}"
    ));
    for locale in LOCALES {
        env.compare_with_log(
            &work,
            "find data -name 'a -prune b -delete c'",
            "zsh",
            locale,
            &count_file,
            ExpectedLogs {
                zsh: &[],
                prefix: &[],
                shim: &[],
            },
        );
    }
    // Additional override forms for `printf` and `echo` must also fall back to zsh.
    for snippet in [
        "disable printf",
        "unfunction printf",
        "alias -g printf=echo",
        "eval 'function printf { builtin printf X; }'",
    ] {
        env.write_snap(&format!("{snippet}\n{grep_body}"));
        let got = env.run_one(
            Path::new(RUSH),
            "--agent-prefix",
            &work,
            "grep -n hello sample.txt",
            "C",
            &env.daemon,
        );
        assert_eq!(
            route_of(&got.trace),
            "zsh",
            "expected zsh fallback for grep snippet {snippet:?}, got trace={:?}",
            got.trace
        );
    }
    for snippet in [
        "disable echo",
        "unfunction echo",
        "alias -g echo=printf",
        "eval 'function echo { builtin printf X; }'",
        "enable -n echo",
        "zmodload zsh/stat",
        "source /nonexistent/extra.sh",
    ] {
        env.write_snap(&format!("{snippet}\n{find_body}"));
        let got = env.run_one(
            Path::new(RUSH),
            "--agent-prefix",
            &work,
            "find data -name 'a -prune b -delete c'",
            "C",
            &env.daemon,
        );
        assert_eq!(
            route_of(&got.trace),
            "zsh",
            "expected zsh fallback for find snippet {snippet:?}, got trace={:?}",
            got.trace
        );
    }

    // Alias names that redefine printf/echo fall back to zsh.
    env.write_snap(&format!("alias -- printf='echo X'\n{grep_body}"));
    let got_ap = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &work,
        "grep -n hello sample.txt",
        "C",
        &env.daemon,
    );
    assert_eq!(route_of(&got_ap.trace), "zsh");

    env.write_snap(&format!("alias -- echo='printf X'\n{find_body}"));
    let got_ae = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &work,
        "find data -name 'a -prune b -delete c'",
        "C",
        &env.daemon,
    );
    assert_eq!(route_of(&got_ae.trace), "zsh");
}

#[test]
fn realistic_user_snapshot_with_30_plus_functions_keeps_rush_routing() {
    let env = Env::new("realistic-snap-358");
    let work = env.home.join("work");
    fs::create_dir_all(work.join("data")).unwrap();
    fs::write(work.join("sample.txt"), "hello\nworld\n").unwrap();
    fs::write(work.join("data/one.txt"), "hello\n").unwrap();

    let count_file = env.tmp.join("helper-count");
    let helper = env.home.join("helper");
    make_exec(&helper, &fake_multicall_script(Some(&count_file)));
    let grep_body = instantiate(
        GREP_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    let find_body = instantiate(
        FIND_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );

    // Build a synthetic snapshot with 35+ user functions and aliases containing
    // echo, printf, local IFS=, IFS=$'\n', read, eval, here-documents, nested braces,
    // quoted closing braces, and single-line functions.
    let mut snap = String::new();
    snap.push_str("alias -- grt='cd \"$(git rev-parse --show-toplevel || echo .)\"'\n");
    snap.push_str("alias -- say='printf \"%s\\n\" hello'\n");
    snap.push_str("alias -- ll='ls -la'\n");
    snap.push_str("function user_nested_braces {\n  local x=\"}\"\n  local y='}'\n  {\n    echo \"inner $x $y\"\n    printf '%s\\n' ok\n  }\n}\n");
    snap.push_str("user_heredoc () {\n  cat <<EOF\n}\necho not-top-level\nIFS=:\nEOF\n  cat <<'END'\n}\nprintf nope\nEND\n}\n");
    snap.push_str("user_ifs_read () {\n  local IFS=$'\\n'\n  local line\n  read -r line < /dev/null\n  eval \"echo \\$line\"\n}\n");
    snap.push_str("user_single_line() { local IFS=:; printf '%s\\n' \"$1\"; echo done; }\n");
    for i in 0..32 {
        snap.push_str(&format!(
            "user_fn_{i} () {{\n  local IFS=' '\n  echo \"fn {i}\"\n  printf '%s\\n' \"{}\"\n}}\n",
            i
        ));
    }
    snap.push_str(&find_body);
    snap.push('\n');
    snap.push_str(&grep_body);
    snap.push('\n');
    env.write_snap(&snap);

    for locale in LOCALES {
        env.compare(&work, "grep -c hello sample.txt", "rush", locale);
        env.compare(
            &work,
            "find data -name 'a -prune b -delete c'",
            "rush",
            locale,
        );
    }

    // Unclosed brace makes function boundaries uncertain -> conservatively fall back to zsh.
    env.write_snap(&format!(
        "{grep_body}\n{find_body}\nbroken_fn () {{\n  echo oops\n"
    ));
    let got_g = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &work,
        "grep -c hello sample.txt",
        "C",
        &env.daemon,
    );
    let got_f = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &work,
        "find data -type f",
        "C",
        &env.daemon,
    );
    assert_eq!(route_of(&got_g.trace), "zsh");
    assert_eq!(route_of(&got_f.trace), "zsh");
}

#[test]
fn all_macos_zsh_builtin_functions_with_2_1_358_keep_rush_routing() {
    let env = Env::new("all-zsh-fns-358");
    let work = env.home.join("work");
    fs::create_dir_all(work.join("data")).unwrap();
    fs::write(work.join("sample.txt"), "hello\nworld\n").unwrap();
    fs::write(work.join("data/one.txt"), "hello\n").unwrap();

    let count_file = env.tmp.join("helper-count");
    let helper = env.home.join("helper");
    make_exec(&helper, &fake_multicall_script(Some(&count_file)));
    let grep_body = instantiate(
        GREP_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    let find_body = instantiate(
        FIND_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );

    let out = common::command(ZSH)
        .args([
            "-fc",
            r#"setopt null_glob
dirs=(/usr/share/zsh/5*/functions)
if (( ${#dirs} == 0 )); then
  exit 2
fi
for d in $dirs; do
  fpath=($d $d/**/*(N/))
  for f in $d/**/*(.N); do
    n=${f:t}
    autoload -Uz +X -- "$n" 2>/dev/null || continue
    typeset -f -- "$n"
  done
done"#,
        ])
        .output()
        .expect("run /bin/zsh");
    if out.status.code() == Some(2) {
        common::skipped("/usr/share/zsh/5*/functions directory is unavailable");
        return;
    }
    let builtins = String::from_utf8_lossy(&out.stdout);
    // Place 2.1.358 wrappers before the 4 MB macOS completion corpus so pre-existing
    // `guard::defined` scanning of an earlier completion function does not hide them.
    let snap = format!("{find_body}\n{grep_body}\n{builtins}\n");
    env.write_snap(&snap);

    for locale in LOCALES {
        let gt = env.compare(&work, "grep -c hello sample.txt", "rush", locale);
        assert!(!gt.contains("function not known"), "grep trace={gt:?}");
        let ft = env.compare(
            &work,
            "find data -name 'a -prune b -delete c'",
            "rush",
            locale,
        );
        assert!(!ft.contains("function not known"), "find trace={ft:?}");
    }
}

#[test]
fn claude_version_path_with_at_and_marker_literals_in_find_and_grep() {
    let env = Env::new("at-path-358");
    let work = env.home.join("work");
    fs::create_dir_all(work.join("data")).unwrap();
    fs::write(work.join("sample.txt"), "hello\nworld\n").unwrap();
    fs::write(work.join("data/one.txt"), "hello\n").unwrap();

    // Realistic Claude Code 2.1.358 versioned bundle path containing `@`.
    let helper_dir = env
        .home
        .join("versions/bundles/2.1.358@0123456789ab.cdef0123/claude.app/Contents/MacOS");
    let helper = helper_dir.join("claude");
    let count_file = env.tmp.join("helper-count");
    make_exec(&helper, &fake_multicall_script(Some(&count_file)));
    let helper_s = helper.to_str().unwrap();

    let grep_body = instantiate(GREP_358, &env.home, helper_s, "/nonexistent/claude2");
    let find_body = instantiate(FIND_358, &env.home, helper_s, "/nonexistent/claude2");
    env.write_snap(&format!("{find_body}\n{grep_body}"));

    for locale in LOCALES {
        env.compare(&work, "grep -c hello sample.txt", "rush", locale);
        env.compare(
            &work,
            "find data -name 'a -prune b -delete c'",
            "rush",
            locale,
        );
    }

    // Paths containing literal template markers `@HOME@` / `@CLAUDE2@` must NOT be
    // double-substituted during template expansion.
    let marker_first = env.home.join("versions/2.1.358@HOME@and@CLAUDE2@/claude");
    let marker_second = env.home.join("versions/fallback@CLAUDE1@/claude");
    make_exec(&marker_first, &fake_multicall_script(Some(&count_file)));
    let m1 = marker_first.to_str().unwrap();
    let m2 = marker_second.to_str().unwrap();

    // Real match where both `-x` and `exec` use the exact literal marker path.
    let find_marker = instantiate(FIND_358, &env.home, m1, m2);
    let grep_marker = instantiate(GREP_358, &env.home, m1, m2);
    env.write_snap(&format!("{find_marker}\n{grep_marker}"));
    env.compare(&work, "grep -c hello sample.txt", "rush", "C");
    env.compare(&work, "find data -name 'a -prune b -delete c'", "rush", "C");

    // Mutated body simulating double-substitution of `@CLAUDE2@` inside `first` must fall back.
    let bad_find = find_marker.replacen(
        &format!("exec -a bfs {m1}"),
        &format!("exec -a bfs {}", m1.replace("@CLAUDE2@", m2)),
        1,
    );
    assert_ne!(bad_find, find_marker);
    env.write_snap(&bad_find);
    let got_bad = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &work,
        "find data -type f",
        "C",
        &env.daemon,
    );
    assert_eq!(route_of(&got_bad.trace), "zsh");

    // Unquoted path containing a character requiring quoting (`;`) must still be rejected.
    let bad_char = format!("{};evil", helper_s);
    let bad_find_char = instantiate(FIND_358, &env.home, &bad_char, "/nonexistent/claude2");
    env.write_snap(&bad_find_char);
    let got_char = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &work,
        "find data -type f",
        "C",
        &env.daemon,
    );
    assert_eq!(route_of(&got_char.trace), "zsh");
}

#[test]
fn real_claude_2_1_358_parity_when_installed() {
    let Some(claude) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|p| p.join(".local/bin/claude"))
        .filter(|p| p.is_file())
    else {
        common::skipped("~/.local/bin/claude is unavailable");
        return;
    };
    let env = Env::new("real-claude-358");
    let home = &env.home;
    for sub in [
        "Library/Containers",
        "Library/Group Containers",
        "work/data",
        "work/src/deep",
        "collision",
    ] {
        fs::create_dir_all(home.join(sub)).unwrap();
    }
    fs::write(home.join("Library/Containers/app.txt"), "needle\n").unwrap();
    fs::write(home.join("Library/Group Containers/grp.txt"), "needle\n").unwrap();
    fs::write(home.join("work/f.txt"), "hello\nworld\n").unwrap();
    fs::write(
        home.join("work/data/one file.json"),
        "{\"name\":\"alpha\"}\n",
    )
    .unwrap();
    fs::write(home.join("work/data/中文.json"), "{\"name\":\"amy\"}\n").unwrap();
    fs::write(home.join("work/src/a.rs"), "alpha\nTODO\n").unwrap();
    fs::write(home.join("work/src/deep/b.rs"), "alpha\nbeta\n").unwrap();
    fs::write(home.join("collision/-n"), "").unwrap();
    fs::write(home.join("collision/f.txt"), "hello\n").unwrap();

    let claude_s = claude.to_str().unwrap();
    let grep_body = instantiate(GREP_358, home, "/nonexistent/claude", claude_s);
    let find_body = instantiate(FIND_358, home, "/nonexistent/claude", claude_s);
    env.write_snap(&format!("{find_body}\n{grep_body}"));

    let work = home.join("work");
    for locale in LOCALES {
        env.compare(&work, "grep -c hello f.txt", "rush", locale);
        env.compare(&work, "grep '^alpha$' src/a.rs", "rush", locale);
        env.compare(
            &work,
            "grep -n alpha src/a.rs src/deep/b.rs",
            "rush",
            locale,
        );
        env.compare(&work, "grep -rn TODO src", "rush", locale);
        env.compare(&work, "grep '^$' f.txt", "zsh", locale);
        env.compare(
            &home.join("collision"),
            "grep -n hello f.txt",
            "rush",
            locale,
        );
        env.compare(&work, "find . -name 'a -prune b -delete c'", "rush", locale);
        env.compare(home, "find . -maxdepth 3 -type f", "rush", locale);
        let gt = env.compare(home, "grep -r needle .", "rush", locale);
        assert!(
            gt.contains("grep\tzsh: the home directory or a directory above it"),
            "expected home-dir delegation trace, got: {gt:?}"
        );
        env.compare(
            &work,
            "find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a' | sort",
            "rush",
            locale,
        );
    }
}

fn fake_case_aware_grep_helper() -> &'static str {
    r#"#!/bin/sh
ignore=""
if [ "$1" = "-i" ]; then
  ignore="-i"
  shift
fi
case "$1" in
  -G)
    [ "$2 $3 $4 $5" = "--ignore-files --hidden -I --encoding=UTF-8" ] || exit 92
    shift 11
    while [ "$#" -gt 0 ]; do
      case "$1" in
        -J1|--directories=read|-Y) shift ;;
        *) break ;;
      esac
    done
    if [ -n "$ignore" ]; then
      exec /usr/bin/grep -i "$@"
    fi
    exec /usr/bin/grep "$@"
    ;;
  *)
    exit 93
    ;;
esac
"#
}

#[test]
fn snapshot_pattern_braces_mid_drift_and_scan_failure_preserve_definitions() {
    let env = Env::new("pattern-braces-369");
    let work = env.home.join("work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("-n"), "").unwrap();
    fs::write(work.join("f"), "hello\nhello\n").unwrap();
    fs::write(work.join("mixed"), "hello\nHELLO\n").unwrap();

    let helper = env.home.join("helper");
    make_exec(&helper, fake_case_aware_grep_helper());
    let grep_ok = instantiate(
        GREP_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    let grep_mutated_i = grep_ok.replace(" -G ", " -i -G ");
    assert_ne!(grep_mutated_i, grep_ok);
    let find_ok = instantiate(
        FIND_358,
        &env.home,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    let cat_alias = "alias -- cat='wc -l'";

    // 1. Valid `[[ ]]` and `case` pattern brace forms (including mid-file `{` / `}` pairs
    //    that would drift and rebalance at EOF if miscounted as compound blocks) must keep
    //    Rush routing for verified 2.1.358 functions while never hiding later definitions.
    let recognized_cases: &[(&str, &str, &str)] = &[
        (
            "cond-open-brace",
            "f () {\n\t[[ $1 == *{* ]]\n}",
            "",
        ),
        (
            "cond-both-braces-one-pattern",
            "f () {\n\t[[ $1 == *{*}* ]]\n}",
            "",
        ),
        (
            "cond-split-brace-drift-balanced-at-eof",
            "f1 () {\n\t[[ $1 == *{* ]]\n}",
            "f2 () {\n\t[[ $1 == *}* ]]\n}",
        ),
        (
            "case-both-braces-one-func",
            "f () {\n\tcase $1 in\n\t\t(*{*) echo open ;;\n\t\t(*}*) echo close ;;\n\t\t({) echo lb ;;\n\t\t(}) echo rb ;;\n\tesac\n}",
            "",
        ),
        (
            "case-split-brace-drift-balanced-at-eof",
            "f1 () {\n\tcase $1 in\n\t\t(*{*) echo open ;;\n\tesac\n}",
            "f2 () {\n\tcase $1 in\n\t\t(*}*) echo close ;;\n\tesac\n}",
        ),
    ];

    for (label, before, after) in recognized_cases {
        // 1a. Verified 2.1.358 grep collision (`./-n`), find rejection, and `alias -- cat='wc -l'`.
        env.write_snap(&format!(
            "{before}\n{find_ok}\n{grep_ok}\n{cat_alias}\n{after}\n"
        ));
        for _pass in 0..2 {
            env.compare(&work, "grep -n hello f", "rush", "C");
            env.compare(&work, "cat f", "zsh", "C");
            env.compare(&work, "find . -name 'a -prune b -delete c'", "rush", "C");
        }

        // 1b. Mutated unknown grep (`-i -G`): must fall back to zsh with `function not known`
        //     and output `2` (case-insensitive) on both `--agent-prefix` and zsh shim.
        env.write_snap(&format!(
            "{before}\n{grep_mutated_i}\n{cat_alias}\n{after}\n"
        ));
        let trace = env.compare(&work, "grep -c hello mixed", "zsh", "C");
        assert!(
            trace.contains("function not known"),
            "{label}: expected `function not known` in trace, got {trace:?}"
        );
        env.compare(&work, "cat f", "zsh", "C");
    }

    // 2. Scan failure / ambiguous boundary forms: entire index must fall back conservatively
    //    to zsh on both `--agent-prefix` and zsh shim without omitting any later definition.
    let conservative_cases: &[(&str, &str, &str)] = &[
        (
            "dynamic-heredoc-delim",
            "f () {\n\tcat <<$EOF\nhi\n$EOF\n}",
            "",
        ),
        (
            "ambiguous-standalone-open-brace-arg",
            "f1 () {\n\techo {\n}",
            "f2 () {\n\ta=}\n}",
        ),
        (
            "ambiguous-repeat-short-brace",
            "f1 () {\n\trepeat 2 { echo hi; }\n}",
            "",
        ),
        (
            "ambiguous-case-short-brace",
            "f1 () {\n\tcase $1 { (a) echo hi ;; }\n}",
            "",
        ),
    ];

    for (label, before, after) in conservative_cases {
        env.write_snap(&format!("{before}\n{grep_ok}\n{cat_alias}\n{after}\n"));
        for _pass in 0..2 {
            let gt = env.compare(&work, "grep -n hello f", "zsh", "C");
            assert!(
                !gt.is_empty(),
                "{label}: expected trace for conservative fallback"
            );
            env.compare(&work, "cat f", "zsh", "C");
            env.compare(&work, "echo ok", "zsh", "C");
        }

        env.write_snap(&format!(
            "{before}\n{grep_mutated_i}\n{cat_alias}\n{after}\n"
        ));
        env.compare(&work, "grep -c hello mixed", "zsh", "C");
        env.compare(&work, "cat f", "zsh", "C");
    }

    // Subshell-body function (`f ()\n(...)`) has no `{ ... }` so both our scanner and
    // `guard::defined` treat its boundary conservatively: `alias -- cat='wc -l'` and `echo ok`
    // fall back to zsh matching zsh, while `grep` is preserved in `idx.names` and blocked by
    // `guard::defined` (`Definition::Unknown`) rather than bypassing the snapshot in rush.
    env.write_snap(&format!("f ()\n(\n\techo hi\n)\n{grep_ok}\n{cat_alias}\n"));
    env.compare(&work, "cat f", "zsh", "C");
    env.compare(&work, "echo ok", "zsh", "C");
    for (bin, flag) in [
        (Path::new(RUSH), "--agent-prefix"),
        (env.zsh_shim.as_path(), "-c"),
    ] {
        let got = env.run_one(bin, flag, &work, "grep -n hello f", "C", &env.daemon);
        assert_eq!(
            route_of(&got.trace),
            "blocked",
            "subshell-body-func: expected conservative guard block on {}, trace={:?}",
            bin.display(),
            got.trace
        );
        assert_eq!(got.res.code, Some(126));
    }
}

#[test]
fn diagnostics_report_not_known_for_mutated_or_custom_grep_while_runtime_falls_back() {
    let env = Env::new("diag-mutated-grep");
    let work = env.home.join("work");
    let claude_snaps = env.home.join(".claude").join("shell-snapshots");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&claude_snaps).unwrap();
    fs::write(work.join("mixed"), "hello\nHELLO\n").unwrap();

    let h1 = env.home.join("helper1");
    let h2 = env.home.join("helper2");
    make_exec(&h1, fake_case_aware_grep_helper());
    make_exec(&h2, fake_case_aware_grep_helper());
    let h1s = h1.to_str().unwrap();
    let h2s = h2.to_str().unwrap();

    let base_358 = instantiate(GREP_358, &env.home, h1s, h2s);

    // 1. Extra option `-i` before `-G`
    let extra_opt = base_358.replace(" -G ", " -i -G ");
    assert_ne!(extra_opt, base_358);

    // 2. Swapped executable paths (`if [[ -x h1 ]]` tests h1 but invokes h2, and vice versa)
    let swapped_paths = base_358
        .replacen(
            &format!("if [[ -x {h1s} ]]"),
            &format!("if [[ -x {h2s} ]]"),
            1,
        )
        .replacen(
            &format!("elif [[ -x {h2s} ]]"),
            &format!("elif [[ -x {h1s} ]]"),
            1,
        );
    assert_ne!(swapped_paths, base_358);

    // 3. Minimal custom `function grep` with no `-x` branches at all
    let custom_fn = "function grep {\n  /usr/bin/grep -i \"$@\"\n}".to_string();

    // 4. Duplicate `function grep` definition (must be diagnostic only, never eligible)
    let duplicate_fn = format!("{base_358}\n{base_358}");

    // 5. Strict candidate: unique `function grep` passing strict verification with a
    //    comment line added (unknown hash, but eligible to be registered after parity checks).
    let strict_candidate = base_358.replacen(
        "function grep {\n",
        "function grep {\n  # future-version-comment\n",
        1,
    );
    assert_ne!(strict_candidate, base_358);

    let settings = env.home.join(".claude").join("settings.json");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/check-claude-snapshot.sh");

    for (idx, (label, body, is_strict_candidate)) in [
        ("extra-option", &extra_opt, false),
        ("swapped-paths", &swapped_paths, false),
        ("custom-body", &custom_fn, false),
        ("duplicate-grep", &duplicate_fn, false),
        ("strict-candidate", &strict_candidate, true),
    ]
    .into_iter()
    .enumerate()
    {
        env.write_snap(body);

        // Place as latest snapshot under `$HOME/.claude/shell-snapshots/` for `rush agent status`.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let status_snap = claude_snaps.join(format!("snapshot-zsh-diag-{idx}.sh"));
        fs::write(&status_snap, format!("{body}\n")).unwrap();

        // `rush agent status` must show a hex hash + `not known` and clearly distinguish
        // strict candidates from diagnostic-only hashes.
        let status_out = common::isolated(&mut common::command(RUSH))
            .args(["agent", "status", "--settings"])
            .arg(&settings)
            .env("HOME", &env.home)
            .env("TMPDIR", &env.tmp)
            .env("RUSH_DAEMON_DIR", &env.daemon)
            .output()
            .unwrap();
        let status_s = String::from_utf8_lossy(&status_out.stdout);
        assert!(status_out.status.success(), "{label}: status={status_s:?}");
        assert!(
            status_s.contains("not known")
                && !status_s.contains("no recognized function grep")
                && status_s.contains("0x"),
            "{label}: expected hex hash + `not known` in agent status, got {status_s:?}"
        );
        if is_strict_candidate {
            assert!(
                status_s.contains("strict candidate") && !status_s.contains("diagnostic only"),
                "{label}: expected strict candidate label in agent status, got {status_s:?}"
            );
        } else {
            assert!(
                status_s.contains("diagnostic only") && !status_s.contains("strict candidate"),
                "{label}: expected diagnostic only label in agent status, got {status_s:?}"
            );
        }

        // `rush --agent-grep-hash` must exit 0 with `<hex> function not known` and explicit kind.
        let hash_out = common::isolated(&mut common::command(RUSH))
            .args(["--agent-grep-hash", status_snap.to_str().unwrap()])
            .env("HOME", &env.home)
            .env("TMPDIR", &env.tmp)
            .env("RUSH_DAEMON_DIR", &env.daemon)
            .output()
            .unwrap();
        let hash_s = String::from_utf8_lossy(&hash_out.stdout);
        assert_eq!(
            hash_out.status.code(),
            Some(0),
            "{label}: expected exit 0 from --agent-grep-hash, got stdout={hash_s:?}"
        );
        assert!(
            hash_s.starts_with("0x")
                && hash_s.contains("function not known")
                && !hash_s.contains("known ("),
            "{label}: unexpected --agent-grep-hash output: {hash_s:?}"
        );
        if is_strict_candidate {
            assert!(
                hash_s.contains("strict candidate") && !hash_s.contains("diagnostic only"),
                "{label}: expected strict candidate label in --agent-grep-hash, got {hash_s:?}"
            );
        } else {
            assert!(
                hash_s.contains("diagnostic only")
                    && hash_s.contains("not eligible for KNOWN_GREP_VERSIONS")
                    && !hash_s.contains("strict candidate"),
                "{label}: expected diagnostic only label in --agent-grep-hash, got {hash_s:?}"
            );
        }

        // `scripts/check-claude-snapshot.sh` must exit 1 and give accurate registration hints
        // referencing KNOWN_GREP_VERSIONS (never the obsolete GREP_FUNCTION_HASH).
        let chk_out = common::command(&script)
            .arg(&status_snap)
            .env("RUSH", RUSH)
            .env("HOME", &env.home)
            .env("TMPDIR", &env.tmp)
            .env("RUSH_DAEMON_DIR", &env.daemon)
            .output()
            .unwrap();
        let chk_s = String::from_utf8_lossy(&chk_out.stdout);
        assert_eq!(chk_out.status.code(), Some(1), "{label}: chk={chk_s:?}");
        assert!(
            chk_s.contains("function not known")
                && !chk_s.contains("missing or unrecognized")
                && chk_s.contains("KNOWN_GREP_VERSIONS")
                && !chk_s.contains("GREP_FUNCTION_HASH"),
            "{label}: unexpected check-claude-snapshot.sh output: {chk_s:?}"
        );
        if is_strict_candidate {
            let chk_norm = chk_s.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                chk_norm.contains("strict candidate")
                    && chk_norm.contains("claude_grep_function_v")
                    && chk_norm.contains("RUSH_AGENT_TRACE")
                    && chk_norm.contains("en_US.UTF-8")
                    && chk_norm
                        .contains("cargo test --locked --test snapshot_<version> -- --nocapture")
                    && chk_norm.contains("legacy 2.1.346 fixture")
                    && chk_norm.contains("does NOT test the new candidate fixture")
                    && !chk_norm.contains("CANNOT be added directly"),
                "{label}: expected strict candidate registration steps, got {chk_s:?}"
            );
        } else {
            assert!(
                chk_s.contains("diagnostic only")
                    && chk_s.contains("CANNOT be added directly")
                    && chk_s.contains("grep_function_hash")
                    && !chk_s.contains("Save the new"),
                "{label}: expected diagnostic-only non-registration warning, got {chk_s:?}"
            );
        }

        // Runtime execution must still fall back to zsh on both `--agent-prefix` and zsh shim.
        let trace = env.compare(&work, "grep -c hello mixed", "zsh", "C");
        assert!(
            trace.contains("function not known"),
            "{label}: expected runtime fallback `function not known`, got trace={trace:?}"
        );
    }
}
