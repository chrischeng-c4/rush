//! gcloud 指令覆蓋表共用模組（epic #391 階段 0）：只用標準函式庫。
//!
//! 產生器只讀固定版本 Google Cloud SDK 594.0.1 的檔案，不執行 SDK。
//! 覆蓋狀態由 `rush --agent-coverage`（直接呼叫 `gcloud::classify`）核對，不靠手寫清單。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const SDK_VERSION: &str = "594.0.1";
pub const SDK_TARBALL_SHA256: &str =
    "2e51f02d41d0d5f405e64f4db55f75dbc71de0c92ee4172c67a3d418427775a1";
pub const SDK_LICENSE: &str = "Apache-2.0";

/// 建立子程序的方式：測試傳 `common::command`，example 傳 `Command::new`。
pub type NewCommand = fn(&Path) -> Command;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FlagSpec {
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CommandEntry {
    pub track: String,
    pub command: String,
    pub impl_kind: String,
    pub has_hooks: bool,
    pub read_only: String,
    pub visibility: String,
    pub flags: Vec<FlagSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    pub track: String,
    pub command: String,
    pub status: String,
    pub route: String,
    pub example: String,
    pub supported_flags: usize,
    pub total_flags: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFiles {
    pub ga: String,
    pub beta: String,
    pub alpha: String,
    pub global_flags: String,
    pub metadata: String,
    pub license: String,
}

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/gcloud_suite")
}

// ---------------------------------------------------------------------------
// Pure-Rust SHA-256 (FIPS 180-4)
// ---------------------------------------------------------------------------

pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        let _ = write!(out, "{word:08x}");
    }
    out
}

// ---------------------------------------------------------------------------
// Minimal JSON parser for `data/cli/gcloud_completions.py`
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct TreeNode {
    commands: BTreeMap<String, TreeNode>,
    flags: BTreeMap<String, String>,
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, ch: u8) -> Result<(), String> {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&ch) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected '{}' at byte {}", ch as char, self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                if self.pos >= self.bytes.len() {
                    return Err("unterminated escape".into());
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        if self.pos + 4 > self.bytes.len() {
                            return Err("truncated unicode escape".into());
                        }
                        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                            .map_err(|e| e.to_string())?;
                        let code = u32::from_str_radix(hex, 16).map_err(|e| e.to_string())?;
                        self.pos += 4;
                        if let Some(c) = char::from_u32(code) {
                            out.push(c);
                        }
                    }
                    other => out.push(other as char),
                }
            } else if b < 0x80 {
                out.push(b as char);
            } else {
                // Multi-byte UTF-8 sequence.
                let start = self.pos - 1;
                while self.pos < self.bytes.len() && (self.bytes[self.pos] & 0xC0) == 0x80 {
                    self.pos += 1;
                }
                let s =
                    std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
                out.push_str(s);
            }
        }
        Err("unterminated string".into())
    }

    fn skip_value(&mut self) -> Result<(), String> {
        match self.peek() {
            Some(b'"') => {
                self.parse_string()?;
                Ok(())
            }
            Some(b'[') => {
                self.pos += 1;
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(format!("expected ',' or ']' at byte {}", self.pos)),
                    }
                }
            }
            Some(b'{') => {
                self.pos += 1;
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.parse_string()?;
                    self.expect(b':')?;
                    self.skip_value()?;
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(format!("expected ',' or '}}' at byte {}", self.pos)),
                    }
                }
            }
            Some(_) => {
                while self.pos < self.bytes.len() {
                    let b = self.bytes[self.pos];
                    if b.is_ascii_whitespace() || matches!(b, b',' | b'}' | b']') {
                        break;
                    }
                    self.pos += 1;
                }
                Ok(())
            }
            None => Err("unexpected EOF".into()),
        }
    }

    fn parse_flags(&mut self) -> Result<BTreeMap<String, String>, String> {
        self.expect(b'{')?;
        let mut flags = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(flags);
        }
        loop {
            let key = self.parse_string()?;
            self.expect(b':')?;
            let kind = match self.peek() {
                Some(b'"') => self.parse_string()?,
                Some(b'[') => {
                    self.skip_value()?;
                    "choices".to_string()
                }
                _ => {
                    self.skip_value()?;
                    "value".to_string()
                }
            };
            flags.insert(key, kind);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(flags);
                }
                _ => return Err(format!("expected ',' or '}}' in flags at {}", self.pos)),
            }
        }
    }

    fn parse_commands(&mut self) -> Result<BTreeMap<String, TreeNode>, String> {
        self.expect(b'{')?;
        let mut cmds = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(cmds);
        }
        loop {
            let key = self.parse_string()?;
            self.expect(b':')?;
            let node = self.parse_node()?;
            cmds.insert(key, node);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(cmds);
                }
                _ => return Err(format!("expected ',' or '}}' in commands at {}", self.pos)),
            }
        }
    }

    fn parse_node(&mut self) -> Result<TreeNode, String> {
        self.expect(b'{')?;
        let mut node = TreeNode {
            commands: BTreeMap::new(),
            flags: BTreeMap::new(),
        };
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(node);
        }
        loop {
            let key = self.parse_string()?;
            self.expect(b':')?;
            match key.as_str() {
                "commands" => node.commands = self.parse_commands()?,
                "flags" => node.flags = self.parse_flags()?,
                _ => self.skip_value()?,
            }
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(node);
                }
                _ => return Err(format!("expected ',' or '}}' in node at {}", self.pos)),
            }
        }
    }
}

fn parse_completions_tree(text: &str) -> Result<TreeNode, String> {
    let start = text
        .find('{')
        .ok_or_else(|| "gcloud_completions.py missing JSON object".to_string())?;
    let mut parser = JsonParser::new(&text[start..]);
    parser.parse_node()
}

// ---------------------------------------------------------------------------
// SDK `lib/surface/` metadata reader (YAML + `_partials` + Python)
// ---------------------------------------------------------------------------

/// `gcloud_main.py` 中的 `loader.AddModule` 別名對應。
const MODULE_ALIASES: &[(&[&str], &[&str])] = &[
    (&["container", "hub"], &["container", "fleet"]),
    (
        &["bigtable", "tables"],
        &["bigtable", "instances", "tables"],
    ),
    (&["compute", "migration"], &["migration", "vms"]),
];

fn resolve_surface_rel(parts: &[String]) -> PathBuf {
    let mut mapped: Vec<String> = parts.to_vec();
    for (src, dst) in MODULE_ALIASES {
        if mapped.len() >= src.len() && src.iter().zip(mapped.iter()).all(|(s, m)| *s == m.as_str())
        {
            let mut next: Vec<String> = dst.iter().map(|s| (*s).to_string()).collect();
            next.extend_from_slice(&mapped[src.len()..]);
            mapped = next;
            break;
        }
    }
    let mut rel = PathBuf::new();
    for p in mapped {
        rel.push(p.replace('-', "_"));
    }
    rel
}

#[derive(Debug, Clone)]
struct YamlDocMeta {
    /// `None` 或空陣列代表適用所有發行階段。
    tracks: Option<Vec<String>>,
    is_python: bool,
    read_only: Option<String>,
    command_type: Option<String>,
    has_hooks: bool,
}

fn strip_yaml_comment(s: &str) -> &str {
    s.split('#').next().unwrap_or(s).trim()
}

fn parse_yaml_docs(path: &Path) -> Vec<YamlDocMeta> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    if text.contains("_PARTIALS_: true") {
        let Some(parent) = path.parent() else {
            return Vec::new();
        };
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            return Vec::new();
        };
        let pdir = parent.join("_partials");
        let prefix = format!("_{stem}_");
        let mut partial_files: Vec<PathBuf> = std::fs::read_dir(&pdir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".yaml"))
            })
            .collect();
        partial_files.sort();
        let mut out = Vec::new();
        for pf in partial_files {
            out.extend(parse_yaml_docs(&pf));
        }
        return out;
    }

    // Split multi-document YAML on `---` lines.
    let mut raw_docs: Vec<Vec<&str>> = vec![Vec::new()];
    for line in text.lines() {
        if line.trim_end() == "---" {
            raw_docs.push(Vec::new());
        } else {
            raw_docs.last_mut().unwrap().push(line);
        }
    }

    let mut blocks: Vec<(usize, Vec<String>)> = Vec::new();
    for lines in raw_docs {
        let first_content = lines
            .iter()
            .copied()
            .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'));
        let Some(first) = first_content else {
            continue;
        };
        if first.starts_with("- ") || first == "-" {
            let mut cur: Vec<String> = Vec::new();
            for l in lines {
                if let Some(rest) = l.strip_prefix("- ") {
                    if !cur.is_empty() {
                        blocks.push((2, std::mem::take(&mut cur)));
                    }
                    cur.push(format!("  {rest}"));
                } else if l == "-" {
                    if !cur.is_empty() {
                        blocks.push((2, std::mem::take(&mut cur)));
                    }
                    cur.push(String::new());
                } else if !cur.is_empty()
                    || (!l.trim().is_empty() && !l.trim_start().starts_with('#'))
                {
                    cur.push(l.to_string());
                }
            }
            if !cur.is_empty() {
                blocks.push((2, cur));
            }
        } else {
            blocks.push((0, lines.into_iter().map(str::to_string).collect()));
        }
    }

    let mut docs = Vec::new();
    for (base_indent, blines) in blocks {
        let mut tracks: Option<Vec<String>> = None;
        let mut is_python = false;
        let mut read_only: Option<String> = None;
        let mut command_type: Option<String> = None;
        let mut has_hooks = false;
        let mut in_tracks = false;
        let mut in_hints = false;
        let mut hints_indent = 0usize;

        for l in &blines {
            let stripped = l.trim();
            if stripped.is_empty() || stripped.starts_with('#') {
                continue;
            }
            let indent = l.bytes().take_while(|b| *b == b' ').count();

            if in_tracks {
                if let Some(item) = stripped.strip_prefix("- ") {
                    if indent >= base_indent {
                        let v = strip_yaml_comment(item);
                        if !v.is_empty() {
                            tracks.get_or_insert_with(Vec::new).push(v.to_string());
                        }
                        continue;
                    }
                }
                in_tracks = false;
            }

            if in_hints {
                if indent > hints_indent {
                    if let Some(rest) = stripped.strip_prefix("read_only:") {
                        let val = strip_yaml_comment(rest);
                        if matches!(val, "true" | "false") {
                            read_only = Some(val.to_string());
                        }
                    }
                    continue;
                }
                in_hints = false;
            }

            if indent == base_indent {
                if let Some(rest) = stripped.strip_prefix("release_tracks:") {
                    let rest = strip_yaml_comment(rest);
                    if let Some(inner) = rest.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                        let list = inner
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect();
                        tracks = Some(list);
                    } else {
                        tracks = Some(Vec::new());
                        in_tracks = true;
                    }
                } else if let Some(rest) = stripped.strip_prefix("is_python_command:") {
                    is_python = strip_yaml_comment(rest) == "true";
                } else if stripped.starts_with("hints:") {
                    in_hints = true;
                    hints_indent = indent;
                } else if let Some(rest) = stripped.strip_prefix("command_type:") {
                    let val = strip_yaml_comment(rest);
                    if !val.is_empty() {
                        command_type = Some(val.to_string());
                    }
                }
            }

            if !is_python
                && [
                    "modify_request_hooks:",
                    "modify_response_hooks:",
                    "modify_method_hook:",
                    "custom_command_hook:",
                    "issue_request_hook:",
                    "processor:",
                    "python_hook:",
                ]
                .iter()
                .any(|k| stripped.contains(k))
            {
                has_hooks = true;
            }
        }

        docs.push(YamlDocMeta {
            tracks,
            is_python,
            read_only,
            command_type,
            has_hooks,
        });
    }
    docs
}

fn py_base_read_only(py_path: &Path) -> Option<&'static str> {
    let text = std::fs::read_to_string(py_path).ok()?;
    if text.contains("base.ListCommand") || text.contains("base.DescribeCommand") {
        Some("true")
    } else if text.contains("base.CreateCommand")
        || text.contains("base.DeleteCommand")
        || text.contains("base.UpdateCommand")
        || text.contains("base.RestoreCommand")
    {
        Some("false")
    } else {
        None
    }
}

fn decl_type_read_only(command_type: Option<&str>, leaf: &str) -> Option<&'static str> {
    match command_type {
        Some("LIST" | "DESCRIBE" | "GET_IAM_POLICY" | "WAIT") => return Some("true"),
        Some(
            "CREATE"
            | "DELETE"
            | "UPDATE"
            | "SET_IAM_POLICY"
            | "ADD_IAM_POLICY_BINDING"
            | "REMOVE_IAM_POLICY_BINDING"
            | "IMPORT",
        ) => return Some("false"),
        _ => {}
    }
    match leaf {
        "list" | "describe" | "get-iam-policy" | "wait" => Some("true"),
        "create"
        | "delete"
        | "update"
        | "set-iam-policy"
        | "add-iam-policy-binding"
        | "remove-iam-policy-binding"
        | "import" => Some("false"),
        _ => None,
    }
}

fn resolve_command_meta(
    surface: &Path,
    track_upper: &str,
    parts: &[String],
) -> Option<(String, bool, String)> {
    let rel = resolve_surface_rel(parts);
    let mut py_os = surface.join(&rel).into_os_string();
    py_os.push(".py");
    let py_path = PathBuf::from(py_os);
    let mut ym_os = surface.join(&rel).into_os_string();
    ym_os.push(".yaml");
    let ym_path = PathBuf::from(ym_os);

    let has_py = py_path.is_file();
    let has_ym = ym_path.is_file();
    if !has_py && !has_ym {
        return None;
    }

    let docs = if has_ym {
        parse_yaml_docs(&ym_path)
    } else {
        Vec::new()
    };
    let matched = docs.iter().find(|d| {
        d.tracks
            .as_ref()
            .is_none_or(|t| t.is_empty() || t.iter().any(|x| x == track_upper))
    });

    let leaf = parts.last().map(String::as_str).unwrap_or("");
    let (impl_kind, has_hooks, mut read_only) = if let Some(d) = matched {
        if d.is_python {
            ("python".to_string(), false, d.read_only.clone())
        } else {
            (
                "declarative".to_string(),
                d.has_hooks,
                d.read_only.clone().or_else(|| {
                    decl_type_read_only(d.command_type.as_deref(), leaf).map(str::to_string)
                }),
            )
        }
    } else {
        let unanimous: BTreeSet<&str> =
            docs.iter().filter_map(|d| d.read_only.as_deref()).collect();
        let ro = (unanimous.len() == 1).then(|| (*unanimous.iter().next().unwrap()).to_string());
        ("python".to_string(), false, ro)
    };

    if read_only.is_none() && impl_kind == "python" && has_py {
        read_only = py_base_read_only(&py_path).map(str::to_string);
    }

    Some((
        impl_kind,
        has_hooks,
        read_only.unwrap_or_else(|| "unknown".to_string()),
    ))
}

fn collect_tree_nodes(
    node: &TreeNode,
    path: &mut Vec<String>,
    groups: &mut BTreeSet<Vec<String>>,
    leaves: &mut BTreeMap<Vec<String>, Vec<FlagSpec>>,
) {
    if node.commands.is_empty() {
        if !path.is_empty() {
            let flags = node
                .flags
                .iter()
                .map(|(name, kind)| FlagSpec {
                    name: name.clone(),
                    kind: kind.clone(),
                })
                .collect();
            leaves.insert(path.clone(), flags);
        }
        return;
    }
    if !path.is_empty() {
        groups.insert(path.clone());
    }
    for (name, child) in &node.commands {
        if path.is_empty() && name == "topic" {
            continue;
        }
        path.push(name.clone());
        collect_tree_nodes(child, path, groups, leaves);
        path.pop();
    }
}

fn collect_hidden_commands(
    surface: &Path,
    dir: &Path,
    parts: &mut Vec<String>,
    pub_groups: &BTreeMap<&str, BTreeSet<Vec<String>>>,
    pub_leaves: &BTreeMap<&str, BTreeSet<Vec<String>>>,
    out: &mut BTreeMap<String, Vec<CommandEntry>>,
) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();

    let mut subdirs = Vec::new();
    let mut stems: BTreeSet<String> = BTreeSet::new();
    for p in entries {
        let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if fname.starts_with('_') {
            continue;
        }
        if p.is_dir() {
            subdirs.push((fname.to_string(), p));
        } else if let Some(stem) = fname.strip_suffix(".py") {
            stems.insert(stem.to_string());
        } else if let Some(stem) = fname.strip_suffix(".yaml") {
            stems.insert(stem.to_string());
        }
    }

    for stem in stems {
        let cli_leaf = stem.replace('_', "-");
        parts.push(cli_leaf);
        let skip = parts
            .first()
            .is_some_and(|w| matches!(w.as_str(), "topic" | "preview"));
        if !skip {
            let py_path = dir.join(format!("{stem}.py"));
            let ym_path = dir.join(format!("{stem}.yaml"));
            let removed = py_path.is_file()
                && std::fs::read_to_string(&py_path).is_ok_and(|t| t.contains("is_removed=True"));
            if !removed {
                let mut tracks_upper: BTreeSet<String> = BTreeSet::new();
                if ym_path.is_file() {
                    let docs = parse_yaml_docs(&ym_path);
                    let mut saw_any = false;
                    for d in &docs {
                        match &d.tracks {
                            None => {
                                tracks_upper.extend(
                                    ["GA", "BETA", "ALPHA"].into_iter().map(str::to_string),
                                );
                                saw_any = true;
                            }
                            Some(ts) if ts.is_empty() => {
                                tracks_upper.extend(
                                    ["GA", "BETA", "ALPHA"].into_iter().map(str::to_string),
                                );
                                saw_any = true;
                            }
                            Some(ts) => {
                                for t in ts {
                                    if matches!(t.as_str(), "GA" | "BETA" | "ALPHA") {
                                        tracks_upper.insert(t.clone());
                                        saw_any = true;
                                    }
                                }
                            }
                        }
                    }
                    if !saw_any && py_path.is_file() {
                        tracks_upper
                            .extend(["GA", "BETA", "ALPHA"].into_iter().map(str::to_string));
                    }
                } else if py_path.is_file() {
                    let pt = std::fs::read_to_string(&py_path).unwrap_or_default();
                    for tr in ["GA", "BETA", "ALPHA"] {
                        if pt.contains(&format!("ReleaseTrack.{tr}")) {
                            tracks_upper.insert(tr.to_string());
                        }
                    }
                    if tracks_upper.is_empty() {
                        tracks_upper
                            .extend(["GA", "BETA", "ALPHA"].into_iter().map(str::to_string));
                    }
                }

                let parent_path = &parts[..parts.len() - 1];
                for (track_lower, track_upper) in
                    [("ga", "GA"), ("beta", "BETA"), ("alpha", "ALPHA")]
                {
                    if !tracks_upper.contains(track_upper) {
                        continue;
                    }
                    let already_public = pub_leaves
                        .get(track_lower)
                        .is_some_and(|s| s.contains(parts.as_slice()));
                    let parent_is_public = parent_path.is_empty()
                        || pub_groups
                            .get(track_lower)
                            .is_some_and(|g| g.contains(parent_path));
                    if !already_public && parent_is_public {
                        if let Some((impl_kind, has_hooks, read_only)) =
                            resolve_command_meta(surface, track_upper, parts)
                        {
                            out.entry(track_lower.to_string())
                                .or_default()
                                .push(CommandEntry {
                                    track: track_lower.to_string(),
                                    command: parts.join(" "),
                                    impl_kind,
                                    has_hooks,
                                    read_only,
                                    visibility: "hidden".to_string(),
                                    flags: Vec::new(),
                                });
                        }
                    }
                }
            }
        }
        parts.pop();
    }

    for (dname, dpath) in subdirs {
        let cli_seg = dname.replace('_', "-");
        if parts.is_empty() && matches!(cli_seg.as_str(), "topic" | "preview") {
            continue;
        }
        parts.push(cli_seg);
        collect_hidden_commands(surface, &dpath, parts, pub_groups, pub_leaves, out);
        parts.pop();
    }
}

fn format_flags(flags: &[FlagSpec]) -> String {
    let mut out = String::new();
    for (i, f) in flags.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&f.name);
        out.push(':');
        out.push_str(&f.kind);
    }
    out
}

fn format_track_tsv(track: &str, entries: &[CommandEntry]) -> String {
    let mut out = format!(
        "# Generated from Google Cloud SDK {SDK_VERSION} (Apache-2.0); do not edit by hand.\n\
         # Regenerate: cargo run --example gcloud_coverage -- generate <sdk-root>\n\
         # track\tcommand\timpl\thooks\tread_only\tvisibility\tflags\n"
    );
    let _ = track;
    for e in entries {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            e.track,
            e.command,
            e.impl_kind,
            e.has_hooks,
            e.read_only,
            e.visibility,
            format_flags(&e.flags)
        );
    }
    out
}

pub fn generate_from_sdk(
    sdk_root: &Path,
    tarball_sha256: Option<&str>,
) -> Result<GeneratedFiles, String> {
    let version = std::fs::read_to_string(sdk_root.join("VERSION"))
        .map_err(|e| format!("read VERSION: {e}"))?;
    if version.trim() != SDK_VERSION {
        return Err(format!(
            "SDK version mismatch: expected {SDK_VERSION}, got {:?}",
            version.trim()
        ));
    }

    let sdk_license = std::fs::read_to_string(sdk_root.join("LICENSE"))
        .map_err(|e| format!("read LICENSE: {e}"))?;
    let comp_path = sdk_root.join("data/cli/gcloud_completions.py");
    let comp_bytes =
        std::fs::read(&comp_path).map_err(|e| format!("read gcloud_completions.py: {e}"))?;
    let comp_sha256 = sha256_hex(&comp_bytes);
    let comp_text =
        String::from_utf8(comp_bytes).map_err(|e| format!("gcloud_completions.py utf8: {e}"))?;
    let tree = parse_completions_tree(&comp_text)?;

    let surface = sdk_root.join("lib/surface");
    if !surface.is_dir() {
        return Err(format!("missing lib/surface under {}", sdk_root.display()));
    }

    let mut global_flags_tsv = format!(
        "# Generated from Google Cloud SDK {SDK_VERSION} (Apache-2.0); do not edit by hand.\n\
         # flag\tkind\n"
    );
    for (name, kind) in &tree.flags {
        let _ = writeln!(global_flags_tsv, "{name}\t{kind}");
    }

    let mut pub_groups: BTreeMap<&str, BTreeSet<Vec<String>>> = BTreeMap::new();
    let mut pub_leaves_map: BTreeMap<&str, BTreeMap<Vec<String>, Vec<FlagSpec>>> = BTreeMap::new();
    for tr in ["ga", "beta", "alpha"] {
        pub_groups.insert(tr, BTreeSet::new());
        pub_leaves_map.insert(tr, BTreeMap::new());
    }

    for (top, child) in &tree.commands {
        match top.as_str() {
            "preview" | "topic" => continue,
            "beta" => {
                let mut path = Vec::new();
                collect_tree_nodes(
                    child,
                    &mut path,
                    pub_groups.get_mut("beta").unwrap(),
                    pub_leaves_map.get_mut("beta").unwrap(),
                );
            }
            "alpha" => {
                let mut path = Vec::new();
                collect_tree_nodes(
                    child,
                    &mut path,
                    pub_groups.get_mut("alpha").unwrap(),
                    pub_leaves_map.get_mut("alpha").unwrap(),
                );
            }
            _ => {
                let mut path = vec![top.clone()];
                collect_tree_nodes(
                    child,
                    &mut path,
                    pub_groups.get_mut("ga").unwrap(),
                    pub_leaves_map.get_mut("ga").unwrap(),
                );
            }
        }
    }

    let mut pub_leaf_sets: BTreeMap<&str, BTreeSet<Vec<String>>> = BTreeMap::new();
    let mut by_track: BTreeMap<String, Vec<CommandEntry>> = BTreeMap::new();
    for (track_lower, track_upper) in [("ga", "GA"), ("beta", "BETA"), ("alpha", "ALPHA")] {
        let leaves = pub_leaves_map.get(track_lower).unwrap();
        let mut leaf_set = BTreeSet::new();
        let mut list = Vec::new();
        for (parts, flags) in leaves {
            let Some((impl_kind, has_hooks, read_only)) =
                resolve_command_meta(&surface, track_upper, parts)
            else {
                // Empty group directory without leaf command implementation.
                continue;
            };
            leaf_set.insert(parts.clone());
            list.push(CommandEntry {
                track: track_lower.to_string(),
                command: parts.join(" "),
                impl_kind,
                has_hooks,
                read_only,
                visibility: "public".to_string(),
                flags: flags.clone(),
            });
        }
        pub_leaf_sets.insert(track_lower, leaf_set);
        by_track.insert(track_lower.to_string(), list);
    }

    let mut hidden_parts = Vec::new();
    collect_hidden_commands(
        &surface,
        &surface,
        &mut hidden_parts,
        &pub_groups,
        &pub_leaf_sets,
        &mut by_track,
    );

    for list in by_track.values_mut() {
        list.sort_by(|a, b| a.command.cmp(&b.command));
        list.dedup_by(|a, b| a.command == b.command);
    }

    let ga_list = by_track.get("ga").unwrap();
    let beta_list = by_track.get("beta").unwrap();
    let alpha_list = by_track.get("alpha").unwrap();

    let ga = format_track_tsv("ga", ga_list);
    let beta = format_track_tsv("beta", beta_list);
    let alpha = format_track_tsv("alpha", alpha_list);

    let tarball_sha = tarball_sha256.unwrap_or(SDK_TARBALL_SHA256);
    let count_pub = |xs: &[CommandEntry]| xs.iter().filter(|e| e.visibility == "public").count();
    let count_hid = |xs: &[CommandEntry]| xs.iter().filter(|e| e.visibility == "hidden").count();
    let metadata = format!(
        "# Generated from Google Cloud SDK {SDK_VERSION} (Apache-2.0); do not edit by hand.\n\
         # key\tvalue\n\
         sdk_version\t{SDK_VERSION}\n\
         sdk_tarball_sha256\t{tarball_sha}\n\
         completions_sha256\t{comp_sha256}\n\
         license\t{SDK_LICENSE}\n\
         global_flags\t{}\n\
         ga_public\t{}\n\
         ga_hidden\t{}\n\
         beta_public\t{}\n\
         beta_hidden\t{}\n\
         alpha_public\t{}\n\
         alpha_hidden\t{}\n",
        tree.flags.len(),
        count_pub(ga_list),
        count_hid(ga_list),
        count_pub(beta_list),
        count_hid(beta_list),
        count_pub(alpha_list),
        count_hid(alpha_list),
    );

    let license = format!(
        "# Derived Data Attribution (Apache-2.0)\n\n\
         The inventory files in this directory (`ga.tsv`, `beta.tsv`, `alpha.tsv`,\n\
         `global_flags.tsv`, `metadata.tsv`) are generated statically by reading files from\n\
         Google Cloud SDK {SDK_VERSION} without executing the SDK.\n\n\
         - Source: Google Cloud SDK {SDK_VERSION} (macOS archive)\n\
         - Archive SHA-256: {tarball_sha}\n\
         - `data/cli/gcloud_completions.py` SHA-256: {comp_sha256}\n\
         - License: Apache License, Version 2.0 (Apache-2.0)\n\
         - Modifications: Extracted command paths, release tracks, implementation kind,\n\
           hook usage, read-only hints, and flag names/kinds into deterministic TSV tables.\n\n\
         ## Original Google Cloud SDK LICENSE\n\n\
         {}\n",
        sdk_license.trim_end()
    );

    Ok(GeneratedFiles {
        ga,
        beta,
        alpha,
        global_flags: global_flags_tsv,
        metadata,
        license,
    })
}

// ---------------------------------------------------------------------------
// TSV loaders & formatters
// ---------------------------------------------------------------------------

fn read_tsv_rows(path: &Path, expected_cols: usize) -> Result<Vec<Vec<String>>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut rows = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<String> = line.split('\t').map(str::to_string).collect();
        if cols.len() != expected_cols {
            return Err(format!(
                "{}:{}: expected {expected_cols} columns, got {}",
                path.display(),
                idx + 1,
                cols.len()
            ));
        }
        rows.push(cols);
    }
    Ok(rows)
}

pub fn load_metadata(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for row in read_tsv_rows(&dir.join("metadata.tsv"), 2)? {
        map.insert(row[0].clone(), row[1].clone());
    }
    Ok(map)
}

pub fn load_global_flags(dir: &Path) -> Result<Vec<FlagSpec>, String> {
    let mut out = Vec::new();
    for row in read_tsv_rows(&dir.join("global_flags.tsv"), 2)? {
        out.push(FlagSpec {
            name: row[0].clone(),
            kind: row[1].clone(),
        });
    }
    Ok(out)
}

fn parse_flags_col(col: &str) -> Result<Vec<FlagSpec>, String> {
    if col.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for item in col.split(',') {
        let Some((name, kind)) = item.split_once(':') else {
            return Err(format!("malformed flag spec: {item:?}"));
        };
        out.push(FlagSpec {
            name: name.to_string(),
            kind: kind.to_string(),
        });
    }
    Ok(out)
}

pub fn load_track(dir: &Path, track: &str) -> Result<Vec<CommandEntry>, String> {
    let mut out = Vec::new();
    for row in read_tsv_rows(&dir.join(format!("{track}.tsv")), 7)? {
        out.push(CommandEntry {
            track: row[0].clone(),
            command: row[1].clone(),
            impl_kind: row[2].clone(),
            has_hooks: row[3] == "true",
            read_only: row[4].clone(),
            visibility: row[5].clone(),
            flags: parse_flags_col(&row[6])?,
        });
    }
    Ok(out)
}

pub fn load_all_commands(dir: &Path) -> Result<Vec<CommandEntry>, String> {
    let mut out = Vec::new();
    for track in ["ga", "beta", "alpha"] {
        out.extend(load_track(dir, track)?);
    }
    Ok(out)
}

pub fn load_status(dir: &Path) -> Result<Vec<StatusEntry>, String> {
    let mut out = Vec::new();
    for row in read_tsv_rows(&dir.join("status.tsv"), 7)? {
        let supported_flags = row[5]
            .parse::<usize>()
            .map_err(|e| format!("bad supported_flags {:?}: {e}", row[5]))?;
        let total_flags = row[6]
            .parse::<usize>()
            .map_err(|e| format!("bad total_flags {:?}: {e}", row[6]))?;
        out.push(StatusEntry {
            track: row[0].clone(),
            command: row[1].clone(),
            status: row[2].clone(),
            route: row[3].clone(),
            example: row[4].clone(),
            supported_flags,
            total_flags,
        });
    }
    Ok(out)
}

pub fn format_status_tsv(entries: &[StatusEntry]) -> String {
    let mut out = format!(
        "# Generated from live `rush --agent-coverage` (`gcloud::classify`) against SDK {SDK_VERSION}.\n\
         # Regenerate: cargo run --example gcloud_coverage -- refresh\n\
         # track\tcommand\tstatus\troute\texample\tsupported_flags\ttotal_flags\n"
    );
    for e in entries {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            e.track, e.command, e.status, e.route, e.example, e.supported_flags, e.total_flags
        );
    }
    out
}

// ---------------------------------------------------------------------------
// Live classification via `rush --agent-coverage` (`gcloud::classify`)
// ---------------------------------------------------------------------------

/// 批次執行 `rush --agent-coverage`，完全不啟動外部程序、不連網，回傳每個呼叫的分類狀態。
fn classify_batch(
    rush_bin: &Path,
    new_cmd: NewCommand,
    invocations: &[String],
) -> Result<Vec<String>, String> {
    if invocations.is_empty() {
        return Ok(Vec::new());
    }
    const CHUNK: usize = 600;
    let chunks: Vec<&[String]> = invocations.chunks(CHUNK).collect();
    type BatchSlot = Option<Result<Vec<String>, String>>;
    let results: std::sync::Mutex<Vec<BatchSlot>> =
        std::sync::Mutex::new((0..chunks.len()).map(|_| None).collect());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = chunks.len().min(2);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(chunk) = chunks.get(i) else { return };
                let mut script = String::new();
                for (j, args) in chunk.iter().enumerate() {
                    if j > 0 {
                        script.push_str("; ");
                    }
                    script.push_str("gcloud ");
                    script.push_str(args);
                }
                let res = new_cmd(rush_bin)
                    .args(["--agent-coverage", &script])
                    .env("PATH", "")
                    .env("RUSH_TOOL_STRICT", "1")
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| format!("run {}: {e}", rush_bin.display()))
                    .and_then(|out| {
                        if !out.status.success() {
                            return Err(format!(
                                "rush --agent-coverage exited {:?}: {}",
                                out.status.code(),
                                String::from_utf8_lossy(&out.stderr)
                            ));
                        }
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        let mut batch_res = Vec::with_capacity(chunk.len());
                        for line in stdout.lines() {
                            if let Some(rest) = line.strip_prefix("cmd=gcloud\t") {
                                if let Some((_, status)) = rest.rsplit_once("\tstatus=") {
                                    batch_res.push(status.to_string());
                                }
                            }
                        }
                        if batch_res.len() != chunk.len() {
                            return Err(format!(
                                "coverage output count mismatch: sent {}, got {}",
                                chunk.len(),
                                batch_res.len()
                            ));
                        }
                        Ok(batch_res)
                    });
                results.lock().unwrap()[i] = Some(res);
            });
        }
    });
    let mut statuses = Vec::with_capacity(invocations.len());
    for slot in results.into_inner().unwrap() {
        statuses.extend(slot.unwrap()?);
    }
    Ok(statuses)
}

fn track_prefix(track: &str) -> &'static str {
    match track {
        "beta" => "beta ",
        "alpha" => "alpha ",
        _ => "",
    }
}

/// 依指令路徑與 SDK 參數清單產生通用探測形式（不含任何手寫支援清單）。
/// 排序由最接近「預設無額外旗標形式」開始，因此第一個通過者就是代表例子。
fn candidate_probes(cmd: &CommandEntry) -> Vec<(String, bool)> {
    let prefix = track_prefix(&cmd.track);
    let base = format!("{prefix}{}", cmd.command);
    let has_flag = |f: &str| cmd.flags.iter().any(|x| x.name == f);

    // (invocation_args_after_gcloud, is_default_without_forced_json)
    let mut probes: Vec<(String, bool)> = Vec::new();
    let mut push_unique = |s: String, is_default: bool| {
        if !probes.iter().any(|(p, _)| p == &s) {
            probes.push((s, is_default));
        }
    };

    // 1. Default forms (without forced `--format=json`).
    // Put `core/project` before `item` so property commands (`section/prop`) pick a real
    // property name while resource commands (whose `identifier()` rejects `/`) fall through to `item`.
    push_unique(base.clone(), true);
    push_unique(format!("{base} core/project"), true);
    push_unique(format!("{base} item"), true);
    push_unique(format!("{base} core/project val"), true);
    push_unique(format!("{base} gs://bucket/object"), true);

    // Required-style flags from the command's own SDK flag table.
    let mut req_flags: Vec<&str> = Vec::new();
    for (flag, sample) in [
        ("--location", "--location=us-central1"),
        ("--cluster", "--cluster=c"),
        ("--key-file", "--key-file=key.json"),
        ("--new-name", "--new-name=renamed"),
    ] {
        if has_flag(flag) {
            req_flags.push(sample);
        }
    }
    for rf in &req_flags {
        push_unique(format!("{base} {rf}"), true);
        push_unique(format!("{base} item {rf}"), true);
    }

    // 2. `--format=json` forms (still valid partial support, not default format).
    push_unique(format!("{base} --format=json"), false);
    push_unique(format!("{base} item --format=json"), false);
    push_unique(format!("{base} gs://bucket/object --format=json"), false);
    for rf in &req_flags {
        push_unique(format!("{base} {rf} --format=json"), false);
        push_unique(format!("{base} item {rf} --format=json"), false);
    }
    probes
}

fn flag_probe_samples(flag: &FlagSpec) -> Vec<String> {
    if flag.kind == "bool" {
        return vec![flag.name.clone()];
    }
    let vals: &[&str] = match flag.name.as_str() {
        "--format" => &["json", "yaml", "'value(name)'"],
        "--limit" | "--page-size" => &["1"],
        "--filter" => &["name=a"],
        "--sort-by" => &["name"],
        "--flatten" => &["'networkInterfaces[]'"],
        "--order" => &["asc", "desc"],
        "--freshness" => &["1d"],
        "--zones" | "--zone" => &["us-central1-a"],
        "--regions" | "--region" | "--location" => &["us-central1"],
        "--project" | "--billing-project" => &["demo-proj"],
        "--account" => &["bot@example.invalid"],
        "--configuration" => &["default"],
        "--cluster" => &["c"],
        "--verbosity" => &["warning"],
        _ => &["x"],
    };
    vals.iter().map(|v| format!("{}={v}", flag.name)).collect()
}

pub fn classify_all(
    rush_bin: &Path,
    new_cmd: NewCommand,
    commands: &[CommandEntry],
    global_flags: &[FlagSpec],
) -> Result<Vec<StatusEntry>, String> {
    // Pass 1: probe every command's candidate forms in batched `--agent-coverage` calls.
    let mut all_probes: Vec<String> = Vec::new();
    let mut probe_ranges: Vec<(usize, Vec<(String, bool)>)> = Vec::with_capacity(commands.len());
    for cmd in commands {
        let start = all_probes.len();
        let probes = candidate_probes(cmd);
        for (p, _) in &probes {
            all_probes.push(p.clone());
        }
        probe_ranges.push((start, probes));
    }
    let probe_statuses = classify_batch(rush_bin, new_cmd, &all_probes)?;

    // Collect accepted forms for each supported command so Pass 2 can test every flag.
    struct SupportedInfo {
        idx: usize,
        route: String,
        example: String,
        accepts_default: bool,
        accepted_bases: Vec<String>,
        unique_flags: Vec<FlagSpec>,
    }

    let mut results: Vec<StatusEntry> = Vec::with_capacity(commands.len());
    let mut supported_list: Vec<SupportedInfo> = Vec::new();

    for (idx, (cmd, (start, probes))) in commands.iter().zip(probe_ranges).enumerate() {
        // Compute deduplicated union of command flags + global flags.
        let mut flag_map: BTreeMap<String, String> = BTreeMap::new();
        for f in global_flags {
            flag_map.insert(f.name.clone(), f.kind.clone());
        }
        for f in &cmd.flags {
            flag_map.insert(f.name.clone(), f.kind.clone());
        }
        let unique_flags: Vec<FlagSpec> = flag_map
            .into_iter()
            .map(|(name, kind)| FlagSpec { name, kind })
            .collect();
        let total_flags = unique_flags.len();

        let mut accepted_bases: Vec<(String, String, bool)> = Vec::new();
        for (offset, (args, is_default)) in probes.into_iter().enumerate() {
            let st = &probe_statuses[start + offset];
            if st != "external" {
                accepted_bases.push((args, st.clone(), is_default));
            }
        }

        if accepted_bases.is_empty() {
            results.push(StatusEntry {
                track: cmd.track.clone(),
                command: cmd.command.clone(),
                status: "unsupported".to_string(),
                route: "-".to_string(),
                example: String::new(),
                supported_flags: 0,
                total_flags,
            });
        } else {
            let accepts_default = accepted_bases.iter().any(|(_, _, d)| *d);
            let (example, route, _) = accepted_bases[0].clone();
            let bases: Vec<String> = accepted_bases.into_iter().map(|(a, _, _)| a).collect();
            results.push(StatusEntry {
                track: cmd.track.clone(),
                command: cmd.command.clone(),
                status: "partial".to_string(),
                route: route.clone(),
                example: example.clone(),
                supported_flags: 0,
                total_flags,
            });
            supported_list.push(SupportedInfo {
                idx,
                route,
                example,
                accepts_default,
                accepted_bases: bases,
                unique_flags,
            });
        }
    }

    // Pass 2: for every command Rush accepts, probe every command flag + global flag.
    let mut flag_probes: Vec<String> = Vec::new();
    // (supported_list_idx, flag_idx, start_offset, count)
    let mut flag_spans: Vec<(usize, usize, usize, usize)> = Vec::new();

    for (s_idx, info) in supported_list.iter().enumerate() {
        let cmd_path = &commands[info.idx].command;
        // Include `--long` context for flags like `--readable-sizes` that combine with `--long`.
        let mut bases = info.accepted_bases.clone();
        if cmd_path == "storage ls" {
            let with_long = format!(
                "{}gs://bucket/object --long",
                track_prefix(&commands[info.idx].track)
            );
            bases.push(format!("{cmd_path} {with_long}"));
        }
        for (f_idx, flag) in info.unique_flags.iter().enumerate() {
            let start = flag_probes.len();
            let samples = flag_probe_samples(flag);
            for base in &bases {
                // Skip if base already contains the same flag (we already know that flag works!).
                if base.contains(&format!("{}=", flag.name))
                    || base.split_whitespace().any(|w| w == flag.name)
                {
                    flag_probes.push(base.clone());
                    continue;
                }
                for sample in &samples {
                    flag_probes.push(format!("{base} {sample}"));
                }
            }
            flag_spans.push((s_idx, f_idx, start, flag_probes.len() - start));
        }
    }

    let flag_statuses = classify_batch(rush_bin, new_cmd, &flag_probes)?;
    let mut supported_counts = vec![0usize; supported_list.len()];
    for (s_idx, _f_idx, start, len) in flag_spans {
        if flag_statuses[start..start + len]
            .iter()
            .any(|st| st != "external")
        {
            supported_counts[s_idx] += 1;
        }
    }

    for (s_idx, info) in supported_list.into_iter().enumerate() {
        let sup = supported_counts[s_idx];
        let total = info.unique_flags.len();
        let status = if info.accepts_default && sup == total {
            "native"
        } else {
            "partial"
        };
        let slot = &mut results[info.idx];
        slot.status = status.to_string();
        slot.route = info.route;
        slot.example = info.example;
        slot.supported_flags = sup;
        slot.total_flags = total;
    }

    Ok(results)
}

pub fn verify_status(
    rush_bin: &Path,
    new_cmd: NewCommand,
    commands: &[CommandEntry],
    global_flags: &[FlagSpec],
    claimed: &[StatusEntry],
) -> Result<(), Vec<String>> {
    let live = match classify_all(rush_bin, new_cmd, commands, global_flags) {
        Ok(v) => v,
        Err(e) => return Err(vec![e]),
    };

    let mut errors = Vec::new();
    let live_map: BTreeMap<(&str, &str), &StatusEntry> = live
        .iter()
        .map(|s| ((s.track.as_str(), s.command.as_str()), s))
        .collect();
    let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();

    for c in claimed {
        let key = (c.track.as_str(), c.command.as_str());
        if !seen.insert(key) {
            errors.push(format!("duplicate status row: {} {}", c.track, c.command));
            continue;
        }
        let Some(actual) = live_map.get(&key) else {
            errors.push(format!(
                "status row not in inventory: {} {}",
                c.track, c.command
            ));
            continue;
        };
        if !matches!(c.status.as_str(), "native" | "partial" | "unsupported") {
            errors.push(format!(
                "{} {}: invalid status {:?}",
                c.track, c.command, c.status
            ));
            continue;
        }
        if c.status != actual.status {
            errors.push(format!(
                "{} {}: claimed `{}` but rush gcloud::classify reports `{}` (route={}, flags={}/{})",
                c.track,
                c.command,
                c.status,
                actual.status,
                actual.route,
                actual.supported_flags,
                actual.total_flags
            ));
        } else if c.route != actual.route
            || c.supported_flags != actual.supported_flags
            || c.total_flags != actual.total_flags
        {
            errors.push(format!(
                "{} {}: claimed route={} flags={}/{}, actual route={} flags={}/{}",
                c.track,
                c.command,
                c.route,
                c.supported_flags,
                c.total_flags,
                actual.route,
                actual.supported_flags,
                actual.total_flags
            ));
        } else if c.status != "unsupported" && c.example.is_empty() {
            errors.push(format!(
                "{} {}: claimed `{}` without a runnable example",
                c.track, c.command, c.status
            ));
        }
    }

    for (key, actual) in &live_map {
        if !seen.contains(key) {
            errors.push(format!(
                "missing status row for {} {} (actual={})",
                key.0, key.1, actual.status
            ));
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

// ---------------------------------------------------------------------------
// Human-readable report & data size measurements
// ---------------------------------------------------------------------------

pub fn report(dir: &Path, live_status: &[StatusEntry]) -> Result<String, String> {
    let meta = load_metadata(dir)?;
    let globals = load_global_flags(dir)?;
    let status_map: BTreeMap<(&str, &str), &StatusEntry> = live_status
        .iter()
        .map(|s| ((s.track.as_str(), s.command.as_str()), s))
        .collect();

    let mut out = String::new();
    let _ = writeln!(
        out,
        "gcloud SDK {} (sha256 {}, {})",
        meta.get("sdk_version")
            .map(String::as_str)
            .unwrap_or(SDK_VERSION),
        meta.get("sdk_tarball_sha256")
            .map(String::as_str)
            .unwrap_or(SDK_TARBALL_SHA256),
        meta.get("license")
            .map(String::as_str)
            .unwrap_or(SDK_LICENSE)
    );
    let _ = writeln!(
        out,
        "{:<10}{:>7}{:>8}{:>8}{:>12}{:>7}{:>8}{:>12}",
        "track", "public", "hidden", "python", "declarative", "hooks", "partial", "unsupported"
    );

    let mut total_native = 0usize;
    let mut total_partial = 0usize;
    let mut total_unsupported = 0usize;
    for track in ["ga", "beta", "alpha"] {
        let cmds = load_track(dir, track)?;
        let pub_cmds: Vec<&CommandEntry> =
            cmds.iter().filter(|c| c.visibility == "public").collect();
        let hid = cmds.len() - pub_cmds.len();
        let py = pub_cmds.iter().filter(|c| c.impl_kind == "python").count();
        let decl = pub_cmds
            .iter()
            .filter(|c| c.impl_kind == "declarative")
            .count();
        let hooks = pub_cmds.iter().filter(|c| c.has_hooks).count();

        let mut nat = 0usize;
        let mut part = 0usize;
        let mut unsup = 0usize;
        for c in &cmds {
            match status_map
                .get(&(c.track.as_str(), c.command.as_str()))
                .map(|s| s.status.as_str())
            {
                Some("native") => nat += 1,
                Some("partial") => part += 1,
                _ => unsup += 1,
            }
        }
        total_native += nat;
        total_partial += part;
        total_unsupported += unsup;

        let _ = writeln!(
            out,
            "{track:<10}{:>7}{hid:>8}{py:>8}{decl:>12}{hooks:>7}{part:>8}{unsup:>12}",
            pub_cmds.len()
        );
    }

    let _ = writeln!(
        out,
        "\noverall: native={total_native}, partial={total_partial}, unsupported={total_unsupported}, global_flags={}",
        globals.len()
    );
    let _ = writeln!(out, "\ndata files (not embedded in rush binary):");
    let mut total_bytes = 0u64;
    for name in [
        "ga.tsv",
        "beta.tsv",
        "alpha.tsv",
        "global_flags.tsv",
        "status.tsv",
        "metadata.tsv",
        "LICENSE",
    ] {
        let path = dir.join(name);
        if let Ok(m) = std::fs::metadata(&path) {
            total_bytes += m.len();
            let _ = writeln!(out, "  {name:<18}{:>10} bytes", m.len());
        }
    }
    let _ = writeln!(out, "  {:<18}{:>10} bytes", "total", total_bytes);
    Ok(out)
}
