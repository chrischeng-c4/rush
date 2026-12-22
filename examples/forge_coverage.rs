//! gh/glab 覆蓋率（026 第 6 節）。
//! `cargo run --example forge_coverage` 印出覆蓋率；
//! `cargo run --example forge_coverage -- generate` 用固定版本的原版重新產生清單。

#[allow(dead_code)]
#[path = "../tests/forge/help.rs"]
mod help;
#[allow(dead_code)]
#[path = "../tests/forge/table.rs"]
mod table;

fn command(program: &std::path::Path) -> std::process::Command {
    std::process::Command::new(program)
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        None => print!("{}", table::report()),
        Some("generate") => {
            // 先確認兩個版本，避免只更新一半。
            for (tool, _) in table::TOOLS {
                if let Err(e) = help::find_original(tool, command) {
                    eprintln!("forge_coverage: {e}");
                    std::process::exit(1);
                }
            }
            for (tool, _) in table::TOOLS {
                if let Err(e) = help::generate(tool, command) {
                    eprintln!("forge_coverage: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some(other) => {
            eprintln!("forge_coverage: unknown argument {other}");
            std::process::exit(2);
        }
    }
}
