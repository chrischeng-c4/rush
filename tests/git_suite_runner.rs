//! 官方測試套件的執行工具（028 第 7.2 節）：判斷是否真的由 rush 通過。
mod common;
#[allow(dead_code)]
#[path = "git_suite/runner.rs"]
mod runner;

use runner::{complete, judge, parse_tap, subcommand, Outcome};
use std::os::unix::fs::PermissionsExt;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

const OFFICIAL: &str = "ok 1 - a\nok 2 - b\nnot ok 3 - c # TODO known breakage\nok 4 # skip no gpg\nnot ok 5 - e\n1..5\n";

#[test]
fn tap_results_are_read() {
    let r = parse_tap(OFFICIAL);
    assert_eq!(r[&1], Outcome::Pass);
    assert_eq!(r[&3], Outcome::Known);
    assert_eq!(r[&4], Outcome::Skip);
    assert_eq!(r[&5], Outcome::Fail);
    assert!(complete(OFFICIAL, &r));
    // 中途停下的腳本沒有最後一行。
    let cut = "ok 1 - a\n";
    assert!(!complete(cut, &parse_tap(cut)));
}

#[test]
fn a_test_that_official_git_ran_is_not_a_pass_of_rush() {
    let official = parse_tap("ok 1 - a\n1..1\n");
    let tested = s(&["status"]);
    let run = |log: &str| judge("t0", &tested, &official, &official, log);
    assert!(run("call\tinit\nofficial\tinit\ncall\tstatus\n").by_rush());
    // 受測命令交出去一次就不算。
    let r = run("call\tstatus\ncall\tstatus\nofficial\tstatus\n");
    assert_eq!((r.calls, r.handed), (2, 1));
    assert!(!r.by_rush());
    // 沒有呼叫受測命令也不算。
    assert!(!run("call\tinit\n").by_rush());
}

#[test]
fn only_what_official_git_passes_counts_against_rush() {
    let official = parse_tap(OFFICIAL);
    let rush = parse_tap("ok 1 - a\nnot ok 2 - b\nnot ok 3 - c\nok 4 # skip\nnot ok 5 - e\n1..5\n");
    let r = judge("t0", &s(&["log"]), &official, &rush, "call\tlog\n");
    assert_eq!(
        (r.passed, r.failed.clone(), r.skipped, r.official_failed),
        (1, vec![2], 1, 2)
    );
    // rush 沒有跑到的項目算失敗。
    let r = judge("t0", &s(&["log"]), &official, &parse_tap("ok 1 - a\n"), "");
    assert_eq!(r.failed, vec![2]);
}

#[test]
fn the_subcommand_is_found_after_global_options() {
    assert_eq!(
        subcommand(&s(&["-C", "x", "-c", "a=b", "status", "-s"])),
        "status"
    );
    assert_eq!(subcommand(&s(&["--no-pager", "log"])), "log");
    assert_eq!(subcommand(&s(&["--version"])), "--version");
}

#[test]
fn every_script_is_listed_for_a_native_command() {
    let mut commands: Vec<String> = runner::suite().into_iter().map(|(c, _)| c).collect();
    commands.dedup();
    assert_eq!(
        commands,
        s(&[
            "rev-parse",
            "ls-files",
            "ls-tree",
            "branch",
            "status",
            "show",
            "diff",
            "log",
            "grep",
            "add",
            "commit",
            "switch",
            "checkout",
            "worktree",
            "fetch",
            "push"
        ])
    );
}

/// 測試目錄中的 `git` 只有在指定時才當成固定位置的 git。
#[test]
fn a_test_directory_can_stand_in_for_the_standard_one() {
    let tmp = std::env::temp_dir().join(format!("rush-git-suite-{}", std::process::id()));
    let bin = tmp.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("git"), "#!/bin/sh\necho stand-in\n").unwrap();
    std::fs::set_permissions(bin.join("git"), PermissionsExt::from_mode(0o755)).unwrap();
    let repo = tmp.join("repo");
    assert!(common::command("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&repo)
        .status()
        .unwrap()
        .success());
    let run = |dir: Option<&std::path::Path>| {
        let mut c = common::command(common::RUSH);
        c.args(["-c", "git rev-parse --show-toplevel"])
            .current_dir(&repo)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
        if let Some(d) = dir {
            c.env("RUSH_TEST_STANDARD_DIR", d);
        }
        String::from_utf8(c.output().unwrap().stdout).unwrap()
    };
    let (without, with, other) = (run(None), run(Some(&bin)), run(Some(&repo)));
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(without, "stand-in\n");
    assert_eq!(other, "stand-in\n");
    assert!(with.ends_with("/repo\n"), "{with}");
}
