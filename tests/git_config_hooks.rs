//! Issue 331: Git 2.54 config-defined hooks (`hook.<name>.command` / `hook.<name>.event`)
//! must never be bypassed by native git commands. Any command that can trigger a hook must
//! fall back to official `/usr/bin/git` 2.54.0 before producing any side effect, recording
//! only a fixed fallback reason without leaking hook names, events, or commands.

mod common;

use std::fs::{self, File, FileTimes};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Out, RUSH};

const GIT: &str = "/usr/bin/git";
const PRIVATE: &str = "zqprivate";

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
    xdg: PathBuf,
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

impl Sandbox {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        // Keep root path short for UnixDatagram `telem.sock`.
        let root = PathBuf::from(format!("/tmp/rgh-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("h");
        let xdg = root.join("x");
        let trash = root.join("t");
        let daemon = root.join("d");
        let repo = root.join("repo");
        let bare = root.join("remote.git");
        let log = root.join(format!("{tag}.log"));
        let rec = root.join("rec.sh");
        for d in [&home, &xdg, &trash, &daemon, &repo, &bare] {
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
            trash,
            daemon,
            repo,
            bare,
            log,
            rec,
        };
        s.git_ok_in(&s.bare, &["init", "-q", "--bare", "-b", "main"]);
        s.git_ok(&["init", "-q", "-b", "main"]);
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
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(format!("/tmp/rgh-{}-c{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let st = common::command("cp")
            .args(["-Rp"])
            .arg(&self.root)
            .arg(&root)
            .status()
            .unwrap();
        assert!(st.success());
        let daemon = root.join("d");
        fs::set_permissions(&daemon, fs::Permissions::from_mode(0o700)).unwrap();
        Sandbox {
            home: root.join("h"),
            xdg: root.join("x"),
            trash: root.join("t"),
            daemon,
            repo: root.join("repo"),
            bare: root.join("remote.git"),
            log: root.join(self.log.file_name().unwrap()),
            rec: root.join("rec.sh"),
            root,
        }
    }

    fn base_env<'a>(&'a self, more: &'a [(&'a str, &'a str)]) -> Vec<(&'a str, String)> {
        let mut env = vec![
            ("PATH", "/usr/bin:/bin".to_string()),
            ("HOME", self.home.to_string_lossy().into_owned()),
            ("XDG_CONFIG_HOME", self.xdg.to_string_lossy().into_owned()),
            ("RUSH_TRASH_DIR", self.trash.to_string_lossy().into_owned()),
            (
                "RUSH_DAEMON_DIR",
                self.daemon.to_string_lossy().into_owned(),
            ),
            ("LC_ALL", "C".to_string()),
            ("LANG", "C".to_string()),
            ("GIT_CONFIG_NOSYSTEM", "1".to_string()),
            ("GIT_CONFIG_GLOBAL", "/dev/null".to_string()),
            ("GIT_TERMINAL_PROMPT", "0".to_string()),
            ("GIT_AUTHOR_NAME", "Tester".to_string()),
            ("GIT_AUTHOR_EMAIL", "t@t.invalid".to_string()),
            ("GIT_COMMITTER_NAME", "Tester".to_string()),
            ("GIT_COMMITTER_EMAIL", "t@t.invalid".to_string()),
            ("GIT_AUTHOR_DATE", "1734150000 +0800".to_string()),
            ("GIT_COMMITTER_DATE", "1734150000 +0800".to_string()),
        ];
        for (k, v) in more {
            if let Some(slot) = env.iter_mut().find(|(ek, _)| ek == k) {
                slot.1 = (*v).to_string();
            } else {
                env.push((*k, (*v).to_string()));
            }
        }
        env
    }

    fn run_in(&self, cwd: &Path, program: &str, args: &[&str], more: &[(&str, &str)]) -> Out {
        let mut cmd = common::command(program);
        cmd.env_clear().current_dir(cwd).env("PWD", cwd).args(args);
        for (k, v) in self.base_env(more) {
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
        self.run_in(cwd, GIT, args, more)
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

    fn rush_in(&self, cwd: &Path, cmd: &str, more: &[(&str, &str)]) -> Out {
        self.run_in(cwd, RUSH, &["-c", cmd], more)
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

    fn reasons_in(&self, cwd: &Path, cmd: &str, more: &[(&str, &str)]) -> (Out, Vec<String>) {
        let mut out = None;
        let pkts = self.packets(|| {
            out = Some(self.rush_in(cwd, cmd, more));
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

    fn write_file_hook(&self, git_dir: &Path, name: &str) {
        let path = git_dir.join("hooks").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body = format!(
            "#!/bin/sh\nprintf \"%s(%s)\\n\" \"{name}\" \"$*\" >> \"{}\"\nexit 0\n",
            self.log.display()
        );
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn verify_official_git_254() {
    let out = common::command(GIT).arg("--version").output().unwrap();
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
        assert!(!s.git_ok_in(&s.bare, &["show-ref"]).is_empty());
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
    for (label, mode, want_reason) in sources {
        let s = Sandbox::new(&format!("push-{label}"));
        let cfg_text = "[hook \"chk\"]\n\tcommand = false\n\tevent = pre-push\n";
        let mut cwd = s.repo.clone();
        let mut cmd = "git push origin main".to_string();
        let mut extra: Vec<(&str, &str)> = Vec::new();
        let gfile = s.root.join("global.gitconfig");
        let gstr;
        match mode {
            "repo" => s.append_config(&s.repo.join(".git/config"), cfg_text),
            "global_env" => {
                fs::write(&gfile, cfg_text).unwrap();
                gstr = gfile.to_string_lossy().into_owned();
                extra.push(("GIT_CONFIG_GLOBAL", gstr.as_str()));
                // Leak not needed; run inside match arm below.
                let strict = s.rush_in(
                    &cwd,
                    &cmd,
                    &[
                        ("GIT_CONFIG_GLOBAL", gstr.as_str()),
                        ("RUSH_TOOL_STRICT", "1"),
                    ],
                );
                assert_eq!(strict.code, 125, "{label}: {}", strict.stderr);
                assert_eq!(s.bare_refs(), "", "{label}");
                assert_eq!(count_loose_objects(&s.bare), 0, "{label}");
                let want = s.git_in(
                    &cwd,
                    &["push", "origin", "main"],
                    &[("GIT_CONFIG_GLOBAL", gstr.as_str())],
                );
                let (got, reasons) =
                    s.reasons_in(&cwd, &cmd, &[("GIT_CONFIG_GLOBAL", gstr.as_str())]);
                assert_eq!(got.code, want.code, "{label}");
                assert_eq!(want.code, 1, "{label}");
                assert_eq!(reasons, [want_reason], "{label}");
                assert_eq!(s.bare_refs(), "", "{label}");
                continue;
            }
            "global_home" => {
                fs::write(s.home.join(".gitconfig"), cfg_text).unwrap();
                extra.push(("GIT_CONFIG_GLOBAL", ""));
                // Use unset GIT_CONFIG_GLOBAL by running with HOME/.gitconfig directly.
                let mut gcmd = common::command(GIT);
                gcmd.env_clear()
                    .current_dir(&cwd)
                    .args(["push", "origin", "main"]);
                for (k, v) in s.base_env(&[]) {
                    if k != "GIT_CONFIG_GLOBAL" {
                        gcmd.env(k, v);
                    }
                }
                let want = gcmd.output().unwrap();
                assert_eq!(want.status.code(), Some(1), "{label}");
                assert_eq!(s.bare_refs(), "", "{label}");
                let pkts = s.packets(|| {
                    let mut rcmd = common::command(RUSH);
                    rcmd.env_clear()
                        .current_dir(&cwd)
                        .args(["-c", "git push origin main"]);
                    for (k, v) in s.base_env(&[]) {
                        if k != "GIT_CONFIG_GLOBAL" {
                            rcmd.env(k, v);
                        }
                    }
                    let out = rcmd.output().unwrap();
                    assert_eq!(out.status.code(), Some(1), "{label}");
                });
                assert_eq!(pkts.len(), 1, "{label}: {pkts:?}");
                assert!(pkts[0].contains("\"reason\":\"hook\""), "{label}: {pkts:?}");
                assert_eq!(s.bare_refs(), "", "{label}");
                continue;
            }
            "include" => {
                let inc = s.root.join("inc.cfg");
                fs::write(&inc, cfg_text).unwrap();
                s.append_config(
                    &s.repo.join(".git/config"),
                    &format!("[include]\n\tpath = {}\n", inc.display()),
                );
            }
            "include_if" => {
                let inc = s.root.join("inc_if.cfg");
                fs::write(&inc, cfg_text).unwrap();
                s.append_config(
                    &s.repo.join(".git/config"),
                    &format!(
                        "[includeIf \"onbranch:main\"]\n\tpath = {}\n",
                        inc.display()
                    ),
                );
            }
            "dash_c" => {
                cmd = "git -c hook.chk.event=pre-push -c hook.chk.command=false push origin main"
                    .to_string();
            }
            "worktree_cfg" => {
                let wt = s.root.join("wt_cfg");
                s.git_ok(&["config", "extensions.worktreeConfig", "true"]);
                s.git_ok(&["worktree", "add", "-q", "-b", "wtb", wt.to_str().unwrap()]);
                s.git_ok_in(&wt, &["config", "--worktree", "hook.chk.event", "pre-push"]);
                s.git_ok_in(&wt, &["config", "--worktree", "hook.chk.command", "false"]);
                cwd = wt;
                cmd = "git push origin wtb".to_string();
            }
            "linked_wt_repo" => {
                let wt = s.root.join("wt_inh");
                s.git_ok(&["worktree", "add", "-q", "-b", "wtb", wt.to_str().unwrap()]);
                s.append_config(&s.repo.join(".git/config"), cfg_text);
                cwd = wt;
                cmd = "git push origin wtb".to_string();
            }
            _ => unreachable!(),
        }
        let strict = s.rush_in(&cwd, &cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "{label}: {}", strict.stderr);
        assert_eq!(s.bare_refs(), "", "{label}");
        assert_eq!(count_loose_objects(&s.bare), 0, "{label}");
        let (got, reasons) = s.reasons_in(&cwd, &cmd, &extra);
        assert_eq!(got.code, 1, "{label}: stderr={}", got.stderr);
        assert_eq!(reasons, [want_reason], "{label}");
        assert_eq!(s.bare_refs(), "", "{label}");
        assert_eq!(count_loose_objects(&s.bare), 0, "{label}");
    }

    // 3. Recording pre-push & reference-transaction: exact count parity with /usr/bin/git
    {
        let s_git = Sandbox::new("push-rec-git");
        let cfg = format!(
            "{}{}",
            s_git.rec_cfg("pp", "pre-push"),
            s_git.rec_cfg("rt", "reference-transaction")
        );
        s_git.append_config(&s_git.repo.join(".git/config"), &cfg);
        let s_rush = s_git.copy_with_new_root();
        // Rewrite rec/log paths in s_rush's config to point to s_rush's own files.
        let rcfg = format!(
            "{}{}",
            s_rush.rec_cfg("pp", "pre-push"),
            s_rush.rec_cfg("rt", "reference-transaction")
        );
        let base_cfg = fs::read_to_string(s_git.repo.join(".git/config")).unwrap();
        let trimmed = base_cfg.split("[hook \"").next().unwrap().to_string();
        fs::write(s_rush.repo.join(".git/config"), trimmed + &rcfg).unwrap();

        let want = s_git.git_in(&s_git.repo, &["push", "origin", "main"], &[]);
        let want_evs = s_git.read_events();
        let (got, reasons) = s_rush.reasons_in(&s_rush.repo, "git push origin main", &[]);
        let got_evs = s_rush.read_events();
        assert_eq!(got.code, want.code);
        assert_eq!(reasons, ["push hook"]);
        assert_eq!(got_evs, want_evs);
        assert_eq!(
            got_evs
                .iter()
                .filter(|e| e.starts_with("pre-push("))
                .count(),
            1
        );
    }

    // 4. Remote bare repo config hook.* and core.hooksPath
    {
        let s = Sandbox::new("push-remote-hook");
        s.append_config(
            &s.bare.join("config"),
            "[hook \"srv\"]\n\tcommand = false\n\tevent = pre-receive\n",
        );
        let strict = s.rush("git push origin main", &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert_eq!(s.bare_refs(), "");
        let (got, reasons) = s.reasons_in(&s.repo, "git push origin main", &[]);
        assert_eq!(got.code, 1, "stderr={}", got.stderr);
        assert_eq!(reasons, ["push hook"]);
        assert_eq!(s.bare_refs(), "");
    }
    {
        let s = Sandbox::new("push-remote-hp");
        s.append_config(
            &s.bare.join("config"),
            "[core]\n\thooksPath = /nonexistent-hooks\n",
        );
        let strict = s.rush("git push origin main", &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        let (_got, reasons) = s.reasons_in(&s.repo, "git push origin main", &[]);
        assert_eq!(reasons, ["push config-hooks-path"]);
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
        let s = Sandbox::new("wt-cfg-ref");
        let wt = s.root.join("wt_bad");
        s.append_config(
            &s.repo.join(".git/config"),
            "[hook \"chk\"]\n\tcommand = false\n\tevent = reference-transaction\n",
        );
        let cmd = format!("git worktree add -b wtb {}", wt.display());
        let strict = s.rush(&cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert!(!wt.exists());
        assert!(!s.repo.join(".git/worktrees").exists());
        assert!(!s.repo.join(".git/refs/heads/wtb").exists());

        let (got, reasons) = s.reasons_in(&s.repo, &cmd, &[]);
        assert_eq!(got.code, 255, "stderr={}", got.stderr);
        assert_eq!(reasons, ["worktree hook"]);
        assert!(!wt.exists());
        assert!(!s.repo.join(".git/worktrees").exists());
        assert!(!s.repo.join(".git/refs/heads/wtb").exists());
    }

    // Recording config hooks (reference-transaction, post-index-change, post-checkout) parity
    {
        let s_git = Sandbox::new("wt-rec-git");
        let s_rush = s_git.copy_with_new_root();
        for s in [&s_git, &s_rush] {
            let cfg = format!(
                "{}{}{}",
                s.rec_cfg("rt", "reference-transaction"),
                s.rec_cfg("pic", "post-index-change"),
                s.rec_cfg("pc", "post-checkout")
            );
            s.append_config(&s.repo.join(".git/config"), &cfg);
        }
        let wt_g = s_git.root.join("wt_rec");
        let wt_r = s_rush.root.join("wt_rec");
        let want = s_git.git_in(
            &s_git.repo,
            &["worktree", "add", "-b", "wtb", wt_g.to_str().unwrap()],
            &[],
        );
        let want_evs = s_git.read_events();
        let (got, reasons) = s_rush.reasons_in(
            &s_rush.repo,
            &format!("git worktree add -b wtb {}", wt_r.display()),
            &[],
        );
        let got_evs = s_rush.read_events();
        assert_eq!(got.code, want.code);
        assert_eq!(reasons, ["worktree hook"]);
        assert_eq!(got_evs, want_evs);
        assert!(!got_evs.is_empty());
    }

    // Executable file hooks: reference-transaction & post-index-change
    for hook_name in ["reference-transaction", "post-index-change"] {
        let s = Sandbox::new(&format!("wt-file-{hook_name}"));
        let wt = s.root.join("wt_f");
        s.write_file_hook(&s.repo.join(".git"), hook_name);
        let cmd = format!("git worktree add -b wtb {}", wt.display());
        let strict = s.rush(&cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "{hook_name}: {}", strict.stderr);
        assert!(!wt.exists());
        let (got, reasons) = s.reasons_in(&s.repo, &cmd, &[]);
        assert_eq!(got.code, 0, "{hook_name}: {}", got.stderr);
        assert_eq!(reasons, ["worktree hook"], "{hook_name}");
        assert!(!s.read_events().is_empty(), "{hook_name}");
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
        let s = Sandbox::new(&format!("add-{label}"));
        fs::write(s.repo.join("b.txt"), "two\n").unwrap();
        s.append_config(&s.repo.join(".git/config"), &cfg_fn(&s));
        let idx_before = fs::read(s.repo.join(".git/index")).unwrap();
        let strict = s.rush("git add b.txt", &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "{label}: {}", strict.stderr);
        assert_eq!(
            fs::read(s.repo.join(".git/index")).unwrap(),
            idx_before,
            "{label}"
        );
        let (got, reasons) = s.reasons_in(&s.repo, "git add b.txt", &[]);
        assert_eq!(got.code, 0, "{label}: {}", got.stderr);
        assert_eq!(reasons, ["add hook"], "{label}");
        assert_eq!(s.read_events(), ["post-index-change(0 0)"], "{label}");
    }

    // Malformed hook (event without command) -> strict leaves index untouched;
    // non-strict matches official git 2.54.0 (exit 128, same stderr & staged state).
    {
        let s_rush = Sandbox::new("add-malformed");
        fs::write(s_rush.repo.join("b.txt"), "two\n").unwrap();
        s_rush.append_config(
            &s_rush.repo.join(".git/config"),
            "[hook \"x\"]\n\tevent = post-index-change\n",
        );
        let s_git = s_rush.copy_with_new_root();
        let idx_before = fs::read(s_rush.repo.join(".git/index")).unwrap();
        let strict = s_rush.rush("git add b.txt", &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert_eq!(
            fs::read(s_rush.repo.join(".git/index")).unwrap(),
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

    // Executable file hook & core.hooksPath
    {
        let s = Sandbox::new("add-file-hook");
        fs::write(s.repo.join("b.txt"), "two\n").unwrap();
        s.write_file_hook(&s.repo.join(".git"), "post-index-change");
        let strict = s.rush("git add b.txt", &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        let (got, reasons) = s.reasons_in(&s.repo, "git add b.txt", &[]);
        assert_eq!(got.code, 0, "stderr={}", got.stderr);
        assert_eq!(reasons, ["add hook"]);
        assert_eq!(s.read_events(), ["post-index-change(0 0)"]);
    }
    {
        let s = Sandbox::new("add-hp");
        fs::write(s.repo.join("b.txt"), "two\n").unwrap();
        s.append_config(
            &s.repo.join(".git/config"),
            "[core]\n\thooksPath = /nonexistent-hooks\n",
        );
        let strict = s.rush("git add b.txt", &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        let (_got, reasons) = s.reasons_in(&s.repo, "git add b.txt", &[]);
        assert_eq!(reasons, ["add config-hooks-path"]);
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
        let s = Sandbox::new("status-hook");
        let cfg = s.rec_cfg("pic", "post-index-change");
        s.append_config(&s.repo.join(".git/config"), &cfg);
        make_stat_dirty(&s.repo.join("a.txt"));
        settle();

        // GIT_OPTIONAL_LOCKS=0 does not write index -> stays native, 0 hooks
        let (no_lock, reasons) = s.reasons_in(
            &s.repo,
            "git status --porcelain",
            &[("GIT_OPTIONAL_LOCKS", "0"), ("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(no_lock.code, 0, "stderr={}", no_lock.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
        assert!(s.read_events().is_empty());

        let before = fs::metadata(s.repo.join(".git/index")).unwrap().ino();
        let strict = s.rush("git status --porcelain", &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "stderr={}", strict.stderr);
        assert_eq!(
            fs::metadata(s.repo.join(".git/index")).unwrap().ino(),
            before
        );

        let (got, reasons) = s.reasons_in(&s.repo, "git status --porcelain", &[]);
        assert_eq!(got.code, 0, "stderr={}", got.stderr);
        assert_eq!(reasons, ["status hook"]);
        assert_eq!(s.read_events(), ["post-index-change(0 0)"]);

        // Now settled/clean -> stays native, 0 hooks
        let (clean, reasons) = s.reasons_in(
            &s.repo,
            "git status --porcelain",
            &[("RUSH_TOOL_STRICT", "1")],
        );
        assert_eq!(clean.code, 0, "stderr={}", clean.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
        assert!(s.read_events().is_empty());
    }
}

#[test]
fn diff_worktree_respects_config_hooks_and_reads_stay_native() {
    verify_official_git_254();

    // Control group: no hooks -> diff stays native
    {
        let s = Sandbox::new("diff-ctrl");
        let (out, reasons) = s.reasons_in(&s.repo, "git diff", &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(out.code, 0, "stderr={}", out.stderr);
        assert!(reasons.is_empty(), "{reasons:?}");
    }

    let s = Sandbox::new("diff-hook");
    let cfg = s.rec_cfg("pic", "post-index-change");
    s.append_config(&s.repo.join(".git/config"), &cfg);
    s.git_ok(&["commit", "-q", "--allow-empty", "-m", "c2"]);
    let _ = s.read_events();
    make_stat_dirty(&s.repo.join("a.txt"));
    settle();

    // Pure read commands + non-worktree diffs stay native even with hook.*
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
        "git diff HEAD~1 HEAD",
    ] {
        let (out, reasons) = s.reasons_in(&s.repo, cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(out.code, 0, "{cmd}: stderr={}", out.stderr);
        assert!(reasons.is_empty(), "{cmd}: {reasons:?}");
        assert!(s.read_events().is_empty(), "{cmd}");
    }

    // Worktree-comparing diff falls back with reason `diff hook` and triggers hook once
    for cmd in ["git diff", "git diff HEAD"] {
        make_stat_dirty(&s.repo.join("a.txt"));
        settle();
        let strict = s.rush(cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(strict.code, 125, "{cmd}: stderr={}", strict.stderr);
        let (got, reasons) = s.reasons_in(&s.repo, cmd, &[]);
        assert_eq!(got.code, 0, "{cmd}: stderr={}", got.stderr);
        assert_eq!(reasons, ["diff hook"], "{cmd}");
        assert_eq!(s.read_events(), ["post-index-change(0 0)"], "{cmd}");
    }
}

#[test]
fn fallback_telemetry_never_leaks_hook_content() {
    verify_official_git_254();
    let s = Sandbox::new("leak");
    let cfg = format!(
        "[hook \"{PRIVATE}-name\"]\n\tevent = {PRIVATE}-event\n\tcommand = echo {PRIVATE}-cmd\n"
    );
    s.append_config(&s.repo.join(".git/config"), &cfg);
    make_stat_dirty(&s.repo.join("a.txt"));
    settle();
    let wt = s.root.join("wt_leak");
    let cmds = [
        "git push origin main".to_string(),
        format!("git worktree add -b wtb {}", wt.display()),
        "git add a.txt".to_string(),
        "git status --porcelain".to_string(),
        "git diff".to_string(),
    ];
    for cmd in &cmds {
        let pkts = s.packets(|| {
            let _ = s.rush(cmd, &[("RUSH_TOOL_STRICT", "1")]);
        });
        // Wait: strict mode sends no telemetry; run without strict on non-mutating check?
        // Instead use a failing hook or check non-strict packets.
        assert!(pkts.is_empty());
    }
    // Now run without strict mode (hook event name is unknown so official git ignores it and does nothing risky).
    for cmd in [
        "git push origin main".to_string(),
        format!(
            "git worktree add -b wtb2 {}",
            s.root.join("wt_leak2").display()
        ),
        "git add a.txt".to_string(),
        "git status --porcelain".to_string(),
        "git diff".to_string(),
    ] {
        if cmd == "git status --porcelain" || cmd == "git diff" {
            make_stat_dirty(&s.repo.join("a.txt"));
            settle();
        }
        let pkts = s.packets(|| {
            let out = s.rush(&cmd, &[]);
            assert_eq!(out.code, 0, "{cmd}: {}", out.stderr);
        });
        assert_eq!(pkts.len(), 1, "{cmd}: {pkts:?}");
        let p = &pkts[0];
        assert!(!p.contains(PRIVATE), "{cmd}: leaked {p}");
        assert!(p.contains("\"reason\":\"hook\""), "{cmd}: {p}");
        let keys: Vec<&str> = p
            .split("\":")
            .filter_map(|part| part.rsplit('"').next())
            .take(p.matches("\":").count())
            .collect();
        assert_eq!(keys, ["ev", "command", "reason"], "{cmd}: {p}");
    }
}
