//! #124：同一案例的 rush 結果和原版的固定結果比對。
//! `FORGE_RECORD=1` 用原版重錄，`FORGE_LIVE=1` 同時確認原版仍和固定結果相同。

mod common;
mod forge;

use forge::cases::{self, Order};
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

/// 覆蓋表不能少列：原生指令的其他參數，rush 都交給原版，而且交出前沒有送出請求。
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

fn result(stdout: &str) -> String {
    format!("--- status\n|0\n--- stdout\n|{stdout}\n--- stderr\n|\n--- requests\n|\n--- files\n|\n")
}

/// 已宣告有差異的欄位，也要和 rush 的固定結果相同。
#[test]
fn a_declared_difference_is_still_compared() {
    let judge = |listed: &[&str], rush: Option<&str>, got: &str| {
        forge::run::judge(listed, &result("original"), rush, got, &[])
    };
    let before = result("rush");
    let listed: &[&str] = &["stdout"];
    judge(listed, Some(&before), &before).unwrap();
    judge(&[], None, &result("original")).unwrap();
    // 在同一個欄位裡變得更糟。
    assert!(judge(listed, Some(&before), &result("worse")).is_err());
    // 修到和原版相同：要求更新案例與固定結果。
    assert!(judge(listed, Some(&before), &result("original")).is_err());
    // 有差異卻沒有 rush 的固定結果，或沒有差異卻留著。
    assert!(judge(listed, None, &before).is_err());
    assert!(judge(&[], Some(&before), &result("original")).is_err());
}

/// 打到沒有設定的路徑不能算成已宣告的差異。
#[test]
fn a_request_without_a_route_is_an_error() {
    let rush = result("rush");
    let missed = ["GET /nowhere".to_string()];
    let err = forge::run::judge(
        &["stdout"],
        &result("original"),
        Some(&rush),
        &rush,
        &missed,
    )
    .unwrap_err();
    assert!(err.contains("GET /nowhere"), "{err}");
}

fn sent(request: &str, stdout: &str) -> String {
    format!("--- status\n|0\n--- stdout\n|{stdout}\n--- stderr\n|\n--- requests\n|{request}\n--- files\n|\n")
}

const GET: &str = "GET /repos/a/b";
const QUERY: &str = "POST /graphql\n|  body: {\"query\":\"query Q{viewer{login}}\"}";
const MUTATION: &str = "POST /graphql\n|  body: {\"query\":\"mutation M{x}\"}";

/// 讀取的請求可以不同；寫入的請求要相同。
#[test]
fn only_writes_compare_the_requests() {
    let judge = |original: &str, rush: &str, listed: &[&str]| {
        forge::run::judge(listed, original, Some(rush), rush, &[])
    };
    let graphql_read = sent(QUERY, "a");
    let rest_read = sent(GET, "a");
    judge(&graphql_read, &rest_read, &[]).unwrap();
    for (original, rush) in [
        (MUTATION, "PATCH /repos/a/b"),
        ("POST /repos/a/b", "PUT /repos/a/b"),
        // 原版只讀取，rush 卻寫入。
        (GET, "DELETE /repos/a/b"),
        (QUERY, MUTATION),
    ] {
        let (original, rush) = (sent(original, "a"), sent(rush, "a"));
        assert!(judge(&original, &rush, &[]).is_err(), "{original}{rush}");
        judge(&original, &rush, &["requests"]).unwrap();
    }
    // 只差讀取請求時，rush 的固定結果仍然要有。
    assert!(forge::run::judge(&[], &graphql_read, None, &rest_read, &[]).is_err());
}

fn requests(list: &[&str]) -> String {
    sent(&list.join("\n|"), "a")
}

/// 寫入案例只比對寫入請求和它們的順序；寫入前的讀取可以不同。
#[test]
fn a_write_case_compares_only_the_writes() {
    let judge = |original: &str, rush: &str, listed: &[&str]| {
        forge::run::judge(listed, original, Some(rush), rush, &[])
    };
    let original = requests(&[QUERY, "PUT /a", "DELETE /b"]);
    judge(
        &original,
        &requests(&[GET, GET, "PUT /a", "DELETE /b"]),
        &[],
    )
    .unwrap();
    for other in [
        requests(&[GET, "DELETE /b", "PUT /a"]),
        requests(&[GET, "PUT /a"]),
        requests(&[GET, "PUT /a", "PUT /a", "DELETE /b"]),
        requests(&[GET, "PUT /a\n|  body: {\"x\":1}", "DELETE /b"]),
    ] {
        assert!(judge(&original, &other, &[]).is_err(), "{other}");
        judge(&original, &other, &["requests"]).unwrap();
    }
}

/// GraphQL 都是 `POST`，依操作是 query 或 mutation 分讀寫。
#[test]
fn graphql_is_a_write_only_for_a_mutation() {
    let judge = |body: &str| {
        let original = sent(GET, "a");
        let rush = sent(&format!("POST /graphql\n|  body: {body}"), "a");
        forge::run::judge(&[], &original, Some(&rush), &rush, &[])
    };
    for read in [
        r#"{"query":"query Q{__schema{mutationType{name}}}"}"#,
        r#"{"query":"{viewer{login}}"}"#,
        r#"{"query":"query Q{a}\\n# mutation M{x}\\n{b}"}"#,
        r#"{"query":"query Q($query:String){a}","variables":{"query":"mutation"}}"#,
        r#"{"query":"query Q($t:String){a}","variables":{"t":"mutation M{x}"}}"#,
    ] {
        judge(read).unwrap_or_else(|e| panic!("{read}: {e}"));
    }
    for write in [
        r#"{"query":"mutation{x}"}"#,
        r#"{"query":"\\n\\tmutation M($i:I!){x(input:$i){id}}"}"#,
        r#"{"query":"fragment f on R{id} mutation M{x{...f}}"}"#,
        // 查詢文字裡的跳脫引號（固定結果裡寫成 `\\"`）。
        r#"{"query":"mutation M{x(a:\\"b\\"){id}}"}"#,
        r#"{"query":"mutation M{x(a:\\"q\\\\\\"){id}}"}"#,
        r#"{"query":"mutation M{x(a:\\"query\\"){id}}","variables":{}}"#,
        r#"{"query":"query Q{a(b:\\"c\\")} mutation M{x}"}"#,
        // 無法確定是 query 的都當作寫入。
        r#"{"query":"query Q{a"#,
        r#"{"query":5}"#,
        r#"{"variables":{}}"#,
        r#"{"query":"subscription S{x}"}"#,
        r#"{"query":"fragment f on R{id}"}"#,
        r#"{"query":""}"#,
        // 註解只到行尾，後面的 mutation 仍算。
        r#"{"query":"query Q{a}\\n# note\\nmutation M{x}"}"#,
        r#"{"query":"query Q{a}\\r# note\\rmutation M{x}"}"#,
        // 批次請求、跳脫的關鍵字、重複或跳脫的欄位名、block string。
        r#"[{"query":"query Q{a}"},{"query":"mutation M{x}"}]"#,
        r#"{"query":"query Q{a} \\u006dutation M{x}"}"#,
        r#"{"query":"query Q{a}","query":"mutation M{x}"}"#,
        r#"{"query":"query Q{a}","qu\\u0065ry":"mutation M{x}"}"#,
        r#"{"query":"query Q{a(b:\\"\\"\\"\\\\\\"\\"\\"\\"\\"\\")} mutation M{x}"}"#,
        r#"{"variables":{"query":"query Q{a}"}}"#,
        r#"not json"#,
    ] {
        assert!(judge(write).is_err(), "{write}");
    }
}

/// 平行的讀取可以排序，寫入的順序不能因此消失。
#[test]
fn sorting_concurrent_reads_keeps_the_order_of_the_writes() {
    let arrange = |list: &[&str], order: Order| {
        forge::run::arrange(list.iter().map(|r| format!("{r}\n")).collect(), order).concat()
    };
    let merge = ["GET /b", "GET /a", "PUT /merge", "DELETE /branch"];
    let swapped = ["GET /a", "GET /b", "DELETE /branch", "PUT /merge"];
    assert_eq!(
        arrange(&merge, Order::ReadsMixed),
        "GET /a\nGET /b\nPUT /merge\nDELETE /branch\n"
    );
    assert_ne!(
        arrange(&merge, Order::ReadsMixed),
        arrange(&swapped, Order::ReadsMixed)
    );
    // 讀取不會越過寫入。
    assert_eq!(
        arrange(&["PUT /x", "GET /a"], Order::ReadsMixed),
        "PUT /x\nGET /a\n"
    );
    assert_eq!(
        arrange(&merge, Order::Sent),
        format!("{}\n", merge.join("\n"))
    );
    assert_eq!(
        arrange(&merge, Order::Mixed),
        arrange(&swapped, Order::Mixed)
    );
}

/// 只有原版平行送出寫入的案例可以不管寫入的順序。
#[test]
fn only_issue_edit_may_ignore_the_order_of_writes() {
    let mixed: Vec<_> = cases::all()
        .into_iter()
        .filter(|c| c.order == Order::Mixed)
        .map(|c| c.name)
        .collect();
    assert_eq!(mixed, ["issue_edit_labels"]);
}

/// 交給原版之前不能送出請求；原版剛好執行一次，參數不變。
#[test]
fn a_delegated_case_sends_nothing_and_runs_the_original_once() {
    let judge = forge::run::judge_delegated;
    let args = ["api", "a b", ""];
    let once = "3\napi\na b\n\n";
    judge(&args, once, "97", &[], &[]).unwrap();
    // 原版的結束狀態要原樣傳回。
    assert!(judge(&args, once, "0", &[], &[]).is_err());
    assert!(judge(&args, once, "signal", &[], &[]).is_err());
    let sent = ["POST /x\n".to_string()];
    assert!(judge(&args, once, "97", &sent, &[]).is_err());
    assert!(judge(&args, once, "97", &[], &["GET /x".to_string()]).is_err());
    assert!(judge(&args, &once.repeat(2), "97", &[], &[]).is_err());
    assert!(judge(&args, "2\napi\na b\n", "97", &[], &[]).is_err());
    assert!(judge(&args, "4\napi\na\nb\n\n", "97", &[], &[]).is_err());
}
