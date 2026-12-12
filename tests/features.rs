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
        assert_eq!(o.stdout, "", "{script}: nothing may run when the script does not parse");
        assert!(o.stderr.contains("not supported"), "{script}: {}", o.stderr);
        assert!(o.stderr.contains(needle), "{script}: {}", o.stderr);
    }
    for name in ["declare", "typeset", "let", "shopt", "pushd", "popd"] {
        let o = rush(&f.dir, &format!("{name} x; echo after $?"));
        assert!(o.stderr.contains("not supported by rush"), "{name}: {}", o.stderr);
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
    for script in ["if true; then echo a", "echo 'unterminated", "echo a | | b", "for do done", "echo $(echo a", "fi", "cat <<EOF\nno end"] {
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
    let o = rush(&f.dir, "echo a &>> o.txt; ls nofile &>> o.txt; wc -l < o.txt");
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
    let o = run_in(&f.dir, RUSH, &["-c", "echo $0 $1 $2 $#", "name", "a", "b"], None, &[]);
    assert_eq!(o.stdout, "name a b 2\n");
    std::fs::write(f.dir.join("s.sh"), "echo \"script $1 $#\"\nexit 4\n").unwrap();
    let o = run_in(&f.dir, RUSH, &["s.sh", "x", "y"], None, &[]);
    assert_eq!((o.stdout.as_str(), o.code), ("script x 2\n", 4));
    let o = run_in(&f.dir, RUSH, &["nofile.sh"], None, &[]);
    assert_eq!(o.code, 127);
    let o = run_in(&f.dir, RUSH, &["-ec", "false; echo no"], None, &[]);
    assert_eq!((o.stdout.as_str(), o.code), ("", 1));
    let o = run_in(&f.dir, RUSH, &["-o", "pipefail", "-c", "false | true"], None, &[]);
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
    let o = run_in(&f.dir, RUSH, &[], Some("read x\nhello\necho \"got $x\"\ncat\nrest 1\nrest 2\n"), &[]);
    assert_eq!(o.stdout, "got hello\nrest 1\nrest 2\n");
    let o = run_in(&f.dir, RUSH, &["-s", "a", "b"], Some("echo $2 $1\nif true\nthen\n  echo multi\nfi\nexit 3\necho no\n"), &[]);
    assert_eq!((o.stdout.as_str(), o.code), ("b a\nmulti\n", 3));
    let o = run_in(&f.dir, RUSH, &[], Some("echo ok\nif true\n"), &[]);
    assert_eq!((o.stdout.as_str(), o.code), ("ok\n", 2));
    let o = run_in(&f.dir, RUSH, &[], Some("cat <<EOF\nhere $((1+1))\nEOF\necho end"), &[]);
    assert_eq!(o.stdout, "here 2\nend\n");
}

#[test]
fn large_data_does_not_block() {
    let f = Fixture::new("large");
    let o = rush(&f.dir, "x=$(cat big.txt); y=$(/bin/cat big.txt); z=$(cat big.txt | cat); echo ${#x} ${#y} ${#z}");
    let n = std::fs::metadata(f.dir.join("big.txt")).unwrap().len() - 1;
    assert_eq!(o.stdout, format!("{n} {n} {n}\n"));
    let o = rush(&f.dir, "cat big.txt big.txt big.txt | grep -c line; cat big.txt | head -1; yes | head -2 | wc -l");
    assert_eq!(o.stdout, "90000\nline 0 of the big file\n       2\n");
    // a here-document that is larger than a pipe buffer
    let body = "0123456789abcdef\n".repeat(8000);
    let o = rush(&f.dir, &format!("wc -c <<'EOF'\n{body}EOF"));
    assert_eq!(o.stdout.trim(), body.len().to_string());
}

#[test]
fn file_descriptors_do_not_leak() {
    let f = Fixture::new("fds");
    // the child sees only 0, 1, 2 (and the descriptor that `ls` itself opens)
    // (the test harness itself can leak a pipe into a child for a moment, so try a few times)
    let mut fewest = usize::MAX;
    for _ in 0..5 {
        let o = rush(&f.dir, "x=$(echo a | cat); { echo b; } > o.txt; for i in 1 2; do cat < f.txt > /dev/null; done; ls /dev/fd | tr '\\n' ' '");
        fewest = fewest.min(o.stdout.split_whitespace().count());
        if fewest <= 4 {
            break;
        }
    }
    assert!(fewest <= 4, "open descriptors: {fewest}");
    let o = rush(&f.dir, "exec 5< f.txt; read line <&5; echo $line; exec 5<&-; read l2 <&5");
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
    let o = rush(&f.dir, "export A=1; B=2; C=3 env | grep -E '^(A|B|C)=' | sort | tr '\\n' ' '");
    assert_eq!(o.stdout, "A=1 C=3 ");
    let o = rush(&f.dir, "PATH=/nonexistent ls 2>/dev/null; echo $?; PATH=/nonexistent; ls 2>/dev/null; echo $?");
    assert_eq!(o.stdout, "127\n127\n");
    let o = rush(&f.dir, "cd sub; /bin/pwd | sed 's|.*/||'; echo ${PWD##*/}; env | grep -c '^PWD=.*/sub$'");
    assert_eq!(o.stdout, "sub\nsub\n1\n");
    let o = rush(&f.dir, "unset HOME; env | grep -c '^HOME='");
    assert_eq!(o.stdout, "0\n");
}

// ---------- interactive mode on a pseudo-terminal ----------

struct Pty {
    master: i32,
    pid: i32,
    seen: Vec<u8>,
}

impl Pty {
    fn spawn(dir: &std::path::Path) -> Pty {
        use std::os::unix::process::CommandExt;
        use std::process::Command;
        let (mut master, mut slave) = (0, 0);
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        ws.ws_col = 80;
        ws.ws_row = 24;
        let r = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) };
        assert_eq!(r, 0);
        // other tests start processes at the same time: they must not inherit the terminal
        unsafe {
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let mut c = Command::new(RUSH);
        unsafe {
            // makes the slave the controlling terminal and the standard streams of the child
            c.pre_exec(move || {
                if libc::login_tty(slave) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        c.current_dir(dir).env("HOME", dir).env("PWD", dir).env("TERM", "xterm").env_remove("PS1");
        let child = c.spawn().unwrap();
        unsafe {
            libc::close(slave);
        }
        Pty { master, pid: child.id() as i32, seen: Vec::new() }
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
            assert!(start.elapsed().as_secs() < 10, "timeout waiting for {needle:?}; saw {text:?}");
            let mut fds = libc::pollfd { fd: self.master, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut fds, 1, 200) } > 0 {
                let n = unsafe { libc::read(self.master, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if n > 0 {
                    self.seen.extend_from_slice(&buf[..n as usize]);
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
            let mut fds = libc::pollfd { fd: self.master, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut fds, 1, 20) } > 0 {
                unsafe {
                    libc::read(self.master, buf.as_mut_ptr() as *mut libc::c_void, buf.len());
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
    }
}

#[test]
fn interactive_session_on_a_pty() {
    let f = Fixture::new("pty");
    std::fs::write(f.dir.join(".rushrc"), "alias hi='echo alias-works'\nGREETING=from-rc\n").unwrap();
    let mut p = Pty::spawn(&f.dir);
    // the default prompt
    p.expect("❯");
    // A prompt that the test can tell from a redraw of the line: it follows a line break.
    const P: &str = "\r\nPROMPT> ";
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
    p.expect("\r\nedited");
    p.expect(P);
    p.send("echo abXc\x02\x7f\r");
    p.expect("\r\nabc");
    p.expect(P);
    // a multi-line command uses the continuation prompt
    p.send("for i in 1 2; do\r");
    p.expect("\r\n> ");
    p.send("echo loop$i; done\r");
    p.expect("loop1\r\nloop2");
    p.expect(P);
    // history: the up arrow brings back the last command
    p.send("echo from-history\r");
    p.expect("\r\nfrom-history");
    p.expect(P);
    p.send("\x1b[A\r");
    p.expect("\r\nfrom-history");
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
    p.expect("\r\nstill-alive");
    p.expect(P);
    // Ctrl-C stops a running command, not the shell
    p.send("sh -c 'echo started; sleep 30'\r");
    p.expect("\r\nstarted");
    p.send("\x03");
    p.expect(P);
    p.send("echo status=$?\r");
    p.expect("status=130");
    p.expect(P);
    // a syntax error does not end the session
    p.send("echo a | | b\r");
    p.expect("rush: ");
    p.expect(P);
    p.send("cd sub; exit 5\r");
    assert_eq!(p.wait(), 5);
    let hist = std::fs::read_to_string(f.dir.join(".rush_history")).unwrap();
    assert!(hist.contains("echo from-history\n"), "{hist}");
    assert!(hist.contains("for i in 1 2; do; echo loop$i; done\n"), "{hist}");
}

impl Pty {
    fn resize(&self, cols: u16) {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        ws.ws_col = cols;
        ws.ws_row = 24;
        assert_eq!(unsafe { libc::ioctl(self.master, libc::TIOCSWINSZ, &ws) }, 0);
    }
}

#[test]
fn job_control_on_a_pty() {
    let f = Fixture::new("jobs");
    let mut p = Pty::spawn(&f.dir);
    p.expect("❯");
    const P: &str = "\r\nPROMPT> ";
    p.send("PS1='PROMPT> '\r");
    p.expect(P);
    // Ctrl-Z stops the foreground job; the shell comes back and the rest of the line does not run
    p.send("sh -c 'echo one; sleep 30; echo resumed'; echo AF$((6*7))TER\r");
    p.expect("\r\none");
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
    assert!(!seen.contains("Running") && !seen.contains("Stopped   sleep"), "{seen}");
    p.expect(P);
    // a pipeline is one job
    p.send("sh -c 'echo two; sleep 32' | cat\r");
    p.expect("\r\ntwo");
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
    p.expect("\r\nPROMPT> ");
    p.send("echo half-typed");
    p.expect("half-typed");
    p.resize(40);
    // the redraw starts at the left edge and shows the prompt and the text again
    p.expect("\x1b[JPROMPT> echo half-typed");
    p.send("-done\r");
    p.expect("\r\nhalf-typed-done");
    p.send("exit\r");
    assert_eq!(p.wait(), 0);
}
