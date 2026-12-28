//! Zero-subprocess login and developer environment bootstrap.

use crate::parser;
use crate::raw;
use crate::shell::Shell;
use crate::sys;
use std::ffi::CStr;
use std::path::Path;

fn trim_trailing_slash(s: &str) -> &str {
    if s == "/" {
        "/"
    } else {
        s.trim_end_matches('/')
    }
}

fn contains_path(list: &[String], entry: &str) -> bool {
    let norm = trim_trailing_slash(entry);
    list.iter().any(|e| trim_trailing_slash(e) == norm)
}

fn push_unique(out: &mut Vec<String>, entry: String) {
    if entry.is_empty() || contains_path(out, &entry) {
        return;
    }
    out.push(entry);
}

fn passwd_home_and_user() -> (Option<String>, Option<String>) {
    unsafe {
        let pw = libc::getpwuid(libc::geteuid());
        if pw.is_null() {
            return (None, None);
        }
        let dir = if (*pw).pw_dir.is_null() {
            None
        } else {
            let s = CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        };
        let name = if (*pw).pw_name.is_null() {
            None
        } else {
            let s = CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        };
        (dir, name)
    }
}

fn populate_identity_and_locale(sh: &mut Shell) {
    let need_home = sh.var_str("HOME").is_empty();
    let need_user = sh.var_str("USER").is_empty();
    let need_logname = sh.var_str("LOGNAME").is_empty();
    if need_home || need_user || need_logname {
        let (pw_dir, pw_name) = passwd_home_and_user();
        if need_home {
            if let Some(dir) = pw_dir {
                let _ = sh.set_var("HOME", dir);
                sh.export_var("HOME");
            }
        }
        if let Some(name) = pw_name {
            if need_user {
                let _ = sh.set_var("USER", name.clone());
                sh.export_var("USER");
            }
            if need_logname {
                let _ = sh.set_var("LOGNAME", name);
                sh.export_var("LOGNAME");
            }
        }
    }
    let has_locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .any(|k| !sh.var_str(k).is_empty());
    if !has_locale {
        let _ = sh.set_var("LANG", "en_US.UTF-8".to_string());
        sh.export_var("LANG");
    }
}

fn path_lacks_dev_dirs(path: &str, home: Option<&str>) -> bool {
    let local_bin = home
        .filter(|h| !h.is_empty())
        .map(|h| format!("{h}/.local/bin"));
    let local_norm = local_bin.as_deref().map(trim_trailing_slash);
    let mut has_homebrew = false;
    let mut has_local = false;
    for entry in path.split(':').filter(|s| !s.is_empty()) {
        let norm = trim_trailing_slash(entry);
        if norm == "/opt/homebrew/bin" {
            has_homebrew = true;
        }
        if local_norm == Some(norm) {
            has_local = true;
        }
    }
    !has_homebrew && !has_local
}

fn read_paths_file(path: &Path, out: &mut Vec<String>) {
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let text = raw::string(bytes);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !contains_path(out, line) && Path::new(&*raw::os(line)).is_dir() {
            out.push(line.to_string());
        }
    }
}

fn append_etc_paths(out: &mut Vec<String>) {
    read_paths_file(Path::new("/etc/paths"), out);
    let Ok(rd) = std::fs::read_dir("/etc/paths.d") else {
        return;
    };
    let mut files: Vec<_> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name();
            !name.to_string_lossy().starts_with('.')
        })
        .collect();
    files.sort_by_key(|e| e.file_name());
    for entry in files {
        let p = entry.path();
        if p.is_file() {
            read_paths_file(&p, out);
        }
    }
}

fn build_path(sh: &mut Shell) {
    let incoming_raw = sh.var_str("PATH").to_string();
    let incoming: Vec<&str> = incoming_raw.split(':').filter(|s| !s.is_empty()).collect();
    let in_incoming = |p: &str| {
        let norm = trim_trailing_slash(p);
        incoming.iter().any(|e| trim_trailing_slash(e) == norm)
    };
    let home = sh.var_str("HOME").to_string();
    let mut out: Vec<String> = Vec::with_capacity(incoming.len() + 16);

    // (a) RUSH_SHIM_DIR always stays at index 0 if set
    if let Some(shim) = sh.get_var("RUSH_SHIM_DIR").filter(|s| !s.is_empty()) {
        push_unique(&mut out, shim);
    }

    let mut add_candidate = |p: String| {
        if !contains_path(&out, &p) && (in_incoming(&p) || Path::new(&*raw::os(&p)).is_dir()) {
            out.push(p);
        }
    };

    // (b) $HOME/.local/bin
    if !home.is_empty() {
        add_candidate(format!("{home}/.local/bin"));
    }
    // (c) $HOME/.cargo/bin (must precede /opt/homebrew/bin)
    if !home.is_empty() {
        add_candidate(format!("{home}/.cargo/bin"));
    }
    // (d) Developer toolchain shims and language bin directories
    if !home.is_empty() {
        add_candidate(format!("{home}/.local/share/mise/shims"));
        add_candidate(format!("{home}/.bun/bin"));
        add_candidate(format!("{home}/.deno/bin"));
        add_candidate(format!("{home}/go/bin"));
    }
    // (e) Homebrew
    add_candidate("/opt/homebrew/bin".to_string());
    add_candidate("/opt/homebrew/sbin".to_string());
    // (f) Google Cloud SDK
    add_candidate("/opt/homebrew/share/google-cloud-sdk/bin".to_string());
    if !home.is_empty() {
        add_candidate(format!("{home}/google-cloud-sdk/bin"));
    }
    // (g) Remaining existing entries from incoming PATH (preserved even if non-existent)
    for entry in &incoming {
        push_unique(&mut out, (*entry).to_string());
    }
    // (h) /etc/paths and lexicographically sorted /etc/paths.d/*
    append_etc_paths(&mut out);

    let new_path = out.join(":");
    if new_path != incoming_raw || sh.get_var("PATH").is_none() {
        let _ = sh.set_var("PATH", new_path);
    }
    sh.export_var("PATH");
}

/// Ensure `RUSH_SHIM_DIR` (if set and non-empty) is pinned at index 0 of `PATH` without duplicates.
pub fn pin_shim_dir(sh: &mut Shell) {
    let Some(shim) = sh.get_var("RUSH_SHIM_DIR").filter(|s| !s.is_empty()) else {
        return;
    };
    let cur = sh.var_str("PATH").to_string();
    let shim_norm = trim_trailing_slash(&shim);
    let mut entries: Vec<&str> = cur.split(':').filter(|s| !s.is_empty()).collect();
    if entries
        .first()
        .is_some_and(|first| trim_trailing_slash(first) == shim_norm)
        && !entries[1..]
            .iter()
            .any(|e| trim_trailing_slash(e) == shim_norm)
    {
        sh.export_var("PATH");
        return;
    }
    entries.retain(|e| trim_trailing_slash(e) != shim_norm);
    let mut new_path = String::with_capacity(shim.len() + 1 + cur.len());
    new_path.push_str(&shim);
    for e in entries {
        new_path.push(':');
        new_path.push_str(e);
    }
    let _ = sh.set_var("PATH", new_path);
    sh.export_var("PATH");
}

/// Zero-subprocess environment bootstrap for login shells and interactive shells
/// launched with a minimal GUI PATH.
pub fn bootstrap_env(sh: &mut Shell, is_login: bool, is_interactive: bool) {
    if !is_login && !is_interactive {
        return;
    }
    if !is_login {
        let home = sh
            .get_var("HOME")
            .filter(|h| !h.is_empty())
            .or_else(|| passwd_home_and_user().0);
        if !path_lacks_dev_dirs(sh.var_str("PATH"), home.as_deref()) {
            pin_shim_dir(sh);
            return;
        }
    }
    populate_identity_and_locale(sh);
    build_path(sh);
    if is_login && sh.get_var("RUSH_NO_RC").is_none() {
        if let Some(home) = sh.get_var("HOME").filter(|h| !h.is_empty()) {
            if let Ok(bytes) = std::fs::read(raw::os(&format!("{home}/.rush_profile"))) {
                let src = raw::string(bytes);
                match parser::parse(&src) {
                    Ok(prog) => {
                        // a `return` in it ends the file, as in a `source`
                        sh.sourcing += 1;
                        let _ = sh.run_program(&prog);
                        sh.sourcing -= 1;
                    }
                    Err(e) => {
                        sys::err(&e.msg);
                    }
                }
            }
        }
        pin_shim_dir(sh);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rush-unit-envboot-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn env_boot_helpers_and_bad_rc_handling() {
        assert_eq!(trim_trailing_slash("/"), "/");
        assert_eq!(trim_trailing_slash("/tmp/"), "/tmp");
        let _ = path_lacks_dev_dirs("/usr/local/bin:/opt/homebrew/bin:/bin", Some("/tmp"));
        let mut out = Vec::new();
        read_paths_file(Path::new("/no/such/paths_file"), &mut out);
        assert!(out.is_empty());

        let dir = temp_dir("rc");
        let pfile = dir.join("paths");
        std::fs::write(&pfile, "\n# comment\n/bin\n").unwrap();
        read_paths_file(&pfile, &mut out);
        assert_eq!(out, vec!["/bin"]);

        let mut sh = Shell::new();
        sh.unset_var("HOME");
        sh.unset_var("USER");
        populate_identity_and_locale(&mut sh);
        assert!(sh.get_var("HOME").is_some());

        // Login with bad syntax `.rush_profile` logs error and doesn't panic; non-login non-interactive returns early
        std::fs::write(dir.join(".rush_profile"), "if true; then\n").unwrap();
        let _ = sh.set_var("HOME", dir.to_string_lossy().into_owned());
        sh.unset_var("RUSH_NO_RC");
        bootstrap_env(&mut sh, false, false);
        bootstrap_env(&mut sh, true, false);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
