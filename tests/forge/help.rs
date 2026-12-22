//! 解析原版的 `--help`，加上 `supplement_<tool>.tsv`，推出指令清單。
//! 只用標準函式庫，`examples/forge_coverage.rs` 也引用本檔。

use super::table::{self, Item};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Default)]
struct Flag {
    long: String,
    short: String,
    default: String,
    /// 值可以省略（`string[="last"]`）。
    optional: bool,
}

#[derive(Debug, Default)]
struct Page {
    usage: String,
    aliases: Vec<String>,
    commands: Vec<String>,
    /// `gh` 預設設定的指令別名（`co`）：(別名, 展開)。
    user_aliases: Vec<(String, String)>,
    topics: Vec<String>,
    flags: Vec<Flag>,
}

fn flag_line(line: &str) -> Option<Flag> {
    let text = line.trim();
    if !text.starts_with('-') {
        return None;
    }
    let (left, desc) = match text.find("  ") {
        Some(i) => (&text[..i], text[i..].trim()),
        None => (text, ""),
    };
    let mut flag = Flag::default();
    for word in left.split([' ', ',']).filter(|w| !w.is_empty()) {
        // 第二個 `--x` 是值的佔位字（例如 `--interval --watch`）。
        if word.starts_with("--") && flag.long.is_empty() {
            flag.long = word.to_string();
        } else if word.starts_with('-') && word.len() == 2 {
            flag.short = word.to_string();
        }
    }
    if flag.long.is_empty() {
        return None;
    }
    flag.default = default_of(desc);
    flag.optional = left.contains("[=");
    Some(flag)
}

/// `gh` 寫 `(default X)`，`glab` 只在說明結尾寫 `(X)`。
fn default_of(desc: &str) -> String {
    let Some(inner) = desc.strip_suffix(')') else {
        return String::new();
    };
    let Some(open) = inner.rfind('(') else {
        return String::new();
    };
    let inner = &inner[open + 1..];
    if let Some(v) = inner.strip_prefix("default ") {
        return v.trim_matches('"').to_string();
    }
    let note = matches!(inner, "EXPERIMENTAL" | "BETA" | "Experimental");
    if note || inner.contains(' ') || inner.is_empty() {
        return String::new();
    }
    inner.trim_matches('"').to_string()
}

fn parse_gh(text: &str) -> Page {
    let mut page = Page::default();
    let mut section = "";
    for line in text.lines() {
        if !line.starts_with(' ') {
            let header =
                !line.is_empty() && line.chars().all(|c| c.is_ascii_uppercase() || c == ' ');
            if header {
                section = line;
            }
            continue;
        }
        let item = line.trim();
        if item.is_empty() {
            continue;
        }
        match section {
            "USAGE" if page.usage.is_empty() => page.usage = item.to_string(),
            "ALIASES" => page
                .aliases
                .extend(item.split(',').map(|a| a.trim().to_string())),
            "ALIAS COMMANDS" => {
                if let Some((name, rest)) = item.split_once(':') {
                    let target = rest.split('"').nth(1).unwrap_or("");
                    page.user_aliases
                        .push((name.to_string(), target.to_string()));
                }
            }
            "HELP TOPICS" => {
                if let Some((name, _)) = item.split_once(':') {
                    page.topics.push(name.to_string());
                }
            }
            "FLAGS" | "INHERITED FLAGS" => page.flags.extend(flag_line(line)),
            s if s.ends_with("COMMANDS") => {
                if let Some((name, _)) = item.split_once(':') {
                    page.commands.push(name.to_string());
                }
            }
            _ => {}
        }
    }
    page
}

fn parse_glab(text: &str) -> Page {
    let mut page = Page::default();
    let mut section = "";
    let mut indent = 0;
    for line in text.lines() {
        let item = line.trim();
        if item.is_empty() {
            continue;
        }
        if matches!(item, "USAGE" | "EXAMPLES" | "COMMANDS" | "FLAGS") {
            section = item;
            indent = 0;
            continue;
        }
        let depth = line.len() - line.trim_start().len();
        match section {
            "USAGE" if page.usage.is_empty() => page.usage = item.to_string(),
            "COMMANDS" => {
                if indent == 0 {
                    indent = depth;
                }
                // 多行的用法會換行成範例，那一行以 `glab ` 開頭。
                if depth == indent && !item.starts_with("glab ") {
                    let name = item.split_whitespace().next().unwrap_or("");
                    page.commands.push(name.to_string());
                }
            }
            "FLAGS" => page.flags.extend(flag_line(line)),
            _ => {}
        }
    }
    page
}

fn parse(tool: &str, text: &str) -> Page {
    if tool == "gh" {
        parse_gh(text)
    } else {
        parse_glab(text)
    }
}

struct Supplement {
    commands: Vec<(String, bool)>,
    aliases: Vec<(String, String)>,
    flags: Vec<Item>,
}

fn supplement(tool: &str) -> Result<Supplement, String> {
    let path = table::root().join(format!("supplement_{tool}.tsv"));
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Supplement {
        commands: Vec::new(),
        aliases: Vec::new(),
        flags: Vec::new(),
    };
    for line in text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        let f: Vec<&str> = line.split('\t').collect();
        match (f[0], f.len()) {
            ("command", 4) => out.commands.push((f[1].into(), f[2] == "page")),
            ("alias", 4) => out.aliases.push((f[1].into(), f[2].into())),
            ("flag", 8) => out.flags.push(Item {
                kind: "flag".into(),
                command: f[1].into(),
                name: f[2].into(),
                short: f[3].into(),
                takes: f[4].into(),
                default: f[5].into(),
                visibility: f[6].into(),
            }),
            _ => return Err(format!("{tool}: bad supplement line: {line}")),
        }
    }
    Ok(out)
}

fn join(path: &str, word: &str) -> String {
    format!("{path} {word}").trim().to_string()
}

fn item(kind: &str, command: &str, name: &str, visibility: &str) -> Item {
    Item {
        kind: kind.into(),
        command: command.into(),
        name: name.into(),
        short: String::new(),
        takes: String::new(),
        default: String::new(),
        visibility: visibility.into(),
    }
}

/// 別名路徑：同一層的指令換掉最後一個字。
fn alias_path(command: &str, word: &str) -> String {
    match command.rsplit_once(' ') {
        Some((parent, _)) => format!("{parent} {word}"),
        None => word.to_string(),
    }
}

fn derive(tool: &str, pages: &BTreeMap<String, String>) -> Result<Vec<Item>, String> {
    let extra = supplement(tool)?;
    let hidden: BTreeSet<&str> = extra.commands.iter().map(|c| c.0.as_str()).collect();
    let mut items = Vec::new();
    let mut listed: BTreeSet<String> = BTreeSet::new();
    let mut pending = vec![String::new()];
    pending.extend(extra.commands.iter().filter(|c| c.1).map(|c| c.0.clone()));
    for (command, has_page) in &extra.commands {
        if !has_page {
            items.push(item("command", command, "", "hidden"));
        }
    }
    while let Some(path) = pending.pop() {
        if !listed.insert(path.clone()) {
            continue;
        }
        let text = pages
            .get(&path)
            .ok_or_else(|| format!("{tool} {path}: no help page"))?;
        let page = parse(tool, text);
        if !path.is_empty() {
            // 隱藏群組下的指令也是隱藏的。
            let under_hidden = hidden
                .iter()
                .any(|h| path == *h || path.starts_with(&format!("{h} ")));
            let visibility = if under_hidden { "hidden" } else { "public" };
            items.push(item("command", &path, "", visibility));
        }
        for alias in &page.aliases {
            let alias = alias.strip_prefix(&format!("{tool} ")).unwrap_or(alias);
            items.push(item("alias", &path, alias, "public"));
        }
        for (name, target) in &page.user_aliases {
            items.push(item("alias", target, name, "public"));
        }
        for topic in &page.topics {
            items.push(item("topic", "", topic, "public"));
        }
        for f in &page.flags {
            // `--help` 每個指令都有，只在根指令列一次。
            if f.long == "--help" && !path.is_empty() {
                continue;
            }
            let mut flag = item("flag", &path, &f.long, "public");
            flag.short = f.short.clone();
            flag.default = f.default.clone();
            if f.optional {
                flag.takes = "optional".into();
            }
            items.push(flag);
        }
        pending.extend(page.commands.iter().map(|c| join(&path, c)));
    }
    for (command, word) in &extra.aliases {
        items.push(item("alias", command, &alias_path(command, word), "public"));
    }
    for flag in extra.flags {
        items.retain(|i| !(i.kind == "flag" && i.command == flag.command && i.name == flag.name));
        items.push(flag);
    }
    items.sort();
    items.dedup();
    Ok(items)
}

fn read_pages(tool: &str) -> Result<BTreeMap<String, String>, String> {
    let dir = table::root().join("help").join(tool);
    let mut pages = BTreeMap::new();
    let version = table::version(tool);
    for file in table::files(&dir) {
        let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
        let mut parts = text.split("\n=== ");
        let head = parts.next().unwrap_or("");
        if head != format!("#version {tool} {version}") {
            return Err(format!("{}: not {tool} {version}", file.display()));
        }
        for part in parts {
            let (title, body) = part.split_once('\n').unwrap_or((part, ""));
            let path = title.strip_prefix(tool).unwrap_or(title).trim();
            pages.insert(path.to_string(), body.to_string());
        }
    }
    Ok(pages)
}

/// 由已提交的說明文字與補充清單重新推出清單。
pub fn rebuild(tool: &str) -> Result<Vec<Item>, String> {
    derive(tool, &read_pages(tool)?)
}

/// 建立子程序的方式：測試傳 `common::command`，產生器（example）傳自己的。
pub type NewCommand = fn(&Path) -> Command;

/// 執行原版，環境只含暫存目錄，代理指向關閉的連接埠。
struct Original {
    command: NewCommand,
    program: PathBuf,
    home: PathBuf,
}

impl Original {
    fn run(&self, words: &[&str]) -> Result<String, String> {
        let out = (self.command)(&self.program)
            .args(words)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("GH_CONFIG_DIR", self.home.join("gh"))
            .env("GLAB_CONFIG_DIR", self.home.join("glab"))
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GLAB_CHECK_UPDATE", "false")
            .env("GLAB_SEND_TELEMETRY", "0")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .current_dir(&self.home)
            .output()
            .map_err(|e| format!("{}: {e}", self.program.display()))?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok(text)
    }
}

/// 給原版用的空 `HOME`，離開作用域時刪除。
struct TempHome(PathBuf);

impl TempHome {
    fn new() -> Result<TempHome, String> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("forge-help-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(TempHome(dir))
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 依 `PATH` 尋找固定版本的原版；版本不符就回傳錯誤。
pub fn find_original(tool: &str, command: NewCommand) -> Result<PathBuf, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    find_in(tool, &path, command)
}

pub fn find_in(tool: &str, path: &std::ffi::OsStr, command: NewCommand) -> Result<PathBuf, String> {
    let version = table::version(tool);
    let program = std::env::split_paths(path)
        .map(|d| d.join(tool))
        .find(|p| {
            // rush 的 shim 是指向 rush 的連結，不是原版。
            std::fs::canonicalize(p).is_ok_and(|real| real.file_name().is_some_and(|n| n == tool))
        })
        .ok_or_else(|| format!("{tool} {version} is not installed"))?;
    let home = TempHome::new()?;
    let original = Original {
        command,
        program,
        home: home.0.clone(),
    };
    let text = original.run(&["--version"])?;
    let program = original.program;
    let found = text.split_whitespace().find(|w| w.contains('.'));
    if found != Some(version) {
        return Err(format!(
            "{tool}: need {version}, {} is {}",
            program.display(),
            found.unwrap_or("unknown")
        ));
    }
    Ok(program)
}

fn group(item: &Item) -> String {
    match (item.kind.as_str(), item.command.split(' ').next()) {
        ("topic", _) => "_topics".into(),
        (_, Some(word)) if !word.is_empty() => word.into(),
        _ => "_root".into(),
    }
}

fn write_files(dir: &Path, files: BTreeMap<String, String>) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    for (name, text) in files {
        std::fs::write(dir.join(name), text).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 檔名與內容。
type Files = BTreeMap<String, String>;

/// 用原版重新產生 `help/<tool>/` 與 `inventory/<tool>/`，並逐項確認補充清單。
pub fn generate(tool: &str, command: NewCommand) -> Result<(), String> {
    let (help, lists) = collect(tool, command)?;
    write_files(&table::root().join("help").join(tool), help)?;
    write_files(&table::root().join("inventory").join(tool), lists)
}

/// 和 `generate` 做同樣的事但不寫檔，回傳已提交內容裡過期的檔案。
pub fn verify(tool: &str, command: NewCommand) -> Result<Vec<String>, String> {
    let (help, lists) = collect(tool, command)?;
    let mut stale = Vec::new();
    for (dir, fresh) in [("help", help), ("inventory", lists)] {
        for name in differences(&table::root().join(dir).join(tool), &fresh) {
            stale.push(format!("{dir}/{tool}/{name}"));
        }
    }
    Ok(stale)
}

/// `(help/ 的檔案, inventory/ 的檔案)`。
fn collect(tool: &str, command: NewCommand) -> Result<(Files, Files), String> {
    let version = table::version(tool);
    let program = find_original(tool, command)?;
    let home = TempHome::new()?;
    let original = Original {
        command,
        program,
        home: home.0.clone(),
    };
    let extra = supplement(tool)?;

    let mut pages: BTreeMap<String, String> = BTreeMap::new();
    let mut pending = vec![String::new()];
    pending.extend(extra.commands.iter().filter(|c| c.1).map(|c| c.0.clone()));
    while let Some(path) = pending.pop() {
        if pages.contains_key(&path) {
            continue;
        }
        let mut words: Vec<&str> = path.split_whitespace().collect();
        words.push("--help");
        let text: String = original
            .run(&words)?
            .lines()
            .map(|l| format!("{}\n", l.trim_end()))
            .collect();
        let page = parse(tool, &text);
        let prefix = join(tool, &path);
        if !page.usage.is_empty() && !page.usage.starts_with(&prefix) && !path.is_empty() {
            return Err(format!("{prefix}: the usage line is `{}`", page.usage));
        }
        pending.extend(page.commands.iter().map(|c| join(&path, c)));
        pages.insert(path, text);
    }

    for (command, word) in &extra.aliases {
        if command == "__complete" {
            continue;
        }
        let path = alias_path(command, word);
        let mut words: Vec<&str> = path.split_whitespace().collect();
        words.push("--help");
        let usage = parse(tool, &original.run(&words)?).usage;
        let want = join(tool, command);
        if !(usage == want || usage.starts_with(&format!("{want} "))) {
            return Err(format!(
                "alias {tool} {path}: usage is `{usage}`, not {want}"
            ));
        }
    }
    // `--help` 之後的參數只被解析，指令不會執行。
    let probe = |command: &str, flag: &str| -> Result<String, String> {
        let mut words: Vec<&str> = command.split_whitespace().collect();
        words.extend(["--help", flag]);
        Ok(original.run(&words)?.to_lowercase())
    };
    for f in &extra.flags {
        let text = probe(&f.command, &f.name)?;
        if text.contains("unknown flag") {
            return Err(format!("{tool} {}: no flag {}", f.command, f.name));
        }
        if text.contains("needs an argument") != (f.takes == "value") {
            return Err(format!("{tool} {} {}: not {}", f.command, f.name, f.takes));
        }
    }

    // 是否取值由原版決定：說明裡的佔位字不可靠。
    let mut items = derive(tool, &pages)?;
    for flag in items.iter_mut() {
        if flag.kind == "flag" && flag.takes.is_empty() {
            let text = probe(&flag.command, &flag.name)?;
            // gh 對缺值的 `--json` 不說缺值，改印欄位清單。
            flag.takes = if text.contains("needs an argument")
                || text.contains("comma-separated fields for `--json`")
            {
                "value".into()
            } else {
                "bool".into()
            };
        }
    }

    let mut help: BTreeMap<String, String> = BTreeMap::new();
    for (path, text) in &pages {
        let name = path.split(' ').next().filter(|w| !w.is_empty());
        let file = format!("{}.txt", name.unwrap_or("_root"));
        help.entry(file)
            .or_insert_with(|| format!("#version {tool} {version}"))
            .push_str(&format!("\n=== {}\n{}", join(tool, path), text.trim_end()));
    }
    for text in help.values_mut() {
        text.push('\n');
    }
    let mut lists: BTreeMap<String, String> = BTreeMap::new();
    for i in &items {
        lists
            .entry(format!("{}.tsv", group(i)))
            .or_default()
            .push_str(&table::line(i));
    }
    Ok((help, lists))
}

/// 已提交目錄和重新產生內容的差異：缺少、多出或內容不同的檔案。
pub fn differences(dir: &Path, fresh: &BTreeMap<String, String>) -> Vec<String> {
    let mut stale: BTreeSet<String> = fresh
        .iter()
        .filter(|(name, text)| std::fs::read_to_string(dir.join(name)).ok().as_ref() != Some(text))
        .map(|(name, _)| name.clone())
        .collect();
    for path in table::files(dir) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !fresh.contains_key(&name) {
            stale.insert(name);
        }
    }
    stale.into_iter().collect()
}
