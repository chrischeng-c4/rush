//! Issue 021: use the original shell as the oracle for entire read-only pipelines.
//! Assert shell routing separately from the optional in-process tool check.
mod common;

use common::{Fixture, RUSH};
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Stdio;

struct Pipes {
    fx: Fixture,
}

impl Pipes {
    fn new(name: &str) -> Self {
        let fx = Fixture::new(name);
        let d = &fx.dir;
        symlink(RUSH, d.join("zsh")).unwrap();
        fs::create_dir_all(d.join("src/nested")).unwrap();
        fs::create_dir(d.join("data")).unwrap();
        for (path, body) in [
            ("src/a.rs", "TODO a\nok\n"),
            ("src/b.rs", "ok\n"),
            ("src/nested/c.rs", "TODO c\n"),
            ("src/nested/.hidden.rs", "TODO hidden\n"),
            ("data/one file.json", "{\"name\":\"abc\"}\n"),
            ("data/with'quote.json", "{\"name\":\"anna\"}\n"),
            ("data/line\nbreak.json", "{\"name\":\"bob\"}\n"),
            ("data/中文\\字.json", "{\"name\":\"amy\"}\n"),
            ("config.json", "{\"items\":[{\"name\":\"abc\",\"active\":true},{\"name\":\"bob\",\"active\":false}]}\n"),
            ("bad.json", "{bad\n"),
        ] {
            fs::write(d.join(path), body).unwrap();
        }
        Self { fx }
    }

    fn run(&self, cmd: &str, locale: &str, strict: bool) {
        self.run_with_path(cmd, locale, strict, "/usr/bin:/bin");
    }

    fn run_with_path(&self, cmd: &str, locale: &str, strict: bool, path: &str) {
        let d = &self.fx.dir;
        let snap = d.join("shell-snapshots/snapshot-zsh-pipes.sh");
        let preamble = if snap.exists() {
            format!(
                "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB \
                 NO_BARE_GLOB_QUAL 2>/dev/null || true && ",
                snap.display()
            )
        } else {
            String::new()
        };
        let inv = format!(
            "{preamble}eval '{}' < /dev/null && pwd -P >| {}/cwd",
            cmd.replace('\'', "'\"'\"'"),
            d.display()
        );
        let mut expected = None;
        for entry in ["zsh", "prefix", "shim"] {
            let trace = d.join("trace");
            let cwd = d.join("cwd");
            let _ = fs::remove_file(&trace);
            let _ = fs::remove_file(&cwd);
            let mut p = match entry {
                "zsh" => common::command("/bin/zsh"),
                "prefix" => common::command(RUSH),
                _ => common::command(d.join("zsh")),
            };
            common::isolated(&mut p)
                .current_dir(d)
                .env("HOME", d)
                .env("ZDOTDIR", d)
                .env("TMPDIR", d)
                .env("PWD", d)
                .env("RUSH_DAEMON_DIR", d.join("inactive"))
                .env("RUSH_AGENT_TRACE", &trace)
                .env("LC_ALL", locale)
                .env("PATH", path)
                .stdin(Stdio::null())
                .arg(if entry == "prefix" {
                    "--agent-prefix"
                } else {
                    "-c"
                })
                .arg(&inv);
            if strict && entry != "zsh" {
                p.env("RUSH_TOOL_STRICT", "1");
            }
            let out = p.output().unwrap();
            let result = (
                out.status.code(),
                out.stdout,
                out.stderr,
                fs::read(cwd).ok(),
            );
            if let Some(reference) = &expected {
                assert_eq!(&result, reference, "{entry} {locale}: {cmd}");
                let events = fs::read_to_string(trace).unwrap();
                assert!(events.starts_with("rush\t"), "{entry} {cmd} {events}");
                assert_eq!(events.lines().count(), 1, "{entry} {cmd} {events}");
            } else {
                expected = Some(result);
            }
        }
    }

    fn snapshot(&self, opts: &str) {
        let dir = self.fx.dir.join("shell-snapshots");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("snapshot-zsh-pipes.sh"),
            format!("setopt extendedglob {opts}\nexport PATH='/usr/bin:/bin'\n"),
        )
        .unwrap();
    }
}

#[test]
fn snapshot_globs_compose_with_jq_and_grep() {
    let p = Pipes::new("021-snapshot-glob");
    let d = &p.fx.dir;
    p.snapshot("nocaseglob numericglobsort");
    fs::create_dir(d.join("src/Lib")).unwrap();
    symlink("Lib", d.join("src/alias")).unwrap();
    fs::write(d.join("src/Lib/Module10.RS"), "TODO ten\n").unwrap();
    fs::write(d.join("src/Lib/Module2.rs"), "TODO two\n").unwrap();
    fs::write(d.join("data/Item10.JSON"), "{\"name\":\"ten\"}\n").unwrap();
    fs::write(d.join("data/Item2.json"), "{\"name\":\"two\"}\n").unwrap();
    fs::write(d.join("data/.skip.json"), "{\"name\":\"skip\"}\n").unwrap();
    for locale in ["C", "en_US.UTF-8"] {
        for cmd in [
            "grep -l TODO src/**/*.rs | sort",
            "printf '%s\\n' ./SRC/lib/*.rs",
            "printf '%s\\n' src/*/module2.rs",
            "printf '%s\\n' src/../sRc/**/*.RS",
            "printf '%s\\n' src/lib/[M]*.rs",
            "echo src/lib/[m]*.rs",
            "echo src/lib/*.none",
            "jq -r '.name' data/*.json",
            "jq -r '.name' DATA/iTeM*.json | grep '^t'",
            "jq -r '.name' data/.*.JSON",
            "jq -r '.name' data/*.none",
            "printf '%s\\n' 'src/*.rs' src/lib/'m'*.rs",
            "case A in a*) echo wrong;; *) echo ok;; esac",
            "[[ Foo == f* ]] || echo case-sensitive",
        ] {
            p.run(cmd, locale, true);
        }
        p.run("jq -r --arg key name '.[$key]' data/*.json", locale, false);
    }
}

#[test]
fn snapshot_numeric_globs_compare_digit_runs_without_overflow() {
    let p = Pipes::new("021-snapshot-order");
    for stem in [
        "d0",
        "d00",
        "d1",
        "d1z",
        "d002",
        "d02",
        "d2",
        "d9",
        "d10",
        "d020",
        "d2z10",
        "d2z3",
        "d002z3",
        "d100000000000000000000001",
        "d99999999999999999999999",
        "D12",
        "Ä1",
        "ä2",
        "中文12",
        "中文3",
    ] {
        fs::write(p.fx.dir.join(format!("{stem}.log")), "").unwrap();
    }
    for opts in [
        "numericglobsort",
        "nocaseglob",
        "numericglobsort nocaseglob",
    ] {
        p.snapshot(opts);
        for locale in ["C", "en_US.UTF-8"] {
            for cmd in ["echo d*.log", "echo *.log", "echo ä*.log", "echo d?.log"] {
                p.run(cmd, locale, true);
            }
        }
    }
}

#[test]
fn glob_grep_and_pipeline_status() {
    let p = Pipes::new("021-glob");
    for locale in ["C", "en_US.UTF-8"] {
        for cmd in [
            "grep -l TODO src/**/*.rs | sort",
            "printf '%s\\n' src/**/*.rs",
            "echo src/**/*.none",
            "grep -n TODO src/*.rs | head -n 1",
            "find src -name '*.rs' | xargs grep -l TODO | sort",
            "set -o pipefail; grep -l absent src/*.rs | wc -l",
            "grep -l absent src/*.rs | wc -l",
        ] {
            p.run(cmd, locale, true);
        }
    }
}

#[test]
fn find_xargs_keep_filename_boundaries() {
    let p = Pipes::new("021-nul");
    for locale in ["C", "en_US.UTF-8"] {
        for cmd in [
            "find data -type f -name '*.json' -print0",
            "find data -type f -name '*.json' -print0 | xargs -0 grep -l name | sort",
            "find data -name '*.none' -print0 | xargs -0 echo",
            "find src -name '*.rs' -print0 | xargs -0 wc -l | sort",
        ] {
            p.run(cmd, locale, true);
        }
    }
}

#[test]
fn nul_xargs_large_input_keeps_host_batch_boundaries() {
    let p = Pipes::new("021-long-nul");
    for (width, count) in [(240, 1000), (8, 10001)] {
        let input = format!("{}\0", "a".repeat(width)).repeat(count);
        fs::write(p.fx.dir.join("long.bin"), input).unwrap();
        // Hash the raw output, including newlines at batch boundaries.
        p.run("xargs -0 echo < long.bin | shasum", "C", false);
        p.run("cat long.bin | xargs -0 echo | shasum", "C", false);
    }
}

#[test]
fn nul_xargs_never_turns_a_filename_into_a_shell_command() {
    let p = Pipes::new("021-nul-literal");
    fs::write(
        p.fx.dir.join("names.bin"),
        b"$(printf wrong)\0xx'yy\0\\backslash\0*literal*\0two\nlines\0",
    )
    .unwrap();
    p.run("xargs -0 echo < names.bin", "C", true);
}

#[test]
fn nul_arguments_do_not_rewrite_non_utf8_bytes() {
    let p = Pipes::new("021-raw");
    fs::write(p.fx.dir.join("input.bin"), b"one\0tw\xffo\0").unwrap();
    for locale in ["C", "en_US.UTF-8"] {
        p.run("xargs -0 echo < input.bin", locale, false);
    }
}

#[test]
fn jq_composes_with_globs_find_xargs_and_grep() {
    let p = Pipes::new("021-jq");
    for locale in ["C", "en_US.UTF-8"] {
        for cmd in [
            "jq -r '.name' data/*.json | sort",
            "jq -r '.items[] | select(.active) | .name' config.json | grep '^a' | head -n 2",
            "cat config.json | jq -r '.items[].name' | grep '^a'",
            "find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a' | sort",
            "jq -e '.items[] | select(.name == \"no\")' config.json",
        ] {
            p.run(cmd, locale, true);
        }
    }
}

#[test]
fn jq_treats_multiple_files_as_one_input_stream() {
    let p = Pipes::new("021-jq-stream");
    for (name, data) in [
        ("part1", "{\"name\":"),
        ("part2", "\"joined\"}\n"),
        ("num1", "1"),
        ("num2", "2"),
        ("false", "false\n"),
    ] {
        fs::write(p.fx.dir.join(name), data).unwrap();
    }
    for locale in ["C", "en_US.UTF-8"] {
        p.run("jq -r .name part1 part2", locale, true);
        p.run("jq -c . num1 num2", locale, true);
        p.run("jq -e . config.json false", locale, true);
        p.run("jq -e . false config.json", locale, true);
    }
}

#[test]
fn jq_multiple_file_failures_preserve_output_status_and_filename() {
    let p = Pipes::new("021-jq-file-errors");
    let d = &p.fx.dir;
    fs::write(d.join("first"), "{\"name\":\"alpha\"}\n").unwrap();
    fs::write(d.join("last"), "{\"name\":\"beta\"}\n").unwrap();
    fs::write(d.join("wrong-type"), "\"text\"\n").unwrap();
    fs::write(d.join("large"), "{\"name\":\"once\"}\n".repeat(16000)).unwrap();
    fs::write(d.join("list"), b"first\0bad.json\0last\0").unwrap();
    for locale in ["C", "en_US.UTF-8"] {
        for cmd in [
            "jq -r .name first bad.json last",
            "jq -r .name first nonexistent last",
            "jq -er .name first wrong-type last",
            "jq -r .name large bad.json last | wc -l",
            "jq -r .name first - last < bad.json",
            "xargs -0 jq -r .name < list",
            "set -o pipefail; cat list | xargs -0 jq -r .name | grep alpha",
        ] {
            p.run(cmd, locale, false);
        }
    }
}

#[test]
fn large_input_or_output_uses_native_jq_before_any_output_is_exposed() {
    let p = Pipes::new("021-jq-limits");
    let d = &p.fx.dir;
    fs::write(d.join("blank"), " ".repeat(1 << 20)).unwrap();
    fs::write(
        d.join("big"),
        format!("{{\"key\":\"{}\"}}\n", "x".repeat(540000)),
    )
    .unwrap();
    fs::write(d.join("small"), "{\"key\":\"done\"}\n").unwrap();
    p.run("jq -r .key blank small", "C", false);
    p.run("jq -r '.key,.key' big small | wc -c", "C", false);
    p.run("jq -r .key /dev/null small", "C", false);
}

#[test]
fn jq_error_handling_in_command_substitutions_keeps_the_native_status() {
    let p = Pipes::new("021-jq-subst");
    fs::write(p.fx.dir.join("stream"), "\"text\"\n{\"name\":\"amy\"}\n").unwrap();
    for cmd in [
        "jq -n '\"text\" | .name'",
        "v=$(jq -r .name stream); echo \"$?:$v\"",
        "v=$(jq -r .name < stream); echo \"$?:$v\"",
        "v=$(jq -r .name data/*.json); printf '%s\\n' \"$v\"",
        "v=$(find data -type f -print0 | xargs -0 jq -r .name | sort); echo \"$v\"",
    ] {
        p.run(cmd, "C", false);
    }
}

#[test]
fn jq_can_delegate_a_large_stdin_without_blocking_on_its_output() {
    use std::time::{Duration, Instant};
    let p = Pipes::new("021-jq-large-stdin");
    let d = &p.fx.dir;
    // The first record requires the installed version's error message.
    // Both the remaining input and the resulting output exceed a pipe.
    let data = "\"bad\"\n".to_string() + &"{\"name\":\"alpha\"}\n".repeat(30000);
    fs::write(d.join("stream.json"), data).unwrap();
    let inv = format!(
        "eval 'jq -r .name < stream.json' < /dev/null && pwd -P >| {}/cwd",
        d.display()
    );
    let run = |exe: &str, flag: &str| {
        let out = d.join("out");
        let mut child = common::isolated(&mut common::command(exe))
            .current_dir(d)
            .args([flag, &inv])
            .env("HOME", d)
            .env("ZDOTDIR", d)
            .env("PWD", d)
            .env("TMPDIR", d)
            .env("RUSH_DAEMON_DIR", d.join("disabled"))
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out).unwrap())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{exe} blocked forwarding stdin to jq");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let result = child.wait_with_output().unwrap();
        (result.status, result.stderr, fs::read(out).unwrap())
    };
    let want = run("/bin/zsh", "-c");
    let got = run(RUSH, "--agent-prefix");
    assert_eq!(got.0, want.0);
    assert_eq!(got.1, want.1);
    assert!(got.2 == want.2, "truncated or duplicated jq output");
}

#[test]
fn jq_reports_the_same_error_in_and_out_of_pipes() {
    let p = Pipes::new("021-bad-json");
    for locale in ["C", "en_US.UTF-8"] {
        p.run("jq -r .name bad.json", locale, true);
        p.run("set -o pipefail; cat bad.json | jq . | wc -l", locale, true);
    }
}

#[test]
fn custom_jq_in_path_is_respected_inside_and_outside_xargs() {
    use std::os::unix::fs::PermissionsExt;
    let p = Pipes::new("021-custom-jq");
    let script = p.fx.dir.join("jq");
    fs::write(&script, "#!/bin/sh\nprintf 'custom <%s>\\n' \"$@\"\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    for path in [":/usr/bin:/bin", "./:/usr/bin:/bin"] {
        p.run_with_path("jq -r .name data/*.json", "C", false, path);
        p.run_with_path(
            "find data -type f -print0 | xargs -0 jq -r .name",
            "C",
            false,
            path,
        );
    }
    p.run_with_path(
        "cat config.json | jq -r .name",
        "C",
        false,
        &format!("{}:/usr/bin:/bin", p.fx.dir.display()),
    );
}

#[test]
fn nul_xargs_preserves_empty_records_and_the_last_unterminated_argument() {
    let p = Pipes::new("021-xargs-end");
    fs::write(p.fx.dir.join("records"), b"\0ab\0\0c d\0no terminator").unwrap();
    for cmd in [
        "xargs -0 < records",
        "xargs -r -0 -- echo < records",
        "cat records | (v=$(xargs -0 echo); echo \"$v\")",
        "cat records | xargs -0 echo | wc -c",
    ] {
        p.run(cmd, "C", false);
    }
}

#[test]
fn strict_nul_xargs_declines_large_input_without_starting_a_batch() {
    let p = Pipes::new("021-strict-batch");
    let d = &p.fx.dir;
    fs::write(d.join("input"), b"data/item.json\0".repeat(5000)).unwrap();
    let result = common::run_in(
        d,
        RUSH,
        &["-c", "xargs -0 echo < input"],
        None,
        &[("PATH", "/usr/bin:/bin"), ("RUSH_TOOL_STRICT", "1")],
    );
    assert_eq!(result.code, 125);
    assert!(result.stdout.is_empty());
    assert!(result.stderr.contains("xargs: not an in-process form"));
}

#[test]
fn external_tool_is_not_a_shell_fallback() {
    let p = Pipes::new("021-external");
    for cmd in [
        "jq -n",
        "jq -n 'true' config.json",
        "jq -c '.items[.index]' config.json",
        "jq -r '.items | length - 1' config.json",
        "jq -c '.items | map(.name) | join(\",\")' config.json",
        "jq -rs 'map(.name) | sort[]' data/*.json",
        "jq -r '.items[].name' config.json | tr '[:lower:]' '[:upper:]'",
        "jq -r '.items[].name' config.json | tr '[:upper:]' '[:lower:]'",
        "jq -r '.items[].name' config.json | awk '/a\\.b/ { print $1 }'",
        "jq -r '.items[].name' config.json | awk 'END {print NR+1}'",
        "jq -r '.items[].name' config.json | awk '/a/{n++} END{print n+1}'",
        "jq -r '.items[].name' config.json | awk 'NR>1{print $1} END{print NR}'",
        "find data -type f -print0 | xargs -0 jq -r --arg key name '.[$key]' | sort",
        "jq -r --arg k name '.items[] | .[$k]' config.json | sort",
        "git --version | grep '^git version'",
        "find data -name '*.json' -print0 | xargs -0 -n 1 jq -r '.name' | sort",
    ] {
        p.run(cmd, "C", false);
    }
}
