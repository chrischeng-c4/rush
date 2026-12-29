//! A group has one producer and one or more prepared stdin consumers.
//! Only the producer can decline at dispatch. Consumers are parsed before
//! the producer starts, so neither pipes nor command effects need replay.
use super::{flow_status, static_name, Command, Io, Launch, Shell};
use crate::{agent, builtins, expand, guard, raw, signal, sys, tools, zsh};

pub(super) struct Group {
    producer: Vec<String>,
    len: usize,
    out: Io,
}

impl Group {
    pub(super) fn len(&self) -> usize {
        self.len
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
fn traced(mut filter: sys::Filter, cmds: &[Command]) -> sys::Filter {
    let Ok(path) = std::env::var("RUSH_FUSE_TRACE") else {
        return filter;
    };
    let names: Vec<_> = cmds.iter().filter_map(simple).collect();
    let mut entry = Some(format!("fused\t{}\n", names.join("|")));
    let mut deferred = false;
    Box::new(move |data, eof, out| {
        if let Some(line) = entry.take_if(|_| !deferred || eof) {
            let fd = sys::open_plain(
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

impl Shell {
    fn snapshot_grep(
        &self,
        args: Vec<String>,
        check: agent::GrepStdin,
        mut filter: sys::Filter,
    ) -> sys::Filter {
        let agent::GrepFn { zsh, snapshot, .. } = self.opts.grep_fn.as_ref().unwrap().clone();
        let guard = self.opts.guard;
        // The normal spawn path also inherits environ when it is pristine.
        let exported = (!self.env_pristine).then(|| {
            self.vars
                .iter()
                .filter(|(_, v)| v.exported)
                .map(|(k, v)| (k.clone(), v.val.clone()))
                .collect::<Vec<_>>()
        });
        // The deadline bounds waiting for the rest of a stream. Work done
        // before the first in-memory transfer is not time spent waiting.
        let mut start = None;
        let mut host = None;
        Box::new(move |data, eof, out| {
            if host.is_none() {
                let within = data.len() <= agent::GREP_STDIN_MAX
                    && start
                        .get_or_insert_with(std::time::Instant::now)
                        .elapsed()
                        .as_millis()
                        < u128::from(agent::GREP_STDIN_WAIT_MS);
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
                        agent::blocked_at_run(&reason);
                    }
                }
                let mut cmd = std::process::Command::new(raw::os(&argv[0]));
                cmd.args(argv[1..].iter().map(|a| raw::os(a)));
                if let Some(vars) = &exported {
                    cmd.env_clear()
                        .envs(vars.iter().map(|(k, v)| (k, raw::os(v))));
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
            || argv.iter().any(|a| raw::has(a))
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
    pub(super) fn plan_group(&mut self, cmds: &[Command], stdout_fd: i32) -> Option<Group> {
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
                (i + 1 == cmds.len()).then_some(stdout_fd),
            ) else {
                break;
            };
            if let Some(gfn) = self.opts.grep_fn.as_ref().filter(|_| name == "grep") {
                if snapshot.is_some()
                    || !tools::snapshot_source(&producer[0], &producer[1..], false)
                {
                    break;
                }
                let args: Vec<_> = argv.into_iter().skip(1).collect();
                let words: Vec<_> = args.iter().map(String::as_str).collect();
                if gfn.opt_guard && (gfn.alias || agent::grep_opt_guard_collision(&words).is_some())
                {
                    break;
                }
                let Some(check) = agent::GrepStdin::new(&words, gfn.opt_guard) else {
                    break;
                };
                snapshot = Some((filters.len(), args, check));
            }
            filters.push(filter);
        }
        if filters.is_empty() {
            return None;
        }
        let mut out = Io::fd();
        let len = filters.len() + 1;
        let trace_at = snapshot.as_ref().map_or(0, |(i, ..)| *i);
        for (i, mut filter) in filters.into_iter().enumerate().rev() {
            if i == trace_at {
                filter = traced(filter, &cmds[..len]);
                if let Some((_, args, check)) = snapshot.take() {
                    filter = self.snapshot_grep(args, check, filter);
                }
            }
            out = Io::pipe(filter, out);
        }
        Some(Group { producer, len, out })
    }

    pub(super) fn launch_group(&mut self, group: Group, cmds: &[Command], last: bool) -> Launch {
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

    pub(super) fn run_group(&mut self, group: Group, cmds: &[Command]) -> i32 {
        let Group {
            producer, mut out, ..
        } = group;
        self.cmdsub_ran = false;
        if let Command::Simple(sc) = &cmds[0] {
            zsh::at_line(sc.line);
        }
        let (name, args) = (producer[0].as_str(), &producer[1..]);
        let guard = self.opts.guard;
        let done = signal::interruptible(|| {
            if builtins::is_builtin(name) {
                Some(flow_status(builtins::run(self, name, args, &mut out)))
            } else {
                tools::run_with_guard(name, args, &mut out, guard)
            }
        });
        // the other stages must not see the end of the data
        let Ok(done) = done else { self.hang_up() };
        let status = if let Some(st) = done {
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
