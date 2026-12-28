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

// ---- a request of bash that rush runs with the rules of zsh ----

/// What a command did: its status, what the stand-ins got and the files that are gone.
#[derive(Debug, PartialEq)]
struct Done {
    code: i32,
    ran: String,
    gone: Vec<&'static str>,
    out: String,
}

const FILES: &[&str] = &["a", "b", "c", "keep", "a.bak"];

impl Env {
    /// Runs `script` as a tool request of bash without a snapshot, by rush or by bash.
    /// With `stubs`, stand-ins for the delete commands only write what they got.
    fn bash_request(&self, script: &str, by_rush: bool, stubs: bool) -> (Done, String) {
        use std::os::unix::fs::PermissionsExt;
        let dir = &self.fx.dir;
        let work = dir.join("work");
        let bin = dir.join("bin");
        let log = dir.join("ran.log");
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&bin);
        let _ = std::fs::remove_file(&log);
        std::fs::create_dir_all(work.join(".git")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        for f in FILES {
            std::fs::write(work.join(f), "k").unwrap();
        }
        std::fs::write(work.join("lib.sh"), "rm -f -- \"${@: -9}\"\n").unwrap();
        for name in ["rm", "rmdir", "unlink", "git"] {
            if stubs {
                let file = bin.join(name);
                let text = format!(
                    "#!/bin/sh\n{{ printf %s {name}; for a; do printf ' [%s]' \"$a\"; done; echo; }} >> '{}'\n",
                    log.display()
                );
                std::fs::write(&file, text).unwrap();
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let request = self.request(script);
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let home = dir.to_str().unwrap().to_string();
        let trash = dir.join("trash");
        let none = dir.join("none");
        let env = [
            ("PATH", path.as_str()),
            ("HOME", home.as_str()),
            ("PWD", work.to_str().unwrap()),
            ("SHELL", "/bin/bash"),
            ("LC_ALL", "en_US.UTF-8"),
            ("RUSH_TRASH_DIR", trash.to_str().unwrap()),
            ("RUSH_DAEMON_DIR", none.to_str().unwrap()),
        ];
        let out = match by_rush {
            true => run_in(&work, RUSH, &["--agent-prefix", &request], None, &env),
            false => run_in(&work, "/bin/bash", &["-c", &request], None, &env),
        };
        let done = Done {
            code: out.code,
            ran: std::fs::read_to_string(&log).unwrap_or_default(),
            gone: FILES
                .iter()
                .copied()
                .filter(|f| !work.join(f).exists())
                .collect(),
            out: out.stdout,
        };
        (done, out.stderr)
    }

    /// rush does what bash does, or does nothing and says that it refuses. With
    /// `must_run` it has to do what bash does.
    fn like_bash(&self, script: &str, must_run: bool, wrong: &mut Vec<String>) {
        for stubs in [true, false] {
            let (want, _) = self.bash_request(script, false, stubs);
            let (got, err) = self.bash_request(script, true, stubs);
            let refused = got.code == 126
                && got.ran.is_empty()
                && got.gone.is_empty()
                && err.contains("rush: guard: not run");
            if got != want && (must_run || !refused) {
                wrong.push(format!(
                    "stubs={stubs}: {script}\n    got {got:?} {err}\n    want {want:?}"
                ));
            }
        }
    }
}

#[test]
fn an_offset_from_the_end_in_a_bash_request_deletes_no_more_than_bash() {
    let e = Env::new("breq-end");
    let mut wrong = Vec::new();
    for args in ["", "a", "a b", "a b c"] {
        for off in ["-1", "-2", "-3", "-4", "-5", "-9"] {
            let script = format!("set -- {args}; rm -f -- \"${{@: {off}}}\"");
            e.like_bash(&script, false, &mut wrong);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_bash_request_that_can_differ_from_bash_does_nothing() {
    let e = Env::new("breq-differ");
    let mut wrong = Vec::new();
    for script in [
        r#"set -- a; unlink "${@: -5}""#,
        r#"set -- a; rmdir "${@: -5}""#,
        r#"set -- a b c; git rm "${@: -9}""#,
        r#"set -- a b c; rm -f -- "${@: -9:5}""#,
        r#"set -- a b c; for i in "${@: -9}"; do rm -f -- "$i"; done"#,
        r#"set -- a b c; f() { rm -f -- "${@: -2}"; }; f a"#,
        r#"set -- a b c; rm -f -- ${@: -4}"#,
        r#"set -- a b c; rm -f -- "${@: -9}"; x="${@:-d}""#,
        r#"set -- a b c; rm -f -- "${@:0}""#,
        r#"set -- a b c; rm -f -- "${@: -0}""#,
        r#"p='*.'; set -- a.bak; rm -f -- "${@#$p}""#,
        r#"set -- 'a b'; rm -f -- ${@%x}"#,
        r#"set -- 'k*'; rm -f -- ${@%x}"#,
        r#"set -- a keep; rm -f -- "${*%b}""#,
        r#"set -- a b c; eval 'rm -f -- "${@: -9}"'"#,
        "set -- a b c; rm -f -- \"$\\\n{@: -9}\"",
        r#"set -- a b c; . ./lib.sh"#,
        r#"set -- a b c; x="${@: -9}"; rm -f -- $x"#,
        r#"set -- ab cb; case "a c" in "${@%b}" ) rm -f a;; esac"#,
        r#"set -- o1 o2; rm -f keep > "${@%z}""#,
    ] {
        e.like_bash(script, false, &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn forms_that_every_shell_reads_alike_still_run_in_a_bash_request() {
    let e = Env::new("breq-alike");
    let mut wrong = Vec::new();
    for script in [
        r#"set -- a b c; rm -f -- "${@:2}""#,
        r#"set -- a b c; rm -f -- "${@:2:1}""#,
        r#"set -- a.bak; rm -f -- "${@%.bak}""#,
        r#"set -- a b; rm -f -- "${@/a/c}""#,
        r#"set -- a b; rm -f -- ${@+"$@"}"#,
        r#"set --; rm -f -- ${@+"$@"}"#,
    ] {
        e.like_bash(script, true, &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_parameters_only_if_there_are_any() {
    check_all(
        "plus",
        &[
            ("a 'b c'", &[r#"${@+"$@"}"#][..]),
            ("", &[r#"${@+"$@"}"#][..]),
            ("''", &[r#"${@+"$@"}"#][..]),
        ],
        true,
    );
}

#[test]
fn a_length_beyond_every_number() {
    // zsh crashes with such a length of a list, and bash 3.2 gives a part of it: the
    // request and the shims leave it to the shell, `rush -c` gives the rest of the list
    let e = Env::new("huge");
    let mut wrong = Vec::new();
    for off in ["2", " -2"] {
        let script =
            format!("set -- a b c; printf '[%s]' x \"${{@:{off}:9223372036854775807}}\" y");
        let own = e.run(RUSH, &["-c", &script]);
        assert_eq!(own.stdout, "[x][b][c][y]", "{script}: {}", own.stderr);
        for shell in ["zsh", "bash", "sh"] {
            let got = e.run(e.shims.join(shell).to_str().unwrap(), &["-c", &script]);
            let want = e.run(&format!("/bin/{shell}"), &["-c", &script]);
            assert_eq!(got.stdout, want.stdout, "{shell}: {script}");
        }
        let got = e.run(RUSH, &["--agent-prefix", &e.request(&script)]);
        let want = e.run("/bin/zsh", &["-c", &script]);
        assert_eq!(got.stdout, want.stdout, "request: {script}");
    }
    e.check(
        "x=abc; printf '[%s]' \"${x:2:9223372036854775807}\" \"${x: -1:9223372036854775807}\"",
        true,
        &mut wrong,
    );
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn places_that_only_the_original_shell_reads_alike() {
    let e = Env::new("places-more");
    let mut wrong = Vec::new();
    for script in [
        r#"set -- ab 'c b'; v=${@%b}; printf '[%s]' "$v""#,
        r#"set -- ab 'c b'; v=x${u:-${@%b}}; printf '[%s]' "$v""#,
        r#"set -- ab cb; case "a c" in "${@%b}") echo s;; *) echo d;; esac"#,
        r#"set -- ab; printf '[%s]' x {a,"${@:2}"} y"#,
        r#"set -- abc abd; printf '[%s]' x "${@#a(b|c)}" y"#,
        r#"set -- a b c; printf '[%s]' x "${@: -2:1}" y"#,
    ] {
        // `rush -c` has no other shell (docs/issues/036)
        e.check(script, false, &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Each of these only has text that looks like an operation, so nothing expands it.
#[test]
fn text_that_looks_like_an_operation_runs_in_a_bash_request() {
    let e = Env::new("breq-text");
    let mut wrong = Vec::new();
    for script in [
        "cat > x.sh <<'EOF'\nfor a in \"${@:2}\"; do echo $a; done\nEOF\nchmod +x x.sh; cat x.sh",
        r#"python3 -c 'print("${@:2}")'"#,
        r#"git commit --allow-empty -m 'fix ${@:2} in bash'"#,
        r#"rm -f nothing # see ${@:2}"#,
        r#"touch t; echo "\${@:2}""#,
        r#"mkdir -p d; grep -rn '${@' d; echo $?"#,
        r#"printf x > t; bash -c 'echo "${@: -1}"' _ a b"#,
        r#"touch t; awk 'BEGIN{print "${*:1}"}'"#,
        r#"touch t; [[ a == '${@:2}' ]]; echo $?"#,
    ] {
        e.like_bash(script, true, &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

impl Env {
    /// The guard refuses the request with `why`, and nothing of it ran.
    fn refused_in_bash(&self, script: &str, why: &str, wrong: &mut Vec<String>) {
        for stubs in [true, false] {
            let (got, err) = self.bash_request(script, true, stubs);
            if got.code != 126 || !got.ran.is_empty() || !got.gone.is_empty() || !err.contains(why)
            {
                wrong.push(format!("stubs={stubs}: {script}\n    got {got:?} {err}"));
            }
        }
    }
}

/// Every place of the syntax that expands a word.
#[test]
fn an_operation_is_refused_wherever_a_bash_request_expands_it() {
    let e = Env::new("breq-places");
    let mut wrong = Vec::new();
    for place in [
        r#"rm -f -- "${@: -9}""#,
        r#"x="${@: -9}" rm -f keep"#,
        r#"x="${@: -9}"; rm -f keep"#,
        r#"export x="${@: -9}"; rm -f keep"#,
        r#"a[${@: -9}]=1; rm -f keep"#,
        r#"rm -f keep > "${@: -9}""#,
        r#"rm -f keep < "${@: -9}""#,
        r#"{ rm -f keep; } > "${@: -9}""#,
        "cat <<X; rm -f keep\n${@: -9}\nX",
        "cat <<X; rm -f keep\n$(echo \"${@: -9}\")\nX",
        r#"cat <<< "${@: -9}"; rm -f keep"#,
        r#"for i in "${@: -9}"; do rm -f keep; done"#,
        r#"case "${@: -9}" in *) rm -f keep;; esac"#,
        r#"case a in "${@: -9}") ;; *) rm -f keep;; esac"#,
        r#"[[ -n "${@: -9}" ]]; rm -f keep"#,
        r#"[[ a == "${@: -9}" ]]; rm -f keep"#,
        r#"[[ ! ( a && "${@: -9}" -eq 1 ) ]]; rm -f keep"#,
        r#"echo $(( ${@: -9} + 1 )); rm -f keep"#,
        r#"v=abc; echo "${v:${@: -9}}"; rm -f keep"#,
        r#"echo $(rm -f -- "${@: -9}")"#,
        r#"echo `rm -f -- "${@: -9}"`"#,
        r#"echo "$(echo "$(rm -f -- "${@: -9}")")""#,
        r#"cat <(echo "${@: -9}"); rm -f keep"#,
        r#"rm -f keep > >(echo "${@: -9}")"#,
        r#"f() { rm -f -- "${@: -9}"; }; f a"#,
        r#"rm -f -- "${x:-${@: -9}}""#,
        r#"rm -f -- "${x:+y}${x-"${@: -9}"}""#,
        r#"x=keep; rm -f -- "${x#"${@: -9}"}""#,
        r#"x=keep; rm -f -- "${x/a/"${@: -9}"}""#,
        r#"if [ -z "${@: -9}" ]; then rm -f keep; fi"#,
        r#"while rm -f -- "${@: -9}"; do break; done"#,
        r#"( rm -f -- "${@: -9}" )"#,
        r#"true && rm -f -- "${@: -9}" &"#,
        r#"! rm -f -- "${@: -9}" | cat"#,
        // places where quotes and line ends do not make text
        r#"rm -f -- "${x:-'${@: -9}'}""#,
        r#"echo "${x-'$(rm -f -- "${@: -9}")'}""#,
        r#"echo $[ ${@: -9} + 1 ]; rm -f keep"#,
        "rm -f -- \"${\\\n@: -9}\"",
        "cat <<X; rm -f keep\n$\\\n{@: -9}\nX",
        "cat <<-X; rm -f keep\n\t${@: -9}\n\tX",
        r#"echo "`echo \"${@: -9}\"`"; rm -f keep"#,
    ] {
        e.refused_in_bash(
            &format!("set -- a b c; {place}"),
            "can give another result in bash",
            &mut wrong,
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Text that the same shell reads again is still looked at as text.
#[test]
fn an_operation_in_text_that_is_read_again_is_refused() {
    let e = Env::new("breq-again");
    let mut wrong = Vec::new();
    for place in [
        r#"eval 'rm -f -- "${@: -9}"'"#,
        r#"command eval 'rm -f -- "${@: -9}"'"#,
        r#"builtin eval 'rm -f -- "${@: -9}"'"#,
        r#"noglob eval 'rm -f -- "${@: -9}"'"#,
        r#"c=eval; $c 'rm -f -- "${@: -9}"'"#,
        r#"trap 'rm -f -- "${@: -9}"' EXIT"#,
        "alias d='rm -f -- \"${@: -9}\"'\nd",
        r#"let 'x = ${@: -9}'; rm -f keep"#,
        r#"functions[g]='rm -f -- "${@: -9}"'; g a"#,
        "cat > y.sh <<'EOF'\nrm -f -- \"${@: -9}\"\nEOF\n. ./y.sh",
        "printf '%s' 'rm -f -- \"${@: -9}\"' > y.sh; source ./y.sh",
        r#". ./lib.sh"#,
    ] {
        e.refused_in_bash(
            &format!("set -- a b c; {place}"),
            "rush: guard: not run",
            &mut wrong,
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
