//! Stateless macOS APFS Copy-on-Write (`clonefileat`) engine for `git worktree add`.
//!
//! Clones clean tracked files directly from existing worktrees (current worktree first,
//! then main worktree) with zero zlib decompression, zero file data reads, zero extra
//! physical disk blocks, and zero cross-process locking. Falls back transparently to
//! `ObjectStore` decoding on any stat mismatch, racy-git entry, concurrent edit race,
//! cross-device / unsupported filesystem, or `RUSH_WORKTREE_APFS=0`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::git::config::EnvView;
use crate::git::index::{GitIndex, IndexEntry};
use crate::git::objects::{ObjType, Oid};
use crate::git::GitRepo;
use crate::sys::{self, CloneOutcome};

const DST_FD_CACHE_CAP: usize = 24;
const SRC_FD_CACHE_CAP: usize = 20; // <= 2 sources * 20 + 24 dst = 64 open fds max

#[derive(Debug, Default, Clone)]
pub struct WorktreePopulateStats {
    pub cloned: usize,
    pub decoded: usize,
    pub symlinks: usize,
    pub fallback_reason: Option<&'static str>,
}

/// Bounded FIFO cache of open `O_RDONLY | O_DIRECTORY | O_CLOEXEC` file descriptors
/// keyed by repository-relative directory path bytes (`b""` for worktree root).
struct DirFdCache {
    base: PathBuf,
    cap: usize,
    map: HashMap<Vec<u8>, i32>,
    order: VecDeque<Vec<u8>>,
    last_key: Vec<u8>,
    last_fd: Option<i32>,
}

impl DirFdCache {
    fn new(base: PathBuf, cap: usize) -> Self {
        Self {
            base,
            cap: cap.max(1),
            map: HashMap::with_capacity(cap.min(32)),
            order: VecDeque::with_capacity(cap.min(32)),
            last_key: Vec::new(),
            last_fd: None,
        }
    }

    fn get_or_open(&mut self, rel_dir: &[u8]) -> Option<i32> {
        if let Some(fd) = self.last_fd {
            if self.last_key.as_slice() == rel_dir {
                return Some(fd);
            }
        }
        if let Some(&fd) = self.map.get(rel_dir) {
            self.last_key.clear();
            self.last_key.extend_from_slice(rel_dir);
            self.last_fd = Some(fd);
            return Some(fd);
        }

        let dir_path = if rel_dir.is_empty() {
            self.base.clone()
        } else {
            self.base.join(OsStr::from_bytes(rel_dir))
        };
        let fd = sys::open_dir_ro_cloexec(&dir_path)?;

        if self.map.len() >= self.cap {
            if let Some(evict_key) = self.order.pop_front() {
                if let Some(old_fd) = self.map.remove(&evict_key) {
                    if self.last_fd == Some(old_fd) {
                        self.last_fd = None;
                    }
                    sys::close(old_fd);
                }
            }
        }

        let key = rel_dir.to_vec();
        self.order.push_back(key.clone());
        self.map.insert(key, fd);
        self.last_key.clear();
        self.last_key.extend_from_slice(rel_dir);
        self.last_fd = Some(fd);
        Some(fd)
    }
}

impl Drop for DirFdCache {
    fn drop(&mut self) {
        self.last_fd = None;
        for (_, fd) in self.map.drain() {
            sys::close(fd);
        }
    }
}

struct CowSource {
    index: GitIndex,
    index_mtime_sec: u32,
    dir_fds: DirFdCache,
    disabled: bool,
}

impl CowSource {
    fn load(work_tree: PathBuf, git_dir: &Path) -> Option<Self> {
        if !work_tree.is_dir() {
            return None;
        }
        let index_path = git_dir.join("index");
        let mut f = File::open(&index_path).ok()?;
        let meta = f.metadata().ok()?;
        let index_mtime_sec = meta.mtime() as u32;
        let mut data = Vec::with_capacity(meta.len() as usize);
        f.read_to_end(&mut data).ok()?;
        let mut index = GitIndex::parse(&data).ok()?;
        if index.has_conflicts || index.has_sparse_or_split || index.entries.is_empty() {
            return None;
        }
        let is_sorted = index.entries.windows(2).all(|w| w[0].path <= w[1].path);
        if !is_sorted {
            index.entries.sort_by(|a, b| a.path.cmp(&b.path));
        }
        Some(Self {
            index,
            index_mtime_sec,
            dir_fds: DirFdCache::new(work_tree, SRC_FD_CACHE_CAP),
            disabled: false,
        })
    }

    fn find_entry(&self, path: &[u8]) -> Option<&IndexEntry> {
        self.index
            .entries
            .binary_search_by(|e| e.path.as_slice().cmp(path))
            .ok()
            .map(|idx| &self.index.entries[idx])
    }
}

struct CowSourcePool {
    sources: Vec<CowSource>,
}

impl CowSourcePool {
    fn load(repo: &GitRepo) -> Self {
        let mut sources = Vec::with_capacity(2);

        // 1. Current worktree (highest priority)
        if let Some(cur_wt) = repo.work_tree.as_ref() {
            if let Some(src) = CowSource::load(cur_wt.clone(), &repo.git_dir) {
                sources.push(src);
            }
        }

        // 2. Main worktree (if non-bare and distinct from current worktree)
        if !repo.config.bare && repo.git_dir != repo.common_dir {
            if let Some(main_parent) = repo.common_dir.parent() {
                let main_wt = std::fs::canonicalize(main_parent)
                    .unwrap_or_else(|_| main_parent.to_path_buf());
                if repo.work_tree.as_deref() != Some(main_wt.as_path()) {
                    if let Some(src) = CowSource::load(main_wt, &repo.common_dir) {
                        sources.push(src);
                    }
                }
            }
        }

        Self { sources }
    }

    fn has_active_source(&self) -> bool {
        self.sources.iter().any(|s| !s.disabled)
    }
}

/// Populate `target_wt` with all entries from `tree_map`, preferring APFS CoW
/// (`clonefileat`) for clean tracked regular files and falling back to `repo.store`
/// decoding whenever needed. Returns the freshly built `IndexEntry` list and stats.
pub fn populate_worktree(
    repo: &GitRepo,
    env: &EnvView,
    target_wt: &Path,
    tree_map: &BTreeMap<Vec<u8>, (u32, Oid)>,
) -> Option<(Vec<IndexEntry>, WorktreePopulateStats)> {
    let mut stats = WorktreePopulateStats::default();

    let mut apfs_enabled = if env.get("RUSH_WORKTREE_APFS").as_deref() == Some("0") {
        stats.fallback_reason = Some("disabled_by_env");
        false
    } else if !cfg!(target_os = "macos") {
        stats.fallback_reason = Some("unsupported_fs");
        false
    } else {
        true
    };

    let mut pool = if apfs_enabled {
        CowSourcePool::load(repo)
    } else {
        CowSourcePool {
            sources: Vec::new(),
        }
    };
    if apfs_enabled && pool.sources.is_empty() {
        apfs_enabled = false;
        stats.fallback_reason = Some("no_cow_source");
    }

    let mut dst_fds = DirFdCache::new(target_wt.to_path_buf(), DST_FD_CACHE_CAP);
    let mut created_dirs: HashSet<Vec<u8>> = HashSet::new();
    created_dirs.insert(Vec::new()); // worktree root already exists
    let mut last_created_dir: Vec<u8> = Vec::new();

    let mut entries = Vec::with_capacity(tree_map.len());

    for (path, &(mode, oid)) in tree_map {
        let (rel_dir, file_name) = split_safe_repo_path(path)?;

        // Ensure destination parent directory exists (cached to avoid redundant syscalls).
        // Each component must be a real directory: on a case- or normalization-insensitive
        // volume an earlier link of the tree can take the name of a later directory.
        if !rel_dir.is_empty() && rel_dir != last_created_dir.as_slice() {
            if !created_dirs.contains(rel_dir) {
                create_real_dirs(target_wt, rel_dir, &mut created_dirs)?;
            }
            last_created_dir.clear();
            last_created_dir.extend_from_slice(rel_dir);
        }

        match mode {
            0o120000 => {
                let obj = repo.store.read_object(&oid).ok()?;
                if obj.kind != ObjType::Blob {
                    return None;
                }
                let dst_full = target_wt.join(OsStr::from_bytes(path));
                std::os::unix::fs::symlink(OsStr::from_bytes(&obj.data), &dst_full).ok()?;
                let meta = std::fs::symlink_metadata(&dst_full).ok()?;
                if !meta.file_type().is_symlink() {
                    return None;
                }
                entries.push(index_entry_from_metadata(path.clone(), &meta, mode, oid));
                stats.symlinks += 1;
            }
            0o100644 | 0o100755 => {
                let mut cloned_entry = None;

                if apfs_enabled {
                    match try_clone_from_pool(
                        &mut pool,
                        &mut dst_fds,
                        target_wt,
                        path,
                        rel_dir,
                        file_name,
                        mode,
                        oid,
                    ) {
                        PoolCloneResult::Cloned(entry) => {
                            cloned_entry = Some(entry);
                        }
                        PoolCloneResult::AllUnsupportedFs => {
                            apfs_enabled = false;
                            stats.fallback_reason = Some("unsupported_fs");
                        }
                        PoolCloneResult::Miss => {}
                    }
                }

                if let Some(entry) = cloned_entry {
                    entries.push(entry);
                    stats.cloned += 1;
                } else {
                    let entry = decode_regular_file(repo, target_wt, path, mode, oid)?;
                    entries.push(entry);
                    stats.decoded += 1;
                }
            }
            _ => {
                // Submodules (`0o160000`) or unknown modes -> abort so caller falls back to git.
                return None;
            }
        }
    }

    write_trace_if_requested(env, &stats);
    Some((entries, stats))
}

enum PoolCloneResult {
    Cloned(IndexEntry),
    AllUnsupportedFs,
    Miss,
}

#[allow(clippy::too_many_arguments)]
fn try_clone_from_pool(
    pool: &mut CowSourcePool,
    dst_fds: &mut DirFdCache,
    target_wt: &Path,
    path: &[u8],
    rel_dir: &[u8],
    file_name: &[u8],
    mode: u32,
    oid: Oid,
) -> PoolCloneResult {
    let expected_exec = mode == 0o100755;
    let mut saw_unsupported = false;

    for source in &mut pool.sources {
        if source.disabled {
            continue;
        }
        let Some(entry) = source.find_entry(path) else {
            continue;
        };
        if entry.oid != oid
            || entry.mode != mode
            || entry.assume_valid
            || entry.skip_worktree
            || entry.intent_to_add
            || entry.stage != 0
        {
            continue;
        }
        // Racy-git guard: source file mtime must be strictly older than source index mtime.
        if entry.mtime_sec == 0 || entry.mtime_sec >= source.index_mtime_sec {
            continue;
        }

        let entry_file_size = entry.file_size;
        let entry_mtime_sec = entry.mtime_sec;
        let entry_mtime_nsec = entry.mtime_nsec;
        let entry_ctime_sec = entry.ctime_sec;
        let entry_ctime_nsec = entry.ctime_nsec;
        let entry_dev = entry.dev;
        let entry_ino = entry.ino;

        let Some(src_dirfd) = source.dir_fds.get_or_open(rel_dir) else {
            continue;
        };
        let Some(dst_dirfd) = dst_fds.get_or_open(rel_dir) else {
            return PoolCloneResult::Miss;
        };

        let Some(attempt) = with_cstr(file_name, |c_name| {
            // Pre-clone lstat verification against source index entry.
            let src_st = lstat_at(src_dirfd, c_name)?;
            if !stat_matches_clean_source(
                &src_st,
                entry_file_size,
                entry_mtime_sec,
                entry_mtime_nsec,
                entry_ctime_sec,
                entry_ctime_nsec,
                entry_dev,
                entry_ino,
                expected_exec,
            ) {
                return None;
            }

            match sys::clonefileat_nofollow(src_dirfd, c_name, dst_dirfd, c_name) {
                CloneOutcome::Cloned => {
                    // Lock-free concurrent-edit check on the cloned destination inode.
                    let mut dst_st = match lstat_at(dst_dirfd, c_name) {
                        Some(st) => st,
                        None => {
                            unlink_at(dst_dirfd, c_name);
                            return Some(CloneAttempt::RaceFallback);
                        }
                    };

                    if !stat_is_regular_file(&dst_st)
                        || dst_st.st_size != src_st.st_size
                        || (dst_st.st_size as u32) != entry_file_size
                        || (dst_st.st_mtime as u32) != entry_mtime_sec
                        || (dst_st.st_mtime_nsec as u32) != entry_mtime_nsec
                    {
                        unlink_at(dst_dirfd, c_name);
                        return Some(CloneAttempt::RaceFallback);
                    }

                    // Ensure exec bit matches target mode; if adjusted, re-stat so ctime is exact.
                    let dst_exec = (dst_st.st_mode & 0o111) != 0;
                    if dst_exec != expected_exec {
                        let dst_full = target_wt.join(OsStr::from_bytes(path));
                        let perm = if expected_exec { 0o755 } else { 0o644 };
                        if std::fs::set_permissions(&dst_full, Permissions::from_mode(perm))
                            .is_err()
                        {
                            unlink_at(dst_dirfd, c_name);
                            return Some(CloneAttempt::RaceFallback);
                        }
                        dst_st = match lstat_at(dst_dirfd, c_name) {
                            Some(st) => st,
                            None => {
                                unlink_at(dst_dirfd, c_name);
                                return Some(CloneAttempt::RaceFallback);
                            }
                        };
                    }

                    let idx_entry = index_entry_from_stat(path.to_vec(), &dst_st, mode, oid);
                    Some(CloneAttempt::Cloned(idx_entry))
                }
                CloneOutcome::UnsupportedFs => Some(CloneAttempt::UnsupportedFs),
                CloneOutcome::Failed(_) => None,
            }
        }) else {
            return PoolCloneResult::Miss;
        };

        match attempt {
            Some(CloneAttempt::Cloned(idx_entry)) => return PoolCloneResult::Cloned(idx_entry),
            Some(CloneAttempt::RaceFallback) => return PoolCloneResult::Miss,
            Some(CloneAttempt::UnsupportedFs) => {
                source.disabled = true;
                saw_unsupported = true;
            }
            None => {}
        }
    }

    if saw_unsupported && !pool.has_active_source() {
        return PoolCloneResult::AllUnsupportedFs;
    }
    PoolCloneResult::Miss
}

enum CloneAttempt {
    Cloned(IndexEntry),
    RaceFallback,
    UnsupportedFs,
}

fn decode_regular_file(
    repo: &GitRepo,
    target_wt: &Path,
    path: &[u8],
    mode: u32,
    oid: Oid,
) -> Option<IndexEntry> {
    let obj = repo.store.read_object(&oid).ok()?;
    if obj.kind != ObjType::Blob {
        return None;
    }
    let dst_full = target_wt.join(OsStr::from_bytes(path));
    // `create_new' (`O_EXCL'): never write through a link or over an earlier entry.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dst_full)
        .ok()?;
    file.write_all(&obj.data).ok()?;
    let perm = if mode == 0o100755 { 0o755 } else { 0o644 };
    file.set_permissions(Permissions::from_mode(perm)).ok()?;
    drop(file);
    let meta = std::fs::symlink_metadata(&dst_full).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some(index_entry_from_metadata(path.to_vec(), &meta, mode, oid))
}

/// Create each missing component of `rel_dir` below `base` and require that every one of
/// them is a real directory (not a link), the way real git checks leading paths.
fn create_real_dirs(base: &Path, rel_dir: &[u8], created: &mut HashSet<Vec<u8>>) -> Option<()> {
    let mut end = 0;
    while end < rel_dir.len() {
        end = match rel_dir[end..].iter().position(|&b| b == b'/') {
            Some(i) => end + i,
            None => rel_dir.len(),
        };
        let prefix = &rel_dir[..end];
        if !created.contains(prefix) {
            let dir = base.join(OsStr::from_bytes(prefix));
            match std::fs::create_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return None,
            }
            let meta = std::fs::symlink_metadata(&dir).ok()?;
            if !meta.file_type().is_dir() {
                return None;
            }
            created.insert(prefix.to_vec());
        }
        end += 1;
    }
    Some(())
}

fn split_safe_repo_path(path: &[u8]) -> Option<(&[u8], &[u8])> {
    if path.is_empty() || path.starts_with(b"/") || path.contains(&0) {
        return None;
    }
    for comp in path.split(|&b| b == b'/') {
        // `.git' in any case: real git refuses such a tree entry.
        if comp.is_empty() || comp == b"." || comp == b".." || comp.eq_ignore_ascii_case(b".git") {
            return None;
        }
    }
    match path.iter().rposition(|&b| b == b'/') {
        Some(slash) => Some((&path[..slash], &path[slash + 1..])),
        None => Some((&[][..], path)),
    }
}

fn with_cstr<R>(bytes: &[u8], f: impl FnOnce(&CStr) -> R) -> Option<R> {
    if bytes.contains(&0) {
        return None;
    }
    if bytes.len() < 256 {
        let mut buf = [0u8; 256];
        buf[..bytes.len()].copy_from_slice(bytes);
        buf[bytes.len()] = 0;
        let cstr = CStr::from_bytes_with_nul(&buf[..=bytes.len()]).ok()?;
        Some(f(cstr))
    } else {
        let cs = CString::new(bytes).ok()?;
        Some(f(&cs))
    }
}

fn lstat_at(dirfd: i32, name: &CStr) -> Option<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    loop {
        let rc = unsafe { libc::fstatat(dirfd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
        if rc == 0 {
            return Some(st);
        }
        if sys::errno() == libc::EINTR {
            continue;
        }
        return None;
    }
}

fn unlink_at(dirfd: i32, name: &CStr) {
    unsafe {
        libc::unlinkat(dirfd, name.as_ptr(), 0);
    }
}

fn stat_is_regular_file(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
}

#[allow(clippy::too_many_arguments)]
fn stat_matches_clean_source(
    st: &libc::stat,
    file_size: u32,
    mtime_sec: u32,
    mtime_nsec: u32,
    ctime_sec: u32,
    ctime_nsec: u32,
    dev: u32,
    ino: u32,
    expected_exec: bool,
) -> bool {
    if !stat_is_regular_file(st) || st.st_size < 0 {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        const RESTRICTED_FLAGS: u32 =
            libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND;
        if (st.st_flags & RESTRICTED_FLAGS) != 0 {
            return false;
        }
    }
    let perm = st.st_mode & 0o777;
    let has_exec = (perm & 0o111) != 0;
    if has_exec != expected_exec {
        return false;
    }
    // Avoid cloning read-only or inaccessible source files (e.g. 0o444) into fresh worktrees.
    let req_owner = if expected_exec { 0o700 } else { 0o600 };
    if (perm & req_owner) != req_owner {
        return false;
    }

    (st.st_size as u32) == file_size
        && (st.st_mtime as u32) == mtime_sec
        && (st.st_mtime_nsec as u32) == mtime_nsec
        && (st.st_ctime as u32) == ctime_sec
        && (st.st_ctime_nsec as u32) == ctime_nsec
        && (st.st_dev as u32) == dev
        && (st.st_ino as u32) == ino
}

fn index_entry_from_stat(path: Vec<u8>, st: &libc::stat, mode: u32, oid: Oid) -> IndexEntry {
    IndexEntry {
        ctime_sec: st.st_ctime as u32,
        ctime_nsec: st.st_ctime_nsec as u32,
        mtime_sec: st.st_mtime as u32,
        mtime_nsec: st.st_mtime_nsec as u32,
        dev: st.st_dev as u32,
        ino: st.st_ino as u32,
        mode,
        uid: st.st_uid,
        gid: st.st_gid,
        file_size: st.st_size as u32,
        oid,
        stage: 0,
        assume_valid: false,
        skip_worktree: false,
        intent_to_add: false,
        path,
    }
}

fn index_entry_from_metadata(path: Vec<u8>, meta: &Metadata, mode: u32, oid: Oid) -> IndexEntry {
    IndexEntry {
        ctime_sec: meta.ctime() as u32,
        ctime_nsec: meta.ctime_nsec() as u32,
        mtime_sec: meta.mtime() as u32,
        mtime_nsec: meta.mtime_nsec() as u32,
        dev: meta.dev() as u32,
        ino: meta.ino() as u32,
        mode,
        uid: meta.uid(),
        gid: meta.gid(),
        file_size: meta.len() as u32,
        oid,
        stage: 0,
        assume_valid: false,
        skip_worktree: false,
        intent_to_add: false,
        path,
    }
}

fn write_trace_if_requested(env: &EnvView, stats: &WorktreePopulateStats) {
    let Some(trace_path) = env
        .get("RUSH_WORKTREE_APFS_TRACE")
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let line = format!(
        "cloned={} decoded={} symlinks={} fallback={}\n",
        stats.cloned,
        stats.decoded,
        stats.symlinks,
        stats.fallback_reason.unwrap_or("none"),
    );
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&trace_path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}
