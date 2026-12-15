//! Pure-Rust accelerated `git` read commands (Issue 014).
//!
//! Only proven non-TTY read forms execute in-process; every unproven subcommand,
//! flag, TTY stdout, risky config (`include`/`includeIf`, `core.fsmonitor`,
//! `diff.external`, `log.showSignature=true`, `core.quotePath=false`), risky
//! `.gitattributes`, or unknown `GIT_*` env var transparently falls back to real `git`.

pub mod config;
pub mod index;
pub mod objects;
pub mod read;
pub mod worktree_apfs;
pub mod write;

use std::path::{Path, PathBuf};

use crate::sys;
use config::{EnvView, GitConfig};
use objects::ObjectStore;

pub struct GitExecResult {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub struct GitRepo {
    /// Canonical path to the repository `.git` directory (or worktree gitdir).
    pub git_dir: PathBuf,
    /// Display path for `.git` (preserves logical `PWD` prefix when `PWD` matches `cwd`, matching real git lock messages).
    pub display_git_dir: PathBuf,
    /// Canonical path to the common `.git` directory (equals `git_dir` for normal repos).
    pub common_dir: PathBuf,
    /// Raw gitdir path from `.git` file if this is a worktree / submodule gitfile.
    pub gitfile_target: Option<PathBuf>,
    /// Canonical path to work tree root (`None` for bare repositories).
    pub work_tree: Option<PathBuf>,
    /// Canonical effective working directory (`cwd` after applying any `-C`).
    pub cwd: PathBuf,
    /// Path of `cwd` relative to `work_tree` (either `""` or ending with `'/'`, e.g. `"src/"`).
    pub prefix: String,
    pub config: GitConfig,
    pub store: ObjectStore,
}

impl GitRepo {
    /// Discover a Git repository starting from `cwd`, walking upward.
    /// Returns:
    /// - `Ok(Some(repo))` when discovered and config is safe for in-process handling.
    /// - `Ok(None)` when not inside any Git repository.
    /// - `Err(())` when we must fall back to real `git` (risky config, inside `.git`, etc.).
    pub fn discover(cwd: &Path, env: &EnvView) -> Result<Option<Self>, ()> {
        let canon_cwd = std::fs::canonicalize(cwd).map_err(|_| ())?;
        // Preserve logical PWD prefix if PWD points to the same canonical directory as cwd.
        let logical_cwd = env
            .get("PWD")
            .map(PathBuf::from)
            .filter(|p| {
                p.is_absolute()
                    && std::fs::canonicalize(p).ok().as_deref() == Some(canon_cwd.as_path())
            })
            .unwrap_or_else(|| canon_cwd.clone());
        let mut dir = canon_cwd.as_path();

        loop {
            let dot_git = dir.join(".git");
            if let Ok(meta) = std::fs::symlink_metadata(&dot_git) {
                if meta.is_dir() {
                    if dot_git.join("HEAD").is_file() && dot_git.join("objects").is_dir() {
                        let git_dir = std::fs::canonicalize(&dot_git).map_err(|_| ())?;
                        if canon_cwd.starts_with(&git_dir) {
                            // Inside `.git` itself -> fall back to real git.
                            return Err(());
                        }
                        let common_dir = resolve_common_dir(&git_dir).ok_or(())?;
                        let config = GitConfig::load(&common_dir, env).ok_or(())?;
                        let store = ObjectStore::new(git_dir.clone(), common_dir.clone())
                            .map_err(|_| ())?;
                        let work_tree = std::fs::canonicalize(dir).map_err(|_| ())?;
                        let prefix = compute_prefix(&work_tree, &canon_cwd);
                        let display_git_dir = logical_git_dir(&logical_cwd, &prefix, &git_dir);
                        return Ok(Some(GitRepo {
                            git_dir,
                            display_git_dir,
                            common_dir,
                            gitfile_target: None,
                            work_tree: Some(work_tree),
                            cwd: canon_cwd,
                            prefix,
                            config,
                            store,
                        }));
                    }
                } else if meta.is_file() {
                    let raw = std::fs::read_to_string(&dot_git).map_err(|_| ())?;
                    let target = raw
                        .trim_end_matches(['\r', '\n'])
                        .strip_prefix("gitdir:")
                        .ok_or(())?
                        .trim();
                    let raw_target = if Path::new(target).is_absolute() {
                        PathBuf::from(target)
                    } else {
                        dir.join(target)
                    };
                    let git_dir = std::fs::canonicalize(&raw_target).map_err(|_| ())?;
                    if !git_dir.join("HEAD").is_file() {
                        return Err(());
                    }
                    let common_dir = resolve_common_dir(&git_dir).ok_or(())?;
                    let config = GitConfig::load(&common_dir, env).ok_or(())?;
                    let store =
                        ObjectStore::new(git_dir.clone(), common_dir.clone()).map_err(|_| ())?;
                    let work_tree = std::fs::canonicalize(dir).map_err(|_| ())?;
                    let prefix = compute_prefix(&work_tree, &canon_cwd);
                    return Ok(Some(GitRepo {
                        git_dir: git_dir.clone(),
                        display_git_dir: git_dir,
                        common_dir,
                        gitfile_target: Some(raw_target),
                        work_tree: Some(work_tree),
                        cwd: canon_cwd,
                        prefix,
                        config,
                        store,
                    }));
                }
            }

            // Check bare repository
            if dir.join("HEAD").is_file()
                && dir.join("objects").is_dir()
                && dir.join("refs").is_dir()
            {
                let git_dir = std::fs::canonicalize(dir).map_err(|_| ())?;
                let common_dir = resolve_common_dir(&git_dir).ok_or(())?;
                let config = GitConfig::load(&common_dir, env).ok_or(())?;
                if config.bare {
                    let store =
                        ObjectStore::new(git_dir.clone(), common_dir.clone()).map_err(|_| ())?;
                    return Ok(Some(GitRepo {
                        git_dir: git_dir.clone(),
                        display_git_dir: git_dir,
                        common_dir,
                        gitfile_target: None,
                        work_tree: None,
                        cwd: canon_cwd,
                        prefix: String::new(),
                        config,
                        store,
                    }));
                }
                // Inside a non-bare `.git` directory -> fallback.
                return Err(());
            }

            match dir.parent() {
                Some(p) if p != dir => dir = p,
                _ => return Ok(None),
            }
        }
    }
}

fn resolve_common_dir(git_dir: &Path) -> Option<PathBuf> {
    let commondir_file = git_dir.join("commondir");
    if let Ok(raw) = std::fs::read_to_string(&commondir_file) {
        let rel = raw.trim();
        if !rel.is_empty() {
            let p = if Path::new(rel).is_absolute() {
                PathBuf::from(rel)
            } else {
                git_dir.join(rel)
            };
            return std::fs::canonicalize(p).ok();
        }
    }
    Some(git_dir.to_path_buf())
}

fn compute_prefix(work_tree: &Path, cwd: &Path) -> String {
    if let Ok(rel) = cwd.strip_prefix(work_tree) {
        let s = rel.to_string_lossy();
        if s.is_empty() {
            String::new()
        } else {
            format!("{s}/")
        }
    } else {
        String::new()
    }
}

fn logical_git_dir(logical_cwd: &Path, prefix: &str, canon_git_dir: &Path) -> PathBuf {
    let depth = prefix
        .trim_end_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .count();
    let mut base = logical_cwd;
    for _ in 0..depth {
        match base.parent() {
            Some(p) => base = p,
            None => return canon_git_dir.to_path_buf(),
        }
    }
    let cand = base.join(".git");
    if std::fs::canonicalize(&cand).ok().as_deref() == Some(canon_git_dir) {
        cand
    } else {
        canon_git_dir.to_path_buf()
    }
}

/// Attempt to run a proven read-only `git` command in-process.
/// Returns `None` to fall back transparently to real `git`.
pub fn try_run_git(
    argv: &[String],
    cwd: &str,
    exported: &[(String, String)],
    temp: &[(String, String)],
) -> Option<GitExecResult> {
    if argv.len() < 2 {
        return None;
    }

    let env = EnvView { exported, temp };
    if env.get("RUSH_EXTERNAL").as_deref() == Some("1") {
        return None;
    }
    if env.has_unknown_git_env() {
        return None;
    }

    // Parse supported global git options before the subcommand (`-C <dir>`, `--no-pager`).
    let mut effective_cwd = PathBuf::from(cwd);
    let mut idx = 1usize;
    while idx < argv.len() {
        let a = argv[idx].as_str();
        if a == "--no-pager" {
            idx += 1;
        } else if a == "-C" {
            let dir = argv.get(idx + 1)?;
            if dir.is_empty() {
                idx += 2;
                continue;
            }
            let p = Path::new(dir);
            effective_cwd = if p.is_absolute() {
                p.to_path_buf()
            } else {
                effective_cwd.join(p)
            };
            idx += 2;
        } else if let Some(dir) = a.strip_prefix("-C") {
            if !dir.is_empty() {
                let p = Path::new(dir);
                effective_cwd = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    effective_cwd.join(p)
                };
            }
            idx += 1;
        } else if a.starts_with('-') {
            // Unrecognized global flag (`-c`, `--git-dir`, `--version`, `--help`, etc.) -> fallback.
            return None;
        } else {
            break;
        }
    }

    let subcmd = argv.get(idx)?.as_str();
    let sub_args = &argv[idx + 1..];

    let is_worktree_add =
        subcmd == "worktree" && sub_args.first().map(|s| s.as_str()) == Some("add");
    if !is_worktree_add && sys::isatty(1) {
        return None;
    }

    // Quick subcommand gate before doing any filesystem I/O.
    if !matches!(
        subcmd,
        "rev-parse"
            | "ls-files"
            | "ls-tree"
            | "branch"
            | "status"
            | "show"
            | "diff"
            | "log"
            | "grep"
            | "add"
            | "commit"
            | "switch"
            | "checkout"
            | "worktree"
            | "fetch"
            | "push"
    ) {
        return None;
    }

    // Issue 010 safety: panics inside in-process git never abort the shell.
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispatch(subcmd, sub_args, &effective_cwd, &env)
    }));
    res.unwrap_or_default()
}

fn dispatch(subcmd: &str, args: &[String], cwd: &Path, env: &EnvView) -> Option<GitExecResult> {
    let repo = match GitRepo::discover(cwd, env) {
        Ok(Some(r)) => r,
        Ok(None) => {
            // Outside any git repository -> fall back to real git for exact stderr/exit code.
            return None;
        }
        Err(()) => return None,
    };

    match subcmd {
        "rev-parse" => read::cmd_rev_parse(&repo, args),
        "ls-files" => read::cmd_ls_files(&repo, args),
        "ls-tree" => read::cmd_ls_tree(&repo, args),
        "branch" => read::cmd_branch(&repo, args),
        "status" => read::cmd_status(&repo, args),
        "show" => read::cmd_show(&repo, args),
        "diff" => read::cmd_diff(&repo, args),
        "log" => read::cmd_log(&repo, args),
        "grep" => read::cmd_grep(&repo, args, env),
        "add" => write::cmd_add(&repo, args),
        "commit" => write::cmd_commit(&repo, args, env),
        "switch" => write::cmd_switch(&repo, args, env),
        "checkout" => write::cmd_checkout(&repo, args, env),
        "worktree" => write::cmd_worktree(&repo, args, env),
        "fetch" => write::cmd_fetch(&repo, args, env),
        "push" => write::cmd_push(&repo, args, env),
        _ => None,
    }
}
