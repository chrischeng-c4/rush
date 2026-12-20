//! 解析原版的 `--help`。

use super::table::Item;

/// 由已提交的說明文字與補充清單重新推出清單。
pub fn rebuild(_tool: &str) -> Result<Vec<Item>, String> {
    Ok(Vec::new())
}
