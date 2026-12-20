//! 覆蓋表：清單（產生）與宣稱（手寫）。

use std::path::PathBuf;

/// 工具與固定的對照版本。
pub const TOOLS: [(&str, &str); 2] = [("gh", "2.72.0"), ("glab", "1.106.0")];

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/forge")
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Item {
    /// command、alias、flag、topic
    pub kind: String,
    /// 不含工具名稱的指令路徑；根指令是空字串。
    pub command: String,
    /// flag 是長名稱（含 `--`），alias 是別名路徑，其他是空字串。
    pub name: String,
    pub short: String,
    /// flag 是 `value` 或 `bool`。
    pub takes: String,
    pub default: String,
    /// public、hidden、deprecated
    pub visibility: String,
}

#[derive(Debug, Clone)]
pub struct Claim {
    /// native 或 partial；沒有列出的是交給原版。
    pub status: String,
    pub command: String,
    /// `-` 是指令本身。
    pub name: String,
    pub case: String,
}

pub fn inventory(_tool: &str) -> Vec<Item> {
    Vec::new()
}

pub fn claims(_tool: &str) -> Vec<Claim> {
    Vec::new()
}

pub fn report() -> String {
    String::new()
}
