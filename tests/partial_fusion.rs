//! Issue 023: keep complete and partial pipelines in one pass. The trace
//! lists actual connected tools, never their arguments or raw input.
mod common;

use common::{isolated, Fixture, RUSH};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output, Stdio};

struct Pipes(Fixture);

impl Pipes {
    fn new(tag: &str) -> Self {
        Self(Fixture::new(tag))
    }

    fn cmd(&self, program: &str) -> Command {
        let dir = &self.0.dir;
        let mut p = Command::new(program);
        isolated(&mut p)
            .current_dir(dir)
            .env("HOME", dir)
            .env("PWD", dir)
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("TMPDIR", dir)
            .env("RUSH_DAEMON_DIR", dir.join("inactive"))
            .stdin(Stdio::null());
        p
    }

    fn run(&self, p: &mut Command, groups: &[&str]) -> Output {
        let trace = self.0.dir.join("fused");
        fs::write(&trace, "").unwrap();
        let out = p.env("RUSH_FUSE_TRACE", &trace).output().unwrap();
        // Separate groups may finish in either order.
        let text = fs::read_to_string(trace).unwrap();
        let mut actual = text.lines().collect::<Vec<_>>();
        let mut expected: Vec<_> = groups.iter().map(|g| format!("fused\t{g}")).collect();
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(actual, expected, "{p:?} {out:?}");
        out
    }

    fn parity(&self, script: &str, groups: &[&str]) {
        for locale in ["C", "en_US.UTF-8"] {
            let args = ["-c", script];
            let expected = self
                .cmd("/bin/zsh")
                .args(args)
                .env("LC_ALL", locale)
                .output()
                .unwrap();
            let got = self.run(self.cmd(RUSH).args(args).env("LC_ALL", locale), groups);
            assert_eq!(got, expected, "{locale} {script}");
        }
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.0.dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn whole_prefix_middle_suffix_and_two_islands() {
    let p = Pipes::new("023-regions");
    for (cmd, groups) in [
        ("cat f.txt | grep foo | wc -l", &["cat|grep|wc"][..]),
        ("cat f.txt | grep foo | /usr/bin/wc -l", &["cat|grep"]),
        ("/bin/cat f.txt | grep foo | wc -l", &["grep|wc"]),
        (
            "/bin/cat f.txt | grep foo | cut -d' ' -f1 | /usr/bin/sort",
            &["grep|cut"],
        ),
        (
            "cat f.txt | grep foo | /bin/cat | sort | uniq",
            &["cat|grep", "sort|uniq"],
        ),
        (
            "cat f.txt | grep foo | sort -k 2 | uniq | wc -l",
            &["cat|grep", "uniq|wc"],
        ),
        ("cat f.txt | grep foo | wc -l > /dev/null", &["cat|grep"]),
        ("cat < f.txt | grep foo | wc -l", &["grep|wc"]),
        ("cat f.txt | LC_ALL=C grep foo | wc -l", &[]),
        ("cat f.txt | /usr/bin/grep foo | wc -l", &[]),
        (
            "printf 'abc\\ndef\\n' | grep a | wc -l",
            &["printf|grep|wc"],
        ),
        ("echo abc | grep z | wc -l", &["echo|grep|wc"]),
    ] {
        p.parity(cmd, groups);
    }
}

#[test]
fn statuses_are_folded_in_logical_order() {
    let p = Pipes::new("023-status");
    for (cmd, groups) in [
        ("cat f.txt | grep absent | /bin/cat", &["cat|grep"][..]),
        (
            "set -o pipefail; cat f.txt | grep absent | /bin/cat",
            &["cat|grep"],
        ),
        (
            "set -o pipefail; /bin/cat f.txt | grep absent | wc -l",
            &["grep|wc"],
        ),
        (
            "set -o pipefail; grep foo missing | wc -l | /bin/cat",
            &["grep|wc"],
        ),
        ("set -o pipefail; (exit 7) | grep foo | wc -l", &["grep|wc"]),
        (
            "set -o pipefail; grep foo missing | wc -l | (cat; exit 9)",
            &["grep|wc"],
        ),
        ("! cat f.txt | grep foo | /bin/cat", &["cat|grep"]),
        (
            "set -o pipefail; cat big.txt | grep line | head -n 1",
            &["cat|grep"],
        ),
        ("set -o pipefail; grep line big.txt | head -n 1", &[]),
        ("cat empty.txt | grep foo | wc -l", &["cat|grep|wc"]),
    ] {
        p.parity(cmd, groups);
    }
}

#[test]
fn fully_fused_stream_does_not_need_a_scratch_file_or_spare_pipe() {
    use std::os::unix::process::CommandExt;
    let p = Pipes::new("023-pure-memory");
    let mut cmd = p.cmd(RUSH);
    cmd.args(["-c", "cat big.txt | grep line | wc -l"])
        .env("TMPDIR", p.0.dir.join("missing"))
        .env("RUSH_TOOL_STRICT", "1");
    // 0, 1 and 2 plus one source file or the trace. No descriptor pair.
    unsafe {
        cmd.pre_exec(|| {
            let lim = libc::rlimit {
                rlim_cur: 4,
                rlim_max: 4,
            };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &lim) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let got = p.run(&mut cmd, &["cat|grep|wc"]);
    assert!(got.status.success(), "{got:?}");
    assert_eq!(got.stdout, b"   30000\n");
    assert!(got.stderr.is_empty(), "{got:?}");
}

#[test]
fn nul_find_jq_and_plain_globs_merge_when_safe() {
    if !std::path::Path::new("/usr/bin/jq").is_file() {
        return common::skipped("no /usr/bin/jq");
    }
    let p = Pipes::new("023-json");
    for (file, name) in [("a b.json", "anna"), ("b\nc.json", "bb"), ("d.json", "abc")] {
        fs::write(
            p.0.dir.join("sub").join(file),
            format!("{{\"name\":\"{name}\"}}\n"),
        )
        .unwrap();
    }
    p.parity(
        "find sub -name '*.json' -print0 | xargs -0 jq -r .name | grep '^a' | sort",
        &["find|xargs|grep|sort"],
    );
    p.parity(
        "jq -r .name sub/*.json | grep '^a' | sort",
        &["jq|grep|sort"],
    );
    p.parity("cat sub/d.json | jq -r .name | wc -c", &["cat|jq|wc"]);
    p.parity("find sub -name '*.rs' | sort | uniq", &["find|sort|uniq"]);
    p.parity(
        "jq --arg f name -r '.[$f]' sub/*.json | grep '^a' | sort",
        &["grep|sort"],
    );
}

#[test]
fn an_external_stage_and_its_input_are_never_replayed() {
    let p = Pipes::new("023-once");
    p.script("once", "echo invoked >> calls\nexec /bin/cat");
    for (cmd, groups, output, code) in [
        (
            "cat f.txt | grep foo | ./once | grep beta | wc -l",
            &["cat|grep", "grep|wc"][..],
            "       1\n",
            0,
        ),
        ("./once < f.txt | grep foo | wc -m", &[], "      25\n", 0),
        (
            "./once < f.txt | grep foo | cut -d' ' -f1 | wc -m",
            &["grep|cut"],
            "      13\n",
            0,
        ),
        (
            "cat f.txt | grep foo | ./once | grep xyz | wc -l",
            &["cat|grep", "grep|wc"],
            "       0\n",
            0,
        ),
        (
            "cat f.txt | grep foo | ./once | wc -m",
            &["cat|grep"],
            "      25\n",
            0,
        ),
    ] {
        fs::write(p.0.dir.join("calls"), "").unwrap();
        let got = p.run(p.cmd(RUSH).args(["-c", cmd]), groups);
        assert_eq!(got.status.code(), Some(code), "{cmd}: {got:?}");
        assert_eq!(got.stdout, output.as_bytes(), "{cmd}");
        assert!(got.stderr.is_empty(), "{got:?}");
        assert_eq!(fs::read(p.0.dir.join("calls")).unwrap(), b"invoked\n");
    }
}

#[test]
fn preserve_stdin_and_dont_repeat_errors_or_command_substitutions() {
    let p = Pipes::new("023-preserve");
    for (cmd, groups) in [
        ("cat missing f.txt | grep foo | wc -m", &["cat|grep"][..]),
        ("grep foo | wc -m", &[]),
        ("cat f.txt | grep foo | head -n 1; cat", &["cat|grep|head"]),
        ("cat f.txt | grep foo | sed -n '1q'; cat", &["cat|grep|sed"]),
        ("cat f.txt | wc -c; cat", &["cat|wc"]),
    ] {
        let run = |name| {
            let mut c = p.cmd(name);
            c.args(["-c", cmd])
                .stdin(fs::File::open(p.0.dir.join("f.txt")).unwrap());
            c
        };
        let got = p.run(&mut run(RUSH), groups);
        assert_eq!(got, run("/bin/zsh").output().unwrap(), "{cmd}");
    }
    let cmd = "cat f.txt | grep \"$(echo ran >> calls; echo foo)\" | wc -l";
    let got = p.run(p.cmd(RUSH).args(["-c", cmd]), &[]);
    assert_eq!(got.stdout, b"       2\n");
    assert_eq!(fs::read(p.0.dir.join("calls")).unwrap(), b"ran\n");
}

#[test]
fn path_functions_disabled_tools_and_strict_declines_still_work() {
    let p = Pipes::new("023-boundaries");
    p.script("grep", "exec /usr/bin/grep beta");
    let cmd = "cat f.txt | grep foo | sort | wc -l";
    let got = p.run(
        p.cmd(RUSH).args(["-c", cmd]).env("PATH", ".:/usr/bin:/bin"),
        &["sort|wc"],
    );
    assert_eq!(got.stdout, b"       1\n");
    let got = p.run(
        p.cmd(RUSH)
            .args(["-c", &format!("grep() {{ /usr/bin/grep beta; }}; {cmd}")]),
        &["sort|wc"],
    );
    assert_eq!(got.stdout, b"       1\n");
    let got = p.run(p.cmd(RUSH).args(["-c", cmd]).env("RUSH_EXTERNAL", "1"), &[]);
    assert_eq!(got.stdout, b"       2\n");
    let got = p.run(
        p.cmd(RUSH)
            .args(["-c", "cat f.txt | grep foo | wc -m"])
            .env("RUSH_TOOL_STRICT", "1"),
        &["cat|grep"],
    );
    assert_eq!(got.status.code(), Some(125));
    assert_eq!(got.stderr, b"rush: wc: not an in-process form\n");
}

#[test]
fn zsh_lastpipe_reads_and_assignments_keep_their_state() {
    let p = Pipes::new("023-lastpipe");
    for cmd in [
        "cat f.txt | grep beta | read line; echo \"$line\"",
        "cat f.txt | grep absent | value=ok; echo \"$? $value\"",
        "cat f.txt | grep beta | { read line; cd sub; }; echo \"$line\"; pwd",
    ] {
        let inv = format!(
            "eval '{cmd}' < /dev/null && pwd -P >| {}/cwd",
            p.0.dir.display()
        );
        let expected = p.cmd("/bin/zsh").args(["-c", &inv]).output().unwrap();
        let cwd = fs::read(p.0.dir.join("cwd")).unwrap();
        fs::write(p.0.dir.join("cwd"), "").unwrap();
        let got = p.run(p.cmd(RUSH).args(["--agent-prefix", &inv]), &["cat|grep"]);
        assert_eq!(got, expected, "{cmd}");
        assert_eq!(fs::read(p.0.dir.join("cwd")).unwrap(), cwd);
    }
}
