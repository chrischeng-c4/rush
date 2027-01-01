//! The guard and the commands that a shell runs later or finds only when it runs (#263):
//! what a pipe gives to a shell in a block, the strings of `emulate -c` and `trap`, and
//! the words of a brace.
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every target is in a temporary directory.

mod common;

use common::guard::Env;
use common::RUSH;
use std::os::unix::process::CommandExt;

/// `script` at `entry`, with what the stand-ins wrote.
fn ran(env: &Env, entry: &str, script: &str) -> (Option<i32>, String, String) {
    let seen = env.run(entry, script);
    let log = env.sb.stand_ins.log();
    let _ = std::fs::remove_file(env.sb.stand_ins.dir().join("ran.log"));
    (seen.code, log, seen.stderr)
}

/// Each of the commands runs, and its stand-in gets the words that follow it.
fn runs(env: &Env, entries: &[&str], scripts: &[(&str, &str)]) {
    let mut bad = Vec::new();
    for (script, want) in scripts {
        for entry in entries {
            let (code, log, stderr) = ran(env, entry, script);
            if code != Some(0) || log != *want {
                bad.push(format!(
                    "{entry}: {script}: {code:?} {stderr:?} ran {log:?}"
                ));
            }
        }
    }
    assert!(bad.is_empty(), "not as wanted:\n{}", bad.join("\n"));
}

#[test]
fn shell_in_a_block_behind_a_pipe() {
    Env::new("later-pipe").denied(&[
        "echo 'sudo true' | { sh; }",
        "echo 'sudo true' | { bash; }",
        "echo 'sudo true' | (sh)",
        "echo 'sudo true' | { { (sh); }; }",
        "echo 'sudo true' | { true && sh; }",
        "echo 'sudo true' | { read -r x; sh; }",
        "echo 'sudo true' | { exec sh; }",
        "echo 'sudo true' | { command sh; }",
        "echo 'sudo true' | { sh | cat; }",
        "echo 'sudo true' | if true; then sh; fi",
        "echo 'sudo true' | if false; then :; else sh; fi",
        "echo 'sudo true' | if sh; then :; fi",
        "echo 'sudo true' | while true; do sh; break; done",
        "echo 'sudo true' | for i in 1; do sh; done",
        "echo 'sudo true' | case a in a) sh;; esac",
        "echo 'sudo true' | { f() { sh; }; f; }",
        "echo 'sudo true' | cat | { sh; }",
        "{ echo 'sudo true' | (sh); }",
        "true && echo 'sudo true' | { sh; }",
        // zsh reads the pipe and then the file
        "echo 'sudo true' | sh < /dev/null",
        "echo 'sudo true' | { sh; } < /dev/null",
        // the file is the pipe again
        "echo 'sudo true' | { sh < /dev/stdin; }",
        "echo 'sudo true' | { sh < /dev/fd/0; }",
        "echo 'sudo true' | { sh <&0; }",
        "echo 'sudo true' | { sh 3< /dev/null; }",
        "echo 'sudo true' | { sh 2>&1; }",
    ]);
}

#[test]
fn shell_in_a_string_behind_a_pipe() {
    Env::new("later-pipe-string").denied(&[
        "echo 'sudo true' | eval sh",
        "echo 'sudo true' | eval 'sh'",
        "echo 'sudo true' | eval '{ sh; }'",
        "echo 'sudo true' | builtin eval sh",
        "echo 'sudo true' | { eval sh; }",
        "echo 'sudo true' | emulate zsh -c sh",
        "echo 'sudo true' | sh -c sh",
        "echo 'sudo true' | sh -c 'true; bash'",
        "echo 'sudo true' | env sh -c sh",
        // only the parser for zsh reads `[[`
        "echo 'sudo true' | bash -c '[[ -n a ]] && sh'",
        "echo 'sudo true' | bash -c 'if [[ -n a ]]; then bash; fi'",
        "echo 'sudo true' | eval '[[ -n a ]] && sh'",
        "echo 'sudo true' | { trap sh EXIT; typeset -i q=1; }",
        "echo 'sudo true' | echo $(sh)",
        "echo 'sudo true' | { x=$(sh); }",
    ]);
}

/// `+c` is `-c`, some options before it have a value, and bash also takes a long option
/// with one `-`.
#[test]
fn command_string_after_other_options() {
    let env = Env::new("later-options");
    env.denied(&[
        "bash +c 'sudo true'",
        "sh +c 'sudo true'",
        "zsh +c 'sudo true'",
        "bash +ec 'sudo true'",
        "bash +ce 'sudo true'",
        "bash -e +c 'sudo true'",
        "bash +c -e 'sudo true'",
        "bash +c +o posix 'sudo true'",
        "bash +oc posix 'sudo true'",
        "bash -s +c 'sudo true'",
        "bash --norc +c 'sudo true'",
        "bash -norc -c 'sudo true'",
        "bash -rcfile /dev/null -c 'sudo true'",
        "zsh -f +c 'sudo true'",
        "zsh -o errexit +c 'sudo true'",
        "zsh --emulate sh -c 'sudo true'",
        "zsh --emulate sh +c 'sudo true'",
        "zsh --emulate zsh -fc 'sudo true'",
        "zsh --emulate zsh -c 'git push --force origin feat'",
        "zsh +-emulate sh -c 'sudo true'",
        "bash --rcfile -- -c 'sudo true'",
        "bash + -c 'sudo true'",
        "echo 'sudo true' | zsh +",
        "env bash +c 'sudo true'",
        "echo 'sudo true' | { bash +c sh; }",
        "echo 'sudo true' | bash +s x",
        "echo 'sudo true' | bash -norc",
        "echo 'sudo true' | bash -rcfile /dev/null",
    ]);
    env.as_zsh(&[
        "bash +c 'echo a'",
        "bash +ec 'echo a'",
        "bash +c -e 'echo a'",
        "bash +x -c 'echo a'",
        "bash -norc -c 'echo a'",
        "zsh --emulate sh -c 'echo a'",
        "zsh --emulate sh -c 'git status'",
        "echo a | bash +c cat",
        "echo a | zsh --emulate sh -c cat",
    ]);
}

/// A long option with one `-` is one only in bash, and only before the first short option.
/// Everywhere else it is letters, often with a `c`.
///
/// The letters often have an `l` too. A login shell puts the system programs before the
/// stand-ins, so what these would run is a removal in the temporary directory.
#[test]
fn letters_that_look_like_a_long_option() {
    // Issue #330: target the fake HOME/.Trash/saved via relative path `../../.Trash/saved`
    // (HOME is `dir`, cwd is `dir/sandbox/work`; off by one level would NOT match HOME/.Trash).
    let command = "rm -f ../../.Trash/saved";
    let scripts: Vec<String> = [
        "bash +e -rcfile 'CMD'",
        "sh +x -rcfile 'CMD'",
        "bash -ec -rcfile 'CMD'",
        "bash +x -emulate -c 'CMD'",
        "bash -emulate +c 'CMD'",
        "bash +rcfile 'CMD'",
        "zsh +x -rcfile 'CMD'",
        "zsh +rcfile 'CMD'",
        "zsh +x -restricted 'CMD'",
        "zsh -restricted +s 'CMD'",
        "zsh +x -emulate -c 'CMD'",
        "zsh -ec -r -f -emulate 'CMD'",
        "emulate zsh -emulate -c 'CMD'",
        "emulate zsh -c -emulate 'CMD'",
        "emulate zsh -c -rcfile 'CMD'",
        "emulate zsh -rcfile 'CMD'",
        "ksh +oerrexit -c 'CMD'",
        "echo 'CMD' | zsh -help",
        "echo 'CMD' | zsh +help",
        "echo 'CMD' | bash -e -help",
        "echo 'CMD' | bash -s -help",
        "echo 'CMD' | sh -e -help",
        "echo 'CMD' | bash +help",
        "echo 'CMD' | bash +version",
        "echo 'CMD' | ksh -help",
        "echo 'CMD' | ksh +c",
        "echo 'CMD' | zsh -oshinstdin x",
        "echo 'CMD' | zsh -o SH_IN_STDIN x",
        "echo 'CMD' | zsh --shinstdin x",
        "echo 'CMD' | dash -cs :",
    ]
    .iter()
    .map(|s| s.replace("CMD", command))
    .collect();
    let scripts: Vec<&str> = scripts.iter().map(String::as_str).collect();
    let env = Env::new("later-letters");
    env.denied(&scripts);
    env.as_zsh(&[
        "echo a | bash -help | head -1 | wc -l",
        "echo a | bash -norc -c cat",
        "echo a | zsh -oerrexit -c cat",
        "zsh -f -o errexit -c 'echo a'",
    ]);
}

/// Options that contain a `c` or have a value do not make a script.
#[test]
fn shell_with_options_behind_a_pipe() {
    Env::new("later-pipe-options").denied(&[
        "echo 'sudo true' | bash --norc",
        "echo 'sudo true' | bash --noprofile --norc",
        "echo 'sudo true' | bash --rcfile /dev/null",
        "echo 'sudo true' | bash -o pipefail",
        "echo 'sudo true' | bash -eo pipefail",
        "echo 'sudo true' | bash +x",
        "echo 'sudo true' | sh -s x",
        "echo 'sudo true' | sh -es x y",
        "echo 'sudo true' | sh -s -- -x",
        "echo 'sudo true' | sh -",
        "echo 'sudo true' | sh --",
        "echo 'sudo true' | sh /dev/stdin",
        "echo 'sudo true' | sh /dev/fd/0",
        "echo 'sudo true' | bash {--norc,-s}",
        "echo 'sudo true' | {sh,-s}",
        "echo 'sudo true' | { sh -s x; }",
    ]);
}

#[test]
fn block_behind_a_pipe_without_a_shell_that_reads_it() {
    let env = Env::new("later-pipe-allowed");
    std::fs::write(env.sb.work.join("ok.sh"), "echo ok $1\n").unwrap();
    env.as_zsh(&[
        "echo a | { cat; }",
        "echo a | (cat)",
        "echo a | while read x; do sh ok.sh $x; done",
        "echo a | while read x; do sh -e ok.sh $x; done",
        "echo a | while read x; do sh -c 'echo b'; done",
        "echo a | { sh -c 'cat'; }",
        "echo a | { bash --norc -c 'cat'; }",
        "echo a | { bash -o pipefail -c 'cat'; }",
        "echo a | { bash -o pipefail ok.sh b; }",
        "echo a | { sh < ok.sh; }",
        "echo a | { (sh) < ok.sh; }",
        "exec 3< ok.sh; echo a | { sh <&3; }",
        "echo a | { sh <&-; }",
        "echo a | { sh <<< 'echo b'; }",
        "echo a | while read x; do sh <<EOF\necho b\nEOF\ndone",
        "echo a | eval cat",
        "echo a | { eval 'read x; echo $x'; }",
        "echo a | { command -v sh; }",
        "echo a | { x=$(cat); echo $x; }",
        "echo a | { echo sh; }",
        "bash --version | { cat; }",
        "echo a | bash --version",
        "echo a | { bash --version; }",
        "{ sh ok.sh a; } | cat",
    ]);
}

#[test]
fn string_of_emulate() {
    Env::new("later-emulate").denied(&[
        "emulate zsh -c 'sudo true'",
        "emulate sh -c 'git push --force origin feat'",
        "emulate -R zsh -c 'sudo true'",
        "emulate zsh -o extendedglob -c 'sudo true'",
        "emulate zsh +o nomatch -c 'sudo true'",
        "emulate zsh -c -o extendedglob 'sudo true'",
        "emulate zsh -co extendedglob 'sudo true'",
        "emulate zsh -c -- 'sudo true'",
        "emulate zsh -fc 'sudo true'",
        "builtin emulate zsh -c 'sudo true'",
        "f() { emulate zsh -c 'sudo true'; }; f",
        "emulate zsh -c 'emulate sh -c \"sudo true\"'",
        "emulate zsh -c '[[ -n a ]] && sudo true'",
        "eval \"emulate zsh -c 'sudo true'\"",
        "emulate zsh -c 'rm -f \"$TARGET\"'",
        "emulate zsh -c 'cd ../outside'; rm -f victim",
        "emulate {zsh,-c,'sudo true'}",
        "emulate zsh -c '. ./s.sh'",
    ]);
}

#[test]
fn emulate_without_a_guarded_command() {
    let env = Env::new("later-emulate-allowed");
    env.as_zsh(&[
        "emulate zsh -c 'echo a'",
        "emulate sh -c 'x=\"a b\"; for i in $x; do echo $i; done'",
        "emulate zsh -c '[[ -n a ]] && echo b'",
        "emulate zsh -c 'cd ..'; pwd",
        "emulate zsh; echo a",
        "emulate -L zsh; echo a",
        "emulate",
    ]);
    runs(
        &env,
        &["agent", "zsh"],
        &[
            ("emulate zsh -c 'git status'", "RAN git status\n"),
            ("emulate zsh -c 'rm -f old'", "RAN rm -f old\n"),
            ("emulate -L zsh; rm -f old", "RAN rm -f old\n"),
        ],
    );
}

/// `typeset -i` makes rush give the whole command to the shell itself.
#[test]
fn action_of_a_trap() {
    Env::new("later-trap").denied(&[
        "trap 'sudo true' EXIT; typeset -i q=1",
        "trap 'git push --force origin feat' EXIT; typeset -i q=1",
        "trap 'git reset --hard' EXIT INT TERM; typeset -i q=1",
        "trap -- 'sudo true' EXIT; typeset -i q=1",
        "builtin trap 'sudo true' EXIT; typeset -i q=1",
        "trap 'sudo true' 0; typeset -i q=1",
        "trap 'sudo true' DEBUG; true",
        "trap \"sudo true\" EXIT; typeset -i q=1",
        "trap \"sudo rm -rf $TARGET\" EXIT; typeset -i q=1",
        "trap \"rm -rf '$TARGET'; git reset --hard\" EXIT; typeset -i q=1",
        "trap 'rm -rf \"$TARGET\"; sudo true' EXIT; typeset -i q=1",
        "trap '[[ -n a ]] && sudo true' EXIT; typeset -i q=1",
        "trap 'if true; then sudo true; fi' EXIT; typeset -i q=1",
        "trap 'eval \"sudo true\"' EXIT; typeset -i q=1",
        "trap 'trap \"sudo true\" EXIT' INT; typeset -i q=1",
        "trap '{sudo,true}' EXIT; typeset -i q=1",
        "trap '{git,reset,--hard}' EXIT; typeset -i q=1",
        "trap '{rm,-rf,../../.Trash/saved}' EXIT; typeset -i q=1",
        "trap $\"sudo true\" EXIT; typeset -i q=1",
        "trap '. ./s.sh' EXIT; typeset -i q=1",
        "f() { trap 'sudo true' EXIT; }; f; typeset -i q=1",
        "(trap 'sudo true' EXIT); typeset -i q=1",
        "echo $(trap 'sudo true' EXIT); typeset -i q=1",
        "sh -c \"trap 'sudo true' EXIT\"",
        // a protected target that is written out, and one that is not beside it
        "trap 'rm -rf ../../.Trash/saved' EXIT; typeset -i q=1",
        "trap 'rm -rf \"$TARGET\" ../../.Trash/saved' EXIT; typeset -i q=1",
        "trap 'rm -rf ../../.Trash/saved \"$TARGET\"' EXIT; typeset -i q=1",
        // rush runs it: before the commands in front of it, not after them
        "echo first > first; trap 'sudo true' EXIT",
    ]);
}

#[test]
fn nothing_runs_before_a_denied_trap() {
    let env = Env::new("later-trap-first");
    for entry in ["agent", "zsh", "bash", "sh"] {
        let seen = env.run(entry, "echo a > first; trap 'sudo true' EXIT; true");
        assert_eq!(seen.code, Some(126), "{entry}: {}", seen.stderr);
        assert!(!env.sb.work.join("first").exists(), "{entry}");
    }
}

/// That a file is judged as the action of a trap says nothing about the same file when
/// the command reads it itself.
#[test]
fn file_sourced_in_a_trap_and_beside_it() {
    let env = Env::new("later-trap-source");
    let file = |name: &str, text: &str| std::fs::write(env.sb.work.join(name), text).unwrap();
    file("v.sh", "rm -rf \"$TARGET\"\n");
    file("fn.sh", "clean() { rm -rf \"$TARGET\"; }\n");
    file("dyn.sh", "\"$C\" -rf \"$TARGET\"; rm -f old\n");
    file("shell.sh", "sh\n");
    env.denied(&[
        "trap '. ./v.sh' EXIT; . ./v.sh; typeset -i q=1",
        "trap '. ./v.sh' EXIT; eval '. ./v.sh'",
        "trap '. ./fn.sh; clean' EXIT; . ./fn.sh; clean; typeset -i q=1",
        "C=rm; trap '. ./dyn.sh' EXIT; . ./dyn.sh; typeset -i q=1",
        ". ./v.sh; trap '. ./v.sh' EXIT; typeset -i q=1",
        // and with a pipe before one of the two
        "echo 'sudo true' | . ./shell.sh",
        "echo 'sudo true' | { . ./shell.sh; }",
        "echo 'sudo true' | eval '. ./shell.sh'",
        ". ./shell.sh; echo 'sudo true' | . ./shell.sh",
    ]);
    let rm = format!("RAN rm -rf {}\n", env.sb.victim);
    runs(
        &env,
        &["agent", "zsh", "bash", "sh"],
        &[("trap '. ./v.sh' EXIT; typeset -i q=1", &rm)],
    );
}

/// `trap 'rm -rf "$tmp"' EXIT` is common: that its target is not known is no reason to
/// deny it. The stand-in for `rm` shows that the shell ran the action.
#[test]
fn trap_with_a_target_known_only_when_it_runs() {
    let env = Env::new("later-trap-allowed");
    let rm = format!("RAN rm -rf {}\n", env.sb.victim);
    let status = format!("{rm}RAN git status\n");
    let plain = "RAN rm -f old\n";
    runs(
        &env,
        &["agent", "zsh", "bash", "sh"],
        &[
            ("trap 'rm -rf \"$TARGET\"' EXIT; typeset -i q=1", &rm),
            ("trap 'rm -rf $TARGET' EXIT; typeset -i q=1", &rm),
            (
                "trap 'rm -rf \"${TARGET}\"' EXIT INT TERM; typeset -i q=1",
                &rm,
            ),
            ("trap \"rm -rf $TARGET\" EXIT; typeset -i q=1", &rm),
            ("trap \"rm -rf '$TARGET'\" EXIT; typeset -i q=1", &rm),
            ("trap \"rm -rf \\\"$TARGET\\\"\" EXIT; typeset -i q=1", &rm),
            (
                "trap 'command rm -rf \"$TARGET\"' EXIT; typeset -i q=1",
                &rm,
            ),
            (
                "trap '[ -n \"$TARGET\" ] && rm -rf \"$TARGET\"' EXIT; typeset -i q=1",
                &rm,
            ),
            (
                "trap 'if [ -n \"$TARGET\" ]; then rm -rf \"$TARGET\"; fi' EXIT; typeset -i q=1",
                &rm,
            ),
            (
                "trap 'rm -rf \"$TARGET\"; git status' EXIT; typeset -i q=1",
                &status,
            ),
            (
                "trap 'st=$?; rm -rf \"$TARGET\"; exit $st' EXIT; typeset -i q=1",
                &rm,
            ),
            ("(trap 'rm -rf \"$TARGET\"' EXIT); typeset -i q=1", &rm),
            ("sh -c 'trap \"rm -rf \\\"\\$TARGET\\\"\" EXIT; true'", &rm),
            // the name of a command that is not known does not deny the rest
            (
                "e=true; trap '\"$e\" x; rm -rf \"$TARGET\"' EXIT; typeset -i q=1",
                &rm,
            ),
            ("c='rm -f old'; trap \"$c\" EXIT; typeset -i q=1", plain),
            ("trap 'rm -f old' EXIT; typeset -i q=1", plain),
            // a part of the name is not known
            (
                "trap 'rm -f \"../outside/x-$q.log\"' EXIT; typeset -i q=1",
                "RAN rm -f ../outside/x-1.log\n",
            ),
            // the directory of a relative name is not known
            ("trap 'rm -f old' EXIT; cd ..; typeset -i q=1", plain),
        ],
    );
    // only zsh and bash have this syntax
    runs(
        &env,
        &["agent", "zsh", "bash"],
        &[
            (
                "trap '[[ -n $TARGET ]] && rm -rf \"$TARGET\"' EXIT; typeset -i q=1",
                &rm,
            ),
            // rush reads no `<( )`: a removal alone does not deny it
            (
                "trap 'cat <(echo a) >/dev/null; rm -rf \"$TARGET\"' EXIT; typeset -i q=1",
                &rm,
            ),
        ],
    );
}

#[test]
fn trap_without_a_guarded_command() {
    Env::new("later-trap-plain").as_zsh(&[
        "trap 'echo bye' EXIT; echo a",
        "trap 'echo bye' EXIT; typeset -i q=1; echo a",
        "trap '' INT; echo a",
        "trap - EXIT; echo a",
        "trap; echo a",
        "trap 'echo bye' EXIT; trap; trap - EXIT",
        "trap 'echo sudo true' EXIT; typeset -i q=1",
        "f() { echo f; }; trap f EXIT; typeset -i q=1",
        "d=a; trap \"echo $d\" EXIT; typeset -i q=1",
        "x='echo b'; trap \"$x\" EXIT; typeset -i q=1",
    ]);
}

/// As without the trap: to the Trash when rush runs it, and not at all when it cannot.
#[test]
fn trap_with_a_target_outside_the_workspace() {
    let env = Env::new("later-trap-direct");
    let trash = env.fx.dir.join("trash");
    std::fs::create_dir_all(&trash).unwrap();
    for action in ["rm -f ../outside/victim", "rm -f \"$TARGET\""] {
        for entry in ["zsh", "bash", "sh"] {
            std::fs::write(&env.sb.victim, "keep").unwrap();
            let run = |rest: &str| {
                let mut c = env.sb.command(RUSH);
                c.arg0(entry)
                    .args(["-c", &format!("trap '{action}' EXIT; {rest}")]);
                Env::output(c)
            };
            // Issue #330: non-protected targets in `trap` run directly via stand-in `rm` (no trash).
            let seen = run("true");
            assert_eq!(seen.code, Some(0), "{entry}: {action}: {}", seen.stderr);
            assert!(!seen.stderr.contains("trash"), "{entry}: {}", seen.stderr);
            assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 0);
            let _ = std::fs::remove_file(env.sb.stand_ins.dir().join("ran.log"));
        }
    }
    // Protected target in `trap` handed over to another shell is still denied (126).
    for entry in ["zsh", "bash", "sh"] {
        let mut c = env.sb.command(RUSH);
        c.arg0(entry)
            .args(["-c", "trap 'rm -f ../../.Trash/saved' EXIT; typeset -i q=1"]);
        let seen = Env::output(c);
        assert_eq!(seen.code, Some(126), "{entry}: {}", seen.stderr);
    }
}

#[test]
fn words_of_a_brace() {
    Env::new("later-brace").denied(&[
        "bash -c 'git push {--force,origin} feat'",
        "bash -c 'git push {origin,--force} feat'",
        "bash -c 'git reset --{hard,quiet}'",
        "bash -c 'git {reset,--hard}'",
        "bash -c 'env git push {--force,origin} feat'",
        "bash -c 'git push {{--force,-v},origin} feat'",
        "bash -c 'git push -{e..g} origin feat'",
        "git push {--force,origin} feat; typeset -i q=1",
        "git push {--force,origin} feat",
        "eval 'git push {--force,origin} feat'",
        "emulate zsh -c 'git push {--force,origin} feat'",
        "trap 'git push {--force,origin} feat' EXIT; typeset -i q=1",
        "repeat 1 git push {--force,origin} feat",
        "coproc env {sudo,true}",
    ]);
}

#[test]
fn braces_without_a_guarded_form() {
    let env = Env::new("later-brace-allowed");
    env.as_zsh(&[
        "bash -c 'echo {a,b}'",
        "echo {a,b}{1..3}",
        "echo {1..2000} | wc -w",
        "echo '{sudo,true}'",
        "bash -c 'echo {--force,origin}'",
    ]);
    runs(
        &env,
        &["agent", "zsh", "bash", "sh"],
        &[
            (
                "bash -c 'git push origin {a,b}'",
                "RAN git push origin a b\n",
            ),
            ("bash -c 'git add {a,b}.txt'", "RAN git add a.txt b.txt\n"),
            (
                "bash -c 'git log \"--{hard,x}\"'",
                "RAN git log --{hard,x}\n",
            ),
        ],
    );
}

/// What stays unchecked (docs/issues/033): common commands that must not be denied.
#[test]
fn names_that_xargs_adds_are_not_a_reason_to_deny() {
    let env = Env::new("later-xargs");
    runs(
        &env,
        &["agent", "zsh", "bash", "sh"],
        &[
            (
                "echo feat | xargs git branch -d",
                "RAN git branch -d feat\n",
            ),
            ("echo a.txt | xargs git add", "RAN git add a.txt\n"),
        ],
    );
}

/// Outside a Git workspace, a `trap` with an unknown removal target (alone or mixed
/// with a literal target) must remain `Runtime`: denied when handed over to another
/// shell or inside `sh -c`, while rush itself can still run it and check at runtime.
#[test]
fn trap_unknown_target_outside_git_denies_on_handover() {
    let env = Env::new("later-trap-nongit");
    let non_git = env.fx.dir.join("sandbox/outside");
    assert!(!non_git.join(".git").exists());

    let run_in = |dir: &std::path::Path, entry: &str, script: &str| {
        let mut c = env.sb.command(RUSH);
        c.current_dir(dir);
        if entry == "agent" {
            let snapshot = env.fx.dir.join("shell-snapshots/snapshot-zsh-1-r.sh");
            c.arg("--agent-prefix").arg(common::zsh::invocation(
                &snapshot,
                script,
                &env.fx.dir.join("cwd-out"),
            ));
        } else {
            c.arg0(entry).args(["-c", script]);
        }
        c.env("SHELL", "/bin/zsh");
        let seen = Env::output(c);
        let log = env.sb.stand_ins.log();
        let _ = std::fs::remove_file(env.sb.stand_ins.dir().join("ran.log"));
        (seen, log)
    };

    // Outside a Git repo: handing over to another shell or `sh -c` must deny unknown
    // and mixed (unknown + literal) targets in `trap`.
    let must_deny = [
        "trap 'rm -rf \"$TARGET\"' EXIT; typeset -i q=1",
        "trap 'rm -rf $TARGET' EXIT; typeset -i q=1",
        "trap 'rm -f *.tmp' EXIT; typeset -i q=1",
        "trap 'rm -f old' EXIT; cd ..; typeset -i q=1",
        "trap 'rm -rf \"$TARGET\" safe.txt' EXIT; typeset -i q=1",
        "trap 'rm -rf safe.txt \"$TARGET\"' EXIT; typeset -i q=1",
        "trap 'rm -rf safe.txt *.tmp' EXIT; typeset -i q=1",
        "trap 'rm -rf \"$TARGET\" ../../.Trash/saved' EXIT; typeset -i q=1",
        "trap 'rm -rf ../../.Trash/saved \"$TARGET\"' EXIT; typeset -i q=1",
        "sh -c 'trap \"rm -rf \\\"\\$TARGET\\\"\" EXIT; true'",
        "sh -c 'trap \"rm -rf safe.txt \\\"\\$TARGET\\\"\" EXIT; true'",
        // Protected literal mixed with unknown is denied even when rush could run it.
        "trap 'rm -rf \"$TARGET\" ../../.Trash/saved' EXIT; true",
    ];
    for script in must_deny {
        for entry in ["agent", "zsh", "bash", "sh"] {
            let (seen, log) = run_in(&non_git, entry, script);
            assert_eq!(
                seen.code,
                Some(126),
                "non-git {entry}: {script}: {:?} ran {log:?}",
                seen.stderr
            );
            assert!(
                seen.stderr.starts_with("rush: guard: not run: "),
                "non-git {entry}: {script}: {:?}",
                seen.stderr
            );
            assert!(log.is_empty(), "non-git {entry}: {script}: ran {log:?}");
        }
    }

    // Outside a Git repo: rush itself still runs unknown/mixed traps (checking at runtime),
    // and pure literal non-protected targets still work on handover.
    let rm = format!("RAN rm -rf {}\n", env.sb.victim);
    let rm_mixed = format!("RAN rm -rf safe.txt {}\n", env.sb.victim);
    for (script, want) in [
        ("trap 'rm -rf \"$TARGET\"' EXIT; true", rm.as_str()),
        (
            "trap 'rm -rf safe.txt \"$TARGET\"' EXIT; true",
            rm_mixed.as_str(),
        ),
        (
            "trap 'rm -f safe.txt' EXIT; typeset -i q=1",
            "RAN rm -f safe.txt\n",
        ),
    ] {
        for entry in ["agent", "zsh", "bash", "sh"] {
            let (seen, log) = run_in(&non_git, entry, script);
            assert_eq!(
                seen.code,
                Some(0),
                "non-git allow {entry}: {script}: {:?}",
                seen.stderr
            );
            assert_eq!(log, want, "non-git allow {entry}: {script}");
        }
    }

    // Inside a Git repo: mixed unknown + literal safe target stays allowed on handover.
    for entry in ["agent", "zsh", "bash", "sh"] {
        let (seen, log) = run_in(
            &env.sb.work,
            entry,
            "trap 'rm -rf safe.txt \"$TARGET\"' EXIT; typeset -i q=1",
        );
        assert_eq!(seen.code, Some(0), "git mixed {entry}: {:?}", seen.stderr);
        assert_eq!(log, rm_mixed, "git mixed {entry}");
    }
    env.sb.assert_victim_kept();
}

/// Issue #330: Inside a Git workspace, a `trap` whose `rm` flags come from a variable
/// (`$F`, `"$A"`, `$OPTS`) before `--` may be recursive at runtime, so a literal target
/// that contains a Git root (or `$HOME`) must still be denied before handover.
#[test]
fn trap_with_variable_rm_flags_denies_protected_parent_dir() {
    let env = Env::new("later-trap-var-flags");
    let repos = env.fx.dir.join("Repos");
    let proj_git = repos.join("proj/.git");
    let clean = env.fx.dir.join("clean_dir");
    std::fs::create_dir_all(&proj_git).unwrap();
    std::fs::create_dir_all(&clean).unwrap();

    let repos_s = repos.display();
    let clean_s = clean.display();

    let must_deny = [
        format!("trap 'rm $F {repos_s}' EXIT; F=-rf; typeset -i q=1"),
        format!("trap 'rm \"$A\" {repos_s}' EXIT; A=-rf; typeset -i q=1"),
        format!("trap 'rm $OPTS {repos_s}' EXIT; OPTS=-rf; typeset -i q=1"),
        format!("trap 'rm -f $F {repos_s}' EXIT; F=-r; typeset -i q=1"),
        format!("trap \"rm \\$F {repos_s}\" EXIT; F=-rf; typeset -i q=1"),
        // Non-handover path: denied before anything runs, stand-in never executes.
        format!("trap 'rm $F {repos_s}' EXIT; F=-rf; true"),
    ];
    for script in &must_deny {
        for entry in ["agent", "bash"] {
            let (code, log, stderr) = ran(&env, entry, script);
            assert_eq!(code, Some(126), "{entry}: {script}: {stderr:?} ran {log:?}");
            assert!(
                stderr.starts_with("rush: guard: not run: "),
                "{entry}: {script}: {stderr:?}"
            );
            assert!(
                stderr.contains("contains Git root"),
                "{entry}: {script}: expected 'contains Git root' in {stderr:?}"
            );
            assert!(log.is_empty(), "{entry}: {script}: ran {log:?}");
        }
    }

    // A clean outside directory (no Git root, not containing HOME) stays allowed.
    let safe_script = format!("trap 'rm $F {clean_s}' EXIT; F=-rf; typeset -i q=1");
    for entry in ["agent", "bash"] {
        let (code, log, stderr) = ran(&env, entry, &safe_script);
        assert_eq!(code, Some(0), "{entry}: {safe_script}: {stderr:?}");
        assert_eq!(log, format!("RAN rm -rf {clean_s}\n"), "{entry}");
    }

    assert!(proj_git.exists());
    env.sb.assert_victim_kept();
}

/// Inside a `trap`, unambiguous GNU `rm` prefixes of `--recursive` (`--r` through
/// `--recursiv`) must be treated as recursive before `--`.
#[test]
fn trap_recursive_long_option_prefixes_deny_protected_parent_dir() {
    let env = Env::new("later-trap-rec-prefixes");
    let repos = env.fx.dir.join("Repos");
    let proj_git = repos.join("proj/.git");
    let clean = env.fx.dir.join("clean_dir");
    std::fs::create_dir_all(&proj_git).unwrap();
    std::fs::create_dir_all(&clean).unwrap();

    for flag in [
        "--r",
        "--re",
        "--rec",
        "--recu",
        "--recur",
        "--recurs",
        "--recursi",
        "--recursiv",
        "--recursive",
    ] {
        let script = format!("trap 'rm {flag} {}' EXIT; typeset -i q=1", repos.display());
        for entry in ["agent", "bash"] {
            let (code, log, stderr) = ran(&env, entry, &script);
            assert_eq!(code, Some(126), "{entry}: {script}: {stderr:?} ran {log:?}");
            assert!(
                stderr.contains("contains Git root"),
                "{entry}: {script}: expected 'contains Git root' in {stderr:?}"
            );
            assert!(log.is_empty(), "{entry}: {script}: ran {log:?}");
        }
    }

    // After `--`, `--r` is a path operand, not a recursive flag.
    let safe_script = format!("trap 'rm -- --r {}' EXIT; typeset -i q=1", clean.display());
    for entry in ["agent", "bash"] {
        let (code, log, stderr) = ran(&env, entry, &safe_script);
        assert_eq!(code, Some(0), "{entry}: {safe_script}: {stderr:?}");
        assert!(log.contains("RAN rm -- --r"), "{entry}: log={log:?}");
    }

    assert!(proj_git.exists());
    env.sb.assert_victim_kept();
}
