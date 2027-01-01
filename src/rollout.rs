//! Trial & rollout tooling (Issue 008):
//! - `rush agent on/off/status` with dry-run by default and exact prior-state restore
//! - Read-only shadow comparison (`RUSH_AGENT_COMPARE=1`) against `zsh`

use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::agent::{self, Index, Invocation};
use crate::ast::*;
use crate::form;
use crate::guard::literal;
use crate::ipc::{self, write_json_str, Json};
use crate::sys;

const AGENT_HELP: &str = "usage: rush agent <command> [options]

commands:
  on      enable CLAUDE_CODE_SHELL_PREFIX in Claude settings (dry-run by default)
  off     restore prior CLAUDE_CODE_SHELL_PREFIX from backup (dry-run by default)
  status  show current CLAUDE_CODE_SHELL_PREFIX status and snapshot check

options:
  --apply            write changes to disk (required for `on` / `off` to modify files)
  --confirm          alias for --apply
  --settings <path>  target settings JSON file (default: $HOME/.claude/settings.json)
  -h, --help         print this text
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Subcmd {
    On,
    Off,
    Status,
}

pub fn run_agent_cli(args: &[String]) -> i32 {
    if args.is_empty() {
        sys::err(AGENT_HELP);
        return 2;
    }
    let subcmd = match args[0].as_str() {
        "on" => Subcmd::On,
        "off" => Subcmd::Off,
        "status" => Subcmd::Status,
        "-h" | "--help" => {
            sys::write_all(1, AGENT_HELP.as_bytes());
            return 0;
        }
        other => {
            sys::err(&format!(
                "rush agent: unknown subcommand '{other}'\n{AGENT_HELP}"
            ));
            return 2;
        }
    };

    let mut apply = false;
    let mut settings_override: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--apply" || a == "--confirm" {
            if subcmd == Subcmd::Status {
                sys::err("rush agent status: --apply is not valid for status");
                return 2;
            }
            apply = true;
        } else if a == "--settings" {
            i += 1;
            let Some(p) = args.get(i) else {
                sys::err("rush agent: --settings requires a file path");
                return 2;
            };
            settings_override = Some(PathBuf::from(p));
        } else if let Some(p) = a.strip_prefix("--settings=") {
            if p.is_empty() {
                sys::err("rush agent: --settings= requires a non-empty file path");
                return 2;
            }
            settings_override = Some(PathBuf::from(p));
        } else if a == "-h" || a == "--help" {
            sys::write_all(1, AGENT_HELP.as_bytes());
            return 0;
        } else {
            sys::err(&format!("rush agent: unknown option '{a}'"));
            return 2;
        }
        i += 1;
    }

    let settings_path = match resolve_settings_path(settings_override) {
        Ok(p) => p,
        Err(e) => {
            sys::err(&format!("rush agent: {e}"));
            return 1;
        }
    };

    match subcmd {
        Subcmd::On => cmd_on(&settings_path, apply),
        Subcmd::Off => cmd_off(&settings_path, apply),
        Subcmd::Status => cmd_status(&settings_path),
    }
}

fn resolve_settings_path(override_path: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = override_path {
        return Ok(p);
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "HOME is not set; pass --settings <path>".to_string())?;
    Ok(PathBuf::from(home).join(".claude").join("settings.json"))
}

fn backup_path_for(settings_path: &Path) -> PathBuf {
    let dir = settings_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    dir.join(".rush-agent-prev.json")
}

fn is_rush_prefix_value(val: &str) -> bool {
    val.ends_with(" --agent-prefix") || val == "rush-agent" || val.ends_with("/rush-agent")
}

fn desired_prefix_value() -> Result<String, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot locate current executable: {e}"))?;
    Ok(format!("{} --agent-prefix", exe.display()))
}

fn read_settings_json(path: &Path) -> Result<(Json, bool), String> {
    if !path.exists() {
        return Ok((Json::Object(Vec::new()), false));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok((Json::Object(Vec::new()), true));
    }
    let parsed =
        Json::parse(&text).map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
    if !matches!(parsed, Json::Object(_)) {
        return Err(format!(
            "{}: top-level JSON value must be an object",
            path.display()
        ));
    }
    Ok((parsed, true))
}

fn inspect_env_prefix(root: &Json) -> Result<(bool, Option<Json>), String> {
    let Json::Object(entries) = root else {
        return Err("top-level JSON value must be an object".into());
    };
    let Some((_, env_val)) = entries.iter().rev().find(|(k, _)| k == "env") else {
        return Ok((false, None));
    };
    let Json::Object(env_entries) = env_val else {
        return Err("settings.json `env` field must be a JSON object".into());
    };
    let prev = env_entries
        .iter()
        .rev()
        .find(|(k, _)| k == "CLAUDE_CODE_SHELL_PREFIX")
        .map(|(_, v)| v.clone());
    Ok((true, prev))
}

fn set_env_prefix(
    root: &mut Json,
    new_val: Option<&Json>,
    remove_empty_env: bool,
) -> Result<(), String> {
    let Json::Object(entries) = root else {
        return Err("top-level JSON value must be an object".into());
    };
    if let Some(pos) = entries.iter().rposition(|(k, _)| k == "env") {
        let Json::Object(env_entries) = &mut entries[pos].1 else {
            return Err("settings.json `env` field must be a JSON object".into());
        };
        env_entries.retain(|(k, _)| k != "CLAUDE_CODE_SHELL_PREFIX");
        if let Some(val) = new_val {
            env_entries.push(("CLAUDE_CODE_SHELL_PREFIX".to_string(), val.clone()));
        } else if remove_empty_env && env_entries.is_empty() {
            entries.remove(pos);
        }
    } else if let Some(val) = new_val {
        entries.push((
            "env".to_string(),
            Json::Object(vec![("CLAUDE_CODE_SHELL_PREFIX".to_string(), val.clone())]),
        ));
    }
    Ok(())
}

fn format_json_opt(v: Option<&Json>) -> String {
    match v {
        None => "<absent>".to_string(),
        Some(Json::Str(s)) => format!("{s:?}"),
        Some(other) => other.to_json_string(),
    }
}

fn write_pretty_json(val: &Json, indent: usize, out: &mut String) {
    match val {
        Json::Array(arr) if !arr.is_empty() => {
            out.push_str("[\n");
            for (i, item) in arr.iter().enumerate() {
                for _ in 0..indent + 2 {
                    out.push(' ');
                }
                write_pretty_json(item, indent + 2, out);
                if i + 1 < arr.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            for _ in 0..indent {
                out.push(' ');
            }
            out.push(']');
        }
        Json::Object(entries) if !entries.is_empty() => {
            out.push_str("{\n");
            for (i, (k, v)) in entries.iter().enumerate() {
                for _ in 0..indent + 2 {
                    out.push(' ');
                }
                write_json_str(k, out);
                out.push_str(": ");
                write_pretty_json(v, indent + 2, out);
                if i + 1 < entries.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            for _ in 0..indent {
                out.push(' ');
            }
            out.push('}');
        }
        Json::Array(_) => out.push_str("[]"),
        Json::Object(_) => out.push_str("{}"),
        other => other.write_to(out),
    }
}

fn atomic_write_file(path: &Path, content: &[u8], mode: u32) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create directory {}: {e}", dir.display()))?;
    let pid = unsafe { libc::getpid() };
    let tmp = dir.join(format!(".rush-tmp-{pid}"));
    let tmp_s = tmp.to_string_lossy();
    let fd = sys::open_plain(
        &tmp_s,
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
        mode,
    );
    if fd < 0 {
        return Err(format!(
            "failed to open temp file {}: {}",
            tmp.display(),
            sys::strerror(sys::errno())
        ));
    }
    let wrote = sys::write_all(fd, content);
    sys::close(fd);
    if !wrote {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write {}", tmp.display()));
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("failed to replace {}: {e}", path.display())
    })
}

fn write_json_atomic(path: &Path, val: &Json, mode: u32) -> Result<(), String> {
    let mut out = String::with_capacity(256);
    write_pretty_json(val, 0, &mut out);
    out.push('\n');
    atomic_write_file(path, out.as_bytes(), mode)
}

#[derive(Debug)]
struct BackupState {
    settings_existed: bool,
    had_env: bool,
    prev_prefix: Option<Json>,
}

fn read_backup_state(backup_path: &Path) -> Result<Option<BackupState>, String> {
    if !backup_path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(backup_path)
        .map_err(|e| format!("failed to read backup {}: {e}", backup_path.display()))?;
    let json = Json::parse(text.trim())
        .map_err(|e| format!("failed to parse backup {}: {e}", backup_path.display()))?;
    let settings_existed = json.get_bool("settings_existed").unwrap_or(true);
    let had_env = json.get_bool("had_env").unwrap_or(true);
    let prev_prefix = match json.get("prev_prefix") {
        None | Some(Json::Null) => None,
        Some(v) => Some(v.clone()),
    };
    Ok(Some(BackupState {
        settings_existed,
        had_env,
        prev_prefix,
    }))
}

fn write_backup_state(backup_path: &Path, state: &BackupState) -> Result<(), String> {
    let obj = Json::Object(vec![
        (
            "settings_existed".into(),
            Json::Bool(state.settings_existed),
        ),
        ("had_env".into(), Json::Bool(state.had_env)),
        (
            "prev_prefix".into(),
            state.prev_prefix.clone().unwrap_or(Json::Null),
        ),
    ]);
    write_json_atomic(backup_path, &obj, 0o600)
}

fn cmd_on(settings_path: &Path, apply: bool) -> i32 {
    let new_val = match desired_prefix_value() {
        Ok(v) => v,
        Err(e) => {
            sys::err(&format!("rush agent on: {e}"));
            return 1;
        }
    };
    let (mut root, existed) = match read_settings_json(settings_path) {
        Ok(r) => r,
        Err(e) => {
            sys::err(&format!("rush agent on: {e}"));
            return 1;
        }
    };
    let (had_env, old_val) = match inspect_env_prefix(&root) {
        Ok(r) => r,
        Err(e) => {
            sys::err(&format!("rush agent on: {e}"));
            return 1;
        }
    };
    let backup_path = backup_path_for(settings_path);
    let new_json = Json::Str(new_val);

    let mut out = String::new();
    use std::fmt::Write;
    let _ = writeln!(out, "target: {}", settings_path.display());
    let _ = writeln!(out, "old:    {}", format_json_opt(old_val.as_ref()));
    let _ = writeln!(out, "new:    {}", format_json_opt(Some(&new_json)));

    if !apply {
        let _ = writeln!(out, "dry-run: no files modified (pass --apply to write)");
        sys::write_all(1, out.as_bytes());
        return 0;
    }

    // Preserve the original pre-rush backup if rush is already enabled.
    let already_rush = old_val
        .as_ref()
        .and_then(|v| v.as_str())
        .is_some_and(is_rush_prefix_value);
    let keep_existing_backup = already_rush && backup_path.exists();
    if !keep_existing_backup {
        let state = BackupState {
            settings_existed: existed,
            had_env,
            prev_prefix: old_val,
        };
        if let Err(e) = write_backup_state(&backup_path, &state) {
            sys::err(&format!("rush agent on: {e}"));
            return 1;
        }
    }

    if let Err(e) = set_env_prefix(&mut root, Some(&new_json), false) {
        sys::err(&format!("rush agent on: {e}"));
        return 1;
    }
    if let Err(e) = write_json_atomic(settings_path, &root, 0o644) {
        sys::err(&format!("rush agent on: {e}"));
        return 1;
    }

    let _ = writeln!(
        out,
        "applied: wrote {} (backup: {})",
        settings_path.display(),
        backup_path.display()
    );
    sys::write_all(1, out.as_bytes());
    0
}

fn cmd_off(settings_path: &Path, apply: bool) -> i32 {
    let (mut root, existed) = match read_settings_json(settings_path) {
        Ok(r) => r,
        Err(e) => {
            sys::err(&format!("rush agent off: {e}"));
            return 1;
        }
    };
    let (_, old_val) = match inspect_env_prefix(&root) {
        Ok(r) => r,
        Err(e) => {
            sys::err(&format!("rush agent off: {e}"));
            return 1;
        }
    };
    let backup_path = backup_path_for(settings_path);
    let backup = match read_backup_state(&backup_path) {
        Ok(b) => b,
        Err(e) => {
            sys::err(&format!("rush agent off: {e}"));
            return 1;
        }
    };

    let (restore_val, remove_empty_env, remove_settings_file) = match &backup {
        Some(st) => {
            let remove_file = !st.settings_existed && st.prev_prefix.is_none();
            (st.prev_prefix.clone(), !st.had_env, remove_file)
        }
        None => {
            let is_rush = old_val
                .as_ref()
                .and_then(|v| v.as_str())
                .is_some_and(is_rush_prefix_value);
            if is_rush {
                (None, false, false)
            } else {
                (old_val.clone(), false, false)
            }
        }
    };

    let mut out = String::new();
    use std::fmt::Write;
    let _ = writeln!(out, "target: {}", settings_path.display());
    let _ = writeln!(out, "old:    {}", format_json_opt(old_val.as_ref()));
    let _ = writeln!(out, "new:    {}", format_json_opt(restore_val.as_ref()));

    if !apply {
        let _ = writeln!(out, "dry-run: no files modified (pass --apply to write)");
        sys::write_all(1, out.as_bytes());
        return 0;
    }

    if existed {
        if remove_settings_file {
            // Only remove if settings.json contains nothing besides empty/prefix env.
            if let Err(e) = set_env_prefix(&mut root, None, true) {
                sys::err(&format!("rush agent off: {e}"));
                return 1;
            }
            if matches!(&root, Json::Object(entries) if entries.is_empty()) {
                let _ = std::fs::remove_file(settings_path);
            } else if let Err(e) = write_json_atomic(settings_path, &root, 0o644) {
                sys::err(&format!("rush agent off: {e}"));
                return 1;
            }
        } else {
            if let Err(e) = set_env_prefix(&mut root, restore_val.as_ref(), remove_empty_env) {
                sys::err(&format!("rush agent off: {e}"));
                return 1;
            }
            if let Err(e) = write_json_atomic(settings_path, &root, 0o644) {
                sys::err(&format!("rush agent off: {e}"));
                return 1;
            }
        }
    }

    if backup_path.exists() {
        if let Err(e) = std::fs::remove_file(&backup_path) {
            sys::err(&format!(
                "rush agent off: failed to remove backup {}: {e}",
                backup_path.display()
            ));
            return 1;
        }
    }

    let _ = writeln!(out, "applied: restored {}", settings_path.display());
    sys::write_all(1, out.as_bytes());
    0
}

fn cmd_status(settings_path: &Path) -> i32 {
    let (root, existed) = match read_settings_json(settings_path) {
        Ok(r) => r,
        Err(e) => {
            sys::err(&format!("rush agent status: {e}"));
            return 1;
        }
    };
    let (_, cur_val) = match inspect_env_prefix(&root) {
        Ok(r) => r,
        Err(e) => {
            sys::err(&format!("rush agent status: {e}"));
            return 1;
        }
    };
    let backup_path = backup_path_for(settings_path);
    let backup = read_backup_state(&backup_path).ok().flatten();

    let enabled = cur_val
        .as_ref()
        .and_then(|v| v.as_str())
        .is_some_and(is_rush_prefix_value);

    let mut out = String::new();
    use std::fmt::Write;
    let _ = writeln!(out, "enabled:  {}", if enabled { "yes" } else { "no" });
    let _ = writeln!(
        out,
        "settings: {} ({})",
        settings_path.display(),
        if existed { "exists" } else { "absent" }
    );
    let _ = writeln!(out, "prefix:   {}", format_json_opt(cur_val.as_ref()));
    match backup {
        Some(b) => {
            let _ = writeln!(
                out,
                "backup:   {} (prev={})",
                backup_path.display(),
                format_json_opt(b.prev_prefix.as_ref())
            );
        }
        None => {
            let _ = writeln!(out, "backup:   none");
        }
    }

    match agent::latest_claude_snapshot() {
        Some(snap) => {
            let snap_str = snap.to_string_lossy();
            match agent::grep_hash_check(&snap_str) {
                Some(agent::GrepHashStatus::Known(h, _)) => {
                    let _ = writeln!(out, "snapshot: {} ({h:#018x} known)", snap.display());
                }
                Some(agent::GrepHashStatus::UnknownStrict(h)) => {
                    let _ = writeln!(
                        out,
                        "snapshot: {} ({h:#018x} not known, strict candidate; run scripts/check-claude-snapshot.sh)",
                        snap.display()
                    );
                }
                Some(agent::GrepHashStatus::DiagnosticOnly(h)) => {
                    let _ = writeln!(
                        out,
                        "snapshot: {} ({h:#018x} not known, diagnostic only; run scripts/check-claude-snapshot.sh)",
                        snap.display()
                    );
                }
                None => {
                    let _ = writeln!(
                        out,
                        "snapshot: {} (no recognized function grep)",
                        snap.display()
                    );
                }
            }
        }
        None => {
            let _ = writeln!(out, "snapshot: none found");
        }
    }

    sys::write_all(1, out.as_bytes());
    0
}

// ---------------------------------------------------------------------------
// Strictly Read-Only Command Classifier for Shadow Comparison
// ---------------------------------------------------------------------------

fn word_has_side_effects(w: &Word) -> bool {
    parts_have_side_effects(w)
}

fn parts_have_side_effects(parts: &[Part]) -> bool {
    for p in parts {
        match p {
            Part::Lit(_) | Part::Quoted(_) | Part::Tilde(_) => {}
            Part::DQ(inner) | Part::Arith(inner) => {
                if parts_have_side_effects(inner) {
                    return true;
                }
            }
            Part::CmdSub(_) => return true,
            Part::Param(pe) => match &pe.op {
                ParamOp::Plain | ParamOp::Length | ParamOp::Modify(_) => {}
                ParamOp::Assign { .. } => return true,
                ParamOp::Default { word, .. }
                | ParamOp::Error { word, .. }
                | ParamOp::Alt { word, .. }
                | ParamOp::TrimPrefix { word, .. }
                | ParamOp::TrimSuffix { word, .. } => {
                    if word_has_side_effects(word) {
                        return true;
                    }
                }
                ParamOp::Replace { pat, rep, .. } => {
                    if word_has_side_effects(pat) || word_has_side_effects(rep) {
                        return true;
                    }
                }
                ParamOp::Substr { off, len } => {
                    if word_has_side_effects(off) || len.as_ref().is_some_and(word_has_side_effects)
                    {
                        return true;
                    }
                }
            },
        }
    }
    false
}

fn cond_has_side_effects(expr: &CondExpr) -> bool {
    match expr {
        CondExpr::Word(w) | CondExpr::Unary(_, w) => word_has_side_effects(w),
        CondExpr::Binary(a, _, b) => word_has_side_effects(a) || word_has_side_effects(b),
        CondExpr::Not(e) => cond_has_side_effects(e),
        CondExpr::And(a, b) | CondExpr::Or(a, b) => {
            cond_has_side_effects(a) || cond_has_side_effects(b)
        }
    }
}

fn redirs_are_readonly(redirs: &[Redirect]) -> bool {
    for r in redirs {
        if word_has_side_effects(&r.word) {
            return false;
        }
        if let Some(h) = &r.here {
            if parts_have_side_effects(&h.borrow()) {
                return false;
            }
        }
        match r.op {
            RedirOp::In | RedirOp::HereDoc | RedirOp::HereStr => {}
            RedirOp::DupOut => {
                let Some(t) = literal(&r.word) else {
                    return false;
                };
                if !matches!(t.as_str(), "1" | "2" | "-") {
                    return false;
                }
            }
            RedirOp::DupIn => {
                let Some(t) = literal(&r.word) else {
                    return false;
                };
                if !matches!(t.as_str(), "0" | "-") {
                    return false;
                }
            }
            RedirOp::Out
            | RedirOp::Append
            | RedirOp::ReadWrite
            | RedirOp::OutErr
            | RedirOp::AppendOutErr => return false,
        }
    }
    true
}

fn redirs_supply_stdin(redirs: &[Redirect]) -> bool {
    redirs.iter().any(|r| {
        r.fd.unwrap_or(0) == 0 && matches!(r.op, RedirOp::In | RedirOp::HereDoc | RedirOp::HereStr)
    })
}

fn is_readonly_git(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-C" | "--git-dir" | "--work-tree" => {
                i += 2;
                if i > args.len() {
                    return false;
                }
            }
            "--no-pager" | "-P" | "--literal-pathspecs" | "--bare" => {
                i += 1;
            }
            _ if a.starts_with("--git-dir=") || a.starts_with("--work-tree=") => {
                i += 1;
            }
            _ if a.starts_with('-') => return false,
            _ => break,
        }
    }
    let Some(subcmd) = args.get(i).map(|s| s.as_str()) else {
        return false;
    };
    let rest = &args[i + 1..];
    match subcmd {
        "status" | "rev-parse" => true,
        "log" | "diff" | "show" => !rest.iter().any(|a| {
            a == "--output"
                || a.starts_with("--output=")
                || a == "--ext-diff"
                || a == "--exec"
                || a.starts_with("--exec=")
        }),
        "branch" => is_readonly_git_branch(rest),
        _ => false,
    }
}

fn is_readonly_git_branch(args: &[String]) -> bool {
    let mut list_mode = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-a" | "--all" | "-r" | "--remotes" | "-v" | "-vv" | "--verbose" | "--show-current"
            | "--no-abbrev" | "--color" | "--no-color" => {
                i += 1;
            }
            "-l" | "--list" => {
                list_mode = true;
                i += 1;
            }
            "--contains" | "--no-contains" | "--merged" | "--no-merged" | "--points-at"
            | "--sort" | "--format" => {
                i += 2;
                if i > args.len() {
                    return false;
                }
            }
            _ if a.starts_with("--abbrev=")
                || a.starts_with("--sort=")
                || a.starts_with("--format=")
                || a.starts_with("--color=")
                || a.starts_with("--contains=")
                || a.starts_with("--no-contains=")
                || a.starts_with("--merged=")
                || a.starts_with("--no-merged=")
                || a.starts_with("--points-at=") =>
            {
                i += 1;
            }
            _ if a.starts_with('-') => return false,
            _ => {
                // Positional argument without --list creates a new branch.
                if !list_mode {
                    return false;
                }
                i += 1;
            }
        }
    }
    true
}

fn is_readonly_gcloud(args: &[String]) -> bool {
    let mut positionals: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            positionals.extend(args[i + 1..].iter().map(|s| s.as_str()));
            break;
        }
        if a.starts_with('-') {
            match a {
                "--quiet" | "-q" | "--no-user-output-enabled" | "--uri" => {
                    i += 1;
                }
                "--project" | "--configuration" | "--account" | "--billing-project"
                | "--format" | "--filter" | "--verbosity" | "--flatten" | "--sort-by"
                | "--limit" | "--page-size" => {
                    i += 2;
                    if i > args.len() {
                        return false;
                    }
                }
                _ if a.starts_with("--project=")
                    || a.starts_with("--configuration=")
                    || a.starts_with("--account=")
                    || a.starts_with("--billing-project=")
                    || a.starts_with("--format=")
                    || a.starts_with("--filter=")
                    || a.starts_with("--verbosity=")
                    || a.starts_with("--flatten=")
                    || a.starts_with("--sort-by=")
                    || a.starts_with("--limit=")
                    || a.starts_with("--page-size=") =>
                {
                    i += 1;
                }
                _ => return false,
            }
        } else {
            positionals.push(a);
            i += 1;
        }
    }
    matches!(
        positionals.first().copied(),
        Some("config") if matches!(positionals.get(1).copied(), Some("get-value" | "get" | "list"))
    )
}

fn might_read_unredirected_stdin(cmd: &str, args: &[Word]) -> bool {
    if !matches!(cmd, "cat" | "head" | "tail" | "wc" | "grep") {
        return false;
    }
    if cmd == "grep" {
        let mut i = 0;
        let mut saw_pattern = false;
        let mut file_count = 0usize;
        while i < args.len() {
            let Some(lit) = literal(&args[i]) else {
                // Non-literal arg could be a file or flag; play safe.
                return true;
            };
            if lit == "-e"
                || lit == "-f"
                || lit == "-A"
                || lit == "-B"
                || lit == "-C"
                || lit == "-m"
            {
                if lit == "-e" {
                    saw_pattern = true;
                }
                i += 2;
                continue;
            }
            if lit.starts_with('-') && lit != "-" {
                if lit == "-r" || lit == "-R" {
                    return false;
                }
                i += 1;
                continue;
            }
            if !saw_pattern {
                saw_pattern = true;
            } else {
                if lit == "-" {
                    return true;
                }
                file_count += 1;
            }
            i += 1;
        }
        return file_count == 0;
    }

    // cat / head / tail / wc
    let mut i = 0;
    let mut file_count = 0usize;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            return true;
        };
        if (cmd == "head" || cmd == "tail") && lit == "-n" {
            i += 2;
            continue;
        }
        if lit == "-" {
            return true;
        }
        if lit.starts_with('-') {
            i += 1;
            continue;
        }
        file_count += 1;
        i += 1;
    }
    file_count == 0
}

fn is_readonly_simple_cmd(sc: &SimpleCmd, from_pipe: bool, stdin_null: bool) -> bool {
    for (_, w) in &sc.assigns {
        if word_has_side_effects(w) {
            return false;
        }
    }
    if !redirs_are_readonly(&sc.redirs) {
        return false;
    }
    let Some(first) = sc.words.first() else {
        return false;
    };
    let Some(cmd_raw) = literal(first) else {
        return false;
    };
    for w in &sc.words[1..] {
        if word_has_side_effects(w) {
            return false;
        }
    }
    let cmd = match cmd_raw.as_str() {
        s if !s.contains('/') => s,
        s if s.starts_with("/bin/") || s.starts_with("/usr/bin/") => {
            s.rsplit('/').next().unwrap_or(s)
        }
        _ => return false,
    };

    match cmd {
        "echo" | "true" | "false" | ":" => true,
        "pwd" => sc.words[1..]
            .iter()
            .all(|w| literal(w).is_some_and(|s| matches!(s.as_str(), "-L" | "-P" | "--"))),
        "cd" => {
            let mut count = 0usize;
            let mut after_dd = false;
            for w in &sc.words[1..] {
                let Some(s) = literal(w) else {
                    return false;
                };
                if !after_dd && s == "--" {
                    after_dd = true;
                } else if !after_dd && matches!(s.as_str(), "-L" | "-P") {
                } else {
                    count += 1;
                }
            }
            count <= 1
        }
        "cat" | "head" | "tail" | "wc" | "ls" | "stat" | "grep" => {
            if cmd == "grep" {
                for w in &sc.words[1..] {
                    if let Some(s) = literal(w) {
                        if s.contains("--save-config") || s == "-P" || s.starts_with("--perl") {
                            return false;
                        }
                    }
                }
            }
            if !stdin_null
                && !from_pipe
                && !redirs_supply_stdin(&sc.redirs)
                && might_read_unredirected_stdin(cmd, &sc.words[1..])
            {
                return false;
            }
            true
        }
        "git" => {
            let Some(args): Option<Vec<String>> = sc.words[1..].iter().map(literal).collect()
            else {
                return false;
            };
            is_readonly_git(&args)
        }
        "gcloud" => {
            let Some(args): Option<Vec<String>> = sc.words[1..].iter().map(literal).collect()
            else {
                return false;
            };
            is_readonly_gcloud(&args)
        }
        _ => false,
    }
}

fn is_readonly_pipeline(pl: &Pipeline, stdin_null: bool) -> bool {
    if pl.cmds.is_empty() {
        return false;
    }
    for (idx, cmd) in pl.cmds.iter().enumerate() {
        let from_pipe = idx > 0;
        match cmd {
            Command::Simple(sc) => {
                if !is_readonly_simple_cmd(sc, from_pipe, stdin_null) {
                    return false;
                }
            }
            Command::Compound(c, redirs) => {
                if !redirs_are_readonly(redirs) {
                    return false;
                }
                let child_stdin_null = stdin_null || from_pipe || redirs_supply_stdin(redirs);
                match c {
                    Compound::Brace(p) | Compound::Subshell(p) => {
                        if !is_strictly_readonly_program(p, child_stdin_null) {
                            return false;
                        }
                    }
                    Compound::If { conds, els } => {
                        for (cond, body) in conds {
                            if !is_strictly_readonly_program(cond, child_stdin_null)
                                || !is_strictly_readonly_program(body, child_stdin_null)
                            {
                                return false;
                            }
                        }
                        if let Some(e) = els {
                            if !is_strictly_readonly_program(e, child_stdin_null) {
                                return false;
                            }
                        }
                    }
                    Compound::While { .. } | Compound::For { .. } | Compound::Case { .. } => {
                        return false;
                    }
                    Compound::Cond { expr, .. } => {
                        if cond_has_side_effects(expr) {
                            return false;
                        }
                    }
                }
            }
            Command::FuncDef(..) => return false,
        }
    }
    true
}

pub fn is_strictly_readonly_program(prog: &Program, stdin_null: bool) -> bool {
    if prog.items.is_empty() {
        return false;
    }
    for item in &prog.items {
        if item.bg {
            return false;
        }
        if !is_readonly_pipeline(&item.andor.first, stdin_null) {
            return false;
        }
        for (_, pl) in &item.andor.rest {
            if !is_readonly_pipeline(pl, stdin_null) {
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Shadow Comparison Execution & Redacted Logging
// ---------------------------------------------------------------------------

fn append_log_line(path: &Path, line: &str) {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let s = path.to_string_lossy();
    let fd = sys::open_plain(
        &s,
        libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_CLOEXEC,
        0o600,
    );
    if fd >= 0 {
        sys::write_all(fd, line.as_bytes());
        sys::close(fd);
    }
}

fn log_compare_event(mismatch: bool, kind: &str, details: &str, form_str: &str) {
    let safe_form = ipc::redact_secrets(form_str).replace('\n', " ");
    let safe_details = ipc::redact_secrets(details).replace('\n', " ");
    let line = format!("{kind}\t{safe_details}\tform={safe_form}\n");

    let wrote_custom = if let Ok(p) = std::env::var("RUSH_AGENT_COMPARE_LOG") {
        if !p.is_empty() {
            append_log_line(Path::new(&p), &line);
            true
        } else {
            false
        }
    } else {
        false
    };

    if mismatch {
        if let Ok(trace_path) = std::env::var("RUSH_AGENT_TRACE") {
            if !trace_path.is_empty() {
                agent::trace(
                    "compare_mismatch",
                    &format!("{safe_details} form={safe_form}"),
                );
                return;
            }
        }
        if !wrote_custom {
            let dir = ipc::daemon_dir(None);
            if ipc::trusted_daemon_dir(&dir) {
                append_log_line(&dir.join("compare-mismatch.log"), &line);
            }
        }
    }
}

fn make_pipe() -> Option<(i32, i32)> {
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    sys::set_cloexec(fds[0]);
    sys::set_cloexec(fds[1]);
    Some((fds[0], fds[1]))
}

fn read_two_pipes(fd_a: i32, fd_b: i32) -> (Vec<u8>, Vec<u8>) {
    ipc::set_nonblock(fd_a);
    ipc::set_nonblock(fd_b);
    let mut out_a = Vec::new();
    let mut out_b = Vec::new();
    let mut open_a = true;
    let mut open_b = true;
    let mut buf = [0u8; 8192];

    while open_a || open_b {
        let mut pfds = Vec::with_capacity(2);
        if open_a {
            pfds.push(libc::pollfd {
                fd: fd_a,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        if open_b {
            pfds.push(libc::pollfd {
                fd: fd_b,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            if sys::errno() == libc::EINTR {
                continue;
            }
            break;
        }
        for pfd in &pfds {
            if pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                let target = if pfd.fd == fd_a {
                    &mut out_a
                } else {
                    &mut out_b
                };
                loop {
                    let n = sys::read_fd(pfd.fd, &mut buf);
                    if n > 0 {
                        target.extend_from_slice(&buf[..n as usize]);
                    } else if n == 0 {
                        if pfd.fd == fd_a {
                            open_a = false;
                        } else {
                            open_b = false;
                        }
                        break;
                    } else {
                        let e = sys::errno();
                        if e == libc::EAGAIN || e == libc::EWOULDBLOCK {
                            break;
                        }
                        if pfd.fd == fd_a {
                            open_a = false;
                        } else {
                            open_b = false;
                        }
                        break;
                    }
                }
            }
        }
    }
    sys::close(fd_a);
    sys::close(fd_b);
    (out_a, out_b)
}

fn wait_status_code(pid: libc::pid_t) -> i32 {
    let mut status: libc::c_int = 0;
    loop {
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r < 0 && sys::errno() == libc::EINTR {
            continue;
        }
        if r < 0 {
            return 1;
        }
        break;
    }
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        1
    }
}

fn build_shadow_invocation(
    raw_inv: &str,
    cwd_offset: usize,
    cwd_end: usize,
    shadow_cwd: &Path,
) -> String {
    let prefix = &raw_inv[..cwd_offset];
    let suffix = &raw_inv[cwd_end..];
    let quoted = crate::raw::os_string(shadow_cwd).replace('\'', "'\"'\"'");
    format!("{prefix}'{quoted}'{suffix}")
}

/// If `RUSH_AGENT_COMPARE=1` is set and `prog` is strictly read-only, execute `rush` in a
/// forked child to capture its output, emit it to the caller, re-run the same invocation in
/// `zsh` against a temporary cwd file, log any mismatch (redacted, no raw command text), and
/// exit with `rush`'s status. Returns only if shadow comparison does not apply.
pub(crate) fn maybe_shadow_compare(
    prog: &Program,
    parsed: &Invocation,
    index: &Index,
    raw_inv: &str,
    zsh: &str,
) {
    if std::env::var("RUSH_AGENT_COMPARE").ok().as_deref() != Some("1") {
        return;
    }
    let form_str = form::classify_program(prog);
    if !is_strictly_readonly_program(prog, parsed.stdin_null) {
        if std::env::var("RUSH_AGENT_COMPARE_LOG")
            .ok()
            .is_some_and(|v| !v.is_empty())
        {
            log_compare_event(false, "compare_skip", "reason=not_readonly", &form_str);
        }
        return;
    }

    let (Some((out_r, out_w)), Some((err_r, err_w))) = (make_pipe(), make_pipe()) else {
        return;
    };

    let pid = unsafe { libc::fork() };
    if pid < 0 {
        sys::close(out_r);
        sys::close(out_w);
        sys::close(err_r);
        sys::close(err_w);
        return;
    }
    if pid == 0 {
        sys::close(out_r);
        sys::close(err_r);
        if out_w != 1 {
            sys::dup2(out_w, 1);
            sys::close(out_w);
        }
        if err_w != 2 {
            sys::dup2(err_w, 2);
            sys::close(err_w);
        }
        // this child runs the request, and the parent sends no record
        crate::ipc::set_layer(crate::ipc::Layer::Request);
        let st = agent::execute_rush_prog(prog, parsed, index, zsh, agent::Dialect::Zsh);
        sys::exit_process(st & 0xff)
    }

    sys::close(out_w);
    sys::close(err_w);
    let (rush_stdout, rush_stderr) = read_two_pipes(out_r, err_r);
    let rush_status = wait_status_code(pid);

    // Emit rush's exact output to the caller immediately.
    if !rush_stdout.is_empty() {
        sys::write_all(1, &rush_stdout);
    }
    if !rush_stderr.is_empty() {
        sys::write_all(2, &rush_stderr);
    }

    // Re-run in zsh using a separate temporary cwd output file.
    let base_tmp = std::env::var("TMPDIR")
        .ok()
        .filter(|d| d.starts_with('/'))
        .unwrap_or_else(|| "/tmp".to_string());
    let shadow_cwd = PathBuf::from(base_tmp.trim_end_matches('/'))
        .join(format!("rush-shadow-cwd-{}", unsafe { libc::getpid() }));
    let zsh_inv = build_shadow_invocation(raw_inv, parsed.cwd_offset, parsed.cwd_end, &shadow_cwd);

    let mut cmd = std::process::Command::new(crate::raw::os(zsh));
    cmd.arg("-c")
        .arg(crate::raw::os(&zsh_inv))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("RUSH_AGENT_COMPARE")
        .env_remove("RUSH_AGENT_COMPARE_LOG")
        .env_remove("RUSH_AGENT_TRACE");

    if let Ok(zsh_out) = cmd.output() {
        let zsh_status = zsh_out.status.code().unwrap_or_else(|| {
            use std::os::unix::process::ExitStatusExt;
            zsh_out.status.signal().map(|s| 128 + s).unwrap_or(1)
        });
        let mut diffs = Vec::new();
        if rush_stdout != zsh_out.stdout {
            diffs.push("stdout");
        }
        if rush_stderr != zsh_out.stderr {
            diffs.push("stderr");
        }
        if (rush_status & 0xff) != (zsh_status & 0xff) {
            diffs.push("status");
        }
        if diffs.is_empty() {
            if std::env::var("RUSH_AGENT_COMPARE_LOG")
                .ok()
                .is_some_and(|v| !v.is_empty())
            {
                log_compare_event(
                    false,
                    "compare_match",
                    &format!("status={rush_status}"),
                    &form_str,
                );
            }
        } else {
            let details = format!(
                "fields={} rush_status={} zsh_status={} rush_out={} zsh_out={} rush_err={} zsh_err={}",
                diffs.join(","),
                rush_status & 0xff,
                zsh_status & 0xff,
                rush_stdout.len(),
                zsh_out.stdout.len(),
                rush_stderr.len(),
                zsh_out.stderr.len()
            );
            log_compare_event(true, "compare_mismatch", &details, &form_str);
        }
    } else {
        log_compare_event(
            true,
            "compare_mismatch",
            "fields=zsh_spawn_failed",
            &form_str,
        );
    }

    let _ = std::fs::remove_file(&shadow_cwd);
    sys::exit_process(rush_status & 0xff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_zsh as parse;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rush-unit-rollout-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cli_parsing_and_settings_lifecycle() {
        let dir = temp_dir("cli");
        let settings = dir.join("settings.json");
        let s_arg = settings.to_string_lossy().into_owned();

        // Help & arg errors
        assert_eq!(run_agent_cli(&[]), 2);
        assert_eq!(run_agent_cli(&["-h".into()]), 0);
        assert_eq!(run_agent_cli(&["--help".into()]), 0);
        assert_eq!(run_agent_cli(&["bogus".into()]), 2);
        assert_eq!(run_agent_cli(&["status".into(), "--apply".into()]), 2);
        assert_eq!(run_agent_cli(&["on".into(), "--settings".into()]), 2);
        assert_eq!(run_agent_cli(&["on".into(), "--settings=".into()]), 2);
        assert_eq!(run_agent_cli(&["on".into(), "--bogus".into()]), 2);
        assert_eq!(run_agent_cli(&["on".into(), "--help".into()]), 0);

        // Fresh settings: dry-run on, apply on (with --settings= and --confirm), idempotent on, status, off dry-run, off apply (removes empty settings file)
        assert_eq!(
            run_agent_cli(&["on".into(), format!("--settings={s_arg}")]),
            0
        );
        assert!(!settings.exists());

        assert_eq!(
            run_agent_cli(&[
                "on".into(),
                "--confirm".into(),
                "--settings".into(),
                s_arg.clone()
            ]),
            0
        );
        assert!(settings.exists());
        let backup = backup_path_for(&settings);
        assert!(backup.exists());

        // Second `on --apply` keeps existing backup
        assert_eq!(
            run_agent_cli(&[
                "on".into(),
                "--apply".into(),
                "--settings".into(),
                s_arg.clone()
            ]),
            0
        );
        assert_eq!(
            run_agent_cli(&["status".into(), "--settings".into(), s_arg.clone()]),
            0
        );
        assert_eq!(
            run_agent_cli(&["off".into(), "--settings".into(), s_arg.clone()]),
            0
        );
        assert!(settings.exists());

        // Apply off removes empty newly-created settings file & backup
        assert_eq!(
            run_agent_cli(&[
                "off".into(),
                "--apply".into(),
                "--settings".into(),
                s_arg.clone()
            ]),
            0
        );
        assert!(!settings.exists());
        assert!(!backup.exists());

        // Off with settings_existed=false but extra keys added afterwards -> writes remaining JSON
        assert_eq!(
            run_agent_cli(&[
                "on".into(),
                "--apply".into(),
                "--settings".into(),
                s_arg.clone()
            ]),
            0
        );
        std::fs::write(
            &settings,
            "{\"extra\":[1,{\"k\":\"v\"},[]],\"empty\":{},\"env\":{\"CLAUDE_CODE_SHELL_PREFIX\":\"rush-agent\"}}\n",
        )
        .unwrap();
        assert_eq!(
            run_agent_cli(&[
                "off".into(),
                "--apply".into(),
                "--settings".into(),
                s_arg.clone()
            ]),
            0
        );
        assert!(settings.exists());
        let after = std::fs::read_to_string(&settings).unwrap();
        assert!(after.contains("\"extra\""));
        assert!(!after.contains("CLAUDE_CODE_SHELL_PREFIX"));

        // Off without backup when prefix is rush-agent vs custom non-rush value
        std::fs::write(
            &settings,
            "{\"env\":{\"CLAUDE_CODE_SHELL_PREFIX\":\"/usr/bin/rush-agent\",\"OTHER\":\"1\"}}\n",
        )
        .unwrap();
        assert_eq!(
            run_agent_cli(&[
                "off".into(),
                "--apply".into(),
                "--settings".into(),
                s_arg.clone()
            ]),
            0
        );
        let after2 = std::fs::read_to_string(&settings).unwrap();
        assert!(!after2.contains("CLAUDE_CODE_SHELL_PREFIX"));
        assert!(after2.contains("\"OTHER\""));

        std::fs::write(
            &settings,
            "{\"env\":{\"CLAUDE_CODE_SHELL_PREFIX\":\"/custom/wrap\"}}\n",
        )
        .unwrap();
        assert_eq!(
            run_agent_cli(&[
                "off".into(),
                "--apply".into(),
                "--settings".into(),
                s_arg.clone()
            ]),
            0
        );
        assert!(std::fs::read_to_string(&settings)
            .unwrap()
            .contains("/custom/wrap"));

        // Error branches: non-object JSON, non-object `env`, corrupt backup, empty whitespace settings
        std::fs::write(&settings, "   \n").unwrap();
        assert!(read_settings_json(&settings).unwrap().1);
        std::fs::write(&settings, "[1,2]").unwrap();
        assert_eq!(cmd_on(&settings, false), 1);
        assert_eq!(cmd_off(&settings, false), 1);
        assert_eq!(cmd_status(&settings), 1);

        std::fs::write(&settings, "{\"env\":123}").unwrap();
        assert_eq!(cmd_on(&settings, false), 1);
        assert_eq!(cmd_off(&settings, false), 1);
        assert_eq!(cmd_status(&settings), 1);

        std::fs::write(&settings, "{}").unwrap();
        std::fs::write(&backup, "{bad").unwrap();
        assert_eq!(cmd_off(&settings, false), 1);
        let _ = std::fs::remove_file(&backup);

        // Helpers: resolve_settings_path, format_json_opt, write_pretty_json, set_env_prefix errors, atomic_write_file error
        assert_eq!(
            resolve_settings_path(Some(settings.clone())).unwrap(),
            settings
        );
        assert!(resolve_settings_path(None).is_ok());
        assert_eq!(format_json_opt(None), "<absent>");
        assert_eq!(format_json_opt(Some(&Json::Int(7))), "7");
        let mut pretty = String::new();
        write_pretty_json(
            &Json::Array(vec![
                Json::Int(1),
                Json::Array(vec![]),
                Json::Object(vec![]),
            ]),
            0,
            &mut pretty,
        );
        assert!(pretty.contains("[\n  1,\n  [],\n  {}\n]"));

        let mut non_obj = Json::Int(1);
        assert!(inspect_env_prefix(&non_obj).is_err());
        assert!(set_env_prefix(&mut non_obj, None, false).is_err());
        let mut bad_env = Json::Object(vec![("env".into(), Json::Bool(true))]);
        assert!(set_env_prefix(&mut bad_env, None, false).is_err());

        // atomic_write_file fails when target path is an existing directory
        let sub = dir.join("is_dir");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(atomic_write_file(&sub, b"x", 0o644).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn readonly_classifier_and_shadow_helpers() {
        let ro = |s: &str, stdin_null: bool| {
            let p = parse(s).unwrap();
            is_strictly_readonly_program(&p, stdin_null)
        };

        // Empty, background, simple builtins, paths
        assert!(!is_strictly_readonly_program(&Program::default(), false));
        assert!(!ro("echo hi &", false));
        assert!(ro(
            "echo hi && true || false; :; /bin/echo ok; /usr/bin/pwd -L -P --",
            false
        ));
        assert!(!ro("pwd extra", false));
        assert!(!ro("/opt/custom/tool", false));
        assert!(ro("cd -L -- /tmp", false));
        assert!(!ro("cd /a /b", false));
        assert!(!ro("cd $DIR", false));
        assert!(!ro("rm -rf /tmp/x", false));
        assert!(!ro("$CMD a", false));
        assert!(!ro("X=$(id) echo hi", false));
        assert!(!ro("echo $(id)", false));
        assert!(!ro("echo \"a$(id)\"", false));
        assert!(!ro("echo $((1 + $(id)))", false));

        // Parameter expansions side effects
        assert!(ro(
            "echo $a ${#a} ${a:-b} ${a:?e} ${a:+c} ${a#p} ${a%s} ${a/x/y} ${a:0:1} ~",
            false
        ));
        assert!(!ro("echo ${a:=b}", false));
        assert!(!ro("echo ${a:-$(id)}", false));
        assert!(!ro("echo ${a/$(id)/y}", false));
        assert!(!ro("echo ${a/x/$(id)}", false));
        assert!(!ro("echo ${a:$(id):1}", false));
        assert!(!ro("echo ${a:0:$(id)}", false));

        // Redirections
        assert!(ro("cat < /etc/hosts 2>&1 1>&- 0<&0", false));
        assert!(ro("cat <<'EOF'\nhi\nEOF", false));
        assert!(ro("cat <<< hi", false));
        assert!(!ro("cat <<EOF\n$(id)\nEOF", false));
        assert!(!ro("echo hi > /tmp/x", false));
        assert!(!ro("echo hi >> /tmp/x", false));
        assert!(!ro("echo hi &> /tmp/x", false));
        assert!(!ro("echo hi &>> /tmp/x", false));
        assert!(!ro("echo hi <> /tmp/x", false));
        assert!(!ro("echo hi 2>&3", false));
        assert!(!ro("echo hi 0<&3", false));
        assert!(!ro("echo hi > $(id)", false));
        assert!(!ro("echo hi 2>&$FD", false));
        assert!(!ro("echo hi 0<&$FD", false));

        // Stdin-reading tools: cat/head/tail/wc/grep
        assert!(!ro("cat", false));
        assert!(ro("cat", true));
        assert!(ro("echo x | cat", false));
        assert!(ro("cat file.txt", false));
        assert!(!ro("cat -", false));
        assert!(!ro("cat $F", false));
        assert!(ro("head -n 5 file.txt", false));
        assert!(ro("tail -n 5 -q file.txt", false));
        assert!(!ro("wc -l", false));
        assert!(ro("grep -r pat", false));
        assert!(ro("grep -R pat", false));
        assert!(ro("grep -e pat -A 1 -i file.txt", false));
        assert!(!ro("grep pat", false));
        assert!(!ro("grep pat -", false));
        assert!(!ro("grep $PAT file.txt", false));
        assert!(!ro("grep --save-config=x pat file.txt", false));
        assert!(!ro("grep -P pat file.txt", false));
        assert!(!ro("grep --perl-regexp pat file.txt", false));

        // git readonly rules
        assert!(ro(
            "git -C /tmp --no-pager -P --bare --git-dir=.git --work-tree=. status",
            false
        ));
        assert!(ro("git --git-dir .git rev-parse HEAD", false));
        assert!(ro("git log -n 5", false));
        assert!(ro("git diff HEAD", false));
        assert!(ro("git show HEAD", false));
        assert!(!ro("git -C", false));
        assert!(!ro("git --unknown status", false));
        assert!(!ro("git --no-pager", false));
        assert!(!ro("git log --output=/tmp/x", false));
        assert!(!ro("git diff --ext-diff", false));
        assert!(!ro("git show --exec=sh", false));
        assert!(!ro("git commit -m x", false));
        assert!(!ro("git $SUB", false));

        // git branch readonly rules
        assert!(ro("git branch -a -r -v --show-current --no-abbrev --color --no-color --contains HEAD --format=%H --abbrev=7 --sort=refname --color=never --merged=main --no-merged=dev --points-at=HEAD --no-contains=main --contains=main", false));
        assert!(ro("git branch -l 'feat/*'", false));
        assert!(!ro("git branch new-branch", false));
        assert!(!ro("git branch --contains", false));
        assert!(!ro("git branch -D old", false));

        // gcloud readonly rules
        assert!(ro("gcloud --quiet -q --no-user-output-enabled --uri --project p --format=json --filter=x --verbosity=info --flatten=a --sort-by b --limit 5 --page-size=10 --configuration=c --account=a --billing-project=p -- config get-value core/project", false));
        assert!(ro("gcloud config get core/project", false));
        assert!(ro("gcloud config list", false));
        assert!(!ro("gcloud config set core/project x", false));
        assert!(!ro("gcloud --project", false));
        assert!(!ro("gcloud --bogus config list", false));
        assert!(!ro("gcloud $X list", false));

        // Compounds & conds
        assert!(ro("{ echo a; } && (echo b)", false));
        assert!(ro(
            "if [[ -n a && ! -z b || a == b ]]; then echo y; else echo n; fi",
            false
        ));
        assert!(!ro("if [[ $(id) == a ]]; then echo y; fi", false));
        assert!(!ro("{ echo a; } > /tmp/out", false));
        assert!(!ro("while true; do echo a; done", false));
        assert!(!ro("for x in a; do echo a; done", false));
        assert!(!ro("case x in a) echo a;; esac", false));
        assert!(!ro("f() { echo a; }", false));

        // Shadow helpers: build_shadow_invocation, make_pipe + read_two_pipes, wait_status_code, log_compare_event
        let raw = "cmd >| '/tmp/old' && true";
        let off = raw.find("'/tmp/old'").unwrap();
        let end = off + "'/tmp/old'".len();
        let built = build_shadow_invocation(raw, off, end, Path::new("/tmp/a'b"));
        assert!(built.contains("'/tmp/a'\"'\"'b'"));

        let (ra, wa) = make_pipe().unwrap();
        let (rb, wb) = make_pipe().unwrap();
        sys::write_all(wa, b"out-a");
        sys::write_all(wb, b"out-b");
        sys::close(wa);
        sys::close(wb);
        assert_eq!(
            read_two_pipes(ra, rb),
            (b"out-a".to_vec(), b"out-b".to_vec())
        );

        assert_eq!(wait_status_code(i32::MAX), 1);

        let dir = temp_dir("log");
        let log_file = dir.join("sub").join("cmp.log");
        append_log_line(&log_file, "line1\n");
        assert_eq!(std::fs::read_to_string(&log_file).unwrap(), "line1\n");

        // Wave K: `cmd_on`/`cmd_off`/`cmd_status` error branches (unwritable path, corrupt JSON, missing backup, read-only dir)
        assert_eq!(
            run_agent_cli(&[
                "on".into(),
                "--apply".into(),
                "--settings".into(),
                "/dev/null/sub/settings.json".into()
            ]),
            1
        );
        assert_eq!(
            run_agent_cli(&[
                "off".into(),
                "--apply".into(),
                "--settings".into(),
                "/dev/null/sub/settings.json".into()
            ]),
            0
        );
        assert_eq!(
            run_agent_cli(&[
                "status".into(),
                "--settings".into(),
                "/dev/null/sub/settings.json".into()
            ]),
            0
        );
        let bad_json = dir.join("bad.json");
        std::fs::write(&bad_json, "{not valid json").unwrap();
        let bad_s = bad_json.to_string_lossy().into_owned();
        assert_eq!(
            run_agent_cli(&["on".into(), "--settings".into(), bad_s.clone()]),
            1
        );
        assert_eq!(
            run_agent_cli(&["off".into(), "--settings".into(), bad_s.clone()]),
            1
        );
        assert_eq!(
            run_agent_cli(&["status".into(), "--settings".into(), bad_s]),
            1
        );

        // Wave P: `cmd_off` error paths (non-object settings.json, corrupt backup, unwritable dir for atomic write & backup removal)
        let ro_dir = dir.join("ro_off");
        std::fs::create_dir_all(&ro_dir).unwrap();
        let ro_set = ro_dir.join("settings.json");
        std::fs::write(
            &ro_set,
            "{\"env\":{\"CLAUDE_CODE_SHELL_PREFIX\":\"/usr/local/bin/rush\"},\"other\":1}\n",
        )
        .unwrap();
        let ro_bk = backup_path_for(&ro_set);
        std::fs::write(
            &ro_bk,
            "{\"settings_existed\":false,\"had_env\":false,\"prev_prefix\":null}\n",
        )
        .unwrap();
        // Corrupt backup file -> `cmd_off` returns 1
        let bad_bk_set = dir.join("bad_bk_settings.json");
        std::fs::write(&bad_bk_set, "{}\n").unwrap();
        std::fs::write(backup_path_for(&bad_bk_set), "{bad json").unwrap();
        assert_eq!(cmd_off(&bad_bk_set, true), 1);
        // Unwritable parent dir: write_json_atomic fails on remove_settings_file=true (with extra key) & false
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(cmd_off(&ro_set, true), 1);
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_file(&ro_bk);
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(cmd_off(&ro_set, true), 1);
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Wave U: `cmd_on` error paths (non-object `env`, unwritable dir for backup & atomic write)
        let bad_env_set = dir.join("bad_env.json");
        std::fs::write(&bad_env_set, "{\"env\":123}\n").unwrap();
        assert_eq!(cmd_on(&bad_env_set, false), 1);
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(cmd_on(&ro_set, true), 1);
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }
}
