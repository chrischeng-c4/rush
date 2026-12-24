//! `git switch <branch>`. It does all of the switch, or the work tree, the index and `HEAD` stay
//! as they are. The design is in docs/issues/015-git-writes-and-network.md (issue 48).

use std::fs;
use std::io::{Error, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::SystemTime;

use super::*;
use crate::fs_tools::atomic_move_no_overwrite;
use crate::git::lock::HeldSignals;
use crate::{raw, sys};

/// Called before each step that changes something. A test can fail it, or act there.
#[cfg(not(test))]
fn hook_step(_name: &str, _path: &str) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
use hook::step as hook_step;

/// A path that is not the same in both branches.
struct Change {
    path: String,
    /// The file on disk, which has the committed content. `None`: nothing is there.
    old: Option<Metadata>,
    /// `None`: the target branch does not have the path.
    new: Option<(u32, Oid)>,
}

pub(super) fn switch_existing_branch(
    repo: &GitRepo,
    target_branch: &str,
    quiet: bool,
    env: &EnvView,
) -> Option<GitExecResult> {
    if is_for_git(repo, env) || !is_valid_branch_name(target_branch) {
        return None;
    }
    let target_ref = format!("refs/heads/{target_branch}");
    let target_oid = repo.store.resolve_ref(&target_ref).ok()??;
    // git warns about another ref with the name
    if is_more_than_a_branch(&repo.store, target_branch)
        || repo.git_dir.join(target_branch).exists()
        || repo.common_dir.join(target_branch).exists()
    {
        return None;
    }
    let wt = repo.work_tree.as_ref()?;
    // git finds a name for the reflog when there is none
    let identity = resolve_identity(repo, env, false)?;
    // git prints how far the branch is from its upstream
    let has_upstream = |key: &str| {
        let key = format!("branch.{target_branch}.{key}");
        repo.config.get(&key).is_some()
    };
    if !quiet && (has_upstream("merge") || has_upstream("remote")) {
        return None;
    }

    // HEAD and the index are read under the lock. It is held until all is done or put back.
    let index_lock = match IndexLock::acquire(&repo.git_dir) {
        Ok(lock) => lock,
        Err(LockErr::AlreadyExists) => return index_lock_conflict_result(repo),
        Err(LockErr::Other) => return None,
    };
    let HeadRef::Symbolic(cur_ref) = repo.store.read_head().ok()? else {
        return None;
    };
    if cur_ref != target_ref && branch_checked_out_somewhere(repo, &target_ref) {
        return None;
    }
    let cur_oid = repo.store.resolve_ref(&cur_ref).ok()??;
    let index = GitIndex::load(&repo.git_dir).ok()?;
    if index.has_conflicts
        || index.has_sparse_or_split
        || index.has_intent_to_add
        || index.has_assume_valid
        || index.version == 4
    {
        return None;
    }
    let changes = find_changes(repo, wt, &index, &cur_oid, &target_oid)?;

    let mut head_lock = match LockFile::create(&repo.git_dir.join("HEAD.lock")) {
        Ok(lock) => Some(lock),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return head_lock_conflict_result(repo),
        Err(_) => return None,
    };
    // only the lock of HEAD keeps `git symbolic-ref` away
    if !matches!(repo.store.read_head(), Ok(HeadRef::Symbolic(r)) if r == cur_ref) {
        return None;
    }
    // After the locks, so that it is dropped first: a signal that waited then removes them.
    let mut work = Work::new(repo, wt, index_lock.time().ok()?);
    let done = catch_unwind(AssertUnwindSafe(|| {
        let staged = work.stage_files(&changes)?;
        let entries = work.move_files(&changes, &staged)?;
        work.commit(&changes, &index, entries, &mut head_lock, &target_ref)?;
        Ok(())
    }));
    // after a panic too: git must not run once something has changed
    let why = match done {
        Ok(Ok(())) => None,
        Ok(Err(Stop::LeaveToGit)) => return None,
        Ok(Err(Stop::Failed(why))) => Some(why),
        Err(_) => Some("a fault in rush".to_string()),
    };
    if let Some(why) = why {
        let left = work.put_back();
        let mut message = format!("fatal: cannot switch to '{target_branch}': {why}\n");
        if left.is_empty() {
            message += "The switch was undone.\n";
        } else {
            message += "These files could not be put back:\n";
            for line in &left {
                let _ = writeln!(message, "\t{line}");
            }
            if work.signals.will_end_rush() {
                // rush can end before it prints the result
                let _ = std::io::stderr().write_all(message.as_bytes());
                message.clear();
            }
        }
        return err_res(128, Vec::new(), message.into_bytes());
    }

    let cur_branch = cur_ref.strip_prefix("refs/heads/").unwrap_or(&cur_ref);
    let (name, email, time, zone) = identity;
    append_reflog(
        repo,
        &repo.git_dir.join("logs/HEAD"),
        cur_oid,
        target_oid,
        &name,
        &email,
        time,
        &zone,
        &format!("checkout: moving from {cur_branch} to {target_branch}"),
    );
    let stderr = match (quiet, cur_ref == target_ref) {
        (true, _) => String::new(),
        (_, true) => format!("Already on '{target_branch}'\n"),
        _ => format!("Switched to branch '{target_branch}'\n"),
    };
    ok_res(Vec::new(), stderr.into_bytes())
}

/// Settings and files that change what git does in a switch, also to a new branch.
pub(super) fn is_for_git(repo: &GitRepo, env: &EnvView) -> bool {
    const HOOKS: &[&str] = &[
        "post-checkout",
        "post-index-change",
        "reference-transaction",
    ];
    // git removes these: the next commit would use an old message
    const OF_A_MERGE: &[&str] = &[
        "SQUASH_MSG",
        "MERGE_MSG",
        "MERGE_MODE",
        "MERGE_RR",
        "AUTO_MERGE",
    ];
    let config = &repo.config;
    let has_config_hook = || config.entries.keys().any(|key| key.starts_with("hook."));
    let is_sparse = config
        .get("core.sparsecheckout")
        .is_some_and(|value| parse_bool(value) != Some(false));
    let has_global_attributes =
        || default_excludes_file(env).is_none_or(|f| f.with_file_name("attributes").exists());
    if has_write_config_hazards(repo)
        || gate(config.has_hooks_path, "config-hooks-path")
        || gate(
            has_executable_hook(&repo.common_dir, HOOKS) || has_config_hook(),
            "hook",
        )
        || gate(
            config.entries.contains_key("core.sharedrepository"),
            "config-shared",
        )
        || gate(has_global_attributes(), "attributes")
    {
        return true;
    }
    stage("state");
    let log = repo.git_dir.join("logs/HEAD");
    is_sparse
        || has_in_progress_state(&repo.git_dir)
        || OF_A_MERGE.iter().any(|f| repo.git_dir.join(f).exists())
        || !matches!(repo.store.list_refs("refs/replace/"), Ok(refs) if refs.is_empty())
        || (log.exists() && !has_access(&log, libc::W_OK))
}

fn head_lock_conflict_result(repo: &GitRepo) -> Option<GitExecResult> {
    let msg = format!(
        "error: cannot lock ref 'HEAD': Unable to create '{}': File exists.\n\nAnother git process seems to be running in this repository, or the lock file may be stale\nfatal: unable to update HEAD\n",
        repo.display_git_dir.join("HEAD.lock").display()
    );
    err_res(128, Vec::new(), msg.into_bytes())
}

// ===========================================================================
// What changes, and whether rush can do it
// ===========================================================================

/// The changes between the branches. `None`: the work tree or the index is not the one of
/// `cur`, or a change is one that git must do.
fn find_changes(
    repo: &GitRepo,
    wt: &Path,
    index: &GitIndex,
    cur: &Oid,
    target: &Oid,
) -> Option<Vec<Change>> {
    let cur = repo.store.resolve_tree(cur).ok()?;
    let target = repo.store.resolve_tree(target).ok()?;
    let cur_files = repo.store.flatten_tree(&cur).ok()?;
    let target_files = if cur == target {
        cur_files.clone()
    } else {
        let files = repo.store.flatten_tree(&target).ok()?;
        let is_plain = |mode: u32| mode == 0o100644 || mode == 0o100755;
        if !cur_files
            .values()
            .chain(files.values())
            .all(|f| is_plain(f.0))
        {
            return None;
        }
        files
    };
    if index.entries.len() != cur_files.len() {
        return None;
    }

    let mut changes = Vec::new();
    for e in &index.entries {
        let entry = (e.mode, e.oid);
        if cur_files.get(&e.path) != Some(&entry) {
            return None;
        }
        let new = target_files.get(&e.path).copied();
        if new != Some(entry) {
            let path = String::from_utf8(e.path.clone()).ok()?;
            // from before the content is read
            let old = Some(fs::symlink_metadata(wt.join(&path)).ok()?);
            changes.push(Change { path, old, new });
        }
        if worktree_status_for_entry(wt, index, e)? != b' ' {
            return None;
        }
    }
    for (path, new) in &target_files {
        if !cur_files.contains_key(path) {
            changes.push(Change {
                path: String::from_utf8(path.clone()).ok()?,
                old: None,
                new: Some(*new),
            });
        }
    }

    // also the files that are not tracked, in the folders of the changes
    let mut attributes: HashSet<Vec<u8>> = HashSet::new();
    for change in &changes {
        for (end, _) in change.path.match_indices('/') {
            attributes.insert([&change.path.as_bytes()[..end], b"/.gitattributes"].concat());
        }
    }
    let tracked = index.entries.iter().map(|e| e.path.as_slice());
    let paths: Vec<&[u8]> = tracked
        .chain(attributes.iter().map(Vec::as_slice))
        .collect();
    if gate(
        has_risky_gitattributes(Some(wt), &repo.common_dir, &paths),
        "attributes",
    ) {
        return None;
    }

    let dev = fs::metadata(&repo.git_dir).ok()?.dev();
    let mut dirs = HashSet::new();
    for change in &changes {
        let full = wt.join(&change.path);
        if gate(full.ends_with(".gitattributes"), "attributes") {
            return None;
        }
        let is_free = match &change.old {
            Some(old) => old.is_file() && old.dev() == dev && !is_locked(old),
            // an untracked file, a folder or a link, and also one that git ignores
            None => is_absent(&full),
        };
        if !is_free
            || !leading_dirs_are_real(wt, &change.path)
            || !dir_takes_changes(&full, dev, &mut dirs)
        {
            return None;
        }
    }
    (!names_collide(&changes)).then_some(changes)
}

fn is_absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

/// Whether a flag such as `uchg` keeps the file from being moved.
#[cfg(target_os = "macos")]
fn is_locked(meta: &Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    let flags = libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND;
    meta.st_flags() & flags != 0
}

#[cfg(not(target_os = "macos"))]
fn is_locked(_meta: &Metadata) -> bool {
    false
}

/// Whether files can be moved in and out of the folder of `file`, or of the first one above it
/// that is there. `seen` has the folders for which this is known.
fn dir_takes_changes(file: &Path, dev: u64, seen: &mut HashSet<PathBuf>) -> bool {
    for dir in file.ancestors().skip(1) {
        if seen.contains(dir) {
            return true;
        }
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                let ok = meta.dev() == dev
                    && !is_locked(&meta)
                    && has_access(dir, libc::W_OK | libc::X_OK);
                if ok {
                    seen.insert(dir.to_path_buf());
                }
                return ok;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    false
}

fn has_access(path: &Path, how: libc::c_int) -> bool {
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), how) == 0 })
}

/// Whether two names can be one file where `A` and `a` are the same.
fn names_collide(changes: &[Change]) -> bool {
    let names: Vec<String> = changes.iter().map(|c| c.path.to_lowercase()).collect();
    let mut files = HashSet::new();
    if !names.iter().all(|name| files.insert(name.as_str())) {
        return true;
    }
    // a file in one branch cannot be a folder in the same one, so only another case is left
    names.iter().any(|name| {
        name.match_indices('/')
            .any(|(end, _)| files.contains(&name[..end]))
    })
}

// ===========================================================================
// The switch, with a way back
// ===========================================================================

enum Stop {
    /// Only while nothing has changed.
    LeaveToGit,
    Failed(String),
}

impl From<String> for Stop {
    fn from(why: String) -> Self {
        Stop::Failed(why)
    }
}

/// Which file it is, and in which state. A rename does not change these values.
type FileId = (u64, u64, u32, u64, i64, i64);

fn file_id(m: &Metadata) -> FileId {
    (
        m.dev(),
        m.ino(),
        m.mode(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
    )
}

/// How to undo a step.
enum Undo {
    /// The file that was at `path` is at `kept`.
    Moved {
        path: PathBuf,
        kept: PathBuf,
    },
    Placed {
        path: PathBuf,
        id: FileId,
    },
    MadeDir(PathBuf),
    RemovedDir(PathBuf, u32),
    /// The old index is at this path.
    Index(PathBuf),
}

/// A switch that is not finished. When it is dropped, it goes back.
struct Work<'a> {
    repo: &'a GitRepo,
    wt: &'a Path,
    /// A folder in the git directory: first for the new files, then for the old ones.
    stage: PathBuf,
    has_stage: bool,
    /// When the index lock was taken.
    started: SystemTime,
    undo: Vec<Undo>,
    /// Dropped last: then a signal that waited ends rush.
    signals: HeldSignals,
}

impl Drop for Work<'_> {
    fn drop(&mut self) {
        // nothing is left to undo, unless there was a panic
        self.put_back();
        if self.has_stage {
            let _ = fs::remove_dir_all(&self.stage);
        }
    }
}

fn failed(path: impl AsRef<Path>, e: &Error) -> String {
    let why = e
        .raw_os_error()
        .map_or_else(|| e.to_string(), sys::strerror);
    format!("{}: {why}", path.as_ref().display())
}

/// Fails if something is at `to`.
fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
    atomic_move_no_overwrite(&raw::os_string(from), to).map_err(Error::from_raw_os_error)
}

impl<'a> Work<'a> {
    fn new(repo: &'a GitRepo, wt: &'a Path, started: SystemTime) -> Self {
        // a switch that was killed can have left files, and a process number comes back
        let pid = std::process::id();
        let mut stage = repo.git_dir.join(format!("rush-switch-{pid}"));
        for n in 1.. {
            if is_absent(&stage) {
                break;
            }
            stage.set_file_name(format!("rush-switch-{pid}-{n}"));
        }
        Work {
            repo,
            wt,
            stage,
            has_stage: false,
            started,
            undo: Vec::new(),
            signals: HeldSignals::new(),
        }
    }

    /// Before each step: stops if a signal is about to end rush.
    fn step(&self, name: &str, path: &str) -> Result<(), String> {
        hook_step(name, path).map_err(|e| failed(path, &e))?;
        if self.signals.will_end_rush() {
            return Err("interrupted".into());
        }
        Ok(())
    }

    fn new_file(&self, i: usize) -> PathBuf {
        self.stage.join(format!("new-{i}"))
    }

    /// Writes the content of all new files next to the index. The result has a value for each
    /// change. Nothing in the work tree changes here.
    fn stage_files(&mut self, changes: &[Change]) -> Result<Vec<Option<FileId>>, Stop> {
        if changes.is_empty() {
            return Ok(Vec::new());
        }
        let io = |e: Error| Stop::Failed(failed(&self.stage, &e));
        self.step("stage", "")?;
        fs::create_dir(&self.stage).map_err(io)?;
        self.has_stage = true;
        // not every file system can link, or rename without overwriting
        let old_index = self.stage.join("index");
        fs::hard_link(self.repo.git_dir.join("index"), self.stage.join("probe"))
            .and_then(|()| move_new(&self.stage.join("probe"), &old_index))
            .map_err(|_| Stop::LeaveToGit)?;
        let mut staged = Vec::with_capacity(changes.len());
        for (i, change) in changes.iter().enumerate() {
            let Some((mode, oid)) = change.new else {
                staged.push(None);
                continue;
            };
            self.step("write", &change.path)?;
            let object = self.repo.store.read_object(&oid);
            let object = object.map_err(|_| Stop::LeaveToGit)?;
            if object.kind != ObjType::Blob {
                return Err(Stop::LeaveToGit);
            }
            let path = self.new_file(i);
            let id = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(if mode == 0o100755 { 0o777 } else { 0o666 })
                .open(&path)
                .and_then(|mut file| {
                    file.write_all(&object.data)?;
                    file.metadata()
                })
                .map_err(|e| Stop::Failed(failed(&path, &e)))?;
            staged.push(Some(file_id(&id)));
        }
        Ok(staged)
    }

    /// Takes the old files away and puts the new ones in place. The result has the index
    /// entries of the new files.
    fn move_files(
        &mut self,
        changes: &[Change],
        staged: &[Option<FileId>],
    ) -> Result<Vec<IndexEntry>, String> {
        // first, so that a folder `D` is gone before `d` is made
        for (i, change) in changes.iter().enumerate() {
            if change.new.is_none() {
                self.take_away(i, change)?;
                self.remove_empty_dirs(&change.path)?;
            }
        }
        let mut entries = Vec::new();
        for (i, change) in changes.iter().enumerate() {
            if let (Some((mode, oid)), Some(id)) = (change.new, staged[i]) {
                self.take_away(i, change)?;
                let meta = self.place(i, &change.path, id)?;
                let path = change.path.clone().into_bytes();
                let mut entry = build_index_entry(path, &meta, oid)
                    .map_err(|()| format!("{}: not a regular file", change.path))?;
                entry.mode = mode;
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    /// A folder can become a link after the check.
    fn check_dirs(&self, rel: &str) -> Result<(), String> {
        if leading_dirs_are_real(self.wt, rel) {
            return Ok(());
        }
        Err(format!("{rel}: a folder above it was replaced"))
    }

    fn take_away(&mut self, i: usize, change: &Change) -> Result<(), String> {
        let (rel, Some(old)) = (&change.path, &change.old) else {
            return Ok(());
        };
        self.step("remove", rel)?;
        self.check_dirs(rel)?;
        let (path, kept) = (self.wt.join(rel), self.stage.join(format!("old-{i}")));
        move_new(&path, &kept).map_err(|e| failed(rel, &e))?;
        let now = fs::symlink_metadata(&kept);
        self.undo.push(Undo::Moved { path, kept });
        // it can have changed until it was moved
        if file_id(&now.map_err(|e| failed(rel, &e))?) != file_id(old) {
            return Err(format!("{rel}: another program changed it"));
        }
        Ok(())
    }

    /// Removes the folders above `rel` that are empty now, but not the current folder.
    fn remove_empty_dirs(&mut self, rel: &str) -> Result<(), String> {
        let mut dir = self.wt.join(rel);
        while dir.pop() && dir != self.wt && !self.repo.cwd.starts_with(&dir) {
            let name = dir.strip_prefix(self.wt).unwrap_or(&dir);
            self.step("rmdir", &name.to_string_lossy())?;
            let Ok(meta) = fs::symlink_metadata(&dir) else {
                break;
            };
            if fs::remove_dir(&dir).is_err() {
                break;
            }
            self.undo.push(Undo::RemovedDir(dir.clone(), meta.mode()));
        }
        Ok(())
    }

    fn place(&mut self, i: usize, rel: &str, id: FileId) -> Result<Metadata, String> {
        self.check_dirs(rel)?;
        for (end, _) in rel.match_indices('/') {
            let dir = self.wt.join(&rel[..end]);
            if is_absent(&dir) {
                self.step("mkdir", &rel[..end])?;
                fs::create_dir(&dir).map_err(|e| failed(&rel[..end], &e))?;
                self.undo.push(Undo::MadeDir(dir));
            }
        }
        self.step("place", rel)?;
        self.check_dirs(rel)?;
        let path = self.wt.join(rel);
        move_new(&self.new_file(i), &path).map_err(|e| failed(rel, &e))?;
        self.undo.push(Undo::Placed {
            path: path.clone(),
            id,
        });
        let meta = fs::symlink_metadata(&path).map_err(|e| failed(rel, &e))?;
        if file_id(&meta) != id {
            return Err(format!("{rel}: another program changed it"));
        }
        Ok(meta)
    }

    /// Replaces the index, if there are changes, and then HEAD.
    fn commit(
        &mut self,
        changes: &[Change],
        index: &GitIndex,
        mut entries: Vec<IndexEntry>,
        head_lock: &mut Option<LockFile>,
        target_ref: &str,
    ) -> Result<(), String> {
        if !changes.is_empty() {
            let changed: HashSet<&[u8]> = changes.iter().map(|c| c.path.as_bytes()).collect();
            let kept = index.entries.iter();
            entries.extend(kept.filter(|e| !changed.contains(&*e.path)).cloned());
            let data = GitIndex {
                version: 2,
                entries,
                ..Default::default()
            }
            .serialize_v2();
            self.step("index", "index")?;
            // not through the lock file: the lock must stay until HEAD is written
            let (new, path) = (
                self.stage.join("new-index"),
                self.repo.git_dir.join("index"),
            );
            fs::File::create_new(&new)
                .and_then(|mut file| {
                    file.write_all(&data)?;
                    // Git compares the content of a file that is not older than the index. With
                    // this time it does so for all that changed since the check.
                    file.set_modified(self.started)
                })
                .and_then(|()| fs::rename(&new, &path))
                .map_err(|e| failed("index", &e))?;
            self.undo.push(Undo::Index(self.stage.join("index")));
        }
        self.step("head", "HEAD")?;
        let lock = head_lock.take().ok_or("HEAD: not locked")?;
        lock.write(format!("ref: {target_ref}\n").as_bytes())
            .and_then(|()| lock.rename(&self.repo.git_dir.join("HEAD")))
            .map_err(|e| failed("HEAD", &e))?;
        self.undo.clear();
        Ok(())
    }

    /// Whether no folder above the path was replaced by a link since the step.
    fn is_inside(&self, path: &Path) -> bool {
        let rel = path.strip_prefix(self.wt).ok().and_then(Path::to_str);
        rel.is_some_and(|rel| leading_dirs_are_real(self.wt, rel))
    }

    /// Undoes the steps, the last one first. The result says which files could not be put back.
    fn put_back(&mut self) -> Vec<String> {
        let mut left = Vec::new();
        let is_in =
            |path: &Path, kept: &Path| format!("{} is in {}", path.display(), kept.display());
        while let Some(undo) = self.undo.pop() {
            // only to look: an error does not stop this
            let _ = hook_step("undo", "");
            match undo {
                Undo::Moved { path, kept } => {
                    if !self.is_inside(&path) || move_new(&kept, &path).is_err() {
                        left.push(is_in(&path, &kept));
                    }
                }
                Undo::Placed { path, id } => {
                    // away first: another program can change it until then
                    let gone = self.stage.join(format!("undone-{}", self.undo.len()));
                    if !self.is_inside(&path) || move_new(&path, &gone).is_err() {
                        if !is_absent(&path) {
                            left.push(format!("{} was added and is still there", path.display()));
                        }
                        continue;
                    }
                    if fs::symlink_metadata(&gone).is_ok_and(|now| file_id(&now) == id) {
                        let _ = fs::remove_file(&gone);
                    } else if move_new(&gone, &path).is_err() {
                        left.push(is_in(&path, &gone));
                    }
                }
                Undo::MadeDir(dir) | Undo::RemovedDir(dir, _) if !self.is_inside(&dir) => {}
                Undo::MadeDir(dir) => {
                    let _ = fs::remove_dir(&dir);
                }
                Undo::RemovedDir(dir, mode) => {
                    if fs::DirBuilder::new().mode(0o700).create(&dir).is_ok() {
                        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(mode));
                    }
                }
                Undo::Index(kept) => {
                    let index = self.repo.git_dir.join("index");
                    if fs::rename(&kept, &index).is_err() {
                        left.push(is_in(&index, &kept));
                    }
                }
            }
        }
        if !left.is_empty() {
            // the only copy of these files is there
            self.has_stage = false;
        }
        left
    }
}

#[cfg(test)]
pub(super) mod hook {
    use std::cell::RefCell;
    use std::io::Result;

    type Hook = Box<dyn FnMut(&str, &str) -> Result<()>>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(super) fn step(name: &str, path: &str) -> Result<()> {
        HOOK.with_borrow_mut(|hook| hook.as_mut().map_or(Ok(()), |hook| hook(name, path)))
    }

    /// Runs `run` with the hook on this thread.
    pub(crate) fn with<T>(
        hook: impl FnMut(&str, &str) -> Result<()> + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        HOOK.set(Some(Box::new(hook)));
        let result = run();
        HOOK.set(None);
        result
    }
}
