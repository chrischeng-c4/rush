#![allow(dead_code)]

pub mod zsh;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const RUSH: &str = env!("CARGO_BIN_EXE_rush");

/// Isolate commands from user shell settings. Keep coverage counters outside
/// the fixture so they neither affect globbing nor disappear on cleanup.
pub fn isolated(cmd: &mut Command) -> &mut Command {
    cmd.env_clear();
    // Not a loopback address, so no gws request can leave the test.
    cmd.env("RUSH_GWS_API_BASE", "refused");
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
    let mut c = Command::new(shell);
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
        code: o.status.code().unwrap_or(-1),
    }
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
