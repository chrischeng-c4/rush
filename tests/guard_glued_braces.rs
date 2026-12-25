//! The guard and a brace of zsh that is written with the word next to it: a `{` at the
//! start of a command and a `}` at the end of a word are reserved words to zsh.
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every target is in a temporary directory.

mod common;

use common::guard::Env;

#[test]
fn a_brace_before_the_command_name() {
    Env::new("glued-open").denied(&[
        "{sudo true}",
        "{sudo true}; print x",
        "{sudo}",
        "{{sudo true} }",
        "{\"sudo\" true}",
        "{\\sudo true}",
        "{FOO=1 sudo true}",
        "{env sudo true}",
        "true && {sudo true}",
        "! {sudo true}",
        "repeat 1 {sudo true}",
        "repeat 1 {sudo}",
        "coproc {sudo true}; wait",
        "time {sudo true}",
        "f() {sudo true}; f",
        "case x in x) {sudo true};; esac",
        "({sudo true})",
        "echo $({sudo true})",
        "for x in 1; {sudo true}",
        "{git push --force origin feat}",
        "{git reset --hard}; print x",
        "{rm -rf ..}",
        "repeat 1 {rm -f ../outside/victim}",
        "{ echo a } always {sudo true; }",
        "{ echo a } always {sudo true}",
        "eval '{sudo true}'",
        "sh -c '{sudo true}'",
        "echo 'sudo true' | {sh}",
    ]);
}

#[test]
fn a_brace_after_a_word() {
    Env::new("glued-close").denied(&[
        "{ echo a} always { sudo true; }",
        "{ echo a} always { sudo true }",
        "{echo a} always {sudo true}",
        "{ echo $x} always { sudo true; }",
        "{ echo ${x}} always { sudo true; }",
        "{ echo \"a\"} always { sudo true; }",
        "{ echo a} always { git push --force origin feat; }",
        "if true; then { echo a} always { sudo true; }; fi",
        "( { echo a} always { sudo true; } )",
    ]);
}

/// Braces that are not reserved words change nothing.
#[test]
fn other_braces_are_as_before() {
    Env::new("glued-allowed").as_zsh(&[
        "echo {} sudo",
        "echo {a,b} sudo",
        "echo {1..3} sudo",
        "echo x{y} sudo",
        "echo a}b sudo",
        "echo }b sudo",
        "echo {a:1} | cat",
        "echo '{sudo' '}' \"a}\" sudo",
        "x=1; echo ${x} sudo",
        "{echo a}",
        "{echo}",
        "{echo sudo}",
        "{ echo a} always {echo b}",
        "{echo a} && {echo b}",
        "repeat 2 {echo a}",
    ]);
}
