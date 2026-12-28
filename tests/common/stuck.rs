//! What a test says about the processes that it waited for too long.

use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How long `ps` and `sample` have each time. `sample` can stay for ever.
pub const LIMIT: Duration = Duration::from_secs(10);

/// For a whole command, also for `spawn` and for reads that have no limit of their own.
pub const MOST: Duration = Duration::from_secs(180);

/// Ends the test process when a command is not done in time, and says which one.
pub struct Watch {
    /// The thread waits until this is dropped.
    _done: Sender<()>,
}

impl Watch {
    pub fn new(what: String, limit: Duration) -> Watch {
        let (done, wait) = channel();
        std::thread::spawn(move || {
            if wait.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
                give_up(&what);
            }
        });
        Watch { _done: done }
    }
}

/// Says where the command is, ends what it started and ends the test process: a thread that
/// waits in the system cannot be told to stop.
fn give_up(what: &str) -> ! {
    // not `eprintln`, which the test harness holds back
    let say = |text: &str| _ = writeln!(std::io::stderr(), "{text}");
    say(&format!("did not end: {what}"));
    let table = said("/bin/ps", &["-axo", "pid=,ppid="]);
    let mut tree = vec![std::process::id().to_string()];
    let mut next = 0;
    while next < tree.len() {
        for line in table.lines() {
            let mut words = line.split_whitespace();
            if let (Some(pid), Some(parent)) = (words.next(), words.next()) {
                if parent == tree[next] {
                    tree.push(pid.to_string());
                }
            }
        }
        next += 1;
    }
    // should the report itself not end
    let started = tree[1..].to_vec();
    std::thread::spawn(move || {
        std::thread::sleep(MOST);
        end(&started)
    });
    let sampled = &tree[..tree.len().min(30)];
    report(
        "pid,ppid,stat,etime,command",
        &tree,
        sampled,
        sampler(),
        LIMIT,
        &mut |text| say(text),
    );
    end(&tree[1..])
}

/// Ends these processes and the test process.
fn end(started: &[String]) -> ! {
    for pid in started {
        if let Ok(pid) = pid.parse() {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    std::process::exit(101)
}

/// What the program wrote within `LIMIT`, or why there is nothing.
pub fn said(program: &str, args: &[&str]) -> String {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    output(Path::new(program), &args, None, LIMIT)
        .unwrap_or_else(|| format!("{program} 沒有結束\n"))
}

/// The program for the stacks, only in CI. On a desktop, macOS can ask the user for the
/// right to read another process, and `sample` waits until there is an answer.
pub fn sampler() -> Option<&'static Path> {
    (cfg!(target_os = "macos") && std::env::var_os("CI").is_some())
        .then(|| Path::new("/usr/bin/sample"))
}

/// Gives `say` the state of the processes `shown`, then the stack of each of `sampled`.
pub fn report(
    columns: &str,
    shown: &[String],
    sampled: &[String],
    sampler: Option<&Path>,
    limit: Duration,
    say: &mut dyn FnMut(&str),
) {
    let ps = ["-o", columns, "-p", &shown.join(",")].map(String::from);
    say(&output(Path::new("/bin/ps"), &ps, None, limit).unwrap_or("ps 沒有結束\n".into()));
    let Some(sampler) = sampler else {
        say("沒有取樣：只有 CI 呼叫 sample\n");
        return;
    };
    for pid in sampled {
        let args = [pid, "1", "-mayDie", "-file"].map(String::from);
        match output(sampler, &args, Some(()), limit) {
            Some(stack) => {
                say(&stack);
                if !stack.contains("Call graph") {
                    say(&format!("沒有取樣：sample 沒有給出堆疊（行程 {pid}）\n"));
                }
            }
            // the next one would most likely not end either
            None => {
                say(&format!("sample 沒有結束（行程 {pid}）\n"));
                return;
            }
        }
    }
}

/// What the program wrote within `limit`, else `None`: it was ended and reaped. With
/// `to_file`, the name of a file is its last argument and it writes there.
fn output(program: &Path, args: &[String], to_file: Option<()>, limit: Duration) -> Option<String> {
    static FILES: AtomicUsize = AtomicUsize::new(0);
    // a file and no pipe: what the program starts cannot hold the read
    let file = std::env::temp_dir().join(format!(
        "rush-stuck-{}-{}",
        std::process::id(),
        FILES.fetch_add(1, Ordering::Relaxed)
    ));
    let mut cmd = super::command(program);
    cmd.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    if to_file.is_some() {
        cmd.arg(&file).stdout(Stdio::null());
    } else {
        cmd.stdout(std::fs::File::create(&file).ok()?);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return Some(format!("{}: {e}\n", program.display())),
    };
    let end = Instant::now() + limit;
    let ended = loop {
        if !matches!(child.try_wait(), Ok(None)) {
            break true;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let text = std::fs::read(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    ended.then(|| String::from_utf8_lossy(&text).into_owned())
}
