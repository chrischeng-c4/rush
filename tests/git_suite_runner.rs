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
    // 官方 git 內部執行受測命令，或交出去的是不認得的名稱（alias），也不算。
    assert!(!run("call\tstatus\ninner\tstatus\n").by_rush());
    assert!(run("call\tstatus\ninner\tmaintenance\n").by_rush());
    assert!(!run("call\tst\nofficial\tst\ncall\tstatus\n").by_rush());
    assert!(!run("inner\tst\ncall\tstatus\n").by_rush());
    assert!(!run("inner\t\ncall\tstatus\n").by_rush());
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
    // 只有 rush 那次才有的項目，不能忽略。
    let one = parse_tap("ok 1 - a\n1..1\n");
    let two = parse_tap("ok 1 - a\nnot ok 2 - b\n1..2\n");
    let r = judge("t0", &s(&["log"]), &one, &two, "call\tlog\n");
    assert_eq!(r.failed, vec![2]);
    assert!(!r.by_rush());
    // 全部跳過不算通過。
    let skip = parse_tap("ok 1 # skip\n1..1\n");
    assert!(!judge("t0", &s(&["log"]), &skip, &skip, "call\tlog\n").by_rush());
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
    assert_eq!(subcommand(&s(&["--shallow-file", "", "log"])), "log");
}

/// 測試自己設定的變數不收起：rush 必須看得到。
#[test]
fn only_variables_of_the_framework_are_hidden() {
    use runner::harness_variable as hidden;
    assert!(hidden("GIT_TEST_INSTALLED", "x", "/r"));
    assert!(hidden("GIT_CEILING_DIRECTORIES", "/r", "/r"));
    for name in [
        "GIT_TEST_ASSUME_DIFFERENT_OWNER",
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

/// 一個假的官方套件：假的官方 git，以及一個測試腳本。
struct Chain {
    tmp: std::path::PathBuf,
}

impl Drop for Chain {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp);
    }
}

impl Chain {
    fn new(name: &str) -> Self {
        // `cargo test --test ...` 不會建置 example，舊的執行檔會讓結果不對。
        static BUILT: std::sync::Once = std::sync::Once::new();
        BUILT.call_once(|| {
            let built = common::command(env!("CARGO"))
                .args(["build", "-q", "--locked", "--example", "git_suite"])
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .status()
                .unwrap();
            assert!(built.success());
        });
        let tmp = std::env::temp_dir().join(format!("rush-chain-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        for d in [
            "cache/src/t",
            "cache/inst/bin",
            "cache/inst/libexec/git-core",
        ] {
            std::fs::create_dir_all(tmp.join(d)).unwrap();
        }
        let c = Chain { tmp };
        // `hook` 像官方的 commit：以執行目錄優先的 PATH 啟動 hook，hook 再呼叫 git。
        c.program(
            "cache/inst/bin/git",
            // 沒有 `GIT_EXEC_PATH` 時，官方 git 用編譯時決定的目錄。
            r#"core="${GIT_EXEC_PATH:-${0%/bin/git}/libexec/git-core}"
[ "$1" = version ] && echo "git version 2.54.0"
[ "$1" = hook ] && PATH="$core:$PATH" sh -c 'git ls-files'
[ "$1" = update-index ] && echo "official update-index $GIT_TEST_FSYNC $GIT_CEILING_DIRECTORIES"
exit 0"#,
        );
        for name in ["git", "git-ls-files"] {
            // `make install` 做的是 hard link，不是符號連結。
            std::fs::hard_link(
                c.tmp.join("cache/inst/bin/git"),
                c.tmp.join("cache/inst/libexec/git-core").join(name),
            )
            .unwrap();
        }
        c.program(
            "cache/inst/libexec/git-core/git-submodule",
            "echo helper $1",
        );
        // 給 script 讀入的檔案不能執行，也不能換成包裝程式。
        std::fs::write(
            c.tmp.join("cache/inst/libexec/git-core/git-sh-setup"),
            "setup=read\n",
        )
        .unwrap();
        c
    }

    fn program(&self, path: &str, body: &str) {
        let path = self.tmp.join(path);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    }

    /// 官方與 rush 各跑一次；`$RUSH_RUN` 只在 rush 那次有值。
    fn run(&self, body: &str) -> (runner::Report, String) {
        std::fs::write(
            self.tmp.join("cache/src/t/t0.sh"),
            format!(
                r#"root=${{1#--root=}}; d="$root/trash directory.t0"; mkdir -p "$d"
/usr/bin/git init -q "$d"; cd "$d" || exit 1
export GIT_CEILING_DIRECTORIES="$d/.." GIT_TEST_FSYNC=0 GIT_CONFIG_NOSYSTEM=1
export GIT_EXEC_PATH="$GIT_TEST_EXEC_PATH" PATH="$GIT_TEST_INSTALLED:$PATH"
RUSH_RUN=$RUSHSUITE_LOG
{body}
"#
            ),
        )
        .unwrap();
        let example = std::path::Path::new(common::RUSH).with_file_name("examples/git_suite");
        let work = self.tmp.join("work");
        let paths = runner::Paths::new(self.tmp.join("cache"), common::RUSH.into(), work, &example)
            .unwrap();
        let r = runner::run(&paths, &[("t0".into(), s(&["ls-files"]))], 1).remove(0);
        let tap = std::fs::read_to_string(self.tmp.join("work/rush/t0/tap")).unwrap_or_default();
        (r, tap)
    }
}

const NATIVE: &str = r#"[ "$(git ls-files)" = "" ] && echo ok 1 - native; echo 1..1"#;

/// 包裝程式、rush、記錄程式與官方 git 整條鏈。
#[test]
fn calls_are_logged_and_the_framework_variables_come_back() {
    let c = Chain::new("log");
    let (r, tap) = c.run(
        r#"[ "$(git ls-files)" = "" ] && echo ok 1 - native
[ "$(git update-index)" = "official update-index 0 $d/.." ] && echo ok 2 - handed
[ "$("$GIT_EXEC_PATH/git-submodule" x)" = "helper x" ] && echo ok 3 - helper
. "$GIT_EXEC_PATH/git-sh-setup"; [ "$setup" = read ] && echo ok 4 - library
echo 1..4"#,
    );
    assert_eq!((r.passed, r.note.as_str()), (4, ""), "{tap}");
    assert_eq!(
        (r.calls, r.handed, r.other_calls, r.other_handed),
        (1, 0, 1, 1)
    );
    assert!(r.by_rush(), "{r:?}");
}

/// 官方 git 不經過包裝程式也能執行受測命令：hook、alias、執行目錄。
#[test]
fn official_git_behind_another_command_is_not_a_pass_of_rush() {
    let c = Chain::new("inner");
    for (what, line) in [
        ("hook", "git hook >/dev/null"),
        ("exec path", "\"$GIT_EXEC_PATH/git-ls-files\""),
        (
            "git in the exec path",
            "\"$GIT_EXEC_PATH/git\" -C . ls-files",
        ),
        ("alias", "git my-alias"),
        (
            "hook without GIT_EXEC_PATH",
            "(unset GIT_EXEC_PATH; git hook >/dev/null)",
        ),
        (
            "hook with an empty GIT_EXEC_PATH",
            "(GIT_EXEC_PATH=; git hook >/dev/null)",
        ),
        (
            "another exec path",
            "git --exec-path=/elsewhere update-index >/dev/null",
        ),
        (
            "hidden global option",
            "\"$GIT_EXEC_PATH/git\" --shallow-file '' ls-files",
        ),
        (
            "unknown name in the exec path",
            "\"$GIT_EXEC_PATH/git\" my-alias",
        ),
    ] {
        let (r, tap) = c.run(&format!("{line}\n{NATIVE}"));
        assert_eq!((r.passed, r.calls), (1, 1), "{what}: {tap}");
        assert!(!r.by_rush(), "{what}: {r:?}");
    }
    // 對照：同一個腳本沒有那一行時算通過。
    assert!(c.run(NATIVE).0.by_rush());
}

#[test]
fn a_call_that_cannot_be_logged_fails() {
    let c = Chain::new("nolog");
    let (r, tap) = c.run(
        r#"[ -n "$RUSH_RUN" ] && rm -f "$RUSH_RUN" && mkdir "$RUSH_RUN"
if git ls-files; then echo ok 1 - a; else echo not ok 1 - a; fi; echo 1..1"#,
    );
    assert_eq!((r.passed, r.failed.len()), (0, 1), "{tap}");
}

/// 測試用的網頁伺服器只留下少數環境變數，再從執行目錄啟動 git。
#[test]
fn a_call_with_a_clean_environment_still_works_and_is_logged() {
    let c = Chain::new("clean");
    let (r, tap) = c.run(
        r#"out=$(env -i PATH=/usr/bin:/bin "$GIT_EXEC_PATH/git" update-index)
[ "$out" = "official update-index  " ] && echo ok 1 - other
env -i PATH=/usr/bin:/bin "$GIT_EXEC_PATH/git-ls-files" && echo ok 2 - tested
[ "$(git ls-files)" = "" ] && echo ok 3 - native
echo 1..3"#,
    );
    assert_eq!((r.passed, r.calls), (3, 1), "{tap}");
    assert_eq!(r.inner, 1, "{r:?}");
}

/// 結束後不留下行程，也不把官方的失敗或舊腳本的結果存下來。
#[test]
fn nothing_is_left_running_and_saved_results_are_not_stale() {
    let c = Chain::new("left");
    let (r, _) = c.run(&format!("sleep 300 & echo $! > \"$root/../pid\"\n{NATIVE}"));
    assert!(r.by_rush(), "{r:?}");
    for kind in ["official", "rush"] {
        let pid = std::fs::read_to_string(c.tmp.join("work").join(kind).join("t0/pid")).unwrap();
        let alive = common::command("/bin/kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "{kind}: {pid}");
    }
    // 腳本改了就重跑官方的部分。
    let (r, _) = c.run("git ls-files; echo ok 1 - a; echo ok 2 - b; echo 1..2");
    assert_eq!((r.total, r.passed), (2, 2), "{r:?}");
    // 官方偶爾失敗：不存，下次重新判斷。
    let flaky = "if [ -e \"$root/../../../../pass\" ]; then echo ok 1 - a; else echo not ok 1 - a; fi; git ls-files; echo 1..1";
    assert_eq!(c.run(flaky).0.official_failed, 1);
    std::fs::write(c.tmp.join("pass"), "").unwrap();
    assert_eq!(c.run(flaky).0.passed, 1);
}

/// 快取目錄在別的 repo 裡面時，測試可能寫到那個 repo。
#[test]
fn a_work_directory_inside_a_repo_is_refused() {
    let c = Chain::new("outer");
    std::fs::create_dir(c.tmp.join(".git")).unwrap();
    let e = runner::Paths::new(
        c.tmp.join("cache"),
        common::RUSH.into(),
        c.tmp.join("work"),
        std::path::Path::new(common::RUSH),
    );
    assert!(e.is_err_and(|e| e.contains(".git")));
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
    let run = |dir: Option<&std::path::Path>, no_system: bool| {
        let mut c = common::command(common::RUSH);
        c.args(["-c", "git rev-parse --show-toplevel"])
            .current_dir(&repo)
            .env("HOME", &tmp)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
        if no_system {
            c.env("GIT_CONFIG_NOSYSTEM", "1");
        } else {
            c.env_remove("GIT_CONFIG_NOSYSTEM");
        }
        if let Some(d) = dir {
            c.env("RUSH_TEST_STANDARD_DIR", d);
        }
        String::from_utf8(c.output().unwrap().stdout).unwrap()
    };
    let (without, with, other, with_system) = (
        run(None, true),
        run(Some(&bin), true),
        run(Some(&repo), true),
        run(Some(&bin), false),
    );
    let _ = std::fs::remove_dir_all(&tmp);
    assert_eq!(without, "stand-in\n");
    assert_eq!(other, "stand-in\n");
    assert!(with.ends_with("/repo\n"), "{with}");
    // With system config enabled, an unrecognized stand-in executable must be rejected.
    assert_eq!(with_system, "stand-in\n");
}
