#![allow(dead_code)]

pub mod daemon;
pub mod fork;
pub mod guard;
pub mod mock;
pub mod settings;
pub mod stuck;
pub mod zsh;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Cargo sets this for tests, not for the examples, which only need `command`.
pub const RUSH: &str = match option_env!("CARGO_BIN_EXE_rush") {
    Some(path) => path,
    None => "",
};

/// Variables of rush that a test run can inherit from a rush session.
pub const RUSH_VARS: &[&str] = &[
    "RUSH_AGENT_COMPARE",
    "RUSH_AGENT_COMPARE_LOG",
    "RUSH_AGENT_ERRORS",
    "RUSH_AGENT_TRACE",
    "RUSH_DAEMON_DIR",
    "RUSH_EXTERNAL",
    "RUSH_FUSE_TRACE",
    "RUSH_GATE_HELD",
    "RUSH_GCLOUD_API_BASE",
    "RUSH_GH_API_BASE",
    "RUSH_GLAB_API_BASE",
    "RUSH_GUARD_TRASH",
    "RUSH_GWS_API_BASE",
    "RUSH_HISTFILE",
    "RUSH_LOGIN_SHELL",
    "RUSH_NO_RC",
    "RUSH_SHIM_BYPASS",
    "RUSH_SHIM_DIR",
    "RUSH_SKIP_ENV_BOOT",
    "RUSH_TEST_LOCK_PAUSE",
    "RUSH_TEST_NATIVE_STUB_DIR",
    "RUSH_TEST_RPC_TIMEOUT_MS",
    "RUSH_TEST_STANDARD_DIR",
    "RUSH_TOOL_STRICT",
    "RUSH_TRASH_DIR",
    "RUSH_WORKTREE_APFS",
    "RUSH_WORKTREE_APFS_TRACE",
];

/// The only way a test starts a process: it inherits no variable of rush, whatever the
/// session that runs the tests has set, and cannot start the installed Chrome. A test sets
/// the values it needs.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    for name in RUSH_VARS {
        cmd.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        let name_str = name.to_string_lossy();
        if ["RUSH_", "HANGAR_", "RUSTERM_"]
            .iter()
            .any(|p| name_str.starts_with(p))
        {
            cmd.env_remove(name);
        }
    }
    // `lighthouse` opens a window of the installed Chrome, unless a test names another one.
    cmd.env("CHROME_PATH", "/usr/bin/false");
    // A shim of the session that runs the tests must not take part in them.
    let path = std::env::var("PATH").unwrap_or_default();
    let shell = std::env::var("SHELL").unwrap_or_default();
    // A request without a snapshot has the rules of `SHELL`, and a CI runner has bash there.
    // The tests compare with zsh unless they set it themselves.
    cmd.env("SHELL", "/bin/zsh");
    let shim_dir = std::env::var("RUSH_SHIM_DIR").ok();
    let mut dirs = shim_dirs(&path, shim_dir.as_deref());
    if let Some(parent) = Path::new(&shell).parent() {
        if parent.join("rush-agent").exists() {
            dirs.push(parent.to_path_buf());
        }
    }
    if !dirs.is_empty() {
        cmd.env("PATH", without(&path, &dirs));
    }
    cmd
}

/// The programs that a guard case can name.
pub const DANGEROUS: &[&str] = &[
    "rm",
    "rmdir",
    "unlink",
    "sudo",
    "doas",
    "dd",
    "diskutil",
    "mkfs.ext4",
    "git",
    "gh",
    "glab",
];

/// Stand-ins for dangerous programs, to put first in `PATH`. Each one only writes its
/// name and arguments to a log, so a command that the guard lets through does nothing.
pub struct StandIns {
    bin: PathBuf,
}

impl StandIns {
    pub fn dir(&self) -> &Path {
        &self.bin
    }

    pub fn install(bin: &Path, programs: &[&str]) -> StandIns {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(bin).unwrap();
        for name in programs {
            let p = bin.join(name);
            std::fs::write(
                &p,
                "#!/bin/sh\necho \"RAN ${0##*/} $*\" >> \"${0%/*}/ran.log\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        StandIns {
            bin: bin.to_path_buf(),
        }
    }

    /// A `PATH` value with the stand-ins before the system programs.
    pub fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.bin.display())
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.bin.join("ran.log")).unwrap_or_default()
    }

    pub fn assert_not_run(&self) {
        assert_eq!(self.log(), "", "a stand-in ran");
    }
}

/// Where a test runs commands that the guard must deny: a Git workspace, a file outside
/// it as the target, and stand-ins for the dangerous programs.
pub struct Sandbox {
    pub home: PathBuf,
    pub work: PathBuf,
    pub victim: String,
    pub stand_ins: StandIns,
}

impl Sandbox {
    /// `dir` is a temporary directory of the test.
    pub fn new(dir: &Path) -> Sandbox {
        let root = dir.join("sandbox");
        let work = root.join("work");
        std::fs::create_dir_all(work.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        let victim = root.join("outside/victim");
        std::fs::write(&victim, "keep").unwrap();
        Sandbox {
            stand_ins: StandIns::install(&root.join("stand-ins"), DANGEROUS),
            home: dir.to_path_buf(),
            work,
            victim: victim.display().to_string(),
        }
    }

    /// Strict mode, so that the guard denies a target outside the workspace and does
    /// not move it to the Trash. `TARGET` is the victim and `X` is not set.
    pub fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut cmd = command(program);
        cmd.current_dir(&self.work)
            .env("HOME", &self.home)
            .env("PATH", self.stand_ins.path())
            .env("RUSH_GUARD_TRASH", "0")
            .env("TARGET", &self.victim)
            .env_remove("X");
        cmd
    }

    pub fn assert_victim_kept(&self) {
        assert_eq!(std::fs::read_to_string(&self.victim).unwrap(), "keep");
    }

    pub fn assert_untouched(&self) {
        self.stand_ins.assert_not_run();
        self.assert_victim_kept();
    }
}

/// A forge fixture that chooses its own loopback API and, when needed,
/// its own non-forwarding test proxy. Never inherit an actual proxy.
pub fn forge_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = command(program);
    for name in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
        "no_proxy",
        "NO_PROXY",
    ] {
        cmd.env_remove(name);
    }
    cmd
}

/// Isolate commands from user shell settings. Keep coverage counters outside
/// the fixture so they neither affect globbing nor disappear on cleanup.
pub fn isolated(cmd: &mut Command) -> &mut Command {
    cmd.env_clear();
    // Not a loopback address, so no gws request can leave the test.
    cmd.env("RUSH_GWS_API_BASE", "refused");
    // As in `command`: no test may open a window.
    cmd.env("CHROME_PATH", "/usr/bin/false");
    if let Some(file) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", file);
    }
    cmd
}

pub struct Out {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

/// Says that a comparison did not run. A passing test hides what `eprintln!` writes;
/// this goes to standard error itself.
pub fn skipped(why: &str) {
    use std::io::Write;
    let name = std::thread::current().name().unwrap_or("?").to_string();
    let _ = writeln!(
        std::io::stderr(),
        "SKIPPED (nothing was compared): {name}: {why}"
    );
}

/// A directory with fixture files. It is removed when the value is dropped.
pub struct Fixture {
    pub dir: PathBuf,
}

impl Fixture {
    pub fn new(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("rush-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
        let w = |p: &str, text: &str| std::fs::write(dir.join(p), text).unwrap();
        w(
            "f.txt",
            "alpha\nbeta foo\ngamma\nFoo delta\nepsilon foo bar\nzeta\n",
        );
        w("g.txt", "one\ntwo\nthree");
        w("empty.txt", "");
        w("a.b", "a.b\naxb\n");
        w("sub/x.rs", "fn main() {}\n");
        w("sub/y.rs", "// y\n");
        w("sub/.hidden", "h\n");
        w("sub/deep/z.txt", "z\n");
        let mut big = String::new();
        for i in 0..30000 {
            big.push_str(&format!("line {i} of the big file\n"));
        }
        w("big.txt", &big);
        Fixture { dir }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn run_in(
    dir: &Path,
    shell: &str,
    args: &[&str],
    stdin: Option<&str>,
    env: &[(&str, &str)],
) -> Out {
    let mut c = command(shell);
    c.args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("PWD", dir)
        .env("LC_ALL", "C")
        .env("RUSH_GWS_API_BASE", "refused")
        .env_remove("RUSH_EXTERNAL")
        .env_remove("ENV")
        .env_remove("BASH_ENV")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        c.env(k, v);
    }
    c.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = c.spawn().unwrap();
    if let Some(text) = stdin {
        use std::io::Write;
        let mut pipe = child.stdin.take().unwrap();
        let _ = pipe.write_all(text.as_bytes());
    }
    let o = child.wait_with_output().unwrap();
    Out {
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        code: code_or_signal(o.status),
    }
}

/// The exit code, or the number of the signal that ended the process as a negative number.
pub fn code_or_signal(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(0))
}

/// Issue 208: the shells of macOS can be ended by a signal of their own while they exit.
/// Makes a run again, at most twice, for as long as `crashed` gives the signal of such an
/// end. The third result is returned as it is. Never for a run of rush itself.
pub fn again_after_crash<T>(
    what: &str,
    mut run: impl FnMut() -> T,
    mut crashed: impl FnMut(&T) -> Option<i32>,
) -> T {
    use std::io::Write;
    for tries in 1..3 {
        let seen = run();
        let Some(signal) = crashed(&seen) else {
            return seen;
        };
        // not `eprintln!`: the output of a test that passes is hidden
        let _ = writeln!(
            std::io::stderr(),
            "crashed (signal {signal}), run {tries} of 3: {what}"
        );
    }
    run()
}

pub fn rush(dir: &Path, script: &str) -> Out {
    run_in(dir, RUSH, &["-c", script], None, &[])
}

/// Compare standard output and the exit status with a reference shell, for every script.
pub fn parity(name: &str, reference: &str, scripts: &[&str]) {
    let mut failures = Vec::new();
    for s in scripts {
        let fa = Fixture::new(&format!("{name}-a"));
        let fb = Fixture::new(&format!("{name}-b"));
        let a = run_in(&fa.dir, RUSH, &["-c", s], Some("in1\nin2\n"), &[]);
        let b = run_in(&fb.dir, reference, &["-c", s], Some("in1\nin2\n"), &[]);
        let fix = |t: &str, f: &Fixture| t.replace(&*f.dir.to_string_lossy(), "<DIR>");
        if fix(&a.stdout, &fa) != fix(&b.stdout, &fb) || a.code != b.code {
            failures.push(format!(
                "script: {s}\n  rush: code={} stdout={:?} stderr={:?}\n  {reference}: code={} stdout={:?} stderr={:?}",
                a.code, a.stdout, a.stderr, b.code, b.stdout, b.stderr
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} scripts differ:\n{}",
        failures.len(),
        scripts.len(),
        failures.join("\n")
    );
}

/// The directories of `PATH` that hold shims of a rush or Hangar session: the one of
/// `RUSH_SHIM_DIR`, and each one that has `rush-agent` in it.
pub fn shim_dirs(path: &str, shim_dir: Option<&str>) -> Vec<PathBuf> {
    let named = shim_dir.filter(|d| !d.is_empty()).map(Path::new);
    std::env::split_paths(path)
        .filter(|d| Some(d.as_path()) == named || d.join("rush-agent").exists())
        .collect()
}

/// `path` without `dirs`.
pub fn without(path: &str, dirs: &[PathBuf]) -> String {
    let kept: Vec<&str> = path
        .split(':')
        .filter(|entry| !dirs.iter().any(|d| d == Path::new(entry)))
        .collect();
    kept.join(":")
}

/// The system shell of the same name in place of a shim.
pub fn real_shell(shell: &str, dirs: &[PathBuf]) -> String {
    let path = Path::new(shell);
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if dirs.iter().any(|d| d == parent) => {
            format!("/bin/{}", name.to_string_lossy())
        }
        _ => shell.to_string(),
    }
}

/// Issue 194: the native writes that are off until their fixes are in. Remove a command
/// here when `left_to_git` in `src/git/mod.rs` gives it back to rush.
pub fn git_left_to_git(cmd: &str) -> bool {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    matches!(
        words.as_slice(),
        ["git", "switch" | "checkout" | "commit" | "fetch", ..] | ["git", "worktree", "remove", ..]
    )
}

/// Run one `git` command that rush answers itself (`env` has `RUSH_TOOL_STRICT=1`). For a
/// command that is left to git, check that rush does not answer it, then run it without
/// the strict mode.
pub fn run_git_in_rush(dir: &Path, cmd: &str, env: &[(&str, &str)]) -> Out {
    assert!(env.contains(&("RUSH_TOOL_STRICT", "1")));
    let strict = run_in(dir, RUSH, &["-c", cmd], None, env);
    if !git_left_to_git(cmd) {
        assert!(
            !strict.stderr.contains("not an in-process form"),
            "expected `{cmd}` to run in-process, stderr={:?}",
            strict.stderr
        );
        return strict;
    }
    assert_eq!(
        (strict.code, strict.stdout.as_str(), strict.stderr.as_str()),
        (125, "", "rush: git: not an in-process form\n"),
        "expected `{cmd}` to be left to git"
    );
    let env: Vec<(&str, &str)> = env
        .iter()
        .filter(|(k, _)| *k != "RUSH_TOOL_STRICT")
        .copied()
        .collect();
    run_in(dir, RUSH, &["-c", cmd], None, &env)
}
