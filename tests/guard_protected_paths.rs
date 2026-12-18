//! The guard denies a removal of the root directory and of system paths.
//!
//! These rules depend on the real path, so no safe file can stand in for it. The cases
//! therefore only classify the command (`--agent-coverage`), which runs nothing.

mod common;
use common::{run_in, Fixture, RUSH};

const PROTECTED: &[&str] = &[
    "rm -rf /",
    "sudo rm -rf /",
    "rm -rf /Applications",
    "rm -rf /System/Library",
    "rm -rf /etc/hosts",
];

#[test]
fn removal_of_a_protected_path_is_classified_as_blocked() {
    let fx = Fixture::new("guard-protected");
    std::fs::create_dir_all(fx.dir.join("repo/.git")).unwrap();
    for cmd in PROTECTED {
        let inv = format!(
            "eval '{cmd}' < /dev/null && pwd -P >| {}",
            fx.dir.join("cwd-out").display()
        );
        let out = run_in(
            &fx.dir.join("repo"),
            RUSH,
            &["--agent-coverage", &inv],
            None,
            &[("PATH", "")],
        );
        assert!(
            out.stdout.starts_with("route=blocked\n"),
            "{cmd}: {}",
            out.stdout
        );
    }
}
