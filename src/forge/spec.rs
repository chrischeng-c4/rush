//! 指令表的型別。表是編譯期的靜態資料，只在命令名稱是 `gh`、`glab` 時讀取。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `--flag`、`--flag=false`；不取下一個字。
    Bool,
    /// 取一個值；重複時最後一個為準。
    Value,
    /// 取值，可重複；全部的值都保留，是否以逗號分隔由指令決定。
    List,
}

#[derive(Debug)]
pub struct Flag {
    pub long: &'static str,
    pub short: Option<char>,
    pub kind: Kind,
}

impl Flag {
    pub const fn bool(long: &'static str, short: Option<char>) -> Flag {
        Flag {
            long,
            short,
            kind: Kind::Bool,
        }
    }

    pub const fn value(long: &'static str, short: Option<char>) -> Flag {
        Flag {
            long,
            short,
            kind: Kind::Value,
        }
    }

    pub const fn list(long: &'static str, short: Option<char>) -> Flag {
        Flag {
            long,
            short,
            kind: Kind::List,
        }
    }
}

#[derive(Debug)]
pub struct Command {
    /// 指令路徑，例如 `["issue", "view"]`。
    pub path: &'static [&'static str],
    /// 完整的替代路徑，例如 `["issue", "ls"]`。
    pub aliases: &'static [&'static [&'static str]],
    pub flags: &'static [Flag],
    /// 同一組內的參數不能一起使用。
    pub exclusive: &'static [&'static [&'static str]],
    /// 破壞性指令的理由。guard 只會因此變嚴。
    pub destructive: Option<&'static str>,
}

impl Command {
    pub const fn new(path: &'static [&'static str], flags: &'static [Flag]) -> Command {
        Command {
            path,
            aliases: &[],
            flags,
            exclusive: &[],
            destructive: None,
        }
    }
}
