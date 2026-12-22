//! #124：覆蓋表涵蓋固定版本的全部指令與參數，宣稱由案例支持。

mod common;
mod forge;

use forge::cases::{self, Rush};
use forge::table::{self, Item};
use std::collections::{BTreeMap, BTreeSet};

/// `value` 與 `bool` 由原版決定，說明文字只看得出 `optional`。
fn key(i: &Item) -> Item {
    let mut i = i.clone();
    if i.takes != "optional" {
        i.takes.clear();
    }
    i
}

/// 清單漏掉任何一項（或多出任何一項）時失敗。
#[test]
fn inventory_matches_the_committed_help() {
    for (tool, _) in table::TOOLS {
        let listed: BTreeSet<_> = table::inventory(tool).iter().map(key).collect();
        let derived: BTreeSet<_> = forge::help::rebuild(tool)
            .expect("rebuild")
            .iter()
            .map(key)
            .collect();
        assert!(!listed.is_empty(), "{tool}: the inventory is empty");
        let missing: Vec<_> = derived.difference(&listed).collect();
        let extra: Vec<_> = listed.difference(&derived).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "{tool}: missing {missing:?}\nextra {extra:?}"
        );
    }
}

/// 值的佔位字長得像參數時，仍取參數自己的名稱。
#[test]
fn a_placeholder_that_looks_like_a_flag_keeps_the_flag_name() {
    let flags: BTreeSet<(String, String)> = table::inventory("gh")
        .into_iter()
        .filter(|i| i.kind == "flag")
        .map(|i| (i.command, i.name))
        .collect();
    for (command, flag) in [
        ("pr checks", "--interval"),
        ("auth setup-git", "--force"),
        ("cache delete", "--succeed-on-no-caches"),
    ] {
        assert!(
            flags.contains(&(command.into(), flag.into())),
            "{command}: {flag} is missing"
        );
    }
}

#[test]
fn inventory_covers_the_pinned_command_trees() {
    for (tool, known) in [
        (
            "gh",
            ["pr create", "repo garden", "codespace ports forward"],
        ),
        ("glab", ["mr create", "ci ci trace", "stack sync"]),
    ] {
        let commands: BTreeSet<String> = table::inventory(tool)
            .into_iter()
            .filter(|i| i.kind == "command")
            .map(|i| i.command)
            .collect();
        for c in known {
            assert!(commands.contains(c), "{tool}: {c} is missing");
        }
    }
}

fn words(args: &[&str]) -> String {
    args.iter()
        .take_while(|a| !a.starts_with('-'))
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

fn uses_flag(args: &[&str], long: &str, short: &str, takes: &str) -> bool {
    args.iter().any(|a| {
        *a == long
            || a.starts_with(&format!("{long}="))
            || (!short.is_empty()
                // 只有取值的參數能把值接在短參數後面。
                && (*a == short || (takes != "bool" && a.starts_with(short))))
    })
}

/// 「原生」與「部分」的項目存在於清單，而且有用到它的案例。
#[test]
fn every_claim_has_a_case_that_uses_it() {
    let cases = cases::all();
    for (tool, _) in table::TOOLS {
        let inventory = table::inventory(tool);
        let claims = table::claims(tool);
        assert!(!claims.is_empty(), "{tool}: no claim");
        let mut seen = BTreeSet::new();
        for c in &claims {
            let at = format!("{tool} {} {}", c.command, c.name);
            assert!(
                matches!(c.status.as_str(), "native" | "partial"),
                "{at}: status {}",
                c.status
            );
            assert!(
                seen.insert((c.command.clone(), c.name.clone())),
                "{at}: twice"
            );
            let item = inventory.iter().find(|i| {
                i.command == c.command
                    && if c.name == "-" {
                        i.kind == "command"
                    } else {
                        i.kind == "flag" && i.name == c.name
                    }
            });
            let item = item.unwrap_or_else(|| panic!("{at}: not in the inventory"));
            let case = cases
                .iter()
                .find(|x| x.tool == tool && x.name == c.case)
                .unwrap_or_else(|| panic!("{at}: no case {}", c.case));
            assert!(
                runs(tool, case.args, &c.command),
                "{at}: case {} runs `{}`",
                c.case,
                words(case.args)
            );
            if c.name != "-" {
                assert!(
                    uses_flag(case.args, &item.name, &item.short, &item.takes),
                    "{at}: case {} does not pass the flag",
                    c.case
                );
            }
            assert!(
                matches!(case.rush, Rush::Native(_)),
                "{at}: case {} is delegated",
                c.case
            );
            if c.status == "native" {
                // 指令本身有終端機輸出，交給原版，所以只有參數可以是原生。
                assert_ne!(c.name, "-", "{at}: a command is at most partial");
                let of_tool: Vec<_> = cases.iter().filter(|x| x.tool == tool).copied().collect();
                assert!(
                    may_be_native(&of_tool, &c.command, item, &is_error_case),
                    "{at}: native without matching cases"
                );
            }
        }
    }
}

/// rush 自己執行的案例，傳的每個參數都在覆蓋表。
#[test]
fn every_flag_of_a_native_case_is_claimed() {
    for (tool, _) in table::TOOLS {
        let inventory = table::inventory(tool);
        let claims = table::claims(tool);
        let commands: Vec<&str> = claims
            .iter()
            .filter(|c| c.name == "-")
            .map(|c| c.command.as_str())
            .collect();
        for case in cases::all().into_iter().filter(|c| c.tool == tool) {
            if !matches!(case.rush, Rush::Native(_)) {
                continue;
            }
            let command = commands
                .iter()
                .find(|c| runs(tool, case.args, c))
                .unwrap_or_else(|| panic!("{tool} {}: no claimed command", case.name));
            for flag in inventory
                .iter()
                .filter(|i| i.kind == "flag" && i.command == *command)
                .filter(|i| uses_flag(case.args, &i.name, &i.short, &i.takes))
            {
                assert!(
                    claims
                        .iter()
                        .any(|c| c.command == *command && c.name == flag.name),
                    "{tool} {command} {}: used by case {} but not claimed",
                    flag.name,
                    case.name
                );
            }
        }
    }
}

/// 026 第 2.1 節的原生形式都在覆蓋表。
#[test]
fn the_native_commands_of_026_are_claimed() {
    let expected = BTreeMap::from([
        (
            "gh",
            "api|issue view|issue list|issue comment|issue create|issue edit|issue close|\
             pr view|pr list|pr checks|pr diff|pr create|pr merge",
        ),
        (
            "glab",
            "api|mr view|mr list|mr create|mr merge|issue view|issue list|issue create|\
             issue close|issue note",
        ),
    ]);
    for (tool, list) in expected {
        let claimed: BTreeSet<String> = table::claims(tool)
            .into_iter()
            .filter(|c| c.name == "-")
            .map(|c| c.command)
            .collect();
        let want: BTreeSet<String> = list.split('|').map(str::to_string).collect();
        assert_eq!(claimed, want, "{tool}");
    }
}

#[test]
fn one_call_prints_the_coverage() {
    let report = table::report();
    for line in ["gh 2.72.0", "glab 1.106.0", "commands", "flags"] {
        assert!(report.contains(line), "{line} is missing:\n{report}");
    }
}

/// 固定結果與說明文字不含本機路徑或真實 token。
#[test]
fn committed_data_is_free_of_local_values() {
    fn walk(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                walk(&e.path(), files);
            } else {
                files.push(e.path());
            }
        }
    }
    let mut files = Vec::new();
    walk(&table::root().join("expected"), &mut files);
    walk(&table::root().join("help"), &mut files);
    walk(&table::root().join("expected_rush"), &mut files);
    assert!(!files.is_empty(), "no committed data");
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        for bad in ["/Users/", "/private/var/", "/tmp/rf-"] {
            assert!(!text.contains(bad), "{}: {bad}", f.display());
        }
        // 官方說明裡的 `glpat-xxx` 是佔位字，不是 token。
        for prefix in ["ghp_", "gho_", "glpat-"] {
            for after in text.split(prefix).skip(1) {
                assert!(
                    after.starts_with("xxx"),
                    "{}: a token after {prefix}",
                    f.display()
                );
            }
        }
    }
}

#[test]
fn a_short_bool_flag_does_not_match_a_longer_word() {
    assert!(uses_flag(&["pr", "view", "-w"], "--web", "-w", "bool"));
    assert!(!uses_flag(&["pr", "view", "-wx"], "--web", "-w", "bool"));
    assert!(uses_flag(&["pr", "view", "-Ra/b"], "--repo", "-R", "value"));
}

/// `--version` 的檢查也不能帶著使用者的環境執行原版。
#[test]
fn the_version_check_runs_the_original_in_isolation() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("forge-version-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let real_home = std::env::var("HOME").unwrap_or_default();
    let fake = dir.join("gh");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nif [ \"$HOME\" != '{real_home}' ] && [ \"$HTTPS_PROXY\" = http://127.0.0.1:9 ] \\\n\
             && [ -z \"$CARGO_MANIFEST_DIR\" ]; then echo 'gh version 2.72.0'; else echo leaked 0.0; fi\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let found = forge::help::find_in("gh", dir.as_os_str(), |p| common::command(p));
    let _ = std::fs::remove_dir_all(&dir);
    found.unwrap();
}

/// 有差異的案例都提交了 rush 目前的結果。只差讀取請求的案例也可以有，
/// 由比對測試檢查；其他檔案是多餘的。
#[test]
fn every_declared_difference_has_a_rush_result() {
    let cases = cases::all();
    let path = |dir: &str, c: &cases::Case| {
        table::root()
            .join(dir)
            .join(c.tool)
            .join(c.args[0])
            .join(format!("{}.txt", c.name))
    };
    let missing: Vec<_> = cases
        .iter()
        .filter(|c| matches!(c.rush, Rush::Native(d) if !d.is_empty()))
        .map(|c| path("expected_rush", c))
        .filter(|p| !p.exists())
        .collect();
    let allowed: BTreeSet<_> = cases
        .iter()
        .filter(|c| matches!(c.rush, Rush::Native(_)))
        .map(|c| path("expected_rush", c))
        .collect();
    let mut found = BTreeSet::new();
    let mut pending = vec![table::root().join("expected_rush")];
    while let Some(dir) = pending.pop() {
        for p in table::files(&dir) {
            if p.is_dir() {
                pending.push(p);
            } else {
                found.insert(p);
            }
        }
    }
    let extra: Vec<_> = found.difference(&allowed).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:?}\nextra {extra:?}"
    );
}

#[test]
fn a_stale_help_file_is_reported() {
    let dir = std::env::temp_dir().join(format!("forge-stale-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("same.txt"), "a").unwrap();
    std::fs::write(dir.join("changed.txt"), "old").unwrap();
    std::fs::write(dir.join("extra.txt"), "x").unwrap();
    let fresh: BTreeMap<String, String> =
        [("same.txt", "a"), ("changed.txt", "new"), ("new.txt", "n")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
    let found = forge::help::differences(&dir, &fresh);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(found, ["changed.txt", "extra.txt", "new.txt"]);
}

/// `FORGE_LIVE=1`：已提交的 `help/`、`inventory/` 仍和原版相同，補充清單逐項通過原版。
#[test]
fn committed_help_matches_the_installed_original() {
    if std::env::var_os("FORGE_LIVE").is_none_or(|v| v != "1") {
        return;
    }
    for (tool, _) in table::TOOLS {
        let stale = forge::help::verify(tool, |p| common::command(p)).expect(tool);
        assert!(stale.is_empty(), "{tool}: stale {stale:?}");
    }
}

/// 原版的固定結果是失敗的案例。
fn is_error_case(c: &cases::Case) -> bool {
    let path = table::root()
        .join("expected")
        .join(c.tool)
        .join(c.args[0])
        .join(format!("{}.txt", c.name));
    !std::fs::read_to_string(path)
        .expect("fixture")
        .starts_with("--- status\n|0\n")
}

/// 「原生」要求錯誤也相同，所以每個讀取指令都要有錯誤案例。
#[test]
fn every_claimed_read_command_has_an_error_case() {
    let cases = cases::all();
    let missing: Vec<String> = [
        ("gh", "api"),
        ("gh", "issue view"),
        ("gh", "issue list"),
        ("gh", "pr view"),
        ("gh", "pr list"),
        ("gh", "pr checks"),
        ("gh", "pr diff"),
        ("glab", "api"),
        ("glab", "mr view"),
        ("glab", "mr list"),
        ("glab", "issue view"),
        ("glab", "issue list"),
    ]
    .into_iter()
    .filter(|(tool, command)| {
        !cases.iter().any(|c| {
            c.tool == *tool
                && matches!(c.rush, Rush::Native(_))
                && runs(tool, c.args, command)
                && (c.name.starts_with("api_") || c.name.ends_with("_missing"))
                && is_error_case(c)
        })
    })
    .map(|(t, c)| format!("{t} {c}"))
    .collect();
    assert!(missing.is_empty(), "{missing:?}");
}

/// 可以標「原生」的條件：用到它的案例都相同，而且指令有錯誤案例、也都相同。
fn may_be_native(
    cases: &[&cases::Case],
    command: &str,
    flag: &Item,
    is_error: &dyn Fn(&cases::Case) -> bool,
) -> bool {
    let of_command: Vec<_> = cases
        .iter()
        .filter(|c| runs(c.tool, c.args, command))
        .collect();
    let same = |c: &&&cases::Case| matches!(c.rush, Rush::Native(d) if d.is_empty());
    let passing: Vec<_> = of_command
        .iter()
        .filter(|c| uses_flag(c.args, &flag.name, &flag.short, &flag.takes))
        .collect();
    let errors: Vec<_> = of_command.iter().filter(|c| is_error(c)).collect();
    // 取值的參數另外要有給它錯誤值的案例。
    let bad_value = flag.takes == "bool" || errors.iter().any(|c| c.bad_value == flag.name);
    !passing.is_empty()
        && bad_value
        && errors.iter().any(|c| c.bad_value.is_empty())
        && passing.into_iter().all(same)
        && errors.into_iter().all(same)
}

#[test]
fn native_needs_a_matching_error_case() {
    const OK: cases::Case = cases::Case {
        name: "ok",
        args: &["pr", "view", "1", "--web"],
        ..cases::CASE
    };
    const SAME_ERROR: cases::Case = cases::Case {
        name: "same",
        args: &["pr", "view", "2"],
        ..cases::CASE
    };
    const OTHER_ERROR: cases::Case = cases::Case {
        name: "other",
        args: &["pr", "view", "3"],
        rush: Rush::Native(&["stderr"]),
        ..cases::CASE
    };
    let flag = Item {
        kind: "flag".into(),
        command: "pr view".into(),
        name: "--web".into(),
        short: "-w".into(),
        takes: "bool".into(),
        default: String::new(),
        visibility: "public".into(),
    };
    let is_error = |c: &cases::Case| c.name != "ok";
    let check = |cases: &[&cases::Case]| may_be_native(cases, "pr view", &flag, &is_error);
    assert!(check(&[&OK, &SAME_ERROR]));
    assert!(!check(&[&OK]), "no error case");
    assert!(!check(&[&OK, &SAME_ERROR, &OTHER_ERROR]));
    assert!(!check(&[&SAME_ERROR]), "no case passes the flag");
}

/// 取值的參數還要有「給了錯誤值」的案例。
#[test]
fn a_value_flag_needs_a_bad_value_case() {
    const OK: cases::Case = cases::Case {
        name: "ok",
        args: &["pr", "view", "1", "--json", "title"],
        ..cases::CASE
    };
    const MISSING: cases::Case = cases::Case {
        name: "missing",
        args: &["pr", "view", "2", "--json", "title"],
        ..cases::CASE
    };
    const BAD: cases::Case = cases::Case {
        name: "bad",
        args: &["pr", "view", "1", "--json", "nope"],
        bad_value: "--json",
        ..cases::CASE
    };
    const BAD_DIFFERS: cases::Case = cases::Case {
        rush: Rush::Native(&["stderr"]),
        ..BAD
    };
    let flag = Item {
        kind: "flag".into(),
        command: "pr view".into(),
        name: "--json".into(),
        short: String::new(),
        takes: "value".into(),
        default: String::new(),
        visibility: "public".into(),
    };
    let is_error = |c: &cases::Case| c.name != "ok";
    let check = |cases: &[&cases::Case]| may_be_native(cases, "pr view", &flag, &is_error);
    assert!(!check(&[&OK, &MISSING]), "no bad value case");
    assert!(check(&[&OK, &MISSING, &BAD]));
    assert!(!check(&[&OK, &MISSING, &BAD_DIFFERS]));
    assert!(!check(&[&OK, &BAD]), "no other error case");
}

/// 標成錯誤值的案例確實傳了那個參數，而且原版失敗。
#[test]
fn a_bad_value_case_passes_the_flag_and_fails() {
    for c in cases::all() {
        if !c.bad_value.is_empty() {
            assert!(bad_value_is_passed(c), "{} {}", c.tool, c.name);
            assert!(is_error_case(c), "{} {}", c.tool, c.name);
        }
    }
}

#[test]
fn a_command_is_matched_in_full() {
    assert!(runs("gh", &["pr", "view", "1"], "pr view"));
    assert!(!runs("gh", &["pr", "checkout", "1"], "pr check"));
    // `ci ci trace` 不是 `ci`，也不是 `ci ci`。
    assert!(runs("glab", &["ci", "ci", "trace"], "ci ci trace"));
    assert!(!runs("glab", &["ci", "ci", "trace"], "ci"));
}

/// 案例執行的是不是這個指令：取清單裡符合開頭最長的指令。
fn runs(tool: &str, args: &[&str], command: &str) -> bool {
    let line = words(args);
    table::inventory(tool)
        .into_iter()
        .filter(|i| i.kind == "command" && !i.command.is_empty())
        .map(|i| i.command)
        .filter(|c| line == *c || line.starts_with(&format!("{c} ")))
        .max_by_key(String::len)
        .is_some_and(|c| c == command)
}

/// 案例傳了 `bad_value` 的參數，`--flag value` 與 `--flag=value` 都算。
fn bad_value_is_passed(c: &cases::Case) -> bool {
    let with_value = format!("{}=", c.bad_value);
    c.args
        .iter()
        .any(|a| *a == c.bad_value || a.starts_with(&with_value))
}

#[test]
fn a_bad_value_may_be_written_with_an_equals_sign() {
    const SPACE: cases::Case = cases::Case {
        args: &["pr", "view", "1", "--json", "nope"],
        bad_value: "--json",
        ..cases::CASE
    };
    const EQUALS: cases::Case = cases::Case {
        args: &["pr", "view", "1", "--json=nope"],
        ..SPACE
    };
    const OTHER: cases::Case = cases::Case {
        args: &["pr", "view", "1", "--jsonx=nope"],
        ..SPACE
    };
    assert!(bad_value_is_passed(&SPACE));
    assert!(bad_value_is_passed(&EQUALS));
    assert!(!bad_value_is_passed(&OTHER));
}

/// 是否取值決定「原生」要不要錯誤值的案例；手改一項時數量會不同。
#[test]
fn the_kinds_of_flags_are_counted() {
    for (tool, value, optional, bool) in [("gh", 731, 1, 259), ("glab", 861, 0, 251)] {
        let flags: Vec<_> = table::inventory(tool)
            .into_iter()
            .filter(|i| i.kind == "flag")
            .collect();
        let count = |takes: &str| flags.iter().filter(|i| i.takes == takes).count();
        assert_eq!(
            (count("value"), count("optional"), count("bool")),
            (value, optional, bool),
            "{tool}: check the changed flags against the original"
        );
        assert_eq!(flags.len(), value + optional + bool, "{tool}");
    }
}

/// 值可以省略的參數（`string[="last"]`）不是 bool，仍要錯誤值的案例。
#[test]
fn an_optional_value_is_not_a_bool() {
    let flags = forge::help::rebuild("gh").unwrap();
    let commit = flags
        .iter()
        .find(|i| i.command == "browse" && i.name == "--commit")
        .unwrap();
    assert_eq!(commit.takes, "optional");
}
