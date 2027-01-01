//! Pure-Rust Git configuration parser, environment guard, and `.gitattributes` detector.
//!
//! Parses global + repository `.git/config` files and conservatively triggers
//! transparent fallback to real `git` whenever an unproven or external-hook
//! setting is detected (`include`/`includeIf`, `core.fsmonitor`, `diff.external`,
//! `log.showSignature=true`, `core.quotePath=false`, unknown `GIT_*` env vars,
//! risky `.gitattributes`, etc.).

use crate::git::fallback::{gate, stage};
use crate::git::include::{Includes, Place, Target};
use crate::git::values;
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

/// System gitconfig layers resolved for a specific `git` executable (issue 328).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SystemConfigPlan {
    /// Apple built-in layer (`<dev>/usr/share/git-core/gitconfig`), loaded before the primary
    /// system layer even when `GIT_CONFIG_SYSTEM` is empty or `/dev/null`.
    pub builtin_layer: Option<PathBuf>,
    /// Primary system config file used when `GIT_CONFIG_SYSTEM` is unset.
    pub default_system: PathBuf,
}

/// Host filesystem hooks injected into system gitconfig resolution for deterministic unit tests.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SystemConfigContext<'a> {
    pub is_macos: bool,
    pub xcode_select_link: &'a Path,
    /// Apple's launcher looks here first when there is no `xcode_select_link`.
    pub default_xcode_app: &'a Path,
    pub apple_dev_roots: &'a [&'a str],
    pub homebrew_prefixes: &'a [&'a str],
    pub allow_synthetic_apple: bool,
    pub ignore_process_env: bool,
}

impl SystemConfigContext<'static> {
    pub(crate) fn host(program: &Path) -> Self {
        const APPLE_DEV_ROOTS: &[&str] = &["/Applications", "/Library/Developer"];
        const HOMEBREW_PREFIXES: &[&str] = &["/opt/homebrew", "/usr/local"];
        #[cfg(debug_assertions)]
        let allow_synthetic_apple = std::env::var_os("RUSH_TEST_STANDARD_DIR")
            .is_some_and(|dir| program.parent() == Some(Path::new(&dir)));
        #[cfg(not(debug_assertions))]
        let allow_synthetic_apple = {
            let _ = program;
            false
        };
        SystemConfigContext {
            is_macos: cfg!(target_os = "macos"),
            xcode_select_link: Path::new("/var/db/xcode_select_link"),
            default_xcode_app: Path::new("/Applications/Xcode.app"),
            apple_dev_roots: APPLE_DEV_ROOTS,
            homebrew_prefixes: HOMEBREW_PREFIXES,
            allow_synthetic_apple,
            ignore_process_env: false,
        }
    }
}

/// Environment lookup view over process env + shell exported vars + per-command temp vars.
pub struct EnvView<'a> {
    pub exported: &'a [(String, String)],
    pub temp: &'a [(String, String)],
    /// Resolved executable path of the `git` command being run (issue 328).
    pub git_program: Option<&'a Path>,
}

impl<'a> EnvView<'a> {
    fn get_local(&self, key: &str) -> Option<String> {
        if let Some((_, v)) = self.temp.iter().rev().find(|(k, _)| k == key) {
            return Some(v.clone());
        }
        if let Some((_, v)) = self.exported.iter().rev().find(|(k, _)| k == key) {
            return Some(v.clone());
        }
        None
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.get_local(key).or_else(|| std::env::var(key).ok())
    }

    /// Whether the shell no longer has a variable that picks the settings. `unset` removes a
    /// shell variable, but [`get`](Self::get) then still finds the one that rush was started
    /// with.
    pub fn has_unset_config_env(&self) -> bool {
        #[cfg(target_os = "macos")]
        const NAMES: &[&str] = &[
            "HOME",
            "PWD",
            "XDG_CONFIG_HOME",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
            "DEVELOPER_DIR",
            "SDKROOT",
        ];
        #[cfg(not(target_os = "macos"))]
        const NAMES: &[&str] = &[
            "HOME",
            "PWD",
            "XDG_CONFIG_HOME",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
        ];
        !self.exported.is_empty()
            && NAMES.iter().any(|name| {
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
        Self::load_at_with_ctx(common_dir, env, place, None)
    }

    pub(crate) fn load_at_with_ctx(
        common_dir: &Path,
        env: &EnvView,
        place: Option<&Place>,
        ctx: Option<SystemConfigContext<'_>>,
    ) -> Option<Self> {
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
        let no_system = match lookup_env(env, ctx.as_ref(), "GIT_CONFIG_NOSYSTEM") {
            Some(raw) => match parse_nosystem(&raw) {
                Some(v) => v,
                None => {
                    stage("git-env");
                    return None;
                }
            },
            None => false,
        };
        // Skipping system config files does not skip verification of the selected Git.
        let plan = match env.git_program {
            Some(program) => {
                let eff_ctx = ctx.unwrap_or_else(|| SystemConfigContext::host(program));
                match resolve_system_config_plan(program, env, &eff_ctx, no_system) {
                    Ok(plan) => plan,
                    Err(reason) => {
                        stage(reason);
                        return None;
                    }
                }
            }
            None => SystemConfigPlan {
                builtin_layer: None,
                default_system: PathBuf::from("/etc/gitconfig"),
            },
        };
        if !no_system {
            if let Some(builtin) = &plan.builtin_layer {
                cfg.parse_optional_system_file(builtin, &mut includes)?;
            }
            if let Some(sys_path) = lookup_env(env, ctx.as_ref(), "GIT_CONFIG_SYSTEM") {
                if relative(&sys_path) {
                    return None;
                }
                if !sys_path.is_empty() && sys_path != "/dev/null" {
                    cfg.parse_optional_system_file(Path::new(&sys_path), &mut includes)?;
                }
            } else {
                cfg.parse_optional_system_file(&plan.default_system, &mut includes)?;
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

    fn parse_optional_system_file(&mut self, path: &Path, includes: &mut Includes) -> Option<()> {
        // Apple and Homebrew Git lexically normalize `..` in `GIT_CONFIG_SYSTEM` before opening
        // (even past missing, non-directory, or symlink segments). Fall back rather than diverge
        // on `..`, `//`, `/./`, trailing `/` or `/.`, or non-absolute paths.
        if !is_clean_abs_path(path, false) {
            stage("config-file");
            return None;
        }
        let bytes = match read_optional_regular_file(path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Some(()),
            Err(()) => {
                stage("config-file");
                return None;
            }
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            stage("config-file");
            return None;
        };
        let res = self.parse_text(text, Some((path, includes)));
        if res.is_none() {
            stage("config-file");
        }
        res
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

fn lookup_env(env: &EnvView, ctx: Option<&SystemConfigContext<'_>>, key: &str) -> Option<String> {
    if ctx.is_some_and(|c| c.ignore_process_env) {
        env.get_local(key)
    } else {
        env.get(key)
    }
}

/// Strict parser for `GIT_CONFIG_NOSYSTEM` matching Apple 2.54 / Homebrew 2.49 black-box facts.
/// Leading-zero numbers are parsed as octal by Git (not all are errors: e.g. `08`/`09`/`-09`/`0009`
/// exit 128, while valid octals like `07` may succeed), and `i32::MIN` (`-2147483648`) differs
/// across versions (Homebrew 2.49.0 exits 128, Apple 2.54.0 exits 0). All are conservatively
/// handed off to official `git`.
pub(crate) fn parse_nosystem(raw: &str) -> Option<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "" | "0" | "false" | "no" | "off" => Some(false),
        "1" | "true" | "yes" | "on" => Some(true),
        s => {
            let digits = s.strip_prefix('-').unwrap_or(s);
            if digits.is_empty()
                || digits.starts_with('0')
                || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            match s.parse::<i32>() {
                Ok(n) if n != i32::MIN => Some(n != 0),
                _ => None,
            }
        }
    }
}

fn is_executable_regular_file(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::stat(c.as_ptr(), &mut st) == 0
            && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
            && libc::access(c.as_ptr(), libc::X_OK) == 0
    }
}

fn has_plist_header(path: &Path) -> bool {
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    else {
        return false;
    };
    if !file
        .metadata()
        .ok()
        .is_some_and(|m| m.file_type().is_file())
    {
        return false;
    }
    let mut buf = [0u8; 8];
    let Ok(n) = file.read(&mut buf) else {
        return false;
    };
    let head = &buf[..n];
    head.starts_with(b"<?xml") || head == b"bplist00"
}

fn is_xcode_app_shape(p: &Path) -> bool {
    if p.file_name().and_then(|n| n.to_str()) != Some("Developer") {
        return false;
    }
    let Some(contents) = p.parent() else {
        return false;
    };
    if contents.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return false;
    }
    let Some(app) = contents.parent() else {
        return false;
    };
    app.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".app"))
        && has_plist_header(&contents.join("Info.plist"))
        && p.join("Toolchains/XcodeDefault.xctoolchain").is_dir()
        && p.join("Platforms").is_dir()
}

fn is_under_apple_dev_roots(canon_dev: &Path, roots: &[&str]) -> bool {
    roots.iter().any(|root_s| {
        std::fs::canonicalize(root_s)
            .ok()
            .is_some_and(|canon_root| canon_dev.starts_with(&canon_root))
    })
}

fn is_clean_abs_path(path: &Path, allow_trailing_slash: bool) -> bool {
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes[0] != b'/' || bytes.contains(&0) {
        return false;
    }
    let body = if allow_trailing_slash {
        bytes.strip_suffix(b"/").unwrap_or(bytes)
    } else {
        bytes
    };
    if body.len() <= 1 {
        return false;
    }
    body[1..]
        .split(|&b| b == b'/')
        .all(|seg| !seg.is_empty() && seg != b"." && seg != b"..")
}

fn read_xcode_select_dev_dir(link: &Path) -> Option<PathBuf> {
    let target = std::fs::read_link(link).ok()?;
    if target.as_os_str().is_empty() {
        return None;
    }
    let resolved = if target.is_absolute() {
        target
    } else {
        link.parent().unwrap_or(Path::new("/")).join(target)
    };
    normalize_apple_dev_dir(&resolved)
}

/// The folder that Apple's launcher uses for `/usr/bin/git` without `DEVELOPER_DIR`.
///
/// A Mac with only the Command Line Tools can have no link. The launcher then looks for
/// `/Applications/Xcode.app` and after it for the Command Line Tools. Only the case without
/// that Xcode is read here; a link that is broken or cannot be read is left to git.
fn selected_or_default_dev_dir(ctx: &SystemConfigContext<'_>) -> Option<PathBuf> {
    let absent = |p: &Path| {
        std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    };
    if absent(ctx.xcode_select_link) {
        return absent(ctx.default_xcode_app)
            .then(|| normalize_apple_dev_dir(Path::new(CLT_DIR)))
            .flatten();
    }
    read_xcode_select_dev_dir(ctx.xcode_select_link)
}

fn matches_selected_dev_dir(canon_dev: &Path, xcode_select_link: &Path) -> bool {
    let Some(selected) = read_xcode_select_dev_dir(xcode_select_link) else {
        return false;
    };
    std::fs::canonicalize(&selected)
        .ok()
        .is_some_and(|b| canon_dev == b)
}

fn is_real_abs_dir_chain(path: &Path) -> bool {
    if !path.is_absolute() || has_parent_dir(path) {
        return false;
    }
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(part) => {
                cur.push(part);
                if !is_real_dir(&cur) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn resolve_explicit_apple_dev_dir(raw: &Path, ctx: &SystemConfigContext<'_>) -> Option<PathBuf> {
    let dev = normalize_apple_dev_dir(raw)?;
    // Avoid `canonicalize` walks when the entire path under an approved root consists of real
    // directories with no `..` components; aliases and traversal paths still go through the
    // canonical checks below.
    if ctx
        .apple_dev_roots
        .iter()
        .any(|root| dev.starts_with(Path::new(root)))
        && is_real_abs_dir_chain(&dev)
        && !is_clt_by_another_name(&dev)
    {
        return Some(dev);
    }
    let canon_dev = std::fs::canonicalize(&dev).ok()?;
    // Apple's launcher knows the Command Line Tools by their spelling. It refuses an alias or
    // another letter case of the same folder, so git has to give that answer.
    if is_clt_shape(&canon_dev) && !is_clt_shape(&dev) {
        return None;
    }
    if is_under_apple_dev_roots(&canon_dev, ctx.apple_dev_roots)
        || matches_selected_dev_dir(&canon_dev, ctx.xcode_select_link)
    {
        Some(canon_dev)
    } else {
        None
    }
}

const CLT_DIR: &str = "/Library/Developer/CommandLineTools";

fn is_clt_shape(p: &Path) -> bool {
    p == Path::new(CLT_DIR)
}

/// The same folder as [`CLT_DIR`] under another spelling. Compared by file identity, because the
/// volume's case folding covers more than ASCII.
fn is_clt_by_another_name(p: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    !is_clt_shape(p) && id(p).is_some_and(|i| id(Path::new(CLT_DIR)) == Some(i))
}

fn is_valid_apple_dev_dir(dev: &Path) -> bool {
    if !dev.is_absolute() || !is_executable_regular_file(&dev.join("usr/bin/git")) {
        return false;
    }
    is_xcode_app_shape(dev)
        || is_clt_shape(dev)
        || std::fs::canonicalize(dev)
            .ok()
            .is_some_and(|c| is_xcode_app_shape(&c) || is_clt_shape(&c))
}

fn normalize_apple_dev_dir(raw: &Path) -> Option<PathBuf> {
    // Check raw spelling before any `Path` component/comparison calls: Apple's launcher rejects
    // forms like `<CLT>/.` even though Rust ignores trailing `/.` and duplicate slashes.
    if !is_clean_abs_path(raw, true) {
        return None;
    }
    if raw
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".app"))
    {
        let cand = raw.join("Contents/Developer");
        return is_valid_apple_dev_dir(&cand).then_some(cand);
    }
    if is_valid_apple_dev_dir(raw) {
        return Some(raw.to_path_buf());
    }
    if let Ok(canon) = std::fs::canonicalize(raw) {
        if canon
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".app"))
        {
            let cand = canon.join("Contents/Developer");
            return is_valid_apple_dev_dir(&cand).then_some(cand);
        }
    }
    None
}

fn cellar_version_bytes<'a>(target: &'a [u8], cellar_git: &[u8]) -> Option<&'a [u8]> {
    let rest = target.strip_prefix(b"../Cellar/git/").or_else(|| {
        target
            .strip_prefix(cellar_git)
            .and_then(|r| r.strip_prefix(b"/"))
    })?;
    // Require exact raw bytes `<version>/bin/git` with no trailing `/`, `/.`, `//`, `.`, or `..`.
    let mut parts = rest.split(|&b| b == b'/');
    let ver = parts.next()?;
    let bin = parts.next()?;
    let git = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if ver.is_empty() || ver == b"." || ver == b".." || ver.contains(&0) {
        return None;
    }
    if bin != b"bin" || git != b"git" {
        return None;
    }
    Some(ver)
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .ok()
        .is_some_and(|m| m.file_type().is_dir())
}

fn is_real_executable_file(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::lstat(c.as_ptr(), &mut st) == 0
            && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
            && libc::access(c.as_ptr(), libc::X_OK) == 0
    }
}

fn is_confirmed_homebrew_git(program: &Path, prefix: &Path) -> bool {
    if !is_clean_abs_path(program, false)
        || program.as_os_str().as_bytes() != prefix.join("bin/git").as_os_str().as_bytes()
    {
        return false;
    }
    // Reject redirected prefix, `bin`, `Cellar`, or `Cellar/git` directories before following
    // any symlink so double redirects (`P/bin -> Q/bin` and `P/Cellar -> Q/Cellar`) cannot
    // appear to belong to `prefix`. This also avoids two `canonicalize` walks on normal installs.
    let bin_dir = prefix.join("bin");
    let cellar = prefix.join("Cellar");
    let cellar_git = cellar.join("git");
    if !is_real_dir(prefix)
        || !is_real_dir(&bin_dir)
        || !is_real_dir(&cellar)
        || !is_real_dir(&cellar_git)
    {
        return false;
    }
    let Ok(target) = std::fs::read_link(program) else {
        return false;
    };
    let Some(ver_bytes) = cellar_version_bytes(
        target.as_os_str().as_bytes(),
        cellar_git.as_os_str().as_bytes(),
    ) else {
        return false;
    };
    let ver_dir = cellar_git.join(OsStr::from_bytes(ver_bytes));
    let ver_bin = ver_dir.join("bin");
    let real_git = ver_bin.join("git");
    is_real_dir(&ver_dir) && is_real_dir(&ver_bin) && is_real_executable_file(&real_git)
}

fn resolve_synthetic_apple_direct(program: &Path) -> Option<SystemConfigPlan> {
    if program.file_name()? != "git" {
        return None;
    }
    let bin_dir = program.parent()?;
    if bin_dir.file_name()? != "bin" {
        return None;
    }
    let usr_dir = bin_dir.parent()?;
    if usr_dir.file_name()? != "usr" {
        return None;
    }
    let is_apple_direct = |target: &Path| -> bool {
        if target.file_name().and_then(|n| n.to_str()) != Some("git") {
            return false;
        }
        let Some(t_bin) = target.parent() else {
            return false;
        };
        if t_bin.file_name().and_then(|n| n.to_str()) != Some("bin") {
            return false;
        }
        let Some(t_usr) = t_bin.parent() else {
            return false;
        };
        if t_usr.file_name().and_then(|n| n.to_str()) != Some("usr") {
            return false;
        }
        let Some(t_dev) = t_usr.parent() else {
            return false;
        };
        is_valid_apple_dev_dir(t_dev)
    };
    let confirmed = std::fs::read_link(program)
        .ok()
        .map(|t| if t.is_absolute() { t } else { bin_dir.join(t) })
        .is_some_and(|t| is_apple_direct(&t))
        || std::fs::canonicalize(program)
            .ok()
            .is_some_and(|t| is_apple_direct(&t));
    if !confirmed {
        return None;
    }
    Some(SystemConfigPlan {
        builtin_layer: Some(usr_dir.join("share/git-core/gitconfig")),
        default_system: PathBuf::from("/etc/gitconfig"),
    })
}

pub(crate) fn resolve_system_config_plan(
    program: &Path,
    env: &EnvView,
    ctx: &SystemConfigContext<'_>,
    no_system: bool,
) -> Result<SystemConfigPlan, &'static str> {
    if !is_clean_abs_path(program, false) {
        return Err("config-file");
    }
    if program == Path::new("/usr/bin/git") {
        if !ctx.is_macos {
            return Ok(SystemConfigPlan {
                builtin_layer: None,
                default_system: PathBuf::from("/etc/gitconfig"),
            });
        }
        if lookup_env(env, Some(ctx), "SDKROOT").is_some_and(|s| !s.is_empty()) {
            return Err("git-env");
        }
        let dev = if let Some(raw) =
            lookup_env(env, Some(ctx), "DEVELOPER_DIR").filter(|s| !s.is_empty())
        {
            resolve_explicit_apple_dev_dir(Path::new(&raw), ctx).ok_or("git-env")?
        } else {
            selected_or_default_dev_dir(ctx).ok_or("config-file")?
        };
        return Ok(SystemConfigPlan {
            builtin_layer: Some(dev.join("usr/share/git-core/gitconfig")),
            default_system: PathBuf::from("/etc/gitconfig"),
        });
    }
    for &prefix_str in ctx.homebrew_prefixes {
        let prefix = Path::new(prefix_str);
        if program.as_os_str().as_bytes() == prefix.join("bin/git").as_os_str().as_bytes() {
            return if is_confirmed_homebrew_git(program, prefix) {
                Ok(SystemConfigPlan {
                    builtin_layer: None,
                    default_system: prefix.join("etc/gitconfig"),
                })
            } else {
                Err("config-file")
            };
        }
    }
    // Debug tests may supply a stand-in or version-pinned Git in their own bin
    // directory. Only allow these unrecognized executables with system files
    // disabled. The real Apple and Homebrew paths were checked above.
    if ctx.allow_synthetic_apple && no_system {
        return Ok(SystemConfigPlan {
            builtin_layer: None,
            default_system: PathBuf::from("/etc/gitconfig"),
        });
    }
    if ctx.is_macos && ctx.allow_synthetic_apple {
        if let Some(plan) = resolve_synthetic_apple_direct(program) {
            return Ok(plan);
        }
    }
    Err("config-file")
}

fn has_parent_dir(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

/// Opens a system config file once with `O_NONBLOCK | O_CLOEXEC`.
/// Missing paths, `/dev/null`, and dangling symlinks return `Ok(None)`; directories, FIFOs,
/// permission errors, symlink loops, and I/O errors return `Err(())`.
fn read_optional_regular_file(path: &Path) -> Result<Option<Vec<u8>>, ()> {
    if path == Path::new("/dev/null") {
        return Ok(None);
    }
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {
            return Ok(None);
        }
        Err(_) => return Err(()),
    };
    if !file
        .metadata()
        .ok()
        .is_some_and(|m| m.file_type().is_file())
    {
        return Err(());
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|_| ())?;
    Ok(Some(bytes))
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
            git_program: None,
        };
        assert!(env.is_utf8_locale());
        assert!(!env.has_unknown_git_env());

        let env_bad = EnvView {
            exported: &[("GIT_CUSTOM_UNKNOWN".into(), "1".into())],
            temp: &[],
            git_program: None,
        };
        assert!(env_bad.has_unknown_git_env());
        let env_bad_temp = EnvView {
            exported: &[],
            temp: &[("GIT_OTHER_UNKNOWN".into(), "1".into())],
            git_program: None,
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
            git_program: None,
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
            git_program: None,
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

    struct UnitTempDir {
        path: PathBuf,
        restores: Vec<PathBuf>,
    }

    impl UnitTempDir {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let base = std::env::temp_dir();
            for _ in 0..1000 {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let cand = base.join(format!("rush-cfg328-{}-{tag}-{n}", std::process::id()));
                match std::fs::create_dir(&cand) {
                    Ok(()) => {
                        let path = std::fs::canonicalize(&cand).unwrap();
                        return UnitTempDir {
                            path,
                            restores: Vec::new(),
                        };
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create temp dir {}: {e}", cand.display()),
                }
            }
            panic!("failed to allocate unique temp dir for {tag}");
        }
    }

    impl Drop for UnitTempDir {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            for p in &self.restores {
                let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
            }
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn write_exec(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn system_config_homebrew_synthetic_prefix_without_override() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let mut tmp = UnitTempDir::new("brew-resolver");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();
        let prefix = tmp.path.join("brew");
        let cellar_git = prefix.join("Cellar/git/2.49.0/bin/git");
        write_exec(&cellar_git);
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        let brew_bin_git = prefix.join("bin/git");
        symlink("../Cellar/git/2.49.0/bin/git", &brew_bin_git).unwrap();
        let etc_cfg = prefix.join("etc/gitconfig");
        std::fs::create_dir_all(etc_cfg.parent().unwrap()).unwrap();

        let prefix_s = prefix.to_string_lossy().into_owned();
        let prefixes = [prefix_s.as_str()];
        let ctx = SystemConfigContext {
            is_macos: true,
            xcode_select_link: Path::new("/no/such/xcode_select_link"),
            default_xcode_app: Path::new("/"),
            apple_dev_roots: &[],
            homebrew_prefixes: &prefixes,
            allow_synthetic_apple: false,
            ignore_process_env: true,
        };
        let base_env = [
            (
                "HOME".to_string(),
                tmp.path.join("home").to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.path.join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
        ];
        let env = EnvView {
            exported: &[],
            temp: &base_env,
            git_program: Some(&brew_bin_git),
        };

        // 1. Missing <prefix>/etc/gitconfig stays native with no builtin layer.
        assert_eq!(
            resolve_system_config_plan(&brew_bin_git, &env, &ctx, false),
            Ok(SystemConfigPlan {
                builtin_layer: None,
                default_system: etc_cfg.clone(),
            })
        );
        assert!(GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx)).is_some());

        // 2. Benign <prefix>/etc/gitconfig is selected and parsed without GIT_CONFIG_SYSTEM.
        std::fs::write(&etc_cfg, "[user]\n\tname = Brew Prefix User\n").unwrap();
        let loaded = GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx)).unwrap();
        assert_eq!(loaded.get("user.name"), Some("Brew Prefix User"));

        // 3. core.abbrev and insteadOf in <prefix>/etc/gitconfig are read and flagged.
        std::fs::write(
            &etc_cfg,
            "[core]\n\tabbrev = 12\n[url \"../rewritten.git\"]\n\tinsteadOf = ../orig.git\n",
        )
        .unwrap();
        let loaded = GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx)).unwrap();
        assert!(loaded.has_core_abbrev);
        assert_eq!(
            loaded.get("url.../rewritten.git.insteadof"),
            Some("../orig.git")
        );

        // 4. Unreadable (0o000), directory, and bad-syntax <prefix>/etc/gitconfig fail safely.
        std::fs::set_permissions(&etc_cfg, std::fs::Permissions::from_mode(0o000)).unwrap();
        tmp.restores.push(etc_cfg.clone());
        stage("command");
        assert!(GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx)).is_none());
        assert_eq!(crate::git::fallback::reason(), "config-file");
        std::fs::set_permissions(&etc_cfg, std::fs::Permissions::from_mode(0o600)).unwrap();
        tmp.restores.pop();

        std::fs::remove_file(&etc_cfg).unwrap();
        std::fs::create_dir(&etc_cfg).unwrap();
        stage("command");
        assert!(GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx)).is_none());
        assert_eq!(crate::git::fallback::reason(), "config-file");
        std::fs::remove_dir(&etc_cfg).unwrap();

        std::fs::write(&etc_cfg, "[core\n").unwrap();
        stage("command");
        assert!(GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx)).is_none());
        assert_eq!(crate::git::fallback::reason(), "config-file");
        std::fs::remove_file(&etc_cfg).unwrap();

        // 5. Unconfirmed copied binary and non-Cellar symlink both fail with config-file.
        let other_bin = tmp.path.join("other-git");
        write_exec(&other_bin);
        std::fs::remove_file(&brew_bin_git).unwrap();
        symlink(&other_bin, &brew_bin_git).unwrap();
        assert_eq!(
            resolve_system_config_plan(&brew_bin_git, &env, &ctx, false),
            Err("config-file")
        );
        std::fs::remove_file(&brew_bin_git).unwrap();
        write_exec(&brew_bin_git);
        assert_eq!(
            resolve_system_config_plan(&brew_bin_git, &env, &ctx, false),
            Err("config-file")
        );
    }

    #[test]
    fn system_config_apple_synthetic_xcode_select_and_precedence() {
        use std::os::unix::fs::symlink;
        let tmp = UnitTempDir::new("apple-resolver");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();

        let dev = tmp.path.join("FakeXcode.app/Contents/Developer");
        let direct_git = dev.join("usr/bin/git");
        write_exec(&direct_git);
        std::fs::write(
            tmp.path.join("FakeXcode.app/Contents/Info.plist"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        )
        .unwrap();
        std::fs::create_dir_all(dev.join("Toolchains/XcodeDefault.xctoolchain")).unwrap();
        std::fs::create_dir_all(dev.join("Platforms")).unwrap();
        let builtin_cfg = dev.join("usr/share/git-core/gitconfig");
        std::fs::create_dir_all(builtin_cfg.parent().unwrap()).unwrap();
        std::fs::write(
            &builtin_cfg,
            "[core]\n\tabbrev = 12\n[user]\n\tname = Apple Builtin\n",
        )
        .unwrap();
        let sys_override = tmp.path.join("sys-override.cfg");
        std::fs::write(&sys_override, "[core]\n\tabbrev = 9\n").unwrap();
        let xcode_link = tmp.path.join("xcode_select_link");
        symlink(&dev, &xcode_link).unwrap();

        // Synthetic invocation symlink inside `<tmp>/syn/usr/bin/git`.
        let syn_git = tmp.path.join("syn/usr/bin/git");
        let syn_cfg = tmp.path.join("syn/usr/share/git-core/gitconfig");
        std::fs::create_dir_all(syn_git.parent().unwrap()).unwrap();
        std::fs::create_dir_all(syn_cfg.parent().unwrap()).unwrap();
        symlink(&direct_git, &syn_git).unwrap();
        std::fs::write(&syn_cfg, "[user]\n\tname = Synthetic Apple\n").unwrap();

        let tmp_root_s = tmp.path.to_string_lossy().into_owned();
        let apple_roots = [tmp_root_s.as_str()];
        let ctx_no_syn = SystemConfigContext {
            is_macos: true,
            xcode_select_link: &xcode_link,
            default_xcode_app: Path::new("/"),
            apple_dev_roots: &apple_roots,
            homebrew_prefixes: &[],
            allow_synthetic_apple: false,
            ignore_process_env: true,
        };
        let ctx_syn = SystemConfigContext {
            allow_synthetic_apple: true,
            ..ctx_no_syn
        };

        // Two-layer precedence: empty and /dev/null keep Apple built-in layer.
        for sys_val in ["", "/dev/null"] {
            let vars = [
                (
                    "HOME".to_string(),
                    tmp.path.join("home").to_string_lossy().into_owned(),
                ),
                (
                    "XDG_CONFIG_HOME".to_string(),
                    tmp.path.join("xdg").to_string_lossy().into_owned(),
                ),
                ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
                ("DEVELOPER_DIR".to_string(), String::new()),
                ("SDKROOT".to_string(), String::new()),
                ("GIT_CONFIG_SYSTEM".to_string(), sys_val.to_string()),
            ];
            let env = EnvView {
                exported: &[],
                temp: &vars,
                git_program: Some(Path::new("/usr/bin/git")),
            };
            let cfg = GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx_no_syn)).unwrap();
            assert_eq!(cfg.get("user.name"), Some("Apple Builtin"));
            assert_eq!(cfg.get("core.abbrev"), Some("12"));
        }

        // Explicit GIT_CONFIG_SYSTEM overrides primary layer while keeping unset keys from Apple layer.
        let vars_override = [
            (
                "HOME".to_string(),
                tmp.path.join("home").to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.path.join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
            ("DEVELOPER_DIR".to_string(), String::new()),
            ("SDKROOT".to_string(), String::new()),
            (
                "GIT_CONFIG_SYSTEM".to_string(),
                sys_override.to_string_lossy().into_owned(),
            ),
        ];
        let env_override = EnvView {
            exported: &[],
            temp: &vars_override,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        let cfg =
            GitConfig::load_at_with_ctx(&common, &env_override, None, Some(ctx_no_syn)).unwrap();
        assert_eq!(cfg.get("user.name"), Some("Apple Builtin"));
        assert_eq!(cfg.get("core.abbrev"), Some("9"));

        // GIT_CONFIG_NOSYSTEM parsing & skipping both layers.
        for t in ["1", "true", "TRUE", "yes", "on", "2", "-1"] {
            assert_eq!(parse_nosystem(t), Some(true), "{t}");
        }
        for f in ["", "0", "false", "no", "off"] {
            assert_eq!(parse_nosystem(f), Some(false), "{f:?}");
        }
        for bad in [
            "bogus",
            "99999999999999",
            "-2147483648",
            "+1",
            "08",
            "09",
            "-09",
            "0009",
            "00",
            "07",
            "-0",
        ] {
            assert_eq!(parse_nosystem(bad), None, "{bad}");
            let vars = [
                ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), bad.to_string()),
            ];
            let env = EnvView {
                exported: &[],
                temp: &vars,
                git_program: Some(Path::new("/usr/bin/git")),
            };
            stage("command");
            assert!(GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx_no_syn)).is_none());
            assert_eq!(crate::git::fallback::reason(), "git-env");
        }
        let vars_skip = [
            (
                "HOME".to_string(),
                tmp.path.join("home").to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.path.join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ("DEVELOPER_DIR".to_string(), String::new()),
            ("SDKROOT".to_string(), String::new()),
            (
                "GIT_CONFIG_SYSTEM".to_string(),
                sys_override.to_string_lossy().into_owned(),
            ),
        ];
        let env_skip = EnvView {
            exported: &[],
            temp: &vars_skip,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        let cfg = GitConfig::load_at_with_ctx(&common, &env_skip, None, Some(ctx_no_syn)).unwrap();
        assert_eq!(cfg.get("user.name"), None);
        assert_eq!(cfg.get("core.abbrev"), None);

        // Invalid DEVELOPER_DIR and non-empty SDKROOT fail with git-env.
        let bad_dev = tmp.path.join("not-a-dev-dir");
        write_exec(&bad_dev.join("usr/bin/git"));
        let vars_bad_dev = [
            (
                "DEVELOPER_DIR".to_string(),
                bad_dev.to_string_lossy().into_owned(),
            ),
            ("SDKROOT".to_string(), String::new()),
        ];
        let env_bad_dev = EnvView {
            exported: &[],
            temp: &vars_bad_dev,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        assert_eq!(
            resolve_system_config_plan(Path::new("/usr/bin/git"), &env_bad_dev, &ctx_no_syn, false),
            Err("git-env")
        );
        let vars_sdk = [(
            "SDKROOT".to_string(),
            tmp.path.join("no-sdk").to_string_lossy().into_owned(),
        )];
        let env_sdk = EnvView {
            exported: &[],
            temp: &vars_sdk,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        assert_eq!(
            resolve_system_config_plan(Path::new("/usr/bin/git"), &env_sdk, &ctx_no_syn, false),
            Err("git-env")
        );

        // Broken xcode_select_link fails with config-file.
        let broken_link = tmp.path.join("broken_xcode_select_link");
        symlink(tmp.path.join("missing-dev"), &broken_link).unwrap();
        let ctx_broken = SystemConfigContext {
            xcode_select_link: &broken_link,
            ..ctx_no_syn
        };
        let vars_plain = [
            ("DEVELOPER_DIR".to_string(), String::new()),
            ("SDKROOT".to_string(), String::new()),
        ];
        let env_plain = EnvView {
            exported: &[],
            temp: &vars_plain,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        assert_eq!(
            resolve_system_config_plan(Path::new("/usr/bin/git"), &env_plain, &ctx_broken, false),
            Err("config-file")
        );

        // Missing xcode_select_link (ENOENT) with an Xcode in the default place must safely
        // fall back without guessing CLT/Xcode.
        let missing_link = tmp.path.join("no_such_xcode_select_link");
        let ctx_missing = SystemConfigContext {
            xcode_select_link: &missing_link,
            ..ctx_no_syn
        };
        assert_eq!(
            resolve_system_config_plan(Path::new("/usr/bin/git"), &env_plain, &ctx_missing, false),
            Err("config-file")
        );

        // Without that Xcode, Apple's launcher uses the Command Line Tools. A broken link is
        // still left to git.
        let no_xcode = tmp.path.join("no-Xcode.app");
        let clt_git = Path::new(CLT_DIR).join("usr/bin/git");
        let expected = if clt_git.is_file() {
            Ok(SystemConfigPlan {
                builtin_layer: Some(Path::new(CLT_DIR).join("usr/share/git-core/gitconfig")),
                default_system: PathBuf::from("/etc/gitconfig"),
            })
        } else {
            Err("config-file")
        };
        for no_system in [false, true] {
            let ctx = SystemConfigContext {
                default_xcode_app: &no_xcode,
                ..ctx_missing
            };
            assert_eq!(
                resolve_system_config_plan(Path::new("/usr/bin/git"), &env_plain, &ctx, no_system),
                expected
            );
            let ctx = SystemConfigContext {
                default_xcode_app: &no_xcode,
                ..ctx_broken
            };
            assert_eq!(
                resolve_system_config_plan(Path::new("/usr/bin/git"), &env_plain, &ctx, no_system),
                Err("config-file")
            );
        }

        // DEVELOPER_DIR=<app> normalizes to <app>/Contents/Developer (with or without trailing slash).
        let app_dir = tmp.path.join("FakeXcode.app");
        for raw_app in [
            app_dir.to_string_lossy().into_owned(),
            format!("{}/", app_dir.display()),
        ] {
            let vars_app = [
                (
                    "HOME".to_string(),
                    tmp.path.join("home").to_string_lossy().into_owned(),
                ),
                (
                    "XDG_CONFIG_HOME".to_string(),
                    tmp.path.join("xdg").to_string_lossy().into_owned(),
                ),
                ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
                ("GIT_CONFIG_SYSTEM".to_string(), "/dev/null".to_string()),
                ("DEVELOPER_DIR".to_string(), raw_app.clone()),
                ("SDKROOT".to_string(), String::new()),
            ];
            let env_app = EnvView {
                exported: &[],
                temp: &vars_app,
                git_program: Some(Path::new("/usr/bin/git")),
            };
            assert_eq!(
                resolve_system_config_plan(
                    Path::new("/usr/bin/git"),
                    &env_app,
                    &ctx_missing,
                    false
                ),
                Ok(SystemConfigPlan {
                    builtin_layer: Some(dev.join("usr/share/git-core/gitconfig")),
                    default_system: PathBuf::from("/etc/gitconfig"),
                }),
                "raw_app={raw_app}"
            );
            let cfg =
                GitConfig::load_at_with_ctx(&common, &env_app, None, Some(ctx_missing)).unwrap();
            assert_eq!(cfg.get("user.name"), Some("Apple Builtin"));
            assert_eq!(cfg.get("core.abbrev"), Some("12"));
        }

        // Invalid <app> (missing Info.plist / usr/bin/git) fails with git-env, including under NOSYSTEM=1.
        let broken_app = tmp.path.join("Broken.app");
        std::fs::create_dir_all(broken_app.join("Contents/Developer")).unwrap();
        for nosys in ["", "1"] {
            let vars_broken_app = [
                ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), nosys.to_string()),
                (
                    "DEVELOPER_DIR".to_string(),
                    broken_app.to_string_lossy().into_owned(),
                ),
                ("SDKROOT".to_string(), String::new()),
            ];
            let env_broken_app = EnvView {
                exported: &[],
                temp: &vars_broken_app,
                git_program: Some(Path::new("/usr/bin/git")),
            };
            stage("command");
            assert!(
                GitConfig::load_at_with_ctx(&common, &env_broken_app, None, Some(ctx_missing))
                    .is_none(),
                "nosys={nosys:?}"
            );
            assert_eq!(crate::git::fallback::reason(), "git-env");
        }

        // Fake .app with empty Info.plist fails with git-env even inside apple_dev_roots & NOSYSTEM=1.
        let empty_plist_app = tmp.path.join("EmptyPlist.app");
        let empty_plist_dev = empty_plist_app.join("Contents/Developer");
        write_exec(&empty_plist_dev.join("usr/bin/git"));
        std::fs::write(empty_plist_app.join("Contents/Info.plist"), "").unwrap();
        std::fs::create_dir_all(empty_plist_dev.join("Toolchains/XcodeDefault.xctoolchain"))
            .unwrap();
        std::fs::create_dir_all(empty_plist_dev.join("Platforms")).unwrap();
        for nosys in ["", "1"] {
            let vars_empty = [
                ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), nosys.to_string()),
                (
                    "DEVELOPER_DIR".to_string(),
                    empty_plist_dev.to_string_lossy().into_owned(),
                ),
                ("SDKROOT".to_string(), String::new()),
            ];
            let env_empty = EnvView {
                exported: &[],
                temp: &vars_empty,
                git_program: Some(Path::new("/usr/bin/git")),
            };
            stage("command");
            assert!(
                GitConfig::load_at_with_ctx(&common, &env_empty, None, Some(ctx_missing)).is_none(),
                "empty plist nosys={nosys:?}"
            );
            assert_eq!(crate::git::fallback::reason(), "git-env");
        }

        // Valid .app outside apple_dev_roots is rejected unless it matches xcode_select_link.
        let outside_app = tmp.path.join("Outside.app");
        let outside_dev = outside_app.join("Contents/Developer");
        write_exec(&outside_dev.join("usr/bin/git"));
        std::fs::write(
            outside_app.join("Contents/Info.plist"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        )
        .unwrap();
        std::fs::create_dir_all(outside_dev.join("Toolchains/XcodeDefault.xctoolchain")).unwrap();
        std::fs::create_dir_all(outside_dev.join("Platforms")).unwrap();
        let outside_cfg = outside_dev.join("usr/share/git-core/gitconfig");
        std::fs::create_dir_all(outside_cfg.parent().unwrap()).unwrap();
        std::fs::write(&outside_cfg, "[user]\n\tname = Selected Outside\n").unwrap();
        let ctx_no_roots = SystemConfigContext {
            apple_dev_roots: &[],
            ..ctx_no_syn
        };
        for nosys in ["", "1"] {
            let vars_out = [
                ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), nosys.to_string()),
                (
                    "DEVELOPER_DIR".to_string(),
                    outside_dev.to_string_lossy().into_owned(),
                ),
                ("SDKROOT".to_string(), String::new()),
            ];
            let env_out = EnvView {
                exported: &[],
                temp: &vars_out,
                git_program: Some(Path::new("/usr/bin/git")),
            };
            stage("command");
            assert!(
                GitConfig::load_at_with_ctx(&common, &env_out, None, Some(ctx_no_roots)).is_none(),
                "outside untrusted nosys={nosys:?}"
            );
            assert_eq!(crate::git::fallback::reason(), "git-env");
        }
        let outside_link = tmp.path.join("outside_xcode_select_link");
        symlink(&outside_dev, &outside_link).unwrap();
        let ctx_outside_selected = SystemConfigContext {
            xcode_select_link: &outside_link,
            apple_dev_roots: &[],
            ..ctx_no_syn
        };
        let vars_out_ok = [
            (
                "HOME".to_string(),
                tmp.path.join("home").to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.path.join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
            ("GIT_CONFIG_SYSTEM".to_string(), "/dev/null".to_string()),
            (
                "DEVELOPER_DIR".to_string(),
                outside_dev.to_string_lossy().into_owned(),
            ),
            ("SDKROOT".to_string(), String::new()),
        ];
        let env_out_ok = EnvView {
            exported: &[],
            temp: &vars_out_ok,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        let cfg_out_ok =
            GitConfig::load_at_with_ctx(&common, &env_out_ok, None, Some(ctx_outside_selected))
                .unwrap();
        assert_eq!(cfg_out_ok.get("user.name"), Some("Selected Outside"));

        // Lexical traversal prefix (`<trusted_root>/../Outside.app/...`) that exists on disk
        // and escapes outside `apple_dev_roots` must fail with git-env, including under NOSYSTEM=1;
        // real symlink alias to a trusted Xcode still passes.
        let trusted_sub = tmp.path.join("trusted-root");
        std::fs::create_dir_all(&trusted_sub).unwrap();
        let trusted_sub_s = trusted_sub.to_string_lossy().into_owned();
        let ctx_sub = SystemConfigContext {
            apple_dev_roots: &[trusted_sub_s.as_str()],
            ..ctx_no_syn
        };
        let traversal_dev = format!(
            "{}/../Outside.app/Contents/Developer",
            trusted_sub.display()
        );
        for nosys in ["", "1"] {
            let vars_trav = [
                ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), nosys.to_string()),
                ("DEVELOPER_DIR".to_string(), traversal_dev.clone()),
                ("SDKROOT".to_string(), String::new()),
            ];
            let env_trav = EnvView {
                exported: &[],
                temp: &vars_trav,
                git_program: Some(Path::new("/usr/bin/git")),
            };
            stage("command");
            assert!(
                GitConfig::load_at_with_ctx(&common, &env_trav, None, Some(ctx_sub)).is_none(),
                "traversal nosys={nosys:?}"
            );
            assert_eq!(crate::git::fallback::reason(), "git-env");
        }
        let trusted_alias = tmp.path.join("xcode-alias");
        symlink(&app_dir, &trusted_alias).unwrap();
        let vars_alias = [
            (
                "HOME".to_string(),
                tmp.path.join("home").to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.path.join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
            ("GIT_CONFIG_SYSTEM".to_string(), "/dev/null".to_string()),
            (
                "DEVELOPER_DIR".to_string(),
                trusted_alias.to_string_lossy().into_owned(),
            ),
            ("SDKROOT".to_string(), String::new()),
        ];
        let env_alias = EnvView {
            exported: &[],
            temp: &vars_alias,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        let cfg_alias =
            GitConfig::load_at_with_ctx(&common, &env_alias, None, Some(ctx_missing)).unwrap();
        assert_eq!(cfg_alias.get("user.name"), Some("Apple Builtin"));

        // Synthetic Apple direct usr/bin/git symlink resolves invocation path only when enabled.
        let vars_syn = [
            (
                "HOME".to_string(),
                tmp.path.join("home").to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.path.join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
            ("GIT_CONFIG_SYSTEM".to_string(), "/dev/null".to_string()),
        ];
        let env_syn = EnvView {
            exported: &[],
            temp: &vars_syn,
            git_program: Some(&syn_git),
        };
        assert_eq!(
            resolve_system_config_plan(&syn_git, &env_syn, &ctx_no_syn, false),
            Err("config-file")
        );
        let loaded_syn =
            GitConfig::load_at_with_ctx(&common, &env_syn, None, Some(ctx_syn)).unwrap();
        assert_eq!(loaded_syn.get("user.name"), Some("Synthetic Apple"));
    }

    #[test]
    fn system_config_linux_usr_bin_git_keeps_etc_gitconfig_only() {
        let tmp = UnitTempDir::new("linux-resolver");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();
        let sys_cfg = tmp.path.join("linux-sys.cfg");
        std::fs::write(&sys_cfg, "[user]\n\tname = Linux Sys\n").unwrap();
        let missing_link = tmp.path.join("no_xcode_select_link");
        let ctx_linux = SystemConfigContext {
            is_macos: false,
            xcode_select_link: &missing_link,
            default_xcode_app: Path::new("/"),
            apple_dev_roots: &[],
            homebrew_prefixes: &[],
            allow_synthetic_apple: false,
            ignore_process_env: true,
        };

        let vars = [
            (
                "HOME".to_string(),
                tmp.path.join("home").to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.path.join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
            (
                "GIT_CONFIG_SYSTEM".to_string(),
                sys_cfg.to_string_lossy().into_owned(),
            ),
            ("DEVELOPER_DIR".to_string(), "/no/such/dev".to_string()),
            ("SDKROOT".to_string(), "/no/such/sdk".to_string()),
        ];
        let env = EnvView {
            exported: &[],
            temp: &vars,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        assert_eq!(
            resolve_system_config_plan(Path::new("/usr/bin/git"), &env, &ctx_linux, false),
            Ok(SystemConfigPlan {
                builtin_layer: None,
                default_system: PathBuf::from("/etc/gitconfig"),
            })
        );
        let cfg = GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx_linux)).unwrap();
        assert_eq!(cfg.get("user.name"), Some("Linux Sys"));

        let vars_nosys = [
            (
                "HOME".to_string(),
                tmp.path.join("home").to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.path.join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            (
                "GIT_CONFIG_SYSTEM".to_string(),
                sys_cfg.to_string_lossy().into_owned(),
            ),
            ("DEVELOPER_DIR".to_string(), "/no/such/dev".to_string()),
            ("SDKROOT".to_string(), "/no/such/sdk".to_string()),
        ];
        let env_nosys = EnvView {
            exported: &[],
            temp: &vars_nosys,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        let cfg_nosys =
            GitConfig::load_at_with_ctx(&common, &env_nosys, None, Some(ctx_linux)).unwrap();
        assert_eq!(cfg_nosys.get("user.name"), None);
    }

    #[test]
    fn system_config_homebrew_redirected_bin_dir_and_exec_controls() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = UnitTempDir::new("brew-bin-redirect");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();

        let base_env = [
            (
                "HOME".to_string(),
                tmp.path.join("home").to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                tmp.path.join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
        ];

        let check_prefix = |prefix: &Path| {
            let prefix_s = prefix.to_string_lossy().into_owned();
            let prefixes = [prefix_s.as_str()];
            let ctx = SystemConfigContext {
                is_macos: true,
                xcode_select_link: Path::new("/no/such/xcode_select_link"),
                default_xcode_app: Path::new("/"),
                apple_dev_roots: &[],
                homebrew_prefixes: &prefixes,
                allow_synthetic_apple: false,
                ignore_process_env: true,
            };
            let git_prog = prefix.join("bin/git");
            let env = EnvView {
                exported: &[],
                temp: &base_env,
                git_program: Some(&git_prog),
            };
            let plan = resolve_system_config_plan(&git_prog, &env, &ctx, false);
            stage("command");
            let loaded = GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx));
            (plan, loaded, crate::git::fallback::reason())
        };

        // Control 1: normal installation (real `bin/` dir, executable Cellar git).
        let p_ok = tmp.path.join("p-ok");
        write_exec(&p_ok.join("Cellar/git/2.49/bin/git"));
        std::fs::create_dir_all(p_ok.join("bin")).unwrap();
        symlink("../Cellar/git/2.49/bin/git", p_ok.join("bin/git")).unwrap();
        std::fs::create_dir_all(p_ok.join("etc")).unwrap();
        std::fs::write(p_ok.join("etc/gitconfig"), "[user]\n\tname = OK Brew\n").unwrap();
        let (plan_ok, loaded_ok, _) = check_prefix(&p_ok);
        assert_eq!(
            plan_ok,
            Ok(SystemConfigPlan {
                builtin_layer: None,
                default_system: p_ok.join("etc/gitconfig"),
            })
        );
        assert_eq!(loaded_ok.unwrap().get("user.name"), Some("OK Brew"));

        // Control 2: non-executable Cellar target must fall back with config-file.
        let p_noexec = tmp.path.join("p-noexec");
        let noexec_target = p_noexec.join("Cellar/git/2.49/bin/git");
        write_exec(&noexec_target);
        std::fs::set_permissions(&noexec_target, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::create_dir_all(p_noexec.join("bin")).unwrap();
        symlink("../Cellar/git/2.49/bin/git", p_noexec.join("bin/git")).unwrap();
        let (plan_noexec, loaded_noexec, reason_noexec) = check_prefix(&p_noexec);
        assert_eq!(plan_noexec, Err("config-file"));
        assert!(loaded_noexec.is_none());
        assert_eq!(reason_noexec, "config-file");

        // Regression A: `P/bin -> Q/bin`, `Q/bin/git -> ../Cellar/git/2.49/bin/git`
        // where Q's target is another executable file — must NOT be mistaken for P's install.
        let p_other = tmp.path.join("p-other");
        let q_other = tmp.path.join("q-other");
        write_exec(&p_other.join("Cellar/git/2.49/bin/git"));
        std::fs::create_dir_all(p_other.join("etc")).unwrap();
        std::fs::write(p_other.join("etc/gitconfig"), "[user]\n\tname = Wrong P\n").unwrap();
        write_exec(&q_other.join("Cellar/git/2.49/bin/git"));
        std::fs::create_dir_all(q_other.join("bin")).unwrap();
        symlink("../Cellar/git/2.49/bin/git", q_other.join("bin/git")).unwrap();
        symlink(q_other.join("bin"), p_other.join("bin")).unwrap();
        let (plan_other, loaded_other, reason_other) = check_prefix(&p_other);
        assert_eq!(
            plan_other,
            Err("config-file"),
            "redirected P/bin -> Q/bin (other exec) must not match P"
        );
        assert!(loaded_other.is_none());
        assert_eq!(reason_other, "config-file");

        // Regression B: `P/bin -> Q/bin`, `Q/bin/git -> ../Cellar/git/2.49/bin/git`
        // where Q's target is a directory — must NOT be mistaken for P's install.
        let p_dir = tmp.path.join("p-dir");
        let q_dir = tmp.path.join("q-dir");
        write_exec(&p_dir.join("Cellar/git/2.49/bin/git"));
        std::fs::create_dir_all(p_dir.join("etc")).unwrap();
        std::fs::write(p_dir.join("etc/gitconfig"), "[user]\n\tname = Wrong P\n").unwrap();
        std::fs::create_dir_all(q_dir.join("Cellar/git/2.49/bin/git")).unwrap();
        std::fs::create_dir_all(q_dir.join("bin")).unwrap();
        symlink("../Cellar/git/2.49/bin/git", q_dir.join("bin/git")).unwrap();
        symlink(q_dir.join("bin"), p_dir.join("bin")).unwrap();
        let (plan_dir, loaded_dir, reason_dir) = check_prefix(&p_dir);
        assert_eq!(
            plan_dir,
            Err("config-file"),
            "redirected P/bin -> Q/bin (directory target) must not match P"
        );
        assert!(loaded_dir.is_none());
        assert_eq!(reason_dir, "config-file");
    }

    #[test]
    fn system_config_homebrew_rejects_redirected_cellar_and_double_redirect() {
        use std::os::unix::fs::symlink;
        let tmp = UnitTempDir::new("brew-cellar-redirect");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();

        let q = tmp.path.join("q");
        write_exec(&q.join("Cellar/git/2.49/bin/git"));
        std::fs::create_dir_all(q.join("bin")).unwrap();
        symlink("../Cellar/git/2.49/bin/git", q.join("bin/git")).unwrap();
        std::fs::create_dir_all(q.join("etc")).unwrap();
        std::fs::write(q.join("etc/gitconfig"), "[user]\n\tname = Q Brew\n").unwrap();

        let check = |label: &str, p: &Path| {
            let p_s = p.to_string_lossy().into_owned();
            let prefixes = [p_s.as_str()];
            let ctx = SystemConfigContext {
                is_macos: true,
                xcode_select_link: Path::new("/no/such/xcode_select_link"),
                default_xcode_app: Path::new("/"),
                apple_dev_roots: &[],
                homebrew_prefixes: &prefixes,
                allow_synthetic_apple: false,
                ignore_process_env: true,
            };
            let git_prog = p.join("bin/git");
            for no_system in [false, true] {
                let vars = [
                    ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                    (
                        "GIT_CONFIG_NOSYSTEM".to_string(),
                        if no_system { "1" } else { "" }.to_string(),
                    ),
                ];
                let env = EnvView {
                    exported: &[],
                    temp: &vars,
                    git_program: Some(&git_prog),
                };
                assert_eq!(
                    resolve_system_config_plan(&git_prog, &env, &ctx, no_system),
                    Err("config-file"),
                    "{label} (no_system={no_system}) must be rejected"
                );
                stage("command");
                assert!(
                    GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx)).is_none(),
                    "{label} (no_system={no_system}) must fall back"
                );
                assert_eq!(crate::git::fallback::reason(), "config-file");
            }
        };

        // 1. Double redirect: `P/bin -> Q/bin` AND `P/Cellar -> Q/Cellar`.
        let p_double = tmp.path.join("p-double");
        std::fs::create_dir_all(p_double.join("etc")).unwrap();
        std::fs::write(p_double.join("etc/gitconfig"), "[user]\n\tname = Wrong P\n").unwrap();
        symlink(q.join("bin"), p_double.join("bin")).unwrap();
        symlink(q.join("Cellar"), p_double.join("Cellar")).unwrap();
        check("double-redirect", &p_double);

        // 2. Cellar-only redirect: real `P/bin`, `P/bin/git -> ../Cellar/git/2.49/bin/git`,
        //    `P/Cellar -> Q/Cellar`.
        let p_cellar = tmp.path.join("p-cellar");
        std::fs::create_dir_all(p_cellar.join("bin")).unwrap();
        std::fs::create_dir_all(p_cellar.join("etc")).unwrap();
        std::fs::write(p_cellar.join("etc/gitconfig"), "[user]\n\tname = Wrong P\n").unwrap();
        symlink("../Cellar/git/2.49/bin/git", p_cellar.join("bin/git")).unwrap();
        symlink(q.join("Cellar"), p_cellar.join("Cellar")).unwrap();
        check("cellar-redirect", &p_cellar);

        // 3. `P/Cellar/git -> Q/Cellar/git`.
        let p_cellar_git = tmp.path.join("p-cellar-git");
        std::fs::create_dir_all(p_cellar_git.join("bin")).unwrap();
        std::fs::create_dir_all(p_cellar_git.join("Cellar")).unwrap();
        std::fs::create_dir_all(p_cellar_git.join("etc")).unwrap();
        std::fs::write(
            p_cellar_git.join("etc/gitconfig"),
            "[user]\n\tname = Wrong P\n",
        )
        .unwrap();
        symlink("../Cellar/git/2.49/bin/git", p_cellar_git.join("bin/git")).unwrap();
        symlink(q.join("Cellar/git"), p_cellar_git.join("Cellar/git")).unwrap();
        check("cellar-git-redirect", &p_cellar_git);

        // 4. `P/Cellar/git/2.49 -> Q/Cellar/git/2.49`.
        let p_ver = tmp.path.join("p-ver");
        std::fs::create_dir_all(p_ver.join("bin")).unwrap();
        std::fs::create_dir_all(p_ver.join("Cellar/git")).unwrap();
        std::fs::create_dir_all(p_ver.join("etc")).unwrap();
        std::fs::write(p_ver.join("etc/gitconfig"), "[user]\n\tname = Wrong P\n").unwrap();
        symlink("../Cellar/git/2.49/bin/git", p_ver.join("bin/git")).unwrap();
        symlink(q.join("Cellar/git/2.49"), p_ver.join("Cellar/git/2.49")).unwrap();
        check("cellar-version-redirect", &p_ver);

        // 5. `P/Cellar/git/2.49/bin/git -> Q/Cellar/git/2.49/bin/git`.
        let p_leaf = tmp.path.join("p-leaf");
        std::fs::create_dir_all(p_leaf.join("bin")).unwrap();
        std::fs::create_dir_all(p_leaf.join("Cellar/git/2.49/bin")).unwrap();
        std::fs::create_dir_all(p_leaf.join("etc")).unwrap();
        std::fs::write(p_leaf.join("etc/gitconfig"), "[user]\n\tname = Wrong P\n").unwrap();
        symlink("../Cellar/git/2.49/bin/git", p_leaf.join("bin/git")).unwrap();
        symlink(
            q.join("Cellar/git/2.49/bin/git"),
            p_leaf.join("Cellar/git/2.49/bin/git"),
        )
        .unwrap();
        check("cellar-leaf-redirect", &p_leaf);
    }

    #[test]
    fn system_config_nosystem_still_checks_homebrew_installation() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = UnitTempDir::new("brew-nosystem");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();
        let prefix = tmp.path.join("brew");
        let other = tmp.path.join("other");
        let bin = prefix.join("bin");
        let git = bin.join("git");
        let target = prefix.join("Cellar/git/2.49/bin/git");
        let wrong_target = other.join("Cellar/git/2.49/bin/git");
        write_exec(&target);
        write_exec(&wrong_target);
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(prefix.join("etc")).unwrap();
        // Malformed files must not be opened when skipping system config.
        let system = prefix.join("etc/gitconfig");
        std::fs::write(&system, "[malformed").unwrap();
        let prefixes = [prefix.to_str().unwrap()];
        let ctx = SystemConfigContext {
            is_macos: true,
            xcode_select_link: &tmp.path.join("missing"),
            default_xcode_app: Path::new("/"),
            apple_dev_roots: &[],
            homebrew_prefixes: &prefixes,
            allow_synthetic_apple: true,
            ignore_process_env: true,
        };
        let vars = [
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            (
                "GIT_CONFIG_SYSTEM".to_string(),
                system.to_str().unwrap().to_string(),
            ),
        ];
        let load = |program: &Path, ctx| {
            let env = EnvView {
                exported: &[],
                temp: &vars,
                git_program: Some(program),
            };
            stage("command");
            let loaded = GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx));
            (loaded.is_some(), crate::git::fallback::reason())
        };

        symlink("../Cellar/git/2.49/bin/git", &git).unwrap();
        assert!(
            load(&git, ctx).0,
            "confirmed installation must remain native"
        );
        std::fs::remove_file(&git).unwrap();

        write_exec(&git);
        let copied = load(&git, ctx);
        std::fs::remove_file(&git).unwrap();

        symlink(&wrong_target, &git).unwrap();
        let wrong_link = load(&git, ctx);
        std::fs::remove_file(&git).unwrap();

        symlink(&target, &git).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        let nonexec = load(&git, ctx);
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_file(&git).unwrap();
        std::fs::remove_dir(&bin).unwrap();

        std::fs::create_dir_all(other.join("bin")).unwrap();
        symlink("../Cellar/git/2.49/bin/git", other.join("bin/git")).unwrap();
        symlink(other.join("bin"), &bin).unwrap();
        let redirected = load(&git, ctx);

        let stand_in = tmp.path.join("stand-in/bin/git");
        write_exec(&stand_in);
        assert!(
            load(&stand_in, ctx).0,
            "debug test program must remain usable"
        );
        let unknown = load(
            &stand_in,
            SystemConfigContext {
                allow_synthetic_apple: false,
                ..ctx
            },
        );

        for result in [copied, wrong_link, nonexec, redirected, unknown] {
            assert_eq!(
                result,
                (false, "config-file"),
                "unknown installation cannot be used"
            );
        }
    }

    #[test]
    fn system_config_nosystem_still_checks_selected_apple_tools() {
        use std::os::unix::fs::symlink;
        let tmp = UnitTempDir::new("apple-nosystem");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();
        let link = tmp.path.join("xcode_select_link");
        let dev = tmp.path.join("Test.app/Contents/Developer");
        write_exec(&dev.join("usr/bin/git"));
        std::fs::create_dir_all(dev.join("Platforms")).unwrap();
        std::fs::create_dir_all(dev.join("Toolchains/XcodeDefault.xctoolchain")).unwrap();
        std::fs::write(dev.join("../Info.plist"), "<?xml version=\"1.0\"?>").unwrap();
        let system = dev.join("usr/share/git-core/gitconfig");
        std::fs::create_dir_all(system.parent().unwrap()).unwrap();
        std::fs::write(&system, "[malformed").unwrap();
        let ctx = SystemConfigContext {
            is_macos: true,
            xcode_select_link: &link,
            default_xcode_app: Path::new("/"),
            apple_dev_roots: &[],
            homebrew_prefixes: &[],
            allow_synthetic_apple: true,
            ignore_process_env: true,
        };
        let vars = [
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            (
                "GIT_CONFIG_SYSTEM".to_string(),
                system.to_str().unwrap().to_string(),
            ),
            ("DEVELOPER_DIR".to_string(), String::new()),
            ("SDKROOT".to_string(), String::new()),
        ];
        let env = EnvView {
            exported: &[],
            temp: &vars,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        let load = || {
            stage("command");
            let loaded = GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx));
            (loaded.is_some(), crate::git::fallback::reason())
        };
        let missing = load();
        symlink(tmp.path.join("missing"), &link).unwrap();
        let dangling = load();
        std::fs::remove_file(&link).unwrap();
        symlink(&dev, &link).unwrap();
        assert!(
            load().0,
            "valid selected tools must remain native without reading config"
        );
        assert_eq!([missing, dangling], [(false, "config-file"); 2]);
    }

    #[test]
    fn system_config_no_system_files_exist_stays_native() {
        use std::os::unix::fs::symlink;
        let tmp = UnitTempDir::new("no-system-files");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();
        std::fs::write(common.join("config"), "[user]\n\tname = Repo User\n").unwrap();

        let global_cfg = tmp.path.join("global.cfg");
        std::fs::write(&global_cfg, "[user]\n\temail = global@example.invalid\n").unwrap();
        let missing_sys = tmp.path.join("no-such-system-gitconfig");

        // 1. Homebrew synthetic prefix with missing <prefix>/etc/gitconfig.
        let prefix = tmp.path.join("brew");
        let cellar_git = prefix.join("Cellar/git/2.49.0/bin/git");
        write_exec(&cellar_git);
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        let brew_git = prefix.join("bin/git");
        symlink("../Cellar/git/2.49.0/bin/git", &brew_git).unwrap();
        let prefix_s = prefix.to_string_lossy().into_owned();
        let prefixes = [prefix_s.as_str()];
        let brew_ctx = SystemConfigContext {
            is_macos: true,
            xcode_select_link: &tmp.path.join("missing-link"),
            default_xcode_app: Path::new("/"),
            apple_dev_roots: &[],
            homebrew_prefixes: &prefixes,
            allow_synthetic_apple: false,
            ignore_process_env: true,
        };
        let brew_vars = [
            (
                "GIT_CONFIG_GLOBAL".to_string(),
                global_cfg.to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
        ];
        let brew_env = EnvView {
            exported: &[],
            temp: &brew_vars,
            git_program: Some(&brew_git),
        };
        assert_eq!(
            resolve_system_config_plan(&brew_git, &brew_env, &brew_ctx, false),
            Ok(SystemConfigPlan {
                builtin_layer: None,
                default_system: prefix.join("etc/gitconfig"),
            })
        );
        let brew_loaded = GitConfig::load_at_with_ctx(&common, &brew_env, None, Some(brew_ctx))
            .expect("missing Homebrew system config must stay native");
        assert_eq!(brew_loaded.get("user.name"), Some("Repo User"));
        assert_eq!(
            brew_loaded.get("user.email"),
            Some("global@example.invalid")
        );

        // 2. Apple synthetic developer dir with missing built-in gitconfig and missing main system file.
        let dev = tmp.path.join("EmptyXcode.app/Contents/Developer");
        write_exec(&dev.join("usr/bin/git"));
        std::fs::write(
            tmp.path.join("EmptyXcode.app/Contents/Info.plist"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        )
        .unwrap();
        std::fs::create_dir_all(dev.join("Toolchains/XcodeDefault.xctoolchain")).unwrap();
        std::fs::create_dir_all(dev.join("Platforms")).unwrap();
        let xcode_link = tmp.path.join("xcode_select_link");
        symlink(&dev, &xcode_link).unwrap();
        let apple_ctx = SystemConfigContext {
            is_macos: true,
            xcode_select_link: &xcode_link,
            default_xcode_app: Path::new("/"),
            apple_dev_roots: &[],
            homebrew_prefixes: &[],
            allow_synthetic_apple: false,
            ignore_process_env: true,
        };
        let apple_vars = [
            (
                "GIT_CONFIG_GLOBAL".to_string(),
                global_cfg.to_string_lossy().into_owned(),
            ),
            (
                "GIT_CONFIG_SYSTEM".to_string(),
                missing_sys.to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
            ("DEVELOPER_DIR".to_string(), String::new()),
            ("SDKROOT".to_string(), String::new()),
        ];
        let apple_env = EnvView {
            exported: &[],
            temp: &apple_vars,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        assert_eq!(
            resolve_system_config_plan(Path::new("/usr/bin/git"), &apple_env, &apple_ctx, false),
            Ok(SystemConfigPlan {
                builtin_layer: Some(dev.join("usr/share/git-core/gitconfig")),
                default_system: PathBuf::from("/etc/gitconfig"),
            })
        );
        assert!(!dev.join("usr/share/git-core/gitconfig").exists());
        assert!(!missing_sys.exists());
        let apple_loaded = GitConfig::load_at_with_ctx(&common, &apple_env, None, Some(apple_ctx))
            .expect("missing Apple built-in and main system config must stay native");
        assert_eq!(apple_loaded.get("user.name"), Some("Repo User"));
        assert_eq!(
            apple_loaded.get("user.email"),
            Some("global@example.invalid")
        );

        // 3. Linux /usr/bin/git with missing main system config file.
        let linux_ctx = SystemConfigContext {
            is_macos: false,
            ..apple_ctx
        };
        let linux_loaded = GitConfig::load_at_with_ctx(&common, &apple_env, None, Some(linux_ctx))
            .expect("missing Linux system config must stay native");
        assert_eq!(linux_loaded.get("user.name"), Some("Repo User"));
        assert_eq!(
            linux_loaded.get("user.email"),
            Some("global@example.invalid")
        );
    }

    #[test]
    fn system_config_rejects_unclean_raw_paths() {
        use std::os::unix::fs::symlink;
        let tmp = UnitTempDir::new("raw-spelling");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();

        let app = tmp.path.join("FakeXcode.app");
        let dev = app.join("Contents/Developer");
        write_exec(&dev.join("usr/bin/git"));
        std::fs::write(
            app.join("Contents/Info.plist"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        )
        .unwrap();
        std::fs::create_dir_all(dev.join("Toolchains/XcodeDefault.xctoolchain")).unwrap();
        std::fs::create_dir_all(dev.join("Platforms")).unwrap();
        let builtin = dev.join("usr/share/git-core/gitconfig");
        std::fs::create_dir_all(builtin.parent().unwrap()).unwrap();
        std::fs::write(&builtin, "[user]\n\tname = Apple Builtin\n").unwrap();
        let tmp_root_s = tmp.path.to_string_lossy().into_owned();
        let roots = [tmp_root_s.as_str()];
        let missing_link = tmp.path.join("missing-link");

        fn ctx_for<'a>(link: &'a Path, roots: &'a [&'a str]) -> SystemConfigContext<'a> {
            SystemConfigContext {
                is_macos: true,
                xcode_select_link: link,
                default_xcode_app: Path::new("/"),
                apple_dev_roots: roots,
                homebrew_prefixes: &[],
                allow_synthetic_apple: false,
                ignore_process_env: true,
            }
        }

        // Normal DEVELOPER_DIR forms (no trailing slash or single trailing `/`) pass.
        for ok_dev in [
            dev.to_string_lossy().into_owned(),
            format!("{}/", dev.display()),
            app.to_string_lossy().into_owned(),
            format!("{}/", app.display()),
        ] {
            let vars = [
                ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
                ("GIT_CONFIG_SYSTEM".to_string(), "/dev/null".to_string()),
                ("DEVELOPER_DIR".to_string(), ok_dev.clone()),
                ("SDKROOT".to_string(), String::new()),
            ];
            let env = EnvView {
                exported: &[],
                temp: &vars,
                git_program: Some(Path::new("/usr/bin/git")),
            };
            assert!(
                resolve_system_config_plan(
                    Path::new("/usr/bin/git"),
                    &env,
                    &ctx_for(&missing_link, &roots),
                    false
                )
                .is_ok(),
                "expected ok for DEVELOPER_DIR={ok_dev:?}"
            );
        }

        // Unclean DEVELOPER_DIR raw spellings are rejected before any effect.
        let bad_dev_variants = [
            format!("{}/.", dev.display()),
            format!("{}/./", dev.display()),
            format!("{}//", dev.display()),
            format!("{}/./FakeXcode.app/Contents/Developer", tmp.path.display()),
            format!("{}//FakeXcode.app/Contents/Developer", tmp.path.display()),
            format!("{}/.", app.display()),
            format!("{}//", app.display()),
            format!("{}/./", app.display()),
        ];
        for bad_dev in &bad_dev_variants {
            for no_system in [false, true] {
                let vars = [
                    ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                    (
                        "GIT_CONFIG_NOSYSTEM".to_string(),
                        if no_system { "1" } else { "" }.to_string(),
                    ),
                    ("GIT_CONFIG_SYSTEM".to_string(), "/dev/null".to_string()),
                    ("DEVELOPER_DIR".to_string(), bad_dev.clone()),
                    ("SDKROOT".to_string(), String::new()),
                ];
                let env = EnvView {
                    exported: &[],
                    temp: &vars,
                    git_program: Some(Path::new("/usr/bin/git")),
                };
                assert_eq!(
                    resolve_system_config_plan(
                        Path::new("/usr/bin/git"),
                        &env,
                        &ctx_for(&missing_link, &roots),
                        no_system
                    ),
                    Err("git-env"),
                    "bad DEVELOPER_DIR={bad_dev:?} (no_system={no_system})"
                );
            }
        }

        // xcode_select_link targets: clean absolute (optional single trailing `/`) passes;
        // unclean absolute or relative targets with `..`, `.`, `//`, `/.` fail.
        let link = tmp.path.join("xcode_select_link");
        let vars_link = [
            ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
            ("GIT_CONFIG_SYSTEM".to_string(), "/dev/null".to_string()),
            ("DEVELOPER_DIR".to_string(), String::new()),
            ("SDKROOT".to_string(), String::new()),
        ];
        let env_link = EnvView {
            exported: &[],
            temp: &vars_link,
            git_program: Some(Path::new("/usr/bin/git")),
        };
        for ok_target in [
            dev.to_string_lossy().into_owned(),
            format!("{}/", dev.display()),
        ] {
            let _ = std::fs::remove_file(&link);
            symlink(&ok_target, &link).unwrap();
            assert!(
                resolve_system_config_plan(
                    Path::new("/usr/bin/git"),
                    &env_link,
                    &ctx_for(&link, &roots),
                    false
                )
                .is_ok(),
                "expected ok for xcode_select_link -> {ok_target:?}"
            );
        }
        for bad_target in [
            format!("{}/.", dev.display()),
            format!("{}/./", dev.display()),
            format!("{}//", dev.display()),
            format!("{}/./FakeXcode.app/Contents/Developer", tmp.path.display()),
            format!("{}//FakeXcode.app/Contents/Developer", tmp.path.display()),
            "../FakeXcode.app/Contents/Developer".to_string(),
            "./FakeXcode.app/Contents/Developer".to_string(),
            "FakeXcode.app/Contents/Developer/.".to_string(),
            "FakeXcode.app/Contents/Developer//".to_string(),
        ] {
            let _ = std::fs::remove_file(&link);
            symlink(&bad_target, &link).unwrap();
            for no_system in [false, true] {
                let vars = [
                    ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                    (
                        "GIT_CONFIG_NOSYSTEM".to_string(),
                        if no_system { "1" } else { "" }.to_string(),
                    ),
                    ("GIT_CONFIG_SYSTEM".to_string(), "/dev/null".to_string()),
                    ("DEVELOPER_DIR".to_string(), String::new()),
                    ("SDKROOT".to_string(), String::new()),
                ];
                let env = EnvView {
                    exported: &[],
                    temp: &vars,
                    git_program: Some(Path::new("/usr/bin/git")),
                };
                assert_eq!(
                    resolve_system_config_plan(
                        Path::new("/usr/bin/git"),
                        &env,
                        &ctx_for(&link, &roots),
                        no_system
                    ),
                    Err("config-file"),
                    "bad xcode_select_link -> {bad_target:?} (no_system={no_system})"
                );
            }
        }

        // Unclean GIT_CONFIG_SYSTEM raw spellings fall back with config-file.
        let sys_cfg = tmp.path.join("sys.cfg");
        std::fs::write(&sys_cfg, "[user]\n\tname = Sys\n").unwrap();
        let _ = std::fs::remove_file(&link);
        symlink(&dev, &link).unwrap();
        for bad_sys in [
            format!("{}/.", sys_cfg.display()),
            format!("{}/", sys_cfg.display()),
            format!("{}/./sys.cfg", tmp.path.display()),
            format!("{}//sys.cfg", tmp.path.display()),
            format!("{}/missing/../sys.cfg", tmp.path.display()),
        ] {
            let vars = [
                ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), String::new()),
                ("GIT_CONFIG_SYSTEM".to_string(), bad_sys.clone()),
                ("DEVELOPER_DIR".to_string(), String::new()),
                ("SDKROOT".to_string(), String::new()),
            ];
            let env = EnvView {
                exported: &[],
                temp: &vars,
                git_program: Some(Path::new("/usr/bin/git")),
            };
            stage("command");
            assert!(
                GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx_for(&link, &roots)))
                    .is_none(),
                "bad GIT_CONFIG_SYSTEM={bad_sys:?} must fall back"
            );
            assert_eq!(crate::git::fallback::reason(), "config-file");
        }

        // Unclean `program` raw spellings are rejected before Path::eq / strip_prefix.
        let prefix = tmp.path.join("brew");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        write_exec(&prefix.join("Cellar/git/2.49/bin/git"));
        symlink("../Cellar/git/2.49/bin/git", prefix.join("bin/git")).unwrap();
        let prefix_s = prefix.to_string_lossy().into_owned();
        let prefixes = [prefix_s.as_str()];
        let brew_ctx = SystemConfigContext {
            homebrew_prefixes: &prefixes,
            ..ctx_for(&link, &roots)
        };
        for bad_prog in [
            "/usr/bin/git/",
            "/usr/bin/git/.",
            "/usr/bin//git",
            "/usr/bin/./git",
            "/usr/bin/../bin/git",
        ] {
            let p = Path::new(bad_prog);
            let env = EnvView {
                exported: &[],
                temp: &vars_link,
                git_program: Some(p),
            };
            assert_eq!(
                resolve_system_config_plan(p, &env, &ctx_for(&link, &roots), false),
                Err("config-file"),
                "bad program={bad_prog:?}"
            );
        }
        for bad_brew_prog in [
            format!("{}/bin/git/", prefix.display()),
            format!("{}/bin/git/.", prefix.display()),
            format!("{}/bin//git", prefix.display()),
            format!("{}/./bin/git", prefix.display()),
            format!("{}/bin/../bin/git", prefix.display()),
        ] {
            let p = PathBuf::from(&bad_brew_prog);
            let env = EnvView {
                exported: &[],
                temp: &vars_link,
                git_program: Some(&p),
            };
            assert_eq!(
                resolve_system_config_plan(&p, &env, &brew_ctx, false),
                Err("config-file"),
                "bad brew program={bad_brew_prog:?}"
            );
        }
    }

    #[test]
    fn system_config_homebrew_rejects_unclean_symlink_targets_even_when_hashed() {
        use std::os::unix::fs::symlink;
        let tmp = UnitTempDir::new("brew-link-raw");
        let common = tmp.path.join("repo/.git");
        std::fs::create_dir_all(&common).unwrap();

        let prefix = tmp.path.join("brew");
        let cellar_git = prefix.join("Cellar/git");
        write_exec(&cellar_git.join("2.49/bin/git"));
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(prefix.join("etc")).unwrap();
        std::fs::write(prefix.join("etc/gitconfig"), "[user]\n\tname = Brew\n").unwrap();

        let link = prefix.join("bin/git");
        let prefix_s = prefix.to_string_lossy().into_owned();
        let prefixes = [prefix_s.as_str()];
        let ctx = SystemConfigContext {
            is_macos: true,
            xcode_select_link: Path::new("/no/such/xcode_select_link"),
            default_xcode_app: Path::new("/"),
            apple_dev_roots: &[],
            homebrew_prefixes: &prefixes,
            allow_synthetic_apple: false,
            ignore_process_env: true,
        };

        // Normal relative and absolute symlink targets remain native.
        let abs_ok = format!("{}/2.49/bin/git", cellar_git.display());
        for ok_target in ["../Cellar/git/2.49/bin/git", abs_ok.as_str()] {
            let _ = std::fs::remove_file(&link);
            symlink(ok_target, &link).unwrap();
            for no_system in [false, true] {
                let vars = [
                    ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                    (
                        "GIT_CONFIG_NOSYSTEM".to_string(),
                        if no_system { "1" } else { "" }.to_string(),
                    ),
                ];
                let env = EnvView {
                    exported: &[],
                    temp: &vars,
                    git_program: Some(&link),
                };
                assert_eq!(
                    resolve_system_config_plan(&link, &env, &ctx, no_system),
                    Ok(SystemConfigPlan {
                        builtin_layer: None,
                        default_system: prefix.join("etc/gitconfig"),
                    }),
                    "ok_target={ok_target:?} (no_system={no_system})"
                );
            }
        }

        // Simulate `hash git` populating `Shell::path_cache` while the link is valid.
        let _ = std::fs::remove_file(&link);
        symlink("../Cellar/git/2.49/bin/git", &link).unwrap();
        let mut sh = crate::shell::Shell::new();
        assert!(sh
            .set_var("PATH", format!("{}/bin:/usr/bin:/bin", prefix.display()))
            .is_ok());
        let cached = sh.resolve("git").expect("hash git resolves link");
        assert_eq!(PathBuf::from(&cached), link);

        // Replace the symlink target with unclean spellings; the stale cached path is still
        // handed to `resolve_system_config_plan`, which must reject every one of them.
        let bad_targets = [
            "../Cellar/git/2.49/bin/git/".to_string(),
            "../Cellar/git/2.49/bin/git/.".to_string(),
            "../Cellar/git/2.49/bin/git/./".to_string(),
            "../Cellar/git/2.49/bin/git//".to_string(),
            "../Cellar//git/2.49/bin/git".to_string(),
            "../Cellar/git//2.49/bin/git".to_string(),
            "../Cellar/git/./2.49/bin/git".to_string(),
            "../Cellar/git/../git/2.49/bin/git".to_string(),
            "../Cellar/git/2.49//bin/git".to_string(),
            "../Cellar/git/2.49/./bin/git".to_string(),
            "../Cellar/git/2.49/bin//git".to_string(),
            format!("{}/2.49/bin/git/", cellar_git.display()),
            format!("{}/2.49/bin/git/.", cellar_git.display()),
            format!("{}/Cellar//git/2.49/bin/git", prefix.display()),
            format!("{}/./2.49/bin/git", cellar_git.display()),
            format!("{}/2.49/bin//git", cellar_git.display()),
        ];
        for bad_target in &bad_targets {
            std::fs::remove_file(&link).unwrap();
            symlink(bad_target, &link).unwrap();
            let still_cached = sh.resolve("git").expect("cached path remains in hash");
            assert_eq!(still_cached, cached);
            let cached_path = Path::new(&still_cached);
            for no_system in [false, true] {
                let vars = [
                    ("GIT_CONFIG_GLOBAL".to_string(), "/dev/null".to_string()),
                    (
                        "GIT_CONFIG_NOSYSTEM".to_string(),
                        if no_system { "1" } else { "" }.to_string(),
                    ),
                ];
                let env = EnvView {
                    exported: &[],
                    temp: &vars,
                    git_program: Some(cached_path),
                };
                assert_eq!(
                    resolve_system_config_plan(cached_path, &env, &ctx, no_system),
                    Err("config-file"),
                    "bad_target={bad_target:?} (no_system={no_system})"
                );
                stage("command");
                assert!(
                    GitConfig::load_at_with_ctx(&common, &env, None, Some(ctx)).is_none(),
                    "bad_target={bad_target:?} (no_system={no_system}) must fall back"
                );
                assert_eq!(crate::git::fallback::reason(), "config-file");
            }
        }
    }
}
