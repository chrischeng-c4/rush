//! Issue 331: Git 2.54 config-defined hooks (`hook.<name>.command` / `hook.<name>.event`)
//! and file / `core.hooksPath` hooks must never be bypassed by native git commands. Any command
//! that can trigger a hook must fall back to official git 2.54.0 before producing
//! any side effect, recording only a fixed fallback reason without leaking hook names, events,
//! or commands.

mod common;

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, FileTimes};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Out, RUSH};

const SYSTEM_GIT: &str = "/usr/bin/git";
const OFFICIAL_GIT_VERSION: &str = "2.54.0";
const PRIVATE: &str = "zqprivate";

fn mkdtemp(prefix: &str) -> PathBuf {
    // Keep root path short for UnixDatagram `telem.sock`.
    let mut tmpl = format!("/tmp/{prefix}-XXXXXX\0").into_bytes();
    let ptr = unsafe { libc::mkdtemp(tmpl.as_mut_ptr().cast()) };
    assert!(!ptr.is_null(), "mkdtemp failed for {prefix}");
    tmpl.pop();
    PathBuf::from(OsString::from_vec(tmpl))
}

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
    xdg: PathBuf,
    tmp: PathBuf,
    trash: PathBuf,
    daemon: PathBuf,
    repo: PathBuf,
    bare: PathBuf,
    log: PathBuf,
    rec: PathBuf,
    git: OfficialGit,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn rewrite_file_roots(path: &Path, olds: &[String], new_root: &str) {
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    let Ok(mut text) = String::from_utf8(bytes) else {
        return;
    };
    let mut changed = false;
    for old in olds {
        if !old.is_empty() && old != new_root && text.contains(old.as_str()) {
            text = text.replace(old.as_str(), new_root);
            changed = true;
        }
    }
    if changed {
        let mode = fs::metadata(path).unwrap().permissions().mode();
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
}

fn rewrite_dir_files(dir: &Path, olds: &[String], new_root: &str) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.filter_map(|e| e.ok()) {
        let p = entry.path();
        if p.is_file() {
            rewrite_file_roots(&p, olds, new_root);
        }
    }
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let root = mkdtemp("rgh");
        let home = root.join("h");
        let xdg = root.join("x");
        let tmp = root.join("tmp");
        let trash = root.join("t");
        let daemon = root.join("d");
        let repo = root.join("repo");
        let bare = root.join("remote.git");
        let log = root.join(format!("{tag}.log"));
        let rec = root.join("rec.sh");
        for d in [&home, &xdg, &tmp, &trash, &daemon, &repo, &bare] {
            fs::create_dir_all(d).unwrap();
        }
        fs::set_permissions(&daemon, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            &rec,
            "#!/bin/sh\nlog=\"$1\"; ev=\"$2\"; shift 2\nprintf \"%s(%s)\\n\" \"$ev\" \"$*\" >> \"$log\"\nexit 0\n",
        )
        .unwrap();
        fs::set_permissions(&rec, fs::Permissions::from_mode(0o755)).unwrap();

        let git = verify_official_git_254().clone();
        let s = Sandbox {
            root,
            home,
            xdg,
            tmp,
            trash,
            daemon,
            repo,
            bare,
            log,
            rec,
            git,
        };
        s.git_ok_in(
            &s.bare,
            &["init", "-q", "--bare", "--template=", "-b", "main"],
        );
        s.git_ok(&["init", "-q", "--template=", "-b", "main"]);
        assert_no_template_hooks(&s.repo.join(".git/hooks"));
        assert_no_template_hooks(&s.bare.join("hooks"));
        s.git_ok(&["config", "maintenance.auto", "false"]);
        s.git_ok_in(&s.bare, &["config", "maintenance.auto", "false"]);
        let url = format!("file://{}", s.bare.display());
        s.git_ok(&["remote", "add", "origin", &url]);
        fs::write(s.repo.join("a.txt"), "one\n").unwrap();
        s.git_ok(&["add", "a.txt"]);
        s.git_ok(&["commit", "-q", "-m", "c1"]);
        s
    }

    fn copy_with_new_root(&self) -> Self {
        let root = mkdtemp("rgh-c");
        let st = common::command("/bin/cp")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .env("HOME", &self.home)
            .env("TMPDIR", &self.tmp)
            .args(["-Rp"])
            .arg(self.root.join("."))
            .arg(&root)
            .status()
            .unwrap();
        assert!(st.success(), "/bin/cp failed: {st}");

        let daemon = root.join("d");
        fs::set_permissions(&daemon, fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_file(daemon.join("telem.sock"));

        let copy = Sandbox {
            home: root.join("h"),
            xdg: root.join("x"),
            tmp: root.join("tmp"),
            trash: root.join("t"),
            daemon,
            repo: root.join("repo"),
            bare: root.join("remote.git"),
            log: root.join(self.log.file_name().unwrap()),
            rec: root.join("rec.sh"),
            git: self.git.clone(),
            root,
        };
        let _ = fs::remove_file(&copy.log);

        let mut olds = vec![self.root.to_string_lossy().into_owned()];
        if let Ok(canon) = fs::canonicalize(&self.root) {
            let cs = canon.to_string_lossy().into_owned();
            if !olds.contains(&cs) {
                olds.push(cs);
            }
        }
        let new_root = copy.root.to_string_lossy().into_owned();

        rewrite_file_roots(&copy.repo.join(".git/config"), &olds, &new_root);
        rewrite_file_roots(&copy.bare.join("config"), &olds, &new_root);
        rewrite_dir_files(&copy.repo.join(".git/hooks"), &olds, &new_root);
        rewrite_dir_files(&copy.bare.join("hooks"), &olds, &new_root);
        rewrite_dir_files(&copy.root.join("custom-hooks"), &olds, &new_root);
        rewrite_file_roots(&copy.home.join(".gitconfig"), &olds, &new_root);
        rewrite_file_roots(&copy.xdg.join("git/config"), &olds, &new_root);
        if let Ok(rd) = fs::read_dir(&copy.root) {
            for entry in rd.filter_map(|e| e.ok()) {
                let p = entry.path();
                if p.is_file() {
                    if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                        if matches!(ext, "cfg" | "gitconfig") {
                            rewrite_file_roots(&p, &olds, &new_root);
                        }
                    }
                }
            }
        }

        let want_url = format!("file://{}", copy.bare.display());
        copy.git_ok(&["config", "remote.origin.url", &want_url]);
        assert_ne!(copy.bare, self.bare);
        assert_eq!(
            copy.git_ok(&["remote", "get-url", "origin"]).trim(),
            want_url
        );
        copy
    }

    fn base_env(&self, more: &[(&str, &str)], remove: &[&str]) -> Vec<(String, String)> {
        let mut env = vec![
            ("PATH".to_string(), self.git.path_env().to_string()),
            ("HOME".to_string(), self.home.to_string_lossy().into_owned()),
            (
                "XDG_CONFIG_HOME".to_string(),
                self.xdg.to_string_lossy().into_owned(),
            ),
            (
                "TMPDIR".to_string(),
                self.tmp.to_string_lossy().into_owned(),
            ),
            (
                "RUSH_TRASH_DIR".to_string(),
                self.trash.to_string_lossy().into_owned(),
            ),
            (
                "RUSH_DAEMON_DIR".to_string(),
                self.daemon.to_string_lossy().into_owned(),
            ),
            ("RUSH_GWS_API_BASE".to_string(), "refused".to_string()),
            ("LC_ALL".to_string(), "C".to_string()),
            ("LANG".to_string(), "C".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
            ("GIT_AUTHOR_NAME".to_string(), "Tester".to_string()),
            ("GIT_AUTHOR_EMAIL".to_string(), "t@t.invalid".to_string()),
            ("GIT_COMMITTER_NAME".to_string(), "Tester".to_string()),
            ("GIT_COMMITTER_EMAIL".to_string(), "t@t.invalid".to_string()),
            (
                "GIT_AUTHOR_DATE".to_string(),
                "1734150000 +0800".to_string(),
            ),
            (
                "GIT_COMMITTER_DATE".to_string(),
                "1734150000 +0800".to_string(),
            ),
        ];
        env.retain(|(k, _)| !remove.contains(&k.as_str()));
        for (k, v) in more {
            if let Some(slot) = env.iter_mut().find(|(ek, _)| ek == k) {
                slot.1 = (*v).to_string();
            } else {
                env.push(((*k).to_string(), (*v).to_string()));
            }
        }
        env
    }

    fn run_in_ex(
        &self,
        cwd: &Path,
        program: &Path,
        args: &[&str],
        more: &[(&str, &str)],
        remove: &[&str],
    ) -> Out {
        let mut cmd = common::command(program);
        cmd.env_clear().current_dir(cwd).env("PWD", cwd).args(args);
        for (k, v) in self.base_env(more, remove) {
            cmd.env(k, v);
        }
        #[cfg(debug_assertions)]
        if let Some(dir) = (program == Path::new(RUSH))
            .then_some(self.git.standard_dir.as_deref())
            .flatten()
        {
            cmd.env("RUSH_TEST_STANDARD_DIR", dir);
        }
        let out = cmd.output().expect("spawn");
        Out {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            code: common::code_or_signal(out.status),
        }
    }

    fn git_in(&self, cwd: &Path, args: &[&str], more: &[(&str, &str)]) -> Out {
        self.run_in_ex(cwd, &self.git.bin, args, more, &[])
    }

    fn git_ok_in(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.git_in(cwd, args, &[]);
        assert_eq!(out.code, 0, "git {args:?}: {}", out.stderr);
        out.stdout
    }

    fn git_ok(&self, args: &[&str]) -> String {
        self.git_ok_in(&self.repo, args)
    }

    fn bare_refs(&self) -> String {
        let out = self.git_in(&self.bare, &["show-ref"], &[]);
        assert!(
            matches!(out.code, 0 | 1),
            "show-ref failed ({}): {}",
            out.code,
            out.stderr
        );
        out.stdout.trim().to_string()
    }

    fn bare_objects(&self) -> String {
        let out = self.git_in(
            &self.bare,
            &["cat-file", "--batch-all-objects", "--batch-check"],
            &[],
        );
        assert_eq!(out.code, 0, "cat-file failed: {}", out.stderr);
        let mut lines: Vec<&str> = out.stdout.lines().collect();
        lines.sort_unstable();
        lines.join("\n")
    }

    fn norm(&self, text: &str) -> String {
        let mut out = text.replace(&self.root.to_string_lossy().into_owned(), "<ROOT>");
        if let Ok(canon) = fs::canonicalize(&self.root) {
            out = out.replace(&canon.to_string_lossy().into_owned(), "<ROOT>");
        }
        out
    }

    fn rush_in(&self, cwd: &Path, cmd: &str, more: &[(&str, &str)]) -> Out {
        self.run_in_ex(cwd, Path::new(RUSH), &["-c", cmd], more, &[])
    }

    fn rush(&self, cmd: &str, more: &[(&str, &str)]) -> Out {
        self.rush_in(&self.repo, cmd, more)
    }

    fn packets(&self, run: impl FnOnce()) -> Vec<String> {
        let path = self.daemon.join("telem.sock");
        let _ = fs::remove_file(&path);
        let socket = UnixDatagram::bind(&path).unwrap();
        socket.set_nonblocking(true).unwrap();
        run();
        let mut list = Vec::new();
        let mut buf = [0; 4096];
        while let Ok(n) = socket.recv(&mut buf) {
            let packet = String::from_utf8(buf[..n].to_vec()).unwrap();
            if packet.contains("\"ev\":\"git\"") {
                list.push(packet);
            }
        }
        list
    }

    fn strict_run_ex(
        &self,
        cwd: &Path,
        cmd: &str,
        more: &[(&str, &str)],
        remove: &[&str],
    ) -> (Out, Vec<String>) {
        let mut vars = more.to_vec();
        vars.push(("RUSH_TOOL_STRICT", "1"));
        let mut out = None;
        let pkts = self.packets(|| {
            out = Some(self.run_in_ex(cwd, Path::new(RUSH), &["-c", cmd], &vars, remove));
        });
        (out.unwrap(), pkts)
    }

    fn strict_run(&self, cwd: &Path, cmd: &str, more: &[(&str, &str)]) -> (Out, Vec<String>) {
        self.strict_run_ex(cwd, cmd, more, &[])
    }

    fn reasons_in_ex(
        &self,
        cwd: &Path,
        cmd: &str,
        more: &[(&str, &str)],
        remove: &[&str],
    ) -> (Out, Vec<String>) {
        let mut out = None;
        let pkts = self.packets(|| {
            out = Some(self.run_in_ex(cwd, Path::new(RUSH), &["-c", cmd], more, remove));
        });
        let value = |packet: &str, key: &str| {
            let rest = packet.split(&format!("\"{key}\":\"")).nth(1).unwrap();
            rest.split('"').next().unwrap().to_string()
        };
        let reasons = pkts
            .iter()
            .map(|p| format!("{} {}", value(p, "command"), value(p, "reason")))
            .collect();
        (out.unwrap(), reasons)
    }

    fn reasons_in(&self, cwd: &Path, cmd: &str, more: &[(&str, &str)]) -> (Out, Vec<String>) {
        self.reasons_in_ex(cwd, cmd, more, &[])
    }

    fn append_config(&self, path: &Path, text: &str) {
        let mut cur = fs::read_to_string(path).unwrap_or_default();
        cur.push_str(text);
        if !cur.ends_with('\n') {
            cur.push('\n');
        }
        fs::write(path, cur).unwrap();
    }

    fn rec_cfg(&self, name: &str, event: &str) -> String {
        format!(
            "[hook \"{name}\"]\n\tevent = {event}\n\tcommand = {} {} {event}\n",
            self.rec.display(),
            self.log.display()
        )
    }

    fn read_events(&self) -> Vec<String> {
        let Ok(text) = fs::read_to_string(&self.log) else {
            return Vec::new();
        };
        let _ = fs::remove_file(&self.log);
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    }

    fn write_hook_in(&self, hooks_dir: &Path, name: &str) {
        let path = hooks_dir.join(name);
        fs::create_dir_all(hooks_dir).unwrap();
        let body = format!(
            "#!/bin/sh\nprintf \"%s(%s)\\n\" \"{name}\" \"$*\" >> \"{}\"\nexit 0\n",
            self.log.display()
        );
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn index_ino(&self) -> u64 {
        fs::metadata(self.repo.join(".git/index")).unwrap().ino()
    }

    fn index_bytes(&self) -> Vec<u8> {
        fs::read(self.repo.join(".git/index")).unwrap()
    }

    fn write_file_hook(&self, git_dir: &Path, name: &str) {
        self.write_hook_in(&git_dir.join("hooks"), name);
    }
}

fn assert_no_template_hooks(hooks_dir: &Path) {
    if let Ok(rd) = fs::read_dir(hooks_dir) {
        let entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        assert!(
            entries.is_empty(),
            "unexpected template hooks in {}: {:?}",
            hooks_dir.display(),
            entries.iter().map(|e| e.file_name()).collect::<Vec<_>>()
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OfficialGit {
    bin: PathBuf,
    standard_dir: Option<PathBuf>,
    path_env: String,
}

impl OfficialGit {
    fn path_env(&self) -> &str {
        &self.path_env
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GitCandidate {
    bin: PathBuf,
    needs_standard_dir: bool,
}

fn resolve_candidate_bin(cand: &GitCandidate) -> Result<(PathBuf, PathBuf), String> {
    let candidate = &cand.bin;
    let file_name = candidate
        .file_name()
        .ok_or_else(|| format!("{}: missing executable file name", candidate.display()))?;
    let raw_parent = candidate
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if cand.needs_standard_dir && raw_parent.to_str().is_none() {
        return Err(format!(
            "{}: non-UTF-8 directory cannot be used in PATH",
            raw_parent.display()
        ));
    }
    let canon_parent = fs::canonicalize(raw_parent).map_err(|e| {
        format!(
            "{}: cannot canonicalize parent dir: {e}",
            candidate.display()
        )
    })?;
    Ok((canon_parent.join(file_name), canon_parent))
}

fn build_path_env(standard_dir: Option<&Path>) -> Result<String, String> {
    let Some(dir) = standard_dir else {
        return Ok("/usr/bin:/bin".to_string());
    };
    let s = dir.to_str().ok_or_else(|| {
        format!(
            "{}: non-UTF-8 directory cannot be used in PATH",
            dir.display()
        )
    })?;
    if s.is_empty() || s.contains(':') || s.contains('\0') {
        return Err(format!(
            "{}: directory cannot be used in PATH (empty, ':', or NUL)",
            dir.display()
        ));
    }
    Ok(format!("{s}:/usr/bin:/bin"))
}

fn is_exact_git_version(stdout: &str, want: &str) -> bool {
    let line = stdout.trim_end_matches(['\r', '\n']);
    if line.contains(['\r', '\n']) {
        return false;
    }
    let Some(rest) = line.strip_prefix("git version ") else {
        return false;
    };
    let token = rest
        .split_once(|c: char| c.is_ascii_whitespace())
        .map_or(rest, |(first, _)| first);
    token == want
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
}

fn probe_git_254(candidate: &Path) -> Result<(), String> {
    if !is_executable_file(candidate) {
        return Err(format!("{}: not an executable file", candidate.display()));
    }
    let out = common::command(candidate)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("--version")
        .output()
        .map_err(|e| format!("{}: failed to execute: {e}", candidate.display()))?;
    if !out.status.success() {
        return Err(format!(
            "{}: exited with status {}",
            candidate.display(),
            out.status
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !is_exact_git_version(&stdout, OFFICIAL_GIT_VERSION) {
        return Err(format!(
            "{}: expected git version {OFFICIAL_GIT_VERSION}, got {:?}",
            candidate.display(),
            stdout.trim()
        ));
    }
    Ok(())
}

fn git_suite_cache_from(suite_dir: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(dir) = suite_dir.filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    home.filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join("Library/Caches/rush/git-suite"))
}

fn official_git_candidates(
    allow_cached: bool,
    suite_dir: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Vec<GitCandidate> {
    let mut candidates = vec![GitCandidate {
        bin: PathBuf::from(SYSTEM_GIT),
        needs_standard_dir: false,
    }];
    if let Some(cache) = allow_cached
        .then(|| git_suite_cache_from(suite_dir, home))
        .flatten()
    {
        candidates.push(GitCandidate {
            bin: cache.join("inst/bin/git"),
            needs_standard_dir: true,
        });
    }
    candidates
}

fn select_official_git(candidates: &[GitCandidate]) -> Result<OfficialGit, String> {
    let mut reasons = Vec::new();
    for cand in candidates {
        let (resolved_bin, canon_parent) = match resolve_candidate_bin(cand) {
            Ok(pair) => pair,
            Err(why) => {
                reasons.push(why);
                continue;
            }
        };
        let standard_dir = cand.needs_standard_dir.then_some(canon_parent);
        let path_env = match build_path_env(standard_dir.as_deref()) {
            Ok(p) => p,
            Err(why) => {
                reasons.push(why);
                continue;
            }
        };
        match probe_git_254(&resolved_bin) {
            Ok(()) => {
                return Ok(OfficialGit {
                    bin: resolved_bin,
                    standard_dir,
                    path_env,
                });
            }
            Err(why) => reasons.push(why),
        }
    }
    Err(format!(
        "no official git {OFFICIAL_GIT_VERSION} found \
         (run `cargo run --example git_suite -- prepare`):\n{}",
        reasons.join("\n")
    ))
}

fn verify_official_git_254() -> &'static OfficialGit {
    static SELECTED: OnceLock<Result<OfficialGit, String>> = OnceLock::new();
    let res = SELECTED.get_or_init(|| {
        let suite_dir = std::env::var_os("RUSH_GIT_SUITE_DIR");
        let home = std::env::var_os("HOME");
        let candidates = official_git_candidates(
            cfg!(debug_assertions),
            suite_dir.as_deref(),
            home.as_deref(),
        );
        select_official_git(&candidates)
    });
    match res {
        Ok(git) => git,
        Err(msg) => panic!("{msg}"),
    }
}

const NATIVE_READ_CMDS: &[&str] = &[
    "git rev-parse HEAD",
    "git ls-files",
    "git ls-tree HEAD",
    "git branch",
    "git branch --show-current",
    "git show --name-only HEAD~1",
    "git log -1",
    "git grep one",
    "git worktree list",
    "git diff --cached",
    "git diff --staged",
    "git diff HEAD~1 HEAD",
];

fn assert_native_reads(s: &Sandbox, extra: &[(&str, &str)], ctx: &str) {
    let idx_before = s.index_ino();
    for cmd in NATIVE_READ_CMDS {
        let (out, reasons) = s.reasons_in(&s.repo, cmd, extra);
        assert_eq!(out.code, 0, "{ctx}{cmd}: {}", out.stderr);
        assert!(reasons.is_empty(), "{ctx}{cmd}: {reasons:?}");
        assert!(s.read_events().is_empty(), "{ctx}{cmd}");
        assert_eq!(s.index_ino(), idx_before, "{ctx}{cmd}");
    }
}

fn count_loose_objects(git_dir: &Path) -> usize {
    let obj_dir = git_dir.join("objects");
    let mut n = 0;
    let Ok(rd) = fs::read_dir(&obj_dir) else {
        return 0;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
            if let Ok(sub) = fs::read_dir(e.path()) {
                n += sub.filter_map(|x| x.ok()).count();
            }
        }
    }
    n
}

fn make_stat_dirty(path: &Path) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .saturating_sub(120);
    let f = File::open(path).unwrap();
    f.set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(secs)))
        .unwrap();
}

fn settle() {
    std::thread::sleep(Duration::from_millis(1100));
}

#[test]
fn push_respects_config_hooks_across_sources() {
    verify_official_git_254();

    // 1. Control group: no hooks -> runs natively under RUSH_TOOL_STRICT=1
    {
        let s = Sandbox::new("push-ctrl");
        let (out, reasons) = s.reasons_in(
            &s.repo,
            "git push origin main",
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(out.code, 0, "stderr={}", out.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
        assert!(!s.bare_refs().is_empty());
    }

    // 2. Repo, global (GIT_CONFIG_GLOBAL & ~/.gitconfig), include, includeIf, -c, worktree config
    let sources: Vec<(&str, &str, &str)> = vec![
        ("repo", "repo", "push hook"),
        ("global_env", "global_env", "push hook"),
        ("global_home", "global_home", "push hook"),
        ("include", "include", "push hook"),
        ("include_if", "include_if", "push hook"),
        ("dash_c", "dash_c", "push global-option"),
        ("worktree_cfg", "worktree_cfg", "push config-extensions"),
        ("linked_wt_repo", "linked_wt_repo", "push hook"),
    ];
    let cfg_text = "[hook \"chk\"]\n\tcommand = false\n\tevent = pre-push\n";
    for (label, mode, want_reason) in sources {
        let base = Sandbox::new(&format!("push-{label}"));
        let mut extra_key_val: Option<(&str, String)> = None;
        let mut remove_env: Vec<&str> = Vec::new();
        let mut cmd = "git push origin main".to_string();
        let mut git_args = vec!["push", "origin", "main"];
        match mode {
            "repo" => base.append_config(&base.repo.join(".git/config"), cfg_text),
            "global_env" => {
                let gfile = base.root.join("global.gitconfig");
                fs::write(&gfile, cfg_text).unwrap();
                extra_key_val = Some(("GIT_CONFIG_GLOBAL", gfile.to_string_lossy().into_owned()));
            }
            "global_home" => {
                fs::write(base.home.join(".gitconfig"), cfg_text).unwrap();
                remove_env.push("GIT_CONFIG_GLOBAL");
            }
            "include" => {
                let inc = base.root.join("inc.cfg");
                fs::write(&inc, cfg_text).unwrap();
                base.append_config(
                    &base.repo.join(".git/config"),
                    &format!("[include]\n\tpath = {}\n", inc.display()),
                );
            }
            "include_if" => {
                let inc = base.root.join("inc_if.cfg");
                fs::write(&inc, cfg_text).unwrap();
                base.append_config(
                    &base.repo.join(".git/config"),
                    &format!(
                        "[includeIf \"onbranch:main\"]\n\tpath = {}\n",
                        inc.display()
                    ),
                );
            }
            "dash_c" => {
                cmd = "git -c hook.chk.event=pre-push -c hook.chk.command=false push origin main"
                    .to_string();
                git_args = vec![
                    "-c",
                    "hook.chk.event=pre-push",
                    "-c",
                    "hook.chk.command=false",
                    "push",
                    "origin",
                    "main",
                ];
            }
            "worktree_cfg" => {
                cmd = "git push origin wtb".to_string();
                git_args = vec!["push", "origin", "wtb"];
            }
            "linked_wt_repo" => {
                base.append_config(&base.repo.join(".git/config"), cfg_text);
                cmd = "git push origin wtb".to_string();
                git_args = vec!["push", "origin", "wtb"];
            }
            _ => unreachable!(),
        }

        let s_strict = base.copy_with_new_root();
        let s_git = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();
        assert_ne!(s_git.bare, s_rush.bare);

        let setup_cwd = |s: &Sandbox| -> PathBuf {
            match mode {
                "worktree_cfg" => {
                    let wt = s.root.join("wt_cfg");
                    s.git_ok(&["config", "extensions.worktreeConfig", "true"]);
                    s.git_ok(&["worktree", "add", "-q", "-b", "wtb", wt.to_str().unwrap()]);
                    s.git_ok_in(&wt, &["config", "--worktree", "hook.chk.event", "pre-push"]);
                    s.git_ok_in(&wt, &["config", "--worktree", "hook.chk.command", "false"]);
                    wt
                }
                "linked_wt_repo" => {
                    let wt = s.root.join("wt_inh");
                    s.git_ok(&["worktree", "add", "-q", "-b", "wtb", wt.to_str().unwrap()]);
                    wt
                }
                _ => s.repo.clone(),
            }
        };

        let env_for = |s: &Sandbox| -> Vec<(&str, String)> {
            match &extra_key_val {
                Some((k, v)) => {
                    let old = base.root.to_string_lossy().into_owned();
                    let new = s.root.to_string_lossy().into_owned();
                    vec![(*k, v.replace(&old, &new))]
                }
                None => Vec::new(),
            }
        };

        let cwd_s = setup_cwd(&s_strict);
        let env_s = env_for(&s_strict);
        let env_s_ref: Vec<(&str, &str)> = env_s.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (strict, strict_pkts) = s_strict.strict_run_ex(&cwd_s, &cmd, &env_s_ref, &remove_env);
        assert_eq!(strict.code, 125, "{label}: {}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{label}: {strict_pkts:?}");
        assert_eq!(s_strict.bare_refs(), "", "{label}");
        assert_eq!(count_loose_objects(&s_strict.bare), 0, "{label}");

        let cwd_g = setup_cwd(&s_git);
        let env_g = env_for(&s_git);
        let env_g_ref: Vec<(&str, &str)> = env_g.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let want = s_git.run_in_ex(&cwd_g, &s_git.git.bin, &git_args, &env_g_ref, &remove_env);
        assert_eq!(want.code, 1, "{label}: stderr={}", want.stderr);
        assert_eq!(s_git.bare_refs(), "", "{label}");
        assert_eq!(count_loose_objects(&s_git.bare), 0, "{label}");

        let cwd_r = setup_cwd(&s_rush);
        let env_r = env_for(&s_rush);
        let env_r_ref: Vec<(&str, &str)> = env_r.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (got, reasons) = s_rush.reasons_in_ex(&cwd_r, &cmd, &env_r_ref, &remove_env);
        assert_eq!(got.code, want.code, "{label}: stderr={}", got.stderr);
        assert_eq!(reasons, [want_reason], "{label}");
        assert_eq!(s_rush.bare_refs(), "", "{label}");
        assert_eq!(count_loose_objects(&s_rush.bare), 0, "{label}");
    }

    // 3. Recording pre-push & reference-transaction: exact count, args, refs, objects parity
    {
        let base = Sandbox::new("push-rec");
        let cfg = format!(
            "{}{}",
            base.rec_cfg("pp", "pre-push"),
            base.rec_cfg("rt", "reference-transaction")
        );
        base.append_config(&base.repo.join(".git/config"), &cfg);
        let s_strict = base.copy_with_new_root();
        let s_git = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();
        assert_ne!(s_git.bare, s_rush.bare);

        let (strict, strict_pkts) =
            s_strict.strict_run(&s_strict.repo, "git push origin main", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert!(s_strict.read_events().is_empty());
        assert_eq!(s_strict.bare_refs(), "");
        assert_eq!(count_loose_objects(&s_strict.bare), 0);

        let want = s_git.git_in(&s_git.repo, &["push", "origin", "main"], &[]);
        let want_evs: Vec<String> = s_git
            .read_events()
            .into_iter()
            .map(|e| s_git.norm(&e))
            .collect();
        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, "git push origin main", &[]);
        let got_evs: Vec<String> = s_rush
            .read_events()
            .into_iter()
            .map(|e| s_rush.norm(&e))
            .collect();
        assert_eq!(want.code, 0, "stderr={}", want.stderr);
        assert_eq!(got.code, want.code, "stderr={}", got.stderr);
        assert_eq!(reasons, ["push hook"]);
        assert_eq!(got_evs, want_evs);
        assert_eq!(
            got_evs
                .iter()
                .filter(|e| e.starts_with("pre-push("))
                .count(),
            1
        );
        assert!(
            got_evs
                .iter()
                .any(|e| e == "pre-push(origin file://<ROOT>/remote.git)"),
            "{got_evs:?}"
        );
        assert_eq!(s_rush.bare_refs(), s_git.bare_refs());
        assert!(s_rush.bare_refs().contains("refs/heads/main"));
        assert_eq!(s_rush.bare_objects(), s_git.bare_objects());
        let objs = count_loose_objects(&s_rush.bare);
        assert_eq!(objs, count_loose_objects(&s_git.bare));
        assert!(objs > 0);
    }

    // 4. Remote bare repo config hook.* and core.hooksPath (all owned paths, independent copies)
    {
        let base = Sandbox::new("push-remote-hook");
        base.append_config(
            &base.bare.join("config"),
            "[hook \"srv\"]\n\tcommand = false\n\tevent = pre-receive\n",
        );
        let s_strict = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();
        let (strict, strict_pkts) =
            s_strict.strict_run(&s_strict.repo, "git push origin main", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(s_strict.bare_refs(), "");
        assert_eq!(count_loose_objects(&s_strict.bare), 0);

        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, "git push origin main", &[]);
        assert_eq!(got.code, 1, "stderr={}", got.stderr);
        assert_eq!(reasons, ["push hook"]);
        assert_eq!(s_rush.bare_refs(), "");
    }
    {
        let base = Sandbox::new("push-remote-hp");
        let no_hooks = base.root.join("no-hooks");
        base.append_config(
            &base.bare.join("config"),
            &format!("[core]\n\thooksPath = {}\n", no_hooks.display()),
        );
        let s_strict = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();
        let (strict, strict_pkts) =
            s_strict.strict_run(&s_strict.repo, "git push origin main", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(s_strict.bare_refs(), "");
        assert_eq!(count_loose_objects(&s_strict.bare), 0);

        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, "git push origin main", &[]);
        assert_eq!(got.code, 0, "stderr={}", got.stderr);
        assert_eq!(reasons, ["push config-hooks-path"]);
        assert!(s_rush.bare_refs().contains("refs/heads/main"));
    }
}

// #328 supplies the system config layers to the #331 hook gate. Keep each
// execution in its own work repo and bare destination, including native controls.
#[test]
fn push_respects_system_hooks_and_remaining_config_sources() {
    let cases = [
        ("system", "pre-push", "push hook"),
        ("system-include", "pre-push", "push hook"),
        ("system-include-if", "pre-push", "push hook"),
        ("system-hooks-path", "pre-push", "push config-hooks-path"),
        ("system-nomatch", "", "push config-include"),
        ("system-skip", "", ""),
        ("xdg", "pre-push", "push hook"),
        ("home-config", "pre-push", "push hook"),
        ("config-count", "pre-push", "push git-env"),
        ("remote-include", "pre-receive", "push hook"),
    ];

    for (source, event, expected_reason) in cases {
        let prepare = || {
            let s = Sandbox::new(source);
            let mut vars = Vec::new();
            let mut remove = Vec::new();
            let cfg = s.rec_cfg("probe", "pre-push");
            if source.starts_with("system") {
                let sys = s.root.join("system.cfg");
                let inc = s.root.join("included.cfg");
                fs::write(&inc, &cfg).unwrap();
                let text = match source {
                    "system" => cfg,
                    "system-include" | "system-skip" => {
                        "[include]\n\tpath = included.cfg\n".to_string()
                    }
                    "system-include-if" => {
                        "[includeIf \"onbranch:main\"]\n\tpath = included.cfg\n".to_string()
                    }
                    "system-nomatch" => {
                        "[includeIf \"onbranch:never\"]\n\tpath = included.cfg\n".to_string()
                    }
                    "system-hooks-path" => {
                        let hooks = s.root.join("custom-hooks");
                        s.write_hook_in(&hooks, "pre-push");
                        fs::write(&inc, format!("[core]\n\thooksPath = {}\n", hooks.display()))
                            .unwrap();
                        "[include]\n\tpath = included.cfg\n".to_string()
                    }
                    _ => unreachable!(),
                };
                fs::write(&sys, text).unwrap();
                vars.push(("GIT_CONFIG_SYSTEM", sys.to_str().unwrap().to_string()));
                if source != "system-skip" {
                    vars.push(("GIT_CONFIG_NOSYSTEM", "0".to_string()));
                }
            } else {
                match source {
                    "xdg" | "home-config" => {
                        let folder = if source == "xdg" {
                            s.xdg.join("git")
                        } else {
                            remove.push("XDG_CONFIG_HOME");
                            s.home.join(".config/git")
                        };
                        fs::create_dir_all(&folder).unwrap();
                        fs::write(folder.join("config"), cfg).unwrap();
                        remove.push("GIT_CONFIG_GLOBAL");
                    }
                    "config-count" => {
                        vars.extend([
                            ("GIT_CONFIG_COUNT", "2".to_string()),
                            ("GIT_CONFIG_KEY_0", "hook.probe.event".to_string()),
                            ("GIT_CONFIG_VALUE_0", "pre-push".to_string()),
                            ("GIT_CONFIG_KEY_1", "hook.probe.command".to_string()),
                            (
                                "GIT_CONFIG_VALUE_1",
                                format!("{} {} pre-push", s.rec.display(), s.log.display()),
                            ),
                        ]);
                    }
                    "remote-include" => {
                        fs::write(
                            s.bare.join("included.cfg"),
                            s.rec_cfg("receive", "pre-receive"),
                        )
                        .unwrap();
                        s.append_config(
                            &s.bare.join("config"),
                            "[include]\n\tpath = included.cfg\n",
                        );
                    }
                    _ => unreachable!(),
                }
            }
            (s, vars, remove)
        };

        let (strict, strict_vars, strict_remove) = prepare();
        let strict_env: Vec<_> = strict_vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
        // The suite cache Git is only trusted in debug builds with NOSYSTEM.
        // With system files enabled, unknown installation origin safely falls
        // back before we inspect its settings. A real Apple 2.54.0 exercises
        // the system file hook reason. Push still leaves a nonmatching
        // conditional include to Git if the remote context is unknown.
        let reason = if strict.git.standard_dir.is_some()
            && source.starts_with("system")
            && source != "system-skip"
        {
            "push config-file"
        } else {
            expected_reason
        };
        let (blocked, packets) = strict.strict_run_ex(
            &strict.repo,
            "git push origin main",
            &strict_env,
            &strict_remove,
        );
        assert!(packets.is_empty(), "{source}: {packets:?}");
        assert!(
            strict.read_events().is_empty(),
            "{source}: strict fired a hook"
        );
        if reason.is_empty() {
            assert_eq!(blocked.code, 0, "{source}: {}", blocked.stderr);
        } else {
            assert_eq!(blocked.code, 125, "{source}: {}", blocked.stderr);
            assert_eq!(strict.bare_refs(), "", "{source}");
            assert_eq!(strict.bare_objects(), "", "{source}");
        }

        let (official, official_vars, official_remove) = prepare();
        let official_env: Vec<_> = official_vars
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect();
        let want = official.run_in_ex(
            &official.repo,
            &official.git.bin,
            &["push", "origin", "main"],
            &official_env,
            &official_remove,
        );
        assert_eq!(want.code, 0, "{source}: {}", want.stderr);
        let want_events: Vec<_> = official
            .read_events()
            .iter()
            .map(|line| official.norm(line))
            .collect();

        let (rush, rush_vars, rush_remove) = prepare();
        let rush_env: Vec<_> = rush_vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (got, reasons) =
            rush.reasons_in_ex(&rush.repo, "git push origin main", &rush_env, &rush_remove);
        assert_eq!(
            (got.code, rush.norm(&got.stdout), rush.norm(&got.stderr)),
            (
                want.code,
                official.norm(&want.stdout),
                official.norm(&want.stderr)
            ),
            "{source}"
        );
        if reason.is_empty() {
            assert!(reasons.is_empty(), "{source}: {reasons:?}");
            assert_eq!(strict.bare_refs(), official.bare_refs(), "{source}");
            assert_eq!(strict.bare_objects(), official.bare_objects(), "{source}");
        } else {
            assert_eq!(reasons, [reason], "{source}");
        }
        let got_events: Vec<_> = rush
            .read_events()
            .iter()
            .map(|line| rush.norm(line))
            .collect();
        assert_eq!(got_events, want_events, "{source}");
        let expected_events = match event {
            "pre-push" => vec!["pre-push(origin file://<ROOT>/remote.git)"],
            "pre-receive" => vec!["pre-receive()"],
            "" => vec![],
            _ => unreachable!(),
        };
        assert_eq!(got_events, expected_events, "{source}");
        assert!(rush.bare_refs().contains("refs/heads/main"), "{source}");
        assert_eq!(rush.bare_refs(), official.bare_refs(), "{source}");
        assert_eq!(rush.bare_objects(), official.bare_objects(), "{source}");
        assert!(!rush.bare_objects().is_empty(), "{source}");

        if matches!(source, "system-nomatch" | "system-skip") {
            // Unlike push's remote config lookup, add has the current repo's
            // includeIf context. The unmatched and skipped hooks must not
            // prevent a native index write in a confirmed installation.
            let (control, control_vars, control_remove) = prepare();
            let env: Vec<_> = control_vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
            fs::write(control.repo.join("b.txt"), "new\n").unwrap();
            let before = control.index_bytes();
            let (added, packets) =
                control.strict_run_ex(&control.repo, "git add b.txt", &env, &control_remove);
            assert!(packets.is_empty(), "{source}: {packets:?}");
            assert!(control.read_events().is_empty(), "{source}");
            if reason == "push config-file" {
                assert_eq!(added.code, 125, "{source}: {}", added.stderr);
                assert_eq!(control.index_bytes(), before, "{source}");
                let (added, reasons) =
                    control.reasons_in_ex(&control.repo, "git add b.txt", &env, &control_remove);
                assert_eq!(added.code, 0, "{source}: {}", added.stderr);
                assert_eq!(reasons, ["add config-file"], "{source}");
            } else {
                assert_eq!(added.code, 0, "{source}: {}", added.stderr);
            }
            assert_ne!(control.index_bytes(), before, "{source}");

            let (reference, reference_vars, reference_remove) = prepare();
            let env: Vec<_> = reference_vars
                .iter()
                .map(|(k, v)| (*k, v.as_str()))
                .collect();
            fs::write(reference.repo.join("b.txt"), "new\n").unwrap();
            let want = reference.run_in_ex(
                &reference.repo,
                &reference.git.bin,
                &["add", "b.txt"],
                &env,
                &reference_remove,
            );
            assert_eq!(want.code, 0, "{source}: {}", want.stderr);
            assert_eq!(
                control.git_ok(&["ls-files", "--stage"]),
                reference.git_ok(&["ls-files", "--stage"]),
                "{source}"
            );
            assert!(control.read_events().is_empty(), "{source}");
            assert!(reference.read_events().is_empty(), "{source}");
        }
    }
}

#[test]
fn worktree_add_respects_config_and_file_hooks() {
    verify_official_git_254();

    // Control group: no hooks -> native
    {
        let s = Sandbox::new("wt-ctrl");
        let wt = s.root.join("wt_ctrl");
        let (out, reasons) = s.reasons_in(
            &s.repo,
            &format!("git worktree add -b wtb {}", wt.display()),
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(out.code, 0, "stderr={}", out.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
        assert!(wt.exists());
    }

    // Repo config reference-transaction = false -> exit 255, zero side effects
    {
        let base = Sandbox::new("wt-cfg-ref");
        base.append_config(
            &base.repo.join(".git/config"),
            "[hook \"chk\"]\n\tcommand = false\n\tevent = reference-transaction\n",
        );
        let s_strict = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();

        let wt_s = s_strict.root.join("wt_bad");
        let (strict, strict_pkts) = s_strict.strict_run(
            &s_strict.repo,
            &format!("git worktree add -b wtb {}", wt_s.display()),
            &[],
        );
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert!(!wt_s.exists());
        assert!(!s_strict.repo.join(".git/worktrees").exists());
        assert!(!s_strict.repo.join(".git/refs/heads/wtb").exists());

        let wt_r = s_rush.root.join("wt_bad");
        let (got, reasons) = s_rush.reasons_in(
            &s_rush.repo,
            &format!("git worktree add -b wtb {}", wt_r.display()),
            &[],
        );
        assert_eq!(got.code, 255, "stderr={}", got.stderr);
        assert_eq!(reasons, ["worktree hook"]);
        assert!(!wt_r.exists());
        assert!(!s_rush.repo.join(".git/worktrees").exists());
        assert!(!s_rush.repo.join(".git/refs/heads/wtb").exists());
    }

    // Recording config hooks (reference-transaction, post-index-change, post-checkout) parity
    {
        let base = Sandbox::new("wt-rec");
        let cfg = format!(
            "{}{}{}",
            base.rec_cfg("rt", "reference-transaction"),
            base.rec_cfg("pic", "post-index-change"),
            base.rec_cfg("pc", "post-checkout")
        );
        base.append_config(&base.repo.join(".git/config"), &cfg);
        let s_git = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();
        let wt_g = s_git.root.join("wt_rec");
        let wt_r = s_rush.root.join("wt_rec");
        let want = s_git.git_in(
            &s_git.repo,
            &["worktree", "add", "-b", "wtb", wt_g.to_str().unwrap()],
            &[],
        );
        let want_evs: Vec<String> = s_git
            .read_events()
            .into_iter()
            .map(|e| s_git.norm(&e))
            .collect();
        let (got, reasons) = s_rush.reasons_in(
            &s_rush.repo,
            &format!("git worktree add -b wtb {}", wt_r.display()),
            &[],
        );
        let got_evs: Vec<String> = s_rush
            .read_events()
            .into_iter()
            .map(|e| s_rush.norm(&e))
            .collect();
        assert_eq!(got.code, want.code, "stderr={}", got.stderr);
        assert_eq!(reasons, ["worktree hook"]);
        assert_eq!(got_evs, want_evs);
        assert!(!got_evs.is_empty());
    }

    // Executable file hooks: reference-transaction & post-index-change
    for hook_name in ["reference-transaction", "post-index-change"] {
        let base = Sandbox::new(&format!("wt-file-{hook_name}"));
        base.write_file_hook(&base.repo.join(".git"), hook_name);
        let s_strict = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();

        let wt_s = s_strict.root.join("wt_f");
        let (strict, strict_pkts) = s_strict.strict_run(
            &s_strict.repo,
            &format!("git worktree add -b wtb {}", wt_s.display()),
            &[],
        );
        assert_eq!(strict.code, 125, "{hook_name}: {}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{hook_name}: {strict_pkts:?}");
        assert!(!wt_s.exists(), "{hook_name}");
        assert!(s_strict.read_events().is_empty(), "{hook_name}");

        let wt_r = s_rush.root.join("wt_f");
        let (got, reasons) = s_rush.reasons_in(
            &s_rush.repo,
            &format!("git worktree add -b wtb {}", wt_r.display()),
            &[],
        );
        assert_eq!(got.code, 0, "{hook_name}: {}", got.stderr);
        assert_eq!(reasons, ["worktree hook"], "{hook_name}");
        assert!(!s_rush.read_events().is_empty(), "{hook_name}");
    }
}

#[test]
fn add_respects_config_and_file_hooks() {
    verify_official_git_254();

    // Control group: no hooks -> native
    {
        let s = Sandbox::new("add-ctrl");
        fs::write(s.repo.join("b.txt"), "two\n").unwrap();
        let (out, reasons) = s.reasons_in(&s.repo, "git add b.txt", &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(out.code, 0, "stderr={}", out.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
    }

    // Syntax variants: [hook "x"], [HOOK "X"], [hook.x], [hook]
    for (label, cfg_fn) in [
        (
            "subsection",
            Box::new(|s: &Sandbox| s.rec_cfg("pic", "post-index-change"))
                as Box<dyn Fn(&Sandbox) -> String>,
        ),
        (
            "uppercase",
            Box::new(|s: &Sandbox| {
                format!(
                    "[HOOK \"PIC\"]\n\tEVENT = post-index-change\n\tCOMMAND = {} {} post-index-change\n",
                    s.rec.display(),
                    s.log.display()
                )
            }),
        ),
        (
            "dot",
            Box::new(|s: &Sandbox| {
                format!(
                    "[hook.pic]\n\tevent = post-index-change\n\tcommand = {} {} post-index-change\n",
                    s.rec.display(),
                    s.log.display()
                )
            }),
        ),
        (
            "no_sub",
            Box::new(|s: &Sandbox| {
                format!(
                    "[hook]\n\tevent = post-index-change\n\tcommand = {} {} post-index-change\n",
                    s.rec.display(),
                    s.log.display()
                )
            }),
        ),
    ] {
        let base = Sandbox::new(&format!("add-{label}"));
        fs::write(base.repo.join("b.txt"), "two\n").unwrap();
        base.append_config(&base.repo.join(".git/config"), &cfg_fn(&base));
        let s_strict = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();

        let idx_before = s_strict.index_bytes();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, "git add b.txt", &[]);
        assert_eq!(strict.code, 125, "{label}: {}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{label}: {strict_pkts:?}");
        assert_eq!(s_strict.index_bytes(), idx_before, "{label}");
        assert!(s_strict.read_events().is_empty(), "{label}");

        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, "git add b.txt", &[]);
        assert_eq!(got.code, 0, "{label}: {}", got.stderr);
        assert_eq!(reasons, ["add hook"], "{label}");
        assert_eq!(s_rush.read_events(), ["post-index-change(0 0)"], "{label}");
    }

    // Malformed hook (event without command) -> strict leaves index untouched;
    // non-strict matches official git 2.54.0 (exit 128, same stderr & staged state).
    {
        let base = Sandbox::new("add-malformed");
        fs::write(base.repo.join("b.txt"), "two\n").unwrap();
        base.append_config(
            &base.repo.join(".git/config"),
            "[hook \"x\"]\n\tevent = post-index-change\n",
        );
        let s_strict = base.copy_with_new_root();
        let s_git = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();

        let idx_before = s_strict.index_bytes();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, "git add b.txt", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(s_strict.index_bytes(), idx_before);

        let want = s_git.git_in(&s_git.repo, &["add", "b.txt"], &[]);
        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, "git add b.txt", &[]);
        assert_eq!(got.code, want.code, "stderr={}", got.stderr);
        assert_eq!(want.code, 128);
        assert_eq!(got.stderr, want.stderr);
        assert_eq!(reasons, ["add hook"]);
        assert_eq!(
            s_rush.git_ok(&["ls-files", "--stage"]),
            s_git.git_ok(&["ls-files", "--stage"])
        );
    }

    // Executable file hook & core.hooksPath (all owned paths, independent copies)
    {
        let base = Sandbox::new("add-file-hook");
        fs::write(base.repo.join("b.txt"), "two\n").unwrap();
        base.write_file_hook(&base.repo.join(".git"), "post-index-change");
        let s_strict = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();

        let idx_before = s_strict.index_bytes();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, "git add b.txt", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(s_strict.index_bytes(), idx_before);
        assert!(s_strict.read_events().is_empty());

        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, "git add b.txt", &[]);
        assert_eq!(got.code, 0, "stderr={}", got.stderr);
        assert_eq!(reasons, ["add hook"]);
        assert_eq!(s_rush.read_events(), ["post-index-change(0 0)"]);
    }
    {
        let base = Sandbox::new("add-hp");
        let no_hooks = base.root.join("no-hooks");
        fs::write(base.repo.join("b.txt"), "two\n").unwrap();
        base.append_config(
            &base.repo.join(".git/config"),
            &format!("[core]\n\thooksPath = {}\n", no_hooks.display()),
        );
        let s_strict = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();

        let idx_before = s_strict.index_bytes();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, "git add b.txt", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(s_strict.index_bytes(), idx_before);

        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, "git add b.txt", &[]);
        assert_eq!(got.code, 0, "stderr={}", got.stderr);
        assert_eq!(reasons, ["add config-hooks-path"]);
        assert!(s_rush.git_ok(&["ls-files", "--stage"]).contains("b.txt"));
    }
}

#[test]
fn status_refresh_respects_config_hooks() {
    verify_official_git_254();

    // Control group: no hooks -> stat-dirty status updates index natively
    {
        let s = Sandbox::new("status-ctrl");
        make_stat_dirty(&s.repo.join("a.txt"));
        settle();
        let before = s.index_ino();
        let (out, reasons) = s.reasons_in(
            &s.repo,
            "git status --porcelain",
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(out.code, 0, "stderr={}", out.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
        assert_ne!(s.index_ino(), before);
    }

    // With hook.*: stat-dirty falls back with reason `status hook` and fires once;
    // GIT_OPTIONAL_LOCKS=0 and subsequent clean status stay native with 0 hook runs.
    {
        let base = Sandbox::new("status-hook");
        let cfg = base.rec_cfg("pic", "post-index-change");
        base.append_config(&base.repo.join(".git/config"), &cfg);
        make_stat_dirty(&base.repo.join("a.txt"));
        let s_nolock = base.copy_with_new_root();
        let s_strict = base.copy_with_new_root();
        let s_rush = base.copy_with_new_root();
        settle();

        // GIT_OPTIONAL_LOCKS=0 does not write index -> stays native, 0 hooks
        let (no_lock, reasons) = s_nolock.reasons_in(
            &s_nolock.repo,
            "git status --porcelain",
            &[("GIT_OPTIONAL_LOCKS", "0"), ("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(no_lock.code, 0, "stderr={}", no_lock.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
        assert!(s_nolock.read_events().is_empty());

        let before = s_strict.index_ino();
        let (strict, strict_pkts) =
            s_strict.strict_run(&s_strict.repo, "git status --porcelain", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(s_strict.index_ino(), before);
        assert!(s_strict.read_events().is_empty());

        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, "git status --porcelain", &[]);
        assert_eq!(got.code, 0, "stderr={}", got.stderr);
        assert_eq!(reasons, ["status hook"]);
        assert_eq!(s_rush.read_events(), ["post-index-change(0 0)"]);

        // Now settled/clean -> stays native, 0 hooks
        let (clean, reasons) = s_rush.reasons_in(
            &s_rush.repo,
            "git status --porcelain",
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(clean.code, 0, "stderr={}", clean.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
        assert!(s_rush.read_events().is_empty());
    }
}

#[test]
fn diff_worktree_respects_config_hooks_and_reads_stay_native() {
    verify_official_git_254();

    // Control group: no hooks -> diff and diff HEAD stay native
    for cmd in ["git diff", "git diff HEAD"] {
        let s = Sandbox::new("diff-ctrl");
        let (out, reasons) = s.reasons_in(&s.repo, cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(out.code, 0, "{cmd}: stderr={}", out.stderr);
        assert!(reasons.is_empty(), "{cmd}: {reasons:?}");
    }

    let base = Sandbox::new("diff-hook");
    let cfg = base.rec_cfg("pic", "post-index-change");
    base.append_config(&base.repo.join(".git/config"), &cfg);
    base.git_ok(&["commit", "-q", "--allow-empty", "-m", "c2"]);
    let _ = base.read_events();
    make_stat_dirty(&base.repo.join("a.txt"));

    let mut pairs = Vec::new();
    for cmd in ["git diff", "git diff HEAD"] {
        pairs.push((cmd, base.copy_with_new_root(), base.copy_with_new_root()));
    }
    let s_reads = base.copy_with_new_root();
    settle();

    // Pure read commands + non-worktree diffs stay native even with hook.*
    assert_native_reads(&s_reads, &[("RUSH_TOOL_STRICT", "1")], "");

    // Worktree-comparing diff falls back with reason `diff hook` and triggers hook once
    for (cmd, s_strict, s_rush) in pairs {
        let before = s_strict.index_ino();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, cmd, &[]);
        assert_eq!(strict.code, 125, "{cmd}: stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{cmd}: {strict_pkts:?}");
        assert_eq!(s_strict.index_ino(), before, "{cmd}");
        assert!(s_strict.read_events().is_empty(), "{cmd}");

        let before_r = s_rush.index_ino();
        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, cmd, &[]);
        assert_eq!(got.code, 0, "{cmd}: stderr={}", got.stderr);
        assert_eq!(reasons, ["diff hook"], "{cmd}");
        assert_eq!(s_rush.read_events(), ["post-index-change(0 0)"], "{cmd}");
        assert_ne!(s_rush.index_ino(), before_r, "{cmd}");
    }
}

#[test]
fn diff_worktree_respects_file_hook_and_hooks_path_even_with_optional_locks_zero() {
    verify_official_git_254();

    let mechanisms = [
        ("file_hook", "diff hook"),
        ("hooks_path", "diff config-hooks-path"),
        ("hook_cfg", "diff hook"),
    ];
    let mut failures = Vec::new();
    for (mech, want_reason) in mechanisms {
        let base = Sandbox::new(&format!("diff-{mech}"));
        base.git_ok(&["commit", "-q", "--allow-empty", "-m", "c2"]);
        let _ = base.read_events();
        match mech {
            "file_hook" => base.write_file_hook(&base.repo.join(".git"), "post-index-change"),
            "hooks_path" => {
                let hp = base.root.join("custom-hooks");
                base.write_hook_in(&hp, "post-index-change");
                base.append_config(
                    &base.repo.join(".git/config"),
                    &format!("[core]\n\thooksPath = {}\n", hp.display()),
                );
            }
            "hook_cfg" => {
                let cfg = base.rec_cfg("pic", "post-index-change");
                base.append_config(&base.repo.join(".git/config"), &cfg);
            }
            _ => unreachable!(),
        }
        make_stat_dirty(&base.repo.join("a.txt"));

        let s_reads_default = base.copy_with_new_root();
        let s_reads_nolock = base.copy_with_new_root();
        let mut cases = Vec::new();
        for cmd in ["git diff", "git diff HEAD"] {
            for opt_lock in [None, Some("0")] {
                cases.push((
                    cmd,
                    opt_lock,
                    base.copy_with_new_root(),
                    base.copy_with_new_root(),
                    base.copy_with_new_root(),
                ));
            }
        }
        settle();

        // Pure reads, --cached, --staged, and tree-to-tree diff remain native under all 3 mechanisms
        for (opt_label, s_reads, extra) in [
            ("default", &s_reads_default, vec![("RUSH_TOOL_STRICT", "1")]),
            (
                "opt0",
                &s_reads_nolock,
                vec![("GIT_OPTIONAL_LOCKS", "0"), ("RUSH_TOOL_STRICT", "1")],
            ),
        ] {
            let ctx = format!("{mech}/{opt_label}/");
            assert_native_reads(s_reads, &extra, &ctx);
        }

        // Worktree-comparing diff updates index and triggers hook once even with GIT_OPTIONAL_LOCKS=0
        for (cmd, opt_lock, s_strict, s_git, s_rush) in cases {
            let label = format!("{mech}/{cmd}/opt={opt_lock:?}");
            let extra: Vec<(&str, &str)> = match opt_lock {
                Some(v) => vec![("GIT_OPTIONAL_LOCKS", v)],
                None => Vec::new(),
            };
            let git_args: Vec<&str> = cmd.split_whitespace().skip(1).collect();

            let idx_s = s_strict.index_ino();
            let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, cmd, &extra);
            if strict.code != 125 {
                failures.push(format!(
                    "{label}: strict code expected 125 got {} (stderr={:?})",
                    strict.code, strict.stderr
                ));
                continue;
            }
            assert!(strict_pkts.is_empty(), "{label}: {strict_pkts:?}");
            assert_eq!(s_strict.index_ino(), idx_s, "{label}");
            assert!(s_strict.read_events().is_empty(), "{label}");

            let idx_g = s_git.index_ino();
            let want = s_git.git_in(&s_git.repo, &git_args, &extra);
            assert_eq!(want.code, 0, "{label}: {}", want.stderr);
            assert_ne!(s_git.index_ino(), idx_g, "{label}");
            assert_eq!(s_git.read_events(), ["post-index-change(0 0)"], "{label}");

            let idx_r = s_rush.index_ino();
            let (got, reasons) = s_rush.reasons_in(&s_rush.repo, cmd, &extra);
            assert_eq!(got.code, want.code, "{label}: {}", got.stderr);
            assert_eq!(got.stdout, want.stdout, "{label}");
            assert_eq!(got.stderr, want.stderr, "{label}");
            assert_eq!(reasons, [want_reason], "{label}");
            assert_ne!(s_rush.index_ino(), idx_r, "{label}");
            assert_eq!(s_rush.read_events(), ["post-index-change(0 0)"], "{label}");
        }
    }
    assert!(failures.is_empty(), "failures:\n{}", failures.join("\n"));
}

#[test]
fn fallback_telemetry_never_leaks_hook_content() {
    verify_official_git_254();
    let base = Sandbox::new("leak");
    let cfg = format!(
        "[hook \"{PRIVATE}-name\"]\n\tevent = {PRIVATE}-event\n\tcommand = echo {PRIVATE}-cmd\n"
    );
    base.append_config(&base.repo.join(".git/config"), &cfg);
    make_stat_dirty(&base.repo.join("a.txt"));

    let cmds = [
        ("push", "git push origin main"),
        ("worktree", "git worktree add -b wtb"),
        ("add", "git add a.txt"),
        ("status", "git status --porcelain"),
        ("diff", "git diff"),
        ("diff_head", "git diff HEAD"),
    ];
    let strict_copies: Vec<_> = cmds
        .iter()
        .map(|(k, c)| (*k, *c, base.copy_with_new_root()))
        .collect();
    let nonstrict_copies: Vec<_> = cmds
        .iter()
        .map(|(k, c)| (*k, *c, base.copy_with_new_root()))
        .collect();
    settle();

    // Strict mode: code 125, zero telemetry packets, zero side effects.
    for (kind, cmd_tmpl, s) in strict_copies {
        let cmd = if kind == "worktree" {
            format!("{cmd_tmpl} {}", s.root.join("wt_leak").display())
        } else {
            cmd_tmpl.to_string()
        };
        let idx_before = s.index_bytes();
        let ino_before = s.index_ino();
        let (out, pkts) = s.strict_run(&s.repo, &cmd, &[]);
        assert_eq!(out.code, 125, "{kind}: stderr={}", out.stderr);
        assert!(pkts.is_empty(), "{kind}: {pkts:?}");
        match kind {
            "push" => {
                assert_eq!(s.bare_refs(), "", "{kind}");
                assert_eq!(count_loose_objects(&s.bare), 0, "{kind}");
            }
            "worktree" => {
                assert!(!s.root.join("wt_leak").exists(), "{kind}");
                assert!(!s.repo.join(".git/worktrees").exists(), "{kind}");
                assert!(!s.repo.join(".git/refs/heads/wtb").exists(), "{kind}");
            }
            _ => {
                assert_eq!(s.index_bytes(), idx_before, "{kind}");
                assert_eq!(s.index_ino(), ino_before, "{kind}");
            }
        }
    }

    // Non-strict mode (unknown hook event name is ignored by official git):
    // exactly one packet with keys ["ev", "command", "reason"], reason "hook", no PRIVATE leak.
    for (kind, cmd_tmpl, s) in nonstrict_copies {
        let cmd = if kind == "worktree" {
            format!("{cmd_tmpl} {}", s.root.join("wt_leak").display())
        } else {
            cmd_tmpl.to_string()
        };
        let mut out = None;
        let pkts = s.packets(|| {
            out = Some(s.rush(&cmd, &[]));
        });
        let out = out.unwrap();
        assert_eq!(out.code, 0, "{kind}: {}", out.stderr);
        assert_eq!(pkts.len(), 1, "{kind}: {pkts:?}");
        let p = &pkts[0];
        assert!(!p.contains(PRIVATE), "{kind}: leaked {p}");
        assert!(p.contains("\"reason\":\"hook\""), "{kind}: {p}");
        let keys: Vec<&str> = p
            .split("\":")
            .filter_map(|part| part.rsplit('"').next())
            .take(p.matches("\":").count())
            .collect();
        assert_eq!(keys, ["ev", "command", "reason"], "{kind}: {p}");
    }
}

#[test]
fn exact_git_version_matching() {
    for ok in [
        "git version 2.54.0",
        "git version 2.54.0\n",
        "git version 2.54.0\r\n",
        "git version 2.54.0 (Apple Git-157)\n",
        "git version 2.54.0\t(Apple Git-157)\n",
    ] {
        assert!(is_exact_git_version(ok, OFFICIAL_GIT_VERSION), "{ok:?}");
    }
    for bad in [
        "",
        "2.54.0\n",
        "not git version 2.54.0\n",
        "git version  2.54.0\n",
        "git version 2.54.0.1\n",
        "git version 2.54.0-rc1\n",
        "git version 2.54.0.windows.1\n",
        "git version 2.54.0(Apple Git-157)\n",
        "git version 12.54.0\n",
        "git version 2.54.00\n",
        "git version 2.49.0\n",
        "git version 2.54.0\nextra\n",
    ] {
        assert!(!is_exact_git_version(bad, OFFICIAL_GIT_VERSION), "{bad:?}");
    }
}

#[test]
fn official_git_candidate_selection() {
    struct OwnedDir(PathBuf);
    impl Drop for OwnedDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let cand = |bin: PathBuf, needs_standard_dir: bool| GitCandidate {
        bin,
        needs_standard_dir,
    };
    let write_script = |path: &Path, body: &str, mode: u32| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };

    // Candidate list ordering & cache resolution (mirrors runner::cache()).
    let suite = OsStr::new("/tmp/custom-suite");
    let home = OsStr::new("/tmp/fake-home");
    let sys_cand = cand(PathBuf::from(SYSTEM_GIT), false);
    let custom_cand = cand(PathBuf::from("/tmp/custom-suite/inst/bin/git"), true);
    let home_cand = cand(
        PathBuf::from("/tmp/fake-home/Library/Caches/rush/git-suite/inst/bin/git"),
        true,
    );
    assert_eq!(
        official_git_candidates(false, Some(suite), Some(home)),
        vec![sys_cand.clone()]
    );
    assert_eq!(
        official_git_candidates(true, Some(suite), Some(home)),
        vec![sys_cand.clone(), custom_cand]
    );
    assert_eq!(
        official_git_candidates(true, Some(OsStr::new("")), Some(home)),
        vec![sys_cand.clone(), home_cand.clone()]
    );
    assert_eq!(
        official_git_candidates(true, None, Some(home)),
        vec![sys_cand.clone(), home_cand]
    );
    assert_eq!(
        official_git_candidates(true, None, None),
        vec![sys_cand.clone()]
    );

    const COLON_REASON: &str = "cannot be used in PATH (empty, ':', or NUL)";
    const UTF8_REASON: &str = "non-UTF-8 directory cannot be used in PATH";
    let root = OwnedDir(mkdtemp("rgh-sel"));

    // Direct PATH validation: never silently mangle ':' or non-UTF-8 entries.
    assert_eq!(build_path_env(None).unwrap(), "/usr/bin:/bin");
    let colon_dir = root.0.join("a:b/inst/bin");
    let colon_err = build_path_env(Some(&colon_dir)).unwrap_err();
    assert!(colon_err.contains(COLON_REASON), "{colon_err}");
    let non_utf8_dir = root.0.join(OsStr::from_bytes(b"bad-\xff/inst/bin"));
    let utf8_err = build_path_env(Some(&non_utf8_dir)).unwrap_err();
    assert!(utf8_err.contains(UTF8_REASON), "{utf8_err}");

    let cached = root.0.join("cache/inst/bin/git");
    write_script(
        &cached,
        "#!/bin/sh\nprintf 'git version 2.54.0\\n'\nexit 0\n",
        0o755,
    );
    let cached_dir = fs::canonicalize(cached.parent().unwrap()).unwrap();
    let cached_bin = cached_dir.join("git");

    // 1. Valid primary takes precedence over cached candidate.
    let primary_ok = root.0.join("primary-ok/git");
    write_script(
        &primary_ok,
        "#!/bin/sh\nprintf 'git version 2.54.0 (Apple Git-157)\\n'\nexit 0\n",
        0o755,
    );
    let primary_ok_canon = fs::canonicalize(primary_ok.parent().unwrap())
        .unwrap()
        .join("git");
    let selected =
        select_official_git(&[cand(primary_ok.clone(), false), cand(cached.clone(), true)])
            .unwrap();
    assert_eq!(selected.bin, primary_ok_canon);
    assert_eq!(selected.standard_dir, None);
    assert_eq!(selected.path_env(), "/usr/bin:/bin");

    // 2. Unsuitable primaries fall back cleanly to valid cached candidate.
    let bad_primaries = [
        "wrong_ver",
        "substr_ver",
        "nonzero_exit",
        "non_exec",
        "is_dir",
        "missing",
    ];
    for case in bad_primaries {
        let primary = root.0.join(case).join("git");
        match case {
            "wrong_ver" => write_script(
                &primary,
                "#!/bin/sh\nprintf 'git version 2.49.0\\n'\nexit 0\n",
                0o755,
            ),
            "substr_ver" => write_script(
                &primary,
                "#!/bin/sh\nprintf 'git version 2.54.0.1\\n'\nexit 0\n",
                0o755,
            ),
            "nonzero_exit" => write_script(
                &primary,
                "#!/bin/sh\nprintf 'git version 2.54.0\\n'\nexit 1\n",
                0o755,
            ),
            "non_exec" => write_script(
                &primary,
                "#!/bin/sh\nprintf 'git version 2.54.0\\n'\nexit 0\n",
                0o644,
            ),
            "is_dir" => fs::create_dir_all(&primary).unwrap(),
            "missing" => {}
            _ => unreachable!(),
        }
        let selected = select_official_git(&[cand(primary, false), cand(cached.clone(), true)])
            .unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(selected.bin, cached_bin, "{case}");
        assert_eq!(selected.standard_dir.as_deref(), Some(cached_dir.as_path()));
        assert_eq!(
            selected.path_env(),
            format!("{}:/usr/bin:/bin", cached_dir.display()),
            "{case}"
        );
    }

    // 3. Relative RUSH_GIT_SUITE_DIR / HOME canonicalize parent dir and preserve `git` basename.
    let cwd = std::env::current_dir().unwrap();
    let mut rel_root = PathBuf::new();
    for comp in cwd.components() {
        if matches!(comp, Component::Normal(_)) {
            rel_root.push("..");
        }
    }
    rel_root.push(root.0.strip_prefix("/").unwrap());
    assert!(!rel_root.is_absolute());

    let real_script = root.0.join("real-target/real_git");
    write_script(
        &real_script,
        "#!/bin/sh\nprintf 'git version 2.54.0\\n'\nexit 0\n",
        0o755,
    );
    let rel_suite_abs = root.0.join("rel-suite");
    let rel_git_link = rel_suite_abs.join("inst/bin/git");
    fs::create_dir_all(rel_git_link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real_script, &rel_git_link).unwrap();
    let rel_suite = rel_root.join("rel-suite");
    let rel_cands = official_git_candidates(true, Some(rel_suite.as_os_str()), None);
    assert!(!rel_cands[1].bin.is_absolute());
    let selected_rel = select_official_git(&rel_cands[1..]).unwrap();
    let canon_rel_dir = fs::canonicalize(rel_git_link.parent().unwrap()).unwrap();
    assert!(selected_rel.bin.is_absolute());
    assert_eq!(selected_rel.bin.file_name(), Some(OsStr::new("git")));
    assert_eq!(selected_rel.bin, canon_rel_dir.join("git"));
    assert_eq!(
        selected_rel.standard_dir.as_deref(),
        Some(canon_rel_dir.as_path())
    );
    assert_eq!(
        selected_rel.path_env(),
        format!("{}:/usr/bin:/bin", canon_rel_dir.display())
    );

    // Must still resolve to the exact same git 2.54.0 after changing child cwd.
    let other_cwd = root.0.join("other-cwd");
    fs::create_dir_all(&other_cwd).unwrap();
    let out = common::command(&selected_rel.bin)
        .env_clear()
        .current_dir(&other_cwd)
        .env("PATH", selected_rel.path_env())
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.status);
    assert!(is_exact_git_version(
        &String::from_utf8_lossy(&out.stdout),
        OFFICIAL_GIT_VERSION
    ));

    // Relative HOME follows the same canonicalization path.
    let rel_home_abs = root.0.join("rel-home");
    let rel_home_git = rel_home_abs.join("Library/Caches/rush/git-suite/inst/bin/git");
    write_script(
        &rel_home_git,
        "#!/bin/sh\nprintf 'git version 2.54.0\\n'\nexit 0\n",
        0o755,
    );
    let rel_home = rel_root.join("rel-home");
    let home_cands = official_git_candidates(true, None, Some(rel_home.as_os_str()));
    assert!(!home_cands[1].bin.is_absolute());
    let selected_home = select_official_git(&home_cands[1..]).unwrap();
    let canon_home_dir = fs::canonicalize(rel_home_git.parent().unwrap()).unwrap();
    assert_eq!(selected_home.bin, canon_home_dir.join("git"));
    assert_eq!(
        selected_home.standard_dir.as_deref(),
        Some(canon_home_dir.as_path())
    );

    // 4. Colon and non-UTF-8 cached directories are explicitly rejected, never mangled.
    let colon_git = root.0.join("bad:dir/inst/bin/git");
    write_script(
        &colon_git,
        "#!/bin/sh\nprintf 'git version 2.54.0\\n'\nexit 0\n",
        0o755,
    );
    let colon_sel_err = select_official_git(&[cand(colon_git.clone(), true)]).unwrap_err();
    assert!(colon_sel_err.contains(COLON_REASON), "{colon_sel_err}");
    let fallback_from_colon =
        select_official_git(&[cand(colon_git, true), cand(cached.clone(), true)]).unwrap();
    assert_eq!(fallback_from_colon.bin, cached_bin);

    let non_utf8_git = root.0.join(OsStr::from_bytes(b"bad-\xff/inst/bin/git"));
    let non_utf8_err = select_official_git(&[cand(non_utf8_git.clone(), true)]).unwrap_err();
    assert!(non_utf8_err.contains(UTF8_REASON), "{non_utf8_err}");
    let fallback_from_utf8 =
        select_official_git(&[cand(non_utf8_git, true), cand(cached.clone(), true)]).unwrap();
    assert_eq!(fallback_from_utf8.bin, cached_bin);

    // 5. No valid candidate returns a clear error instead of skipping.
    let bad_primary = root.0.join("wrong_ver/git");
    let bad_cached = root.0.join("missing-cache/inst/bin/git");
    let err = select_official_git(&[
        cand(bad_primary.clone(), false),
        cand(bad_cached.clone(), true),
    ])
    .unwrap_err();
    assert!(err.contains(OFFICIAL_GIT_VERSION), "{err}");
    assert!(err.contains(&bad_primary.display().to_string()), "{err}");
    assert!(err.contains(&bad_cached.display().to_string()), "{err}");
    assert!(err.contains("git_suite -- prepare"), "{err}");
}

fn setup_submodule_base(tag: &str) -> (Sandbox, PathBuf, PathBuf) {
    let base = Sandbox::new(tag);
    let sub_origin = base.root.join("sub-origin");
    fs::create_dir_all(&sub_origin).unwrap();
    base.git_ok_in(&sub_origin, &["init", "-q", "--template=", "-b", "main"]);
    assert_no_template_hooks(&sub_origin.join(".git/hooks"));
    base.git_ok_in(&sub_origin, &["config", "maintenance.auto", "false"]);
    fs::write(sub_origin.join("s.txt"), "sub-one\n").unwrap();
    base.git_ok_in(&sub_origin, &["add", "s.txt"]);
    base.git_ok_in(&sub_origin, &["commit", "-q", "-m", "sub1"]);

    let sub_url = format!("file://{}", sub_origin.display());
    base.git_ok(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &sub_url,
        "sub",
    ]);
    base.git_ok(&["commit", "-q", "-m", "add-sub"]);

    let sub_dir = base.repo.join("sub");
    let sub_git_dir = base.repo.join(".git/modules/sub");
    assert!(sub_dir.join(".git").is_file());
    assert!(sub_git_dir.join("config").is_file());
    base.git_ok_in(&sub_dir, &["config", "maintenance.auto", "false"]);
    (base, sub_dir, sub_git_dir)
}

fn copy_submodule_sandbox(base: &Sandbox) -> (Sandbox, PathBuf, PathBuf) {
    let copy = base.copy_with_new_root();
    let mut olds = vec![base.root.to_string_lossy().into_owned()];
    if let Ok(canon) = fs::canonicalize(&base.root) {
        let cs = canon.to_string_lossy().into_owned();
        if !olds.contains(&cs) {
            olds.push(cs);
        }
    }
    let new_root = copy.root.to_string_lossy().into_owned();
    let sub_dir = copy.repo.join("sub");
    let sub_git_dir = copy.repo.join(".git/modules/sub");
    rewrite_file_roots(&sub_dir.join(".git"), &olds, &new_root);
    rewrite_file_roots(&sub_git_dir.join("config"), &olds, &new_root);
    rewrite_dir_files(&sub_git_dir.join("hooks"), &olds, &new_root);
    (copy, sub_dir, sub_git_dir)
}

#[test]
fn submodule_config_hook_falls_back_with_parity() {
    verify_official_git_254();
    let (base, sub_dir, sub_git_dir) = setup_submodule_base("sub-cfg-hook");
    let cfg = base.rec_cfg("pic", "post-index-change");
    base.append_config(&sub_git_dir.join("config"), &cfg);
    make_stat_dirty(&sub_dir.join("s.txt"));

    let mut cases = Vec::new();
    for (cmd, want_reason) in [
        ("git status --porcelain", "status hook"),
        ("git diff", "diff hook"),
        ("git diff HEAD", "diff hook"),
    ] {
        cases.push((
            cmd,
            want_reason,
            copy_submodule_sandbox(&base),
            copy_submodule_sandbox(&base),
            copy_submodule_sandbox(&base),
        ));
    }
    settle();

    for (cmd, want_reason, (s_strict, _, sub_git_s), (s_git, _, _), (s_rush, _, _)) in cases {
        let git_args: Vec<&str> = cmd.split_whitespace().skip(1).collect();
        let sub_idx_s = fs::metadata(sub_git_s.join("index")).unwrap().ino();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, cmd, &[]);
        assert_eq!(strict.code, 125, "{cmd}: stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{cmd}: {strict_pkts:?}");
        assert_eq!(
            fs::metadata(sub_git_s.join("index")).unwrap().ino(),
            sub_idx_s,
            "{cmd}"
        );
        assert!(s_strict.read_events().is_empty(), "{cmd}");

        let want = s_git.git_in(&s_git.repo, &git_args, &[]);
        let want_evs = s_git.read_events();
        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, cmd, &[]);
        let got_evs = s_rush.read_events();

        assert_eq!(got.code, want.code, "{cmd}: stderr={}", got.stderr);
        assert_eq!(got.stdout, want.stdout, "{cmd}");
        assert_eq!(got.stderr, want.stderr, "{cmd}");
        assert_eq!(got_evs, want_evs, "{cmd}");
        assert_eq!(reasons, [want_reason], "{cmd}");
    }
}

#[test]
fn submodule_file_hook_and_hooks_path_fall_back_with_parity() {
    verify_official_git_254();
    let mechanisms = [("file_hook", "hook"), ("hooks_path", "config-hooks-path")];
    for (mech, want_suffix) in mechanisms {
        let (base, sub_dir, sub_git_dir) = setup_submodule_base(&format!("sub-{mech}"));
        match mech {
            "file_hook" => base.write_file_hook(&sub_git_dir, "post-index-change"),
            "hooks_path" => {
                let hp = base.root.join("custom-hooks");
                base.write_hook_in(&hp, "post-index-change");
                base.append_config(
                    &sub_git_dir.join("config"),
                    &format!("[core]\n\thooksPath = {}\n", hp.display()),
                );
            }
            _ => unreachable!(),
        }
        make_stat_dirty(&sub_dir.join("s.txt"));

        let mut cases = Vec::new();
        for (cmd, prefix) in [
            ("git status --porcelain", "status"),
            ("git diff", "diff"),
            ("git diff HEAD", "diff"),
        ] {
            cases.push((
                cmd,
                format!("{prefix} {want_suffix}"),
                copy_submodule_sandbox(&base),
                copy_submodule_sandbox(&base),
                copy_submodule_sandbox(&base),
            ));
        }
        settle();

        for (cmd, want_reason, (s_strict, _, sub_git_s), (s_git, _, _), (s_rush, _, _)) in cases {
            let label = format!("{mech}/{cmd}");
            let git_args: Vec<&str> = cmd.split_whitespace().skip(1).collect();
            let sub_idx_s = fs::metadata(sub_git_s.join("index")).unwrap().ino();
            let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, cmd, &[]);
            assert_eq!(strict.code, 125, "{label}: stderr={}", strict.stderr);
            assert!(strict_pkts.is_empty(), "{label}: {strict_pkts:?}");
            assert_eq!(
                fs::metadata(sub_git_s.join("index")).unwrap().ino(),
                sub_idx_s,
                "{label}"
            );
            assert!(s_strict.read_events().is_empty(), "{label}");

            let want = s_git.git_in(&s_git.repo, &git_args, &[]);
            let want_evs = s_git.read_events();
            let (got, reasons) = s_rush.reasons_in(&s_rush.repo, cmd, &[]);
            let got_evs = s_rush.read_events();

            assert_eq!(got.code, want.code, "{label}: stderr={}", got.stderr);
            assert_eq!(got.stdout, want.stdout, "{label}");
            assert_eq!(got.stderr, want.stderr, "{label}");
            assert_eq!(got_evs, want_evs, "{label}");
            assert_eq!(reasons, [want_reason.as_str()], "{label}");
        }
    }
}

#[test]
fn submodule_without_hooks_stays_native() {
    verify_official_git_254();
    let (base, sub_dir, _) = setup_submodule_base("sub-ctrl");
    make_stat_dirty(&sub_dir.join("s.txt"));
    settle();

    for cmd in ["git status --porcelain", "git diff", "git diff HEAD"] {
        let git_args: Vec<&str> = cmd.split_whitespace().skip(1).collect();
        let want = base.git_in(&base.repo, &git_args, &[]);
        let (got, reasons) = base.reasons_in(&base.repo, cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(got.code, 0, "{cmd}: stderr={}", got.stderr);
        assert_eq!(got.stdout, want.stdout, "{cmd}");
        assert_eq!(got.stderr, want.stderr, "{cmd}");
        assert!(reasons.is_empty(), "{cmd}: {reasons:?}");
    }
}
