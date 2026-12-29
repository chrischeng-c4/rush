//! Integration tests for Rush #369: Claude Code 2.1.358 `grep` and `find`
//! snapshot functions, old-version regression, guard preservation, pipeline
//! non-rerun, `rush stats` unknown-function diagnostics, and real helper parity.

mod common;

use common::daemon::wait_for_reply;
use common::{Fixture, RUSH};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const ZSH: &str = "/bin/zsh";
const LOCALES: &[&str] = &["C", "en_US.UTF-8"];

const GREP_358: &str = include_str!("fixtures/claude_grep_function_v2.1.358.txt");
const GREP_346: &str = include_str!("fixtures/claude_grep_function_v2.1.346.txt");
const FIND_358: &str = include_str!("fixtures/claude_find_function_v2.1.358.txt");
const FIND_OLD: &str = include_str!("fixtures/claude_find_function.txt");

const PRUNE_DELETE_ERR: &str =
    "find: -prune does nothing with -delete, because -delete visits each folder's contents first. Nothing was deleted. Use -exec rm {} + in place of -delete.\n";

fn instantiate(tmpl: &str, home: &Path, claude1: &str, claude2: &str) -> String {
    let home_s = home.to_str().unwrap();
    let (parent, leaf) = home_s.rsplit_once('/').unwrap();
    tmpl.replace("@HOME@", home_s)
        .replace("@PARENT@", parent)
        .replace("@BASE@", &format!("/{leaf}"))
        .replace("@CLAUDE1@", claude1)
        .replace("@CLAUDE2@", claude2)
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

fn fake_multicall_script(counter_file: Option<&Path>) -> String {
    let count_line = match counter_file {
        Some(p) => format!("printf '1\\n' >> {}\n", quote(p.to_str().unwrap())),
        None => String::new(),
    };
    format!(
        r#"#!/bin/sh
{count_line}case "$1" in
  -S)
    [ "$2 $3 $4" = "dfs -regextype findutils-default" ] || exit 91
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
    [ "$2 $3 $4 $5" = "--ignore-files --hidden -I --encoding=UTF-8" ] || exit 92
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
printf '1\n' >> {}
for a in "$@"; do
  printf '%s\n' "$a"
done
exit 0
"#,
        quote(counter_file.to_str().unwrap())
    )
}

fn route_of(trace: &str) -> &str {
    trace
        .lines()
        .next()
        .and_then(|l| l.split('\t').next())
        .unwrap_or("")
}

struct Env {
    fx: Fixture,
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
        let snap_dir = d.join("shell-snapshots");
        let trash = d.join("trash");
        let daemon = d.join("disabled-daemon");
        let shims = d.join("shims");
        for p in [&snap_dir, &trash, &shims] {
            fs::create_dir_all(p).unwrap();
        }
        let zsh_shim = shims.join("zsh");
        symlink(RUSH, &zsh_shim).unwrap();
        Self {
            snap: snap_dir.join("snapshot-zsh-358.sh"),
            trash,
            daemon,
            cwd_file: d.join("cwd"),
            trace_file: d.join("trace"),
            zsh_shim,
            fx,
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
    ) -> (Option<i32>, Vec<u8>, Vec<u8>, Option<Vec<u8>>, String) {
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
            .env("HOME", &self.fx.dir)
            .env("ZDOTDIR", &self.fx.dir)
            .env("TMPDIR", &self.fx.dir)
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
        (
            out.status.code(),
            out.stdout,
            out.stderr,
            fs::read(&self.cwd_file).ok(),
            trace,
        )
    }

    fn compare(&self, cwd: &Path, cmd: &str, expected_route: &str, locale: &str) -> String {
        let (zc, zo, ze, zcwd, _) =
            self.run_one(Path::new(ZSH), "-c", cwd, cmd, locale, &self.daemon);
        let mut last_trace = String::new();
        for (bin, flag) in [
            (Path::new(RUSH), "--agent-prefix"),
            (self.zsh_shim.as_path(), "-c"),
        ] {
            let (rc, ro, re, rcwd, trace) = self.run_one(bin, flag, cwd, cmd, locale, &self.daemon);
            assert_eq!(
                (rc, ro, re, rcwd),
                (zc, zo.clone(), ze.clone(), zcwd.clone()),
                "mismatch [{locale}] bin={} cmd={cmd:?} trace={trace:?}",
                bin.display()
            );
            assert_eq!(
                route_of(&trace),
                expected_route,
                "route mismatch [{locale}] bin={} cmd={cmd:?} trace={trace:?}",
                bin.display()
            );
            last_trace = trace;
        }
        last_trace
    }
}

#[test]
fn grep_hash_and_check_script_recognize_2_1_358_and_older() {
    let env = Env::new("hash-358");
    let helper = env.fx.dir.join("helper");
    make_exec(&helper, &fake_multicall_script(None));
    let body = instantiate(
        GREP_358,
        &env.fx.dir,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&body);

    let out = common::isolated(&mut common::command(RUSH))
        .args(["--agent-grep-hash", env.snap.to_str().unwrap()])
        .env("HOME", &env.fx.dir)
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
            .env("HOME", &env.fx.dir)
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
    let bad = env.fx.dir.join("mutated.sh");
    fs::write(&bad, body.replace("-*-decompress", "-*-otherflag")).unwrap();
    let o = common::command(&script)
        .arg(&bad)
        .env("RUSH", RUSH)
        .env("HOME", &env.fx.dir)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stdout).contains("not known"));
}

#[test]
fn grep_2_1_358_option_filename_collision_parity_and_old_regression() {
    let env = Env::new("grep-opt-guard");
    let work = env.fx.dir.join("work");
    let clean = work.join("clean");
    let dirty = work.join("dirty");
    fs::create_dir_all(work.join("-foo")).unwrap();
    fs::create_dir_all(&clean).unwrap();
    fs::create_dir_all(&dirty).unwrap();

    for name in ["-n", "-r", "--include=x"] {
        fs::write(work.join(name), "x\n").unwrap();
    }
    symlink("/nonexistent-target-369", work.join("-b")).unwrap();
    fs::write(work.join("sample.txt"), "hello\nworld\n").unwrap();
    fs::write(clean.join("sample.txt"), "hello\nworld\n").unwrap();
    fs::write(dirty.join("-n"), "").unwrap();
    fs::write(dirty.join("sample.txt"), "hello\nworld\n").unwrap();

    let count_file = env.fx.dir.join("cat-count");
    let helper = env.fx.dir.join("helper");
    make_exec(&helper, &fake_multicall_script(None));
    let body358 = instantiate(
        GREP_358,
        &env.fx.dir,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&body358);

    // Run twice to exercise both cold index build and warm index cache hit.
    for _pass in 0..2 {
        for locale in LOCALES {
            env.compare(&work, "grep -n hello sample.txt", "rush", locale);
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

    // Fused pipeline path: collision error must not re-run upstream producer.
    let _ = fs::remove_file(&count_file);
    let fake_cat = env.fx.dir.join("mycat.sh");
    make_exec(
        &fake_cat,
        &format!(
            "#!/bin/sh\nprintf '1\\n' >> {}\nexec /bin/cat \"$@\"\n",
            quote(count_file.to_str().unwrap())
        ),
    );
    let pipe_cmd = format!(
        "{} sample.txt | grep -n hello",
        quote(fake_cat.to_str().unwrap())
    );
    env.compare(&work, &pipe_cmd, "rush", "C");
    // 1 run by zsh reference + 1 run by --agent-prefix + 1 run by zsh shim = 3 total
    let runs = fs::read_to_string(&count_file).unwrap().lines().count();
    assert_eq!(runs, 3, "producer must run once per invocation, got {runs}");

    // Plain pipe with built-in cat (exercises fusion.rs plan_group bypass)
    env.compare(&work, "cat sample.txt | grep -n hello", "rush", "C");

    // Old v2.1.346 snapshot in the exact same directory containing `-n` must NOT reject.
    let body346 = instantiate(
        GREP_346,
        &env.fx.dir,
        "/nonexistent/claude",
        helper.to_str().unwrap(),
    );
    env.write_snap(&body346);
    for locale in LOCALES {
        let (rc, ro, re, _, trace) = env.run_one(
            Path::new(RUSH),
            "--agent-prefix",
            &work,
            "grep -n hello sample.txt",
            locale,
            &env.daemon,
        );
        assert_eq!(route_of(&trace), "rush", "v2.1.346 trace={trace:?}");
        assert_eq!(rc, Some(0));
        assert_eq!(ro, b"1:hello\n");
        assert!(
            re.is_empty(),
            "unexpected stderr: {:?}",
            String::from_utf8_lossy(&re)
        );
    }
}

#[test]
fn find_2_1_358_prune_delete_guard_exclusions_and_old_regression() {
    let env = Env::new("find-358");
    let home = &env.fx.dir;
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

    let count_file = home.join("bfs-count");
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
    let (bc, _, be, _, btrace) = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        home,
        "find data -prune -delete",
        "C",
        &env.daemon,
    );
    assert_ne!(bc, Some(0));
    assert!(
        btrace.starts_with("blocked\t"),
        "expected guard block, got {btrace:?}"
    );
    assert!(
        !count_file.exists(),
        "helper must not run on blocked find -delete"
    );
    assert!(home.join("data/one file.json").exists());
    assert!(String::from_utf8_lossy(&be).contains("-delete"));

    // 2. Read-only pattern containing " -prune " and " -delete " passes guard and is rejected by 2.1.358 find.
    for _pass in 0..2 {
        let _ = fs::remove_file(&count_file);
        for locale in LOCALES {
            let (rc, ro, re, _, trace) = env.run_one(
                Path::new(RUSH),
                "--agent-prefix",
                home,
                "find data -name 'a -prune b -delete c'",
                locale,
                &env.daemon,
            );
            assert_eq!(route_of(&trace), "rush", "trace={trace:?}");
            assert_eq!(rc, Some(2));
            assert!(ro.is_empty());
            assert_eq!(String::from_utf8_lossy(&re), PRUNE_DELETE_ERR);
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
        let (rc, _, re, _, trace) = env.run_one(
            Path::new(RUSH),
            "--agent-prefix",
            home,
            "find data -name 'a -prune b -delete c'",
            locale,
            &env.daemon,
        );
        assert_eq!(route_of(&trace), "rush", "trace={trace:?}");
        assert_eq!(rc, Some(0));
        assert!(!String::from_utf8_lossy(&re).contains("does nothing with -delete"));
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
    let _ = fs::remove_file(&count_file);
    env.compare(home, "find data -name 'a -prune b -delete c'", "rush", "C");
    assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 3);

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
    let home = &env.fx.dir;
    let work = home.join("work");
    for sub in ["data", "src/deep"] {
        fs::create_dir_all(work.join(sub)).unwrap();
    }
    fs::write(work.join("data/one file.json"), "{\"name\":\"alpha\"}\n").unwrap();
    fs::write(work.join("data/中文.json"), "{\"name\":\"amy\"}\n").unwrap();
    fs::write(work.join("data/beta.json"), "{\"name\":\"beta\"}\n").unwrap();
    fs::write(work.join("src/a.rs"), "TODO one\nalpha\n").unwrap();
    fs::write(work.join("src/deep/b.rs"), "TODO two\nalpha\n").unwrap();

    let count_file = home.join("helper-count");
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
        let _ = fs::remove_file(&count_file);
        env.compare(
            &work,
            "find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a' | sort",
            "rush",
            locale,
        );
        // zsh calls helper twice (find + grep); rush --agent-prefix and zsh-shim call it once each (find only).
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 4);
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

fn run_stats(dir: &Path, extra: &[&str]) -> String {
    let mut args = vec!["stats", "--dir", dir.to_str().unwrap()];
    args.extend_from_slice(extra);
    let out = common::command(RUSH).args(&args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn stats_reports_unknown_snapshot_functions_and_clears_when_known() {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let short_root = PathBuf::from(format!("/tmp/r369s-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&short_root);
    let d_unknown = short_root.join("du");
    let s_unknown = short_root.join("su");
    let d_known = short_root.join("dk");
    let s_known = short_root.join("sk");

    let env = Env::new("stats-358");
    let home = &env.fx.dir;
    fs::create_dir_all(home.join("work")).unwrap();
    fs::write(home.join("work/f.txt"), "hello\n").unwrap();
    let helper = home.join("helper");
    make_exec(&helper, &fake_multicall_script(None));

    // 1. Unknown grep & find -> rush stats shows `function not known`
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
    let (_, _, _, _, t1) = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "grep -c hello f.txt",
        "C",
        &d_unknown,
    );
    let (_, _, _, _, t2) = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "find . -name f.txt",
        "C",
        &d_unknown,
    );
    assert_eq!(route_of(&t1), "zsh");
    assert_eq!(route_of(&t2), "zsh");

    let mut human = String::new();
    let mut json = String::new();
    for _ in 0..40 {
        human = run_stats(&d_unknown, &[]);
        json = run_stats(&d_unknown, &["--json"]);
        if human.contains("`grep'") && human.contains("`find'") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        human.contains("top fallbacks:") && human.contains("function not known"),
        "stats human missing unknown function: {human}"
    );
    assert!(
        json.contains("`grep' is an alias or a function of the snapshot: function not known"),
        "stats json missing grep reason: {json}"
    );
    assert!(
        json.contains("`find' is an alias or a function of the snapshot: function not known"),
        "stats json missing find reason: {json}"
    );

    // 2. Known 2.1.358 grep & find -> no `function not known`, even for unsupported find predicate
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
    let (_, _, _, _, tk1) = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "grep -c hello f.txt",
        "C",
        &d_known,
    );
    let (_, _, _, _, tk2) = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "find . -name f.txt",
        "C",
        &d_known,
    );
    let (_, _, _, _, tk3) = env.run_one(
        Path::new(RUSH),
        "--agent-prefix",
        &home.join("work"),
        "find . -mtime -1",
        "C",
        &d_known,
    );
    assert_eq!(route_of(&tk1), "rush");
    assert_eq!(route_of(&tk2), "rush");
    assert_eq!(route_of(&tk3), "zsh");

    let mut known_json = String::new();
    for _ in 0..40 {
        known_json = run_stats(&d_known, &["--json"]);
        if known_json.contains("\"fallback_zsh_calls\":1") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        !known_json.contains("function not known"),
        "known 2.1.358 must not record `function not known`: {known_json}"
    );
    let _ = fs::remove_dir_all(&short_root);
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
    let home = env.fx.dir.join("home");
    let tmp = env.fx.dir.join("tmp");
    fs::create_dir_all(home.join("shell-snapshots")).unwrap();
    fs::create_dir_all(&tmp).unwrap();
    let real_snap = home.join("shell-snapshots/snapshot-zsh-358.sh");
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
    let grep_body = instantiate(GREP_358, &home, "/nonexistent/claude", claude_s);
    let find_body = instantiate(FIND_358, &home, "/nonexistent/claude", claude_s);
    fs::write(
        &real_snap,
        format!(
            "# Snapshot fixture\nunalias -a 2>/dev/null || true\n{find_body}\n{grep_body}\nexport PATH='/usr/bin:/bin'\n"
        ),
    )
    .unwrap();
    let env = Env {
        snap: real_snap,
        ..env
    };
    let compare_real = |cwd: &Path, cmd: &str, expected_route: &str, locale: &str| -> String {
        let run = |bin: &Path, flag: &str| {
            let _ = fs::remove_file(&env.cwd_file);
            let _ = fs::remove_file(&env.trace_file);
            let inv = format!(
                "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
                 NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
                 eval {} < /dev/null && pwd -P >| {}",
                quote(env.snap.to_str().unwrap()),
                quote(cmd),
                quote(env.cwd_file.to_str().unwrap())
            );
            let out = common::isolated(&mut common::command(bin))
                .args([flag, &inv])
                .current_dir(cwd)
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &home)
                .env("ZDOTDIR", &home)
                .env("TMPDIR", &tmp)
                .env("PWD", cwd)
                .env("LC_ALL", locale)
                .env("LANG", locale)
                .env("RUSH_TRASH_DIR", &env.trash)
                .env("RUSH_DAEMON_DIR", &env.daemon)
                .env("RUSH_AGENT_TRACE", &env.trace_file)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let trace = fs::read_to_string(&env.trace_file).unwrap_or_default();
            (
                out.status.code(),
                out.stdout,
                out.stderr,
                fs::read(&env.cwd_file).ok(),
                trace,
            )
        };
        let (zc, zo, ze, zcwd, _) = run(Path::new(ZSH), "-c");
        let mut last_trace = String::new();
        for (bin, flag) in [
            (Path::new(RUSH), "--agent-prefix"),
            (env.zsh_shim.as_path(), "-c"),
        ] {
            let (rc, ro, re, rcwd, trace) = run(bin, flag);
            assert_eq!(
                (rc, ro, re, rcwd),
                (zc, zo.clone(), ze.clone(), zcwd.clone()),
                "mismatch [{locale}] bin={} cmd={cmd:?} trace={trace:?}",
                bin.display()
            );
            assert_eq!(
                route_of(&trace),
                expected_route,
                "route mismatch [{locale}] bin={} cmd={cmd:?} trace={trace:?}",
                bin.display()
            );
            last_trace = trace;
        }
        last_trace
    };

    let work = home.join("work");
    for locale in LOCALES {
        compare_real(&work, "grep -c hello f.txt", "rush", locale);
        compare_real(&work, "grep '^alpha$' src/a.rs", "rush", locale);
        compare_real(
            &work,
            "grep -n alpha src/a.rs src/deep/b.rs",
            "rush",
            locale,
        );
        compare_real(&work, "grep -rn TODO src", "rush", locale);
        compare_real(&work, "grep '^$' f.txt", "zsh", locale);
        compare_real(
            &home.join("collision"),
            "grep -n hello f.txt",
            "rush",
            locale,
        );
        compare_real(&work, "find . -name 'a -prune b -delete c'", "rush", locale);
        compare_real(&home, "find . -maxdepth 3 -type f", "rush", locale);
        let gt = compare_real(&home, "grep -r needle .", "rush", locale);
        assert!(
            gt.contains("grep\tzsh: the home directory or a directory above it"),
            "expected home-dir delegation trace, got: {gt:?}"
        );
        compare_real(
            &work,
            "find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a' | sort",
            "rush",
            locale,
        );
    }
}
