//! gcloud 指令覆蓋表工具（epic #391 階段 0）。
//!
//! 用法：
//! - `cargo run --example gcloud_coverage`：以目前 rush 核對覆蓋狀態並印出報表與資料大小。
//! - `cargo run --example gcloud_coverage -- generate <sdk-root> [--tarball-sha256 <hex>]`：
//!   只讀檔（不執行 SDK）從固定版本 594.0.1 重建清單、授權與狀態檔。
//! - `cargo run --example gcloud_coverage -- refresh`：
//!   不需 SDK，依目前 rush 的 `gcloud::classify` 重算 `status.tsv`。

#[allow(dead_code)]
#[path = "../tests/gcloud_suite/mod.rs"]
mod gcloud_suite;

use std::path::{Path, PathBuf};
use std::process::Command;

fn new_cmd(program: &Path) -> Command {
    Command::new(program)
}

fn locate_rush() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("RUSH_BIN") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Ok(pb);
        }
    }
    // Same target/debug or target/release directory as this example binary.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(profile_dir) = exe.parent().and_then(Path::parent) {
            let cand = profile_dir.join("rush");
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    Err("rush binary not found; run `cargo build --bin rush` or set RUSH_BIN".into())
}

fn refresh_status(dir: &Path) -> Result<(), String> {
    let rush = locate_rush()?;
    let commands = gcloud_suite::load_all_commands(dir)?;
    let globals = gcloud_suite::load_global_flags(dir)?;
    let status = gcloud_suite::classify_all(&rush, new_cmd, &commands, &globals)?;
    let tsv = gcloud_suite::format_status_tsv(&status);
    std::fs::write(dir.join("status.tsv"), tsv).map_err(|e| format!("write status.tsv: {e}"))?;
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = gcloud_suite::root();

    match args.first().map(String::as_str) {
        None => {
            let status = match locate_rush().and_then(|rush| {
                let commands = gcloud_suite::load_all_commands(&dir)?;
                let globals = gcloud_suite::load_global_flags(&dir)?;
                gcloud_suite::classify_all(&rush, new_cmd, &commands, &globals)
            }) {
                Ok(live) => live,
                Err(_) => gcloud_suite::load_status(&dir).unwrap_or_else(|e| {
                    eprintln!("gcloud_coverage: {e}");
                    std::process::exit(1);
                }),
            };
            match gcloud_suite::report(&dir, &status) {
                Ok(text) => print!("{text}"),
                Err(e) => {
                    eprintln!("gcloud_coverage: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("generate") => {
            let Some(sdk_root) = args.get(1) else {
                eprintln!(
                    "usage: cargo run --example gcloud_coverage -- generate <sdk-root> [--tarball-sha256 <hex>]"
                );
                std::process::exit(2);
            };
            let tarball_sha = args
                .windows(2)
                .find(|w| w[0] == "--tarball-sha256")
                .map(|w| w[1].as_str());
            let files = match gcloud_suite::generate_from_sdk(Path::new(sdk_root), tarball_sha) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("gcloud_coverage: {e}");
                    std::process::exit(1);
                }
            };
            for (name, content) in [
                ("ga.tsv", &files.ga),
                ("beta.tsv", &files.beta),
                ("alpha.tsv", &files.alpha),
                ("global_flags.tsv", &files.global_flags),
                ("metadata.tsv", &files.metadata),
                ("LICENSE", &files.license),
            ] {
                if let Err(e) = std::fs::write(dir.join(name), content) {
                    eprintln!("gcloud_coverage: write {name}: {e}");
                    std::process::exit(1);
                }
            }
            if let Err(e) = refresh_status(&dir) {
                eprintln!("gcloud_coverage: {e}");
                std::process::exit(1);
            }
            let status = gcloud_suite::load_status(&dir).unwrap_or_else(|e| {
                eprintln!("gcloud_coverage: {e}");
                std::process::exit(1);
            });
            match gcloud_suite::report(&dir, &status) {
                Ok(text) => print!("{text}"),
                Err(e) => {
                    eprintln!("gcloud_coverage: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("refresh") => {
            if let Err(e) = refresh_status(&dir) {
                eprintln!("gcloud_coverage: {e}");
                std::process::exit(1);
            }
            let status = gcloud_suite::load_status(&dir).unwrap_or_else(|e| {
                eprintln!("gcloud_coverage: {e}");
                std::process::exit(1);
            });
            match gcloud_suite::report(&dir, &status) {
                Ok(text) => print!("{text}"),
                Err(e) => {
                    eprintln!("gcloud_coverage: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some(other) => {
            eprintln!("gcloud_coverage: unknown argument {other}");
            std::process::exit(2);
        }
    }
}
