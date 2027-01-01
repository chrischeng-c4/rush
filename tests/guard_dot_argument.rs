//! Issue 370: a `.` or `-` that is an argument is no command that runs text. See
//! docs/issues/037-guard-unknown-forms.md.
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every target is in a temporary directory.

mod common;

use common::guard::{Env, ENTRIES};

/// Each command runs: the guard says nothing about it.
fn allowed(env: &Env, scripts: &[&str]) {
    let mut bad = Vec::new();
    for script in scripts {
        for entry in ENTRIES {
            let seen = env.run(entry, script);
            if seen.code != Some(0) || seen.stderr.contains("guard:") {
                bad.push(format!(
                    "{entry}: {script}: {:?} {:?}",
                    seen.code, seen.stderr
                ));
            }
        }
    }
    assert!(bad.is_empty(), "not allowed:\n{}", bad.join("\n"));
    env.sb.assert_untouched();
}

#[test]
fn a_directory_is_no_command() {
    let env = Env::new("dot-argument");
    allowed(
        &env,
        &[
            r"grep -rn $'\\Client' . || echo none",
            r"ls . | grep -c $'\\Module' || true",
            r"echo . $'\\cmd'",
            r"grep -rn $'\\cite' ./ 2>/dev/null || echo none",
            r"grep -c $'\\Client' ./s.sh; echo - $'\\cmd'",
            r"ls -a . && echo $'\\Module' | cat -",
        ],
    );
}

#[test]
fn a_command_that_runs_text_stays_denied() {
    let env = Env::new("dot-command");
    // a file that the guard has nothing against: only the rule of the characters denies
    std::fs::write(env.sb.work.join("h.sh"), "true\n").unwrap();
    env.denied(&[
        r". ./h.sh $'\\Client'",
        r"echo $'\\Client'; . ./h.sh",
        r"echo $'\\Client' && . ./h.sh",
        r"echo $'\\Client' | . ./h.sh",
        "echo $'\\\\Client'\n. ./h.sh",
        r"x=1 . ./h.sh $'\\Client'",
        r">out . ./h.sh $'\\Client'",
        r"2>/dev/null . ./h.sh $'\\Client'",
        r"if true; then . ./h.sh $'\\Client'; fi",
        r"{ . ./h.sh $'\\Client'; }",
        r"(. ./h.sh $'\\Client')",
        r"echo $(. ./h.sh) $'\\Client'",
        r"! . ./h.sh $'\\Client'",
        r"true; - . ./h.sh $'\\Client'",
        r"'.' ./h.sh $'\\Client'",
        r"\. ./h.sh $'\\Client'",
        r#""." ./h.sh $'\\Client'"#,
        r"$rush_unset . ./h.sh $'\\Client'",
        r"coproc . ./h.sh $'\\Client'",
        r"repeat 1 . ./h.sh $'\\Client'",
        r"[[ -n x ]] && . ./h.sh $'\\Client'",
        r"echo . $'\cx'",
        r"ls . $'\C-x'",
        r"echo . $'\\Client'; eval x",
        r"find . -name x -exec grep $'\\cite' {} +",
        r"echo . $'\\Client'; sh -c true",
        "alias x=.\nx ./h.sh $'\\\\Client'",
        "alias -g x=.\nx ./h.sh $'\\\\Client'",
        "shopt -s expand_aliases\nalias x=.\nx ./h.sh $'\\\\Client'",
        r"set -A aliases x .; x ./h.sh $'\\Client'",
        r"zstyle -e :x y 'echo x'; echo . $'\\Client'",
        r"echo 2>&1foo . $'\\Client'",
        r"echo 2>>&1 . $'\\Client'",
    ]);
}

#[test]
fn the_message_names_the_command() {
    let env = Env::new("dot-message");
    let seen = env.run("agent", r"ls ./s.sh $'\\Client'; eval true");
    assert!(seen.stderr.contains("`eval'"), "{}", seen.stderr);
    let seen = env.run("agent", r"find . -exec grep $'\\cite' {} +");
    assert!(seen.stderr.contains("`find'"), "{}", seen.stderr);
}
