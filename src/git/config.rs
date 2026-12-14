//! Pure-Rust Git configuration parser, environment guard, and `.gitattributes` detector.
//!
//! Parses global + repository `.git/config` files and conservatively triggers
//! transparent fallback to real `git` whenever an unproven or external-hook
//! setting is detected (`include`/`includeIf`, `core.fsmonitor`, `diff.external`,
//! `log.showSignature=true`, `core.quotePath=false`, unknown `GIT_*` env vars,
//! risky `.gitattributes`, etc.).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Environment lookup view over process env + shell exported vars + per-command temp vars.
pub struct EnvView<'a> {
    pub exported: &'a [(String, String)],
    pub temp: &'a [(String, String)],
}

impl<'a> EnvView<'a> {
    pub fn get(&self, key: &str) -> Option<String> {
        if let Some((_, v)) = self.temp.iter().rev().find(|(k, _)| k == key) {
            return Some(v.clone());
        }
        if let Some((_, v)) = self.exported.iter().rev().find(|(k, _)| k == key) {
            return Some(v.clone());
        }
        std::env::var(key).ok()
    }

    pub fn has_unknown_git_env(&self) -> bool {
        let is_known = |k: &str| -> bool {
            matches!(
                k,
                "GIT_CONFIG_GLOBAL"
                    | "GIT_CONFIG_SYSTEM"
                    | "GIT_CONFIG_NOSYSTEM"
                    | "GIT_PAGER"
                    | "GIT_EDITOR"
                    | "GIT_SEQUENCE_EDITOR"
                    | "GIT_MERGE_AUTOEDIT"
                    | "GIT_SSH"
                    | "GIT_SSH_COMMAND"
                    | "GIT_ASKPASS"
                    | "GIT_TERMINAL_PROMPT"
                    | "GIT_OPTIONAL_LOCKS"
                    | "GIT_AUTHOR_NAME"
                    | "GIT_AUTHOR_EMAIL"
                    | "GIT_AUTHOR_DATE"
                    | "GIT_COMMITTER_NAME"
                    | "GIT_COMMITTER_EMAIL"
                    | "GIT_COMMITTER_DATE"
            )
        };
        for (k, _) in self.temp {
            if k.starts_with("GIT_") && !is_known(k) {
                return true;
            }
        }
        for (k, _) in self.exported {
            if k.starts_with("GIT_") && !is_known(k) {
                return true;
            }
        }
        for (k, _) in std::env::vars() {
            if k.starts_with("GIT_") && !is_known(&k) {
                return true;
            }
        }
        false
    }

    pub fn is_utf8_locale(&self) -> bool {
        let loc = self
            .get("LC_ALL")
            .filter(|s| !s.is_empty())
            .or_else(|| self.get("LC_CTYPE").filter(|s| !s.is_empty()))
            .or_else(|| self.get("LANG").filter(|s| !s.is_empty()))
            .unwrap_or_default();
        let up = loc.to_ascii_uppercase();
        up.contains("UTF-8") || up.contains("UTF8")
    }
}

#[derive(Debug, Default)]
pub struct GitConfig {
    /// Flattened keys: `section.key` or `section.subsection.key` (section & key lowercase).
    pub entries: HashMap<String, String>,
    /// Immediate-fallback flags for global hazards.
    pub has_include: bool,
    pub has_fsmonitor: bool,
    pub has_diff_external: bool,
    pub log_show_signature: bool,
    pub quote_path_false: bool,
    pub has_unsupported_extensions: bool,
    /// Per-subsystem config presence flags (conservative fallback).
    pub has_diff_config: bool,
    pub has_status_config: bool,
    pub has_log_config: bool,
    pub has_grep_config: bool,
    pub has_branch_sort: bool,
    pub has_hooks_path: bool,
    pub commit_gpgsign: bool,
    pub tag_gpgsign: bool,
    pub has_commit_template: bool,
    pub has_filter_config: bool,
    pub user_use_config_only: bool,
    pub log_all_ref_updates: Option<bool>,
    pub bare: bool,
    pub file_mode: bool,
    pub has_crlf_config: bool,
    pub has_excludes_file: bool,
    pub has_attributes_file: bool,
    pub has_core_abbrev: bool,
    pub color_always_all: bool,
    pub color_always_diff: bool,
    pub color_always_status: bool,
    pub color_always_branch: bool,
    pub color_always_grep: bool,
    pub color_always_log: bool,
}

impl GitConfig {
    /// Load system, global, and repository config files in Git's precedence order.
    /// Returns `None` if an unreadable config file or immediate-fallback directive is found.
    pub fn load(common_dir: &Path, env: &EnvView) -> Option<Self> {
        let mut cfg = GitConfig {
            file_mode: true,
            ..Default::default()
        };

        // 1. System config
        let no_system = env
            .get("GIT_CONFIG_NOSYSTEM")
            .map(|v| parse_bool(&v).unwrap_or(!v.is_empty()))
            .unwrap_or(false);
        if !no_system {
            if let Some(sys_path) = env.get("GIT_CONFIG_SYSTEM") {
                if !sys_path.is_empty() && sys_path != "/dev/null" {
                    cfg.parse_file(Path::new(&sys_path))?;
                }
            } else {
                let etc = Path::new("/etc/gitconfig");
                if etc.exists() {
                    cfg.parse_file(etc)?;
                }
            }
        }

        // 2. Global config
        if let Some(global_path) = env.get("GIT_CONFIG_GLOBAL") {
            if !global_path.is_empty() && global_path != "/dev/null" {
                cfg.parse_file(Path::new(&global_path))?;
            }
        } else {
            let xdg = env
                .get("XDG_CONFIG_HOME")
                .filter(|s| !s.is_empty())
                .map(|d| PathBuf::from(d).join("git/config"))
                .or_else(|| {
                    env.get("HOME")
                        .filter(|s| !s.is_empty())
                        .map(|h| PathBuf::from(h).join(".config/git/config"))
                });
            if let Some(p) = xdg {
                cfg.parse_optional_file(&p)?;
            }
            if let Some(home) = env.get("HOME").filter(|s| !s.is_empty()) {
                let p = PathBuf::from(home).join(".gitconfig");
                cfg.parse_optional_file(&p)?;
            }
        }

        // 3. Repository config
        let repo_cfg = common_dir.join("config");
        cfg.parse_optional_file(&repo_cfg)?;

        cfg.finalize();

        if cfg.has_include
            || cfg.has_fsmonitor
            || cfg.has_diff_external
            || cfg.log_show_signature
            || cfg.quote_path_false
            || cfg.has_unsupported_extensions
        {
            return None;
        }

        Some(cfg)
    }

    fn parse_optional_file(&mut self, path: &Path) -> Option<()> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let text = std::str::from_utf8(&bytes).ok()?;
                self.parse_str(text)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(()),
            // Permission denied or unreadable config -> fall back to real git.
            Err(_) => None,
        }
    }

    fn parse_file(&mut self, path: &Path) -> Option<()> {
        let bytes = std::fs::read(path).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        self.parse_str(text)
    }

    fn parse_str(&mut self, input: &str) -> Option<()> {
        let mut section = String::new();
        let mut subsection: Option<String> = None;
        let bytes = input.as_bytes();
        let mut pos = 0;

        while pos < bytes.len() {
            // Skip leading whitespace and blank lines
            while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
            // Comment line
            if matches!(bytes[pos], b'#' | b';') {
                while pos < bytes.len() && bytes[pos] != b'\n' {
                    pos += 1;
                }
                continue;
            }
            // Section header
            if bytes[pos] == b'[' {
                pos += 1;
                let sec_start = pos;
                while pos < bytes.len()
                    && (bytes[pos].is_ascii_alphanumeric()
                        || bytes[pos] == b'-'
                        || bytes[pos] == b'.')
                {
                    pos += 1;
                }
                section = std::str::from_utf8(&bytes[sec_start..pos])
                    .ok()?
                    .to_ascii_lowercase();
                subsection = None;

                while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
                    pos += 1;
                }
                if pos < bytes.len() && bytes[pos] == b'"' {
                    pos += 1;
                    let mut sub = String::new();
                    while pos < bytes.len() && bytes[pos] != b'"' {
                        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                            pos += 1;
                            sub.push(bytes[pos] as char);
                        } else {
                            sub.push(bytes[pos] as char);
                        }
                        pos += 1;
                    }
                    if pos >= bytes.len() || bytes[pos] != b'"' {
                        return None;
                    }
                    pos += 1;
                    subsection = Some(sub);
                }
                while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
                    pos += 1;
                }
                if pos >= bytes.len() || bytes[pos] != b']' {
                    return None;
                }
                pos += 1;

                if section == "include" || section == "includeif" {
                    self.has_include = true;
                    return Some(());
                }
                if section == "diff" && subsection.is_some() {
                    self.has_diff_config = true;
                }
                continue;
            }

            // Key [= value]
            if section.is_empty() {
                return None;
            }
            let key_start = pos;
            while pos < bytes.len()
                && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'-')
            {
                pos += 1;
            }
            if pos == key_start {
                return None;
            }
            let key = std::str::from_utf8(&bytes[key_start..pos])
                .ok()?
                .to_ascii_lowercase();

            while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
                pos += 1;
            }

            let val = if pos < bytes.len() && bytes[pos] == b'=' {
                pos += 1;
                parse_value(bytes, &mut pos)?
            } else if pos >= bytes.len() || matches!(bytes[pos], b'\n' | b'\r' | b'#' | b';') {
                while pos < bytes.len() && bytes[pos] != b'\n' {
                    pos += 1;
                }
                "true".to_string()
            } else {
                return None;
            };

            let full_key = match &subsection {
                Some(sub) => format!("{section}.{sub}.{key}"),
                None => format!("{section}.{key}"),
            };
            self.entries.insert(full_key, val);
        }

        Some(())
    }

    fn finalize(&mut self) {
        if let Some(v) = self.entries.get("core.fsmonitor") {
            let trimmed = v.trim();
            if !trimmed.is_empty() && parse_bool(trimmed) != Some(false) {
                self.has_fsmonitor = true;
            }
        }
        if let Some(v) = self.entries.get("diff.external") {
            if !v.trim().is_empty() {
                self.has_diff_external = true;
            }
        }
        if let Some(v) = self.entries.get("log.showsignature") {
            if parse_bool(v) == Some(true) {
                self.log_show_signature = true;
            }
        }
        if let Some(v) = self.entries.get("core.quotepath") {
            if parse_bool(v) == Some(false) {
                self.quote_path_false = true;
            }
        }
        if let Some(v) = self.entries.get("core.hookspath") {
            if !v.trim().is_empty() {
                self.has_hooks_path = true;
            }
        }
        if let Some(v) = self.entries.get("commit.gpgsign") {
            if parse_bool(v) == Some(true) {
                self.commit_gpgsign = true;
            }
        }
        if let Some(v) = self.entries.get("tag.gpgsign") {
            if parse_bool(v) == Some(true) {
                self.tag_gpgsign = true;
            }
        }
        if let Some(v) = self.entries.get("commit.template") {
            if !v.trim().is_empty() {
                self.has_commit_template = true;
            }
        }
        if let Some(v) = self.entries.get("user.useconfigonly") {
            if parse_bool(v) == Some(true) {
                self.user_use_config_only = true;
            }
        }
        if let Some(v) = self.entries.get("core.logallrefupdates") {
            let low = v.trim().to_ascii_lowercase();
            if low == "always" {
                self.log_all_ref_updates = Some(true);
            } else {
                self.log_all_ref_updates = parse_bool(v);
            }
        }
        if let Some(v) = self.entries.get("core.bare") {
            self.bare = parse_bool(v).unwrap_or(false);
        }
        if let Some(v) = self.entries.get("core.filemode") {
            self.file_mode = parse_bool(v).unwrap_or(true);
        }
        if let Some(v) = self.entries.get("core.autocrlf") {
            let low = v.trim().to_ascii_lowercase();
            if low == "true" || low == "input" {
                self.has_crlf_config = true;
            }
        }
        if self.entries.contains_key("core.eol") || self.entries.contains_key("core.safecrlf") {
            self.has_crlf_config = true;
        }
        if let Some(v) = self.entries.get("core.excludesfile") {
            if !v.trim().is_empty() {
                self.has_excludes_file = true;
            }
        }
        if let Some(v) = self.entries.get("core.attributesfile") {
            if !v.trim().is_empty() {
                self.has_attributes_file = true;
            }
        }
        if let Some(v) = self.entries.get("core.abbrev") {
            if !v.trim().is_empty() && v.trim() != "auto" {
                self.has_core_abbrev = true;
            }
        }
        if let Some(v) = self.entries.get("core.repositoryformatversion") {
            if let Ok(ver) = v.trim().parse::<u32>() {
                if ver > 1 {
                    self.has_unsupported_extensions = true;
                }
            }
        }
        if let Some(v) = self.entries.get("extensions.objectformat") {
            if !v.trim().eq_ignore_ascii_case("sha1") {
                self.has_unsupported_extensions = true;
            }
        }
        if let Some(v) = self.entries.get("extensions.worktreeconfig") {
            if parse_bool(v) == Some(true) {
                self.has_unsupported_extensions = true;
            }
        }
        if self.entries.contains_key("extensions.partialclone")
            || self.entries.contains_key("extensions.preciousobjects")
            || self.entries.contains_key("extensions.refstorage")
        {
            self.has_unsupported_extensions = true;
        }

        let is_always = |k: &str| {
            self.entries
                .get(k)
                .map(|v| v.trim().eq_ignore_ascii_case("always"))
                .unwrap_or(false)
        };
        self.color_always_all = is_always("color.ui");
        self.color_always_diff = self.color_always_all || is_always("color.diff");
        self.color_always_status = self.color_always_all || is_always("color.status");
        self.color_always_branch = self.color_always_all || is_always("color.branch");
        self.color_always_grep = self.color_always_all || is_always("color.grep");
        self.color_always_log = self.color_always_all || is_always("color.log");

        for (k, v) in &self.entries {
            if k.starts_with("diff.") {
                self.has_diff_config = true;
            } else if k.starts_with("filter.") {
                self.has_filter_config = true;
            } else if k.starts_with("status.") {
                self.has_status_config = true;
            } else if k.starts_with("grep.") {
                self.has_grep_config = true;
            } else if k == "branch.sort" {
                self.has_branch_sort = true;
            } else if k == "format.pretty"
                || k == "log.date"
                || k == "log.abbrevcommit"
                || k == "log.follow"
                || k == "log.mailmap"
            {
                self.has_log_config = true;
            } else if k == "log.decorate" {
                let low = v.trim().to_ascii_lowercase();
                if !low.is_empty() && low != "auto" && low != "no" && low != "false" {
                    self.has_log_config = true;
                }
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(|s| s.as_str())
    }
}

fn parse_value(bytes: &[u8], pos: &mut usize) -> Option<String> {
    let mut out = String::new();
    let mut in_quote = false;
    // Skip leading spaces/tabs after '='
    while *pos < bytes.len() && matches!(bytes[*pos], b' ' | b'\t') {
        *pos += 1;
    }
    let mut trailing_ws = 0usize;
    while *pos < bytes.len() {
        let b = bytes[*pos];
        if !in_quote {
            if b == b'\n' {
                *pos += 1;
                break;
            }
            if b == b'\r' {
                *pos += 1;
                continue;
            }
            if b == b'#' || b == b';' {
                while *pos < bytes.len() && bytes[*pos] != b'\n' {
                    *pos += 1;
                }
                break;
            }
            if b == b'"' {
                in_quote = true;
                trailing_ws = 0;
                *pos += 1;
                continue;
            }
            if b == b'\\' {
                if *pos + 1 < bytes.len() && bytes[*pos + 1] == b'\n' {
                    *pos += 2;
                    continue;
                }
                if *pos + 2 < bytes.len() && bytes[*pos + 1] == b'\r' && bytes[*pos + 2] == b'\n' {
                    *pos += 3;
                    continue;
                }
                if *pos + 1 < bytes.len() {
                    *pos += 1;
                    out.push(unescape_char(bytes[*pos])?);
                    trailing_ws = 0;
                    *pos += 1;
                    continue;
                }
                return None;
            }
            if b == b' ' || b == b'\t' {
                out.push(b as char);
                trailing_ws += 1;
            } else {
                out.push(b as char);
                trailing_ws = 0;
            }
            *pos += 1;
        } else {
            if b == b'"' {
                in_quote = false;
                *pos += 1;
                continue;
            }
            if b == b'\\' {
                if *pos + 1 < bytes.len() && bytes[*pos + 1] == b'\n' {
                    *pos += 2;
                    continue;
                }
                if *pos + 2 < bytes.len() && bytes[*pos + 1] == b'\r' && bytes[*pos + 2] == b'\n' {
                    *pos += 3;
                    continue;
                }
                if *pos + 1 < bytes.len() {
                    *pos += 1;
                    out.push(unescape_char(bytes[*pos])?);
                    *pos += 1;
                    continue;
                }
                return None;
            }
            if b == b'\n' {
                return None;
            }
            out.push(b as char);
            *pos += 1;
        }
    }
    if in_quote {
        return None;
    }
    if trailing_ws > 0 {
        out.truncate(out.len() - trailing_ws);
    }
    Some(out)
}

fn unescape_char(b: u8) -> Option<char> {
    match b {
        b'n' => Some('\n'),
        b't' => Some('\t'),
        b'b' => Some('\x08'),
        b'"' => Some('"'),
        b'\\' => Some('\\'),
        _ => None,
    }
}

pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" | "" => Some(false),
        _ => None,
    }
}

/// Inspect `<git_dir>/info/attributes`, `<work_tree>/.gitattributes`, and any tracked
/// `.gitattributes` files for attributes that affect `status` or `diff` (`textconv`,
/// `diff=`, `eol=`, `filter=`, `ident`, `working-tree-encoding`, `crlf`, `-text`, `text=`).
pub fn has_risky_gitattributes(
    work_tree: Option<&Path>,
    common_dir: &Path,
    tracked_paths: &[&[u8]],
) -> bool {
    let check_file = |p: &Path| -> bool {
        let Ok(bytes) = std::fs::read(p) else {
            return false;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return true;
        };
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // Skip pattern (first whitespace-delimited token)
            let Some((_, attrs)) = line.split_once(|c: char| c.is_ascii_whitespace()) else {
                continue;
            };
            for tok in attrs.split_ascii_whitespace() {
                if tok.starts_with("textconv")
                    || tok.starts_with("diff=")
                    || tok == "-diff"
                    || tok == "diff"
                    || tok.starts_with("eol=")
                    || tok.starts_with("filter=")
                    || tok.starts_with("working-tree-encoding=")
                    || tok == "ident"
                    || tok == "crlf"
                    || tok == "-crlf"
                    || tok == "-text"
                    || tok == "text"
                    || tok.starts_with("text=")
                    || tok == "binary"
                {
                    return true;
                }
            }
        }
        false
    };

    if check_file(&common_dir.join("info/attributes")) {
        return true;
    }
    if let Some(wt) = work_tree {
        if check_file(&wt.join(".gitattributes")) {
            return true;
        }
        for p in tracked_paths {
            if *p == b".gitattributes" || p.ends_with(b"/.gitattributes") {
                if let Ok(s) = std::str::from_utf8(p) {
                    if check_file(&wt.join(s)) {
                        return true;
                    }
                } else {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns `true` if any of the named hook scripts exists in `<common_dir>/hooks/`
/// and has at least one execute bit set.
pub fn has_executable_hook(common_dir: &Path, hook_names: &[&str]) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let hooks_dir = common_dir.join("hooks");
    for name in hook_names {
        let p = hooks_dir.join(name);
        if let Ok(meta) = std::fs::metadata(&p) {
            if meta.is_file() && (meta.permissions().mode() & 0o111) != 0 {
                return true;
            }
        }
    }
    false
}
