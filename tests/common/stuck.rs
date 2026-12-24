//! What a test says about the processes that it waited for too long.

use std::path::Path;
use std::time::Duration;

/// The program that gives the stack of a process of macOS.
pub const SAMPLE: &str = "/usr/bin/sample";

/// How long `sample` has for one process. On a busy machine it can stay for ever.
pub const SAMPLE_LIMIT: Duration = Duration::from_secs(10);

/// Gives `say` the state of the processes `shown`, then the stack of each of `sampled`.
pub fn report(
    columns: &str,
    shown: &[String],
    sampled: &[String],
    sampler: &Path,
    _limit: Duration,
    say: &mut dyn FnMut(&str),
) {
    let ps = super::command("/bin/ps")
        .args(["-o", columns, "-p", &shown.join(",")])
        .output()
        .unwrap();
    say(&String::from_utf8_lossy(&ps.stdout));
    for pid in sampled {
        let out = super::command(sampler)
            .args([pid, "1", "-mayDie"])
            .output()
            .unwrap();
        say(&String::from_utf8_lossy(&out.stdout));
    }
}
