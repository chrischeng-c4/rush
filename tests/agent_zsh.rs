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

/// The text of an error, and the place that it names.
#[test]
fn error_messages() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("zsh-errors", "");
    env.as_zsh(
        &[
            // command lookup
            "nosuchcmd; echo $?",
            "./nosuch; echo $?",
            "/nosuch/x; echo $?",
            "a.txt; echo $?",
            "./a.txt; echo $?",
            "./sub; echo $?",
            "a.txt/x; echo $?",
            "./a.txt/x; echo $?",
            "x=''; \"$x\"; echo $?",
            "exec nosuchcmd; echo after",
            "command nosuchcmd; echo $?",
            "x=$(nosuchcmd); echo $?",
            "nosuchcmd | cat; echo $?",
            "(nosuchcmd); echo $?",
            "nosuchcmd 2>&1 | cat",
            // lines
            "echo a\nnosuchcmd\necho b",
            "echo a; \\\nnosuchcmd",
            "if true\nthen\n  nosuchcmd\nfi",
            "for i in 1\ndo\n  nosuchcmd\ndone",
            "case x in\nx)\n  nosuchcmd\n  ;;\nesac",
            "f() {\n  :\n  nosuchcmd\n}\nf",
            "f() { nosuchcmd; }; f",
            "\n\nf() {\n  cd /nosuch\n}\n\nf",
            "cat <<E\n$(nosuchcmd)\nE\necho",
            "echo a\nx=`nosuchcmd`\necho $?",
            "trap 'nosuchcmd' EXIT; echo a",
            "trap 'cd /nosuch' EXIT\necho a",
            "echo \\\n  a \\\n  b\nnosuchcmd",
            // redirections
            "echo a > nodir/x; echo $?",
            "cat < nosuch; echo $?",
            "cat nosuch 2> nodir/x; echo $?",
            "echo a > sub; echo $?",
            "echo a > a.txt/x; echo $?",
            "echo a >> /nosuch/x; echo $?",
            "echo a >&7; echo $?",
            "{\n echo a\n} > nodir/x; echo $?",
            "for i in 1; do\n echo a\ndone < nosuch; echo $?",
            "> nodir/x; echo $?",
            "x=$(< nosuch); echo $?",
            "true &> nodir/x; echo $?",
            // parameters
            "set -u; echo $nope; echo after",
            "set -u\necho ${nope}; echo after",
            "set -u; x=$nope; echo after",
            "set -u; echo \"${#nope}\"; echo after",
            "set -u; (echo $nope); echo after $?",
            "set -u; x=$(echo $nope); echo after $?",
            "set -u; f() { echo $nope; }; f; echo after",
            "echo ${nope?}; echo after",
            "echo ${nope:?}; echo after",
            "echo ${nope?gone}; echo after",
            "e=; echo ${e:?is empty}; echo after",
            "set -u; echo $1; echo after",
            "set -u; echo $@ $* $# ${nope-d}",
            // builtins
            "cd /nosuch; echo $?",
            "cd a.txt; echo $?",
            "cd a.txt/x; echo $?",
            "cd nosuch || echo or",
            "mkdir d; chmod 000 d; cd d; echo $?; chmod 755 d",
            "cd sub; cd - ; pwd",
            "cd sub && cd -",
            "shift; echo $?",
            "shift 3; echo $?",
            "f() { shift 2; }; f a; echo $?",
            "exit 3; echo no",
            "exit $nope; echo no",
            "false; exit",
            "f() { return 2; }; f; echo $?",
            "return 4; echo no",
            "[ 1; echo $?",
            "[ a -eq 1 ]; echo $?",
            "[ 1 -eq 1 1 ]; echo $?",
            "test -foo x; echo $?",
            "[ a = b c ]; echo $?",
            "[ -z ]; echo $?",
            "[ ]; echo $?",
            "test; echo $?",
            "x=; [ $x = a ]; echo $?",
            "x=; [ -n $x ]; echo $?",
            "printf; echo $?",
            "printf '%d\\n' abc; echo $?",
            "printf '%q\\n' 'a b'",
            "printf '%5.1f|%-5s|%05d\\n' 3.14159 ab 42",
            "printf '%x %X %o\\n' 255 255 8",
            "printf '%c\\n' abc",
            "printf '%s=%s\\n' a 1 b",
            "printf '%b\\n' 'a\\tb'",
            "printf '\\101\\x41\\n'",
            "printf '%%\\n'; printf 'a\\qb\\n'",
            "printf -- '-%s\\n' a",
            "echo -; echo - a; echo -- a",
            "echo -n a; echo -e 'b\\tc'; echo -E 'd\\te'",
            "echo -neE x; echo -x y; echo -nx y",
            "echo 'a\\101b \\0101 \\x41 \\u00e9 \\c z'",
            "echo 'a\\eb\\qc\\\\d'",
            "kill 999999; echo $?",
            "kill; echo $?",
            "kill -9; echo $?",
            "kill -NOSUCH 1; echo $?",
            "kill abc; echo $?",
            "wait 999999; echo $?",
            "wait; echo $?",
            "read x < nosuch; echo $?",
            "echo a | { read x; echo $x; }",
            "umask; umask 022; umask",
            "export A=1 B; echo \"$A|$B\"",
            "unset nosuch; echo $?",
            "command -v ls; command -v nosuch; echo $?",
            "command -v cd echo if f",
            // arithmetic
            "echo $((1/0)); echo after",
            "echo $((1 % 0)); echo after",
            "echo $((1+)); echo after",
            "echo $((010)) $((08)) $((0x1f))",
            "x=010; echo $((x+1))",
            "x=abc; echo $((x+1))",
            "x='1+2'; echo $((x*3))",
            "echo $((nope+1))",
            "echo $((-7/2)) $((-7%2)) $((2**10))",
            "x=5; echo $((x++)) $((++x)) $((x+=2)) $((x>3?1:0))",
            "x=5; echo ${x:0:-9}; echo after",
            "echo ~nosuchuser12345; echo after",
            // names that zsh keeps
            "status=1; echo $status",
            "UID=1; echo after",
            "local x=1; echo $x",
            "break; echo after",
            "readonly r=1; r=2; echo after",
            // syntax
            "echo a; (",
            "echo a\nfi",
            "echo a;;",
            "echo \"a",
            "if true; then echo; ",
        ],
        C,
    );
}

/// The names of a glob have the order of the locale of the shell.
#[test]
fn glob_order() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("zsh-order", "");
    const MAKE: &str = "mkdir d d/x d/X-1 d/x.y; cd d; \
        touch 乙 甲 丙 丁 b A a_ a1 a10 a2 _a .a é e E2 'a b' a-b a.b ab Ab2 あい アイ 한 x/b x/A X-1/c x.y/a; ";
    let commands: Vec<String> = [
        "echo *",
        "echo .*",
        "echo ?",
        "echo a*",
        "echo */*",
        "echo x*/*",
        "printf '%s\\n' [[:alpha:]]*",
        "for f in *; do echo \"$f\"; done",
        "LC_ALL=C; echo *",
        "LC_COLLATE=C; echo *",
        "LANG=C echo *",
        "LC_ALL=en_US.UTF-8; echo *",
        "x=$(echo *); echo $x",
        "ls",
        "ls -a",
        "ls x*",
        "ls -d *",
    ]
    .iter()
    .map(|c| format!("{MAKE}{c}"))
    .collect();
    let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
    for locale in ["C", "en_US.UTF-8", "zh_TW.UTF-8", "ja_JP.UTF-8"] {
        env.as_zsh(&commands, &[("LC_ALL", locale)]);
    }
    env.as_zsh(&commands, &[("LANG", "en_US.UTF-8")]);
    env.as_zsh(&["echo *", "echo *.txt", "echo ??.txt", "echo */*"], UTF8);
}

/// A byte order mark at the start of a file or of the input.
#[test]
fn byte_order_mark() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("zsh-bom", "");
    const MAKE: &str = "printf '\\357\\273\\277foo\\nbar\\n' > bom.txt; ";
    let commands: Vec<String> = [
        "grep foo bom.txt",
        "grep '^foo' bom.txt; echo $?",
        "grep -c '^foo' bom.txt a.txt",
        "grep '^foo' < bom.txt; echo $?",
        "cat bom.txt | grep '^foo'; echo $?",
        "grep -n . bom.txt",
        "head -1 bom.txt | grep '^foo'; echo $?",
        "wc -c bom.txt; wc -m bom.txt",
        "cat bom.txt",
        "read x < bom.txt; echo \"$x\"; echo ${#x}",
    ]
    .iter()
    .map(|c| format!("{MAKE}{c}"))
    .collect();
    let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
    for locale in ["C", "en_US.UTF-8"] {
        env.rush_as_zsh(&commands, &[("LC_ALL", locale)]);
    }
}

/// Forms that the random commands of `agent_zsh_random.rs` found.
#[test]
fn found_by_random_commands() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("zsh-found", "");
    let commands = [
        "cd -; echo $?",
        "X=1 ! true; echo $?",
        "set -u; echo $((nope + 1)); echo no",
        "cd *.txt; echo $?",
        "cd a b; echo $?",
        "! false & wait $!; echo $?",
        "f() { ! return 0; }; f; echo $?",
        "f() { ! { return 4; }; }; f; echo $?",
        "! return 4 || echo no",
        "head -1 ~; echo $?",
        "x=1 & wait; echo no",
        "f() { echo x; f; }; f; echo no",
        "trap 'nosuchcmd' EXIT & wait; echo $?",
        "(trap 'nosuchcmd' EXIT; echo a)",
        "cd $'a\\x01\\tb'; echo $?",
        "M=中; printf x > $M; wc -l a.txt nope b.txt 2>&1",
        "head a.txt nope b.txt 2>&1",
        "grep a a.txt nope b.txt 2>&1",
        "cat -n a.txt nope b.txt 2>&1",
        "cut -c1 a.txt nope b.txt 2>&1",
        "printf '中\\n文\\n文\\n' | sort",
        "printf '中\\n文\\n文\\n' | uniq -c",
        "export P=~/x; echo $P; export Q=a:~; echo $Q",
        "Q=a:~; echo $Q",
        "trap 'nosuchcmd' EXIT\nreturn",
        "trap 'nosuchcmd' EXIT\nexit 3",
        "trap 'nosuchcmd' EXIT\necho\necho ${nope?}",
        "set -e\ntrap 'nosuchcmd' EXIT\nfalse",
        "trap 'nosuchcmd' EXIT\necho *.zzz",
        "cd sub && echo in & wait; pwd",
        "set -u; cat <<E\n$x\nE\necho m1 $?",
        "set -u; cat <<< $x; echo m1 $?",
        "set -u; echo a > $x; echo m1 $?",
        "set -u; X=$x true; echo m1 $?",
        "set -u; /bin/echo $x; echo m1 $?",
        "set -u; (exit 7); echo $x",
        "set -u; cat > $x; echo m1 $?",
        "(exit 7); echo $((1+)); echo no",
        "(exit 7); x=$((1+)); echo no",
        "(exit 7); : $((1+)); echo no",
        "false; { echo $((1+)); }; echo no",
        "y=$((printf '%s\\n' 1; printf '%s\\n' 2)); echo \"$y\"",
        "f() { return 4 && echo x & wait; echo no; }; f; echo $?",
        // found by ZSH_SEED=9 and ZSH_SEED=10
        "false | x=abc; echo $? $x",
        "(exit 7) | (exit 3) | x=abc; echo $? $x",
        "false | x=$(echo hi); echo $? $x",
        "(while test -f [z]*; do echo body; done; echo after); echo $?",
        "set -u; printf '%d\\n' nofile; echo $?",
        "set -u; ./a.txt $nope | echo right; echo $?",
    ];
    env.as_zsh(&commands, C);
    env.as_zsh(&commands, UTF8);
}

/// An option or a global alias of the snapshot changes what a command means.
#[test]
fn options_of_the_snapshot() {
    if !have_zsh() {
        return;
    }
    let lines = [
        "setopt nullglob",
        "setopt globdots",
        "setopt shwordsplit",
        "unsetopt nomatch",
        "setopt no_nomatch",
        "setopt pipefail",
        "setopt noclobber",
        "alias -g NUL='>/dev/null'",
    ];
    let commands = [
        "echo *.zzz; echo $?",
        "echo *.txt",
        "x='a b'; printf '<%s>' $x",
        "false | true; echo $?",
        "echo a > a.txt; echo $?",
        "echo hi NUL",
    ];
    for (n, line) in lines.iter().enumerate() {
        let env = Env::new(&format!("zsh-option-{n}"), &format!("{line}\n"));
        env.as_zsh(&commands, C);
    }
}

/// `zsh -c` reads `.zshenv`, and rush does not.
#[test]
fn a_statement_in_zshenv() {
    if !have_zsh() {
        return;
    }
    let env = Env::new("zsh-zshenv", "");
    let dir = env.fx.dir.join("zdotdir");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".zshenv"), "# comment\nexport FROM_ZSHENV=1\n").unwrap();
    env.as_zsh(
        &["echo $FROM_ZSHENV; echo *.zzz"],
        &[("LC_ALL", "C"), ("ZDOTDIR", dir.to_str().unwrap())],
    );
}
