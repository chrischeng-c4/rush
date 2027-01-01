//! Implementations of the 9 proven read-only `git` subcommands:
//! 1. `rev-parse`
//! 2. `ls-files`
//! 3. `ls-tree`
//! 4. `branch` (read-only list / `--show-current`)
//! 5. `status` (`--short`, `--porcelain`, `-sb`, `-uno`)
//! 6. `show` (`<rev>:<path>`, `--stat`, `--name-only`, `--no-patch --format=...`)
//! 7. `diff` (`--name-only`, `--name-status`, `--stat`, clean text unified diff)
//! 8. `log` (`--oneline`, `-n N`/`-N`, `--format=...`/`--pretty=...`, `--no-merges`, `<rev>..<rev>`)
//! 9. `grep` (`[-n] [-l] [-i] [-F] [-E] [-G] [-c] [-h] <pattern> [-- <path>...]`)

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashSet};
use std::fmt::Write as _;
use std::fs::Metadata;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::git::config::{has_executable_hook, has_risky_gitattributes, EnvView};
use crate::git::fallback::{gate, part, stage};
use crate::git::index::{FileStat, GitIndex, IndexEntry, IndexFile};
use crate::git::objects::{
    hash_blob, parse_tree, Commit, HeadRef, ObjType, ObjectStore, Oid, RefTarget, Signature,
    TreeEntry,
};
use crate::git::refresh::{optional_locks, Refresh};
use crate::git::{GitExecResult, GitRepo};
use crate::regex as rush_regex;

fn ok_result(stdout: Vec<u8>) -> Option<GitExecResult> {
    Some(GitExecResult {
        status: 0,
        stdout,
        stderr: Vec::new(),
    })
}

fn status_result(status: i32, stdout: Vec<u8>, stderr: Vec<u8>) -> Option<GitExecResult> {
    Some(GitExecResult {
        status,
        stdout,
        stderr,
    })
}

// ===========================================================================
// Path Quoting & Relative Path Helpers
// ===========================================================================

/// Git C-style path quoting (`core.quotePath = true`, the default).
pub(crate) fn quote_path(path: &[u8]) -> Vec<u8> {
    let needs_quote = path
        .iter()
        .any(|&b| !(0x20..0x7f).contains(&b) || b == b'"' || b == b'\\');
    if !needs_quote {
        return path.to_vec();
    }
    let mut out = Vec::with_capacity(path.len() + 8);
    out.push(b'"');
    for &b in path {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            0x07 => out.extend_from_slice(b"\\a"),
            0x08 => out.extend_from_slice(b"\\b"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            0x0b => out.extend_from_slice(b"\\v"),
            0x0c => out.extend_from_slice(b"\\f"),
            b'\r' => out.extend_from_slice(b"\\r"),
            0x20..=0x7e => out.push(b),
            other => {
                out.push(b'\\');
                out.push(b'0' + ((other >> 6) & 7));
                out.push(b'0' + ((other >> 3) & 7));
                out.push(b'0' + (other & 7));
            }
        }
    }
    out.push(b'"');
    out
}

/// Convert a repo-root-relative path into a `cwd`-relative path (for `status --short`).
fn relativize_to_prefix(path: &[u8], prefix: &str) -> Vec<u8> {
    if prefix.is_empty() {
        return path.to_vec();
    }
    let pb = prefix.as_bytes();
    if let Some(rest) = path.strip_prefix(pb) {
        return rest.to_vec();
    }
    let pref_parts: Vec<&[u8]> = pb
        .strip_suffix(b"/")
        .unwrap_or(pb)
        .split(|&b| b == b'/')
        .filter(|s| !s.is_empty())
        .collect();
    let path_parts: Vec<&[u8]> = path.split(|&b| b == b'/').collect();
    let mut common = 0usize;
    while common < pref_parts.len()
        && common < path_parts.len()
        && pref_parts[common] == path_parts[common]
    {
        common += 1;
    }
    let mut out = Vec::new();
    for _ in common..pref_parts.len() {
        out.extend_from_slice(b"../");
    }
    for (i, part) in path_parts[common..].iter().enumerate() {
        if i > 0 {
            out.push(b'/');
        }
        out.extend_from_slice(part);
    }
    out
}

/// Check if a pathspec is a simple literal (no glob metacharacters, no magic such as `:(...)` or `:!`, no `..`).
pub(crate) fn normalize_simple_pathspec(spec: &str, prefix: &str) -> Option<String> {
    if spec.is_empty()
        || spec.starts_with(':')
        || spec.contains('\\')
        || spec.contains('*')
        || spec.contains('?')
        || spec.contains('[')
        || spec.starts_with('/')
    {
        return None;
    }
    let clean = spec.trim_start_matches("./");
    // Spelled in a way that git makes shorter first.
    if clean.starts_with('/')
        || clean.contains("//")
        || clean.contains("/./")
        || clean.ends_with("/.")
    {
        return None;
    }
    if clean == ".." || clean.starts_with("../") || clean.contains("/../") || clean.ends_with("/..")
    {
        return None;
    }
    let joined = if clean == "." || clean.is_empty() {
        prefix.trim_end_matches('/').to_string()
    } else if prefix.is_empty() {
        clean.trim_end_matches('/').to_string()
    } else {
        format!("{}{}", prefix, clean.trim_end_matches('/'))
    };
    Some(joined)
}

/// The path of a read command. A `/` at the end stays, see `path_matches_specs`.
fn read_pathspec(repo: &GitRepo, word: &str) -> Option<String> {
    let spec = normalize_simple_pathspec(word, &repo.prefix)?;
    if spec.is_empty() || !word.ends_with('/') {
        return Some(spec);
    }
    Some(spec + "/")
}

/// Whether the word names a file, so that git does not take it as a revision.
fn is_file_name(repo: &GitRepo, word: &str) -> bool {
    repo.work_tree.is_some() && std::fs::symlink_metadata(repo.cwd.join(word)).is_ok()
}

/// Sorts the words before a `--`, or all words without one, into revisions and paths. `None`
/// if git has an error for them. The rules are in docs/issues/014-git-read-commands.md.
fn revs_and_paths<'a>(
    repo: &GitRepo,
    words: &[&'a str],
    dashdash: bool,
) -> Option<(Vec<&'a str>, Vec<&'a str>)> {
    let is_rev = |word: &str| Some(repo.store.resolve_rev(word).ok()?.is_some());
    let (mut revs, mut paths) = (Vec::new(), Vec::new());
    for &word in words {
        if !paths.is_empty() {
            if !is_file_name(repo, word) {
                return None;
            }
            paths.push(word);
            continue;
        }
        let rev = match word.split_once("..") {
            Some((a, b)) if !a.is_empty() && !b.is_empty() && !b.starts_with('.') => {
                is_rev(a)? && is_rev(b)?
            }
            _ => is_rev(word)?,
        };
        match (rev, !dashdash && is_file_name(repo, word)) {
            (true, false) => revs.push(word),
            (false, true) => paths.push(word),
            _ => return None,
        }
    }
    Some((revs, paths))
}

const GITLINK: u32 = 0o160000;

/// A file, a link and a submodule have different types. A change of the type is left to git,
/// which prints `T` for it and compares the paths with each side alone.
fn type_changed(old: Option<u32>, new: Option<u32>) -> bool {
    old.zip(new)
        .is_some_and(|(a, b)| a & 0o170000 != b & 0o170000)
}

/// `a` is the entry `a` or what is in it. `a/` is only what is in it, or the submodule `a`.
fn path_matches_specs(repo_path: &[u8], is_submodule: bool, specs: &[String]) -> bool {
    if specs.is_empty() {
        return true;
    }
    for spec in specs {
        if spec.is_empty() {
            return true;
        }
        let sb = spec.as_bytes();
        if sb.ends_with(b"/") {
            if repo_path.starts_with(sb) || (is_submodule && repo_path == &sb[..sb.len() - 1]) {
                return true;
            }
            continue;
        }
        if repo_path == sb
            || (repo_path.len() > sb.len()
                && repo_path.starts_with(sb)
                && repo_path[sb.len()] == b'/')
        {
            return true;
        }
    }
    false
}

pub(crate) fn buffer_is_binary(data: &[u8]) -> bool {
    let check_len = data.len().min(8000);
    data[..check_len].contains(&0)
}

pub(crate) fn buffer_has_crlf(data: &[u8]) -> bool {
    data.windows(2).any(|w| w == b"\r\n")
}

// ===========================================================================
// 1. rev-parse
// ===========================================================================

pub fn cmd_rev_parse(repo: &GitRepo, args: &[String]) -> Option<GitExecResult> {
    if args.is_empty() {
        return ok_result(Vec::new());
    }

    let mut short_len: Option<Option<usize>> = None; // Some(None) => default, Some(Some(n)) => explicit
    let mut abbrev_ref = false;
    let mut verify = false;
    let mut quiet = false;
    let mut rev_count = 0usize;
    let mut out = Vec::new();

    for arg in args {
        let a = arg.as_str();
        match a {
            "--verify" => verify = true,
            "-q" | "--quiet" => quiet = true,
            "--abbrev-ref" => {
                if short_len.is_some() {
                    return None;
                }
                abbrev_ref = true;
            }
            "--short" => {
                if abbrev_ref || gate(repo.config.has_core_abbrev, "config-abbrev") {
                    return None;
                }
                short_len = Some(None);
            }
            "--show-toplevel" => {
                let wt = repo.work_tree.as_ref()?;
                out.extend_from_slice(wt.to_string_lossy().as_bytes());
                out.push(b'\n');
            }
            "--git-dir" => {
                if let Some(target) = &repo.gitfile_target {
                    out.extend_from_slice(target.to_string_lossy().as_bytes());
                } else if let Some(wt) = &repo.work_tree {
                    if repo.cwd == *wt {
                        out.extend_from_slice(b".git");
                    } else {
                        out.extend_from_slice(repo.git_dir.to_string_lossy().as_bytes());
                    }
                } else if repo.cwd == repo.git_dir {
                    out.push(b'.');
                } else {
                    out.extend_from_slice(repo.git_dir.to_string_lossy().as_bytes());
                }
                out.push(b'\n');
            }
            "--git-common-dir" => {
                if repo.gitfile_target.is_some() {
                    out.extend_from_slice(repo.common_dir.to_string_lossy().as_bytes());
                } else if let Some(wt) = &repo.work_tree {
                    if repo.cwd == *wt {
                        out.extend_from_slice(b".git");
                    } else {
                        let depth = repo
                            .prefix
                            .trim_end_matches('/')
                            .split('/')
                            .filter(|s| !s.is_empty())
                            .count();
                        for _ in 0..depth {
                            out.extend_from_slice(b"../");
                        }
                        out.extend_from_slice(b".git");
                    }
                } else {
                    out.extend_from_slice(repo.common_dir.to_string_lossy().as_bytes());
                }
                out.push(b'\n');
            }
            "--is-inside-work-tree" => {
                if repo.work_tree.is_some() && !repo.config.bare {
                    out.extend_from_slice(b"true\n");
                } else {
                    out.extend_from_slice(b"false\n");
                }
            }
            "--is-bare-repository" => {
                if repo.config.bare {
                    out.extend_from_slice(b"true\n");
                } else {
                    out.extend_from_slice(b"false\n");
                }
            }
            _ if a.starts_with("--short=") => {
                if abbrev_ref {
                    return None;
                }
                let n: usize = a["--short=".len()..].parse().ok()?;
                short_len = Some(Some(n.clamp(4, 40)));
            }
            _ if a.starts_with('-') => {
                // Unknown flag -> fallback to real git.
                return None;
            }
            _ => {
                rev_count += 1;
                if (verify && rev_count > 1) || a.starts_with('^') || a.contains("..") {
                    return None;
                }
                if abbrev_ref {
                    let abbrev = resolve_abbrev_ref(repo, a)?;
                    out.extend_from_slice(abbrev.as_bytes());
                    out.push(b'\n');
                    continue;
                }
                let oid = match repo.store.resolve_rev(a) {
                    Ok(Some(o)) => o,
                    Ok(None) => {
                        // Git does not check whether the object of a full id exists.
                        let full_id = a.len() == 40 && a.bytes().all(|b| b.is_ascii_hexdigit());
                        if verify && quiet && !full_id && std::ptr::eq(arg, args.last()?) {
                            return status_result(1, out, Vec::new());
                        }
                        // Fall back to real git for exact fatal stderr message.
                        return None;
                    }
                    Err(_) => return None,
                };
                let text = match short_len {
                    Some(explicit) => repo.store.short_oid(&oid, explicit),
                    None => oid.to_hex(),
                };
                out.extend_from_slice(text.as_bytes());
                out.push(b'\n');
            }
        }
    }

    // `--short` needs a single revision too. It counts those after the option and prints the
    // revision at the end, so only the usual order is done here.
    let rev_is_last = args.last().is_some_and(|a| !a.starts_with('-'));
    if (verify || short_len.is_some()) && (rev_count != 1 || !rev_is_last) {
        return None;
    }

    ok_result(out)
}

fn resolve_abbrev_ref(repo: &GitRepo, spec: &str) -> Option<String> {
    if spec == "HEAD" || spec == "@" {
        return match repo.store.read_head().ok()? {
            HeadRef::Symbolic(refname) => {
                // Ensure the symbolic ref points to an existing commit (or fallback on unborn HEAD)
                repo.store.resolve_ref(&refname).ok()??;
                let short = refname
                    .strip_prefix("refs/heads/")
                    .or_else(|| refname.strip_prefix("refs/tags/"))
                    .or_else(|| refname.strip_prefix("refs/remotes/"))
                    .or_else(|| refname.strip_prefix("refs/"))
                    .unwrap_or(&refname);
                Some(short.to_string())
            }
            HeadRef::Detached(_) => Some("HEAD".to_string()),
        };
    }
    // For other refs, check direct refs/heads/<spec> or full refs/...
    if let Some(short) = spec.strip_prefix("refs/heads/") {
        if repo.store.resolve_ref(spec).ok()?.is_some() {
            return Some(short.to_string());
        }
    }
    if repo
        .store
        .resolve_ref(&format!("refs/heads/{spec}"))
        .ok()?
        .is_some()
    {
        return Some(spec.to_string());
    }
    None
}

// ===========================================================================
// 2. ls-files
// ===========================================================================

pub fn cmd_ls_files(repo: &GitRepo, args: &[String]) -> Option<GitExecResult> {
    let mut nul_term = false;
    let mut stage = false;
    let mut pathspecs: Vec<String> = Vec::new();
    let mut after_dd = false;

    for arg in args {
        let a = arg.as_str();
        if !after_dd {
            if a == "--" {
                after_dd = true;
                continue;
            }
            if a.starts_with('-') {
                match a {
                    "-z" => nul_term = true,
                    "-c" | "--cached" => {}
                    "-s" | "--stage" => stage = true,
                    _ => return None,
                }
                continue;
            }
        }
        pathspecs.push(read_pathspec(repo, a)?);
    }

    crate::git::fallback::stage("state");
    let index = GitIndex::load(&repo.git_dir).ok()?;
    if index.has_sparse_or_split {
        return None;
    }

    let pref_bytes = repo.prefix.as_bytes();
    let mut out = Vec::with_capacity(index.entries.len() * 32);

    for entry in &index.entries {
        if !entry.path.starts_with(pref_bytes) {
            continue;
        }
        if !path_matches_specs(&entry.path, entry.mode == GITLINK, &pathspecs) {
            continue;
        }
        let rel = &entry.path[pref_bytes.len()..];
        if stage {
            let line = format!(
                "{:06o} {} {}\t",
                entry.mode,
                entry.oid.to_hex(),
                entry.stage
            );
            out.extend_from_slice(line.as_bytes());
        }
        if nul_term {
            out.extend_from_slice(rel);
            out.push(0);
        } else {
            out.extend_from_slice(&quote_path(rel));
            out.push(b'\n');
        }
    }

    ok_result(out)
}

// ===========================================================================
// 3. ls-tree
// ===========================================================================

pub fn cmd_ls_tree(repo: &GitRepo, args: &[String]) -> Option<GitExecResult> {
    let mut name_only = false;
    let mut recurse = false;
    let mut show_trees = false;
    let mut long = false;
    let mut nul_term = false;
    let mut after_dd = false;
    let mut tree_ish: Option<&str> = None;
    let mut raw_paths: Vec<&str> = Vec::new();

    for arg in args {
        let a = arg.as_str();
        if !after_dd && tree_ish.is_none() {
            if a == "--" {
                after_dd = true;
                continue;
            }
            if a.starts_with("--") {
                match a {
                    "--name-only" | "--name-status" => name_only = true,
                    "--long" => long = true,
                    _ => return None,
                }
                continue;
            }
            if a.starts_with('-') && a.len() > 1 {
                for ch in a[1..].chars() {
                    match ch {
                        'r' => recurse = true,
                        't' => show_trees = true,
                        'l' => long = true,
                        'z' => nul_term = true,
                        _ => return None,
                    }
                }
                continue;
            }
        }
        if !after_dd && a == "--" {
            after_dd = true;
            continue;
        }
        if tree_ish.is_none() {
            tree_ish = Some(a);
        } else {
            raw_paths.push(a);
        }
    }

    let rev = tree_ish?;
    let rev_oid = repo.store.resolve_rev(rev).ok()??;
    let root_tree_oid = repo.store.resolve_tree(&rev_oid).ok()?;
    stage("state");

    // Scope to cwd prefix subtree
    let base_tree_oid = if repo.prefix.is_empty() {
        root_tree_oid
    } else {
        match repo
            .store
            .resolve_tree_path(&root_tree_oid, &repo.prefix)
            .ok()?
        {
            Some(oid) => {
                let obj = repo.store.read_object(&oid).ok()?;
                if obj.kind != ObjType::Tree {
                    return ok_result(Vec::new());
                }
                oid
            }
            None => return ok_result(Vec::new()),
        }
    };

    // Validate path filters (simple relative paths only; fallback on globs/..).
    let mut filters: Vec<(Vec<u8>, bool)> = Vec::new(); // (clean_path, trailing_slash)
    for p in raw_paths {
        if p.starts_with('/')
            || p.starts_with(":(")
            || p.contains('*')
            || p.contains('?')
            || p.contains('[')
            || p == ".."
            || p.starts_with("../")
            || p.contains("/../")
        {
            return None;
        }
        let trailing = p.ends_with('/');
        let clean = p.trim_start_matches("./").trim_end_matches('/');
        if clean == "." || clean.is_empty() {
            filters.push((Vec::new(), true));
        } else {
            filters.push((clean.as_bytes().to_vec(), trailing));
        }
    }

    let mut out = Vec::new();
    let opts = LsTreeOpts {
        name_only,
        recurse,
        show_trees,
        long,
        nul_term,
    };

    if filters.is_empty() {
        ls_tree_walk(repo, &base_tree_oid, &[], &opts, None, &mut out).ok()?;
    } else {
        ls_tree_walk(repo, &base_tree_oid, &[], &opts, Some(&filters), &mut out).ok()?;
    }

    ok_result(out)
}

struct LsTreeOpts {
    name_only: bool,
    recurse: bool,
    show_trees: bool,
    long: bool,
    nul_term: bool,
}

fn ls_tree_walk(
    repo: &GitRepo,
    tree_oid: &Oid,
    prefix: &[u8],
    opts: &LsTreeOpts,
    filters: Option<&[(Vec<u8>, bool)]>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let obj = repo.store.read_object(tree_oid)?;
    if obj.kind != ObjType::Tree {
        return Err("not a tree".into());
    }
    let entries = parse_tree(&obj.data)?;
    for entry in entries {
        let mut full = Vec::with_capacity(prefix.len() + 1 + entry.name.len());
        if !prefix.is_empty() {
            full.extend_from_slice(prefix);
            full.push(b'/');
        }
        full.extend_from_slice(&entry.name);

        let (matched, descend) = match filters {
            None => (
                !entry.is_tree() || !opts.recurse || opts.show_trees,
                entry.is_tree() && opts.recurse,
            ),
            Some(flist) => {
                let mut exact_hit = false;
                let mut inside_filter = false;
                let mut ancestor_of_filter = false;
                for (fp, trailing) in flist {
                    if fp.is_empty() {
                        inside_filter = true;
                    } else if full == *fp {
                        if entry.is_tree() && *trailing {
                            inside_filter = true;
                        } else {
                            exact_hit = true;
                        }
                    } else if full.len() > fp.len()
                        && full.starts_with(fp)
                        && full[fp.len()] == b'/'
                    {
                        inside_filter = true;
                    } else if entry.is_tree()
                        && fp.len() > full.len()
                        && fp.starts_with(&full)
                        && fp[full.len()] == b'/'
                    {
                        ancestor_of_filter = true;
                    }
                }
                if entry.is_tree() {
                    let should_descend = ancestor_of_filter
                        || (inside_filter
                            && (opts.recurse || flist.iter().any(|(fp, tr)| *fp == full && *tr)))
                        || (exact_hit && opts.recurse);
                    let should_emit = if exact_hit {
                        !opts.recurse || opts.show_trees
                    } else if inside_filter {
                        (!opts.recurse && !flist.iter().any(|(fp, tr)| *fp == full && *tr))
                            || opts.show_trees
                    } else {
                        false
                    };
                    (should_emit, should_descend)
                } else {
                    (exact_hit || inside_filter, false)
                }
            }
        };

        if matched {
            emit_tree_entry(repo, &entry, &full, opts, out)?;
        }
        if descend {
            ls_tree_walk(repo, &entry.oid, &full, opts, filters, out)?;
        }
    }
    Ok(())
}

fn emit_tree_entry(
    repo: &GitRepo,
    entry: &TreeEntry,
    full_path: &[u8],
    opts: &LsTreeOpts,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    if !opts.name_only {
        if opts.long {
            let size_str = if entry.obj_type() == "blob" {
                let obj = repo.store.read_object(&entry.oid)?;
                format!("{:>7}", obj.data.len())
            } else {
                format!("{:>7}", "-")
            };
            let hdr = format!(
                "{:06o} {} {} {}\t",
                entry.mode,
                entry.obj_type(),
                entry.oid.to_hex(),
                size_str
            );
            out.extend_from_slice(hdr.as_bytes());
        } else {
            let hdr = format!(
                "{:06o} {} {}\t",
                entry.mode,
                entry.obj_type(),
                entry.oid.to_hex()
            );
            out.extend_from_slice(hdr.as_bytes());
        }
    }
    if opts.nul_term {
        out.extend_from_slice(full_path);
        out.push(0);
    } else {
        out.extend_from_slice(&quote_path(full_path));
        out.push(b'\n');
    }
    Ok(())
}

// ===========================================================================
// 4. branch (read-only)
// ===========================================================================

pub fn cmd_branch(repo: &GitRepo, args: &[String]) -> Option<GitExecResult> {
    if gate(repo.config.color_always_branch, "config-color")
        || gate(repo.config.has_branch_sort, "config-branch-sort")
        || gate(repo.config.has_bad_column("branch"), "config-column")
    {
        return None;
    }

    let mut show_current = false;
    let mut list_local = true;
    let mut list_remotes = false;
    let mut saw_list = false;

    for arg in args {
        match arg.as_str() {
            "--show-current" => show_current = true,
            "--list" => saw_list = true,
            "-a" | "--all" => {
                list_local = true;
                list_remotes = true;
            }
            "-r" | "--remotes" => {
                list_local = false;
                list_remotes = true;
            }
            _ => {
                // Any positional arg or unrecognized flag (e.g. creating/deleting branch) -> fallback!
                return None;
            }
        }
    }

    if show_current {
        if saw_list || list_remotes {
            return None;
        }
        stage("state");
        let mut out = Vec::new();
        if let HeadRef::Symbolic(refname) = repo.store.read_head().ok()? {
            if let Some(short) = refname.strip_prefix("refs/heads/") {
                out.extend_from_slice(short.as_bytes());
                out.push(b'\n');
            }
        }
        return ok_result(out);
    }

    if gate(repo.config.has_columns("branch"), "config-column") {
        return None;
    }
    stage("state");
    let head = repo.store.read_head().ok()?;
    let current_branch = match &head {
        HeadRef::Symbolic(r) => r.strip_prefix("refs/heads/").map(|s| s.to_string()),
        HeadRef::Detached(_) => {
            // Detached HEAD display depends on reflog ("detached at" vs "detached from") -> fallback.
            if list_local {
                return None;
            }
            None
        }
    };

    // Detect branches checked out in other linked worktrees (marked with `+ ` by git).
    let mut other_wt_branches: HashSet<String> = HashSet::new();
    let wt_dir = repo.common_dir.join("worktrees");
    if let Ok(rd) = std::fs::read_dir(&wt_dir) {
        for entry in rd.filter_map(|e| e.ok()) {
            let wt_git = entry.path();
            if std::fs::canonicalize(&wt_git).ok().as_deref() == Some(repo.git_dir.as_path()) {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(wt_git.join("HEAD")) {
                if let Some(r) = raw.trim().strip_prefix("ref:") {
                    if let Some(b) = r.trim().strip_prefix("refs/heads/") {
                        other_wt_branches.insert(b.to_string());
                    }
                }
            }
        }
    }
    // Also check main worktree HEAD if we are inside a linked worktree
    if repo.git_dir != repo.common_dir {
        if let Ok(raw) = std::fs::read_to_string(repo.common_dir.join("HEAD")) {
            if let Some(r) = raw.trim().strip_prefix("ref:") {
                if let Some(b) = r.trim().strip_prefix("refs/heads/") {
                    other_wt_branches.insert(b.to_string());
                }
            }
        }
    }

    let mut out = Vec::new();
    if list_local {
        let locals = repo.store.list_refs("refs/heads/").ok()?;
        for (refname, _) in locals {
            let short = refname.strip_prefix("refs/heads/").unwrap_or(&refname);
            let marker = if current_branch.as_deref() == Some(short) {
                "* "
            } else if other_wt_branches.contains(short) {
                "+ "
            } else {
                "  "
            };
            out.extend_from_slice(marker.as_bytes());
            out.extend_from_slice(short.as_bytes());
            out.push(b'\n');
        }
    }
    if list_remotes {
        let remotes = repo.store.list_refs("refs/remotes/").ok()?;
        for (refname, target) in remotes {
            let short = refname.strip_prefix("refs/remotes/").unwrap_or(&refname);
            out.extend_from_slice(b"  ");
            if list_local {
                out.extend_from_slice(b"remotes/");
            }
            out.extend_from_slice(short.as_bytes());
            if let RefTarget::Symbolic(sym) = target {
                let sym_short = sym.strip_prefix("refs/remotes/").unwrap_or(&sym);
                out.extend_from_slice(b" -> ");
                out.extend_from_slice(sym_short.as_bytes());
            }
            out.push(b'\n');
        }
    }

    ok_result(out)
}

// ===========================================================================
// 5. status (--short / --porcelain / -sb / -uno)
// ===========================================================================

#[derive(Copy, Clone, Eq, PartialEq)]
pub(crate) enum UntrackedMode {
    Normal,
    No,
    All,
}

pub fn cmd_status(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    let may_lock = optional_locks(env)?;
    if gate(repo.config.bare, "bare")
        || gate(repo.config.has_status_config, "config-status")
        || gate(repo.config.has_bad_column("status"), "config-column")
        || gate(repo.config.has_crlf_config, "config-crlf")
        || gate(repo.config.has_attributes_file, "config-attributes")
        || gate(repo.config.has_weak_stat_config, "config-stat")
        || gate(!repo.config.file_mode, "config-file-mode")
    {
        return None;
    }

    let mut short = false;
    let mut porcelain = false;
    let mut show_branch = false;
    let mut untracked = UntrackedMode::Normal;
    let mut i = 0usize;

    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-s" | "--short" => short = true,
            "--porcelain" | "--porcelain=v1" | "--porcelain=1" => porcelain = true,
            "-b" | "--branch" => show_branch = true,
            "-sb" | "-bs" => {
                short = true;
                show_branch = true;
            }
            "-uno" | "--untracked-files=no" => untracked = UntrackedMode::No,
            "-unormal" | "--untracked-files=normal" => untracked = UntrackedMode::Normal,
            "-uall" | "--untracked-files=all" => untracked = UntrackedMode::All,
            "-u" | "--untracked-files" => {
                untracked = UntrackedMode::All;
            }
            _ => return None,
        }
        i += 1;
    }

    if !short && !porcelain {
        // Long human-readable `git status` -> fallback.
        return None;
    }
    if short && !porcelain && gate(repo.config.color_always_status, "config-color") {
        return None;
    }
    if untracked != UntrackedMode::No && gate(repo.config.has_excludes_file, "config-excludes") {
        return None;
    }
    stage("state");

    let wt = repo.work_tree.as_ref()?;
    let file = IndexFile::load(&repo.git_dir).ok()?;
    let index = &file.index;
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

    // Build HEAD tree map (empty map if unborn HEAD).
    let head_ref = repo.store.read_head().ok()?;
    let head_oid = match &head_ref {
        HeadRef::Symbolic(r) => repo.store.resolve_ref(r).ok()?,
        HeadRef::Detached(o) => Some(*o),
    };
    let head_tree = match head_oid {
        Some(oid) => {
            let tree_oid = repo.store.resolve_tree(&oid).ok()?;
            repo.store.flatten_tree(&tree_oid).ok()?
        }
        None => BTreeMap::new(),
    };

    // Index map: path -> &IndexEntry
    let mut idx_map: BTreeMap<&[u8], &IndexEntry> = BTreeMap::new();
    for entry in &index.entries {
        idx_map.insert(entry.path.as_slice(), entry);
    }

    // Compare HEAD vs Index (X) and Index vs Worktree (Y).
    let mut entries_xy: BTreeMap<Vec<u8>, (u8, u8)> = BTreeMap::new();
    let mut staged_adds = 0usize;
    let mut staged_deletes = 0usize;

    // 1. Entries in HEAD not in index -> staged Delete ('D', ' ')
    for path in head_tree.keys() {
        if !idx_map.contains_key(path.as_slice()) {
            staged_deletes += 1;
            entries_xy.insert(path.clone(), (b'D', b' '));
        }
    }

    // 2. Entries in index
    let mut refresh = Refresh::new();
    for (i, entry) in index.entries.iter().enumerate() {
        let x = match head_tree.get(&entry.path) {
            None => {
                staged_adds += 1;
                b'A'
            }
            Some(&(h_mode, h_oid)) => {
                if h_mode != entry.mode || h_oid != entry.oid {
                    b'M'
                } else {
                    b' '
                }
            }
        };

        let (y, meta) = compare_entry(wt, index, entry, env)?;
        match (y, meta) {
            (b' ', Some(meta)) => refresh.clean(&file, i, &meta),
            (b'M', Some(meta)) => refresh.changed(&file, i, &meta),
            _ => {}
        }

        if x != b' ' || y != b' ' {
            entries_xy.insert(entry.path.clone(), (x, y));
        }
    }

    // If both staged adds and staged deletes exist, rename detection could trigger -> fallback!
    if staged_adds > 0 && staged_deletes > 0 {
        return None;
    }

    // 3. Untracked files (printed AFTER tracked changes, sorted by path)
    let mut untracked_entries: BTreeMap<Vec<u8>, (u8, u8)> = BTreeMap::new();
    if untracked != UntrackedMode::No {
        let mut ignore_stack = GitIgnoreStack::load_root(&repo.common_dir).ok()?;
        let tracked_set: HashSet<&[u8]> = index.entries.iter().map(|e| e.path.as_slice()).collect();
        let tracked_dirs: HashSet<Vec<u8>> = build_tracked_dirs(&index.entries);
        walk_untracked(
            wt,
            &[],
            untracked,
            &tracked_set,
            &tracked_dirs,
            &mut ignore_stack,
            &mut untracked_entries,
        )
        .ok()?;
    }

    let mut out = Vec::new();
    if show_branch {
        emit_status_branch_header(repo, &head_ref, head_oid, &mut out)?;
    }

    for (path, (x, y)) in entries_xy.iter().chain(untracked_entries.iter()) {
        let shown = if porcelain {
            path.clone()
        } else {
            relativize_to_prefix(path, &repo.prefix)
        };
        out.push(*x);
        out.push(*y);
        out.push(b' ');
        out.extend_from_slice(&quote_path(&shown));
        out.push(b'\n');
    }

    refresh.write(repo, &file, may_lock)?;
    ok_result(out)
}

/// Whether git looks for `short` in another place before the one of the upstream, and finds
/// something there: `refs/heads/<short>` or, for a remote, `refs/remotes/<short>`.
fn has_second_meaning(store: &ObjectStore, short: &str, local: bool) -> bool {
    let is_taken = |full: String| !matches!(store.read_ref_raw(&full), Ok(None));
    is_taken(short.to_string())
        || is_taken(format!("refs/{short}"))
        || is_taken(format!("refs/tags/{short}"))
        || (!local && is_taken(format!("refs/heads/{short}")))
}

/// The rules of `git check-ref-format`, for a name that starts with `refs/`.
pub(crate) fn is_ref_name(name: &str) -> bool {
    name.split('/')
        .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
        })
}

fn emit_status_branch_header(
    repo: &GitRepo,
    head_ref: &HeadRef,
    head_oid: Option<Oid>,
    out: &mut Vec<u8>,
) -> Option<()> {
    match head_ref {
        HeadRef::Detached(_) => {
            out.extend_from_slice(b"## HEAD (no branch)\n");
            Some(())
        }
        HeadRef::Symbolic(refname) => {
            let short = refname.strip_prefix("refs/heads/").unwrap_or(refname);
            if head_oid.is_none() {
                // git also names an upstream that such a branch has, as `[gone]`.
                if repo.config.get(&format!("branch.{short}.remote")).is_some()
                    && repo.config.get(&format!("branch.{short}.merge")).is_some()
                {
                    return None;
                }
                out.extend_from_slice(b"## No commits yet on ");
                out.extend_from_slice(short.as_bytes());
                out.push(b'\n');
                return Some(());
            }
            // Check upstream tracking branch config
            let remote_key = format!("branch.{short}.remote");
            let merge_key = format!("branch.{short}.merge");
            if let (Some(remote), Some(merge)) =
                (repo.config.get(&remote_key), repo.config.get(&merge_key))
            {
                // `remote.<name>.fetch` says where the upstream is; rush knows the usual place,
                // for all branches or (`git clone --single-branch`) for this one.
                let merge_short = merge.strip_prefix("refs/heads/")?;
                let fetch_key = format!("remote.{remote}.fetch");
                let is_usual = |spec: &str| {
                    ["*", merge_short]
                        .iter()
                        .any(|b| spec == format!("+refs/heads/{b}:refs/remotes/{remote}/{b}"))
                };
                let repeated = &repo.config.repeated;
                if repeated.contains(&remote_key)
                    || repeated.contains(&merge_key)
                    || (remote != "."
                        && (repeated.contains(&fetch_key)
                            || !repo.config.get(&fetch_key).is_some_and(is_usual)))
                {
                    return None;
                }
                let upstream_ref = if remote == "." {
                    merge.to_string()
                } else {
                    format!("refs/remotes/{remote}/{merge_short}")
                };
                let upstream_display = if remote == "." {
                    merge_short.to_string()
                } else {
                    format!("{remote}/{merge_short}")
                };
                // git writes a longer name if the short one has another meaning, and `[gone]`
                // for a name that no ref can have, which the file system can open.
                if !is_ref_name(&upstream_ref)
                    || has_second_meaning(&repo.store, &upstream_display, remote == ".")
                {
                    return None;
                }
                let up_oid = repo.store.resolve_ref(&upstream_ref).ok()?;
                if up_oid != head_oid {
                    // Ahead/behind or gone upstream -> fallback to real git.
                    return None;
                }
                out.extend_from_slice(b"## ");
                out.extend_from_slice(short.as_bytes());
                out.extend_from_slice(b"...");
                out.extend_from_slice(upstream_display.as_bytes());
                out.push(b'\n');
            } else {
                out.extend_from_slice(b"## ");
                out.extend_from_slice(short.as_bytes());
                out.push(b'\n');
            }
            Some(())
        }
    }
}

/// The worktree column of `git status` for one entry of `index`.
pub(crate) fn worktree_status_for_entry(
    wt: &Path,
    index: &GitIndex,
    entry: &IndexEntry,
    env: &EnvView,
) -> Option<u8> {
    compare_entry(wt, index, entry, env).map(|(status, _)| status)
}

/// The same, with the stat values of a file or a link from before its content was read.
fn compare_entry(
    wt: &Path,
    index: &GitIndex,
    entry: &IndexEntry,
    env: &EnvView,
) -> Option<(u8, Option<Metadata>)> {
    let rel_str = std::str::from_utf8(&entry.path).ok()?;
    let full_path = wt.join(rel_str);
    let meta = match std::fs::symlink_metadata(&full_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some((b'D', None)),
        Err(_) => return None,
    };

    // Submodule gitlink (`160000`)
    if entry.mode == 0o160000 {
        if !meta.is_dir() {
            return None;
        }
        return part(|| check_submodule_dirty(&full_path, &entry.oid, env))
            .map(|status| (status, None));
    }

    // Symlink (`120000`)
    if entry.mode == 0o120000 {
        if !meta.file_type().is_symlink() {
            return None; // typechange -> fallback
        }
        let target = std::fs::read_link(&full_path).ok()?;
        let oid = hash_blob(target.to_string_lossy().as_bytes());
        let status = if oid == entry.oid { b' ' } else { b'M' };
        return Some((status, Some(meta)));
    }

    // Regular file (`100644` / `100755`)
    if !meta.file_type().is_file() {
        return None; // typechange -> fallback
    }

    let disk_exec = (meta.permissions().mode() & 0o111) != 0;
    let idx_exec = entry.mode == 0o100755;
    if disk_exec != idx_exec {
        return Some((b'M', Some(meta)));
    }

    if index.stat_proves_clean(entry, &FileStat::from(&meta)) {
        return Some((b' ', Some(meta)));
    }

    let data = std::fs::read(&full_path).ok()?;
    let oid = hash_blob(&data);
    let status = if oid == entry.oid { b' ' } else { b'M' };
    Some((status, Some(meta)))
}

fn check_submodule_dirty(sub_path: &Path, expected_oid: &Oid, env: &EnvView) -> Option<u8> {
    let dot_git = sub_path.join(".git");
    if !dot_git.exists() {
        // Uninitialized submodule (empty dir) is clean in git status.
        return Some(b' ');
    }
    // Git reads the settings of a submodule with the environment that it has itself.
    let sub_repo = match GitRepo::discover(sub_path, env) {
        Ok(Some(r)) => r,
        _ => return None,
    };
    // The settings of the submodule can differ from the ones around it.
    let config = &sub_repo.config;
    if gate(config.has_weak_stat_config, "config-stat")
        || gate(config.has_status_config, "config-status")
        || gate(config.has_crlf_config, "config-crlf")
        || gate(config.has_attributes_file, "config-attributes")
        || gate(config.has_hooks_path, "config-hooks-path")
        || gate(
            config.has_hook_config
                || has_executable_hook(&sub_repo.common_dir, &["post-index-change"]),
            "hook",
        )
        || gate(config.has_excludes_file, "config-excludes")
        || gate(!config.file_mode, "config-file-mode")
    {
        return None;
    }
    let sub_head = sub_repo.store.resolve_rev("HEAD").ok()??;
    if sub_head != *expected_oid {
        return Some(b'M');
    }
    // Check if submodule working tree or index has any modifications or untracked files.
    let sub_idx = GitIndex::load(&sub_repo.git_dir).ok()?;
    if sub_idx.has_conflicts || sub_idx.has_sparse_or_split {
        return None;
    }
    let sub_tree_oid = sub_repo.store.resolve_tree(&sub_head).ok()?;
    let sub_head_tree = sub_repo.store.flatten_tree(&sub_tree_oid).ok()?;
    if sub_head_tree.len() != sub_idx.entries.len() {
        return Some(b'M');
    }
    for e in &sub_idx.entries {
        match sub_head_tree.get(&e.path) {
            Some(&(hm, ho)) if hm == e.mode && ho == e.oid => {}
            _ => return Some(b'M'),
        }
        if worktree_status_for_entry(sub_path, &sub_idx, e, env)? != b' ' {
            return Some(b'M');
        }
    }
    // Check for untracked files inside submodule
    let mut ignore_stack = GitIgnoreStack::load_root(&sub_repo.common_dir).ok()?;
    let tracked_set: HashSet<&[u8]> = sub_idx.entries.iter().map(|e| e.path.as_slice()).collect();
    let tracked_dirs = build_tracked_dirs(&sub_idx.entries);
    let mut sub_untracked = BTreeMap::new();
    walk_untracked(
        sub_path,
        &[],
        UntrackedMode::Normal,
        &tracked_set,
        &tracked_dirs,
        &mut ignore_stack,
        &mut sub_untracked,
    )
    .ok()?;
    if !sub_untracked.is_empty() {
        return Some(b'M');
    }
    Some(b' ')
}

pub(crate) fn build_tracked_dirs(entries: &[IndexEntry]) -> HashSet<Vec<u8>> {
    let mut dirs = HashSet::new();
    for e in entries {
        let mut p = e.path.as_slice();
        while let Some(slash) = p.iter().rposition(|&b| b == b'/') {
            p = &p[..slash];
            if !dirs.insert(p.to_vec()) {
                break;
            }
        }
    }
    dirs
}

// ---------------------------------------------------------------------------
// Git-compliant `.gitignore` matcher for `git status`
// ---------------------------------------------------------------------------

struct IgnoreRule {
    negated: bool,
    dir_only: bool,
    anchored: bool,
    base_prefix: Vec<u8>, // directory of the `.gitignore` ("" or "sub/")
    pattern: Vec<u8>,
}

pub(crate) struct GitIgnoreStack {
    rules: Vec<IgnoreRule>,
}

impl GitIgnoreStack {
    pub(crate) fn load_root(common_dir: &Path) -> Result<Self, String> {
        let mut stack = GitIgnoreStack { rules: Vec::new() };
        let exclude = common_dir.join("info/exclude");
        if exclude.is_file() {
            stack.push_file(&exclude, &[])?;
        }
        Ok(stack)
    }

    fn push_file(&mut self, path: &Path, dir_rel: &[u8]) -> Result<(), String> {
        let data = std::fs::read(path).map_err(|_| "read gitignore")?;
        let text = std::str::from_utf8(&data).map_err(|_| "non-utf8 gitignore")?;
        let mut base_prefix = dir_rel.to_vec();
        if !base_prefix.is_empty() && !base_prefix.ends_with(b"/") {
            base_prefix.push(b'/');
        }
        for raw in text.lines() {
            let line = raw.trim_end_matches('\r');
            // Reject complex backslash escapes -> fallback for safety
            if line.contains('\\') && !line.starts_with("\\#") && !line.starts_with("\\!") {
                return Err("complex gitignore escape".into());
            }
            let line = line.trim_end_matches(' ');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (negated, mut pat) = if let Some(rest) = line.strip_prefix('!') {
                (true, rest)
            } else {
                (false, line)
            };
            if pat.starts_with("\\#") || pat.starts_with("\\!") {
                pat = &pat[1..];
            }
            let dir_only = pat.ends_with('/');
            if dir_only {
                pat = &pat[..pat.len() - 1];
            }
            if pat.is_empty() {
                continue;
            }
            let anchored = pat.contains('/');
            if let Some(rest) = pat.strip_prefix('/') {
                pat = rest;
            }
            if pat.contains("[[:") {
                return Err("posix char class in gitignore".into());
            }
            self.rules.push(IgnoreRule {
                negated,
                dir_only,
                anchored,
                base_prefix: base_prefix.clone(),
                pattern: pat.as_bytes().to_vec(),
            });
        }
        Ok(())
    }

    fn is_ignored(&self, repo_path: &[u8], name: &[u8], is_dir: bool) -> bool {
        let mut ignored = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            if !rule.base_prefix.is_empty() && !repo_path.starts_with(&rule.base_prefix) {
                continue;
            }
            let rel = &repo_path[rule.base_prefix.len()..];
            let matched = if rule.anchored {
                git_glob_match(&rule.pattern, rel)
            } else {
                git_glob_match(&rule.pattern, name)
            };
            if matched {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

fn git_glob_match(pat: &[u8], text: &[u8]) -> bool {
    // Handle `**/` prefix / `/**/` / `/**`
    if pat == b"**" {
        return true;
    }
    if let Some(rest) = pat.strip_prefix(b"**/") {
        if git_glob_match(rest, text) {
            return true;
        }
        for (i, &b) in text.iter().enumerate() {
            if b == b'/' && git_glob_match(rest, &text[i + 1..]) {
                return true;
            }
        }
        return false;
    }
    if let Some(pos) = pat.windows(4).position(|w| w == b"/**/") {
        let left = &pat[..pos];
        let right = &pat[pos + 4..];
        for (i, &b) in text.iter().enumerate() {
            if b == b'/' && git_glob_match(left, &text[..i]) {
                if git_glob_match(right, &text[i + 1..]) {
                    return true;
                }
                for (j, &b2) in text[i + 1..].iter().enumerate() {
                    if b2 == b'/' && git_glob_match(right, &text[i + 2 + j..]) {
                        return true;
                    }
                }
            }
        }
        return false;
    }
    if let Some(prefix) = pat.strip_suffix(b"/**") {
        if let Some(slash) = text.iter().position(|&b| b == b'/') {
            if git_glob_match(prefix, &text[..slash]) {
                return true;
            }
        }
        return false;
    }
    simple_glob(pat, text)
}

fn simple_glob(pat: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pat.len() && pat[p] == b'*' {
            star = Some((p, t));
            p += 1;
            continue;
        }
        if p < pat.len() && pat[p] == b'?' && text[t] != b'/' {
            p += 1;
            t += 1;
            continue;
        }
        if p < pat.len() && pat[p] == b'[' {
            if let Some((matched, next_p)) = match_bracket(&pat[p..], text[t]) {
                if matched && text[t] != b'/' {
                    p += next_p;
                    t += 1;
                    continue;
                }
            }
        }
        if p < pat.len() && pat[p] == text[t] {
            p += 1;
            t += 1;
            continue;
        }
        if let Some((sp, st)) = star {
            if text[st] == b'/' {
                return false;
            }
            star = Some((sp, st + 1));
            p = sp + 1;
            t = st + 1;
            continue;
        }
        return false;
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

fn match_bracket(pat: &[u8], ch: u8) -> Option<(bool, usize)> {
    let mut i = 1usize;
    let negated = pat.get(i).is_some_and(|&b| b == b'!' || b == b'^');
    if negated {
        i += 1;
    }
    let mut hit = false;
    let start = i;
    while i < pat.len() {
        if pat[i] == b']' && i > start {
            return Some((hit != negated, i + 1));
        }
        if i + 2 < pat.len() && pat[i + 1] == b'-' && pat[i + 2] != b']' {
            if ch >= pat[i] && ch <= pat[i + 2] {
                hit = true;
            }
            i += 3;
        } else {
            if ch == pat[i] {
                hit = true;
            }
            i += 1;
        }
    }
    None
}

pub(crate) fn walk_untracked(
    wt: &Path,
    rel_dir: &[u8],
    mode: UntrackedMode,
    tracked_set: &HashSet<&[u8]>,
    tracked_dirs: &HashSet<Vec<u8>>,
    ignore_stack: &mut GitIgnoreStack,
    out: &mut BTreeMap<Vec<u8>, (u8, u8)>,
) -> Result<bool, String> {
    let abs_dir = if rel_dir.is_empty() {
        wt.to_path_buf()
    } else {
        wt.join(std::str::from_utf8(rel_dir).map_err(|_| "utf8")?)
    };

    let saved_rules = ignore_stack.rules.len();
    let gi = abs_dir.join(".gitignore");
    if gi.is_file() {
        ignore_stack.push_file(&gi, rel_dir)?;
    }

    let rd = std::fs::read_dir(&abs_dir).map_err(|_| "read_dir")?;
    let mut entries: Vec<(Vec<u8>, std::path::PathBuf)> = Vec::new();
    for e in rd.filter_map(|e| e.ok()) {
        use std::os::unix::ffi::OsStrExt;
        let name = e.file_name().as_bytes().to_vec();
        if name == b".git" {
            continue;
        }
        entries.push((name, e.path()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut found_any_untracked = false;
    for (name, full_path) in entries {
        let mut child_rel = Vec::with_capacity(rel_dir.len() + 1 + name.len());
        if !rel_dir.is_empty() {
            child_rel.extend_from_slice(rel_dir);
            child_rel.push(b'/');
        }
        child_rel.extend_from_slice(&name);

        let meta = std::fs::symlink_metadata(&full_path).map_err(|_| "lstat")?;
        let is_dir = meta.file_type().is_dir();

        if is_dir {
            // Skip tracked submodule directories
            if tracked_set.contains(child_rel.as_slice()) {
                continue;
            }
            let has_tracked = tracked_dirs.contains(&child_rel);
            if !has_tracked && ignore_stack.is_ignored(&child_rel, &name, true) {
                continue;
            }
            if has_tracked {
                if walk_untracked(
                    wt,
                    &child_rel,
                    mode,
                    tracked_set,
                    tracked_dirs,
                    ignore_stack,
                    out,
                )? {
                    found_any_untracked = true;
                }
            } else if full_path.join(".git").exists() {
                // Untracked nested git repository -> show `dir/`
                let mut dir_entry = child_rel.clone();
                dir_entry.push(b'/');
                out.insert(dir_entry, (b'?', b'?'));
                found_any_untracked = true;
            } else if mode == UntrackedMode::All {
                if walk_untracked(
                    wt,
                    &child_rel,
                    mode,
                    tracked_set,
                    tracked_dirs,
                    ignore_stack,
                    out,
                )? {
                    found_any_untracked = true;
                }
            } else {
                // Normal mode: collapse untracked directory to `dir/` if it contains any non-ignored file.
                let mut probe = BTreeMap::new();
                let has_untracked_file = walk_untracked(
                    wt,
                    &child_rel,
                    UntrackedMode::Normal,
                    tracked_set,
                    tracked_dirs,
                    ignore_stack,
                    &mut probe,
                )?;
                if has_untracked_file {
                    let mut dir_entry = child_rel.clone();
                    dir_entry.push(b'/');
                    out.insert(dir_entry, (b'?', b'?'));
                    found_any_untracked = true;
                }
            }
        } else {
            if tracked_set.contains(child_rel.as_slice()) {
                continue;
            }
            if ignore_stack.is_ignored(&child_rel, &name, false) {
                continue;
            }
            out.insert(child_rel, (b'?', b'?'));
            found_any_untracked = true;
        }
    }

    ignore_stack.rules.truncate(saved_rules);
    Ok(found_any_untracked)
}

// ===========================================================================
// 6. show (<rev>:<path>, --stat, --name-only, --no-patch --format=...)
// ===========================================================================

pub fn cmd_show(repo: &GitRepo, args: &[String]) -> Option<GitExecResult> {
    if gate(repo.config.color_always_log, "config-color")
        || gate(repo.config.has_log_config, "config-log")
    {
        return None;
    }

    let mut no_patch = false;
    let mut stat = false;
    let mut name_only = false;
    let mut format: Option<PrettySpec> = None;
    let mut rev_arg: Option<&str> = None;

    for arg in args {
        let a = arg.as_str();
        match a {
            // It turns off an earlier `--stat`.
            "-s" | "--no-patch" if stat || name_only => return None,
            "-s" | "--no-patch" => no_patch = true,
            "--stat" => stat = true,
            "--name-only" => name_only = true,
            "--oneline" => format = Some(PrettySpec::OnelineShort),
            "--show-signature" => return None,
            _ if a.starts_with("--format=") => {
                format = Some(parse_pretty_spec(&a["--format=".len()..])?);
            }
            _ if a.starts_with("--pretty=") => {
                format = Some(parse_pretty_spec(&a["--pretty=".len()..])?);
            }
            _ if a.starts_with('-') => return None,
            _ => {
                if rev_arg.is_some() || is_file_name(repo, a) {
                    return None;
                }
                rev_arg = Some(a);
            }
        }
    }

    let path_spec = rev_arg.filter(|s| s.contains(':') && !s.contains("^{") && !s.contains("@{"));
    if mailmap_needs_git(repo, path_spec.is_none() && prints_names(format.as_ref())) {
        return None;
    }

    // Case 1: `git show <rev>:<path>` (with no diff/format flags)
    if let Some(spec) = path_spec {
        if no_patch || stat || name_only || format.is_some() {
            return None;
        }
        let oid = repo.store.resolve_rev(spec).ok()??;
        let obj = repo.store.read_object(&oid).ok()?;
        match obj.kind {
            ObjType::Blob => return ok_result(obj.data),
            ObjType::Tree => {
                let entries = parse_tree(&obj.data).ok()?;
                let mut out = Vec::new();
                out.extend_from_slice(b"tree ");
                out.extend_from_slice(spec.as_bytes());
                out.extend_from_slice(b"\n\n");
                for e in entries {
                    out.extend_from_slice(&e.name);
                    if e.is_tree() {
                        out.push(b'/');
                    }
                    out.push(b'\n');
                }
                return ok_result(out);
            }
            _ => return None,
        }
    }

    // Must be one of the proven commit show forms:
    // `--no-patch --format=...`, `--stat`, or `--name-only`
    if !no_patch && !stat && !name_only {
        return None;
    }
    if (stat || name_only)
        && (gate(repo.config.has_diff_config, "config-diff")
            || gate(repo.config.color_always_diff, "config-color"))
    {
        return None;
    }

    let rev = rev_arg.unwrap_or("HEAD");
    let oid = repo.store.resolve_rev(rev).ok()??;
    let obj = repo.store.read_object(&oid).ok()?;
    if obj.kind != ObjType::Commit {
        // Annotated tags or bare trees/blobs -> fallback.
        return None;
    }
    let commit = crate::git::objects::parse_commit(&obj.data).ok()?;
    if let Some(enc) = &commit.encoding {
        if !enc.eq_ignore_ascii_case("utf-8") && !enc.eq_ignore_ascii_case("utf8") {
            return None;
        }
    }
    if (stat || name_only) && commit.parents.len() > 1 {
        // Combined diff for merge commits -> fallback.
        return None;
    }

    stage("state");
    let mut out = Vec::new();
    match &format {
        Some(spec) => {
            if matches!(spec, PrettySpec::OnelineShort)
                && gate(repo.config.has_core_abbrev, "config-abbrev")
            {
                return None;
            }
            if !spec.is_empty() {
                format_commit(repo, &oid, &commit, spec, &mut out)?;
                if !matches!(spec, PrettySpec::Format(_)) {
                    out.push(b'\n');
                }
            }
        }
        None => {
            format_commit_medium(&oid, &commit, &mut out)?;
            out.push(b'\n');
        }
    }

    if no_patch && !stat && !name_only {
        return ok_result(out);
    }

    // Compute diff against parent (or empty tree for root commit).
    let old_tree = match commit.parents.first() {
        Some(parent_oid) => {
            let pt = repo.store.resolve_tree(parent_oid).ok()?;
            repo.store.flatten_tree(&pt).ok()?
        }
        None => BTreeMap::new(),
    };
    let new_tree = repo.store.flatten_tree(&commit.tree).ok()?;

    if stat {
        if let Some(wt) = &repo.work_tree {
            let paths: Vec<&[u8]> = new_tree.keys().map(|k| k.as_slice()).collect();
            if gate(
                has_risky_gitattributes(Some(wt), &repo.common_dir, &paths),
                "attributes",
            ) {
                return None;
            }
        }
    }

    let changes = compute_tree_to_tree_diff(repo, &old_tree, &new_tree, &[], true)?;
    if changes.is_empty() {
        return ok_result(out);
    }

    // The end of the line after `format:`, an empty line after the others.
    let joined = format.as_ref().is_some_and(|f| {
        f.is_empty() || matches!(f, PrettySpec::OnelineShort | PrettySpec::OnelineFull)
    });
    if !joined {
        out.push(b'\n');
    }

    if name_only {
        for ch in &changes {
            out.extend_from_slice(&quote_path(&ch.path));
            out.push(b'\n');
        }
    } else if stat {
        emit_diff_stat(&changes, &mut out)?;
    }

    ok_result(out)
}

// ===========================================================================
// 7. diff (--name-only, --name-status, --stat, unified text diff)
// ===========================================================================

#[derive(Copy, Clone, Eq, PartialEq)]
enum DiffMode {
    Unified(usize),
    NameOnly,
    NameStatus,
    Stat,
}

#[derive(Clone)]
struct FileChange {
    path: Vec<u8>,
    status: u8, // b'A', b'D', b'M'
    old_mode: u32,
    new_mode: u32,
    old_oid: Oid,
    new_oid: Oid,
    old_data: Option<Vec<u8>>,
    new_data: Option<Vec<u8>>,
}

fn has_worktree_diff_hook(repo: &GitRepo) -> bool {
    gate(repo.config.has_hooks_path, "config-hooks-path")
        || gate(
            repo.config.has_hook_config
                || has_executable_hook(&repo.common_dir, &["post-index-change"]),
            "hook",
        )
}

pub fn cmd_diff(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    if gate(repo.config.has_diff_config, "config-diff")
        || gate(repo.config.color_always_diff, "config-color")
        || gate(repo.config.has_crlf_config, "config-crlf")
        || gate(repo.config.has_attributes_file, "config-attributes")
        || gate(repo.config.has_weak_stat_config, "config-stat")
        || gate(!repo.config.file_mode, "config-file-mode")
    {
        return None;
    }

    let mut mode = DiffMode::Unified(3);
    let mut cached = false;
    let mut after_dd = false;
    let mut words: Vec<&str> = Vec::new();
    let mut words_before_option = 0;
    let mut forms = 0;
    let mut raw_paths: Vec<&str> = Vec::new();

    for arg in args {
        let a = arg.as_str();
        if !after_dd {
            if a == "--" {
                after_dd = true;
                continue;
            }
            if a.starts_with('-') {
                words_before_option = words.len();
                forms += usize::from(a != "--cached" && a != "--staged");
            }
            match a {
                "--cached" | "--staged" => {
                    cached = true;
                    continue;
                }
                "--name-only" => {
                    mode = DiffMode::NameOnly;
                    continue;
                }
                "--name-status" => {
                    mode = DiffMode::NameStatus;
                    continue;
                }
                "--stat" => {
                    mode = DiffMode::Stat;
                    continue;
                }
                _ if a.starts_with("-U") => {
                    let n: usize = a[2..].parse().ok()?;
                    mode = DiffMode::Unified(n);
                    continue;
                }
                _ if a.starts_with("--unified=") => {
                    let n: usize = a["--unified=".len()..].parse().ok()?;
                    mode = DiffMode::Unified(n);
                    continue;
                }
                _ if a.starts_with('-') => return None,
                _ => words.push(a),
            }
        } else {
            raw_paths.push(a);
        }
    }
    let (mut revs, paths) = revs_and_paths(repo, &words, after_dd)?;
    if words_before_option > revs.len() || forms > 1 {
        // An option after a path is an error, and git can print several forms together.
        return None;
    }
    raw_paths.extend(paths);
    if revs.len() > 2 || (revs.len() == 2 && revs.iter().any(|r| r.contains(".."))) {
        return None;
    }
    if let [range] = revs[..] {
        if let Some((from, to)) = range.split_once("..") {
            revs = vec![from, to];
        }
    }

    if matches!(mode, DiffMode::Unified(_)) && gate(repo.config.has_core_abbrev, "config-abbrev") {
        return None;
    }

    let mut pathspecs = Vec::with_capacity(raw_paths.len());
    for p in raw_paths {
        pathspecs.push(read_pathspec(repo, p)?);
    }

    let need_content = matches!(mode, DiffMode::Stat | DiffMode::Unified(_));

    let changes = if revs.len() == 2 {
        if cached {
            return None;
        }
        let oid1 = repo.store.resolve_rev(revs[0]).ok()??;
        let oid2 = repo.store.resolve_rev(revs[1]).ok()??;
        stage("state");
        let t1 = repo.store.resolve_tree(&oid1).ok()?;
        let t2 = repo.store.resolve_tree(&oid2).ok()?;
        let m1 = repo.store.flatten_tree(&t1).ok()?;
        let m2 = repo.store.flatten_tree(&t2).ok()?;
        if let Some(wt) = &repo.work_tree {
            let paths: Vec<&[u8]> = m2.keys().map(|k| k.as_slice()).collect();
            if gate(
                has_risky_gitattributes(Some(wt), &repo.common_dir, &paths),
                "attributes",
            ) {
                return None;
            }
        }
        compute_tree_to_tree_diff(repo, &m1, &m2, &pathspecs, need_content)?
    } else if cached {
        stage("state");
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
            has_risky_gitattributes(repo.work_tree.as_deref(), &repo.common_dir, &tracked_paths),
            "attributes",
        ) {
            return None;
        }
        let base_map = if let Some(rev) = revs.first() {
            let oid = repo.store.resolve_rev(rev).ok()??;
            let t = repo.store.resolve_tree(&oid).ok()?;
            repo.store.flatten_tree(&t).ok()?
        } else {
            match repo.store.resolve_rev("HEAD").ok()? {
                Some(oid) => {
                    let t = repo.store.resolve_tree(&oid).ok()?;
                    repo.store.flatten_tree(&t).ok()?
                }
                None => BTreeMap::new(),
            }
        };
        let mut idx_tree = BTreeMap::new();
        for e in &index.entries {
            idx_tree.insert(e.path.clone(), (e.mode, e.oid));
        }
        compute_tree_to_tree_diff(repo, &base_map, &idx_tree, &pathspecs, need_content)?
    } else if revs.len() == 1 {
        stage("state");
        if has_worktree_diff_hook(repo) {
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
        let oid = repo.store.resolve_rev(revs[0]).ok()??;
        let t = repo.store.resolve_tree(&oid).ok()?;
        let base_map = repo.store.flatten_tree(&t).ok()?;
        compute_tree_to_worktree_diff(repo, wt, &base_map, &index, &pathspecs, need_content, env)?
    } else {
        // Index vs worktree
        stage("state");
        if has_worktree_diff_hook(repo) {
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
        compute_index_to_worktree_diff(repo, wt, &index, &pathspecs, need_content, env)?
    };

    let mut out = Vec::new();
    match mode {
        DiffMode::NameOnly => {
            for ch in &changes {
                out.extend_from_slice(&quote_path(&ch.path));
                out.push(b'\n');
            }
        }
        DiffMode::NameStatus => {
            for ch in &changes {
                out.push(ch.status);
                out.push(b'\t');
                out.extend_from_slice(&quote_path(&ch.path));
                out.push(b'\n');
            }
        }
        DiffMode::Stat => {
            if !changes.is_empty() {
                emit_diff_stat(&changes, &mut out)?;
            }
        }
        DiffMode::Unified(ctx) => {
            for ch in &changes {
                emit_unified_diff(repo, ch, ctx, &mut out)?;
            }
        }
    }

    ok_result(out)
}

fn compute_tree_to_tree_diff(
    repo: &GitRepo,
    old_map: &BTreeMap<Vec<u8>, (u32, Oid)>,
    new_map: &BTreeMap<Vec<u8>, (u32, Oid)>,
    pathspecs: &[String],
    need_content: bool,
) -> Option<Vec<FileChange>> {
    let mut changes = Vec::new();
    let mut adds = 0usize;
    let mut dels = 0usize;

    let mut all_paths: BTreeMap<&[u8], ()> = BTreeMap::new();
    for k in old_map.keys() {
        all_paths.insert(k.as_slice(), ());
    }
    for k in new_map.keys() {
        all_paths.insert(k.as_slice(), ());
    }

    for path in all_paths.keys() {
        let old = old_map.get(*path).copied();
        let new = new_map.get(*path).copied();
        let is_submodule = [old, new].iter().flatten().any(|e| e.0 == GITLINK);
        if !path_matches_specs(path, is_submodule, pathspecs) {
            continue;
        }
        if type_changed(old.map(|e| e.0), new.map(|e| e.0)) {
            return None;
        }
        match (old, new) {
            (Some((om, oo)), Some((nm, no))) if om == nm && oo == no => continue,
            (None, Some((nm, no))) => {
                adds += 1;
                if need_content && (nm == 0o120000 || nm == 0o160000) {
                    return None;
                }
                let new_data = if need_content {
                    Some(repo.store.read_object(&no).ok()?.data)
                } else {
                    None
                };
                changes.push(FileChange {
                    path: path.to_vec(),
                    status: b'A',
                    old_mode: 0,
                    new_mode: nm,
                    old_oid: Oid::ZERO,
                    new_oid: no,
                    old_data: None,
                    new_data,
                });
            }
            (Some((om, oo)), None) => {
                dels += 1;
                if need_content && (om == 0o120000 || om == 0o160000) {
                    return None;
                }
                let old_data = if need_content {
                    Some(repo.store.read_object(&oo).ok()?.data)
                } else {
                    None
                };
                changes.push(FileChange {
                    path: path.to_vec(),
                    status: b'D',
                    old_mode: om,
                    new_mode: 0,
                    old_oid: oo,
                    new_oid: Oid::ZERO,
                    old_data,
                    new_data: None,
                });
            }
            (Some((om, oo)), Some((nm, no))) => {
                if need_content
                    && (om == 0o120000 || nm == 0o120000 || om == 0o160000 || nm == 0o160000)
                {
                    return None;
                }
                let (old_data, new_data) = if need_content {
                    (
                        Some(repo.store.read_object(&oo).ok()?.data),
                        Some(repo.store.read_object(&no).ok()?.data),
                    )
                } else {
                    (None, None)
                };
                changes.push(FileChange {
                    path: path.to_vec(),
                    status: b'M',
                    old_mode: om,
                    new_mode: nm,
                    old_oid: oo,
                    new_oid: no,
                    old_data,
                    new_data,
                });
            }
            (None, None) => unreachable!(),
        }
    }

    // Both adds and deletes -> rename detection could trigger in real git -> fallback.
    if adds > 0 && dels > 0 {
        return None;
    }

    Some(changes)
}

fn compute_index_to_worktree_diff(
    repo: &GitRepo,
    wt: &Path,
    index: &GitIndex,
    pathspecs: &[String],
    need_content: bool,
    env: &EnvView,
) -> Option<Vec<FileChange>> {
    let mut changes = Vec::new();
    for entry in &index.entries {
        if !path_matches_specs(&entry.path, entry.mode == GITLINK, pathspecs) {
            continue;
        }
        let rel_str = std::str::from_utf8(&entry.path).ok()?;
        let full_path = wt.join(rel_str);
        let meta = match std::fs::symlink_metadata(&full_path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if need_content && (entry.mode == 0o120000 || entry.mode == 0o160000) {
                    return None;
                }
                let old_data = if need_content {
                    Some(repo.store.read_object(&entry.oid).ok()?.data)
                } else {
                    None
                };
                changes.push(FileChange {
                    path: entry.path.clone(),
                    status: b'D',
                    old_mode: entry.mode,
                    new_mode: 0,
                    old_oid: entry.oid,
                    new_oid: Oid::ZERO,
                    old_data,
                    new_data: None,
                });
                continue;
            }
            Err(_) => return None,
        };

        if entry.mode == 0o160000 {
            if !meta.is_dir() {
                return None;
            }
            if part(|| check_submodule_dirty(&full_path, &entry.oid, env))? != b' ' {
                // Dirty submodule diff formatting -> fallback.
                return None;
            }
            continue;
        }
        if entry.mode == 0o120000 {
            if !meta.file_type().is_symlink() {
                return None;
            }
            let target = std::fs::read_link(&full_path).ok()?;
            let new_oid = hash_blob(target.to_string_lossy().as_bytes());
            if new_oid != entry.oid {
                if need_content {
                    return None;
                }
                changes.push(FileChange {
                    path: entry.path.clone(),
                    status: b'M',
                    old_mode: entry.mode,
                    new_mode: entry.mode,
                    old_oid: entry.oid,
                    new_oid,
                    old_data: None,
                    new_data: None,
                });
            }
            continue;
        }
        if !meta.file_type().is_file() {
            return None;
        }

        let new_mode = if (meta.permissions().mode() & 0o111) != 0 {
            0o100755
        } else {
            0o100644
        };
        if new_mode == entry.mode && index.stat_proves_clean(entry, &FileStat::from(&meta)) {
            continue;
        }

        let disk_data = std::fs::read(&full_path).ok()?;
        let new_oid = hash_blob(&disk_data);
        if new_oid == entry.oid && new_mode == entry.mode {
            continue;
        }
        let old_data = if need_content {
            Some(repo.store.read_object(&entry.oid).ok()?.data)
        } else {
            None
        };
        changes.push(FileChange {
            path: entry.path.clone(),
            status: b'M',
            old_mode: entry.mode,
            new_mode,
            old_oid: entry.oid,
            new_oid,
            old_data,
            new_data: if need_content { Some(disk_data) } else { None },
        });
    }
    Some(changes)
}

fn compute_tree_to_worktree_diff(
    repo: &GitRepo,
    wt: &Path,
    base_map: &BTreeMap<Vec<u8>, (u32, Oid)>,
    index: &GitIndex,
    pathspecs: &[String],
    need_content: bool,
    env: &EnvView,
) -> Option<Vec<FileChange>> {
    let mut idx_paths: BTreeMap<&[u8], &IndexEntry> = BTreeMap::new();
    for e in &index.entries {
        idx_paths.insert(e.path.as_slice(), e);
    }

    let mut all_paths: BTreeMap<&[u8], ()> = BTreeMap::new();
    for k in base_map.keys() {
        all_paths.insert(k.as_slice(), ());
    }
    for e in &index.entries {
        all_paths.insert(e.path.as_slice(), ());
    }

    let mut changes = Vec::new();
    let mut adds = 0usize;
    let mut dels = 0usize;

    for path in all_paths.keys() {
        let base = base_map.get(*path).copied();
        let in_idx = idx_paths.get(*path).copied();
        let modes = [base.map(|e| e.0), in_idx.map(|e| e.mode)];
        if !path_matches_specs(path, modes.contains(&Some(GITLINK)), pathspecs) {
            continue;
        }

        let rel_str = std::str::from_utf8(path).ok()?;
        let full_path = wt.join(rel_str);
        let disk_meta = std::fs::symlink_metadata(&full_path).ok();
        let no_folder = disk_meta.as_ref().is_some_and(|m| !m.is_dir());
        if type_changed(modes[0], modes[1]) || (modes[1] == Some(GITLINK) && no_folder) {
            return None;
        }

        match (base, in_idx, disk_meta) {
            (Some((bm, bo)), _, None) => {
                dels += 1;
                if need_content && (bm == 0o120000 || bm == 0o160000) {
                    return None;
                }
                let old_data = if need_content {
                    Some(repo.store.read_object(&bo).ok()?.data)
                } else {
                    None
                };
                changes.push(FileChange {
                    path: path.to_vec(),
                    status: b'D',
                    old_mode: bm,
                    new_mode: 0,
                    old_oid: bo,
                    new_oid: Oid::ZERO,
                    old_data,
                    new_data: None,
                });
            }
            (Some((bm, bo)), None, Some(_)) => {
                // Removed from index (even if still on disk, `git diff HEAD` sees it as deleted)
                dels += 1;
                if need_content && (bm == 0o120000 || bm == 0o160000) {
                    return None;
                }
                let old_data = if need_content {
                    Some(repo.store.read_object(&bo).ok()?.data)
                } else {
                    None
                };
                changes.push(FileChange {
                    path: path.to_vec(),
                    status: b'D',
                    old_mode: bm,
                    new_mode: 0,
                    old_oid: bo,
                    new_oid: Oid::ZERO,
                    old_data,
                    new_data: None,
                });
            }
            (None, Some(entry), Some(meta)) => {
                if entry.mode == 0o160000 || entry.mode == 0o120000 || !meta.file_type().is_file() {
                    return None;
                }
                adds += 1;
                let new_mode = if (meta.permissions().mode() & 0o111) != 0 {
                    0o100755
                } else {
                    0o100644
                };
                let disk_data = std::fs::read(&full_path).ok()?;
                let new_oid = hash_blob(&disk_data);
                changes.push(FileChange {
                    path: path.to_vec(),
                    status: b'A',
                    old_mode: 0,
                    new_mode,
                    old_oid: Oid::ZERO,
                    new_oid,
                    old_data: None,
                    new_data: if need_content { Some(disk_data) } else { None },
                });
            }
            (None, Some(_), None) => continue,
            (Some((bm, bo)), Some(entry), Some(meta)) => {
                if bm == 0o160000 || entry.mode == 0o160000 {
                    if bm != entry.mode
                        || bo != entry.oid
                        || part(|| check_submodule_dirty(&full_path, &bo, env))? != b' '
                    {
                        return None;
                    }
                    continue;
                }
                if bm == 0o120000 || entry.mode == 0o120000 || !meta.file_type().is_file() {
                    if meta.file_type().is_symlink() && bm == 0o120000 {
                        let target = std::fs::read_link(&full_path).ok()?;
                        let no = hash_blob(target.to_string_lossy().as_bytes());
                        if no == bo {
                            continue;
                        }
                    }
                    return None;
                }
                let new_mode = if (meta.permissions().mode() & 0o111) != 0 {
                    0o100755
                } else {
                    0o100644
                };
                let disk_data = std::fs::read(&full_path).ok()?;
                let new_oid = hash_blob(&disk_data);
                if new_mode == bm && new_oid == bo {
                    continue;
                }
                let old_data = if need_content {
                    Some(repo.store.read_object(&bo).ok()?.data)
                } else {
                    None
                };
                changes.push(FileChange {
                    path: path.to_vec(),
                    status: b'M',
                    old_mode: bm,
                    new_mode,
                    old_oid: bo,
                    new_oid,
                    old_data,
                    new_data: if need_content { Some(disk_data) } else { None },
                });
            }
            (None, None, _) => unreachable!(),
        }
    }

    if adds > 0 && dels > 0 {
        return None;
    }

    Some(changes)
}

// ---------------------------------------------------------------------------
// Myers Diff + Hunk & `--stat` Formatting
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(crate) enum EditOp {
    Equal,
    Delete,
    Insert,
}

pub(crate) fn split_lines(data: &[u8]) -> (Vec<&[u8]>, bool) {
    if data.is_empty() {
        return (Vec::new(), true);
    }
    let trailing_nl = data.ends_with(b"\n");
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' {
            lines.push(&data[start..i]);
            start = i + 1;
        }
    }
    if start < data.len() {
        lines.push(&data[start..]);
    }
    (lines, trailing_nl)
}

/// Myers O(ND) shortest edit script. Returns `None` if edit distance exceeds limit.
pub(crate) fn myers_diff(a: &[&[u8]], b: &[&[u8]]) -> Option<Vec<EditOp>> {
    let n = a.len();
    let m = b.len();
    if n == 0 {
        return Some(vec![EditOp::Insert; m]);
    }
    if m == 0 {
        return Some(vec![EditOp::Delete; n]);
    }
    if n + m > 8000 {
        return None;
    }
    let max_d = (n + m).min(1000);
    let offset = max_d as isize;
    let width = 2 * max_d + 1;
    let mut v = vec![0isize; width];
    let mut trace: Vec<Vec<isize>> = Vec::new();

    let mut found_d: Option<usize> = None;
    'outer: for d in 0..=max_d {
        trace.push(v.clone());
        let d_i = d as isize;
        let mut k = -d_i;
        while k <= d_i {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if (x as usize) >= n && (y as usize) >= m {
                found_d = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }

    let d_final = found_d?;
    let mut ops = Vec::with_capacity(n + m);
    let mut x = n as isize;
    let mut y = m as isize;

    for d in (1..=d_final).rev() {
        let prev_v = &trace[d];
        let k = x - y;
        let d_i = d as isize;
        let idx = (k + offset) as usize;
        let prev_k = if k == -d_i || (k != d_i && prev_v[idx - 1] < prev_v[idx + 1]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = prev_v[(prev_k + offset) as usize];
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            ops.push(EditOp::Equal);
            x -= 1;
            y -= 1;
        }
        if x == prev_x {
            ops.push(EditOp::Insert);
        } else {
            ops.push(EditOp::Delete);
        }
        x = prev_x;
        y = prev_y;
    }
    while x > 0 && y > 0 {
        ops.push(EditOp::Equal);
        x -= 1;
        y -= 1;
    }
    ops.reverse();
    Some(ops)
}

fn emit_diff_stat(changes: &[FileChange], out: &mut Vec<u8>) -> Option<()> {
    let mut rows: Vec<(Vec<u8>, usize, usize)> = Vec::with_capacity(changes.len());
    let mut total_ins = 0usize;
    let mut total_del = 0usize;
    let mut max_change = 0usize;
    let mut max_name_len = 0usize;

    for ch in changes {
        let old_bytes = ch.old_data.as_deref().unwrap_or(&[]);
        let new_bytes = ch.new_data.as_deref().unwrap_or(&[]);
        if buffer_is_binary(old_bytes)
            || buffer_is_binary(new_bytes)
            || buffer_has_crlf(old_bytes)
            || buffer_has_crlf(new_bytes)
        {
            return None;
        }
        let (a_lines, _) = split_lines(old_bytes);
        let (b_lines, _) = split_lines(new_bytes);
        let (ins, del) = if a_lines.is_empty() {
            (b_lines.len(), 0)
        } else if b_lines.is_empty() {
            (0, a_lines.len())
        } else {
            let ops = myers_diff(&a_lines, &b_lines)?;
            let mut ins = 0usize;
            let mut del = 0usize;
            for op in ops {
                match op {
                    EditOp::Insert => ins += 1,
                    EditOp::Delete => del += 1,
                    EditOp::Equal => {}
                }
            }
            (ins, del)
        };
        let qname = quote_path(&ch.path);
        // Conservative fallback for very long paths where git truncates with `...`
        if qname.len() > 36 {
            return None;
        }
        max_name_len = max_name_len.max(qname.len());
        max_change = max_change.max(ins + del);
        total_ins += ins;
        total_del += del;
        rows.push((qname, ins, del));
    }

    let stat_width = 80usize;
    let number_width = digit_count(max_change);
    let graph_width = stat_width.saturating_sub(max_name_len + number_width + 6);
    if max_change > graph_width {
        // Scaled graph rounding can be subtle when graph_width is exceeded -> fallback if tight.
        if graph_width < 8 {
            return None;
        }
    }

    for (qname, ins, del) in &rows {
        let sum = ins + del;
        out.push(b' ');
        out.extend_from_slice(qname);
        for _ in qname.len()..max_name_len {
            out.push(b' ');
        }
        let num_str = format!(" | {:>width$}", sum, width = number_width);
        out.extend_from_slice(num_str.as_bytes());
        if sum > 0 {
            out.push(b' ');
            let (plus, minus) = if max_change <= graph_width {
                (*ins, *del)
            } else {
                scaled_bars(*ins, *del, graph_width, max_change)
            };
            for _ in 0..plus {
                out.push(b'+');
            }
            for _ in 0..minus {
                out.push(b'-');
            }
        }
        out.push(b'\n');
    }

    // Summary line
    let files = rows.len();
    let mut summary = format!(
        " {} {}",
        files,
        if files == 1 {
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
    Some(())
}

/// The number of digits of `n`.
fn digit_count(n: usize) -> usize {
    n.checked_ilog10().map_or(1, |log| log as usize + 1)
}

/// The `+` and `-` of a row of `--stat` when the largest change is wider than the graph.
/// The rule is from the output of git: docs/issues/014-git-read-commands.md.
fn scaled_bars(ins: usize, del: usize, graph_width: usize, max_change: usize) -> (usize, usize) {
    let bar = |lines: usize| match lines {
        0 => 0,
        n => 1 + n * (graph_width - 1) / max_change,
    };
    let at_least = if ins > 0 && del > 0 { 2 } else { 0 };
    let row = bar(ins + del).max(at_least);
    if ins < del {
        let plus = bar(ins);
        (plus, row - plus)
    } else {
        let minus = bar(del);
        (row - minus, minus)
    }
}

fn emit_unified_diff(repo: &GitRepo, ch: &FileChange, ctx: usize, out: &mut Vec<u8>) -> Option<()> {
    let old_bytes = ch.old_data.as_deref().unwrap_or(&[]);
    let new_bytes = ch.new_data.as_deref().unwrap_or(&[]);
    if buffer_is_binary(old_bytes)
        || buffer_is_binary(new_bytes)
        || buffer_has_crlf(old_bytes)
        || buffer_has_crlf(new_bytes)
    {
        return None;
    }

    let mut a_path = Vec::with_capacity(ch.path.len() + 2);
    a_path.extend_from_slice(b"a/");
    a_path.extend_from_slice(&ch.path);
    let mut b_path = Vec::with_capacity(ch.path.len() + 2);
    b_path.extend_from_slice(b"b/");
    b_path.extend_from_slice(&ch.path);
    let qa = quote_path(&a_path);
    let qb = quote_path(&b_path);

    let (a_lines, a_nl) = split_lines(old_bytes);
    let (b_lines, b_nl) = split_lines(new_bytes);

    let ops = if a_lines == b_lines && a_nl == b_nl {
        Vec::new()
    } else if a_lines.is_empty() {
        vec![EditOp::Insert; b_lines.len()]
    } else if b_lines.is_empty() {
        vec![EditOp::Delete; a_lines.len()]
    } else {
        // Compute diff on `(line, has_nl)` so missing trailing newline differences are caught.
        let mut a_tagged: Vec<Vec<u8>> = a_lines.iter().map(|l| l.to_vec()).collect();
        let mut b_tagged: Vec<Vec<u8>> = b_lines.iter().map(|l| l.to_vec()).collect();
        if !a_nl {
            if let Some(last) = a_tagged.last_mut() {
                last.push(0); // sentinel for no-newline
            }
        }
        if !b_nl {
            if let Some(last) = b_tagged.last_mut() {
                last.push(0);
            }
        }
        let a_refs: Vec<&[u8]> = a_tagged.iter().map(|v| v.as_slice()).collect();
        let b_refs: Vec<&[u8]> = b_tagged.iter().map(|v| v.as_slice()).collect();
        let ops = myers_diff(&a_refs, &b_refs)?;
        // Check for ambiguous shiftable pure-insert/pure-delete runs where Git's indentHeuristic
        // might choose a different line boundary -> fallback for 100% parity!
        if has_ambiguous_shift(&ops, &a_lines, &b_lines) {
            return None;
        }
        ops
    };

    // Header
    out.extend_from_slice(b"diff --git ");
    out.extend_from_slice(&qa);
    out.push(b' ');
    out.extend_from_slice(&qb);
    out.push(b'\n');

    match ch.status {
        b'A' => {
            let line = format!("new file mode {:06o}\n", ch.new_mode);
            out.extend_from_slice(line.as_bytes());
        }
        b'D' => {
            let line = format!("deleted file mode {:06o}\n", ch.old_mode);
            out.extend_from_slice(line.as_bytes());
        }
        _ => {
            if ch.old_mode != ch.new_mode {
                let line = format!(
                    "old mode {:06o}\nnew mode {:06o}\n",
                    ch.old_mode, ch.new_mode
                );
                out.extend_from_slice(line.as_bytes());
            }
        }
    }

    let default_abbrev = repo.store.default_abbrev_len();
    let short_old = if ch.old_oid == Oid::ZERO {
        "0".repeat(default_abbrev)
    } else {
        repo.store.short_oid(&ch.old_oid, None)
    };
    let short_new = if ch.new_oid == Oid::ZERO {
        "0".repeat(default_abbrev)
    } else {
        repo.store.short_oid(&ch.new_oid, None)
    };

    if ch.old_oid != ch.new_oid {
        out.extend_from_slice(b"index ");
        out.extend_from_slice(short_old.as_bytes());
        out.extend_from_slice(b"..");
        out.extend_from_slice(short_new.as_bytes());
        if ch.status == b'M' && ch.old_mode == ch.new_mode {
            let mode_s = format!(" {:06o}", ch.old_mode);
            out.extend_from_slice(mode_s.as_bytes());
        }
        out.push(b'\n');
    }

    if ops.is_empty() {
        return Some(());
    }

    out.extend_from_slice(b"--- ");
    if ch.status == b'A' {
        out.extend_from_slice(b"/dev/null\n");
    } else {
        out.extend_from_slice(&qa);
        out.push(b'\n');
    }
    out.extend_from_slice(b"+++ ");
    if ch.status == b'D' {
        out.extend_from_slice(b"/dev/null\n");
    } else {
        out.extend_from_slice(&qb);
        out.push(b'\n');
    }

    // Build unified hunks from ops
    struct Step {
        op: EditOp,
        a_idx: usize,
        b_idx: usize,
    }
    let mut steps = Vec::with_capacity(ops.len());
    let (mut ai, mut bi) = (0usize, 0usize);
    for op in ops {
        steps.push(Step {
            op,
            a_idx: ai,
            b_idx: bi,
        });
        match op {
            EditOp::Equal => {
                ai += 1;
                bi += 1;
            }
            EditOp::Delete => ai += 1,
            EditOp::Insert => bi += 1,
        }
    }

    let change_indices: Vec<usize> = steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s.op != EditOp::Equal)
        .map(|(i, _)| i)
        .collect();
    if change_indices.is_empty() {
        return Some(());
    }

    let mut hunks: Vec<(usize, usize)> = Vec::new();
    let mut h_start = change_indices[0].saturating_sub(ctx);
    let mut h_end = (change_indices[0] + ctx + 1).min(steps.len());

    for &ci in &change_indices[1..] {
        let next_start = ci.saturating_sub(ctx);
        let next_end = (ci + ctx + 1).min(steps.len());
        if next_start <= h_end {
            h_end = next_end;
        } else {
            hunks.push((h_start, h_end));
            h_start = next_start;
            h_end = next_end;
        }
    }
    hunks.push((h_start, h_end));

    for (hs, he) in hunks {
        let slice = &steps[hs..he];
        let a_count = slice.iter().filter(|s| s.op != EditOp::Insert).count();
        let b_count = slice.iter().filter(|s| s.op != EditOp::Delete).count();
        let a_start_0 = slice[0].a_idx;
        let b_start_0 = slice[0].b_idx;
        let a_hdr = format_hunk_range(a_start_0, a_count);
        let b_hdr = format_hunk_range(b_start_0, b_count);

        out.extend_from_slice(b"@@ -");
        out.extend_from_slice(a_hdr.as_bytes());
        out.extend_from_slice(b" +");
        out.extend_from_slice(b_hdr.as_bytes());
        out.extend_from_slice(b" @@");

        if a_start_0 > 0 {
            if let Some(func) = find_default_funcname(&a_lines, a_start_0) {
                out.push(b' ');
                out.extend_from_slice(func);
            }
        }
        out.push(b'\n');

        for s in slice {
            match s.op {
                EditOp::Equal => {
                    out.push(b' ');
                    out.extend_from_slice(a_lines[s.a_idx]);
                    out.push(b'\n');
                    if !a_nl
                        && s.a_idx + 1 == a_lines.len()
                        && !b_nl
                        && s.b_idx + 1 == b_lines.len()
                    {
                        out.extend_from_slice(b"\\ No newline at end of file\n");
                    }
                }
                EditOp::Delete => {
                    out.push(b'-');
                    out.extend_from_slice(a_lines[s.a_idx]);
                    out.push(b'\n');
                    if !a_nl && s.a_idx + 1 == a_lines.len() {
                        out.extend_from_slice(b"\\ No newline at end of file\n");
                    }
                }
                EditOp::Insert => {
                    out.push(b'+');
                    out.extend_from_slice(b_lines[s.b_idx]);
                    out.push(b'\n');
                    if !b_nl && s.b_idx + 1 == b_lines.len() {
                        out.extend_from_slice(b"\\ No newline at end of file\n");
                    }
                }
            }
        }
    }

    Some(())
}

fn format_hunk_range(start_0: usize, count: usize) -> String {
    if count == 0 {
        format!("{start_0},0")
    } else if count == 1 {
        format!("{}", start_0 + 1)
    } else {
        format!("{},{count}", start_0 + 1)
    }
}

fn find_default_funcname<'a>(a_lines: &[&'a [u8]], hunk_start: usize) -> Option<&'a [u8]> {
    for i in (0..hunk_start).rev() {
        let line = a_lines[i];
        if let Some(&first) = line.first() {
            if first.is_ascii_alphabetic() || first == b'_' || first == b'$' {
                let mut end = line.len().min(80);
                while end > 0 && matches!(line[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
                    end -= 1;
                }
                return Some(&line[..end]);
            }
        }
    }
    None
}

fn has_ambiguous_shift(ops: &[EditOp], a: &[&[u8]], b: &[&[u8]]) -> bool {
    let mut i = 0usize;
    let (mut ai, mut bi) = (0usize, 0usize);
    while i < ops.len() {
        if ops[i] == EditOp::Equal {
            ai += 1;
            bi += 1;
            i += 1;
            continue;
        }
        let mut del_cnt = 0usize;
        let mut ins_cnt = 0usize;
        let start_ai = ai;
        let start_bi = bi;
        while i < ops.len() && ops[i] != EditOp::Equal {
            match ops[i] {
                EditOp::Delete => {
                    del_cnt += 1;
                    ai += 1;
                }
                EditOp::Insert => {
                    ins_cnt += 1;
                    bi += 1;
                }
                EditOp::Equal => unreachable!(),
            }
            i += 1;
        }
        if del_cnt > 0 && ins_cnt == 0 {
            let can_up = start_ai > 0 && a[start_ai - 1] == a[ai - 1];
            let can_down = ai < a.len() && a[start_ai] == a[ai];
            if can_up || can_down {
                return true;
            }
        } else if ins_cnt > 0 && del_cnt == 0 {
            let can_up = start_bi > 0 && b[start_bi - 1] == b[bi - 1];
            let can_down = bi < b.len() && b[start_bi] == b[bi];
            if can_up || can_down {
                return true;
            }
        }
    }
    false
}

// ===========================================================================
// 8. log (--oneline, -n N / -N, --format=..., --pretty=..., --no-merges, A..B)
// ===========================================================================

#[derive(Clone)]
enum PrettySpec {
    OnelineShort,
    OnelineFull,
    Short,
    Medium,
    Full,
    Fuller,
    /// `--format=<fmt>` or `--pretty=tformat:<fmt>` (adds trailing `\n` per commit)
    TFormat(String),
    /// `--pretty=format:<fmt>` (separator `\n` between commits, no trailing `\n`)
    Format(String),
}

impl PrettySpec {
    /// Nothing at all is printed for a commit, not even the end of a line.
    fn is_empty(&self) -> bool {
        matches!(self, PrettySpec::TFormat(f) | PrettySpec::Format(f) if f.is_empty())
    }
}

/// A mailmap changes the names of the formats that are not a line of `%`.
fn prints_names(format: Option<&PrettySpec>) -> bool {
    matches!(
        format,
        None | Some(PrettySpec::Short | PrettySpec::Medium | PrettySpec::Full | PrettySpec::Fuller)
    )
}

/// Whether git has to run `log` or `show` because of a mailmap (issue 297). `names` tells
/// whether the command prints a name that it changes. Git reads it before every command, and
/// tells when it cannot.
fn mailmap_needs_git(repo: &GitRepo, names: bool) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    let mut settings = ["mailmap.file", "mailmap.blob"].iter();
    if gate(
        settings.any(|key| repo.config.get(key).is_some()),
        "config-mailmap",
    ) {
        return true;
    }
    let needs_git = match &repo.work_tree {
        Some(top) => {
            // Git does not follow a link here.
            let mut options = std::fs::File::options();
            options.read(true);
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            match options.open(top.join(".mailmap")) {
                Ok(_) => names,
                Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            }
        }
        None => match repo.store.resolve_rev("HEAD:.mailmap") {
            Ok(None) => false,
            Ok(Some(oid)) => {
                let object = repo.store.read_object(&oid);
                names || !object.is_ok_and(|o| o.kind == ObjType::Blob)
            }
            Err(_) => true,
        },
    };
    gate(needs_git, "mailmap")
}

fn parse_pretty_spec(raw: &str) -> Option<PrettySpec> {
    if let Some(f) = raw.strip_prefix("tformat:") {
        validate_format_placeholders(f)?;
        return Some(PrettySpec::TFormat(f.to_string()));
    }
    if let Some(f) = raw.strip_prefix("format:") {
        validate_format_placeholders(f)?;
        return Some(PrettySpec::Format(f.to_string()));
    }
    match raw {
        "oneline" => Some(PrettySpec::OnelineFull),
        "short" => Some(PrettySpec::Short),
        "medium" => Some(PrettySpec::Medium),
        "full" => Some(PrettySpec::Full),
        "fuller" => Some(PrettySpec::Fuller),
        "raw" | "email" | "reference" | "mboxrd" => None,
        other => {
            // Git knows more names, short forms and capital letters.
            if !other.contains('%') && !other.is_empty() {
                return None;
            }
            validate_format_placeholders(other)?;
            Some(PrettySpec::TFormat(other.to_string()))
        }
    }
}

fn validate_format_placeholders(fmt: &str) -> Option<()> {
    let b = fmt.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'%' {
            i += 1;
            if i >= b.len() {
                return None;
            }
            match b[i] {
                b'%' | b'H' | b'h' | b'T' | b't' | b'P' | b'p' | b's' | b'b' | b'B' | b'n' => {
                    i += 1;
                }
                b'a' | b'c' => {
                    let next = *b.get(i + 1)?;
                    if !matches!(next, b'n' | b'e' | b't' | b'd' | b'i' | b'I' | b's') {
                        return None;
                    }
                    i += 2;
                }
                _ => return None,
            }
        } else {
            i += 1;
        }
    }
    Some(())
}

pub fn cmd_log(repo: &GitRepo, args: &[String]) -> Option<GitExecResult> {
    if gate(repo.config.color_always_log, "config-color")
        || gate(repo.config.has_log_config, "config-log")
    {
        return None;
    }

    let mut max_count: Option<usize> = None;
    let mut no_merges = false;
    let mut format: Option<PrettySpec> = None;
    let mut rev_spec: Option<&str> = None;
    let mut i = 0usize;

    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--oneline" => {
                format = Some(PrettySpec::OnelineShort);
            }
            "--no-merges" => no_merges = true,
            "--show-signature" => return None,
            "-n" | "--max-count" => {
                let v = args.get(i + 1)?;
                max_count = Some(v.parse().ok()?);
                i += 1;
            }
            _ if a.starts_with("-n") && a.len() > 2 => {
                max_count = Some(a[2..].parse().ok()?);
            }
            _ if a.starts_with("--max-count=") => {
                max_count = Some(a["--max-count=".len()..].parse().ok()?);
            }
            _ if a.starts_with('-')
                && a.len() > 1
                && a[1..].bytes().all(|b| b.is_ascii_digit()) =>
            {
                max_count = Some(a[1..].parse().ok()?);
            }
            _ if a.starts_with("--format=") => {
                format = Some(parse_pretty_spec(&a["--format=".len()..])?);
            }
            _ if a.starts_with("--pretty=") => {
                format = Some(parse_pretty_spec(&a["--pretty=".len()..])?);
            }
            _ if a.starts_with('-') => return None,
            _ => {
                if rev_spec.is_some() || is_file_name(repo, a) {
                    return None;
                }
                rev_spec = Some(a);
            }
        }
        i += 1;
    }

    if mailmap_needs_git(repo, prints_names(format.as_ref())) {
        return None;
    }

    // Check if core.abbrev could affect output
    let has_hash = matches!(&format, Some(PrettySpec::OnelineShort))
        || matches!(
            &format,
            Some(PrettySpec::TFormat(f) | PrettySpec::Format(f))
                if f.contains("%h") || f.contains("%t") || f.contains("%p")
        );
    if gate(has_hash && repo.config.has_core_abbrev, "config-abbrev") {
        return None;
    }

    let (exclude_rev, include_rev) = match rev_spec {
        None => (None, "HEAD"),
        Some(spec) => {
            if spec.contains("...") {
                return None;
            }
            if let Some((left, right)) = spec.split_once("..") {
                let ex = if left.is_empty() { "HEAD" } else { left };
                let inc = if right.is_empty() { "HEAD" } else { right };
                (Some(ex), inc)
            } else {
                (None, spec)
            }
        }
    };

    let start_oid = repo.store.resolve_rev(include_rev).ok()??;
    let start_peeled = repo.store.peel_tags(&start_oid).ok()?;

    // Mark all commits reachable from `exclude_rev` as uninteresting.
    let mut uninteresting: HashSet<Oid> = HashSet::new();
    if let Some(ex) = exclude_rev {
        let ex_oid = repo.store.resolve_rev(ex).ok()??;
        stage("state");
        let ex_peeled = repo.store.peel_tags(&ex_oid).ok()?;
        let mut stack = vec![ex_peeled];
        while let Some(cur) = stack.pop() {
            if !uninteresting.insert(cur) {
                continue;
            }
            if uninteresting.len() > 50_000 {
                return None;
            }
            let c = repo.store.resolve_commit(&cur).ok()?;
            for p in c.parents {
                if !uninteresting.contains(&p) {
                    stack.push(p);
                }
            }
        }
    }

    stage("state");
    if max_count == Some(0) {
        return ok_result(Vec::new());
    }

    struct HeapItem {
        ts: i64,
        order: usize,
        oid: Oid,
        commit: Box<Commit>,
    }
    impl PartialEq for HeapItem {
        fn eq(&self, other: &Self) -> bool {
            self.ts == other.ts && self.order == other.order && self.oid == other.oid
        }
    }
    impl Eq for HeapItem {}
    impl Ord for HeapItem {
        fn cmp(&self, other: &Self) -> Ordering {
            self.ts
                .cmp(&other.ts)
                .then_with(|| other.order.cmp(&self.order))
        }
    }
    impl PartialOrd for HeapItem {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    let mut heap: BinaryHeap<HeapItem> = BinaryHeap::new();
    let mut queued: HashSet<Oid> = HashSet::new();
    let mut seq = 0usize;

    if !uninteresting.contains(&start_peeled) {
        let first_commit = repo.store.resolve_commit(&start_peeled).ok()?;
        queued.insert(start_peeled);
        heap.push(HeapItem {
            ts: first_commit.committer.timestamp,
            order: seq,
            oid: start_peeled,
            commit: Box::new(first_commit),
        });
        seq += 1;
    }

    let pretty = format.unwrap_or(PrettySpec::Medium);
    let mut out = Vec::new();
    let mut emitted = 0usize;

    while let Some(item) = heap.pop() {
        if let Some(enc) = &item.commit.encoding {
            if !enc.eq_ignore_ascii_case("utf-8") && !enc.eq_ignore_ascii_case("utf8") {
                return None;
            }
        }

        for &p in &item.commit.parents {
            if !uninteresting.contains(&p) && queued.insert(p) {
                let pc = repo.store.resolve_commit(&p).ok()?;
                heap.push(HeapItem {
                    ts: pc.committer.timestamp,
                    order: seq,
                    oid: p,
                    commit: Box::new(pc),
                });
                seq += 1;
            }
        }

        if no_merges && item.commit.parents.len() > 1 {
            continue;
        }

        if emitted > 0 {
            match pretty {
                PrettySpec::OnelineShort | PrettySpec::OnelineFull | PrettySpec::TFormat(_) => {}
                PrettySpec::Format(_) => out.push(b'\n'),
                PrettySpec::Short | PrettySpec::Medium | PrettySpec::Full | PrettySpec::Fuller => {
                    out.push(b'\n');
                }
            }
        }

        match &pretty {
            PrettySpec::OnelineShort | PrettySpec::OnelineFull => {
                format_commit(repo, &item.oid, &item.commit, &pretty, &mut out)?;
                out.push(b'\n');
            }
            PrettySpec::TFormat(f) if f.is_empty() => {}
            PrettySpec::TFormat(_) => {
                format_commit(repo, &item.oid, &item.commit, &pretty, &mut out)?;
                out.push(b'\n');
            }
            PrettySpec::Format(_) => {
                format_commit(repo, &item.oid, &item.commit, &pretty, &mut out)?;
            }
            PrettySpec::Medium => {
                format_commit_medium(&item.oid, &item.commit, &mut out)?;
                out.push(b'\n');
            }
            PrettySpec::Short => {
                format_commit_short(&item.oid, &item.commit, &mut out)?;
                out.push(b'\n');
            }
            PrettySpec::Full => {
                format_commit_full(&item.oid, &item.commit, &mut out)?;
                out.push(b'\n');
            }
            PrettySpec::Fuller => {
                format_commit_fuller(&item.oid, &item.commit, &mut out)?;
                out.push(b'\n');
            }
        }

        emitted += 1;
        if let Some(lim) = max_count {
            if emitted >= lim {
                break;
            }
        }
    }

    ok_result(out)
}

/// White space at the end of a line of a commit message does not count.
pub(crate) fn message_line(line: &str) -> &str {
    line.trim_end_matches([' ', '\t', '\r', '\n'])
}

pub(crate) fn commit_subject(msg: &str) -> String {
    let lines = msg.split('\n').map(message_line);
    let lines = lines.skip_while(|line| line.is_empty());
    let title: Vec<&str> = lines.take_while(|line| !line.is_empty()).collect();
    title.join(" ")
}

/// What is after the title and the empty lines around it, as it is.
fn commit_body(msg: &str) -> &str {
    let mut rest = msg;
    for skip_empty in [true, false, true] {
        while let Some(line) = rest.split_inclusive('\n').next() {
            if message_line(line).is_empty() != skip_empty {
                break;
            }
            rest = &rest[line.len()..];
        }
    }
    rest
}

fn format_commit(
    repo: &GitRepo,
    oid: &Oid,
    commit: &Commit,
    spec: &PrettySpec,
    out: &mut Vec<u8>,
) -> Option<()> {
    match spec {
        PrettySpec::OnelineShort => {
            out.extend_from_slice(repo.store.short_oid(oid, None).as_bytes());
            out.push(b' ');
            out.extend_from_slice(commit_subject(&commit.message).as_bytes());
            Some(())
        }
        PrettySpec::OnelineFull => {
            out.extend_from_slice(oid.to_hex().as_bytes());
            out.push(b' ');
            out.extend_from_slice(commit_subject(&commit.message).as_bytes());
            Some(())
        }
        PrettySpec::Short => format_commit_short(oid, commit, out),
        PrettySpec::Medium => format_commit_medium(oid, commit, out),
        PrettySpec::Full => format_commit_full(oid, commit, out),
        PrettySpec::Fuller => format_commit_fuller(oid, commit, out),
        PrettySpec::TFormat(fmt) | PrettySpec::Format(fmt) => {
            let b = fmt.as_bytes();
            let mut i = 0usize;
            while i < b.len() {
                if b[i] == b'%' {
                    i += 1;
                    match b[i] {
                        b'%' => {
                            out.push(b'%');
                            i += 1;
                        }
                        b'n' => {
                            out.push(b'\n');
                            i += 1;
                        }
                        b'H' => {
                            out.extend_from_slice(oid.to_hex().as_bytes());
                            i += 1;
                        }
                        b'h' => {
                            out.extend_from_slice(repo.store.short_oid(oid, None).as_bytes());
                            i += 1;
                        }
                        b'T' => {
                            out.extend_from_slice(commit.tree.to_hex().as_bytes());
                            i += 1;
                        }
                        b't' => {
                            out.extend_from_slice(
                                repo.store.short_oid(&commit.tree, None).as_bytes(),
                            );
                            i += 1;
                        }
                        b'P' => {
                            for (idx, p) in commit.parents.iter().enumerate() {
                                if idx > 0 {
                                    out.push(b' ');
                                }
                                out.extend_from_slice(p.to_hex().as_bytes());
                            }
                            i += 1;
                        }
                        b'p' => {
                            for (idx, p) in commit.parents.iter().enumerate() {
                                if idx > 0 {
                                    out.push(b' ');
                                }
                                out.extend_from_slice(repo.store.short_oid(p, None).as_bytes());
                            }
                            i += 1;
                        }
                        b's' => {
                            out.extend_from_slice(commit_subject(&commit.message).as_bytes());
                            i += 1;
                        }
                        b'b' => {
                            out.extend_from_slice(commit_body(&commit.message).as_bytes());
                            i += 1;
                        }
                        b'B' => {
                            out.extend_from_slice(commit.message.as_bytes());
                            i += 1;
                        }
                        b'a' | b'c' => {
                            let sig = if b[i] == b'a' {
                                &commit.author
                            } else {
                                &commit.committer
                            };
                            let sub = *b.get(i + 1)?;
                            match sub {
                                b'n' => out.extend_from_slice(sig.name.as_bytes()),
                                b'e' => out.extend_from_slice(sig.email.as_bytes()),
                                b't' => out.extend_from_slice(sig.timestamp.to_string().as_bytes()),
                                b'd' => {
                                    out.extend_from_slice(format_git_date_default(sig).as_bytes())
                                }
                                b'i' => out.extend_from_slice(format_git_date_iso(sig).as_bytes()),
                                b'I' => out
                                    .extend_from_slice(format_git_date_iso_strict(sig).as_bytes()),
                                b's' => {
                                    out.extend_from_slice(format_git_date_short(sig).as_bytes())
                                }
                                _ => return None,
                            }
                            i += 2;
                        }
                        _ => return None,
                    }
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            Some(())
        }
    }
}

fn format_commit_medium(oid: &Oid, commit: &Commit, out: &mut Vec<u8>) -> Option<()> {
    let mut s = String::new();
    let _ = writeln!(&mut s, "commit {}", oid.to_hex());
    if commit.parents.len() > 1 {
        let _ = write!(&mut s, "Merge:");
        for p in &commit.parents {
            let _ = write!(&mut s, " {}", p.to_short_hex(7));
        }
        s.push('\n');
    }
    let _ = writeln!(
        &mut s,
        "Author: {} <{}>",
        commit.author.name, commit.author.email
    );
    let _ = writeln!(
        &mut s,
        "Date:   {}",
        format_git_date_default(&commit.author)
    );
    s.push('\n');
    append_indented_message(&commit.message, true, &mut s)?;
    out.extend_from_slice(s.as_bytes());
    Some(())
}

fn format_commit_short(oid: &Oid, commit: &Commit, out: &mut Vec<u8>) -> Option<()> {
    let mut s = String::new();
    let _ = writeln!(&mut s, "commit {}", oid.to_hex());
    if commit.parents.len() > 1 {
        let _ = write!(&mut s, "Merge:");
        for p in &commit.parents {
            let _ = write!(&mut s, " {}", p.to_short_hex(7));
        }
        s.push('\n');
    }
    let _ = writeln!(
        &mut s,
        "Author: {} <{}>",
        commit.author.name, commit.author.email
    );
    s.push('\n');
    append_indented_message(&commit.message, false, &mut s)?;
    out.extend_from_slice(s.as_bytes());
    Some(())
}

fn format_commit_full(oid: &Oid, commit: &Commit, out: &mut Vec<u8>) -> Option<()> {
    let mut s = String::new();
    let _ = writeln!(&mut s, "commit {}", oid.to_hex());
    if commit.parents.len() > 1 {
        let _ = write!(&mut s, "Merge:");
        for p in &commit.parents {
            let _ = write!(&mut s, " {}", p.to_short_hex(7));
        }
        s.push('\n');
    }
    let _ = writeln!(
        &mut s,
        "Author: {} <{}>",
        commit.author.name, commit.author.email
    );
    let _ = writeln!(
        &mut s,
        "Commit: {} <{}>",
        commit.committer.name, commit.committer.email
    );
    s.push('\n');
    append_indented_message(&commit.message, true, &mut s)?;
    out.extend_from_slice(s.as_bytes());
    Some(())
}

fn format_commit_fuller(oid: &Oid, commit: &Commit, out: &mut Vec<u8>) -> Option<()> {
    let mut s = String::new();
    let _ = writeln!(&mut s, "commit {}", oid.to_hex());
    if commit.parents.len() > 1 {
        let _ = write!(&mut s, "Merge:");
        for p in &commit.parents {
            let _ = write!(&mut s, " {}", p.to_short_hex(7));
        }
        s.push('\n');
    }
    let _ = writeln!(
        &mut s,
        "Author:     {} <{}>",
        commit.author.name, commit.author.email
    );
    let _ = writeln!(
        &mut s,
        "AuthorDate: {}",
        format_git_date_default(&commit.author)
    );
    let _ = writeln!(
        &mut s,
        "Commit:     {} <{}>",
        commit.committer.name, commit.committer.email
    );
    let _ = writeln!(
        &mut s,
        "CommitDate: {}",
        format_git_date_default(&commit.committer)
    );
    s.push('\n');
    append_indented_message(&commit.message, true, &mut s)?;
    out.extend_from_slice(s.as_bytes());
    Some(())
}

/// The message as `medium` prints it, or only the lines of the title. `None` for what is left
/// to git: no text at all, and a tab in a line where a character may not be one column wide.
fn append_indented_message(msg: &str, whole: bool, out: &mut String) -> Option<()> {
    let lines = msg.split('\n').map(message_line);
    let mut lines: Vec<&str> = lines.skip_while(|line| line.is_empty()).collect();
    if !whole {
        let title = lines.iter().take_while(|line| !line.is_empty()).count();
        lines.truncate(title);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return None;
    }
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str("    ");
        if !whole || !line.contains('\t') {
            out.push_str(line);
            continue;
        }
        // Git stops after a control character, such as in the codes for colours.
        if !line.is_ascii() || line.chars().any(|c| c != '\t' && c.is_ascii_control()) {
            return None;
        }
        let mut column = 0;
        for c in line.chars() {
            let width = if c == '\t' { 8 - column % 8 } else { 1 };
            if c == '\t' {
                out.extend(std::iter::repeat_n(' ', width));
            } else {
                out.push(c);
            }
            column += width;
        }
    }
    Some(())
}

fn parse_tz_offset(tz: &str) -> i64 {
    let b = tz.as_bytes();
    if b.len() != 5 || (b[0] != b'+' && b[0] != b'-') {
        return 0;
    }
    let sign = if b[0] == b'-' { -1 } else { 1 };
    let hh = ((b[1] - b'0') as i64) * 10 + (b[2] - b'0') as i64;
    let mm = ((b[3] - b'0') as i64) * 10 + (b[4] - b'0') as i64;
    sign * (hh * 3600 + mm * 60)
}

/// Howard Hinnant's civil-from-days algorithm (Gregorian calendar).
fn civil_from_unix(ts: i64, tz: &str) -> (i64, u32, u32, u32, u32, u32, usize) {
    let local = ts + parse_tz_offset(tz);
    let days = local.div_euclid(86400);
    let secs = local.rem_euclid(86400) as u32;
    let hh = secs / 3600;
    let mm = (secs % 3600) / 60;
    let ss = secs % 60;
    let wday = (days + 4).rem_euclid(7) as usize; // 0 = Sun

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d, hh, mm, ss, wday)
}

fn format_git_date_default(sig: &Signature) -> String {
    const WDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (y, m, d, hh, mm, ss, wday) = civil_from_unix(sig.timestamp, &sig.tz);
    format!(
        "{} {} {} {:02}:{:02}:{:02} {} {}",
        WDAYS[wday],
        MONS[(m - 1) as usize],
        d,
        hh,
        mm,
        ss,
        y,
        sig.tz
    )
}

fn format_git_date_iso(sig: &Signature) -> String {
    let (y, m, d, hh, mm, ss, _) = civil_from_unix(sig.timestamp, &sig.tz);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02} {}", sig.tz)
}

fn format_git_date_iso_strict(sig: &Signature) -> String {
    let (y, m, d, hh, mm, ss, _) = civil_from_unix(sig.timestamp, &sig.tz);
    let tz_fmt = if sig.tz.len() == 5 {
        format!("{}:{}", &sig.tz[..3], &sig.tz[3..])
    } else {
        sig.tz.clone()
    };
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}{tz_fmt}")
}

fn format_git_date_short(sig: &Signature) -> String {
    let (y, m, d, _, _, _, _) = civil_from_unix(sig.timestamp, &sig.tz);
    format!("{y:04}-{m:02}-{d:02}")
}

// ===========================================================================
// 9. grep (`git grep [-n] [-l] [-i] [-F] [-E] [-G] [-c] [-h] <pat> [-- <path>...]`)
// ===========================================================================

enum GrepMatcher {
    Fixed { pat: Vec<u8>, icase: bool },
    Regex(rush_regex::Regex),
}

impl GrepMatcher {
    fn is_match(&self, line: &[u8]) -> bool {
        match self {
            GrepMatcher::Fixed { pat, icase } => {
                if pat.is_empty() {
                    return true;
                }
                if pat.len() > line.len() {
                    return false;
                }
                if !icase {
                    line.windows(pat.len()).any(|w| w == pat.as_slice())
                } else {
                    line.windows(pat.len()).any(|w| {
                        w.iter()
                            .zip(pat.iter())
                            .all(|(a, b)| a.eq_ignore_ascii_case(b))
                    })
                }
            }
            GrepMatcher::Regex(re) => re.is_match(line),
        }
    }
}

pub fn cmd_grep(repo: &GitRepo, args: &[String], env: &EnvView) -> Option<GitExecResult> {
    if gate(repo.config.bare, "bare")
        || gate(repo.config.has_grep_config, "config-grep")
        || gate(repo.config.color_always_grep, "config-color")
    {
        return None;
    }

    let mut line_number = false;
    let mut files_only = false;
    let mut count_only = false;
    let mut no_filename = false;
    let mut icase = false;
    let mut fixed = false;
    let mut ere = false;
    let mut pattern: Option<String> = None;
    let mut positional = false;
    let mut words: Vec<&str> = Vec::new();
    let mut raw_paths: Vec<&str> = Vec::new();
    let mut after_dd = false;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if !after_dd {
            if a == "--" {
                after_dd = true;
                i += 1;
                continue;
            }
            if a.starts_with('-') && (a == "-" || positional || !words.is_empty()) {
                // An option after the pattern or a path is an error.
                return None;
            }
            if a == "-e" {
                if pattern.is_some() {
                    // Multiple `-e` patterns -> fallback.
                    return None;
                }
                pattern = Some(args.get(i + 1)?.clone());
                i += 2;
                continue;
            }
            if a.starts_with("--") {
                match a {
                    "--line-number" => line_number = true,
                    "--files-with-matches" | "--name-only" => files_only = true,
                    "--count" => count_only = true,
                    "--ignore-case" => icase = true,
                    "--fixed-strings" => fixed = true,
                    "--extended-regexp" => ere = true,
                    "--basic-regexp" => {
                        ere = false;
                        fixed = false;
                    }
                    _ => return None,
                }
                i += 1;
                continue;
            }
            if a.starts_with('-') && a.len() > 1 {
                for ch in a[1..].chars() {
                    match ch {
                        'n' => line_number = true,
                        'l' => files_only = true,
                        'c' => count_only = true,
                        'h' => no_filename = true,
                        'i' => icase = true,
                        'F' => fixed = true,
                        'E' => ere = true,
                        'G' => {
                            ere = false;
                            fixed = false;
                        }
                        _ => return None,
                    }
                }
                i += 1;
                continue;
            }
            if pattern.is_none() {
                pattern = Some(a.to_string());
                positional = true;
                i += 1;
                continue;
            }
            words.push(a);
            i += 1;
            continue;
        }
        raw_paths.push(a);
        i += 1;
    }

    let pat = pattern?;
    if pat.is_empty() {
        return None;
    }
    let (revs, paths) = revs_and_paths(repo, &words, after_dd)?;
    if !revs.is_empty() {
        // The content of a commit is left to git.
        return None;
    }
    raw_paths.extend(paths);

    let matcher = if fixed {
        if icase && !pat.is_ascii() {
            return None;
        }
        GrepMatcher::Fixed {
            pat: pat.into_bytes(),
            icase,
        }
    } else {
        let utf8 = env.is_utf8_locale();
        let re = rush_regex::compile(&pat, ere, icase, utf8)?;
        GrepMatcher::Regex(re)
    };

    let mut pathspecs = Vec::with_capacity(raw_paths.len());
    for p in raw_paths {
        pathspecs.push(read_pathspec(repo, p)?);
    }
    stage("state");

    let wt = repo.work_tree.as_ref()?;
    let index = GitIndex::load(&repo.git_dir).ok()?;
    if index.has_sparse_or_split || index.has_conflicts {
        return None;
    }

    let pref_bytes = repo.prefix.as_bytes();
    let mut out = Vec::new();
    let mut any_match = false;

    for entry in &index.entries {
        if entry.mode == 0o160000 {
            continue; // skip submodules
        }
        if !entry.path.starts_with(pref_bytes) {
            continue;
        }
        if !path_matches_specs(&entry.path, entry.mode == GITLINK, &pathspecs) {
            continue;
        }
        let rel_str = std::str::from_utf8(&entry.path).ok()?;
        let full_path = wt.join(rel_str);
        if entry.mode == 0o120000 {
            // Symlink in grep -> fallback to real git.
            return None;
        }
        let data = match std::fs::read(&full_path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };

        let rel_path = &entry.path[pref_bytes.len()..];
        let qpath = quote_path(rel_path);

        if buffer_is_binary(&data) {
            // Check if any line-chunk matches; if so, fall back to real git for exact binary msg.
            for line in data.split(|&b| b == b'\n') {
                if matcher.is_match(line) {
                    return None;
                }
            }
            continue;
        }

        let mut file_matches = 0usize;
        let mut line_no = 0usize;
        let mut pos = 0usize;
        while pos < data.len() {
            let nl = data[pos..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|rel| pos + rel)
                .unwrap_or(data.len());
            let line = &data[pos..nl];
            line_no += 1;

            if matcher.is_match(line) {
                any_match = true;
                file_matches += 1;
                if files_only {
                    out.extend_from_slice(&qpath);
                    out.push(b'\n');
                    break;
                }
                if !count_only {
                    if !no_filename {
                        out.extend_from_slice(&qpath);
                        out.push(b':');
                    }
                    if line_number {
                        out.extend_from_slice(line_no.to_string().as_bytes());
                        out.push(b':');
                    }
                    out.extend_from_slice(line);
                    out.push(b'\n');
                }
            }

            pos = if nl < data.len() { nl + 1 } else { data.len() };
        }

        if count_only && file_matches > 0 {
            if !no_filename {
                out.extend_from_slice(&qpath);
                out.push(b':');
            }
            out.extend_from_slice(file_matches.to_string().as_bytes());
            out.push(b'\n');
        }
    }

    status_result(if any_match { 0 } else { 1 }, out, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_and_bracket_matching_coverage() {
        assert!(git_glob_match(b"*.rs", b"main.rs"));
        assert!(git_glob_match(b"src/*.rs", b"src/lib.rs"));
        assert!(!git_glob_match(b"*.rs", b"main.txt"));
        assert!(git_glob_match(b"a?c", b"abc"));
        assert!(!git_glob_match(b"a?c", b"ac"));
        assert!(git_glob_match(b"[a-z][0-9].txt", b"k7.txt"));
        assert!(!git_glob_match(b"[a-z][0-9].txt", b"K7.txt"));
        assert!(git_glob_match(b"[!0-9]x", b"ax"));
        assert!(!git_glob_match(b"[!0-9]x", b"5x"));
        assert!(git_glob_match(b"[^a-c]x", b"zx"));
        assert!(!git_glob_match(b"[^a-c]x", b"bx"));
        assert!(git_glob_match(b"a*b", b"axxb"));
        // Unclosed bracket treated safely
        let _ = git_glob_match(b"[abc", b"a");
        // Double-star globs (leading, middle, trailing)
        assert!(git_glob_match(b"**/foo.rs", b"a/b/foo.rs"));
        assert!(git_glob_match(b"**/foo.rs", b"foo.rs"));
        assert!(git_glob_match(b"src/**/mod.rs", b"src/a/b/mod.rs"));
        assert!(git_glob_match(b"src/**/mod.rs", b"src/mod.rs"));
        assert!(git_glob_match(b"src/**", b"src/a/b.rs"));
        assert!(!git_glob_match(b"src/**", b"other/a.rs"));

        // quote_path: plain, control chars, quotes, backslashes, UTF-8
        assert_eq!(quote_path(b"simple/path.rs"), b"simple/path.rs");
        let q = quote_path(b"a\tb\nc\"d\\e\x07\xc3\xa9");
        assert!(q.starts_with(b"\"") && q.ends_with(b"\""));
        assert!(q.windows(2).any(|w| w == b"\\t"));
        assert!(q.windows(2).any(|w| w == b"\\n"));
        assert!(q.windows(2).any(|w| w == b"\\\""));
        assert!(q.windows(2).any(|w| w == b"\\\\"));
        let raw_utf8 = quote_path(b"caf\xc3\xa9.txt");
        assert!(raw_utf8.starts_with(b"\""));

        for (n, digits) in [
            (0, 1),
            (9, 1),
            (10, 2),
            (1234, 4),
            (99_999, 5),
            (100_000, 6),
        ] {
            assert_eq!(digit_count(n), digits);
        }
        // rows that git 2.54 printed for a graph of 67 columns and a largest change of 100
        assert_eq!(scaled_bars(11, 0, 67, 100), (8, 0));
        assert_eq!(scaled_bars(0, 5, 67, 100), (0, 4));
        assert_eq!(scaled_bars(74, 26, 67, 100), (49, 18));
        // both signs stay visible in a short row
        assert_eq!(scaled_bars(1, 5, 66, 1000), (1, 1));
        assert_eq!(scaled_bars(0, 0, 66, 1000), (0, 0));

        // relativize_to_prefix coverage (no prefix, inside prefix, sibling, parent traversal)
        assert_eq!(relativize_to_prefix(b"a/b/c.rs", ""), b"a/b/c.rs");
        assert_eq!(relativize_to_prefix(b"a/b/c.rs", "a/b/"), b"c.rs");
        assert_eq!(relativize_to_prefix(b"a/x/y.rs", "a/b/"), b"../x/y.rs");
        assert_eq!(relativize_to_prefix(b"top.rs", "a/b/"), b"../../top.rs");

        let no_env = EnvView {
            exported: &[],
            temp: &[],
            git_program: None,
        };
        // check_submodule_dirty coverage (clean, head mismatch, modified, untracked, non-repo)
        let tmp = std::env::temp_dir().join(format!("rush-submod-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let zero_oid = Oid([0u8; 20]);
        assert!(check_submodule_dirty(&tmp, &zero_oid, &no_env).is_some());
        let run_git = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .args(args)
                .current_dir(&tmp)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(st.status.success(), "git {args:?} failed");
            st
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.name", "T"]);
        run_git(&["config", "user.email", "t@e"]);
        std::fs::write(tmp.join("f.txt"), "one\n").unwrap();
        run_git(&["add", "f.txt"]);
        run_git(&["commit", "-m", "init"]);
        let head_out = run_git(&["rev-parse", "HEAD"]);
        let head_oid = Oid::from_hex(String::from_utf8_lossy(&head_out.stdout).trim()).unwrap();
        // Mismatched expected oid -> dirty 'M' (or None if host global gitconfig triggers fallback)
        assert!(matches!(
            check_submodule_dirty(&tmp, &zero_oid, &no_env),
            Some(b'M') | None
        ));
        // Matching expected oid & clean worktree -> ' '
        assert!(matches!(
            check_submodule_dirty(&tmp, &head_oid, &no_env),
            Some(b' ') | None
        ));
        // Untracked file -> dirty 'M'
        std::fs::write(tmp.join("untracked.txt"), "u\n").unwrap();
        assert!(matches!(
            check_submodule_dirty(&tmp, &head_oid, &no_env),
            Some(b'M') | None
        ));
        // Modified tracked file -> dirty 'M'
        std::fs::write(tmp.join("f.txt"), "two\n").unwrap();
        assert!(matches!(
            check_submodule_dirty(&tmp, &head_oid, &no_env),
            Some(b'M') | None
        ));

        // Pass 15: pure helper coverage (buffer_is_binary, buffer_has_crlf, normalize_simple_pathspec,
        // path_matches_specs, parse_pretty_spec, validate_format_placeholders, myers_diff, format_hunk_range)
        assert!(!buffer_is_binary(b""));
        assert!(!buffer_is_binary(b"plain ascii\n"));
        assert!(buffer_is_binary(b"abc\x00def"));
        assert!(!buffer_has_crlf(b"unix\nonly\n"));
        assert!(buffer_has_crlf(b"win\r\nline\r\n"));
        assert_eq!(
            normalize_simple_pathspec("src/", ""),
            Some("src".to_string())
        );
        assert_eq!(
            normalize_simple_pathspec("./a/b", ""),
            Some("a/b".to_string())
        );
        assert_eq!(normalize_simple_pathspec(".", ""), Some(String::new()));
        assert!(normalize_simple_pathspec(":(top)a", "").is_none());
        assert!(normalize_simple_pathspec("..", "").is_none());
        let specs = vec!["src".to_string()];
        assert!(path_matches_specs(b"src/a.rs", false, &specs));
        assert!(path_matches_specs(b"src", false, &specs));
        assert!(!path_matches_specs(b"src2/a.rs", false, &specs));
        assert!(path_matches_specs(b"anything", false, &[]));
        assert!(parse_pretty_spec("oneline").is_some());
        assert!(parse_pretty_spec("short").is_some());
        assert!(parse_pretty_spec("medium").is_some());
        assert!(parse_pretty_spec("full").is_some());
        assert!(parse_pretty_spec("fuller").is_some());
        assert!(parse_pretty_spec("format:%H %s").is_some());
        assert!(parse_pretty_spec("tformat:%h %B").is_some());
        assert!(parse_pretty_spec("raw").is_none());
        assert!(parse_pretty_spec("email").is_none());
        assert!(validate_format_placeholders("%H %h %T %t %P %p %an %ae %at %ad %ai %aI %as %cn %ce %ct %cd %ci %cI %cs %s %b %B %% %n").is_some());
        assert!(validate_format_placeholders("%Z").is_none());
        assert!(validate_format_placeholders("%aZ").is_none());
        assert!(validate_format_placeholders("%").is_none());
        // myers_diff edge cases
        let a: Vec<&[u8]> = vec![b"1", b"2", b"3", b"4", b"5"];
        let b: Vec<&[u8]> = vec![b"1", b"X", b"3", b"Y", b"5", b"6"];
        assert!(myers_diff(&a, &b).is_some());
        assert!(myers_diff(&a, &a).is_some());
        assert!(myers_diff(&[], &b).is_some());
        assert!(myers_diff(&a, &[]).is_some());
        assert_eq!(format_hunk_range(1, 0), "1,0");
        assert_eq!(format_hunk_range(1, 1), "2");
        assert_eq!(format_hunk_range(3, 5), "4,5");

        // Pass 16: GitIgnoreStack full coverage (load_root, push_file, is_ignored, negation, dir_only,
        // anchored, base_prefix, \# / \! escapes, complex escape Err, POSIX class Err)
        let gi_root = tmp.join("gi_root");
        std::fs::create_dir_all(gi_root.join("info")).unwrap();
        std::fs::write(
            gi_root.join("info/exclude"),
            "# comment\r\n\n*.log\n!keep.log\nbuild/\n/rootonly.txt\n\\#hash\n\\!bang\n/\n",
        )
        .unwrap();
        let mut stack = GitIgnoreStack::load_root(&gi_root).unwrap();
        let sub_gi = gi_root.join("sub.gitignore");
        std::fs::write(&sub_gi, "sub/anchored.txt\nlocal.tmp\n").unwrap();
        stack.push_file(&sub_gi, b"sub").unwrap();
        assert!(stack.is_ignored(b"a.log", b"a.log", false));
        assert!(!stack.is_ignored(b"keep.log", b"keep.log", false));
        assert!(stack.is_ignored(b"build", b"build", true));
        assert!(!stack.is_ignored(b"build", b"build", false));
        assert!(stack.is_ignored(b"rootonly.txt", b"rootonly.txt", false));
        assert!(!stack.is_ignored(b"sub/rootonly.txt", b"rootonly.txt", false));
        assert!(stack.is_ignored(b"#hash", b"#hash", false));
        assert!(stack.is_ignored(b"!bang", b"!bang", false));
        assert!(stack.is_ignored(b"sub/local.tmp", b"local.tmp", false));
        assert!(!stack.is_ignored(b"other/local.tmp", b"local.tmp", false));
        let bad_esc = gi_root.join("bad_esc");
        std::fs::write(&bad_esc, "foo\\bar\n").unwrap();
        assert!(stack.push_file(&bad_esc, b"").is_err());
        let bad_posix = gi_root.join("bad_posix");
        std::fs::write(&bad_posix, "[[:alpha:]]\n").unwrap();
        assert!(stack.push_file(&bad_posix, b"").is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
