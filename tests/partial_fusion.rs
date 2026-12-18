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
        let mut p = common::command(program);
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
    // dyld can need several descriptors before Rush enters main. Give it
    // room to start, then leave exactly one slot for the source or trace.
    const LIMIT: libc::rlim_t = 16;
    let occupied = (3..LIMIT - 1)
        .map(|fd| format!("{fd}<&0"))
        .collect::<Vec<_>>()
        .join(" ");
    let script = format!("exec {occupied} && cat big.txt | grep line | wc -l");
    cmd.args(["-c", &script])
        .env("TMPDIR", p.0.dir.join("missing"))
        .env("RUSH_TOOL_STRICT", "1");
    unsafe {
        cmd.pre_exec(|| {
            let lim = libc::rlimit {
                rlim_cur: LIMIT,
                rlim_max: LIMIT,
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

#[test]
fn early_consumers_finish_before_stdin_closes() {
    use std::io::Write;
    use std::time::{Duration, Instant};
    let p = Pipes::new("023-live-input");
    for (cmd, input, expected) in [
        ("cat | grep foo | head -1", "foo\n", "foo\n"),
        ("cat | grep '^foo' | head -1", "bar\nfoo\n", "foo\n"),
        ("cat | sed '1q' | wc -l", "a\n", "       1\n"),
        ("cat | grep -q x | wc -c", "x\n", "       0\n"),
        ("cat | tr a b | cut -c 1 | head -1", "abc\n", "b\n"),
    ] {
        let mut child = p
            .cmd(RUSH)
            .args(["-c", cmd])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut writer = child.stdin.take().unwrap();
        writer.write_all(input.as_bytes()).unwrap();
        // Do not supply EOF until the command has exited.
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                drop(writer);
                let _ = child.kill();
                let _ = child.wait();
                panic!("waited for EOF: {cmd}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(writer);
        let got = child.wait_with_output().unwrap();
        assert!(
            got.status.success() && got.stderr.is_empty(),
            "{cmd} {got:?}"
        );
        assert_eq!(got.stdout, expected.as_bytes(), "{cmd}");
    }
}

#[test]
fn xargs_children_see_empty_input_even_when_the_shell_has_more_data() {
    let p = Pipes::new("023-xargs-stdin");
    for (cmd, groups) in [
        (
            "printf '%s\\n' - | xargs cat | wc -l; cat",
            &["printf|xargs|wc"][..],
        ),
        (
            "printf '%s\\0' - | xargs -0 cat | wc -l; cat",
            &["printf|xargs|wc"],
        ),
        (
            "printf '%s\\n' foo | xargs grep | wc -l; cat",
            &["printf|xargs|wc"],
        ),
        (
            "printf '%s\\0' - | xargs -0 jq . | wc -l; cat",
            &["printf|xargs|wc"],
        ),
        ("printf '%s\\n' -l | xargs wc; cat", &["printf|xargs"]),
        ("printf '%s\\n' -1 | xargs head; cat", &["printf|xargs"]),
        ("printf '%s\\n' -1 | xargs tail; cat", &["printf|xargs"]),
        (
            "printf '%s\\n' /dev/stdin | xargs cat | wc -l; cat",
            &["printf|xargs|wc"],
        ),
    ] {
        if cmd.contains("jq") && !std::path::Path::new("/usr/bin/jq").is_file() {
            continue;
        }
        let run = |name| {
            let mut c = p.cmd(name);
            c.args(["-c", cmd])
                .stdin(fs::File::open(p.0.dir.join("f.txt")).unwrap());
            c
        };
        let got = p.run(&mut run(RUSH), groups);
        assert_eq!(got, run("/bin/zsh").output().unwrap(), "{cmd}");
    }
}

#[test]
fn partial_records_and_split_codepoints_are_preserved() {
    let p = Pipes::new("023-split");
    let row = format!("{}中foo:1\n", "a".repeat(65535));
    fs::write(
        p.0.dir.join("split"),
        format!("{row}{row}foo:2\nbar:3\nfoo:4"),
    )
    .unwrap();
    for (cmd, shape) in [
        ("cat split | grep foo | wc -lc", "cat|grep|wc"),
        ("cat split | grep -n '^foo' | wc -c", "cat|grep|wc"),
        ("cat split | sed -n '$p' | wc -c", "cat|sed|wc"),
        ("cat split | sed 's/foo/ok/g' | wc -c", "cat|sed|wc"),
        ("cat split | tr a z | wc -c", "cat|tr|wc"),
        ("cat split | tr -s a | wc -c", "cat|tr|wc"),
        ("cat split | tr -d a | sort -u | wc -l", "cat|tr|sort|wc"),
        ("cat split | uniq -c | wc -l", "cat|uniq|wc"),
        ("cat split | cut -d: -f2 | wc -c", "cat|cut|wc"),
        ("cat split | awk -F: '{print $2}' | wc -c", "cat|awk|wc"),
        ("cat split | tail -n 2 | wc -c", "cat|tail|wc"),
        ("cat split | head -n 2 | wc -c", "cat|head|wc"),
        ("cat split | shasum -a 256 | cut -c 1-64", "cat|shasum|cut"),
        (
            "cat split | base64 | base64 -D | wc -c",
            "cat|base64|base64|wc",
        ),
        ("cat split | cat -n | wc -lc", "cat|cat|wc"),
    ] {
        p.parity(cmd, &[shape]);
    }
}

#[test]
fn large_data_stays_single_pass_and_does_not_repeat_a_diagnostic() {
    let p = Pipes::new("023-large");
    let path = p.0.dir.join("large");
    let mut f = fs::File::create(path).unwrap();
    use std::io::Write;
    let block = format!("{}foo\n", "a".repeat(1020)).repeat(1024);
    for _ in 0..17 {
        f.write_all(block.as_bytes()).unwrap();
    }
    drop(f);
    p.parity("cat missing large | grep foo | wc -c", &["cat|grep|wc"]);
    p.parity("cat large | grep foo | /usr/bin/head -n 2", &["cat|grep"]);
    p.parity(
        "/bin/cat large | grep foo | head -n 3 | wc -l",
        &["grep|head|wc"],
    );
}

#[test]
fn unsupported_forms_only_split_their_own_edges() {
    let p = Pipes::new("023-decline");
    for (cmd, shapes) in [
        (
            "cat f.txt | grep foo | grep -m1 foo | sort | wc -l",
            &["cat|grep", "sort|wc"][..],
        ),
        (
            "cat f.txt | grep foo | xargs -n 1 echo | sort | wc -l",
            &["cat|grep", "sort|wc"],
        ),
        (
            "grep -m1 foo f.txt | sort | uniq | /bin/cat",
            &["sort|uniq"],
        ),
        (
            "cat f.txt | grep foo | head -n 1 | /bin/cat",
            &["cat|grep|head"],
        ),
        ("cat f.txt | grep x f.txt | sort", &["grep|sort"]),
        (
            "set -o pipefail; cat big.txt | grep -q line | wc -l",
            &["grep|wc"],
        ),
        (
            "set -o pipefail; cat big.txt | sed '1q' | wc -l",
            &["sed|wc"],
        ),
        ("set -o pipefail; cat big.txt | grep -l line", &[]),
        ("cat f.txt | grep -n -C1 foo | wc -c", &["cat|grep|wc"]),
        ("cat f.txt | wc -l | cat -", &["cat|wc|cat"]),
        (
            "cat f.txt | tr -s a | /bin/cat | tail -1 | wc -c",
            &["cat|tr", "tail|wc"],
        ),
        (
            "cat f.txt | grep foo | sort | uniq -d | wc -l",
            &["cat|grep|sort|uniq|wc"],
        ),
    ] {
        p.parity(cmd, shapes);
    }
}

#[test]
fn real_writers_are_boundaries_and_execute_exactly_once() {
    let p = Pipes::new("023-tee");
    let out = p.run(
        p.cmd(RUSH)
            .args(["-c", "cat f.txt | grep foo | tee -a saved | sort | wc -l"]),
        &["cat|grep", "sort|wc"],
    );
    assert!(out.status.success());
    assert_eq!(out.stdout, b"       2\n");
    assert_eq!(
        fs::read(p.0.dir.join("saved")).unwrap(),
        b"beta foo\nepsilon foo bar\n"
    );
}

#[test]
fn short_reads_do_not_swallow_diagnostics_on_later_operands() {
    let p = Pipes::new("023-small-finish");
    p.parity(
        "cat f.txt missing | grep -l foo | cat -n",
        &["cat|grep|cat"],
    );
    p.parity("cat f.txt missing | head -1", &["cat|head"]);
    p.parity("cat -n f.txt missing | head -1", &["cat|head"]);
    p.parity("cat f.txt missing | grep -q foo", &["cat|grep"]);
    p.parity("grep foo f.txt missing | head -1", &["grep|head"]);
    p.parity("cut -c1 f.txt missing | head -1", &["cut|head"]);
    p.parity("sed -n 1p f.txt missing | head -1", &["sed|head"]);
    p.parity(
        "grep -E '^a' f.txt missing | grep -l alpha | sort",
        &["grep|grep|sort"],
    );
}

#[test]
fn final_jq_sees_the_original_terminal_even_after_an_external_stage() {
    use std::os::fd::{FromRawFd, OwnedFd};
    if !std::path::Path::new("/usr/bin/jq").is_file() {
        return common::skipped("no /usr/bin/jq");
    }
    let p = Pipes::new("023-tty");
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: successful openpty returns two newly owned descriptors.
    let (_master, slave) = unsafe {
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut()
            ),
            0
        );
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    };
    fs::write(p.0.dir.join("sample"), "{\"name\":\"alice\"}\n").unwrap();
    let got = p.run(
        p.cmd(RUSH)
            .args(["-c", "/bin/cat sample | grep name | jq .name"])
            .stdout(slave)
            .env("RUSH_TOOL_STRICT", "1"),
        &[],
    );
    assert_eq!(got.status.code(), Some(125));
    assert_eq!(got.stderr, b"rush: jq: not an in-process form\n");
}

#[test]
fn lines_spanning_many_blocks_keep_their_prefix_and_last_line() {
    let p = Pipes::new("023-long-lines");
    let mut data = vec![b'x'; 1024 * 1024 + 17];
    data.extend_from_slice(b":needle\n");
    // Keep the next newline precisely on a block boundary for sed lookahead.
    data.resize(18 * 65536 - 1, b'y');
    data.extend_from_slice(b"\nz:last");
    fs::write(p.0.dir.join("long"), data).unwrap();
    for (cmd, expected) in [
        ("cat long | grep needle | cut -d: -f2", "needle\n"),
        ("cat long | grep '^x' | cut -d: -f2", "needle\n"),
        ("grep needle long | cut -d: -f2", "needle\n"),
        ("grep '^x' long | cut -d: -f2", "needle\n"),
        ("cat long | sed -n '$p'", "z:last"),
        ("cat long | awk -F: '{print $2}'", "needle\n\nlast\n"),
        ("cat long | uniq | wc -c", " 1179654\n"),
        ("cut -d: -f2 long | head -n 1", "needle\n"),
        ("cat long | cut -d: -f2 | head -n 1", "needle\n"),
    ] {
        let out = p
            .cmd(RUSH)
            .args(["-c", cmd])
            .env("RUSH_TOOL_STRICT", "1")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{cmd}");
        assert!(out.stderr.is_empty(), "{cmd}: {:?}", out.stderr);
        assert_eq!(out.stdout.len(), expected.len(), "{cmd}");
        assert_eq!(out.stdout, expected.as_bytes(), "{cmd}");
    }
}
