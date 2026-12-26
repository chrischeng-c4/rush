//! Issue 350: an operation on `$@` or `$*` works on each parameter, not on the joined text.
//!
//! Each form runs as a zsh request, through the three shims and with `rush -c`, and has to
//! give what `/bin/zsh`, `/bin/bash` or `/bin/sh` gives.

mod common;

use common::Fixture;
use common::{run_in, Out, RUSH};
use std::os::unix::fs::symlink;
use std::path::PathBuf;

struct Env {
    fx: Fixture,
    shims: PathBuf,
}

impl Env {
    fn new(name: &str) -> Env {
        let fx = Fixture::new(&format!("350-{name}"));
        let shims = fx.dir.join("shims");
        std::fs::create_dir_all(&shims).unwrap();
        std::fs::create_dir_all(fx.dir.join("trash")).unwrap();
        for s in ["sh", "bash", "zsh"] {
            symlink(RUSH, shims.join(s)).unwrap();
        }
        Env { fx, shims }
    }

    fn run(&self, program: &str, args: &[&str]) -> Out {
        let shims = self.shims.to_str().unwrap().to_string();
        let path = format!("{shims}:/usr/bin:/bin");
        let trash = self.fx.dir.join("trash");
        let none = self.fx.dir.join("none");
        let home = self.fx.dir.to_str().unwrap().to_string();
        let env = [
            ("PATH", path.as_str()),
            ("HOME", home.as_str()),
            ("ZDOTDIR", home.as_str()),
            ("LC_ALL", "en_US.UTF-8"),
            ("RUSH_SHIM_DIR", shims.as_str()),
            ("RUSH_TRASH_DIR", trash.to_str().unwrap()),
            ("RUSH_DAEMON_DIR", none.to_str().unwrap()),
        ];
        run_in(&self.fx.dir, program, args, None, &env)
    }

    /// A tool request without a snapshot, as `/bin/zsh -c` gets it.
    fn request(&self, command: &str) -> String {
        format!(
            "{{ \\builtin shopt -u extglob failglob || \\builtin setopt NO_EXTENDED_GLOB; }} \
             >/dev/null 2>&1 || true && eval '{}' < /dev/null && pwd -P >| {}",
            command.replace('\'', r#"'"'"'"#),
            self.fx.dir.join("cwd").display()
        )
    }

    /// Compares each way to run `script`. `dash_c`: `rush -c` can run it too.
    fn check(&self, script: &str, dash_c: bool, wrong: &mut Vec<String>) {
        let request = self.request(script);
        let mut ways = vec![
            (
                "request",
                self.run(RUSH, &["--agent-prefix", &request]),
                self.run("/bin/zsh", &["-c", &request]),
            ),
            (
                "zsh",
                self.run(self.shims.join("zsh").to_str().unwrap(), &["-c", script]),
                self.run("/bin/zsh", &["-c", script]),
            ),
            (
                "bash",
                self.run(self.shims.join("bash").to_str().unwrap(), &["-c", script]),
                self.run("/bin/bash", &["-c", script]),
            ),
            (
                "sh",
                self.run(self.shims.join("sh").to_str().unwrap(), &["-c", script]),
                self.run("/bin/sh", &["-c", script]),
            ),
        ];
        if dash_c {
            ways.push((
                "rush -c",
                self.run(RUSH, &["-c", script]),
                self.run("/bin/bash", &["-c", script]),
            ));
        }
        for (way, got, mut want) in ways {
            // bash 3.2 writes a byte 0x7f for some empty parameters of `$*`
            if way == "rush -c" {
                want.stdout = want.stdout.replace('\x7f', "");
            }
            if (got.code, &got.stdout) != (want.code, &want.stdout) {
                wrong.push(format!(
                    "{way}: {script}\n    got {} {:?}\n    want {} {:?}",
                    got.code, got.stdout, want.code, want.stdout
                ));
            }
        }
    }
}

fn check_all(name: &str, cases: &[(&str, &[&str])], dash_c: bool) {
    let e = Env::new(name);
    let mut wrong = Vec::new();
    for (args, words) in cases {
        for word in *words {
            let script = format!("set -- {args}; printf '[%s]' x {word} y");
            e.check(&script, dash_c, &mut wrong);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_slice_takes_parameters() {
    let words: &[&str] = &[
        r#""${@:1}""#,
        r#""${@:2}""#,
        r#""${*:2}""#,
        r#""${@: -1}""#,
        r#""${@: -2}""#,
        r#""${@: -3}""#,
        r#""${@: -9}""#,
        r#""${@: -3:2}""#,
        r#""${@: -4:2}""#,
        r#""${@:9}""#,
        r#""${@:2:1}""#,
        r#""${@:2:0}""#,
        r#""p${@:2}s""#,
        "${@:2}",
        "${*:2}",
    ];
    check_all(
        "slice",
        &[("a 'b c' d", words), ("é '' '世界 b'", words), ("", words)],
        true,
    );
}

#[test]
fn an_offset_of_zero_or_a_length_below_zero() {
    let words: &[&str] = &[
        r#""${@:0}""#,
        r#""${@:0:2}""#,
        r#""${@:1:-1}""#,
        r#""${@:$((1+1))}""#,
    ];
    let e = Env::new("zero");
    let mut wrong = Vec::new();
    for word in words {
        // `rush -c` has a length below zero as in zsh
        let script = format!("set -- a b c; printf '[%s]' x {word} y");
        e.check(&script, !word.contains(":-1"), &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let out = e.run(
        RUSH,
        &["-c", r#"set -- a b c; printf '[%s]' x "${@:1:-1}" y"#],
    );
    assert_eq!((out.code, out.stdout.as_str()), (0, "[x][a][b][y]"));
}

#[test]
fn trim_and_replace_work_on_each_parameter() {
    let words: &[&str] = &[
        r#""${@%b}""#,
        r#""${@%%?}""#,
        r#""${@#?}""#,
        r#""${@##*}""#,
        r#""${@/b/X}""#,
        r#""${@//b/X}""#,
        r#""${@/#a/X}""#,
        r#""${@/%b/X}""#,
        r#""${*%b}""#,
        r#""${*/b/X}""#,
        r#""p${@%b}s""#,
        "${@%b}",
        "${*#a}",
    ];
    check_all(
        "trim",
        &[
            ("ab cb", words),
            ("'a b' '' 'é b'", words),
            ("''", words),
            ("", words),
        ],
        true,
    );
}

#[test]
fn a_default_or_an_alternative_keeps_the_parameters_apart() {
    let words: &[&str] = &[
        r#""${@:-d}""#,
        r#""${@-d}""#,
        r#""${@:+d}""#,
        r#""${@+d}""#,
        r#""${*:-d}""#,
        r#""${@:=d}""#,
        r#""${@:?m}""#,
        "${@:-d}",
        "${@:+d}",
    ];
    check_all(
        "default",
        &[("a 'b c'", words), ("", words), ("''", &words[..5])],
        false,
    );
    // where bash and `rush -c` are the same
    check_all("default-c", &[("a 'b c'", words)], true);
    check_all(
        "default-none",
        &[(
            "",
            &[r#""${@:-d}""#, r#""${@-d}""#, r#""${@+d}""#, r#""${@:+d}""#],
        )],
        true,
    );
}

#[test]
fn a_zsh_modifier_works_on_each_parameter() {
    let e = Env::new("modifier");
    let mut wrong = Vec::new();
    for word in [r#""${@:u}""#, r#""${@:t}""#, r#""${*:t}""#, "${@:r}"] {
        e.check(
            &format!("set -- a/b.x 'c d/e.y'; printf '[%s]' x {word} y"),
            false,
            &mut wrong,
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn other_places_of_an_expansion() {
    let e = Env::new("places");
    let mut wrong = Vec::new();
    for script in [
        r#"set -- ab 'c b'; v="${@%b}"; w="${@:2}"; printf '[%s]' "$v" "$w""#,
        r#"set -- ab cb; if [[ "${@%b}" == "a c" ]]; then echo same; else echo other; fi"#,
        r#"set -- ab cb; case "${@%b}" in "a c") echo same;; *) echo other;; esac"#,
        "set -- ab cb; cat <<E\n[${@%b}][${@:2}]\nE",
        r#"f() { printf '<%s>' "${@:2}"; }; f x a 'b c'"#,
        r#"set -- a b c; IFS=:; printf '[%s]' x "${*:2}" ${*:2} y"#,
        r#"set -- ab cb; IFS=,; printf '[%s]' x "${*%b}" "${@%b}" y"#,
        r#"set -- a 'b c'; printf '%s,' "${#@}" "${#*}""#,
        r#"set -- a '' b; v=${@:1}; w=x${@%z}y; printf '[%s]' "$v" "$w""#,
        r#"set -- a '' b; case ${@:1} in "a  b") echo two;; "a b") echo one;; esac"#,
    ] {
        // `rush -c` has no `[[`, and bash 3.2 joins some lists with another `IFS`
        let dash_c = !script.contains("[[") && !script.contains("IFS");
        e.check(script, dash_c, &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn arrays_run_in_the_original_shell() {
    let e = Env::new("arrays");
    let mut wrong = Vec::new();
    for script in [
        r#"a=(ab 'c b'); printf '[%s]' "${a[@]:1}""#,
        r#"a=(ab 'c b'); printf '[%s]' "${a[@]%b}""#,
        r#"a=(ab 'c b'); printf '[%s]' "${a[*]/b/X}""#,
    ] {
        e.check(script, false, &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The guard and the trash get the parameters that the command really has.
#[test]
fn rm_gets_the_files_that_the_expansion_gives() {
    let e = Env::new("rm");
    for way in ["request", "bash", "rush -c"] {
        for word in [r#""${@:2}""#, r#""${@%.bak}""#] {
            let work = e.fx.dir.join("work");
            let _ = std::fs::remove_dir_all(&work);
            std::fs::create_dir_all(work.join(".git")).unwrap();
            for f in ["keep", "a", "b c", "a b c"] {
                std::fs::write(work.join(f), f).unwrap();
            }
            let args = match word.contains(':') {
                true => "keep a 'b c'",
                false => "a.bak 'b c.bak'",
            };
            let script = format!("cd work && set -- {args} && rm -f {word}");
            let out = match way {
                "request" => e.run(RUSH, &["--agent-prefix", &e.request(&script)]),
                "bash" => e.run(e.shims.join("bash").to_str().unwrap(), &["-c", &script]),
                _ => e.run(RUSH, &["-c", &script]),
            };
            assert_eq!(out.code, 0, "{way} {word}: {}", out.stderr);
            let left = |f: &str| work.join(f).exists();
            assert!(left("keep") && left("a b c"), "{way} {word}");
            assert!(!left("a") && !left("b c"), "{way} {word}");
        }
    }
}
