//! Issue 008 tests: `rush agent on/off/status`, `scripts/check-claude-snapshot.sh`,
//! and read-only shadow comparison (`RUSH_AGENT_COMPARE=1`).

mod common;

use common::{run_in, RUSH};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

struct TempHome {
    dir: PathBuf,
}

impl TempHome {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("rush-rollout008-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn settings(&self) -> PathBuf {
        self.dir.join(".claude").join("settings.json")
    }

    fn backup(&self) -> PathBuf {
        self.dir.join(".claude").join(".rush-agent-prev.json")
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn rush_with_home(home: &Path, args: &[&str]) -> common::Out {
    run_in(home, RUSH, args, None, &[])
}

fn make_executable(path: &Path, body: &str) {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn instantiated_snapshot(home: &Path) -> String {
    let tmpl = std::fs::read_to_string(repo_root().join("tests/fixtures/claude_grep_function.txt"))
        .unwrap();
    let home_s = home.to_str().unwrap();
    let cut = home_s.rfind('/').unwrap();
    let fn_text = tmpl
        .replace("@CLAUDE1@", "/nonexistent/claude")
        .replace("@CLAUDE2@", "/nonexistent/claude2")
        .replace("@HOME@", home_s)
        .replace("@BASE@", &home_s[cut..])
        .replace("@PARENT@", &home_s[..cut]);
    format!(
        "# Snapshot file\nunalias -a 2>/dev/null || true\n{fn_text}\nexport PATH='/usr/bin:/bin'\n"
    )
}

#[test]
fn agent_on_dry_run_leaves_settings_untouched() {
    let th = TempHome::new("dry-run");
    // Case 1: settings.json does not exist yet
    let out = rush_with_home(&th.dir, &["agent", "on"]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(out.stdout.contains("dry-run"), "stdout: {}", out.stdout);
    assert!(
        out.stdout.contains("--agent-prefix"),
        "stdout: {}",
        out.stdout
    );
    assert!(
        !th.settings().exists(),
        "dry-run must not create settings.json"
    );
    assert!(!th.backup().exists(), "dry-run must not create backup");

    // Case 2: settings.json already exists with custom content
    std::fs::create_dir_all(th.settings().parent().unwrap()).unwrap();
    let orig = "{\n  \"theme\": \"dark\",\n  \"env\": {\n    \"FOO\": \"bar\"\n  }\n}\n";
    std::fs::write(th.settings(), orig).unwrap();

    let out = rush_with_home(&th.dir, &["agent", "on"]);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(out.stdout.contains("<absent>"), "stdout: {}", out.stdout);
    assert_eq!(std::fs::read_to_string(th.settings()).unwrap(), orig);
    assert!(!th.backup().exists());
}

#[test]
fn agent_on_apply_and_off_restore_when_key_absent() {
    let th = TempHome::new("restore-absent");
    std::fs::create_dir_all(th.settings().parent().unwrap()).unwrap();
    std::fs::write(
        th.settings(),
        "{\n  \"theme\": \"dark\",\n  \"env\": {\n    \"KEEP\": \"1\"\n  }\n}\n",
    )
    .unwrap();

    let on = rush_with_home(&th.dir, &["agent", "on", "--apply"]);
    assert_eq!(on.code, 0, "stderr: {}", on.stderr);
    assert!(th.backup().exists(), "backup file must be created");

    let after_on = std::fs::read_to_string(th.settings()).unwrap();
    assert!(
        after_on.contains("\"CLAUDE_CODE_SHELL_PREFIX\""),
        "{after_on}"
    );
    assert!(after_on.contains("--agent-prefix"), "{after_on}");
    assert!(after_on.contains("\"KEEP\": \"1\""), "{after_on}");

    // Dry-run off must leave files intact
    let off_dry = rush_with_home(&th.dir, &["agent", "off"]);
    assert_eq!(off_dry.code, 0, "stderr: {}", off_dry.stderr);
    assert!(off_dry.stdout.contains("dry-run"), "{}", off_dry.stdout);
    assert_eq!(std::fs::read_to_string(th.settings()).unwrap(), after_on);
    assert!(th.backup().exists());

    // Apply off restores exact prior state (key absent, KEEP intact, backup removed)
    let off = rush_with_home(&th.dir, &["agent", "off", "--apply"]);
    assert_eq!(off.code, 0, "stderr: {}", off.stderr);
    assert!(
        !th.backup().exists(),
        "backup file must be removed on off --apply"
    );

    let after_off = std::fs::read_to_string(th.settings()).unwrap();
    assert!(
        !after_off.contains("CLAUDE_CODE_SHELL_PREFIX"),
        "{after_off}"
    );
    assert!(after_off.contains("\"KEEP\": \"1\""), "{after_off}");
    assert!(after_off.contains("\"theme\": \"dark\""), "{after_off}");
}

#[test]
fn agent_on_apply_and_off_restore_previous_custom_value() {
    let th = TempHome::new("restore-custom");
    let custom_settings = th.dir.join("custom").join("settings.json");
    std::fs::create_dir_all(custom_settings.parent().unwrap()).unwrap();
    std::fs::write(
        &custom_settings,
        "{\n  \"env\": {\n    \"CLAUDE_CODE_SHELL_PREFIX\": \"/custom/wrapper --flag\",\n    \"OTHER\": \"v\"\n  }\n}\n",
    )
    .unwrap();

    let s_arg = custom_settings.to_str().unwrap();
    let on1 = rush_with_home(&th.dir, &["agent", "on", "--apply", "--settings", s_arg]);
    assert_eq!(on1.code, 0, "stderr: {}", on1.stderr);
    assert!(
        on1.stdout.contains("/custom/wrapper --flag"),
        "{}",
        on1.stdout
    );

    // Re-applying `on --apply` must not clobber the original custom backup.
    let on2 = rush_with_home(&th.dir, &["agent", "on", "--apply", "--settings", s_arg]);
    assert_eq!(on2.code, 0, "stderr: {}", on2.stderr);

    let st = rush_with_home(&th.dir, &["agent", "status", "--settings", s_arg]);
    assert_eq!(st.code, 0, "stderr: {}", st.stderr);
    assert!(st.stdout.contains("enabled:  yes"), "{}", st.stdout);

    let off = rush_with_home(&th.dir, &["agent", "off", "--apply", "--settings", s_arg]);
    assert_eq!(off.code, 0, "stderr: {}", off.stderr);

    let restored = std::fs::read_to_string(&custom_settings).unwrap();
    assert!(
        restored.contains("\"/custom/wrapper --flag\""),
        "prior custom prefix must be restored: {restored}"
    );
    assert!(restored.contains("\"OTHER\": \"v\""), "{restored}");
    assert!(
        !custom_settings
            .parent()
            .unwrap()
            .join(".rush-agent-prev.json")
            .exists(),
        "backup must be removed"
    );

    let st2 = rush_with_home(&th.dir, &["agent", "status", "--settings", s_arg]);
    assert_eq!(st2.code, 0);
    assert!(st2.stdout.contains("enabled:  no"), "{}", st2.stdout);
}

#[test]
fn check_claude_snapshot_script_known_and_not_known() {
    let th = TempHome::new("snap-script");
    let script = repo_root().join("scripts/check-claude-snapshot.sh");
    let fixture = repo_root().join("tests/fixtures/claude_grep_function.txt");

    // 1. Direct fixture path -> known (exit 0)
    let o1 = common::command(&script)
        .arg(&fixture)
        .env("RUSH", RUSH)
        .env("HOME", &th.dir)
        .output()
        .unwrap();
    let s1 = String::from_utf8_lossy(&o1.stdout);
    assert_eq!(
        o1.status.code(),
        Some(0),
        "stdout={s1} stderr={}",
        String::from_utf8_lossy(&o1.stderr)
    );
    assert!(s1.contains("known") && !s1.contains("not known"), "{s1}");

    // 2. Auto-locate latest snapshot in $HOME/.claude/shell-snapshots/ -> known (exit 0)
    let snap_dir = th.dir.join(".claude").join("shell-snapshots");
    std::fs::create_dir_all(&snap_dir).unwrap();
    let snap_file = snap_dir.join("snapshot-zsh-12345-test.sh");
    std::fs::write(&snap_file, instantiated_snapshot(&th.dir)).unwrap();

    let o2 = common::command(&script)
        .env("RUSH", RUSH)
        .env("HOME", &th.dir)
        .output()
        .unwrap();
    let s2 = String::from_utf8_lossy(&o2.stdout);
    assert_eq!(
        o2.status.code(),
        Some(0),
        "stdout={s2} stderr={}",
        String::from_utf8_lossy(&o2.stderr)
    );
    assert!(s2.contains("known") && !s2.contains("not known"), "{s2}");

    // 3. Modified fake snapshot -> not known (exit 1) + README upgrade instructions
    let fake_snap = th.dir.join("fake-snapshot.sh");
    let modified = instantiated_snapshot(&th.dir)
        .replace("--encoding=UTF-8", "--encoding=UTF-8 --new-claude-flag");
    std::fs::write(&fake_snap, modified).unwrap();

    let o3 = common::command(&script)
        .arg(&fake_snap)
        .env("RUSH", RUSH)
        .env("HOME", &th.dir)
        .output()
        .unwrap();
    let s3 = String::from_utf8_lossy(&o3.stdout);
    assert_eq!(o3.status.code(), Some(1), "stdout={s3}");
    assert!(s3.contains("not known"), "{s3}");
    assert!(s3.contains("README.md"), "missing README hint: {s3}");
    assert!(
        s3.contains("KNOWN_GREP_VERSIONS"),
        "missing KNOWN_GREP_VERSIONS hint: {s3}"
    );
    assert!(
        s3.contains("diagnostic only") && s3.contains("CANNOT be added directly"),
        "missing diagnostic-only warning: {s3}"
    );
    assert!(
        !s3.contains("GREP_FUNCTION_HASH"),
        "obsolete GREP_FUNCTION_HASH hint remains: {s3}"
    );
}

#[test]
fn shadow_compare_runs_readonly_once_in_zsh_and_never_reruns_writes() {
    if !Path::new("/bin/zsh").exists() {
        common::skipped("no /bin/zsh");
        return;
    }

    let th = TempHome::new("shadow-compare");
    let work = th.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("sample.txt"), "alpha\nbeta\ngamma\n").unwrap();

    let snap = th
        .dir
        .join(".claude/shell-snapshots/snapshot-zsh-1-test.sh");
    std::fs::create_dir_all(snap.parent().unwrap()).unwrap();
    std::fs::write(&snap, instantiated_snapshot(&th.dir)).unwrap();

    // Init a tiny git repo for read-only git vs mutating git checks
    let git_ok = common::command("git")
        .args(["init", "-q"])
        .current_dir(&work)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status()
        .is_ok_and(|s| s.success());
    if git_ok {
        let _ = common::command("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(&work)
            .status();
        let _ = common::command("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&work)
            .status();
        let _ = common::command("git")
            .args(["add", "sample.txt"])
            .current_dir(&work)
            .status();
        let _ = common::command("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(&work)
            .status();
    }

    // Spy wrapper named `zsh` (rush `zsh_path` honors $SHELL when basename is "zsh").
    let spy_log = th.dir.join("zsh-spy.log");
    let spy_zsh = th.dir.join("bin").join("zsh");
    make_executable(
        &spy_zsh,
        &format!(
            "#!/bin/sh\necho called >> '{}'\nexec /bin/zsh \"$@\"\n",
            spy_log.display()
        ),
    );

    let cwd_file = th.dir.join("cwd-out");
    let compare_log = th.dir.join("compare.log");
    let trace_file = th.dir.join("trace.log");

    let make_inv = |cmd: &str| {
        format!(
            "source {} 2>/dev/null || true && {{ \\builtin shopt -u extglob failglob || \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS; }} >/dev/null 2>&1 || true && eval '{}' < /dev/null && pwd -P >| {}",
            snap.display(),
            cmd.replace('\'', "'\"'\"'"),
            cwd_file.display()
        )
    };

    let run_prefix = |cmd: &str, shell_env: &Path| {
        let _ = std::fs::remove_file(&cwd_file);
        let inv = make_inv(cmd);
        let o = common::command(RUSH)
            .args(["--agent-prefix", &inv])
            .current_dir(&work)
            .env("HOME", &th.dir)
            .env("PWD", &work)
            .env("LC_ALL", "C")
            .env("SHELL", shell_env)
            .env("RUSH_AGENT_COMPARE", "1")
            .env("RUSH_AGENT_COMPARE_LOG", &compare_log)
            .env("RUSH_AGENT_TRACE", &trace_file)
            .env_remove("RUSH_EXTERNAL")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };

    // 1. Read-only commands MUST trigger shadow comparison in zsh and match cleanly.
    let (st, out, err) = run_prefix(
        "echo SECRET_ghp_abcdefghijklmnop12345 && cat sample.txt | wc -l",
        &spy_zsh,
    );
    assert_eq!(st, 0, "stderr: {err}");
    assert!(out.contains("SECRET_ghp_abcdefghijklmnop12345"), "{out}");
    assert!(out.contains("3"), "{out}");
    assert_eq!(
        std::fs::read_to_string(&spy_log).unwrap().lines().count(),
        1,
        "read-only command must invoke shadow zsh once"
    );

    if git_ok {
        let (st_g, _, err_g) = run_prefix("git status --short && git branch", &spy_zsh);
        assert_eq!(st_g, 0, "stderr: {err_g}");
        assert_eq!(
            std::fs::read_to_string(&spy_log).unwrap().lines().count(),
            2,
            "read-only git status/branch must invoke shadow zsh"
        );
    }

    // 2. Write / mutating / redirection / network commands MUST execute ONCE and NEVER invoke shadow zsh!
    let _ = std::fs::remove_file(&spy_log);
    let counter = work.join("counter.txt");
    let write_cmds = [
        "echo tick >> counter.txt",
        "touch touched.flag",
        "mkdir created_dir",
        "echo overwrite > overwrite.txt",
        "echo second >> counter.txt",
        "git branch should-not-rerun-branch",
    ];
    for cmd in &write_cmds {
        let (w_st, _, w_err) = run_prefix(cmd, &spy_zsh);
        assert_eq!(w_st, 0, "write cmd `{cmd}` failed: {w_err}");
    }

    assert!(
        !spy_log.exists(),
        "mutating commands must NEVER re-run in zsh! spy_log={:?}",
        std::fs::read_to_string(&spy_log)
    );
    let counter_text = std::fs::read_to_string(&counter).unwrap();
    assert_eq!(
        counter_text, "tick\nsecond\n",
        "counter.txt must reflect exact single execution, got: {counter_text:?}"
    );
    assert!(work.join("touched.flag").exists());
    assert!(work.join("created_dir").is_dir());
    assert_eq!(
        std::fs::read_to_string(work.join("overwrite.txt")).unwrap(),
        "overwrite\n"
    );

    // 3. Mismatch detection + redaction (no raw command text or secrets in logs)
    let mismatch_zsh = th.dir.join("bin2").join("zsh");
    make_executable(
        &mismatch_zsh,
        "#!/bin/sh\necho DIFFERENT_FROM_ZSH\nexit 0\n",
    );
    let _ = std::fs::remove_file(&compare_log);
    let _ = std::fs::remove_file(&trace_file);
    let (m_st, m_out, _) = run_prefix("echo ghp_MyTopSecretTokenValue999", &mismatch_zsh);
    assert_eq!(m_st, 0);
    // Caller must still receive rush's output, not the mismatching shadow output.
    assert_eq!(m_out, "ghp_MyTopSecretTokenValue999\n");

    let cmp_text = std::fs::read_to_string(&compare_log).unwrap();
    let tr_text = std::fs::read_to_string(&trace_file).unwrap();
    assert!(
        cmp_text.contains("compare_mismatch\tfields=stdout"),
        "{cmp_text}"
    );
    assert!(
        tr_text.contains("compare_mismatch\tfields=stdout"),
        "{tr_text}"
    );
    assert!(
        !cmp_text.contains("MyTopSecretTokenValue999")
            && !tr_text.contains("MyTopSecretTokenValue999"),
        "raw command/secret must never appear in compare/trace logs"
    );
}
