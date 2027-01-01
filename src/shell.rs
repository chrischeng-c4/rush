//! Shell state and command execution.

mod agy_shell;
mod fusion;
mod hangar;

use crate::ast::*;
use crate::builtins;
use crate::parser;
use crate::pattern;
use crate::raw;
use crate::signal;
use crate::sys::{self, Io};
use crate::tools;
use crate::zsh;
use std::collections::HashMap;
use std::ffi::CString;
use std::os::unix::ffi::OsStringExt;
use std::rc::Rc;

pub enum Flow {
    Break(u32),
    Continue(u32),
    Return(i32),
    Exit(i32),
    /// Stop the current command list. A non-interactive shell exits with this status.
    Abort(i32),
}

pub type R = Result<i32, Flow>;

#[derive(Clone)]
pub struct Var {
    pub val: String,
    pub exported: bool,
    pub readonly: bool,
}

#[derive(PartialEq, Clone, Copy)]
pub enum Mode {
    /// Start the command and wait for it.
    Wait,
    /// Start an external command and return its pid.
    NoWait,
    /// Replace this process with an external command.
    Exec,
}

pub enum Launch {
    Done(i32),
    Pid(i32),
}

#[derive(Default)]
pub struct Opts {
    pub errexit: bool,
    pub nounset: bool,
    pub xtrace: bool,
    pub noglob: bool,
    pub pipefail: bool,
    /// Run cat, wc, head, tail, grep, ls and similar commands inside the shell.
    pub tools: bool,
    /// Agent prefix mode: the zsh that runs what rush cannot.
    pub shell: String,
    /// Expand words as zsh does (agent prefix mode): the value of an unquoted parameter
    /// is one word and not a pattern; a pattern with no match is an error; `echo`
    /// reads backslash escapes.
    pub zsh: bool,
    /// Snapshot options used only while expanding pathnames.
    pub nocase_glob: bool,
    pub numeric_glob_sort: bool,
    /// A request of bash: the names that a pattern matches are in the order of the
    /// locale, as bash and zsh sort them.
    pub collate_glob: bool,
    /// Match macOS `/bin/sh` builtin `echo` (POSIX/XSI mode: no `-n`/`-e`/`-E` flag
    /// parsing, interprets `\a \b \c \f \n \r \t \v \\ \0NNN \xHH`).
    pub sh_echo: bool,
    /// Agent prefix mode: ask the guard before a program starts.
    pub guard: bool,
    /// Agent prefix mode, and the snapshot has the `grep` function of Claude Code: the
    /// path of zsh and of the snapshot, and true if the alias of `grep` is in force too.
    /// See `agent::grep_run`.
    pub grep_fn: Option<crate::agent::GrepFn>,
    pub find_fn: Option<Rc<crate::agent_find::Programs>>,
}

pub type Saved = Vec<(i32, i32)>;

/// A job of the interactive shell: one process group.
pub struct Job {
    pub id: usize,
    pub pgid: i32,
    /// Processes that have not been waited for yet.
    pub pids: Vec<i32>,
    pub cmd: String,
    pub stopped: bool,
    /// Terminal modes of the job at the time it stopped.
    tmodes: Option<libc::termios>,
}

struct EnvP {
    _own: Vec<CString>,
    _ptrs: Vec<*const libc::c_char>,
    raw: *const *const libc::c_char,
}

#[cfg(target_os = "macos")]
pub fn os_environ() -> *const *const libc::c_char {
    unsafe { *libc::_NSGetEnviron() as *const *const libc::c_char }
}

#[cfg(not(target_os = "macos"))]
pub fn os_environ() -> *const *const libc::c_char {
    extern "C" {
        static environ: *const *const libc::c_char;
    }
    unsafe { environ }
}

pub struct Shell {
    pub vars: HashMap<String, Var>,
    pub positional: Vec<String>,
    pub arg0: String,
    pub funcs: HashMap<String, Rc<Command>>,
    /// The line of the definition of each function, for the messages of zsh.
    pub func_lines: HashMap<String, u32>,
    pub aliases: HashMap<String, String>,
    pub last_status: i32,
    pub last_bg: i32,
    /// This is a job in the background with no job control: INT and QUIT are ignored.
    in_background: bool,
    /// The signals that `trap ''` ignores, by their bit. A subshell keeps the mask.
    pub trap_ignored: u64,
    /// The `source` commands that run.
    pub sourcing: u32,
    pub jobs: Vec<i32>,
    pub opts: Opts,
    pub interactive: bool,
    host_brief: Option<hangar::HostBrief>,
    pub noerrexit: u32,
    pub path_cache: HashMap<String, String>,
    env_cache: Option<Vec<CString>>,
    env_pristine: bool,
    pub internal_fds: Vec<i32>,
    /// Copies of descriptors 0 and 1 while a pipe or a file of the shell is in their place in
    /// this process, to start a program with it. The first is the outermost. See `hang_up`.
    pub replaced: Vec<[Option<i32>; 2]>,
    pub locals: Vec<Vec<(String, Option<Var>)>>,
    pub traps: HashMap<i32, String>,
    /// The signals whose trap runs now, one bit for each.
    running_traps: u32,
    /// Those of them whose trap must run once more when it is over.
    repeat_traps: u32,
    /// Those that got another action while they run.
    replaced_traps: u32,
    pub cmdsub_ran: bool,
    /// Set for the one command of `$( )`: native git may only read (issue 222).
    pub git_reads_only: bool,
    /// With `git_reads_only`: a redirection takes standard output from the substitution.
    pub git_output_moved: bool,
    /// `$$`: the process id of the outermost shell. A subshell keeps it.
    pub pid: i32,
    pub reset_sigs: bool,
    pub optoff: usize,
    heredoc_seq: u32,
    /// The shell of zsh ends from inside `eval`: `exit`, `return` or a parameter that
    /// is not set. A message of the `EXIT` trap then names a line of `eval`.
    pub exits_in_eval: bool,
    /// `set -e` ends the shell: zsh then runs the trap outside `eval`.
    errexit_fired: bool,
    /// The pipe on which the last command of a pipeline reports an end of the list.
    last_stage: Option<i32>,
    /// Job control is on: the shell owns a terminal and puts each job in its own process group.
    pub job_ctl: bool,
    pub tty_fd: i32,
    pub shell_pgid: i32,
    pub shell_tmodes: Option<libc::termios>,
    /// Above zero inside a command substitution, where processes stay in the shell's group.
    pub nojob: u32,
    pub job_table: Vec<Job>,
    /// The input line that is running, for job messages.
    pub cur_line: String,
    // the job that is starting or in the foreground
    cur_pgid: i32,
    cur_pids: Vec<i32>,
    cur_id: usize,
    cur_cmd: String,
    cur_bg: bool,
    tty_given: bool,
    pending_stop: bool,
    pub telem_active: bool,
    pub telem_route: &'static str,
    pub telem_gate_wait_us: u64,
    active_gates: Vec<(i32, crate::ipc::GateGuard)>,
    pipe_gate_depth: usize,
    gate_group: Option<String>,
    pub dir_stack: Vec<String>,
    pub history_entries: Vec<String>,
}

pub fn flow_status(r: R) -> i32 {
    match r {
        Ok(s) | Err(Flow::Exit(s)) | Err(Flow::Return(s)) | Err(Flow::Abort(s)) => s,
        Err(_) => 0,
    }
}

fn static_name(sc: &SimpleCmd) -> Option<&str> {
    match sc.words.first()?.as_slice() {
        [Part::Lit(s)] if !pattern::word_has_glob(s) => Some(s),
        _ => None,
    }
}

fn literal_cow(w: &Word) -> Option<std::borrow::Cow<'_, str>> {
    match w.as_slice() {
        [Part::Lit(s)] | [Part::Quoted(s)] => Some(std::borrow::Cow::Borrowed(s.as_str())),
        _ => crate::guard::literal(w).map(std::borrow::Cow::Owned),
    }
}

#[derive(PartialEq)]
pub enum Kind {
    External,
    Tool,
    Other,
}

impl Shell {
    pub fn new() -> Shell {
        let mut vars = HashMap::with_capacity(96);
        for (k, v) in std::env::vars_os() {
            let k = k.to_string_lossy().into_owned();
            if !parser::is_name(&k) || k == "IFS" {
                continue;
            }
            vars.insert(
                k,
                Var {
                    val: raw::string(v.into_vec()),
                    exported: true,
                    readonly: false,
                },
            );
        }
        let mut sh = Shell {
            vars,
            positional: Vec::new(),
            arg0: "rush".into(),
            funcs: HashMap::new(),
            func_lines: HashMap::new(),
            aliases: HashMap::new(),
            last_status: 0,
            last_bg: 0,
            in_background: false,
            trap_ignored: 0,
            sourcing: 0,
            jobs: Vec::new(),
            opts: Opts {
                tools: true,
                ..Default::default()
            },
            interactive: false,
            host_brief: None,
            noerrexit: 0,
            path_cache: HashMap::new(),
            env_cache: None,
            env_pristine: true,
            internal_fds: Vec::new(),
            replaced: Vec::new(),
            locals: Vec::new(),
            traps: HashMap::new(),
            running_traps: 0,
            repeat_traps: 0,
            replaced_traps: 0,
            cmdsub_ran: false,
            git_reads_only: false,
            git_output_moved: false,
            pid: unsafe { libc::getpid() },
            reset_sigs: false,
            optoff: 0,
            heredoc_seq: 0,
            exits_in_eval: false,
            errexit_fired: false,
            last_stage: None,
            job_ctl: false,
            tty_fd: -1,
            shell_pgid: 0,
            shell_tmodes: None,
            nojob: 0,
            job_table: Vec::new(),
            cur_line: String::new(),
            cur_pgid: 0,
            cur_pids: Vec::new(),
            cur_id: 0,
            cur_cmd: String::new(),
            cur_bg: false,
            tty_given: false,
            pending_stop: false,
            telem_active: false,
            telem_route: "rush_inproc",
            telem_gate_wait_us: 0,
            active_gates: Vec::new(),
            pipe_gate_depth: 0,
            gate_group: std::env::var("RUSH_GATE_GROUP")
                .ok()
                .filter(|s| !s.is_empty()),
            dir_stack: Vec::new(),
            history_entries: Vec::new(),
        };
        if sh.vars.contains_key("RUSH_EXTERNAL") {
            sh.opts.tools = false;
        }
        // PWD from the environment is used only when it names the current directory.
        let ok = match sh.vars.get("PWD") {
            Some(v) if v.val.starts_with('/') => {
                match (std::fs::metadata(raw::os(&v.val)), std::fs::metadata(".")) {
                    (Ok(a), Ok(b)) => {
                        use std::os::unix::fs::MetadataExt;
                        a.dev() == b.dev() && a.ino() == b.ino()
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if !ok {
            if let Ok(d) = std::env::current_dir() {
                sh.vars.insert(
                    "PWD".into(),
                    Var {
                        val: raw::os_string(d),
                        exported: true,
                        readonly: false,
                    },
                );
                sh.env_pristine = false;
            }
        }
        sh
    }

    pub fn record_history(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() || (line.contains('\n') && line.len() > 4096) {
            return;
        }
        let one = line.replace('\n', "; ");
        if self.history_entries.last().map(|s| s.as_str()) == Some(one.as_str()) {
            return;
        }
        self.history_entries.push(one);
    }

    // ---------- variables ----------

    pub fn get_var(&self, name: &str) -> Option<String> {
        self.vars.get(name).map(|v| v.val.clone())
    }

    pub fn var_str(&self, name: &str) -> &str {
        self.vars.get(name).map(|v| v.val.as_str()).unwrap_or("")
    }

    pub fn env_changed(&mut self) {
        self.env_pristine = false;
        self.env_cache = None;
    }

    pub fn set_var(&mut self, name: &str, val: String) -> Result<(), Flow> {
        match self.vars.get_mut(name) {
            Some(v) => {
                if v.readonly {
                    zsh::err(
                        None,
                        &format!("read-only variable: {name}"),
                        &format!("{name}: readonly variable"),
                    );
                    return Err(Flow::Abort(1));
                }
                if v.val != val {
                    if name == "PATH" {
                        self.path_cache.clear();
                    }
                    v.val = val;
                    if v.exported {
                        self.env_changed();
                    }
                }
            }
            None => {
                if name == "PATH" {
                    self.path_cache.clear();
                }
                self.vars.insert(
                    name.to_string(),
                    Var {
                        val,
                        exported: false,
                        readonly: false,
                    },
                );
            }
        }
        Ok(())
    }

    pub fn export_var(&mut self, name: &str) {
        match self.vars.get_mut(name) {
            Some(v) => {
                if v.exported {
                    return;
                }
                v.exported = true;
            }
            None => {
                // exported without a value: remembered, but not passed on until it is set
                self.vars.insert(
                    name.to_string(),
                    Var {
                        val: String::new(),
                        exported: true,
                        readonly: false,
                    },
                );
            }
        }
        self.env_changed();
    }

    pub fn unset_var(&mut self, name: &str) -> bool {
        if let Some(v) = self.vars.get(name) {
            if v.readonly {
                sys::err(&format!("unset: {name}: readonly variable"));
                return false;
            }
            if v.exported {
                self.env_changed();
            }
            self.vars.remove(name);
            if name == "PATH" {
                self.path_cache.clear();
            }
        }
        true
    }

    fn envp(&mut self, temp: &[(String, String)]) -> EnvP {
        if temp.is_empty() && self.env_pristine {
            return EnvP {
                _own: Vec::new(),
                _ptrs: Vec::new(),
                raw: os_environ(),
            };
        }
        if self.env_cache.is_none() {
            let mut names: Vec<&String> = self
                .vars
                .iter()
                .filter(|(_, v)| v.exported)
                .map(|(k, _)| k)
                .collect();
            names.sort();
            let list = names
                .into_iter()
                .map(|k| sys::cstr(&format!("{k}={}", self.vars[k].val)))
                .collect();
            self.env_cache = Some(list);
        }
        let cache = self.env_cache.as_ref().unwrap();
        let mut own = Vec::with_capacity(temp.len());
        let mut ptrs: Vec<*const libc::c_char> = Vec::with_capacity(cache.len() + temp.len() + 1);
        for c in cache {
            if !temp.is_empty() {
                let b = c.as_bytes();
                let name = &b[..b.iter().position(|x| *x == b'=').unwrap_or(b.len())];
                if temp.iter().any(|(n, _)| n.as_bytes() == name) {
                    continue;
                }
            }
            ptrs.push(c.as_ptr());
        }
        for (i, (n, v)) in temp.iter().enumerate() {
            // of two assignments to one name, the last one counts
            if temp[i + 1..].iter().all(|(later, _)| later != n) {
                own.push(sys::cstr(&format!("{n}={v}")));
            }
        }
        for c in &own {
            ptrs.push(c.as_ptr());
        }
        ptrs.push(std::ptr::null());
        let raw = ptrs.as_ptr();
        EnvP {
            _own: own,
            _ptrs: ptrs,
            raw,
        }
    }

    // ---------- command lookup ----------

    fn is_executable_file(path: &str) -> bool {
        let c = sys::cstr(path);
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            libc::stat(c.as_ptr(), &mut st) == 0
                && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
                && libc::access(c.as_ptr(), libc::X_OK) == 0
        }
    }

    pub(crate) fn search_path(path: &str, name: &str) -> Option<String> {
        for dir in path.split(':') {
            let full = if dir.is_empty() {
                name.to_string()
            } else {
                format!("{dir}/{name}")
            };
            if Self::is_executable_file(&full) {
                return Some(full);
            }
        }
        None
    }

    pub fn resolve(&mut self, name: &str) -> Option<String> {
        if name.contains('/') {
            return Some(name.to_string());
        }
        if let Some(p) = self.path_cache.get(name) {
            return Some(p.clone());
        }
        let path = self
            .vars
            .get("PATH")
            .map(|v| v.val.as_str())
            .unwrap_or("/usr/bin:/bin");
        let found = Self::search_path(path, name)?;
        self.path_cache.insert(name.to_string(), found.clone());
        Some(found)
    }

    /// The program that an external command starts: a temporary `PATH` of the
    /// command comes before the one of the shell.
    fn command_path(&mut self, arg0: &str, temp: &[(String, String)]) -> Option<String> {
        match temp.iter().rev().find(|(k, _)| k == "PATH") {
            Some((_, p)) if !arg0.contains('/') => Self::search_path(p, arg0),
            _ => self.resolve(arg0),
        }
    }

    /// `rush` answers `gh` / `glab` itself only for the original program in a
    /// standard directory, or for a bare name that `PATH` does not have. Gives the
    /// program in the first case, and `None` when `rush` does not answer.
    fn forge_program(&mut self, arg0: &str, temp: &[(String, String)]) -> Option<Option<String>> {
        // Neither case is answered natively: no lookup and no read for them.
        if rush_external_enabled(&self.vars, temp) || sys::isatty(1) {
            return None;
        }
        let Some(path) = self.command_path(arg0, temp) else {
            return Some(None);
        };
        forge_original(&path, self.var_str("HOME")).then_some(Some(path))
    }

    /// Resolves the exact `git` executable path when an in-process tool may stand in for it.
    pub fn git_program(&mut self, arg0: &str, temp: &[(String, String)]) -> Option<String> {
        if !self.opts.tools {
            return None;
        }
        let resolved = if arg0.contains('/') {
            Self::is_executable_file(arg0).then(|| arg0.to_string())?
        } else {
            // a temporary `PATH` of the command comes first
            self.command_path("git", temp)?
        };
        // The official test suite puts its own `git` first (028 section 7.2); no effect
        // in a release build.
        #[cfg(debug_assertions)]
        if let Some(dir) = std::env::var_os("RUSH_TEST_STANDARD_DIR") {
            if std::path::Path::new(&resolved).parent() == Some(std::path::Path::new(&dir)) {
                return Some(resolved);
            }
        }
        matches!(
            resolved.as_str(),
            "/usr/bin/git" | "/opt/homebrew/bin/git" | "/usr/local/bin/git"
        )
        .then_some(resolved)
    }

    /// An in-process tool stands in for the system program only when the name
    /// resolves to that program: `/bin/<name>` or `/usr/bin/<name>`.
    #[cfg(test)]
    pub fn git_usable(&mut self, arg0: &str, temp: &[(String, String)]) -> bool {
        self.git_program(arg0, temp).is_some()
    }

    pub fn tool_usable(&mut self, name: &str) -> bool {
        if !self.opts.tools || !tools::is_tool(name) {
            return false;
        }
        if crate::captools::needs_process_env(name) && !self.env_pristine {
            return false;
        }
        if name == "xargs" {
            let here_path = self
                .vars
                .get("PATH")
                .filter(|v| v.exported)
                .map(|v| v.val.as_str());
            if here_path != std::env::var("PATH").ok().as_deref() {
                return false;
            }
        }
        // A tool reads the environment of the process. If the shell has another value
        // for a variable that changes the result, the real program runs.
        for n in tools::ENV_NAMES {
            let here = self
                .vars
                .get(*n)
                .filter(|v| v.exported)
                .map(|v| v.val.as_str());
            if here != std::env::var(n).ok().as_deref() {
                return false;
            }
        }
        match self.resolve(name) {
            Some(p) => {
                p.strip_prefix("/bin/")
                    .or_else(|| p.strip_prefix("/usr/bin/"))
                    .or_else(|| {
                        (name == "jq")
                            .then(|| {
                                p.strip_prefix("/opt/homebrew/bin/")
                                    .or_else(|| p.strip_prefix("/usr/local/bin/"))
                            })
                            .flatten()
                    })
                    == Some(name)
            }
            None => false,
        }
    }

    pub fn classify(&mut self, cmd: &Command) -> Kind {
        if let Command::Simple(sc) = cmd {
            if let Some(n) = static_name(sc) {
                if self.funcs.contains_key(n)
                    || (self.interactive && self.aliases.contains_key(n))
                    || builtins::is_builtin(n)
                    || (self.opts.zsh && matches!(n, "which" | "setopt"))
                {
                    return Kind::Other;
                }
                if (n == "find" && self.opts.find_fn.is_some()) || self.tool_usable(n) {
                    return Kind::Tool;
                }
                return Kind::External;
            }
        }
        Kind::Other
    }

    pub fn command_names(&self) -> Vec<String> {
        let mut v: Vec<String> = builtins::NAMES.iter().map(|s| s.to_string()).collect();
        v.extend(self.funcs.keys().cloned());
        v.extend(self.aliases.keys().cloned());
        v
    }

    // ---------- processes ----------

    /// Fork a process that stays in the group of this shell.
    pub fn fork(&mut self) -> i32 {
        self.fork_impl(false)
    }

    /// Fork a process that belongs to the current job.
    fn fork_job(&mut self) -> i32 {
        self.fork_impl(true)
    }

    fn fork_impl(&mut self, job: bool) -> i32 {
        let job = job && self.job_on();
        let held = signal::hold_hangup();
        let pid = unsafe { libc::fork() };
        if pid != 0 {
            signal::release_hangup(held);
        }
        if pid == 0 {
            self.replaced.clear();
            if job {
                // Both the parent and the child do this, so the order they run in does not matter.
                unsafe {
                    libc::setpgid(0, self.cur_pgid);
                    if !self.cur_bg {
                        libc::tcsetpgrp(self.tty_fd, libc::getpgrp());
                    }
                }
            }
            for (_, g) in std::mem::take(&mut self.active_gates) {
                std::mem::forget(g);
            }
            for fd in std::mem::take(&mut self.internal_fds) {
                sys::close(fd);
            }
            if self.reset_sigs {
                unsafe {
                    for sig in [
                        libc::SIGINT,
                        libc::SIGQUIT,
                        libc::SIGTTIN,
                        libc::SIGTTOU,
                        libc::SIGPIPE,
                    ] {
                        libc::signal(sig, libc::SIG_DFL);
                    }
                    if job {
                        // Only a job can be stopped from the keyboard. A process the shell
                        // reads from (command substitution) must not stop: the shell would wait for ever.
                        libc::signal(libc::SIGTSTP, libc::SIG_DFL);
                    }
                }
            }
            // also in `-i -c`, which has no `reset_sigs`
            signal::unshrug(libc::SIGTERM);
            // a pipeline in a job in the background goes on ignoring QUIT
            if self.opts.zsh && !self.in_background {
                signal::reset(libc::SIGQUIT, true);
            }
            // before the loop: it resets SIGALRM when that has a trap
            signal::forget_hangup();
            for (sig, action) in &self.traps {
                let keep = action.is_empty() && !self.reset_sigs;
                if *sig > 0 && !keep {
                    signal::reset(*sig, self.opts.zsh);
                }
            }
            if signal::any_pending() {
                // they came to the parent, which runs its traps itself
                signal::take_all().for_each(drop);
            }
            signal::set_exit_trap(false);
            signal::release_hangup(held);
            self.traps.clear();
            self.running_traps = 0;
            self.repeat_traps = 0;
            self.replaced_traps = 0;
            self.jobs.clear();
            self.job_table.clear();
            self.cur_pids.clear();
            self.interactive = false;
            self.job_ctl = false;
        } else if pid < 0 {
            sys::err(&format!("fork: {}", sys::strerror(sys::errno())));
        } else if job {
            self.job_adopt(pid);
        }
        pid
    }

    // ---------- job control ----------

    fn job_on(&self) -> bool {
        self.job_ctl && self.nojob == 0
    }

    /// Start a new foreground job: the next process becomes the leader of its group.
    fn job_begin(&mut self) {
        if self.job_on() {
            self.cur_pgid = 0;
            self.cur_pids.clear();
            self.cur_id = 0;
            self.cur_bg = false;
            self.cur_cmd.clear();
            self.cur_cmd.push_str(self.cur_line.trim());
        }
    }

    /// The foreground job is over or stopped: the shell takes the terminal again.
    fn job_end(&mut self) {
        if self.tty_given {
            unsafe {
                libc::tcsetpgrp(self.tty_fd, self.shell_pgid);
            }
            self.tty_given = false;
        }
        self.cur_pgid = 0;
        self.cur_pids.clear();
    }

    /// Record a new process of the current job (called in the shell).
    fn job_adopt(&mut self, pid: i32) {
        if self.cur_pgid == 0 {
            self.cur_pgid = pid;
        }
        unsafe {
            libc::setpgid(pid, self.cur_pgid);
        }
        self.cur_pids.push(pid);
        if !self.cur_bg && !self.tty_given {
            unsafe {
                libc::tcsetpgrp(self.tty_fd, self.cur_pgid);
            }
            self.tty_given = true;
        }
    }

    fn restore_tmodes(&self) {
        if let Some(t) = &self.shell_tmodes {
            unsafe {
                libc::tcsetattr(self.tty_fd, libc::TCSANOW, t);
            }
        }
    }

    fn job_message(&self, id: usize, state: &str, cmd: &str) {
        sys::err_raw(&format!("[{id}]  {state:<9} {cmd}"));
    }

    /// A process stopped. Its whole job counts as stopped.
    fn job_stopped(&mut self, pid: i32) {
        if self.cur_pids.contains(&pid) {
            let mut t: libc::termios = unsafe { std::mem::zeroed() };
            let tmodes = if unsafe { libc::tcgetattr(self.tty_fd, &mut t) } == 0 {
                Some(t)
            } else {
                None
            };
            let id = if self.cur_id != 0 {
                self.cur_id
            } else {
                self.job_table.iter().map(|j| j.id).max().unwrap_or(0) + 1
            };
            let job = Job {
                id,
                pgid: self.cur_pgid,
                pids: std::mem::take(&mut self.cur_pids),
                cmd: self.cur_cmd.clone(),
                stopped: true,
                tmodes,
            };
            self.job_end();
            self.restore_tmodes();
            sys::write_all(2, b"\n");
            self.job_message(id, "Stopped", &job.cmd);
            self.job_table.push(job);
            // the rest of the command list does not run
            self.pending_stop = true;
            signal::wake();
        } else if let Some(j) = self.job_table.iter_mut().find(|j| j.pids.contains(&pid)) {
            if !j.stopped {
                j.stopped = true;
                let (id, cmd) = (j.id, j.cmd.clone());
                self.job_message(id, "Stopped", &cmd);
            }
        }
    }

    /// Look at the jobs that are not in the foreground and report the ones that ended or stopped.
    pub fn reap_jobs(&mut self) {
        let mut i = 0;
        while i < self.job_table.len() {
            let pids = self.job_table[i].pids.clone();
            let mut stopped_now = false;
            for pid in pids {
                let mut st = 0;
                let r = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG | libc::WUNTRACED) };
                if r == pid && libc::WIFSTOPPED(st) {
                    stopped_now = true;
                } else if r != 0 {
                    self.job_table[i].pids.retain(|p| *p != pid);
                    self.jobs.retain(|p| *p != pid);
                }
            }
            if self.job_table[i].pids.is_empty() {
                let j = self.job_table.remove(i);
                self.job_message(j.id, "Done", &j.cmd);
                continue;
            }
            if stopped_now && !self.job_table[i].stopped {
                self.job_table[i].stopped = true;
                self.job_message(self.job_table[i].id, "Stopped", &self.job_table[i].cmd);
            }
            i += 1;
        }
    }

    fn find_job(&self, spec: Option<&str>) -> Result<usize, String> {
        match spec {
            None | Some("%%") | Some("%+") | Some("%") => {
                if self.job_table.is_empty() {
                    Err("no current job".into())
                } else {
                    Ok(self.job_table.len() - 1)
                }
            }
            Some(s) => {
                let n: usize = s
                    .strip_prefix('%')
                    .unwrap_or(s)
                    .parse()
                    .map_err(|_| format!("{s}: no such job"))?;
                self.job_table
                    .iter()
                    .position(|j| j.id == n)
                    .ok_or_else(|| format!("{s}: no such job"))
            }
        }
    }

    /// Send a signal to a job named like `%1`. A stopped job is continued too, so that it can act on the signal.
    pub fn signal_job(&mut self, spec: &str, sig: i32) -> Result<(), String> {
        let i = self.find_job(Some(spec))?;
        let j = &mut self.job_table[i];
        unsafe {
            if libc::kill(-j.pgid, sig) != 0 {
                return Err(format!("{spec}: {}", sys::strerror(sys::errno())));
            }
            if j.stopped && sig != libc::SIGSTOP && sig != libc::SIGTSTP {
                libc::kill(-j.pgid, libc::SIGCONT);
                j.stopped = false;
            }
        }
        Ok(())
    }

    pub fn fg(&mut self, spec: Option<&str>) -> i32 {
        if !self.job_ctl {
            sys::err("fg: no job control");
            return 1;
        }
        let i = match self.find_job(spec) {
            Ok(i) => i,
            Err(e) => {
                sys::err(&format!("fg: {e}"));
                return 1;
            }
        };
        let job = self.job_table.remove(i);
        sys::err_raw(&job.cmd);
        self.cur_pgid = job.pgid;
        self.cur_pids = job.pids;
        self.cur_id = job.id;
        self.cur_cmd = job.cmd;
        self.cur_bg = false;
        unsafe {
            if job.stopped {
                if let Some(t) = &job.tmodes {
                    libc::tcsetattr(self.tty_fd, libc::TCSANOW, t);
                }
            }
            libc::tcsetpgrp(self.tty_fd, self.cur_pgid);
            self.tty_given = true;
            libc::kill(-self.cur_pgid, libc::SIGCONT);
        }
        let mut st = 0;
        for pid in self.cur_pids.clone() {
            st = self.wait_pid(pid);
        }
        self.job_end();
        st
    }

    pub fn bg(&mut self, spec: Option<&str>) -> i32 {
        if !self.job_ctl {
            sys::err("bg: no job control");
            return 1;
        }
        match self.find_job(spec) {
            Ok(i) => {
                let j = &mut self.job_table[i];
                j.stopped = false;
                unsafe {
                    libc::kill(-j.pgid, libc::SIGCONT);
                }
                sys::err_raw(&format!("[{}]  {} &", j.id, j.cmd));
                0
            }
            Err(e) => {
                sys::err(&format!("bg: {e}"));
                1
            }
        }
    }

    /// The shell is about to exit: stopped jobs would stay stopped for ever.
    pub fn hangup_jobs(&mut self) {
        for j in &self.job_table {
            if j.stopped {
                unsafe {
                    libc::kill(-j.pgid, libc::SIGHUP);
                    libc::kill(-j.pgid, libc::SIGCONT);
                }
            }
        }
    }

    /// bash and sh, which do not trap a signal that was ignored when they started.
    pub fn cannot_trap(&self, sig: i32) -> bool {
        !self.opts.zsh
            && !self.reset_sigs
            && sig > 0
            && !self.traps.contains_key(&sig)
            && self.trap_ignored & 1 << sig == 0
            && signal::is_ignored(sig)
    }

    /// Whether `$( )` must have a process of its own, for `leave_background`.
    pub(crate) fn leaves_background(&self) -> bool {
        self.opts.zsh && self.in_background
    }

    /// zsh gives `( )` and `$( )` in a job in the background the default actions again.
    pub(crate) fn leave_background(&mut self) {
        if self.opts.zsh && std::mem::take(&mut self.in_background) {
            for sig in [libc::SIGINT, libc::SIGQUIT] {
                if self.trap_ignored & 1 << sig == 0 {
                    signal::reset(sig, true);
                }
            }
        }
    }

    pub fn child_exit(&mut self, st: i32) -> ! {
        let st = self.run_exit_trap().unwrap_or(st);
        sys::exit_process(st & 0xff)
    }

    /// The value is the new exit status, if the action gives one.
    pub fn run_exit_trap(&mut self) -> Option<i32> {
        let cmd = self.traps.remove(&0)?;
        signal::take_hangup();
        signal::set_exit_trap(false);
        let st = self.last_status;
        // zsh runs the action outside `eval`: `set -e` has its effect there, and a
        // message names no line of `eval`
        let outer = zsh::get();
        let noerrexit = self.noerrexit;
        if let Some(mut place) = outer.clone() {
            place.trap = !self.exits_in_eval || self.errexit_fired;
            // inside `eval`, the message names the line where the shell ended
            place.pinned = !place.trap;
            place.func = None;
            zsh::put(Some(place));
            self.noerrexit = 0;
        }
        let r = self.eval_str(&cmd);
        zsh::put(outer);
        self.noerrexit = noerrexit;
        self.last_status = st;
        if let Some(sig) = signal::death() {
            self.finish_telem(128 + sig);
            signal::die(sig);
        }
        match r {
            Err(Flow::Exit(s)) => Some(s),
            Err(Flow::Abort(s)) if self.opts.zsh => Some(s),
            _ => None,
        }
    }

    /// SIGHUP in a shell that stands for zsh: the `EXIT` trap runs, and no other command.
    /// The redirections of the command that the hangup stopped must be undone.
    pub(crate) fn hang_up(&mut self) -> ! {
        signal::take_hangup();
        // the trap is a part of the script like any other
        self.git_reads_only = false;
        if let Some(fds) = self.replaced.first() {
            for (fd, copy) in (0..).zip(fds) {
                match copy {
                    Some(copy) if *copy >= 0 => _ = sys::dup2(*copy, fd),
                    Some(_) => sys::close(fd),
                    None => {}
                }
            }
        }
        if self.opts.zsh {
            // bash and sh keep the status of the last command that ended
            self.last_status = 1;
        }
        // the trap runs inside `eval`, where the shell was
        self.exits_in_eval = true;
        let st = self.run_exit_trap().unwrap_or(1);
        self.finish_telem(st);
        if let Some(sig) = signal::death() {
            signal::die(sig);
        }
        sys::exit_process(st & 0xff)
    }

    /// End the shell if a hangup waits for the `EXIT` trap. See `signal::on_hangup`.
    fn check_hangup(&mut self) {
        if signal::hung_up() {
            self.hang_up();
        }
    }

    pub fn start_telem(&mut self, route: &'static str, reason: &str, form: &str) {
        self.telem_active = true;
        self.telem_route = route;
        self.telem_gate_wait_us = 0;
        crate::ipc::send_telem_start(route, reason, form, false);
    }

    pub fn finish_telem(&mut self, exit_code: i32) {
        if self.telem_active {
            self.telem_active = false;
            crate::ipc::send_telem_end(Some(self.telem_route), self.telem_gate_wait_us, exit_code);
        }
    }

    pub fn wait_pid(&mut self, pid: i32) -> i32 {
        if self
            .job_table
            .iter()
            .any(|j| j.stopped && j.pids.contains(&pid))
        {
            return 128 + libc::SIGTSTP;
        }
        let mut st: libc::c_int = 0;
        let mut nudged = 0;
        loop {
            self.check_hangup();
            let flags = if self.interactive { libc::WUNTRACED } else { 0 };
            let r = unsafe { libc::waitpid(pid, &mut st, flags) };
            if r < 0 {
                if sys::errno() == libc::EINTR {
                    continue;
                }
                return 127;
            }
            if libc::WIFSTOPPED(st) {
                let sig = libc::WSTOPSIG(st);
                if !self.job_ctl {
                    sys::err("job control is not available; the stopped process continues");
                    unsafe {
                        libc::kill(pid, libc::SIGCONT);
                    }
                    continue;
                }
                if (sig == libc::SIGTTIN || sig == libc::SIGTTOU)
                    && self.tty_given
                    && self.cur_pids.contains(&pid)
                    && nudged < 3
                {
                    // It used the terminal before the shell had handed the terminal over.
                    nudged += 1;
                    unsafe {
                        libc::kill(-self.cur_pgid, libc::SIGCONT);
                    }
                    continue;
                }
                self.job_stopped(pid);
                return 128 + sig;
            }
            break;
        }
        self.jobs.retain(|p| *p != pid);
        self.cur_pids.retain(|p| *p != pid);
        self.active_gates.retain(|(p, g)| {
            if *p == pid {
                if let Some(fd) = g.uds_fd() {
                    self.internal_fds.retain(|f| *f != fd);
                }
                false
            } else {
                true
            }
        });
        if !self.job_table.is_empty() {
            for j in self.job_table.iter_mut() {
                j.pids.retain(|p| *p != pid);
            }
            self.job_table.retain(|j| !j.pids.is_empty());
        }
        if libc::WIFEXITED(st) {
            libc::WEXITSTATUS(st)
        } else if libc::WIFSIGNALED(st) {
            let sig = libc::WTERMSIG(st);
            if self.job_ctl {
                // a program that was killed may have left the terminal in its own modes
                self.restore_tmodes();
            }
            if self.interactive && sig == libc::SIGINT {
                // the terminal showed `^C` with no line break
                sys::write_all(2, b"\n");
                signal::note(libc::SIGINT);
            }
            128 + sig
        } else {
            1
        }
    }

    /// `wait` for a job: a signal that has a trap ends it. `Err`: that signal, and the job
    /// is still there.
    pub fn wait_job(&mut self, pid: i32) -> Result<i32, i32> {
        let mut signals: Vec<i32> = self
            .traps
            .iter()
            .filter(|(sig, action)| **sig > 0 && !action.is_empty())
            .map(|(sig, _)| *sig)
            .filter(|sig| ![libc::SIGKILL, libc::SIGSTOP, libc::SIGCHLD].contains(sig))
            .collect();
        // Ctrl-C does not reach a job in the background, so it must end the `wait`
        if self.interactive && !self.traps.contains_key(&libc::SIGINT) {
            signals.push(libc::SIGINT);
        }
        let stopped = self
            .job_table
            .iter()
            .any(|j| j.stopped && j.pids.contains(&pid));
        if !signals.is_empty() && !stopped {
            if let Some(sig) = signal::wait_for_child(pid, self.interactive, &signals) {
                return Err(sig);
            }
        }
        Ok(self.wait_pid(pid))
    }

    /// Run the traps of the signals that arrived.
    pub(crate) fn check_traps(&mut self) -> Result<(), Flow> {
        self.check_hangup();
        let arrived = signal::take_all();
        if std::mem::take(&mut self.pending_stop) {
            return Err(Flow::Abort(128 + libc::SIGTSTP));
        }
        for sig in arrived {
            if self.traps.contains_key(&sig) {
                if self.trap_waits(sig) {
                    continue;
                }
                self.run_trap(sig)?;
            } else if sig == libc::SIGINT && self.interactive {
                return Err(Flow::Abort(130));
            }
        }
        Ok(())
    }

    /// The trap of the signal runs already. It never starts inside itself: a trap that sends
    /// its own signal would fill the stack. bash runs it once more when it is over. zsh does
    /// that only for its own `kill` (`sent_to_itself`). It drops a signal of another process,
    /// but for a new action that the trap has set, which starts at once.
    fn trap_waits(&mut self, sig: i32) -> bool {
        let bit = 1 << sig;
        if self.running_traps & bit == 0 {
            return false;
        }
        if !self.opts.zsh {
            self.repeat_traps |= bit;
        }
        self.repeat_traps & bit != 0 || self.replaced_traps & bit == 0
    }

    /// Run the trap of a signal, and again if the signal came meanwhile.
    fn run_trap(&mut self, sig: i32) -> Result<(), Flow> {
        let bit = 1 << sig;
        // zsh can run a new action inside the old one
        let outer = (self.running_traps & bit, self.replaced_traps & bit);
        let mut runs = 0;
        // `return` in a trap ends the function in which the signal came, after the last run
        let mut end = Ok(());
        while let Some(cmd) = self.traps.get(&sig).cloned() {
            let st = self.last_status;
            self.running_traps |= bit;
            self.replaced_traps &= !bit;
            let r = self.eval_str(&cmd);
            self.running_traps = self.running_traps & !bit | outer.0;
            self.replaced_traps = self.replaced_traps & !bit | outer.1;
            // it can also have come after the last command of the trap
            let late = signal::take(sig) && !self.opts.zsh;
            let repeat = late || self.repeat_traps & bit != 0;
            self.repeat_traps &= !bit;
            match r {
                Ok(_) => self.last_status = st,
                Err(Flow::Exit(st)) => return Err(Flow::Exit(st)),
                Err(flow) => end = Err(flow),
            }
            if !repeat {
                break;
            }
            if !self.traps.contains_key(&sig) {
                // the trap has removed itself: the signal has its usual effect
                unsafe { libc::raise(sig) };
                self.check_hangup();
                break;
            }
            runs += 1;
            if runs == 3 && !self.opts.zsh {
                // as bash: the next command runs first, so that the script comes to its end
                signal::note(sig);
                break;
            }
        }
        end
    }

    /// The `kill` of the shell sent the signal to the shell.
    pub fn sent_to_itself(&mut self, sig: i32) {
        self.repeat_traps |= self.running_traps & 1 << sig;
    }

    /// `trap` gave the signal another action.
    pub fn trap_replaced(&mut self, sig: i32) {
        self.replaced_traps |= self.running_traps & 1 << sig;
    }

    // ---------- redirections ----------

    fn close_internal(&mut self, fd: i32) {
        sys::close(fd);
        self.internal_fds.retain(|f| *f != fd);
    }

    pub fn restore(&mut self, saved: Saved) {
        for (fd, s) in saved.into_iter().rev() {
            if s >= 0 {
                sys::dup2(s, fd);
                self.close_internal(s);
            } else {
                sys::close(fd);
            }
        }
    }

    fn save_fd(&mut self, fd: i32, save: bool, saved: &mut Saved) {
        if save {
            let s = sys::dup_cloexec(fd);
            if s >= 0 {
                self.internal_fds.push(s);
            }
            saved.push((fd, s));
        }
    }

    fn here_fd(&mut self, text: &str) -> i32 {
        if text.len() <= 8192 {
            if let Some((r, w)) = sys::pipe_cloexec() {
                sys::write_all(w, &raw::bytes(text));
                sys::close(w);
                return r;
            }
            return -1;
        }
        self.heredoc_seq += 1;
        let dir = self.get_var("TMPDIR").unwrap_or_else(|| "/tmp".into());
        let path = format!(
            "{}/rush-here-{}-{}",
            dir.trim_end_matches('/'),
            // not `self.pid`: two subshells can be here at the same time
            std::process::id(),
            self.heredoc_seq
        );
        let fd = sys::open(
            &path,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600,
        );
        if fd < 0 {
            return -1;
        }
        let c = sys::cstr(&path);
        unsafe {
            libc::unlink(c.as_ptr());
        }
        sys::write_all(fd, &raw::bytes(text));
        unsafe {
            libc::lseek(fd, 0, libc::SEEK_SET);
        }
        fd
    }

    /// Apply redirections. `Ok(None)` means one failed and the message is already printed.
    pub fn apply_redirs(&mut self, redirs: &[Redirect], save: bool) -> Result<Option<Saved>, Flow> {
        self.apply_all(redirs, save, false)
    }

    /// `apply_redirs` for a program: the guard checks a here-document that a shell runs.
    fn apply_redirs_of(
        &mut self,
        argv: &[String],
        redirs: &[Redirect],
        save: bool,
    ) -> Result<Option<Saved>, Flow> {
        let runs = self.opts.guard && !redirs.is_empty() && crate::guard::runs_input(argv);
        self.apply_all(redirs, save, runs)
    }

    /// `runs`: the command runs what its standard input gives it.
    fn apply_all(
        &mut self,
        redirs: &[Redirect],
        save: bool,
        runs: bool,
    ) -> Result<Option<Saved>, Flow> {
        let mut saved: Saved = Vec::new();
        for r in redirs {
            let ok = match self.apply_one(r, save, &mut saved, runs) {
                Ok(ok) => ok,
                Err(f) => {
                    self.restore(saved);
                    return Err(f);
                }
            };
            if !ok {
                self.restore(saved);
                return Ok(None);
            }
        }
        Ok(Some(saved))
    }

    fn apply_one(
        &mut self,
        r: &Redirect,
        save: bool,
        saved: &mut Saved,
        runs: bool,
    ) -> Result<bool, Flow> {
        let open_to =
            |sh: &mut Shell, path: &str, flags: i32, fds: &[i32], saved: &mut Saved| -> bool {
                let open = || sys::open(path, flags | libc::O_CLOEXEC, 0o666);
                let Ok(src) = signal::interruptible(open) else {
                    sh.restore(std::mem::take(saved));
                    sh.hang_up()
                };
                if src < 0 {
                    zsh::file_err(None, path, sys::errno());
                    return false;
                }
                for fd in fds {
                    sh.save_fd(*fd, save, saved);
                    sys::dup2(src, *fd);
                }
                if !fds.contains(&src) {
                    sys::close(src);
                } else {
                    unsafe {
                        libc::fcntl(src, libc::F_SETFD, 0);
                    }
                }
                true
            };
        match r.op {
            RedirOp::In => {
                let p = self.expand_str(&r.word)?;
                Ok(open_to(
                    self,
                    &p,
                    libc::O_RDONLY,
                    &[r.fd.unwrap_or(0)],
                    saved,
                ))
            }
            RedirOp::Out => {
                let p = self.expand_str(&r.word)?;
                Ok(open_to(
                    self,
                    &p,
                    libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
                    &[r.fd.unwrap_or(1)],
                    saved,
                ))
            }
            RedirOp::Append => {
                let p = self.expand_str(&r.word)?;
                Ok(open_to(
                    self,
                    &p,
                    libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
                    &[r.fd.unwrap_or(1)],
                    saved,
                ))
            }
            RedirOp::ReadWrite => {
                let p = self.expand_str(&r.word)?;
                Ok(open_to(
                    self,
                    &p,
                    libc::O_RDWR | libc::O_CREAT,
                    &[r.fd.unwrap_or(0)],
                    saved,
                ))
            }
            RedirOp::OutErr => {
                let p = self.expand_str(&r.word)?;
                Ok(open_to(
                    self,
                    &p,
                    libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
                    &[1, 2],
                    saved,
                ))
            }
            RedirOp::AppendOutErr => {
                let p = self.expand_str(&r.word)?;
                Ok(open_to(
                    self,
                    &p,
                    libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
                    &[1, 2],
                    saved,
                ))
            }
            RedirOp::DupIn | RedirOp::DupOut => {
                let w = self.expand_str(&r.word)?;
                let fd = r.fd.unwrap_or(if r.op == RedirOp::DupIn { 0 } else { 1 });
                if w == "-" {
                    self.save_fd(fd, save, saved);
                    sys::close(fd);
                    return Ok(true);
                }
                match w.parse::<i32>() {
                    Ok(src) => {
                        if unsafe { libc::fcntl(src, libc::F_GETFD) } < 0
                            || self.internal_fds.contains(&src)
                        {
                            let m = format!("{src}: bad file descriptor");
                            zsh::err(None, &m, &m);
                            return Ok(false);
                        }
                        if src != fd {
                            self.save_fd(fd, save, saved);
                            sys::dup2(src, fd);
                        }
                        Ok(true)
                    }
                    Err(_) if r.op == RedirOp::DupOut && r.fd.is_none() => Ok(open_to(
                        self,
                        &w,
                        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
                        &[1, 2],
                        saved,
                    )),
                    Err(_) => {
                        sys::err(&format!("{w}: ambiguous redirect"));
                        Ok(false)
                    }
                }
            }
            RedirOp::HereDoc | RedirOp::HereStr => {
                let text = if r.op == RedirOp::HereStr {
                    let mut t = self.expand_str(&r.word)?;
                    t.push('\n');
                    t
                } else {
                    let body = r
                        .here
                        .as_ref()
                        .map(|b| b.borrow().clone())
                        .unwrap_or_default();
                    // a message in the body names the line of the command
                    let outer = zsh::get();
                    if let Some(mut place) = outer.clone() {
                        place.pinned = true;
                        zsh::put(Some(place));
                    }
                    let text = self.expand_str(&body);
                    zsh::put(outer);
                    text?
                };
                if runs && r.fd.unwrap_or(0) == 0 {
                    if let Some(reason) = crate::guard::deny_input(&text) {
                        crate::agent::blocked_at_run(&reason);
                    }
                }
                let src = self.here_fd(&text);
                if src < 0 {
                    sys::err("cannot create here-document");
                    return Ok(false);
                }
                let fd = r.fd.unwrap_or(0);
                self.save_fd(fd, save, saved);
                sys::dup2(src, fd);
                sys::close(src);
                Ok(true)
            }
        }
    }

    // ---------- execution ----------

    pub fn eval_str(&mut self, src: &str) -> R {
        match parser::parse(src) {
            Ok(p) => self.run_program(&p),
            Err(e) => {
                sys::err(&e.msg);
                Ok(2)
            }
        }
    }

    pub fn run_program(&mut self, prog: &Program) -> R {
        let mut st = 0;
        for item in &prog.items {
            st = self.run_item(item)?;
            if signal::any_pending() {
                self.check_traps()?;
            }
        }
        Ok(st)
    }

    /// Like `run_program`, but the last command may replace this process.
    pub fn run_program_tail(&mut self, prog: &Program) -> R {
        if self.opts.zsh {
            // the shim of zsh starts here, and the agent mode in `zsh::start`
            signal::start_zsh();
        }
        let n = prog.items.len();
        let mut st = 0;
        for (i, item) in prog.items.iter().enumerate() {
            if i + 1 == n && !item.bg {
                st = self.run_andor_tail(&item.andor)?;
            } else {
                st = self.run_item(item)?;
            }
            if signal::any_pending() {
                self.check_traps()?;
            }
        }
        Ok(st)
    }

    fn run_andor_tail(&mut self, ao: &AndOr) -> R {
        if ao.rest.is_empty()
            && !ao.first.negate
            && ao.first.cmds.len() == 1
            && self.traps.is_empty()
        {
            if let Command::Simple(sc) = &ao.first.cmds[0] {
                let st = match self.run_simple(sc, Mode::Exec)? {
                    Launch::Done(s) => s,
                    Launch::Pid(p) => self.wait_pid(p),
                };
                self.last_status = st;
                return Ok(st);
            }
        }
        self.run_andor(ao)
    }

    fn run_item(&mut self, item: &ListItem) -> R {
        if !item.bg {
            return self.run_andor(&item.andor);
        }
        let was_interactive = self.interactive;
        let job = self.job_on();
        if job {
            self.job_begin();
            self.cur_bg = true;
        }
        let pid = self.fork_job();
        if job {
            self.cur_bg = false;
            if pid > 0 {
                let id = self.job_table.iter().map(|j| j.id).max().unwrap_or(0) + 1;
                let cmd = self.cur_cmd.clone();
                self.job_table.push(Job {
                    id,
                    pgid: pid,
                    pids: vec![pid],
                    cmd,
                    stopped: false,
                    tmodes: None,
                });
                sys::err_raw(&format!("[{id}] {pid}"));
            }
            self.cur_pgid = 0;
            self.cur_pids.clear();
        }
        if pid == 0 {
            self.pipe_gate_depth = 0;
            if let Some(ref mut gg) = self.gate_group {
                if let Some(rest) = gg.strip_prefix("p:") {
                    let first = rest.split_once(',').map_or(rest, |(a, _)| a);
                    *gg = format!("j:{first}");
                }
            }
            // a shell without job control: the keys that end a command do not end its jobs
            if !job && !self.reset_sigs {
                signal::ignore(libc::SIGINT);
                signal::ignore(libc::SIGQUIT);
                self.in_background = true;
            }
            if !was_interactive {
                let fd = sys::open("/dev/null", libc::O_RDONLY, 0);
                if fd >= 0 {
                    sys::dup2(fd, 0);
                    if fd != 0 {
                        sys::close(fd);
                    }
                }
            }
            // `( … ) &` is one subshell, and stays in the background
            let ao = &item.andor;
            let st = match &ao.first.cmds[..] {
                [Command::Compound(Compound::Subshell(p), redirs)]
                    if redirs.is_empty() && ao.rest.is_empty() && ao.first.bangs == 0 =>
                {
                    flow_status(self.run_program_tail(p))
                }
                _ => flow_status(self.run_andor_tail(ao)),
            };
            self.child_exit(st);
        }
        if pid > 0 {
            self.last_bg = pid;
            self.jobs.push(pid);
            if was_interactive && !job {
                sys::err_raw(&format!("[{pid}]"));
            }
        }
        self.last_status = 0;
        Ok(0)
    }

    fn errexit_check(&mut self, st: i32, negated: bool) -> R {
        if st != 0 && self.opts.errexit && self.noerrexit == 0 && !negated {
            // the trap of a signal that came runs before the shell ends
            if signal::any_pending() {
                self.last_status = st;
                self.check_traps()?;
            }
            self.errexit_fired = true;
            Err(Flow::Exit(st))
        } else {
            Ok(st)
        }
    }

    pub fn run_andor(&mut self, ao: &AndOr) -> R {
        let n = ao.rest.len();
        if n == 0 {
            let st = self.run_pipeline(&ao.first)?;
            return self.errexit_check(st, ao.first.negate);
        }
        self.noerrexit += 1;
        let r = self.run_pipeline(&ao.first);
        self.noerrexit -= 1;
        let mut st = r?;
        let mut last_ran = false;
        let mut neg = false;
        for (i, (is_and, p)) in ao.rest.iter().enumerate() {
            if signal::any_pending() {
                self.check_traps()?;
            }
            if (st == 0) == *is_and {
                let is_last = i + 1 == n;
                if !is_last {
                    self.noerrexit += 1;
                }
                let r = self.run_pipeline(p);
                if !is_last {
                    self.noerrexit -= 1;
                }
                st = r?;
                last_ran = is_last;
                neg = p.negate;
            } else {
                last_ran = false;
            }
        }
        if last_ran {
            self.errexit_check(st, neg)
        } else {
            Ok(st)
        }
    }

    fn run_pipeline(&mut self, p: &Pipeline) -> R {
        if p.negate {
            self.noerrexit += 1;
        }
        let job = self.job_on();
        if job {
            self.job_begin();
        }
        let r = if p.cmds.len() == 1 {
            self.run_command(&p.cmds[0])
        } else {
            self.run_pipe(&p.cmds)
        };
        if job {
            self.job_end();
        }
        if p.negate {
            self.noerrexit -= 1;
        }
        let mut st = match r {
            // `! return 4` returns with the status 0 in zsh
            // at the top level of the command the status stays
            Err(Flow::Return(n)) if p.negate && self.opts.zsh && !self.locals.is_empty() => {
                return Err(Flow::Return((n == 0) as i32));
            }
            r => r?,
        };
        if p.negate {
            st = (st == 0) as i32;
        }
        self.last_status = st;
        Ok(st)
    }

    fn launch_stage(&mut self, cmd: &Command, last: bool) -> Result<Launch, Flow> {
        let kind = self.classify(cmd);
        if let Command::Simple(sc) = cmd {
            // A streaming read writes before it returns. Start a pipeline
            // child so its reader can drain data concurrently.
            let may_stream = self.opts.tools
                && static_name(sc)
                    .and_then(crate::google::stream_marker)
                    .is_some_and(|token| {
                        sc.words.iter().skip(1).any(|w| {
                            crate::guard::literal(w)
                                .is_none_or(|v| v == token || pattern::word_has_glob(&v))
                        })
                    });
            if kind == Kind::External && !may_stream {
                return self.run_simple(sc, Mode::NoWait);
            }
            if kind == Kind::Tool && last {
                return self.run_simple(sc, Mode::Wait);
            }
        }
        // Issue 003e: In zsh dialect (LASTPIPE), the last stage of a pipeline runs in the
        // current shell process so state mutations (cd, export, read, assignments, { ... })
        // persist after the pipeline, while `( ... )` still forks as a subshell.
        if last && self.opts.zsh {
            let st = self.run_command(cmd)?;
            return Ok(Launch::Done(st));
        }
        let report = if last && self.opts.zsh {
            sys::pipe_cloexec().map(|(r, w)| {
                let high = sys::dup_cloexec(w);
                sys::close(w);
                unsafe { libc::fcntl(r, libc::F_SETFL, libc::O_NONBLOCK) };
                (r, high)
            })
        } else {
            None
        };
        if let Some((r, _)) = report {
            self.internal_fds.push(r);
        }
        let pid = self.fork_job();
        if pid == 0 {
            let r = match cmd {
                Command::Simple(sc) => match self.run_simple(sc, Mode::Exec) {
                    Ok(Launch::Done(s)) => Ok(s),
                    Ok(Launch::Pid(p)) => Ok(self.wait_pid(p)),
                    Err(f) => Err(f),
                },
                _ => self.run_command(cmd),
            };
            if let (Some((_, w)), Err(Flow::Abort(_) | Flow::Exit(_))) = (report, &r) {
                sys::write_all(w, b"!");
            }
            self.child_exit(flow_status(r));
        }
        if let Some((r, w)) = report {
            sys::close(w);
            self.last_stage = Some(r);
        }
        if pid < 0 {
            return Ok(Launch::Done(1));
        }
        Ok(Launch::Pid(pid))
    }

    fn run_pipe(&mut self, cmds: &[Command]) -> R {
        let first = self.plan_group(cmds, 1);
        if let Some(group) = first {
            if group.len() == cmds.len() {
                return Ok(self.run_group(group, cmds));
            }
            return self.run_pipe_with_gate(cmds, Some(group));
        }
        self.run_pipe_with_gate(cmds, None)
    }

    fn run_pipe_with_gate(&mut self, cmds: &[Command], first: Option<fusion::Group>) -> R {
        let prev_group = self.gate_group.clone();
        let mut pipe_gate = if !self.interactive && self.pipe_gate_depth == 0 {
            self.pipeline_heavy_tool(cmds).and_then(|tool| {
                let ignore_held = self.gate_group.is_some();
                let (grp, join) = self
                    .gate_group
                    .as_deref()
                    .map(crate::ipc::parse_gate_group_env)
                    .unwrap_or((None, None));
                let fresh;
                let req_group = match grp {
                    Some(g) => g,
                    None => {
                        fresh = crate::ipc::new_gate_group_id();
                        &fresh
                    }
                };
                crate::ipc::acquire_gate_with_group(tool, Some(req_group), join, ignore_held)
            })
        } else {
            None
        };
        let legacy_daemon = pipe_gate.as_ref().is_some_and(|g| !g.group_supported);
        if legacy_daemon {
            // An older protocol-2 daemon omits `"group":true` and cannot admit
            // nested stages (such as `rush -c 'cargo ...'`) into a parent slot.
            // Release the slot immediately and fall back to the pre-group
            // per-stage behavior instead of holding a slot across stages.
            drop(pipe_gate.take());
            self.gate_group = None;
        }
        if let Some(ref g) = pipe_gate {
            self.telem_gate_wait_us = self.telem_gate_wait_us.saturating_add(g.wait_us);
            self.pipe_gate_depth += 1;
            if let Some(fd) = g.uds_fd() {
                self.internal_fds.push(fd);
            }
            if let Some(ref active) = g.active_group {
                self.gate_group = Some(format!("j:{active}"));
            }
        } else if !legacy_daemon
            && !self.interactive
            && self.pipe_gate_depth == 0
            && crate::ipc::daemon_available()
        {
            let already_coop = self
                .gate_group
                .as_deref()
                .is_some_and(|s| s.starts_with("p:"));
            if !already_coop {
                let id = crate::ipc::new_gate_group_id();
                let anc = self
                    .gate_group
                    .as_deref()
                    .and_then(|s| crate::ipc::parse_gate_group_env(s).1);
                self.gate_group = Some(match anc {
                    Some(a) => format!("p:{id},{a}"),
                    None => format!("p:{id}"),
                });
            }
        }
        let res = self.run_pipe_groups(cmds, first, None);
        if let Some(fd) = pipe_gate.as_ref().and_then(crate::ipc::GateGuard::uds_fd) {
            self.internal_fds.retain(|f| *f != fd);
        }
        if pipe_gate.is_some() {
            self.pipe_gate_depth -= 1;
        }
        self.gate_group = prev_group;
        drop(pipe_gate);
        res
    }

    fn pipeline_heavy_tool(&self, cmds: &[Command]) -> Option<&'static str> {
        let mut visited = Vec::new();
        for cmd in cmds {
            if let Some(tool) = self.cmd_heavy_tool(cmd, &mut visited) {
                return Some(tool);
            }
        }
        None
    }

    fn prog_heavy_tool(&self, prog: &Program, visited: &mut Vec<String>) -> Option<&'static str> {
        for item in &prog.items {
            if let Some(tool) = self.pipe_heavy_tool(&item.andor.first, visited) {
                return Some(tool);
            }
            for (_, p) in &item.andor.rest {
                if let Some(tool) = self.pipe_heavy_tool(p, visited) {
                    return Some(tool);
                }
            }
        }
        None
    }

    fn pipe_heavy_tool(&self, pipe: &Pipeline, visited: &mut Vec<String>) -> Option<&'static str> {
        for cmd in &pipe.cmds {
            if let Some(tool) = self.cmd_heavy_tool(cmd, visited) {
                return Some(tool);
            }
        }
        None
    }

    fn parts_heavy_tool(&self, parts: &[Part], visited: &mut Vec<String>) -> Option<&'static str> {
        for part in parts {
            match part {
                Part::CmdSub(p) => {
                    if let Some(tool) = self.prog_heavy_tool(p, visited) {
                        return Some(tool);
                    }
                }
                Part::DQ(inner) | Part::Arith(inner) => {
                    if let Some(tool) = self.parts_heavy_tool(inner, visited) {
                        return Some(tool);
                    }
                }
                Part::Param(pe) => {
                    let sub = match &pe.op {
                        ParamOp::Default { word, .. }
                        | ParamOp::Assign { word, .. }
                        | ParamOp::Error { word, .. }
                        | ParamOp::Alt { word, .. }
                        | ParamOp::TrimPrefix { word, .. }
                        | ParamOp::TrimSuffix { word, .. } => self.parts_heavy_tool(word, visited),
                        ParamOp::Replace { pat, rep, .. } => self
                            .parts_heavy_tool(pat, visited)
                            .or_else(|| self.parts_heavy_tool(rep, visited)),
                        ParamOp::Substr { off, len } => {
                            self.parts_heavy_tool(off, visited).or_else(|| {
                                len.as_deref()
                                    .and_then(|l| self.parts_heavy_tool(l, visited))
                            })
                        }
                        ParamOp::Plain | ParamOp::Length | ParamOp::Modify(_) => None,
                    };
                    if sub.is_some() {
                        return sub;
                    }
                }
                Part::Lit(_) | Part::Quoted(_) | Part::Tilde(_) => {}
            }
        }
        None
    }

    fn redirs_heavy_tool(
        &self,
        redirs: &[Redirect],
        visited: &mut Vec<String>,
    ) -> Option<&'static str> {
        for r in redirs {
            if let Some(tool) = self.parts_heavy_tool(&r.word, visited) {
                return Some(tool);
            }
            if let Some(here) = &r.here {
                if let Some(tool) = self.parts_heavy_tool(&here.borrow(), visited) {
                    return Some(tool);
                }
            }
        }
        None
    }

    fn cond_heavy_tool(&self, expr: &CondExpr, visited: &mut Vec<String>) -> Option<&'static str> {
        match expr {
            CondExpr::Word(w) | CondExpr::Unary(_, w) => self.parts_heavy_tool(w, visited),
            CondExpr::Binary(a, _, b) => self
                .parts_heavy_tool(a, visited)
                .or_else(|| self.parts_heavy_tool(b, visited)),
            CondExpr::Not(e) => self.cond_heavy_tool(e, visited),
            CondExpr::And(a, b) | CondExpr::Or(a, b) => self
                .cond_heavy_tool(a, visited)
                .or_else(|| self.cond_heavy_tool(b, visited)),
        }
    }

    fn cmd_heavy_tool(&self, cmd: &Command, visited: &mut Vec<String>) -> Option<&'static str> {
        match cmd {
            Command::Simple(sc) => {
                for (_, w) in &sc.assigns {
                    if let Some(tool) = self.parts_heavy_tool(w, visited) {
                        return Some(tool);
                    }
                }
                for w in &sc.words {
                    if let Some(tool) = self.parts_heavy_tool(w, visited) {
                        return Some(tool);
                    }
                }
                if let Some(tool) = self.redirs_heavy_tool(&sc.redirs, visited) {
                    return Some(tool);
                }
                let mut idx = 0;
                let mut bypassed_funcs = false;
                let name = loop {
                    let word = sc.words.get(idx)?;
                    let cow = literal_cow(word)?;
                    let base = cow.rsplit('/').next().unwrap_or(cow.as_ref());
                    match base {
                        "command" => {
                            bypassed_funcs = true;
                            idx += 1;
                            let mut query_only = false;
                            while let Some(w) = sc.words.get(idx).and_then(literal_cow) {
                                if w == "--" {
                                    idx += 1;
                                    break;
                                }
                                if !w.starts_with('-') || w == "-" {
                                    break;
                                }
                                if w.contains('v') || w.contains('V') {
                                    query_only = true;
                                }
                                idx += 1;
                            }
                            if query_only {
                                return None;
                            }
                        }
                        "exec" => {
                            idx += 1;
                            while let Some(w) = sc.words.get(idx).and_then(literal_cow) {
                                if w == "--" {
                                    idx += 1;
                                    break;
                                }
                                if w == "-a" {
                                    idx += 2;
                                    continue;
                                }
                                if !w.starts_with('-') || w == "-" {
                                    break;
                                }
                                idx += 1;
                            }
                        }
                        "env" => {
                            idx += 1;
                            while let Some(w) = sc.words.get(idx).and_then(literal_cow) {
                                if w == "--" {
                                    idx += 1;
                                    break;
                                }
                                if matches!(w.as_ref(), "-u" | "-C" | "-S") {
                                    idx += 2;
                                    continue;
                                }
                                if w.starts_with('-') && w != "-" {
                                    idx += 1;
                                    continue;
                                }
                                if w.contains('=') {
                                    idx += 1;
                                    continue;
                                }
                                break;
                            }
                        }
                        "nice" => {
                            idx += 1;
                            while let Some(w) = sc.words.get(idx).and_then(literal_cow) {
                                if w == "--" {
                                    idx += 1;
                                    break;
                                }
                                if w == "-n" {
                                    idx += 2;
                                    continue;
                                }
                                if w.starts_with('-') && w != "-" {
                                    idx += 1;
                                    continue;
                                }
                                break;
                            }
                        }
                        "nohup" | "time" | "noglob" | "nocorrect" | "setsid" => {
                            idx += 1;
                            while let Some(w) = sc.words.get(idx).and_then(literal_cow) {
                                if w == "--" {
                                    idx += 1;
                                    break;
                                }
                                if !w.starts_with('-') || w == "-" {
                                    break;
                                }
                                idx += 1;
                            }
                        }
                        "timeout" | "gtimeout" => {
                            idx += 1;
                            while let Some(w) = sc.words.get(idx).and_then(literal_cow) {
                                if w == "--" {
                                    idx += 1;
                                    break;
                                }
                                if matches!(w.as_ref(), "-s" | "-k") {
                                    idx += 2;
                                    continue;
                                }
                                if w.starts_with('-') && w != "-" {
                                    idx += 1;
                                    continue;
                                }
                                break;
                            }
                            // Skip the duration operand
                            idx += 1;
                        }
                        "caffeinate" | "stdbuf" => {
                            idx += 1;
                            while let Some(w) = sc.words.get(idx).and_then(literal_cow) {
                                if w == "--" {
                                    idx += 1;
                                    break;
                                }
                                if matches!(w.as_ref(), "-t" | "-w" | "-i" | "-o" | "-e") {
                                    idx += 2;
                                    continue;
                                }
                                if w.starts_with('-') && w != "-" {
                                    idx += 1;
                                    continue;
                                }
                                break;
                            }
                        }
                        "arch" => {
                            idx += 1;
                            while let Some(w) = sc.words.get(idx).and_then(literal_cow) {
                                if w == "--" {
                                    idx += 1;
                                    break;
                                }
                                if w == "-arch" {
                                    idx += 2;
                                    continue;
                                }
                                if w.starts_with('-') && w != "-" {
                                    idx += 1;
                                    continue;
                                }
                                break;
                            }
                        }
                        _ => break cow,
                    }
                };
                let base = name.rsplit('/').next().unwrap_or(name.as_ref());
                if let Some(tool) = match base {
                    "cargo" => Some("cargo"),
                    "rustc" => Some("rustc"),
                    "tsc" => Some("tsc"),
                    "pytest" => Some("pytest"),
                    "xcodebuild" => Some("xcodebuild"),
                    "swift" => Some("swift"),
                    "go" | "npm" | "pnpm" | "yarn" | "bun" => {
                        let mut sub = None;
                        for w in sc.words.iter().skip(idx + 1).take(4) {
                            let Some(arg) = literal_cow(w) else {
                                break;
                            };
                            if !arg.starts_with('-') {
                                sub = Some(arg);
                                break;
                            }
                        }
                        sub.as_deref().and_then(|s| {
                            crate::ipc::classify_heavy_tool_iter(base, std::iter::once(s))
                        })
                    }
                    _ => None,
                } {
                    return Some(tool);
                }
                if !bypassed_funcs && !self.funcs.is_empty() {
                    if let Some(body) = self.funcs.get(name.as_ref()) {
                        if !visited.iter().any(|v| v == name.as_ref()) {
                            visited.push(name.as_ref().to_string());
                            let found = self.cmd_heavy_tool(body, visited);
                            visited.pop();
                            if found.is_some() {
                                return found;
                            }
                        }
                    }
                }
                if matches!(base, "rush" | "sh" | "bash" | "zsh") {
                    if let Some(rel) = sc
                        .words
                        .iter()
                        .skip(idx + 1)
                        .position(|w| literal_cow(w).is_some_and(|s| s == "-c"))
                    {
                        if let Some(script) = sc.words.get(idx + 1 + rel + 1).and_then(literal_cow)
                        {
                            let parsed = if self.opts.zsh {
                                parser::parse_zsh(&script)
                            } else {
                                parser::parse(&script)
                            };
                            if let Ok(prog) = parsed {
                                return self.prog_heavy_tool(&prog, visited);
                            }
                        }
                    }
                }
                None
            }
            Command::Compound(c, redirs) => {
                if let Some(tool) = self.redirs_heavy_tool(redirs, visited) {
                    return Some(tool);
                }
                match c {
                    Compound::Brace(p) | Compound::Subshell(p) => self.prog_heavy_tool(p, visited),
                    Compound::If { conds, els } => {
                        for (cond, body) in conds {
                            if let Some(tool) = self
                                .prog_heavy_tool(cond, visited)
                                .or_else(|| self.prog_heavy_tool(body, visited))
                            {
                                return Some(tool);
                            }
                        }
                        els.as_ref().and_then(|p| self.prog_heavy_tool(p, visited))
                    }
                    Compound::While { cond, body, .. } => self
                        .prog_heavy_tool(cond, visited)
                        .or_else(|| self.prog_heavy_tool(body, visited)),
                    Compound::For { words, body, .. } => {
                        if let Some(ws) = words {
                            for w in ws {
                                if let Some(tool) = self.parts_heavy_tool(w, visited) {
                                    return Some(tool);
                                }
                            }
                        }
                        self.prog_heavy_tool(body, visited)
                    }
                    Compound::Case { word, arms, .. } => {
                        if let Some(tool) = self.parts_heavy_tool(word, visited) {
                            return Some(tool);
                        }
                        for (pats, body) in arms {
                            for p in pats {
                                if let Some(tool) = self.parts_heavy_tool(p, visited) {
                                    return Some(tool);
                                }
                            }
                            if let Some(tool) = self.prog_heavy_tool(body, visited) {
                                return Some(tool);
                            }
                        }
                        None
                    }
                    Compound::Cond { expr, .. } => self.cond_heavy_tool(expr, visited),
                }
            }
            Command::FuncDef(_, _, _) => None,
        }
    }

    fn run_pipe_groups(
        &mut self,
        cmds: &[Command],
        mut group: Option<fusion::Group>,
        external_first: Option<&[String]>,
    ) -> R {
        let n = cmds.len();
        let saved0 = sys::dup_cloexec(0);
        let saved1 = sys::dup_cloexec(1);
        if saved0 >= 0 {
            self.internal_fds.push(saved0);
        }
        if saved1 >= 0 {
            self.internal_fds.push(saved1);
        }
        let mut pids: Vec<(usize, i32, bool)> = Vec::with_capacity(n);
        let mut statuses: Vec<i32> = vec![0; n];
        let mut prev_read = -1;
        let mut flow: Option<Flow> = None;
        let mut start = 0;
        while start < n {
            if start != 0 {
                group = self.plan_group(&cmds[start..], saved1);
            }
            // Keep indices in the original pipeline for pipefail and zsh
            // LASTPIPE, including a trailing assignment after a group.
            let i = start + group.as_ref().map_or(1, fusion::Group::len) - 1;
            let last = i + 1 == n;
            let mut next_read = -1;
            if prev_read >= 0 {
                sys::dup2(prev_read, 0);
                self.close_internal(prev_read);
                prev_read = -1;
            }
            if !last {
                match sys::pipe_cloexec() {
                    Some((r, w)) => {
                        sys::dup2(w, 1);
                        sys::close(w);
                        next_read = r;
                        self.internal_fds.push(r);
                    }
                    None => {
                        sys::err(&format!("pipe: {}", sys::strerror(sys::errno())));
                        flow = Some(Flow::Abort(1));
                        break;
                    }
                }
            } else if saved1 >= 0 {
                sys::dup2(saved1, 1);
            } else {
                sys::close(1);
            }
            // A verified find function already has a native executable.
            // Launch it directly, keeping its status conversion in the
            // ordinary pipeline wait loop instead of forking a waiter.
            let direct_find = match &cmds[start] {
                Command::Simple(sc)
                    if !last
                        && self.opts.find_fn.is_some()
                        && static_name(sc) == Some("find")
                        && sc.assigns.is_empty()
                        && sc.redirs.is_empty()
                        && !self.funcs.contains_key("find") =>
                {
                    Some(sc)
                }
                _ => None,
            };
            // the last stage runs with these descriptors, also in zsh
            let depth = self.replaced.len();
            if !last {
                self.replaced.push([Some(saved0), Some(saved1)]);
            }
            let launch = if let Some(g) = group.take() {
                Ok(self.launch_group(g, &cmds[start..=i], last))
            } else if let Some(argv) = external_first.filter(|_| start == 0) {
                Ok(self.spawn_external(argv, &[], Mode::NoWait))
            } else if let Some(sc) = direct_find {
                self.run_simple(sc, Mode::NoWait)
            } else {
                self.launch_stage(&cmds[start], last)
            };
            self.replaced.truncate(depth);
            match launch {
                Ok(Launch::Pid(p)) => pids.push((i, p, direct_find.is_some())),
                Ok(Launch::Done(s)) => statuses[i] = s,
                Err(Flow::Abort(s)) if !last => {
                    statuses[i] = s;
                }
                Err(f) => {
                    flow = Some(f);
                    prev_read = next_read;
                    break;
                }
            }
            prev_read = next_read;
            start = i + 1;
        }
        if prev_read >= 0 {
            self.close_internal(prev_read);
        }
        if saved0 >= 0 {
            sys::dup2(saved0, 0);
            self.close_internal(saved0);
        } else {
            sys::close(0);
        }
        if saved1 >= 0 {
            sys::dup2(saved1, 1);
            self.close_internal(saved1);
        } else {
            sys::close(1);
        }
        for (i, pid, find) in pids {
            let st = self.wait_pid(pid);
            statuses[i] = if find {
                crate::agent_find::status(st)
            } else {
                st
            };
        }
        let mut stopped = false;
        if let Some(r) = self.last_stage.take() {
            stopped = sys::read_fd(r, &mut [0u8; 1]) == 1;
            self.close_internal(r);
        }
        if let Some(f) = flow {
            return Err(f);
        }
        if stopped {
            return Err(Flow::Exit(statuses[n - 1]));
        }
        // In zsh (LASTPIPE), a pipeline ending in a pure assignment with no command
        // substitution (`cmd | x=val`) preserves the status of the preceding stage.
        if self.opts.zsh
            && n >= 2
            && matches!(cmds.last(), Some(Command::Simple(sc)) if sc.words.is_empty())
            && statuses[n - 1] == 0
            && !self.cmdsub_ran
        {
            statuses[n - 1] = statuses[n - 2];
        }
        let mut st = statuses[n - 1];
        if self.opts.pipefail {
            if let Some(s) = statuses.iter().rev().find(|s| **s != 0) {
                st = *s;
            }
        }
        Ok(st)
    }

    pub fn run_command(&mut self, cmd: &Command) -> R {
        match cmd {
            Command::Simple(sc) => match self.run_simple(sc, Mode::Wait)? {
                Launch::Done(s) => Ok(s),
                Launch::Pid(p) => Ok(self.wait_pid(p)),
            },
            Command::Compound(c, redirs) => {
                if redirs.is_empty() {
                    return self.run_compound(c);
                }
                if let Some(r) = redirs.first() {
                    zsh::at_line(r.line);
                }
                let saved = match self.apply_redirs(redirs, true)? {
                    Some(s) => s,
                    None => return Ok(1),
                };
                let r = self.run_compound(c);
                self.restore(saved);
                r
            }
            Command::FuncDef(name, body, line) => {
                self.funcs.insert(name.clone(), body.clone());
                self.func_lines.insert(name.clone(), *line);
                Ok(0)
            }
        }
    }

    fn run_loop_body(&mut self, body: &Program, st: &mut i32) -> Result<bool, Flow> {
        match self.run_program(body) {
            Ok(s) => {
                *st = s;
                Ok(true)
            }
            Err(Flow::Break(n)) => {
                if n > 1 {
                    return Err(Flow::Break(n - 1));
                }
                Ok(false)
            }
            Err(Flow::Continue(n)) => {
                if n > 1 {
                    return Err(Flow::Continue(n - 1));
                }
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }

    fn run_compound(&mut self, c: &Compound) -> R {
        match c {
            Compound::Brace(p) => self.run_program(p),
            Compound::Subshell(p) => {
                let pid = self.fork_job();
                if pid == 0 {
                    self.leave_background();
                    let st = flow_status(self.run_program_tail(p));
                    self.child_exit(st);
                }
                if pid < 0 {
                    return Ok(1);
                }
                Ok(self.wait_pid(pid))
            }
            Compound::If { conds, els } => {
                for (cond, body) in conds {
                    self.noerrexit += 1;
                    let r = self.run_program(cond);
                    self.noerrexit -= 1;
                    if r? == 0 {
                        return self.run_program(body);
                    }
                }
                match els {
                    Some(e) => self.run_program(e),
                    None => Ok(0),
                }
            }
            Compound::While { until, cond, body } => {
                let mut st = 0;
                loop {
                    self.noerrexit += 1;
                    let r = self.run_program(cond);
                    self.noerrexit -= 1;
                    if (r? == 0) == *until {
                        break;
                    }
                    if !self.run_loop_body(body, &mut st)? {
                        break;
                    }
                }
                Ok(st)
            }
            Compound::For {
                var,
                line,
                words,
                body,
            } => {
                zsh::at_line(*line);
                let list = match words {
                    Some(ws) => {
                        let mut out = Vec::new();
                        for w in ws {
                            self.expand_word(w, &mut out)?;
                        }
                        out
                    }
                    None => self.positional.clone(),
                };
                let mut st = 0;
                for v in list {
                    self.set_var(var, v)?;
                    if !self.run_loop_body(body, &mut st)? {
                        break;
                    }
                }
                Ok(st)
            }
            Compound::Case { line, word, arms } => {
                zsh::at_line(*line);
                let w = self.expand_str(word)?;
                for (pats, body) in arms {
                    for p in pats {
                        let pat = self.expand_pattern(p)?;
                        if pattern::fnmatch(&pat, &w) {
                            return self.run_program(body);
                        }
                    }
                }
                Ok(0)
            }
            Compound::Cond { line, expr } => {
                zsh::at_line(*line);
                let ok = self.eval_cond(expr)?;
                Ok(if ok { 0 } else { 1 })
            }
        }
    }

    fn eval_cond(&mut self, expr: &CondExpr) -> Result<bool, Flow> {
        match expr {
            CondExpr::Word(w) => Ok(!self.expand_str(w)?.is_empty()),
            CondExpr::Unary(op, w) => {
                let v = self.expand_str(w)?;
                Ok(builtins::unary(op, &v))
            }
            CondExpr::Binary(l, op, r) => match op.as_str() {
                "==" | "=" => {
                    let lhs = self.expand_str(l)?;
                    let pat = self.expand_pattern(r)?;
                    Ok(pattern::fnmatch(&pat, &lhs))
                }
                "!=" => {
                    let lhs = self.expand_str(l)?;
                    let pat = self.expand_pattern(r)?;
                    Ok(!pattern::fnmatch(&pat, &lhs))
                }
                "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                    let ls = self.expand_str(l)?;
                    let rs = self.expand_str(r)?;
                    let ev = |sh: &mut Shell, s: &str| -> Result<i64, Flow> {
                        crate::arith::eval(s, sh).map_err(|m| {
                            zsh::err(None, &m, &m);
                            Flow::Abort(1)
                        })
                    };
                    let a = ev(self, &ls)?;
                    let b = ev(self, &rs)?;
                    Ok(match op.as_str() {
                        "-eq" => a == b,
                        "-ne" => a != b,
                        "-lt" => a < b,
                        "-le" => a <= b,
                        "-gt" => a > b,
                        "-ge" => a >= b,
                        _ => unreachable!(),
                    })
                }
                _ => {
                    let lhs = self.expand_str(l)?;
                    let rhs = self.expand_str(r)?;
                    match builtins::binary(&lhs, op, &rhs) {
                        Ok(b) => Ok(b),
                        Err(m) => {
                            zsh::err(None, &m, &m);
                            Err(Flow::Abort(1))
                        }
                    }
                }
            },
            CondExpr::Not(e) => Ok(!self.eval_cond(e)?),
            CondExpr::And(a, b) => {
                if self.eval_cond(a)? {
                    self.eval_cond(b)
                } else {
                    Ok(false)
                }
            }
            CondExpr::Or(a, b) => {
                if self.eval_cond(a)? {
                    Ok(true)
                } else {
                    self.eval_cond(b)
                }
            }
        }
    }

    pub fn call_function(&mut self, name: &str, body: &Rc<Command>, args: &[String]) -> R {
        let outer = zsh::get();
        // FUNCNEST of zsh
        if outer.is_some() && self.locals.len() >= 700 {
            let m = "maximum nested function level reached; increase FUNCNEST?";
            zsh::say(None, m);
            return Err(Flow::Abort(1));
        }
        if let Some(mut place) = outer.clone() {
            let line = self.func_lines.get(name).copied().unwrap_or(0);
            place.func = Some((name.to_string(), line));
            zsh::put(Some(place));
        }
        let saved_pos = std::mem::replace(&mut self.positional, args.to_vec());
        self.locals.push(Vec::new());
        let r = match self.run_command(body) {
            Err(Flow::Return(n)) => Ok(n),
            o => o,
        };
        if let Some(scope) = self.locals.pop() {
            for (name, old) in scope.into_iter().rev() {
                if name == "PATH" {
                    self.path_cache.clear();
                }
                match old {
                    Some(v) => {
                        self.vars.insert(name, v);
                    }
                    None => {
                        self.vars.remove(&name);
                    }
                }
            }
            self.env_changed();
        }
        self.positional = saved_pos;
        zsh::put(outer);
        r
    }

    fn push_temp(
        &mut self,
        assigns: &[(String, Word)],
    ) -> Result<Vec<(String, Option<Var>)>, Flow> {
        let mut saved = Vec::with_capacity(assigns.len());
        for (n, w) in assigns {
            let v = match self.expand_str(w) {
                Ok(v) => v,
                Err(f) => {
                    self.pop_temp(saved);
                    return Err(f);
                }
            };
            let old = self.vars.get(n).cloned();
            if n == "PATH" {
                self.path_cache.clear();
            }
            self.vars.insert(
                n.clone(),
                Var {
                    val: v,
                    exported: true,
                    readonly: false,
                },
            );
            saved.push((n.clone(), old));
        }
        if !saved.is_empty() {
            self.env_changed();
        }
        Ok(saved)
    }

    fn pop_temp(&mut self, saved: Vec<(String, Option<Var>)>) {
        if saved.is_empty() {
            return;
        }
        for (n, old) in saved.into_iter().rev() {
            if n == "PATH" {
                self.path_cache.clear();
            }
            match old {
                Some(v) => {
                    self.vars.insert(n, v);
                }
                None => {
                    self.vars.remove(&n);
                }
            }
        }
        self.env_changed();
    }

    fn splice_alias(&mut self, sc: &SimpleCmd, argv: &mut Vec<String>) -> Result<bool, Flow> {
        let first = match sc.words[0].as_slice() {
            [Part::Lit(s)] => s,
            _ => return Ok(true),
        };
        let val = match self.aliases.get(first) {
            Some(v) => v.clone(),
            None => return Ok(true),
        };
        let prog = parser::parse(&val).ok();
        let simple = prog.as_ref().and_then(|p| match p.items.as_slice() {
            [ListItem {
                andor:
                    AndOr {
                        first:
                            Pipeline {
                                negate: false,
                                cmds,
                                ..
                            },
                        rest,
                    },
                bg: false,
            }] if rest.is_empty() && cmds.len() == 1 => match &cmds[0] {
                Command::Simple(s)
                    if s.assigns.is_empty() && s.redirs.is_empty() && !s.words.is_empty() =>
                {
                    Some(s)
                }
                _ => None,
            },
            _ => None,
        });
        match simple {
            Some(s) => {
                let mut head = Vec::new();
                for w in &s.words {
                    self.expand_word(w, &mut head)?;
                }
                argv.splice(0..1, head);
                Ok(true)
            }
            None => {
                sys::err(&format!(
                    "{first}: this alias is not a simple command; use a function"
                ));
                Ok(false)
            }
        }
    }

    pub fn run_simple(&mut self, sc: &SimpleCmd, mode: Mode) -> Result<Launch, Flow> {
        self.cmdsub_ran = false;
        zsh::at_line(sc.line);
        // every word is expanded before the first pattern is matched, as in zsh
        let mut fields = Vec::with_capacity(sc.words.len());
        // for these, `name=value` is an assignment: no pattern, and no more than one word
        let declares = match sc.words.first().map(|w| &w[..]) {
            Some([Part::Lit(s), ..]) if self.opts.zsh => {
                matches!(s.as_str(), "export" | "local" | "typeset")
            }
            Some([Part::Lit(s)]) => matches!(s.as_str(), "export" | "readonly" | "local"),
            _ => false,
        };
        for w in &sc.words {
            let assignment = matches!(w.first(), Some(Part::Lit(s))
                if s.split_once('=').is_some_and(|(n, _)| parser::is_name(n)));
            if declares && assignment {
                fields.push((self.expand_str(w)?, None));
            } else {
                self.fields(w, &mut fields)?;
            }
        }
        let command = fields.first().map(|f| f.0.clone()).unwrap_or_default();
        let mut argv = match self.glob_fields(fields) {
            Ok(argv) => argv,
            Err(word) => {
                self.no_match(&word);
                // a builtin or a function of zsh stops the command list; another
                // command fails alone, and its redirections are not applied
                return if self.glob_stops(&command) {
                    Err(Flow::Abort(1))
                } else {
                    Ok(Launch::Done(1))
                };
            }
        };
        if self.interactive
            && !argv.is_empty()
            && !self.aliases.is_empty()
            && !self.splice_alias(sc, &mut argv)?
        {
            return Ok(Launch::Done(1));
        }
        if argv.is_empty() {
            for (n, w) in &sc.assigns {
                // an error in an assignment gives the status 1 in zsh
                let v = match self.expand_str(w) {
                    Err(Flow::Abort(_)) if self.opts.zsh => return Err(Flow::Abort(1)),
                    v => v?,
                };
                self.set_var(n, v)?;
            }
            let mut st = if self.cmdsub_ran { self.last_status } else { 0 };
            if !sc.redirs.is_empty() {
                match self.apply_redirs(&sc.redirs, true)? {
                    Some(s) => self.restore(s),
                    None => st = 1,
                }
            }
            return Ok(Launch::Done(st));
        }
        if self.opts.xtrace {
            sys::err_raw(&format!("+ {}", argv.join(" ")));
        }
        // Issue 003b: Always enforce guard on the expanded argv before executing any
        // builtin, wrapper, in-process tool, or external program.
        if self.opts.guard {
            match crate::guard::check_argv(&argv) {
                crate::guard::ArgvAction::Deny(reason) => {
                    crate::agent::blocked_at_run(&reason);
                }
                crate::guard::ArgvAction::Trash => {
                    let save = mode != Mode::Exec;
                    let saved = match self.apply_redirs(&sc.redirs, save)? {
                        Some(s) => s,
                        None => return Ok(Launch::Done(1)),
                    };
                    let mut io = crate::sys::Io::fd();
                    let st = crate::fs_tools::trash_rm(&argv, &mut io);
                    io.flush();
                    self.restore(saved);
                    return Ok(Launch::Done(st));
                }
                crate::guard::ArgvAction::Allow => {}
            }
        }
        let save = mode != Mode::Exec;
        if argv[0] == "exec" {
            if self.apply_redirs_of(&argv, &sc.redirs, false)?.is_none() {
                return Ok(Launch::Done(1));
            }
            if argv.len() == 1 {
                return Ok(Launch::Done(0));
            }
            let mut temp = Vec::new();
            for (n, w) in &sc.assigns {
                temp.push((n.clone(), self.expand_str(w)?));
            }
            return match self.spawn_external(&argv[1..], &temp, Mode::Exec) {
                Launch::Done(s) => Err(Flow::Exit(s)),
                l => Ok(l),
            };
        }
        // `$(command git …)` comes here without `command`, and so without a function
        let function = (!self.git_reads_only).then(|| self.funcs.get(argv[0].as_str()));
        if let Some(body) = function.flatten().cloned() {
            let temp = self.push_temp(&sc.assigns)?;
            let saved = match self.apply_redirs(&sc.redirs, save) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    self.pop_temp(temp);
                    return Ok(Launch::Done(1));
                }
                Err(f) => {
                    self.pop_temp(temp);
                    return Err(f);
                }
            };
            let r = self.call_function(&argv[0], &body, &argv[1..]);
            self.restore(saved);
            self.pop_temp(temp);
            return r.map(Launch::Done);
        }
        self.run_simple_non_func(sc, argv, mode, save)
    }

    #[inline(never)]
    fn run_simple_non_func(
        &mut self,
        sc: &SimpleCmd,
        mut argv: Vec<String>,
        mode: Mode,
        save: bool,
    ) -> Result<Launch, Flow> {
        if self.opts.zsh && matches!(argv[0].as_str(), "which" | "setopt") {
            let temp = self.push_temp(&sc.assigns)?;
            let saved = match self.apply_redirs(&sc.redirs, save) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    self.pop_temp(temp);
                    return Ok(Launch::Done(1));
                }
                Err(f) => {
                    self.pop_temp(temp);
                    return Err(f);
                }
            };
            let mut io = Io::fd();
            let r = if argv[0] == "which" {
                builtins::zsh_which(self, &argv[1..], &mut io)
            } else {
                builtins::setopt_zsh(self, &argv[1..])
            };
            io.flush();
            self.restore(saved);
            self.pop_temp(temp);
            return r.map(Launch::Done);
        }
        if builtins::is_builtin(&argv[0]) {
            let special = builtins::is_special(&argv[0]);
            let temp = if special {
                for (n, w) in &sc.assigns {
                    let v = self.expand_str(w)?;
                    self.set_var(n, v)?;
                }
                Vec::new()
            } else {
                self.push_temp(&sc.assigns)?
            };
            let saved = match self.apply_redirs_of(&argv, &sc.redirs, save) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    self.pop_temp(temp);
                    return Ok(Launch::Done(1));
                }
                Err(f) => {
                    self.pop_temp(temp);
                    return Err(f);
                }
            };
            let mut io = Io::fd();
            let r = signal::interruptible(|| builtins::run(self, &argv[0], &argv[1..], &mut io));
            io.flush();
            self.restore(saved);
            self.pop_temp(temp);
            let Ok(r) = r else { self.hang_up() };
            // bash and sh do not end the shell for a `return` outside a function
            let returns = argv[0] == "return"
                || matches!(argv[0].as_str(), "command" | "builtin")
                    && argv.get(1).is_some_and(|a| a == "return");
            let r = match r {
                Err(Flow::Return(_))
                    if returns
                        && !self.opts.zsh
                        && self.locals.is_empty()
                        && self.sourcing == 0 =>
                {
                    sys::err("return: can only `return' from a function or sourced script");
                    Ok(1)
                }
                r => r,
            };
            return r.map(Launch::Done);
        }
        let mut temp = Vec::with_capacity(sc.assigns.len());
        for (n, w) in &sc.assigns {
            temp.push((n.clone(), self.expand_str(w)?));
        }
        let saved = match self.apply_redirs_of(&argv, &sc.redirs, save) {
            Ok(Some(s)) => s,
            Ok(None) => return Ok(Launch::Done(1)),
            // an error in a word of a redirection stops only an external command in zsh
            Err(Flow::Abort(_)) if self.opts.zsh && !self.glob_stops(&argv[0]) => {
                return Ok(Launch::Done(1));
            }
            Err(f) => return Err(f),
        };
        if argv[0] == "find" {
            if let Some(wrapper) = self.opts.find_fn.clone() {
                // Even an exec-mode child must map the wrapper status.
                // A directly launched pipeline stage is reaped by run_pipe_groups.
                let launch = if let Some(path) = wrapper.executable() {
                    if wrapper.rejects_prune_delete(&argv[1..], self.get_var("IFS").as_deref()) {
                        sys::err_raw(crate::agent_find::PRUNE_DELETE_MSG);
                        self.restore(saved);
                        return Ok(Launch::Done(2));
                    }
                    let bfs = wrapper.bfs_argv(&argv[1..]);
                    self.spawn_as(&bfs, &temp, Mode::Wait, Some(path))
                } else {
                    self.spawn_external(&argv, &temp, Mode::Wait)
                };
                self.restore(saved);
                let status = match launch {
                    Launch::Done(s) => s,
                    Launch::Pid(_) if mode == Mode::NoWait => return Ok(launch),
                    Launch::Pid(p) => self.wait_pid(p),
                };
                return Ok(Launch::Done(crate::agent_find::status(status)));
            }
        }
        // a native tool does not know a byte that is not UTF-8 (see `raw`)
        let utf8 = !argv.iter().any(|a| raw::has(a));
        let client = utf8 && self.client_env_utf8(&argv[0], &temp);
        let mut tool = temp.is_empty();
        // standard input of the shell, if this command has another one
        let mut keep0 = -1;
        if tool && argv[0] == "grep" {
            if let Some(crate::agent::GrepFn {
                zsh,
                snapshot,
                alias,
                opt_guard,
            }) = self.opts.grep_fn.clone()
            {
                use crate::agent::GrepRun;
                // a file that rush cannot read as ugrep does: the function
                // searches it alone, and its output is read here
                let mut child = |call: &[String]| {
                    let call = crate::agent::grep_zsh_argv(&zsh, &snapshot, call);
                    self.capture(&call, &temp)
                };
                let step = crate::agent::grep_run(&argv[1..], alias, opt_guard, &mut child);
                let input = match step {
                    GrepRun::No | GrepRun::Rush(None) => -1,
                    GrepRun::Rush(Some(fd)) => fd,
                    GrepRun::Ran(status) => {
                        self.restore(saved);
                        return Ok(Launch::Done(status));
                    }
                    GrepRun::Zsh(feed) => {
                        argv = crate::agent::grep_zsh_argv(&zsh, &snapshot, &argv[1..]);
                        tool = false;
                        match feed {
                            Some((data, end)) => match self.feed(data, end) {
                                Some(fd) => fd,
                                None => {
                                    // a part of the input is gone: no search of the rest
                                    sys::err("grep: cannot give the input to zsh");
                                    self.restore(saved);
                                    return Ok(Launch::Done(2));
                                }
                            },
                            None => -1,
                        }
                    }
                };
                if input >= 0 {
                    keep0 = sys::dup_cloexec(0);
                    if keep0 >= 0 {
                        self.internal_fds.push(keep0);
                    }
                    sys::dup2(input, 0);
                    sys::close(input);
                }
            }
        }
        if tool && self.tool_usable(&argv[0]) {
            if self.opts.guard {
                if let Some(reason) = crate::guard::deny_argv(&argv) {
                    crate::agent::blocked_at_run(&reason);
                }
            }
            let mut io = Io::fd();
            let guard = self.opts.guard;
            let done = signal::interruptible(|| {
                tools::run_with_guard(&argv[0], &argv[1..], &mut io, guard)
            });
            let Ok(done) = done else {
                self.restore_stdin(keep0);
                self.restore(saved);
                self.hang_up()
            };
            if let Some(st) = done {
                io.flush();
                self.restore_stdin(keep0);
                self.restore(saved);
                return Ok(Launch::Done(st));
            }
        }
        if utf8 && !self.interactive && self.opts.tools && argv[0].rsplit('/').next() == Some("git")
        {
            if self.opts.guard {
                if let Some(reason) = crate::guard::deny_argv(&argv) {
                    crate::agent::blocked_at_run(&reason);
                }
            }
            if let Some(git_path) = self.git_program(&argv[0], &temp) {
                let cwd = cwd_text();
                let exported: Vec<(String, String)> = self
                    .vars
                    .iter()
                    .filter(|(_, v)| v.exported)
                    .map(|(k, v)| (k.clone(), v.val.clone()))
                    .collect();
                let utf8 =
                    !raw::has(&cwd) && !exported.iter().chain(&temp).any(|(_, v)| raw::has(v));
                if !utf8 {
                    // native git is not asked, so the reason of the command before is still set
                    crate::git::fallback::stage("bytes");
                }
                // Strict mode starts no `git`, so a write runs here as it does alone.
                let strict = std::env::var_os("RUSH_TOOL_STRICT").is_some();
                let gate = (self.git_reads_only && !strict)
                    .then(|| crate::git::substitution_gate(&argv))
                    .flatten();
                if let Some(reason) = gate {
                    crate::git::fallback::stage(reason);
                }
                if let Some(res) = (utf8 && gate.is_none())
                    .then(|| {
                        crate::git::try_run_git_with_program(
                            &argv,
                            &cwd,
                            &exported,
                            &temp,
                            Some(std::path::Path::new(&git_path)),
                        )
                    })
                    .flatten()
                {
                    self.telem_route = "rush_inproc";
                    return self.finish_buffered_launch(
                        &res.stdout,
                        &res.stderr,
                        res.status,
                        mode,
                        keep0,
                        saved,
                    );
                }
                if strict && !rush_external_enabled(&self.vars, &temp) {
                    sys::err_raw("rush: git: not an in-process form");
                    self.restore_stdin(keep0);
                    self.restore(saved);
                    return Ok(Launch::Done(125));
                }
                crate::git::fallback::report(&argv);
            }
        }
        if client
            && !self.interactive
            && self.opts.tools
            && argv[0].rsplit('/').next() == Some("gh")
        {
            if self.opts.guard {
                if let Some(reason) = crate::guard::deny_argv(&argv) {
                    crate::agent::blocked_at_run(&reason);
                }
            }
            if let Some(res) = self.forge_program(&argv[0], &temp).and_then(|program| {
                let cwd = cwd_text();
                (!raw::has(&cwd))
                    .then(|| {
                        crate::gh::try_run_gh_via_daemon(
                            &argv,
                            &cwd,
                            &self.vars,
                            &temp,
                            program.as_deref(),
                        )
                    })
                    .flatten()
            }) {
                self.telem_route = "rush_daemon";
                return self.finish_buffered_launch(
                    &res.stdout,
                    &res.stderr,
                    res.status,
                    mode,
                    keep0,
                    saved,
                );
            }
        }
        // Also with the tools off (`RUSH_EXTERNAL`): a missing program is explained.
        #[cfg(target_os = "macos")]
        if client && argv[0] == "lighthouse" {
            if let Some(res) = self.lighthouse_command(&argv, &temp) {
                return self.finish_buffered_launch(
                    res.stdout.as_bytes(),
                    res.stderr.as_bytes(),
                    res.status,
                    mode,
                    keep0,
                    saved,
                );
            }
        }
        if client && mode == Mode::NoWait && self.opts.tools && crate::google::streams(&argv) {
            let pid = self.fork_job();
            if pid == 0 {
                let status = match self.google_command(&argv, &temp) {
                    Some(res) => {
                        sys::write_all(1, &res.stdout);
                        sys::write_all(2, &res.stderr);
                        res.status
                    }
                    None => match self.spawn_external(&argv, &temp, Mode::Exec) {
                        Launch::Done(status) => status,
                        Launch::Pid(pid) => self.wait_pid(pid),
                    },
                };
                self.child_exit(status);
            }
            self.restore_stdin(keep0);
            self.restore(saved);
            return Ok(if pid < 0 {
                Launch::Done(1)
            } else {
                Launch::Pid(pid)
            });
        }
        if let Some(res) = self.google_command(&argv, &temp) {
            return self.finish_buffered_launch(
                &res.stdout,
                &res.stderr,
                res.status,
                mode,
                keep0,
                saved,
            );
        }
        if client
            && !self.interactive
            && self.opts.tools
            && argv[0].rsplit('/').next() == Some("glab")
        {
            if self.opts.guard {
                if let Some(reason) = crate::guard::deny_argv(&argv) {
                    crate::agent::blocked_at_run(&reason);
                }
            }
            if let Some(res) = self.forge_program(&argv[0], &temp).and_then(|program| {
                let cwd = cwd_text();
                (!raw::has(&cwd))
                    .then(|| {
                        crate::glab::try_run_glab_via_daemon(
                            &argv,
                            &cwd,
                            &self.vars,
                            &temp,
                            program.as_deref(),
                        )
                    })
                    .flatten()
            }) {
                self.telem_route = "rush_daemon";
                return self.finish_buffered_launch(
                    &res.stdout,
                    &res.stderr,
                    res.status,
                    mode,
                    keep0,
                    saved,
                );
            }
        }
        let l = if !client && self.only_native(&argv[0], &temp) {
            sys::err(&format!(
                "{}: an argument or a variable is not valid UTF-8, and the original program is not installed",
                argv[0]
            ));
            Launch::Done(2)
        } else {
            self.spawn_external(&argv, &temp, mode)
        };
        self.restore_stdin(keep0);
        self.restore(saved);
        match (l, mode) {
            (Launch::Pid(p), Mode::Wait) => Ok(Launch::Done(self.wait_pid(p))),
            (l, _) => Ok(l),
        }
    }

    /// True if `PATH` does not have this program and rush has its own.
    #[cold]
    fn only_native(&mut self, arg0: &str, temp: &[(String, String)]) -> bool {
        is_client(arg0) && self.command_path(arg0, temp).is_none()
    }

    /// False if rush has its own client of this name and a variable that such a client
    /// reads has a byte that is not UTF-8.
    fn client_env_utf8(&self, arg0: &str, temp: &[(String, String)]) -> bool {
        const NAMES: &[&str] = &[
            "GH_",
            "GITHUB_",
            "GLAB_",
            "GITLAB_",
            "GOOGLE_",
            "GCLOUD_",
            "CLOUDSDK_",
            "GWS_",
            "KUBE",
            "CHROME_",
            "HOME",
            "XDG_",
        ];
        let odd =
            |name: &str, val: &str| raw::has(val) && NAMES.iter().any(|n| name.starts_with(n));
        !is_client(arg0.rsplit('/').next().unwrap_or(arg0))
            || !(self.vars.iter().any(|(n, v)| v.exported && odd(n, &v.val))
                || temp.iter().any(|(n, v)| odd(n, v)))
    }

    /// `rush` answers `lighthouse` only when `PATH` has none that can start (027
    /// section 8). `None`: the program in `PATH` runs.
    #[cfg(target_os = "macos")]
    fn lighthouse_command(
        &mut self,
        argv: &[String],
        temp: &[(String, String)],
    ) -> Option<crate::lighthouse::Output> {
        let found = self.command_path(&argv[0], temp);
        let mut note = String::new();
        let mut reason = "not found in PATH".to_string();
        if let Some(program) = found {
            let path = match temp.iter().rev().find(|(k, _)| k == "PATH") {
                Some((_, p)) => p.as_str(),
                None => self.var_str("PATH"),
            };
            if !crate::lighthouse::lacks_node(&program, path) {
                return None;
            }
            reason = format!("{program} needs node, which is not available");
            note = format!("rush: lighthouse: {reason}; rush answers instead.\n");
        }
        if rush_external_enabled(&self.vars, temp) {
            return Some(crate::lighthouse::Output {
                stdout: String::new(),
                stderr: format!(
                    "rush: lighthouse: {reason}, and RUSH_EXTERNAL=1 asks for the original.\n"
                ),
                status: 127,
            });
        }
        if self.opts.guard {
            if let Some(reason) = crate::guard::deny_argv(argv) {
                crate::agent::blocked_at_run(&reason);
            }
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
        let mut env: Vec<(String, String)> = self
            .vars
            .iter()
            .filter(|(name, v)| v.exported && !temp.iter().any(|(n, _)| n == *name))
            .map(|(name, v)| (name.clone(), v.val.clone()))
            .collect();
        for (i, (name, value)) in temp.iter().enumerate() {
            // Of two assignments to one name, the last one counts.
            if temp[i + 1..].iter().all(|(later, _)| later != name) {
                env.push((name.clone(), value.clone()));
            }
        }
        let mut res = crate::lighthouse::run(&argv[1..], &cwd, sys::isatty(1), &env);
        res.stderr.insert_str(0, &note);
        self.telem_route = "rush_inproc";
        Some(res)
    }

    pub(crate) fn google_command(
        &mut self,
        argv: &[String],
        temp: &[(String, String)],
    ) -> Option<crate::google::CliOutput> {
        let arg0 = argv.first()?;
        let name = arg0.rsplit('/').next()?;
        if self.interactive
            || !self.opts.tools
            || !crate::google::is_cli(name)
            || argv.iter().any(|a| raw::has(a))
            || !self.client_env_utf8(arg0, temp)
            || rush_external_enabled(&self.vars, temp)
        {
            return None;
        }
        let path = self.command_path(arg0, temp);
        if !crate::google::standard_path(path.as_deref(), self.var_str("HOME")) {
            return None;
        }
        if self.opts.guard {
            if let Some(reason) = crate::guard::deny_argv(argv) {
                crate::agent::blocked_at_run(&reason);
            }
        }
        let env = crate::google::Env {
            vars: &self.vars,
            temp,
        };
        let res = match std::panic::catch_unwind(|| crate::google::execute(argv, &env)) {
            Ok(Some(result)) => result,
            Ok(None) if env.get("RUSH_TOOL_STRICT") != Some("1") => return None,
            Ok(None) => crate::google::local(
                125,
                String::new(),
                format!("rush: {name}: not a native form\n"),
            ),
            Err(_) => crate::google::local(
                1,
                String::new(),
                format!("rush: {name}: native tool failed\n"),
            ),
        };
        self.telem_route = res.route;
        Some(res)
    }

    fn finish_buffered_launch(
        &mut self,
        stdout: &[u8],
        stderr: &[u8],
        status: i32,
        mode: Mode,
        keep0: i32,
        saved: Saved,
    ) -> Result<Launch, Flow> {
        // The downstream reader has not started yet. With 2>&1 both
        // streams share the same pipe, so count them together and let the
        // child drain both if the total could fill a fresh pipe.
        #[cfg(target_os = "macos")]
        const SYNC_LIMIT: usize = 16 * 1024;
        #[cfg(not(target_os = "macos"))]
        const SYNC_LIMIT: usize = 4096;
        // In `$( )` only the pipe of the substitution is sure to have a reader. A write to
        // another descriptor can end the process with SIGPIPE, which must not be the shell.
        let may_end = self.git_reads_only
            && (!stderr.is_empty() || self.git_output_moved && !stdout.is_empty());
        if mode == Mode::NoWait
            && (may_end || stdout.len().saturating_add(stderr.len()) > SYNC_LIMIT)
        {
            let pid = self.fork_job();
            if pid == 0 {
                sys::write_all(1, stdout);
                sys::write_all(2, stderr);
                self.child_exit(status);
            }
            self.restore_stdin(keep0);
            self.restore(saved);
            if pid < 0 {
                return Ok(Launch::Done(1));
            }
            return Ok(Launch::Pid(pid));
        }
        if !stdout.is_empty() {
            sys::write_all(1, stdout);
        }
        if !stderr.is_empty() {
            sys::write_all(2, stderr);
        }
        self.restore_stdin(keep0);
        self.restore(saved);
        Ok(Launch::Done(status))
    }

    fn restore_stdin(&mut self, keep0: i32) {
        if keep0 >= 0 {
            sys::dup2(keep0, 0);
            self.close_internal(keep0);
        }
    }

    /// A process that writes `data`, and then the rest of standard input if `end` is
    /// false, to a pipe. The value is the end of the pipe to read from.
    ///
    /// The writer is a child of a child that ends at once. The shell waits for that
    /// child here, so no zombie stays, and the shell does not wait for the writer.
    fn feed(&mut self, data: Vec<u8>, end: bool) -> Option<i32> {
        let (r, w) = sys::pipe_cloexec()?;
        let pid = self.fork();
        if pid == 0 {
            let writer = unsafe { libc::fork() };
            if writer != 0 {
                sys::exit_process((writer < 0) as i32)
            }
            // an open output would keep the reader of this command waiting
            sys::close(r);
            sys::close(1);
            sys::close(2);
            let mut ok = sys::write_all(w, &data);
            let mut chunk = vec![0u8; 65536];
            while ok && !end {
                let n = sys::read_fd(0, &mut chunk);
                if n <= 0 {
                    break;
                }
                ok = sys::write_all(w, &chunk[..n as usize]);
            }
            sys::exit_process(0)
        }
        sys::close(w);
        if pid < 0 || self.wait_pid(pid) != 0 {
            sys::close(r);
            return None;
        }
        Some(r)
    }

    /// Run `script` in zsh, for what zsh alone does: an error that has a text of zsh,
    /// or a form that rush does not have. The script reads `args` as `$@`. A message
    /// names the place where the shell is. `vars` are added to the environment.
    pub fn in_zsh(&mut self, script: &str, args: &[String], vars: &[(String, String)]) -> i32 {
        let place = zsh::get().unwrap_or_default();
        let lines = |n: u32| "\n".repeat(n as usize);
        let (outer, inner) = match &place.func {
            Some((name, at)) => (
                format!(
                    "{name}() {{{} {script}\n}}; {name} \"$@\"",
                    lines(place.line.saturating_sub(*at))
                ),
                None,
            ),
            None if place.trap => (script.to_string(), None),
            None => (
                "c=$1; shift; eval \"$c\"".to_string(),
                Some(format!("{}{script}", lines(place.line.saturating_sub(1)))),
            ),
        };
        let mut argv = vec![self.opts.shell.clone(), "-f".into()];
        if self.opts.nounset {
            argv.push("-u".into());
        }
        argv.extend(["-c".into(), outer, "zsh".into()]);
        argv.extend(inner);
        argv.extend_from_slice(args);
        // the guard has looked at the command of the agent; this is rush's own call
        let guard = std::mem::replace(&mut self.opts.guard, false);
        let status = match self.spawn_external(&argv, vars, Mode::Wait) {
            Launch::Done(s) => s,
            Launch::Pid(p) => self.wait_pid(p),
        };
        self.opts.guard = guard;
        status
    }

    /// The output of `script` in zsh, if it succeeds.
    pub fn zsh_value(&mut self, script: &str, vars: &[(String, String)]) -> Option<String> {
        let file = crate::agent::temp_file()?;
        let keep = sys::dup_cloexec(1);
        if keep < 0 {
            sys::close(file);
            return None;
        }
        self.internal_fds.push(keep);
        sys::dup2(file, 1);
        self.replaced.push([None, Some(keep)]);
        let status = self.in_zsh(script, &[], vars);
        self.replaced.pop();
        sys::dup2(keep, 1);
        self.internal_fds.retain(|f| *f != keep);
        sys::close(keep);
        sys::seek_start(file);
        let out = sys::read_all(file);
        sys::close(file);
        let out = raw::string(out).trim_end().to_string();
        (status == 0).then_some(out)
    }

    /// Run a command by argv with no function lookup (the `command` builtin).
    pub fn run_argv_nofunc(&mut self, argv: &[String], io: &mut Io) -> R {
        if self.opts.guard {
            if let Some(reason) = crate::guard::deny_argv(argv) {
                crate::agent::blocked_at_run(&reason);
            }
        }
        // in zsh `command` runs the program even if a builtin has the name
        if !self.opts.zsh && builtins::is_builtin(&argv[0]) {
            return builtins::run(self, &argv[0], &argv[1..], io);
        }
        if self.tool_usable(&argv[0]) {
            if self.opts.guard {
                if let Some(reason) = crate::guard::deny_argv(argv) {
                    crate::agent::blocked_at_run(&reason);
                }
            }
            if let Some(st) = tools::run_with_guard(&argv[0], &argv[1..], io, self.opts.guard) {
                return Ok(st);
            }
        }
        io.flush();
        match self.spawn_external(argv, &[], Mode::Wait) {
            Launch::Done(s) => Ok(s),
            Launch::Pid(p) => Ok(self.wait_pid(p)),
        }
    }

    /// Runs a program and returns its status and its standard output.
    fn capture(&mut self, argv: &[String], temp: &[(String, String)]) -> Option<(i32, Vec<u8>)> {
        use std::io::{Read, Seek};
        use std::os::fd::FromRawFd;
        let file = crate::agent::temp_file()?;
        let keep = sys::dup_cloexec(1);
        if keep < 0 {
            sys::close(file);
            return None;
        }
        self.internal_fds.push(keep);
        sys::dup2(file, 1);
        self.replaced.push([None, Some(keep)]);
        let status = match self.spawn_external(argv, temp, Mode::Wait) {
            Launch::Pid(p) => self.wait_pid(p),
            Launch::Done(status) => status,
        };
        self.replaced.pop();
        sys::dup2(keep, 1);
        self.internal_fds.pop();
        sys::close(keep);
        let mut file = unsafe { std::fs::File::from_raw_fd(file) };
        let mut out = Vec::new();
        file.rewind().ok()?;
        file.read_to_end(&mut out).ok()?;
        Some((status, out))
    }

    pub fn spawn_external(
        &mut self,
        argv: &[String],
        temp: &[(String, String)],
        mode: Mode,
    ) -> Launch {
        self.spawn_as(argv, temp, mode, None)
    }

    fn spawn_as(
        &mut self,
        argv: &[String],
        temp: &[(String, String)],
        mode: Mode,
        executable: Option<&str>,
    ) -> Launch {
        if self.opts.guard {
            if let Some(reason) = crate::guard::deny_argv(argv) {
                crate::agent::blocked_at_run(&reason);
            }
        }
        self.telem_route = "rush_ext";
        let heavy_tool = if !self.interactive {
            crate::ipc::classify_heavy_tool(argv)
        } else {
            None
        };
        let gate_guard = if self.pipe_gate_depth == 0 {
            heavy_tool.and_then(|tool| {
                let ignore_held = self.gate_group.is_some();
                let (grp, join) = self
                    .gate_group
                    .as_deref()
                    .map(crate::ipc::parse_gate_group_env)
                    .unwrap_or((None, None));
                let fresh;
                let req_group = match grp {
                    Some(g) => g,
                    None => {
                        fresh = crate::ipc::new_gate_group_id();
                        &fresh
                    }
                };
                crate::ipc::acquire_gate_with_group(tool, Some(req_group), join, ignore_held)
            })
        } else {
            None
        };
        if let Some(ref g) = gate_guard {
            self.telem_gate_wait_us = self.telem_gate_wait_us.saturating_add(g.wait_us);
        }
        let mut gate_temp: Vec<(String, String)>;
        let pass_held = heavy_tool.is_some() && (gate_guard.is_some() || self.pipe_gate_depth > 0);
        let (child_group, clear_group) = if let Some(ref g) = gate_guard {
            if g.group_supported {
                (
                    g.active_group.as_ref().map(|active| format!("j:{active}")),
                    false,
                )
            } else {
                // Legacy daemon: rely on `RUSH_GATE_HELD=1` and clear any
                // inherited `RUSH_GATE_GROUP` so nested heavy commands do not
                // ignore `RUSH_GATE_HELD=1` and re-queue on the legacy daemon.
                let has_env_group = self.gate_group.is_some()
                    || self
                        .vars
                        .get("RUSH_GATE_GROUP")
                        .is_some_and(|v| v.exported && !v.val.is_empty());
                (None, has_env_group)
            }
        } else {
            (self.gate_group.clone(), false)
        };
        let eff_temp: &[(String, String)] = if pass_held || child_group.is_some() || clear_group {
            gate_temp = temp.to_vec();
            if pass_held {
                gate_temp.push(("RUSH_GATE_HELD".to_string(), "1".to_string()));
            }
            if let Some(grp) = child_group {
                gate_temp.push(("RUSH_GATE_GROUP".to_string(), grp));
            } else if clear_group {
                gate_temp.push(("RUSH_GATE_GROUP".to_string(), String::new()));
            }
            &gate_temp
        } else {
            temp
        };
        let eff_mode = if gate_guard.is_some() && mode == Mode::Exec {
            Mode::Wait
        } else {
            mode
        };
        let path = executable
            .map(str::to_owned)
            .or_else(|| self.command_path(&argv[0], eff_temp));
        let path = match path {
            Some(p) => p,
            None => {
                // zsh says more about a file of this name that cannot run
                let path = temp
                    .iter()
                    .rev()
                    .find(|(n, _)| n == "PATH")
                    .map(|(_, p)| p.as_str());
                let path = path.unwrap_or_else(|| self.var_str("PATH"));
                let denied = self.opts.zsh
                    && !argv[0].is_empty()
                    && path.split(':').any(|d| {
                        std::fs::metadata(raw::os(&format!("{d}/{}", argv[0])))
                            .is_ok_and(|m| m.is_file())
                    });
                use crate::agent::Diagnostic;
                let (message, status, diagnostic) = if argv[0].is_empty() || denied {
                    (
                        "permission denied",
                        126,
                        Diagnostic::PermissionDenied(&argv[0]),
                    )
                } else {
                    ("command not found", 127, Diagnostic::NotFound(&argv[0]))
                };
                if !self.opts.guard || !diagnostic.emit() {
                    zsh::err(
                        None,
                        &format!("{message}: {}", argv[0]),
                        &format!("{}: command not found", argv[0]),
                    );
                }
                return Launch::Done(status);
            }
        };
        let cpath = sys::cstr(&path);
        let mut cargs: Vec<CString> = argv.iter().map(|a| sys::cstr(a)).collect();
        if self.interactive {
            hangar::append_context(self, argv, temp, &mut cargs);
        }
        let agy_temp = agy_shell::env_overrides(self, argv, &cargs, temp);
        let agy_eff_temp: Vec<(String, String)>;
        let eff_temp: &[(String, String)] = if agy_temp.is_empty() {
            eff_temp
        } else {
            let mut merged = eff_temp.to_vec();
            merged.extend(agy_temp);
            agy_eff_temp = merged;
            &agy_eff_temp
        };
        let mut ptrs: Vec<*const libc::c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let reset_sigs = self.reset_sigs;
        let job = self.job_on() && eff_mode != Mode::Exec;
        let job_pgid = self.cur_pgid;
        let env = self.envp(eff_temp);
        let sh_args = |cpath: &CString| -> (CString, Vec<*const libc::c_char>) {
            let sh = sys::cstr("/bin/sh");
            let mut v: Vec<*const libc::c_char> = vec![sh.as_ptr(), cpath.as_ptr()];
            v.extend(ptrs.iter().skip(1));
            (sh, v)
        };
        let zsh_mode = self.opts.zsh;
        let fail = |e: i32| -> Launch {
            zsh::file_err(None, &argv[0], e);
            let not_there = e == libc::ENOENT || (zsh_mode && e == libc::ENOTDIR);
            Launch::Done(if not_there { 127 } else { 126 })
        };
        if eff_mode == Mode::Exec {
            if self.telem_active {
                self.telem_active = false;
                crate::ipc::send_telem_exec_upgrade("rush_ext");
            }
            sys::flush_coverage();
            unsafe {
                libc::execve(cpath.as_ptr(), ptrs.as_ptr(), env.raw);
                let e = sys::errno();
                if e == libc::ENOEXEC {
                    let (sh, v) = sh_args(&cpath);
                    libc::execve(sh.as_ptr(), v.as_ptr(), env.raw);
                }
                return fail(e);
            }
        }
        unsafe {
            let mut attr: libc::posix_spawnattr_t = std::mem::zeroed();
            let mut attrp: *const libc::posix_spawnattr_t = std::ptr::null();
            if reset_sigs {
                libc::posix_spawnattr_init(&mut attr);
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                for sig in [
                    libc::SIGINT,
                    libc::SIGQUIT,
                    libc::SIGTTIN,
                    libc::SIGTTOU,
                    libc::SIGPIPE,
                ] {
                    libc::sigaddset(&mut set, sig);
                }
                let mut flags = libc::POSIX_SPAWN_SETSIGDEF;
                if job {
                    // only a job can be stopped from the keyboard (see `fork_impl`)
                    libc::sigaddset(&mut set, libc::SIGTSTP);
                    flags |= libc::POSIX_SPAWN_SETPGROUP;
                    libc::posix_spawnattr_setpgroup(&mut attr, job_pgid);
                }
                libc::posix_spawnattr_setsigdefault(&mut attr, &set);
                libc::posix_spawnattr_setflags(&mut attr, flags as libc::c_short);
                attrp = &attr;
            }
            let mut pid: libc::pid_t = 0;
            let mut rc = libc::posix_spawn(
                &mut pid,
                cpath.as_ptr(),
                std::ptr::null(),
                attrp,
                ptrs.as_ptr() as *const *mut libc::c_char,
                env.raw as *const *mut libc::c_char,
            );
            if rc == libc::ENOEXEC {
                let (sh, v) = sh_args(&cpath);
                rc = libc::posix_spawn(
                    &mut pid,
                    sh.as_ptr(),
                    std::ptr::null(),
                    attrp,
                    v.as_ptr() as *const *mut libc::c_char,
                    env.raw as *const *mut libc::c_char,
                );
            }
            if reset_sigs {
                libc::posix_spawnattr_destroy(&mut attr);
            }
            if rc != 0 {
                return fail(rc);
            }
            if job {
                self.job_adopt(pid);
            }
            if let Some(g) = gate_guard {
                if mode == Mode::Exec {
                    let st = self.wait_pid(pid);
                    drop(g);
                    return Launch::Done(st);
                }
                if let Some(fd) = g.uds_fd() {
                    self.internal_fds.push(fd);
                }
                self.active_gates.push((pid, g));
            }
            Launch::Pid(pid)
        }
    }
}

/// A client of a service that rush can answer without the original program.
fn is_client(name: &str) -> bool {
    matches!(name, "gh" | "glab" | "lighthouse") || crate::google::is_cli(name)
}

/// True for a program that `rush` takes for `gh` / `glab` itself: in a standard
/// directory and not a script, which is a wrapper. The daemon asks the same before it
/// starts a program for a login.
pub(crate) fn forge_original(path: &str, home: &str) -> bool {
    // Test programs stand in for the original; no effect in a release build.
    #[cfg(debug_assertions)]
    let in_test_dir = |var: &str| {
        std::env::var_os(var)
            .is_some_and(|d| std::path::Path::new(path).parent() == Some(std::path::Path::new(&d)))
    };
    #[cfg(debug_assertions)]
    if in_test_dir("RUSH_TEST_NATIVE_STUB_DIR") {
        return true;
    }
    let standard = crate::google::standard_path(Some(path), home);
    #[cfg(debug_assertions)]
    let standard = standard || in_test_dir("RUSH_TEST_STANDARD_DIR");
    // A file that cannot be read is not answered.
    standard && {
        let mut head = [0u8; 2];
        std::fs::File::open(path)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
            .is_ok_and(|()| &head != b"#!")
    }
}

fn cwd_text() -> String {
    std::env::current_dir().map_or_else(|_| ".".into(), raw::os_string)
}

fn rush_external_enabled(vars: &HashMap<String, Var>, temp: &[(String, String)]) -> bool {
    if let Some((_, v)) = temp.iter().rev().find(|(k, _)| k == "RUSH_EXTERNAL") {
        return v == "1";
    }
    vars.get("RUSH_EXTERNAL")
        .is_some_and(|v| v.exported && v.val == "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hangup can come after the last look at it and before `fork`. The child must do its
    /// work to the end: the next stage of the pipeline would take the half for all of it.
    #[test]
    fn a_child_does_not_have_the_hangup_of_its_parent() {
        let mut sh = Shell::new();
        // in a process of its own: the actions and the marks belong to the process
        let child = unsafe { libc::fork() };
        if child == 0 {
            unsafe {
                libc::signal(libc::SIGALRM, libc::SIG_IGN);
                signal::set_exit_trap(true);
                signal::reset(libc::SIGHUP, true);
                libc::raise(libc::SIGHUP);
                let pid = sh.fork();
                if pid == 0 {
                    let mut blocked: libc::sigset_t = std::mem::zeroed();
                    libc::sigprocmask(libc::SIG_BLOCK, std::ptr::null(), &mut blocked);
                    let hangup = libc::sigismember(&blocked, libc::SIGHUP) == 1;
                    let alarm = libc::signal(libc::SIGALRM, libc::SIG_DFL) == libc::SIG_IGN;
                    libc::_exit((signal::hung_up() || hangup || !alarm) as i32);
                }
                let mut status = 0;
                while libc::waitpid(pid, &mut status, 0) < 0 {}
                libc::_exit((status != 0) as i32 + 2 * !signal::hung_up() as i32);
            }
        }
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
        assert_eq!(libc::WEXITSTATUS(status), 0, "{status}");
    }

    /// While a file is in the place of descriptor 1, the `EXIT` trap must not write to it.
    #[test]
    fn the_trap_after_a_hangup_writes_to_the_output_of_the_shell() {
        use std::io::Read;
        use std::os::fd::{FromRawFd, OwnedFd};
        for value in [false, true] {
            let mut sh = Shell::new();
            sh.opts.zsh = true;
            sh.opts.shell = "/bin/zsh".into();
            sh.traps.insert(0, "echo bye".into());
            let (r, w) = sys::pipe_cloexec().unwrap();
            let child = unsafe { libc::fork() };
            if child == 0 {
                sys::dup2(w, 1);
                signal::set_exit_trap(true);
                signal::reset(libc::SIGHUP, true);
                unsafe { libc::raise(libc::SIGHUP) };
                if value {
                    sh.zsh_value(":", &[]);
                } else {
                    sh.capture(&["/usr/bin/true".into()], &[]);
                }
                unsafe { libc::_exit(9) };
            }
            sys::close(w);
            let mut out = String::new();
            let mut read = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(r) });
            read.read_to_string(&mut out).unwrap();
            let mut status = 0;
            assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
            assert_eq!((&*out, libc::WEXITSTATUS(status)), ("bye\n", 1), "{value}");
        }
    }

    #[test]
    fn shell_vars_jobs_traps_pipes_and_external_helpers() {
        let mut sh = Shell::new();
        assert_eq!(flow_status(Err(Flow::Break(1))), 0);

        // `record_history` ignores blank lines
        let before = sh.history_entries.len();
        sh.record_history("   ");
        assert_eq!(sh.history_entries.len(), before);

        // `PATH` mutation clears `path_cache`; readonly `unset_var` returns false
        sh.path_cache.insert("k".into(), "v".into());
        let _ = sh.set_var("PATH", "/bin:/usr/bin".into());
        assert!(sh.path_cache.is_empty());
        sh.path_cache.insert("k".into(), "v".into());
        assert!(sh.unset_var("PATH"));
        assert!(sh.path_cache.is_empty());
        let _ = sh.set_var("PATH", "/bin:/usr/bin".into());

        sh.vars.insert(
            "RO_TEST".into(),
            Var {
                val: "1".into(),
                exported: false,
                readonly: true,
            },
        );
        assert!(!sh.unset_var("RO_TEST"));

        // `search_path` empty component, `git_usable`, `tool_usable`
        let _ = Shell::search_path(":/bin", "sh");
        let _ = sh.git_usable("git", &[]);
        assert!(!sh.git_usable("/no/such/git", &[]));
        assert!(!sh.tool_usable("definitely_not_installed_xyz"));

        // Job helpers: `find_job` empty, `fg`/`bg` errors, `signal_job` error, `hangup_jobs`
        assert!(sh.find_job(None).is_err());
        assert_eq!(sh.fg(None), 1);
        assert_eq!(sh.bg(None), 1);
        sh.job_table.push(Job {
            id: 1,
            pgid: 999_999,
            pids: vec![999_999],
            cmd: "sleep 1".into(),
            stopped: true,
            tmodes: None,
        });
        assert!(sh.signal_job("%1", 0).is_err());
        sh.job_stopped(999_999);
        sh.hangup_jobs();
        sh.job_table.clear();
        assert_eq!(sh.wait_pid(999_999), 127);

        // `eval_str` syntax error, `<>` redir, ambiguous redirect, `[[ ... ]]` cond error & short-circuit
        let mut tmp_file = std::env::temp_dir();
        tmp_file.push(format!("rush-unit-shell-rw-{}", std::process::id()));
        assert_eq!(sh.eval_str("if true; then").ok(), Some(2));
        assert_eq!(
            sh.eval_str(&format!("true <> {}", tmp_file.display())).ok(),
            Some(0)
        );
        let _ = std::fs::remove_file(&tmp_file);
        assert_eq!(sh.eval_str("echo a > \"\"").ok(), Some(1));

        sh.opts.zsh = true;
        let run_zsh = |sh: &mut Shell, s: &str| {
            let p = parser::parse_zsh(s).unwrap();
            sh.run_program(&p)
        };
        assert_eq!(run_zsh(&mut sh, "[[ '' && x ]]").ok(), Some(1));
        assert_eq!(run_zsh(&mut sh, "[[ '' || x ]]").ok(), Some(0));
        assert!(run_zsh(&mut sh, "[[ 1/0 -eq 0 ]]").is_err());
        sh.opts.zsh = false;

        // `splice_alias` non-simple alias error
        sh.interactive = true;
        sh.aliases.insert("badal".into(), "echo a; echo b".into());
        assert_eq!(sh.eval_str("badal").ok(), Some(1));
        sh.interactive = false;

        // `temp` PATH save/restore & fused pipe with `pipefail`
        let _ = sh.eval_str("PATH=/bin true");
        sh.opts.pipefail = true;
        assert_eq!(sh.eval_str("false | cat").ok(), Some(1));
        sh.opts.pipefail = false;

        // `run_exit_trap` with zsh Abort, `feed`, `capture`, `rush_external_enabled`
        sh.opts.zsh = true;
        sh.traps.insert(0, "echo $((1/0))".into());
        assert_eq!(sh.run_exit_trap(), Some(1));
        sh.opts.zsh = false;

        assert!(rush_external_enabled(
            &sh.vars,
            &[("RUSH_EXTERNAL".into(), "1".into())]
        ));
        assert!(!rush_external_enabled(
            &sh.vars,
            &[("RUSH_EXTERNAL".into(), "0".into())]
        ));

        // Close split gaps & cover `shell.rs` compound/var/redir/function/trap/alias/job paths
        let sdir = std::env::temp_dir().join(format!("rush-unit-shell-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sdir);
        std::fs::create_dir_all(&sdir).unwrap();
        let out_f = sdir.join("out.txt");
        let script = format!(
            "X=10; export Y=20; \
             if [ \"$X\" -eq 10 ]; then R=yes; elif [ \"$X\" -eq 5 ]; then R=no; else R=other; fi; \
             for i in 1 2 3; do if [ \"$i\" -eq 2 ]; then continue; fi; S=\"$S$i\"; done; \
             N=0; while [ \"$N\" -lt 3 ]; do N=$((N + 1)); if [ \"$N\" -eq 2 ]; then break; fi; done; \
             until [ \"$N\" -ge 3 ]; do N=$((N + 1)); done; \
             case \"$R\" in yes) C=1;; *) C=2;; esac; \
             myf() {{ local loc=99; echo \"$1:$loc\"; return 0; }}; \
             myf hi > '{out}'; \
             echo \"line-$C-$S-$N\" >> '{out}'; \
             ! false && true || false; \
             {{ echo grp; }} >> '{out}'",
            out = out_f.display()
        );
        assert_eq!(sh.eval_str(&script).ok(), Some(0));
        let txt = std::fs::read_to_string(&out_f).unwrap();
        assert!(txt.contains("hi:99"));
        assert!(txt.contains("line-1-13-3"));
        assert!(txt.contains("grp"));
        sh.job_begin();
        sh.job_adopt(999_998);
        sh.reap_jobs();
        sh.job_end();
        sh.job_table.clear();
        // Wave I: `pop_temp` error restore paths (builtin & external redirect failure with temp env)
        assert_eq!(sh.eval_str("TMP_A=1 echo hi > \"\"").ok(), Some(1));
        assert_eq!(
            sh.eval_str("TMP_B=1 cat < /no/such/file_xyz_rush").ok(),
            Some(1)
        );
        // Wave P: `Shell::capture` (wait & done paths)
        let cap_ok = sh.capture(&["/bin/echo".into(), "cap_ok".into()], &[]);
        assert!(matches!(
            cap_ok,
            Some((0, ref b)) if String::from_utf8_lossy(b).contains("cap_ok")
        ));
        let cap_missing = sh.capture(&["/no/such/rush_cap_bin_xyz".into()], &[]);
        assert!(matches!(cap_missing, Some((127, _))));
        let _ = std::fs::remove_dir_all(&sdir);
    }
}
