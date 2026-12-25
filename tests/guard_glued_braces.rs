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

/// The `}` of a redirection ends the block too.
#[test]
fn a_brace_after_a_redirection() {
    Env::new("glued-redirect").denied(&[
        "{ echo >f} always { sudo true; }",
        "{ >f} always { sudo true; }",
        "{ echo 2>&1} always { sudo true; }",
        "{ cat <<<b} always {sudo true}",
        "{ echo >f} >g always { sudo true; }",
        "{ echo >f} always { git push --force origin feat; }",
    ]);
}

#[test]
fn a_descriptor_or_an_assignment_behind_the_brace() {
    Env::new("glued-descriptor").denied(&[
        "{2>&1 sudo true}",
        "{2>x sudo true}",
        "{0</dev/null sudo true}",
        "{x+=1 sudo true}",
        "{x=1 y+=2 sudo true}",
        "repeat 1 x+=1 sudo true",
    ]);
}

#[test]
fn a_brace_after_a_word_in_a_short_form() {
    Env::new("glued-short").denied(&[
        "repeat 1 if {true} sudo true\n:",
        "repeat 1 while {true} sudo true\n:",
        "{ { echo a} } always { sudo true; }",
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
        "echo then {a,b} sudo",
        "echo do {x} sudo",
        "echo -- {a,b} sudo",
        "echo -p {1..3} sudo",
        "echo function {a,b} sudo",
        "echo repeat 1 {a,b} sudo",
        // a parse error of zsh: no command follows such a `}`
        "false a} sp* && echo m",
        "echo a} \"$x\" sub/*",
    ]);
}
