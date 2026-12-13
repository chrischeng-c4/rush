//! Measures the CPU time of one Bash tool call of a coding agent, on three paths.
//!
//!   cargo run --release --example agentbench -- [--check] [path-to-rush]
//!
//! Claude Code runs each command as `zsh -c '<invocation>'`. The invocation loads a
//! snapshot of the user's shell, runs the command with `eval`, and writes the working
//! directory to a file. This program builds the same invocation and runs it:
//!
//!   1. `zsh`, snapshot, `cap run '<command>'`   (what this machine does now)
//!   2. `zsh`, snapshot, the command
//!   3. `rush --agent-prefix '<invocation>'`     (rush runs the command)
//!
//! The CPU time is user + system time of the child and all processes it waited for,
//! from `getrusage(RUSAGE_CHILDREN)`. `AGENTBENCH_RUNS` sets the runs for each command
//! and path (default 60). The output is Markdown.
//!
//! `--check`: exit with status 1 unless the median of path 3 is below the median of path 1.

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::time::Instant;

const COMMANDS: &[&str] = &[
    "true",
    "echo hello",
    "cat notes.txt",
    "sed -n '100,140p' big.txt",
    "grep -n needle big.txt",
    "cat big.txt | grep -n needle | head -5",
    "ls",
    "git status --short",
];

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn children_cpu_ms() -> f64 {
    unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_CHILDREN, &mut ru);
        let ms = |tv: libc::timeval| tv.tv_sec as f64 * 1000.0 + tv.tv_usec as f64 / 1000.0;
        ms(ru.ru_utime) + ms(ru.ru_stime)
    }
}

/// Run one command with the standard streams on /dev/null.
/// Returns (CPU ms, wall ms), or `None` if it did not exit with status 0.
fn run_once(argv: &[CString], env: &[CString]) -> Option<(f64, f64)> {
    unsafe {
        let mut args: Vec<*mut libc::c_char> = argv
            .iter()
            .map(|a| a.as_ptr() as *mut libc::c_char)
            .collect();
        args.push(std::ptr::null_mut());
        let mut envp: Vec<*mut libc::c_char> = env
            .iter()
            .map(|a| a.as_ptr() as *mut libc::c_char)
            .collect();
        envp.push(std::ptr::null_mut());
        let mut fa: libc::posix_spawn_file_actions_t = std::mem::zeroed();
        libc::posix_spawn_file_actions_init(&mut fa);
        let null = cstr("/dev/null");
        libc::posix_spawn_file_actions_addopen(&mut fa, 0, null.as_ptr(), libc::O_RDONLY, 0);
        libc::posix_spawn_file_actions_addopen(&mut fa, 1, null.as_ptr(), libc::O_WRONLY, 0);
        libc::posix_spawn_file_actions_addopen(&mut fa, 2, null.as_ptr(), libc::O_WRONLY, 0);
        let mut pid = 0;
        let cpu0 = children_cpu_ms();
        let start = Instant::now();
        let rc = libc::posix_spawn(
            &mut pid,
            argv[0].as_ptr(),
            &fa,
            std::ptr::null(),
            args.as_ptr(),
            envp.as_ptr(),
        );
        libc::posix_spawn_file_actions_destroy(&mut fa);
        if rc != 0 {
            return None;
        }
        let mut st = 0;
        libc::waitpid(pid, &mut st, 0);
        let wall = start.elapsed().as_secs_f64() * 1000.0;
        let cpu = children_cpu_ms() - cpu0;
        if !libc::WIFEXITED(st) || libc::WEXITSTATUS(st) != 0 {
            return None;
        }
        Some((cpu, wall))
    }
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if v.is_empty() {
        return f64::NAN;
    }
    v[v.len() / 2]
}

fn latest_snapshot() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("HOME")?).join(".claude/shell-snapshots");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("snapshot-zsh-") && name.ends_with(".sh")) {
            continue;
        }
        let t = e.metadata().ok()?.modified().ok()?;
        if best.as_ref().is_none_or(|(b, _)| t > *b) {
            best = Some((t, e.path()));
        }
    }
    best.map(|(_, p)| p)
}

fn find_in_path(name: &str) -> Option<String> {
    for dir in std::env::var("PATH").ok()?.split(':') {
        let p = format!("{dir}/{name}");
        if Path::new(&p).is_file() {
            return Some(p);
        }
    }
    None
}

/// The invocation that Claude Code 2.1 builds for one Bash tool call when a prefix is set
/// (see tests/fixtures/claude_invocations/prefix-echo.inv).
fn invocation(snapshot: &Path, command: &str, cwd_file: &Path) -> String {
    format!(
        "source {} 2>/dev/null || true && {{ \\builtin shopt -u extglob failglob || \\builtin setopt NO_EXTENDED_GLOB \
         NO_BARE_GLOB_QUAL NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS; }} >/dev/null 2>&1 || true && \
         {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
         {{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; }} >/dev/null 2>&1 || true && \
         eval '{}' < /dev/null && pwd -P >| {}",
        snapshot.display(),
        command.replace('\'', "'\"'\"'"),
        cwd_file.display()
    )
}

/// Builds the argument list for one command; `None` if the path is not available.
type ArgvBuilder = Box<dyn Fn(&str) -> Option<Vec<String>>>;

/// (CPU ms, wall ms) of each run of one command; `None` once a run fails.
type Runs = Option<Vec<(f64, f64)>>;

struct RunPath {
    label: &'static str,
    argv: ArgvBuilder,
}

fn main() {
    let mut check = false;
    let mut rush: Option<String> = None;
    for a in std::env::args().skip(1) {
        if a == "--check" {
            check = true;
        } else {
            rush = Some(a);
        }
    }
    let rush = rush.unwrap_or_else(|| {
        let exe = std::env::current_exe().unwrap();
        exe.parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("rush")
            .to_string_lossy()
            .into_owned()
    });
    let runs: usize = std::env::var("AGENTBENCH_RUNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let snapshot = match latest_snapshot() {
        Some(s) => s,
        None => {
            eprintln!("agentbench: no snapshot-zsh-*.sh in ~/.claude/shell-snapshots");
            std::process::exit(2);
        }
    };
    let cap = find_in_path("cap");

    // A small project to run the commands in.
    let work = std::env::temp_dir().join(format!("rush-agentbench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("src")).unwrap();
    let mut big = String::new();
    for i in 1..=2000 {
        big.push_str(&format!(
            "line {i} of the file{}\n",
            if i % 250 == 0 { " with the needle" } else { "" }
        ));
    }
    std::fs::write(work.join("big.txt"), big).unwrap();
    std::fs::write(work.join("notes.txt"), "one\ntwo\nthree\n".repeat(20)).unwrap();
    for n in ["a.rs", "b.rs", "c.rs"] {
        std::fs::write(work.join("src").join(n), "fn main() {}\n").unwrap();
    }
    let git_ok = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&work)
        .status()
        .is_ok_and(|s| s.success());
    std::env::set_current_dir(&work).unwrap();
    let cwd_file = work.join("cwd-file");

    let (s1, c1) = (snapshot.clone(), cwd_file.clone());
    let (s2, c2) = (snapshot.clone(), cwd_file.clone());
    let (s3, c3) = (snapshot.clone(), cwd_file.clone());
    let rush3 = rush.clone();
    let paths = [
        RunPath {
            label: "1: zsh + snapshot + cap run",
            argv: Box::new(move |cmd| {
                let cap = cap.as_ref()?;
                let wrapped = format!("{cap} run '{}'", cmd.replace('\'', "'\\''"));
                Some(vec![
                    "/bin/zsh".into(),
                    "-c".into(),
                    invocation(&s1, &wrapped, &c1),
                ])
            }),
        },
        RunPath {
            label: "2: zsh + snapshot",
            argv: Box::new(move |cmd| {
                Some(vec![
                    "/bin/zsh".into(),
                    "-c".into(),
                    invocation(&s2, cmd, &c2),
                ])
            }),
        },
        RunPath {
            label: "3: rush --agent-prefix",
            argv: Box::new(move |cmd| {
                Some(vec![
                    rush3.clone(),
                    "--agent-prefix".into(),
                    invocation(&s3, cmd, &c3),
                ])
            }),
        },
    ];

    let env: Vec<CString> = std::env::vars()
        .map(|(k, v)| cstr(&format!("{k}={v}")))
        .collect();
    // samples[path][command]
    let mut samples: Vec<Vec<Runs>> = vec![vec![Some(Vec::new()); COMMANDS.len()]; paths.len()];
    for round in 0..runs + 3 {
        for (ci, cmd) in COMMANDS.iter().enumerate() {
            if cmd.starts_with("git ") && !git_ok {
                for p in samples.iter_mut() {
                    p[ci] = None;
                }
                continue;
            }
            // The paths take turns, so that load from other programs falls on all of them.
            for (pi, path) in paths.iter().enumerate() {
                if samples[pi][ci].is_none() {
                    continue;
                }
                let argv = match (path.argv)(cmd) {
                    Some(a) => a.iter().map(|s| cstr(s)).collect::<Vec<_>>(),
                    None => {
                        samples[pi][ci] = None;
                        continue;
                    }
                };
                match run_once(&argv, &env) {
                    // the first three rounds only warm the caches
                    Some(s) if round >= 3 => samples[pi][ci].as_mut().unwrap().push(s),
                    Some(_) => {}
                    None => samples[pi][ci] = None,
                }
            }
        }
    }
    let _ = std::env::set_current_dir("/");
    let _ = std::fs::remove_dir_all(&work);

    println!(
        "snapshot: `{}` ({} bytes)",
        snapshot.display(),
        std::fs::metadata(&snapshot).map_or(0, |m| m.len())
    );
    println!("rush: `{rush}`, runs for each command and path: {runs}\n");
    for (title, pick) in [
        ("CPU time for one call (ms, median)", 0usize),
        ("Wall time for one call (ms, median)", 1),
    ] {
        println!("### {title}\n");
        print!("| command |");
        for p in &paths {
            print!(" {} |", p.label);
        }
        println!("\n|---|---:|---:|---:|");
        let mut all: Vec<Vec<f64>> = vec![Vec::new(); paths.len()];
        let mut complete = vec![true; paths.len()];
        for (ci, cmd) in COMMANDS.iter().enumerate() {
            print!("| `{cmd}` |");
            for pi in 0..paths.len() {
                match &samples[pi][ci] {
                    Some(v) if !v.is_empty() => {
                        let mut xs: Vec<f64> = v
                            .iter()
                            .map(|s| if pick == 0 { s.0 } else { s.1 })
                            .collect();
                        all[pi].extend_from_slice(&xs);
                        print!(" {:.2} |", median(&mut xs));
                    }
                    _ => {
                        complete[pi] = false;
                        print!(" failed |");
                    }
                }
            }
            println!();
        }
        print!("| **all calls** |");
        let mut med = Vec::new();
        for pi in 0..paths.len() {
            if complete[pi] {
                let m = median(&mut all[pi]);
                med.push(Some(m));
                print!(" **{m:.2}** |");
            } else {
                med.push(None);
                print!(" not complete |");
            }
        }
        println!("\n");
        if pick == 0 && check {
            match (med[0], med[2]) {
                (Some(now), Some(rush)) if rush < now => {
                    println!("check: path 3 ({rush:.2} ms) is below path 1 ({now:.2} ms)\n");
                }
                (Some(now), Some(rush)) => {
                    println!(
                        "check FAILED: path 3 ({rush:.2} ms) is not below path 1 ({now:.2} ms)"
                    );
                    std::process::exit(1);
                }
                _ => {
                    println!("check FAILED: path 1 or path 3 did not run all commands");
                    std::process::exit(1);
                }
            }
        }
    }
}
