//! Issue 001: Anonymized command-form classifier.
//!
//! Classifies parsed shell ASTs into anonymized command shapes (never retaining
//! file paths, tokens, secrets, URLs, or arbitrary argument values) so coverage
//! and fallback reasons can be measured safely on real agent transcripts.

use crate::ast::*;
use crate::builtins;
use crate::guard::literal;
use crate::tools;

#[derive(Debug, Clone)]
pub struct CommandForm {
    pub name: String,
    pub form: String,
    pub status: &'static str,
}

const FUSIBLE_TOOLS: &[&str] = &[
    "grep", "cat", "head", "tail", "cut", "wc", "ls", "sort", "uniq", "tr", "sed", "base64",
    "shasum",
];

const GIT_SUBCMDS: &[&str] = &[
    "add",
    "am",
    "apply",
    "bisect",
    "blame",
    "branch",
    "checkout",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "config",
    "describe",
    "diff",
    "fetch",
    "grep",
    "init",
    "log",
    "ls-files",
    "ls-tree",
    "merge",
    "mv",
    "pull",
    "push",
    "rebase",
    "reflog",
    "remote",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "rm",
    "shortlog",
    "show",
    "stash",
    "status",
    "submodule",
    "switch",
    "tag",
    "worktree",
];

const GH_SUBCMDS: &[&str] = &[
    "actions",
    "alias",
    "api",
    "attestation",
    "auth",
    "browse",
    "cache",
    "checks",
    "close",
    "codespace",
    "comment",
    "config",
    "create",
    "delete",
    "diff",
    "download",
    "edit",
    "extension",
    "fork",
    "gist",
    "gpg-key",
    "issue",
    "label",
    "list",
    "merge",
    "org",
    "pr",
    "project",
    "ready",
    "release",
    "reopen",
    "repo",
    "rerun",
    "review",
    "ruleset",
    "run",
    "search",
    "secret",
    "ssh-key",
    "status",
    "variable",
    "view",
    "watch",
    "workflow",
];

const GCLOUD_SUBCMDS: &[&str] = &[
    "artifacts",
    "auth",
    "builds",
    "clusters",
    "compute",
    "config",
    "container",
    "create",
    "delete",
    "deploy",
    "describe",
    "functions",
    "get",
    "iam",
    "info",
    "init",
    "instances",
    "list",
    "logging",
    "login",
    "projects",
    "pubsub",
    "run",
    "services",
    "set",
    "sql",
    "storage",
    "update",
    "version",
    "zones",
];

fn is_safe_cmd_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !s.starts_with('.')
}

fn sanitize_flag(arg: &str) -> Option<String> {
    if arg == "--" || arg == "-" {
        return None;
    }
    if let Some(rest) = arg.strip_prefix("--") {
        let name = rest.split('=').next().unwrap_or("");
        if !name.is_empty()
            && name.len() <= 32
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Some(format!("--{name}"));
        }
        return None;
    }
    if let Some(rest) = arg.strip_prefix('-') {
        if !rest.is_empty() && rest.len() <= 12 && rest.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Some(format!("-{rest}"));
        }
    }
    None
}

fn is_known_subcmd(cmd: &str, word: &str) -> bool {
    match cmd {
        "git" => GIT_SUBCMDS.contains(&word),
        "gh" | "glab" => GH_SUBCMDS.contains(&word),
        "gcloud" => GCLOUD_SUBCMDS.contains(&word),
        _ => false,
    }
}

fn classify_simple(sc: &SimpleCmd) -> CommandForm {
    let Some(first) = sc.words.first() else {
        return CommandForm {
            name: "<assign>".into(),
            form: "<assign>".into(),
            status: "builtin",
        };
    };
    let Some(raw_name) = literal(first) else {
        return CommandForm {
            name: "<dynamic>".into(),
            form: "<dynamic>".into(),
            status: "unclassified",
        };
    };
    let name = if is_safe_cmd_name(&raw_name) {
        raw_name
    } else {
        "<path-cmd>".to_string()
    };

    let status = if name == "<path-cmd>" {
        "external"
    } else if builtins::is_builtin(&name) {
        "builtin"
    } else if tools::is_tool(&name) {
        "in-process"
    } else {
        "external"
    };

    let mut tokens: Vec<String> = vec![name.clone()];
    let mut subcmd_budget: usize = match name.as_str() {
        "git" => 1,
        "gh" | "glab" => 2,
        "gcloud" => 3,
        _ => 0,
    };
    let mut skip_next_val = false;
    for w in sc.words.iter().skip(1) {
        if skip_next_val {
            skip_next_val = false;
            continue;
        }
        let Some(lit) = literal(w) else {
            continue;
        };
        if lit == "--" {
            break;
        }
        if let Some(flag) = sanitize_flag(&lit) {
            // Flags that commonly take an argument value (e.g. -X POST, -H 'Auth...', -m 'msg', -n 5, -f file)
            if matches!(
                flag.as_str(),
                "-X" | "-H"
                    | "-m"
                    | "-n"
                    | "-f"
                    | "-o"
                    | "-e"
                    | "-d"
                    | "-a"
                    | "-i"
                    | "-C"
                    | "-A"
                    | "-B"
                    | "--repo"
                    | "--project"
                    | "--header"
                    | "--field"
                    | "--jq"
                    | "--format"
                    | "--method"
            ) {
                skip_next_val = true;
            }
            if !tokens.contains(&flag) && tokens.len() < 6 {
                tokens.push(flag);
            }
        } else if subcmd_budget > 0 && is_known_subcmd(&name, &lit) {
            tokens.push(lit);
            subcmd_budget -= 1;
        }
    }

    CommandForm {
        name,
        form: tokens.join(" "),
        status,
    }
}

fn collect_commands(prog: &Program, out: &mut Vec<CommandForm>) {
    for item in &prog.items {
        collect_pipeline(&item.andor.first, out);
        for (_, pl) in &item.andor.rest {
            collect_pipeline(pl, out);
        }
    }
}

fn collect_pipeline(pl: &Pipeline, out: &mut Vec<CommandForm>) {
    for cmd in &pl.cmds {
        collect_cmd(cmd, out);
    }
}

fn collect_cmd(cmd: &Command, out: &mut Vec<CommandForm>) {
    match cmd {
        Command::Simple(sc) => out.push(classify_simple(sc)),
        Command::Compound(c, _) => match c {
            Compound::Brace(p) | Compound::Subshell(p) => collect_commands(p, out),
            Compound::If { conds, els } => {
                for (cond, body) in conds {
                    collect_commands(cond, out);
                    collect_commands(body, out);
                }
                if let Some(e) = els {
                    collect_commands(e, out);
                }
            }
            Compound::While { cond, body, .. } => {
                collect_commands(cond, out);
                collect_commands(body, out);
            }
            Compound::For { body, .. } => collect_commands(body, out),
            Compound::Case { arms, .. } => {
                for (_, body) in arms {
                    collect_commands(body, out);
                }
            }
        },
        Command::FuncDef(_, body, _) => collect_cmd(body, out),
    }
}

pub fn classify_commands(prog: &Program) -> Vec<CommandForm> {
    let mut out = Vec::new();
    collect_commands(prog, &mut out);
    out
}

fn classify_pipeline_str(pl: &Pipeline) -> String {
    let mut parts = Vec::with_capacity(pl.cmds.len());
    for cmd in &pl.cmds {
        match cmd {
            Command::Simple(sc) => parts.push(classify_simple(sc).form),
            Command::Compound(c, _) => {
                let tag = match c {
                    Compound::Brace(_) => "{ ... }",
                    Compound::Subshell(_) => "( ... )",
                    Compound::If { .. } => "if ...",
                    Compound::While { .. } => "while ...",
                    Compound::For { .. } => "for ...",
                    Compound::Case { .. } => "case ...",
                };
                parts.push(tag.to_string());
            }
            Command::FuncDef(..) => parts.push("fn()".to_string()),
        }
    }
    parts.join(" | ")
}

/// Returns an anonymized structural form for the entire program (zero secrets/paths/values).
pub fn classify_program(prog: &Program) -> String {
    let mut items = Vec::new();
    for item in &prog.items {
        items.push(classify_pipeline_str(&item.andor.first));
        for (_, pl) in &item.andor.rest {
            items.push(classify_pipeline_str(pl));
        }
    }
    items.join("; ")
}

fn pipeline_is_fusible(pl: &Pipeline) -> bool {
    if pl.cmds.len() < 2 {
        return false;
    }
    pl.cmds.iter().all(|c| match c {
        Command::Simple(sc) if sc.assigns.is_empty() && sc.redirs.is_empty() => sc
            .words
            .first()
            .and_then(literal)
            .is_some_and(|n| FUSIBLE_TOOLS.contains(&n.as_str())),
        _ => false,
    })
}

/// Returns true if the program contains at least one multi-stage pipeline eligible for forkless fusion.
pub fn is_fusible_program(prog: &Program) -> bool {
    for item in &prog.items {
        if pipeline_is_fusible(&item.andor.first) {
            return true;
        }
        for (_, pl) in &item.andor.rest {
            if pipeline_is_fusible(pl) {
                return true;
            }
        }
    }
    false
}
