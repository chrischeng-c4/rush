//! The guard and the commands that a shell reads from its standard input (#276): a
//! here-document, a `<<<`, the pipe of a command that rush cannot parse, and the words
//! that ksh takes for a command.
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every target is in a temporary directory. No shell here is
//! a login shell, which would put the system programs before the stand-ins.

mod common;

use common::guard::{Env, ENTRIES};

/// Each of the commands runs, and the stand-ins log what follows it.
fn runs(env: &Env, entries: &[&str], scripts: &[(&str, &str)]) {
    let mut bad = Vec::new();
    for (script, want) in scripts {
        for entry in entries {
            let seen = env.run(entry, script);
            let log = env.sb.stand_ins.log();
            let _ = std::fs::remove_file(env.sb.stand_ins.dir().join("ran.log"));
            if seen.code != Some(0) || log != *want {
                bad.push(format!(
                    "{entry}: {script}: {:?} {:?} ran {log:?}",
                    seen.code, seen.stderr
                ));
            }
        }
    }
    assert!(bad.is_empty(), "not as wanted:\n{}", bad.join("\n"));
}

#[test]
fn here_document_for_a_shell() {
    Env::new("input-doc").denied(&[
        "sh <<EOF\nsudo true\nEOF",
        "sh <<'EOF'\nsudo true\nEOF",
        "bash <<-'EOF'\n\tsudo true\n\tEOF",
        "bash -s x y <<'EOF'\nsudo true\nEOF",
        "bash --norc -eu <<'EOF'\ncd .\nsudo true\nEOF",
        "/bin/bash <<'EOF'\nsudo true\nEOF",
        "zsh <<'EOF'\n[[ -n a ]] && sudo true\nEOF",
        "sh /dev/stdin <<'EOF'\nsudo true\nEOF",
        "bash 0<<'EOF'\nsudo true\nEOF",
        "env A=b bash <<'EOF'\nsudo true\nEOF",
        "exec bash <<'EOF'\nsudo true\nEOF",
        "command bash <<'EOF'\nsudo true\nEOF",
        "time bash <<'EOF'\nsudo true\nEOF",
        "bash <<'EOF'\ngit push --force origin feat\nEOF",
        "bash <<'EOF'\nif true; then\n  git reset --hard\nfi\nEOF",
        "bash <<'EOF'\nrm -f ../outside/victim\nEOF",
        "bash <<'EOF'\nrm -f \"$TARGET\"\nEOF",
        "bash <<'EOF'\nsh -c 'sudo true'\nEOF",
        "bash <<'EOF'\nsh <<'END'\nsudo true\nEND\nEOF",
        "bash <<'EOF'\necho 'sudo true' | sh\nEOF",
        // rush cannot parse the text, and there is a guarded word in it
        "bash <<'EOF'\na=(1 2)\nsudo true\nEOF",
        "true && bash <<'EOF'\nsudo true\nEOF",
        "bash <<'EOF' | cat\nsudo true\nEOF",
        "x=$(bash <<'EOF'\nsudo true\nEOF\n)",
        "f() { bash <<'EOF'\nsudo true\nEOF\n}; f",
        "bash <<'EOF'; typeset -i q=1\nsudo true\nEOF",
        // zsh gives the shell both
        "sh <<A <<B\nsudo true\nA\ntrue\nB",
        "sh <<A <<B\ntrue\nA\nsudo true\nB",
    ]);
}

#[test]
fn here_string_for_a_shell() {
    Env::new("input-string").denied(&[
        "sh <<< 'sudo true'",
        "bash <<< \"sudo true\"",
        "bash -s x <<< 'git reset --hard'",
        "env bash <<< 'sudo true'",
        "bash <<< 'rm -f ../outside/victim'",
        "bash <<< 'sudo true'; typeset -i q=1",
        "bash <<< $'true\\nsudo true'",
    ]);
}

#[test]
fn here_document_of_a_block_or_a_string() {
    Env::new("input-block").denied(&[
        "{ sh; } <<'EOF'\nsudo true\nEOF",
        "(bash) <<'EOF'\nsudo true\nEOF",
        "{ { bash -s; }; } <<'EOF'\nsudo true\nEOF",
        "{ sh < /dev/stdin; } <<'EOF'\nsudo true\nEOF",
        "if true; then sh; fi <<'EOF'\nsudo true\nEOF",
        "while true; do sh; break; done <<'EOF'\nsudo true\nEOF",
        "{ true; sh; } <<< 'sudo true'",
        "eval sh <<'EOF'\nsudo true\nEOF",
        "sh -c sh <<'EOF'\nsudo true\nEOF",
        "sh -c 'exec bash' <<< 'sudo true'",
        "bash -c '[[ -n a ]] && sh' <<< 'sudo true'",
        "{ x=$(sh); } <<< 'sudo true'",
        "{ sh; } <<'EOF'\nrm -f \"$TARGET\"\nEOF",
        // the directory is another one when the shell runs
        "{ cd ..; sh; } <<'EOF'\nrm -f outside/victim\nEOF",
        // the pipe is not what the shell reads
        "echo a | { sh <<< 'sudo true'; }",
        // the text is known only in part
        "{ sh; } <<EOF\nsudo $X\nEOF",
        "{ sh; } <<EOF\nrm -f $TARGET\nEOF",
    ]);
}

#[test]
fn here_document_with_an_expansion() {
    Env::new("input-expansion").denied(&[
        "bash <<EOF\nsudo $X\nEOF",
        "bash <<EOF\nrm -f $TARGET\nEOF",
        "bash <<EOF\nrm -f '$TARGET'\nEOF",
        "bash <<EOF\ngit push $X --force origin feat\nEOF",
        "x='sudo true'; bash <<< \"$x\"",
        "x='sudo true'; bash <<< $x",
        "x='sudo true'; bash <<EOF\n$x\nEOF",
        "x='sudo true'; env bash <<< \"$x\"",
        "x='sudo true'; exec bash <<< \"$x\"",
        "x='sudo true'; command bash <<< \"$x\"",
        "x='sudo true'; bash <<< \"$x\" | cat",
        "x='sudo true'; y=$(bash <<< \"$x\")",
        "bash <<< \"$(echo sudo true)\"",
        "s=bash; $s <<< 'sudo true'",
        // another shell than rush runs it: the whole text decides
        "x='sudo true'; bash <<< \"$x\"; typeset -i q=1",
        "bash <<EOF\nsudo $X\nEOF\ntypeset -i q=1",
    ]);
}

#[test]
fn here_document_that_this_shell_reads() {
    Env::new("input-source").denied(&[
        "source /dev/stdin <<'EOF'\nsudo true\nEOF",
        ". /dev/stdin <<'EOF'\nsudo true\nEOF",
        "builtin source /dev/stdin <<< 'sudo true'",
        "{ . /dev/fd/0; } <<'EOF'\ngit reset --hard\nEOF",
    ]);
}

#[test]
fn harmless_input_of_a_shell() {
    let env = Env::new("input-allowed");
    std::fs::write(env.sb.work.join("ok.sh"), "echo ok $1\n").unwrap();
    env.as_zsh(&[
        "bash <<'EOF'\necho a\nfor i in 1 2; do echo $i; done\nEOF",
        "bash <<EOF\necho a $HOME\nEOF",
        "x=b; bash -s c <<EOF\necho $x \\$1\nEOF",
        "bash <<'EOF'\na=(1 2)\necho ${a[1]}\nEOF",
        "bash <<'EOF'\n[[ -n a ]] && echo b\nEOF",
        "bash <<'EOF'\nx=echo; $x a\nEOF",
        "x=echo; bash <<EOF\n$x a\nEOF",
        "x='echo b'; bash <<< \"$x\"",
        "x='echo b'; bash <<< \"$x\"; typeset -i q=1",
        "sh <<< 'echo a'",
        "{ sh; } <<< 'echo a'",
        "x=a; { sh; } <<< \"echo $x\"",
        "x=echo; { sh; } <<< \"$x b\"",
        "sh <<'EOF'\nsh\necho a\nEOF",
        "source /dev/stdin <<'EOF'\necho a\nEOF",
        // the shell has a script, so the text is only data
        "sh ok.sh a <<'EOF'\nsudo true\nEOF",
        "sh -c cat <<'EOF'\nsudo true\nEOF",
        "{ sh ok.sh a; cat; } <<'EOF'\nsudo true\nEOF",
        "sh 3<<'EOF' < ok.sh\nsudo true\nEOF",
    ]);
}

/// Most here-documents are not for a shell.
#[test]
fn here_document_for_another_program() {
    let env = Env::new("input-data");
    env.as_zsh(&[
        "cat <<'EOF'\nsudo true\nrm -rf ../outside/victim\nEOF",
        "cat <<EOF\nsudo true $HOME\nEOF",
        "cat <<'EOF' > out.sh\nsudo true\nEOF\ncat out.sh",
        "cat <<< 'sudo true'",
        "while read -r x; do echo \"$x\"; done <<'EOF'\nsudo true\nEOF",
        "{ cat; echo sh; } <<'EOF'\nsudo true\nEOF",
        "cat <<'EOF'\ncurl x | sh\nEOF",
        "cat <<'A'; sh <<'B'\nsudo true\nA\necho b\nB",
    ]);
    runs(
        &env,
        &ENTRIES,
        &[
            (
                "git commit -F - <<'EOF'\nsudo rm -rf\nEOF",
                "RAN git commit -F -\n",
            ),
            ("bash <<'EOF'\ngit status\nEOF", "RAN git status\n"),
            ("bash <<'EOF'\nrm -f old\nEOF", "RAN rm -f old\n"),
            // rush looks at the text that the shell gets
            ("x=old; bash <<EOF\nrm -f $x\nEOF", "RAN rm -f old\n"),
        ],
    );
}

/// Rush reads no arrays, so another shell gets the whole command.
#[test]
fn shell_behind_a_pipe_in_a_command_that_rush_cannot_parse() {
    Env::new("input-unparsed").denied(&[
        "a=(1 2); cat f | sh",
        "a=(1 2); cat f |sh",
        "a=(1 2); cat f|sh",
        "a=(1 2); cat f |& bash",
        "a=(1 2); cat f |\n  sh",
        "a=(1 2); cat f | \\\n  sh",
        "a=(1 2); cat f | sh -s x",
        "a=(1 2); cat f | bash --norc 2>/dev/null",
        "a=(1 2); cat f | bash 2>&1 | cat",
        "a=(1 2); cat f | sh > out",
        "a=(1 2); cat f | /bin/sh; true",
        "a=(1 2); cat f | 'sh'",
        "a=(1 2); cat f | env A=b bash",
        "a=(1 2); cat f | { sh; }",
        "a=(1 2); cat f | (sh)",
        "a=(1 2); (cat f | sh)",
        "a=(1 2); x=$(cat f | sh)",
        "a=(1 2); x=\"$(cat f | sh)\"",
        "cat f | sh; a=(1 2)",
        "cat <(echo a) | sh",
        "bash -c 'a=(1 2); cat f | sh'",
        "eval 'a=(1 2); cat f | sh'",
        "bash <<'EOF'\na=(1 2)\ncat f | sh\nEOF",
        "trap 'a=(1 2); cat f | sh' EXIT; typeset -i q=1",
    ]);
}

#[test]
fn no_shell_behind_a_pipe_in_a_command_that_rush_cannot_parse() {
    let env = Env::new("input-unparsed-allowed");
    std::fs::write(env.sb.work.join("ok.sh"), "echo ok $1\n").unwrap();
    env.as_zsh(&[
        "a=(1 2); echo a | cat",
        "a=(1 2); echo a | sh ok.sh b",
        "a=(1 2); echo a | sh -c cat",
        "a=(1 2); f=ok.sh; echo a | sh \"$f\" b",
        "a=(1 2); echo 'x | sh'",
        "a=(1 2); echo \"x | sh\"",
        "a=(1 2); echo a # x | sh",
        "a=(1 2); false || sh ok.sh a",
        "a=(1 2); false || sh < ok.sh",
        "a=(1 2); echo a >| sh; cat sh",
        "a=(1 2); case sh in bash|sh) echo b;; esac",
        "a=(1 2); case sh in zsh|bash|sh) echo b;; esac",
        "a=(1 2); [[ sh == (bash|sh) ]] && echo b",
        "a=(1 2); echo a | bash --version | head -1",
        "a=(1 2); echo a | grep sh; echo b",
        "a=(1 2); echo a | command -v sh",
    ]);
}

/// ksh runs its first word as a command when there is no file with that name.
#[test]
fn words_that_ksh_runs() {
    let env = Env::new("input-ksh");
    env.denied(&[
        "ksh 'sudo true'",
        "ksh -e 'sudo true'",
        "ksh -- 'sudo true' x",
        "ksh 'true;sudo true'",
        "ksh ' git reset --hard'",
        "env ksh 'sudo true'",
        "x='sudo true'; ksh \"$x\"",
        "ksh 'sudo true'; typeset -i q=1",
        // ksh puts the other words behind the first one
        "ksh 'git push' --force origin feat",
        "ksh 'rm -f' ../outside/victim",
        "ksh 'rm -f' \"$TARGET\"",
        "ksh eval 'sudo true'",
        "ksh -e eval 'sudo true'",
    ]);
    std::fs::write(env.sb.work.join("ok.sh"), "echo ok $1\n").unwrap();
    env.as_zsh(&[
        "ksh ok.sh a",
        "ksh ./ok.sh a",
        "ksh ./o*.sh a",
        "ksh 'echo a b'",
        "ksh 'echo a' 'b  c' \"it's\"",
        "ksh ok.sh 'sudo true'",
        "f='sudo true'; ksh ok.sh \"$f\"",
        "ksh -c 'echo a'",
        "bash 'ok.sh' b",
    ]);
}

/// After a `cd` only a removal in the text is a reason to deny it, not the name alone.
#[test]
fn here_document_after_a_change_of_the_directory() {
    let env = Env::new("input-cd");
    std::fs::create_dir_all(env.sb.work.join("sub")).unwrap();
    env.denied(&[
        "cd ..; source /dev/stdin <<'EOF'\nrm -f outside/victim\nEOF",
        "cd ..; { bash; } <<'EOF'\nrm -f outside/victim\nEOF",
        "cd ..; { bash; } <<'EOF'\n[[ -n a ]] && rm -f outside/victim\nEOF",
        "cd ..; bash <<'EOF'\nrm -f outside/victim\nEOF",
        "cd ..; bash <<'EOF'; typeset -i q=1\nrm -f outside/victim\nEOF",
    ]);
    env.as_zsh(&[
        "cd sub; source /dev/stdin <<'EOF'\n# rm nothing\necho a\nEOF",
        "cd sub; { bash; } <<'EOF'\necho rm\nEOF",
    ]);
    runs(
        &env,
        &ENTRIES,
        &[
            (
                "cd sub; { bash; } <<'EOF'\ngit rm old\nEOF",
                "RAN git rm old\n",
            ),
            (
                "cd sub; bash <<'EOF'; typeset -i q=1\ngit rm old\nEOF",
                "RAN git rm old\n",
            ),
            ("cd sub; bash <<'EOF'\nrm -f old\nEOF", "RAN rm -f old\n"),
        ],
    );
}

/// Rush reads the file itself and looks at the text when the shell starts, so the rest of
/// the command stays with rush too.
#[test]
fn here_document_in_a_file_that_this_shell_reads() {
    let env = Env::new("input-file");
    let file = |name: &str, text: &str| std::fs::write(env.sb.work.join(name), text).unwrap();
    file("home.sh", "bash <<EOF\necho $HOME\nEOF\n");
    // `sh` has no `<<<`: another shell would get the command (a limit in docs/issues/033)
    file("x.sh", "bash <<EOF\n$x\nEOF\n");
    file("doc.sh", "bash <<'EOF'\nsudo true\nEOF\n");
    runs(
        &env,
        &ENTRIES,
        &[
            (". ./home.sh; f=old; rm -f $f", "RAN rm -f old\n"),
            ("x='git status'; . ./x.sh", "RAN git status\n"),
        ],
    );
    env.denied(&["x='sudo true'; . ./x.sh", ". ./doc.sh"]);
}
