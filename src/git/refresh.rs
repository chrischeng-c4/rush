//! `git status` writes the index back when that saves the next call from reading files
//! again. When it writes, and what, is in docs/issues/014-git-read-commands.md (issue 204).
//!
//! Only the stat values of entries and the checksum change in the bytes of the old file, so
//! the version, the paths and every extension stay as they are.

use std::fs::Metadata;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::git::config::{has_executable_hook, EnvView};
use crate::git::fallback::gate;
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

fn may_write(dir: &Path) -> bool {
    std::ffi::CString::new(dir.as_os_str().as_bytes())
        .is_ok_and(|dir| unsafe { libc::access(dir.as_ptr(), libc::W_OK) == 0 })
}

/// What a status learned about the entries, by their number.
pub struct Refresh {
    /// The second in which the first file was looked at.
    started: u32,
    /// The content is the one of the entry, but the stat values are not.
    stats: Vec<(usize, FileStat, u32)>,
    /// The content is another one, and git would not see it in the stat values after a write.
    changed: Vec<usize>,
    /// A clean entry is racy only because the index is old.
    racy: bool,
    /// Git would write too. It compares whole seconds, so it writes less often than rush.
    git_writes: bool,
    /// The modification times that git must not take as older than the index: of clean files
    /// that changed in the second `started` or later, and of changed files that may get the
    /// recorded values back.
    recent: Vec<u32>,
}

impl Refresh {
    pub fn new() -> Self {
        Refresh {
            started: clock(),
            stats: Vec::new(),
            changed: Vec::new(),
            racy: false,
            git_writes: false,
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
        let settled = stat.mtime_sec.max(stat.ctime_sec) < self.started;
        if !settled {
            self.recent.push(stat.mtime_sec);
        }
        if !recorded {
            self.stats.push((i, stat, meta.dev() as u32));
        } else if settled {
            self.racy = true;
        }
        self.git_writes |=
            !entry.has_stat_in_seconds(&stat) || (settled && file.index.is_racy_for_git(entry));
    }

    /// The file of entry `i` has another content.
    pub fn changed(&mut self, file: &IndexFile, i: usize, meta: &Metadata) {
        let entry = &file.index.entries[i];
        if entry.file_size != 0
            && file.index.is_racy(entry)
            && entry.has_stat_in_seconds(&FileStat::from(meta))
        {
            self.changed.push(i);
            self.git_writes |= file.index.is_racy_for_git(entry);
        } else if entry.ctime_sec >= self.started && file.index.is_racy(entry) {
            // it can still get the recorded size back in the recorded second
            self.recent.push(entry.mtime_sec);
        }
    }

    /// A file can change again in the second in which it was read, and keep its size. While
    /// its modification time is not older than the index, git reads it. An index of a later
    /// second would make git trust the values.
    fn may_hide_a_change(&self, index_time: u32) -> bool {
        self.recent.iter().any(|mtime| *mtime < index_time)
    }

    /// Whether an index with this time may replace the old one. The times of files are from
    /// the file system and `started` is from the clock, so the two must agree: the clock said
    /// `before` and `after` around the write.
    fn is_safe(&self, index_time: u32, before: u32, after: u32) -> bool {
        (before..=after).contains(&index_time) && !self.may_hide_a_change(index_time)
    }

    /// Writes the index if that helps. Not to get the lock is no error. `None`: git does more
    /// than this when it writes here, so the command is for git.
    pub fn write(self, repo: &GitRepo, file: &IndexFile, allowed: bool) -> Option<()> {
        if !allowed || !(self.racy || !self.stats.is_empty() || !self.changed.is_empty()) {
            return Some(());
        }
        if file.index.has_untracked_cache
            || gate(repo.config.has_hooks_path, "config-hooks-path")
            || gate(
                repo.config.entries.contains_key("core.sharedrepository"),
                "config-shared",
            )
            || gate(
                repo.config.has_hook_config
                    || has_executable_hook(&repo.common_dir, &["post-index-change"]),
                "hook",
            )
            || !file.is_plain_file(&repo.git_dir)
        {
            // if git does not write, the next status would be given to it again
            let git_writes = self.git_writes && may_write(&repo.git_dir);
            return (!git_writes).then_some(());
        }
        if let Some(data) = self.new_data(file) {
            self.replace(&repo.git_dir, file, &data);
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
    fn replace(&self, git_dir: &Path, file: &IndexFile, data: &[u8]) {
        // the time of the new index is not older than this
        if self.may_hide_a_change(clock()) {
            return;
        }
        // before the lock, so that the lock is removed first
        let _signals = HeldSignals::new();
        let Ok(mut lock) = IndexLock::acquire(git_dir) else {
            return;
        };
        if !file.is_current(git_dir) {
            return;
        }
        let before = clock();
        let Ok(meta) = lock.write(data) else {
            return;
        };
        if self.is_safe(meta.mtime() as u32, before, clock()) {
            let _ = lock.finish();
        }
    }
}

/// Holds back the signals that would end or stop rush and leave the lock behind. A fault of
/// rush itself is not held back.
struct HeldSignals(libc::sigset_t);

impl HeldSignals {
    fn new() -> Self {
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            let mut old: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut set);
            for fault in [
                libc::SIGSEGV,
                libc::SIGBUS,
                libc::SIGILL,
                libc::SIGFPE,
                libc::SIGTRAP,
                libc::SIGABRT,
            ] {
                libc::sigdelset(&mut set, fault);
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
    use crate::git::objects::Oid;

    fn with(recent: &[u32]) -> Refresh {
        Refresh {
            recent: recent.to_vec(),
            ..Refresh::new()
        }
    }

    #[test]
    fn only_the_index_that_was_read_is_replaced_and_only_when_it_is_safe() {
        let dir = std::env::temp_dir().join(format!("rush-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let index = dir.join("index");
        let old = crate::git::index::GitIndex::default().serialize_v2();
        std::fs::write(&index, &old).unwrap();
        let file = IndexFile::load(&dir).unwrap();
        // `replace` writes what it gets
        let written = |refresh: Refresh, file: &IndexFile| {
            refresh.replace(&dir, file, b"new");
            assert!(!dir.join("index.lock").exists());
            std::fs::read(&index).unwrap() == b"new"
        };

        // read in a past second, and maybe changed after that
        assert!(!written(with(&[clock() - 3]), &file));
        // another process wrote the index, with the same bytes
        std::fs::write(dir.join("other"), &old).unwrap();
        std::fs::rename(dir.join("other"), &index).unwrap();
        assert!(!written(with(&[]), &file));
        // another process has the lock
        let file = IndexFile::load(&dir).unwrap();
        std::fs::write(dir.join("index.lock"), "").unwrap();
        with(&[]).replace(&dir, &file, b"new");
        assert!(dir.join("index.lock").exists());
        assert!(std::fs::read(&index).unwrap() == old);
        std::fs::remove_file(dir.join("index.lock")).unwrap();

        assert!(written(with(&[]), &file));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_change_in_the_second_of_the_check_is_not_hidden() {
        // the index is of the same second as the file: git reads the file
        assert!(with(&[100]).is_safe(100, 100, 100));
        // the file may have changed after the check, still in second 100
        assert!(!with(&[100]).is_safe(101, 101, 101));
        assert!(!with(&[500, 100]).is_safe(101, 101, 101));
        // newer than the index
        assert!(with(&[500]).is_safe(101, 101, 101));
        assert!(with(&[]).is_safe(101, 100, 102));
        // the file system has another time than the clock
        assert!(!with(&[]).is_safe(99, 100, 102));
        assert!(!with(&[]).is_safe(103, 100, 102));
    }

    /// An old modification time that was set just now: the change time tells it.
    #[test]
    fn a_restored_time_counts_as_recent() {
        let path = std::env::temp_dir().join(format!("rush-refresh-time-{}", std::process::id()));
        let mut refresh = Refresh::new();
        std::fs::write(&path, "x").unwrap();
        let old = UNIX_EPOCH + std::time::Duration::from_secs(1000);
        let times = std::fs::FileTimes::new().set_modified(old);
        let f = std::fs::File::open(&path).unwrap();
        f.set_times(times).unwrap();
        let meta = f.metadata().unwrap();
        std::fs::remove_file(&path).unwrap();

        let mut index = crate::git::index::GitIndex::default();
        index.entries.push(
            crate::git::write::build_index_entry(b"x".to_vec(), &meta, Oid([0; 20])).unwrap(),
        );
        index.entries[0].ino ^= 1;
        let file = IndexFile::for_test(index);
        refresh.clean(&file, 0, &meta);
        assert_eq!(refresh.recent, [1000]);
        let now = clock();
        assert!(!refresh.is_safe(now, now, now));
    }

    /// A file that looks changed can get its old size back in the same second.
    #[test]
    fn a_changed_file_that_may_change_back_counts_as_recent() {
        let path = std::env::temp_dir().join(format!("rush-refresh-back-{}", std::process::id()));
        let mut refresh = Refresh::new();
        std::fs::write(&path, "x").unwrap();
        let added = std::fs::metadata(&path).unwrap();
        std::fs::write(&path, "longer").unwrap();
        let now = std::fs::metadata(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        let mut index = crate::git::index::GitIndex::default();
        for name in [b"a", b"b"] {
            index.entries.push(
                crate::git::write::build_index_entry(name.to_vec(), &added, Oid([0; 20])).unwrap(),
            );
        }
        // this one was added long ago, and a file cannot get such a change time again
        index.entries[1].ctime_sec -= 100;
        let added = index.entries[0].mtime_sec;
        let file = IndexFile::for_test(index);
        refresh.changed(&file, 1, &now);
        assert!(refresh.recent.is_empty());
        refresh.changed(&file, 0, &now);
        assert_eq!(refresh.recent, [added]);
        assert!(refresh.changed.is_empty());
    }

    #[test]
    fn no_lock_is_taken_for_a_write_that_is_not_safe() {
        let dir = std::env::temp_dir().join(format!("rush-refresh-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = crate::git::index::GitIndex::default().serialize_v2();
        std::fs::write(dir.join("index"), old).unwrap();
        let file = IndexFile::load(&dir).unwrap();
        // to make and remove a lock changes the time of the folder
        let time = UNIX_EPOCH + std::time::Duration::from_secs(1000);
        let times = std::fs::FileTimes::new().set_modified(time);
        std::fs::File::open(&dir).unwrap().set_times(times).unwrap();
        with(&[clock() - 3]).replace(&dir, &file, b"new");
        let after = std::fs::metadata(&dir).unwrap().mtime();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(after, 1000);
    }

    #[test]
    fn signals_wait_until_the_lock_is_gone() {
        let blocked = |signal| unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut set);
            libc::sigismember(&set, signal) == 1
        };
        let list = [
            libc::SIGINT,
            libc::SIGTERM,
            libc::SIGHUP,
            libc::SIGQUIT,
            libc::SIGPIPE,
            libc::SIGALRM,
            libc::SIGUSR1,
            libc::SIGTSTP,
        ];
        let held = HeldSignals::new();
        assert!(list.iter().all(|s| blocked(*s)));
        assert!(!blocked(libc::SIGSEGV));
        drop(held);
        assert!(!list.iter().any(|s| blocked(*s)));
    }

    #[test]
    fn optional_locks_values() {
        let value = |v: &str| {
            let temp = [("GIT_OPTIONAL_LOCKS".to_string(), v.to_string())];
            optional_locks(&EnvView {
                exported: &[],
                temp: &temp,
                git_program: None,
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
