//! Behaviour that is specific to rush: extensions, explicit errors, invocation, the interactive mode.

mod common;
use common::{run_in, rush, Fixture, RUSH};

#[test]
fn unsupported_syntax_is_an_explicit_error() {
    let f = Fixture::new("unsupported");
    let cases = [
        ("[[ a == b ]]", "[["),
        ("a=(1 2 3)", "arrays"),
        ("x+=1", "+="),
        ("function f { echo; }", "function"),
        ("diff <(echo a) <(echo b)", "process substitution"),
        ("echo a |& cat", "|&"),
        ("(( x = 1 ))", "(("),
        ("select x in a b; do echo; done", "select"),
        ("echo ${!x}", "${"),
    ];
    for (script, needle) in cases {
        let o = rush(&f.dir, &format!("echo before; {script}"));
        assert_eq!(o.code, 2, "{script}: {}", o.stderr);
        assert_eq!(
            o.stdout, "",
            "{script}: nothing may run when the script does not parse"
        );
        assert!(o.stderr.contains("not supported"), "{script}: {}", o.stderr);
        assert!(o.stderr.contains(needle), "{script}: {}", o.stderr);
    }
    for name in ["declare", "typeset", "let", "shopt"] {
        let o = rush(&f.dir, &format!("{name} x; echo after $?"));
        assert!(
            o.stderr.contains("not supported by rush"),
            "{name}: {}",
            o.stderr
        );
        assert_eq!(o.stdout, "after 2\n", "{name}");
    }
    // job control exists only in an interactive shell on a terminal
    for name in ["fg", "bg"] {
        let o = rush(&f.dir, &format!("{name}; echo after $?"));
        assert!(o.stderr.contains("no job control"), "{name}: {}", o.stderr);
        assert_eq!(o.stdout, "after 1\n", "{name}");
    }
}

#[test]
fn syntax_errors_exit_with_status_2() {
    let f = Fixture::new("syntax");
    for script in [
        "if true; then echo a",
        "echo 'unterminated",
        "echo a | | b",
        "for do done",
        "echo $(echo a",
        "fi",
        "cat <<EOF\nno end",
    ] {
        let o = rush(&f.dir, script);
        assert_eq!(o.code, 2, "{script}: {}", o.stderr);
        assert!(o.stderr.starts_with("rush: "), "{script}: {}", o.stderr);
    }
}

#[test]
fn expansion_errors_stop_the_script() {
    let f = Fixture::new("experr");
    for script in [
        "echo ${nope?custom message}; echo not reached",
        "echo $((1/0)); echo not reached",
        "readonly R=1; R=2; echo not reached",
        "set -u; echo $undefined_var; echo not reached",
        "echo $((1 +)); echo not reached",
    ] {
        let o = rush(&f.dir, script);
        assert_eq!(o.code, 1, "{script}");
        assert_eq!(o.stdout, "", "{script}");
        assert!(!o.stderr.is_empty(), "{script}");
    }
    let o = rush(&f.dir, "echo ${nope?custom message}");
    assert!(o.stderr.contains("nope: custom message"), "{}", o.stderr);
}

#[test]
fn extensions_beyond_bash_3() {
    let f = Fixture::new("ext");
    let o = rush(
        &f.dir,
        "echo a &>> o.txt; ls nofile &>> o.txt; wc -l < o.txt",
    );
    assert_eq!(o.stdout.trim(), "2");
    let o = rush(&f.dir, "printf '%q\\n' 'a b' plain");
    assert_eq!(o.stdout, "'a b'\nplain\n");
}

#[test]
fn last_command_replaces_the_shell() {
    let f = Fixture::new("exec");
    let me = std::process::id().to_string();
    // with the exec optimization the child `sh` is a direct child of the test
    let o = rush(&f.dir, "sh -c 'echo $PPID'");
    assert_eq!(o.stdout.trim(), me);
    let o = rush(&f.dir, "echo first; sh -c 'echo $PPID'");
    assert_eq!(o.stdout, format!("first\n{me}\n"));
    // not when a trap must still run
    let o = rush(&f.dir, "trap 'echo bye' EXIT; sh -c 'echo $PPID'");
    assert_ne!(o.stdout.lines().next().unwrap(), me);
    assert!(o.stdout.ends_with("bye\n"));
    // the status of the last command is the status of the shell
    assert_eq!(rush(&f.dir, "sh -c 'exit 7'").code, 7);
    assert_eq!(rush(&f.dir, "echo a; nosuch_cmd_xyz").code, 127);
    assert_eq!(rush(&f.dir, "echo a; ./f.txt").code, 126);
}

#[test]
fn invocation_forms() {
    let f = Fixture::new("invoke");
    let o = run_in(
        &f.dir,
        RUSH,
        &["-c", "echo $0 $1 $2 $#", "name", "a", "b"],
        None,
        &[],
    );
    assert_eq!(o.stdout, "name a b 2\n");
    std::fs::write(f.dir.join("s.sh"), "echo \"script $1 $#\"\nexit 4\n").unwrap();
    let o = run_in(&f.dir, RUSH, &["s.sh", "x", "y"], None, &[]);
    assert_eq!((o.stdout.as_str(), o.code), ("script x 2\n", 4));
    let o = run_in(&f.dir, RUSH, &["nofile.sh"], None, &[]);
    assert_eq!(o.code, 127);
    let o = run_in(&f.dir, RUSH, &["-ec", "false; echo no"], None, &[]);
    assert_eq!((o.stdout.as_str(), o.code), ("", 1));
    let o = run_in(
        &f.dir,
        RUSH,
        &["-o", "pipefail", "-c", "false | true"],
        None,
        &[],
    );
    assert_eq!(o.code, 1);
    let o = run_in(&f.dir, RUSH, &["-lc", "echo login"], None, &[]);
    assert_eq!(o.stdout, "login\n");
    let o = run_in(&f.dir, RUSH, &["--version"], None, &[]);
    assert!(o.stdout.starts_with("rush "));
    let o = run_in(&f.dir, RUSH, &["-Z"], None, &[]);
    assert_eq!(o.code, 2);
    let o = run_in(&f.dir, RUSH, &["-c"], None, &[]);
    assert_eq!(o.code, 2);
}

#[test]
fn script_on_standard_input() {
    let f = Fixture::new("stdin");
    // the commands read the lines that follow them
    let o = run_in(
        &f.dir,
        RUSH,
        &[],
        Some("read x\nhello\necho \"got $x\"\ncat\nrest 1\nrest 2\n"),
        &[],
    );
    assert_eq!(o.stdout, "got hello\nrest 1\nrest 2\n");
    let o = run_in(
        &f.dir,
        RUSH,
        &["-s", "a", "b"],
        Some("echo $2 $1\nif true\nthen\n  echo multi\nfi\nexit 3\necho no\n"),
        &[],
    );
    assert_eq!((o.stdout.as_str(), o.code), ("b a\nmulti\n", 3));
    let o = run_in(&f.dir, RUSH, &[], Some("echo ok\nif true\n"), &[]);
    assert_eq!((o.stdout.as_str(), o.code), ("ok\n", 2));
    let o = run_in(
        &f.dir,
        RUSH,
        &[],
        Some("cat <<EOF\nhere $((1+1))\nEOF\necho end"),
        &[],
    );
    assert_eq!(o.stdout, "here 2\nend\n");
}

#[test]
fn large_data_does_not_block() {
    let f = Fixture::new("large");
    let o = rush(
        &f.dir,
        "x=$(cat big.txt); y=$(/bin/cat big.txt); z=$(cat big.txt | cat); echo ${#x} ${#y} ${#z}",
    );
    let n = std::fs::metadata(f.dir.join("big.txt")).unwrap().len() - 1;
    assert_eq!(o.stdout, format!("{n} {n} {n}\n"));
    let o = rush(
        &f.dir,
        "cat big.txt big.txt big.txt | grep -c line; cat big.txt | head -1; yes | head -2 | wc -l",
    );
    assert_eq!(o.stdout, "90000\nline 0 of the big file\n       2\n");
    // a here-document that is larger than a pipe buffer
    let body = "0123456789abcdef\n".repeat(8000);
    let o = rush(&f.dir, &format!("wc -c <<'EOF'\n{body}EOF"));
    assert_eq!(o.stdout.trim(), body.len().to_string());
}

/// Like `rush`, but rush starts with the descriptors 0, 1 and 2 only. The process that
/// runs the tests can have more, and a shell passes them on to its commands: a GitHub
/// runner gives every step four of them.
fn rush_with_standard_streams_only(dir: &std::path::Path, script: &str) -> common::Out {
    use std::os::unix::process::CommandExt;
    let mut c = common::command(RUSH);
    c.args(["-c", script])
        .current_dir(dir)
        .env("HOME", dir)
        .env("PWD", dir)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null());
    unsafe {
        c.pre_exec(|| {
            // closed at `exec`, not now: `Command` has a descriptor of its own until then
            for fd in 3..libc::getdtablesize() {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    let o = c.output().unwrap();
    common::Out {
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        code: o.status.code().unwrap_or(-1),
    }
}

#[test]
fn file_descriptors_do_not_leak() {
    let f = Fixture::new("fds");
    // the child sees only 0, 1, 2 (and the descriptor that `ls` itself opens)
    // (the test harness itself can leak a pipe into a child for a moment, so try a few times)
    let mut fewest = usize::MAX;
    for _ in 0..5 {
        let o = rush_with_standard_streams_only(
            &f.dir,
            "x=$(echo a | cat); { echo b; } > o.txt; for i in 1 2; do cat < f.txt > /dev/null; done; ls /dev/fd | tr '\\n' ' '",
        );
        fewest = fewest.min(o.stdout.split_whitespace().count());
        if fewest <= 4 {
            break;
        }
    }
    assert!(fewest <= 4, "open descriptors: {fewest}");
    let o = rush(
        &f.dir,
        "exec 5< f.txt; read line <&5; echo $line; exec 5<&-; read l2 <&5",
    );
    assert_eq!(o.stdout, "alpha\n");
    assert_eq!(o.code, 1);
}

#[test]
fn signals_and_background_jobs() {
    let f = Fixture::new("signals");
    let o = rush(&f.dir, "sleep 5 & pid=$!; kill $pid; wait $pid; echo $?");
    assert_eq!(o.stdout, "143\n");
    let o = rush(&f.dir, "(sleep 0; echo bg) & wait; echo fg");
    assert_eq!(o.stdout, "bg\nfg\n");
    let o = rush(&f.dir, "yes | head -1; echo $?");
    assert_eq!(o.stdout, "y\n0\n");
    let o = rush(&f.dir, "sh -c 'kill -TERM $$'; echo $?");
    assert_eq!(o.stdout, "143\n");
}

#[test]
fn environment_reaches_children() {
    let f = Fixture::new("env");
    let o = rush(
        &f.dir,
        "export A=1; B=2; C=3 env | grep -E '^(A|B|C)=' | sort | tr '\\n' ' '",
    );
    assert_eq!(o.stdout, "A=1 C=3 ");
    let o = rush(
        &f.dir,
        "PATH=/nonexistent ls 2>/dev/null; echo $?; PATH=/nonexistent; ls 2>/dev/null; echo $?",
    );
    assert_eq!(o.stdout, "127\n127\n");
    let o = rush(
        &f.dir,
        "cd sub; /bin/pwd | sed 's|.*/||'; echo ${PWD##*/}; env | grep -c '^PWD=.*/sub$'",
    );
    assert_eq!(o.stdout, "sub\nsub\n1\n");
    let o = rush(&f.dir, "unset HOME; env | grep -c '^HOME='");
    assert_eq!(o.stdout, "0\n");
}

// ---------- interactive mode on a pseudo-terminal ----------

#[test]
fn escape_sequences_other_than_colors_take_no_width() {
    // name, columns, prompt, keys, the screen after them, the cursor (row, column)
    type Case<'a> = (
        &'a str,
        u16,
        &'a str,
        &'a str,
        &'a [&'a str],
        (usize, usize),
    );
    let cases: &[Case] = &[
        // a window title ended by BEL
        (
            "title ended by BEL",
            20,
            "\x1b]0;a window title that is longer than the terminal\x07PROMPT> ",
            "ab\x1b[D",
            &["PROMPT> ab"],
            (0, 9),
        ),
        // a window title ended by ESC \
        (
            "title ended by ESC \\",
            20,
            "\x1b]0;a window title that is longer than the terminal\x1b\\PROMPT> ",
            "ab\x1b[D",
            &["PROMPT> ab"],
            (0, 9),
        ),
        // an OSC 8 hyperlink: the link text shows, the address does not
        (
            "hyperlink",
            20,
            "\x1b]8;;https://example.com/a/long/address\x1b\\link\x1b]8;;\x1b\\> ",
            "ab\x1b[D",
            &["link> ab"],
            (0, 7),
        ),
        // a title in CJK characters: it is not shown, so it takes no room
        (
            "CJK title",
            20,
            "\x1b]0;標題標題標題標題標題標題標題\x07PROMPT> ",
            "ab\x1b[D",
            &["PROMPT> ab"],
            (0, 9),
        ),
        // a title and visible text that really is wider than the terminal
        (
            "title and wide prompt",
            20,
            "\x1b]0;title\x07PROMPT_LONG_0123456789ABCDEF> ",
            "ab\x1b[D",
            &["PROMPT_LONG_01234567", "89ABCDEF> ab"],
            (1, 11),
        ),
        // ESC 7 (save cursor) and ESC ( B (character set) take no width
        (
            "two-character and intermediate escapes",
            20,
            "\x1b7\x1b(BPROMPT_LONG_0123456789ABCDEF> ",
            "ab\x1b[D",
            &["PROMPT_LONG_01234567", "89ABCDEF> ab"],
            (1, 11),
        ),
        // DCS, APC, PM and SOS strings, each ended by ESC \
        (
            "DCS, APC, PM and SOS",
            20,
            "\x1bPdcs\x1b\\\x1b_apc\x1b\\\x1b^pm\x1b\\\x1bXsos\x1b\\PROMPT> ",
            "ab\x1b[D",
            &["PROMPT> ab"],
            (0, 9),
        ),
        // a lone BEL outside an escape takes no width
        (
            "lone BEL",
            20,
            "PROMPT_LONG_0123456789ABCDEF\x07> ",
            "ab\x1b[D",
            &["PROMPT_LONG_01234567", "89ABCDEF> ab"],
            (1, 11),
        ),
    ];
    for (name, cols, ps1, keys, rows, cursor) in cases {
        let (_f, mut p) = start_with_prompt(&format!("esc-{}", cols), *cols, ps1);
        p.send(keys);
        p.settle();
        let s = Screen::replay(&p.all, *cols as usize);
        let want: Vec<&str> = rows.to_vec();
        assert_eq!(s.lines(), want, "{name}");
        assert_eq!(s.cursor(), *cursor, "{name}");
    }
}

#[test]
fn a_long_title_does_not_erase_the_output_above_the_prompt() {
    let (_f, mut p) = start_with_prompt(
        "title-above",
        20,
        "\x1b]0;a window title that is much longer than the terminal\x07PROMPT> ",
    );
    p.send("echo above\r");
    p.settle();
    // the first key on the new line redraws it; the redraw moves up over the rows of the prompt
    p.send("ab\x1b[D");
    p.settle();
    let s = Screen::replay(&p.all, 20);
    assert_eq!(s.lines(), vec!["PROMPT> echo above", "above", "PROMPT> ab"]);
    assert_eq!(s.cursor(), (2, 9));
}

#[test]
fn an_unterminated_escape_sequence_in_the_prompt_does_not_stop_the_editor() {
    // the title never ends, so the rest of the prompt belongs to it; the line must still run a command
    let (_f, mut p) = start_with_prompt("unterminated", 20, "\x1b]0;no end");
    p.send("echo done-$((1+2))\r");
    p.expect("done-3");
}

struct Pty {
    master: i32,
    pid: i32,
    child: std::process::Child,
    /// The output that `expect` has not consumed yet.
    seen: Vec<u8>,
    /// All the output so far, for the screen model.
    all: Vec<u8>,
}

impl Pty {
    fn spawn(dir: &std::path::Path) -> Pty {
        Pty::spawn_sized(dir, 80, None)
    }

    /// Starts rush on a terminal `cols` wide. `ps1` sets the prompt when it is given.
    fn spawn_sized(dir: &std::path::Path, cols: u16, ps1: Option<&str>) -> Pty {
        use std::os::unix::process::CommandExt;

        let (mut master, mut slave) = (0, 0);
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        ws.ws_col = cols;
        ws.ws_row = 24;
        let r = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(ws),
            )
        };
        assert_eq!(r, 0);
        // other tests start processes at the same time: they must not inherit the terminal
        unsafe {
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let mut c = common::command(RUSH);
        unsafe {
            // makes the slave the controlling terminal and the standard streams of the child
            c.pre_exec(move || {
                if libc::login_tty(slave) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        c.current_dir(dir)
            .env("HOME", dir)
            .env("PWD", dir)
            .env("TERM", "xterm");
        match ps1 {
            Some(p) => c.env("PS1", p),
            None => c.env_remove("PS1"),
        };
        let child = c.spawn().unwrap();
        unsafe {
            libc::close(slave);
        }
        Pty {
            master,
            pid: child.id() as i32,
            child,
            seen: Vec::new(),
            all: Vec::new(),
        }
    }

    fn send(&self, text: &str) {
        let b = text.as_bytes();
        let n = unsafe { libc::write(self.master, b.as_ptr() as *const libc::c_void, b.len()) };
        assert_eq!(n as usize, b.len());
    }

    /// Read until `needle` shows up in the output that arrived after the last call.
    fn expect(&mut self, needle: &str) -> String {
        let start = std::time::Instant::now();
        let mut buf = [0u8; 4096];
        loop {
            let text = String::from_utf8_lossy(&self.seen).into_owned();
            if let Some(p) = text.find(needle) {
                let consumed = text[..p + needle.len()].len();
                let out = text[..consumed].to_string();
                self.seen = text.as_bytes()[consumed..].to_vec();
                return out;
            }
            assert!(
                start.elapsed().as_secs() < 10,
                "timeout waiting for {needle:?}; saw {text:?}"
            );
            let mut fds = libc::pollfd {
                fd: self.master,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fds, 1, 200) } > 0 {
                let n = unsafe {
                    libc::read(
                        self.master,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n > 0 {
                    self.seen.extend_from_slice(&buf[..n as usize]);
                    self.all.extend_from_slice(&buf[..n as usize]);
                }
            }
        }
    }

    /// Wait for the shell to exit. The output is read meanwhile, so that the shell never blocks on it.
    fn wait(&mut self) -> i32 {
        let start = std::time::Instant::now();
        let mut buf = [0u8; 4096];
        loop {
            let mut st = 0;
            if unsafe { libc::waitpid(self.pid, &mut st, libc::WNOHANG) } == self.pid {
                return libc::WEXITSTATUS(st);
            }
            assert!(start.elapsed().as_secs() < 10, "the shell did not exit");
            let mut fds = libc::pollfd {
                fd: self.master,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fds, 1, 20) } > 0 {
                unsafe {
                    libc::read(
                        self.master,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    );
                }
            }
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            libc::close(self.master);
        }
        // an error means that the test has waited for the child itself
        let _ = self.child.wait();
    }
}

#[test]
fn interactive_session_on_a_pty() {
    let f = Fixture::new("pty");
    std::fs::write(
        f.dir.join(".rushrc"),
        "alias hi='echo alias-works'\nGREETING=from-rc\n",
    )
    .unwrap();
    let mut p = Pty::spawn(&f.dir);
    // the default prompt
    p.expect("❯");
    // A prompt that the test can tell from a redraw of the line: OSC 133;A is only emitted once per prompt.
    const P: &str = "\x1b]133;A\x07PROMPT> ";
    p.send("PS1='PROMPT> '\r");
    p.expect(P);
    // a command and its output
    p.send("echo RESULT_$((6*7))\r");
    p.expect("RESULT_42");
    p.expect(P);
    // the rc file ran; aliases work
    p.send("hi $GREETING\r");
    p.expect("alias-works from-rc");
    p.expect(P);
    // line editing: go to the start of the line, insert, delete
    p.send("cho edited\x01e\r");
    p.expect("\r\n\x1b]133;C\x07edited");
    p.expect(P);
    p.send("echo abXc\x02\x7f\r");
    p.expect("\r\n\x1b]133;C\x07abc");
    p.expect(P);
    // a multi-line command uses the continuation prompt
    p.send("for i in 1 2; do\r");
    p.expect("\r\n> ");
    p.send("echo loop$i; done\r");
    p.expect("loop1\r\nloop2");
    p.expect(P);
    // history: the up arrow brings back the last command
    p.send("echo from-history\r");
    p.expect("\r\n\x1b]133;C\x07from-history");
    p.expect(P);
    p.send("\x1b[A\r");
    p.expect("\r\n\x1b]133;C\x07from-history");
    p.expect(P);
    // completion of a file name
    p.send("cat em\t\r");
    p.expect("cat empty.txt");
    p.expect(P);
    // Ctrl-C drops the line; the shell goes on
    p.send("echo dropped\x03");
    p.expect("^C");
    p.expect(P);
    p.send("echo still-alive\r");
    p.expect("\r\n\x1b]133;C\x07still-alive");
    p.expect(P);
    // Ctrl-C stops a running command, not the shell
    p.send("sh -c 'echo started; sleep 30'\r");
    p.expect("\r\n\x1b]133;C\x07started");
    p.send("\x03");
    p.expect(P);
    p.send("echo status=$?\r");
    p.expect("status=130");
    p.expect(P);
    // `$$` is the shell of the session in a subshell, in each stage and in the background
    let pid = p.pid;
    p.send("(echo sub=$$; true); { echo stage=$$; true; } | cat; x=$(true; echo $$); echo x=$x\r");
    p.expect(&format!("sub={pid}\r\nstage={pid}\r\nx={pid}\r\n"));
    p.expect(P);
    p.send("(echo bg=$$; true) & wait\r");
    p.expect(&format!("bg={pid}\r\n"));
    p.expect(P);
    // Ctrl-C stops the trap of Ctrl-C when the trap has removed itself
    p.send("trap 'echo in-trap; trap - INT; while :; do sleep 0.1; done' INT\r");
    p.expect(P);
    p.send("sh -c 'echo waiting; sleep 30'\r");
    p.expect("\r\n\x1b]133;C\x07waiting");
    p.send("\x03");
    p.expect("in-trap\r\n");
    p.send("\x03");
    p.expect(P);
    // a syntax error does not end the session
    p.send("echo a | | b\r");
    p.expect("rush: ");
    p.expect(P);
    p.send("cd sub; exit 5\r");
    assert_eq!(p.wait(), 5);
    let hist = std::fs::read_to_string(f.dir.join(".rush_history")).unwrap();
    assert!(hist.contains("echo from-history\n"), "{hist}");
    assert!(
        hist.contains("for i in 1 2; do; echo loop$i; done\n"),
        "{hist}"
    );
}

impl Pty {
    /// Read the output until none has come for a moment, so that `all` holds what the screen shows.
    fn settle(&mut self) {
        let mut buf = [0u8; 4096];
        loop {
            let mut fds = libc::pollfd {
                fd: self.master,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fds, 1, 300) } <= 0 {
                return;
            }
            let n = unsafe {
                libc::read(
                    self.master,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n <= 0 {
                return;
            }
            self.seen.extend_from_slice(&buf[..n as usize]);
            self.all.extend_from_slice(&buf[..n as usize]);
        }
    }

    fn resize(&self, cols: u16) {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        ws.ws_col = cols;
        ws.ws_row = 24;
        assert_eq!(
            unsafe { libc::ioctl(self.master, libc::TIOCSWINSZ, &ws) },
            0
        );
    }
}

#[test]
fn job_control_on_a_pty() {
    let f = Fixture::new("jobs");
    let mut p = Pty::spawn(&f.dir);
    p.expect("❯");
    const P: &str = "\x1b]133;A\x07PROMPT> ";
    p.send("PS1='PROMPT> '\r");
    p.expect(P);
    // Ctrl-Z stops the foreground job; the shell comes back and the rest of the line does not run
    p.send("sh -c 'echo one; sleep 30; echo resumed'; echo AF$((6*7))TER\r");
    p.expect("\r\n\x1b]133;C\x07one");
    p.send("\x1a");
    p.expect("[1]  Stopped");
    let seen = p.expect(P);
    assert!(!seen.contains("AF42TER"), "{seen}");
    p.send("echo status=$?\r");
    p.expect("status=146");
    p.expect(P);
    p.send("jobs\r");
    p.expect("[1]  Stopped   sh -c 'echo one; sleep 30; echo resumed'; echo AF$((6*7))TER");
    p.expect(P);
    // a second job, started in the background
    p.send("sleep 31 &\r");
    p.expect("[2] ");
    p.expect(P);
    p.send("jobs\r");
    p.expect("[2]  Running   sleep 31 &");
    p.expect(P);
    // bg continues the stopped job; fg brings it back; Ctrl-C ends it
    p.send("bg %1\r");
    p.expect("[1]  sh -c");
    p.expect(P);
    p.send("jobs\r");
    p.expect("[1]  Running");
    p.expect(P);
    p.send("fg %1\r");
    p.expect("sh -c 'echo one");
    // fg prints the command before it hands the terminal over
    std::thread::sleep(std::time::Duration::from_millis(200));
    p.send("\x03");
    p.expect(P);
    p.send("echo status=$?\r");
    p.expect("status=130");
    p.expect(P);
    // a job can be stopped again after fg, and keeps its number
    p.send("fg\r");
    p.expect("sleep 31 &");
    // fg prints the command before it hands the terminal over
    std::thread::sleep(std::time::Duration::from_millis(200));
    p.send("\x1a");
    p.expect("[2]  Stopped");
    p.expect(P);
    // kill %n ends a stopped job; the shell reports it
    p.send("kill %2\r");
    p.expect(P);
    // the signal takes a moment to end the process
    std::thread::sleep(std::time::Duration::from_millis(300));
    p.send("jobs; echo none-$((1+1))left\r");
    let seen = p.expect("none-2left");
    assert!(
        !seen.contains("Running") && !seen.contains("Stopped   sleep"),
        "{seen}"
    );
    p.expect(P);
    // a pipeline is one job
    p.send("sh -c 'echo two; sleep 32' | cat\r");
    p.expect("\r\n\x1b]133;C\x07two");
    p.send("\x1a");
    p.expect("Stopped   sh -c 'echo two; sleep 32' | cat");
    p.expect(P);
    p.send("fg\r");
    p.expect("| cat");
    // fg prints the command before it hands the terminal over
    std::thread::sleep(std::time::Duration::from_millis(200));
    p.send("\x03");
    p.expect(P);
    // command substitution is not stopped by Ctrl-Z: the shell is reading from it
    p.send("x=$(sh -c 'sleep 1; echo sub'); echo got-$x\r");
    p.send("\x1a");
    p.expect("got-sub");
    p.expect(P);
    // a program that reads the terminal works in the foreground
    p.send("head -n 1\r");
    p.expect("head -n 1");
    p.expect("\r\n");
    // keys typed before the program starts would go to the line editor
    std::thread::sleep(std::time::Duration::from_millis(300));
    p.send("typed-line\r");
    p.expect("typed-line\r\ntyped-line");
    p.expect(P);
    p.send("exit 7\r");
    assert_eq!(p.wait(), 7);
}

#[test]
fn the_line_is_drawn_again_when_the_terminal_changes_size() {
    let f = Fixture::new("winch");
    let mut p = Pty::spawn(&f.dir);
    p.expect("❯");
    p.send("PS1='PROMPT> '\r");
    p.expect("\x1b]133;A\x07PROMPT> ");
    p.send("echo half-typed");
    p.expect("half-typed");
    p.resize(40);
    // the redraw starts at the left edge and shows the prompt and the text again
    p.expect("\x1b[JPROMPT> echo half-typed");
    p.send("-done\r");
    p.expect("\r\n\x1b]133;C\x07half-typed-done");
    p.send("exit\r");
    assert_eq!(p.wait(), 0);
}

// ---------- the line when the prompt is wider than the terminal ----------

/// A small model of a terminal screen. It wraps text as a terminal does and knows the few escape
/// sequences that the line editor sends. The text of the screen is what the tests check.
struct Screen {
    cols: usize,
    rows: Vec<Vec<char>>,
    row: usize,
    col: usize,
}

/// Skips the rest of an OSC, DCS, APC, PM or SOS string, after its introducer. It ends with ESC \, and an OSC also ends with BEL.
fn skip_string(it: &mut std::str::Chars, bel_ends: bool) {
    while let Some(d) = it.next() {
        if bel_ends && d == '\x07' {
            return;
        }
        if d == '\x1b' && it.as_str().starts_with('\\') {
            it.next();
            return;
        }
    }
}

/// Wide characters take two columns (a rough table, enough for the tests).
fn is_wide(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x115f | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xff00..=0xff60 | 0x1f300..=0x1faff)
}

impl Screen {
    fn replay(bytes: &[u8], cols: usize) -> Screen {
        let mut s = Screen {
            cols,
            rows: vec![vec![' '; cols]],
            row: 0,
            col: 0,
        };
        let text = String::from_utf8_lossy(bytes).into_owned();
        let mut it = text.chars();
        while let Some(c) = it.next() {
            match c {
                '\x1b' => match it.next() {
                    Some('[') => {
                        let mut params = String::new();
                        let mut fin = ' ';
                        for d in it.by_ref() {
                            if ('@'..='~').contains(&d) {
                                fin = d;
                                break;
                            }
                            params.push(d);
                        }
                        s.csi(&params, fin);
                    }
                    // OSC, DCS, APC, PM and SOS strings take no room on the screen
                    Some(k @ (']' | 'P' | '_' | '^' | 'X')) => skip_string(&mut it, k == ']'),
                    // an intermediate byte, then the final byte, as in ESC ( B
                    Some(' '..='/') => {
                        for d in it.by_ref() {
                            if ('0'..='~').contains(&d) {
                                break;
                            }
                        }
                    }
                    // a two-character escape such as ESC 7
                    _ => {}
                },
                '\r' => s.col = 0,
                '\n' => {
                    s.row += 1;
                    s.ensure(s.row);
                }
                c if (c as u32) < 0x20 || c == '\x7f' => {}
                c => s.put(c),
            }
        }
        s
    }

    fn ensure(&mut self, row: usize) {
        while self.rows.len() <= row {
            self.rows.push(vec![' '; self.cols]);
        }
    }

    fn put(&mut self, c: char) {
        let w = if is_wide(c) { 2 } else { 1 };
        if self.col + w > self.cols {
            self.row += 1;
            self.col = 0;
        }
        self.ensure(self.row);
        self.rows[self.row][self.col] = c;
        if w == 2 {
            self.rows[self.row][self.col + 1] = '\0';
        }
        self.col += w;
    }

    fn csi(&mut self, params: &str, fin: char) {
        let n: usize = params.parse().unwrap_or(0);
        let col = self.col.min(self.cols - 1);
        self.ensure(self.row);
        match fin {
            'A' => self.row = self.row.saturating_sub(n.max(1)),
            'B' => {
                self.row += n.max(1);
                self.ensure(self.row);
            }
            'C' => self.col = (self.col + n.max(1)).min(self.cols - 1),
            'D' => self.col = self.col.saturating_sub(n.max(1)),
            'H' => {
                self.row = 0;
                self.col = 0;
            }
            'J' if n == 2 => {
                for r in &mut self.rows {
                    r.iter_mut().for_each(|c| *c = ' ');
                }
            }
            'J' => {
                self.rows[self.row][col..].iter_mut().for_each(|c| *c = ' ');
                for r in self.rows.iter_mut().skip(self.row + 1) {
                    r.iter_mut().for_each(|c| *c = ' ');
                }
            }
            'K' => self.rows[self.row][col..].iter_mut().for_each(|c| *c = ' '),
            _ => {}
        }
    }

    /// The text of each row, without blanks at the end. Empty rows at the bottom are left out.
    fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .rows
            .iter()
            .map(|r| {
                r.iter()
                    .filter(|c| **c != '\0')
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines
    }

    /// Row and column of the cursor. A full row, which the terminal has not wrapped yet, shows the cursor on its last column.
    fn cursor(&self) -> (usize, usize) {
        (self.row, self.col.min(self.cols - 1))
    }
}

/// Starts rush on a terminal `cols` wide with the prompt `ps1`, and waits until the prompt is drawn.
fn start_with_prompt(name: &str, cols: u16, ps1: &str) -> (Fixture, Pty) {
    let f = Fixture::new(name);
    let mut p = Pty::spawn_sized(&f.dir, cols, Some(ps1));
    p.expect("\x1b]133;A\x07");
    p.settle();
    (f, p)
}

#[test]
fn a_prompt_wider_than_the_terminal_is_drawn_once() {
    // name, columns, prompt, keys, the screen after them, the cursor (row, column)
    type Case<'a> = (
        &'a str,
        u16,
        &'a str,
        &'a str,
        &'a [&'a str],
        (usize, usize),
    );
    let cases: &[Case] = &[
        // the prompt wraps; the redraw must start at the prompt's first row
        (
            "wider prompt",
            20,
            "PROMPT_LONG_0123456789ABCDEF> ",
            "ab\x1b[D",
            &["PROMPT_LONG_01234567", "89ABCDEF> ab"],
            (1, 11),
        ),
        // the prompt fills the row exactly; the terminal has not wrapped yet
        (
            "prompt of the terminal width",
            20,
            "PROMPT_LONG_01234567",
            "ab\x1b[D",
            &["PROMPT_LONG_01234567", "ab"],
            (1, 1),
        ),
        // the prompt is two full rows, then the text starts a third row
        (
            "prompt of two full rows",
            10,
            "0123456789ABCDEFGHIJ",
            "xy\x1b[D",
            &["0123456789", "ABCDEFGHIJ", "xy"],
            (2, 1),
        ),
        // a wide character does not fit at the end of the row and moves to the next one
        (
            "wide character at the row end",
            10,
            "abcdefghi",
            "字x\x1b[D",
            &["abcdefghi", "字x"],
            (1, 2),
        ),
        // escape codes take no width
        (
            "colors",
            20,
            "\x1b[1;32mPROMPT_LONG_0123456789ABCDEF> \x1b[0m",
            "ab\x1b[D",
            &["PROMPT_LONG_01234567", "89ABCDEF> ab"],
            (1, 11),
        ),
        // the last line of a two-line prompt wraps; the first line stays above it
        (
            "two-line prompt",
            20,
            "line one\nPROMPT_LONG_0123456789ABCDEF> ",
            "ab\x1b[D",
            &["line one", "PROMPT_LONG_01234567", "89ABCDEF> ab"],
            (2, 11),
        ),
        // a prompt that does not wrap works as before
        (
            "short prompt",
            80,
            "PROMPT> ",
            "ab\x1b[D",
            &["PROMPT> ab"],
            (0, 9),
        ),
    ];
    for (name, cols, ps1, keys, rows, cursor) in cases {
        let (_f, mut p) = start_with_prompt(&format!("wide-{}", cols), *cols, ps1);
        p.send(keys);
        p.settle();
        let s = Screen::replay(&p.all, *cols as usize);
        let want: Vec<&str> = rows.to_vec();
        assert_eq!(s.lines(), want, "{name}");
        assert_eq!(s.cursor(), *cursor, "{name}");
    }
}

#[test]
fn ctrl_l_draws_every_line_of_the_prompt_again() {
    let (_f, mut p) = start_with_prompt("ctrl-l", 20, "line one\nPROMPT_LONG_0123456789ABCDEF> ");
    p.send("ab\x0c");
    p.settle();
    let s = Screen::replay(&p.all, 20);
    assert_eq!(
        s.lines(),
        vec!["line one", "PROMPT_LONG_01234567", "89ABCDEF> ab"]
    );
    assert_eq!(s.cursor(), (2, 12));
}

#[test]
fn a_full_line_is_followed_by_one_line_break() {
    // the command is a comment: it prints nothing, and the next prompt follows the line directly
    let (_f, mut p) = start_with_prompt("full-line", 10, "0123456789");
    p.send("#abcdefghi\r");
    p.settle();
    let s = Screen::replay(&p.all, 10);
    assert_eq!(s.lines(), vec!["0123456789", "#abcdefghi", "0123456789"]);
}

#[test]
fn completion_list_below_a_wide_prompt() {
    let (f, mut p) = {
        let f = Fixture::new("wide-tab");
        std::fs::write(f.dir.join("alpha1"), "").unwrap();
        std::fs::write(f.dir.join("alpha2"), "").unwrap();
        let mut p = Pty::spawn_sized(&f.dir, 20, Some("PROMPT_LONG_0123456789ABCDEF> "));
        p.expect("\x1b]133;A\x07");
        p.settle();
        (f, p)
    };
    // the first Tab completes the common part; the second lists the choices
    p.send("cat al\t\t");
    p.settle();
    let s = Screen::replay(&p.all, 20);
    assert_eq!(
        s.lines(),
        vec![
            "PROMPT_LONG_01234567",
            "89ABCDEF> cat alpha",
            "alpha1  alpha2",
            "PROMPT_LONG_01234567",
            "89ABCDEF> cat alpha"
        ]
    );
    assert_eq!(s.cursor(), (4, 19));
    drop(f);
}

// ---------- login/developer environment bootstrap, OSC 133;A, dir stack, history ----------

#[test]
fn env_boot_login_hydrates_minimal_gui_path_and_pins_shim_dir() {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let f = Fixture::new("env-boot-login");
    let local_bin = f.dir.join(".local/bin");
    let cargo_bin = f.dir.join(".cargo/bin");
    let bun_bin = f.dir.join(".bun/bin");
    let go_bin = f.dir.join("go/bin");
    let shim_dir = f.dir.join("shims");
    for d in [&local_bin, &cargo_bin, &bun_bin, &go_bin, &shim_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    let o = run_in(
        &f.dir,
        RUSH,
        &["-l", "-c", "printf '%s' \"$PATH\""],
        None,
        &[
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
            ("RUSH_SHIM_DIR", shim_dir.to_str().unwrap()),
        ],
    );
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    let entries: Vec<&str> = o.stdout.split(':').collect();
    assert_eq!(
        entries[0],
        shim_dir.to_str().unwrap(),
        "RUSH_SHIM_DIR must be index 0: {entries:?}"
    );
    let pos = |p: &str| {
        entries
            .iter()
            .position(|e| *e == p)
            .unwrap_or_else(|| panic!("missing {p} in {entries:?}"))
    };
    let i_local = pos(local_bin.to_str().unwrap());
    let i_cargo = pos(cargo_bin.to_str().unwrap());
    let i_bun = pos(bun_bin.to_str().unwrap());
    let i_go = pos(go_bin.to_str().unwrap());
    let i_usr = pos("/usr/bin");
    assert!(0 < i_local && i_local < i_cargo);
    assert!(i_cargo < i_bun && i_bun < i_go && i_go < i_usr);
    if std::path::Path::new("/opt/homebrew/bin").is_dir() {
        let i_brew = pos("/opt/homebrew/bin");
        assert!(
            i_cargo < i_brew,
            "~/.cargo/bin must precede /opt/homebrew/bin: {entries:?}"
        );
    }
    // Non-existent candidate dirs must not be added
    let deno_bin = f.dir.join(".deno/bin");
    assert!(
        !entries.contains(&deno_bin.to_str().unwrap()),
        "non-existent .deno/bin should not be added: {entries:?}"
    );
    // Deduplication: /usr/bin must appear only once even though /etc/paths also lists it
    assert_eq!(
        entries.iter().filter(|e| **e == "/usr/bin").count(),
        1,
        "PATH entries must be deduplicated: {entries:?}"
    );

    // argv[0] starting with '-' also triggers login bootstrap, and missing locale/USER/LOGNAME are populated
    let out = common::command(RUSH)
        .arg0("-rush")
        .args([
            "-c",
            "printf '%s|%s|%s|%s' \"$LANG\" \"$USER\" \"$LOGNAME\" \"$PATH\"",
        ])
        .current_dir(&f.dir)
        .env("HOME", &f.dir)
        .env("PWD", &f.dir)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("RUSH_SHIM_DIR", &shim_dir)
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .env_remove("LANG")
        .env_remove("USER")
        .env_remove("LOGNAME")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = text.splitn(4, '|').collect();
    assert_eq!(
        parts[0], "en_US.UTF-8",
        "default LANG should be en_US.UTF-8"
    );
    assert!(
        !parts[1].is_empty(),
        "USER should be populated via getpwuid"
    );
    assert_eq!(parts[1], parts[2], "LOGNAME should match USER");
    assert!(parts[3].starts_with(&format!("{}:", shim_dir.display())));
    assert!(parts[3].contains(local_bin.to_str().unwrap()));
}

#[test]
fn env_boot_non_login_script_leaves_path_untouched() {
    let f = Fixture::new("env-boot-nonlogin");
    std::fs::create_dir_all(f.dir.join(".local/bin")).unwrap();
    std::fs::write(f.dir.join(".rush_profile"), "export FROM_PROFILE=yes\n").unwrap();

    let o = run_in(
        &f.dir,
        RUSH,
        &["-c", "printf '%s|%s' \"$PATH\" \"$FROM_PROFILE\""],
        None,
        &[("PATH", "/usr/bin:/bin")],
    );
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert_eq!(
        o.stdout, "/usr/bin:/bin|",
        "non-login rush -c must not touch PATH or source .rush_profile"
    );

    std::fs::write(f.dir.join("check.sh"), "printf '%s' \"$PATH\"\n").unwrap();
    let o = run_in(
        &f.dir,
        RUSH,
        &["check.sh"],
        None,
        &[("PATH", "/usr/bin:/bin")],
    );
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert_eq!(
        o.stdout, "/usr/bin:/bin",
        "non-login script must not touch PATH"
    );
}

#[test]
fn env_boot_login_sources_rush_profile_and_repins_shim_dir() {
    let f = Fixture::new("env-boot-profile");
    let shim_dir = f.dir.join("shims");
    std::fs::create_dir_all(&shim_dir).unwrap();
    std::fs::write(
        f.dir.join(".rush_profile"),
        "export PROFILE_GREETING=from-profile\nexport PATH=\"/custom/profile/bin:$PATH\"\n",
    )
    .unwrap();

    let o = run_in(
        &f.dir,
        RUSH,
        &["-l", "-c", "printf '%s|%s' \"$PROFILE_GREETING\" \"$PATH\""],
        None,
        &[
            ("PATH", "/usr/bin:/bin"),
            ("RUSH_SHIM_DIR", shim_dir.to_str().unwrap()),
        ],
    );
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    let (greeting, path) = o.stdout.split_once('|').unwrap();
    assert_eq!(greeting, "from-profile");
    let entries: Vec<&str> = path.split(':').collect();
    assert_eq!(
        entries[0],
        shim_dir.to_str().unwrap(),
        "RUSH_SHIM_DIR must be re-pinned to index 0 after .rush_profile: {entries:?}"
    );
    assert_eq!(
        entries[1], "/custom/profile/bin",
        "profile PATH addition must be preserved right after shim_dir: {entries:?}"
    );

    // RUSH_NO_RC skips .rush_profile while still keeping RUSH_SHIM_DIR pinned
    let o = run_in(
        &f.dir,
        RUSH,
        &["-l", "-c", "printf '%s|%s' \"$PROFILE_GREETING\" \"$PATH\""],
        None,
        &[
            ("PATH", "/usr/bin:/bin"),
            ("RUSH_SHIM_DIR", shim_dir.to_str().unwrap()),
            ("RUSH_NO_RC", "1"),
        ],
    );
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    let (greeting, path) = o.stdout.split_once('|').unwrap();
    assert_eq!(greeting, "");
    assert_eq!(path.split(':').next(), Some(shim_dir.to_str().unwrap()));
}

#[test]
fn env_boot_interactive_minimal_path_and_osc_133_a() {
    use std::os::unix::process::CommandExt;

    let f = Fixture::new("env-boot-pty");
    let local_bin = f.dir.join(".local/bin");
    let shim_dir = f.dir.join("shims");
    std::fs::create_dir_all(&local_bin).unwrap();
    std::fs::create_dir_all(&shim_dir).unwrap();
    std::fs::write(
        f.dir.join(".rushrc"),
        "export PATH=\"/custom/rc/bin:$PATH\"\n",
    )
    .unwrap();

    let (mut master, mut slave) = (0, 0);
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    ws.ws_col = 80;
    ws.ws_row = 24;
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(ws),
            )
        },
        0
    );
    unsafe {
        libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
    }
    let mut c = common::command(RUSH);
    unsafe {
        c.pre_exec(move || {
            if libc::login_tty(slave) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    c.current_dir(&f.dir)
        .env("HOME", &f.dir)
        .env("PWD", &f.dir)
        .env("TERM", "xterm")
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("RUSH_SHIM_DIR", &shim_dir)
        .env_remove("PS1");
    let child = c.spawn().unwrap();
    unsafe {
        libc::close(slave);
    }
    let mut p = Pty {
        master,
        pid: child.id() as i32,
        child,
        seen: Vec::new(),
        all: Vec::new(),
    };

    // Default interactive prompt must emit OSC 133;A before the prompt glyph
    let initial = p.expect("❯");
    assert!(
        initial.contains("\x1b]133;A\x07"),
        "expected OSC 133;A in default prompt, got {initial:?}"
    );

    // Check hydrated PATH and re-pinned RUSH_SHIM_DIR after ~/.rushrc
    // Match `\r\n\x1b]133;A\x07` so we wait for the next prompt after command output (not the Enter redraw).
    const NEXT_PROMPT: &str = "\x1b]133;A\x07";
    p.send("echo PATH=$PATH\r");
    let line = p.expect(NEXT_PROMPT);
    assert!(
        line.contains(&format!("PATH={}:/custom/rc/bin:", shim_dir.display())),
        "expected RUSH_SHIM_DIR pinned before /custom/rc/bin: {line:?}"
    );
    assert!(
        line.contains(local_bin.to_str().unwrap()),
        "expected interactive minimal GUI PATH hydration to include ~/.local/bin: {line:?}"
    );
    p.expect("❯");

    // Continuation prompt (PS2) must NOT emit OSC 133;A
    p.send("for i in 1; do\r");
    let cont = p.expect("\r\n> ");
    let after_cmd = cont
        .rsplit_once("for i in 1; do")
        .map(|(_, tail)| tail)
        .unwrap_or(&cont);
    assert!(
        !after_cmd.contains("\x1b]133;A\x07"),
        "continuation prompt must not emit OSC 133;A: {after_cmd:?}"
    );
    p.send("echo done$i; done\r");
    let after = p.expect(NEXT_PROMPT);
    assert!(after.contains("done1"), "{after:?}");
    p.expect("❯");

    p.send("exit 0\r");
    assert_eq!(p.wait(), 0);
}

#[test]
fn dir_stack_pushd_popd_dirs() {
    let f = Fixture::new("dirstack");
    let o = rush(
        &f.dir,
        "type pushd popd dirs history | wc -l; \
         dirs; \
         pushd sub; \
         echo \"PWD=${PWD##*/} OLD=${OLDPWD##*/}\"; \
         pushd deep; \
         dirs; \
         pushd; \
         echo \"SWAPPED=${PWD##*/} OLD=${OLDPWD##*/}\"; \
         pushd +2; \
         pushd -0; \
         popd +1; \
         echo \"AFTER_POP1=${PWD##*/}\"; \
         popd; \
         echo \"AFTER_POP=${PWD##*/} OLD=${OLDPWD##*/}\"",
    );
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    let home_base = f.dir.file_name().unwrap().to_str().unwrap();
    assert_eq!(
        o.stdout,
        format!(
            "       4\n\
             ~\n\
             ~/sub ~\n\
             PWD=sub OLD={home_base}\n\
             ~/sub/deep ~/sub ~\n\
             ~/sub/deep ~/sub ~\n\
             ~/sub ~/sub/deep ~\n\
             SWAPPED=sub OLD=deep\n\
             ~ ~/sub ~/sub/deep\n\
             ~/sub/deep ~ ~/sub\n\
             ~/sub/deep ~/sub\n\
             AFTER_POP1=deep\n\
             ~/sub\n\
             AFTER_POP=sub OLD=deep\n"
        )
    );

    // dirs -c clears the stack
    let o = rush(&f.dir, "pushd sub >/dev/null; dirs -c; dirs");
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert_eq!(o.stdout, "~/sub\n");

    // Error cases: empty stack & out of range
    let o = rush(&f.dir, "popd");
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("empty"), "{}", o.stderr);

    let o = rush(&f.dir, "pushd");
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("no other directory"), "{}", o.stderr);

    let o = rush(&f.dir, "pushd +5");
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("out of range"), "{}", o.stderr);

    let o = rush(&f.dir, "popd -5");
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("out of range"), "{}", o.stderr);
}

#[test]
fn history_builtin_prints_slices_and_clears() {
    let f = Fixture::new("history-builtin");
    let hist_file = f.dir.join("my_hist");
    std::fs::write(&hist_file, "echo one\necho two\necho three\necho four\n").unwrap();

    let o = run_in(
        &f.dir,
        RUSH,
        &["-c", "history"],
        None,
        &[("RUSH_HISTFILE", hist_file.to_str().unwrap())],
    );
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert_eq!(
        o.stdout,
        "    1  echo one\n    2  echo two\n    3  echo three\n    4  echo four\n"
    );

    let o = run_in(
        &f.dir,
        RUSH,
        &["-c", "history 2"],
        None,
        &[("RUSH_HISTFILE", hist_file.to_str().unwrap())],
    );
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert_eq!(o.stdout, "    3  echo three\n    4  echo four\n");

    let o = run_in(
        &f.dir,
        RUSH,
        &["-c", "history -c; history"],
        None,
        &[("RUSH_HISTFILE", hist_file.to_str().unwrap())],
    );
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert_eq!(o.stdout, "");
    assert_eq!(std::fs::read_to_string(&hist_file).unwrap(), "");

    // Interactive PTY history command + history -c
    let mut p = Pty::spawn(&f.dir);
    p.expect("❯");
    const NEXT_PROMPT: &str = "\x1b]133;A\x07";
    p.send("echo hist_alpha\r");
    p.expect("hist_alpha");
    p.expect(NEXT_PROMPT);
    p.expect("❯");
    p.send("echo hist_beta\r");
    p.expect("hist_beta");
    p.expect(NEXT_PROMPT);
    p.expect("❯");
    p.send("history 3\r");
    let out = p.expect(NEXT_PROMPT);
    assert!(out.contains("1  echo hist_alpha"), "{out:?}");
    assert!(out.contains("2  echo hist_beta"), "{out:?}");
    assert!(out.contains("3  history 3"), "{out:?}");
    p.expect("❯");
    p.send("history -c\r");
    p.expect(NEXT_PROMPT);
    p.expect("❯");
    p.send("exit 0\r");
    assert_eq!(p.wait(), 0);
    let remaining = std::fs::read_to_string(f.dir.join(".rush_history")).unwrap();
    assert!(
        remaining.trim() == "exit 0",
        "expected only post-clear command in history file, got {remaining:?}"
    );
}

#[test]
fn interactive_bang_command_prefix_and_posix_script_negation() {
    let f = Fixture::new("bang-cmd");

    // Interactive prompt strips leading `! ` at top-level so Claude Code HITL `! <cmd>` runs natively
    let mut p = Pty::spawn(&f.dir);
    p.expect("❯");
    const P: &str = "\x1b]133;A\x07PROMPT> ";
    p.send("PS1='PROMPT> '\r");
    p.expect(P);

    p.send("! for g in hitl_a hitl_b; do printf '%s\\n' $g; done\r");
    let out = p.expect(P);
    assert!(out.contains("hitl_a\r\nhitl_b"), "{out:?}");
    p.send("echo st=$?\r");
    let st = p.expect(P);
    assert!(st.contains("\r\n\x1b]133;C\x07st=0"), "{st:?}");

    p.send("! true && echo bang_ok\r");
    let out = p.expect(P);
    assert!(out.contains("\r\n\x1b]133;C\x07bang_ok"), "{out:?}");
    p.send("echo st=$?\r");
    let st = p.expect(P);
    assert!(st.contains("\r\n\x1b]133;C\x07st=0"), "{st:?}");

    p.send("  ! false || echo bang_or_ok\r");
    let out = p.expect(P);
    assert!(out.contains("\r\n\x1b]133;C\x07bang_or_ok"), "{out:?}");

    p.send("exit 0\r");
    assert_eq!(p.wait(), 0);

    // Non-interactive `rush -c` and scripts keep POSIX `!` pipeline negation intact
    let o = rush(&f.dir, "! true && echo should_not_print; echo st=$?");
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert_eq!(o.stdout, "st=1\n");

    let o = rush(&f.dir, "! false && echo posix_neg_ok");
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert_eq!(o.stdout, "posix_neg_ok\n");
}
