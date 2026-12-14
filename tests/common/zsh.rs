//! Runs one command with `zsh -c '<invocation>'` and with `rush --agent-prefix`, and
//! compares everything that the agent can see: standard output, standard error, the
//! status, the file of `pwd -P`, and the files that the command left behind.

use super::{run_in, skipped, Fixture, RUSH};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const ZSH: &str = "/bin/zsh";

pub fn have_zsh() -> bool {
    let there = Path::new(ZSH).exists();
    if !there {
        skipped("no /bin/zsh");
    }
    there
}

/// The options that the snapshot of Claude Code sets.
pub const OPTIONS: &str = "setopt autocd\nsetopt autopushd\nsetopt interactivecomments\n\
    setopt nohashdirs\nsetopt pushdminus\nsetopt promptsubst\n";

pub struct Env {
    pub fx: Fixture,
    pub snapshot: PathBuf,
    runs: AtomicUsize,
}

#[derive(PartialEq, Debug)]
pub struct Seen {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
    pub cwd: Option<String>,
    pub files: Vec<String>,
}

/// The files of a case. Some names need care in a sort.
pub fn files(dir: &Path) {
    for n in [
        "a.txt",
        "B.txt",
        "c.txt",
        "_d.txt",
        ".h.txt",
        "sp ace.txt",
        "中文.txt",
        "中.txt",
        "一.txt",
        "あ.txt",
        "1.txt",
        "10.txt",
        "2.txt",
    ] {
        std::fs::write(dir.join(n), format!("{n}\n")).unwrap();
    }
    std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
    std::fs::write(dir.join("sub/s.txt"), "s\n").unwrap();
    std::fs::write(dir.join("sub/deep/d.log"), "d\n").unwrap();
}

fn listing(dir: &Path, under: &str, out: &mut Vec<String>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = format!("{under}{}", e.file_name().to_string_lossy());
        if e.file_type().unwrap().is_dir() {
            listing(&e.path(), &format!("{name}/"), out);
        } else {
            let data = std::fs::read(e.path()).unwrap_or_default();
            out.push(format!("{name}={}", String::from_utf8_lossy(&data)));
        }
    }
}

pub fn invocation(snapshot: &Path, command: &str, cwd_file: &Path) -> String {
    format!(
        "source {} 2>/dev/null || true && {{ \\builtin shopt -u extglob failglob || \\builtin setopt \
         NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS; }} \
         >/dev/null 2>&1 || true && {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} \
         >/dev/null 2>&1 || true && eval '{}' < /dev/null && pwd -P >| {}",
        snapshot.display(),
        command.replace('\'', "'\"'\"'"),
        cwd_file.display()
    )
}

impl Env {
    /// A snapshot of bash: rush must give such a call to bash.
    pub fn bash(name: &str) -> Env {
        let env = Env::new(name, "");
        let snapshot = env.snapshot.with_file_name("snapshot-bash-1-test.sh");
        std::fs::write(
            &snapshot,
            "# Snapshot file\nunalias -a 2>/dev/null || true\nexport PATH='/usr/bin:/bin'\n",
        )
        .unwrap();
        Env { snapshot, ..env }
    }

    pub fn new(name: &str, snapshot_more: &str) -> Env {
        let fx = Fixture::new(name);
        let dir = fx.dir.join("shell-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        let snapshot = dir.join("snapshot-zsh-1-test.sh");
        std::fs::write(
            &snapshot,
            format!(
                "# Snapshot file\nunalias -a 2>/dev/null || true\nmyfn () {{\n\techo from-myfn\n}}\n\
                 {OPTIONS}{snapshot_more}export PATH='/usr/bin:/bin'\n"
            ),
        )
        .unwrap();
        Env {
            fx,
            snapshot,
            runs: AtomicUsize::new(0),
        }
    }

    /// Run `command` in a new folder with the files of `files`.
    pub fn run(&self, shell: &str, command: &str, env: &[(&str, &str)]) -> (Seen, String) {
        // the same length for both shells: the name can be in a message
        let n = self.runs.fetch_add(1, Ordering::Relaxed);
        let base = self.fx.dir.join(format!("run{n:06}"));
        let dir = base.join("w");
        std::fs::create_dir_all(&dir).unwrap();
        files(&dir);
        let cwd_file = base.join("cwd");
        let trace = base.join("trace");
        let inv = invocation(&self.snapshot, command, &cwd_file);
        let mut all: Vec<(&str, &str)> = vec![("RUSH_AGENT_TRACE", trace.to_str().unwrap())];
        all.extend_from_slice(env);
        let args: Vec<&str> = if shell == RUSH {
            vec!["--agent-prefix", &inv]
        } else {
            vec!["-c", &inv]
        };
        let o = run_in(&dir, shell, &args, None, &all);
        let here = std::fs::canonicalize(&dir).unwrap();
        let clean = |s: String| {
            s.replace(here.to_str().unwrap(), "<dir>")
                .replace(dir.to_str().unwrap(), "<dir>")
                // the folder above, which has another name in each run
                .replace(here.parent().unwrap().to_str().unwrap(), "<base>")
                .replace(base.to_str().unwrap(), "<base>")
                // zsh shows a path with letters changed, such as after `cd a b`
                .replace(&format!("run{n:06}"), "<run>")
        };
        let mut left = Vec::new();
        listing(&dir, "", &mut left);
        let left: Vec<String> = left.into_iter().map(clean).collect();
        let seen = Seen {
            stdout: clean(o.stdout),
            stderr: clean(o.stderr),
            code: o.code,
            cwd: std::fs::read_to_string(&cwd_file).ok().map(clean),
            files: left,
        };
        let route = std::fs::read_to_string(&trace).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&base);
        (seen, route.trim_end().to_string())
    }

    /// The difference for one command, if there is one. `by_rush`: rush must run it
    /// itself, so that a fallback cannot make the case pass.
    pub fn differ(&self, command: &str, env: &[(&str, &str)], by_rush: bool) -> Option<String> {
        let (z, _) = self.run(ZSH, command, env);
        let (r, route) = self.run(RUSH, command, env);
        let first = route.lines().next().unwrap_or("");
        if z == r && (!by_rush || first == "rush") {
            return None;
        }
        Some(format!(
            "command: {command:?}\nenv: {env:?}\nroute: {route:?}\n  zsh:  {z:?}\n  rush: {r:?}\n"
        ))
    }

    fn check(&self, commands: &[&str], env: &[(&str, &str)], by_rush: bool) {
        let bad: Vec<String> = commands
            .iter()
            .filter_map(|c| self.differ(c, env, by_rush))
            .collect();
        assert!(
            bad.is_empty(),
            "{} of {} differ:\n{}",
            bad.len(),
            commands.len(),
            bad.join("\n")
        );
    }

    /// rush runs each command itself, with the result of zsh.
    pub fn rush_as_zsh(&self, commands: &[&str], env: &[(&str, &str)]) {
        self.check(commands, env, true);
    }

    /// The result is the result of zsh; rush may give the call to zsh.
    pub fn as_zsh(&self, commands: &[&str], env: &[(&str, &str)]) {
        self.check(commands, env, false);
    }
}
