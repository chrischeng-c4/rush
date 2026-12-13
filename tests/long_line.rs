//! A very long line, as in minified JavaScript or JSON. The time of a search must grow
//! with the length of the line, not with its square. The `grep` and `sed` of rush are
//! compared with the programs of the system.

mod common;
use common::{Fixture, RUSH};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Far more than a linear search needs on a busy machine, and far less than a search
/// that starts again at each byte.
const LIMIT: Duration = Duration::from_secs(20);

/// The output and the status, or `None` if the command does not end in time.
fn run(dir: &Path, shell: &str, script: &str) -> Option<(Vec<u8>, i32)> {
    let out = dir.join("out");
    let mut child = Command::new(shell)
        .args(["-c", script])
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env_remove("GREP_OPTIONS")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&out).unwrap())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some((std::fs::read(&out).unwrap(), status.code().unwrap_or(-1)));
        }
        if start.elapsed() > LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

const SCRIPTS: &[&str] = &[
    "grep -c 'a*b' F",
    "grep -vc 'a*b' F",
    "grep -n 'a*b' F F",
    "grep -E -o 'a+b' F",
    "grep -E -o 'a.*b|a' F",
    "grep -E -o 'a.*zz|a|c' F",
    "grep -E -c -e 'a*b' -e 'x+y' F",
    "grep -r -c 'a*b' F",
    "sed 's/a*b/X/' F",
    "sed -E 's/a.*b|a/X/g' F",
    "sed -n '/a*b/p' F",
];

fn files(fx: &Fixture, n: usize) {
    let a = "a".repeat(n);
    let w = |name: &str, text: String| std::fs::write(fx.dir.join(name), text).unwrap();
    w("no", format!("{a}c\n"));
    w("yes", format!("{a}b\n"));
    w("mixed", format!("x{a}\nshort ab\n{a}b{a}\n\n"));
}

/// The same output as the system programs, on lines that they can search.
#[test]
fn lines_of_some_length_give_the_output_of_the_system() {
    let fx = Fixture::new("long-line-same");
    files(&fx, 3000);
    let mut failures = Vec::new();
    for file in ["no", "yes", "mixed"] {
        for script in SCRIPTS {
            let script = script.replace('F', file);
            let want = run(&fx.dir, "/bin/sh", &script);
            let got = run(&fx.dir, RUSH, &script);
            if want.is_none() || got != want {
                failures.push(format!("{script:?}: rush and the system differ"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn long_lines_are_searched_in_linear_time() {
    let fx = Fixture::new("long-line");
    files(&fx, 150_000);
    for file in ["no", "yes", "mixed"] {
        for script in SCRIPTS {
            let script = script.replace('F', file);
            // one failure is enough: each one takes the whole limit
            assert!(
                run(&fx.dir, RUSH, &script).is_some(),
                "{script:?}: not done after {LIMIT:?}"
            );
        }
    }
}
