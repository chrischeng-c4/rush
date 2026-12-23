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

/// 測試自己設定的變數不收起：rush 必須看得到。
#[test]
fn only_variables_of_the_framework_are_hidden() {
    use runner::harness_variable as hidden;
    assert!(hidden("GIT_TEST_INSTALLED", "x", "/r"));
    assert!(hidden("GIT_CEILING_DIRECTORIES", "/r", "/r"));
    for name in [
        "GIT_CEILING_DIRECTORIES",
        "GIT_DIR",
        "GIT_INDEX_FILE",
        "GIT_AUTHOR_NAME",
    ] {
        assert!(!hidden(name, "/other", "/r"), "{name}");
    }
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

/// 包裝程式、rush、記錄程式與官方 git 整條鏈，用一個假的測試腳本代替官方套件。
#[test]
fn calls_are_logged_and_the_framework_variables_come_back() {
    let example = std::path::Path::new(common::RUSH).with_file_name("examples/git_suite");
    // `cargo test --test ...` 不會建置 example，舊的執行檔會讓結果不對。
    let built = common::command(env!("CARGO"))
        .args(["build", "-q", "--locked", "--example", "git_suite"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .status()
        .unwrap();
    assert!(built.success() && example.exists(), "{example:?}");
    let tmp = std::env::temp_dir().join(format!("rush-git-chain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (cache, bin) = (tmp.join("cache"), tmp.join("bin"));
    for d in ["cache/src/t", "cache/inst/bin", "cache/official", "bin"] {
        std::fs::create_dir_all(tmp.join(d)).unwrap();
    }
    std::fs::copy(&example, bin.join("git")).unwrap();
    // 代替官方 git：印出它看到的變數。
    let official = cache.join("inst/bin/git");
    std::fs::write(
        &official,
        "#!/bin/sh\necho \"official $1 $GIT_TEST_FSYNC $GIT_CEILING_DIRECTORIES\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&official, PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(cache.join("official/t0.tap"), "ok 1 - a\nok 2 - b\n1..2\n").unwrap();
    std::fs::write(
        cache.join("src/t/t0.sh"),
        r#"root=${1#--root=}; d="$root/trash directory.t0"; mkdir -p "$d"
/usr/bin/git init -q "$d"; cd "$d" || exit 1
export GIT_CEILING_DIRECTORIES="$d/.." GIT_TEST_FSYNC=0 GIT_CONFIG_NOSYSTEM=1
PATH=$GIT_TEST_INSTALLED:$PATH
[ "$(git ls-files)" = "" ] && echo ok 1 - native
[ "$(git update-index)" = "official update-index 0 $d/.." ] && echo ok 2 - handed
echo 1..2
"#,
    )
    .unwrap();
    let paths = runner::Paths {
        cache,
        bin,
        rush: common::RUSH.into(),
        work: tmp.join("work"),
    };
    let r = runner::run(&paths, &[("t0".into(), s(&["ls-files"]))], 1).remove(0);
    let tap = std::fs::read_to_string(tmp.join("work/rush/t0/tap")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!((r.passed, r.note.as_str()), (2, ""), "{tap}");
    assert_eq!(
        (r.calls, r.handed, r.other_calls, r.other_handed),
        (1, 0, 1, 1)
    );
    assert!(r.by_rush());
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
            .env("HOME", &tmp)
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
