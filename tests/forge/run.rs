//! 執行案例並和固定結果比對。

use super::cases::Case;

/// 比對一個案例的 rush 結果；不符時回傳說明。
pub fn check(_case: &Case) -> Result<(), String> {
    Err("not implemented".into())
}

/// 案例的指令裡，rush 自己處理而覆蓋表沒有列出的參數。
pub fn unclaimed_native_flags(_case: &Case) -> Vec<String> {
    Vec::new()
}
