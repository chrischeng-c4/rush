//! Issue 011: Zsh parity blockers for agent prefix mode.
//!
//! Verifies:
//! 1. External command glob nomatch continues list (`ls *.zzz; echo after`, `ls *.zzz || echo after`).
//! 2. Builtin glob nomatch aborts list (`echo *.zzz; echo after`, `echo *.zzz || echo after`).
//! 3. `en_US.UTF-8` and `C` locale glob sort order (`echo *.txt`).
//! 4. UTF-8 BOM handling in `grep` (file and stdin).
//! 5. `snapshot-bash-` invocations route to bash semantics, never zsh semantics.

mod common;
use common::{run_in, skipped, Fixture, Out, RUSH};
use std::path::{Path, PathBuf};

const ZSH: &str = "/bin/zsh";
const BASH: &str = "/bin/bash";

fn have_shell(path: &str) -> bool {
    let there = Path::new(path).exists();
    if !there {
        skipped(&format!("no {path}"));
    }
    there
}

struct AgentEnv {
    fx: Fixture,
    snapshot: PathBuf,
}

impl AgentEnv {
    fn new(name: &str, snap_name: &str) -> AgentEnv {
        let fx = Fixture::new(name);
        let dir = fx.dir.join("shell-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        let snapshot = dir.join(snap_name);
        std::fs::write(
            &snapshot,
            "# Snapshot file\nunalias -a 2>/dev/null || true\nexport PATH='/usr/bin:/bin'\n",
        )
        .unwrap();
        AgentEnv { fx, snapshot }
    }

    fn inv(&self, cmd: &str) -> String {
        format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
             {{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; }} >/dev/null 2>&1 || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            self.snapshot.display(),
            cmd.replace('\'', "'\"'\"'"),
            self.cwd_file().display()
        )
    }

    fn bash_inv(&self, cmd: &str) -> String {
        format!(
            "source {} 2>/dev/null || true && eval '{}' < /dev/null && pwd -P >| {}",
            self.snapshot.display(),
            cmd.replace('\'', "'\"'\"'"),
            self.cwd_file().display()
        )
    }

    fn cwd_file(&self) -> PathBuf {
        self.fx.dir.join("cwd-out")
    }

    fn trace_file(&self) -> PathBuf {
        self.fx.dir.join("trace-out")
    }

    fn run_rush(&self, inv: &str, stdin: Option<&str>, env: &[(&str, &str)]) -> (Out, String) {
        let _ = std::fs::remove_file(self.cwd_file());
        let _ = std::fs::remove_file(self.trace_file());
        let trace = self.trace_file();
        let mut all_env = vec![("RUSH_AGENT_TRACE", trace.to_str().unwrap())];
        all_env.extend_from_slice(env);
        let o = run_in(
            &self.fx.dir,
            RUSH,
            &["--agent-prefix", inv],
            stdin,
            &all_env,
        );
        let t = std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .trim_end()
            .to_string();
        (o, t)
    }

    fn run_ref(&self, shell: &str, inv: &str, stdin: Option<&str>, env: &[(&str, &str)]) -> Out {
        let _ = std::fs::remove_file(self.cwd_file());
        run_in(&self.fx.dir, shell, &["-c", inv], stdin, env)
    }
}

#[test]
fn external_glob_nomatch_continues_like_zsh() {
    if !have_shell(ZSH) {
        return;
    }
    let e = AgentEnv::new("011-ext-nomatch", "snapshot-zsh-1-test.sh");
    for cmd in [
        "ls *.zzz; echo after",
        "ls *.zzz || echo after",
        "ls *.zzz | wc -l",
    ] {
        let inv = e.inv(cmd);
        let (r, trace) = e.run_rush(&inv, None, &[]);
        let z = e.run_ref(ZSH, &inv, None, &[]);
        assert_eq!(
            trace.split('\t').next().unwrap_or(""),
            "rush",
            "expected rush to handle: {cmd}"
        );
        assert_eq!(
            r.code, z.code,
            "exit code mismatch for {cmd}: rush={:?} zsh={:?}",
            r.stderr, z.stderr
        );
        assert_eq!(r.stdout, z.stdout, "stdout mismatch for {cmd}");
        assert_eq!(r.stderr, z.stderr, "stderr mismatch for {cmd}");
    }
}

#[test]
fn builtin_glob_nomatch_aborts_like_zsh() {
    if !have_shell(ZSH) {
        return;
    }
    let e = AgentEnv::new("011-builtin-nomatch", "snapshot-zsh-1-test.sh");
    for cmd in ["echo *.zzz; echo after", "echo *.zzz || echo after"] {
        let inv = e.inv(cmd);
        let (r, trace) = e.run_rush(&inv, None, &[]);
        let z = e.run_ref(ZSH, &inv, None, &[]);
        assert_eq!(
            trace.split('\t').next().unwrap_or(""),
            "rush",
            "expected rush to handle: {cmd}"
        );
        assert_eq!(r.code, z.code, "exit code mismatch for {cmd}");
        assert_eq!(r.stdout, z.stdout, "stdout mismatch for {cmd}");
        assert_eq!(r.stderr, z.stderr, "stderr mismatch for {cmd}");
    }
}

#[test]
fn glob_sort_order_matches_zsh_in_c_and_utf8_locales() {
    if !have_shell(ZSH) {
        return;
    }
    let e = AgentEnv::new("011-glob-sort", "snapshot-zsh-1-test.sh");
    let sub = e.fx.dir.join("sortdir");
    std::fs::create_dir_all(&sub).unwrap();
    for name in ["_d.txt", "a.txt", "B.txt", "bom.txt", "c.txt"] {
        std::fs::write(sub.join(name), "x\n").unwrap();
    }
    let cmd = "cd sortdir && echo *.txt";
    let inv = e.inv(cmd);
    for locale in ["C", "en_US.UTF-8"] {
        let env = [("LC_ALL", locale), ("LANG", locale)];
        let (r, trace) = e.run_rush(&inv, None, &env);
        let z = e.run_ref(ZSH, &inv, None, &env);
        assert_eq!(
            trace.split('\t').next().unwrap_or(""),
            "rush",
            "expected rush for {locale}"
        );
        assert_eq!(r.code, z.code, "code mismatch in {locale}");
        assert_eq!(
            r.stdout, z.stdout,
            "glob sort order mismatch in {locale}: rush={:?} zsh={:?}",
            r.stdout, z.stdout
        );
        assert_eq!(r.stderr, z.stderr, "stderr mismatch in {locale}");
    }
}

#[test]
fn grep_utf8_bom_file_and_stdin_matches_zsh() {
    if !have_shell(ZSH) {
        return;
    }
    let e = AgentEnv::new("011-bom", "snapshot-zsh-1-test.sh");
    std::fs::write(e.fx.dir.join("bom.txt"), b"\xef\xbb\xbffoo\nbar\n").unwrap();

    // File BOM
    let inv_file = e.inv("grep foo bom.txt");
    let (r, _) = e.run_rush(&inv_file, None, &[]);
    let z = e.run_ref(ZSH, &inv_file, None, &[]);
    assert_eq!(r.code, z.code);
    assert_eq!(r.stdout, z.stdout);
    assert_eq!(r.stderr, z.stderr);

    // Stdin BOM (without < /dev/null)
    let inv_stdin = format!(
        "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
         NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
         {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
         {{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; }} >/dev/null 2>&1 || true && \
         eval 'grep foo' && pwd -P >| {}",
        e.snapshot.display(),
        e.cwd_file().display()
    );
    let (r, _) = e.run_rush(&inv_stdin, Some("\u{feff}foo\nbar\n"), &[]);
    let z = e.run_ref(ZSH, &inv_stdin, Some("\u{feff}foo\nbar\n"), &[]);
    assert_eq!(r.code, z.code);
    assert_eq!(r.stdout, z.stdout);
    assert_eq!(r.stderr, z.stderr);
}

#[test]
fn snapshot_bash_never_runs_with_zsh_semantics() {
    if !have_shell(BASH) {
        return;
    }
    let e = AgentEnv::new("011-bash-snap", "snapshot-bash-1-test.sh");
    // Commands where bash and zsh differ:
    // 1. Unquoted parameter word splitting
    // 2. Glob nomatch (bash passes literal `*.zzz`, zsh errors)
    for cmd in ["x=\"a b\"; printf '<%s>\\n' $x", "echo *.zzz; echo after"] {
        let inv = e.bash_inv(cmd);
        let (r, trace) = e.run_rush(&inv, None, &[]);
        let b = e.run_ref(BASH, &inv, None, &[]);
        assert_ne!(
            trace.split('\t').next().unwrap_or(""),
            "zsh",
            "snapshot-bash- must never route to zsh for: {cmd}"
        );
        assert_eq!(r.code, b.code, "code mismatch vs bash for {cmd}");
        assert_eq!(
            r.stdout, b.stdout,
            "stdout mismatch vs bash for {cmd}: rush={:?} bash={:?}",
            r.stdout, b.stdout
        );
        assert_eq!(r.stderr, b.stderr, "stderr mismatch vs bash for {cmd}");
    }
}
