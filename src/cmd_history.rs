//! The command history of the interactive shell (docs/issues/034-command-history.md).
//!
//! The history file holds one line for each command, as older versions of rush read it.
//! A second file beside it holds the projects, and the text of a command of several lines.
//! Of a command of one line it holds only a hash, so no second copy of a secret.
//! Each string here is text of the shell ([`raw`]).

use crate::raw;
use crate::sys;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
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
type Commands<'a> = Vec<(Cow<'a, str>, Vec<Cow<'a, str>>)>;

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

/// FNV-1a 64 of the bytes that the history file holds for a line. The value is stored,
/// so the algorithm must stay the same.
fn line_hash(line: &str) -> u64 {
    raw::bytes(line)
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

/// Whether the file ends with `end`, at the start of a line if `whole_line` is set.
fn ends_with(path: &str, end: &[u8], whole_line: bool) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let read = || -> std::io::Result<bool> {
        let path = raw::os(path);
        // a pipe or a device has no end to look at
        if !std::fs::metadata(&path)?.is_file() {
            return Ok(false);
        }
        let mut file = std::fs::File::open(&path)?;
        let len = file.seek(SeekFrom::End(0))?;
        let want = end.len() as u64 + u64::from(whole_line);
        file.seek(SeekFrom::Start(len.saturating_sub(want)))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        Ok(match tail.strip_suffix(end) {
            Some(before) => !whole_line || before.is_empty() || before == b"\n",
            None => false,
        })
    };
    read().unwrap_or(false)
}

/// The line break that must come before an append: the file may end in the middle of a
/// line. It goes into the same write. If another shell ends that line in between, the
/// result is an empty line, which the reader skips.
fn line_break(path: &str) -> &'static str {
    let torn = std::fs::metadata(raw::os(path)).is_ok_and(|m| m.is_file() && m.len() > 0)
        && !ends_with(path, b"\n", false);
    if torn {
        "\n"
    } else {
        ""
    }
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

fn empty(path: &str) {
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(raw::os(path));
}

/// Empties both files.
pub fn clear(path: &str) {
    empty(path);
    empty(&dirs_path(path));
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

/// Writes a command to the history file and its record to the file beside it.
fn write(path: &str, cmd: &str, project: &str) {
    let line = format!("{}\n", joined(cmd));
    // Ask the file and not the memory: another shell may have cleared it.
    if !ends_with(path, &raw::bytes(&line), true)
        && !append(path, &format!("{}{line}", line_break(path)))
    {
        return;
    }
    // no second file beside `/dev/null` or a pipe
    if !std::fs::metadata(raw::os(path)).is_ok_and(|m| m.is_file()) {
        return;
    }
    let dirs = dirs_path(path);
    // a record that was written in part must not take this one with it
    let mut record = String::from(line_break(&dirs));
    record.push_str(if cmd.contains('\n') { "m\t" } else { "h\t" });
    escape(project, &mut record);
    record.push('\t');
    if cmd.contains('\n') {
        escape(cmd, &mut record);
    } else {
        record.push_str(&format!("{:016x}", line_hash(cmd)));
    }
    record.push('\n');
    append(&dirs, &record);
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
            write(path, cmd, &project);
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
        // Without the history file there is nothing that a record could belong to.
        // A link whose target is missing, as on a disk that is not mounted, is not.
        let gone = match std::fs::metadata(raw::os(&path)) {
            Ok(m) => m.is_file() && m.len() == 0,
            Err(_) => std::fs::symlink_metadata(raw::os(&path))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        };
        if gone {
            empty(&dirs_path(&path));
        }
        let text = read_text(&path);
        let records = read_text(&dirs_path(&path));

        // the lines to keep: the newest first, each once
        let mut lines: Vec<&str> = Vec::new();
        let mut slots: HashMap<u64, usize> = HashMap::with_capacity(HIST_MAX);
        let mut seen = HashSet::with_capacity(HIST_MAX);
        for line in text.lines().rev().filter(|l| !l.is_empty()) {
            if lines.len() >= HIST_MAX {
                break;
            }
            if seen.insert(line) {
                slots.entry(line_hash(line)).or_insert(lines.len());
                lines.push(line);
            }
        }

        // For each of them, the commands that it stands for.
        let mut known: Vec<Commands> = vec![Vec::new(); lines.len()];
        for record in records.lines().rev() {
            let mut fields = record.split('\t');
            let (Some(tag), Some(project), Some(last)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            // the slot of the line, and the text if it is not the line itself
            let found = match tag {
                "h" => u64::from_str_radix(last, 16)
                    .ok()
                    .and_then(|h| Some((*slots.get(&h)?, None))),
                "m" => {
                    let cmd = unescape(last);
                    let line = joined(&cmd);
                    let at = slots.get(&line_hash(&line)).copied();
                    // the same hash is not yet the same line
                    at.filter(|&at| lines[at] == line.as_ref())
                        .map(|at| (at, Some(cmd)))
                }
                _ => None,
            };
            let Some((at, cmd)) = found else {
                continue;
            };
            let cmd = cmd.unwrap_or(Cow::Borrowed(lines[at]));
            let project = unescape(project);
            let commands = &mut known[at];
            match commands.iter_mut().find(|(c, _)| *c == cmd) {
                Some((_, projects)) => {
                    if !projects.contains(&project) {
                        projects.push(project);
                    }
                }
                None => commands.push((cmd, vec![project])),
            }
        }

        let mut found: Vec<Entry> = Vec::with_capacity(lines.len());
        for (line, commands) in lines.iter().zip(known) {
            if commands.is_empty() {
                found.push(Entry {
                    cmd: line.to_string(),
                    projects: Vec::new(),
                    session: false,
                });
            }
            found.extend(commands.into_iter().map(|(cmd, projects)| Entry {
                cmd: cmd.into_owned(),
                projects: projects.into_iter().map(Cow::into_owned).collect(),
                session: false,
            }));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_with_the_same_hash_stay_apart() {
        // a published collision of FNV-1a 64; the same suffix keeps it
        let (a, b) = ("8yn0iYCKYHlIj4-BwPqk", "GReLUrM4wMqfg9yzV3KQ");
        assert_eq!(line_hash(a), line_hash(b));
        let root = std::env::temp_dir().join(format!("rush-unit-collide-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = raw::os_string(root.join("hist"));

        std::fs::write(&file, format!("{a}\n{b}\n")).unwrap();
        let mut h = History::new(Some(file.clone()));
        h.load();
        assert_eq!((h.len(), h.get(0), h.get(1)), (2, Some(a), Some(b)));

        // the record of another command of several lines is not used for the line
        std::fs::write(&file, format!("{b}; x\n")).unwrap();
        std::fs::write(dirs_path(&file), format!("m\t/p\t{a}\\nx\n")).unwrap();
        let mut h = History::new(Some(file));
        h.load();
        assert_eq!(h.get(0), Some(format!("{b}; x").as_str()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stored_text_fields_projects_and_limits() {
        assert_eq!(stored("\necho a  \n\n"), "echo a");
        assert_eq!(stored("echo a\\ \n"), "echo a\\ ");
        assert_eq!(stored("echo a\\\\ \n"), "echo a\\\\");
        assert_eq!(stored("echo a\\\n"), "echo a\\");

        let mut field = String::new();
        escape("a\\n\tb\n", &mut field);
        assert_eq!(field, "a\\\\n\\tb\\n");
        assert_eq!(unescape(&field), "a\\n\tb\n");
        assert_eq!(unescape("end\\"), "end\\");

        let root = std::env::temp_dir().join(format!("rush-unit-hist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // a submodule has its own git directory and no `commondir`
        std::fs::create_dir_all(root.join("main/.git/modules/sub")).unwrap();
        std::fs::create_dir_all(root.join("main/sub")).unwrap();
        std::fs::write(root.join("main/.git/HEAD"), "ref: x\n").unwrap();
        std::fs::write(root.join("main/sub/.git"), "gitdir: ../.git/modules/sub\n").unwrap();
        std::os::unix::fs::symlink(root.join("main"), root.join("link")).unwrap();
        let of = |p: &str| project_of(&raw::os_string(root.join(p)));
        assert_ne!(of("main/sub"), of("main"));
        assert_eq!(of("link"), of("main"));
        assert_eq!(project_of(""), "");

        // no second file beside something that is not a regular file
        let mut h = History::new(Some("/dev/null".to_string()));
        h.add("echo x", "/");
        assert_eq!(h.get(0), Some("echo x"));
        assert!(!Path::new("/dev/null.dirs").exists());

        // a long command of several lines is not kept, a long line is
        let mut h = History::new(None);
        h.add(&format!("a\n{}", "b".repeat(MULTILINE_MAX)), "/");
        assert!(h.is_empty());
        h.add(&"b".repeat(MULTILINE_MAX + 1), "/");
        assert_eq!(h.len(), 1);

        // a record that is damaged or has no line in the history file is not used
        let file = raw::os_string(root.join("hist"));
        std::fs::write(&file, "echo kept\n").unwrap();
        // the numbers are FNV-1a 64 of `echo gone` and `echo kept`
        std::fs::write(
            dirs_path(&file),
            "torn\nh\t/p\nh\t/p\tnot-a-number\nz\t/p\tx\nm\t/p\techo\\ngone\n\
             h\t/p\tf248c35a6ef284db\nh\t/p\t2c54e83b32c2d3cc\n",
        )
        .unwrap();
        let mut h = History::new(Some(file));
        h.load();
        assert_eq!((h.len(), h.get(0)), (1, Some("echo kept")));
        h.order("/p");
        assert_eq!(h.entries[0].projects, ["/p"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
