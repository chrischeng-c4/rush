//! git 覆蓋表（028 第 7.1 節）：清單、範圍與宣稱。只用標準函式庫。

use crate::common::command;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 對照版本的分組；`main` 另外取。
const LISTS: [&str; 9] = [
    "mainporcelain",
    "ancillarymanipulators",
    "ancillaryinterrogators",
    "foreignscminterface",
    "plumbingmanipulators",
    "plumbinginterrogators",
    "synchingrepositories",
    "synchelpers",
    "purehelpers",
];

/// Apple 的 2.54.0 會列出，而自行建置的版本沒有：`contrib/` 的程式與圖形介面的輔助程式。
const APPLE: [&str; 4] = [
    "credential-osxkeychain",
    "gui--askpass",
    "gui--askyesno",
    "subtree",
];

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/git_suite")
}

/// 去掉註解與空行，以 tab 分欄。
pub fn rows(file: &str) -> Vec<Vec<String>> {
    let path = root().join(file);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split('\t').map(str::to_string).collect())
        .collect()
}

/// `(指令或「指令 子指令」, 參數)`；參數 `-` 是指令本身。
pub type Key = (String, String);

/// 清單：每個項目和它是否取值（`value`、`optional`、`bool`；指令是空字串）。
pub fn inventory() -> BTreeMap<Key, String> {
    rows("inventory.tsv")
        .into_iter()
        .map(|r| ((r[0].clone(), r[1].clone()), r[2].clone()))
        .collect()
}

#[derive(Debug, Clone)]
pub struct Claim {
    pub key: Key,
    /// `partial`，或結果和官方 git 不同時的 issue（`#213`）。
    pub status: String,
    /// `git` 之後的引數，以空白分開。
    pub example: String,
}

pub fn claims() -> Vec<Claim> {
    rows("claims.tsv")
        .into_iter()
        .map(|r| Claim {
            key: (r[0].clone(), r[1].clone()),
            status: r[2].clone(),
            example: r[3].clone(),
        })
        .collect()
}

pub fn scope() -> BTreeMap<String, String> {
    rows("scope.tsv")
        .into_iter()
        .map(|r| (r[0].clone(), r[1].clone()))
        .collect()
}

/// 覆蓋狀態與總數。
pub fn report() -> String {
    let (all, scope) = (inventory(), scope());
    let claimed: BTreeSet<Key> = claims().into_iter().map(|c| c.key).collect();
    let word = |k: &Key| k.0.split(' ').next().unwrap_or_default().to_string();
    let wanted = |k: &Key| scope.get(&word(k)).is_some_and(|s| s == "support");
    let mut out = String::new();
    out.push_str("git 2.54.0\n                total  native  partial  official git\n");
    let mut line = |name: &str, f: &dyn Fn(&Key) -> bool| {
        let total = all.keys().filter(|k| wanted(k) && f(k)).count();
        let part = claimed.iter().filter(|k| wanted(k) && f(k)).count();
        out.push_str(&format!(
            "{name:<14}{total:>7}{:>8}{part:>9}{:>14}\n",
            0,
            total - part
        ));
    };
    line("commands", &|k| k.1 == "-" && !k.0.contains(' '));
    line("subcommands", &|k| k.1 == "-" && k.0.contains(' '));
    line("options", &|k| k.1 != "-");
    for kind in ["excluded", "internal"] {
        let n = scope.values().filter(|s| *s == kind).count();
        out.push_str(&format!("{kind}: {n} commands\n"));
    }
    out.push_str("\ncommand         options  partial\n");
    let native: BTreeSet<String> = claimed.iter().map(word).collect();
    for c in native {
        let total = all.keys().filter(|k| word(k) == c && k.1 != "-").count();
        let part = claimed
            .iter()
            .filter(|k| word(k) == c && k.1 != "-")
            .count();
        out.push_str(&format!("{c:<14}{total:>9}{part:>9}\n"));
    }
    out
}

/// 不讀使用者的設定。
fn quiet(git: &Path) -> Command {
    let mut c = command(git);
    c.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_PAGER", "cat")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    c
}

fn text(git: &Path, args: &[&str], dir: &Path) -> String {
    quiet(git)
        .args(args)
        .current_dir(dir)
        .output()
        .map(|o| {
            let mut t = String::from_utf8_lossy(&o.stdout).into_owned();
            t.push_str(&String::from_utf8_lossy(&o.stderr));
            t
        })
        .unwrap_or_default()
}

/// `--foo=<x>` 之類的寫法拆成名稱與是否取值；`--[no-]foo` 是兩個名稱。
pub fn option(heading: &str) -> Vec<(String, &'static str)> {
    let h = heading.trim_start_matches('`');
    let (negated, h) = match h.strip_prefix("--[no-]") {
        Some(rest) => (true, format!("--{rest}")),
        None => (false, h.to_string()),
    };
    let dashes = h.len() - h.trim_start_matches('-').len();
    let name: String = if dashes == 1 {
        h.chars().take(2).collect()
    } else {
        h.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect()
    };
    let known = |c: char| c.is_ascii_alphanumeric() || "?@".contains(c);
    if name.len() > 2 && name.ends_with('-') {
        return Vec::new();
    }
    if !(1..=2).contains(&dashes) || !name.trim_start_matches('-').starts_with(known) {
        return Vec::new();
    }
    let rest = h[name.len()..].trim_start_matches('`');
    let takes = if rest.starts_with('[') {
        "optional"
    } else if rest.starts_with('=') || rest.trim_start().starts_with(['<', '(']) {
        "value"
    } else {
        "bool"
    };
    let mut out = vec![(name.clone(), takes)];
    if negated {
        out.push((name.replacen("--", "--no-", 1), "bool"));
    }
    out
}

/// 一行裡提到的每個參數，連同後面的寫法（`git diff [--cached | --staged]`）。
pub fn mentions(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut before = ' ';
    for (i, c) in line.char_indices() {
        if c == '-' && " \t[(|`{".contains(before) {
            // 只有開頭的參數，後面空格隔開的 `<x>` 才是它的值；其他可能是位置參數。
            let rest = &line[i..];
            let first = line[..i].trim_matches(['`', ' ', '\t']).is_empty();
            let end = if first { None } else { rest.find(' ') };
            out.push(rest[..end.unwrap_or(rest.len())].to_string());
        }
        before = c;
    }
    out
}

/// 說明文件的語法摘要與標題中的參數，展開 include 與條件區塊。
fn headings(doc: &Path, set: &mut BTreeSet<String>, out: &mut Vec<String>) {
    let Ok(text) = std::fs::read_to_string(doc) else {
        return;
    };
    let mut shown: Vec<bool> = Vec::new();
    let (mut synopsis, mut examples) = (false, false);
    for line in text.lines() {
        let condition = |p: &str| {
            line.strip_prefix(p)
                .and_then(|r| r.strip_suffix("[]"))
                .map(|names| names.split(',').any(|n| set.contains(n)))
        };
        if let Some(yes) = condition("ifdef::") {
            shown.push(yes);
        } else if let Some(yes) = condition("ifndef::") {
            shown.push(!yes);
        } else if line.starts_with("endif::") {
            shown.pop();
        } else if shown.contains(&false) {
        } else if let Some(name) = line
            .strip_prefix(':')
            .and_then(|r| r.split_once(':'))
            .map(|(n, _)| n)
            .filter(|n| n.starts_with("git-"))
        {
            set.insert(name.to_string());
        } else if let Some(file) = line
            .strip_prefix("include::")
            .and_then(|r| r.strip_suffix("[]"))
            .filter(|f| !f.contains("config"))
        {
            let next = doc.parent().unwrap_or(doc).join(file);
            headings(&next, set, out);
        } else if line.len() > 3 && line.chars().all(|c| c.is_ascii_uppercase() || c == ' ') {
            examples = line == "EXAMPLES";
        } else if examples {
        } else if line.starts_with("[synopsis]") || line.starts_with("[verse]") {
            synopsis = true;
        } else if synopsis && line.is_empty() {
            synopsis = false;
        } else if synopsis || line.trim_end().ends_with("::") {
            out.extend(mentions(line));
        }
    }
}

/// 官方 git 自己列出的全部指令，加上只有 Apple 的版本會列出的。
pub fn commands(git: &Path) -> BTreeSet<String> {
    let lists = LISTS.iter().map(|l| format!("list-{l}"));
    let mut out: BTreeSet<String> = APPLE.map(String::from).into();
    for list in lists.chain(["main".into()]) {
        let names = text(git, &[&format!("--list-cmds={list}")], Path::new("/"));
        out.extend(names.split_whitespace().map(str::to_string));
    }
    out
}

/// 向固定版本的官方 git 與它的說明文件重新產生清單。
pub fn generate(git: &Path, source: &Path) -> Result<String, String> {
    let version = text(git, &["version"], Path::new("/"));
    if version.trim() != "git version 2.54.0" {
        return Err(format!("{}: {}", git.display(), version.trim()));
    }
    let docs = source.join("Documentation");
    if !docs.join("git-add.adoc").exists() {
        return Err(format!("{}: not the source of git", source.display()));
    }
    let dir = std::env::temp_dir().join(format!("rush-git-inventory-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    text(git, &["init", "-q"], &dir);
    let commands = commands(git);
    let scope = scope();
    let mut all: BTreeMap<Key, &'static str> = BTreeMap::new();
    let mut add = |command: &str, name: String, takes: &'static str| {
        let slot = all.entry((command.to_string(), name)).or_insert(takes);
        // 各來源寫法不同時，取說明較多的。
        if *slot == "bool" || takes == "optional" {
            *slot = takes;
        }
    };
    for c in &commands {
        add(c, "-".into(), "");
        if scope.get(c).is_none_or(|s| s != "support") {
            continue;
        }
        let mut found = Vec::new();
        let doc = docs.join(format!("git-{c}.adoc"));
        headings(&doc, &mut BTreeSet::new(), &mut found);
        for (name, takes) in found.iter().flat_map(|h| option(h)) {
            add(c, name, takes);
        }
        let mut path = vec![c.clone()];
        let subs = own_list(git, &path, &dir, &mut add);
        for sub in subs {
            path.truncate(1);
            path.push(sub.clone());
            add(&format!("{c} {sub}"), "-".into(), "");
            own_list(git, &path, &dir, &mut add);
        }
    }
    // 只在說明文件的內文提到。
    add("diff", "--staged".into(), "bool");
    let _ = std::fs::remove_dir_all(&dir);
    let mut out = String::from(
        "# 產生的檔案，不要手改：cargo run --example git_coverage -- generate\n# 指令\t參數（- 是指令本身）\t是否取值\n",
    );
    for ((c, n), t) in &all {
        out.push_str(&format!("{c}\t{n}\t{t}\n"));
    }
    Ok(out)
}

/// git 自己列出的參數（含隱藏的）與子指令；回傳子指令。
fn own_list(
    git: &Path,
    path: &[String],
    dir: &Path,
    add: &mut dyn FnMut(&str, String, &'static str),
) -> Vec<String> {
    let name = path.join(" ");
    let run = |flag: &str| {
        let mut c = quiet(git);
        c.args(path).arg(flag).current_dir(dir);
        c.output().ok()
    };
    let Some(o) = run("--git-completion-helper-all").filter(|o| o.status.success()) else {
        return Vec::new();
    };
    let words = String::from_utf8_lossy(&o.stdout).into_owned();
    let words: BTreeSet<&str> = words.split_whitespace().collect();
    let mut subs = Vec::new();
    for w in &words {
        if *w == "--" || w.starts_with("--git-completion-helper") {
        } else if w.starts_with("--") {
            let bare = w.trim_end_matches('=');
            // 自動產生的否定形式不另外列。
            let positive = bare.replacen("--no-", "--", 1);
            if bare.starts_with("--no-")
                && (words.contains(positive.as_str())
                    || words.contains(format!("{positive}=").as_str()))
            {
                continue;
            }
            let takes = if w.ends_with('=') { "value" } else { "bool" };
            add(&name, bare.to_string(), takes);
        } else if w.starts_with(|c: char| c.is_ascii_lowercase()) {
            subs.push(w.to_string());
        }
    }
    // `-h` 補上短參數與可以省略的值。
    if let Some(o) = run("-h") {
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            let Some(l) = line.strip_prefix("    -") else {
                continue;
            };
            let spec = format!("-{}", l.split("  ").next().unwrap_or_default());
            let parts: Vec<&str> = spec.split(", ").collect();
            let takes = parts.last().and_then(|p| Some(option(p).first()?.1));
            for p in parts {
                for (n, own) in option(p) {
                    let negative = n.starts_with("--no-") && p.contains("[no-]");
                    if !negative {
                        add(&name, n, takes.unwrap_or(own));
                    }
                }
            }
        }
    }
    subs
}
