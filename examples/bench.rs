//! Measures rush against the shells installed on this machine.
//!
//!   cargo build --release --example bench
//!   <target>/release/examples/bench [path-to-rush]
//!
//! `BENCH_RUNS` sets the number of timed runs for each command and shell (default 200).
//! The output is Markdown.

use std::ffi::CString;
use std::time::{Duration, Instant};

struct Shell {
    label: &'static str,
    argv: Vec<String>,
    env: Vec<(&'static str, &'static str)>,
}

#[derive(Clone, Copy, Default)]
struct Sample {
    wall_ms: f64,
    cpu_ms: f64,
    rss_mb: f64,
}

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn environ_with(extra: &[(&str, &str)]) -> Vec<CString> {
    let mut out = Vec::new();
    for (k, v) in std::env::vars() {
        if extra.iter().any(|(n, _)| *n == k) || k == "RUSH_EXTERNAL" {
            continue;
        }
        out.push(cstr(&format!("{k}={v}")));
    }
    for (k, v) in extra {
        out.push(cstr(&format!("{k}={v}")));
    }
    out
}

fn tv_ms(tv: libc::timeval) -> f64 {
    tv.tv_sec as f64 * 1000.0 + tv.tv_usec as f64 / 1000.0
}

/// Run one command with the standard streams on /dev/null. Returns `None` if it failed.
fn run_once(argv: &[CString], env: &[CString]) -> Option<Sample> {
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
        let start = Instant::now();
        let rc = libc::posix_spawn(
            &mut pid,
            argv[0].as_ptr(),
            &fa,
            std::ptr::null(),
            args.as_ptr(),
            envp.as_ptr(),
        );
        if rc != 0 {
            libc::posix_spawn_file_actions_destroy(&mut fa);
            return None;
        }
        let mut st = 0;
        let mut ru: libc::rusage = std::mem::zeroed();
        libc::wait4(pid, &mut st, 0, &mut ru);
        let wall = start.elapsed();
        libc::posix_spawn_file_actions_destroy(&mut fa);
        if !libc::WIFEXITED(st) || libc::WEXITSTATUS(st) != 0 {
            return None;
        }
        Some(Sample {
            wall_ms: wall.as_secs_f64() * 1000.0,
            cpu_ms: tv_ms(ru.ru_utime) + tv_ms(ru.ru_stime),
            // macOS reports bytes, Linux kilobytes
            rss_mb: ru.ru_maxrss as f64
                / if cfg!(target_os = "macos") {
                    1048576.0
                } else {
                    1024.0
                },
        })
    }
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if v.is_empty() {
        return f64::NAN;
    }
    v[v.len() / 2]
}

fn which(name: &str) -> Option<String> {
    for dir in ["/bin", "/usr/bin", "/opt/homebrew/bin", "/usr/local/bin"] {
        let p = format!("{dir}/{name}");
        if std::path::Path::new(&p).exists() {
            return Some(p);
        }
    }
    None
}

fn version(argv: &[&str]) -> String {
    match std::process::Command::new(argv[0])
        .args(&argv[1..])
        .output()
    {
        Ok(o) => String::from_utf8_lossy(&o.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .to_string(),
        Err(_) => String::new(),
    }
}

fn table(
    title: &str,
    unit: &str,
    shells: &[Shell],
    rows: &[(String, Vec<Option<f64>>)],
    digits: usize,
) {
    println!("\n### {title} ({unit})\n");
    print!("| command |");
    for s in shells {
        print!(" {} |", s.label);
    }
    print!("\n|---|");
    for _ in shells {
        print!("---:|");
    }
    println!();
    for (name, vals) in rows {
        print!("| `{}` |", name.replace('|', "\\|"));
        let best = vals.iter().flatten().cloned().fold(f64::INFINITY, f64::min);
        for v in vals {
            match v {
                Some(x) if (*x - best).abs() < 1e-9 => print!(" **{x:.digits$}** |"),
                Some(x) => print!(" {x:.digits$} |"),
                None => print!(" failed |"),
            }
        }
        println!();
    }
}

// ---------- interactive measurements on a pseudo-terminal ----------

struct Pty {
    master: i32,
    pid: i32,
}

fn pty_spawn(argv: &[String], env: &[CString]) -> Pty {
    unsafe {
        let (mut master, mut slave) = (0, 0);
        let mut ws: libc::winsize = std::mem::zeroed();
        ws.ws_col = 200;
        ws.ws_row = 50;
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(ws)
            ),
            0
        );
        let cargs: Vec<CString> = argv.iter().map(|a| cstr(a)).collect();
        let mut args: Vec<*const libc::c_char> = cargs.iter().map(|a| a.as_ptr()).collect();
        args.push(std::ptr::null());
        let mut envp: Vec<*const libc::c_char> = env.iter().map(|a| a.as_ptr()).collect();
        envp.push(std::ptr::null());
        let pid = libc::fork();
        if pid == 0 {
            libc::close(master);
            libc::login_tty(slave);
            libc::execve(args[0], args.as_ptr(), envp.as_ptr());
            libc::_exit(127);
        }
        libc::close(slave);
        Pty { master, pid }
    }
}

impl Pty {
    fn send(&self, b: &[u8]) {
        unsafe {
            libc::write(self.master, b.as_ptr() as *const libc::c_void, b.len());
        }
    }

    /// Read for at most `wait`. Returns what arrived, or stops early once `stop` says so.
    fn read_until(&self, wait: Duration, mut stop: impl FnMut(&[u8]) -> bool) -> (Vec<u8>, bool) {
        let start = Instant::now();
        let mut acc = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let left = wait.checked_sub(start.elapsed());
            let ms = match left {
                Some(d) => d.as_millis().max(1) as i32,
                None => return (acc, false),
            };
            let mut fds = libc::pollfd {
                fd: self.master,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fds, 1, ms) } > 0 {
                let n = unsafe {
                    libc::read(
                        self.master,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n <= 0 {
                    return (acc, false);
                }
                acc.extend_from_slice(&buf[..n as usize]);
                if stop(&acc) {
                    return (acc, true);
                }
            }
        }
    }

    /// Ask the shell to exit and return its peak memory in MiB.
    fn finish(self) -> f64 {
        self.send(b"\x15exit\r");
        let start = Instant::now();
        let mut buf = [0u8; 4096];
        unsafe {
            loop {
                let mut st = 0;
                let mut ru: libc::rusage = std::mem::zeroed();
                if libc::wait4(self.pid, &mut st, libc::WNOHANG, &mut ru) == self.pid {
                    libc::close(self.master);
                    return ru.ru_maxrss as f64
                        / if cfg!(target_os = "macos") {
                            1048576.0
                        } else {
                            1024.0
                        };
                }
                if start.elapsed() > Duration::from_secs(5) {
                    libc::kill(self.pid, libc::SIGKILL);
                }
                let mut fds = libc::pollfd {
                    fd: self.master,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if libc::poll(&mut fds, 1, 10) > 0 {
                    libc::read(
                        self.master,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    );
                }
            }
        }
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn interactive(rush: &str) {
    // Shells without user configuration, so that the shells themselves are compared.
    let mut shells: Vec<(&str, Vec<String>)> =
        vec![("rush -i", vec![rush.to_string(), "-i".into()])];
    if let Some(z) = which("zsh") {
        shells.push(("zsh -f -i", vec![z, "-f".into(), "-i".into()]));
    }
    if let Some(b) = which("bash") {
        shells.push((
            "bash --norc -i",
            vec![b, "--norc".into(), "--noprofile".into(), "-i".into()],
        ));
    }
    // no history file and no rc file is touched by the measurement
    let env = environ_with(&[
        ("RUSH_HISTFILE", ""),
        ("RUSH_NO_RC", "1"),
        ("HISTFILE", "/dev/null"),
    ]);
    println!("\n## Interactive mode (on a pseudo-terminal, no user configuration)\n");
    println!("| shell | start to first command output, median ms | keystroke echo, median ms | keystroke echo, p95 ms | peak memory MiB |");
    println!("|---|---:|---:|---:|---:|");
    for (label, argv) in &shells {
        let mut ready = Vec::new();
        let mut keys = Vec::new();
        let mut rss = Vec::new();
        for round in 0..12 {
            let start = Instant::now();
            let p = pty_spawn(argv, &env);
            // typed before the shell is ready: the time includes the start of the shell
            p.send(b"echo RUSH_READY_$((6*7))\r");
            let (_, ok) = p.read_until(Duration::from_secs(20), |acc| {
                contains(acc, b"RUSH_READY_42")
            });
            let t = start.elapsed().as_secs_f64() * 1000.0;
            if ok && round >= 2 {
                ready.push(t);
            }
            // let the prompt settle
            p.read_until(Duration::from_millis(150), |_| false);
            if ok && round >= 2 {
                for i in 0..40u8 {
                    let c = b'a' + (i % 26);
                    let t0 = Instant::now();
                    p.send(&[c]);
                    let (_, got) = p.read_until(Duration::from_secs(2), |acc| acc.contains(&c));
                    if got {
                        keys.push(t0.elapsed().as_secs_f64() * 1000.0);
                    }
                    p.read_until(Duration::from_millis(15), |_| false);
                }
            }
            rss.push(p.finish());
        }
        let p95 = {
            keys.sort_by(|a, b| a.partial_cmp(b).unwrap());
            keys.get(keys.len() * 95 / 100).cloned().unwrap_or(f64::NAN)
        };
        println!(
            "| `{label}` | {:.1} | {:.3} | {:.3} | {:.1} |",
            median(&mut ready),
            median(&mut keys),
            p95,
            median(&mut rss)
        );
    }

    // With the configuration of the user: what a new terminal tab costs today.
    println!("\n### Start of an interactive shell with the user's own configuration (`-i -c exit`, ms)\n");
    println!("| shell | median | note |");
    println!("|---|---:|---|");
    let home = std::env::var("HOME").unwrap_or_default();
    let mut list: Vec<(String, Vec<String>, String)> = Vec::new();
    let rc = if std::path::Path::new(&format!("{home}/.rushrc")).exists() {
        "reads ~/.rushrc"
    } else {
        "no ~/.rushrc exists on this machine"
    };
    list.push((
        "rush -i -c exit".into(),
        vec![rush.to_string(), "-i".into(), "-c".into(), "exit".into()],
        rc.into(),
    ));
    if let Some(z) = which("zsh") {
        list.push((
            "zsh -i -c exit".into(),
            vec![z, "-i".into(), "-c".into(), "exit".into()],
            "reads the user's ~/.zshenv and ~/.zshrc".into(),
        ));
    }
    if let Some(b) = which("bash") {
        list.push((
            "bash -i -c exit".into(),
            vec![b, "-i".into(), "-c".into(), "exit".into()],
            "reads the user's ~/.bashrc if there is one".into(),
        ));
    }
    let env = environ_with(&[]);
    for (label, argv, note) in &list {
        let cargs: Vec<CString> = argv.iter().map(|a| cstr(a)).collect();
        let mut t = Vec::new();
        for i in 0..12 {
            if let Some(s) = run_once(&cargs, &env) {
                if i >= 2 {
                    t.push(s.wall_ms);
                }
            }
        }
        println!("| `{label}` | {:.1} | {note} |", median(&mut t));
    }
}

fn main() {
    let rush = std::env::args().nth(1).unwrap_or_else(|| {
        let exe = std::env::current_exe().unwrap();
        exe.parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("rush")
            .to_string_lossy()
            .into_owned()
    });
    assert!(
        std::path::Path::new(&rush).exists(),
        "rush binary not found at {rush}"
    );
    let runs: usize = std::env::var("BENCH_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);

    // fixture files
    let dir = std::env::temp_dir().join(format!("rush-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let mut small = String::new();
    for i in 0..60 {
        small.push_str(&format!(
            "line {i}: the quick brown fox {}\n",
            if i % 7 == 0 { "foo" } else { "bar" }
        ));
    }
    std::fs::write(dir.join("small.txt"), &small).unwrap();
    let mut big = String::new();
    for i in 0..20000 {
        big.push_str(&format!(
            "{i:06} some text for a bigger file, pattern{}\n",
            i % 100
        ));
    }
    std::fs::write(dir.join("big.txt"), &big).unwrap();
    for i in 0..40 {
        std::fs::write(dir.join(format!("src/file{i:02}.rs")), "fn main() {}\n").unwrap();
    }
    std::env::set_current_dir(&dir).unwrap();

    let mut shells = vec![
        Shell {
            label: "rush",
            argv: vec![rush.clone()],
            env: vec![],
        },
        Shell {
            label: "rush, tools off",
            argv: vec![rush.clone()],
            env: vec![("RUSH_EXTERNAL", "1")],
        },
    ];
    if let Some(p) = which("dash") {
        shells.push(Shell {
            label: "dash",
            argv: vec![p],
            env: vec![],
        });
    }
    if let Some(p) = which("bash") {
        shells.push(Shell {
            label: "bash",
            argv: vec![p],
            env: vec![],
        });
    }
    if let Some(p) = which("zsh") {
        shells.push(Shell {
            label: "zsh",
            argv: vec![p.clone()],
            env: vec![],
        });
        shells.push(Shell {
            label: "zsh -f",
            argv: vec![p, "-f".into()],
            env: vec![],
        });
    }

    let cases: Vec<&str> = vec![
        "true",
        "echo hello",
        "/usr/bin/true",
        "cat small.txt",
        "ls src",
        "wc -l small.txt",
        "head -n 20 big.txt",
        "tail -n 5 big.txt",
        "grep -n foo small.txt",
        "grep -c pattern42 big.txt",
        "mkdir -p out/a/b && touch out/a/b/f",
        "sed -n 2p small.txt",
        "cat small.txt | grep foo | wc -l",
        "ls src | head -5",
        "sed -n 2p small.txt | tr a-z A-Z",
        "cd src && ls | wc -l",
        "x=$(basename /a/b/c.txt .txt); echo $x",
        "n=$(wc -l < small.txt); echo $n",
        "x=$(cat small.txt); echo ${#x}",
        "x=$(sed -n 2p small.txt); echo $x",
        "if [ -f small.txt ] && [ -d src ]; then echo yes; fi",
        "for f in src/*.rs; do case $f in *7.rs) echo $f;; esac; done",
        "i=0; while [ $i -lt 2000 ]; do i=$((i+1)); done; echo $i",
        "for i in 1 2 3 4 5 6 7 8 9 10; do x=$(echo $i); done",
        "for i in 1 2 3 4 5 6 7 8 9 10; do /usr/bin/true; done",
    ];

    println!("# rush benchmark\n");
    println!("- machine: {}", version(&["/usr/bin/uname", "-mrs"]));
    println!(
        "- cpu: {}",
        version(&["/usr/sbin/sysctl", "-n", "machdep.cpu.brand_string"])
    );
    println!("- rush: {}", version(&[&rush, "--version"]));
    println!("- bash: {}", version(&["/bin/bash", "--version"]));
    println!("- zsh: {}", version(&["/bin/zsh", "--version"]));
    println!("- runs for each command and shell: {runs} (after 10 warm-up runs), in turn, one shell after the other");
    println!("- each run is `<shell> -c '<command>'` with the standard streams on /dev/null");

    // the cost of starting any process at all
    let env0 = environ_with(&[]);
    let mut floor = Vec::new();
    for _ in 0..runs + 10 {
        if let Some(s) = run_once(&[cstr("/usr/bin/true")], &env0) {
            floor.push(s.wall_ms);
        }
    }
    println!(
        "- floor: starting `/usr/bin/true` with no shell takes {:.2} ms (median)",
        median(&mut floor)
    );

    let envs: Vec<Vec<CString>> = shells.iter().map(|s| environ_with(&s.env)).collect();
    let mut wall_rows = Vec::new();
    let mut cpu_rows = Vec::new();
    let mut rss_rows = Vec::new();
    for case in &cases {
        let argvs: Vec<Vec<CString>> = shells
            .iter()
            .map(|s| {
                let mut v: Vec<CString> = s.argv.iter().map(|a| cstr(a)).collect();
                v.push(cstr("-c"));
                v.push(cstr(case));
                v
            })
            .collect();
        let mut samples: Vec<Vec<Sample>> = vec![Vec::new(); shells.len()];
        let mut failed = vec![false; shells.len()];
        for round in 0..runs + 10 {
            for k in 0..shells.len() {
                if failed[k] {
                    continue;
                }
                match run_once(&argvs[k], &envs[k]) {
                    Some(s) if round >= 10 => samples[k].push(s),
                    Some(_) => {}
                    None => failed[k] = true,
                }
            }
        }
        let pick = |f: fn(&Sample) -> f64| -> Vec<Option<f64>> {
            samples
                .iter()
                .zip(&failed)
                .map(|(v, bad)| {
                    if *bad || v.is_empty() {
                        None
                    } else {
                        Some(median(&mut v.iter().map(f).collect::<Vec<f64>>()))
                    }
                })
                .collect()
        };
        wall_rows.push((case.to_string(), pick(|s| s.wall_ms)));
        cpu_rows.push((case.to_string(), pick(|s| s.cpu_ms)));
        rss_rows.push((case.to_string(), pick(|s| s.rss_mb)));
        eprintln!("done: {case}");
    }
    println!("\n## Non-interactive: `<shell> -c '<command>'`");
    table(
        "Wall time, median",
        "ms, lower is better",
        &shells,
        &wall_rows,
        2,
    );
    table(
        "CPU time (user + system, the shell and the programs it waits for), median",
        "ms",
        &shells,
        &cpu_rows,
        2,
    );
    // Only commands that every shell runs by itself: with an external program the
    // number would be that program's memory, not the shell's.
    let own: Vec<(String, Vec<Option<f64>>)> = rss_rows
        .into_iter()
        .filter(|(c, _)| {
            c == "true"
                || ["echo ", "if ", "for f ", "i=0;"]
                    .iter()
                    .any(|p| c.starts_with(p))
        })
        .collect();
    table(
        "Peak memory of the shell process (commands with no external program), median",
        "MiB",
        &shells,
        &own,
        2,
    );

    // summary: geometric mean of the wall time relative to rush
    println!("\n### Wall time relative to rush (geometric mean over all commands; above 1 means slower than rush)\n");
    println!("| shell | ratio |");
    println!("|---|---:|");
    for k in 1..shells.len() {
        let mut logsum = 0.0;
        let mut n = 0;
        for (_, vals) in &wall_rows {
            if let (Some(a), Some(b)) = (vals[0], vals[k]) {
                logsum += (b / a).ln();
                n += 1;
            }
        }
        println!(
            "| {} | {:.2} |",
            shells[k].label,
            (logsum / n.max(1) as f64).exp()
        );
    }

    interactive(&rush);
    std::env::set_current_dir("/").unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
