//! 比對案例。一個指令群組一個檔案。

pub struct Case {
    pub tool: &'static str,
    pub name: &'static str,
    pub args: &'static [&'static str],
    pub rush: Rush,
}

/// rush 執行同一案例時的預期。
#[derive(Debug)]
pub enum Rush {
    /// rush 自己執行；列出的欄位和原版不同，其他相同。
    Native(&'static [&'static str]),
    /// rush 交給原版。
    Delegated,
}

pub fn all() -> Vec<Case> {
    Vec::new()
}
