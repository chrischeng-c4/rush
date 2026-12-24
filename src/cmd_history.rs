//! The command history of the interactive shell (docs/issues/034-command-history.md).
//!
//! The history file holds one line for each command, as older versions of rush read it.
//! A second file beside it holds the project, the directory and the text as it was typed.
//! Each string here is text of the shell ([`raw`]).

use crate::raw;
use crate::sys;
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The most commands that are read from the files.
const HIST_MAX: usize = 2000;
/// A command of several lines that is longer than this is not kept.
const MULTILINE_MAX: usize = 4096;

struct Entry {
    cmd: String,
    /// The projects that have run it.
    projects: Vec<String>,
    /// This session has run it.
    session: bool,
}

/// The commands that one line of the history file stands for, each with its projects.
type Commands<'a> = Vec<(Cow<'a, str>, Vec<String>)>;

#[derive(Default)]
pub struct History {
    path: Option<String>,
    loaded: bool,
    /// Each command once, the oldest first.
    entries: Vec<Entry>,
    /// A command that starts with a blank. It can be recalled until the next command.
    linger: Option<String>,
    /// The indices in the order of `↑`: the last one comes first.
    near: Vec<usize>,
    /// The project that `near` is for. `None` after a change of the entries.
    near_for: Option<String>,
    /// The line that was added last to the history file.
    last_line: String,
}

/// What is stored of a command: the text without the line breaks and blanks at its end.
fn stored(cmd: &str) -> &str {
    let cmd = cmd.trim_start_matches('\n');
    let cut = cmd.trim_end();
    // a blank after a backslash is a part of the command
    let slashes = cut.len() - cut.trim_end_matches('\\').len();
    match cmd[cut.len()..].chars().next() {
        Some(c) if slashes % 2 == 1 && c != '\n' => &cmd[..cut.len() + c.len_utf8()],
        _ => cut,
    }
}

/// The line of the history file for a command.
fn joined(cmd: &str) -> Cow<'_, str> {
    if cmd.contains('\n') {
        Cow::Owned(cmd.replace('\n', "; "))
    } else {
        Cow::Borrowed(cmd)
    }
}

fn dirs_path(path: &str) -> String {
    format!("{path}.dirs")
}

fn escape(field: &str, out: &mut String) {
    for c in field.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
}

fn unescape(field: &str) -> Cow<'_, str> {
    if !field.contains('\\') {
        return Cow::Borrowed(field);
    }
    let mut out = String::with_capacity(field.len());
    let mut it = field.chars();
    while let Some(c) = it.next() {
        out.push(match c {
            '\\' => match it.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some(other) => other,
                None => '\\',
            },
            c => c,
        });
    }
    Cow::Owned(out)
}

fn read_text(path: &str) -> String {
    std::fs::read(raw::os(path))
        .map(raw::string)
        .unwrap_or_default()
}

fn append(path: &str, text: &str) -> bool {
    let fd = sys::open(
        path,
        libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_CLOEXEC,
        0o600,
    );
    if fd < 0 {
        return false;
    }
    // one write, so that the records of several shells do not mix
    sys::write_all(fd, &raw::bytes(text));
    sys::close(fd);
    true
}

/// Empties both files.
pub fn clear(path: &str) {
    for p in [path.to_string(), dirs_path(path)] {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(raw::os(&p));
    }
}

/// The project of a directory: the git directory that all worktrees of its repository
/// share, or the directory itself outside a repository. Only files are read.
pub fn project_of(dir: &str) -> String {
    if dir.is_empty() {
        return String::new();
    }
    let dir = PathBuf::from(raw::os(dir).into_owned());
    let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
    let found = dir.ancestors().find_map(git_common_dir);
    raw::os_string(found.unwrap_or(dir))
}

fn git_common_dir(dir: &Path) -> Option<PathBuf> {
    let dot = dir.join(".git");
    let meta = std::fs::metadata(&dot).ok()?;
    if meta.is_dir() {
        return dot.join("HEAD").exists().then_some(dot);
    }
    // a worktree or a submodule: `.git` is a file that names the git directory
    let text = std::fs::read_to_string(&dot).ok()?;
    let git = dir.join(text.trim_end().strip_prefix("gitdir: ")?);
    let common = match std::fs::read_to_string(git.join("commondir")) {
        Ok(c) => git.join(c.trim_end()),
        Err(_) => git,
    };
    Some(std::fs::canonicalize(&common).unwrap_or(common))
}

impl History {
    pub fn new(path: Option<String>) -> History {
        History {
            path,
            ..History::default()
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len() + usize::from(self.linger.is_some())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    pub fn clear(&mut self) {
        self.entries.clear();
        self.linger = None;
        self.near.clear();
        self.near_for = None;
    }

    #[cfg(test)]
    pub fn set_loaded(&mut self) {
        self.loaded = true;
    }

    /// The command `i` in the order of time.
    pub fn get(&self, i: usize) -> Option<&str> {
        match self.entries.get(i) {
            Some(e) => Some(&e.cmd),
            None if i == self.entries.len() => self.linger.as_deref(),
            None => None,
        }
    }

    /// The command `i` in the order of `↑`. `order` must have been called.
    pub fn near(&self, i: usize) -> Option<&str> {
        match self.near.get(i) {
            Some(&n) if self.near_for.is_some() => self.get(n),
            _ => self.get(i),
        }
    }

    /// Sorts for `↑` in `project`: the others, then the project, then this session.
    pub fn order(&mut self, project: &str) {
        if self.near_for.as_deref() == Some(project) {
            return;
        }
        let tier = |e: &Entry| {
            if e.session {
                2
            } else {
                u8::from(e.projects.iter().any(|p| p == project))
            }
        };
        self.near.clear();
        for t in 0..3 {
            let of_tier = self.entries.iter().enumerate();
            self.near
                .extend(of_tier.filter(|(_, e)| tier(e) == t).map(|(i, _)| i));
        }
        if self.linger.is_some() {
            self.near.push(self.entries.len());
        }
        self.near_for = Some(project.to_string());
    }

    /// Puts a command of this session last.
    fn push(&mut self, cmd: String, mut projects: Vec<String>) {
        if let Some(at) = self.entries.iter().rposition(|e| e.cmd == cmd) {
            for p in self.entries.remove(at).projects {
                if !projects.contains(&p) {
                    projects.push(p);
                }
            }
        }
        self.entries.push(Entry {
            cmd,
            projects,
            session: true,
        });
    }

    /// Keeps a command that must not be written to a file.
    pub fn add_hidden(&mut self, cmd: &str) {
        let cmd = cmd.trim_end_matches('\n');
        if !cmd.trim().is_empty() {
            self.linger = Some(cmd.to_string());
            self.near_for = None;
        }
    }

    /// Adds a command that ran in `dir`.
    pub fn add(&mut self, cmd: &str, dir: &str) {
        let cmd = stored(cmd);
        if cmd.is_empty() || cmd.contains('\n') && cmd.len() > MULTILINE_MAX {
            return;
        }
        self.linger = None;
        self.near_for = None;
        let project = project_of(dir);
        if let Some(path) = &self.path {
            let line = joined(cmd);
            let repeated = self.last_line == line.as_ref();
            if repeated || append(path, &format!("{line}\n")) {
                // no second file beside `/dev/null` or a pipe
                if std::fs::metadata(raw::os(path)).is_ok_and(|m| m.is_file()) {
                    let mut record = String::from("1");
                    for field in [project.as_str(), dir, cmd] {
                        record.push('\t');
                        escape(field, &mut record);
                    }
                    record.push('\n');
                    append(&dirs_path(path), &record);
                }
                self.last_line = line.into_owned();
            }
        }
        self.push(cmd.to_string(), vec![project]);
    }

    pub fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let Some(path) = self.path.clone() else {
            return;
        };
        let text = read_text(&path);
        let records = read_text(&dirs_path(&path));

        if self.last_line.is_empty() {
            let last = text.lines().next_back().unwrap_or_default();
            self.last_line = last.to_string();
        }

        // For each line of the history file, the commands that it stands for.
        let mut known: HashMap<Cow<str>, Commands> = HashMap::new();
        for record in records.lines().rev() {
            let mut fields = record.split('\t');
            let (Some("1"), Some(project), Some(_dir), Some(cmd)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let (project, cmd) = (unescape(project), unescape(cmd));
            let key = match joined(&cmd) {
                Cow::Borrowed(_) => cmd.clone(),
                Cow::Owned(line) => Cow::Owned(line),
            };
            let commands = known.entry(key).or_default();
            match commands.iter_mut().find(|(c, _)| *c == cmd) {
                Some((_, projects)) => {
                    if !projects.iter().any(|p| *p == project) {
                        projects.push(project.into_owned());
                    }
                }
                None => commands.push((cmd, vec![project.into_owned()])),
            }
        }

        // the newest first, each command once
        let mut found: Vec<Entry> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for line in text.lines().rev().filter(|l| !l.is_empty()) {
            if found.len() >= HIST_MAX {
                break;
            }
            if !seen.insert(line) {
                continue;
            }
            match known.remove(line) {
                Some(commands) => found.extend(commands.into_iter().map(|(cmd, projects)| Entry {
                    cmd: cmd.into_owned(),
                    projects,
                    session: false,
                })),
                None => found.push(Entry {
                    cmd: line.to_string(),
                    projects: Vec::new(),
                    session: false,
                }),
            }
        }
        found.reverse();

        // what this session has added comes after what the files hold
        let session = std::mem::replace(&mut self.entries, found);
        for e in session {
            self.push(e.cmd, e.projects);
        }
        self.near_for = None;
    }
}
