//! Decides whether an interactive Rush in a Rusterm tab keeps Rush's shim
//! folder on `PATH` when starting `agy` (#379), matching Rusterm's rule for
//! `wt exec`. Never writes to `agy`'s settings.

use std::ffi::{CString, OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use super::{hangar, Shell};
use crate::raw;

const SHIM_CANDIDATES: [&str; 4] = ["zsh", "rush", "sh", "bash"];
const DEFAULT_REAL_SHELL: &str = "/bin/zsh";
const DEFAULT_SAFE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
const SETTINGS_INPUT_LIMIT: usize = 1024 * 1024;
/// Matches `serde_json::Deserializer`'s default recursion limit of 128:
/// `remaining_depth` starts at 128, decrements on entering each `{` or `[`,
/// and errors when it reaches 0 (127 open containers allowed, 128 rejected).
const MAX_JSON_DEPTH: usize = 127;

/// Whether Rush keeps its shim folder on `PATH` for `agy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    KeepRush,
    LeaveOutRush,
}

#[derive(Default)]
enum Field<T> {
    #[default]
    Missing,
    Valid(T),
    Invalid,
}

#[derive(Clone, Copy)]
enum RuleKind {
    Allow,
    Deny,
    Ask,
}

#[derive(Default)]
struct Permissions {
    allow: Field<Vec<String>>,
    deny: Field<Vec<String>>,
    ask: Field<Vec<String>>,
}

impl Permissions {
    fn set(&mut self, kind: RuleKind, field: Field<Vec<String>>) {
        match kind {
            RuleKind::Allow => self.allow = field,
            RuleKind::Deny => self.deny = field,
            RuleKind::Ask => self.ask = field,
        }
    }
}

#[derive(Default)]
struct Settings {
    enable_terminal_sandbox: Field<bool>,
    agent_mode: Field<String>,
    permissions: Field<Permissions>,
}

#[derive(Clone, Copy)]
enum ObjState {
    KeyOrEnd,
    Key,
    CommaOrEnd,
}

#[derive(Clone, Copy)]
enum ArrState {
    ValueOrEnd,
    Value,
    CommaOrEnd,
}

#[derive(Clone, Copy)]
enum RootTarget {
    Sandbox,
    AgentMode,
    Permissions,
    Ignore,
}

#[derive(Clone, Copy)]
enum PermTarget {
    Rule(RuleKind),
    Ignore,
}

enum Frame {
    Root(ObjState),
    Permissions(ObjState),
    RuleArray {
        state: ArrState,
        kind: RuleKind,
        items: Option<Vec<String>>,
    },
    SkipObject(ObjState),
    SkipArray(ArrState),
}

enum ValueSlot {
    Root(RootTarget),
    Perm(PermTarget),
    RuleItem,
    Ignore,
}

/// Non-recursive strict JSON parser scoped to `agy` settings, matching
/// `serde_json` 1.0 default behavior (recursion limit 128, strict RFC 8259
/// numbers/escapes/surrogates/control chars/whitespace, last duplicate key wins).
struct SettingsParser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SettingsParser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Result<(), ()> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(())
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, ()> {
        let slice = self.bytes.get(self.pos..self.pos + 4).ok_or(())?;
        let mut val: u16 = 0;
        for &b in slice {
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err(()),
            };
            val = (val << 4) | d;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_string_into(&mut self, mut out: Option<&mut String>) -> Result<(), ()> {
        if self.peek() != Some(b'"') {
            return Err(());
        }
        self.pos += 1;
        while let Some(b) = self.peek() {
            if b == b'"' {
                self.pos += 1;
                return Ok(());
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self.peek().ok_or(())?;
                self.pos += 1;
                let ch = match esc {
                    b'"' => '"',
                    b'\\' => '\\',
                    b'/' => '/',
                    b'b' => '\x08',
                    b'f' => '\x0c',
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'u' => {
                        let cp = self.parse_hex4()?;
                        if (0xDC00..=0xDFFF).contains(&cp) {
                            return Err(());
                        }
                        let codepoint = if (0xD800..=0xDBFF).contains(&cp) {
                            if !self.bytes[self.pos..].starts_with(b"\\u") {
                                return Err(());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(());
                            }
                            0x10000 + (((cp as u32 - 0xD800) << 10) | (low as u32 - 0xDC00))
                        } else {
                            cp as u32
                        };
                        char::from_u32(codepoint).ok_or(())?
                    }
                    _ => return Err(()),
                };
                if let Some(s) = out.as_deref_mut() {
                    s.push(ch);
                }
            } else {
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if matches!(c, b'"' | b'\\') {
                        break;
                    }
                    if c < 0x20 {
                        return Err(());
                    }
                    self.pos += 1;
                }
                if let Some(s) = out.as_deref_mut() {
                    s.push_str(&self.text[start..self.pos]);
                }
            }
        }
        Err(())
    }

    fn parse_string(&mut self) -> Result<String, ()> {
        let mut s = String::new();
        self.parse_string_into(Some(&mut s))?;
        Ok(s)
    }

    fn skip_string(&mut self) -> Result<(), ()> {
        self.parse_string_into(None)
    }

    fn parse_number(&mut self) -> Result<(), ()> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let first = self.peek().ok_or(())?;
        self.pos += 1;
        let mut significand: u64;
        let mut overflowed = false;
        let mut exp_before_dot: i32 = 0;

        match first {
            b'0' => {
                if self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    return Err(());
                }
                significand = 0;
            }
            b'1'..=b'9' => {
                significand = (first - b'0') as u64;
                while let Some(b) = self.peek() {
                    if !b.is_ascii_digit() {
                        break;
                    }
                    self.pos += 1;
                    let digit = (b - b'0') as u64;
                    if !overflowed {
                        if let Some(next) = significand
                            .checked_mul(10)
                            .and_then(|v| v.checked_add(digit))
                        {
                            significand = next;
                        } else {
                            overflowed = true;
                            exp_before_dot = exp_before_dot.saturating_add(1);
                        }
                    } else {
                        exp_before_dot = exp_before_dot.saturating_add(1);
                    }
                }
            }
            _ => return Err(()),
        }

        let mut exp_after_dot: i32 = 0;
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let mut has_digit = false;
            while let Some(b) = self.peek() {
                if !b.is_ascii_digit() {
                    break;
                }
                has_digit = true;
                self.pos += 1;
                let digit = (b - b'0') as u64;
                if !overflowed {
                    if let Some(next) = significand
                        .checked_mul(10)
                        .and_then(|v| v.checked_add(digit))
                    {
                        significand = next;
                        exp_after_dot = exp_after_dot.saturating_sub(1);
                    } else {
                        overflowed = true;
                    }
                }
            }
            if !has_digit {
                return Err(());
            }
        }

        let mut final_exp = exp_before_dot.saturating_add(exp_after_dot);
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            let positive_exp = match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    true
                }
                Some(b'-') => {
                    self.pos += 1;
                    false
                }
                _ => true,
            };
            let first_exp = self.peek().ok_or(())?;
            if !first_exp.is_ascii_digit() {
                return Err(());
            }
            self.pos += 1;
            let mut exp = (first_exp - b'0') as i32;
            while let Some(b) = self.peek() {
                if !b.is_ascii_digit() {
                    break;
                }
                self.pos += 1;
                let digit = (b - b'0') as i32;
                if let Some(next) = exp.checked_mul(10).and_then(|v| v.checked_add(digit)) {
                    exp = next;
                } else {
                    if significand != 0 && positive_exp {
                        return Err(());
                    }
                    while self.peek().is_some_and(|d| d.is_ascii_digit()) {
                        self.pos += 1;
                    }
                    return Ok(());
                }
            }
            final_exp = if positive_exp {
                final_exp.saturating_add(exp)
            } else {
                final_exp.saturating_sub(exp)
            };
        }

        if significand == 0 || final_exp < 0 {
            return Ok(());
        }
        if final_exp > 308 {
            return Err(());
        }
        // Mirror serde_json's default `f64_from_parts`: multiply `significand as f64`
        // by the exact IEEE-754 power of 10 (`POW10[final_exp]`) and reject infinity.
        let pow: f64 = format!("1e{final_exp}").parse().map_err(|_| ())?;
        if ((significand as f64) * pow).is_infinite() {
            return Err(());
        }
        Ok(())
    }

    fn parse_settings(&mut self) -> Result<Settings, ()> {
        let mut settings = Settings::default();
        self.skip_ws();
        if self.peek() != Some(b'{') {
            return Err(());
        }
        self.pos += 1;
        let mut stack = vec![Frame::Root(ObjState::KeyOrEnd)];

        while let Some(frame) = stack.last_mut() {
            self.skip_ws();
            let slot = match frame {
                Frame::Root(state) => match *state {
                    ObjState::KeyOrEnd if self.peek() == Some(b'}') => {
                        self.pos += 1;
                        stack.pop();
                        continue;
                    }
                    ObjState::KeyOrEnd | ObjState::Key => {
                        let key = self.parse_string()?;
                        self.skip_ws();
                        if self.peek() != Some(b':') {
                            return Err(());
                        }
                        self.pos += 1;
                        *state = ObjState::CommaOrEnd;
                        let target = match key.as_str() {
                            "enableTerminalSandbox" => RootTarget::Sandbox,
                            "agentMode" => RootTarget::AgentMode,
                            "permissions" => RootTarget::Permissions,
                            _ => RootTarget::Ignore,
                        };
                        ValueSlot::Root(target)
                    }
                    ObjState::CommaOrEnd => match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                            *state = ObjState::Key;
                            continue;
                        }
                        Some(b'}') => {
                            self.pos += 1;
                            stack.pop();
                            continue;
                        }
                        _ => return Err(()),
                    },
                },
                Frame::Permissions(state) => match *state {
                    ObjState::KeyOrEnd if self.peek() == Some(b'}') => {
                        self.pos += 1;
                        stack.pop();
                        continue;
                    }
                    ObjState::KeyOrEnd | ObjState::Key => {
                        let key = self.parse_string()?;
                        self.skip_ws();
                        if self.peek() != Some(b':') {
                            return Err(());
                        }
                        self.pos += 1;
                        *state = ObjState::CommaOrEnd;
                        let target = match key.as_str() {
                            "allow" => PermTarget::Rule(RuleKind::Allow),
                            "deny" => PermTarget::Rule(RuleKind::Deny),
                            "ask" => PermTarget::Rule(RuleKind::Ask),
                            _ => PermTarget::Ignore,
                        };
                        ValueSlot::Perm(target)
                    }
                    ObjState::CommaOrEnd => match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                            *state = ObjState::Key;
                            continue;
                        }
                        Some(b'}') => {
                            self.pos += 1;
                            stack.pop();
                            continue;
                        }
                        _ => return Err(()),
                    },
                },
                Frame::RuleArray { state, kind, items } => match *state {
                    ArrState::ValueOrEnd if self.peek() == Some(b']') => {
                        self.pos += 1;
                        let finished_kind = *kind;
                        let finished_items = items.take();
                        stack.pop();
                        if let Field::Valid(perms) = &mut settings.permissions {
                            perms.set(
                                finished_kind,
                                finished_items.map_or(Field::Invalid, Field::Valid),
                            );
                        }
                        continue;
                    }
                    ArrState::ValueOrEnd | ArrState::Value => {
                        *state = ArrState::CommaOrEnd;
                        ValueSlot::RuleItem
                    }
                    ArrState::CommaOrEnd => match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                            *state = ArrState::Value;
                            continue;
                        }
                        Some(b']') => {
                            self.pos += 1;
                            let finished_kind = *kind;
                            let finished_items = items.take();
                            stack.pop();
                            if let Field::Valid(perms) = &mut settings.permissions {
                                perms.set(
                                    finished_kind,
                                    finished_items.map_or(Field::Invalid, Field::Valid),
                                );
                            }
                            continue;
                        }
                        _ => return Err(()),
                    },
                },
                Frame::SkipObject(state) => match *state {
                    ObjState::KeyOrEnd if self.peek() == Some(b'}') => {
                        self.pos += 1;
                        stack.pop();
                        continue;
                    }
                    ObjState::KeyOrEnd | ObjState::Key => {
                        self.skip_string()?;
                        self.skip_ws();
                        if self.peek() != Some(b':') {
                            return Err(());
                        }
                        self.pos += 1;
                        *state = ObjState::CommaOrEnd;
                        ValueSlot::Ignore
                    }
                    ObjState::CommaOrEnd => match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                            *state = ObjState::Key;
                            continue;
                        }
                        Some(b'}') => {
                            self.pos += 1;
                            stack.pop();
                            continue;
                        }
                        _ => return Err(()),
                    },
                },
                Frame::SkipArray(state) => match *state {
                    ArrState::ValueOrEnd if self.peek() == Some(b']') => {
                        self.pos += 1;
                        stack.pop();
                        continue;
                    }
                    ArrState::ValueOrEnd | ArrState::Value => {
                        *state = ArrState::CommaOrEnd;
                        ValueSlot::Ignore
                    }
                    ArrState::CommaOrEnd => match self.peek() {
                        Some(b',') => {
                            self.pos += 1;
                            *state = ArrState::Value;
                            continue;
                        }
                        Some(b']') => {
                            self.pos += 1;
                            stack.pop();
                            continue;
                        }
                        _ => return Err(()),
                    },
                },
            };

            self.skip_ws();
            let b = self.peek().ok_or(())?;
            match b {
                b'{' => {
                    if stack.len() >= MAX_JSON_DEPTH {
                        return Err(());
                    }
                    self.pos += 1;
                    match slot {
                        ValueSlot::Root(RootTarget::Permissions) => {
                            settings.permissions = Field::Valid(Permissions::default());
                            stack.push(Frame::Permissions(ObjState::KeyOrEnd));
                        }
                        ValueSlot::Root(RootTarget::Sandbox) => {
                            settings.enable_terminal_sandbox = Field::Invalid;
                            stack.push(Frame::SkipObject(ObjState::KeyOrEnd));
                        }
                        ValueSlot::Root(RootTarget::AgentMode) => {
                            settings.agent_mode = Field::Invalid;
                            stack.push(Frame::SkipObject(ObjState::KeyOrEnd));
                        }
                        ValueSlot::Perm(PermTarget::Rule(kind)) => {
                            if let Field::Valid(perms) = &mut settings.permissions {
                                perms.set(kind, Field::Invalid);
                            }
                            stack.push(Frame::SkipObject(ObjState::KeyOrEnd));
                        }
                        ValueSlot::RuleItem => {
                            if let Some(Frame::RuleArray { items, .. }) = stack.last_mut() {
                                *items = None;
                            }
                            stack.push(Frame::SkipObject(ObjState::KeyOrEnd));
                        }
                        ValueSlot::Root(RootTarget::Ignore)
                        | ValueSlot::Perm(PermTarget::Ignore)
                        | ValueSlot::Ignore => {
                            stack.push(Frame::SkipObject(ObjState::KeyOrEnd));
                        }
                    }
                }
                b'[' => {
                    if stack.len() >= MAX_JSON_DEPTH {
                        return Err(());
                    }
                    self.pos += 1;
                    match slot {
                        ValueSlot::Perm(PermTarget::Rule(kind)) => {
                            stack.push(Frame::RuleArray {
                                state: ArrState::ValueOrEnd,
                                kind,
                                items: Some(Vec::new()),
                            });
                        }
                        ValueSlot::Root(RootTarget::Sandbox) => {
                            settings.enable_terminal_sandbox = Field::Invalid;
                            stack.push(Frame::SkipArray(ArrState::ValueOrEnd));
                        }
                        ValueSlot::Root(RootTarget::AgentMode) => {
                            settings.agent_mode = Field::Invalid;
                            stack.push(Frame::SkipArray(ArrState::ValueOrEnd));
                        }
                        ValueSlot::Root(RootTarget::Permissions) => {
                            settings.permissions = Field::Invalid;
                            stack.push(Frame::SkipArray(ArrState::ValueOrEnd));
                        }
                        ValueSlot::RuleItem => {
                            if let Some(Frame::RuleArray { items, .. }) = stack.last_mut() {
                                *items = None;
                            }
                            stack.push(Frame::SkipArray(ArrState::ValueOrEnd));
                        }
                        ValueSlot::Root(RootTarget::Ignore)
                        | ValueSlot::Perm(PermTarget::Ignore)
                        | ValueSlot::Ignore => {
                            stack.push(Frame::SkipArray(ArrState::ValueOrEnd));
                        }
                    }
                }
                b'"' => match slot {
                    ValueSlot::Root(RootTarget::AgentMode) => {
                        settings.agent_mode = Field::Valid(self.parse_string()?);
                    }
                    ValueSlot::RuleItem => {
                        let need_string =
                            matches!(stack.last(), Some(Frame::RuleArray { items: Some(_), .. }));
                        if need_string {
                            let s = self.parse_string()?;
                            if let Some(Frame::RuleArray {
                                items: Some(list), ..
                            }) = stack.last_mut()
                            {
                                list.push(s);
                            }
                        } else {
                            self.skip_string()?;
                        }
                    }
                    ValueSlot::Root(RootTarget::Sandbox) => {
                        self.skip_string()?;
                        settings.enable_terminal_sandbox = Field::Invalid;
                    }
                    ValueSlot::Root(RootTarget::Permissions) => {
                        self.skip_string()?;
                        settings.permissions = Field::Invalid;
                    }
                    ValueSlot::Perm(PermTarget::Rule(kind)) => {
                        self.skip_string()?;
                        if let Field::Valid(perms) = &mut settings.permissions {
                            perms.set(kind, Field::Invalid);
                        }
                    }
                    ValueSlot::Root(RootTarget::Ignore)
                    | ValueSlot::Perm(PermTarget::Ignore)
                    | ValueSlot::Ignore => {
                        self.skip_string()?;
                    }
                },
                b't' | b'f' => {
                    let val = if b == b't' {
                        self.expect_lit(b"true")?;
                        true
                    } else {
                        self.expect_lit(b"false")?;
                        false
                    };
                    match slot {
                        ValueSlot::Root(RootTarget::Sandbox) => {
                            settings.enable_terminal_sandbox = Field::Valid(val);
                        }
                        ValueSlot::Root(RootTarget::AgentMode) => {
                            settings.agent_mode = Field::Invalid;
                        }
                        ValueSlot::Root(RootTarget::Permissions) => {
                            settings.permissions = Field::Invalid;
                        }
                        ValueSlot::Perm(PermTarget::Rule(kind)) => {
                            if let Field::Valid(perms) = &mut settings.permissions {
                                perms.set(kind, Field::Invalid);
                            }
                        }
                        ValueSlot::RuleItem => {
                            if let Some(Frame::RuleArray { items, .. }) = stack.last_mut() {
                                *items = None;
                            }
                        }
                        ValueSlot::Root(RootTarget::Ignore)
                        | ValueSlot::Perm(PermTarget::Ignore)
                        | ValueSlot::Ignore => {}
                    }
                }
                b'n' => {
                    self.expect_lit(b"null")?;
                    mark_invalid(&mut settings, &mut stack, slot);
                }
                b'-' | b'0'..=b'9' => {
                    self.parse_number()?;
                    mark_invalid(&mut settings, &mut stack, slot);
                }
                _ => return Err(()),
            }
        }

        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(());
        }
        Ok(settings)
    }
}

fn mark_invalid(settings: &mut Settings, stack: &mut [Frame], slot: ValueSlot) {
    match slot {
        ValueSlot::Root(RootTarget::Sandbox) => settings.enable_terminal_sandbox = Field::Invalid,
        ValueSlot::Root(RootTarget::AgentMode) => settings.agent_mode = Field::Invalid,
        ValueSlot::Root(RootTarget::Permissions) => settings.permissions = Field::Invalid,
        ValueSlot::Perm(PermTarget::Rule(kind)) => {
            if let Field::Valid(perms) = &mut settings.permissions {
                perms.set(kind, Field::Invalid);
            }
        }
        ValueSlot::RuleItem => {
            if let Some(Frame::RuleArray { items, .. }) = stack.last_mut() {
                *items = None;
            }
        }
        ValueSlot::Root(RootTarget::Ignore)
        | ValueSlot::Perm(PermTarget::Ignore)
        | ValueSlot::Ignore => {}
    }
}

fn parse_rule(rule: &str) -> Option<(&str, &str)> {
    let open = rule.find('(')?;
    let target = rule.strip_suffix(')')?;
    Some((&rule[..open], &target[open + 1..]))
}

fn has_parent_dir(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

fn rule_allows_folder(target: &str, folder: &Path) -> bool {
    if target == "*" {
        return true;
    }
    let rule_path = Path::new(target);
    rule_path.is_absolute() && !has_parent_dir(rule_path) && folder.starts_with(rule_path)
}

fn rule_blocks_folder(target: &str, folder: &Path) -> bool {
    if target == "*" || target.starts_with('~') || target.contains(['*', '?', '[']) {
        return true;
    }
    let rule_path = Path::new(target);
    if !rule_path.is_absolute() || has_parent_dir(rule_path) {
        return true;
    }
    folder.starts_with(rule_path) || rule_path.starts_with(folder)
}

fn string_slice(field: &Field<Vec<String>>) -> Result<&[String], ()> {
    match field {
        Field::Missing => Ok(&[]),
        Field::Valid(items) => Ok(items.as_slice()),
        Field::Invalid => Err(()),
    }
}

/// Decides from `agy`'s `settings.json` text, command-line arguments, the shim
/// folder, and the real folder that the shims point to.
pub(super) fn decide(
    settings: Option<&str>,
    args: &[String],
    shims_dir: &Path,
    real_dir: &Path,
) -> Decision {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let flags = &args[..end];
    if flags
        .iter()
        .any(|a| a == "--settings" || a.starts_with("--settings="))
    {
        return Decision::LeaveOutRush;
    }
    let has_sandbox_or_mode = flags.iter().any(|a| {
        a == "--sandbox" || a.starts_with("--sandbox=") || a == "--mode" || a.starts_with("--mode=")
    });

    let Some(text) = settings else {
        return Decision::LeaveOutRush;
    };
    let Ok(parsed) = SettingsParser::new(text).parse_settings() else {
        return Decision::LeaveOutRush;
    };

    let sandbox_off = match parsed.enable_terminal_sandbox {
        Field::Missing => false,
        Field::Valid(v) => !v,
        Field::Invalid => return Decision::LeaveOutRush,
    };
    let non_auto_mode = match parsed.agent_mode {
        Field::Missing => false,
        Field::Valid(ref mode) => mode != "auto",
        Field::Invalid => return Decision::LeaveOutRush,
    };

    let allowed_by_rules = match &parsed.permissions {
        Field::Missing => false,
        Field::Invalid => return Decision::LeaveOutRush,
        Field::Valid(perms) => {
            let Ok(allow) = string_slice(&perms.allow) else {
                return Decision::LeaveOutRush;
            };
            let Ok(deny) = string_slice(&perms.deny) else {
                return Decision::LeaveOutRush;
            };
            let Ok(ask) = string_slice(&perms.ask) else {
                return Decision::LeaveOutRush;
            };
            let covers = |folder: &Path| {
                allow.iter().any(|rule| {
                    parse_rule(rule).is_some_and(|(action, target)| {
                        matches!(action, "read_file" | "write_file")
                            && rule_allows_folder(target, folder)
                    })
                })
            };
            let blocked = |folder: &Path| {
                deny.iter().chain(ask.iter()).any(|rule| {
                    parse_rule(rule).is_some_and(|(action, target)| {
                        action == "read_file" && rule_blocks_folder(target, folder)
                    })
                })
            };
            covers(shims_dir) && covers(real_dir) && !blocked(shims_dir) && !blocked(real_dir)
        }
    };

    if allowed_by_rules || (sandbox_off && non_auto_mode && !has_sandbox_or_mode) {
        Decision::KeepRush
    } else {
        Decision::LeaveOutRush
    }
}

/// Reads `<home>/.gemini/antigravity-cli/settings.json` safely, following
/// symlinks and returning `None` if missing, non-regular, unreadable,
/// oversized, or not UTF-8.
fn read_settings(home: &Path) -> Option<String> {
    let path = home.join(".gemini/antigravity-cli/settings.json");
    let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    let result = (|| {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return None;
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return None;
        }
        if st.st_size < 0 || (st.st_size as u64) > (SETTINGS_INPUT_LIMIT as u64) {
            return None;
        }
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = unsafe { libc::read(fd, chunk.as_mut_ptr() as *mut libc::c_void, chunk.len()) };
            if n == 0 {
                break;
            }
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return None;
            }
            let n = n as usize;
            if buf.len().saturating_add(n) > SETTINGS_INPUT_LIMIT {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        String::from_utf8(buf).ok()
    })();
    unsafe {
        libc::close(fd);
    }
    result
}

/// Resolves the real folder that the shims inside `shims_dir` point to.
fn real_shim_dir(shims_dir: &Path) -> Option<PathBuf> {
    SHIM_CANDIDATES.iter().find_map(|name| {
        let target = fs::canonicalize(shims_dir.join(name)).ok()?;
        target.parent().map(Path::to_owned)
    })
}

fn same_dir(candidate: &Path, shims_dir: &Path, shims_canon: Option<&Path>) -> bool {
    if candidate == shims_dir {
        return true;
    }
    let Some(shims_canon) = shims_canon else {
        return false;
    };
    fs::canonicalize(candidate).is_ok_and(|canon| canon == shims_canon)
}

/// Removes every `PATH` entry that is `shims_dir` (exact or canonical path),
/// preserving the order of the remaining entries. An empty `PATH` entry is
/// treated as the current directory only during `PATH` filtering; when no
/// entries remain after filtering, falls back to [`DEFAULT_SAFE_PATH`] so a
/// child process does not interpret an empty `PATH` as the current directory.
fn strip_shims_from_path(path: &OsStr, shims_dir: &Path) -> OsString {
    let shims_canon = fs::canonicalize(shims_dir).ok();
    let kept: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|entry| {
            let candidate = if entry.as_os_str().is_empty() {
                Path::new(".")
            } else {
                entry.as_path()
            };
            !same_dir(candidate, shims_dir, shims_canon.as_deref())
        })
        .collect();
    if kept.is_empty() {
        return OsString::from(DEFAULT_SAFE_PATH);
    }
    std::env::join_paths(kept).unwrap_or_else(|_| OsString::from(DEFAULT_SAFE_PATH))
}

/// Returns the real shell (`login_shell` or `/bin/zsh`) when `shell` points
/// into `shims_dir` (exact or canonical path), or `None` otherwise. Bare names
/// without a directory component (e.g. `SHELL=fish`) are left unchanged.
fn real_shell_if_shim(
    shell: Option<&OsStr>,
    shims_dir: &Path,
    login_shell: Option<&OsStr>,
) -> Option<OsString> {
    let shell_path = Path::new(shell?);
    let parent = shell_path.parent()?;
    if parent.as_os_str().is_empty() {
        return None;
    }
    let shims_canon = fs::canonicalize(shims_dir).ok();
    if !same_dir(parent, shims_dir, shims_canon.as_deref()) {
        return None;
    }
    let fallback = login_shell
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| OsStr::new(DEFAULT_REAL_SHELL));
    Some(fallback.to_os_string())
}

/// Returns per-process `PATH` (and optional `SHELL`) overrides when an
/// interactive Rush (or a subshell forked from it) inside a new `RUSTERM_*`
/// tab launches `agy` without sandbox read rules for Rush's shims and binary
/// folder.
pub(super) fn env_overrides(
    shell: &Shell,
    argv: &[String],
    cargs: &[CString],
    temp: &[(String, String)],
) -> Vec<(String, String)> {
    let Some(command) = argv.first() else {
        return Vec::new();
    };
    if command != "agy" {
        return Vec::new();
    }
    let Some(names) = hangar::rusterm_names(shell) else {
        return Vec::new();
    };
    let value = |name: &str| {
        temp.iter()
            .rev()
            .find(|(key, _)| key == name)
            .map_or_else(|| shell.var_str(name), |(_, v)| v.as_str())
    };
    if value(names.session).parse::<u64>().is_err() || value(names.socket).is_empty() {
        return Vec::new();
    }
    let shims_str = value("RUSH_SHIM_DIR");
    if shims_str.is_empty() {
        return Vec::new();
    }
    let shims_os = raw::os(shims_str);
    let shims_dir = Path::new(&*shims_os);
    let final_args: Vec<String> = cargs
        .iter()
        .skip(1)
        .map(|c| String::from_utf8_lossy(c.as_bytes()).into_owned())
        .collect();
    let decision = match real_shim_dir(shims_dir) {
        Some(real_dir) => {
            let home_str = value("HOME");
            let settings = if home_str.is_empty() {
                None
            } else {
                let home_os = raw::os(home_str);
                read_settings(Path::new(&*home_os))
            };
            decide(settings.as_deref(), &final_args, shims_dir, &real_dir)
        }
        None => Decision::LeaveOutRush,
    };
    if decision == Decision::KeepRush {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(2);
    let is_exported_or_temp = |name: &str| {
        temp.iter().any(|(k, _)| k == name) || shell.vars.get(name).is_some_and(|v| v.exported)
    };
    if is_exported_or_temp("PATH") {
        let path_os = raw::os(value("PATH"));
        let stripped = strip_shims_from_path(path_os.as_ref(), shims_dir);
        out.push(("PATH".to_owned(), raw::string(stripped.as_bytes().to_vec())));
    }
    if is_exported_or_temp("SHELL") {
        let shell_os = raw::os(value("SHELL"));
        let login_str = value("RUSH_LOGIN_SHELL");
        let login_os = if login_str.is_empty() {
            None
        } else {
            Some(raw::os(login_str))
        };
        if let Some(real_shell) =
            real_shell_if_shim(Some(shell_os.as_ref()), shims_dir, login_os.as_deref())
        {
            out.push((
                "SHELL".to_owned(),
                raw::string(real_shell.as_bytes().to_vec()),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    const SHIMS: &str = "/Users/alice/.rusterm/rush/shims";
    const REAL: &str = "/Users/alice/.rusterm/rush/bin/0.9.4";

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(format!("/tmp/rush-agy-shell-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn decide_table() {
        let shims = Path::new(SHIMS);
        let real = Path::new(REAL);
        let cases: Vec<(&str, Option<&str>, &[&str], Decision)> = vec![
            // --- permissions.allow ---
            (
                "both exact read_file",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shims)","read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
                ),
                &[],
                Decision::KeepRush,
            ),
            (
                "both exact write_file",
                Some(
                    r#"{"permissions":{"allow":["write_file(/Users/alice/.rusterm/rush/shims)","write_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
                ),
                &[],
                Decision::KeepRush,
            ),
            (
                "mixed read_file and write_file",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shims)","write_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
                ),
                &[],
                Decision::KeepRush,
            ),
            (
                "parent folder on component border",
                Some(r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"]}}"#),
                &[],
                Decision::KeepRush,
            ),
            (
                "wildcard read_file(*)",
                Some(r#"{"permissions":{"allow":["read_file(*)"]}}"#),
                &[],
                Decision::KeepRush,
            ),
            (
                "wildcard write_file(*)",
                Some(r#"{"permissions":{"allow":["write_file(*)"]}}"#),
                &[],
                Decision::KeepRush,
            ),
            (
                "root slash covers both",
                Some(r#"{"permissions":{"allow":["read_file(/)"]}}"#),
                &[],
                Decision::KeepRush,
            ),
            (
                "sibling prefix not on border",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shim)","read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "only shims allowed",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shims)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "only real dir allowed",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "relative path does not count",
                Some(
                    r#"{"permissions":{"allow":["read_file(.rusterm/rush/shims)","read_file(.rusterm/rush/bin/0.9.4)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "parent dir traversal in allow does not count",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush/shims/../shims)","read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "command rule does not count",
                Some(r#"{"permissions":{"allow":["command(*)"]}}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            // --- permissions.deny / ask ---
            (
                "deny read_file on shims",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/.rusterm/rush/shims)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file on real dir",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/.rusterm/rush/bin/0.9.4)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file on parent",
                Some(
                    r#"{"permissions":{"allow":["read_file(*)"],"deny":["read_file(/Users/alice/.rusterm)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file inside shims",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/.rusterm/rush/shims/zsh)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file(*)",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(*)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "ask read_file on shims",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(/Users/alice/.rusterm/rush/shims)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "ask read_file inside real dir",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(/Users/alice/.rusterm/rush/bin/0.9.4/rush)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file with dotdot blocks conservatively",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/../alice/.rusterm/rush/shims)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file with tilde blocks conservatively",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(~/.rusterm)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "ask read_file with tilde blocks conservatively",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(~/other)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file with relative path blocks conservatively",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(.rusterm/rush)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "ask read_file with relative path blocks conservatively",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(foo/bar)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file with star glob blocks conservatively",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/*/rush)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "ask read_file with question glob blocks conservatively",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"ask":["read_file(/Users/alic?/rush)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file with bracket glob blocks conservatively",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/[a-z]*)"]}}"#,
                ),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny read_file on unrelated sibling keeps rush",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["read_file(/Users/alice/.rusterm/rush-other)"]}}"#,
                ),
                &[],
                Decision::KeepRush,
            ),
            (
                "deny write_file does not block read",
                Some(
                    r#"{"permissions":{"allow":["read_file(/Users/alice/.rusterm/rush)"],"deny":["write_file(/Users/alice/.rusterm/rush/shims)"]}}"#,
                ),
                &[],
                Decision::KeepRush,
            ),
            // --- sandbox surely off ---
            (
                "sandbox false and agentMode empty",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":""}"#),
                &[],
                Decision::KeepRush,
            ),
            (
                "sandbox false and agentMode accept-edits",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"accept-edits"}"#),
                &[],
                Decision::KeepRush,
            ),
            (
                "sandbox false and agentMode plan",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
                &[],
                Decision::KeepRush,
            ),
            (
                "sandbox false and agentMode auto",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"auto"}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "sandbox false and agentMode missing",
                Some(r#"{"enableTerminalSandbox":false}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "sandbox true and agentMode plan",
                Some(r#"{"enableTerminalSandbox":true,"agentMode":"plan"}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "sandbox missing and agentMode plan",
                Some(r#"{"agentMode":"plan"}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "sandbox off overridden by --sandbox",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
                &["--sandbox"],
                Decision::LeaveOutRush,
            ),
            (
                "sandbox off overridden by --sandbox=true",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
                &["--sandbox=true"],
                Decision::LeaveOutRush,
            ),
            (
                "sandbox off overridden by --sandbox=false",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
                &["--sandbox=false"],
                Decision::LeaveOutRush,
            ),
            (
                "sandbox off overridden by --mode",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
                &["--mode", "auto"],
                Decision::LeaveOutRush,
            ),
            (
                "sandbox off overridden by --mode=auto",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
                &["--mode=auto"],
                Decision::LeaveOutRush,
            ),
            (
                "sandbox off keeps rush when flags are after --",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
                &["--", "--sandbox", "--mode", "auto"],
                Decision::KeepRush,
            ),
            // --- --settings ---
            (
                "--settings arg leaves rush out even with allow rules",
                Some(r#"{"permissions":{"allow":["read_file(*)"]}}"#),
                &["--settings", "/tmp/other.json"],
                Decision::LeaveOutRush,
            ),
            (
                "--settings= arg leaves rush out even with sandbox off",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan"}"#),
                &["--settings=/tmp/other.json"],
                Decision::LeaveOutRush,
            ),
            (
                "--settings after -- is ignored",
                Some(r#"{"permissions":{"allow":["read_file(*)"]}}"#),
                &["--", "--settings"],
                Decision::KeepRush,
            ),
            // --- missing, invalid, wrong types ---
            ("no file", None, &[], Decision::LeaveOutRush),
            ("empty file", Some(""), &[], Decision::LeaveOutRush),
            ("not json", Some("{bad"), &[], Decision::LeaveOutRush),
            ("top-level array", Some("[]"), &[], Decision::LeaveOutRush),
            (
                "permissions wrong type",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":"plan","permissions":"bad"}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "allow wrong type",
                Some(r#"{"permissions":{"allow":"bad"}}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "allow entry wrong type",
                Some(r#"{"permissions":{"allow":["read_file(*)",123]}}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "deny wrong type",
                Some(r#"{"permissions":{"allow":["read_file(*)"],"deny":"bad"}}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "ask entry wrong type",
                Some(r#"{"permissions":{"allow":["read_file(*)"],"ask":[true]}}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "enableTerminalSandbox wrong type",
                Some(r#"{"enableTerminalSandbox":"false","agentMode":"plan"}"#),
                &[],
                Decision::LeaveOutRush,
            ),
            (
                "agentMode wrong type",
                Some(r#"{"enableTerminalSandbox":false,"agentMode":1}"#),
                &[],
                Decision::LeaveOutRush,
            ),
        ];

        for (label, settings, argv, expected) in cases {
            assert_eq!(
                decide(settings, &args(argv), shims, real),
                expected,
                "case: {label}"
            );
        }
    }

    #[test]
    fn strip_shims_removes_exact_and_symlink_spellings_preserving_order() {
        let root = temp_dir("strip");
        let shims = root.join("shims");
        let alias = root.join("alias");
        let first = root.join("first");
        let last = root.join("last");
        fs::create_dir_all(&shims).unwrap();
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&last).unwrap();
        symlink(&shims, &alias).unwrap();

        let path = std::env::join_paths([&first, &shims, &alias, &last, &shims]).unwrap();
        let stripped = strip_shims_from_path(&path, &shims);
        let got: Vec<PathBuf> = std::env::split_paths(&stripped).collect();
        assert_eq!(got, vec![first, last]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn real_shell_if_shim_handles_exact_symlink_and_other_shells() {
        let root = temp_dir("shell");
        let shims = root.join("shims");
        let alias = root.join("alias");
        fs::create_dir_all(&shims).unwrap();
        symlink(&shims, &alias).unwrap();

        let exact = shims.join("rush");
        let via_alias = alias.join("zsh");
        assert_eq!(
            real_shell_if_shim(
                Some(exact.as_os_str()),
                &shims,
                Some(OsStr::new("/bin/bash"))
            ),
            Some(OsString::from("/bin/bash"))
        );
        assert_eq!(
            real_shell_if_shim(Some(via_alias.as_os_str()), &shims, None),
            Some(OsString::from("/bin/zsh"))
        );
        assert_eq!(
            real_shell_if_shim(
                Some(OsStr::new("/bin/bash")),
                &shims,
                Some(OsStr::new("/bin/zsh"))
            ),
            None
        );
        assert_eq!(real_shell_if_shim(None, &shims, None), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_settings_handles_plain_missing_fifo_and_oversize() {
        let home = temp_dir("read");
        let dir = home.join(".gemini/antigravity-cli");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");

        assert_eq!(read_settings(&home), None);

        fs::write(&file, "{}").unwrap();
        assert_eq!(read_settings(&home).as_deref(), Some("{}"));

        fs::write(&file, vec![0xff, 0xfe]).unwrap();
        assert_eq!(read_settings(&home), None);

        let large = " ".repeat(SETTINGS_INPUT_LIMIT + 1);
        fs::write(&file, large).unwrap();
        assert_eq!(read_settings(&home), None);

        fs::remove_file(&file).unwrap();
        let made = Command::new("/usr/bin/mkfifo").arg(&file).status().unwrap();
        assert!(made.success());
        assert_eq!(read_settings(&home), None);

        fs::remove_file(&file).unwrap();
        let target_allow = home.join("allow-settings.json");
        let allow_json =
            format!(r#"{{"permissions":{{"allow":["read_file({SHIMS})","read_file({REAL})"]}}}}"#);
        fs::write(&target_allow, &allow_json).unwrap();
        symlink(&target_allow, &file).unwrap();
        assert_eq!(read_settings(&home).as_deref(), Some(allow_json.as_str()));
        assert_eq!(
            decide(
                read_settings(&home).as_deref(),
                &[],
                Path::new(SHIMS),
                Path::new(REAL)
            ),
            Decision::KeepRush
        );

        fs::remove_file(&file).unwrap();
        let target_deny = home.join("deny-settings.json");
        fs::write(&target_deny, "{}").unwrap();
        symlink(&target_deny, &file).unwrap();
        assert_eq!(read_settings(&home).as_deref(), Some("{}"));
        assert_eq!(
            decide(
                read_settings(&home).as_deref(),
                &[],
                Path::new(SHIMS),
                Path::new(REAL)
            ),
            Decision::LeaveOutRush
        );

        fs::remove_file(&file).unwrap();
        symlink(home.join("does-not-exist.json"), &file).unwrap();
        assert_eq!(read_settings(&home), None);

        fs::remove_file(&file).unwrap();
        let fifo_target = home.join("settings-target.fifo");
        let made = Command::new("/usr/bin/mkfifo")
            .arg(&fifo_target)
            .status()
            .unwrap();
        assert!(made.success());
        symlink(&fifo_target, &file).unwrap();
        assert_eq!(read_settings(&home), None);

        fs::remove_file(&file).unwrap();
        let dir_target = home.join("settings-dir");
        fs::create_dir_all(&dir_target).unwrap();
        symlink(&dir_target, &file).unwrap();
        assert_eq!(read_settings(&home), None);

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn duplicate_keys_use_last_value_at_every_level() {
        let shims = Path::new(SHIMS);
        let real = Path::new(REAL);
        let cases: Vec<(&str, &str, Decision)> = vec![
            (
                "enableTerminalSandbox false then true",
                r#"{"enableTerminalSandbox":false,"agentMode":"plan","enableTerminalSandbox":true}"#,
                Decision::LeaveOutRush,
            ),
            (
                "enableTerminalSandbox true then false",
                r#"{"enableTerminalSandbox":true,"agentMode":"plan","enableTerminalSandbox":false}"#,
                Decision::KeepRush,
            ),
            (
                "agentMode auto then plan",
                r#"{"enableTerminalSandbox":false,"agentMode":"auto","agentMode":"plan"}"#,
                Decision::KeepRush,
            ),
            (
                "agentMode plan then auto",
                r#"{"enableTerminalSandbox":false,"agentMode":"plan","agentMode":"auto"}"#,
                Decision::LeaveOutRush,
            ),
            (
                "permissions deny then allow both",
                r#"{"permissions":{},"permissions":{"allow":["read_file(*)"]}}"#,
                Decision::KeepRush,
            ),
            (
                "permissions allow both then empty",
                r#"{"permissions":{"allow":["read_file(*)"]},"permissions":{}}"#,
                Decision::LeaveOutRush,
            ),
            (
                "permissions wrong type then valid",
                r#"{"permissions":"bad","permissions":{"allow":["read_file(*)"]}}"#,
                Decision::KeepRush,
            ),
            (
                "permissions valid then wrong type",
                r#"{"permissions":{"allow":["read_file(*)"]},"permissions":"bad"}"#,
                Decision::LeaveOutRush,
            ),
            (
                "allow empty then wildcard",
                r#"{"permissions":{"allow":[],"allow":["read_file(*)"]}}"#,
                Decision::KeepRush,
            ),
            (
                "allow wildcard then empty",
                r#"{"permissions":{"allow":["read_file(*)"],"allow":[]}}"#,
                Decision::LeaveOutRush,
            ),
            (
                "deny blocking then empty",
                r#"{"permissions":{"allow":["read_file(*)"],"deny":["read_file(*)"],"deny":[]}}"#,
                Decision::KeepRush,
            ),
            (
                "deny empty then blocking",
                r#"{"permissions":{"allow":["read_file(*)"],"deny":[],"deny":["read_file(*)"]}}"#,
                Decision::LeaveOutRush,
            ),
            (
                "ask blocking then empty",
                r#"{"permissions":{"allow":["read_file(*)"],"ask":["read_file(*)"],"ask":[]}}"#,
                Decision::KeepRush,
            ),
            (
                "ask empty then blocking",
                r#"{"permissions":{"allow":["read_file(*)"],"ask":[],"ask":["read_file(*)"]}}"#,
                Decision::LeaveOutRush,
            ),
        ];

        for (label, settings, expected) in cases {
            assert_eq!(
                decide(Some(settings), &[], shims, real),
                expected,
                "case: {label}"
            );
        }
    }

    #[test]
    fn real_shim_dir_resolves_symlink_parent() {
        let root = temp_dir("real");
        let shims = root.join("shims");
        let bin = root.join("bin/0.9.4");
        fs::create_dir_all(&shims).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let rush = bin.join("rush");
        fs::write(&rush, "#!/bin/sh\n").unwrap();
        assert_eq!(real_shim_dir(&shims), None);
        symlink(&rush, shims.join("zsh")).unwrap();
        let expected = fs::canonicalize(&bin).unwrap();
        assert_eq!(real_shim_dir(&shims), Some(expected));
        let _ = fs::remove_dir_all(&root);
    }

    fn allow_both_with_field(value_json: &str) -> String {
        format!(
            r#"{{"permissions":{{"allow":["read_file({SHIMS})","read_file({REAL})"]}},"other":{value_json}}}"#
        )
    }

    #[test]
    fn nesting_depth_matches_serde_json_without_stack_overflow() {
        let shims = Path::new(SHIMS);
        let real = Path::new(REAL);

        // Root object counts as 1 container; serde_json starts remaining_depth at 128
        // and errors when decrementing reaches 0 (i.e. 127 open containers allowed, 128 rejected).
        for inner_arrays in [63usize, 64, 65, 100, 125, 126] {
            let nested = format!("{}0{}", "[".repeat(inner_arrays), "]".repeat(inner_arrays));
            let doc = allow_both_with_field(&nested);
            assert_eq!(
                decide(Some(&doc), &[], shims, real),
                Decision::KeepRush,
                "inner arrays={inner_arrays} (total containers={})",
                inner_arrays + 1
            );
        }

        for inner_arrays in [127usize, 128, 10_000] {
            let nested = format!("{}0{}", "[".repeat(inner_arrays), "]".repeat(inner_arrays));
            let doc = allow_both_with_field(&nested);
            assert_eq!(
                decide(Some(&doc), &[], shims, real),
                Decision::LeaveOutRush,
                "inner arrays={inner_arrays} (total containers={})",
                inner_arrays + 1
            );
        }

        // Objects count toward the same depth limit.
        let ok_objs = format!("{}0{}", r#"{"a":"#.repeat(126), "}".repeat(126));
        assert_eq!(
            decide(Some(&allow_both_with_field(&ok_objs)), &[], shims, real),
            Decision::KeepRush,
            "126 nested objects inside root object (total 127)"
        );
        let too_deep_objs = format!("{}0{}", r#"{"a":"#.repeat(127), "}".repeat(127));
        assert_eq!(
            decide(
                Some(&allow_both_with_field(&too_deep_objs)),
                &[],
                shims,
                real
            ),
            Decision::LeaveOutRush,
            "127 nested objects inside root object (total 128)"
        );

        // Mixed arrays and objects: 63 pairs = 126 inner + 1 root = 127 (KeepRush);
        // 63 pairs + 1 extra array = 127 inner + 1 root = 128 (LeaveOutRush).
        let mixed_ok = format!("{}0{}", r#"[{"a":"#.repeat(63), "}]".repeat(63));
        assert_eq!(
            decide(Some(&allow_both_with_field(&mixed_ok)), &[], shims, real),
            Decision::KeepRush,
            "mixed 127 total containers"
        );
        let mixed_too_deep = format!("[{mixed_ok}]");
        assert_eq!(
            decide(
                Some(&allow_both_with_field(&mixed_too_deep)),
                &[],
                shims,
                real
            ),
            Decision::LeaveOutRush,
            "mixed 128 total containers"
        );

        // Empty sibling containers release depth when closed.
        let sequential = format!(
            "[{}]",
            (0..5)
                .map(|_| format!("{}0{}", "[".repeat(125), "]".repeat(125)))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert_eq!(
            decide(Some(&allow_both_with_field(&sequential)), &[], shims, real),
            Decision::KeepRush,
            "sequential deep containers share max depth 127"
        );
    }

    #[test]
    fn strict_json_matches_serde_json_edge_cases() {
        let shims = Path::new(SHIMS);
        let real = Path::new(REAL);

        // Every case below is inserted as `"other": <value>` alongside valid allow rules,
        // so KeepRush == accepted by parser and LeaveOutRush == rejected by parser.
        let valid_values: &[(&str, &str)] = &[
            // numbers
            ("zero", "0"),
            ("negative zero", "-0"),
            ("negative zero float", "-0.0"),
            ("zero exp", "0e0"),
            ("zero exp plus", "0e+0"),
            ("zero exp minus", "0e-0"),
            ("zero huge exp", "0e99999999999999999999"),
            ("zero decimal huge exp", "0.0e1000"),
            ("exp leading zero", "1e00"),
            ("exp leading zero pos", "1e01"),
            ("exp leading zero plus", "1e+05"),
            ("exp leading zero minus", "1e-05"),
            ("underflow to zero", "1e-400"),
            ("negative underflow to zero", "-1e-99999999999999999999"),
            ("f64 max", "1.7976931348623157e308"),
            ("neg f64 max", "-1.7976931348623157e308"),
            ("over u64 max finite f64", "18446744073709551616"),
            ("under i64 min finite f64", "-9223372036854775809"),
            // escapes & surrogates
            ("basic escapes", r#""\"\\\/\b\f\n\r\t""#),
            ("unicode upper hex", r#""\u004A""#),
            ("unicode lower hex", r#""\u004a""#),
            ("unicode nul escaped", r#""\u0000""#),
            ("unicode unit sep escaped", r#""\u001f""#),
            ("surrogate pair emoji", r#""\uD83D\uDE00""#),
            ("surrogate pair lower", r#""\ud83d\ude00""#),
            ("surrogate pair min", r#""\uD800\uDC00""#),
            ("surrogate pair max", r#""\uDBFF\uDFFF""#),
            // raw characters allowed inside JSON strings
            ("raw DEL in string", "\"\x7f\""),
            ("raw NBSP in string", "\"\u{00a0}\""),
            ("raw ideographic space in string", "\"\u{3000}\""),
            ("raw line sep in string", "\"\u{2028}\""),
            ("raw para sep in string", "\"\u{2029}\""),
            ("raw BOM in string", "\"\u{feff}\""),
            // whitespace inside JSON
            ("allowed ws around value", " \t\r\n 42 \t\r\n "),
        ];

        for (label, val) in valid_values {
            let doc = allow_both_with_field(val);
            assert_eq!(
                decide(Some(&doc), &[], shims, real),
                Decision::KeepRush,
                "expected valid ({label}): {val}"
            );
        }

        let big_int_overflow = format!("1{}", "0".repeat(309));
        let invalid_values: Vec<(&str, &str)> = vec![
            // numbers
            ("leading zero 01", "01"),
            ("leading zero 00", "00"),
            ("neg leading zero -01", "-01"),
            ("neg leading zero -00", "-00"),
            ("leading zero decimal", "01.5"),
            ("leading zero exp", "01e1"),
            ("trailing dot", "1."),
            ("zero trailing dot", "0."),
            ("neg trailing dot", "-1."),
            ("dot before exp", "1.e5"),
            ("leading dot", ".5"),
            ("neg leading dot", "-.5"),
            ("plus sign", "+1"),
            ("plus zero", "+0"),
            ("lone minus", "-"),
            ("minus dot", "-."),
            ("minus exp", "-e1"),
            ("empty exp", "1e"),
            ("empty upper exp", "1E"),
            ("exp plus only", "1e+"),
            ("exp minus only", "1e-"),
            ("decimal empty exp", "1.0e"),
            ("hex number", "0x1"),
            ("underscore number", "1_0"),
            ("NaN", "NaN"),
            ("Infinity", "Infinity"),
            ("neg Infinity", "-Infinity"),
            (
                "f64 overflow 1.7976931348623158e308",
                "1.7976931348623158e308",
            ),
            ("f64 overflow 1e309", "1e309"),
            ("neg f64 overflow -1e309", "-1e309"),
            ("huge exp overflow", "1e99999999999999999999"),
            (
                "tiny nonzero huge exp overflow",
                "0.000000000000000000000000001e99999999999999999999",
            ),
            ("big int overflow", big_int_overflow.as_str()),
            // escapes
            ("unicode plus sign", r#""\u+041""#),
            ("unicode minus sign", r#""\u-041""#),
            ("unicode bad hex", r#""\u004g""#),
            ("unicode short 3", r#""\u123""#),
            ("unicode short 2", r#""\u12""#),
            ("unicode braces", r#""\u{41}""#),
            ("hex escape", r#""\x41""#),
            ("single quote escape", r#""\'""#),
            ("alert escape", r#""\a""#),
            ("vtab escape", r#""\v""#),
            ("nul escape", r#""\0""#),
            ("empty escape", r#""\""#),
            // surrogates
            ("lone high surrogate", r#""\uD800""#),
            ("lone high surrogate max", r#""\uDBFF""#),
            ("lone low surrogate", r#""\uDC00""#),
            ("lone low surrogate max", r#""\uDFFF""#),
            ("high surrogate then char", r#""\uD800a""#),
            ("high surrogate then newline esc", r#""\uD800\n""#),
            ("high surrogate then bmp", r#""\uD800\u0041""#),
            ("high surrogate then high+low", r#""\uD800\uD800\uDC00""#),
            ("high surrogate then high", r#""\uD800\uDBFF""#),
            ("high surrogate then short u", r#""\uD800\u12""#),
            ("high surrogate then plus u", r#""\uD800\u+000""#),
            // raw control characters inside strings
            ("raw NUL", "\"\x00\""),
            ("raw BS", "\"\x08\""),
            ("raw TAB", "\"\t\""),
            ("raw LF", "\"\n\""),
            ("raw FF", "\"\x0c\""),
            ("raw CR", "\"\r\""),
            ("raw ESC", "\"\x1b\""),
            ("raw US", "\"\x1f\""),
            // disallowed whitespace outside strings
            ("vtab ws", "\x0b0"),
            ("ff ws", "\x0c0"),
            ("NBSP ws", "\u{00a0}0"),
            ("fullwidth space ws", "\u{3000}0"),
            ("line sep ws", "\u{2028}0"),
            ("para sep ws", "\u{2029}0"),
            ("BOM ws", "\u{feff}0"),
            // syntax / structure
            ("trailing comma array", "[1,]"),
            ("trailing comma object", r#"{"a":1,}"#),
            ("leading comma array", "[,1]"),
            ("single quote string", "'a'"),
            ("unquoted key", "{a:1}"),
            ("true suffix", "true1"),
            ("false suffix", "false0"),
            ("null suffix", "nullx"),
            ("capital True", "True"),
            ("undefined", "undefined"),
            ("line comment", "0//c\n"),
            ("block comment", "0/*c*/"),
            // invalid escape inside duplicate key / unknown key
            ("bad escape in nested key", r#"{"\u+041":1}"#),
            ("lone surrogate in nested key", r#"{"\uD800":1}"#),
        ];

        for (label, val) in invalid_values {
            let doc = allow_both_with_field(val);
            assert_eq!(
                decide(Some(&doc), &[], shims, real),
                Decision::LeaveOutRush,
                "expected invalid ({label}): {val}"
            );
        }

        // Document-level BOM, whitespace, trailing garbage.
        let allow_only =
            format!(r#"{{"permissions":{{"allow":["read_file({SHIMS})","read_file({REAL})"]}}}}"#);
        let doc_ok = [
            format!(" \t\r\n{allow_only} \t\r\n"),
            format!("\n{allow_only}\r\n"),
        ];
        for doc in &doc_ok {
            assert_eq!(decide(Some(doc), &[], shims, real), Decision::KeepRush);
        }
        let doc_bad = [
            ("leading BOM", format!("\u{feff}{allow_only}")),
            ("trailing BOM", format!("{allow_only}\u{feff}")),
            ("leading NBSP", format!("\u{00a0}{allow_only}")),
            ("leading FF", format!("\x0c{allow_only}")),
            ("leading VT", format!("\x0b{allow_only}")),
            ("trailing garbage", format!("{allow_only} x")),
            ("trailing second object", format!("{allow_only} {{}}")),
            ("trailing comma", format!("{allow_only},")),
            ("trailing comment", format!("{allow_only}//ok")),
            ("trailing block comment", format!("{allow_only}/*ok*/")),
        ];
        for (label, doc) in &doc_bad {
            assert_eq!(
                decide(Some(doc), &[], shims, real),
                Decision::LeaveOutRush,
                "expected invalid doc ({label})"
            );
        }

        // Duplicate keys with unicode escapes still decode before matching and take last value.
        let dup_escaped = [
            (
                "escaped enableTerminalSandbox overrides earlier false",
                r#"{"enableTerminalSandbox":false,"agentMode":"plan","enableTerminal\u0053andbox":true}"#,
                Decision::LeaveOutRush,
            ),
            (
                "escaped agentMode overrides earlier auto",
                r#"{"enableTerminalSandbox":false,"agentMode":"auto","agent\u004dode":"plan"}"#,
                Decision::KeepRush,
            ),
            (
                "escaped permissions overrides earlier empty",
                r#"{"permissions":{},"permi\u0073sions":{"allow":["read_file(*)"]}}"#,
                Decision::KeepRush,
            ),
            (
                "escaped allow overrides earlier wildcard",
                r#"{"permissions":{"allow":["read_file(*)"],"al\u006cow":[]}}"#,
                Decision::LeaveOutRush,
            ),
            (
                "invalid value in overridden duplicate key still rejects document",
                r#"{"permissions":{"allow":[01]},"permissions":{"allow":["read_file(*)"]}}"#,
                Decision::LeaveOutRush,
            ),
        ];
        for (label, doc, expected) in dup_escaped {
            assert_eq!(
                decide(Some(doc), &[], shims, real),
                expected,
                "dup escaped case: {label}"
            );
        }
    }

    #[test]
    fn strip_shims_treats_empty_entry_as_cwd_and_preserves_other_empty_entries() {
        const SUBPROC_ENV: &str = "RUSH_TEST_AGY_SHELL_CWD_SUBPROC";
        if std::env::var_os(SUBPROC_ENV).is_none() {
            let exe = std::env::current_exe().unwrap();
            let status = Command::new(exe)
                .arg("--exact")
                .arg("shell::agy_shell::tests::strip_shims_treats_empty_entry_as_cwd_and_preserves_other_empty_entries")
                .arg("--nocapture")
                .env(SUBPROC_ENV, "1")
                .status()
                .unwrap();
            assert!(status.success(), "cwd subprocess test failed: {status}");
            return;
        }

        let root = temp_dir("empty-entry");
        let shims = root.join("shims");
        let alias = root.join("alias");
        let other = root.join("other");
        let bin = root.join("bin");
        fs::create_dir_all(&shims).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(&bin).unwrap();
        symlink(&shims, &alias).unwrap();

        let shims_canon = fs::canonicalize(&shims).unwrap();

        // Check while cwd is shims (and symlink to shims).
        for cwd in [&shims, &alias] {
            std::env::set_current_dir(cwd).unwrap();
            let path = OsString::from(format!(":{}:/usr/bin:/bin", bin.display()));
            assert_eq!(
                strip_shims_from_path(&path, &shims_canon),
                OsString::from(format!("{}:/usr/bin:/bin", bin.display())),
                "leading empty entry in {cwd:?}"
            );
            let mid = OsString::from(format!("{}::/usr/bin", bin.display()));
            assert_eq!(
                strip_shims_from_path(&mid, &shims_canon),
                OsString::from(format!("{}:/usr/bin", bin.display())),
                "middle empty entry in {cwd:?}"
            );
            let trail = OsString::from(format!("{}:/usr/bin:", bin.display()));
            assert_eq!(
                strip_shims_from_path(&trail, &shims_canon),
                OsString::from(format!("{}:/usr/bin", bin.display())),
                "trailing empty entry in {cwd:?}"
            );
            for sole in [OsStr::new(""), OsStr::new("."), shims.as_os_str()] {
                assert_eq!(
                    strip_shims_from_path(sole, &shims_canon),
                    OsString::from("/usr/bin:/bin:/usr/sbin:/sbin"),
                    "all entries removed ({sole:?}) in {cwd:?} must fall back to safe default PATH"
                );
            }
        }

        // Check while cwd is NOT shims: empty entries and their positions stay.
        std::env::set_current_dir(&other).unwrap();
        let keep_empty = OsString::from(format!(
            ":{}:{}::{}:",
            shims.display(),
            bin.display(),
            alias.display()
        ));
        assert_eq!(
            strip_shims_from_path(&keep_empty, &shims_canon),
            OsString::from(format!(":{}::", bin.display()))
        );
        let leading_only = OsString::from(format!(":{}", bin.display()));
        assert_eq!(
            strip_shims_from_path(&leading_only, &shims_canon),
            leading_only
        );
        assert_eq!(
            strip_shims_from_path(OsStr::new(""), &shims_canon),
            OsString::from(""),
            "intentionally kept empty entry outside shims must stay empty"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn real_shell_if_shim_preserves_bare_name_in_shims_dir() {
        const SUBPROC_ENV: &str = "RUSH_TEST_AGY_SHELL_BARE_SUBPROC";
        if std::env::var_os(SUBPROC_ENV).is_none() {
            let exe = std::env::current_exe().unwrap();
            let status = Command::new(exe)
                .arg("--exact")
                .arg("shell::agy_shell::tests::real_shell_if_shim_preserves_bare_name_in_shims_dir")
                .arg("--nocapture")
                .env(SUBPROC_ENV, "1")
                .status()
                .unwrap();
            assert!(
                status.success(),
                "bare shell subprocess test failed: {status}"
            );
            return;
        }

        let root = temp_dir("bare-shell");
        let shims = root.join("shims");
        let alias = root.join("alias");
        fs::create_dir_all(&shims).unwrap();
        symlink(&shims, &alias).unwrap();
        let shims_canon = fs::canonicalize(&shims).unwrap();

        for cwd in [&shims, &alias] {
            std::env::set_current_dir(cwd).unwrap();
            assert_eq!(
                real_shell_if_shim(
                    Some(OsStr::new("fish")),
                    &shims_canon,
                    Some(OsStr::new("/bin/bash")),
                ),
                None,
                "bare SHELL=fish in {cwd:?} must be preserved"
            );
            assert_eq!(
                real_shell_if_shim(
                    Some(OsStr::new("./zsh")),
                    &shims_canon,
                    Some(OsStr::new("/bin/bash")),
                ),
                Some(OsString::from("/bin/bash")),
                "relative SHELL=./zsh in {cwd:?} must be replaced"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }
}
