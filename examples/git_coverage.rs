//! git 覆蓋率（028 第 7.1 節）。
//! `cargo run --example git_coverage` 印出覆蓋狀態與總數；
//! `cargo run --example git_coverage -- generate [原始碼]` 重新產生清單。

#[path = "../tests/common/mod.rs"]
mod common;

#[allow(dead_code)]
#[path = "../tests/git_suite/runner.rs"]
mod runner;
#[allow(dead_code)]
#[path = "../tests/git_suite/table.rs"]
mod table;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => print!("{}", table::report()),
        Some("generate") => {
            let cache = runner::cache();
            let source = args.get(1).map_or(cache.join("src"), Into::into);
            match table::generate(&cache.join("inst/bin/git"), &source) {
                Ok(text) => std::fs::write(table::root().join("inventory.tsv"), text)
                    .expect("write inventory.tsv"),
                Err(e) => {
                    eprintln!("git_coverage: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some(other) => {
            eprintln!("git_coverage: unknown argument {other}");
            std::process::exit(2);
        }
    }
}
