//! #124：同一案例的 rush 結果和原版的固定結果比對。
//! `FORGE_RECORD=1` 用原版重錄，`FORGE_LIVE=1` 同時確認原版仍和固定結果相同。

mod common;
mod forge;

use forge::cases;
use forge::table;

fn check(tool: &str) {
    let cases: Vec<_> = cases::all()
        .into_iter()
        .filter(|c| c.tool == tool)
        .collect();
    assert!(!cases.is_empty(), "{tool}: no case");
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|c| {
            forge::run::check(c)
                .err()
                .map(|e| format!("== {tool} {}\n{e}", c.name))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn gh_cases_match_the_recorded_results() {
    check("gh");
}

#[test]
fn glab_cases_match_the_recorded_results() {
    check("glab");
}

/// 覆蓋表不能少列：原生指令的其他參數，rush 都交給原版。
#[test]
fn no_native_flag_is_missing_from_the_table() {
    let all = cases::all();
    let mut omitted = Vec::new();
    for (tool, _) in table::TOOLS {
        let claims = table::claims(tool);
        assert!(!claims.is_empty(), "{tool}: no claim");
        for command in claims.iter().filter(|c| c.name == "-") {
            let case = all
                .iter()
                .find(|c| c.tool == tool && c.name == command.case)
                .expect("case");
            let extra = forge::run::unclaimed_native_flags(case, &command.command);
            if !extra.is_empty() {
                omitted.push(format!("{tool} {}: {extra:?}", command.command));
            }
        }
    }
    assert!(
        omitted.is_empty(),
        "rush runs these flags itself but the table omits them:\n{}",
        omitted.join("\n")
    );
}
