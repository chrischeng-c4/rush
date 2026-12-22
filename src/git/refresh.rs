//! `git status` writes the index back when that saves the next call from reading files
//! again. When it writes, and what, is in docs/issues/014-git-read-commands.md (issue 204).
//!
//! Only the stat values of entries and the checksum change in the bytes of the old file, so
//! the version, the paths and every extension stay as they are.

use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::git::config::{has_executable_hook, EnvView};
use crate::git::index::{FileStat, IndexEntry, IndexFile};
use crate::git::write::IndexLock;
use crate::git::GitRepo;
use crate::tools::Sha1;

/// Whether a command may take a lock that it can do without (`GIT_OPTIONAL_LOCKS`).
/// `None` for a value that git may refuse.
pub fn optional_locks(env: &EnvView) -> Option<bool> {
    let Some(value) = env.get("GIT_OPTIONAL_LOCKS") else {
        return Some(true);
    };
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" | "" => Some(false),
        _ => None,
    }
}

fn clock() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.as_secs() as u32)
}

/// What a status learned about the entries, by their number.
pub struct Refresh {
    /// The second in which the first file was looked at.
    started: u32,
    /// The content is the one of the entry, but the stat values are not.
    stats: Vec<(usize, FileStat, u32)>,
    /// The content is another one, and the stat values may not show it after a write.
    changed: Vec<usize>,
    /// A clean entry is racy only because the index is old.
    racy: bool,
    /// The times, from `started` on, of files whose content was found to be clean.
    recent: Vec<u32>,
}

impl Refresh {
    pub fn new() -> Self {
        Refresh {
            started: clock(),
            stats: Vec::new(),
            changed: Vec::new(),
            racy: false,
            recent: Vec::new(),
        }
    }

    /// The file of entry `i` has the content of the entry. `meta` is from before it was read.
    pub fn clean(&mut self, file: &IndexFile, i: usize, meta: &Metadata) {
        let entry = &file.index.entries[i];
        let stat = FileStat::from(meta);
        let recorded = entry.has_stat(&stat);
        if recorded && !file.index.is_racy(entry) {
            return;
        }
        let times = [stat.mtime_sec, stat.ctime_sec];
        self.recent
            .extend(times.into_iter().filter(|t| *t >= self.started));
        if !recorded {
            self.stats.push((i, stat, meta.dev() as u32));
        } else if times.iter().all(|t| *t < self.started) {
            self.racy = true;
        }
    }

    /// The file of entry `i` has another content.
    pub fn changed(&mut self, file: &IndexFile, i: usize) {
        let entry = &file.index.entries[i];
        if entry.file_size != 0 && file.index.is_racy(entry) {
            self.changed.push(i);
        }
    }

    /// A file can change again in the second in which it was read, and keep its size. While
    /// the index is of the same second, git reads such a file. An index of a later second
    /// would make it trust the values.
    fn may_hide_a_change(&self, index_time: u32) -> bool {
        self.recent.iter().any(|t| *t < index_time)
    }

    /// Writes the index if that helps. Not to get the lock is no error. `None`: git does more
    /// than this when it writes here, so the command is for git.
    pub fn write(self, repo: &GitRepo, file: &IndexFile, allowed: bool) -> Option<()> {
        if !allowed || !(self.racy || !self.stats.is_empty() || !self.changed.is_empty()) {
            return Some(());
        }
        if repo.config.has_hooks_path
            || repo.config.entries.contains_key("core.sharedrepository")
            || has_executable_hook(&repo.common_dir, &["post-index-change"])
            || !file.is_plain_file(&repo.git_dir)
        {
            return None;
        }
        if let Some(data) = self.new_data(file) {
            self.replace(repo, file, &data);
        }
        Some(())
    }

    /// The bytes to write. `None` if the old file is damaged: a new checksum would hide it.
    fn new_data(&self, file: &IndexFile) -> Option<Vec<u8>> {
        let mut data = file.data.clone();
        let end = data.len().checked_sub(20)?;
        let sum = |data: &[u8]| {
            let mut h = Sha1::new();
            h.update(data);
            h.finish_bytes()
        };
        // `index.skipHash` leaves zeros
        let hashed = data[end..] != [0; 20];
        if hashed && data[end..] != sum(&data[..end]) {
            return None;
        }
        for (i, stat, dev) in &self.stats {
            IndexEntry::put_stat(&mut data[file.starts[*i]..], stat, *dev);
        }
        for i in &self.changed {
            IndexEntry::put_size(&mut data[file.starts[*i]..], 0);
        }
        if hashed {
            let new = sum(&data[..end]);
            data[end..].copy_from_slice(&new);
        }
        Some(data)
    }

    /// Any failure leaves the old index: the output of the status does not depend on it.
    fn replace(&self, repo: &GitRepo, file: &IndexFile, data: &[u8]) {
        // before the lock, so that the lock is removed first
        let _signals = HeldSignals::new();
        let Ok(mut lock) = IndexLock::acquire(&repo.git_dir) else {
            return;
        };
        if !file.is_current(&repo.git_dir) {
            return;
        }
        let before = clock();
        let Ok(meta) = lock.write(data) else {
            return;
        };
        let time = meta.mtime() as u32;
        // the times of the files are from the file system, `started` is from the clock
        let same_clock = (before..=clock()).contains(&time);
        if same_clock && !self.may_hide_a_change(time) {
            let _ = lock.finish();
        }
    }
}

/// Holds back the signals that would end rush and leave the lock behind.
struct HeldSignals(libc::sigset_t);

impl HeldSignals {
    fn new() -> Self {
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            let mut old: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [
                libc::SIGINT,
                libc::SIGTERM,
                libc::SIGHUP,
                libc::SIGQUIT,
                libc::SIGPIPE,
            ] {
                libc::sigaddset(&mut set, signal);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut old);
            HeldSignals(old)
        }
    }
}

impl Drop for HeldSignals {
    fn drop(&mut self) {
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_in_the_second_of_the_check_is_not_hidden() {
        let with = |recent: &[u32]| Refresh {
            started: 100,
            stats: Vec::new(),
            changed: Vec::new(),
            racy: false,
            recent: recent.to_vec(),
        };
        // the index is of the same second as the file: git reads the file
        assert!(!with(&[100]).may_hide_a_change(100));
        // the file may have changed after the check, still in second 100
        assert!(with(&[100]).may_hide_a_change(101));
        assert!(with(&[500, 100]).may_hide_a_change(101));
        // newer than the index
        assert!(!with(&[500]).may_hide_a_change(101));
        assert!(!with(&[]).may_hide_a_change(101));
    }

    #[test]
    fn optional_locks_values() {
        let value = |v: &str| {
            let temp = [("GIT_OPTIONAL_LOCKS".to_string(), v.to_string())];
            optional_locks(&EnvView {
                exported: &[],
                temp: &temp,
            })
        };
        for v in ["1", "true", "YES", "on"] {
            assert_eq!(value(v), Some(true), "{v}");
        }
        for v in ["0", "false", "No", "off", ""] {
            assert_eq!(value(v), Some(false), "{v:?}");
        }
        assert_eq!(value("junk"), None);
    }
}
