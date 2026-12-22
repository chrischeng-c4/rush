//! Ported in part from go-gh v2.12.0 (`pkg/term/env.go`, `pkg/text/text.go`,
//! `pkg/tableprinter/table.go`), Copyright (c) 2021 GitHub Inc., MIT. See
//! `THIRD_PARTY_NOTICES`. Changed: rewritten in Rust for rush.
//!
//! 終端機與非終端機的輸出規則。只用標準函式庫與 libc，只從 `gh`／`glab` 的路徑呼叫。
//! 字元寬度用常見的東亞全形與結合字元範圍，不是原版的完整 Unicode 表。
#![allow(dead_code)] // 第一批只建立規則；指令群組（#127 起）使用。

const ELLIPSIS: &str = "...";
const DEFAULT_WIDTH: usize = 80;
const DELIMITER: &str = "  ";

/// stdout 是什麼。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Term {
    pub tty: bool,
    pub color: bool,
    pub width: usize,
}

fn terminal_width(fd: i32) -> Option<usize> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) } == 0;
    (ok && size.ws_col > 0).then_some(size.ws_col as usize)
}

impl Term {
    /// `fd` 是指令的輸出；`env` 讀呼叫端的環境變數。
    pub fn detect(fd: i32, env: impl Fn(&str) -> Option<String>) -> Term {
        let var = |name: &str| env(name).unwrap_or_default();
        let disabled = !var("NO_COLOR").is_empty() || var("CLICOLOR") == "0";
        let forced_color = !matches!(var("CLICOLOR_FORCE").as_str(), "" | "0");
        let force_tty = var("GH_FORCE_TTY");
        let is_tty = unsafe { libc::isatty(fd) } == 1;
        let (tty, color) = if force_tty.is_empty() {
            (is_tty, forced_color || (!disabled && is_tty))
        } else {
            (true, !disabled)
        };
        // `GH_FORCE_TTY` is a width or a share of the terminal's width.
        let width = match force_tty.parse::<usize>() {
            Ok(width) if width > 0 => Some(width),
            _ => {
                let width = terminal_width(fd);
                match force_tty
                    .strip_suffix('%')
                    .and_then(|p| p.parse::<usize>().ok())
                {
                    Some(percent) => width.map(|w| w * percent / 100),
                    None => width,
                }
            }
        };
        Term {
            tty,
            color,
            width: width.unwrap_or(DEFAULT_WIDTH),
        }
    }
}

fn char_width(c: char) -> usize {
    match c as u32 {
        0..=0x1f | 0x7f..=0x9f => 0,
        // Combining marks, joiners and variation selectors.
        0x300..=0x36f
        | 0x1ab0..=0x1aff
        | 0x1dc0..=0x1dff
        | 0x200b..=0x200f
        | 0x20d0..=0x20ff
        | 0xfe00..=0xfe0f
        | 0xfe20..=0xfe2f => 0,
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0xa000..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

pub fn display_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

/// The start of `s` that fits in `max` columns.
fn prefix(s: &str, max: usize) -> &str {
    let mut used = 0;
    for (at, c) in s.char_indices() {
        used += char_width(c);
        if used > max {
            return &s[..at];
        }
    }
    s
}

pub fn truncate(max: usize, s: &str) -> String {
    if display_width(s) <= max {
        return s.to_string();
    }
    let tail = if max >= ELLIPSIS.len() + 2 {
        ELLIPSIS
    } else {
        ""
    };
    let mut out = format!("{}{tail}", prefix(s, max - tail.len()));
    if display_width(&out) < max {
        out.push(' ');
    }
    out
}

fn column_widths(max_width: usize, rows: &[Vec<&str>]) -> Vec<usize> {
    let columns = rows[0].len();
    let mut longest = vec![0; columns];
    for row in rows {
        for (col, cell) in row.iter().take(columns).enumerate() {
            longest[col] = longest[col].max(display_width(cell));
        }
    }
    let mut widths = vec![0usize; columns];
    let delimiters = DELIMITER.len() * columns.saturating_sub(1);
    let available = |widths: &[usize]| {
        max_width as isize - delimiters as isize - widths.iter().sum::<usize>() as isize
    };
    let unset = |widths: &[usize]| widths.iter().filter(|w| **w == 0).count() as isize;

    // Short columns first.
    let room = available(&widths);
    if room > 0 && unset(&widths) > 0 {
        let share = room / unset(&widths);
        for col in 0..columns {
            if (longest[col] as isize) < share {
                widths[col] = longest[col];
            }
        }
    }
    // The long ones share what is left.
    if unset(&widths) > 0 {
        let share = available(&widths) / unset(&widths);
        for col in 0..columns {
            if widths[col] == 0 {
                if (longest[col] as isize) < share {
                    widths[col] = longest[col];
                } else if share > 0 {
                    widths[col] = share as usize;
                }
            }
        }
    }
    let mut room = available(&widths);
    for col in 0..columns {
        if room <= 0 {
            break;
        }
        let add = (longest[col] - widths[col]).min(room as usize);
        widths[col] += add;
        room -= add as isize;
    }
    widths
}

/// 終端機是對齊的欄位（第一列是標題）；否則是沒有標題的 TSV。
pub fn table(term: Term, header: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    if !term.tty {
        for row in rows {
            out.push_str(&row.join("\t"));
            out.push('\n');
        }
        return out;
    }
    let mut all = vec![header.to_vec()];
    all.extend(
        rows.iter()
            .map(|r| r.iter().map(String::as_str).collect::<Vec<_>>()),
    );
    let widths = column_widths(term.width, &all);
    for row in &all {
        for (col, (cell, width)) in row.iter().zip(&widths).enumerate() {
            if col > 0 {
                out.push_str(DELIMITER);
            }
            let cell = truncate(*width, cell);
            out.push_str(&cell);
            if col + 1 < widths.len() {
                let pad = width.saturating_sub(display_width(&cell));
                out.extend(std::iter::repeat_n(' ', pad));
            }
        }
        out.push('\n');
    }
    out
}

/// `elapsed_secs` 之前的相對時間。
pub fn relative_time(elapsed_secs: i64) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    let ago = |amount: i64, unit: &str| {
        let plural = if amount == 1 { "" } else { "s" };
        format!("about {amount} {unit}{plural} ago")
    };
    match elapsed_secs {
        s if s < MINUTE => "less than a minute ago".to_string(),
        s if s < HOUR => ago(s / MINUTE, "minute"),
        s if s < DAY => ago(s / HOUR, "hour"),
        s if s < 30 * DAY => ago(s / DAY, "day"),
        s if s < 365 * DAY => ago(s / DAY / 30, "month"),
        s => ago(s / DAY / 365, "year"),
    }
}
