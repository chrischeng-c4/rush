//! What a test says about the processes that it waited for too long.

use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// How long `ps` and `sample` have each time. `sample` can stay for ever.
pub const LIMIT: Duration = Duration::from_secs(10);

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
