//! #124：覆蓋表涵蓋固定版本的全部指令與參數，宣稱由案例支持。

mod forge;

use forge::cases::{self, Rush};
use forge::table::{self, Item};
use std::collections::{BTreeMap, BTreeSet};

fn key(i: &Item) -> (String, String, String, String, String, String) {
    let i = i.clone();
    (i.kind, i.command, i.name, i.short, i.default, i.visibility)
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

fn uses_flag(args: &[&str], long: &str, short: &str) -> bool {
    args.iter().any(|a| {
        *a == long
            || a.starts_with(&format!("{long}="))
            || (!short.is_empty() && a.starts_with(short) && !a.starts_with("--"))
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
            let line = words(case.args);
            assert!(
                line == c.command || line.starts_with(&format!("{} ", c.command)),
                "{at}: case {} runs `{line}`",
                c.case
            );
            if c.name != "-" {
                assert!(
                    uses_flag(case.args, &item.name, &item.short),
                    "{at}: case {} does not pass the flag",
                    c.case
                );
            }
            match case.rush {
                Rush::Native(differs) => assert!(
                    c.status != "native" || differs.is_empty(),
                    "{at}: native, but case {} differs in {differs:?}",
                    c.case
                ),
                Rush::Delegated => panic!("{at}: case {} is delegated", c.case),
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
    assert!(!files.is_empty(), "no committed data");
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        for bad in [
            "/Users/",
            "/private/var/",
            "/tmp/rf-",
            "ghp_",
            "gho_",
            "glpat-",
        ] {
            assert!(!text.contains(bad), "{}: {bad}", f.display());
        }
    }
}
