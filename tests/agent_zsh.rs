//! Agent prefix mode: the known differences from zsh of docs/issues/011. Each case is
//! compared with zsh itself. `rush_as_zsh` also requires that rush ran the command.

mod common;
use common::zsh::{have_zsh, Env};
use common::RUSH;
use std::path::Path;

const UTF8: &[(&str, &str)] = &[("LC_ALL", "en_US.UTF-8")];
const C: &[(&str, &str)] = &[("LC_ALL", "C")];

/// A glob with no match fails one external command; in a builtin or a function it
/// stops the command list.
#[test]
fn glob_with_no_match() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("zsh-glob", "");
    env.rush_as_zsh(
        &[
            "ls *.zzz; echo after",
            "ls *.zzz || echo after",
            "ls *.zzz && echo after",
            "ls *.zzz; echo $?",
            "! ls *.zzz; echo $?",
            "echo *.zzz; echo after",
            "echo *.zzz || echo after",
            "echo x | ls *.zzz; echo after $?",
            "ls *.zzz | wc -l",
            "echo *.zzz | cat; echo after $?",
            "x=$(ls *.zzz); echo after $? \"[$x]\"",
            "x=$(echo *.zzz); echo after $? \"[$x]\"",
            "echo \"$(ls *.zzz)\"; echo after $?",
            "(ls *.zzz; echo in); echo after $?",
            "(echo *.zzz; echo in); echo after $?",
            "{ ls *.zzz; echo in; }; echo after $?",
            "{ echo *.zzz; echo in; }; echo after",
            "if ls *.zzz; then echo y; else echo n; fi; echo after $?",
            "if echo *.zzz; then echo y; else echo n; fi; echo after",
            "while ls *.zzz; do echo y; break; done; echo after $?",
            "for f in *.zzz; do echo $f; done; echo after",
            "for f in 1 2; do ls *.zzz; echo $f; done",
            "ls *.zzz > out; echo after $?",
            "ls *.zzz 2>/dev/null; echo after $?",
            "ls *.zzz 2>&1; echo after $?",
            "{ ls *.zzz; } 2>/dev/null; echo after $?",
            "X=1 ls *.zzz; echo after $?",
            "export X=*.zzz; echo \"$X\"",
            "export X=a*; echo \"$X\"",
            "ls *.zzz & wait; echo after $?",
            "test -f *.zzz; echo after",
            "cd *.zzz || echo or",
            "f() { ls *.zzz; echo in $?; }; f; echo after $?",
            "f() { echo *.zzz; echo in; }; f; echo after",
            "set -e; ls *.zzz; echo after",
            "ls a.txt *.zzz; echo after $?",
            "ls *.zzz *.yyy; echo after $?",
            "ls sub/*.zzz; echo after $?",
            "ls nodir/*; echo after $?",
            "ls [z]*; echo after $?",
            "command ls *.zzz; echo after $?",
            "command echo *.zzz; echo after $?",
            "env ls *.zzz; echo after $?",
            "exec ls *.zzz; echo after",
            "nonexistent-cmd *.zzz; echo after $?",
            "wc -l *.zzz; echo after $?",
            "ls $(echo *.zzz); echo after $?",
            "ls *.zzz $(echo side >&2); echo n",
            "echo *.zzz $(echo side >&2); echo n",
            "echo $(ls *.zzz) tail; echo $?",
            "v=$(ls *.zzz; echo in); echo \"$v\" $?",
            "trap 'echo bye' EXIT; ls *.zzz; echo after",
            "ls *.zzz\nls *.yyy\necho end $?",
        ],
        C,
    );
}

/// `set -e` has no effect: `eval` is on the left side of `&&`.
#[test]
fn errexit_has_no_effect() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("zsh-errexit", "");
    env.rush_as_zsh(
        &[
            "set -e; false; echo after",
            "set -e; (false); echo after $?",
            "set -e; x=$(false); echo after",
            "set -e; f() { false; echo in; }; f; echo after",
            "set -e\nfalse\necho after",
            "set -e; (false; echo in); echo after",
            "set -e; x=$(false; echo in); echo $x",
            "set -euo pipefail; false | true; echo $?",
            "set -o errexit; false; echo after $?",
            "set -e; for i in 1 2; do false; echo $i; done",
            "set -e; if true; then false; fi; echo after",
            "set -e; false",
            "set -e; true && false; echo after",
        ],
        C,
    );
}

/// A call with a snapshot of bash has the rules of bash, not those of zsh.
#[test]
fn a_call_of_bash_goes_to_bash() {
    let env = Env::bash("zsh-bash");
    // macOS has bash 3.2; Homebrew has a newer one
    let shells = ["/bin/bash", "/opt/homebrew/bin/bash", "/usr/local/bin/bash"];
    let mut bad = Vec::new();
    for bash in shells.iter().filter(|b| Path::new(b).exists()) {
        let version = std::process::Command::new(bash)
            .arg("--version")
            .output()
            .unwrap();
        let version = String::from_utf8_lossy(&version.stdout);
        println!("{bash}: {}", version.lines().next().unwrap_or(""));
        for command in [
            "echo *.zzz; echo after",
            "ls *.zzz; echo after $?",
            "set -e; false; echo after",
            "set -e; (false); echo after",
            "x='a b'; printf '<%s>' $x; echo",
            "echo 'a\\tb'",
            "a=(1 2); echo ${a[0]}",
        ] {
            let shell = [("SHELL", *bash)];
            let (want, _) = env.run(bash, command, &shell);
            let (got, route) = env.run(RUSH, command, &shell);
            if want != got || !route.starts_with("bash") {
                bad.push(format!(
                    "{bash}: {command:?}\nroute: {route:?}\n  bash: {want:?}\n  rush: {got:?}"
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}
