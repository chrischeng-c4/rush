//! Issue #328: System gitconfig selection for Apple git (2.54.0) and Homebrew git (2.49.0).
//!
//! Covers:
//! - Apple two-layer system config (`<dev>/usr/share/git-core/gitconfig` before primary system
//!   layer), via a relocatable symlink to the real Apple direct executable in a temp prefix
//! - `GIT_CONFIG_NOSYSTEM` (`1`/`2`/`-1` skip both layers; `""`/`0`/`false` do not; invalid -> 128)
//! - `GIT_CONFIG_SYSTEM` replacing only the primary layer (`""` and `/dev/null` keep Apple layer;
//!   missing/dangling do not error; unreadable/directory/invalid syntax preserve official diagnostics)
//! - `core.abbrev`, `insteadOf`, `pushInsteadOf`, multiple entry points, temporary `PATH`,
//!   explicit commands, `/usr/bin/git` shim with invalid `DEVELOPER_DIR` / unclear `SDKROOT`,
//!   `unset DEVELOPER_DIR`, and unconfirmed copied Homebrew binary fallback.

mod common;

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{code_or_signal, command, isolated, skipped, Out, RUSH};

const DATE: &str = "1734150000 +0800";

/// Atomically created temporary root; never pre-deletes existing directories.
struct TempRoot {
    path: PathBuf,
    restores: Vec<PathBuf>,
}

impl TempRoot {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir();
        for _ in 0..1000 {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("rush-sysgit-{}-{tag}-{n}", std::process::id()));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    let path = fs::canonicalize(&candidate).unwrap();
                    for sub in ["home", "xdg", "tmp", "trash", "daemon"] {
                        fs::create_dir(path.join(sub)).unwrap();
                    }
                    fs::set_permissions(path.join("daemon"), fs::Permissions::from_mode(0o700))
                        .unwrap();
                    return TempRoot {
                        path,
                        restores: Vec::new(),
                    };
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create temp root {}: {e}", candidate.display()),
            }
        }
        panic!("failed to allocate unique temp root for {tag}");
    }

    fn restore_mode_on_drop(&mut self, path: PathBuf) {
        self.restores.push(path);
    }

    fn run(
        &self,
        cwd: &Path,
        program: &Path,
        args: &[&str],
        path_env: &str,
        extra: &[(&str, &str)],
    ) -> Out {
        let mut cmd = command(program);
        isolated(&mut cmd);
        cmd.args(args)
            .current_dir(cwd)
            .env("HOME", self.path.join("home"))
            .env("XDG_CONFIG_HOME", self.path.join("xdg"))
            .env("TMPDIR", self.path.join("tmp"))
            .env("RUSH_TRASH_DIR", self.path.join("trash"))
            .env("RUSH_DAEMON_DIR", self.path.join("daemon"))
            .env("PATH", path_env)
            .env("PWD", cwd)
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "/usr/bin/false")
            .env("GIT_SSH_COMMAND", "/usr/bin/false")
            .env("GIT_AUTHOR_NAME", "Rush Test")
            .env("GIT_AUTHOR_EMAIL", "test@rush.local")
            .env("GIT_COMMITTER_NAME", "Rush Test")
            .env("GIT_COMMITTER_EMAIL", "test@rush.local")
            .env("GIT_AUTHOR_DATE", DATE)
            .env("GIT_COMMITTER_DATE", DATE)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for &(k, v) in extra {
            cmd.env(k, v);
        }
        let o = cmd.output().expect("spawn child");
        Out {
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            code: code_or_signal(o.status),
        }
    }

    fn git_ok(&self, cwd: &Path, git_bin: &Path, args: &[&str]) -> String {
        let out = self.run(
            cwd,
            git_bin,
            args,
            "/usr/bin:/bin",
            &[("GIT_CONFIG_NOSYSTEM", "1")],
        );
        assert_eq!(
            out.code,
            0,
            "{} {args:?} failed in {}:\nstdout={:?}\nstderr={:?}",
            git_bin.display(),
            cwd.display(),
            out.stdout,
            out.stderr
        );
        out.stdout
    }

    fn rush(&self, cwd: &Path, script: &str, path_env: &str, extra: &[(&str, &str)]) -> Out {
        self.run(cwd, Path::new(RUSH), &["-c", script], path_env, extra)
    }

    fn init_repo(&self, name: &str, git_bin: &Path) -> PathBuf {
        let dir = self.path.join(name);
        fs::create_dir_all(&dir).unwrap();
        self.git_ok(&dir, git_bin, &["init", "--template=", "-q", "-b", "main"]);
        fs::write(dir.join("a.txt"), "base\n").unwrap();
        self.git_ok(&dir, git_bin, &["add", "a.txt"]);
        self.git_ok(&dir, git_bin, &["commit", "-q", "-m", "base"]);
        dir
    }

    /// Creates one independent local work repo (`w`) and two local bare repos
    /// (`orig.git`, `rewritten.git`). `orig.git` has commit 1 (`base`); `w` is ahead by
    /// commit 2 (`more`); `rewritten.git` is empty.
    fn init_push_fixture(&self, slot: &str, git_bin: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let base = self.path.join(slot);
        let orig = base.join("orig.git");
        let rewritten = base.join("rewritten.git");
        let work = base.join("w");
        fs::create_dir_all(&orig).unwrap();
        fs::create_dir_all(&rewritten).unwrap();
        fs::create_dir_all(&work).unwrap();
        self.git_ok(
            &orig,
            git_bin,
            &["init", "--template=", "-q", "--bare", "-b", "main"],
        );
        self.git_ok(
            &rewritten,
            git_bin,
            &["init", "--template=", "-q", "--bare", "-b", "main"],
        );
        self.git_ok(&work, git_bin, &["init", "--template=", "-q", "-b", "main"]);
        fs::write(work.join("base.txt"), "base\n").unwrap();
        self.git_ok(&work, git_bin, &["add", "base.txt"]);
        self.git_ok(&work, git_bin, &["commit", "-q", "-m", "base"]);
        self.git_ok(&work, git_bin, &["remote", "add", "origin", "../orig.git"]);
        self.git_ok(&work, git_bin, &["push", "-q", "-u", "origin", "main"]);
        fs::write(work.join("more.txt"), "more\n").unwrap();
        self.git_ok(&work, git_bin, &["add", "more.txt"]);
        self.git_ok(&work, git_bin, &["commit", "-q", "-m", "more"]);
        (work, orig, rewritten)
    }

    /// Builds a synthetic relocatable Apple prefix `<root>/<name>/usr/{bin/{git,git-receive-pack},share/git-core/gitconfig}`.
    fn make_apple_prefix(&self, name: &str, real_direct_git: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let dev = self.path.join(name);
        let bin_dir = dev.join("usr/bin");
        let share_dir = dev.join("usr/share/git-core");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&share_dir).unwrap();
        symlink(real_direct_git, bin_dir.join("git")).unwrap();
        symlink(real_direct_git, bin_dir.join("git-receive-pack")).unwrap();
        let cfg = share_dir.join("gitconfig");
        (dev, bin_dir, cfg)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        for p in &self.restores {
            let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o700));
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn find_apple_direct_git() -> Option<PathBuf> {
    if !Path::new("/usr/bin/git").is_file() {
        return None;
    }
    let mut devs = Vec::new();
    if let Ok(link) = fs::read_link("/var/db/xcode_select_link") {
        let resolved = if link.is_absolute() {
            link
        } else {
            Path::new("/var/db").join(link)
        };
        devs.push(resolved);
    }
    if let Some(d) = std::env::var_os("DEVELOPER_DIR").filter(|v| !v.is_empty()) {
        devs.push(PathBuf::from(d));
    }
    devs.push(PathBuf::from("/Applications/Xcode.app/Contents/Developer"));
    devs.push(PathBuf::from("/Library/Developer/CommandLineTools"));
    devs.into_iter()
        .map(|d| d.join("usr/bin/git"))
        .find(|p| p.is_file())
}

fn find_homebrew_git() -> Option<PathBuf> {
    let arm = Path::new("/opt/homebrew/bin/git");
    if arm.is_file() {
        return Some(arm.to_path_buf());
    }
    let intel = Path::new("/usr/local/bin/git");
    if intel.is_file()
        && fs::read_link(intel)
            .ok()
            .is_some_and(|t| t.to_string_lossy().contains("Cellar/git/"))
    {
        return Some(intel.to_path_buf());
    }
    None
}

fn assert_parity(
    root: &TempRoot,
    cwd: &Path,
    script: &str,
    path_env: &str,
    extra: &[(&str, &str)],
) -> (Out, Out) {
    let got = root.rush(cwd, script, path_env, extra);
    let mut ext_env = extra.to_vec();
    ext_env.push(("RUSH_EXTERNAL", "1"));
    let ext = root.rush(cwd, script, path_env, &ext_env);
    assert_eq!(
        (got.code, got.stdout.as_str(), got.stderr.as_str()),
        (ext.code, ext.stdout.as_str(), ext.stderr.as_str()),
        "parity mismatch for `{script}` with extra={extra:?}"
    );
    (got, ext)
}

fn assert_strict_fallback(
    root: &TempRoot,
    cwd: &Path,
    script: &str,
    path_env: &str,
    extra: &[(&str, &str)],
) {
    let mut strict_env = extra.to_vec();
    strict_env.push(("RUSH_TOOL_STRICT", "1"));
    let out = root.rush(cwd, script, path_env, &strict_env);
    assert_eq!(
        out.code, 125,
        "expected strict fallback (125) for `{script}` extra={extra:?}, got code={} stdout={:?} stderr={:?}",
        out.code, out.stdout, out.stderr
    );
    assert!(
        out.stderr.contains("rush: git: not an in-process form"),
        "expected strict fallback stderr for `{script}`, got {:?}",
        out.stderr
    );
}

fn assert_strict_native_parity(
    root: &TempRoot,
    cwd: &Path,
    script: &str,
    path_env: &str,
    extra: &[(&str, &str)],
) -> Out {
    let mut strict_env = extra.to_vec();
    strict_env.push(("RUSH_TOOL_STRICT", "1"));
    let got = root.rush(cwd, script, path_env, &strict_env);
    assert!(
        !got.stderr.contains("not an in-process form"),
        "expected native execution under RUSH_TOOL_STRICT=1 for `{script}` extra={extra:?}, got code={} stdout={:?} stderr={:?}",
        got.code, got.stdout, got.stderr
    );
    let mut ext_env = extra.to_vec();
    ext_env.push(("RUSH_EXTERNAL", "1"));
    let ext = root.rush(cwd, script, path_env, &ext_env);
    assert_eq!(
        (got.code, got.stdout.as_str(), got.stderr.as_str()),
        (ext.code, ext.stdout.as_str(), ext.stderr.as_str()),
        "strict native parity mismatch for `{script}` with extra={extra:?}"
    );
    got
}

#[test]
fn benign_system_config_stays_native_under_strict_mode() {
    let apple = find_apple_direct_git();
    let brew = find_homebrew_git();
    if apple.is_none() {
        skipped("Apple /usr/bin/git or developer direct git binary is not installed");
    }
    if brew.is_none() {
        skipped("Homebrew git (/opt/homebrew/bin/git) is not installed");
    }

    if let Some(direct_git) = apple {
        let root = TempRoot::new("apple-benign-strict");
        let (_dev, bin_dir, apple_cfg) = root.make_apple_prefix("dev", &direct_git);
        fs::write(
            &apple_cfg,
            "[credential]\n\thelper = osxkeychain\n[user]\n\tname = Apple Benign\n",
        )
        .unwrap();
        let sys_cfg = root.path.join("apple-sys.cfg");
        fs::write(&sys_cfg, "[user]\n\temail = apple-sys@example.invalid\n").unwrap();
        let sys_s = sys_cfg.to_string_lossy().into_owned();
        let repo = root.init_repo("repo", &direct_git);
        let bin_s = bin_dir.to_string_lossy().into_owned();
        let path_env = format!("{bin_s}:/usr/bin:/bin");

        for sys in [sys_s.as_str(), "/dev/null", ""] {
            let env = [
                ("RUSH_TEST_STANDARD_DIR", bin_s.as_str()),
                ("GIT_CONFIG_SYSTEM", sys),
            ];
            for script in [
                "git rev-parse HEAD",
                "git rev-parse --short HEAD",
                "git status --porcelain",
            ] {
                let got = assert_strict_native_parity(&root, &repo, script, &path_env, &env);
                assert_eq!(got.code, 0, "apple sys={sys:?} script={script}");
            }
        }
    }

    if let Some(brew_git) = brew {
        let root = TempRoot::new("brew-benign-strict");
        let repo = root.init_repo("repo", &brew_git);
        let sys_cfg = root.path.join("brew-sys.cfg");
        fs::write(
            &sys_cfg,
            "[credential]\n\thelper = osxkeychain\n[user]\n\tname = Brew Benign\n",
        )
        .unwrap();
        let sys_s = sys_cfg.to_string_lossy().into_owned();
        let brew_dir = brew_git.parent().unwrap().to_string_lossy().into_owned();
        let path_brew = format!("{brew_dir}:/usr/bin:/bin");
        let brew_exe_s = brew_git.to_string_lossy().into_owned();
        let env = [("GIT_CONFIG_SYSTEM", sys_s.as_str())];

        for script in [
            "git rev-parse HEAD",
            "git rev-parse --short HEAD",
            "git status --porcelain",
        ] {
            let got = assert_strict_native_parity(&root, &repo, script, &path_brew, &env);
            assert_eq!(got.code, 0, "brew script={script}");
        }
        let explicit = format!("'{brew_exe_s}' rev-parse HEAD");
        let got = assert_strict_native_parity(&root, &repo, &explicit, "/usr/bin:/bin", &env);
        assert_eq!(got.code, 0, "brew explicit");
    }
}

#[test]
fn apple_builtin_layer_remote_allows_native_local_push() {
    let Some(direct_git) = find_apple_direct_git() else {
        skipped("Apple /usr/bin/git or developer direct git binary is not installed");
        return;
    };
    let root = TempRoot::new("apple-sys-remote-push");
    let (_dev, bin_dir, apple_cfg) = root.make_apple_prefix("dev", &direct_git);
    fs::write(&apple_cfg, "[remote \"sysbare\"]\n\turl = ../sysbare.git\n").unwrap();

    let init_pair = |slot: &str| {
        let base = root.path.join(slot);
        let bare = base.join("sysbare.git");
        let work = base.join("w");
        fs::create_dir_all(&bare).unwrap();
        fs::create_dir_all(&work).unwrap();
        root.git_ok(
            &bare,
            &direct_git,
            &["init", "--template=", "-q", "--bare", "-b", "main"],
        );
        root.git_ok(
            &work,
            &direct_git,
            &["init", "--template=", "-q", "-b", "main"],
        );
        fs::write(work.join("base.txt"), "base\n").unwrap();
        root.git_ok(&work, &direct_git, &["add", "base.txt"]);
        root.git_ok(&work, &direct_git, &["commit", "-q", "-m", "base"]);
        (work, bare)
    };

    let (w_rush, bare_r) = init_pair("rush");
    let (w_ext, bare_e) = init_pair("ext");
    let bin_s = bin_dir.to_string_lossy().into_owned();
    let path_env = format!("{bin_s}:/usr/bin:/bin");
    let base_env = [
        ("RUSH_TEST_STANDARD_DIR", bin_s.as_str()),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ];

    let got = root.rush(
        &w_rush,
        "git push sysbare main",
        &path_env,
        &[base_env[0], base_env[1], ("RUSH_TOOL_STRICT", "1")],
    );
    let ext = root.rush(
        &w_ext,
        "git push sysbare main",
        &path_env,
        &[base_env[0], base_env[1], ("RUSH_EXTERNAL", "1")],
    );
    assert_eq!(ext.code, 0, "ext stderr={:?}", ext.stderr);
    let refs_e = root.git_ok(&bare_e, &direct_git, &["for-each-ref"]);
    assert!(
        refs_e.contains("refs/heads/main"),
        "expected sysbare.git to receive refs/heads/main in official git, got {refs_e:?}"
    );
    assert!(
        !got.stderr.contains("not an in-process form"),
        "expected native push using Apple built-in remote, got code={} stdout={:?} stderr={:?}",
        got.code,
        got.stdout,
        got.stderr
    );
    assert_eq!(
        (got.code, got.stdout.as_str(), got.stderr.as_str()),
        (ext.code, ext.stdout.as_str(), ext.stderr.as_str())
    );
    assert_eq!(root.git_ok(&bare_r, &direct_git, &["for-each-ref"]), refs_e);
}

#[test]
fn apple_builtin_layer_affects_abbrev_and_override_precedence() {
    let Some(direct_git) = find_apple_direct_git() else {
        skipped("Apple /usr/bin/git or developer direct git binary is not installed");
        return;
    };
    let root = TempRoot::new("apple-abbrev");
    let (_dev, bin_dir, apple_cfg) = root.make_apple_prefix("dev", &direct_git);
    fs::write(&apple_cfg, "[core]\n\tabbrev = 12\n").unwrap();
    let repo = root.init_repo("repo", &direct_git);

    let bin_s = bin_dir.to_string_lossy().into_owned();
    let path_env = format!("{bin_s}:/usr/bin:/bin");
    let std_env = [("RUSH_TEST_STANDARD_DIR", bin_s.as_str())];

    // 1. Empty GIT_CONFIG_SYSTEM and /dev/null MUST NOT remove the Apple built-in layer.
    for sys in ["", "/dev/null"] {
        let env = [std_env[0], ("GIT_CONFIG_SYSTEM", sys)];
        let (got, _) = assert_parity(&root, &repo, "git rev-parse --short HEAD", &path_env, &env);
        assert_eq!(got.code, 0);
        assert_eq!(got.stdout.trim().len(), 12, "GIT_CONFIG_SYSTEM={sys:?}");
        assert_strict_fallback(&root, &repo, "git rev-parse --short HEAD", &path_env, &env);
    }

    // 2. Missing file and dangling symlink in explicit GIT_CONFIG_SYSTEM do not error and keep Apple layer.
    let missing = root.path.join("no-such-system.cfg");
    let dangling = root.path.join("dangling-system.cfg");
    symlink(root.path.join("no-such-target"), &dangling).unwrap();
    for p in [&missing, &dangling] {
        let ps = p.to_string_lossy().into_owned();
        let env = [std_env[0], ("GIT_CONFIG_SYSTEM", ps.as_str())];
        let (got, _) = assert_parity(&root, &repo, "git rev-parse --short HEAD", &path_env, &env);
        assert_eq!(got.code, 0);
        assert_eq!(got.stdout.trim().len(), 12, "path={}", p.display());
    }

    // 3. Explicit GIT_CONFIG_SYSTEM is loaded AFTER the Apple layer (overrides it, or preserves it if unset).
    let sys_override = root.path.join("sys-override.cfg");
    fs::write(&sys_override, "[core]\n\tabbrev = 9\n").unwrap();
    let sys_override_s = sys_override.to_string_lossy().into_owned();
    let (got, _) = assert_parity(
        &root,
        &repo,
        "git rev-parse --short HEAD",
        &path_env,
        &[std_env[0], ("GIT_CONFIG_SYSTEM", sys_override_s.as_str())],
    );
    assert_eq!(got.stdout.trim().len(), 9);

    let sys_other = root.path.join("sys-other.cfg");
    fs::write(&sys_other, "[user]\n\tname = Other\n").unwrap();
    let sys_other_s = sys_other.to_string_lossy().into_owned();
    let (got, _) = assert_parity(
        &root,
        &repo,
        "git rev-parse --short HEAD",
        &path_env,
        &[std_env[0], ("GIT_CONFIG_SYSTEM", sys_other_s.as_str())],
    );
    assert_eq!(got.stdout.trim().len(), 12);

    // 4. GIT_CONFIG_NOSYSTEM=1/2/-1 skips BOTH Apple layer and explicit GIT_CONFIG_SYSTEM.
    for val in ["1", "2", "-1"] {
        let env = [
            std_env[0],
            ("GIT_CONFIG_SYSTEM", sys_override_s.as_str()),
            ("GIT_CONFIG_NOSYSTEM", val),
        ];
        let (got, _) = assert_parity(&root, &repo, "git rev-parse --short HEAD", &path_env, &env);
        assert_eq!(got.stdout.trim().len(), 7, "GIT_CONFIG_NOSYSTEM={val}");
    }
    let strict_no_sys = assert_strict_native_parity(
        &root,
        &repo,
        "git rev-parse --short HEAD",
        &path_env,
        &[
            std_env[0],
            ("GIT_CONFIG_SYSTEM", sys_override_s.as_str()),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ],
    );
    assert_eq!(strict_no_sys.code, 0, "stderr={:?}", strict_no_sys.stderr);
    assert_eq!(strict_no_sys.stdout.trim().len(), 7);

    // 5. GIT_CONFIG_NOSYSTEM="" / "0" / "false" does NOT skip the Apple layer.
    for val in ["", "0", "false"] {
        let env = [
            std_env[0],
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", val),
        ];
        let (got, _) = assert_parity(&root, &repo, "git rev-parse --short HEAD", &path_env, &env);
        assert_eq!(got.stdout.trim().len(), 12, "GIT_CONFIG_NOSYSTEM={val:?}");
    }
}

#[test]
fn apple_builtin_layer_insteadof_and_push_insteadof_rewrite_push_target() {
    let Some(direct_git) = find_apple_direct_git() else {
        skipped("Apple /usr/bin/git or developer direct git binary is not installed");
        return;
    };
    for key in ["insteadOf", "pushInsteadOf"] {
        let root = TempRoot::new(&format!("apple-{key}"));
        let (_dev, bin_dir, apple_cfg) = root.make_apple_prefix("dev", &direct_git);
        fs::write(
            &apple_cfg,
            format!("[url \"../rewritten.git\"]\n\t{key} = ../orig.git\n"),
        )
        .unwrap();

        let bin_s = bin_dir.to_string_lossy().into_owned();
        let path_env = format!("{bin_s}:/usr/bin:/bin");
        let base_env = [
            ("RUSH_TEST_STANDARD_DIR", bin_s.as_str()),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
        ];

        // Independent disposable copies: strict check, rush run, external run.
        let (w_strict, orig_s, rew_s) = root.init_push_fixture("strict", &direct_git);
        let orig_before = root.git_ok(&orig_s, &direct_git, &["for-each-ref"]);
        assert_strict_fallback(
            &root,
            &w_strict,
            "git push origin main",
            &path_env,
            &base_env,
        );
        assert_eq!(
            root.git_ok(&orig_s, &direct_git, &["for-each-ref"]),
            orig_before
        );
        assert_eq!(root.git_ok(&rew_s, &direct_git, &["for-each-ref"]), "");

        let (w_rush, orig_r, rew_r) = root.init_push_fixture("rush", &direct_git);
        let (w_ext, orig_e, rew_e) = root.init_push_fixture("ext", &direct_git);
        let got = root.rush(&w_rush, "git push origin main", &path_env, &base_env);
        let ext = root.rush(
            &w_ext,
            "git push origin main",
            &path_env,
            &[base_env[0], base_env[1], ("RUSH_EXTERNAL", "1")],
        );
        assert_eq!(ext.code, 0, "{key}: ext stderr={:?}", ext.stderr);
        let rew_refs_ext = root.git_ok(&rew_e, &direct_git, &["for-each-ref"]);
        assert!(
            rew_refs_ext.contains("refs/heads/main"),
            "{key}: fixture did not trigger rewrite in official git: {rew_refs_ext:?}"
        );
        assert_eq!(
            (got.code, got.stdout, got.stderr),
            (ext.code, ext.stdout, ext.stderr),
            "{key}"
        );
        assert_eq!(
            root.git_ok(&orig_r, &direct_git, &["for-each-ref"]),
            root.git_ok(&orig_e, &direct_git, &["for-each-ref"]),
            "{key}: orig.git diverged"
        );
        assert_eq!(
            root.git_ok(&rew_r, &direct_git, &["for-each-ref"]),
            rew_refs_ext,
            "{key}: rewritten.git diverged"
        );
    }
}

#[test]
fn apple_entry_points_and_temp_path_selection() {
    let Some(direct_git) = find_apple_direct_git() else {
        skipped("Apple /usr/bin/git or developer direct git binary is not installed");
        return;
    };
    let root = TempRoot::new("apple-entries");
    let (_dev_a, bin_a, cfg_a) = root.make_apple_prefix("dev-a", &direct_git);
    let (_dev_b, bin_b, cfg_b) = root.make_apple_prefix("dev-b", &direct_git);
    fs::write(&cfg_a, "[core]\n\tabbrev = 12\n").unwrap();
    fs::write(&cfg_b, "[core]\n\tabbrev = 9\n").unwrap();
    let repo = root.init_repo("repo", &direct_git);

    let bin_a_s = bin_a.to_string_lossy().into_owned();
    let bin_b_s = bin_b.to_string_lossy().into_owned();
    let git_a_s = bin_a.join("git").to_string_lossy().into_owned();
    let git_b_s = bin_b.join("git").to_string_lossy().into_owned();
    let path_a = format!("{bin_a_s}:/usr/bin:/bin");
    let path_b = format!("{bin_b_s}:/usr/bin:/bin");
    let env_a = [
        ("RUSH_TEST_STANDARD_DIR", bin_a_s.as_str()),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ];
    let env_b = [
        ("RUSH_TEST_STANDARD_DIR", bin_b_s.as_str()),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ];

    // 1. Direct, pipeline, command substitution (`$(git ...)` and `$(command git ...)`).
    for script in [
        "git rev-parse --short HEAD",
        "git rev-parse --short HEAD | cat",
        "x=$(git rev-parse --short HEAD); printf '%s\\n' \"$x\"",
        "x=$(command git rev-parse --short HEAD); printf '%s\\n' \"$x\"",
    ] {
        let (got, _) = assert_parity(&root, &repo, script, &path_a, &env_a);
        assert_eq!(got.stdout.trim().len(), 12, "script={script}");
    }

    // 2. Agent prefix mode (`rush --agent-prefix`).
    let cwd_file = root.path.join("agent-cwd");
    let inv = format!(
        "eval 'git rev-parse --short HEAD' < /dev/null && pwd -P >| '{}'",
        cwd_file.display()
    );
    let got = root.run(
        &repo,
        Path::new(RUSH),
        &["--agent-prefix", &inv],
        &path_a,
        &env_a,
    );
    let ext = root.run(
        &repo,
        Path::new(RUSH),
        &["--agent-prefix", &inv],
        &path_a,
        &[env_a[0], env_a[1], ("RUSH_EXTERNAL", "1")],
    );
    assert_eq!(
        (got.code, got.stdout.as_str(), got.stderr.as_str()),
        (ext.code, ext.stdout.as_str(), ext.stderr.as_str())
    );
    assert_eq!(got.stdout.trim().len(), 12);

    // 3. Temporary PATH switching between two synthetic prefixes and explicit paths independent of PATH.
    let temp_path_script = format!(
        "PATH='{path_a}' git rev-parse --short HEAD; PATH='{path_b}' git rev-parse --short HEAD"
    );
    let (got, _) = assert_parity(&root, &repo, &temp_path_script, "/usr/bin:/bin", &env_a);
    let lines: Vec<&str> = got.stdout.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].len(), 12);
    assert_eq!(lines[1].len(), 9);

    // Explicitly distinguish native (in-process) vs external paths:
    // - `bin_a` matches `RUSH_TEST_STANDARD_DIR`, so `try_run_git_with_program` loads `cfg_a`
    //   (`core.abbrev=12`) and strict mode exits 125 for `rev-parse --short HEAD` (and 0 for
    //   `rev-parse HEAD`).
    // - `bin_b` does not match `env_a`'s `RUSH_TEST_STANDARD_DIR`, so `Shell::git_program`
    //   returns `None` and Rush runs external `git` directly (exit 0, len 9 even under strict mode).
    assert_strict_native_parity(
        &root,
        &repo,
        &format!("PATH='{path_a}' git rev-parse HEAD"),
        "/usr/bin:/bin",
        &env_a,
    );
    assert_strict_fallback(
        &root,
        &repo,
        &format!("PATH='{path_a}' git rev-parse --short HEAD"),
        "/usr/bin:/bin",
        &env_a,
    );
    let b_under_a = root.rush(
        &repo,
        &format!("PATH='{path_b}' git rev-parse --short HEAD"),
        "/usr/bin:/bin",
        &[env_a[0], env_a[1], ("RUSH_TOOL_STRICT", "1")],
    );
    assert_eq!(
        b_under_a.code, 0,
        "code={} stdout={:?} stderr={:?}",
        b_under_a.code, b_under_a.stdout, b_under_a.stderr
    );
    assert_eq!(
        b_under_a.stdout.trim().len(),
        9,
        "code={} stdout={:?} stderr={:?}",
        b_under_a.code,
        b_under_a.stdout,
        b_under_a.stderr
    );
    assert_eq!(
        b_under_a.stderr, "",
        "code={} stdout={:?} stderr={:?}",
        b_under_a.code, b_under_a.stdout, b_under_a.stderr
    );

    let explicit_a = format!("'{git_a_s}' rev-parse --short HEAD");
    let (got, _) = assert_parity(&root, &repo, &explicit_a, "/usr/bin:/bin", &env_a);
    assert_eq!(got.stdout.trim().len(), 12);
    assert_strict_native_parity(
        &root,
        &repo,
        &format!("'{git_a_s}' rev-parse HEAD"),
        "/usr/bin:/bin",
        &env_a,
    );
    assert_strict_fallback(&root, &repo, &explicit_a, "/usr/bin:/bin", &env_a);

    let explicit_b = format!("'{git_b_s}' rev-parse --short HEAD");
    let (got, _) = assert_parity(&root, &repo, &explicit_b, &path_a, &env_b);
    assert_eq!(got.stdout.trim().len(), 9);
    assert_strict_native_parity(
        &root,
        &repo,
        &format!("'{git_b_s}' rev-parse HEAD"),
        &path_a,
        &env_b,
    );
    assert_strict_fallback(&root, &repo, &explicit_b, &path_a, &env_b);
    let exp_b_under_a = root.rush(
        &repo,
        &explicit_b,
        &path_a,
        &[env_a[0], env_a[1], ("RUSH_TOOL_STRICT", "1")],
    );
    assert_eq!(
        exp_b_under_a.code, 0,
        "code={} stdout={:?} stderr={:?}",
        exp_b_under_a.code, exp_b_under_a.stdout, exp_b_under_a.stderr
    );
    assert_eq!(
        exp_b_under_a.stdout.trim().len(),
        9,
        "code={} stdout={:?} stderr={:?}",
        exp_b_under_a.code,
        exp_b_under_a.stdout,
        exp_b_under_a.stderr
    );
    assert_eq!(
        exp_b_under_a.stderr, "",
        "code={} stdout={:?} stderr={:?}",
        exp_b_under_a.code, exp_b_under_a.stdout, exp_b_under_a.stderr
    );

    assert_parity(
        &root,
        &repo,
        "/usr/bin/git rev-parse --short HEAD",
        &path_a,
        &env_a,
    );
}

#[test]
fn apple_shim_invalid_developer_dir_unset_and_unclear_sdkroot_fall_back() {
    let Some(direct_git) = find_apple_direct_git() else {
        skipped("Apple /usr/bin/git or developer direct git binary is not installed");
        return;
    };
    let root = TempRoot::new("apple-shim");
    let (dev, _bin_dir, apple_cfg) = root.make_apple_prefix("dev", &direct_git);
    fs::write(&apple_cfg, "[core]\n\tabbrev = 12\n").unwrap();
    let repo = root.init_repo("repo", &direct_git);
    let dev_s = dev.to_string_lossy().into_owned();

    // 1. `/usr/bin/git` shim with synthetic temp DEVELOPER_DIR exits 1 (must NOT look like shim success).
    let shim_env = [
        ("DEVELOPER_DIR", dev_s.as_str()),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ];
    let (_, ext) = assert_parity(
        &root,
        &repo,
        "git rev-parse HEAD",
        "/usr/bin:/bin",
        &shim_env,
    );
    assert_eq!(
        ext.code, 1,
        "expected /usr/bin/git shim to fail with exit 1"
    );
    assert_strict_fallback(
        &root,
        &repo,
        "git rev-parse HEAD",
        "/usr/bin:/bin",
        &shim_env,
    );

    // 2. `unset DEVELOPER_DIR` in shell after inheriting DEVELOPER_DIR must fall back.
    assert_parity(
        &root,
        &repo,
        "unset DEVELOPER_DIR; git rev-parse HEAD",
        "/usr/bin:/bin",
        &shim_env,
    );
    assert_strict_fallback(
        &root,
        &repo,
        "unset DEVELOPER_DIR; git rev-parse HEAD",
        "/usr/bin:/bin",
        &shim_env,
    );

    // 3. Unclear SDKROOT on `/usr/bin/git` must hand off to official git.
    let missing_sdk = root.path.join("no-such-sdk");
    let missing_sdk_s = missing_sdk.to_string_lossy().into_owned();
    let sdk_env = [
        ("SDKROOT", missing_sdk_s.as_str()),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ];
    // Warm up xcrun's first-call diagnostic on the exact same missing SDKROOT path (read-only).
    let warm = root.run(
        &repo,
        Path::new("/usr/bin/git"),
        &["rev-parse", "HEAD"],
        "/usr/bin:/bin",
        &sdk_env,
    );
    // With an Xcode the launcher exits 72; with only the Command Line Tools it warns and runs git.
    // What matters is that Rush gives the result of the git of this computer.
    assert!(
        matches!(warm.code, 0 | 72),
        "unexpected /usr/bin/git result: code={} stdout={:?} stderr={:?}",
        warm.code,
        warm.stdout,
        warm.stderr
    );
    let (_, ext) = assert_parity(
        &root,
        &repo,
        "git rev-parse HEAD",
        "/usr/bin:/bin",
        &sdk_env,
    );
    assert_eq!(
        ext.code, warm.code,
        "/usr/bin/git with missing SDKROOT changed its result"
    );
    assert_strict_fallback(
        &root,
        &repo,
        "git rev-parse HEAD",
        "/usr/bin:/bin",
        &sdk_env,
    );
}

#[test]
fn apple_builtin_layer_read_failures_preserve_official_diagnostics() {
    let Some(direct_git) = find_apple_direct_git() else {
        skipped("Apple /usr/bin/git or developer direct git binary is not installed");
        return;
    };

    for kind in ["unreadable", "directory", "bad-syntax"] {
        let mut root = TempRoot::new(&format!("apple-fail-{kind}"));
        let (_dev, bin_dir, apple_cfg) = root.make_apple_prefix("dev", &direct_git);
        let repo = root.init_repo("repo", &direct_git);

        match kind {
            "unreadable" => {
                fs::write(&apple_cfg, "[core]\n\tabbrev = 12\n").unwrap();
                fs::set_permissions(&apple_cfg, fs::Permissions::from_mode(0o000)).unwrap();
                root.restore_mode_on_drop(apple_cfg.clone());
            }
            "directory" => {
                fs::create_dir(&apple_cfg).unwrap();
            }
            "bad-syntax" => {
                fs::write(&apple_cfg, "[core\n").unwrap();
            }
            _ => unreachable!(),
        }

        let bin_s = bin_dir.to_string_lossy().into_owned();
        let path_env = format!("{bin_s}:/usr/bin:/bin");
        let env = [
            ("RUSH_TEST_STANDARD_DIR", bin_s.as_str()),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
        ];

        let (_, ext) = assert_parity(&root, &repo, "git rev-parse HEAD", &path_env, &env);
        assert_ne!(ext.code, 0, "{kind}: expected official git failure");
        assert!(
            !ext.stderr.is_empty(),
            "{kind}: expected official diagnostic"
        );
        assert_strict_fallback(&root, &repo, "git rev-parse HEAD", &path_env, &env);
    }
}

#[test]
fn invalid_nosystem_preserves_official_exit_128() {
    let apple =
        find_apple_direct_git().map(|_| ("apple", "/usr/bin:/bin", PathBuf::from("/usr/bin/git")));
    let brew = find_homebrew_git().map(|p| {
        let dir = p.parent().unwrap().to_string_lossy().into_owned();
        ("homebrew", dir, p)
    });
    if apple.is_none() {
        skipped("Apple /usr/bin/git is not installed");
    }
    if brew.is_none() {
        skipped("Homebrew git is not installed");
    }

    let cases: Vec<(&str, String, PathBuf)> = apple
        .into_iter()
        .map(|(n, p, b)| (n, p.to_string(), b))
        .chain(
            brew.into_iter()
                .map(|(n, d, b)| (n, format!("{d}:/usr/bin:/bin"), b)),
        )
        .collect();

    for (label, path_env, git_bin) in cases {
        let root = TempRoot::new(&format!("bad-nosys-{label}"));
        let repo = root.init_repo("repo", &git_bin);
        let env = [
            ("GIT_CONFIG_NOSYSTEM", "bogus"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
        ];
        let (_, ext) = assert_parity(&root, &repo, "git rev-parse HEAD", &path_env, &env);
        assert_eq!(ext.code, 128, "{label}: expected exit 128");
        assert!(
            !ext.stderr.is_empty(),
            "{label}: expected official diagnostic"
        );
        assert_strict_fallback(&root, &repo, "git rev-parse HEAD", &path_env, &env);
    }
}

#[test]
fn homebrew_controlled_system_config_abbrev_insteadof_and_read_failures() {
    let Some(brew_git) = find_homebrew_git() else {
        skipped("Homebrew git (/opt/homebrew/bin/git) is not installed");
        return;
    };
    let brew_dir = brew_git.parent().unwrap().to_string_lossy().into_owned();
    let path_brew = format!("{brew_dir}:/usr/bin:/bin");
    let brew_exe_s = brew_git.to_string_lossy().into_owned();

    // 1. core.abbrev, GIT_CONFIG_NOSYSTEM, temp PATH, explicit path, missing/dangling.
    {
        let root = TempRoot::new("brew-abbrev");
        let repo = root.init_repo("repo", &brew_git);
        let sys_cfg = root.path.join("brew-sys.cfg");
        fs::write(&sys_cfg, "[core]\n\tabbrev = 12\n").unwrap();
        let sys_s = sys_cfg.to_string_lossy().into_owned();

        let (got, _) = assert_parity(
            &root,
            &repo,
            "git rev-parse --short HEAD",
            &path_brew,
            &[("GIT_CONFIG_SYSTEM", sys_s.as_str())],
        );
        assert_eq!(got.stdout.trim().len(), 12);
        assert_strict_fallback(
            &root,
            &repo,
            "git rev-parse --short HEAD",
            &path_brew,
            &[("GIT_CONFIG_SYSTEM", sys_s.as_str())],
        );

        // Explicit Homebrew path while PATH is /usr/bin:/bin.
        let explicit = format!("'{brew_exe_s}' rev-parse --short HEAD");
        let (got, _) = assert_parity(
            &root,
            &repo,
            &explicit,
            "/usr/bin:/bin",
            &[("GIT_CONFIG_SYSTEM", sys_s.as_str())],
        );
        assert_eq!(got.stdout.trim().len(), 12);

        // GIT_CONFIG_NOSYSTEM=1 skips GIT_CONFIG_SYSTEM and runs natively.
        let strict_ok = assert_strict_native_parity(
            &root,
            &repo,
            "git rev-parse --short HEAD",
            &path_brew,
            &[
                ("GIT_CONFIG_SYSTEM", sys_s.as_str()),
                ("GIT_CONFIG_NOSYSTEM", "1"),
            ],
        );
        assert_eq!(strict_ok.code, 0, "stderr={:?}", strict_ok.stderr);
        assert_eq!(strict_ok.stdout.trim().len(), 7);

        // Missing and dangling explicit GIT_CONFIG_SYSTEM do not error.
        let missing = root.path.join("missing.cfg");
        let dangling = root.path.join("dangling.cfg");
        symlink(root.path.join("missing-target"), &dangling).unwrap();
        for p in [&missing, &dangling] {
            let ps = p.to_string_lossy().into_owned();
            let (got, _) = assert_parity(
                &root,
                &repo,
                "git rev-parse --short HEAD",
                &path_brew,
                &[("GIT_CONFIG_SYSTEM", ps.as_str())],
            );
            assert_eq!(got.code, 0);
            assert_eq!(got.stderr, "");
        }
    }

    // 2. insteadOf and pushInsteadOf with independent disposable repos.
    for key in ["insteadOf", "pushInsteadOf"] {
        let root = TempRoot::new(&format!("brew-{key}"));
        let sys_cfg = root.path.join("brew-rewrite.cfg");
        fs::write(
            &sys_cfg,
            format!("[url \"../rewritten.git\"]\n\t{key} = ../orig.git\n"),
        )
        .unwrap();
        let sys_s = sys_cfg.to_string_lossy().into_owned();
        let env = [("GIT_CONFIG_SYSTEM", sys_s.as_str())];

        let (w_strict, orig_s, rew_s) = root.init_push_fixture("strict", &brew_git);
        let orig_before = root.git_ok(&orig_s, &brew_git, &["for-each-ref"]);
        assert_strict_fallback(&root, &w_strict, "git push origin main", &path_brew, &env);
        assert_eq!(
            root.git_ok(&orig_s, &brew_git, &["for-each-ref"]),
            orig_before
        );
        assert_eq!(root.git_ok(&rew_s, &brew_git, &["for-each-ref"]), "");

        let (w_rush, orig_r, rew_r) = root.init_push_fixture("rush", &brew_git);
        let (w_ext, orig_e, rew_e) = root.init_push_fixture("ext", &brew_git);
        let got = root.rush(&w_rush, "git push origin main", &path_brew, &env);
        let ext = root.rush(
            &w_ext,
            "git push origin main",
            &path_brew,
            &[env[0], ("RUSH_EXTERNAL", "1")],
        );
        assert_eq!(ext.code, 0, "{key}: ext stderr={:?}", ext.stderr);
        let rew_refs_ext = root.git_ok(&rew_e, &brew_git, &["for-each-ref"]);
        assert!(rew_refs_ext.contains("refs/heads/main"), "{key}");
        assert_eq!(
            (got.code, got.stdout, got.stderr),
            (ext.code, ext.stdout, ext.stderr),
            "{key}"
        );
        assert_eq!(
            root.git_ok(&orig_r, &brew_git, &["for-each-ref"]),
            root.git_ok(&orig_e, &brew_git, &["for-each-ref"]),
            "{key}"
        );
        assert_eq!(
            root.git_ok(&rew_r, &brew_git, &["for-each-ref"]),
            rew_refs_ext,
            "{key}"
        );
    }

    // 3. Unreadable, directory, and syntax error in GIT_CONFIG_SYSTEM preserve official diagnostics.
    for kind in ["unreadable", "directory", "bad-syntax"] {
        let mut root = TempRoot::new(&format!("brew-fail-{kind}"));
        let repo = root.init_repo("repo", &brew_git);
        let cfg = root.path.join("sys.cfg");
        match kind {
            "unreadable" => {
                fs::write(&cfg, "[core]\n\tabbrev = 12\n").unwrap();
                fs::set_permissions(&cfg, fs::Permissions::from_mode(0o000)).unwrap();
                root.restore_mode_on_drop(cfg.clone());
            }
            "directory" => fs::create_dir(&cfg).unwrap(),
            "bad-syntax" => fs::write(&cfg, "[core\n").unwrap(),
            _ => unreachable!(),
        }
        let cfg_s = cfg.to_string_lossy().into_owned();
        let env = [("GIT_CONFIG_SYSTEM", cfg_s.as_str())];
        let (_, ext) = assert_parity(&root, &repo, "git rev-parse HEAD", &path_brew, &env);
        assert_ne!(ext.code, 0, "{kind}");
        assert!(!ext.stderr.is_empty(), "{kind}");
        assert_strict_fallback(&root, &repo, "git rev-parse HEAD", &path_brew, &env);
    }
}

#[test]
fn unconfirmed_copied_homebrew_binary_must_fall_back() {
    let Some(brew_git) = find_homebrew_git() else {
        skipped("Homebrew git (/opt/homebrew/bin/git) is not installed");
        return;
    };
    let root = TempRoot::new("brew-unconfirmed");
    let copied_bin = root.path.join("copied/bin");
    let copied_etc = root.path.join("copied/etc");
    fs::create_dir_all(&copied_bin).unwrap();
    fs::create_dir_all(&copied_etc).unwrap();
    let copied_git = copied_bin.join("git");
    fs::copy(&brew_git, &copied_git).unwrap();
    fs::set_permissions(&copied_git, fs::Permissions::from_mode(0o755)).unwrap();
    // Place an unused config beside the copy: Homebrew git is NOT relocatable.
    fs::write(copied_etc.join("gitconfig"), "[core]\n\tabbrev = 12\n").unwrap();

    let repo = root.init_repo("repo", &brew_git);
    let bin_s = copied_bin.to_string_lossy().into_owned();
    let path_env = format!("{bin_s}:/usr/bin:/bin");
    let env = [
        ("RUSH_TEST_STANDARD_DIR", bin_s.as_str()),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ];

    // Installation origin cannot be confirmed -> rush must fall back to official git.
    assert_strict_fallback(&root, &repo, "git rev-parse --short HEAD", &path_env, &env);
    let (got, _) = assert_parity(&root, &repo, "git rev-parse --short HEAD", &path_env, &env);
    assert_eq!(got.stdout.trim().len(), 7);
}

#[test]
fn invalid_octal_nosystem_preserves_official_exit_128() {
    let apple =
        find_apple_direct_git().map(|_| ("apple", "/usr/bin:/bin", PathBuf::from("/usr/bin/git")));
    let brew = find_homebrew_git().map(|p| {
        let dir = p.parent().unwrap().to_string_lossy().into_owned();
        ("homebrew", dir, p)
    });
    if apple.is_none() {
        skipped("Apple /usr/bin/git is not installed");
    }
    if brew.is_none() {
        skipped("Homebrew git is not installed");
    }

    let cases: Vec<(&str, String, PathBuf)> = apple
        .into_iter()
        .map(|(n, p, b)| (n, p.to_string(), b))
        .chain(
            brew.into_iter()
                .map(|(n, d, b)| (n, format!("{d}:/usr/bin:/bin"), b)),
        )
        .collect();

    for (label, path_env, git_bin) in cases {
        let root = TempRoot::new(&format!("octal-nosys-{label}"));
        let repo = root.init_repo("repo", &git_bin);
        for val in ["08", "09", "-09", "0009"] {
            let env = [
                ("GIT_CONFIG_NOSYSTEM", val),
                ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ];
            let (_, ext) = assert_parity(&root, &repo, "git rev-parse HEAD", &path_env, &env);
            assert_eq!(ext.code, 128, "{label} val={val}: expected exit 128");
            assert!(
                !ext.stderr.is_empty(),
                "{label} val={val}: expected official diagnostic"
            );
            assert_strict_fallback(&root, &repo, "git rev-parse HEAD", &path_env, &env);
        }

        // Verify fallback happens before any push side effects on independent copies.
        let push_env = [
            ("GIT_CONFIG_NOSYSTEM", "08"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
        ];
        let (w_strict, orig_s, rew_s) = root.init_push_fixture("strict", &git_bin);
        let orig_before_s = root.git_ok(&orig_s, &git_bin, &["for-each-ref"]);
        assert_strict_fallback(
            &root,
            &w_strict,
            "git push origin main",
            &path_env,
            &push_env,
        );
        assert_eq!(
            root.git_ok(&orig_s, &git_bin, &["for-each-ref"]),
            orig_before_s,
            "{label}: strict push mutated orig.git"
        );
        assert_eq!(root.git_ok(&rew_s, &git_bin, &["for-each-ref"]), "");

        let (w_rush, orig_r, _) = root.init_push_fixture("rush", &git_bin);
        let (w_ext, orig_e, _) = root.init_push_fixture("ext", &git_bin);
        let orig_before_r = root.git_ok(&orig_r, &git_bin, &["for-each-ref"]);
        let orig_before_e = root.git_ok(&orig_e, &git_bin, &["for-each-ref"]);
        let got = root.rush(&w_rush, "git push origin main", &path_env, &push_env);
        let ext = root.rush(
            &w_ext,
            "git push origin main",
            &path_env,
            &[push_env[0], push_env[1], ("RUSH_EXTERNAL", "1")],
        );
        assert_eq!(ext.code, 128, "{label}: push ext stderr={:?}", ext.stderr);
        assert!(
            !ext.stderr.is_empty(),
            "{label}: expected official push diagnostic"
        );
        assert_eq!(
            (got.code, got.stdout.as_str(), got.stderr.as_str()),
            (ext.code, ext.stdout.as_str(), ext.stderr.as_str()),
            "{label}: push parity mismatch"
        );
        assert_eq!(
            root.git_ok(&orig_r, &git_bin, &["for-each-ref"]),
            orig_before_r,
            "{label}: rush push mutated orig.git"
        );
        assert_eq!(
            root.git_ok(&orig_e, &git_bin, &["for-each-ref"]),
            orig_before_e,
            "{label}: ext push mutated orig.git"
        );
    }
}

#[test]
fn apple_shim_fake_app_bundle_developer_dir_falls_back_before_side_effects() {
    let Some(direct_git) = find_apple_direct_git() else {
        skipped("Apple /usr/bin/git or developer direct git binary is not installed");
        return;
    };
    let root = TempRoot::new("apple-fake-app");
    let (dev, _bin_dir, apple_cfg) =
        root.make_apple_prefix("Fake.app/Contents/Developer", &direct_git);
    fs::write(root.path.join("Fake.app/Contents/Info.plist"), "").unwrap();
    fs::write(&apple_cfg, "[user]\n\tname = Fake App\n").unwrap();

    let dev_s = dev.to_string_lossy().into_owned();
    let env = [
        ("DEVELOPER_DIR", dev_s.as_str()),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ];

    let repo = root.init_repo("repo", &direct_git);
    let (_, ext) = assert_parity(&root, &repo, "git rev-parse HEAD", "/usr/bin:/bin", &env);
    assert_eq!(
        ext.code, 1,
        "expected /usr/bin/git with Fake.app DEVELOPER_DIR to exit 1"
    );
    assert!(
        !ext.stderr.is_empty(),
        "expected official diagnostic from /usr/bin/git with Fake.app DEVELOPER_DIR"
    );
    assert_strict_fallback(&root, &repo, "git rev-parse HEAD", "/usr/bin:/bin", &env);

    // Verify fallback happens before any push side effects on independent copies.
    let (w_strict, orig_s, rew_s) = root.init_push_fixture("strict", &direct_git);
    let orig_before_s = root.git_ok(&orig_s, &direct_git, &["for-each-ref"]);
    assert_strict_fallback(
        &root,
        &w_strict,
        "git push origin main",
        "/usr/bin:/bin",
        &env,
    );
    assert_eq!(
        root.git_ok(&orig_s, &direct_git, &["for-each-ref"]),
        orig_before_s,
        "strict push mutated orig.git"
    );
    assert_eq!(root.git_ok(&rew_s, &direct_git, &["for-each-ref"]), "");

    let (w_rush, orig_r, _) = root.init_push_fixture("rush", &direct_git);
    let (w_ext, orig_e, _) = root.init_push_fixture("ext", &direct_git);
    let orig_before_r = root.git_ok(&orig_r, &direct_git, &["for-each-ref"]);
    let orig_before_e = root.git_ok(&orig_e, &direct_git, &["for-each-ref"]);
    let got = root.rush(&w_rush, "git push origin main", "/usr/bin:/bin", &env);
    let ext = root.rush(
        &w_ext,
        "git push origin main",
        "/usr/bin:/bin",
        &[env[0], env[1], ("RUSH_EXTERNAL", "1")],
    );
    assert_eq!(ext.code, 1, "push ext stderr={:?}", ext.stderr);
    assert!(!ext.stderr.is_empty(), "expected official push diagnostic");
    assert_eq!(
        (got.code, got.stdout.as_str(), got.stderr.as_str()),
        (ext.code, ext.stdout.as_str(), ext.stderr.as_str()),
        "push parity mismatch"
    );
    assert_eq!(
        root.git_ok(&orig_r, &direct_git, &["for-each-ref"]),
        orig_before_r,
        "rush push mutated orig.git"
    );
    assert_eq!(
        root.git_ok(&orig_e, &direct_git, &["for-each-ref"]),
        orig_before_e,
        "ext push mutated orig.git"
    );
}

#[test]
fn apple_shim_developer_dir_dotdot_traversal_falls_back_before_side_effects() {
    let Some(direct_git) = find_apple_direct_git() else {
        skipped("Apple /usr/bin/git or developer direct git binary is not installed");
        return;
    };
    let root = TempRoot::new("apple-fake-traversal");
    let (dev, _bin_dir, apple_cfg) =
        root.make_apple_prefix("Fake.app/Contents/Developer", &direct_git);
    fs::write(
        root.path.join("Fake.app/Contents/Info.plist"),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
    )
    .unwrap();
    fs::create_dir_all(dev.join("Toolchains/XcodeDefault.xctoolchain")).unwrap();
    fs::create_dir_all(dev.join("Platforms")).unwrap();
    fs::write(&apple_cfg, "[user]\n\tname = Fake App\n").unwrap();

    // Lexical prefix starts with `/Applications` without writing anything to `/Applications`.
    let traversal_dev = format!("/Applications/..{}", dev.display());
    let repo = root.init_repo("repo", &direct_git);

    for nosys in ["", "1"] {
        let env = [
            ("DEVELOPER_DIR", traversal_dev.as_str()),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", nosys),
        ];
        let (_, ext) = assert_parity(&root, &repo, "git rev-parse HEAD", "/usr/bin:/bin", &env);
        assert_eq!(
            ext.code, 1,
            "nosys={nosys:?}: expected /usr/bin/git with /Applications/.. DEVELOPER_DIR to exit 1"
        );
        assert!(
            !ext.stderr.is_empty(),
            "nosys={nosys:?}: expected official diagnostic"
        );
        assert_strict_fallback(&root, &repo, "git rev-parse HEAD", "/usr/bin:/bin", &env);
    }

    for (slot, nosys) in [("strict-empty", ""), ("strict-one", "1")] {
        let env = [
            ("DEVELOPER_DIR", traversal_dev.as_str()),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", nosys),
        ];
        let (w_strict, orig_s, rew_s) = root.init_push_fixture(slot, &direct_git);
        let orig_before_s = root.git_ok(&orig_s, &direct_git, &["for-each-ref"]);
        assert_strict_fallback(
            &root,
            &w_strict,
            "git push origin main",
            "/usr/bin:/bin",
            &env,
        );
        assert_eq!(
            root.git_ok(&orig_s, &direct_git, &["for-each-ref"]),
            orig_before_s,
            "{slot}: strict push mutated orig.git"
        );
        assert_eq!(root.git_ok(&rew_s, &direct_git, &["for-each-ref"]), "");
    }
}

#[test]
fn nosystem_i32_min_cross_version_falls_back_with_parity() {
    let apple =
        find_apple_direct_git().map(|_| ("apple", "/usr/bin:/bin", PathBuf::from("/usr/bin/git")));
    let brew = find_homebrew_git().map(|p| {
        let dir = p.parent().unwrap().to_string_lossy().into_owned();
        ("homebrew", dir, p)
    });
    if apple.is_none() {
        skipped("Apple /usr/bin/git is not installed");
    }
    if brew.is_none() {
        skipped("Homebrew git is not installed");
    }

    let cases: Vec<(&str, String, PathBuf)> = apple
        .into_iter()
        .map(|(n, p, b)| (n, p.to_string(), b))
        .chain(
            brew.into_iter()
                .map(|(n, d, b)| (n, format!("{d}:/usr/bin:/bin"), b)),
        )
        .collect();

    let env = [
        ("GIT_CONFIG_NOSYSTEM", "-2147483648"),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ];
    for (label, path_env, git_bin) in cases {
        let root = TempRoot::new(&format!("nosys-i32min-{label}"));
        let repo = root.init_repo("repo", &git_bin);
        // Behavior differs across git versions (Homebrew 2.49 exits 128; Apple 2.54 exits 0),
        // so match the installed git's exact output/status without assuming 128.
        assert_parity(&root, &repo, "git rev-parse HEAD", &path_env, &env);
        assert_strict_fallback(&root, &repo, "git rev-parse HEAD", &path_env, &env);

        if label == "homebrew" {
            let (w_strict, orig_s, rew_s) = root.init_push_fixture("strict", &git_bin);
            let orig_before = root.git_ok(&orig_s, &git_bin, &["for-each-ref"]);
            assert_strict_fallback(&root, &w_strict, "git push origin main", &path_env, &env);
            assert_eq!(
                root.git_ok(&orig_s, &git_bin, &["for-each-ref"]),
                orig_before,
                "homebrew: strict push mutated orig.git"
            );
            assert_eq!(root.git_ok(&rew_s, &git_bin, &["for-each-ref"]), "");
        }
    }
}

#[test]
fn system_config_parent_dir_traversal_falls_back_without_wrong_push_or_hook_skip() {
    let apple = find_apple_direct_git().map(|_| {
        (
            "apple",
            "/usr/bin:/bin".to_string(),
            PathBuf::from("/usr/bin/git"),
        )
    });
    let brew = find_homebrew_git().map(|p| {
        let dir = p.parent().unwrap().to_string_lossy().into_owned();
        ("homebrew", format!("{dir}:/usr/bin:/bin"), p)
    });
    if apple.is_none() {
        skipped("Apple /usr/bin/git is not installed");
    }
    if brew.is_none() {
        skipped("Homebrew git is not installed");
    }

    let cases: Vec<(&str, String, PathBuf)> = apple.into_iter().chain(brew).collect();
    let count_objects = |root: &TempRoot, git_bin: &Path, bare: &Path| -> String {
        root.git_ok(
            bare,
            git_bin,
            &["cat-file", "--batch-check", "--batch-all-objects"],
        )
    };

    for (label, path_env, git_bin) in cases {
        let root = TempRoot::new(&format!("sys-dotdot-{label}"));
        let blocker = root.path.join("blocker");
        fs::write(&blocker, "not a directory\n").unwrap();
        let real_sub = root.path.join("real/sub");
        fs::create_dir_all(&real_sub).unwrap();
        let link_dir = root.path.join("link");
        symlink(&real_sub, &link_dir).unwrap();

        // 1. Positive control: truly missing file without `..` stays native under strict mode.
        let repo = root.init_repo("repo", &git_bin);
        let missing_plain = root.path.join("no-such-system-file");
        let missing_plain_s = missing_plain.to_string_lossy().into_owned();
        assert_strict_native_parity(
            &root,
            &repo,
            "git rev-parse HEAD",
            &path_env,
            &[("GIT_CONFIG_SYSTEM", missing_plain_s.as_str())],
        );

        // 2. Output setting (`core.abbrev = 13`) across `missing/..`, `blocker/..`, and `link/..`.
        let abbrev_sys = root.path.join("abbrev-sys");
        fs::write(&abbrev_sys, "[core]\n\tabbrev = 13\n").unwrap();
        let real_abbrev_sys = root.path.join("real/abbrev-sys");
        fs::write(&real_abbrev_sys, "[core]\n\tabbrev = 11\n").unwrap();
        let abbrev_paths = [
            (
                "missing",
                format!("{}/missing/../abbrev-sys", root.path.display()),
            ),
            ("blocker", format!("{}/../abbrev-sys", blocker.display())),
            ("link", format!("{}/../abbrev-sys", link_dir.display())),
        ];
        for (kind, sys_val) in &abbrev_paths {
            let env = [("GIT_CONFIG_SYSTEM", sys_val.as_str())];
            let (got, _) =
                assert_parity(&root, &repo, "git rev-parse --short HEAD", &path_env, &env);
            assert_eq!(
                got.stdout.trim().len(),
                13,
                "{label}/{kind}: expected lexical system config abbrev=13, got {:?}",
                got.stdout
            );
            assert_strict_fallback(&root, &repo, "git rev-parse HEAD", &path_env, &env);
            assert_strict_fallback(&root, &repo, "git rev-parse --short HEAD", &path_env, &env);
        }

        // 3. Push rewrite rules (`insteadOf`, `pushInsteadOf`, `remote.origin.pushurl`, `include.path`).
        let rewrite_modes = ["insteadOf", "pushInsteadOf", "pushurl", "include"];
        let path_kinds = ["missing", "blocker"];
        for mode in rewrite_modes {
            for pkind in path_kinds {
                let slot_base = format!("{mode}-{pkind}");
                let (w_norm, a_norm, b_norm) =
                    root.init_push_fixture(&format!("{slot_base}-norm"), &git_bin);
                let (w_strict, a_strict, b_strict) =
                    root.init_push_fixture(&format!("{slot_base}-strict"), &git_bin);

                let sys_file = root.path.join(format!("sys-{slot_base}"));
                let inc_file = root.path.join(format!("inc-{slot_base}"));
                let write_rule = |orig: &Path, rew: &Path| {
                    let orig_abs = fs::canonicalize(orig).unwrap();
                    let rew_abs = fs::canonicalize(rew).unwrap();
                    let rule = match mode {
                        "insteadOf" => {
                            format!(
                                "[url \"{}\"]\n\tinsteadOf = {}\n",
                                rew_abs.display(),
                                orig_abs.display()
                            )
                        }
                        "pushInsteadOf" => {
                            format!(
                                "[url \"{}\"]\n\tpushInsteadOf = {}\n",
                                rew_abs.display(),
                                orig_abs.display()
                            )
                        }
                        "pushurl" => {
                            format!("[remote \"origin\"]\n\tpushurl = {}\n", rew_abs.display())
                        }
                        "include" => {
                            fs::write(
                                &inc_file,
                                format!(
                                    "[url \"{}\"]\n\tinsteadOf = {}\n",
                                    rew_abs.display(),
                                    orig_abs.display()
                                ),
                            )
                            .unwrap();
                            format!("[include]\n\tpath = {}\n", inc_file.display())
                        }
                        _ => unreachable!(),
                    };
                    fs::write(&sys_file, rule).unwrap();
                };

                let sys_val = if pkind == "missing" {
                    format!("{}/missing/../sys-{slot_base}", root.path.display())
                } else {
                    format!("{}/../sys-{slot_base}", blocker.display())
                };
                let env = [("GIT_CONFIG_SYSTEM", sys_val.as_str())];

                // Point origin at absolute A path so URL rewrite rules match.
                let a_norm_abs = fs::canonicalize(&a_norm).unwrap();
                let a_strict_abs = fs::canonicalize(&a_strict).unwrap();
                root.git_ok(
                    &w_norm,
                    &git_bin,
                    &["remote", "set-url", "origin", a_norm_abs.to_str().unwrap()],
                );
                root.git_ok(
                    &w_strict,
                    &git_bin,
                    &[
                        "remote",
                        "set-url",
                        "origin",
                        a_strict_abs.to_str().unwrap(),
                    ],
                );

                // Normal mode: must rewrite to B only, matching official git.
                let a_refs_before = root.git_ok(&a_norm, &git_bin, &["for-each-ref"]);
                let a_objs_before = count_objects(&root, &git_bin, &a_norm);
                write_rule(&a_norm, &b_norm);
                let out = root.rush(&w_norm, "git push origin main", &path_env, &env);
                assert_eq!(
                    out.code, 0,
                    "{label}/{slot_base}: normal push failed: stdout={:?} stderr={:?}",
                    out.stdout, out.stderr
                );
                let local_head = root.git_ok(&w_norm, &git_bin, &["rev-parse", "HEAD"]);
                assert_eq!(
                    root.git_ok(&a_norm, &git_bin, &["for-each-ref"]),
                    a_refs_before,
                    "{label}/{slot_base}: normal push mutated repo A refs"
                );
                assert_eq!(
                    count_objects(&root, &git_bin, &a_norm),
                    a_objs_before,
                    "{label}/{slot_base}: normal push mutated repo A objects"
                );
                assert_eq!(
                    root.git_ok(&b_norm, &git_bin, &["rev-parse", "refs/heads/main"]),
                    local_head,
                    "{label}/{slot_base}: normal push did not update repo B"
                );

                // Strict mode: must exit 125 with zero writes to A or B.
                let a_s_refs_before = root.git_ok(&a_strict, &git_bin, &["for-each-ref"]);
                let a_s_objs_before = count_objects(&root, &git_bin, &a_strict);
                let b_s_refs_before = root.git_ok(&b_strict, &git_bin, &["for-each-ref"]);
                let b_s_objs_before = count_objects(&root, &git_bin, &b_strict);
                write_rule(&a_strict, &b_strict);
                assert_strict_fallback(&root, &w_strict, "git push origin main", &path_env, &env);
                assert_eq!(
                    root.git_ok(&a_strict, &git_bin, &["for-each-ref"]),
                    a_s_refs_before,
                    "{label}/{slot_base}: strict push mutated repo A refs"
                );
                assert_eq!(
                    count_objects(&root, &git_bin, &a_strict),
                    a_s_objs_before,
                    "{label}/{slot_base}: strict push mutated repo A objects"
                );
                assert_eq!(
                    root.git_ok(&b_strict, &git_bin, &["for-each-ref"]),
                    b_s_refs_before,
                    "{label}/{slot_base}: strict push mutated repo B refs"
                );
                assert_eq!(
                    count_objects(&root, &git_bin, &b_strict),
                    b_s_objs_before,
                    "{label}/{slot_base}: strict push mutated repo B objects"
                );
            }
        }

        // 4. Rejecting `pre-push` hook configured via `core.hooksPath` in `missing/../sys`.
        for pkind in ["missing", "blocker"] {
            let (w_norm, a_norm, b_norm) =
                root.init_push_fixture(&format!("hook-{pkind}-norm"), &git_bin);
            let (w_strict, a_strict, b_strict) =
                root.init_push_fixture(&format!("hook-{pkind}-strict"), &git_bin);
            let hook_dir = root.path.join(format!("checks-{pkind}"));
            fs::create_dir_all(&hook_dir).unwrap();
            let count_file = root.path.join(format!("hook-count-{pkind}"));
            let hook_script = hook_dir.join("pre-push");
            fs::write(
                &hook_script,
                format!("#!/bin/sh\necho x >> '{}'\nexit 1\n", count_file.display()),
            )
            .unwrap();
            fs::set_permissions(&hook_script, fs::Permissions::from_mode(0o755)).unwrap();
            let sys_file = root.path.join(format!("sys-hook-{pkind}"));
            fs::write(
                &sys_file,
                format!("[core]\n\thooksPath = {}\n", hook_dir.display()),
            )
            .unwrap();
            let sys_val = if pkind == "missing" {
                format!("{}/missing/../sys-hook-{pkind}", root.path.display())
            } else {
                format!("{}/../sys-hook-{pkind}", blocker.display())
            };
            let env = [("GIT_CONFIG_SYSTEM", sys_val.as_str())];

            let a_refs_before = root.git_ok(&a_norm, &git_bin, &["for-each-ref"]);
            let a_objs_before = count_objects(&root, &git_bin, &a_norm);
            let out = root.rush(&w_norm, "git push origin main", &path_env, &env);
            assert_eq!(
                out.code, 1,
                "{label}/hook-{pkind}: normal push should be rejected by pre-push hook, got code={} stdout={:?} stderr={:?}",
                out.code, out.stdout, out.stderr
            );
            let count = fs::read_to_string(&count_file)
                .unwrap_or_default()
                .lines()
                .count();
            assert_eq!(count, 1, "{label}/hook-{pkind}: hook must run exactly once");
            assert_eq!(
                root.git_ok(&a_norm, &git_bin, &["for-each-ref"]),
                a_refs_before,
                "{label}/hook-{pkind}: rejected push mutated repo A refs"
            );
            assert_eq!(
                count_objects(&root, &git_bin, &a_norm),
                a_objs_before,
                "{label}/hook-{pkind}: rejected push mutated repo A objects"
            );
            assert_eq!(root.git_ok(&b_norm, &git_bin, &["for-each-ref"]), "");

            let count_strict = root.path.join(format!("hook-count-{pkind}-strict"));
            fs::write(
                &hook_script,
                format!(
                    "#!/bin/sh\necho x >> '{}'\nexit 1\n",
                    count_strict.display()
                ),
            )
            .unwrap();
            let a_s_refs_before = root.git_ok(&a_strict, &git_bin, &["for-each-ref"]);
            let a_s_objs_before = count_objects(&root, &git_bin, &a_strict);
            assert_strict_fallback(&root, &w_strict, "git push origin main", &path_env, &env);
            assert!(
                !count_strict.exists(),
                "{label}/hook-{pkind}: strict fallback must not run hook"
            );
            assert_eq!(
                root.git_ok(&a_strict, &git_bin, &["for-each-ref"]),
                a_s_refs_before,
                "{label}/hook-{pkind}: strict fallback mutated repo A refs"
            );
            assert_eq!(
                count_objects(&root, &git_bin, &a_strict),
                a_s_objs_before,
                "{label}/hook-{pkind}: strict fallback mutated repo A objects"
            );
            assert_eq!(root.git_ok(&b_strict, &git_bin, &["for-each-ref"]), "");
        }
    }
}

#[test]
fn apple_developer_dir_raw_spelling_and_normal_paths() {
    let clt = Path::new("/Library/Developer/CommandLineTools");
    if !Path::new("/usr/bin/git").is_file() || !clt.is_dir() {
        skipped("Apple /usr/bin/git or CommandLineTools is not installed");
        return;
    }

    let root = TempRoot::new("apple-dev-raw-spelling");
    let absent = root.path.join("absent-system-gitconfig");
    let absent_s = absent.to_string_lossy().into_owned();
    let clt_alias = root.path.join("clt-alias");
    symlink(clt, &clt_alias).unwrap();
    let clt_s = clt.to_string_lossy().into_owned();
    let alias_s = clt_alias.to_string_lossy().into_owned();

    let run_clean = |cwd: &Path, program: &Path, args: &[&str], extra: &[(&str, &str)]| -> Out {
        let mut cmd = command(program);
        isolated(&mut cmd);
        cmd.args(args)
            .current_dir(cwd)
            .env("HOME", root.path.join("home"))
            .env("XDG_CONFIG_HOME", root.path.join("xdg"))
            .env("TMPDIR", root.path.join("tmp"))
            .env("RUSH_TRASH_DIR", root.path.join("trash"))
            .env("RUSH_DAEMON_DIR", root.path.join("daemon"))
            .env("PATH", "/usr/bin:/bin")
            .env("PWD", cwd)
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", &absent_s)
            .env_remove("GIT_CONFIG_NOSYSTEM")
            .env_remove("SDKROOT")
            .env_remove("DEVELOPER_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for &(k, v) in extra {
            cmd.env(k, v);
        }
        let o = cmd.output().expect("spawn child");
        Out {
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            code: code_or_signal(o.status),
        }
    };

    let init_with_untracked = |slot: &str| -> PathBuf {
        let dir = root.path.join(slot);
        fs::create_dir_all(&dir).unwrap();
        let init = run_clean(
            &dir,
            Path::new("/usr/bin/git"),
            &["init", "--template=", "-q", "-b", "main"],
            &[("DEVELOPER_DIR", clt_s.as_str())],
        );
        assert_eq!(init.code, 0, "init failed: {:?}", init.stderr);
        fs::write(dir.join("a.txt"), "base\n").unwrap();
        assert_eq!(
            run_clean(
                &dir,
                Path::new("/usr/bin/git"),
                &["add", "a.txt"],
                &[("DEVELOPER_DIR", clt_s.as_str())],
            )
            .code,
            0
        );
        assert_eq!(
            run_clean(
                &dir,
                Path::new("/usr/bin/git"),
                &[
                    "-c",
                    "user.name=Rush Test",
                    "-c",
                    "user.email=test@rush.local",
                    "commit",
                    "-q",
                    "-m",
                    "base",
                ],
                &[("DEVELOPER_DIR", clt_s.as_str())],
            )
            .code,
            0
        );
        fs::write(dir.join("newfile"), "untracked\n").unwrap();
        dir
    };

    // Normal spellings stay native under strict mode (read + write).
    let mut normal_dirs = vec![clt_s.clone(), format!("{clt_s}/")];
    let xcode_app = Path::new("/Applications/Xcode.app");
    let xcode_dev = xcode_app.join("Contents/Developer");
    if xcode_dev.is_dir() {
        normal_dirs.push(xcode_app.to_string_lossy().into_owned());
        normal_dirs.push(format!("{}/", xcode_app.display()));
        normal_dirs.push(xcode_dev.to_string_lossy().into_owned());
        normal_dirs.push(format!("{}/", xcode_dev.display()));
    }
    for (i, dev) in normal_dirs.iter().enumerate() {
        let repo = init_with_untracked(&format!("norm-{i}"));
        let env = [("DEVELOPER_DIR", dev.as_str()), ("RUSH_TOOL_STRICT", "1")];
        let rev = run_clean(&repo, Path::new(RUSH), &["-c", "git rev-parse HEAD"], &env);
        assert_eq!(
            rev.code, 0,
            "normal DEVELOPER_DIR={dev:?} rev-parse failed: stderr={:?}",
            rev.stderr
        );
        assert!(!rev.stderr.contains("not an in-process form"));

        let add = run_clean(&repo, Path::new(RUSH), &["-c", "git add newfile"], &env);
        assert_eq!(
            add.code, 0,
            "normal DEVELOPER_DIR={dev:?} git add failed: stderr={:?}",
            add.stderr
        );
        assert!(!add.stderr.contains("not an in-process form"));
        let cached = run_clean(
            &repo,
            Path::new("/usr/bin/git"),
            &["ls-files", "--cached"],
            &[("DEVELOPER_DIR", clt_s.as_str())],
        );
        assert!(
            cached.stdout.lines().any(|l| l == "newfile"),
            "normal DEVELOPER_DIR={dev:?}: expected newfile staged, got {:?}",
            cached.stdout
        );
    }

    // Unclean raw spellings must fall back before any write (strict -> 125, index unchanged).
    let mut bad_dirs = vec![
        (format!("{clt_s}/."), true),
        (format!("{clt_s}/./"), false),
        (format!("{clt_s}//"), false),
        ("/Library/Developer/./CommandLineTools".to_string(), false),
        ("/Library//Developer/CommandLineTools".to_string(), false),
        (format!("{alias_s}/."), true),
        // Apple's launcher compares the spelling: another name of the same folder is refused.
        (alias_s.clone(), true),
        (format!("{alias_s}/"), true),
    ];
    if Path::new("/library/developer/commandlinetools").is_dir() {
        bad_dirs.push(("/library/developer/commandlinetools".to_string(), true));
        // Only the last component differs, so the path still starts with an approved root.
        bad_dirs.push(("/Library/Developer/commandlinetools".to_string(), true));
        bad_dirs.push(("/Library/Developer/commandlinetools/".to_string(), true));
    }
    if xcode_dev.is_dir() {
        bad_dirs.push((format!("{}/.", xcode_app.display()), false));
        bad_dirs.push((format!("{}//", xcode_app.display()), false));
        bad_dirs.push((format!("{}/.", xcode_dev.display()), false));
        bad_dirs.push((format!("{}/./", xcode_dev.display()), false));
        bad_dirs.push((format!("{}//", xcode_dev.display()), false));
    }

    for (i, (dev, apple_rejects)) in bad_dirs.iter().enumerate() {
        // Strict mode check: exit 125, index byte-for-byte unchanged, newfile not staged.
        let repo_s = init_with_untracked(&format!("bad-strict-{i}"));
        let idx_path = repo_s.join(".git/index");
        let idx_before = fs::read(&idx_path).unwrap();
        let out_s = run_clean(
            &repo_s,
            Path::new(RUSH),
            &["-c", "git add newfile"],
            &[("DEVELOPER_DIR", dev.as_str()), ("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(
            out_s.code, 125,
            "bad DEVELOPER_DIR={dev:?}: expected strict 125, got {} stdout={:?} stderr={:?}",
            out_s.code, out_s.stdout, out_s.stderr
        );
        assert!(
            out_s.stderr.contains("rush: git: not an in-process form"),
            "bad DEVELOPER_DIR={dev:?}: unexpected strict stderr {:?}",
            out_s.stderr
        );
        assert_eq!(
            fs::read(&idx_path).unwrap(),
            idx_before,
            "bad DEVELOPER_DIR={dev:?}: strict fallback mutated index"
        );
        let cached_s = run_clean(
            &repo_s,
            Path::new("/usr/bin/git"),
            &["ls-files", "--cached"],
            &[("DEVELOPER_DIR", clt_s.as_str())],
        );
        assert!(
            !cached_s.stdout.lines().any(|l| l == "newfile"),
            "bad DEVELOPER_DIR={dev:?}: strict fallback staged newfile"
        );

        // Normal mode parity for cases where Apple's launcher itself refuses `/.`.
        if *apple_rejects {
            let repo_n = init_with_untracked(&format!("bad-norm-{i}"));
            let idx_n_path = repo_n.join(".git/index");
            let idx_n_before = fs::read(&idx_n_path).unwrap();
            let repo_o = init_with_untracked(&format!("bad-orig-{i}"));
            let orig = run_clean(
                &repo_o,
                Path::new("/usr/bin/git"),
                &["add", "newfile"],
                &[("DEVELOPER_DIR", dev.as_str())],
            );
            let norm = run_clean(
                &repo_n,
                Path::new(RUSH),
                &["-c", "git add newfile"],
                &[("DEVELOPER_DIR", dev.as_str())],
            );
            assert_eq!(orig.code, 1, "expected Apple git to reject {dev:?}");
            assert_eq!(
                (norm.code, norm.stdout.as_str(), norm.stderr.as_str()),
                (orig.code, orig.stdout.as_str(), orig.stderr.as_str()),
                "normal mode parity mismatch for {dev:?}"
            );
            assert_eq!(
                fs::read(&idx_n_path).unwrap(),
                idx_n_before,
                "bad DEVELOPER_DIR={dev:?}: normal mode mutated index"
            );
        }
    }

    // Also verify unclean GIT_CONFIG_SYSTEM raw spellings fall back under strict mode.
    let real_sys = root.path.join("real-sys.cfg");
    fs::write(&real_sys, "[core]\n\tabbrev = 12\n").unwrap();
    for (i, sys_val) in [
        format!("{}/.", real_sys.display()),
        format!("{}/", real_sys.display()),
        format!("{}/./real-sys.cfg", root.path.display()),
        format!("{}//real-sys.cfg", root.path.display()),
    ]
    .iter()
    .enumerate()
    {
        let repo_sys = init_with_untracked(&format!("bad-sys-{i}"));
        let idx_path = repo_sys.join(".git/index");
        let idx_before = fs::read(&idx_path).unwrap();
        let out = run_clean(
            &repo_sys,
            Path::new(RUSH),
            &["-c", "git add newfile"],
            &[
                ("DEVELOPER_DIR", clt_s.as_str()),
                ("GIT_CONFIG_SYSTEM", sys_val.as_str()),
                ("RUSH_TOOL_STRICT", "1"),
            ],
        );
        assert_eq!(
            out.code, 125,
            "bad GIT_CONFIG_SYSTEM={sys_val:?}: expected strict 125, got {} stderr={:?}",
            out.code, out.stderr
        );
        assert!(out.stderr.contains("rush: git: not an in-process form"));
        assert_eq!(
            fs::read(&idx_path).unwrap(),
            idx_before,
            "bad GIT_CONFIG_SYSTEM={sys_val:?}: strict fallback mutated index"
        );
    }
}

/// A Mac with only the Command Line Tools can have no `/var/db/xcode_select_link`. Apple's
/// launcher then uses the Command Line Tools, so the usual commands must stay native.
#[test]
fn apple_clt_without_a_selected_developer_dir_stays_native() {
    let clt_git = Path::new("/Library/Developer/CommandLineTools/usr/bin/git");
    if fs::symlink_metadata("/var/db/xcode_select_link").is_ok()
        || fs::symlink_metadata("/Applications/Xcode.app").is_ok()
        || !Path::new("/usr/bin/git").is_file()
        || !clt_git.is_file()
    {
        skipped("this computer does not use the Command Line Tools by default");
        return;
    }
    let root = TempRoot::new("apple-clt-default");
    let repo = root.init_repo("repo", clt_git);
    let head = root.git_ok(&repo, clt_git, &["rev-parse", "HEAD"]);
    for nosystem in ["0", "1"] {
        let out = root.rush(
            &repo,
            "git rev-parse HEAD",
            "/usr/bin:/bin",
            &[
                ("DEVELOPER_DIR", ""),
                ("SDKROOT", ""),
                ("GIT_CONFIG_NOSYSTEM", nosystem),
                ("RUSH_TOOL_STRICT", "1"),
            ],
        );
        assert_eq!(out.code, 0, "NOSYSTEM={nosystem}: {}", out.stderr);
        assert_eq!(out.stdout, head);
    }
}
