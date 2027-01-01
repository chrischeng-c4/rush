//! Pure-Rust Git configuration parser, environment guard, and `.gitattributes` detector.
//!
//! Parses global + repository `.git/config` files and conservatively triggers
//! transparent fallback to real `git` whenever an unproven or external-hook
//! setting is detected (`include`/`includeIf`, `core.fsmonitor`, `diff.external`,
//! `log.showSignature=true`, `core.quotePath=false`, unknown `GIT_*` env vars,
//! risky `.gitattributes`, etc.).

use crate::git::fallback::gate;
use crate::git::include::{Includes, Place, Target};
use crate::git::values;
use std::collections::{HashMap, HashSet};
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

    /// Whether the shell no longer has a variable that picks the settings. `unset` removes a
    /// shell variable, but [`get`](Self::get) then still finds the one that rush was started
    /// with.
    pub fn has_unset_config_env(&self) -> bool {
        !self.exported.is_empty()
            && [
                "HOME",
                "PWD",
                "XDG_CONFIG_HOME",
                "GIT_CONFIG_GLOBAL",
                "GIT_CONFIG_SYSTEM",
                "GIT_CONFIG_NOSYSTEM",
            ]
            .iter()
            .any(|name| {
                std::env::var_os(name).is_some()
                    && !self
                        .exported
                        .iter()
                        .chain(self.temp)
                        .any(|(k, _)| k == name)
            })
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

/// The setting that puts the work tree in another folder.
pub const WORK_TREE: &str = "core.worktree";

#[derive(Debug, Default)]
pub struct GitConfig {
    /// Flattened keys: `section.key` or `section.subsection.key` (section & key lowercase).
    pub entries: HashMap<String, String>,
    /// Keys that are set more than once (multi-valued); `entries` keeps the last value.
    pub repeated: HashSet<String>,
    /// Every value of the `column.*` settings: git reads all of them, so one that it does
    /// not know is an error also when a later one is valid.
    pub columns: Vec<(String, String)>,
    /// A value of some setting, also one that a later one replaces, that git may not accept.
    pub has_bad_value: bool,
    /// Immediate-fallback flags for global hazards.
    /// An `include` that rush does not expand itself.
    pub has_include: bool,
    /// Some `includeIf`: git can give another answer for another branch or git folder.
    pub has_include_if: bool,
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
    pub has_hook_config: bool,
    pub commit_gpgsign: bool,
    pub tag_gpgsign: bool,
    pub has_commit_template: bool,
    pub has_filter_config: bool,
    pub user_use_config_only: bool,
    pub log_all_ref_updates: Option<bool>,
    pub bare: bool,
    pub file_mode: bool,
    pub has_crlf_config: bool,
    /// `core.trustctime=false` or `core.checkStat=minimal`: git compares fewer stat
    /// values, so only real git gives its answer.
    pub has_weak_stat_config: bool,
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
        Self::load_at(common_dir, env, None)
    }

    /// As [`load`](Self::load), for the repository at `place`, which the conditions of
    /// `includeIf` ask about. Without it every such condition leaves the command to git.
    pub fn load_at(common_dir: &Path, env: &EnvView, place: Option<&Place>) -> Option<Self> {
        let mut includes = Includes::new(place, env);
        let mut cfg = GitConfig {
            file_mode: true,
            ..Default::default()
        };

        // Git reads a relative path from the top of the worktree, not from the folder of rush.
        let relative = |path: &str| {
            gate(
                !path.is_empty() && !Path::new(path).is_absolute(),
                "git-env",
            )
        };

        // 1. System config
        let no_system = env
            .get("GIT_CONFIG_NOSYSTEM")
            .map(|v| parse_bool(&v).unwrap_or(!v.is_empty()))
            .unwrap_or(false);
        if !no_system {
            if let Some(sys_path) = env.get("GIT_CONFIG_SYSTEM") {
                if relative(&sys_path) {
                    return None;
                }
                if !sys_path.is_empty() && sys_path != "/dev/null" {
                    cfg.parse_file(Path::new(&sys_path), &mut includes)?;
                }
            } else {
                let etc = Path::new("/etc/gitconfig");
                if etc.exists() {
                    cfg.parse_file(etc, &mut includes)?;
                }
            }
        }

        // 2. Global config
        if let Some(global_path) = env.get("GIT_CONFIG_GLOBAL") {
            if relative(&global_path) {
                return None;
            }
            if !global_path.is_empty() && global_path != "/dev/null" {
                cfg.parse_file(Path::new(&global_path), &mut includes)?;
            }
        } else {
            let folders = ["XDG_CONFIG_HOME", "HOME"];
            if folders
                .iter()
                .any(|name| env.get(name).is_some_and(|d| relative(&d)))
            {
                return None;
            }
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
                cfg.parse_optional_file(&p, &mut includes)?;
            }
            if let Some(home) = env.get("HOME").filter(|s| !s.is_empty()) {
                let p = PathBuf::from(home).join(".gitconfig");
                cfg.parse_optional_file(&p, &mut includes)?;
            }
        }

        // 3. Repository config. Git reads the work tree only from this one.
        cfg.entries.remove(WORK_TREE);
        let repo_cfg = common_dir.join("config");
        cfg.parse_optional_file(&repo_cfg, &mut includes)?;

        cfg.finalize();

        if gate(cfg.has_include, "config-include")
            || gate(cfg.has_fsmonitor, "config-fsmonitor")
            || gate(cfg.has_diff_external, "config-diff-external")
            || gate(cfg.log_show_signature, "config-show-signature")
            || gate(cfg.quote_path_false, "config-quote-path")
            || gate(cfg.has_unsupported_extensions, "config-extensions")
            || gate(cfg.has_bad_value, "config-value")
        {
            return None;
        }

        Some(cfg)
    }

    fn parse_optional_file(&mut self, path: &Path, includes: &mut Includes) -> Option<()> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let text = std::str::from_utf8(&bytes).ok()?;
                self.parse_text(text, Some((path, includes)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(()),
            // Permission denied or unreadable config -> fall back to real git.
            Err(_) => None,
        }
    }

    fn parse_file(&mut self, path: &Path, includes: &mut Includes) -> Option<()> {
        let bytes = std::fs::read(path).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        self.parse_text(text, Some((path, includes)))
    }

    /// Text that is no file, so that rush cannot follow an include in it.
    #[cfg(test)]
    fn parse_str(&mut self, input: &str) -> Option<()> {
        self.parse_text(input, None)
    }

    /// `from` is the file that `input` is the content of.
    fn parse_text(&mut self, input: &str, mut from: Option<(&Path, &mut Includes)>) -> Option<()> {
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
                    let mut sub = Vec::new();
                    while pos < bytes.len() && bytes[pos] != b'"' {
                        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                            pos += 1;
                        }
                        sub.push(bytes[pos]);
                        pos += 1;
                    }
                    if pos >= bytes.len() || bytes[pos] != b'"' {
                        return None;
                    }
                    pos += 1;
                    subsection = Some(String::from_utf8(sub).ok()?);
                }
                while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
                    pos += 1;
                }
                if pos >= bytes.len() || bytes[pos] != b']' {
                    return None;
                }
                pos += 1;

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
            while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'-') {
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

            let has_value = pos < bytes.len() && bytes[pos] == b'=';
            let val = if has_value {
                pos += 1;
                parse_value(bytes, &mut pos)?
            } else if pos >= bytes.len() || matches!(bytes[pos], b'\n' | b'\r' | b'#' | b';') {
                while pos < bytes.len() && bytes[pos] != b'\n' {
                    pos += 1;
                }
                self.has_bad_value |= values::needs_value(&section, subsection.is_some(), &key);
                // Git needs a value here, also if it does not use this work tree or URL.
                if key == "url" || (section == "core" && subsection.is_none() && key == "worktree")
                {
                    return None;
                }
                "true".to_string()
            } else {
                return None;
            };

            let full_key = match &subsection {
                Some(sub) => format!("{section}.{sub}.{key}"),
                None => format!("{section}.{key}"),
            };
            let (name, named) = match subsection.as_deref() {
                Some("color") if section == "diff" => ("diff.color", false),
                sub => (section.as_str(), sub.is_some()),
            };
            self.has_bad_value |= values::is_bad(name, named, &key, &val);
            if section == "column" {
                self.columns.push((full_key.clone(), val.clone()));
            }
            let condition = match (section.as_str(), &subsection) {
                ("include", None) if key == "path" => Some(None),
                ("includeif", Some(condition)) if key == "path" => Some(Some(condition)),
                _ => None,
            };
            self.has_include_if |= matches!(condition, Some(Some(_)));
            let value = (has_value && condition.is_some()).then(|| val.clone());
            if self.entries.insert(full_key.clone(), val).is_some() {
                self.repeated.insert(full_key);
            }
            // The file is read here, so that what comes after this line replaces what it sets.
            if let Some(condition) = condition {
                let from = from
                    .as_mut()
                    .map(|(path, includes)| (*path, &mut **includes));
                if !self.include(condition.map(String::as_str), value.as_deref(), from)? {
                    self.has_include = true;
                    return Some(());
                }
            }
            // Git does not follow an include when it looks for the repository, so it does
            // not see these settings there.
            let is_setup = section.starts_with("extensions")
                || (section == "core"
                    && matches!(
                        key.as_str(),
                        "bare" | "worktree" | "repositoryformatversion"
                    ));
            if is_setup && from.as_ref().is_some_and(|(_, i)| i.depth > 0) {
                self.has_include = true;
                return Some(());
            }
        }

        Some(())
    }

    /// Reads the file of an `include`, or of an `includeIf` whose `condition` is true.
    /// `Some(false)` if rush cannot tell what git reads here.
    fn include(
        &mut self,
        condition: Option<&str>,
        value: Option<&str>,
        from: Option<(&Path, &mut Includes)>,
    ) -> Option<bool> {
        let Some((from, includes)) = from else {
            return Some(false);
        };
        if let Some(condition) = condition {
            match includes.is_true(condition, from) {
                Some(true) => {}
                other => return Some(other.is_some()),
            }
        }
        match includes.target(value, from) {
            Target::Nothing => Some(true),
            Target::Unknown => Some(false),
            Target::Read(path) => {
                includes.depth += 1;
                let read = self.parse_file(&path, includes);
                includes.depth -= 1;
                // one that rush could not follow further down has set `has_include`
                read.map(|()| !self.has_include)
            }
        }
    }

    /// True if `column.ui` or `column.<command>` has a value that git does not know, so that
    /// it stops with an error.
    pub fn has_bad_column(&self, command: &str) -> bool {
        const MODES: &[&str] = &[
            "", "always", "never", "auto", "plain", "column", "row", "dense", "nodense",
        ];
        self.column_is(command, |v| {
            v.split([' ', ',']).any(|w| !MODES.contains(&w))
        })
    }

    /// True if these settings can put a list in columns, or are not valid. Native git runs
    /// only when the output is no terminal, and then `auto` does nothing.
    pub fn has_columns(&self, command: &str) -> bool {
        self.column_is(command, |v| !matches!(v, "auto" | "never"))
    }

    fn column_is(&self, command: &str, test: impl Fn(&str) -> bool) -> bool {
        self.columns.iter().any(|(key, value)| {
            let name = key.strip_prefix("column.");
            name.is_some_and(|n| n == "ui" || n == command) && test(value)
        })
    }

    fn finalize(&mut self) {
        if let Some(v) = self.entries.get("core.fsmonitor") {
            let trimmed = v.trim_matches(is_blank);
            if !trimmed.is_empty() && parse_bool(trimmed) != Some(false) {
                self.has_fsmonitor = true;
            }
        }
        if let Some(v) = self.entries.get("diff.external") {
            if !v.trim_matches(is_blank).is_empty() {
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
            if !v.trim_matches(is_blank).is_empty() {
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
            if !v.trim_matches(is_blank).is_empty() {
                self.has_commit_template = true;
            }
        }
        if let Some(v) = self.entries.get("user.useconfigonly") {
            if parse_bool(v) == Some(true) {
                self.user_use_config_only = true;
            }
        }
        if let Some(v) = self.entries.get("core.logallrefupdates") {
            let low = v.trim_matches(is_blank).to_ascii_lowercase();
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
        let trust_ctime = self.entries.get("core.trustctime");
        let check_stat = self.entries.get("core.checkstat");
        if trust_ctime.is_some_and(|v| parse_bool(v) != Some(true))
            || check_stat.is_some_and(|v| !v.trim_matches(is_blank).eq_ignore_ascii_case("default"))
        {
            self.has_weak_stat_config = true;
        }
        if let Some(v) = self.entries.get("core.autocrlf") {
            let low = v.trim_matches(is_blank).to_ascii_lowercase();
            if low == "true" || low == "input" {
                self.has_crlf_config = true;
            }
        }
        if self.entries.contains_key("core.eol") || self.entries.contains_key("core.safecrlf") {
            self.has_crlf_config = true;
        }
        if let Some(v) = self.entries.get("core.excludesfile") {
            if !v.trim_matches(is_blank).is_empty() {
                self.has_excludes_file = true;
            }
        }
        if let Some(v) = self.entries.get("core.attributesfile") {
            if !v.trim_matches(is_blank).is_empty() {
                self.has_attributes_file = true;
            }
        }
        if let Some(v) = self.entries.get("core.abbrev") {
            if !v.trim_matches(is_blank).is_empty() && v.trim_matches(is_blank) != "auto" {
                self.has_core_abbrev = true;
            }
        }
        if let Some(v) = self.entries.get("core.repositoryformatversion") {
            if let Ok(ver) = v.trim_matches(is_blank).parse::<u32>() {
                if ver > 1 {
                    self.has_unsupported_extensions = true;
                }
            }
        }
        if let Some(v) = self.entries.get("extensions.objectformat") {
            if !v.trim_matches(is_blank).eq_ignore_ascii_case("sha1") {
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
                .map(|v| v.trim_matches(is_blank).eq_ignore_ascii_case("always"))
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
            } else if k.starts_with("hook.") {
                self.has_hook_config = true;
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
                let low = v.trim_matches(is_blank).to_ascii_lowercase();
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

/// The value from `pos` on. A character can have more than one byte, so the bytes are collected
/// and become text only at the end.
fn parse_value(bytes: &[u8], pos: &mut usize) -> Option<String> {
    let mut out = Vec::new();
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
                // Git keeps a CR that does not end a line.
                if bytes.get(*pos + 1) != Some(&b'\n') {
                    return None;
                }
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
            out.push(b);
            if b == b' ' || b == b'\t' {
                trailing_ws += 1;
            } else {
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
            out.push(b);
            *pos += 1;
        }
    }
    if in_quote {
        return None;
    }
    if trailing_ws > 0 {
        out.truncate(out.len() - trailing_ws);
    }
    String::from_utf8(out).ok()
}

fn unescape_char(b: u8) -> Option<u8> {
    match b {
        b'n' => Some(b'\n'),
        b't' => Some(b'\t'),
        b'b' => Some(b'\x08'),
        b'"' => Some(b'"'),
        b'\\' => Some(b'\\'),
        _ => None,
    }
}

/// The spaces that rush leaves out around a value. For git another space of Unicode is a
/// character like others.
pub fn is_blank(c: char) -> bool {
    c.is_ascii() && c.is_whitespace()
}

pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim_matches(is_blank).to_ascii_lowercase().as_str() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_parsing_escaping_and_hazard_detection() {
        let env = EnvView {
            exported: &[("LANG".into(), "en_US.UTF-8".into())],
            temp: &[("GIT_AUTHOR_NAME".into(), "Alice".into())],
        };
        assert!(env.is_utf8_locale());
        assert!(!env.has_unknown_git_env());

        let env_bad = EnvView {
            exported: &[("GIT_CUSTOM_UNKNOWN".into(), "1".into())],
            temp: &[],
        };
        assert!(env_bad.has_unknown_git_env());
        let env_bad_temp = EnvView {
            exported: &[],
            temp: &[("GIT_OTHER_UNKNOWN".into(), "1".into())],
        };
        assert!(env_bad_temp.has_unknown_git_env());

        let mut cfg = GitConfig::default();
        assert!(cfg
            .parse_str(
                r#"
# leading comment
; semicolon comment
[core]
    repositoryformatversion = 2
    bare = false
    quotepath = false
    fsmonitor = true
    autocrlf = input
    hookspath = /tmp/hooks
    multiline = "hello \n\t\b\"\\ world" # trailing comment
    cont = foo \
bar
    noval
[diff]
    external = /usr/bin/diff
    colorMoved = default
[status]
    short = true
[log]
    showSignature = true
    decorate = short
[grep]
    lineNumber = true
[branch "main"]
    remote = origin
    merge = refs/heads/main
[branch]
    sort = -committerdate
[include]
    path = extra.cfg
[includeIf "gitdir:~/work/"]
    path = work.cfg
[extensions]
    objectformat = sha256
    worktreeConfig = true
    partialClone = origin
"#,
            )
            .is_some());
        cfg.finalize();
        assert!(cfg.has_include);
        assert!(cfg.has_fsmonitor);
        assert!(cfg.has_diff_external);
        assert!(cfg.log_show_signature);
        assert!(cfg.quote_path_false);
        assert!(cfg.has_unsupported_extensions);
        assert!(cfg.has_diff_config);
        assert!(cfg.has_status_config);
        assert!(cfg.has_log_config);
        assert!(cfg.has_grep_config);
        assert!(cfg.has_branch_sort);
        assert!(cfg.has_hooks_path);
        assert_eq!(cfg.get("core.noval"), Some("true"));
        assert_eq!(cfg.get("branch.main.remote"), Some("origin"));
        assert_eq!(parse_bool(cfg.get("core.bare").unwrap()), Some(false));
        assert_eq!(parse_bool(cfg.get("core.noval").unwrap()), Some(true));

        // Test .gitattributes and executable hooks on disk
        let tmp = std::env::temp_dir().join(format!("rush-gitcfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let common = tmp.join("git");
        let wt = tmp.join("wt");
        std::fs::create_dir_all(common.join("info")).unwrap();
        std::fs::create_dir_all(common.join("hooks")).unwrap();
        std::fs::create_dir_all(wt.join("sub")).unwrap();

        assert!(!has_risky_gitattributes(Some(&wt), &common, &[]));
        std::fs::write(wt.join(".gitattributes"), "# comment\n*.txt text eol=lf\n").unwrap();
        assert!(has_risky_gitattributes(Some(&wt), &common, &[]));
        let _ = std::fs::remove_file(wt.join(".gitattributes"));
        std::fs::write(wt.join("sub/.gitattributes"), "*.bin filter=lfs\n").unwrap();
        assert!(has_risky_gitattributes(
            Some(&wt),
            &common,
            &[b"sub/.gitattributes".as_slice()]
        ));

        // Executable hook check
        let hook = common.join("hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(!has_executable_hook(&common, &["pre-commit"]));
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&hook).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&hook, perms).unwrap();
        }
        assert!(has_executable_hook(&common, &["pre-commit"]));

        // GitConfig::load with GIT_CONFIG_SYSTEM, XDG_CONFIG_HOME, HOME, and escaped/continued values
        let sys_cfg = tmp.join("sys.gitconfig");
        std::fs::write(
            &sys_cfg,
            "[core]\n\tquotepath = true\n[user]\n\tname = \"Sys \\\"User\\\" \\t\\n\\\\end\" ; inline comment\n\tnote = line1 \\\nline2 # hash comment\n",
        )
        .unwrap();
        let xdg_dir = tmp.join("xdg");
        std::fs::create_dir_all(xdg_dir.join("git")).unwrap();
        std::fs::write(
            xdg_dir.join("git/config"),
            "[user]\n\temail = xdg@example.com\n",
        )
        .unwrap();
        let home_dir = tmp.join("home");
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::write(home_dir.join(".gitconfig"), "[alias]\n\tst = status\n").unwrap();
        let local_cfg = common.join("config");
        std::fs::write(&local_cfg, "[core]\n\tbare = false\n").unwrap();
        let env_pairs = vec![
            (
                "GIT_CONFIG_SYSTEM".to_string(),
                sys_cfg.to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                xdg_dir.to_string_lossy().into_owned(),
            ),
            ("HOME".to_string(), home_dir.to_string_lossy().into_owned()),
        ];
        let env_view = EnvView {
            exported: &[],
            temp: &env_pairs,
        };
        let loaded = GitConfig::load(&common, &env_view).unwrap();
        assert_eq!(loaded.get("core.quotepath"), Some("true"));
        assert_eq!(loaded.get("user.email"), Some("xdg@example.com"));
        assert_eq!(loaded.get("alias.st"), Some("status"));
        assert!(loaded.get("user.name").unwrap().contains("\"User\""));
        assert!(loaded.get("user.note").unwrap().contains("line1"));

        // HOME fallback without XDG_CONFIG_HOME + CRLF continuation + unquoted escapes + bad trailing backslash
        std::fs::create_dir_all(home_dir.join(".config/git")).unwrap();
        std::fs::write(
            home_dir.join(".config/git/config"),
            "[custom]\n\tcrlf = a\\\r\nb\n\tesc = x\\ty\\nz\\\"w\\\\end\n",
        )
        .unwrap();
        let home_only = vec![
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ("HOME".to_string(), home_dir.to_string_lossy().into_owned()),
        ];
        let home_view = EnvView {
            exported: &[],
            temp: &home_only,
        };
        let loaded2 = GitConfig::load(&common, &home_view).unwrap();
        assert_eq!(loaded2.get("custom.crlf"), Some("ab"));
        assert!(loaded2.get("custom.esc").unwrap().contains('\t'));
        // Trailing lone backslash fails parse
        let mut bad_cfg = GitConfig::default();
        assert!(bad_cfg.parse_str("[x]\n\tk = abc\\").is_none());

        // Exercise every finalize() branch in one config parse
        let mut all_cfg = GitConfig::default();
        all_cfg
            .parse_str(
                "[core]\n\
                 \tfsmonitor = true\n\
                 \tquotepath = false\n\
                 \thookspath = .githooks\n\
                 \tlogallrefupdates = always\n\
                 \tbare = true\n\
                 \tfilemode = false\n\
                 \tautocrlf = input\n\
                 \teol = lf\n\
                 \texcludesfile = ~/.gitignore\n\
                 \tattributesfile = ~/.gitattributes\n\
                 \tabbrev = 12\n\
                 \trepositoryformatversion = 2\n\
                 [diff]\n\
                 \texternal = meld\n\
                 \trenames = true\n\
                 [log]\n\
                 \tshowsignature = true\n\
                 \tdate = iso\n\
                 \tdecorate = full\n\
                 [commit]\n\
                 \tgpgsign = true\n\
                 \ttemplate = ~/.gitmsg\n\
                 [tag]\n\
                 \tgpgsign = true\n\
                 [user]\n\
                 \tuseconfigonly = true\n\
                 [extensions]\n\
                 \tobjectformat = sha256\n\
                 \tworktreeconfig = true\n\
                 \tpartialclone = origin\n\
                 [color]\n\
                 \tui = always\n\
                 [filter \"lfs\"]\n\
                 \tclean = git-lfs clean\n\
                 [status]\n\
                 \tshort = true\n\
                 [grep]\n\
                 \tlinenumber = true\n\
                 [branch]\n\
                 \tsort = -committerdate\n",
            )
            .unwrap();
        all_cfg.finalize();
        assert!(all_cfg.has_fsmonitor);
        assert!(all_cfg.has_diff_external);
        assert!(all_cfg.log_show_signature);
        assert!(all_cfg.quote_path_false);
        assert!(all_cfg.has_hooks_path);
        assert!(!all_cfg.has_hook_config);
        for snippet in [
            "[hook \"chk\"]\n\tevent = pre-push\n\tcommand = false\n",
            "[hook.chk]\n\tevent = post-index-change\n\tcommand = true\n",
            "[HOOK \"CHK\"]\n\tEVENT = post-checkout\n\tCOMMAND = true\n",
            "[hook]\n\tevent = post-index-change\n\tcommand = true\n",
        ] {
            let mut hcfg = GitConfig::default();
            hcfg.parse_str(snippet).unwrap();
            hcfg.finalize();
            assert!(hcfg.has_hook_config, "{snippet}");
        }
        assert!(all_cfg.commit_gpgsign);
        assert!(all_cfg.tag_gpgsign);
        assert!(all_cfg.has_commit_template);
        assert!(all_cfg.user_use_config_only);
        assert_eq!(all_cfg.log_all_ref_updates, Some(true));
        assert!(all_cfg.bare);
        assert!(!all_cfg.file_mode);
        assert!(all_cfg.has_crlf_config);
        assert!(all_cfg.has_excludes_file);
        assert!(all_cfg.has_attributes_file);
        assert!(all_cfg.has_core_abbrev);
        assert!(all_cfg.has_unsupported_extensions);
        assert!(all_cfg.color_always_all);
        assert!(all_cfg.has_diff_config);
        assert!(all_cfg.has_filter_config);
        assert!(all_cfg.has_status_config);
        assert!(all_cfg.has_grep_config);
        assert!(all_cfg.has_branch_sort);
        assert!(all_cfg.has_log_config);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
