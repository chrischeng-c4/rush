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
    "awk", "grep", "cat", "head", "tail", "cut", "wc", "ls", "sort", "uniq", "tr", "sed", "base64",
    "shasum", "xargs",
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

const GLAB_SUBCMDS: &[&str] = &[
    "api", "auth", "ci", "close", "config", "create", "delete", "diff", "edit", "issue", "label",
    "list", "merge", "mr", "note", "pipeline", "release", "reopen", "repo", "search", "snippet",
    "status", "variable", "view",
];

const GCLOUD_SUBCMDS: &[&str] = &[
    "artifacts",
    "auth",
    "buckets",
    "builds",
    "cat",
    "clusters",
    "compute",
    "config",
    "configurations",
    "container",
    "create",
    "delete",
    "deploy",
    "describe",
    "functions",
    "get",
    "get-value",
    "iam",
    "info",
    "init",
    "instances",
    "list",
    "logging",
    "login",
    "ls",
    "node-pools",
    "objects",
    "print-access-token",
    "projects",
    "pubsub",
    "run",
    "services",
    "set",
    "sql",
    "storage",
    "unset",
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

fn takes_value_flag(cmd: &str, flag: &str) -> bool {
    if matches!(
        flag,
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
        return true;
    }
    match cmd {
        "git" => matches!(
            flag,
            "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path"
        ),
        "gh" => matches!(
            flag,
            "-R" | "-s"
                | "-L"
                | "-l"
                | "-b"
                | "-t"
                | "-q"
                | "-F"
                | "--state"
                | "--limit"
                | "--label"
                | "--assignee"
                | "--base"
                | "--head"
                | "--raw-field"
                | "--template"
                | "--body"
                | "--body-file"
                | "--title"
                | "--hostname"
                | "--cache"
                | "--input"
        ),
        "glab" => matches!(
            flag,
            "-R" | "-F"
                | "-t"
                | "-d"
                | "-m"
                | "-s"
                | "-b"
                | "-l"
                | "-a"
                | "-P"
                | "-p"
                | "--state"
                | "--per-page"
                | "--page"
                | "--output"
                | "--output-format"
                | "--title"
                | "--description"
                | "--message"
                | "--squash-message"
                | "--source-branch"
                | "--target-branch"
                | "--label"
                | "--assignee"
                | "--raw-field"
                | "--hostname"
                | "--input"
        ),
        "gcloud" => matches!(
            flag,
            "--configuration"
                | "--account"
                | "--region"
                | "--zone"
                | "--cluster"
                | "--location"
                | "--filter"
        ),
        "jq" => matches!(
            flag,
            "--arg" | "--argjson" | "--slurpfile" | "--rawfile" | "--indent" | "-L" | "--from-file"
        ),
        "awk" => matches!(flag, "-F" | "-f" | "-v"),
        "xargs" => matches!(
            flag,
            "-P" | "-I" | "-J" | "-L" | "-n" | "-s" | "-E" | "-R" | "-S"
        ),
        "diff" => matches!(
            flag,
            "-U" | "-C" | "-L" | "-I" | "-F" | "-S" | "-X" | "-x" | "-D" | "-A"
        ),
        "pgrep" => matches!(flag, "-F" | "-G" | "-P" | "-U" | "-d" | "-g" | "-t" | "-u"),
        _ => false,
    }
}

fn is_proven_jq_filter(filter: &str) -> bool {
    let f = filter.trim();
    if f.is_empty() {
        return false;
    }
    let bytes = f.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut escape = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'@' || b == b'$' {
            return false;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &f[start..i];
            let preceded_by_dot = start > 0 && bytes[start - 1] == b'.';
            let mut k = i;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            let followed_by_colon = k < bytes.len() && bytes[k] == b':';
            if !preceded_by_dot
                && !followed_by_colon
                && matches!(
                    ident,
                    "reduce"
                        | "foreach"
                        | "while"
                        | "until"
                        | "if"
                        | "then"
                        | "else"
                        | "elif"
                        | "end"
                        | "def"
                        | "try"
                        | "catch"
                        | "label"
                        | "break"
                        | "import"
                        | "include"
                        | "module"
                        | "input"
                        | "inputs"
                        | "env"
                )
            {
                return false;
            }
            continue;
        }
        i += 1;
    }
    !in_str
}

fn classify_git_status(args: &[Word]) -> &'static str {
    let mut i = 0;
    let mut subcmd: Option<String> = None;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            return "external";
        };
        if lit == "--" {
            return "external";
        }
        if matches!(
            lit.as_str(),
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path"
        ) {
            i += 2;
            continue;
        }
        if lit.starts_with('-') {
            if matches!(lit.as_str(), "-h" | "--help" | "--version") {
                return "external";
            }
            i += 1;
            continue;
        }
        subcmd = Some(lit);
        break;
    }
    let Some(sub) = subcmd else {
        return "external";
    };
    let is_read = matches!(
        sub.as_str(),
        "rev-parse"
            | "ls-files"
            | "ls-tree"
            | "branch"
            | "status"
            | "show"
            | "diff"
            | "log"
            | "grep"
    );
    let is_write = matches!(
        sub.as_str(),
        "add" | "commit" | "switch" | "checkout" | "worktree" | "fetch" | "push"
    );
    if !is_read && !is_write {
        return "external";
    }

    let rest = &args[i + 1..];
    let mut has_commit_msg = false;
    let mut has_no_edit = false;
    let mut wt_sub: Option<String> = None;
    let mut j = 0;
    while j < rest.len() {
        let Some(lit) = literal(&rest[j]) else {
            j += 1;
            continue;
        };
        if lit == "--" {
            break;
        }
        if matches!(
            lit.as_str(),
            "-h" | "--help" | "--version" | "--show-signature" | "--ext-diff" | "--textconv"
        ) {
            return "external";
        }
        if sub == "commit" {
            if lit == "-S" || lit == "--gpg-sign" || lit.starts_with("--gpg-sign=") {
                return "external";
            }
            if lit == "-i" || lit == "--interactive" || lit == "-p" || lit == "--patch" {
                return "external";
            }
            if matches!(
                lit.as_str(),
                "-m" | "--message" | "-F" | "--file" | "-C" | "--reuse-message"
            ) || lit.starts_with("--message=")
                || lit.starts_with("--file=")
                || lit.starts_with("--reuse-message=")
                || (lit.starts_with('-')
                    && !lit.starts_with("--")
                    && (lit.contains('m') || lit.contains('F') || lit.contains('C')))
            {
                has_commit_msg = true;
            }
            if lit == "--no-edit" {
                has_no_edit = true;
            }
        } else if matches!(sub.as_str(), "add" | "checkout")
            && matches!(lit.as_str(), "-i" | "--interactive" | "-p" | "--patch")
        {
            return "external";
        } else if sub == "worktree" && wt_sub.is_none() && !lit.starts_with('-') {
            wt_sub = Some(lit.clone());
        }
        j += 1;
    }

    if sub == "commit" && !has_commit_msg && !has_no_edit {
        return "external";
    }
    if sub == "worktree" {
        match wt_sub.as_deref() {
            Some("add" | "list" | "lock" | "move" | "prune" | "remove" | "repair" | "unlock") => {}
            _ => return "external",
        }
    }
    "in-process"
}

fn classify_gh_status(args: &[Word]) -> &'static str {
    let mut i = 0;
    let mut subcmd: Option<String> = None;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            return "external";
        };
        if lit == "--" {
            return "external";
        }
        if matches!(lit.as_str(), "-R" | "--repo") {
            i += 2;
            continue;
        }
        if lit.starts_with('-') {
            if matches!(lit.as_str(), "-h" | "--help" | "--version") {
                return "external";
            }
            i += 1;
            continue;
        }
        subcmd = Some(lit);
        break;
    }
    let Some(sub) = subcmd else {
        return "external";
    };
    let rest = &args[i + 1..];

    let mut has_json = false;
    let mut has_body = false;
    let mut has_title = false;
    let mut has_fill = false;
    let mut has_edit_flag = false;
    let mut has_merge_mode = false;
    let mut positionals: Vec<Option<String>> = Vec::new();
    let mut j = 0;
    while j < rest.len() {
        let Some(lit) = literal(&rest[j]) else {
            positionals.push(None);
            j += 1;
            continue;
        };
        if lit == "--" {
            break;
        }
        if matches!(
            lit.as_str(),
            "-w" | "--web" | "-h" | "--help" | "--version" | "--template"
        ) || lit.starts_with("--template=")
        {
            return "external";
        }
        if lit == "-q" || lit == "--jq" {
            let Some(next) = rest.get(j + 1).and_then(literal) else {
                return "external";
            };
            if !is_proven_jq_filter(&next) {
                return "external";
            }
            j += 2;
            continue;
        }
        if let Some(jq_expr) = lit.strip_prefix("--jq=") {
            if !is_proven_jq_filter(jq_expr) {
                return "external";
            }
            j += 1;
            continue;
        }
        if lit == "--json" || lit.starts_with("--json=") {
            has_json = true;
            if lit == "--json" {
                j += 2;
                continue;
            }
            j += 1;
            continue;
        }
        if lit == "-b" || lit == "--body" || lit.starts_with("--body=") {
            has_body = true;
            has_edit_flag = true;
            if lit == "-b" || lit == "--body" {
                j += 2;
                continue;
            }
            j += 1;
            continue;
        }
        if lit == "--body-file" {
            if rest.get(j + 1).and_then(literal).as_deref() == Some("-") {
                return "external";
            }
            has_body = true;
            has_edit_flag = true;
            j += 2;
            continue;
        }
        if let Some(bf) = lit.strip_prefix("--body-file=") {
            if bf == "-" {
                return "external";
            }
            has_body = true;
            has_edit_flag = true;
            j += 1;
            continue;
        }
        if lit == "-t" || lit == "--title" || lit.starts_with("--title=") {
            has_title = true;
            has_edit_flag = true;
            if lit == "-t" || lit == "--title" {
                j += 2;
                continue;
            }
            j += 1;
            continue;
        }
        if matches!(lit.as_str(), "-f" | "--fill") {
            has_fill = true;
        }
        if matches!(
            lit.as_str(),
            "--add-label"
                | "--remove-label"
                | "--add-assignee"
                | "--remove-assignee"
                | "--milestone"
        ) || lit.starts_with("--add-label=")
            || lit.starts_with("--remove-label=")
            || lit.starts_with("--add-assignee=")
            || lit.starts_with("--remove-assignee=")
            || lit.starts_with("--milestone=")
        {
            has_edit_flag = true;
        }
        if matches!(
            lit.as_str(),
            "--merge" | "-m" | "--squash" | "-s" | "--rebase" | "-r" | "--auto"
        ) {
            has_merge_mode = true;
        }
        if sub == "api" && (lit == "--input" || lit.starts_with("--input=")) {
            return "external";
        }
        if sub == "issue" && matches!(lit.as_str(), "-e" | "--editor") {
            return "external";
        }
        if takes_value_flag("gh", &lit) {
            j += 2;
            continue;
        }
        if !lit.starts_with('-') {
            positionals.push(Some(lit));
        }
        j += 1;
    }

    match sub.as_str() {
        "api" => {
            if has_title {
                // `-t` on `gh api` is `--template`
                return "external";
            }
            if positionals.is_empty() {
                "external"
            } else {
                "daemon"
            }
        }
        "issue" => match positionals.first().and_then(|o| o.as_deref()) {
            Some("view" | "list") if !has_title && has_json => "daemon",
            Some("comment") if has_body => "daemon",
            Some("create") if has_fill || (has_title && has_body) => "daemon",
            Some("edit") if has_edit_flag => "daemon",
            Some("close") => "daemon",
            _ => "external",
        },
        "pr" => match positionals.first().and_then(|o| o.as_deref()) {
            Some("view" | "list" | "checks") if !has_title && has_json => "daemon",
            Some("diff") if !has_title => "daemon",
            Some("create") if has_fill || (has_title && has_body) => "daemon",
            Some("merge") if has_merge_mode => "daemon",
            _ => "external",
        },
        _ => "external",
    }
}

fn classify_glab_status(args: &[Word]) -> &'static str {
    let mut i = 0;
    let mut subcmd: Option<String> = None;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            return "external";
        };
        if lit == "--" {
            return "external";
        }
        if matches!(lit.as_str(), "-R" | "--repo" | "--hostname") {
            i += 2;
            continue;
        }
        if lit.starts_with('-') {
            if matches!(lit.as_str(), "-h" | "--help" | "--version") {
                return "external";
            }
            i += 1;
            continue;
        }
        subcmd = Some(lit);
        break;
    }
    let Some(sub) = subcmd else {
        return "external";
    };
    let rest = &args[i + 1..];

    let mut has_title = false;
    let mut has_desc = false;
    let mut has_msg = false;
    let mut positionals: Vec<Option<String>> = Vec::new();
    let mut j = 0;
    while j < rest.len() {
        let Some(lit) = literal(&rest[j]) else {
            positionals.push(None);
            j += 1;
            continue;
        };
        if lit == "--" {
            break;
        }
        if matches!(lit.as_str(), "-w" | "--web" | "-h" | "--help" | "--version") {
            return "external";
        }
        if lit == "-t" || lit == "--title" || lit.starts_with("--title=") {
            has_title = true;
            if lit == "-t" || lit == "--title" {
                j += 2;
                continue;
            }
            j += 1;
            continue;
        }
        if lit == "-d" || lit == "--description" || lit.starts_with("--description=") {
            // Note: on `mr merge`, `-d` is `--remove-source-branch` (a bool flag, not description).
            if sub == "mr"
                && positionals.first().and_then(|o| o.as_deref()) == Some("merge")
                && lit == "-d"
            {
                j += 1;
                continue;
            }
            has_desc = true;
            if lit == "-d" || lit == "--description" {
                j += 2;
                continue;
            }
            j += 1;
            continue;
        }
        if lit == "-m"
            || lit == "--message"
            || lit.starts_with("--message=")
            || (lit.starts_with("-m") && lit.len() > 2)
        {
            has_msg = true;
            if lit == "-m" || lit == "--message" {
                j += 2;
                continue;
            }
            j += 1;
            continue;
        }
        if sub == "api" && lit == "--input" {
            if rest.get(j + 1).and_then(literal).as_deref() == Some("-") {
                return "external";
            }
            j += 2;
            continue;
        }
        if sub == "api" && lit == "--input=-" {
            return "external";
        }
        // On `mr merge`, `-s` is `--squash` (bool) and `-d` is `--remove-source-branch` (bool).
        if sub == "mr"
            && positionals.first().and_then(|o| o.as_deref()) == Some("merge")
            && matches!(lit.as_str(), "-s" | "-d")
        {
            j += 1;
            continue;
        }
        if takes_value_flag("glab", &lit) {
            j += 2;
            continue;
        }
        if !lit.starts_with('-') {
            positionals.push(Some(lit));
        }
        j += 1;
    }

    match sub.as_str() {
        "api" => {
            if positionals.is_empty()
                || matches!(
                    positionals.first().and_then(|o| o.as_deref()),
                    Some("graphql" | "/graphql")
                )
            {
                "external"
            } else {
                "daemon"
            }
        }
        "mr" => match positionals.first().and_then(|o| o.as_deref()) {
            Some("view" | "list" | "merge") => "daemon",
            Some("create") if has_title && has_desc => "daemon",
            _ => "external",
        },
        "issue" => match positionals.first().and_then(|o| o.as_deref()) {
            Some("view" | "list" | "close") => "daemon",
            Some("create") if has_title && has_desc => "daemon",
            Some("note") if has_msg => "daemon",
            _ => "external",
        },
        _ => "external",
    }
}

fn classify_gcloud_status(args: &[Word]) -> &'static str {
    let mut subcmds: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            i += 1;
            continue;
        };
        if lit == "--" {
            break;
        }
        if matches!(lit.as_str(), "-h" | "--help" | "--version") {
            return "external";
        }
        if takes_value_flag("gcloud", &lit) {
            i += 2;
            continue;
        }
        if !lit.starts_with('-') && subcmds.len() < 3 {
            subcmds.push(lit);
        }
        i += 1;
    }
    let s0 = subcmds.first().map(|s| s.as_str());
    let s1 = subcmds.get(1).map(|s| s.as_str());
    let s2 = subcmds.get(2).map(|s| s.as_str());
    match (s0, s1, s2) {
        (Some("config"), Some("get-value" | "list"), _) => "in-process",
        (Some("container"), Some("clusters" | "node-pools"), Some("list" | "describe")) => "daemon",
        (Some("storage"), Some("buckets"), Some("list" | "describe")) => "daemon",
        _ => "external",
    }
}

fn classify_jq_status(args: &[Word]) -> &'static str {
    let mut saw_filter = false;
    for w in args {
        let Some(lit) = literal(w) else {
            // Non-literal filter or argument cannot be proven statically.
            if !saw_filter {
                return "external";
            }
            continue;
        };
        if lit == "--" {
            break;
        }
        if !saw_filter && lit.starts_with('-') && lit != "-" {
            if let Some(long) = lit.strip_prefix("--") {
                if !matches!(
                    long,
                    "raw-output" | "compact-output" | "exit-status" | "null-input" | "sort-keys"
                ) {
                    return "external";
                }
            } else if !lit[1..]
                .bytes()
                .all(|b| matches!(b, b'r' | b'c' | b'e' | b'n' | b'S'))
            {
                return "external";
            }
            continue;
        }
        if !saw_filter {
            saw_filter = true;
            if !is_proven_jq_filter(&lit) {
                return "external";
            }
        }
    }
    "in-process"
}

fn classify_awk_status(args: &[Word]) -> &'static str {
    let lits: Vec<Option<String>> = args.iter().map(literal).collect();
    if crate::awk_xargs::is_proven_awk_form(&lits) {
        "in-process"
    } else {
        "external"
    }
}

fn classify_xargs_status(args: &[Word]) -> &'static str {
    let lits: Vec<Option<String>> = args.iter().map(literal).collect();
    if crate::awk_xargs::is_proven_xargs_form(&lits) {
        "in-process"
    } else {
        "external"
    }
}

fn classify_diff_status(args: &[Word]) -> &'static str {
    let mut i = 0;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            break;
        };
        if lit == "--" {
            i += 1;
            break;
        }
        if !lit.starts_with('-') || lit == "-" {
            break;
        }
        if lit == "-u" {
            i += 1;
        } else if let Some(rest) = lit.strip_prefix("-u").or_else(|| lit.strip_prefix("-U")) {
            if rest.is_empty() && lit == "-U" {
                let Some(next) = args.get(i + 1).and_then(literal) else {
                    return "external";
                };
                if next.is_empty() || !next.bytes().all(|b| b.is_ascii_digit()) {
                    return "external";
                }
                i += 2;
            } else if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                i += 1;
            } else {
                return "external";
            }
        } else {
            return "external";
        }
    }
    let files = &args[i..];
    if files.len() != 2 {
        return "external";
    }
    for f in files {
        if literal(f).as_deref() == Some("-") {
            return "external";
        }
    }
    "in-process"
}

fn classify_du_status(args: &[Word]) -> &'static str {
    let mut flag_s = false;
    let mut flag_k = false;
    let mut i = 0;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            break;
        };
        if lit == "--" {
            break;
        }
        if !lit.starts_with('-') || lit == "-" {
            break;
        }
        for b in lit[1..].bytes() {
            match b {
                b's' => flag_s = true,
                b'k' => flag_k = true,
                _ => return "external",
            }
        }
        i += 1;
    }
    if flag_s && flag_k {
        "in-process"
    } else {
        "external"
    }
}

fn classify_df_status(args: &[Word]) -> &'static str {
    let mut flag_k = false;
    let mut i = 0;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            break;
        };
        if lit == "--" {
            break;
        }
        if !lit.starts_with('-') || lit == "-" {
            break;
        }
        if lit == "-k" {
            flag_k = true;
            i += 1;
        } else {
            return "external";
        }
    }
    if flag_k {
        "in-process"
    } else {
        "external"
    }
}

fn classify_pgrep_status(args: &[Word]) -> &'static str {
    let mut i = 0;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            break;
        };
        if lit == "--" {
            i += 1;
            break;
        }
        if !lit.starts_with('-') || lit == "-" {
            break;
        }
        if !lit[1..]
            .bytes()
            .all(|b| matches!(b, b'x' | b'q' | b'l' | b'i'))
        {
            return "external";
        }
        i += 1;
    }
    if args.len().saturating_sub(i) == 1 {
        "in-process"
    } else {
        "external"
    }
}

fn classify_rm_status(args: &[Word]) -> &'static str {
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        let Some(lit) = literal(&args[i]) else {
            break;
        };
        if lit == "--" {
            i += 1;
            break;
        }
        if !lit.starts_with('-') || lit == "-" {
            break;
        }
        if !lit[1..].bytes().all(|b| b == b'f') {
            return "external";
        }
        force = true;
        i += 1;
    }
    if i < args.len() || force {
        "in-process"
    } else {
        "external"
    }
}

fn classify_mv_status(args: &[Word]) -> &'static str {
    let mut i = 0;
    if let Some(lit) = args.first().and_then(literal) {
        if lit == "--" {
            i = 1;
        } else if lit.starts_with('-') && lit != "-" {
            return "external";
        }
    }
    if args.len().saturating_sub(i) == 2 {
        "in-process"
    } else {
        "external"
    }
}

fn classify_chmod_status(args: &[Word]) -> &'static str {
    let mut i = 0;
    if let Some(lit) = args.first().and_then(literal) {
        if lit == "--" {
            i = 1;
        } else if lit.starts_with('-') {
            return "external";
        }
    }
    let rest = &args[i..];
    if rest.len() < 2 {
        return "external";
    }
    let Some(mode) = literal(&rest[0]) else {
        return "external";
    };
    if crate::fs_tools::parse_octal_mode(&mode).is_some() {
        "in-process"
    } else {
        "external"
    }
}

fn classify_status(name: &str, words: &[Word]) -> &'static str {
    if name == "<path-cmd>" {
        "external"
    } else if builtins::is_builtin(name) {
        "builtin"
    } else {
        let rest = words.get(1..).unwrap_or(&[]);
        match name {
            "git" => classify_git_status(rest),
            "gh" => classify_gh_status(rest),
            "glab" => classify_glab_status(rest),
            "gcloud" => classify_gcloud_status(rest),
            "jq" => classify_jq_status(rest),
            "awk" => classify_awk_status(rest),
            "xargs" => classify_xargs_status(rest),
            "diff" => classify_diff_status(rest),
            "du" => classify_du_status(rest),
            "df" => classify_df_status(rest),
            "pgrep" => classify_pgrep_status(rest),
            "rm" => classify_rm_status(rest),
            "mv" => classify_mv_status(rest),
            "chmod" => classify_chmod_status(rest),
            _ if tools::is_tool(name) => "in-process",
            _ => "external",
        }
    }
}

fn is_known_subcmd(cmd: &str, word: &str) -> bool {
    match cmd {
        "git" => GIT_SUBCMDS.contains(&word),
        "gh" => GH_SUBCMDS.contains(&word),
        "glab" => GLAB_SUBCMDS.contains(&word),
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

    let status = classify_status(&name, &sc.words);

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
            if takes_value_flag(&name, flag.as_str()) {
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
            Compound::Cond { .. } => {}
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
                    Compound::Cond { .. } => "[[ ... ]]",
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
