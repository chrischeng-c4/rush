//! Pure-Rust accelerated `git` read commands (Issue 014).
//!
//! Only proven non-TTY read forms execute in-process; every unproven subcommand,
//! flag, TTY stdout, risky config (`include`/`includeIf`, `core.fsmonitor`,
//! `diff.external`, `log.showSignature=true`, `core.quotePath=false`), risky
//! `.gitattributes`, or unknown `GIT_*` env var transparently falls back to real `git`.

pub mod config;
pub mod fallback;
pub mod include;
pub mod index;
mod lock;
pub use lock::remove_held_locks;
pub mod objects;
pub mod read;
pub mod refresh;
pub mod values;
pub mod worktree_apfs;
pub mod write;

use std::path::{Path, PathBuf};

use crate::sys;
use config::{EnvView, GitConfig, WORK_TREE};
use fallback::{gate, stage};
use include::Place;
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
        stage("repository");
        let canon_cwd = std::fs::canonicalize(cwd).map_err(|_| ())?;
        // Preserve logical PWD prefix if PWD points to the same canonical directory as cwd.
        let logical_cwd = env
            .get("PWD")
            .map(PathBuf::from)
            .filter(|p| {
                p.is_absolute()
                    && (p.as_os_str() == canon_cwd.as_os_str()
                        || std::fs::canonicalize(p).ok().as_deref() == Some(canon_cwd.as_path()))
            })
            .unwrap_or_else(|| canon_cwd.clone());
        let mut dir = canon_cwd.as_path();

        loop {
            let dot_git = dir.join(".git");
            if let Ok(meta) = std::fs::symlink_metadata(&dot_git) {
                if meta.is_dir() {
                    // A link to a branch with no commit is a `HEAD` to git, but `is_file`
                    // follows it. The repository above is then not the one that git uses.
                    if is_dangling_head(&dot_git) {
                        return Err(());
                    }
                    if dot_git.join("HEAD").is_file() && dot_git.join("objects").is_dir() {
                        let git_dir = std::fs::canonicalize(&dot_git).map_err(|_| ())?;
                        if canon_cwd.starts_with(&git_dir) {
                            // Inside `.git` itself -> fall back to real git.
                            return Err(());
                        }
                        let common_dir = resolve_common_dir(&git_dir).ok_or(())?;
                        let place = Place {
                            git_dir: &dot_git,
                            common_dir: &common_dir,
                            logical: Some((dir, ".git")),
                        };
                        let config = load_config(&place, env)?;
                        let work_tree = std::fs::canonicalize(dir).map_err(|_| ())?;
                        let work_tree = checked(work_tree, &git_dir, &common_dir, &config)?;
                        let store = ObjectStore::new(git_dir.clone(), common_dir.clone())
                            .map_err(|_| ())?;
                        let prefix = compute_prefix(work_tree.as_deref(), &canon_cwd);
                        let display_git_dir = logical_git_dir(&logical_cwd, &prefix, &git_dir);
                        return Ok(Some(GitRepo {
                            git_dir,
                            display_git_dir,
                            common_dir,
                            gitfile_target: None,
                            work_tree,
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
                    let place = Place {
                        git_dir: &raw_target,
                        common_dir: &common_dir,
                        logical: None,
                    };
                    let config = load_config(&place, env)?;
                    let work_tree = std::fs::canonicalize(dir).map_err(|_| ())?;
                    let work_tree = checked(work_tree, &git_dir, &common_dir, &config)?;
                    let store =
                        ObjectStore::new(git_dir.clone(), common_dir.clone()).map_err(|_| ())?;
                    let prefix = compute_prefix(work_tree.as_deref(), &canon_cwd);
                    return Ok(Some(GitRepo {
                        git_dir: git_dir.clone(),
                        display_git_dir: git_dir,
                        common_dir,
                        gitfile_target: work_tree.is_some().then_some(raw_target),
                        work_tree,
                        cwd: canon_cwd,
                        prefix,
                        config,
                        store,
                    }));
                } else {
                    // A link: not followed here, and the repository around it is another one.
                    return Err(());
                }
            }

            // Check bare repository
            let head = dir.join("HEAD");
            if is_dangling_head(dir) && dir.join("objects").is_dir() && dir.join("refs").is_dir() {
                return Err(());
            }
            if head.is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir() {
                let git_dir = std::fs::canonicalize(dir).map_err(|_| ())?;
                let common_dir = resolve_common_dir(&git_dir).ok_or(())?;
                let place = Place {
                    git_dir: dir,
                    common_dir: &common_dir,
                    logical: (dir == canon_cwd).then_some((dir, ".")),
                };
                let config = load_config(&place, env)?;
                if config.bare {
                    // Git warns that the two settings do not go together.
                    if gate(config.get(WORK_TREE).is_some(), "config-core-worktree") {
                        return Err(());
                    }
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

/// Whether `HEAD` in `git_dir` is a symlink that leads to no file.
fn is_dangling_head(git_dir: &Path) -> bool {
    let head = git_dir.join("HEAD");
    !head.is_file() && head.is_symlink()
}

fn load_config(place: &Place, env: &EnvView) -> Result<GitConfig, ()> {
    stage("config-file");
    let config = GitConfig::load_at(place.common_dir, env, Some(place)).ok_or(())?;
    stage("repository");
    Ok(config)
}

/// The work tree (issue 285): `dir`, which has the `.git`, or `None` for a bare repository.
/// An error if git has another one. A linked worktree does not look at the settings.
fn checked(
    dir: PathBuf,
    git_dir: &Path,
    common_dir: &Path,
    config: &GitConfig,
) -> Result<Option<PathBuf>, ()> {
    if git_dir != common_dir {
        return Ok(Some(dir));
    }
    let work_tree = config.get(WORK_TREE);
    let bare = config.get("core.bare").map(config::parse_bool);
    if !matches!(bare, None | Some(Some(false))) {
        // A value that rush does not know can be a number. Git warns if both are set, and
        // leaves the name `.git` out of what it prints.
        let unknown = bare == Some(None) || git_dir.ends_with(".git");
        if gate(work_tree.is_some(), "config-core-worktree") || gate(unknown, "bare") {
            return Err(());
        }
        return Ok(None);
    }
    let same = work_tree.is_none_or(|value| {
        is_same_by_name(&dir, git_dir, value)
            || std::fs::canonicalize(git_dir.join(value)).ok().as_ref() == Some(&dir)
    });
    if gate(!same, "config-core-worktree") {
        return Err(());
    }
    Ok(Some(dir))
}

/// Whether `value`, seen from `git_dir`, is `dir`, without a look at the disk: this is how git
/// writes it for each submodule. Both folders have no link in their path.
fn is_same_by_name(dir: &Path, git_dir: &Path, value: &str) -> bool {
    let (mut from, mut rest) = (git_dir, Path::new(value));
    while let Ok(next) = rest.strip_prefix("..") {
        let Some(parent) = from.parent() else {
            return false;
        };
        (from, rest) = (parent, next);
    }
    from.join(rest) == dir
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

fn compute_prefix(work_tree: Option<&Path>, cwd: &Path) -> String {
    if let Some(Ok(rel)) = work_tree.map(|top| cwd.strip_prefix(top)) {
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
    if cand.as_os_str() == canon_git_dir.as_os_str()
        || std::fs::canonicalize(&cand).ok().as_deref() == Some(canon_git_dir)
    {
        cand
    } else {
        canon_git_dir.to_path_buf()
    }
}

/// Native writes that are off until they are fixed (issue 194): real git runs them. `first`
/// is the first argument after the subcommand. What each one needs before it comes back is
/// in `docs/issues/015-git-writes-and-network.md`:
/// `switch`, `checkout`: #48 and the list of staged files; `commit`: #49, #50, #51; `fetch`: #52; `worktree remove`:
/// the native form tested again after #189.
pub fn left_to_git(subcmd: &str, first: Option<&str>) -> bool {
    match subcmd {
        "switch" | "checkout" | "commit" | "fetch" => true,
        "worktree" => first == Some("remove"),
        _ => false,
    }
}

/// Why the one command of `$( )` does not run natively: there, native git only reads
/// (issue 222). `None`: it reads, or it has no subcommand. Not asked in strict mode.
pub fn substitution_gate(argv: &[String]) -> Option<&'static str> {
    match fallback::command(argv.get(1..)?) {
        "rev-parse" | "ls-files" | "ls-tree" | "branch" | "status" | "show" | "diff" | "log"
        | "grep" | "none" => None,
        "add" | "push" | "worktree" => Some("substitution"),
        "commit" | "switch" | "checkout" | "fetch" => Some("paused"),
        _ => Some("command"),
    }
}

/// Attempt to run a proven `git` command in-process.
/// Returns `None` to fall back transparently to real `git`, for `fallback::reason()`.
#[cfg(test)]
pub fn try_run_git(
    argv: &[String],
    cwd: &str,
    exported: &[(String, String)],
    temp: &[(String, String)],
) -> Option<GitExecResult> {
    try_run_git_with_program(argv, cwd, exported, temp, None)
}

/// As [`try_run_git`], using the resolved `git_program` path to determine which system
/// gitconfig layers apply for this invocation (issue 328).
pub fn try_run_git_with_program(
    argv: &[String],
    cwd: &str,
    exported: &[(String, String)],
    temp: &[(String, String)],
    git_program: Option<&Path>,
) -> Option<GitExecResult> {
    stage("command");
    if argv.len() < 2 {
        return None;
    }

    let env = EnvView {
        exported,
        temp,
        git_program,
    };
    if gate(
        env.get("RUSH_EXTERNAL").as_deref() == Some("1"),
        "external-env",
    ) {
        return None;
    }
    if gate(
        env.has_unknown_git_env() || env.has_unset_config_env(),
        "git-env",
    ) {
        return None;
    }

    stage("global-option");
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

    if gate(
        left_to_git(subcmd, sub_args.first().map(String::as_str)),
        "paused",
    ) {
        return None;
    }

    stage("command");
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

    let is_worktree_add =
        subcmd == "worktree" && sub_args.first().map(|s| s.as_str()) == Some("add");
    if gate(!is_worktree_add && sys::isatty(1), "terminal") {
        return None;
    }

    // Issue 010 safety: panics inside in-process git never abort the shell.
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispatch(subcmd, sub_args, &effective_cwd, &env)
    }));
    res.unwrap_or_else(|_| {
        stage("panic");
        None
    })
}

fn dispatch(subcmd: &str, args: &[String], cwd: &Path, env: &EnvView) -> Option<GitExecResult> {
    let repo = match GitRepo::discover(cwd, env) {
        Ok(Some(r)) => r,
        Ok(None) => {
            // Outside any git repository -> fall back to real git for exact stderr/exit code.
            stage("no-repository");
            return None;
        }
        Err(()) => return None,
    };

    stage("arguments");
    match subcmd {
        "rev-parse" => read::cmd_rev_parse(&repo, args),
        "ls-files" => read::cmd_ls_files(&repo, args),
        "ls-tree" => read::cmd_ls_tree(&repo, args),
        "branch" => read::cmd_branch(&repo, args),
        "status" => read::cmd_status(&repo, args, env),
        "show" => read::cmd_show(&repo, args),
        "diff" => read::cmd_diff(&repo, args, env),
        "log" => read::cmd_log(&repo, args),
        "grep" => read::cmd_grep(&repo, args, env),
        "add" => write::cmd_add(&repo, args, env),
        "commit" => write::cmd_commit(&repo, args, env),
        "switch" => write::cmd_switch(&repo, args, env),
        "checkout" => write::cmd_checkout(&repo, args, env),
        "worktree" => write::cmd_worktree(&repo, args, env),
        "fetch" => write::cmd_fetch(&repo, args, env),
        "push" => write::cmd_push(&repo, args, env),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run_real_git(cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/git")
            .current_dir(cwd)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .expect("spawn /usr/bin/git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn git_dir_display_preserves_only_confirmed_logical_spelling() {
        use std::ffi::OsString;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        use std::os::unix::fs::symlink;

        struct Temp(PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let mut template = std::env::temp_dir()
            .join("rush-logical-XXXXXX")
            .as_os_str()
            .as_bytes()
            .to_vec();
        template.push(0);
        assert!(!unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) }.is_null());
        template.pop();
        let tmp = Temp(PathBuf::from(OsString::from_vec(template)));
        let root = std::fs::canonicalize(&tmp.0).unwrap();
        let repo = root.join("repo");
        let canonical = repo.join(".git");
        std::fs::create_dir_all(canonical.join("objects")).unwrap();
        std::fs::write(canonical.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let alias = root.join("alias");
        let other = root.join("other");
        symlink(&repo, &alias).unwrap();
        std::fs::create_dir_all(other.join(".git")).unwrap();
        let display = |pwd: &Path| {
            let temp = [
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
                ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
                ("PWD".into(), pwd.to_str().unwrap().into()),
            ];
            let env = EnvView {
                exported: &[],
                temp: &temp,
                git_program: None,
            };
            GitRepo::discover(&repo, &env)
                .unwrap()
                .unwrap()
                .display_git_dir
        };
        assert_eq!(display(&repo).as_os_str(), canonical.as_os_str());
        assert_eq!(display(&alias).as_os_str(), alias.join(".git").as_os_str());

        let dotted = repo.join(".");
        let dotted_git = dotted.join(".git");
        assert_eq!(dotted_git, canonical);
        assert_ne!(dotted_git.as_os_str(), canonical.as_os_str());
        assert_eq!(display(&dotted).as_os_str(), dotted_git.as_os_str());

        std::fs::remove_file(&alias).unwrap();
        symlink(&other, &alias).unwrap();
        assert_eq!(display(&alias).as_os_str(), canonical.as_os_str());
        assert_eq!(
            display(&root.join("missing")).as_os_str(),
            canonical.as_os_str()
        );

        // Even when the known directory stops existing, a differently spelled
        // candidate must go through the original canonicalization check.
        let missing = root.join("missing");
        let missing_git = missing.join(".git");
        let missing_dot = missing.join(".");
        assert_eq!(missing_dot.join(".git"), missing_git);
        assert_ne!(
            missing_dot.join(".git").as_os_str(),
            missing_git.as_os_str()
        );
        assert_eq!(
            logical_git_dir(&missing_dot, "", &missing_git).as_os_str(),
            missing_git.as_os_str()
        );
    }

    #[test]
    fn git_end_to_end_read_write_objects_and_packfiles() {
        std::env::remove_var("GIT_SSL_CAINFO");
        let tmp = std::env::temp_dir().join(format!("rush-git-cov-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let remote = tmp.join("remote.git");
        let repo_dir = tmp.join("repo");
        let wt2_dir = tmp.join("wt2");
        let non_repo = tmp.join("nonrepo");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::create_dir_all(&non_repo).unwrap();

        run_real_git(&remote, &["init", "--bare", "-b", "main"]);
        run_real_git(&repo_dir, &["init", "-b", "main"]);
        run_real_git(&repo_dir, &["config", "user.name", "Tester"]);
        run_real_git(&repo_dir, &["config", "user.email", "tester@example.com"]);
        run_real_git(
            &repo_dir,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );

        // Create files & several similar commits so `git gc` creates OFS_DELTA pack entries
        std::fs::create_dir_all(repo_dir.join("src")).unwrap();
        std::fs::write(repo_dir.join(".gitignore"), "*.log\nignored_dir/\n").unwrap();
        let mut big = String::new();
        for i in 0..40 {
            big.push_str(&format!("line {i}: hello world alpha beta gamma\n"));
        }
        std::fs::write(repo_dir.join("src/a.txt"), &big).unwrap();
        std::fs::write(repo_dir.join("src/b.bin"), [0u8, 1, 2, 0, 255]).unwrap();
        run_real_git(&repo_dir, &["add", "."]);
        run_real_git(&repo_dir, &["commit", "-m", "initial commit"]);
        run_real_git(&repo_dir, &["push", "-u", "origin", "main"]);

        // Second commit modifying big file (delta candidate) + annotated tag
        big.push_str("line 40: extra delta line\n");
        std::fs::write(repo_dir.join("src/a.txt"), &big).unwrap();
        std::fs::write(repo_dir.join("src/c.txt"), "needle Needle NEEDLE\nother\n").unwrap();
        run_real_git(&repo_dir, &["add", "."]);
        run_real_git(&repo_dir, &["commit", "-m", "second commit\n\nbody line"]);
        run_real_git(&repo_dir, &["tag", "-a", "v1.0", "-m", "release v1.0"]);

        // Create a side branch and merge it for 2-parent merge commit (^2 coverage)
        run_real_git(&repo_dir, &["checkout", "-b", "side"]);
        std::fs::write(repo_dir.join("src/side.txt"), "from side branch\n").unwrap();
        run_real_git(&repo_dir, &["add", "src/side.txt"]);
        run_real_git(&repo_dir, &["commit", "-m", "side commit"]);
        run_real_git(&repo_dir, &["checkout", "main"]);
        std::fs::write(repo_dir.join("src/main2.txt"), "from main\n").unwrap();
        run_real_git(&repo_dir, &["add", "src/main2.txt"]);
        run_real_git(&repo_dir, &["commit", "-m", "main diverge"]);
        run_real_git(&repo_dir, &["merge", "--no-ff", "side", "-m", "merge side"]);

        // Repack everything into packfiles with deltas
        run_real_git(&repo_dir, &["gc", "--aggressive", "--prune=now"]);

        let exported: Vec<(String, String)> = Vec::new();
        let cwd_str = repo_dir.to_str().unwrap();
        let temp_env = vec![
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            // no global excludes file of the machine that runs the test
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.join("no-xdg").to_string_lossy().into_owned(),
            ),
        ];

        // 1. Discover edge cases: non-repo, inside .git, subdirectory prefix
        let env_view = EnvView {
            exported: &[],
            temp: &temp_env,
            git_program: None,
        };
        assert!(GitRepo::discover(&non_repo, &env_view).unwrap().is_none());
        assert!(GitRepo::discover(&repo_dir.join(".git"), &env_view).is_err());
        let sub_repo = GitRepo::discover(&repo_dir.join("src"), &env_view)
            .unwrap()
            .unwrap();
        assert_eq!(sub_repo.prefix, "src/");

        // 2. ObjectStore rev resolution, prefix resolution, packed delta reads, tag parsing
        let head_oid = sub_repo.store.resolve_rev("HEAD").unwrap().unwrap();
        assert!(sub_repo.store.resolve_rev("HEAD~1").unwrap().is_some());
        assert!(sub_repo.store.resolve_rev("HEAD^1").unwrap().is_some());
        assert!(sub_repo.store.resolve_rev("HEAD^2").unwrap().is_some());
        assert!(sub_repo.store.resolve_rev("HEAD^{tree}").unwrap().is_some());
        assert!(sub_repo
            .store
            .resolve_rev("HEAD^{commit}")
            .unwrap()
            .is_some());
        let tag_oid = sub_repo.store.resolve_rev("v1.0").unwrap().unwrap();
        let tag_obj = sub_repo.store.read_object(&tag_oid).unwrap();
        assert!(objects::parse_tag(&tag_obj.data).is_ok());
        assert!(sub_repo
            .store
            .resolve_rev("v1.0^{commit}")
            .unwrap()
            .is_some());
        let short = sub_repo.store.short_oid(&head_oid, Some(7));
        assert!(short.len() >= 7);
        assert_eq!(sub_repo.store.resolve_rev(&short).unwrap(), Some(head_oid));
        assert!(sub_repo
            .store
            .resolve_rev("nonexistent_ref_xyz")
            .unwrap()
            .is_none());

        // Helper calling dispatch directly in-process (works even under a PTY or host GIT_* env)
        let run = |args: &[&str]| -> Option<GitExecResult> {
            dispatch(args[0], &sv(&args[1..]), &repo_dir, &env_view)
        };

        // 3. Global dispatch edge cases
        assert!(try_run_git(&[], cwd_str, &exported, &temp_env).is_none());
        assert!(try_run_git(
            &sv(&["git", "status"]),
            cwd_str,
            &exported,
            &[("RUSH_EXTERNAL".into(), "1".into())]
        )
        .is_none());
        let _ = try_run_git(
            &sv(&[
                "git",
                "--no-pager",
                "-C",
                repo_dir.join("src").to_str().unwrap(),
                "rev-parse",
                "--show-toplevel",
            ]),
            cwd_str,
            &exported,
            &temp_env,
        );
        let _ = try_run_git(
            &sv(&[
                "git",
                &format!("-C{}", repo_dir.display()),
                "rev-parse",
                "--is-inside-work-tree",
            ]),
            cwd_str,
            &exported,
            &temp_env,
        );
        assert!(try_run_git(
            &sv(&["git", "--unknown-global", "status"]),
            cwd_str,
            &exported,
            &temp_env
        )
        .is_none());
        assert!(run(&["rev-parse", "--is-inside-work-tree"]).is_some());

        // 4. Read commands: rev-parse, ls-files, ls-tree, branch, status, show, log, grep
        for cmd in [
            &["rev-parse", "--show-toplevel"][..],
            &["rev-parse", "--git-dir"],
            &["rev-parse", "--git-common-dir"],
            &["rev-parse", "--abbrev-ref", "HEAD"],
            &["rev-parse", "--short", "HEAD"],
            &["rev-parse", "HEAD"],
            &["ls-files"],
            &["ls-tree", "-r", "HEAD"],
            &["ls-tree", "--name-only", "HEAD"],
            &["branch"],
            &["branch", "-a"],
            &["branch", "-v"],
            &["branch", "--show-current"],
            &["status", "-sb"],
            &["status", "--porcelain"],
            &["show", "HEAD"],
            &["show", "--stat", "HEAD"],
            &["show", "--name-only", "HEAD"],
            &["show", "v1.0"],
            &["show", "HEAD:src/c.txt"],
            &["log", "--oneline", "-n", "5"],
            &["log", "--stat", "-n", "3"],
            &["log", "--name-only", "-n", "2"],
            &["log", "--name-status", "-n", "2"],
            &[
                "log",
                "-n",
                "2",
                "--format=%H %h %T %t %P %p %an %ae %ad %at %cn %ce %cd %ct %s %b %B %d %D %n %%",
            ],
            &["grep", "-n", "needle"],
            &["grep", "-i", "-c", "needle"],
            &["grep", "-l", "-w", "Needle"],
            &["grep", "-F", "delta", "--", "src/*.txt"],
            &["grep", "-E", "line [0-9]+", "--", "src/a.txt"],
            &["grep", "--line-number", "--ignore-case", "-e", "needle"],
            &["grep", "--cached", "needle", "--", "src/[a-c].txt"],
            &[
                "log",
                "-n",
                "2",
                "--format=%aI %cI %as %cs %aD %cD %ar %cr %x20",
            ],
            &["show", "--numstat", "HEAD"],
            &["show", "--shortstat", "HEAD"],
            &["show", "--name-status", "HEAD"],
        ] {
            if let Some(res) = run(cmd) {
                assert_eq!(
                    res.status,
                    0,
                    "git {cmd:?} stderr={}",
                    String::from_utf8_lossy(&res.stderr)
                );
            }
        }
        // Grep no-match exits 1
        if let Some(res) = run(&["grep", "definitely_not_present_xyz"]) {
            assert_eq!(res.status, 1);
        }

        // 5. Dirty worktree + staged changes -> diff (added/deleted/mode-changed/no-newline/large-stat)
        std::fs::write(
            repo_dir.join("src/a.txt"),
            format!("{big}staged line\nno_trailing_nl"),
        )
        .unwrap();
        std::fs::write(repo_dir.join("src/new_exec.sh"), "#!/bin/sh\necho hi\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let p = repo_dir.join("src/new_exec.sh");
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
        }
        std::fs::write(repo_dir.join("src/b.bin"), [9u8, 8, 7, 0, 1]).unwrap();
        std::fs::write(repo_dir.join("debug.log"), "ignored\n").unwrap();
        std::fs::write(repo_dir.join("untracked.txt"), "new file\n").unwrap();

        // git add (exercises is_path_possibly_ignored + cmd_add + new executable file)
        let r = run(&["add", "src/a.txt", "src/new_exec.sh"]).expect("git add");
        assert_eq!(r.status, 0);

        // Now modify worktree further so BOTH staged and unstaged diffs exist (including deleted file!)
        let mut bigger = String::new();
        for i in 0..80 {
            bigger.push_str(&format!("replaced line {i}: changed content\n"));
        }
        std::fs::write(repo_dir.join("src/a.txt"), &bigger).unwrap();
        let _ = std::fs::remove_file(repo_dir.join("src/main2.txt"));

        for cmd in [
            &["status", "-sb"][..],
            &["status", "--porcelain"],
            &["diff"],
            &["diff", "--stat"],
            &["diff", "--numstat"],
            &["diff", "--shortstat"],
            &["diff", "--name-only"],
            &["diff", "--name-status"],
            &["diff", "-U1"],
            &["diff", "--cached"],
            &["diff", "--cached", "--stat"],
            &["diff", "HEAD"],
            &["diff", "HEAD", "--stat"],
            &["diff", "HEAD", "--name-status"],
            &["diff", "HEAD~2", "HEAD"],
            &["diff", "HEAD~2", "HEAD", "--stat"],
        ] {
            if let Some(res) = run(cmd) {
                assert_eq!(
                    res.status,
                    0,
                    "git {cmd:?} stderr={}",
                    String::from_utf8_lossy(&res.stderr)
                );
            }
        }

        // 6. Write commands: commit (with GIT_AUTHOR_DATE formats + multi -m), switch, worktree add/remove, push, fetch
        let mut commit_env = temp_env.clone();
        commit_env.push(("GIT_AUTHOR_DATE".into(), "1780315200 +0800".into()));
        commit_env.push(("GIT_COMMITTER_DATE".into(), "1780315200 +0000".into()));
        let commit_env_view = EnvView {
            exported: &[],
            temp: &commit_env,
            git_program: None,
        };
        let r = dispatch(
            "commit",
            &sv(&["-m", "rush commit"]),
            &repo_dir,
            &commit_env_view,
        )
        .expect("git commit");
        assert_eq!(r.status, 0);

        // Push & fetch against local bare remote
        let _ = run(&["push", "origin", "main"]);
        let _ = run(&["fetch", "origin"]);

        // Switch to existing branch and back
        let _ = run(&["add", "-A"]);
        let _ = run(&["commit", "-m", "clean before switch"]);
        if let Some(r) = run(&["switch", "side"]) {
            assert_eq!(r.status, 0);
        }
        if let Some(r) = run(&["switch", "main"]) {
            assert_eq!(r.status, 0);
        }

        // Worktree add -> discover inside linked worktree (.git file!) -> worktree remove
        if let Some(r) = run(&[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            wt2_dir.to_str().unwrap(),
        ]) {
            assert_eq!(r.status, 0);
            let linked = GitRepo::discover(&wt2_dir, &env_view).unwrap().unwrap();
            assert!(linked.gitfile_target.is_some());
            if let Some(rm) = run(&["worktree", "remove", wt2_dir.to_str().unwrap()]) {
                assert_eq!(rm.status, 0);
            }
        }

        // 7. Pass 4 extra git coverage: symlinks in diff, 150-line diff stat scaling,
        //    show HEAD^{tree}, rev-parse ^{} / ^{blob} / detached --abbrev-ref,
        //    nested .gitignore & .git/info/exclude, commit -m... -q, checkout -q,
        //    push origin (default current branch), worktree add --detach.
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink("a.txt", repo_dir.join("src/link.txt"));
        }
        let mut big150 = String::new();
        for i in 0..150 {
            big150.push_str(&format!("big line {i}: initial content\n"));
        }
        std::fs::write(repo_dir.join("src/big.txt"), &big150).unwrap();
        let _ = run(&["add", "src/big.txt"]);
        let _ = run(&["commit", "-mattached message", "-q"]);
        std::fs::write(repo_dir.join("src/.gitignore"), "*.ign\n").unwrap();
        std::fs::write(repo_dir.join("src/skip.ign"), "ignored\n").unwrap();
        let _ = std::fs::create_dir_all(repo_dir.join(".git/info"));
        std::fs::write(repo_dir.join(".git/info/exclude"), "*.excl\n").unwrap();
        std::fs::write(repo_dir.join("skip.excl"), "excluded\n").unwrap();
        // Exercise is_path_possibly_ignored with nested .gitignore and .git/info/exclude
        let _ = run(&["add", "src/skip.ign"]);
        let _ = run(&["add", "skip.excl"]);
        // Add symlink & .gitignore via real git so diff/status cover symlinks and nested ignores
        let _ = std::process::Command::new("git")
            .args(["add", "src/link.txt", "src/.gitignore"])
            .current_dir(&repo_dir)
            .output();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "add symlink and gitignore"])
            .current_dir(&repo_dir)
            .output();

        // Modify big.txt (150 lines) + symlink target + delete a file + chmod -> diff stat scaling & commit summary
        let mut big150_mod = String::new();
        for i in 0..150 {
            big150_mod.push_str(&format!("big line {i}: modified content\n"));
        }
        std::fs::write(repo_dir.join("src/big.txt"), &big150_mod).unwrap();
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(repo_dir.join("src/link.txt"));
            let _ = std::os::unix::fs::symlink("big.txt", repo_dir.join("src/link.txt"));
        }
        for cmd in [
            &["diff", "--stat"][..],
            &["diff", "HEAD", "--stat"],
            &["diff", "HEAD"],
            &["show", "HEAD^{tree}"],
            &["rev-parse", "v1.0^{}"],
            &["rev-parse", "HEAD:src/a.txt"],
            &["status", "--porcelain"],
        ] {
            let _ = run(cmd);
        }

        // Mode change + deletion + creation in one commit for compute_commit_summary
        let _ = std::fs::remove_file(repo_dir.join("src/new_exec.sh"));
        std::fs::write(repo_dir.join("src/created_now.txt"), "new\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(repo_dir.join("src/big.txt"))
                .unwrap()
                .permissions();
            perms.set_mode(0o755);
            let _ = std::fs::set_permissions(repo_dir.join("src/big.txt"), perms);
        }
        let _ = run(&["add", "-A"]);
        let _ = run(&["commit", "-m", "mode+create+delete summary"]);
        // push origin (default current branch)
        let _ = run(&["push", "origin"]);
        // checkout -q to side and back, plus detached HEAD rev-parse --abbrev-ref
        let _ = run(&["checkout", "-q", "side"]);
        let _ = run(&["checkout", "-q", "main"]);
        let wt3_dir = tmp.join("wt3-detach");
        if let Some(r) = run(&["worktree", "add", "--detach", wt3_dir.to_str().unwrap()]) {
            assert_eq!(r.status, 0);
            let _ = dispatch(
                "rev-parse",
                &sv(&["--abbrev-ref", "HEAD"]),
                &wt3_dir,
                &env_view,
            );
            let _ = run(&["worktree", "list"]);
            let _ = run(&["worktree", "remove", wt3_dir.to_str().unwrap()]);
        }

        // 8. Pass 5 extra git coverage: log %T/%t/%B, rev-parse abbrev/prefix/full/peel/git-dir,
        //    show tree oid, nested untracked git repo, no-newline-at-EOF diff, grep with rev,
        //    and try_run_git global flags (-C, --git-dir, --work-tree).
        let head_hex = String::from_utf8_lossy(&run(&["rev-parse", "HEAD"]).unwrap().stdout)
            .trim()
            .to_string();
        let head_prefix = &head_hex[..7];
        let tree_hex = String::from_utf8_lossy(&run(&["rev-parse", "HEAD^{tree}"]).unwrap().stdout)
            .trim()
            .to_string();
        for cmd in [
            &[
                "log",
                "-n",
                "3",
                "--format=%H %h %T %t %P %p %an %ae %at %ad %ai %aI %as %cn %ce %ct %cd %ci %cI %cs %s %b %B %% %n",
            ][..],
            &["log", "-n", "2", "--pretty=short"],
            &["log", "-n", "2", "--pretty=full"],
            &["log", "-n", "2", "--pretty=fuller"],
            &["log", "-n", "2", "--pretty=oneline"],
            &["show", "--stat", "HEAD"],
            &["show", "--name-only", "HEAD"],
            &["show", "--name-status", "HEAD"],
            &["show", "--oneline", "HEAD"],
            &["show", "-s", "HEAD"],
            &["show", "v1.0"],
            &["show", "HEAD:src/a.txt"],
            &["rev-parse", "--abbrev-ref", "refs/heads/main"],
            &["rev-parse", "--abbrev-ref", "refs/tags/v1.0"],
            &["rev-parse", "--abbrev-ref", "refs/remotes/origin/main"],
            &["rev-parse", head_prefix],
            &["rev-parse", head_hex.as_str()],
            &["rev-parse", "HEAD^"],
            &["rev-parse", "HEAD~2"],
            &["rev-parse", "HEAD^{commit}"],
            &["rev-parse", "HEAD:src/a.txt^{blob}"],
            &["show", tree_hex.as_str()],
            &["grep", "-n", "big", "HEAD"],
            &["grep", "-i", "-c", "BIG"],
            &["grep", "-l", "big"],
            &["grep", "-h", "-F", "big line"],
            &["grep", "-E", "big line [0-9]+", "--", "src/big.txt"],
        ] {
            let _ = run(cmd);
        }
        // Clean repo for compute_commit_summary (root commit + deleted + created + mode change)
        // and fetch/push/worktree/status-ahead-behind coverage
        let clean_repo = tmp.join("clean_repo");
        let clean_remote = tmp.join("clean_remote.git");
        let _ = std::process::Command::new("git")
            .args(["init", "--bare", clean_remote.to_str().unwrap()])
            .output();
        let _ = std::process::Command::new("git")
            .args(["init", "-b", "main", clean_repo.to_str().unwrap()])
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&clean_repo)
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "t@e.com"])
            .current_dir(&clean_repo)
            .output();
        let _ = std::process::Command::new("git")
            .args(["remote", "add", "origin", clean_remote.to_str().unwrap()])
            .current_dir(&clean_repo)
            .output();
        let run_clean = |args: &[&str]| dispatch(args[0], &sv(&args[1..]), &clean_repo, &env_view);
        // Unborn branch status
        let _ = run_clean(&["status", "-sb"]);
        // Root commit with 150-line file
        let mut lines150 = String::new();
        for i in 0..150 {
            lines150.push_str(&format!("row {i} initial\n"));
        }
        std::fs::write(clean_repo.join("f1.txt"), &lines150).unwrap();
        std::fs::write(clean_repo.join("delme.txt"), "bye\n").unwrap();
        assert_eq!(
            run_clean(&["add", "f1.txt", "delme.txt"]).unwrap().status,
            0
        );
        assert_eq!(
            run_clean(&["commit", "-m", "root commit"]).unwrap().status,
            0
        );
        // Push new branch + fetch + up-to-date push
        assert_eq!(run_clean(&["push", "origin", "main"]).unwrap().status, 0);
        // A push without a refspec goes to the upstream of the branch, as in real git.
        for (k, v) in [
            ("branch.main.remote", "origin"),
            ("branch.main.merge", "refs/heads/main"),
        ] {
            let _ = std::process::Command::new("git")
                .args(["config", k, v])
                .current_dir(&clean_repo)
                .output();
        }
        assert_eq!(run_clean(&["push", "origin"]).unwrap().status, 0);
        assert_eq!(run_clean(&["fetch", "origin"]).unwrap().status, 0);
        // Modify 150 lines (scales the graph of --stat), delete delme.txt, create f2.txt, chmod f1.txt
        let mut lines150_b = String::new();
        for i in 0..150 {
            lines150_b.push_str(&format!("row {i} updated\n"));
        }
        std::fs::write(clean_repo.join("f1.txt"), &lines150_b).unwrap();
        std::fs::remove_file(clean_repo.join("delme.txt")).unwrap();
        std::fs::write(clean_repo.join("f2.txt"), "created\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(clean_repo.join("f1.txt"))
                .unwrap()
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(clean_repo.join("f1.txt"), perms).unwrap();
        }
        assert_eq!(run_clean(&["diff", "--stat"]).unwrap().status, 0);
        assert_eq!(run_clean(&["diff", "HEAD", "--stat"]).unwrap().status, 0);
        // Commit A: modified + created + mode change (no delete, so no rename bailout)
        assert_eq!(run_clean(&["add", "f1.txt", "f2.txt"]).unwrap().status, 0);
        assert_eq!(
            run_clean(&["commit", "-m", "create+chmod"]).unwrap().status,
            0
        );
        // Commit B: deleted file only (hits compute_commit_summary deletion branch)
        let _ = std::process::Command::new("git")
            .args(["rm", "-q", "delme.txt"])
            .current_dir(&clean_repo)
            .output();
        assert_eq!(
            run_clean(&["commit", "-m", "delete delme"]).unwrap().status,
            0
        );
        // Empty commit with --allow-empty --no-verify
        assert_eq!(
            run_clean(&["commit", "--allow-empty", "-n", "--message=empty"])
                .unwrap()
                .status,
            0
        );
        // Status ahead of origin/main
        let _ = run_clean(&["status", "-sb"]);
        // Push fast-forward update + fetch
        assert_eq!(run_clean(&["push", "origin"]).unwrap().status, 0);
        // Worktree add -b, check branch_checked_out_somewhere error when adding same branch again, then remove
        let wt_c = tmp.join("wt_clean");
        assert_eq!(
            run_clean(&["worktree", "add", "-b", "feat-c", wt_c.to_str().unwrap()])
                .unwrap()
                .status,
            0
        );
        let wt_dup = tmp.join("wt_dup");
        let _ = run_clean(&["worktree", "add", wt_dup.to_str().unwrap(), "feat-c"]);
        let _ = run_clean(&["worktree", "list"]);
        assert_eq!(
            run_clean(&["worktree", "remove", wt_c.to_str().unwrap()])
                .unwrap()
                .status,
            0
        );
        // Switch -c new branch, create nested dirs + files, switch back (hits switch_existing_branch and removes the empty folders)
        let _ = run_clean(&["switch", "-c", "sw-new"]);
        std::fs::create_dir_all(clean_repo.join("deep/a/b")).unwrap();
        std::fs::write(clean_repo.join("deep/a/b/c.txt"), "deep file\n").unwrap();
        std::fs::write(clean_repo.join("branch_file.txt"), "from sw-new\n").unwrap();
        let _ = run_clean(&["add", "branch_file.txt", "deep/a/b/c.txt"]);
        let _ = run_clean(&["commit", "-m", "branch commit"]);
        // Switch back to main -> removes deep/a/b/c.txt and prunes deep/a/b, deep/a, deep
        // `-q': `main' has an upstream, and real git prints a line about it
        assert_eq!(run_clean(&["switch", "-q", "main"]).unwrap().status, 0);
        assert!(!clean_repo.join("deep").exists());
        // Switch back to sw-new and back to main via checkout -q
        assert_eq!(run_clean(&["switch", "sw-new"]).unwrap().status, 0);
        assert!(clean_repo.join("deep/a/b/c.txt").exists());
        let _ = run_clean(&["checkout", "-q", "main"]);
        std::fs::create_dir_all(clean_repo.join("sub")).unwrap();
        std::fs::write(clean_repo.join("sub/main_file.txt"), "from main\n").unwrap();
        let _ = run_clean(&["add", "sub/main_file.txt"]);
        let _ = run_clean(&["commit", "-m", "main diverge"]);
        let _ = std::process::Command::new("git")
            .args(["merge", "--no-ff", "sw-new", "-m", "merge sw-new"])
            .current_dir(&clean_repo)
            .output();
        // ls-tree full coverage (default, -r, -l, --name-only, -t, -d, -z, pathspec)
        for cmd in [
            &["ls-tree", "HEAD"][..],
            &["ls-tree", "-r", "HEAD"],
            &["ls-tree", "-r", "-l", "HEAD"],
            &["ls-tree", "-r", "--name-only", "HEAD"],
            &["ls-tree", "-r", "-t", "HEAD"],
            &["ls-tree", "-d", "HEAD"],
            &["ls-tree", "-z", "HEAD"],
            &["ls-tree", "HEAD", "--", "sub"],
            &["ls-tree", "HEAD:sub"],
        ] {
            let _ = run_clean(cmd);
        }
        // Run from subdirectory `sub` to cover relativize_to_prefix + --show-prefix + --show-cdup
        let sub_dir = clean_repo.join("sub");
        for cmd in [
            &["rev-parse", "--show-prefix"][..],
            &["rev-parse", "--show-cdup"],
            &["status", "-sb"],
            &["diff", "HEAD~1", "HEAD", "--stat"],
            &["ls-tree", "HEAD"],
        ] {
            let _ = dispatch(cmd[0], &sv(&cmd[1..]), &sub_dir, &env_view);
        }
        // Push a new branch + commit from a second clone into clean_remote.git, then fetch in clean_repo!
        let clone2 = tmp.join("clone2");
        let _ = std::process::Command::new("git")
            .args([
                "clone",
                clean_remote.to_str().unwrap(),
                clone2.to_str().unwrap(),
            ])
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "C2"])
            .current_dir(&clone2)
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "c2@e"])
            .current_dir(&clone2)
            .output();
        let _ = std::process::Command::new("git")
            .args(["checkout", "-b", "remote-feat"])
            .current_dir(&clone2)
            .output();
        std::fs::write(clone2.join("rf.txt"), "from remote\n").unwrap();
        let _ = std::process::Command::new("git")
            .args(["add", "rf.txt"])
            .current_dir(&clone2)
            .output();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "remote feat"])
            .current_dir(&clone2)
            .output();
        let _ = std::process::Command::new("git")
            .args(["push", "origin", "remote-feat"])
            .current_dir(&clone2)
            .output();
        let _ = std::process::Command::new("git")
            .args(["checkout", "main"])
            .current_dir(&clone2)
            .output();
        std::fs::write(clone2.join("m2.txt"), "remote main\n").unwrap();
        let _ = std::process::Command::new("git")
            .args(["add", "m2.txt"])
            .current_dir(&clone2)
            .output();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "remote main advance"])
            .current_dir(&clone2)
            .output();
        let _ = std::process::Command::new("git")
            .args(["push", "origin", "main"])
            .current_dir(&clone2)
            .output();
        // Now fetch in clean_repo (covers new branch + diverged/updated ref + explicit refspec + --prune!)
        let _ = run_clean(&["fetch", "origin"]);
        let _ = run_clean(&["fetch", "origin", "main"]);
        let _ = std::process::Command::new("git")
            .args(["push", "origin", "--delete", "remote-feat"])
            .current_dir(&clone2)
            .output();
        let _ = run_clean(&["fetch", "--prune", "origin"]);
        // Status when behind/diverged from origin/main
        let _ = run_clean(&["status", "-sb"]);

        let _ = run_clean(&["log", "-n", "1"]);
        let _ = run_clean(&["log", "-n", "1", "--oneline", "--no-abbrev-commit"]);
        let _ = run_clean(&["show", "HEAD"]);
        // commit -S bailout
        assert!(run_clean(&["commit", "-S", "-m", "signed"]).is_none());
        // worktree add -q --detach <commit> + basename collision suffix
        let wt_q1 = tmp.join("sub1/same_wt");
        let wt_q2 = tmp.join("sub2/same_wt");
        std::fs::create_dir_all(tmp.join("sub1")).unwrap();
        std::fs::create_dir_all(tmp.join("sub2")).unwrap();
        let _ = run_clean(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt_q1.to_str().unwrap(),
            "HEAD",
        ]);
        let _ = run_clean(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt_q2.to_str().unwrap(),
            "HEAD",
        ]);
        let _ = run_clean(&["worktree", "remove", wt_q1.to_str().unwrap()]);
        let _ = run_clean(&["worktree", "remove", wt_q2.to_str().unwrap()]);

        // Table-driven flag & fallback matrix for git read + write commands
        // Plus Pass 11 targeted coverage: show --pretty=*/no-args/tree, ls-tree --long/pathspec,
        // log -n2/-2/2-revs, diff --unified=1/--/range/deleted-wt-file, rev-parse empty,
        // nested untracked dir, multi -m commit, index.lock conflict, detached commit/push,
        // non-ff push rejection, local-path fetch, relative worktree add/remove.
        std::fs::create_dir_all(clean_repo.join("u_nested/inner")).unwrap();
        std::fs::write(clean_repo.join("u_nested/inner/u.txt"), "untracked\n").unwrap();
        let _ = run_clean(&["status", "-uall"]);
        let _ = run_clean(&["status", "-unormal"]);
        let _ = std::fs::remove_dir_all(clean_repo.join("u_nested"));

        // Delete a tracked file in worktree to hit compute_tree_to_worktree_diff deletion path
        let saved_f2 = std::fs::read(clean_repo.join("f2.txt")).unwrap();
        std::fs::remove_file(clean_repo.join("f2.txt")).unwrap();
        let _ = run_clean(&["diff", "HEAD"]);
        let _ = run_clean(&["diff", "HEAD", "--stat"]);
        let _ = run_clean(&["diff", "--unified=1", "HEAD"]);
        let _ = run_clean(&["diff", "--", "f1.txt"]);
        let _ = run_clean(&["diff", "HEAD~1..HEAD"]);
        let _ = run_clean(&["diff", "HEAD.."]);
        std::fs::write(clean_repo.join("f2.txt"), &saved_f2).unwrap();

        // Multi -m commit + add -- path
        std::fs::write(clean_repo.join("f2.txt"), "v2\n").unwrap();
        let _ = run_clean(&["add", "--", "f2.txt"]);
        let _ = run_clean(&["commit", "-m", "subject line", "-m", "second paragraph"]);

        // index.lock conflict during commit (hits index_lock_conflict_result + err_res)
        std::fs::write(clean_repo.join(".git/index.lock"), "").unwrap();
        let lock_res = run_clean(&["commit", "--allow-empty", "-m", "locked"]);
        let _ = std::fs::remove_file(clean_repo.join(".git/index.lock"));
        if let Some(r) = lock_res {
            assert_ne!(r.status, 0);
        }

        // Non-fast-forward push rejection (clean_repo main diverged from clean_remote main!) + push with no args
        let _ = run_clean(&["push"]);
        let _ = run_clean(&["push", "origin", "main"]);
        // Local-path fetch + invalid refspec fetch
        let _ = run_clean(&["fetch", clean_remote.to_str().unwrap()]);
        let _ = run_clean(&["fetch", "origin", "bad:refspec"]);

        // Relative worktree add & remove + existing branch -b fallback
        let _ = run_clean(&["worktree", "add", "-b", "main", "../dup_main_wt"]);
        if let Some(r) = run_clean(&["worktree", "add", "-b", "rel-br", "../rel_wt"]) {
            assert_eq!(r.status, 0);
            let _ = run_clean(&["worktree", "remove", "../rel_wt"]);
        }

        for cmd in [
            &["rev-parse"][..],
            &["rev-parse", "--show-toplevel"],
            &["rev-parse", "--show-prefix"],
            &["rev-parse", "--show-cdup"],
            &["rev-parse", "--git-dir"],
            &["rev-parse", "--git-common-dir"],
            &["rev-parse", "--is-bare-repository"],
            &["rev-parse", "--is-inside-work-tree"],
            &["rev-parse", "--is-inside-git-dir"],
            &["rev-parse", "--verify", "HEAD"],
            &["rev-parse", "--verify", "-q", "nonexistent_ref_xyz"],
            &["rev-parse", "--short", "HEAD"],
            &["rev-parse", "--short=10", "HEAD"],
            &["rev-parse", "--symbolic-full-name", "HEAD"],
            &["rev-parse", "--unknown-flag"],
            &["ls-tree", "--long", "HEAD", "--", "sub/main_file.txt"],
            &["ls-tree", "-r", "-t", "-l", "-z", "HEAD", "--", "sub/"],
            &["ls-tree", "HEAD", "--", "no_such_path"],
            &["show"],
            &["show", "--pretty=short", "HEAD"],
            &["show", "--pretty=full", "HEAD"],
            &["show", "--pretty=fuller", "HEAD"],
            &["show", "--pretty=oneline", "HEAD"],
            &["show", "HEAD^{tree}"],
            &["log", "-n2"],
            &["log", "-2"],
            &["log", "HEAD~1", "HEAD"],
            &["log", "--oneline", "--stat", "-n", "1"],
            &["branch", "-a"],
            &["branch", "-r"],
            &["branch", "-v"],
            &["branch", "--show-current"],
            &["branch", "--list", "m*"],
            &["branch", "--unknown-flag"],
            &["status", "-s", "-b"],
            &["status", "--porcelain=v1"],
            &["status", "-uno"],
            &["status", "-uall"],
            &["status", "--ignored"],
            &["status", "--unknown-flag"],
            &["log", "--max-count=2", "--no-merges"],
            &["log", "-n", "2", "--merges"],
            &["log", "-n", "2", "--first-parent"],
            &["log", "-n", "2", "--reverse"],
            &["log", "-n", "2", "--stat"],
            &["log", "-n", "2", "--name-only"],
            &["log", "-n", "2", "--name-status"],
            &["log", "-n", "2", "--", "f1.txt"],
            &["log", "--unknown-flag"],
            &["diff", "--raw", "HEAD~1", "HEAD"],
            &["diff", "-U0", "HEAD~1", "HEAD"],
            &["diff", "--no-color", "HEAD~1", "HEAD"],
            &["diff", "--color=always", "HEAD~1", "HEAD"],
            &["diff", "--unknown-flag"],
            &["show", "--no-patch", "HEAD"],
            &["show", "--format=%H %s", "HEAD"],
            &["show", "--unknown-flag"],
            &["grep", "-w", "row"],
            &["grep", "-v", "zzzz"],
            &["grep", "-H", "row"],
            &["grep", "--unknown-flag"],
            &["add"],
            &["add", "-p"],
            &["add", "--unknown"],
            &["commit"],
            &["commit", "--amend", "-m", "x"],
            &["commit", "-m", "   "],
            &["commit", "--unknown"],
            &["checkout"],
            &["checkout", "--unknown"],
            &["switch"],
            &["switch", "--unknown"],
            &["worktree"],
            &["worktree", "prune"],
            &["worktree", "add"],
            &["worktree", "add", "--unknown", "x"],
            &["worktree", "remove"],
            &["worktree", "remove", "--unknown", "x"],
            &["fetch", "--unknown"],
            &["fetch", "--prune", "origin"],
            &["push", "--unknown"],
            &["push", "--force", "origin", "main"],
            &["push", "https://example.com/repo.git", "main"],
        ] {
            let _ = run_clean(cmd);
        }

        // Pass 12 extra git read/write edge cases: annotated tag peeling, binary diff/grep,
        // long filename diff --stat truncation, pure mode-change diff, empty file add/delete,
        // branch -vv, switch/commit/push on detached HEAD, switch conflict & dirty worktree remove.
        let _ = std::process::Command::new("git")
            .args(["tag", "-a", "v2.0", "-m", "annotated release"])
            .current_dir(&clean_repo)
            .output();
        for cmd in [
            &["show", "v2.0"][..],
            &["rev-parse", "v2.0^{}"],
            &["rev-parse", "v2.0^{commit}"],
            &["rev-parse", "v2.0^{tree}"],
            &["rev-parse", "HEAD:"],
            &["rev-parse", "HEAD^2"],
            &["rev-parse", "HEAD^9"],
            &["branch", "-vv"],
            &["branch", "-d", "sw-new"],
            &["log", "--author=Test", "-n", "1"],
            &["log", "--grep=root", "-n", "1"],
            &["log", "--since=2020-01-01", "-n", "1"],
        ] {
            let _ = run_clean(cmd);
        }
        // Binary file + long path + empty file -> diff / diff --stat / grep
        let long_dir = clean_repo
            .join("very_long_dir_name_alpha/very_long_dir_name_beta/very_long_dir_name_gamma");
        std::fs::create_dir_all(&long_dir).unwrap();
        std::fs::write(
            long_dir.join("long_filename_for_stat_truncation.txt"),
            "a\nb\nc\n",
        )
        .unwrap();
        std::fs::write(clean_repo.join("bin.dat"), b"hello\x00world\x01\x02").unwrap();
        std::fs::write(clean_repo.join("empty.txt"), "").unwrap();
        let _ = run_clean(&["add", "very_long_dir_name_alpha/very_long_dir_name_beta/very_long_dir_name_gamma/long_filename_for_stat_truncation.txt", "bin.dat", "empty.txt"]);
        let _ = run_clean(&["diff", "--cached"]);
        let _ = run_clean(&["diff", "--cached", "--stat"]);
        let _ = run_clean(&["commit", "-m", "add bin, empty, long path"]);
        let _ = run_clean(&["grep", "hello"]);
        // Modify empty -> non-empty, binary -> binary2, long path -> modified
        std::fs::write(clean_repo.join("empty.txt"), "now has content\n").unwrap();
        std::fs::write(clean_repo.join("bin.dat"), b"hello\x00changed\x03").unwrap();
        std::fs::write(
            long_dir.join("long_filename_for_stat_truncation.txt"),
            "a\nX\nc\nd\n",
        )
        .unwrap();
        let _ = run_clean(&["diff"]);
        let _ = run_clean(&["diff", "--stat"]);
        let _ = run_clean(&["diff", "HEAD"]);
        let _ = run_clean(&["diff", "HEAD", "--stat"]);
        // Switch with uncommitted modification conflict + nonexistent branch
        let _ = run_clean(&["switch", "nonexistent_branch_xyz"]);
        let _ = run_clean(&["checkout", "nonexistent_branch_xyz"]);
        let _ = run_clean(&["add", "empty.txt", "bin.dat", "very_long_dir_name_alpha/very_long_dir_name_beta/very_long_dir_name_gamma/long_filename_for_stat_truncation.txt"]);
        let _ = run_clean(&["commit", "-m", "clean before detach"]);
        // Detached HEAD: status -sb, commit fallback, push fallback, switch fallback
        let _ = std::process::Command::new("git")
            .args(["checkout", "--detach", "HEAD"])
            .current_dir(&clean_repo)
            .output();
        let _ = run_clean(&["status", "-sb"]);
        assert!(run_clean(&["commit", "--allow-empty", "-m", "detached"]).is_none());
        assert!(run_clean(&["push"]).is_none());
        assert!(run_clean(&["switch", "main"]).is_none());
        let _ = run_clean(&["checkout", "main"]);
        // Dirty worktree remove fallback
        let wt_dirty = tmp.join("wt_dirty");
        if let Some(r) = run_clean(&[
            "worktree",
            "add",
            "-b",
            "dirty-br",
            wt_dirty.to_str().unwrap(),
        ]) {
            assert_eq!(r.status, 0);
            std::fs::write(wt_dirty.join("f1.txt"), "dirty modification\n").unwrap();
            let _ = run_clean(&["worktree", "remove", wt_dirty.to_str().unwrap()]);
            let _ = std::process::Command::new("git")
                .args(["worktree", "remove", "--force", wt_dirty.to_str().unwrap()])
                .current_dir(&clean_repo)
                .output();
        }

        // Pass 13: symlinks in clean_repo (modified target, replaced with regular file, deleted)
        // + staged/unstaged status combinations (MM, AM, AD, D ,  D, A ) + branch -a/-r/-v/-vv on detached HEAD
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink("f1.txt", clean_repo.join("sym.txt"));
            let _ = std::process::Command::new("git")
                .args(["add", "sym.txt"])
                .current_dir(&clean_repo)
                .output();
            let _ = std::process::Command::new("git")
                .args(["commit", "-m", "add symlink"])
                .current_dir(&clean_repo)
                .output();
            // 1. Modify symlink target
            let _ = std::fs::remove_file(clean_repo.join("sym.txt"));
            let _ = std::os::unix::fs::symlink("f2.txt", clean_repo.join("sym.txt"));
            let _ = run_clean(&["diff"]);
            let _ = run_clean(&["diff", "--name-status"]);
            let _ = run_clean(&["diff", "HEAD"]);
            let _ = run_clean(&["diff", "HEAD", "--name-status"]);
            let _ = run_clean(&["status", "--porcelain"]);
            // 2. Replace symlink with regular file
            let _ = std::fs::remove_file(clean_repo.join("sym.txt"));
            std::fs::write(clean_repo.join("sym.txt"), "regular now\n").unwrap();
            let _ = run_clean(&["diff", "--name-status"]);
            let _ = run_clean(&["diff", "HEAD", "--name-status"]);
            // 3. Delete symlink in worktree
            let _ = std::fs::remove_file(clean_repo.join("sym.txt"));
            let _ = run_clean(&["diff", "--name-status"]);
            let _ = run_clean(&["diff", "HEAD", "--name-status"]);
            let _ = std::process::Command::new("git")
                .args(["checkout", "--", "sym.txt"])
                .current_dir(&clean_repo)
                .output();
        }
        // Staged + unstaged status combinations (MM, AM, D , A )
        std::fs::write(clean_repo.join("staged_new.txt"), "s1\n").unwrap();
        let _ = run_clean(&["add", "staged_new.txt"]);
        std::fs::write(clean_repo.join("staged_new.txt"), "s2\n").unwrap();
        std::fs::write(clean_repo.join("f2.txt"), "m1\n").unwrap();
        let _ = run_clean(&["add", "f2.txt"]);
        std::fs::write(clean_repo.join("f2.txt"), "m2\n").unwrap();
        let _ = run_clean(&["status", "--porcelain"]);
        let _ = run_clean(&["status", "-sb"]);
        let _ = run_clean(&["diff", "--cached", "--name-status"]);
        let _ = run_clean(&["diff", "HEAD", "--name-status"]);
        // branch -a/-r/-v/-vv
        let _ = run_clean(&["branch", "-a"]);
        let _ = run_clean(&["branch", "-r"]);
        let _ = run_clean(&["branch", "-v"]);
        let _ = run_clean(&["branch", "-vv"]);

        // Pass 14 deep git/read + git/write + git/objects coverage:
        // 1. Multi-hunk diff (20 lines with edits at line 1 and line 20) + empty->nonempty & nonempty->empty
        let mut h20 = String::new();
        for i in 1..=20 {
            h20.push_str(&format!("line {i}\n"));
        }
        std::fs::write(clean_repo.join("hunks.txt"), &h20).unwrap();
        let _ = run_clean(&["add", "."]);
        // Commit WITHOUT GIT_AUTHOR_DATE/GIT_COMMITTER_DATE so current_unix_and_tz() executes!
        let plain_env: Vec<(String, String)> = vec![
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
        ];
        let plain_view = EnvView {
            exported: &[],
            temp: &plain_env,
            git_program: None,
        };
        let _ = dispatch(
            "commit",
            &sv(&["-m", "add hunks with live clock"]),
            &clean_repo,
            &plain_view,
        );
        let h20_mod =
            h20.replacen("line 1\n", "LINE ONE\n", 1)
                .replacen("line 20\n", "LINE TWENTY\n", 1);
        std::fs::write(clean_repo.join("hunks.txt"), &h20_mod).unwrap();
        std::fs::write(clean_repo.join("empty.txt"), "").unwrap(); // non-empty -> empty!
        let _ = run_clean(&["diff"]);
        let _ = run_clean(&["diff", "--stat"]);
        let _ = run_clean(&["diff", "-U1"]);
        let _ = run_clean(&["add", "hunks.txt", "empty.txt"]);
        let _ = run_clean(&["commit", "-m", "multi-hunk and emptied"]);

        // 2. cmd_grep full flag matrix (-e, -ni, -nl, -nc, --fixed-strings, --extended-regexp, --ignore-case, --line-number, --count, --files-with-matches, --no-filename, no-match exit 1)
        for cmd in [
            &["grep", "-e", "LINE ONE"][..],
            &["grep", "-e", "a", "-e", "b"],
            &["grep", "-ni", "line one"],
            &["grep", "-nl", "LINE"],
            &["grep", "-nc", "LINE"],
            &["grep", "--fixed-strings", "LINE ONE"],
            &["grep", "--extended-regexp", "LINE (ONE|TWENTY)"],
            &["grep", "--ignore-case", "--line-number", "line twenty"],
            &["grep", "--count", "LINE"],
            &["grep", "--files-with-matches", "LINE"],
            &["grep", "--no-filename", "LINE ONE"],
            &["grep", "ZZZ_NO_MATCH_99999"],
            &["grep", "LINE", "nonexistent_rev_xyz"],
        ] {
            let _ = run_clean(cmd);
        }

        // 3. Bare repo rev-parse / status / branch coverage (clean_remote.git)
        for cmd in [
            &["rev-parse", "--is-bare-repository"][..],
            &["rev-parse", "--is-inside-work-tree"],
            &["rev-parse", "--is-inside-git-dir"],
            &["rev-parse", "--git-dir"],
            &["rev-parse", "--show-toplevel"],
            &["status", "--porcelain"],
            &["branch"],
        ] {
            let _ = dispatch(cmd[0], &sv(&cmd[1..]), &clean_remote, &env_view);
        }

        // 4. Unborn repo log / branch / status coverage
        let unborn_dir = tmp.join("unborn_repo");
        let _ = std::process::Command::new("git")
            .args(["init", "-b", "main", unborn_dir.to_str().unwrap()])
            .output();
        for cmd in [
            &["status", "-sb"][..],
            &["status", "--porcelain", "-z"],
            &["branch"],
            &["branch", "--show-current"],
            &["log", "-n", "1"],
        ] {
            let _ = dispatch(cmd[0], &sv(&cmd[1..]), &unborn_dir, &env_view);
        }

        // 5. Extra log / show / status / switch / checkout / push / fetch flags
        for cmd in [
            &["log", "-n", "0"][..],
            &["log", "--max-count=0"],
            &["log", "--format=tformat:%h %s", "-n", "2"],
            &["log", "--pretty=raw", "-n", "1"],
            &["log", "--pretty=email", "-n", "1"],
            &["show", "-q", "HEAD"],
            &["show", "nonexistent_rev_xyz"],
            &["status", "--porcelain", "-z"],
            &["status", "--untracked-files=no"],
            &["status", "--untracked-files=normal"],
            &["status", "--untracked-files=all"],
            &["switch", "main"],
            &["switch", "-c", "main"],
            &["checkout", "-b", "chk-br"],
            &["checkout", "-b", "chk-br"],
            &["checkout", "main"],
            &["push", "-q", "origin", "chk-br"],
            &["push", "origin", "chk-br:chk-dst"],
            &["push", "origin", "nonexistent_branch_xyz"],
            &["fetch", "-q", "origin"],
        ] {
            let _ = run_clean(cmd);
        }

        // 6. Run `git gc` in clean_repo so Commit + Tree + Blob + Tag + OFS_DELTA are all packed,
        //    then exercise read_pack_entry (all types + OFS_DELTA) and resolve_prefix on packed objects!
        let _ = std::process::Command::new("git")
            .args(["gc", "--quiet"])
            .current_dir(&clean_repo)
            .output();
        for cmd in [
            &["show", "v2.0"][..],
            &["show", "HEAD"],
            &["show", "HEAD^{tree}"],
            &["show", "HEAD:hunks.txt"],
            &["log", "-n", "3", "--oneline"],
            &["diff", "HEAD~2", "HEAD"],
            &["rev-parse", "v2.0^{commit}"],
            &["ls-files"],
            &["ls-files", "-z"],
            &["ls-files", "-s"],
            &["ls-files", "--stage", "-z"],
            &["ls-files", "--cached"],
            &["ls-files", "--others", "--exclude-standard"],
            &["ls-files", "--", "sub"],
        ] {
            let _ = run_clean(cmd);
        }
        // ls-files from subdirectory (exercises !entry.path.starts_with(pref_bytes))
        let _ = dispatch("ls-files", &sv(&["-s"]), &clean_repo.join("sub"), &env_view);
        // status -sb with matching upstream tracking branch (branch.main.remote = . and origin)
        let _ = std::process::Command::new("git")
            .args(["branch", "track-local", "HEAD"])
            .current_dir(&clean_repo)
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "branch.main.remote", "."])
            .current_dir(&clean_repo)
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "branch.main.merge", "refs/heads/track-local"])
            .current_dir(&clean_repo)
            .output();
        let _ = run_clean(&["status", "-sb"]);
        let _ = std::process::Command::new("git")
            .args(["config", "branch.main.remote", "origin"])
            .current_dir(&clean_repo)
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "branch.main.merge", "refs/heads/main"])
            .current_dir(&clean_repo)
            .output();
        let _ = run_clean(&["push", "--force", "origin", "main"]);
        let _ = run_clean(&["fetch", "origin"]);
        let _ = run_clean(&["status", "-sb"]);

        // Pass 17: surgical win=TEST coverage for cmd_diff, cmd_grep, cmd_worktree_add/remove
        for cmd in [
            &["diff", "--cached", "HEAD~1", "HEAD"][..],
            &["diff", "--cached", "HEAD~1"],
            &["diff", "--staged", "--name-only"],
            &["diff", "HEAD~1", "HEAD", "--", "hunks.txt"],
            &["diff", "HEAD~1..HEAD", "--name-only"],
            &["diff", "HEAD~1..HEAD", "--name-status"],
            &["grep", "--basic-regexp", "LINE"],
            &["grep", "-G", "LINE"],
            &["grep", ""],
            &["grep", "-Fi", "caf\u{00e9}"],
            &["grep", "LINE", "hunks.txt"],
        ] {
            let _ = run_clean(cmd);
        }
        // cmd_grep from subdirectory + cmd_diff --cached on unborn repo
        let _ = dispatch("grep", &sv(&["from"]), &clean_repo.join("sub"), &env_view);
        let _ = dispatch("diff", &sv(&["--cached"]), &unborn_dir, &env_view);

        // Dedicated symlink-free repo for cmd_worktree_add & cmd_worktree_remove full branch coverage
        let wt_base = tmp.join("wt_base_repo");
        let _ = std::process::Command::new("git")
            .args(["init", "-b", "main", wt_base.to_str().unwrap()])
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "W"])
            .current_dir(&wt_base)
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "w@e"])
            .current_dir(&wt_base)
            .output();
        std::fs::write(wt_base.join("a.txt"), "hello\n").unwrap();
        let run_wt = |args: &[&str]| dispatch(args[0], &sv(&args[1..]), &wt_base, &env_view);
        assert_eq!(run_wt(&["add", "a.txt"]).unwrap().status, 0);
        assert_eq!(run_wt(&["commit", "-m", "init"]).unwrap().status, 0);
        // Validation fallbacks in cmd_worktree_add
        assert!(run_wt(&["worktree", "add", "-b", "a", "-b", "b", "../w"]).is_none());
        assert!(run_wt(&["worktree", "add", "-b", "a", "../w1", "../w2"]).is_none());
        assert!(run_wt(&["worktree", "add", "-b", "bad..br", "../w"]).is_none());
        assert!(run_wt(&["worktree", "add", "-b", "new-br", wt_base.to_str().unwrap()]).is_none());
        // -q -b + basename collision suffix + existing branch + locked/untracked/staged/main worktree remove
        let s1 = tmp.join("wt_s1/same");
        let s2 = tmp.join("wt_s2/same");
        std::fs::create_dir_all(tmp.join("wt_s1")).unwrap();
        std::fs::create_dir_all(tmp.join("wt_s2")).unwrap();
        assert_eq!(
            run_wt(&["worktree", "add", "-q", "-b", "br1", s1.to_str().unwrap()])
                .unwrap()
                .status,
            0
        );
        assert_eq!(
            run_wt(&["worktree", "add", "-b", "br2", s2.to_str().unwrap()])
                .unwrap()
                .status,
            0
        );
        // Cannot remove main worktree
        assert!(run_wt(&["worktree", "remove", wt_base.to_str().unwrap()]).is_none());
        // Untracked file inside s1 -> remove returns None
        std::fs::write(s1.join("untracked.txt"), "u\n").unwrap();
        assert!(run_wt(&["worktree", "remove", s1.to_str().unwrap()]).is_none());
        std::fs::remove_file(s1.join("untracked.txt")).unwrap();
        // Locked worktree -> remove returns None
        let lock_file = wt_base.join(".git/worktrees/same/locked");
        if lock_file.parent().unwrap().exists() {
            std::fs::write(&lock_file, "locked\n").unwrap();
            assert!(run_wt(&["worktree", "remove", s1.to_str().unwrap()]).is_none());
            std::fs::remove_file(&lock_file).unwrap();
        }
        // Clean remove s1 and s2
        assert_eq!(
            run_wt(&["worktree", "remove", s1.to_str().unwrap()])
                .unwrap()
                .status,
            0
        );
        assert_eq!(
            run_wt(&["worktree", "remove", s2.to_str().unwrap()])
                .unwrap()
                .status,
            0
        );
        // Add existing branch br1 (non-creating path L1445-1449) then remove
        let s3 = tmp.join("wt_s3");
        assert_eq!(
            run_wt(&["worktree", "add", s3.to_str().unwrap(), "br1"])
                .unwrap()
                .status,
            0
        );
        assert_eq!(
            run_wt(&["worktree", "remove", s3.to_str().unwrap()])
                .unwrap()
                .status,
            0
        );
        // Commit .gitattributes in wt_base -> worktree add bails out (L1477-1485)
        std::fs::write(wt_base.join(".gitattributes"), "*.txt text\n").unwrap();
        let _ = std::process::Command::new("git")
            .args(["add", ".gitattributes"])
            .current_dir(&wt_base)
            .output();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "add gitattributes"])
            .current_dir(&wt_base)
            .output();
        assert!(run_wt(&[
            "worktree",
            "add",
            "-b",
            "br-attr",
            tmp.join("wt_attr").to_str().unwrap()
        ])
        .is_none());

        // Pass 18: resolve_rev suffix/peel edge cases, emit_unified_diff pure-mode/CRLF/ambiguous-shift,
        // and switch_existing_branch quiet/conflict/untracked-collision/in-progress fallbacks
        let clean_git = GitRepo::discover(&clean_repo, &env_view).unwrap().unwrap();
        assert!(clean_git.store.resolve_rev("HEAD~").unwrap().is_some());
        assert_eq!(clean_git.store.resolve_rev("HEAD~99").unwrap(), None);
        assert!(clean_git.store.resolve_rev("HEAD^0").unwrap().is_some());
        assert_eq!(clean_git.store.resolve_rev("HEAD^{tree}^0").unwrap(), None);
        assert_eq!(
            clean_git.store.resolve_rev("HEAD^{tree}^{commit}").unwrap(),
            None
        );
        assert_eq!(clean_git.store.resolve_rev("HEAD^{blob}").unwrap(), None);
        assert!(clean_git.store.resolve_rev("HEAD^{bogus}").is_err());
        assert!(clean_git.store.resolve_rev("HEAD^{unclosed").is_err());
        assert_eq!(
            clean_git
                .store
                .resolve_rev("nonexistent_rev:a.txt")
                .unwrap(),
            None
        );

        // emit_unified_diff: pure mode change, CRLF fallback, and ambiguous-shift fallback
        let diff_repo = tmp.join("diff_edge_repo");
        let _ = std::process::Command::new("git")
            .args(["init", "-b", "main", diff_repo.to_str().unwrap()])
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "D"])
            .current_dir(&diff_repo)
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "d@e"])
            .current_dir(&diff_repo)
            .output();
        let run_d = |args: &[&str]| dispatch(args[0], &sv(&args[1..]), &diff_repo, &env_view);
        std::fs::write(diff_repo.join("mode.sh"), "#!/bin/sh\necho hi\n").unwrap();
        std::fs::write(diff_repo.join("shift.txt"), "a\n\nb\n").unwrap();
        std::fs::write(diff_repo.join("crlf.txt"), "one\r\ntwo\r\n").unwrap();
        assert_eq!(
            run_d(&["add", "mode.sh", "shift.txt", "crlf.txt"])
                .unwrap()
                .status,
            0
        );
        assert_eq!(run_d(&["commit", "-q", "-m", "init"]).unwrap().status, 0);
        // 1. Pure mode change (content identical)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(diff_repo.join("mode.sh"))
                .unwrap()
                .permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(diff_repo.join("mode.sh"), p).unwrap();
        }
        let _ = run_d(&["diff", "mode.sh"]);
        // 2. CRLF fallback
        std::fs::write(diff_repo.join("crlf.txt"), "one\r\nTHREE\r\n").unwrap();
        assert!(run_d(&["diff", "crlf.txt"]).is_none());
        // 3. Ambiguous shift fallback (duplicate blank line)
        std::fs::write(diff_repo.join("shift.txt"), "a\n\n\nb\n").unwrap();
        let _ = run_d(&["diff", "shift.txt"]);

        // switch_existing_branch edge cases in diff_repo
        let _ = run_d(&["add", "mode.sh", "shift.txt", "crlf.txt"]);
        let _ = run_d(&["commit", "-q", "-m", "clean"]);
        assert_eq!(run_d(&["switch", "-q", "main"]).unwrap().status, 0);
        assert!(run_d(&["switch", "bad..br"]).is_none());
        assert_eq!(run_d(&["switch", "-c", "other"]).unwrap().status, 0);
        std::fs::write(diff_repo.join("only_other.txt"), "o\n").unwrap();
        let _ = run_d(&["add", "only_other.txt"]);
        let _ = run_d(&["commit", "-m", "other file"]);
        assert_eq!(run_d(&["switch", "main"]).unwrap().status, 0);
        // Untracked file colliding with only_other.txt on target branch -> fallback None
        std::fs::write(diff_repo.join("only_other.txt"), "collide\n").unwrap();
        assert!(run_d(&["switch", "other"]).is_none());
        std::fs::remove_file(diff_repo.join("only_other.txt")).unwrap();
        // Dirty tracked file -> fallback None
        std::fs::write(diff_repo.join("shift.txt"), "dirty\n").unwrap();
        assert!(run_d(&["switch", "other"]).is_none());
        // Staged file -> fallback None
        let _ = run_d(&["add", "shift.txt"]);
        assert!(run_d(&["switch", "other"]).is_none());
        // MERGE_HEAD in-progress -> fallback None
        std::fs::write(
            diff_repo.join(".git/MERGE_HEAD"),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        assert!(run_d(&["switch", "other"]).is_none());
        std::fs::remove_file(diff_repo.join(".git/MERGE_HEAD")).unwrap();
        // rev-parse --is-inside-git-dir when cwd == .git
        let _ = dispatch(
            "rev-parse",
            &sv(&["--is-inside-git-dir"]),
            &repo_dir.join(".git"),
            &env_view,
        );
        // Untracked nested git repo + no-newline-at-EOF diff
        std::fs::create_dir_all(repo_dir.join("nested_repo/.git")).unwrap();
        std::fs::write(
            repo_dir.join("nested_repo/.git/HEAD"),
            "ref: refs/heads/main\n",
        )
        .unwrap();
        std::fs::write(repo_dir.join("src/nonl.txt"), "first line no newline").unwrap();
        let _ = std::process::Command::new("git")
            .args(["add", "src/nonl.txt"])
            .current_dir(&repo_dir)
            .output();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "add nonl"])
            .current_dir(&repo_dir)
            .output();
        std::fs::write(repo_dir.join("src/nonl.txt"), "changed line no newline").unwrap();
        let _ = run(&["status", "--porcelain"]);
        let _ = run(&["diff"]);
        // try_run_git global flags: -C <dir>, --git-dir=<dir>, --work-tree=<dir>
        let _ = try_run_git(
            &sv(&["git", "-C", repo_dir.to_str().unwrap(), "rev-parse", "HEAD"]),
            tmp.to_str().unwrap(),
            &[],
            &temp_env,
        );
        let _ = try_run_git(
            &sv(&[
                "git",
                &format!("--git-dir={}", repo_dir.join(".git").display()),
                &format!("--work-tree={}", repo_dir.display()),
                "status",
                "--porcelain",
            ]),
            tmp.to_str().unwrap(),
            &[],
            &temp_env,
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
