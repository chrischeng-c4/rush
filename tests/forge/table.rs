//! 覆蓋表：清單（產生）與宣稱（手寫）。只用標準函式庫。

use std::path::{Path, PathBuf};

/// 工具與固定的對照版本。
pub const TOOLS: [(&str, &str); 2] = [("gh", "2.72.0"), ("glab", "1.106.0")];

pub fn version(tool: &str) -> &'static str {
    TOOLS.iter().find(|t| t.0 == tool).map_or("", |t| t.1)
}

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/forge")
}

pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Item {
    /// command、alias、flag、topic
    pub kind: String,
    /// 不含工具名稱的指令路徑；根指令是空字串。
    pub command: String,
    /// flag 是長名稱（含 `--`），alias 是別名路徑，topic 是名稱。
    pub name: String,
    pub short: String,
    /// flag 是 `value`、`optional`（值可以省略）或 `bool`。
    pub takes: String,
    pub default: String,
    /// public、hidden、deprecated
    pub visibility: String,
}

pub fn line(i: &Item) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
        i.kind, i.command, i.name, i.short, i.takes, i.default, i.visibility
    )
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

fn rows(dir: PathBuf, columns: usize) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for file in files(&dir) {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        for l in text
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let row: Vec<String> = l.split('\t').map(str::to_string).collect();
            assert_eq!(row.len(), columns, "{}: {l}", file.display());
            out.push(row);
        }
    }
    out
}

pub fn inventory(tool: &str) -> Vec<Item> {
    rows(root().join("inventory").join(tool), 7)
        .into_iter()
        .map(|r| {
            let mut r = r.into_iter();
            let mut next = || r.next().unwrap_or_default();
            Item {
                kind: next(),
                command: next(),
                name: next(),
                short: next(),
                takes: next(),
                default: next(),
                visibility: next(),
            }
        })
        .collect()
}

pub fn claims(tool: &str) -> Vec<Claim> {
    rows(root().join("status").join(tool), 4)
        .into_iter()
        .map(|r| Claim {
            status: r[0].clone(),
            command: r[1].clone(),
            name: r[2].clone(),
            case: r[3].clone(),
        })
        .collect()
}

/// 目前的覆蓋率，指令與參數分開。
pub fn report() -> String {
    let mut out = String::new();
    for (tool, version) in TOOLS {
        let items = inventory(tool);
        let claims = claims(tool);
        out.push_str(&format!(
            "{tool} {version}\n{:<10}{:>7}{:>8}{:>9}{:>11}{:>10}\n",
            "", "total", "native", "partial", "delegated", "covered"
        ));
        // `commands` 是公開的末端指令（026 的「指令數」）；群組與隱藏指令分開列。
        let group = |c: &str| {
            let prefix = format!("{c} ");
            items
                .iter()
                .any(|i| i.kind == "command" && i.command.starts_with(&prefix))
        };
        let row = |i: &Item| match i.kind.as_str() {
            "command" if i.visibility != "public" => "hidden",
            "command" if group(&i.command) => "groups",
            "command" => "commands",
            "flag" => "flags",
            "alias" => "aliases",
            _ => "topics",
        };
        for label in ["commands", "groups", "hidden", "flags", "aliases", "topics"] {
            let of_row: Vec<&Item> = items.iter().filter(|i| row(i) == label).collect();
            let total = of_row.len();
            let count = |status: &str| {
                claims
                    .iter()
                    .filter(|c| c.status == status)
                    .filter(|c| {
                        of_row.iter().any(|i| {
                            i.command == c.command
                                && match i.kind.as_str() {
                                    "command" => c.name == "-",
                                    "flag" => c.name == i.name,
                                    _ => false,
                                }
                        })
                    })
                    .count()
            };
            let (native, partial) = (count("native"), count("partial"));
            let share = 100.0 * native as f64 / total.max(1) as f64;
            out.push_str(&format!(
                "{label:<10}{total:>7}{native:>8}{partial:>9}{:>11}{share:>9.1}%\n",
                total - native - partial
            ));
        }
    }
    out.push_str("covered = native / total; partial items are not counted.\n");
    out
}
