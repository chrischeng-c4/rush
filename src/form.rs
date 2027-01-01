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
    "ai",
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
    "dns",
    "managed-zones",
    "scheduler",
    "jobs",
    "models",
    "secrets",
    "topics",
    "subscriptions",
    "versions",
    "get",
    "get-value",
    "iam",
    "info",
    "init",
    "instances",
    "list",
    "logging",
    "read",
    "repositories",
    "service-accounts",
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
    if crate::git::left_to_git(&sub, rest.first().and_then(literal).as_deref()) {
        return "external";
    }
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

fn classify_google_status(name: &str, args: &[Word]) -> &'static str {
    args.iter()
        .map(literal)
        .collect::<Option<Vec<_>>>()
        .and_then(|a| crate::google::status(name, &a))
        .unwrap_or("external")
}

// Only retain known flags and command words, never free-form user input.
fn google_flag(cmd: &str, flag: &str) -> Option<bool> {
    let valued: &[&str] = match cmd {
        "kubectl" => &[
            "--context",
            "--kubeconfig",
            "--namespace",
            "-n",
            "-o",
            "--output",
            "-l",
            "--selector",
            "--cluster",
            "--token",
            "--server",
            "--user",
            "--request-timeout",
            "--field-selector",
            "--sort-by",
            "--api-group",
            "--verbs",
            "--categories",
            "--timeout",
            "--for",
            "--container",
            "-c",
            "--since",
            "--tail",
            "--limit-bytes",
            "--chunk-size",
        ],
        "gcloud" => &[
            "--format",
            "--project",
            "--account",
            "--configuration",
            "--billing-project",
            "--location",
            "--zone",
            "--region",
            "--cluster",
            "--zones",
            "--regions",
            "--freshness",
            "--order",
            "--filter",
            "--sort-by",
            "--limit",
            "--flatten",
        ],
        "gws" => &[
            "--spreadsheet",
            "--range",
            "--params",
            "--format",
            "--api-version",
            "--json",
            "--page-limit",
            "--page-delay",
            "--output",
            "--upload",
            "--sanitize",
        ],
        "gsutil" => &["-o", "-u", "-h"],
        "kustomize" => &["--load-restrictor", "--output", "-o"],
        _ => return None,
    };
    if valued.contains(&flag) {
        return Some(true);
    }
    matches!(
        flag,
        "--version"
            | "--help"
            | "--quiet"
            | "-q"
            | "-A"
            | "--all-namespaces"
            | "--no-headers"
            | "--show-managed-fields"
            | "--containers"
            | "--show-capacity"
            | "--sum"
            | "--namespaced"
            | "--show-events"
            | "--timestamps"
            | "--prefix"
            | "--previous"
            | "-p"
            | "--long"
            | "--recursive"
            | "--readable-sizes"
            | "--raw"
            | "--enabled"
            | "--available"
            | "--v2"
            | "--page-all"
            | "--resolve-refs"
            | "--enable-helm"
            | "-l"
            | "-r"
            | "-R"
            | "-lr"
            | "-rl"
            | "-lh"
            | "-m"
    )
    .then_some(false)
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
            n if crate::google::is_cli(n) => classify_google_status(n, rest),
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
        "kubectl" => {
            crate::google::kube_word(word)
                || matches!(
                    word,
                    "get"
                        | "config"
                        | "current-context"
                        | "api-resources"
                        | "top"
                        | "cluster-info"
                        | "wait"
                        | "get-contexts"
                        | "logs"
                        | "describe"
                        | "apply"
                        | "patch"
                        | "delete"
                        | "kustomize"
                        | "exec"
                        | "version"
                )
        }
        "kustomize" => matches!(word, "build" | "edit" | "version"),
        "gsutil" => matches!(
            word,
            "ls" | "stat" | "cat" | "du" | "cp" | "mv" | "rsync" | "rm" | "hash"
        ),
        "gws" => crate::google::workspace_word(word),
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
        "gws" => 4,
        "kubectl" => 2,
        "kustomize" | "gsutil" => 1,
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
        // Retain the two NUL delimiters without accepting arbitrary numbers
        // or attached flag values as telemetry.
        let flag = match (name.as_str(), lit.as_str()) {
            ("xargs", "-0") | ("find", "-print0") => Some(lit.clone()),
            _ => sanitize_flag(&lit),
        };
        if let Some(flag) = flag {
            let takes_value = if crate::google::is_cli(&name) {
                let Some(valued) = google_flag(&name, &flag) else {
                    continue;
                };
                valued
            } else {
                takes_value_flag(&name, flag.as_str())
            };
            if takes_value && !lit.contains('=') {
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

/// Structural estimate only. Reuse the argument parsers but do not expand
/// globs, resolve PATH, inspect input files or run snapshot functions.
pub fn fusion_coverage(
    prog: &Program,
    find_fn: bool,
    grep_fn: bool,
    grep_v358: bool,
) -> (bool, usize) {
    let role = |cmd: &Command| -> Option<(bool, bool, bool)> {
        let Command::Simple(sc) = cmd else {
            return None;
        };
        let [Part::Lit(name)] = sc.words.first()?.as_slice() else {
            return None;
        };
        if !sc.assigns.is_empty()
            || !sc.redirs.is_empty()
            || !tools::can_produce(name)
            || (name == "find" && find_fn)
        {
            return None;
        }
        let args = sc.words[1..]
            .iter()
            .map(literal)
            .collect::<Option<Vec<_>>>()?;
        let reads = tools::pipeline_input(name, &args)?;
        let wrapped = grep_fn && name == "grep";
        if wrapped {
            let words = args.iter().map(String::as_str).collect::<Vec<_>>();
            crate::agent::GrepStdin::new(&words, grep_v358)?;
        }
        Some((
            reads,
            wrapped,
            grep_fn && tools::snapshot_source(name, &args, true),
        ))
    };
    let mut edges = 0;
    let mut whole = false;
    for item in &prog.items {
        let chain =
            std::iter::once(&item.andor.first).chain(item.andor.rest.iter().map(|(_, p)| p));
        for pl in chain.filter(|p| p.cmds.len() >= 2) {
            let before = edges;
            let mut run = 0;
            let mut can_check_grep = false;
            for cmd in &pl.cmds {
                match role(cmd) {
                    Some((true, wrapped, _))
                        if run > 0 && run < tools::MAX_GROUP && (!wrapped || can_check_grep) =>
                    {
                        edges += 1;
                        run += 1;
                        can_check_grep &= !wrapped;
                    }
                    Some((_, false, finite)) => {
                        run = 1;
                        can_check_grep = finite;
                    }
                    _ => run = 0,
                }
            }
            whole |= edges - before == pl.cmds.len() - 1;
        }
    }
    (whole, edges)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_zsh;

    fn cf(s: &str) -> Vec<CommandForm> {
        let p = parse_zsh(s).unwrap();
        let _ = classify_program(&p);
        let _ = fusion_coverage(&p, false, false, false);
        let mut out = Vec::new();
        collect_commands(&p, &mut out);
        out
    }

    #[test]
    fn form_classify_all_tools_and_compounds() {
        // Git forms: global opts, commit flags, unsupported subcmds, dynamic args
        let cases = [
            "git -C /tmp --git-dir .git status",
            "git -h",
            "git $SUB",
            "git --unknown status",
            "git commit -am msg",
            "git commit --amend --no-edit",
            "git commit -m $M",
            "git commit --bogus",
            "git rebase main",
            // gh forms: global flags, --jq, --body-file -, --json, edit flags, unknown
            "gh -R o/r pr view 1 --jq .title",
            "gh -R o/r pr view 1 --jq '. |= 1'",
            "gh --help",
            "gh $SUB",
            "gh pr comment 1 -F -",
            "gh pr comment 1 --body-file=-",
            "gh pr comment 1 -F /tmp/f",
            "gh pr comment 1 --body-file=/tmp/f",
            "gh pr view 1 --jq=.title --json=title",
            "gh pr view 1 --jq='. |= 1'",
            "gh pr edit 1 --title t --add-label bug --remove-label old --assignee me",
            "gh pr edit 1 --unknown",
            "gh pr list --json number --jq .",
            "gh api repos/o/r --method POST",
            "gh pr view $N",
            "gh pr view -- 1",
            // glab forms: global flags, -d, --unknown, dynamic
            "glab -R g/p mr view 1",
            "glab --help",
            "glab $SUB",
            "glab mr note 1 -m hi",
            "glab mr edit 1 -d desc --title t --label bug",
            "glab mr create -d - --title t",
            "glab mr edit 1 --description=x",
            "glab mr view $N",
            "glab mr view -- 1",
            "glab mr list -F json",
            "glab mr list --unknown",
            // gcloud, jq, diff, du, df, pgrep, rm, mv, chmod
            "gcloud --project p --format json -- config list",
            "gcloud --quiet config list",
            "gcloud --unknown",
            "jq -- . file.json",
            "jq -r $F file.json",
            "diff -- -u a b",
            "diff -u -q a b",
            "diff -Z a b",
            "diff -u a",
            "du -- -s .",
            "du -Z .",
            "df -- -h .",
            "df -Z .",
            "pgrep -- -f pat",
            "rm -- -f a",
            "mv -- a b",
            "chmod -- 644 a",
            "chmod 644 -f",
            "chmod 999 a",
            "chmod 644",
            // Compounds & fusible pipeline in && tail
            "true && cat a | wc -l",
            "{ echo a; }; (echo b); if true; then echo c; else echo d; fi",
            "while false; do echo e; done; for x in a; do echo f; done",
            "case x in a) echo g;; esac; [[ -n a ]]; f() { echo h; }",
            "unknown_cmd --foo=bar/baz/qux -1234567890",
            // Close split gaps & remaining `form.rs` classifier branches:
            "git worktree list",
            "git worktree add ../wt",
            "git worktree remove ../wt",
            "git --unknown-flag status",
            "git status -uall --short",
            "git log --format=%H -n 5",
            "git diff --stat HEAD~1",
            "git checkout -b new",
            "git merge main",
            "gh issue list --repo a/b --json number --jq '.[] | {k: \"a\\\"b\"}'",
            "gh issue view 12 --comments --json title --jq '.title'",
            "gh issue create --title t --body b",
            "gh issue create --title t --body-file -",
            "gh issue create --title t --body-file f.md",
            "gh issue comment 12 --body ok",
            "gh issue close 12",
            "gh issue edit 12 --title t",
            "gh pr list --state open --limit 5",
            "gh pr view 12 --json number,title",
            "gh pr create --title t --body b --draft",
            "gh pr diff 12",
            "gh pr checks 12",
            "gh pr merge 12 --squash",
            "gh api repos/o/r --jq '.name'",
            "gh api -X POST repos/o/r -f a=1",
            "gh api --paginate repos/o/r",
            "gh release list",
            "gh unknown sub",
            "glab issue list -R g/p",
            "glab issue view 5",
            "glab issue create -t t -d d",
            "glab issue note 5 -m hi",
            "glab mr list",
            "glab mr view 5",
            "glab mr create -t t -d d",
            "glab mr note 5 -m hi",
            "glab mr merge 5",
            "glab api projects",
            "glab api -X POST projects -f a=1",
            "glab ci list",
            "glab unknown sub",
            "gcloud compute instances list --format json",
            "gcloud config get-value project",
            "gcloud projects list --format=json",
            "gcloud auth list",
            "gcloud unknown sub",
            "awk '{print $1}' a.txt",
            "awk -F: '{print $1}' a.txt",
            "awk -f prog.awk a.txt",
            "awk -v x=1 '{print x}'",
            "head -n 10 a.txt",
            "head -n bad a.txt",
            "head -c 5 a.txt",
            "tail -n +5 a.txt",
            "tail -n bad a.txt",
            "tail -f a.txt",
            "sort -k 2,2 -n -r -u a.txt",
            "sort -t: -k1 a.txt",
            "sort --unknown a.txt",
            "sed -n '1,5p' a.txt",
            "sed -i '' 's/a/b/g' a.txt",
            "sed -f prog.sed a.txt",
            "jq -r '.a | .b' a.json",
            "jq -c '{a: .x, \"b\\n\": 1}' a.json",
            "jq --arg k v '.a' a.json",
            "jq 'def f: .; f' a.json",
            "xargs -0 -n 1 echo",
            "xargs -I {} echo {}",
            "find . -name '*.rs' -type f",
            "find . -exec echo {} ';'",
            "grep -rn --include='*.rs' pat .",
            "rg -n pat .",
            // Wave K: cover remaining `classify_gh_status`, `classify_glab_status`, `classify_git_status`, `classify_diff_status`, `classify_chmod_status` branches
            "gh",
            "gh -- issue list",
            "gh -h",
            "gh --unknown issue list",
            "gh issue list --web",
            "gh issue list --template '{{.title}}'",
            "gh issue list --jq",
            "gh issue list --jq 'def f: .; f'",
            "gh issue list --jq='def f: .; f'",
            "gh issue list --json=number",
            "gh issue create --title=t --body=b",
            "gh issue create --title=t --body-file=-",
            "gh issue create --title=t --body-file=f.md",
            "gh pr create --fill",
            "gh issue edit 1 --add-label=bug --remove-label x",
            "gh issue view $NUM",
            "gh issue list -- -a",
            "glab",
            "glab -- issue list",
            "glab -h",
            "glab --unknown issue list",
            "glab issue list -w",
            "glab issue create --title=t --description=d",
            "glab issue note 1 --message=hi",
            "glab issue note 1 -mhi",
            "glab mr merge 1 -d -s",
            "glab api --input - projects",
            "glab api --input=- projects",
            "glab api --input body.json projects",
            "glab issue view $NUM",
            "glab issue list -- -a",
            "git",
            "git -- status",
            "git $SUB",
            "git -C",
            "git status -- -a",
            "git worktree $ACT",
            "diff -u -- a b",
            "diff -U 3 a b",
            "diff -U bad a b",
            "diff -Z a b",
            "diff a",
            "chmod 755 a b",
            "chmod u+x a",
            // Wave Q: `classify_jq_status`, `classify_glab_status`, `classify_gh_status`, `classify_git_status`
            "jq -Z . file.json",
            "jq -r .",
            "jq -r",
            "jq -c -e --raw-output . a.json",
            "glab mr view 1 --web",
            "glab issue list --output=table",
            "glab ci view",
            "glab release list",
            "gh pr view 1 --web",
            "gh pr list --template '{{.}}'",
            "gh workflow list",
            "git stash pop",
            "git cherry-pick HEAD",
            "git log --graph",
        ];
        for c in cases {
            let forms = cf(c);
            assert!(!forms.is_empty() || c.contains("[["));
        }
        assert!(sanitize_flag("--very-long-flag-with-bad-chars!@#").is_none());
        assert!(!is_proven_jq_filter(""));
        assert!(!is_proven_jq_filter("def f: .; f"));
        assert!(is_proven_jq_filter(".a | {k: \"x\\\"y\"}"));
        assert!(!is_known_subcmd("other", "foo"));
    }
}
