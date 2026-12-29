//! Issue 331: Git 2.54 config-defined hooks (`hook.<name>.command` / `hook.<name>.event`)
//! and file / `core.hooksPath` hooks must never be bypassed by native git commands. Any command
//! that can trigger a hook must fall back to official `/usr/bin/git` 2.54.0 before producing
//! any side effect, recording only a fixed fallback reason without leaking hook names, events,
//! or commands.

mod common;

use std::ffi::OsString;
use std::fs::{self, File, FileTimes};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Out, RUSH};

const GIT: &str = "/usr/bin/git";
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
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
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
        program: &str,
        args: &[&str],
        more: &[(&str, &str)],
        remove: &[&str],
    ) -> Out {
        let mut cmd = common::command(program);
        cmd.env_clear().current_dir(cwd).env("PWD", cwd).args(args);
        for (k, v) in self.base_env(more, remove) {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn");
        Out {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            code: common::code_or_signal(out.status),
        }
    }

    fn git_in(&self, cwd: &Path, args: &[&str], more: &[(&str, &str)]) -> Out {
        self.run_in_ex(cwd, GIT, args, more, &[])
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
        self.run_in_ex(cwd, RUSH, &["-c", cmd], more, &[])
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
            out = Some(self.run_in_ex(cwd, RUSH, &["-c", cmd], &vars, remove));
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
            out = Some(self.run_in_ex(cwd, RUSH, &["-c", cmd], more, remove));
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

fn verify_official_git_254() {
    let out = common::command(GIT)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success(), "/usr/bin/git --version failed");
    let ver = String::from_utf8_lossy(&out.stdout);
    assert!(
        ver.contains("2.54.0"),
        "expected /usr/bin/git 2.54.0, got: {ver}"
    );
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
        let want = s_git.run_in_ex(&cwd_g, GIT, &git_args, &env_g_ref, &remove_env);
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

        let idx_before = fs::read(s_strict.repo.join(".git/index")).unwrap();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, "git add b.txt", &[]);
        assert_eq!(strict.code, 125, "{label}: {}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{label}: {strict_pkts:?}");
        assert_eq!(
            fs::read(s_strict.repo.join(".git/index")).unwrap(),
            idx_before,
            "{label}"
        );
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

        let idx_before = fs::read(s_strict.repo.join(".git/index")).unwrap();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, "git add b.txt", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(
            fs::read(s_strict.repo.join(".git/index")).unwrap(),
            idx_before
        );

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

        let idx_before = fs::read(s_strict.repo.join(".git/index")).unwrap();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, "git add b.txt", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(
            fs::read(s_strict.repo.join(".git/index")).unwrap(),
            idx_before
        );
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

        let idx_before = fs::read(s_strict.repo.join(".git/index")).unwrap();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, "git add b.txt", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(
            fs::read(s_strict.repo.join(".git/index")).unwrap(),
            idx_before
        );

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
        let before = fs::metadata(s.repo.join(".git/index")).unwrap().ino();
        let (out, reasons) = s.reasons_in(
            &s.repo,
            "git status --porcelain",
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(out.code, 0, "stderr={}", out.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
        assert_ne!(
            fs::metadata(s.repo.join(".git/index")).unwrap().ino(),
            before
        );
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

        let before = fs::metadata(s_strict.repo.join(".git/index"))
            .unwrap()
            .ino();
        let (strict, strict_pkts) =
            s_strict.strict_run(&s_strict.repo, "git status --porcelain", &[]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{strict_pkts:?}");
        assert_eq!(
            fs::metadata(s_strict.repo.join(".git/index"))
                .unwrap()
                .ino(),
            before
        );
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
    let idx_before = fs::metadata(s_reads.repo.join(".git/index")).unwrap().ino();
    for cmd in [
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
    ] {
        let (out, reasons) = s_reads.reasons_in(&s_reads.repo, cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(out.code, 0, "{cmd}: stderr={}", out.stderr);
        assert!(reasons.is_empty(), "{cmd}: {reasons:?}");
        assert!(s_reads.read_events().is_empty(), "{cmd}");
        assert_eq!(
            fs::metadata(s_reads.repo.join(".git/index")).unwrap().ino(),
            idx_before,
            "{cmd}"
        );
    }

    // Worktree-comparing diff falls back with reason `diff hook` and triggers hook once
    for (cmd, s_strict, s_rush) in pairs {
        let before = fs::metadata(s_strict.repo.join(".git/index"))
            .unwrap()
            .ino();
        let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, cmd, &[]);
        assert_eq!(strict.code, 125, "{cmd}: stderr={}", strict.stderr);
        assert!(strict_pkts.is_empty(), "{cmd}: {strict_pkts:?}");
        assert_eq!(
            fs::metadata(s_strict.repo.join(".git/index"))
                .unwrap()
                .ino(),
            before,
            "{cmd}"
        );
        assert!(s_strict.read_events().is_empty(), "{cmd}");

        let before_r = fs::metadata(s_rush.repo.join(".git/index")).unwrap().ino();
        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, cmd, &[]);
        assert_eq!(got.code, 0, "{cmd}: stderr={}", got.stderr);
        assert_eq!(reasons, ["diff hook"], "{cmd}");
        assert_eq!(s_rush.read_events(), ["post-index-change(0 0)"], "{cmd}");
        assert_ne!(
            fs::metadata(s_rush.repo.join(".git/index")).unwrap().ino(),
            before_r,
            "{cmd}"
        );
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
            let idx_before = fs::metadata(s_reads.repo.join(".git/index")).unwrap().ino();
            for cmd in [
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
            ] {
                let (out, reasons) = s_reads.reasons_in(&s_reads.repo, cmd, &extra);
                assert_eq!(out.code, 0, "{mech}/{opt_label}/{cmd}: {}", out.stderr);
                assert!(reasons.is_empty(), "{mech}/{opt_label}/{cmd}: {reasons:?}");
                assert!(s_reads.read_events().is_empty(), "{mech}/{opt_label}/{cmd}");
                assert_eq!(
                    fs::metadata(s_reads.repo.join(".git/index")).unwrap().ino(),
                    idx_before,
                    "{mech}/{opt_label}/{cmd}"
                );
            }
        }

        // Worktree-comparing diff updates index and triggers hook once even with GIT_OPTIONAL_LOCKS=0
        for (cmd, opt_lock, s_strict, s_git, s_rush) in cases {
            let label = format!("{mech}/{cmd}/opt={opt_lock:?}");
            let extra: Vec<(&str, &str)> = match opt_lock {
                Some(v) => vec![("GIT_OPTIONAL_LOCKS", v)],
                None => Vec::new(),
            };
            let git_args: Vec<&str> = cmd.split_whitespace().skip(1).collect();

            let idx_s = fs::metadata(s_strict.repo.join(".git/index"))
                .unwrap()
                .ino();
            let (strict, strict_pkts) = s_strict.strict_run(&s_strict.repo, cmd, &extra);
            if strict.code != 125 {
                failures.push(format!(
                    "{label}: strict code expected 125 got {} (stderr={:?})",
                    strict.code, strict.stderr
                ));
                continue;
            }
            assert!(strict_pkts.is_empty(), "{label}: {strict_pkts:?}");
            assert_eq!(
                fs::metadata(s_strict.repo.join(".git/index"))
                    .unwrap()
                    .ino(),
                idx_s,
                "{label}"
            );
            assert!(s_strict.read_events().is_empty(), "{label}");

            let idx_g = fs::metadata(s_git.repo.join(".git/index")).unwrap().ino();
            let want = s_git.git_in(&s_git.repo, &git_args, &extra);
            assert_eq!(want.code, 0, "{label}: {}", want.stderr);
            assert_ne!(
                fs::metadata(s_git.repo.join(".git/index")).unwrap().ino(),
                idx_g,
                "{label}"
            );
            assert_eq!(s_git.read_events(), ["post-index-change(0 0)"], "{label}");

            let idx_r = fs::metadata(s_rush.repo.join(".git/index")).unwrap().ino();
            let (got, reasons) = s_rush.reasons_in(&s_rush.repo, cmd, &extra);
            assert_eq!(got.code, want.code, "{label}: {}", got.stderr);
            assert_eq!(got.stdout, want.stdout, "{label}");
            assert_eq!(got.stderr, want.stderr, "{label}");
            assert_eq!(reasons, [want_reason], "{label}");
            assert_ne!(
                fs::metadata(s_rush.repo.join(".git/index")).unwrap().ino(),
                idx_r,
                "{label}"
            );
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
        let idx_before = fs::read(s.repo.join(".git/index")).unwrap();
        let ino_before = fs::metadata(s.repo.join(".git/index")).unwrap().ino();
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
                assert_eq!(
                    fs::read(s.repo.join(".git/index")).unwrap(),
                    idx_before,
                    "{kind}"
                );
                assert_eq!(
                    fs::metadata(s.repo.join(".git/index")).unwrap().ino(),
                    ino_before,
                    "{kind}"
                );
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
