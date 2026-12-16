//! A synthetic shell snapshot for invoking the same command through the
//! agent wrapper and through the zsh shim.
use std::{fs, path::Path};

pub(crate) fn invocation(dir: &Path, cmd: &str) -> String {
    let snap_dir = dir.join("shell-snapshots");
    fs::create_dir_all(&snap_dir).unwrap();
    let snapshot = snap_dir.join("snapshot-zsh-1-google.sh");
    fs::write(
        &snapshot,
        "# Snapshot file\nunalias -a 2>/dev/null || true\nexport PATH='/usr/bin:/bin'\n",
    )
    .unwrap();
    let cmd = cmd.replace('\'', "'\\''");
    format!("source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && {{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; }} >/dev/null 2>&1 || true && eval '{cmd}' < /dev/null && pwd -P >| {}",snapshot.display(),dir.join("cwd-out").display())
}
