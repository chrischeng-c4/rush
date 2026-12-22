//! 終端機與非終端機的輸出規則（go-gh v2.12.0，見 `THIRD_PARTY_NOTICES`）。
//! 只用標準函式庫與 libc，只從 `gh`／`glab` 的路徑呼叫。
#![allow(dead_code)] // 第一批只建立規則；指令群組（#127 起）使用。

/// stdout 是什麼。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Term {
    pub tty: bool,
    pub color: bool,
    pub width: usize,
}

impl Term {
    /// `fd` 是指令的輸出；`env` 讀呼叫端的環境變數。
    pub fn detect(_fd: i32, _env: impl Fn(&str) -> Option<String>) -> Term {
        Term {
            tty: false,
            color: false,
            width: 0,
        }
    }
}

pub fn display_width(_s: &str) -> usize {
    0
}

pub fn truncate(_max: usize, _s: &str) -> String {
    String::new()
}

/// 終端機是對齊的欄位（第一列是標題）；否則是沒有標題的 TSV。
pub fn table(_term: Term, _header: &[&str], _rows: &[Vec<String>]) -> String {
    String::new()
}

/// `elapsed_secs` 之前的相對時間。
pub fn relative_time(_elapsed_secs: i64) -> String {
    String::new()
}
