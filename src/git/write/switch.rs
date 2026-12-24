//! `git switch <branch>`. The design is in docs/issues/015-git-writes-and-network.md.

use super::*;

/// Called before each step that changes something. A test can fail it, or act there.
#[cfg(not(test))]
fn step(_name: &str, _path: &str) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
use hook::step;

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

pub(super) fn switch_existing_branch(
    repo: &GitRepo,
    target_branch: &str,
    quiet: bool,
    env: &EnvView,
) -> Option<GitExecResult> {
    if has_write_config_hazards(repo)
        || gate(repo.config.has_hooks_path, "config-hooks-path")
        || has_in_progress_state(&repo.git_dir)
        || gate(
            has_executable_hook(&repo.common_dir, &["post-checkout"]),
            "hook",
        )
    {
        return None;
    }
    if !is_valid_branch_name(target_branch) {
        return None;
    }

    let target_ref = format!("refs/heads/{target_branch}");
    let target_oid = repo.store.resolve_ref(&target_ref).ok()??;

    let head_ref = repo.store.read_head().ok()?;
    let cur_ref = match &head_ref {
        HeadRef::Symbolic(r) => r.clone(),
        HeadRef::Detached(_) => return None,
    };
    let cur_branch = cur_ref.strip_prefix("refs/heads/").unwrap_or(&cur_ref);

    if cur_ref == target_ref {
        let stderr = if quiet {
            Vec::new()
        } else {
            format!("Already on '{target_branch}'\n").into_bytes()
        };
        return ok_res(Vec::new(), stderr);
    }

    let wt = repo.work_tree.as_ref()?;
    let cur_oid = repo.store.resolve_ref(&cur_ref).ok()??;
    let cur_tree_oid = repo.store.resolve_tree(&cur_oid).ok()?;
    let target_tree_oid = repo.store.resolve_tree(&target_oid).ok()?;

    let index = GitIndex::load(&repo.git_dir).ok()?;
    if index.has_conflicts
        || index.has_sparse_or_split
        || index.has_intent_to_add
        || index.has_assume_valid
        || index.version == 4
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

    // If tree differs, verify working tree + index are clean before touching any file!
    if cur_tree_oid != target_tree_oid {
        let cur_tree = repo.store.flatten_tree(&cur_tree_oid).ok()?;
        let target_tree = repo.store.flatten_tree(&target_tree_oid).ok()?;

        // Reject submodules/symlinks in either tree -> fallback.
        for &(m, _) in cur_tree.values().chain(target_tree.values()) {
            if m == 0o120000 || m == 0o160000 {
                return None;
            }
        }

        // Require index == cur_tree and all tracked files clean in worktree (safe conservative check).
        if index.entries.len() != cur_tree.len() {
            return None;
        }
        for e in &index.entries {
            match cur_tree.get(&e.path) {
                Some(&(m, o)) if m == e.mode && o == e.oid => {}
                _ => return None,
            }
            if worktree_status_for_entry(wt, &index, e)? != b' ' {
                return None;
            }
        }

        // Every path that this switch writes or removes must stay inside the work tree:
        // no leading component may be a symbolic link, and nothing on disk (not even a
        // dangling link) may sit where a new file goes. Otherwise real git decides.
        for (path, &entry) in target_tree.iter() {
            let rel = std::str::from_utf8(path).ok()?;
            match cur_tree.get(path) {
                Some(&cur) if cur == entry => {}
                Some(_) => {
                    if !leading_dirs_are_real(wt, rel) || !is_regular_or_absent(&wt.join(rel)) {
                        return None;
                    }
                }
                None => {
                    if !leading_dirs_are_real(wt, rel)
                        || std::fs::symlink_metadata(wt.join(rel)).is_ok()
                    {
                        return None;
                    }
                }
            }
        }
        for path in cur_tree.keys() {
            if !target_tree.contains_key(path) {
                let rel = std::str::from_utf8(path).ok()?;
                if !leading_dirs_are_real(wt, rel) || !is_regular_or_absent(&wt.join(rel)) {
                    return None;
                }
            }
        }

        // Acquire `.git/index.lock` BEFORE modifying working tree files!
        let lock = match IndexLock::acquire(&repo.git_dir) {
            Ok(l) => l,
            Err(LockErr::AlreadyExists) => return index_lock_conflict_result(repo),
            Err(LockErr::Other) => return None,
        };

        // Delete removed files first (handles file<->dir transitions cleanly).
        for path in cur_tree.keys() {
            if !target_tree.contains_key(path) {
                let rel = std::str::from_utf8(path).ok()?;
                let full = wt.join(rel);
                step("remove", rel).ok()?;
                let _ = std::fs::remove_file(&full);
                if let Some(parent) = full.parent() {
                    prune_empty_parents(parent, wt);
                }
            }
        }

        // Write added or modified files and build new index entries.
        let mut new_entries = Vec::with_capacity(target_tree.len());
        let old_idx_map: BTreeMap<&[u8], &IndexEntry> = index
            .entries
            .iter()
            .map(|e| (e.path.as_slice(), e))
            .collect();

        for (path, &(mode, oid)) in &target_tree {
            if cur_tree.get(path) == Some(&(mode, oid)) {
                if let Some(&old_e) = old_idx_map.get(path.as_slice()) {
                    new_entries.push(old_e.clone());
                    continue;
                }
            }
            let rel = std::str::from_utf8(path).ok()?;
            let full = wt.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).ok()?;
            }
            let obj = repo.store.read_object(&oid).ok()?;
            step("place", rel).ok()?;
            let mut file = File::create(&full).ok()?;
            file.write_all(&obj.data).ok()?;
            let perm = if mode == 0o100755 { 0o755 } else { 0o644 };
            let _ = file.set_permissions(std::fs::Permissions::from_mode(perm));
            // The file that was written, even if another now has its name.
            let meta = file.metadata().ok()?;
            let mut entry = build_index_entry(path.clone(), &meta, oid).ok()?;
            // A change of the size since the write then shows.
            entry.file_size = obj.data.len() as u32;
            new_entries.push(entry);
        }

        let new_index = GitIndex {
            version: 2,
            entries: new_entries,
            ..Default::default()
        };
        let bytes = new_index.serialize_v2();
        step("index", "").ok()?;
        lock.commit(&bytes).ok()?;
    }

    // Update HEAD atomically.
    step("head", "").ok()?;
    write_ref_atomic(
        &repo.git_dir.join("HEAD"),
        format!("ref: {target_ref}\n").as_bytes(),
    )
    .ok()?;

    if let Some((cname, cemail, cts, ctz)) = resolve_identity(repo, env, false) {
        append_reflog(
            repo,
            &repo.git_dir.join("logs/HEAD"),
            cur_oid,
            target_oid,
            &cname,
            &cemail,
            cts,
            &ctz,
            &format!("checkout: moving from {cur_branch} to {target_branch}"),
        );
    }

    let stderr = if quiet {
        Vec::new()
    } else {
        format!("Switched to branch '{target_branch}'\n").into_bytes()
    };
    ok_res(Vec::new(), stderr)
}
