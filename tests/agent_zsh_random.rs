//! Commands made from a seed, each run with zsh and with `rush --agent-prefix`. The two
//! must give the same standard output, standard error, status, working directory and
//! files. Each statement is followed by marks, so the output also tells which later
//! commands ran.
//!
//! `cargo test --test agent_zsh_random` runs a short list with a fixed seed.
//! `ZSH_SEED=7 cargo test --release --test agent_zsh_random -- --ignored --nocapture`
//! runs many; `ZSH_CASES` sets the number.

mod common;
use common::zsh::{have_zsh, Env, Seen, ZSH};
use common::RUSH;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

/// Words that are patterns, or that look like patterns.
const WORDS: &[&str] = &[
    "*.txt",
    "*.zzz",
    "a*",
    "*",
    ".*",
    "?.txt",
    "??.txt",
    "[ab].txt",
    "[z]*",
    "[!a]*.txt",
    "sub/*",
    "*/*.txt",
    "nodir/*",
    "sub/**/*.log",
    "**",
    "\"*.txt\"",
    "'*'",
    "\\*",
    "sp*",
    "\"sp ace.txt\"",
    "中*",
    "*.txt.zzz",
    "a.txt",
    "nofile",
    "x=*.zzz",
    "--include=*.md",
    "[",
    "]",
    "{a,b}",
    "{}",
    "~",
    "~/a.txt",
    "~nosuchuser",
    "$nope",
    "\"$nope\"",
    "${nope}",
    "${nope-d*}",
    "${nope:-d}",
    "$x",
    "\"$x\"",
    "${#x}",
    "${x#a}",
    "${x%%t*}",
    "${x/a/b}",
    "${x:1:2}",
    "$x:h",
    "${x}:t",
    "$?",
    "$((1+2))",
    "$((010))",
    "$((x))",
    "$(echo hi)",
    "$(echo '*.txt')",
    "$(ls *.zzz)",
    "$(echo *.zzz)",
    "$(nosuchcmd)",
    "a}",
    "=ls",
    "==",
    "a=b",
    "-n",
    "-e",
    "-",
    "--",
    "'a\\tb'",
    "'x\\101y'",
    "'\\c'",
    "1",
    "07",
    "abc",
];

/// Commands that take any words.
const TAKERS: &[&str] = &[
    "echo",
    "echo",
    "echo",
    "ls",
    "ls",
    "ls -d",
    "cat",
    "wc -l",
    "head -1",
    "printf '%s\\n'",
    "printf '<%s>'",
    "printf '%d\\n'",
    "grep a",
    "grep -c .",
    "test -f",
    "[ -e",
    "command echo",
    "command ls",
    "env ls",
    "nosuchcmd",
    "./a.txt",
    "true",
    "false",
    ":",
    "exec echo",
    "touch",
    "cd",
    "find . -name",
    "sort",
];

/// Whole statements.
const STATEMENTS: &[&str] = &[
    "set -e",
    "set -u",
    "set -o pipefail",
    "set -euo pipefail",
    "set +u",
    "false",
    "true",
    "x=abc",
    "x='a b  c'",
    "x=",
    "x=*.zzz",
    "x=$(false)",
    "x=$(ls nofile)",
    "x=$(cat a.txt)",
    "x+=1",
    "unset x",
    "export x=1",
    "export y=*.txt",
    "cd sub",
    "cd nosuch",
    "cd a.txt",
    "cd sub/..",
    "cd -",
    "pwd",
    "nosuchcmd",
    "./nosuch",
    "./sub",
    "a.txt",
    "./a.txt",
    "a.txt/x",
    "echo a > nodir/x",
    "cat < nofile",
    "echo a > sub",
    "echo a >&7",
    "echo a > out",
    "echo b >> out",
    "cat out",
    "echo err >&2",
    "ls nofile 2>&1",
    "ls nofile 2>/dev/null",
    ": > s; chmod 000 s; cat s",
    "exit",
    "exit 3",
    "return",
    "return 4",
    "break",
    "continue",
    "shift",
    "shift 2",
    "sleep 0 & wait",
    "false & wait $!",
    "wait",
    "kill 999999",
    "read y < a.txt; echo $y",
    "read y < nofile",
    "cat <<E\n$x *.txt $(echo sub)\nE",
    "cat <<'E'\n$x\nE",
    "cat <<< \"$x\"",
    "cat <<< *.zzz",
    "echo $pipestatus",
    "false | true; echo $?",
    "echo ${nope?}",
    "echo ${nope:?gone}",
    "echo $1",
    "echo $((1/0))",
    "echo $((1+))",
    "[ a -eq 1 ]",
    "[ $x = a ]",
    "test -z \"$x\"",
    "trap 'echo bye $?' EXIT",
    "trap 'nosuchcmd' EXIT",
    "umask",
    "command -v ls",
    "command -v nosuchcmd",
    "f",
    "status=1",
    "local y=1",
    "echo a;;",
    "echo \"a",
    "fi",
];

fn simple(r: &mut Random) -> String {
    if r.one_in(3) {
        return r.pick(STATEMENTS).to_string();
    }
    let taker = r.pick(TAKERS);
    let mut s = taker.to_string();
    // a command that changes files gets names that are in its folder only
    let changes = taker == "touch";
    for _ in 0..=r.below(3) {
        let w = r.pick(WORDS);
        if changes && (w.contains('~') || w.contains('$') || w.starts_with('-')) {
            continue;
        }
        s.push(' ');
        s.push_str(w);
    }
    if taker == "[ -e" {
        s.push_str(" ]");
    }
    if r.one_in(8) {
        s.push_str(r.pick(&[
            " 2>/dev/null",
            " > out",
            " 2>&1",
            " >> out",
            " < a.txt",
            " > nodir/x",
            " < nofile",
            " > *.zzz",
        ]));
    }
    s
}

/// A statement, or statements inside a construct.
fn statement(r: &mut Random, depth: u32) -> String {
    if depth >= 2 || !r.one_in(3) {
        let mut s = simple(r);
        if r.one_in(10) {
            s = format!("! {s}");
        }
        if r.one_in(12) {
            s = format!("X=1 {s}");
        }
        return s;
    }
    let a = statement(r, depth + 1);
    let b = statement(r, depth + 1);
    // a here-document must end its line
    let end = |s: &str| {
        if s.contains("<<") && !s.contains("<<<") {
            "\n"
        } else {
            "; "
        }
    };
    let (ea, eb) = (end(&a), end(&b));
    match r.below(16) {
        0 => format!("({a}{ea}{b})"),
        1 => format!("{{ {a}{ea}{b}{eb}}}"),
        2 => format!("if {a}{ea}then {b}{eb}else echo no; fi"),
        3 => format!("for i in 1 2; do {a}{ea}echo $i; done"),
        4 => format!("for i in {}; do echo $i{eb}done", r.pick(WORDS)),
        5 => format!("f() {{ {a}{ea}{b}{eb}}}{}f", r.pick(&["; ", "\n"])),
        6 => format!("echo \"$({a}{ea}{b})\""),
        7 => format!("y=$({a}); echo \"$y\""),
        8 if ea == "; " && eb == "; " => format!("{a} | {b}"),
        9 => format!("{{ {a}{ea}}} > out 2>&1"),
        10 => format!("case abc in a*) {a}{ea};; *) echo other;; esac"),
        // in a condition, `continue` can make zsh loop for ever
        11 if !a.contains("continue") && !b.contains("continue") => {
            format!("while {a}{ea}do {b}{eb}break; done")
        }
        12 if ea == "; " => format!("{a} && {b}"),
        13 if ea == "; " => format!("{a} || {b}"),
        14 if ea == "; " => format!("{a} | cat"),
        15 if ea == "; " => format!("{a} & wait"),
        _ => a,
    }
}

fn command(r: &mut Random) -> String {
    let mut s = String::new();
    let n = 1 + r.below(4);
    for i in 0..n {
        let one = statement(r, 0);
        let heredoc = one.contains("<<") && !one.contains("<<<");
        s.push_str(&one);
        // the marks tell which commands ran
        let mark = format!("echo m{i} $?");
        match r.below(8) {
            0 if !heredoc => s.push_str(&format!(" || {mark}")),
            1 if !heredoc => s.push_str(&format!(" && {mark}")),
            2 => s.push_str(&format!("\n{mark}")),
            _ if heredoc => s.push_str(&format!("\n{mark}")),
            _ => s.push_str(&format!("; {mark}")),
        }
        if i + 1 < n {
            s.push_str(r.pick(&["; ", "\n"]));
        }
    }
    s
}

/// The number of a process is not the same in two runs.
fn without_pids(text: &str) -> String {
    let mut parts = text.split("pid ");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push_str("pid N");
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit()));
    }
    out
}

/// Processes that run at the same time write in any order: the messages of the parts
/// of a pipeline, and all the output of a job in the background.
fn comparable(command: &str, mut seen: Seen) -> Seen {
    let sorted = |text: &str| {
        let mut lines: Vec<&str> = text.lines().collect();
        lines.sort_unstable();
        lines.join("\n")
    };
    let background = command.contains(" & ");
    seen.stderr = without_pids(&seen.stderr);
    // with two targets for one output, zsh writes the file in a process of its own,
    // which can still be at work when the command ends
    if command.contains('|') {
        // and in a file that the two share
        seen.files = seen
            .files
            .iter()
            .map(|f| {
                let mut lines: Vec<&str> = f.split_inclusive('\n').collect();
                lines.sort_unstable();
                lines.concat()
            })
            .collect();
    }
    // `wait` in a pipeline is in another process: it does not wait for the job
    if command.contains("wait |") {
        seen.stdout.clear();
    }
    if command.contains("> out |") {
        seen.files.retain(|f| !f.starts_with("out="));
    }
    seen.files = seen.files.iter().map(|f| without_pids(f)).collect();
    // a command that does not read all its input can end before the command in front
    // of it has written its messages
    if ["| head", "| echo", "| ls", "| true"]
        .iter()
        .any(|p| command.contains(p))
    {
        seen.stderr.clear();
    }
    if command.contains('|') || background {
        // two writers can mix the parts of their lines
        let mut bytes: Vec<char> = seen.stderr.chars().collect();
        bytes.sort_unstable();
        seen.stderr = bytes.into_iter().collect();
    }
    if background {
        seen.stdout = sorted(&seen.stdout);
    }
    seen
}

/// `cat * >> out` reads what it writes, and fills the disk, in zsh too.
fn reads_its_output(command: &str) -> bool {
    command.contains("> out")
        && command.contains('*')
        && (command.contains("cat ") || command.contains("grep "))
}

fn run(seed: u64, cases: usize, show: usize) {
    let mut r = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let list: Vec<(String, &str)> = (0..cases)
        .map(|_| {
            let mut c = command(&mut r);
            while reads_its_output(&c) {
                c = command(&mut r);
            }
            (c, r.pick(&["C", "en_US.UTF-8"]))
        })
        .collect();
    let env = Env::new(&format!("zsh-random-{seed}-{cases}"), "");
    let next = AtomicUsize::new(0);
    let by_rush = AtomicUsize::new(0);
    let bad: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((command, locale)) = list.get(i) else {
                    break;
                };
                let vars = [("LC_ALL", *locale)];
                let (z, _) = env.run(ZSH, command, &vars);
                let (got, route) = env.run(RUSH, command, &vars);
                if route.lines().next() == Some("rush") {
                    by_rush.fetch_add(1, Ordering::Relaxed);
                }
                let (z, got) = (comparable(command, z), comparable(command, got));
                // two processes that race, such as the two ends of a pipeline, give zsh
                // itself more than one result: the result of rush must be one of them
                let one_of_zsh =
                    || (0..5).any(|_| comparable(command, env.run(ZSH, command, &vars).0) == got);
                if z != got && !one_of_zsh() {
                    let text = format!(
                        "command: {command:?}\nenv: {locale}\nroute: {route:?}\n  \
                         zsh:  {:?} {:?} {} {:?}\n  rush: {:?} {:?} {} {:?}\n  files: {}\n",
                        z.stdout,
                        z.stderr,
                        z.code,
                        z.cwd,
                        got.stdout,
                        got.stderr,
                        got.code,
                        got.cwd,
                        if z.files == got.files {
                            "same".to_string()
                        } else {
                            format!("zsh {:?}\n  rush {:?}", z.files, got.files)
                        },
                    );
                    bad.lock().unwrap().push((command.len(), text));
                }
            });
        }
    });
    let mut bad = bad.into_inner().unwrap();
    bad.sort();
    let by_rush = by_rush.into_inner();
    println!(
        "seed {seed}: {cases} commands, {} differ, rush ran {by_rush} ({:.1}%)",
        bad.len(),
        100.0 * by_rush as f64 / cases as f64
    );
    let shortest: Vec<&str> = bad.iter().take(show).map(|b| b.1.as_str()).collect();
    assert!(
        bad.is_empty(),
        "seed {seed}: {} of {cases} differ; the shortest:\n{}",
        bad.len(),
        shortest.join("\n")
    );
}

#[test]
fn random_commands() {
    if have_zsh() {
        run(1, 400, 20);
    }
}

#[test]
#[ignore]
fn many_random_commands() {
    let number = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    if have_zsh() {
        run(
            number("ZSH_SEED", 2),
            number("ZSH_CASES", 20_000) as usize,
            number("ZSH_SHOW", 40) as usize,
        );
    }
}
