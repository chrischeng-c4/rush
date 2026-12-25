//! A `}` with no `{` in the zsh shim (#264). zsh takes it as the end of a block, so the
//! shim must give such a command to zsh. To bash and sh it is an ordinary argument.
//!
//! The commands only print and write files in a temporary directory.

mod common;

use common::zsh::have_zsh;
use common::{run_in, Fixture, RUSH};

struct Env {
    fx: Fixture,
}

impl Env {
    fn new(name: &str) -> Env {
        let fx = Fixture::new(name);
        std::fs::create_dir_all(fx.dir.join("shims")).unwrap();
        for shim in ["sh", "bash", "zsh"] {
            std::os::unix::fs::symlink(RUSH, fx.dir.join("shims").join(shim)).unwrap();
        }
        Env { fx }
    }

    /// The differences between the shim and the real shell, and the route of each call.
    fn compare(&self, shell: &str, commands: &[&str], by_rush: bool) {
        let shim = self.fx.dir.join("shims").join(shell);
        let real = format!("/bin/{shell}");
        let trace = self.fx.dir.join("trace");
        let mut bad = Vec::new();
        for command in commands {
            let want = run_in(&self.fx.dir, &real, &["-c", command], None, &[]);
            let _ = std::fs::remove_file(&trace);
            let env = [("RUSH_AGENT_TRACE", trace.to_str().unwrap())];
            let got = run_in(
                &self.fx.dir,
                shim.to_str().unwrap(),
                &["-c", command],
                None,
                &env,
            );
            let route = std::fs::read_to_string(&trace).unwrap_or_default();
            let routed = !by_rush || route.trim_end() == format!("rush\t{shell}");
            if (got.code, &got.stdout) != (want.code, &want.stdout) || !routed {
                bad.push(format!(
                    "command: {command:?}\nroute: {route:?}\n  {shell}: {} {:?} {:?}\n  shim: {} {:?} {:?}",
                    want.code, want.stdout, want.stderr, got.code, got.stdout, got.stderr
                ));
            }
        }
        assert!(
            bad.is_empty(),
            "{} of {} differ:\n{}",
            bad.len(),
            commands.len(),
            bad.join("\n")
        );
    }
}

#[test]
fn always_block_runs() {
    if !have_zsh() {
        return;
    }
    Env::new("brace-always").compare(
        "zsh",
        &[
            "{ echo a } always { echo b; }",
            "{ echo a } always { echo b; } | cat",
            "x=$({ echo a } always { echo b; }); echo $x",
            "echo \"$({ echo a } always { echo b; })\"",
            "echo `{ echo a } always { echo b; }`",
        ],
        false,
    );
}

#[test]
fn a_brace_as_an_argument_is_an_error() {
    if !have_zsh() {
        return;
    }
    Env::new("brace-argument").compare(
        "zsh",
        &[
            "echo }",
            "echo a }",
            "echo a }; echo b",
            "true && echo }",
            "f() { echo a }; }; f",
            "( echo } )",
            "echo $(echo })",
            "echo } | cat",
            "command echo }",
            "for x in a }; do echo $x; done",
            "echo a > }",
        ],
        false,
    );
}

#[test]
fn a_brace_in_another_place_of_a_word() {
    if !have_zsh() {
        return;
    }
    Env::new("brace-place").compare(
        "zsh",
        &[
            "[[ -n } ]] && echo y",
            "[[ -z } ]]; echo $?",
            "[[ } == } ]] && echo y",
            "case } in *) echo y;; esac",
            "case x in }) echo y;; esac",
            "f() { echo hi; } > }; echo ok",
            "f() echo a > }; f",
        ],
        false,
    );
}

#[test]
fn a_brace_in_the_action_of_a_trap() {
    if !have_zsh() {
        return;
    }
    Env::new("brace-trap").compare(
        "zsh",
        &[
            "trap 'echo }' EXIT",
            "trap -- 'echo }' EXIT; echo m",
            "trap '{ echo a } always { echo b }' EXIT",
            "trap '{ echo a }' EXIT; echo m",
            "trap '{ echo a } always { echo b' EXIT; echo m",
        ],
        false,
    );
}

#[test]
fn a_brace_next_to_a_word() {
    if !have_zsh() {
        return;
    }
    Env::new("brace-next").compare(
        "zsh",
        &[
            "{echo a}",
            "{}",
            "{ echo a} always {echo b}",
            "{echo a} always {echo b}",
            "x=1; { echo $x} always { echo b; }",
            "echo a b}",
            "echo 'a'}",
            "f() {echo a}; f",
        ],
        false,
    );
}

/// A `}` that zsh reads as text: rush runs the command, so an `rm` there still moves its
/// target to the Trash.
#[test]
fn rush_runs_a_brace_that_is_text() {
    if !have_zsh() {
        return;
    }
    Env::new("brace-text").compare(
        "zsh",
        &[
            "echo a}b }b",
            "echo a}'' a}\"\"",
            "x=a}; echo $x",
            "export x=a}; echo $x",
            "echo ${x:-{}}",
            "echo {a}}b {\"a\":1}",
        ],
        true,
    );
}

#[test]
fn rush_still_runs_other_braces() {
    if !have_zsh() {
        return;
    }
    Env::new("brace-other").compare(
        "zsh",
        &[
            "{ echo a; }",
            "echo '}' \"}\" \\}",
            "printf '%s\\n' '{\"a\":{}}'",
            "x=1; echo ${x} ${x:-y}",
            "[[ '}' == \\} ]] && echo y",
            "trap 'echo bye' EXIT; echo m",
            "trap 'x=1; { echo a; }' EXIT; echo m",
            "f() { echo hi; } > out; f; cat out",
        ],
        true,
    );
}

#[test]
fn bash_and_sh_keep_the_argument() {
    let env = Env::new("brace-bash");
    for shell in ["bash", "sh"] {
        env.compare(
            shell,
            &[
                "echo }",
                "echo a }",
                "{ echo a } always { echo b; }",
                "for x in a }; do echo $x; done",
                "case } in *) echo y;; esac",
                "trap 'echo }' EXIT",
            ],
            true,
        );
    }
}
