//! Pure-Rust proven `git` write & local-remote network commands (Issue 015):
//! - `add` (explicit literal regular files)
//! - `commit` (`-m`, `--allow-empty`, `--no-verify`, `-q`)
//! - `switch` (`<branch>`, `-c <new>`) & `checkout` (`-b <new>`)
//! - `worktree` (`list`, `add <path> <branch>`, `add -b <new> <path>`, `remove <path>`)
//! - `fetch` & `push` (proven local `file://` / bare repo paths, with fast-forward checks)
//!
//! Safety guarantees:
//! - Any executable hook in `.git/hooks/<relevant>` or `core.hooksPath` -> fallback to `git`.
//! - `commit.gpgsign=true`, `tag.gpgsign=true`, `-S`, `--gpg-sign` -> fallback to `git`.
//! - `core.autocrlf != false`, `filter.*` (LFS), `commit.template`, risky `.gitattributes` -> fallback.
//! - Atomic `.git/index.lock` (`O_CREAT | O_EXCL`) with automatic cleanup on drop/error,
//!   and exact Git lock-conflict stderr + exit 128 if `index.lock` already exists.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::{Metadata, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::git::config::{
    has_executable_hook, has_risky_gitattributes, is_blank, parse_bool, EnvView, GitConfig,
    WORK_TREE,
};
use crate::git::fallback::{gate, stage};
use crate::git::index::{GitIndex, IndexEntry};
use crate::git::lock::LockFile;
use crate::git::objects::{write_ref_atomic, HeadRef, ObjType, ObjectStore, Oid, RefTarget};
use crate::git::read::{
    buffer_has_crlf, buffer_is_binary, build_tracked_dirs, commit_subject, message_line,
    myers_diff, normalize_simple_pathspec, quote_path, split_lines, walk_untracked,
    worktree_status_for_entry, EditOp, GitIgnoreStack, UntrackedMode,
};
use crate::git::{GitExecResult, GitRepo};

#[cfg(test)]
mod commit_tests;
mod switch;
#[cfg(test)]
mod switch_tests;

use switch::switch_existing_branch;

fn ok_res(stdout: Vec<u8>, stderr: Vec<u8>) -> Option<GitExecResult> {
    Some(GitExecResult {
        status: 0,
        stdout,
        stderr,
    })
}

fn err_res(status: i32, stdout: Vec<u8>, stderr: Vec<u8>) -> Option<GitExecResult> {
    Some(GitExecResult {
        status,
        stdout,
        stderr,
    })
}

// ===========================================================================
// Atomic `.git/index.lock` RAII Guard
// ===========================================================================

pub(crate) enum LockErr {
    AlreadyExists,
    Other,
}

pub(crate) struct IndexLock {
    lock: LockFile,
    index_path: PathBuf,
}

impl IndexLock {
    pub(crate) fn acquire(git_dir: &Path) -> Result<Self, LockErr> {
        match LockFile::create(&git_dir.join("index.lock")) {
            Ok(lock) => Ok(IndexLock {
                lock,
                index_path: git_dir.join("index"),
            }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(LockErr::AlreadyExists),
            Err(_) => Err(LockErr::Other),
        }
    }

    fn commit(mut self, data: &[u8]) -> Result<(), ()> {
        self.write(data)?;
        self.finish()
    }

    /// Writes the new index into the lock file. The time of the result is the time that the
    /// index gets.
    pub(crate) fn write(&mut self, data: &[u8]) -> Result<Metadata, ()> {
        self.lock.write(data).map_err(|_| ())?;
        self.lock.metadata().map_err(|_| ())
    }

    /// When the lock was taken, if nothing was written into it.
    fn time(&self) -> std::io::Result<std::time::SystemTime> {
        self.lock.metadata()?.modified()
    }

    /// Makes the lock file the index.
    pub(crate) fn finish(self) -> Result<(), ()> {
        self.lock.rename(&self.index_path).map_err(|_| ())
    }
}

fn index_lock_conflict_result(repo: &GitRepo) -> Option<GitExecResult> {
    let lock_path = repo.display_git_dir.join("index.lock");
    let msg = format!(
        "fatal: Unable to create '{}': File exists.\n\nAnother git process seems to be running in this repository, or the lock file may be stale\n",
        lock_path.display()
    );
    err_res(128, Vec::new(), msg.into_bytes())
}

// ===========================================================================
// Shared Safety & Helper Utilities
// ===========================================================================

fn has_write_config_hazards(repo: &GitRepo) -> bool {
    gate(repo.config.bare, "bare")
        || gate(repo.config.has_crlf_config, "config-crlf")
        || gate(repo.config.has_filter_config, "config-filter")
        || gate(repo.config.has_attributes_file, "config-attributes")
        || gate(repo.config.has_weak_stat_config, "config-stat")
        || gate(!repo.config.file_mode, "config-file-mode")
}

fn has_in_progress_state(git_dir: &Path) -> bool {
    git_dir.join("MERGE_HEAD").exists()
        || git_dir.join("CHERRY_PICK_HEAD").exists()
        || git_dir.join("REVERT_HEAD").exists()
        || git_dir.join("BISECT_LOG").exists()
        || git_dir.join("rebase-merge").exists()
        || git_dir.join("rebase-apply").exists()
}

/// A merge or a similar command left a message. Git removes it in a commit and in a switch:
/// the next commit would use it.
fn has_old_message(git_dir: &Path) -> bool {
    const FILES: &[&str] = &[
        "SQUASH_MSG",
        "MERGE_MSG",
        "MERGE_MODE",
        "MERGE_RR",
        "AUTO_MERGE",
    ];
    FILES.iter().any(|name| git_dir.join(name).exists())
}

fn is_valid_branch_name(name: &str) -> bool {
    if name.is_empty()
        || name == "HEAD"
        || name == "@"
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.starts_with('.')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.contains(".lock/")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.contains("/.")
    {
        return false;
    }
    !name.bytes().any(|b| {
        b <= 0x20 || b == 0x7f || matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
    })
}

/// Writing the index gives it a newer time, so a racy entry that changed would look
/// clean afterwards. Record the size 0 for it, as git does, so that git and rush still
/// compare its content.
fn smudge_racy_entries(wt: &Path, index: &mut GitIndex, env: &EnvView) {
    for i in 0..index.entries.len() {
        let e = &index.entries[i];
        if e.mode != 0o160000
            && index.is_racy(e)
            && worktree_status_for_entry(wt, index, e, env) != Some(b' ')
        {
            index.entries[i].file_size = 0;
        }
    }
}

/// `meta` must be from before the content of `oid` was read: a later change then
/// differs from the recorded values.
pub(crate) fn build_index_entry(
    repo_path: Vec<u8>,
    meta: &Metadata,
    oid: Oid,
) -> Result<IndexEntry, ()> {
    if !meta.file_type().is_file() {
        return Err(());
    }
    let mode = if (meta.permissions().mode() & 0o111) != 0 {
        0o100755
    } else {
        0o100644
    };
    Ok(IndexEntry {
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
        path: repo_path,
    })
}

/// Append a single line to a Git reflog file if reflogs are enabled.
#[allow(clippy::too_many_arguments)]
fn append_reflog(
    repo: &GitRepo,
    log_path: &Path,
    old_oid: Oid,
    new_oid: Oid,
    name: &str,
    email: &str,
    ts: i64,
    tz: &str,
    msg: &str,
) {
    let enabled = repo.config.log_all_ref_updates.unwrap_or(!repo.config.bare);
    if !enabled && !log_path.exists() {
        return;
    }
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let line = format!(
            "{} {} {} <{}> {} {}\t{}\n",
            old_oid.to_hex(),
            new_oid.to_hex(),
            name,
            email,
            ts,
            tz,
            msg
        );
        let _ = f.write_all(line.as_bytes());
    }
}

fn current_unix_and_tz() -> (i64, String) {
    unsafe {
        let now = libc::time(std::ptr::null_mut()) as i64;
        let t = now as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return (now, "+0000".to_string());
        }
        let off = tm.tm_gmtoff;
        let sign = if off < 0 { '-' } else { '+' };
        let abs = off.unsigned_abs();
        let hh = abs / 3600;
        let mm = (abs % 3600) / 60;
        (now, format!("{sign}{hh:02}{mm:02}"))
    }
}

fn parse_git_date_env(raw: &str) -> Option<(i64, String)> {
    let trimmed = raw.trim();
    // Format: `<unix_ts> <+HHMM>` (Git internal raw date format, e.g. `1734150000 +0800`)
    if let Some((ts_s, tz_s)) = trimmed.split_once(' ') {
        let ts_clean = ts_s.strip_prefix('@').unwrap_or(ts_s);
        if let Ok(ts) = ts_clean.parse::<i64>() {
            let tz = tz_s.trim();
            if tz.len() == 5
                && (tz.starts_with('+') || tz.starts_with('-'))
                && tz[1..].bytes().all(|b| b.is_ascii_digit())
            {
                return Some((ts, tz.to_string()));
            }
        }
    }
    // Format: `@<unix_ts>`
    if let Some(rest) = trimmed.strip_prefix('@') {
        if let Ok(ts) = rest.parse::<i64>() {
            let (_, tz) = current_unix_and_tz();
            return Some((ts, tz));
        }
    }
    None
}

fn resolve_identity(
    repo: &GitRepo,
    env: &EnvView,
    is_author: bool,
) -> Option<(String, String, i64, String)> {
    let (name_env, email_env, date_env) = if is_author {
        ("GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_AUTHOR_DATE")
    } else {
        (
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
            "GIT_COMMITTER_DATE",
        )
    };
    let name = env
        .get(name_env)
        .filter(|s| !s.trim_matches(is_blank).is_empty())
        .or_else(|| repo.config.get("user.name").map(|s| s.to_string()))?;
    let email = env
        .get(email_env)
        .filter(|s| !s.trim_matches(is_blank).is_empty())
        .or_else(|| repo.config.get("user.email").map(|s| s.to_string()))?;
    if name.trim_matches(is_blank).is_empty() || email.trim_matches(is_blank).is_empty() {
        return None;
    }
    let (ts, tz) = if let Some(raw_date) = env.get(date_env).filter(|s| !s.trim().is_empty()) {
        parse_git_date_env(&raw_date)?
    } else {
        current_unix_and_tz()
    };
    Some((name, email, ts, tz))
}

// ===========================================================================
// 1. `git add <files...>`
// ===========================================================================

pub fn cmd_add(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    if has_write_config_hazards(repo)
        || gate(repo.config.has_hooks_path, "config-hooks-path")
        || gate(
            repo.config.has_hook_config
                || has_executable_hook(&repo.common_dir, &["post-index-change"]),
            "hook",
        )
    {
        return None;
    }
    if args.is_empty() {
        return None;
    }

    let mut after_dd = false;
    let mut raw_paths: Vec<&str> = Vec::new();
    for arg in args {
        let a = arg.as_str();
        if !after_dd {
            if a == "--" {
                after_dd = true;
                continue;
            }
            if a.starts_with('-') {
                // Reject `-p`, `-i`, `-e`, `-u`, `-A`, `--all`, `-f`, `-n`, etc. -> fallback.
                return None;
            }
        }
        raw_paths.push(a);
    }
    if raw_paths.is_empty() {
        return None;
    }

    let wt = repo.work_tree.as_ref()?;

    // Normalize and validate every path upfront (literal existing regular files only).
    let mut targets: Vec<(String, PathBuf)> = Vec::new();
    for raw in &raw_paths {
        let norm = normalize_simple_pathspec(raw, &repo.prefix)?;
        if norm.is_empty() || norm == "." {
            return None;
        }
        let full = wt.join(&norm);
        // A path beyond a symbolic link: real git refuses it.
        if !leading_dirs_are_real(wt, &norm) {
            return None;
        }
        let meta = std::fs::symlink_metadata(&full).ok()?;
        if !meta.file_type().is_file() {
            // Directory, symlink, or missing file -> fallback to real git.
            return None;
        }
        targets.push((norm, full));
    }

    stage("state");
    // Check existing index & attributes BEFORE acquiring lock.
    let mut index = GitIndex::load(&repo.git_dir).ok()?;
    if index.has_conflicts
        || index.has_sparse_or_split
        || index.has_intent_to_add
        || index.has_assume_valid
        || index.version == 4
    {
        return None;
    }

    let mut tracked_paths: Vec<&[u8]> = index.entries.iter().map(|e| e.path.as_slice()).collect();
    for (p, _) in &targets {
        tracked_paths.push(p.as_bytes());
    }
    if gate(
        has_risky_gitattributes(Some(wt), &repo.common_dir, &tracked_paths),
        "attributes",
    ) {
        return None;
    }

    // Check `.gitignore` for any newly added (untracked) target: if ignored, real git refuses
    // without `-f`, so fall back to real git for exact ignore error message!
    let tracked_set: HashSet<&[u8]> = index.entries.iter().map(|e| e.path.as_slice()).collect();
    let any_new = targets
        .iter()
        .any(|(p, _)| !tracked_set.contains(p.as_bytes()));
    if any_new {
        if gate(repo.config.has_excludes_file, "config-excludes") {
            return None;
        }
        // Every new target is checked against every ignore source of git: the global
        // excludes file, `info/exclude` and each `.gitignore` on the way to it. Real git
        // refuses an ignored path without `-f`; it also decides every rule this check
        // cannot read exactly.
        let global = default_excludes_file(env);
        for (p, _) in &targets {
            if !tracked_set.contains(p.as_bytes())
                && is_path_possibly_ignored(wt, &repo.common_dir, global.as_deref(), p)
                    != Some(false)
            {
                return None;
            }
        }
    }

    // Acquire `.git/index.lock` atomically (`O_CREAT | O_EXCL`).
    let lock = match IndexLock::acquire(&repo.git_dir) {
        Ok(l) => l,
        Err(LockErr::AlreadyExists) => return index_lock_conflict_result(repo),
        Err(LockErr::Other) => return None,
    };

    // Re-read index after holding lock to ensure consistency.
    index = GitIndex::load(&repo.git_dir).ok()?;

    smudge_racy_entries(wt, &mut index, env);

    // Write loose blob objects and update index entries.
    for (norm, full) in &targets {
        let meta = std::fs::symlink_metadata(full).ok()?;
        let data = std::fs::read(full).ok()?;
        let oid = repo.store.write_loose_object(ObjType::Blob, &data).ok()?;
        let new_entry = build_index_entry(norm.as_bytes().to_vec(), &meta, oid).ok()?;
        if let Some(existing) = index.entries.iter_mut().find(|e| e.path == new_entry.path) {
            *existing = new_entry;
        } else {
            index.entries.push(new_entry);
        }
    }

    let serialized = index.serialize_v2();
    lock.commit(&serialized).ok()?;
    ok_res(Vec::new(), Vec::new())
}

/// Git's default global excludes file: `$XDG_CONFIG_HOME/git/ignore`, or
/// `$HOME/.config/git/ignore` when `XDG_CONFIG_HOME` is unset or empty.
fn default_excludes_file(env: &EnvView) -> Option<PathBuf> {
    if let Some(x) = env.get("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(x).join("git/ignore"));
    }
    env.get("HOME")
        .filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".config/git/ignore"))
}

/// Whether git may ignore the untracked `repo_path`. `Some(false)` only when every rule of
/// every source is a form this check reads exactly and none matches: a plain name, `*` with
/// a plain suffix, either one with a leading `/` or a trailing `/`. Negations are skipped,
/// which can only make the answer "ignored". Matching ignores case, as git does with
/// `core.ignorecase` on macOS. `None`: a rule this check cannot read.
fn is_path_possibly_ignored(
    wt: &Path,
    common_dir: &Path,
    global: Option<&Path>,
    repo_path: &str,
) -> Option<bool> {
    let parts: Vec<String> = repo_path.split('/').map(|p| p.to_lowercase()).collect();
    let mut sources: Vec<(usize, PathBuf)> = Vec::new();
    if let Some(g) = global {
        sources.push((0, g.to_path_buf()));
    }
    sources.push((0, common_dir.join("info/exclude")));
    let mut dir = wt.to_path_buf();
    for (i, part) in repo_path.split('/').enumerate() {
        sources.push((i, dir.join(".gitignore")));
        dir.push(part);
    }
    let last = parts.len() - 1;
    for (depth, file) in &sources {
        let text = match std::fs::read(file) {
            Ok(b) => String::from_utf8(b).ok()?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for raw in text.lines() {
            if raw.contains('\\') {
                return None;
            }
            let line = raw.trim_end_matches(' ');
            if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
                continue;
            }
            if line.starts_with(char::is_whitespace) {
                return None;
            }
            let (line, dir_only) = match line.strip_suffix('/') {
                Some(l) => (l, true),
                None => (line, false),
            };
            let (pat, anchored) = match line.strip_prefix('/') {
                Some(l) => (l, true),
                None => (line, false),
            };
            if pat.is_empty() || pat.contains('/') {
                return None;
            }
            let pat = pat.to_lowercase();
            let suffix = pat.strip_prefix('*');
            let plain = |t: &str| !t.contains(['*', '?', '[']);
            let matches = |c: &str| match suffix {
                Some(rest) => c.ends_with(rest),
                None => c == pat,
            };
            if !plain(suffix.unwrap_or(&pat)) {
                return None;
            }
            let end = if anchored { *depth + 1 } else { parts.len() };
            for (k, c) in parts
                .iter()
                .enumerate()
                .take(end.min(parts.len()))
                .skip(*depth)
            {
                if dir_only && k == last {
                    continue;
                }
                if matches(c) {
                    return Some(true);
                }
            }
        }
    }
    Some(false)
}

// ===========================================================================
// 2. `git commit -m <msg> [--allow-empty] [--no-verify] [-q]`
// ===========================================================================

/// The message as git cleans it when there is no editor: a line between the paragraphs, no
/// white space at the end of a line, no empty lines at the start, at the end or in a row.
fn clean_message(paragraphs: &[String]) -> String {
    let mut out = String::new();
    let mut has_gap = false;
    for line in paragraphs.join("\n\n").split('\n').map(message_line) {
        if line.is_empty() {
            has_gap = !out.is_empty();
            continue;
        }
        if has_gap {
            out.push('\n');
            has_gap = false;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Git stops for a message without content, where a sign-off does not count.
fn is_empty_message(message: &str) -> bool {
    message
        .lines()
        .all(|line| line.is_empty() || line.starts_with("Signed-off-by:"))
}

/// Git converts a commit with a noncharacter of Unicode, which is not valid UTF-8 for git.
fn has_noncharacter(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c as u32, 0xfdd0..=0xfdef) || c as u32 & 0xfffe == 0xfffe)
}

/// Settings that change the message or its encoding, or that can be an error.
fn has_message_config(config: &GitConfig) -> bool {
    let is_other = |key: &str, same: &[&str]| {
        config.repeated.contains(key) || config.get(key).is_some_and(|value| !same.contains(&value))
    };
    // `scissors` needs an editor
    is_other("commit.cleanup", &["default", "whitespace", "scissors"])
        || is_other("core.commentchar", &[])
        || is_other("core.commentstring", &[])
        || ["i18n.commitencoding", "i18n.logoutputencoding"]
            .iter()
            .any(|key| is_other(key, &["UTF-8", "utf-8", "UTF8", "utf8"]))
}

/// The first line of the message, with one space for each run of white space.
fn reflog_subject(message: &str) -> String {
    let line = message.lines().next().unwrap_or_default();
    let words = line
        .split([' ', '\t', '\r'])
        .filter(|word| !word.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

pub fn cmd_commit(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    if has_write_config_hazards(repo)
        || gate(repo.config.has_hooks_path, "config-hooks-path")
        || gate(repo.config.has_hook_config, "hook")
        || gate(repo.config.commit_gpgsign, "config-commit")
        || gate(repo.config.has_commit_template, "config-commit")
        || gate(has_message_config(&repo.config), "config-commit")
        || gate(repo.config.has_core_abbrev, "config-abbrev")
        || gate(
            has_in_progress_state(&repo.git_dir) || has_old_message(&repo.git_dir),
            "state",
        )
    {
        return None;
    }

    let mut messages: Vec<String> = Vec::new();
    let mut allow_empty = false;
    let mut no_verify = false;
    let mut quiet = false;
    let mut i = 0usize;

    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-m" | "--message" => {
                let m = args.get(i + 1)?;
                messages.push(m.clone());
                i += 2;
            }
            _ if a.starts_with("-m") && a.len() > 2 => {
                messages.push(a[2..].to_string());
                i += 1;
            }
            _ if a.starts_with("--message=") => {
                messages.push(a["--message=".len()..].to_string());
                i += 1;
            }
            "--allow-empty" => {
                allow_empty = true;
                i += 1;
            }
            "-n" | "--no-verify" => {
                no_verify = true;
                i += 1;
            }
            "-q" | "--quiet" => {
                quiet = true;
                i += 1;
            }
            "-S" | "--gpg-sign" => return None,
            _ if a.starts_with("--gpg-sign=") || a.starts_with("-S") => return None,
            _ => return None,
        }
    }

    if messages.is_empty() {
        return None;
    }

    // Hook safety check: `--no-verify` skips `pre-commit` and `commit-msg`,
    // but `prepare-commit-msg` and `post-commit` STILL run!
    let hooks_to_check: &[&str] = if no_verify {
        &[
            "prepare-commit-msg",
            "post-commit",
            "post-index-change",
            "reference-transaction",
        ]
    } else {
        &[
            "pre-commit",
            "prepare-commit-msg",
            "commit-msg",
            "post-commit",
            "post-index-change",
            "reference-transaction",
        ]
    };
    if gate(
        has_executable_hook(&repo.common_dir, hooks_to_check),
        "hook",
    ) {
        return None;
    }

    let full_msg = clean_message(&messages);
    if is_empty_message(&full_msg) || has_noncharacter(&full_msg) {
        return None;
    }

    stage("state");
    // Require symbolic HEAD (detached HEAD -> fallback).
    let head_ref = repo.store.read_head().ok()?;
    let refname = match head_ref {
        HeadRef::Symbolic(r) => r,
        HeadRef::Detached(_) => return None,
    };
    let branch_short = refname.strip_prefix("refs/heads/").unwrap_or(&refname);

    // Resolve author & committer identities (respecting `user.useConfigOnly` and env vars).
    let (author_name, author_email, author_ts, author_tz) = resolve_identity(repo, env, true)?;
    let (committer_name, committer_email, committer_ts, committer_tz) =
        resolve_identity(repo, env, false)?;
    let names = [
        &author_name,
        &author_email,
        &committer_name,
        &committer_email,
    ];
    if names.iter().any(|name| has_noncharacter(name)) {
        return None;
    }

    let wt = repo.work_tree.as_ref()?;
    let index = GitIndex::load(&repo.git_dir).ok()?;
    if index.has_conflicts
        || index.has_sparse_or_split
        || index.has_intent_to_add
        || index.has_assume_valid
    {
        return None;
    }

    let tracked_paths: Vec<&[u8]> = index.entries.iter().map(|e| e.path.as_slice()).collect();
    if gate(
        has_risky_gitattributes(Some(wt), &repo.common_dir, &tracked_paths),
        "attributes",
    ) {
        return None;
    }

    let parent_oid = repo.store.resolve_ref(&refname).ok()?;
    let old_tree_map = match parent_oid {
        Some(po) => {
            let pt = repo.store.resolve_tree(&po).ok()?;
            repo.store.flatten_tree(&pt).ok()?
        }
        None => BTreeMap::new(),
    };

    let mut new_tree_map: BTreeMap<Vec<u8>, (u32, Oid)> = BTreeMap::new();
    for e in &index.entries {
        new_tree_map.insert(e.path.clone(), (e.mode, e.oid));
    }

    // Nothing to commit without `--allow-empty` -> fall back to real git for exact status output.
    if old_tree_map == new_tree_map && !allow_empty {
        return None;
    }

    // Pre-compute commit diff summary before writing objects (fallback on binary/rename/CRLF
    // when non-quiet so summary counts match git 100%).
    let summary_lines = if !quiet && old_tree_map != new_tree_map {
        Some(compute_commit_summary(repo, &old_tree_map, &new_tree_map)?)
    } else {
        None
    };

    // Acquire `.git/index.lock` to respect lock contention (exact exit 128 if locked).
    let _lock = match IndexLock::acquire(&repo.git_dir) {
        Ok(l) => l,
        Err(LockErr::AlreadyExists) => return index_lock_conflict_result(repo),
        Err(LockErr::Other) => return None,
    };

    // Git keeps the message here. If this fails, nothing was written and git reports it.
    std::fs::write(repo.git_dir.join("COMMIT_EDITMSG"), &full_msg).ok()?;

    // Build hierarchical tree objects from index entries and write them as loose objects.
    let tree_oid = write_tree_from_index(&repo.store, &index.entries).ok()?;

    // Serialize commit object.
    let mut commit_buf = String::new();
    let _ = writeln!(&mut commit_buf, "tree {}", tree_oid.to_hex());
    if let Some(po) = parent_oid {
        let _ = writeln!(&mut commit_buf, "parent {}", po.to_hex());
    }
    let _ = writeln!(
        &mut commit_buf,
        "author {} <{}> {} {}",
        author_name, author_email, author_ts, author_tz
    );
    let _ = writeln!(
        &mut commit_buf,
        "committer {} <{}> {} {}",
        committer_name, committer_email, committer_ts, committer_tz
    );
    commit_buf.push('\n');
    commit_buf.push_str(&full_msg);

    let commit_oid = repo
        .store
        .write_loose_object(ObjType::Commit, commit_buf.as_bytes())
        .ok()?;

    // Atomically update branch ref.
    let ref_path = repo.common_dir.join(&refname);
    let ref_content = format!("{}\n", commit_oid.to_hex());
    write_ref_atomic(&ref_path, ref_content.as_bytes()).ok()?;

    // Append reflogs (`logs/HEAD` and `logs/<refname>`).
    let subject = commit_subject(&full_msg);
    let reflog_subject = reflog_subject(&full_msg);
    let reflog_msg = if parent_oid.is_none() {
        format!("commit (initial): {reflog_subject}")
    } else {
        format!("commit: {reflog_subject}")
    };
    let old_oid = parent_oid.unwrap_or(Oid::ZERO);
    append_reflog(
        repo,
        &repo.git_dir.join("logs/HEAD"),
        old_oid,
        commit_oid,
        &committer_name,
        &committer_email,
        committer_ts,
        &committer_tz,
        &reflog_msg,
    );
    append_reflog(
        repo,
        &repo.common_dir.join("logs").join(&refname),
        old_oid,
        commit_oid,
        &committer_name,
        &committer_email,
        committer_ts,
        &committer_tz,
        &reflog_msg,
    );

    let mut out = Vec::new();
    if !quiet {
        let short = repo.store.short_oid(&commit_oid, None);
        let hdr = if parent_oid.is_none() {
            format!("[{branch_short} (root-commit) {short}] {subject}\n")
        } else {
            format!("[{branch_short} {short}] {subject}\n")
        };
        out.extend_from_slice(hdr.as_bytes());
        if let Some(summary) = summary_lines {
            out.extend_from_slice(&summary);
        }
    }

    ok_res(out, Vec::new())
}

enum TreeNode {
    Blob(u32, Oid),
    Dir(BTreeMap<Vec<u8>, TreeNode>),
}

fn write_tree_from_index(store: &ObjectStore, entries: &[IndexEntry]) -> Result<Oid, String> {
    let mut root: BTreeMap<Vec<u8>, TreeNode> = BTreeMap::new();
    for e in entries {
        let parts: Vec<&[u8]> = e.path.split(|&b| b == b'/').collect();
        insert_tree_node(&mut root, &parts, e.mode, e.oid)?;
    }
    write_tree_node(store, &root)
}

fn insert_tree_node(
    map: &mut BTreeMap<Vec<u8>, TreeNode>,
    parts: &[&[u8]],
    mode: u32,
    oid: Oid,
) -> Result<(), String> {
    if parts.is_empty() {
        return Err("empty path component".into());
    }
    let key = parts[0].to_vec();
    if parts.len() == 1 {
        map.insert(key, TreeNode::Blob(mode, oid));
        return Ok(());
    }
    let child = map
        .entry(key)
        .or_insert_with(|| TreeNode::Dir(BTreeMap::new()));
    match child {
        TreeNode::Dir(sub) => insert_tree_node(sub, &parts[1..], mode, oid),
        TreeNode::Blob(_, _) => Err("file/dir conflict in index".into()),
    }
}

/// The order of the entries of a tree object: by the bytes of the name, where the name of a
/// directory counts as if it ended in `/`.
fn tree_entry_order(a: (&[u8], bool), b: (&[u8], bool)) -> std::cmp::Ordering {
    fn key((name, is_dir): (&[u8], bool)) -> impl Iterator<Item = &u8> {
        let end: &[u8] = if is_dir { b"/" } else { b"" };
        name.iter().chain(end)
    }
    key(a).cmp(key(b))
}

fn write_tree_node(store: &ObjectStore, map: &BTreeMap<Vec<u8>, TreeNode>) -> Result<Oid, String> {
    let mut items: Vec<(&[u8], bool, u32, Oid)> = Vec::with_capacity(map.len());
    for (name, node) in map {
        match node {
            TreeNode::Blob(mode, oid) => items.push((name.as_slice(), false, *mode, *oid)),
            TreeNode::Dir(sub) => {
                let sub_oid = write_tree_node(store, sub)?;
                items.push((name.as_slice(), true, 0o040000, sub_oid));
            }
        }
    }
    items.sort_by(|a, b| tree_entry_order((a.0, a.1), (b.0, b.1)));

    let mut raw = Vec::new();
    for (name, is_dir, mode, oid) in items {
        let mode_str = if is_dir {
            "40000".to_string()
        } else {
            format!("{mode:o}")
        };
        raw.extend_from_slice(mode_str.as_bytes());
        raw.push(b' ');
        raw.extend_from_slice(name);
        raw.push(0);
        raw.extend_from_slice(&oid.0);
    }
    store.write_loose_object(ObjType::Tree, &raw)
}

fn compute_commit_summary(
    repo: &GitRepo,
    old_map: &BTreeMap<Vec<u8>, (u32, Oid)>,
    new_map: &BTreeMap<Vec<u8>, (u32, Oid)>,
) -> Option<Vec<u8>> {
    let mut all_paths: BTreeMap<&[u8], ()> = BTreeMap::new();
    for k in old_map.keys() {
        all_paths.insert(k.as_slice(), ());
    }
    for k in new_map.keys() {
        all_paths.insert(k.as_slice(), ());
    }

    let mut files_changed = 0usize;
    let mut total_ins = 0usize;
    let mut total_del = 0usize;
    let mut adds = 0usize;
    let mut dels = 0usize;
    let mut mode_lines: Vec<Vec<u8>> = Vec::new();

    for path in all_paths.keys() {
        let old = old_map.get(*path).copied();
        let new = new_map.get(*path).copied();
        match (old, new) {
            (Some((om, oo)), Some((nm, no))) if om == nm && oo == no => continue,
            (None, Some((nm, no))) => {
                adds += 1;
                files_changed += 1;
                if nm == 0o120000 || nm == 0o160000 {
                    return None;
                }
                let data = repo.store.read_object(&no).ok()?.data;
                if buffer_is_binary(&data) || buffer_has_crlf(&data) {
                    return None;
                }
                let (lines, _) = split_lines(&data);
                total_ins += lines.len();
                let mut line = format!(" create mode {nm:06o} ").into_bytes();
                line.extend_from_slice(&quote_path(path));
                line.push(b'\n');
                mode_lines.push(line);
            }
            (Some((om, oo)), None) => {
                dels += 1;
                files_changed += 1;
                if om == 0o120000 || om == 0o160000 {
                    return None;
                }
                let data = repo.store.read_object(&oo).ok()?.data;
                if buffer_is_binary(&data) || buffer_has_crlf(&data) {
                    return None;
                }
                let (lines, _) = split_lines(&data);
                total_del += lines.len();
                let mut line = format!(" delete mode {om:06o} ").into_bytes();
                line.extend_from_slice(&quote_path(path));
                line.push(b'\n');
                mode_lines.push(line);
            }
            (Some((om, oo)), Some((nm, no))) => {
                files_changed += 1;
                if om == 0o120000 || nm == 0o120000 || om == 0o160000 || nm == 0o160000 {
                    return None;
                }
                if oo != no {
                    let old_data = repo.store.read_object(&oo).ok()?.data;
                    let new_data = repo.store.read_object(&no).ok()?.data;
                    if buffer_is_binary(&old_data)
                        || buffer_is_binary(&new_data)
                        || buffer_has_crlf(&old_data)
                        || buffer_has_crlf(&new_data)
                    {
                        return None;
                    }
                    let (a, _) = split_lines(&old_data);
                    let (b, _) = split_lines(&new_data);
                    let ops = myers_diff(&a, &b)?;
                    for op in ops {
                        match op {
                            EditOp::Insert => total_ins += 1,
                            EditOp::Delete => total_del += 1,
                            EditOp::Equal => {}
                        }
                    }
                }
                if om != nm {
                    let mut line = format!(" mode change {om:06o} => {nm:06o} ").into_bytes();
                    line.extend_from_slice(&quote_path(path));
                    line.push(b'\n');
                    mode_lines.push(line);
                }
            }
            (None, None) => unreachable!(),
        }
    }

    // Both adds and deletes -> rename detection in commit summary could trigger -> fallback.
    if adds > 0 && dels > 0 {
        return None;
    }

    let mut out = Vec::new();
    let mut summary = format!(
        " {} {}",
        files_changed,
        if files_changed == 1 {
            "file changed"
        } else {
            "files changed"
        }
    );
    if total_ins > 0 || total_del == 0 {
        let _ = write!(
            &mut summary,
            ", {} {}",
            total_ins,
            if total_ins == 1 {
                "insertion(+)"
            } else {
                "insertions(+)"
            }
        );
    }
    if total_del > 0 || total_ins == 0 {
        let _ = write!(
            &mut summary,
            ", {} {}",
            total_del,
            if total_del == 1 {
                "deletion(-)"
            } else {
                "deletions(-)"
            }
        );
    }
    summary.push('\n');
    out.extend_from_slice(summary.as_bytes());
    for l in mode_lines {
        out.extend_from_slice(&l);
    }
    Some(out)
}

// ===========================================================================
// 3. `git switch` (`<branch>`, `-c <new>`) & `git checkout -b <new>`
// ===========================================================================

pub fn cmd_switch(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    let mut create = false;
    let mut quiet = false;
    let mut branch: Option<&str> = None;
    let mut i = 0usize;

    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-c" | "--create" => {
                if create || branch.is_some() {
                    return None;
                }
                create = true;
                branch = Some(args.get(i + 1)?.as_str());
                i += 2;
            }
            "-q" | "--quiet" => {
                quiet = true;
                i += 1;
            }
            _ if a.starts_with('-') => return None,
            _ => {
                if branch.is_some() {
                    // Explicit start-point or multiple args -> fallback.
                    return None;
                }
                branch = Some(a);
                i += 1;
            }
        }
    }

    let target_branch = branch?;
    if create {
        create_and_switch_branch(repo, target_branch, quiet, env)
    } else {
        switch_existing_branch(repo, target_branch, quiet, env)
    }
}

pub fn cmd_checkout(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    // Only handle unambiguous `git checkout [-q] -b <new-branch>`; everything else falls back!
    let mut quiet = false;
    let mut new_branch: Option<&str> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-b" => {
                if new_branch.is_some() {
                    return None;
                }
                new_branch = Some(args.get(i + 1)?.as_str());
                i += 2;
            }
            "-q" | "--quiet" => {
                quiet = true;
                i += 1;
            }
            _ => return None,
        }
    }
    let branch = new_branch?;
    create_and_switch_branch(repo, branch, quiet, env)
}

fn create_and_switch_branch(
    repo: &GitRepo,
    new_branch: &str,
    quiet: bool,
    env: &EnvView,
) -> Option<GitExecResult> {
    if switch::is_for_git(repo, env) || !is_valid_branch_name(new_branch) {
        return None;
    }

    let new_ref = format!("refs/heads/{new_branch}");
    if repo.store.resolve_ref(&new_ref).ok()?.is_some() {
        // Branch already exists -> fall back to real git for exact fatal error.
        return None;
    }

    // Current HEAD must point to a real commit (not unborn).
    let head_ref = repo.store.read_head().ok()?;
    let cur_branch_name = match &head_ref {
        HeadRef::Symbolic(r) => r.strip_prefix("refs/heads/").unwrap_or(r).to_string(),
        HeadRef::Detached(_) => return None,
    };
    let head_oid = repo.store.resolve_rev("HEAD").ok()??;

    // Real git does not lock the index for `switch -c`. The lock of HEAD comes first: without it
    // the branch would be there, and real git would then refuse to create it.
    let head_path = repo.git_dir.join("HEAD");
    let head_lock = LockFile::create(&repo.git_dir.join("HEAD.lock")).ok()?;
    head_lock
        .write(format!("ref: {new_ref}\n").as_bytes())
        .ok()?;
    let ref_path = repo.common_dir.join(&new_ref);
    write_ref_atomic(&ref_path, format!("{}\n", head_oid.to_hex()).as_bytes()).ok()?;
    if head_lock.rename(&head_path).is_err() {
        let _ = std::fs::remove_file(&ref_path);
        return err_res(128, Vec::new(), b"fatal: unable to update HEAD\n".to_vec());
    }

    if let Some((cname, cemail, cts, ctz)) = resolve_identity(repo, env, false) {
        append_reflog(
            repo,
            &repo.common_dir.join("logs").join(&new_ref),
            Oid::ZERO,
            head_oid,
            &cname,
            &cemail,
            cts,
            &ctz,
            "branch: Created from HEAD",
        );
        append_reflog(
            repo,
            &repo.git_dir.join("logs/HEAD"),
            head_oid,
            head_oid,
            &cname,
            &cemail,
            cts,
            &ctz,
            &format!("checkout: moving from {cur_branch_name} to {new_branch}"),
        );
    }

    let stderr = if quiet {
        Vec::new()
    } else {
        format!("Switched to a new branch '{new_branch}'\n").into_bytes()
    };
    ok_res(Vec::new(), stderr)
}

/// Whether `rel` has no `.git` component and no leading component below `wt` is a symbolic
/// link or a non-directory, so that a write or a removal at `rel` stays inside `wt`.
/// Missing components are fine.
fn leading_dirs_are_real(wt: &Path, rel: &str) -> bool {
    let mut cur = wt.to_path_buf();
    let comps: Vec<&str> = rel.split('/').collect();
    // `.git' in any case: real git refuses such a path.
    if comps.iter().any(|c| c.eq_ignore_ascii_case(".git")) {
        return false;
    }
    for c in &comps[..comps.len().saturating_sub(1)] {
        if c.is_empty() || *c == "." || *c == ".." {
            return false;
        }
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_dir() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            _ => return false,
        }
    }
    true
}

// ===========================================================================
// 4. `git worktree` (`list`, `add <path> <branch>`, `add -b <new> <path>`, `remove <path>`)
// ===========================================================================

pub fn cmd_worktree(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    let sub = args.first()?.as_str();
    match sub {
        "list" => cmd_worktree_list(repo, &args[1..]),
        "add" => cmd_worktree_add(repo, &args[1..], env),
        "remove" => cmd_worktree_remove(repo, &args[1..], env),
        _ => None,
    }
}

fn cmd_worktree_list(repo: &GitRepo, args: &[String]) -> Option<GitExecResult> {
    if !args.is_empty() {
        return None;
    }
    if gate(repo.config.has_core_abbrev, "config-abbrev") {
        return None;
    }

    stage("state");
    let mut rows: Vec<(String, String)> = Vec::new();

    // 1. Main worktree
    let main_path = if repo.config.bare {
        repo.common_dir.to_string_lossy().into_owned()
    } else {
        repo.common_dir.parent()?.to_string_lossy().into_owned()
    };
    let main_desc = if repo.config.bare {
        "(bare)".to_string()
    } else {
        describe_worktree_head(repo, &repo.common_dir)?
    };
    rows.push((main_path, main_desc));

    // 2. Linked worktrees sorted by directory name
    let wt_root = repo.common_dir.join("worktrees");
    if wt_root.is_dir() {
        let mut wt_dirs: Vec<PathBuf> = std::fs::read_dir(&wt_root)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        wt_dirs.sort();
        for wt_git in wt_dirs {
            let gitdir_txt = std::fs::read_to_string(wt_git.join("gitdir")).ok()?;
            let dot_git_path = PathBuf::from(gitdir_txt.trim());
            let wt_dir = dot_git_path.parent()?;
            let canon_wt = std::fs::canonicalize(wt_dir)
                .unwrap_or_else(|_| wt_dir.to_path_buf())
                .to_string_lossy()
                .into_owned();
            let desc = describe_worktree_head(repo, &wt_git)?;
            rows.push((canon_wt, desc));
        }
    }

    let max_path_len = rows.iter().map(|(p, _)| p.len()).max().unwrap_or(0);
    let mut out = Vec::new();
    for (path, desc) in rows {
        let line = format!("{path:<max_path_len$} {desc}\n");
        out.extend_from_slice(line.as_bytes());
    }
    ok_res(out, Vec::new())
}

fn describe_worktree_head(repo: &GitRepo, wt_git_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(wt_git_dir.join("HEAD")).ok()?;
    let line = raw.trim();
    if let Some(sym) = line.strip_prefix("ref:") {
        let refname = sym.trim();
        let short_branch = refname.strip_prefix("refs/heads/").unwrap_or(refname);
        let oid = repo.store.resolve_ref(refname).ok()??;
        let short_oid = repo.store.short_oid(&oid, None);
        Some(format!("{short_oid} [{short_branch}]"))
    } else if let Some(oid) = Oid::from_hex(line) {
        let short_oid = repo.store.short_oid(&oid, None);
        Some(format!("{short_oid} (detached HEAD)"))
    } else {
        None
    }
}

fn branch_checked_out_somewhere(repo: &GitRepo, refname: &str) -> bool {
    let check_dir = |dir: &Path| -> bool {
        if let Ok(raw) = std::fs::read_to_string(dir.join("HEAD")) {
            if let Some(r) = raw.trim().strip_prefix("ref:") {
                if r.trim() == refname {
                    return true;
                }
            }
        }
        for sub in ["rebase-merge/head-name", "rebase-apply/head-name"] {
            if let Ok(raw) = std::fs::read_to_string(dir.join(sub)) {
                if raw.trim() == refname {
                    return true;
                }
            }
        }
        false
    };
    if check_dir(&repo.common_dir) {
        return true;
    }
    if let Ok(rd) = std::fs::read_dir(repo.common_dir.join("worktrees")) {
        for e in rd.filter_map(|e| e.ok()) {
            if check_dir(&e.path()) {
                return true;
            }
        }
    }
    false
}

/// RAII rollback guard for `cmd_worktree_add`.
/// Removes newly created worktree directory and admin directory if the command
/// aborts or falls back before committing `wt_index` and refs.
struct WorktreeAddGuard {
    wt_dir: Option<PathBuf>,
    wt_admin: Option<PathBuf>,
    wt_root: PathBuf,
    committed: bool,
}

impl WorktreeAddGuard {
    fn new(wt_root: PathBuf) -> Self {
        WorktreeAddGuard {
            wt_dir: None,
            wt_admin: None,
            wt_root,
            committed: false,
        }
    }

    fn set_wt_dir(&mut self, dir: PathBuf) {
        self.wt_dir = Some(dir);
    }

    fn set_wt_admin(&mut self, admin: PathBuf) {
        self.wt_admin = Some(admin);
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for WorktreeAddGuard {
    fn drop(&mut self) {
        if !self.committed {
            if let Some(dir) = self.wt_dir.take() {
                let _ = std::fs::remove_dir_all(&dir);
            }
            if let Some(admin) = self.wt_admin.take() {
                let _ = std::fs::remove_dir_all(&admin);
            }
            let _ = std::fs::remove_dir(&self.wt_root);
        }
    }
}

enum WorktreeAddMode<'a> {
    ExistingBranch {
        branch: &'a str,
    },
    NewBranch {
        branch: String,
        start_point: &'a str,
    },
    CreateOrResetBranch {
        branch: &'a str,
        start_point: &'a str,
    },
    Detach {
        commit_ish: &'a str,
    },
}

enum WorktreeBranchAction {
    CheckoutExisting {
        branch: String,
        target_ref: String,
    },
    CreateNew {
        branch: String,
        target_ref: String,
        start_point_label: String,
    },
    ResetExisting {
        branch: String,
        target_ref: String,
        prev_oid: Oid,
        start_point_label: String,
    },
    Detached,
}

fn has_custom_auto_setup_config(repo: &GitRepo) -> bool {
    if let Some(v) = repo.config.get("branch.autosetupmerge") {
        let low = v.trim_matches(is_blank).to_ascii_lowercase();
        if !matches!(
            low.as_str(),
            "true" | "yes" | "on" | "1" | "false" | "no" | "off" | "0" | ""
        ) {
            return true;
        }
    }
    if let Some(v) = repo.config.get("branch.autosetuprebase") {
        let low = v.trim_matches(is_blank).to_ascii_lowercase();
        if !matches!(low.as_str(), "never" | "") {
            return true;
        }
    }
    false
}

fn is_remote_tracking_start_point(repo: &GitRepo, spec: &str) -> Option<bool> {
    if spec.starts_with("refs/remotes/") || spec.starts_with("remotes/") {
        return Some(true);
    }
    if spec.contains(['~', '^', ':']) {
        return Some(false);
    }
    if spec == "HEAD"
        || spec == "@"
        || repo
            .store
            .resolve_ref(&format!("refs/heads/{spec}"))
            .ok()?
            .is_some()
        || repo
            .store
            .resolve_ref(&format!("refs/tags/{spec}"))
            .ok()?
            .is_some()
    {
        return Some(false);
    }
    if repo
        .store
        .resolve_ref(&format!("refs/remotes/{spec}"))
        .ok()?
        .is_some()
        || repo
            .store
            .resolve_ref(&format!("refs/remotes/{spec}/HEAD"))
            .ok()?
            .is_some()
    {
        return Some(true);
    }
    Some(false)
}

fn cmd_worktree_add(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    if has_write_config_hazards(repo)
        || gate(repo.config.has_hooks_path, "config-hooks-path")
        || gate(repo.config.has_core_abbrev, "config-abbrev")
        || gate(repo.config.has_bad_column("branch"), "config-column")
        // git asks the conditions again for the branch and the git folder of the new worktree
        || gate(repo.config.has_include_if, "config-include")
        || gate(
            repo.config
                .get("worktree.userelativepaths")
                .and_then(parse_bool)
                == Some(true),
            "config-worktree",
        )
        || gate(
            repo.config.has_hook_config
                || has_executable_hook(
                    &repo.common_dir,
                    &["post-checkout", "post-index-change", "reference-transaction"],
                ),
            "hook",
        )
    {
        return None;
    }

    let mut opt_b: Option<&str> = None;
    let mut opt_cap_b: Option<&str> = None;
    let mut detach = false;
    let mut quiet = false;
    let mut after_dd = false;
    let mut positional: Vec<&str> = Vec::new();
    let mut i = 0usize;

    while i < args.len() {
        let a = args[i].as_str();
        if !after_dd {
            match a {
                "--" => {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                "-b" => {
                    if opt_b.is_some() || opt_cap_b.is_some() || detach {
                        return None;
                    }
                    opt_b = Some(args.get(i + 1)?.as_str());
                    i += 2;
                    continue;
                }
                "-B" => {
                    if opt_b.is_some() || opt_cap_b.is_some() || detach {
                        return None;
                    }
                    opt_cap_b = Some(args.get(i + 1)?.as_str());
                    i += 2;
                    continue;
                }
                "-d" | "--detach" => {
                    if opt_b.is_some() || opt_cap_b.is_some() {
                        return None;
                    }
                    detach = true;
                    i += 1;
                    continue;
                }
                "-q" | "--quiet" => {
                    quiet = true;
                    i += 1;
                    continue;
                }
                _ if a.starts_with("-b") && a.len() > 2 => {
                    if opt_b.is_some() || opt_cap_b.is_some() || detach {
                        return None;
                    }
                    opt_b = Some(&a[2..]);
                    i += 1;
                    continue;
                }
                _ if a.starts_with("-B") && a.len() > 2 => {
                    if opt_b.is_some() || opt_cap_b.is_some() || detach {
                        return None;
                    }
                    opt_cap_b = Some(&a[2..]);
                    i += 1;
                    continue;
                }
                _ if a.starts_with('-') => return None,
                _ => {}
            }
        }
        positional.push(a);
        i += 1;
    }

    if positional.is_empty() || positional.len() > 2 {
        return None;
    }
    let raw_path = positional[0];
    if raw_path.is_empty() {
        return None;
    }

    let mode = if let Some(nb) = opt_b {
        let start_point = positional.get(1).copied().unwrap_or("HEAD");
        WorktreeAddMode::NewBranch {
            branch: nb.to_string(),
            start_point,
        }
    } else if let Some(b) = opt_cap_b {
        let start_point = positional.get(1).copied().unwrap_or("HEAD");
        WorktreeAddMode::CreateOrResetBranch {
            branch: b,
            start_point,
        }
    } else if detach {
        let commit_ish = positional.get(1).copied().unwrap_or("HEAD");
        WorktreeAddMode::Detach { commit_ish }
    } else if positional.len() == 2 {
        WorktreeAddMode::ExistingBranch {
            branch: positional[1],
        }
    } else {
        // Single positional arg: `<path>`.
        if repo.config.get("worktree.guessremote").and_then(parse_bool) == Some(true) {
            return None;
        }
        if raw_path.ends_with('/') || raw_path == "." || raw_path == ".." {
            return None;
        }
        let derived = Path::new(raw_path).file_name()?.to_str()?;
        WorktreeAddMode::NewBranch {
            branch: derived.to_string(),
            start_point: "HEAD",
        }
    };

    stage("state");
    let (target_oid, action) = match mode {
        WorktreeAddMode::ExistingBranch { branch } => {
            if !is_valid_branch_name(branch) {
                return None;
            }
            let target_ref = format!("refs/heads/{branch}");
            if branch_checked_out_somewhere(repo, &target_ref) {
                return None;
            }
            let raw_oid = repo.store.resolve_ref(&target_ref).ok()??;
            let oid = repo.store.peel_tags(&raw_oid).ok()?;
            (
                oid,
                WorktreeBranchAction::CheckoutExisting {
                    branch: branch.to_string(),
                    target_ref,
                },
            )
        }
        WorktreeAddMode::NewBranch {
            branch,
            start_point,
        } => {
            if !is_valid_branch_name(&branch) || has_custom_auto_setup_config(repo) {
                return None;
            }
            let target_ref = format!("refs/heads/{branch}");
            if repo.store.resolve_ref(&target_ref).ok()?.is_some() {
                return None;
            }
            if is_remote_tracking_start_point(repo, start_point)? {
                return None;
            }
            let raw_oid = repo.store.resolve_rev(start_point).ok()??;
            let oid = repo.store.peel_tags(&raw_oid).ok()?;
            (
                oid,
                WorktreeBranchAction::CreateNew {
                    branch,
                    target_ref,
                    start_point_label: start_point.to_string(),
                },
            )
        }
        WorktreeAddMode::CreateOrResetBranch {
            branch,
            start_point,
        } => {
            if !is_valid_branch_name(branch) || has_custom_auto_setup_config(repo) {
                return None;
            }
            let target_ref = format!("refs/heads/{branch}");
            if branch_checked_out_somewhere(repo, &target_ref) {
                return None;
            }
            if is_remote_tracking_start_point(repo, start_point)? {
                return None;
            }
            let raw_oid = repo.store.resolve_rev(start_point).ok()??;
            let oid = repo.store.peel_tags(&raw_oid).ok()?;
            let action = match repo.store.resolve_ref(&target_ref).ok()? {
                Some(prev_oid) => WorktreeBranchAction::ResetExisting {
                    branch: branch.to_string(),
                    target_ref,
                    prev_oid,
                    start_point_label: start_point.to_string(),
                },
                None => WorktreeBranchAction::CreateNew {
                    branch: branch.to_string(),
                    target_ref,
                    start_point_label: start_point.to_string(),
                },
            };
            (oid, action)
        }
        WorktreeAddMode::Detach { commit_ish } => {
            let raw_oid = repo.store.resolve_rev(commit_ish).ok()??;
            let oid = repo.store.peel_tags(&raw_oid).ok()?;
            (oid, WorktreeBranchAction::Detached)
        }
    };

    let wt_path = {
        let p = Path::new(raw_path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo.cwd.join(p)
        }
    };
    if wt_path.symlink_metadata().is_ok() {
        return None;
    }

    // Resolve target commit & tree, checking for submodules/symlinks/attributes.
    let commit = repo.store.resolve_commit(&target_oid).ok()?;
    let tree_map = repo.store.flatten_tree(&commit.tree).ok()?;
    let symlinks_disabled = repo.config.get("core.symlinks").and_then(parse_bool) == Some(false);
    for &(m, _) in tree_map.values() {
        match m {
            0o100644 | 0o100755 => {}
            0o120000 if !symlinks_disabled => {}
            _ => return None, // submodules (`0o160000`), disabled symlinks, or unknown modes -> fallback
        }
    }
    let tree_paths: Vec<&[u8]> = tree_map.keys().map(|k| k.as_slice()).collect();
    if gate(
        has_risky_gitattributes(repo.work_tree.as_deref(), &repo.common_dir, &tree_paths),
        "attributes",
    ) {
        return None;
    }
    // Check if `.gitattributes` inside target tree has risky attributes!
    for (p, &(_, oid)) in &tree_map {
        if p == b".gitattributes" || p.ends_with(b"/.gitattributes") {
            let obj = repo.store.read_object(&oid).ok()?;
            if let Ok(text) = std::str::from_utf8(&obj.data) {
                if text.lines().any(|l| {
                    let t = l.trim();
                    !t.is_empty() && !t.starts_with('#')
                }) {
                    return None;
                }
            } else {
                return None;
            }
        }
    }

    let wt_root = repo.common_dir.join("worktrees");
    let mut guard = WorktreeAddGuard::new(wt_root.clone());

    // Create target worktree directory atomically and canonicalize.
    if let Some(parent) = wt_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).ok()?;
        }
    }
    std::fs::create_dir(&wt_path).ok()?;
    guard.set_wt_dir(wt_path.clone());
    let canon_wt = std::fs::canonicalize(&wt_path).ok()?;
    guard.set_wt_dir(canon_wt.clone());
    let base_name = canon_wt.file_name()?.to_string_lossy().into_owned();

    // Pick unique `<common_dir>/worktrees/<name>` atomically.
    std::fs::create_dir_all(&wt_root).ok()?;
    let mut wt_admin = wt_root.join(&base_name);
    let mut suffix = 1usize;
    loop {
        match std::fs::create_dir(&wt_admin) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                wt_admin = wt_root.join(format!("{base_name}{suffix}"));
                suffix += 1;
            }
            Err(_) => return None,
        }
    }
    guard.set_wt_admin(wt_admin.clone());

    // Populate working tree files via APFS CoW / ObjectStore engine and commit v2 index.
    let (entries, _stats) =
        crate::git::worktree_apfs::populate_worktree(repo, env, &canon_wt, &tree_map)?;
    let wt_index = GitIndex {
        version: 2,
        entries,
        ..Default::default()
    };
    let lock = IndexLock::acquire(&wt_admin).ok()?;
    lock.commit(&wt_index.serialize_v2()).ok()?;

    // Write admin metadata (`gitdir`, `commondir`, `HEAD`) and `.git` gitfile first;
    // defer mutating shared branch refs (`refs/heads/<branch>`) until the very last
    // fallible step so any error before commit rolls back cleanly with zero ref side effects.
    let dot_git_in_wt = canon_wt.join(".git");
    // `HEAD` is first: real git skips an admin folder without `gitdir`, but `git fsck` fails on
    // one with `gitdir` and no `HEAD`, which a signal at the `HEAD` lock would leave.
    let head_content = match &action {
        WorktreeBranchAction::CheckoutExisting { target_ref, .. }
        | WorktreeBranchAction::CreateNew { target_ref, .. }
        | WorktreeBranchAction::ResetExisting { target_ref, .. } => {
            format!("ref: {target_ref}\n")
        }
        WorktreeBranchAction::Detached => format!("{}\n", target_oid.to_hex()),
    };
    write_ref_atomic(&wt_admin.join("HEAD"), head_content.as_bytes()).ok()?;
    std::fs::write(
        wt_admin.join("gitdir"),
        format!("{}\n", dot_git_in_wt.display()),
    )
    .ok()?;
    std::fs::write(wt_admin.join("commondir"), "../..\n").ok()?;
    std::fs::write(&dot_git_in_wt, format!("gitdir: {}\n", wt_admin.display())).ok()?;

    match &action {
        WorktreeBranchAction::CreateNew { target_ref, .. }
        | WorktreeBranchAction::ResetExisting { target_ref, .. } => {
            write_ref_atomic(
                &repo.common_dir.join(target_ref),
                format!("{}\n", target_oid.to_hex()).as_bytes(),
            )
            .ok()?;
        }
        WorktreeBranchAction::CheckoutExisting { .. } | WorktreeBranchAction::Detached => {}
    }

    guard.commit();

    match &action {
        WorktreeBranchAction::CreateNew {
            target_ref,
            start_point_label,
            ..
        } => {
            if let Some((cname, cemail, cts, ctz)) = resolve_identity(repo, env, false) {
                append_reflog(
                    repo,
                    &repo.common_dir.join("logs").join(target_ref),
                    Oid::ZERO,
                    target_oid,
                    &cname,
                    &cemail,
                    cts,
                    &ctz,
                    &format!("branch: Created from {start_point_label}"),
                );
            }
        }
        WorktreeBranchAction::ResetExisting {
            target_ref,
            prev_oid,
            start_point_label,
            ..
        } => {
            if let Some((cname, cemail, cts, ctz)) = resolve_identity(repo, env, false) {
                append_reflog(
                    repo,
                    &repo.common_dir.join("logs").join(target_ref),
                    *prev_oid,
                    target_oid,
                    &cname,
                    &cemail,
                    cts,
                    &ctz,
                    &format!("branch: Reset to {start_point_label}"),
                );
            }
        }
        WorktreeBranchAction::CheckoutExisting { .. } | WorktreeBranchAction::Detached => {}
    }

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if !quiet {
        let short = repo.store.short_oid(&target_oid, None);
        let prep = match &action {
            WorktreeBranchAction::CheckoutExisting { branch, .. } => {
                format!("Preparing worktree (checking out '{branch}')\n")
            }
            WorktreeBranchAction::CreateNew { branch, .. } => {
                format!("Preparing worktree (new branch '{branch}')\n")
            }
            WorktreeBranchAction::ResetExisting {
                branch, prev_oid, ..
            } => {
                let prev_short = repo.store.short_oid(prev_oid, None);
                format!("Preparing worktree (resetting branch '{branch}'; was at {prev_short})\n")
            }
            WorktreeBranchAction::Detached => {
                format!("Preparing worktree (detached HEAD {short})\n")
            }
        };
        stderr.extend_from_slice(prep.as_bytes());
        let subj = commit_subject(&commit.message);
        stdout.extend_from_slice(format!("HEAD is now at {short} {subj}\n").as_bytes());
    }
    ok_res(stdout, stderr)
}

fn cmd_worktree_remove(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    if gate(repo.config.has_hooks_path, "config-hooks-path")
        || gate(
            repo.config.has_hook_config
                || has_executable_hook(&repo.common_dir, &["post-index-change"]),
            "hook",
        )
    {
        return None;
    }
    if args.len() != 1 || args[0].starts_with('-') {
        // `--force` / `-f` or unknown flags -> blocked by guard / fallback.
        return None;
    }
    let raw_path = &args[0];
    let wt_path = {
        let p = Path::new(raw_path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo.cwd.join(p)
        }
    };
    let canon_wt = std::fs::canonicalize(&wt_path).ok()?;
    // Cannot remove the main worktree or current worktree cleanly -> fallback.
    if repo.work_tree.as_deref() == Some(canon_wt.as_path()) {
        return None;
    }

    let wt_root = repo.common_dir.join("worktrees");
    let mut matched_admin: Option<PathBuf> = None;
    for entry in std::fs::read_dir(&wt_root).ok()?.filter_map(|e| e.ok()) {
        let admin = entry.path();
        if let Ok(gitdir_txt) = std::fs::read_to_string(admin.join("gitdir")) {
            let dot_git = PathBuf::from(gitdir_txt.trim());
            if let Some(parent) = dot_git.parent() {
                if std::fs::canonicalize(parent).ok().as_deref() == Some(canon_wt.as_path()) {
                    matched_admin = Some(admin);
                    break;
                }
            }
        }
    }
    let admin_dir = matched_admin?;
    if admin_dir.join("locked").exists() {
        return None;
    }

    // Verify worktree is 100% clean (no staged/unstaged modifications, no untracked files).
    let wt_index = GitIndex::load(&admin_dir).ok()?;
    if wt_index.has_conflicts || wt_index.has_sparse_or_split {
        return None;
    }
    let wt_head_raw = std::fs::read_to_string(admin_dir.join("HEAD")).ok()?;
    let wt_head_oid = if let Some(sym) = wt_head_raw.trim().strip_prefix("ref:") {
        repo.store.resolve_ref(sym.trim()).ok()??
    } else {
        Oid::from_hex(wt_head_raw.trim())?
    };
    let wt_tree_oid = repo.store.resolve_tree(&wt_head_oid).ok()?;
    let wt_tree = repo.store.flatten_tree(&wt_tree_oid).ok()?;
    if wt_tree.len() != wt_index.entries.len() {
        return None;
    }
    for e in &wt_index.entries {
        match wt_tree.get(&e.path) {
            Some(&(m, o)) if m == e.mode && o == e.oid => {}
            _ => return None,
        }
        if worktree_status_for_entry(&canon_wt, &wt_index, e, env)? != b' ' {
            return None;
        }
    }
    let mut ignore_stack = GitIgnoreStack::load_root(&repo.common_dir).ok()?;
    let tracked_set: HashSet<&[u8]> = wt_index.entries.iter().map(|e| e.path.as_slice()).collect();
    let tracked_dirs = build_tracked_dirs(&wt_index.entries);
    let mut untracked = BTreeMap::new();
    walk_untracked(
        &canon_wt,
        &[],
        UntrackedMode::Normal,
        &tracked_set,
        &tracked_dirs,
        &mut ignore_stack,
        &mut untracked,
    )
    .ok()?;
    if !untracked.is_empty() {
        return None;
    }

    std::fs::remove_dir_all(&canon_wt).ok()?;
    std::fs::remove_dir_all(&admin_dir).ok()?;
    let _ = std::fs::remove_dir(&wt_root); // removes only if now empty
    ok_res(Vec::new(), Vec::new())
}

// ===========================================================================
// 5. `git fetch` & `git push` (local `file://` / bare repo paths only)
// ===========================================================================

/// The path that `url` names on this machine. Git resolves a relative path from the top of
/// the worktree, which is not the directory of the rush process after `git -C`.
fn resolve_local_remote_path(url: &str, top: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = url.strip_prefix("file://") {
        // Only local `file:///path` (no hostname). Git decodes `%XX` here, but not in a plain
        // path. Undecoded, it can be the name of another repository (issue 290).
        if rest.starts_with('/') && !rest.contains('%') {
            return Some(PathBuf::from(rest));
        }
        return None;
    }
    if url.is_empty() || url.contains("://") || url.contains(':') {
        // SSH / HTTPS / git:// / scp-like remote -> fallback to real git!
        return None;
    }
    // Git expands `~`. Blanks at the start can be ones that git skips in a config value.
    if url.starts_with(['~', ' ', '\t']) {
        return None;
    }
    let mut p = PathBuf::from(url);
    if p.is_relative() {
        p = top?.join(p);
    }
    if p.exists() {
        Some(p)
    } else {
        None
    }
}

/// The URL that the argument `name` stands for, and whether `name` is a configured remote.
/// `None` if git takes the URL from `remotes/<name>` or `branches/<name>` (issue 303), or
/// ignores the settings of `name`, as for one that starts with `/`.
fn local_remote_url(repo: &GitRepo, name: &str) -> Option<(String, bool)> {
    if let Some(url) = repo.config.get(&format!("remote.{name}.url")) {
        if gate(name.starts_with('/'), "config-push") {
            return None;
        }
        return Some((url.to_string(), true));
    }
    // A name with `/' has no such file.
    let has_file = !name.contains('/')
        && ["remotes", "branches"].iter().any(|dir| {
            let file = repo.common_dir.join(dir).join(name);
            file.symlink_metadata().is_ok()
        });
    if gate(has_file, "config-push") {
        return None;
    }
    Some((name.to_string(), false))
}

/// Whether git takes `git_dir` for a repository, as far as rush can tell. Git also asks for
/// `refs` and a valid `HEAD`, and reads the refs of a `commondir` in another place (issue 312).
fn is_whole_repository(git_dir: &Path) -> bool {
    has_valid_head(git_dir)
        && git_dir.join("refs").is_dir()
        && git_dir.join("commondir").symlink_metadata().is_err()
}

/// Whether `HEAD` is a symbolic ref below `refs/` or an object id.
fn has_valid_head(git_dir: &Path) -> bool {
    let head = git_dir.join("HEAD");
    let to_ref = |target: &str| target.starts_with("refs/");
    match std::fs::read_link(&head) {
        Ok(link) => link.to_str().is_some_and(to_ref),
        Err(_) => std::fs::read_to_string(&head).is_ok_and(|text| {
            let text = text.trim_end();
            match text.strip_prefix("ref:") {
                Some(target) => to_ref(target.trim_start()),
                None => text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit()),
            }
        }),
    }
}

fn open_local_remote_store(
    remote_path: &Path,
    env: &EnvView,
) -> Option<(PathBuf, GitConfig, ObjectStore)> {
    let is_repo = |dir: &Path| dir.join("HEAD").is_file() && dir.join("objects").is_dir();
    let dot_git = remote_path.join(".git");
    let git_dir = if is_repo(remote_path) {
        // Git looks at `<path>/.git` first, and takes it, fails on it or passes over it
        // (issue 302). Whatever is there is left to git.
        if gate(dot_git.symlink_metadata().is_ok(), "repository") {
            return None;
        }
        std::fs::canonicalize(remote_path).ok()?
    } else if is_repo(&dot_git) {
        std::fs::canonicalize(&dot_git).ok()?
    } else {
        return None;
    };
    // Git passes over a repository that is not whole, and takes the next path or fails.
    if gate(!is_whole_repository(&git_dir), "repository") {
        return None;
    }
    let cfg = GitConfig::load(&git_dir, env)?;
    let store = ObjectStore::new(git_dir.clone(), git_dir.clone()).ok()?;
    Some((git_dir, cfg, store))
}

pub fn cmd_fetch(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    if gate(repo.config.has_hooks_path, "config-hooks-path")
        || gate(
            repo.config.has_hook_config
                || has_executable_hook(&repo.common_dir, &["reference-transaction"]),
            "hook",
        )
        || gate(repo.config.has_core_abbrev, "config-abbrev")
    {
        return None;
    }

    let mut quiet = false;
    let mut positional: Vec<&str> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-q" | "--quiet" => quiet = true,
            _ if arg.starts_with('-') => return None,
            a => positional.push(a),
        }
    }
    if positional.len() > 2 {
        return None;
    }

    let remote_name = positional.first().copied().unwrap_or("origin");
    let specific_branch = positional.get(1).copied();
    if let Some(b) = specific_branch {
        if b.contains(':') || !is_valid_branch_name(b) {
            return None;
        }
    }

    let (remote_url, is_named_remote) = local_remote_url(repo, remote_name)?;
    let remote_path = resolve_local_remote_path(&remote_url, repo.work_tree.as_deref())?;
    let (_, _, remote_store) = open_local_remote_store(&remote_path, env)?;

    if is_named_remote {
        let expected_spec = format!("+refs/heads/*:refs/remotes/{remote_name}/*");
        if let Some(spec) = repo.config.get(&format!("remote.{remote_name}.fetch")) {
            if spec != expected_spec {
                return None;
            }
        }
    }

    // If remote has tags we don't have yet, fall back so tag auto-following matches git.
    let remote_tags = remote_store.list_refs("refs/tags/").ok()?;
    for (tname, _) in &remote_tags {
        repo.store.resolve_ref(tname).ok()??;
    }

    let mut remote_branches: Vec<(String, Oid)> = Vec::new();
    if let Some(b) = specific_branch {
        let oid = remote_store
            .resolve_ref(&format!("refs/heads/{b}"))
            .ok()??;
        remote_branches.push((b.to_string(), oid));
    } else {
        for (refname, _) in remote_store.list_refs("refs/heads/").ok()? {
            if let Some(short) = refname.strip_prefix("refs/heads/") {
                if let Some(oid) = remote_store.resolve_ref(&refname).ok()? {
                    remote_branches.push((short.to_string(), oid));
                }
            }
        }
    }

    let mut updates: Vec<(String, Option<Oid>, Oid, bool)> = Vec::new(); // (branch, old, new, forced)
    let mut fetch_head_lines = String::new();
    let display_from = remote_url
        .strip_suffix(".git")
        .unwrap_or(&remote_url)
        .to_string();

    for (idx, (branch, new_oid)) in remote_branches.iter().enumerate() {
        remote_store
            .copy_reachable_objects(&repo.store, new_oid)
            .ok()?;

        if is_named_remote {
            let local_ref = format!("refs/remotes/{remote_name}/{branch}");
            let old_oid = repo.store.resolve_ref(&local_ref).ok()?;
            if old_oid != Some(*new_oid) {
                let forced = match old_oid {
                    Some(old) => !repo.store.is_ancestor(&old, new_oid).unwrap_or(false),
                    None => false,
                };
                write_ref_atomic(
                    &repo.common_dir.join(&local_ref),
                    format!("{}\n", new_oid.to_hex()).as_bytes(),
                )
                .ok()?;
                updates.push((branch.clone(), old_oid, *new_oid, forced));
            }
        } else {
            updates.push((branch.clone(), None, *new_oid, false));
        }

        let merge_marker = if specific_branch.is_some() && idx == 0 {
            ""
        } else {
            "not-for-merge"
        };
        let _ = writeln!(
            &mut fetch_head_lines,
            "{}\t{}\tbranch '{}' of {}",
            new_oid.to_hex(),
            merge_marker,
            branch,
            display_from
        );
    }

    if !fetch_head_lines.is_empty() {
        let _ = std::fs::write(repo.git_dir.join("FETCH_HEAD"), fetch_head_lines.as_bytes());
    }

    // Match Git 2.48+ auto-setting `refs/remotes/<remote>/HEAD` when absent.
    if is_named_remote && specific_branch.is_none() {
        let remote_head_ref = format!("refs/remotes/{remote_name}/HEAD");
        if repo
            .store
            .read_ref_raw(&remote_head_ref)
            .ok()
            .flatten()
            .is_none()
        {
            if let Ok(HeadRef::Symbolic(sym)) = remote_store.read_head() {
                if let Some(def_branch) = sym.strip_prefix("refs/heads/") {
                    let tracking = format!("refs/remotes/{remote_name}/{def_branch}");
                    if repo.store.resolve_ref(&tracking).ok().flatten().is_some() {
                        let _ = write_ref_atomic(
                            &repo.common_dir.join(&remote_head_ref),
                            format!("ref: {tracking}\n").as_bytes(),
                        );
                    }
                }
            }
        }
    }

    let mut stderr = Vec::new();
    if !quiet && !updates.is_empty() {
        let mut s = format!("From {display_from}\n");
        let col_width = updates
            .iter()
            .map(|(b, _, _, _)| b.len())
            .max()
            .unwrap_or(0)
            .max(10);
        for (branch, old_oid, new_oid, forced) in &updates {
            let dst = if is_named_remote {
                format!("{remote_name}/{branch}")
            } else {
                "FETCH_HEAD".to_string()
            };
            match old_oid {
                None => {
                    let _ = writeln!(&mut s, " * [new branch]      {branch:<col_width$} -> {dst}");
                }
                Some(old) => {
                    let o7 = repo.store.short_oid(old, None);
                    let n7 = repo.store.short_oid(new_oid, None);
                    if *forced {
                        let _ = writeln!(
                            &mut s,
                            " + {o7}...{n7} {branch:<col_width$} -> {dst}  (forced update)"
                        );
                    } else {
                        let _ = writeln!(&mut s, "   {o7}..{n7}  {branch:<col_width$} -> {dst}");
                    }
                }
            }
        }
        stderr = s.into_bytes();
    }

    ok_res(Vec::new(), stderr)
}

/// Whether the remote, the URL and the refs of this push are the ones this path computes.
/// Real git also reads `pushurl`, `pushRemote`, `remote.pushDefault`, `insteadOf`,
/// `pushInsteadOf`, `remote.<name>.push`, more than one URL, `push.*` and the upstream of
/// the branch; any of these goes to real git.
fn push_target_is_plain(
    repo: &GitRepo,
    remote_name: &str,
    cur_branch: Option<&str>,
    positional: &[&str],
) -> bool {
    let cfg = &repo.config;
    let remote_prefix = format!("remote.{remote_name}.");
    for (key, value) in &cfg.entries {
        if key.starts_with("url.")
            && (key.ends_with(".insteadof") || key.ends_with(".pushinsteadof"))
        {
            return false;
        }
        if key.starts_with("push.") && !(key == "push.default" && value == "simple") {
            return false;
        }
        // Git warns about a remote whose name starts with `/`, and ignores it.
        if gate(key.starts_with("remote./"), "config-push") {
            return false;
        }
        if key == "remote.pushdefault"
            || (key.starts_with("branch.") && key.ends_with(".pushremote"))
        {
            return false;
        }
        if let Some(rest) = key.strip_prefix(&remote_prefix) {
            if rest != "url" && rest != "fetch" {
                return false;
            }
        }
    }
    if cfg.repeated.contains(&format!("{remote_prefix}url")) {
        return false;
    }
    if positional.len() < 2 {
        // Git refuses a branch with two upstreams.
        let twice = |key: &str| {
            cur_branch.is_some_and(|b| cfg.repeated.contains(&format!("branch.{b}.{key}")))
        };
        if gate(twice("remote") || twice("merge"), "config-push") {
            return false;
        }
        // No refspec: with `push.default=simple' git pushes the branch to its upstream of
        // the same name on the same remote, and refuses a branch without one.
        let Some(b) = cur_branch else {
            return false;
        };
        if cfg.get(&format!("branch.{b}.remote")) != Some(remote_name)
            || cfg.get(&format!("branch.{b}.merge")) != Some(format!("refs/heads/{b}").as_str())
        {
            return false;
        }
    }
    true
}

/// Whether git finds `name` in another place than `refs/heads/<name>`, or finds a symbolic ref
/// there. It then pushes another ref than rush would, or refuses the push.
fn is_more_than_a_branch(store: &ObjectStore, name: &str) -> bool {
    let is_free = |full: String| matches!(store.read_ref_raw(&full), Ok(None));
    !(is_free(format!("refs/{name}"))
        && is_free(format!("refs/tags/{name}"))
        && is_free(format!("refs/remotes/{name}"))
        && is_free(format!("refs/remotes/{name}/HEAD")))
        || matches!(
            store.read_ref_raw(&format!("refs/heads/{name}")),
            Err(_) | Ok(Some(RefTarget::Symbolic(_)))
        )
}

/// Whether the branch file has this name, also in case. A file system that ignores case opens
/// `main` for `MAIN`, but git knows only `main`. A branch in `packed-refs` has no file.
fn has_exact_file_name(git_dir: &Path, name: &str) -> bool {
    let full = Path::new("refs/heads").join(name);
    std::fs::canonicalize(git_dir.join(&full)).map_or(true, |real| real.ends_with(&full))
}

/// Whether another branch has this name in another case, or one of the two names is a
/// directory of the other. The files alone do not show it: a branch can be in `packed-refs`.
fn conflicts_with_a_branch(store: &ObjectStore, name: &str) -> bool {
    let Ok(branches) = store.list_refs("refs/heads/") else {
        return true;
    };
    branches.iter().any(|(full, _)| {
        let other = &full["refs/heads/".len()..];
        let (long, short) = if other.len() > name.len() {
            (other.as_bytes(), name.as_bytes())
        } else {
            (name.as_bytes(), other.as_bytes())
        };
        other != name
            && long[..short.len()].eq_ignore_ascii_case(short)
            && matches!(long.get(short.len()), None | Some(b'/'))
    })
}

/// Whether a setting of the remote can make git refuse the push or do more than to move the
/// ref. Git also adds to a reflog that exists, whatever the setting is.
fn push_needs_remote_config(git_dir: &Path, cfg: &GitConfig) -> bool {
    (cfg.entries.contains_key("core.logallrefupdates") && cfg.log_all_ref_updates != Some(false))
        || git_dir.join("logs").exists()
        || cfg.get(WORK_TREE).is_some()
        || cfg
            .entries
            .keys()
            .any(|key| key.starts_with("receive.") || key.starts_with("transfer."))
}

/// Whether git sees another history here than the commits have: a shallow clone, `git replace`
/// or grafts.
fn has_altered_history(repo: &GitRepo) -> bool {
    repo.common_dir.join("shallow").exists()
        || repo.common_dir.join("info/grafts").exists()
        || !matches!(repo.store.list_refs("refs/replace/"), Ok(refs) if refs.is_empty())
}

/// Whether git would push from this repository, with the settings that rush has read.
fn push_source_is_plain(repo: &GitRepo) -> bool {
    // Git passes over a broken `.git` and uses the repository above it.
    let whole = has_valid_head(&repo.git_dir) && repo.common_dir.join("refs").is_dir();
    let bare_refused = repo.work_tree.is_none()
        && (repo.config.get("safe.barerepository")).is_some_and(|v| v != "all");
    !gate(!whole, "repository") && !gate(bare_refused, "config-push")
}

pub fn cmd_push(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    if gate(repo.config.has_hooks_path, "config-hooks-path")
        || gate(repo.config.has_core_abbrev, "config-abbrev")
        || gate(
            repo.config.has_hook_config
                || has_executable_hook(&repo.common_dir, &["pre-push", "reference-transaction"]),
            "hook",
        )
        || gate(
            repo.config
                .entries
                .keys()
                .any(|key| key.starts_with("protocol.") && key.ends_with(".allow")),
            "config-push",
        )
    {
        return None;
    }

    let mut quiet = false;
    let mut positional: Vec<&str> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-q" | "--quiet" => quiet = true,
            // Force, delete, upstream, tags, mirror, dry-run -> guard / fallback!
            _ if arg.starts_with('-') => return None,
            a => positional.push(a),
        }
    }
    if positional.len() > 2 {
        return None;
    }

    stage("state");
    if !push_source_is_plain(repo) {
        return None;
    }
    let cur_branch = match repo.store.read_head().ok()? {
        HeadRef::Symbolic(r) => r.strip_prefix("refs/heads/").map(|s| s.to_string()),
        HeadRef::Detached(_) => None,
    };

    let remote_name = if let Some(&r) = positional.first() {
        r.to_string()
    } else if let Some(ref b) = cur_branch {
        repo.config
            .get(&format!("branch.{b}.remote"))
            .unwrap_or("origin")
            .to_string()
    } else {
        return None;
    };
    if !push_target_is_plain(repo, &remote_name, cur_branch.as_deref(), &positional) {
        return None;
    }

    let (src_branch, dst_branch) = if let Some(&refspec) = positional.get(1) {
        if refspec.starts_with('+') || refspec.starts_with(':') {
            return None; // force or delete refspec -> guard / fallback
        }
        if let Some((s, d)) = refspec.split_once(':') {
            if s.is_empty() || d.is_empty() || !is_valid_branch_name(s) || !is_valid_branch_name(d)
            {
                return None;
            }
            (s.to_string(), d.to_string())
        } else {
            if !is_valid_branch_name(refspec) {
                return None;
            }
            (refspec.to_string(), refspec.to_string())
        }
    } else {
        let b = cur_branch?;
        (b.clone(), b)
    };
    // Below, both names are branches without `refs/heads/`.
    // Git can change the form of a letter that is not ASCII (`core.precomposeUnicode`).
    if gate(
        [&src_branch, &dst_branch]
            .iter()
            .any(|name| name.starts_with("refs/") || !name.is_ascii()),
        "arguments",
    ) {
        return None;
    }

    let (remote_url, is_named_remote) = local_remote_url(repo, &remote_name)?;
    // Git can change the form of a letter that is not ASCII in an argument
    // (`core.precomposeUnicode`), but not in the settings. The settings are left to git until
    // the tracking ref gets all that git does with it (issue 259).
    if !remote_name.is_ascii() || !remote_url.is_ascii() {
        return None;
    }
    // In a subdirectory, git can resolve a relative path from another place.
    if !remote_url.starts_with("file://")
        && !remote_url.starts_with('/')
        && repo.work_tree.as_ref() != Some(&repo.cwd)
    {
        return None;
    }
    let remote_path = resolve_local_remote_path(&remote_url, repo.work_tree.as_deref())?;
    let (remote_git_dir, remote_cfg, remote_store) = open_local_remote_store(&remote_path, env)?;

    // Only push in-process to bare local remotes with no server-side hooks.
    if gate(!remote_cfg.bare, "state")
        || gate(remote_cfg.has_hooks_path, "config-hooks-path")
        || gate(
            remote_cfg.has_hook_config
                || has_executable_hook(
                    &remote_git_dir,
                    &[
                        "pre-receive",
                        "update",
                        "post-receive",
                        "post-update",
                        "proc-receive",
                        "reference-transaction",
                    ],
                ),
            "hook",
        )
    {
        return None;
    }
    if gate(
        push_needs_remote_config(&remote_git_dir, &remote_cfg),
        "config-push",
    ) || gate(
        remote_cfg.entries.contains_key("core.sharedrepository"),
        "config-shared",
    ) {
        return None;
    }
    // Git refuses to update a branch that a linked worktree of the remote uses.
    if has_altered_history(repo)
        || remote_git_dir.join("worktrees").exists()
        || !has_exact_file_name(&repo.common_dir, &src_branch)
        || is_more_than_a_branch(&repo.store, &src_branch)
        || is_more_than_a_branch(&remote_store, &dst_branch)
        || conflicts_with_a_branch(&remote_store, &dst_branch)
    {
        return None;
    }

    let local_oid = repo
        .store
        .resolve_ref(&format!("refs/heads/{src_branch}"))
        .ok()??;
    let dst_ref = format!("refs/heads/{dst_branch}");
    let remote_old_oid = remote_store.resolve_ref(&dst_ref).ok()?;

    if remote_old_oid == Some(local_oid) {
        let stderr = if quiet {
            Vec::new()
        } else {
            b"Everything up-to-date\n".to_vec()
        };
        return ok_res(Vec::new(), stderr);
    }

    // Fast-forward verification
    if let Some(old_oid) = remote_old_oid {
        let is_ff = repo.store.object_exists(&old_oid)
            && repo
                .store
                .is_ancestor(&old_oid, &local_oid)
                .unwrap_or(false);
        if !is_ff {
            let msg = format!(
                "To {remote_url}\n ! [rejected]        {src_branch} -> {dst_branch} (non-fast-forward)\nerror: failed to push some refs to '{remote_url}'\nhint: Updates were rejected because the tip of your current branch is behind\nhint: its remote counterpart. If you want to integrate the remote changes,\nhint: use 'git pull' before pushing again.\nhint: See the 'Note about fast-forwards' in 'git push --help' for details.\n"
            );
            return err_res(1, Vec::new(), msg.into_bytes());
        }
    }

    // Copy missing reachable objects into remote bare repo.
    repo.store
        .copy_reachable_objects(&remote_store, &local_oid)
        .ok()?;

    // Atomically update remote branch ref.
    write_ref_atomic(
        &remote_git_dir.join(&dst_ref),
        format!("{}\n", local_oid.to_hex()).as_bytes(),
    )
    .ok()?;

    // Update local remote-tracking ref if named remote has standard fetch refspec.
    if is_named_remote {
        let expected_spec = format!("+refs/heads/*:refs/remotes/{remote_name}/*");
        if repo.config.get(&format!("remote.{remote_name}.fetch")) == Some(expected_spec.as_str()) {
            let tracking = repo
                .common_dir
                .join(format!("refs/remotes/{remote_name}/{dst_branch}"));
            let _ = write_ref_atomic(&tracking, format!("{}\n", local_oid.to_hex()).as_bytes());
        }
    }

    let mut stderr = Vec::new();
    if !quiet {
        let mut s = format!("To {remote_url}\n");
        match remote_old_oid {
            None => {
                let _ = writeln!(&mut s, " * [new branch]      {src_branch} -> {dst_branch}");
            }
            Some(old) => {
                let o7 = repo.store.short_oid(&old, None);
                let n7 = repo.store.short_oid(&local_oid, None);
                let _ = writeln!(&mut s, "   {o7}..{n7}  {src_branch} -> {dst_branch}");
            }
        }
        stderr = s.into_bytes();
    }

    ok_res(Vec::new(), stderr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_remote_starts_at_the_top_of_the_worktree() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let found = resolve_local_remote_path("git", Some(&src));
        assert_eq!(found, Some(src.join("git")));
        assert_eq!(resolve_local_remote_path("git", None), None);
        assert_eq!(resolve_local_remote_path("", Some(&src)), None);
    }

    #[test]
    fn git_write_helpers_dates_tree_cmp_and_ignore_checks() {
        // parse_git_date_env
        assert_eq!(
            parse_git_date_env("1734150000 +0800"),
            Some((1734150000, "+0800".to_string()))
        );
        assert_eq!(
            parse_git_date_env("@1734150000 -0500"),
            Some((1734150000, "-0500".to_string()))
        );
        assert!(parse_git_date_env("@1734150000").is_some());
        assert!(parse_git_date_env("not-a-date").is_none());
        assert!(parse_git_date_env("1734150000 +99").is_none());

        // tree_entry_order (trees sort as if trailing '/')
        assert_eq!(
            tree_entry_order((b"foo", false), (b"foo", true)),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            tree_entry_order((b"foo-bar", false), (b"foo", true)),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            tree_entry_order((b"foo", true), (b"foo", true)),
            std::cmp::Ordering::Equal
        );

        // is_path_possibly_ignored coverage (comments, blanks, globs, dir trailing '/', exact match, nested .gitignore, .git/info/exclude)
        let tmp = std::env::temp_dir().join(format!("rush-gitign-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let wt = tmp.join("wt");
        std::fs::create_dir_all(wt.join("sub/dir")).unwrap();
        std::fs::write(
            wt.join(".gitignore"),
            "# comment\n\n*.log\nbuild/\nsecret.txt\n!keep.log\n",
        )
        .unwrap();
        std::fs::write(wt.join("sub/.gitignore"), "local_ign\n").unwrap();
        let gd = tmp.join("gitdir");
        let ign = |p: &str| is_path_possibly_ignored(&wt, &gd, None, p);
        assert_eq!(ign("a.log"), Some(true));
        assert_eq!(ign("build/out.o"), Some(true));
        assert_eq!(ign("secret.txt"), Some(true));
        assert_eq!(ign("sub/local_ign"), Some(true));
        assert_eq!(ign("sub/clean.rs"), Some(false));
        // a trailing `/' matches directories only; a leading `/' only at its own level
        assert_eq!(ign("build"), Some(false));
        std::fs::write(wt.join("sub/.gitignore"), "/top\n").unwrap();
        assert_eq!(ign("sub/top"), Some(true));
        assert_eq!(ign("sub/dir/top"), Some(false));
        assert_eq!(ign("top"), Some(false));
        // case, the global file, `info/exclude', forms this check does not read
        assert_eq!(ign("SECRET.TXT"), Some(true));
        std::fs::create_dir_all(gd.join("info")).unwrap();
        std::fs::write(gd.join("info/exclude"), "*.tmp\n").unwrap();
        assert_eq!(ign("sub/x.tmp"), Some(true));
        let global = tmp.join("global-ignore");
        std::fs::write(&global, ".env\n").unwrap();
        assert_eq!(
            is_path_possibly_ignored(&wt, &gd, Some(&global), "sub/.env"),
            Some(true)
        );
        for rule in ["*.py[cod]\n", "a/b\n", "\\#x\n", " lead\n", "x?\n"] {
            std::fs::write(&global, rule).unwrap();
            assert_eq!(
                is_path_possibly_ignored(&wt, &gd, Some(&global), "q.rs"),
                None,
                "{rule}"
            );
        }
        std::fs::write(&global, [0xffu8]).unwrap();
        assert_eq!(
            is_path_possibly_ignored(&wt, &gd, Some(&global), "q.rs"),
            None
        );
        assert_eq!(
            is_path_possibly_ignored(&wt, &gd, Some(&tmp), "q.rs"),
            None,
            "an unreadable source"
        );
        let env_pairs = [("HOME".to_string(), "/h".to_string())];
        let env = EnvView {
            exported: &env_pairs,
            temp: &[],
            git_program: None,
        };
        assert_eq!(
            default_excludes_file(&env),
            Some(PathBuf::from("/h/.config/git/ignore"))
        );
        let xdg = [("XDG_CONFIG_HOME".to_string(), "/x".to_string())];
        let env = EnvView {
            exported: &env_pairs,
            temp: &xdg,
            git_program: None,
        };
        assert_eq!(
            default_excludes_file(&env),
            Some(PathBuf::from("/x/git/ignore"))
        );
        let empty = [
            ("HOME".to_string(), String::new()),
            ("XDG_CONFIG_HOME".to_string(), String::new()),
        ];
        let env = EnvView {
            exported: &empty,
            temp: &[],
            git_program: None,
        };
        assert_eq!(default_excludes_file(&env), None);

        // Pass 15: is_valid_branch_name, current_unix_and_tz
        assert!(is_valid_branch_name("main"));
        assert!(is_valid_branch_name("feat/my-branch_1"));
        assert!(!is_valid_branch_name(""));
        assert!(!is_valid_branch_name("-bad"));
        assert!(!is_valid_branch_name(".bad"));
        assert!(!is_valid_branch_name("a..b"));
        assert!(!is_valid_branch_name("a@{b}"));
        assert!(!is_valid_branch_name("a~1"));
        assert!(!is_valid_branch_name("a^1"));
        assert!(!is_valid_branch_name("a:b"));
        assert!(!is_valid_branch_name("a?b"));
        assert!(!is_valid_branch_name("a*b"));
        assert!(!is_valid_branch_name("a[b"));
        assert!(!is_valid_branch_name("a\\b"));
        assert!(!is_valid_branch_name("a b"));
        assert!(!is_valid_branch_name("a.lock"));
        assert!(!is_valid_branch_name("a/"));
        assert!(!is_valid_branch_name("a."));
        assert!(!is_valid_branch_name("a//b"));
        assert!(!is_valid_branch_name("HEAD"));
        assert!(!is_valid_branch_name("@"));
        assert!(!is_valid_branch_name("a.lock/b"));
        let (now_ts, tz) = current_unix_and_tz();
        assert!(now_ts > 1_000_000_000);
        assert_eq!(tz.len(), 5);

        // Pass 16: has_in_progress_state, resolve_local_remote_path, has_write_config_hazards
        let state_git = tmp.join("state_git");
        std::fs::create_dir_all(&state_git).unwrap();
        assert!(!has_in_progress_state(&state_git));
        for marker in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "BISECT_LOG",
            "rebase-merge",
            "rebase-apply",
        ] {
            let p = state_git.join(marker);
            std::fs::write(&p, "x").unwrap();
            assert!(has_in_progress_state(&state_git), "marker {marker}");
            std::fs::remove_file(&p).unwrap();
        }
        assert!(resolve_local_remote_path(&format!("file://{}", tmp.display()), None).is_some());
        assert!(resolve_local_remote_path(tmp.to_str().unwrap(), None).is_some());
        assert!(resolve_local_remote_path("/nonexistent/repo.git", None).is_none());
        // Git decodes `%XX` in a `file://` URL (issue 290).
        assert!(resolve_local_remote_path("file:///tmp/p%41.git", None).is_none());
        assert!(resolve_local_remote_path("https://github.com/a/b.git", None).is_none());
        assert!(resolve_local_remote_path("git@github.com:a/b.git", None).is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn paused_fetch_and_worktree_remove_leave_hooks_to_git() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        struct OwnedTempDir(PathBuf);
        impl OwnedTempDir {
            fn new(prefix: &str) -> Self {
                let mut tmpl = format!("/tmp/{prefix}-XXXXXX\0").into_bytes();
                let ptr = unsafe { libc::mkdtemp(tmpl.as_mut_ptr().cast()) };
                assert!(!ptr.is_null(), "mkdtemp failed for {prefix}");
                tmpl.pop();
                OwnedTempDir(PathBuf::from(OsString::from_vec(tmpl)))
            }
        }
        impl Drop for OwnedTempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let tmp = OwnedTempDir::new("rush-paused-hooks");
        let home = tmp.0.join("h");
        let xdg = tmp.0.join("x");
        let trash = tmp.0.join("t");
        let daemon = tmp.0.join("d");
        let tmpdir = tmp.0.join("tmp");
        let repo_dir = tmp.0.join("repo");
        let wt_dir = tmp.0.join("wt");
        let no_hooks = tmp.0.join("no-hooks");
        for d in [&home, &xdg, &trash, &daemon, &tmpdir, &repo_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o700)).unwrap();

        let git_ok = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("/usr/bin/git")
                .env_clear()
                .args(args)
                .current_dir(cwd)
                .env("PATH", "/usr/bin:/bin")
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &xdg)
                .env("TMPDIR", &tmpdir)
                .env("RUSH_TRASH_DIR", &trash)
                .env("RUSH_DAEMON_DIR", &daemon)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@t.invalid")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@t.invalid")
                .env("GIT_AUTHOR_DATE", "1734150000 +0800")
                .env("GIT_COMMITTER_DATE", "1734150000 +0800")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git_ok(&repo_dir, &["init", "-q", "--template=", "-b", "main"]);
        git_ok(&repo_dir, &["config", "maintenance.auto", "false"]);
        std::fs::write(repo_dir.join("a.txt"), "one\n").unwrap();
        git_ok(&repo_dir, &["add", "a.txt"]);
        git_ok(&repo_dir, &["commit", "-q", "-m", "c1"]);
        git_ok(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wtb",
                wt_dir.to_str().unwrap(),
            ],
        );
        let env_pairs = vec![
            ("HOME".to_string(), home.to_string_lossy().into_owned()),
            (
                "XDG_CONFIG_HOME".to_string(),
                xdg.to_string_lossy().into_owned(),
            ),
            ("TMPDIR".to_string(), tmpdir.to_string_lossy().into_owned()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
        ];
        let env = EnvView {
            exported: &[],
            temp: &env_pairs,
            git_program: None,
        };
        let args_fetch = vec!["origin".to_string()];
        let args_wt_rm = vec!["remove".to_string(), wt_dir.to_string_lossy().into_owned()];

        // 1. `hook.*` config -> both fetch and worktree remove return None with reason "hook"
        git_ok(
            &repo_dir,
            &["config", "hook.chk.event", "reference-transaction"],
        );
        git_ok(&repo_dir, &["config", "hook.chk.command", "false"]);
        let repo = GitRepo::discover(&repo_dir, &env).unwrap().unwrap();
        stage("none");
        assert!(cmd_fetch(&repo, &args_fetch, &env).is_none());
        assert_eq!(crate::git::fallback::reason(), "hook");
        stage("none");
        assert!(cmd_worktree(&repo, &args_wt_rm, &env).is_none());
        assert_eq!(crate::git::fallback::reason(), "hook");
        assert!(wt_dir.exists());

        // 2. Unset hook.*, test `core.hooksPath` -> reason "config-hooks-path"
        git_ok(&repo_dir, &["config", "--unset-all", "hook.chk.event"]);
        git_ok(&repo_dir, &["config", "--unset-all", "hook.chk.command"]);
        git_ok(
            &repo_dir,
            &["config", "core.hooksPath", no_hooks.to_str().unwrap()],
        );
        let repo = GitRepo::discover(&repo_dir, &env).unwrap().unwrap();
        stage("none");
        assert!(cmd_fetch(&repo, &args_fetch, &env).is_none());
        assert_eq!(crate::git::fallback::reason(), "config-hooks-path");
        stage("none");
        assert!(cmd_worktree(&repo, &args_wt_rm, &env).is_none());
        assert_eq!(crate::git::fallback::reason(), "config-hooks-path");
        assert!(wt_dir.exists());

        // 3. Unset hooksPath, test executable file hooks
        git_ok(&repo_dir, &["config", "--unset-all", "core.hooksPath"]);
        let hooks = repo_dir.join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let rt = hooks.join("reference-transaction");
        std::fs::write(&rt, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o755)).unwrap();
        let repo = GitRepo::discover(&repo_dir, &env).unwrap().unwrap();
        stage("none");
        assert!(cmd_fetch(&repo, &args_fetch, &env).is_none());
        assert_eq!(crate::git::fallback::reason(), "hook");
        let _ = std::fs::remove_file(&rt);

        let pic = hooks.join("post-index-change");
        std::fs::write(&pic, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&pic, std::fs::Permissions::from_mode(0o755)).unwrap();
        let repo = GitRepo::discover(&repo_dir, &env).unwrap().unwrap();
        stage("none");
        assert!(cmd_worktree(&repo, &args_wt_rm, &env).is_none());
        assert_eq!(crate::git::fallback::reason(), "hook");
        assert!(wt_dir.exists());
    }
}
