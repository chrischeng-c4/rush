//! Issue 014: Differential parity test suite for in-process `git` read commands.
//!
//! Builds synthetic temporary Git repositories (>= 250 files, unicode filenames,
//! binary files, CRLF files, renames, submodules, `.gitattributes`, `.gitconfig`,
//! `.git/index.lock`, packfiles + `packed-refs`, index v4, linked worktree) and
//! compares `stdout`, `stderr`, and exit status of `rush` (in-process) against
//! real `git` (`RUSH_EXTERNAL=1`) in both `LC_ALL=C` and `LC_ALL=en_US.UTF-8`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{run_in, RUSH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rush-git-parity-{}-{tag}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn git_cmd(dir: &Path, args: &[&str]) {
    let out = common::command("/usr/bin/git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Rush Test")
        .env("GIT_AUTHOR_EMAIL", "test@rush.local")
        .env("GIT_COMMITTER_NAME", "Rush Test")
        .env("GIT_COMMITTER_EMAIL", "test@rush.local")
        .env("GIT_AUTHOR_DATE", "1734150000 +0800")
        .env("GIT_COMMITTER_DATE", "1734150000 +0800")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn git_cmd_with_date(dir: &Path, args: &[&str], date: &str) {
    let out = common::command("/usr/bin/git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Rush Test")
        .env("GIT_AUTHOR_EMAIL", "test@rush.local")
        .env("GIT_COMMITTER_NAME", "Rush Test")
        .env("GIT_COMMITTER_EMAIL", "test@rush.local")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Compare in-process `rush` against external `git` (`RUSH_EXTERNAL=1`) in both
/// `LC_ALL=C` and `LC_ALL=en_US.UTF-8`.
/// When `strict_inproc` is true, also enforces `RUSH_TOOL_STRICT=1` so any
/// accidental fallback fails the test immediately.
fn assert_git_parity(dir: &Path, script: &str, extra_env: &[(&str, &str)], strict_inproc: bool) {
    for locale in ["C", "en_US.UTF-8"] {
        let mut env_in = vec![
            ("LC_ALL", locale),
            ("LANG", locale),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ];
        if strict_inproc {
            env_in.push(("RUSH_TOOL_STRICT", "1"));
        }
        env_in.extend_from_slice(extra_env);

        let mut env_ext = vec![
            ("LC_ALL", locale),
            ("LANG", locale),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("RUSH_EXTERNAL", "1"),
        ];
        env_ext.extend_from_slice(extra_env);

        let inproc = run_in(dir, RUSH, &["-c", script], None, &env_in);
        let ext = run_in(dir, RUSH, &["-c", script], None, &env_ext);

        if strict_inproc {
            assert!(
                !inproc.stderr.contains("not an in-process form"),
                "[{locale}] expected `{script}` to run in-process, but fell back! stderr={:?}",
                inproc.stderr
            );
        }
        assert_eq!(
            inproc.code, ext.code,
            "[{locale}] exit code mismatch for `{script}`\n  inproc stderr: {:?}\n  ext    stderr: {:?}",
            inproc.stderr, ext.stderr
        );
        assert_eq!(
            inproc.stdout, ext.stdout,
            "[{locale}] stdout mismatch for `{script}`"
        );
        assert_eq!(
            inproc.stderr, ext.stderr,
            "[{locale}] stderr mismatch for `{script}`"
        );
    }
}

/// Verify that an unproven / hazardous form falls back cleanly (triggers exit 125
/// under `RUSH_TOOL_STRICT=1`, and matches real `git` when strict mode is off).
fn assert_git_fallback_parity(dir: &Path, script: &str, extra_env: &[(&str, &str)]) {
    // 1. Strict mode proves it chose fallback (did not falsely handle in-process).
    let mut env_strict = vec![
        ("LC_ALL", "C"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("RUSH_TOOL_STRICT", "1"),
    ];
    env_strict.extend_from_slice(extra_env);
    let strict_out = run_in(dir, RUSH, &["-c", script], None, &env_strict);
    assert_eq!(
        strict_out.code, 125,
        "expected fallback (exit 125 under RUSH_TOOL_STRICT=1) for `{script}`, got code={} stdout={:?} stderr={:?}",
        strict_out.code, strict_out.stdout, strict_out.stderr
    );
    assert!(
        strict_out
            .stderr
            .contains("rush: git: not an in-process form"),
        "expected strict fallback message for `{script}`, got {:?}",
        strict_out.stderr
    );

    // 2. Normal mode transparently runs real git with exact parity in both locales.
    assert_git_parity(dir, script, extra_env, false);
}

/// Build the comprehensive synthetic repository (>= 250 files, unicode filenames,
/// binary file, CRLF file, submodule, commit history with rename and merge,
/// loose + packed objects).
fn build_synthetic_repo(root: &Path) -> PathBuf {
    // Create a local submodule repository first.
    let sub_origin = root.join("sub_origin");
    fs::create_dir_all(&sub_origin).unwrap();
    git_cmd(&sub_origin, &["init", "-q", "-b", "main"]);
    fs::write(sub_origin.join("sub.txt"), "hello from submodule\n").unwrap();
    git_cmd(&sub_origin, &["add", "sub.txt"]);
    git_cmd(&sub_origin, &["commit", "-q", "-m", "init submodule"]);

    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_cmd(&repo, &["init", "-q", "-b", "main"]);

    // 1. >= 250 files across subdirectories
    for d in 0..5 {
        let sub = repo.join(format!("pkg/mod_{d:02}"));
        fs::create_dir_all(&sub).unwrap();
        for f in 0..52 {
            let p = sub.join(format!("file_{f:03}.txt"));
            fs::write(
                &p,
                format!("module {d} file {f}\nneedle_marker_{d}_{f}\ncommon_token alpha\n"),
            )
            .unwrap();
        }
    }

    // 2. Source file with function header for unified diff tests
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn compute(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 2;\n    let c = b + 3;\n    let d = c + 4;\n    let e = d + 5;\n    e\n}\n",
    )
    .unwrap();

    // 3. Unicode filenames
    fs::write(
        repo.join("café.txt"),
        "bonjour café\ncommon_token unicode\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join("日本語")).unwrap();
    fs::write(repo.join("日本語/檔案.txt"), "內容第一行\nneedle_unicode\n").unwrap();

    // 4. Binary file
    fs::write(
        repo.join("assets.bin"),
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRbinary_payload\x00\xff",
    )
    .unwrap();

    // 5. CRLF file
    fs::write(
        repo.join("windows.txt"),
        b"line one\r\nline two\r\nline three\r\n",
    )
    .unwrap();

    // 6. File to be renamed in a later commit
    fs::write(
        repo.join("old_name.txt"),
        "rename line 1\nrename line 2\nrename line 3\nrename line 4\n",
    )
    .unwrap();

    // 7. `.gitignore`
    fs::write(repo.join(".gitignore"), "*.ignored\nignored_dir/\n").unwrap();

    git_cmd(&repo, &["add", "."]);
    git_cmd_with_date(
        &repo,
        &["commit", "-q", "-m", "initial commit with 260+ files"],
        "1734150000 +0800",
    );

    // Add submodule
    git_cmd(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub_origin.to_str().unwrap(),
            "deps/submod",
        ],
    );
    git_cmd_with_date(
        &repo,
        &["commit", "-q", "-m", "add submodule deps/submod"],
        "1734150100 +0800",
    );

    // Create a feature branch, make a commit + rename commit, then merge with --no-ff
    git_cmd(&repo, &["checkout", "-q", "-b", "feature/demo"]);
    git_cmd(&repo, &["mv", "old_name.txt", "new_name.txt"]);
    git_cmd_with_date(
        &repo,
        &["commit", "-q", "-m", "rename old_name to new_name"],
        "1734150200 +0800",
    );
    fs::write(
        repo.join("feature.txt"),
        "feature branch line 1\nfeature branch line 2\n",
    )
    .unwrap();
    git_cmd(&repo, &["add", "feature.txt"]);
    git_cmd_with_date(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "add feature file\n\nDetailed commit body paragraph.",
        ],
        "1734150300 +0800",
    );

    git_cmd(&repo, &["checkout", "-q", "main"]);
    fs::write(repo.join("main_side.txt"), "main branch edit\n").unwrap();
    git_cmd(&repo, &["add", "main_side.txt"]);
    git_cmd_with_date(
        &repo,
        &["commit", "-q", "-m", "update on main branch"],
        "1734150400 +0800",
    );

    git_cmd_with_date(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "feature/demo",
            "-m",
            "Merge branch 'feature/demo'",
        ],
        "1734150500 +0800",
    );

    // Add a clean single-file text edit commit at HEAD so `git show --stat HEAD` is non-merge.
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn compute(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 2;\n    let c = b + 3;\n    let d = c + 40;\n    let e = d + 5;\n    e\n}\n",
    )
    .unwrap();
    git_cmd(&repo, &["add", "src/lib.rs"]);
    git_cmd_with_date(
        &repo,
        &["commit", "-q", "-m", "tune compute constant"],
        "1734150600 +0800",
    );

    // Create a tag for rev-parse & log tests
    git_cmd(&repo, &["tag", "v0.1"]);

    // Pack some objects and refs so both packed (.idx v2 + .pack + OFS_DELTA + packed-refs)
    // and loose objects are exercised!
    git_cmd(&repo, &["repack", "-a", "-d", "-q"]);
    git_cmd(&repo, &["pack-refs", "--all"]);

    // Add one more loose commit on top of the packfile
    fs::write(
        repo.join("loose_note.txt"),
        "created after repack\ncommon_token loose\n",
    )
    .unwrap();
    git_cmd(&repo, &["add", "loose_note.txt"]);
    git_cmd_with_date(
        &repo,
        &["commit", "-q", "-m", "add loose note after pack"],
        "1734150700 +0800",
    );

    repo
}

#[test]
fn git_read_core_commands_parity_both_locales_and_strict() {
    let tmp = TempDir::new("core");
    let repo = build_synthetic_repo(&tmp.path);

    // Prepare clean text working-tree modification + untracked + ignored files
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn compute(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 2;\n    let c = b + 3;\n    let d = c + 400;\n    let e = d + 5;\n    e\n}\n",
    )
    .unwrap();
    fs::write(repo.join("untracked_top.txt"), "new untracked\n").unwrap();
    fs::create_dir_all(repo.join("untracked_sub")).unwrap();
    fs::write(repo.join("untracked_sub/inside.txt"), "hello\n").unwrap();
    fs::write(repo.join("skip.ignored"), "ignored\n").unwrap();
    fs::create_dir_all(repo.join("ignored_dir")).unwrap();
    fs::write(repo.join("ignored_dir/secret.txt"), "ignored\n").unwrap();

    // 1. rev-parse
    for cmd in [
        "git rev-parse HEAD",
        "git rev-parse HEAD~1",
        "git rev-parse HEAD^",
        "git rev-parse v0.1",
        "git rev-parse --short HEAD",
        "git rev-parse --short=10 HEAD",
        "git rev-parse --show-toplevel",
        "git rev-parse --git-dir",
        "git rev-parse --git-common-dir",
        "git rev-parse --is-inside-work-tree",
        "git rev-parse --is-bare-repository",
        "git rev-parse --abbrev-ref HEAD",
        "git rev-parse --verify HEAD",
        "git rev-parse --verify -q HEAD",
        "git rev-parse --verify -q does_not_exist_ref",
        "git rev-parse --show-toplevel --git-dir --git-common-dir --is-inside-work-tree --is-bare-repository",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // 2. ls-files
    for cmd in [
        "git ls-files",
        "git ls-files --cached",
        "git ls-files --stage",
        "git ls-files -z",
        "git ls-files -- src",
        "git ls-files -- pkg/mod_02",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // 3. ls-tree
    for cmd in [
        "git ls-tree HEAD",
        "git ls-tree --name-only HEAD",
        "git ls-tree -r HEAD",
        "git ls-tree -r --name-only HEAD",
        "git ls-tree -r -t HEAD",
        "git ls-tree -r -l HEAD",
        "git ls-tree HEAD src",
        "git ls-tree HEAD src/",
        "git ls-tree -r HEAD pkg/mod_01",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // 4. branch (read-only)
    for cmd in [
        "git branch",
        "git branch --show-current",
        "git branch --list",
        "git branch -a",
        "git branch -r",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // 5. status
    for cmd in [
        "git status --short",
        "git status -s",
        "git status --porcelain",
        "git status --porcelain=v1",
        "git status -sb",
        "git status --short --branch",
        "git status -s -uno",
        "git status --porcelain --untracked-files=no",
        "git status -s --untracked-files=all",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // 6. show
    for cmd in [
        "git show HEAD:src/lib.rs",
        "git show HEAD:café.txt",
        "git show HEAD:assets.bin",
        "git show --stat HEAD",
        "git show --stat HEAD~1",
        "git show --name-only HEAD",
        "git show --no-patch --format='%H %h %an <%ae> %at %ad %ai %aI %as %s' HEAD",
        "git show --no-patch --format='%H%n%P%n%s%n%b' feature/demo",
        "git show -s --pretty=oneline HEAD",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // 7. diff (clean text)
    for cmd in [
        "git diff --name-only",
        "git diff --name-status",
        "git diff --stat",
        "git diff",
        "git diff -- src/lib.rs",
        "git diff HEAD~1 HEAD --name-only",
        "git diff HEAD~1 HEAD --name-status",
        "git diff HEAD~1 HEAD --stat",
        "git diff HEAD~1 HEAD",
        "git diff HEAD~1..HEAD --stat",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // 8. log
    for cmd in [
        "git log --oneline",
        "git log --oneline -3",
        "git log --oneline -n 4",
        "git log --no-merges --oneline",
        "git log --oneline main~3..main",
        "git log --format='%H %h %an %ae %at %ad %ai %aI %as %s' -5",
        "git log --pretty=short -3",
        "git log --pretty=full -3",
        "git log --pretty=fuller -3",
        "git log -2",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // 9. grep
    for cmd in [
        "git grep needle_marker_2_10",
        "git grep -n common_token",
        "git grep -l common_token",
        "git grep -i NEEDLE_MARKER_0_0",
        "git grep -F 'needle_marker_3_25'",
        "git grep -E 'needle_marker_(1|2)_0'",
        "git grep -n common_token -- pkg/mod_00",
        "git grep -c common_token -- pkg/mod_00",
        "git grep -h needle_marker_0_1",
        "git grep no_such_pattern_anywhere_xyz",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // Subdirectory parity (prefix handling!)
    let subdir = repo.join("pkg/mod_00");
    for cmd in [
        "git rev-parse --show-toplevel --git-dir --git-common-dir",
        "git ls-files",
        "git ls-tree --name-only HEAD",
        "git status --short",
        "git status --porcelain",
        "git grep -n needle_marker_0_5",
    ] {
        assert_git_parity(&subdir, cmd, &[], true);
    }
}

#[test]
fn git_index_lock_parity_status_diff_log() {
    let tmp = TempDir::new("index-lock");
    let repo = build_synthetic_repo(&tmp.path);

    // Edit one tracked file so status and diff are non-empty.
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn compute(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 2;\n    let c = b + 3;\n    let d = c + 999;\n    let e = d + 5;\n    e\n}\n",
    )
    .unwrap();

    // Without `.git/index.lock`
    for cmd in [
        "git status --short",
        "git status --porcelain",
        "git diff --stat",
        "git diff",
        "git log --oneline -5",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // With `.git/index.lock` present
    let lock_path = repo.join(".git/index.lock");
    fs::write(&lock_path, b"locked").unwrap();

    for cmd in [
        "git status --short",
        "git status --porcelain",
        "git diff --stat",
        "git diff",
        "git log --oneline -5",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    let _ = fs::remove_file(&lock_path);
}

#[test]
fn git_index_v4_and_worktree_parity() {
    let tmp = TempDir::new("v4-worktree");
    let repo = build_synthetic_repo(&tmp.path);

    // Upgrade index to version 4 (prefix-compressed paths)
    git_cmd(&repo, &["update-index", "--index-version", "4"]);
    for cmd in [
        "git ls-files",
        "git ls-files --stage",
        "git status --short",
        "git diff --name-only",
        "git grep -l needle_marker_4_50",
    ] {
        assert_git_parity(&repo, cmd, &[], true);
    }

    // Create a linked worktree (`.git` file)
    let wt = tmp.path.join("linked_wt");
    git_cmd(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            wt.to_str().unwrap(),
            "feature/demo",
        ],
    );
    for cmd in [
        "git rev-parse HEAD --show-toplevel --git-dir --git-common-dir --is-inside-work-tree",
        "git branch",
        "git branch --show-current",
        "git status -sb",
        "git log --oneline -3",
    ] {
        assert_git_parity(&wt, cmd, &[], true);
    }
    // Also verify `+ ` worktree branch marker in main repo `git branch`
    assert_git_parity(&repo, "git branch", &[], true);
}

#[test]
fn git_fallbacks_for_attributes_config_binary_crlf_rename_signature() {
    let tmp = TempDir::new("fallbacks");
    let repo = build_synthetic_repo(&tmp.path);

    // 1. Binary diff fallback
    fs::write(
        repo.join("assets.bin"),
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRchanged_binary\x00\xfe",
    )
    .unwrap();
    assert_git_fallback_parity(&repo, "git diff -- assets.bin", &[]);
    assert_git_fallback_parity(&repo, "git diff --stat -- assets.bin", &[]);
    git_cmd(&repo, &["checkout", "-q", "--", "assets.bin"]);

    // 2. CRLF diff fallback
    fs::write(
        repo.join("windows.txt"),
        b"line one\r\nline TWO\r\nline three\r\n",
    )
    .unwrap();
    assert_git_fallback_parity(&repo, "git diff -- windows.txt", &[]);
    assert_git_fallback_parity(&repo, "git diff --stat -- windows.txt", &[]);
    git_cmd(&repo, &["checkout", "-q", "--", "windows.txt"]);

    // 3. Staged rename fallback (`status --short` and `diff --cached --name-status`)
    git_cmd(&repo, &["mv", "new_name.txt", "renamed_again.txt"]);
    assert_git_fallback_parity(&repo, "git status --short", &[]);
    assert_git_fallback_parity(&repo, "git diff --cached --name-status", &[]);
    git_cmd(&repo, &["mv", "renamed_again.txt", "new_name.txt"]);

    // 4. `log --show-signature` fallback
    assert_git_fallback_parity(&repo, "git log --show-signature -2", &[]);

    // 5. Unknown `GIT_*` env var fallback
    assert_git_fallback_parity(&repo, "git rev-parse HEAD", &[("GIT_NAMESPACE", "foo")]);

    // 6. `.gitattributes` (eol, diff driver, textconv) fallback for status/diff
    fs::write(
        repo.join(".gitattributes"),
        "*.txt eol=lf\n*.bin diff=mybin\n",
    )
    .unwrap();
    assert_git_fallback_parity(&repo, "git status --short", &[]);
    assert_git_fallback_parity(&repo, "git diff --stat", &[]);
    // Note: `rev-parse` is NOT affected by `.gitattributes` and still runs in-process!
    assert_git_parity(&repo, "git rev-parse HEAD", &[], true);
    fs::remove_file(repo.join(".gitattributes")).unwrap();

    // 7. `.gitconfig` hazards: `core.quotePath=false`, `color.ui=always`, `diff.*`,
    //    `log.showSignature=true`, `core.fsmonitor`, `include`
    let bad_cfg = tmp.path.join("bad.gitconfig");

    fs::write(&bad_cfg, "[core]\n\tquotePath = false\n").unwrap();
    assert_git_fallback_parity(
        &repo,
        "git ls-files",
        &[("GIT_CONFIG_GLOBAL", bad_cfg.to_str().unwrap())],
    );

    fs::write(&bad_cfg, "[color]\n\tui = always\n").unwrap();
    assert_git_fallback_parity(
        &repo,
        "git branch",
        &[("GIT_CONFIG_GLOBAL", bad_cfg.to_str().unwrap())],
    );

    fs::write(&bad_cfg, "[diff]\n\tnoprefix = true\n").unwrap();
    assert_git_fallback_parity(
        &repo,
        "git diff --stat",
        &[("GIT_CONFIG_GLOBAL", bad_cfg.to_str().unwrap())],
    );

    fs::write(&bad_cfg, "[log]\n\tshowSignature = true\n").unwrap();
    assert_git_fallback_parity(
        &repo,
        "git log --oneline -3",
        &[("GIT_CONFIG_GLOBAL", bad_cfg.to_str().unwrap())],
    );

    fs::write(&bad_cfg, "[core]\n\tfsmonitor = true\n").unwrap();
    assert_git_fallback_parity(
        &repo,
        "git status --short",
        &[("GIT_CONFIG_GLOBAL", bad_cfg.to_str().unwrap())],
    );

    let inc_target = tmp.path.join("extra.gitconfig");
    fs::write(&inc_target, "[user]\n\tname = Inc\n").unwrap();
    fs::write(
        &bad_cfg,
        format!("[include]\n\tpath = {}\n", inc_target.display()),
    )
    .unwrap();
    assert_git_fallback_parity(
        &repo,
        "git rev-parse HEAD",
        &[("GIT_CONFIG_GLOBAL", bad_cfg.to_str().unwrap())],
    );
}

#[cfg(target_os = "macos")]
#[test]
fn rush_binary_links_only_libsystem_no_static_libz() {
    let out = common::command("otool")
        .args(["-L", RUSH])
        .output()
        .expect("run otool -L");
    assert!(out.status.success(), "otool -L failed");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let libs: Vec<&str> = stdout
        .lines()
        .skip(1)
        .map(|l| l.split_whitespace().next().unwrap_or(""))
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(
        libs,
        vec!["/usr/lib/libSystem.B.dylib"],
        "rush binary must only link /usr/lib/libSystem.B.dylib (libz must be dlopen'd), got: {libs:?}"
    );
}

#[test]
fn git_large_pipeline_does_not_deadlock() {
    let tmp = TempDir::new("large-pipe");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_cmd(&repo, &["init", "-b", "main"]);
    // >128KiB file exceeds the 64KiB pipe buffer; stage 0 must fork when Mode::NoWait.
    let mut large = String::with_capacity(150_000);
    for i in 0..3000 {
        large.push_str(&format!("line {i:04} of a large tracked blob payload\n"));
    }
    assert!(large.len() > 100_000);
    fs::write(repo.join("large.txt"), &large).unwrap();
    git_cmd(&repo, &["add", "large.txt"]);
    git_cmd(&repo, &["commit", "-m", "add large file"]);

    assert_git_parity(
        &repo,
        "git show HEAD:large.txt | head -n 1",
        &[("PATH", "/usr/bin:/bin")],
        true,
    );
    assert_git_parity(
        &repo,
        "git show HEAD:large.txt | wc -l",
        &[("PATH", "/usr/bin:/bin")],
        true,
    );
}

#[test]
fn git_exported_rush_external_bypasses_strict_error() {
    let tmp = TempDir::new("ext-export");
    let out = run_in(
        &tmp.path,
        RUSH,
        &["-c", "export RUSH_EXTERNAL=1; git --version"],
        None,
        &[("PATH", "/usr/bin:/bin"), ("RUSH_TOOL_STRICT", "1")],
    );
    assert_eq!(out.code, 0, "stderr={:?}", out.stderr);
    assert!(
        !out.stderr.contains("not an in-process form"),
        "unexpected strict error: {:?}",
        out.stderr
    );
    assert!(
        out.stdout.starts_with("git version "),
        "expected external git version, got: {:?}",
        out.stdout
    );
}

/// Small, equal and nearly full rows are where the rounding of a scaled graph shows.
fn stat_samples(max: usize) -> Vec<(usize, usize)> {
    let mut rows = vec![(max - max / 3, max / 3)];
    for total in [1, 2, 3, 5, 8, 11, 26, 50, max / 2, max - 7, max - 1, max] {
        let total = total.min(max);
        for ins in [
            0,
            1,
            total / 3,
            total / 2,
            total - total / 3,
            total - 1,
            total,
        ] {
            let ins = ins.min(total);
            if !rows.contains(&(ins, total - ins)) {
                rows.push((ins, total - ins));
            }
        }
    }
    rows
}

/// Issue 195: the scaled `+`/`-` graph of `--stat`, from the first scaled width on.
#[test]
fn git_diff_stat_graph_scales_like_git() {
    // the largest change, and the length of the longest name: it makes the graph narrower
    for (max, name_len) in [
        (66, 4),
        (67, 4),
        (68, 4),
        (100, 4),
        (151, 20),
        (400, 36),
        (1000, 4),
    ] {
        let tmp = TempDir::new("stat");
        let dir = &tmp.path;
        git_cmd(dir, &["init", "-q"]);
        let rows: Vec<(String, usize, usize)> = stat_samples(max)
            .into_iter()
            .enumerate()
            .map(|(i, (ins, del))| {
                let name = if i == 0 {
                    "m".repeat(name_len)
                } else {
                    format!("f{i:03}")
                };
                (name, ins, del)
            })
            .collect();
        let lines =
            |word: &str, n: usize| -> String { (0..n).map(|i| format!("{word} {i}\n")).collect() };
        // a COLUMNS of the developer changes the width that git uses
        let width = [("COLUMNS", "80")];
        // the removed lines are first and the added ones last, so git has one way to match them
        for (name, _, del) in &rows {
            fs::write(dir.join(name), lines("old", *del) + &lines("kept", 3)).unwrap();
        }
        git_cmd(dir, &["add", "."]);
        git_cmd(dir, &["commit", "-qm", "one"]);
        for (name, ins, _) in &rows {
            fs::write(dir.join(name), lines("kept", 3) + &lines("new", *ins)).unwrap();
        }
        git_cmd(dir, &["add", "."]);
        git_cmd(dir, &["commit", "-qm", "two"]);
        assert_git_parity(dir, "git diff --stat HEAD~1 HEAD", &width, true);
        assert_git_parity(dir, "git show --stat --format=%s HEAD", &width, true);
    }
}

/// Issue 195: the default length of a short id depends on the number of packed objects.
#[test]
fn git_default_abbreviation_grows_like_git() {
    for objects in [8191, 8192, 16383, 16384, 32768] {
        let tmp = TempDir::new("abbrev");
        let dir = &tmp.path;
        git_cmd(dir, &["init", "-q", "-b", "main"]);
        // one pack: the blobs, and a blob, a tree and a commit for each of two commits
        let mut stream = String::new();
        for i in 0..objects - 6 {
            let text = i.to_string();
            stream += &format!("blob\ndata {}\n{text}\n", text.len());
        }
        for text in ["x", "y"] {
            stream += &format!(
                "commit refs/heads/main\ncommitter t <t@t.invalid> 1734150000 +0000\n\
                 data 1\n{text}\nM 100644 inline f\ndata 1\n{text}\n\n"
            );
        }
        fs::write(dir.join("stream"), stream).unwrap();
        let out = common::command("/usr/bin/git")
            .args(["-c", "fastimport.unpackLimit=1", "fast-import", "--quiet"])
            .current_dir(dir)
            .stdin(fs::File::open(dir.join("stream")).unwrap())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let count = common::command("/usr/bin/git")
            .args(["count-objects", "-v"])
            .current_dir(dir)
            .output()
            .unwrap();
        let count = String::from_utf8_lossy(&count.stdout).into_owned();
        assert!(count.contains(&format!("in-pack: {objects}\n")), "{count}");
        for script in [
            "git log --oneline -2",
            "git rev-parse --short HEAD",
            "git diff HEAD~1 HEAD",
        ] {
            assert_git_parity(dir, script, &[], true);
        }
    }
}

/// Issue 195: loose objects do not make the short id longer.
#[test]
fn git_default_abbreviation_ignores_loose_objects() {
    let tmp = TempDir::new("loose");
    let dir = &tmp.path;
    git_cmd(dir, &["init", "-q"]);
    fs::write(dir.join("f"), "one\n").unwrap();
    git_cmd(dir, &["add", "."]);
    git_cmd(dir, &["commit", "-qm", "one"]);
    let loose = dir.join(".git/objects/17");
    fs::create_dir_all(&loose).unwrap();
    for i in 0..256 {
        fs::write(loose.join(format!("{i:038x}")), "").unwrap();
    }
    assert_git_parity(dir, "git log --oneline -1", &[], true);
}
