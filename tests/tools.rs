//! The in-process tools must behave like the real programs: same standard output,
//! same standard error and same exit status as `/bin/sh` running the external commands.

mod common;
use common::{run_in, Fixture, RUSH};

const CASES: &[&str] = &[
    "cat f.txt",
    "cat f.txt g.txt",
    "cat < f.txt",
    "cat - < g.txt",
    "cat nofile",
    "cat f.txt nofile g.txt",
    "cat sub",
    "cat empty.txt",
    "cat big.txt | wc -l",
    "cat -n g.txt",
    "wc -l f.txt",
    "wc -c f.txt",
    "wc -lc f.txt",
    "wc -c -l f.txt g.txt",
    "wc -l < f.txt",
    "wc -c < g.txt",
    "wc -l nofile",
    "wc -l f.txt nofile",
    "wc -l empty.txt g.txt big.txt",
    "wc f.txt",
    "wc -w f.txt",
    "cat f.txt | wc -l",
    "head f.txt",
    "head -n 3 f.txt",
    "head -n3 f.txt",
    "head -3 f.txt",
    "head -n 2 < f.txt",
    "head -n 100 g.txt",
    "head -1 big.txt",
    "head nofile",
    "head -n 1 f.txt g.txt",
    "head -c 5 f.txt",
    "tail f.txt",
    "tail -n 2 f.txt",
    "tail -n2 f.txt",
    "tail -2 f.txt",
    "tail -n +3 f.txt",
    "tail -n 1 g.txt",
    "tail -n 100 g.txt",
    "tail -n 0 f.txt",
    "tail -n 3 < f.txt",
    "tail -3 big.txt",
    "tail nofile",
    "tail -n +1 g.txt",
    "tail -n +100 g.txt",
    "seq 1 50 | tail -n 4",
    "basename /a/b/c.txt",
    "basename /a/b/c.txt .txt",
    "basename a/",
    "basename /",
    "basename ''",
    "basename c.txt c.txt",
    "basename a.txt .md",
    "dirname /a/b/c.txt",
    "dirname a",
    "dirname /",
    "dirname a/b/",
    "dirname //a//b//",
    "dirname /a",
    "dirname ''",
    "mkdir n1 && ls -d n1",
    "mkdir -p n2/a/b && ls n2/a",
    "mkdir sub",
    "mkdir -p sub && echo ok",
    "mkdir nodir/child",
    "mkdir -p f.txt/child",
    "mkdir n3 n4 && ls -d n3 n4",
    "touch t1 t2 && ls t1 t2",
    "touch f.txt && wc -l f.txt",
    "touch nodir/t",
    "grep foo f.txt",
    "grep -n foo f.txt",
    "grep -c foo f.txt",
    "grep -v foo f.txt",
    "grep -i foo f.txt",
    "grep -in foo f.txt",
    "grep -vc foo f.txt",
    "grep -q foo f.txt",
    "grep -q nomatch f.txt",
    "grep nomatch f.txt",
    "grep foo nofile",
    "grep foo < f.txt",
    "grep -c foo < f.txt",
    "grep -F a.b a.b",
    "grep a.b a.b",
    "grep 'a.*' f.txt",
    "grep '^a' f.txt",
    "grep -E 'foo|zeta' f.txt",
    "grep three g.txt",
    "grep -v one g.txt",
    "grep -c line big.txt",
    "grep 'line 2999 ' big.txt",
    "grep -n 'line 29999' big.txt",
    "grep foo f.txt g.txt",
    "grep -r main sub",
    "grep foo sub",
    "cat f.txt | grep foo | wc -l",
    "grep -l foo f.txt",
    "ls",
    "ls -1",
    "ls -a",
    "ls -A",
    "ls sub",
    "ls -a sub",
    "ls -A sub",
    "ls sub/deep",
    "ls f.txt",
    "ls nofile",
    "ls -l sub | wc -l",
    "ls sub f.txt",
    "ls | head -3",
    "ls sub | wc -l",
    "x=$(ls sub); echo \"$x\"",
    "x=$(cat g.txt); echo \"$x\"",
    "x=$(wc -l < f.txt); echo \"[$x]\"",
    "x=$(basename /a/b); echo $x",
    "x=$(grep -c foo f.txt); echo $x",
    "x=$(head -1 f.txt); y=$(tail -1 f.txt); echo $x $y",
    "x=$(cat nofile); echo \"st=$? [$x]\"",
    "cat f.txt > copy.txt; wc -c copy.txt",
    "grep foo f.txt > m.txt; wc -l m.txt",
    "ls > l.txt; grep -c txt l.txt",
    "cat < f.txt | head -2 | tail -1",
];

#[test]
fn tools_match_external_programs() {
    let mut failures = Vec::new();
    for s in CASES {
        let fa = Fixture::new("tools-a");
        let fb = Fixture::new("tools-b");
        let a = run_in(&fa.dir, RUSH, &["-c", s], Some("in1\nin2\n"), &[]);
        let b = run_in(&fb.dir, "/bin/sh", &["-c", s], Some("in1\nin2\n"), &[]);
        if a.stdout != b.stdout || a.stderr != b.stderr || a.code != b.code {
            failures.push(format!(
                "script: {s}\n  rush: code={} stdout={:?} stderr={:?}\n  sh:   code={} stdout={:?} stderr={:?}",
                a.code,
                a.stdout.chars().take(300).collect::<String>(),
                a.stderr,
                b.code,
                b.stdout.chars().take(300).collect::<String>(),
                b.stderr
            ));
        }
    }
    assert!(failures.is_empty(), "{} of {} scripts differ:\n{}", failures.len(), CASES.len(), failures.join("\n"));
}

#[test]
fn rush_external_gives_the_same_output() {
    for s in CASES {
        let fa = Fixture::new("ext-a");
        let fb = Fixture::new("ext-b");
        let a = run_in(&fa.dir, RUSH, &["-c", s], Some("in1\nin2\n"), &[]);
        let b = run_in(&fb.dir, RUSH, &["-c", s], Some("in1\nin2\n"), &[("RUSH_EXTERNAL", "1")]);
        assert_eq!((a.stdout, a.stderr, a.code), (b.stdout, b.stderr, b.code), "script: {s}");
    }
}

#[test]
fn tools_handle_a_utf8_locale() {
    // macOS programs sort and count by bytes in a UTF-8 locale too
    let cases = ["ls", "ls -a sub", "grep foo f.txt", "grep -i FOO f.txt", "wc -l f.txt", "cat g.txt"];
    for s in cases {
        let fa = Fixture::new("utf-a");
        let fb = Fixture::new("utf-b");
        for f in [&fa, &fb] {
            std::fs::write(f.dir.join("Zebra.txt"), "z\n").unwrap();
            std::fs::write(f.dir.join("中文.txt"), "中文 foo\n").unwrap();
            std::fs::write(f.dir.join("_under"), "u\n").unwrap();
        }
        let env = [("LC_ALL", "en_US.UTF-8")];
        let a = run_in(&fa.dir, RUSH, &["-c", s], None, &env);
        let b = run_in(&fb.dir, "/bin/sh", &["-c", s], None, &env);
        assert_eq!((a.stdout, a.stderr, a.code), (b.stdout, b.stderr, b.code), "script: {s}");
    }
}
