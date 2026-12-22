//! Runs one command with `zsh -c '<invocation>'` and with `rush --agent-prefix`, and
//! compares everything that the agent can see: standard output, standard error, the
//! status, the file of `pwd -P`, and the files that the command left behind.

use super::{run_in, skipped, Fixture, RUSH};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const ZSH: &str = "/bin/zsh";

pub fn have_zsh() -> bool {
    let there = Path::new(ZSH).exists();
    if !there {
        skipped("no /bin/zsh");
    }
    there
}

/// The options that the snapshot of Claude Code sets.
pub const OPTIONS: &str = "setopt autocd\nsetopt autopushd\nsetopt interactivecomments\n\
    setopt nohashdirs\nsetopt pushdminus\nsetopt promptsubst\n";

pub struct Env {
    pub fx: Fixture,
    pub snapshot: PathBuf,
    runs: AtomicUsize,
    crashes: AtomicUsize,
}

#[derive(PartialEq, Debug)]
pub struct Seen {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
    pub cwd: Option<String>,
    pub files: Vec<String>,
}

/// The modification time (and access time) of every file and folder of a case. `ls -n`
/// and `ls -l` print it, and zsh and rush each make their own copy, so a copy made in
/// another minute would print another time (see `hide_run_times` for what the commands
/// make themselves).
const FIXTURE_MTIME_SECS: libc::time_t = 1_700_000_000;

fn set_fixed_mtime(p: &Path) {
    let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    let ts = [libc::timespec {
        tv_sec: FIXTURE_MTIME_SECS,
        tv_nsec: 0,
    }; 2];
    let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), ts.as_ptr(), 0) };
    assert_eq!(rc, 0, "utimensat failed for {}", p.display());
}

/// The top-level files of a case. Some names need care in a sort.
const NAMES: &[&str] = &[
    "a.txt",
    "B.txt",
    "c.txt",
    "_d.txt",
    ".h.txt",
    "sp ace.txt",
    "中文.txt",
    "中.txt",
    "一.txt",
    "あ.txt",
    "1.txt",
    "10.txt",
    "2.txt",
];

/// Writes the files of a case into `dir`, with the fixed times.
pub fn files(dir: &Path) {
    for n in NAMES {
        std::fs::write(dir.join(n), format!("{n}\n")).unwrap();
    }
    std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
    std::fs::write(dir.join("sub/s.txt"), "s\n").unwrap();
    std::fs::write(dir.join("sub/deep/d.log"), "d\n").unwrap();
    // The times are set last: writing an entry changes the time of its folder.
    for p in NAMES.iter().copied().chain(["sub/s.txt", "sub/deep/d.log"]) {
        set_fixed_mtime(&dir.join(p));
    }
    for p in ["sub/deep", "sub", ""] {
        set_fixed_mtime(&dir.join(p));
    }
}

/// The minutes in which a run was going on, as `(month 0-11, day, hour, minute)` in local
/// time: from the start to the end of the run, both included.
pub fn run_minutes(start: SystemTime, end: SystemTime) -> Vec<(usize, u32, u32, u32)> {
    let secs = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_secs() as libc::time_t;
    let (first, last) = (secs(start), secs(end));
    let mut minutes = Vec::new();
    let mut t = first;
    loop {
        let at = t.min(last);
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&at, &mut tm) };
        let minute = (
            tm.tm_mon as usize,
            tm.tm_mday as u32,
            tm.tm_hour as u32,
            tm.tm_min as u32,
        );
        if !minutes.contains(&minute) {
            minutes.push(minute);
        }
        if at == last {
            break;
        }
        t += 60;
    }
    minutes
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Replaces each `Mon DD HH:MM` in `text` (the time that `ls -n`, `ls -l` and `find -ls`
/// print) with `<time>` when it is a minute of `minutes`, the minutes in which the run was
/// going on. Any other time is kept, so a time that the command could not have printed
/// still differs. A date older than six months prints the year instead, and is kept.
pub fn hide_run_times(text: &str, minutes: &[(usize, u32, u32, u32)]) -> String {
    text.split_inclusive('\n')
        .map(|line| {
            // splitting on one space and joining again gives the line back exactly
            let mut words: Vec<String> = line.split(' ').map(str::to_string).collect();
            let filled: Vec<usize> = (0..words.len()).filter(|&i| !words[i].is_empty()).collect();
            let mut hide = Vec::new();
            for k in 0..filled.len().saturating_sub(2) {
                let (m, d, time) = (
                    &words[filled[k]],
                    &words[filled[k + 1]],
                    &words[filled[k + 2]],
                );
                let Some(month) = MONTHS.iter().position(|name| name == m) else {
                    continue;
                };
                let (Ok(day), Some((h, mi))) = (d.parse::<u32>(), parse_clock(time)) else {
                    continue;
                };
                if minutes.contains(&(month, day, h, mi)) {
                    hide.push(filled[k + 2]);
                }
            }
            for i in hide {
                words[i] = "<time>".to_string();
            }
            words.join(" ")
        })
        .collect()
}

/// `HH:MM` as its two numbers.
fn parse_clock(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    Some((h.parse().ok()?, m.parse().ok()?))
}

fn listing(dir: &Path, under: &str, out: &mut Vec<String>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = format!("{under}{}", e.file_name().to_string_lossy());
        if e.file_type().unwrap().is_dir() {
            listing(&e.path(), &format!("{name}/"), out);
        } else {
            let data = std::fs::read(e.path()).unwrap_or_default();
            out.push(format!("{name}={}", String::from_utf8_lossy(&data)));
        }
    }
}

pub fn invocation(snapshot: &Path, command: &str, cwd_file: &Path) -> String {
    format!(
        "source {} 2>/dev/null || true && {{ \\builtin shopt -u extglob failglob || \\builtin setopt \
         NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS; }} \
         >/dev/null 2>&1 || true && {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} \
         >/dev/null 2>&1 || true && eval '{}' < /dev/null && pwd -P >| {}",
        snapshot.display(),
        command.replace('\'', "'\"'\"'"),
        cwd_file.display()
    )
}

/// The last line of the trace says that rush gave the call to zsh. A line such as
/// `grep\tzsh: ...` is about a part of the command, and rush was still there.
pub fn ended_in_zsh(route: &str) -> bool {
    route.lines().last().is_some_and(|l| l.starts_with("zsh\t"))
}

/// More crashes of zsh than this in one test are not chance: each is about 1 in 100 runs of a command that
/// can cause it, and few can.
const MOST_CRASHES: usize = 5;

impl Env {
    /// A snapshot of bash: rush must give such a call to bash.
    pub fn bash(name: &str) -> Env {
        let env = Env::new(name, "");
        let snapshot = env.snapshot.with_file_name("snapshot-bash-1-test.sh");
        std::fs::write(
            &snapshot,
            "# Snapshot file\nunalias -a 2>/dev/null || true\nexport PATH='/usr/bin:/bin'\n",
        )
        .unwrap();
        Env { snapshot, ..env }
    }

    pub fn new(name: &str, snapshot_more: &str) -> Env {
        let fx = Fixture::new(name);
        let dir = fx.dir.join("shell-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        let snapshot = dir.join("snapshot-zsh-1-test.sh");
        std::fs::write(
            &snapshot,
            format!(
                "# Snapshot file\nunalias -a 2>/dev/null || true\nmyfn () {{\n\techo from-myfn\n}}\n\
                 {OPTIONS}{snapshot_more}export PATH='/usr/bin:/bin'\n"
            ),
        )
        .unwrap();
        Env {
            fx,
            snapshot,
            runs: AtomicUsize::new(0),
            crashes: AtomicUsize::new(0),
        }
    }

    /// Run `command` in a new folder with the files of `files`.
    ///
    /// The zsh of macOS can crash while it exits: a child that ends at that moment makes its
    /// signal handler use a job that is already freed. It is rare and also happens without
    /// rush (docs/performance.md, issue 208). Only such a run is made again: SIGSEGV or SIGKILL, and zsh
    /// was the last program. A crash that stays, or one of rush itself, is a result.
    pub fn run(&self, shell: &str, command: &str, env: &[(&str, &str)]) -> (Seen, String) {
        let mut tries = 1;
        loop {
            let (seen, route) = self.run_once(shell, command, env);
            let by_zsh = shell == ZSH || ended_in_zsh(&route);
            let crash = [-libc::SIGSEGV, -libc::SIGKILL].contains(&seen.code);
            if tries == 3 || !crash || !by_zsh {
                return (seen, route);
            }
            // not `eprintln!`: the output of a test that passes is hidden
            let _ = writeln!(
                std::io::stderr(),
                "zsh crashed (signal {}, started by {shell}), run {tries} of 3: {command:?}",
                -seen.code
            );
            let crashes = self.crashes.fetch_add(1, Ordering::Relaxed) + 1;
            assert!(crashes <= MOST_CRASHES, "zsh crashed {crashes} times");
            tries += 1;
        }
    }

    fn run_once(&self, shell: &str, command: &str, env: &[(&str, &str)]) -> (Seen, String) {
        // the same length for both shells: the name can be in a message
        let n = self.runs.fetch_add(1, Ordering::Relaxed);
        let base = self.fx.dir.join(format!("run{n:06}"));
        let dir = base.join("w");
        std::fs::create_dir_all(&dir).unwrap();
        files(&dir);
        let cwd_file = base.join("cwd");
        let trace = base.join("trace");
        let inv = invocation(&self.snapshot, command, &cwd_file);
        let mut all: Vec<(&str, &str)> = vec![("RUSH_AGENT_TRACE", trace.to_str().unwrap())];
        all.extend_from_slice(env);
        let args: Vec<&str> = if shell == RUSH {
            vec!["--agent-prefix", &inv]
        } else {
            vec!["-c", &inv]
        };
        let started = SystemTime::now();
        let o = run_in(&dir, shell, &args, None, &all);
        let minutes = run_minutes(started, SystemTime::now());
        let here = std::fs::canonicalize(&dir).unwrap();
        let clean = |s: String| {
            s.replace(here.to_str().unwrap(), "<dir>")
                .replace(dir.to_str().unwrap(), "<dir>")
                // the folder above, which has another name in each run
                .replace(here.parent().unwrap().to_str().unwrap(), "<base>")
                .replace(base.to_str().unwrap(), "<base>")
                // zsh shows a path with letters changed, such as after `cd a b`
                .replace(&format!("run{n:06}"), "<run>")
        };
        let mut left = Vec::new();
        listing(&dir, "", &mut left);
        let left: Vec<String> = left.into_iter().map(clean).collect();
        let seen = Seen {
            stdout: hide_run_times(&clean(o.stdout), &minutes),
            stderr: hide_run_times(&clean(o.stderr), &minutes),
            code: o.code,
            cwd: std::fs::read_to_string(&cwd_file).ok().map(clean),
            files: left,
        };
        let route = std::fs::read_to_string(&trace).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&base);
        (seen, route.trim_end().to_string())
    }

    /// The difference for one command, if there is one. `by_rush`: rush must run it
    /// itself, so that a fallback cannot make the case pass.
    pub fn differ(&self, command: &str, env: &[(&str, &str)], by_rush: bool) -> Option<String> {
        let (z, _) = self.run(ZSH, command, env);
        let (r, route) = self.run(RUSH, command, env);
        let first = route.lines().next().unwrap_or("");
        if z == r && (!by_rush || first == "rush") {
            return None;
        }
        Some(format!(
            "command: {command:?}\nenv: {env:?}\nroute: {route:?}\n  zsh:  {z:?}\n  rush: {r:?}\n"
        ))
    }

    fn check(&self, commands: &[&str], env: &[(&str, &str)], by_rush: bool) {
        let bad: Vec<String> = commands
            .iter()
            .filter_map(|c| self.differ(c, env, by_rush))
            .collect();
        assert!(
            bad.is_empty(),
            "{} of {} differ:\n{}",
            bad.len(),
            commands.len(),
            bad.join("\n")
        );
    }

    /// rush runs each command itself, with the result of zsh.
    pub fn rush_as_zsh(&self, commands: &[&str], env: &[(&str, &str)]) {
        self.check(commands, env, true);
    }

    /// The result is the result of zsh; rush may give the call to zsh.
    pub fn as_zsh(&self, commands: &[&str], env: &[(&str, &str)]) {
        self.check(commands, env, false);
    }
}
