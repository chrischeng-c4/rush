//! A group has one producer and one or more prepared stdin consumers.
//! Only the producer can decline at dispatch. Consumers are parsed before
//! the producer starts, so neither pipes nor command effects need replay.
use super::{flow_status, static_name, Command, Io, Launch, Shell};
use crate::{agent, builtins, expand, guard, sys, tools, zsh};

pub(super) struct Group<'a> {
    producer: Vec<String>,
    names: Vec<&'a str>,
    out: Io,
}

impl Group<'_> {
    pub(super) fn len(&self) -> usize {
        self.names.len()
    }
}

fn simple(cmd: &Command) -> Option<&str> {
    let Command::Simple(sc) = cmd else {
        return None;
    };
    if !sc.assigns.is_empty() || !sc.redirs.is_empty() {
        return None;
    }
    static_name(sc)
}

/// Record the first actual transfer (including EOF on empty input).
/// A producer may decline before transfer or die from SIGPIPE after it.
fn traced(mut filter: sys::Filter, names: &[&str]) -> sys::Filter {
    let Ok(path) = std::env::var("RUSH_FUSE_TRACE") else {
        return filter;
    };
    let mut entry = Some(format!("fused\t{}\n", names.join("|")));
    let mut deferred = false;
    Box::new(move |data, eof, out| {
        if let Some(line) = entry.take_if(|_| !deferred || eof) {
            let fd = sys::open(
                &path,
                libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_CLOEXEC,
                0o600,
            );
            if fd >= 0 {
                sys::write_all(fd, line.as_bytes());
                sys::close(fd);
            } else if sys::errno() == libc::EMFILE {
                // The producer may hold the last free descriptor until EOF.
                entry = Some(line);
                deferred = true;
            }
        }
        filter(data, eof, out)
    })
}

/// The recognized Claude function is equivalent to a native filter only
/// on complete, validated text. Keep live stdin and unknown producers on
/// the original poll-based path, where a slow writer can be interrupted.
fn finite_source(argv: &[String]) -> bool {
    match argv[0].as_str() {
        "echo" | "printf" | "pwd" | "ls" | "find" => true,
        "cat" => {
            let files = if argv.get(1).is_some_and(|s| s == "-n") {
                &argv[2..]
            } else {
                &argv[1..]
            };
            !files.is_empty()
                && files
                    .iter()
                    .all(|f| f != "-" && tools::stat(f).is_some_and(|st| tools::is_reg(&st)))
        }
        "jq" => crate::jq::pipeline_input(&argv[1..]) == Some(false),
        "xargs" => crate::awk_xargs::nul_jq(&argv[1..]),
        _ => false,
    }
}

impl Shell {
    fn snapshot_grep(
        &self,
        args: Vec<String>,
        check: agent::GrepStdin,
        mut filter: sys::Filter,
    ) -> sys::Filter {
        let (zsh, snapshot, _) = self.opts.grep_fn.as_ref().unwrap().clone();
        let guard = self.opts.guard;
        // The normal spawn path also inherits environ when it is pristine.
        let exported = (!self.env_pristine).then(|| {
            self.vars
                .iter()
                .filter(|(_, v)| v.exported)
                .map(|(k, v)| (k.clone(), v.val.clone()))
                .collect::<Vec<_>>()
        });
        let start = std::time::Instant::now();
        let mut host = None;
        Box::new(move |data, eof, out| {
            if host.is_none() {
                let within = data.len() <= agent::GREP_STDIN_MAX
                    && start.elapsed().as_millis() < u128::from(agent::GREP_STDIN_WAIT_MS);
                if within && !eof {
                    return None;
                }
                let Some(why) = check.fallback(data, within && eof) else {
                    return filter(data, true, out);
                };
                agent::trace("grep", &format!("zsh: {why}"));
                // Forward only the bytes at this edge. Never restart jq,
                // xargs or any other stage to reconstruct them.
                let argv = agent::grep_zsh_argv(&zsh, &snapshot, &args);
                if guard {
                    if let Some(reason) = guard::deny_argv(&argv) {
                        agent::blocked(&reason);
                    }
                }
                let mut cmd = std::process::Command::new(&argv[0]);
                cmd.args(&argv[1..]);
                if let Some(vars) = &exported {
                    cmd.env_clear().envs(vars.iter().map(|(k, v)| (k, v)));
                }
                match crate::forward::Forward::new(&mut cmd, out.is_pipe()) {
                    Ok(child) => host = Some(child),
                    Err(_) => {
                        sys::err("grep: cannot give the input to zsh");
                        return Some(2);
                    }
                }
            }
            host.as_mut().unwrap().push(data, eof, out)
        })
    }

    fn group_argv(&mut self, cmd: &Command, name: &str) -> Option<Vec<String>> {
        let Command::Simple(sc) = cmd else {
            return None;
        };
        if self.funcs.contains_key(name)
            || (name == "find" && self.opts.find_fn.is_some())
            || !sc.words.iter().all(|w| expand::is_pure_word(w))
            || (!builtins::is_builtin(name) && !self.tool_usable(name))
        {
            return None;
        }
        let argv = self.pure_argv(sc).ok()??;
        if argv.first()?.as_str() != name
            || (name == "xargs" && !crate::awk_xargs::can_pipe_xargs(&argv[1..]))
            || (self.opts.zsh && builtins::needs_zsh(name, &argv[1..]))
            || (self.opts.guard && guard::check_argv(&argv) != guard::ArgvAction::Allow)
        {
            return None;
        }
        Some(argv)
    }

    /// Greedily link adjacent stages. Plan at the point of launch: a
    /// preceding ordinary command may have performed expansions of its own.
    pub(super) fn plan_group<'a>(&mut self, cmds: &'a [Command]) -> Option<Group<'a>> {
        if cmds.len() < 2
            || self.interactive
            || !self.opts.tools
            || self.opts.xtrace
            || self.opts.nounset
        {
            return None;
        }
        let name = simple(&cmds[0])?;
        if (name == "grep" && self.opts.grep_fn.is_some())
            || !tools::can_produce(name)
            || !tools::can_consume(simple(&cmds[1])?)
        {
            return None;
        }
        let producer = self.group_argv(&cmds[0], name)?;
        let mut names = vec![name];
        let mut filters = Vec::new();
        let mut snapshot = None;
        // Propagating a full block can visit the links recursively. Split
        // exceptionally long commands rather than exhausting the stack.
        for (i, cmd) in cmds.iter().enumerate().take(tools::MAX_GROUP).skip(1) {
            let Some(name) = simple(cmd).filter(|n| tools::can_consume(n)) else {
                break;
            };
            let Some(argv) = self.group_argv(cmd, name) else {
                break;
            };
            let Some(filter) = tools::stdin_filter(
                name,
                &argv[1..],
                self.opts.pipefail,
                self.opts.guard,
                i + 1 == cmds.len(),
            ) else {
                break;
            };
            if name == "grep" && self.opts.grep_fn.is_some() {
                if snapshot.is_some() || !finite_source(&producer) {
                    break;
                }
                let args: Vec<_> = argv.into_iter().skip(1).collect();
                let words: Vec<_> = args.iter().map(String::as_str).collect();
                let Some(check) = agent::GrepStdin::new(&words) else {
                    break;
                };
                snapshot = Some((filters.len(), args, check));
            }
            names.push(name);
            filters.push(filter);
        }
        if filters.is_empty() {
            return None;
        }
        let mut out = Io::fd();
        let trace_at = snapshot.as_ref().map_or(0, |(i, ..)| *i);
        for (i, mut filter) in filters.into_iter().enumerate().rev() {
            if i == trace_at {
                filter = traced(filter, &names);
                if let Some((_, args, check)) = snapshot.take() {
                    filter = self.snapshot_grep(args, check, filter);
                }
            }
            out = Io::pipe(filter, out);
        }
        Some(Group {
            producer,
            names,
            out,
        })
    }

    pub(super) fn launch_group(
        &mut self,
        group: Group<'_>,
        cmds: &[Command],
        last: bool,
    ) -> Launch {
        if last {
            return Launch::Done(self.run_group(group, cmds));
        }
        // Do not fill the boundary pipe before its reader has been launched.
        match self.fork_job() {
            0 => {
                let st = self.run_group(group, cmds);
                self.child_exit(st)
            }
            -1 => Launch::Done(1),
            pid => Launch::Pid(pid),
        }
    }

    pub(super) fn run_group(&mut self, group: Group<'_>, cmds: &[Command]) -> i32 {
        let Group {
            producer,
            names,
            mut out,
        } = group;
        self.cmdsub_ran = false;
        if let Command::Simple(sc) = &cmds[0] {
            zsh::at_line(sc.line);
        }
        let (name, args) = (names[0], &producer[1..]);
        let status = if builtins::is_builtin(name) {
            flow_status(builtins::run(self, name, args, &mut out))
        } else if let Some(st) = tools::run_with_guard(name, args, &mut out, self.opts.guard) {
            st
        } else {
            // The producer rejected its form before consuming stdin or
            // emitting output. Run only that argv externally. The remaining
            // suffix may still form a group, with a real pipe at its start.
            drop(out);
            return flow_status(self.run_pipe_groups(cmds, None, Some(&producer)));
        };
        out.finish_pipe(status, self.opts.pipefail)
    }
}
