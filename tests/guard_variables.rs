//! The guard and words that come from a variable (#298): the other value of
//! `${NAME:-word}`, a value that the command itself gives a variable, and a removal in a
//! command string after a change of the directory.
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every target is in a temporary directory. No shell here is
//! a login shell, which would put the system programs before the stand-ins.

mod common;

use common::guard::{runs, Env, ENTRIES};

/// Rush does not run `typeset -i`, so another shell gets the whole command, and no check
/// of the expanded words follows.
fn handed_over(scripts: &[&str]) -> Vec<String> {
    let more = |s: &&str| format!("{s}\ntypeset -i q=1");
    scripts.iter().map(more).collect()
}

fn denied_when_handed_over(env: &Env, scripts: &[&str]) {
    let scripts = handed_over(scripts);
    env.denied(&scripts.iter().map(String::as_str).collect::<Vec<_>>());
}

const NAMES: &[&str] = &[
    "\"${SUDO:-sudo}\" true",
    "${SUDO-sudo} true",
    "\"${SUDO:=sudo}\" true",
    "${SUDO=sudo} true",
    "S=1; \"${S:+sudo}\" true",
    "S=1; ${S+sudo} true",
    "\"${SUDO:-\"sudo\"}\" true",
    "${SUDO:-'sudo'} true",
    "\"${A:-${SUDO:-sudo}}\" true",
    "\"${A-${SUDO-sudo}}\" true",
    "${SUDO:-su}do true",
    "\"${RM:-rm}\" -f \"$HOME/.Trash/saved\"",
    "\"${RM:-rm}\" -f ../../.Trash/saved",
    "\"${GIT:-git}\" push --force origin feat",
    "env A=b \"${SUDO:-sudo}\" true",
    "command \"${SUDO:-sudo}\" true",
];

/// Rush reads these in another way than bash, or does not run the program itself.
const MORE_NAMES: &[&str] = &[
    "${SUDO:-sudo true}",
    "echo true | xargs \"${SUDO:-sudo}\"",
    "x=$(\"${SUDO:-sudo}\" true)",
    "f() { \"${SUDO:-sudo}\" \"$@\"; }; f true",
];

#[test]
fn name_from_the_other_value_of_a_variable() {
    let env = Env::new("variables-name");
    denied_when_handed_over(&env, NAMES);
    denied_when_handed_over(&env, MORE_NAMES);
}

#[test]
fn name_from_the_other_value_when_rush_runs_it() {
    Env::new("variables-name-rush").denied(NAMES);
}

#[test]
fn name_from_the_other_value_in_a_string_or_an_input() {
    let env = Env::new("variables-string");
    env.denied(&[
        "sh -c '\"${SUDO:-sudo}\" true'",
        "bash -c '${SUDO-sudo} true'",
        "bash <<'EOF'\n\"${SUDO:-sudo}\" true\nEOF",
        "bash <<< '${SUDO-sudo} true'",
    ]);
    denied_when_handed_over(&env, &["eval '\"${SUDO:-sudo}\" true'"]);
}

/// Only the text is there to look at.
#[test]
fn other_value_in_a_command_that_rush_cannot_parse() {
    Env::new("variables-unparsed").denied(&[
        "a=(1 2); \"${SUDO:-sudo}\" true",
        "a=(1 2); ${SUDO-sudo} true",
        "a=(1 2); \"${SUDO:-\"sudo\"}\" true",
        "a=(1 2); ${a[3]-sudo} true",
        "a=(1 2); ${a[3]:-sudo} true",
        "a=(1 2); ${a[$X]:-sudo} true",
        "a=(1 2); \"${${SUDO:-sudo}}\" true",
        "a=(1 2); \"${${SUDO}:-sudo}\" true",
        "a=(1 2); \"${(L)SUDO:-sudo}\" true",
        "a=(1 2); git reset ${M:---hard}",
        "a=(1 2); git reset ${M---hard}",
        "a=(1 2); git push ${F:--f} origin feat",
        "sh -c 'a=(1 2); \"${SUDO:-sudo}\" true'",
    ]);
}

#[test]
fn arguments_from_a_variable_of_the_command() {
    let env = Env::new("variables-arguments");
    denied_when_handed_over(
        &env,
        &[
            "A='push --force'; git $A",
            "A='push --force'; git ${A} origin feat",
            "export A='push --force'; git $A",
            "typeset A='push --force'; git $A",
            "f() { local A=--hard; git reset $A; }; f",
            "A=-delete; find . -name none $A",
            "A=--hard; git reset \"$A\"",
            "A=--ha; git reset ${A}rd",
            "A=push; B=--force; git $A $B origin feat",
            // each value of a name counts
            "A=push; A=fetch; B=x; B=--force; git $A $B",
            "for A in status 'push --force'; do git $A; done",
            ": \"${A:=--force}\"; git push $A origin feat",
            "A=:feat; git push origin \"$A\"",
            "A=+feat; git push origin \"$A\"",
            "A=feat; git push origin \":$A\"",
            "A=DELETE; gh api -X $A repos/a/b",
            "A=rm; echo x | xargs $A",
            "A='push --force'; x=$(git $A)",
            "if true; then A='push --force'; fi; { git $A; }",
        ],
    );
    env.denied(&[
        "A='push --force' sh -c 'git $A'",
        "export A='push --force'; bash -c 'git $A'",
        "bash -c 'A=\"push --force\"; git $A'",
        "bash <<'EOF'\nA='push --force'\ngit $A\nEOF",
    ]);
}

#[test]
fn arguments_from_the_other_value_of_a_variable() {
    let env = Env::new("variables-other-value");
    denied_when_handed_over(
        &env,
        &[
            "git reset ${MODE:---hard}",
            "git reset \"${MODE---hard}\"",
            "git push ${F:--f} origin feat",
            "F=1; git push ${F:+--force} origin feat",
            "git ${A:-push --force}",
            "find . -name none ${A:--delete}",
        ],
    );
    env.denied(&["bash -c 'git reset ${MODE:---hard}'"]);
}

/// `:=` gives a value in a test and in arithmetic too.
#[test]
fn value_assigned_in_a_test_or_in_arithmetic() {
    denied_when_handed_over(
        &Env::new("variables-assign"),
        &[
            "[[ -n ${A:=--force} ]]; git push $A origin feat",
            ": $(( ${A:=--force} )); git push $A origin feat",
            "case x in ${A:=--force}) ;; esac; git push $A origin feat",
            "cat <<E\n${A:=--force}\nE\ngit push $A origin feat",
        ],
    );
}

/// Each level of strings multiplies the combinations. All of them have one limit.
#[test]
fn nested_strings_end_at_the_limit() {
    let env = Env::new("variables-limit");
    let values: Vec<String> = (0..8).map(|n| format!("'sh -c \"$A\" {n}'")).collect();
    // words of a guarded command, without which the limit is no reason to deny
    let script = format!(
        "for A in git push --force {}; do sh -c \"$A\"; done; typeset -i q=1",
        values.join(" ")
    );
    for entry in ENTRIES {
        let seen = env.run(entry, &script);
        assert_eq!(seen.code, Some(126), "{entry}: {}", seen.stderr);
        assert!(
            seen.stderr.contains("combinations"),
            "{entry}: {}",
            seen.stderr
        );
        assert_eq!(env.sb.stand_ins.log(), "", "{entry}");
    }
}

/// As for a removal that is written behind the `cd` itself.
#[test]
fn removal_in_a_string_after_a_change_of_the_directory() {
    let env = Env::new("variables-cd");
    let scripts = [
        "cd ..; sh -c 'rm -f ../.Trash/saved'",
        "cd .. && eval 'rm -f ../.Trash/saved'",
        "cd ..; bash -c '[[ -n a ]] && rm -f ../.Trash/saved'",
        "cd ..; sh -c 'sh -c \"rm -f ../.Trash/saved\"'",
        "cd ..; env A=b sh -c 'rm -f ../.Trash/saved'",
        "cd ..; { bash; } <<'EOF'\nsh -c 'rm -f ../.Trash/saved'\nEOF",
        "cd ..; bash <<'EOF'\nsh -c 'rm -f ../.Trash/saved'\nEOF",
    ];
    denied_when_handed_over(&env, &scripts);
    env.denied(&scripts);
    // another shell always runs an `eval`
    env.denied(&[
        "eval 'cd ..'; sh -c 'rm -f ../.Trash/saved'",
        "d=..; eval \"cd $d\"; sh -c 'rm -f ../.Trash/saved'",
        "emulate zsh -c 'cd ..; sh -c \"rm -f ../.Trash/saved\"'",
        "eval -- 'cd ..'; sh -c 'rm -f ../.Trash/saved'",
    ]);
    // only bash has `command eval`; rush sees the real directory when it runs the command
    denied_when_handed_over(
        &env,
        &["command eval -- 'cd ..'; sh -c 'rm -f ../.Trash/saved'"],
    );
    env.denied(&["mkdir -p sub; cd sub; eval 'rm -f old'"]);
    // rush knows the directory when it starts the shell
    std::fs::create_dir_all(env.sb.work.join("sub")).unwrap();
    runs(
        &env,
        &ENTRIES,
        &[
            ("cd sub; sh -c 'rm -f old'", "RAN rm -f old\n"),
            ("cd sub; sh -c 'git rm old'", "RAN git rm old\n"),
            // the string is no change of the directory by itself
            ("eval 'rm -f old'", "RAN rm -f old\n"),
            (
                "eval 'echo a >/dev/null'; sh -c 'rm -f old'",
                "RAN rm -f old\n",
            ),
            (
                "cd sub; sh -c 'git rm old'; typeset -i q=1",
                "RAN git rm old\n",
            ),
        ],
    );
}

#[test]
fn variables_without_a_guarded_command() {
    let env = Env::new("variables-allowed");
    let cases = [
        ("\"${GIT:-git}\" status", "RAN git status\n"),
        ("A=status; git $A", "RAN git status\n"),
        (
            "git push origin \"${B:-feat}\"",
            "RAN git push origin feat\n",
        ),
        (
            "B=feat; git push origin \"$B\"",
            "RAN git push origin feat\n",
        ),
        ("git push origin \"$HOME\"x$X", ""),
        (
            "M='push --force'; git commit -m \"$M\"",
            "RAN git commit -m push --force\n",
        ),
        (
            "for f in a b; do git add \"$f\"; done",
            "RAN git add a\nRAN git add b\n",
        ),
        ("F=--force; echo \"$F\"; git push", "RAN git push\n"),
        ("echo \"${A:-sudo}\" \"${B-rm}\"", ""),
        ("trap 'rm -f \"${T:-/none}\"' EXIT", "RAN rm -f /none\n"),
        ("T=/none; trap 'rm -f \"$T\"' EXIT", "RAN rm -f /none\n"),
    ];
    let scripts = handed_over(&cases.map(|c| c.0));
    let home = format!("RAN git push origin {}x\n", env.fx.dir.display());
    let wants = cases.map(|c| if c.0.contains("HOME") { &*home } else { c.1 });
    let pairs: Vec<(&str, &str)> = scripts.iter().map(String::as_str).zip(wants).collect();
    runs(&env, &ENTRIES, &pairs);
}

/// Rush looks at the real words before it starts the program.
#[test]
fn a_value_that_is_not_used_is_no_reason_when_rush_runs_it() {
    let env = Env::new("variables-real");
    std::fs::write(
        env.sb.work.join("s.sh"),
        "A=--force\nA=origin\ngit push $A\n",
    )
    .unwrap();
    runs(
        &env,
        &ENTRIES,
        &[
            ("A=--force; A=origin; git push $A", "RAN git push origin\n"),
            ("F=; git push ${F:+--force} origin", "RAN git push origin\n"),
            (". ./s.sh", "RAN git push origin\n"),
        ],
    );
    // `--agent-prefix` gives such a name to zsh
    runs(
        &env,
        &["zsh", "bash", "sh"],
        &[("SUDO=git; \"${SUDO:-sudo}\" status", "RAN git status\n")],
    );
}

/// Many values and many variables: the work has a limit.
#[test]
fn many_values_are_fast() {
    let env = Env::new("variables-many");
    let names: Vec<String> = (0..40).map(|n| format!("V{n}")).collect();
    let mut script = String::new();
    for name in &names {
        script.push_str(&format!("for {name} in a b c d e f; do true; done; "));
    }
    script.push_str("git log $");
    script.push_str(&names.join(" $"));
    script.push_str("; typeset -i q=1");
    let start = std::time::Instant::now();
    assert_eq!(env.run("zsh", &script).code, Some(0));
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
}

/// The look at the values of variables is one more reason to deny: it takes nothing away
/// from the rules for the words as they are written.
#[test]
fn values_take_nothing_from_the_judgement_of_the_words() {
    let env = Env::new("variables-second-look");
    denied_when_handed_over(
        &env,
        &[
            "Q=$(cat <<'E'\nmutation { projectDestroy(input:{}){errors} }\nE\n)\n\
             glab api graphql -f query=\"$Q\"\nA=api; false && gh $A graphql -f query=\"$Z\"",
        ],
    );
    let mutation = "mutation { deleteRepository(input:{repositoryId:\"x\"}){clientMutationId} }";
    std::fs::write(env.sb.work.join("del.graphql"), mutation).unwrap();
    std::fs::write(env.sb.work.join("big"), "x".repeat(17 << 20)).unwrap();
    let read = "gh api graphql -F query=@$B\n".repeat(4);
    denied_when_handed_over(
        &env,
        &[&format!(
            "B=big\n{read}gh api graphql -F query=@del.graphql"
        )],
    );
}

#[test]
fn a_sourced_file_with_a_value_is_judged_by_its_text() {
    let env = Env::new("variables-sourced");
    let file = "cmd=git; \"$cmd\" status\nif false; then A=--force; git push $A; fi\n";
    std::fs::write(env.sb.work.join("f.sh"), file).unwrap();
    env.denied(&[". ./f.sh"]);
}
