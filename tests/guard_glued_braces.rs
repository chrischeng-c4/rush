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
        "repeat 1 if true && {true} sudo true\n:",
        "{if true; {true} sudo true}",
        "{if true || {true} rm -rf ..}",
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
    ]);
}

/// zsh gets a command with such a brace, and its `rm` has no Trash. So a deletion outside
/// the work tree, or of a target that is known only when it runs, is denied, as for every
/// command that goes to zsh. `Sandbox` turns the Trash off, so it is on again here.
#[test]
fn a_deletion_in_a_command_for_zsh_is_denied() {
    let env = Env::new("glued-delete");
    let trash = env.fx.dir.join("trash");
    let mut bad = Vec::new();
    let scripts = [
        "{ echo a } always { rm -f ../outside/victim; }",
        "{ rm -f ../outside/victim } always { echo b; }",
        "{echo a} always {rm -f ../outside/victim}",
        "{rm -f ../outside/victim}",
        "{ echo a} always { rm -f \"$TARGET\"; }",
        "{ echo a } always { rm -f ~/sandbox/outside/victim; }",
        "{ echo a } always { rm -f ../outside/*; }",
        "{ echo a } always { rm -rf ../outside; }",
        "{ echo a } always { unlink ../outside/victim; }",
        "{ echo a } always { rmdir ../outside; }",
        "{ echo a } always { cd ../outside; rm -f victim; }",
        "x=../outside/victim; { echo a } always { rm -f $x; }",
        "{ echo >f} always { rm -f ../outside/victim; }",
        "f() {rm -f ../outside/victim}; f",
        "{ rm -f ../outside/victim }; echo }",
        "r=r; { echo a } always { ${r}m -f ../outside/victim; }",
        "r=r; {${r}m -f ../outside/victim}",
    ];
    let cases = scripts
        .iter()
        .flat_map(|s| [("agent", *s), ("zsh", *s)])
        // the shim gives zsh only a few harmless commands for their braces
        .chain(
            [
                "{ echo a } always { ln -s a b; }",
                "{ echo a } always { make; }",
                "{echo a}; mv a b",
                "{if true; {true} rm -f ../outside/victim}",
                "{ echo a } always { echo ${u:-b}; }",
                "{echo a}; [[ -e a ]]",
            ]
            .map(|s| ("zsh", s)),
        );
    for (entry, script) in cases {
        let mut c = env.sb.command(common::RUSH);
        if entry == "agent" {
            let snapshot = env.fx.dir.join("shell-snapshots/snapshot-zsh-1-r.sh");
            c.arg("--agent-prefix").arg(common::zsh::invocation(
                &snapshot,
                script,
                &env.fx.dir.join("cwd-out"),
            ));
        } else {
            std::os::unix::process::CommandExt::arg0(&mut c, entry).args(["-c", script]);
        }
        c.env("SHELL", "/bin/zsh")
            .env("RUSH_GUARD_TRASH", "1")
            .env("RUSH_TRASH_DIR", &trash);
        let seen = Env::output(c);
        let ran = env.sb.stand_ins.log();
        let _ = std::fs::remove_file(env.sb.stand_ins.dir().join("ran.log"));
        if seen.code != Some(126) || !ran.is_empty() {
            bad.push(format!(
                "{entry}: {script:?}: {:?} {:?} ran {ran:?}",
                seen.code, seen.stderr
            ));
        }
    }
    assert!(bad.is_empty(), "not denied:\n{}", bad.join("\n"));
    env.sb.assert_victim_kept();
}

/// A deletion of a named file in the work tree runs as before.
#[test]
fn a_deletion_in_the_work_tree_runs_in_zsh() {
    if !common::zsh::have_zsh() {
        return;
    }
    common::guard::runs(
        &Env::new("glued-delete-inside"),
        &["agent", "zsh"],
        &[
            ("{ echo a >f } always { rm -f f; }", "RAN rm -f f\n"),
            ("{rm -f f}", "RAN rm -f f\n"),
            ("{ echo a} always { rm -f ./f; }", "RAN rm -f ./f\n"),
        ],
    );
}
