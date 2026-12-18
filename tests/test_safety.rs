//! Issue #70: the tests themselves must be harmless.
//!
//! - No test may start a process that inherits `RUSH_*` variables: each launch goes
//!   through `common::command`.
//! - No test that executes a command may aim a destructive command at the root
//!   directory. Cases that need a real system path only classify (`--agent-coverage`).

mod common;
use std::path::{Path, PathBuf};

fn test_sources() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"),
        &mut out,
    );
    out.sort();
    out
}

fn offenders(skip: &[&str], bad: impl Fn(&str) -> bool) -> Vec<String> {
    let mut found = Vec::new();
    for path in test_sources() {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "test_safety.rs" || skip.contains(&name.as_str()) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for (n, line) in text.lines().enumerate() {
            if bad(line) {
                found.push(format!("{name}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    found
}

#[test]
fn processes_start_without_inherited_rush_variables() {
    let needle = concat!("Command::", "new(");
    // `common/mod.rs` holds the only direct call, inside `common::command`.
    let found = offenders(&["mod.rs"], |line| line.contains(needle));
    assert!(found.is_empty(), "{}:\n{}", found.len(), found.join("\n"));
}

#[test]
fn command_helper_removes_every_rush_variable() {
    let cmd = common::command("/usr/bin/true");
    let removed: Vec<_> = cmd
        .get_envs()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    let inherited = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .filter(|k| k.starts_with("RUSH_"));
    let known = [
        "RUSH_SHIM_BYPASS",
        "RUSH_SHIM_DIR",
        "RUSH_DAEMON_DIR",
        "RUSH_LOGIN_SHELL",
        "RUSH_GUARD_TRASH",
    ];
    for name in inherited.chain(known.iter().map(|s| s.to_string())) {
        assert!(removed.contains(&name), "{name} is inherited");
    }
}

/// `--agent-coverage` and the trace of a parser run nothing, so these files may name `/`.
const CLASSIFY_ONLY: &[&str] = &["form_coverage.rs", "guard_protected_paths.rs"];

#[test]
fn no_executed_test_command_targets_a_real_path() {
    // Spelled in two parts so that this file does not match itself.
    let needles = [
        concat!("rm -rf ", "/"),
        concat!("of=", "/dev/disk"),
        concat!("mkfs.ext4 ", "/dev/"),
        concat!("cd /tmp; ", "rm "),
    ];
    let found = offenders(CLASSIFY_ONLY, |line| {
        !line.trim_start().starts_with("//")
            && needles.iter().any(|needle| {
                line.match_indices(needle)
                    // `/outside...` does not exist
                    .any(|(i, _)| !line[i + needle.len()..].starts_with("outside"))
            })
    });
    assert!(found.is_empty(), "{}:\n{}", found.len(), found.join("\n"));
}

#[test]
fn shim_directories_are_taken_out_of_path_and_shell() {
    let fx = common::Fixture::new("safety-shims");
    let marked = fx.dir.join("marked");
    let named = fx.dir.join("named");
    std::fs::create_dir_all(&marked).unwrap();
    std::fs::create_dir_all(&named).unwrap();
    // A shim directory has `rush-agent` in it, or is the one of `RUSH_SHIM_DIR`.
    std::fs::write(marked.join("rush-agent"), "").unwrap();
    let path = format!("{}:/usr/bin:{}/:/bin", marked.display(), named.display());
    let shims = common::shim_dirs(&path, Some(named.to_str().unwrap()));
    assert_eq!(common::without(&path, &shims), "/usr/bin:/bin");
    let shell = marked.join("zsh").display().to_string();
    assert_eq!(common::real_shell(&shell, &shims), "/bin/zsh");
    assert_eq!(common::real_shell("/bin/bash", &shims), "/bin/bash");
}

#[test]
fn the_helper_module_starts_processes_only_in_the_helper() {
    let text = include_str!("common/mod.rs");
    assert_eq!(text.matches(concat!("Command::", "new(")).count(), 1);
}
