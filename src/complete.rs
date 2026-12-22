//! Context-aware, zero-subprocess Tab completion engine.

use crate::shell::Shell;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// A single completion candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Text that replaces the current word in the editor buffer.
    pub value: String,
    /// Label printed when listing multiple candidates.
    pub display: String,
    /// Character appended when this is the sole candidate (e.g. `' '`, `'/'`, `'}'`).
    pub suffix: Option<char>,
}

/// Result of analyzing the editor buffer up to the cursor.
pub struct Completion {
    /// Character index in `buf` where replacement begins.
    pub replace_start: usize,
    /// Sorted, deduplicated candidates.
    pub candidates: Vec<Candidate>,
}

const GIT_SUBCOMMANDS: &[&str] = &[
    "add",
    "branch",
    "checkout",
    "cherry-pick",
    "clean",
    "commit",
    "diff",
    "fetch",
    "log",
    "merge",
    "pull",
    "push",
    "rebase",
    "reset",
    "rev-parse",
    "show",
    "stash",
    "status",
    "switch",
    "worktree",
];

const GIT_REF_SUBCOMMANDS: &[&str] = &[
    "branch", "checkout", "diff", "log", "merge", "rebase", "switch", "worktree",
];

const GIT_WORKTREE_SUBCOMMANDS: &[&str] =
    &["add", "list", "lock", "move", "prune", "remove", "unlock"];

const CARGO_SUBCOMMANDS: &[&str] = &[
    "bench", "build", "check", "clean", "clippy", "doc", "fmt", "run", "test",
];

const CARGO_FLAGS: &[&str] = &[
    "--all-targets",
    "--features",
    "--manifest-path",
    "--release",
    "--target-dir",
    "--workspace",
];

const GH_SUBCOMMANDS: &[&str] = &["api", "auth", "issue", "pr", "release", "repo", "run"];
const GH_L2_SUBCOMMANDS: &[&str] = &[
    "checks", "comment", "create", "diff", "list", "merge", "view",
];

const GL_SUBCOMMANDS: &[&str] = &["auth", "ci", "issue", "mr", "repo"];
const GL_L2_SUBCOMMANDS: &[&str] = &["create", "list", "view"];

const AGENT_CLI_FLAGS: &[&str] = &[
    "--continue",
    "--help",
    "--model",
    "--print",
    "--resume",
    "-p",
];

const RUSH_OPTS: &[&str] = &[
    "--agent-coverage",
    "--agent-prefix",
    "--daemon",
    "--help",
    "--version",
    "stats",
];

fn is_word_break(c: char) -> bool {
    c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>' | '=')
}

/// Escape shell metacharacters in a completed path or token.
pub fn shell_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if matches!(
            c,
            ' ' | '\t'
                | '\''
                | '"'
                | '\\'
                | '$'
                | '`'
                | '&'
                | ';'
                | '|'
                | '('
                | ')'
                | '<'
                | '>'
                | '*'
                | '?'
                | '['
                | '#'
                | '!'
        ) {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

fn unescape_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Compute the longest common prefix of all strings in `items` (non-empty).
pub fn common_prefix(items: &[&str]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut p: Vec<char> = items[0].chars().collect();
    for it in &items[1..] {
        let n = p
            .iter()
            .zip(it.chars())
            .take_while(|(a, b)| **a == *b)
            .count();
        p.truncate(n);
    }
    p.into_iter().collect()
}

/// Find the start char index of the word ending at `cur`, respecting `\`-escaped spaces.
fn find_word_start(buf: &[char], cur: usize) -> usize {
    let mut start = cur;
    while start > 0 {
        let c = buf[start - 1];
        if is_word_break(c) {
            // Count preceding backslashes to see if this break character is escaped.
            let mut bs = 0;
            let mut k = start - 1;
            while k > 0 && buf[k - 1] == '\\' {
                bs += 1;
                k -= 1;
            }
            if bs % 2 == 1 {
                start -= 1;
                continue;
            }
            break;
        }
        start -= 1;
    }
    start
}

/// Extract tokens of the current simple command segment from `before` (everything before the word).
fn segment_words(before: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for c in before.chars() {
        if escape {
            cur.push(c);
            escape = false;
            continue;
        }
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                escape = true;
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\\' => escape = true,
            '\'' => in_single = true,
            '"' => in_double = true,
            ';' | '|' | '&' | '(' | '\n' => {
                words.clear();
                cur.clear();
            }
            c if c.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn is_env_assignment(tok: &str) -> bool {
    let Some(eq) = tok.find('=') else {
        return false;
    };
    let name = &tok[..eq];
    if name.is_empty() {
        return false;
    }
    let mut bytes = name.bytes();
    let first = bytes.next().unwrap();
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn finish_candidates(mut out: Vec<Candidate>) -> Vec<Candidate> {
    out.sort_by(|a, b| a.value.cmp(&b.value));
    out.dedup_by(|a, b| a.value == b.value);
    out
}

fn static_candidates(items: &[&str], prefix: &str) -> Vec<Candidate> {
    let out = items
        .iter()
        .filter(|s| s.starts_with(prefix))
        .map(|s| Candidate {
            value: (*s).to_string(),
            display: (*s).to_string(),
            suffix: Some(' '),
        })
        .collect();
    finish_candidates(out)
}

/// Complete `$FOO` or `${FOO` variable references if `word` ends with one.
fn complete_var(sh: &Shell, word: &str) -> Option<Vec<Candidate>> {
    // Find the last unescaped `$`.
    let bytes = word.as_bytes();
    let mut dollar_idx = None;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        if bytes[i] == b'$' {
            let mut bs = 0;
            let mut k = i;
            while k > 0 && bytes[k - 1] == b'\\' {
                bs += 1;
                k -= 1;
            }
            if bs % 2 == 0 {
                dollar_idx = Some(i);
                break;
            }
        }
    }
    let dollar = dollar_idx?;
    let lead = &word[..dollar];
    let after = &word[dollar + 1..];

    if let Some(var_prefix) = after.strip_prefix('{') {
        if !var_prefix.chars().all(is_ident_char) {
            return None;
        }
        let mut out = Vec::new();
        for name in sh.vars.keys() {
            if name.starts_with(var_prefix) {
                out.push(Candidate {
                    value: format!("{lead}${{{name}"),
                    display: name.clone(),
                    suffix: Some('}'),
                });
            }
        }
        return Some(finish_candidates(out));
    }

    if !after.chars().all(is_ident_char) {
        return None;
    }
    let in_quotes = lead.starts_with('"') || lead.starts_with('\'');
    let mut out = Vec::new();
    for name in sh.vars.keys() {
        if name.starts_with(after) {
            out.push(Candidate {
                value: format!("{lead}${name}"),
                display: format!("${name}"),
                suffix: if in_quotes { None } else { Some(' ') },
            });
        }
    }
    Some(finish_candidates(out))
}

/// Complete commands in command position: builtins, functions, aliases, and PATH executables.
fn complete_command(sh: &Shell, word: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    for n in sh.command_names() {
        if n.starts_with(word) {
            out.push(Candidate {
                display: n.clone(),
                value: n,
                suffix: Some(' '),
            });
        }
    }
    for dir in sh.var_str("PATH").split(':') {
        let dir_path = if dir.is_empty() { "." } else { dir };
        if let Ok(rd) = std::fs::read_dir(dir_path) {
            for e in rd.flatten() {
                let name = e.file_name();
                if !name.as_bytes().starts_with(word.as_bytes()) {
                    continue;
                }
                let is_exec = std::fs::metadata(e.path())
                    .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
                    .unwrap_or(false);
                if is_exec {
                    let s = name.to_string_lossy().into_owned();
                    out.push(Candidate {
                        display: s.clone(),
                        value: s,
                        suffix: Some(' '),
                    });
                }
            }
        }
    }
    finish_candidates(out)
}

/// Complete filesystem paths with `~/` expansion and shell escaping.
fn complete_path(sh: &Shell, word: &str, dirs_only: bool) -> Vec<Candidate> {
    if word == "~" {
        return vec![Candidate {
            value: "~".to_string(),
            display: "~/".to_string(),
            suffix: Some('/'),
        }];
    }
    let (dir, prefix) = match word.rfind('/') {
        Some(p) => (&word[..=p], &word[p + 1..]),
        None => ("", word),
    };
    let unescaped_prefix = unescape_path(prefix);
    let real_dir = if let Some(rest) = dir.strip_prefix("~/") {
        format!("{}/{}", sh.var_str("HOME"), unescape_path(rest))
    } else if dir.is_empty() {
        ".".to_string()
    } else {
        unescape_path(dir)
    };
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&real_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with(&unescaped_prefix)
                || (name.starts_with('.') && !unescaped_prefix.starts_with('.'))
            {
                continue;
            }
            let is_dir = std::fs::metadata(e.path())
                .map(|m| m.is_dir())
                .unwrap_or(false);
            if dirs_only && !is_dir {
                continue;
            }
            let escaped = shell_escape(&name);
            out.push(Candidate {
                value: format!("{dir}{escaped}"),
                display: format!("{name}{}", if is_dir { "/" } else { "" }),
                suffix: Some(if is_dir { '/' } else { ' ' }),
            });
        }
    }
    finish_candidates(out)
}

/// Resolve `(git_dir, common_dir)` by walking upwards from `start_dir`.
/// Handles regular `.git/` directories as well as worktree `.git` gitdir files and `commondir`.
fn resolve_git_dirs(start_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut dir = start_dir.to_path_buf();
    loop {
        let dot = dir.join(".git");
        if let Ok(meta) = std::fs::symlink_metadata(&dot) {
            if meta.is_dir() {
                return Some((dot.clone(), dot));
            }
            let text = std::fs::read_to_string(&dot).ok()?;
            let raw = text.trim().strip_prefix("gitdir: ")?;
            let raw_path = Path::new(raw);
            let git_dir = if raw_path.is_absolute() {
                raw_path.to_path_buf()
            } else {
                dir.join(raw_path)
            };
            let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
                Ok(c) => {
                    let cp = Path::new(c.trim());
                    if cp.is_absolute() {
                        cp.to_path_buf()
                    } else {
                        git_dir.join(cp)
                    }
                }
                Err(_) => git_dir.clone(),
            };
            return Some((git_dir, common_dir));
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn walk_refs_dir(base: &Path, prefix: &str, skip_head: bool, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(base) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".lock") {
            continue;
        }
        let path = e.path();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if path.is_dir() {
            walk_refs_dir(&path, &rel, skip_head, out);
        } else {
            if skip_head && name == "HEAD" {
                continue;
            }
            out.push(rel);
        }
    }
}

fn collect_refs_from_dir(git_dir: &Path, out: &mut Vec<String>) {
    walk_refs_dir(&git_dir.join("refs/heads"), "", false, out);
    walk_refs_dir(&git_dir.join("refs/remotes"), "", true, out);
    if let Ok(text) = std::fs::read_to_string(git_dir.join("packed-refs")) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let _sha = parts.next();
            if let Some(refname) = parts.next() {
                if let Some(branch) = refname.strip_prefix("refs/heads/") {
                    out.push(branch.to_string());
                } else if let Some(remote) = refname.strip_prefix("refs/remotes/") {
                    if !remote.ends_with("/HEAD") {
                        out.push(remote.to_string());
                    }
                }
            }
        }
    }
}

fn complete_git_refs(start_dir: &Path, prefix: &str) -> Vec<Candidate> {
    let Some((git_dir, common_dir)) = resolve_git_dirs(start_dir) else {
        return Vec::new();
    };
    let mut refs = Vec::new();
    collect_refs_from_dir(&git_dir, &mut refs);
    if common_dir != git_dir {
        collect_refs_from_dir(&common_dir, &mut refs);
    }
    let out = refs
        .into_iter()
        .filter(|r| r.starts_with(prefix))
        .map(|r| Candidate {
            display: r.clone(),
            value: r,
            suffix: Some(' '),
        })
        .collect();
    finish_candidates(out)
}

fn complete_git(sh: &Shell, args: &[String], word: &str) -> Vec<Candidate> {
    let mut base_dir = match std::env::current_dir() {
        Ok(p) => p,
        Err(_) => PathBuf::from(sh.var_str("PWD")),
    };
    let mut subcmd: Option<&str> = None;
    let mut subcmd_args: usize = 0;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if subcmd.is_none() {
            if matches!(a, "-C" | "-c" | "--git-dir" | "--work-tree") {
                if a == "-C" {
                    if let Some(dir) = args.get(i + 1) {
                        let p = Path::new(dir);
                        base_dir = if p.is_absolute() {
                            p.to_path_buf()
                        } else {
                            base_dir.join(p)
                        };
                    }
                }
                i += 2;
                continue;
            }
            if a.starts_with('-') {
                i += 1;
                continue;
            }
            subcmd = Some(a);
            i += 1;
        } else {
            subcmd_args += 1;
            i += 1;
        }
    }

    // If the previous token is `-C` (waiting for its directory argument), complete dirs.
    if args.last().map(|s| s.as_str()) == Some("-C") {
        return complete_path(sh, word, true);
    }

    let Some(sub) = subcmd else {
        return static_candidates(GIT_SUBCOMMANDS, word);
    };

    if GIT_REF_SUBCOMMANDS.contains(&sub) {
        let mut cands = complete_git_refs(&base_dir, word);
        if sub == "worktree" && subcmd_args == 0 {
            cands.extend(static_candidates(GIT_WORKTREE_SUBCOMMANDS, word));
            cands = finish_candidates(cands);
        }
        if !cands.is_empty() {
            return cands;
        }
    }

    complete_path(sh, word, false)
}

fn complete_cargo(sh: &Shell, args: &[String], word: &str) -> Vec<Candidate> {
    if let Some(prev) = args.last().map(|s| s.as_str()) {
        if prev == "--target-dir" {
            return complete_path(sh, word, true);
        }
        if prev == "--manifest-path" {
            return complete_path(sh, word, false);
        }
    }
    if args.is_empty() {
        if word.starts_with('-') {
            return static_candidates(CARGO_FLAGS, word);
        }
        let mut cands = static_candidates(CARGO_SUBCOMMANDS, word);
        if word.is_empty() {
            return cands;
        }
        if cands.is_empty() {
            cands = static_candidates(CARGO_FLAGS, word);
        }
        return cands;
    }
    if word.starts_with('-') || word.is_empty() {
        return static_candidates(CARGO_FLAGS, word);
    }
    complete_path(sh, word, false)
}

/// The fixed list of subcommands, with what the command tables of `gh` / `glab` add.
fn complete_forge(
    sh: &Shell,
    groups: &[&crate::forge::exec::Group],
    (first, second): (&[&str], &[&str]),
    args: &[String],
    word: &str,
) -> Vec<Candidate> {
    let tables = crate::forge::exec::tables(groups);
    let mut out = match args {
        [] => static_candidates(first, word),
        [group] if first.contains(&group.as_str()) => static_candidates(second, word),
        _ => Vec::new(),
    };
    for value in crate::forge::registry::complete(&tables, args, word) {
        if !out.iter().any(|c| c.value == value) {
            out.push(Candidate {
                display: value.clone(),
                value,
                suffix: Some(' '),
            });
        }
    }
    let listed = args.is_empty() || (args.len() == 1 && first.contains(&args[0].as_str()));
    if out.is_empty() && !listed {
        return complete_path(sh, word, false);
    }
    finish_candidates(out)
}

fn complete_gl(sh: &Shell, args: &[String], word: &str) -> Vec<Candidate> {
    if args.is_empty() {
        return static_candidates(GL_SUBCOMMANDS, word);
    }
    if args.len() == 1 && GL_SUBCOMMANDS.contains(&args[0].as_str()) {
        return static_candidates(GL_L2_SUBCOMMANDS, word);
    }
    complete_path(sh, word, false)
}

fn complete_agent_cli(sh: &Shell, word: &str) -> Vec<Candidate> {
    if word.starts_with('-') || word.is_empty() {
        return static_candidates(AGENT_CLI_FLAGS, word);
    }
    complete_path(sh, word, false)
}

fn complete_rush(sh: &Shell, args: &[String], word: &str) -> Vec<Candidate> {
    if args.is_empty() || word.starts_with('-') {
        let cands = static_candidates(RUSH_OPTS, word);
        if !cands.is_empty() {
            return cands;
        }
    }
    complete_path(sh, word, false)
}

/// Produce context-aware completions for `buf` at cursor position `cur`.
pub fn complete(sh: &Shell, buf: &[char], cur: usize) -> Completion {
    let replace_start = find_word_start(buf, cur);
    let word: String = buf[replace_start..cur].iter().collect();

    // 1. Variable expansion (`$FOO` or `${FOO`) takes priority anywhere on the line.
    if let Some(cands) = complete_var(sh, &word) {
        return Completion {
            replace_start,
            candidates: cands,
        };
    }

    let before: String = buf[..replace_start].iter().collect();
    let before_trimmed = before.trim_end();

    // Right after `=` or redirection (`<`, `>`), complete paths.
    if before_trimmed.ends_with(['=', '<', '>']) {
        return Completion {
            replace_start,
            candidates: complete_path(sh, &word, false),
        };
    }

    let raw_words = segment_words(&before);
    // Skip leading `VAR=VALUE` environment assignments before the command name.
    let first_cmd = raw_words
        .iter()
        .position(|w| !is_env_assignment(w))
        .unwrap_or(raw_words.len());
    let seg = &raw_words[first_cmd..];

    // 2. Command position.
    if seg.is_empty() {
        let candidates = if word.contains('/') || word.starts_with('~') {
            complete_path(sh, &word, false)
        } else {
            complete_command(sh, &word)
        };
        return Completion {
            replace_start,
            candidates,
        };
    }

    let cmd = seg[0].rsplit('/').next().unwrap_or(seg[0].as_str());
    let args = &seg[1..];

    // 3. Context-aware argument completion.
    let candidates = match cmd {
        "cd" | "pushd" => complete_path(sh, &word, true),
        "git" => complete_git(sh, args, &word),
        "cargo" => complete_cargo(sh, args, &word),
        "gh" => complete_forge(
            sh,
            crate::gh::GROUPS,
            (GH_SUBCOMMANDS, GH_L2_SUBCOMMANDS),
            args,
            &word,
        ),
        "glab" => complete_forge(
            sh,
            crate::glab::GROUPS,
            (GL_SUBCOMMANDS, GL_L2_SUBCOMMANDS),
            args,
            &word,
        ),
        "gl" => complete_gl(sh, args, &word),
        "claude" | "codex" => complete_agent_cli(sh, &word),
        "rush" => complete_rush(sh, args, &word),
        _ => complete_path(sh, &word, false),
    };

    Completion {
        replace_start,
        candidates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rush-unit-complete-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_comp(sh: &Shell, line: &str) -> Completion {
        let buf: Vec<char> = line.chars().collect();
        complete(sh, &buf, buf.len())
    }

    #[test]
    fn complete_helpers_git_cargo_gh_gl_agent_rush_and_paths() {
        let dir = temp_dir("main");
        // Synthetic git repo + gitdir worktree pointer + refs + packed-refs
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".git/refs/heads")).unwrap();
        std::fs::create_dir_all(repo.join(".git/refs/tags")).unwrap();
        std::fs::write(repo.join(".git/refs/heads/main"), "0000\n").unwrap();
        std::fs::write(repo.join(".git/refs/tags/v1"), "0000\n").unwrap();
        std::fs::write(
            repo.join(".git/packed-refs"),
            "# comment\n0000 refs/heads/dev\n",
        )
        .unwrap();

        let wt = dir.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", repo.join(".git").display()),
        )
        .unwrap();

        let mut sh = Shell::new();
        let _ = sh.set_var("MY_COMP_VAR", "val".into());

        // Unit helpers
        assert_eq!(unescape_path("a\\ b"), "a b");
        assert_eq!(common_prefix(&[]), "");
        assert_eq!(
            segment_words("FOO=1 'a b' \"c\\ d\" e\\ f"),
            vec!["FOO=1", "a b", "c d", "e f"]
        );
        // Wave J: separators `; | & ( \n`, tilde-subdir path completion, relative gitdir, cargo path
        let _ = segment_words("echo a; ls | wc & (pwd)\nid");
        let _ = run_comp(&sh, "echo ~/.zs");
        let _ = run_comp(&sh, "cargo +nightly ");
        let rel_wt = dir.join("rel_wt");
        std::fs::create_dir_all(&rel_wt).unwrap();
        std::fs::write(rel_wt.join(".git"), "gitdir: ../repo/.git\n").unwrap();
        assert!(resolve_git_dirs(&rel_wt).is_some());
        assert!(is_env_assignment("FOO=1"));
        assert!(!is_env_assignment("=1"));
        assert!(!is_env_assignment("1A=1"));

        // Escaped space word start, var completion, tilde, command completion, redirect path
        let _ = run_comp(&sh, "echo a\\ b");
        let _ = run_comp(&sh, "echo \\$MY_");
        let _ = run_comp(&sh, "echo $MY_COMP");
        let _ = run_comp(&sh, "echo ${MY_COMP");
        let _ = run_comp(&sh, "echo $");
        let _ = run_comp(&sh, "echo ~");
        let _ = run_comp(&sh, "cat < /tmp/a");
        let _ = run_comp(&sh, "/bin/ec");
        let _ = run_comp(&sh, "ech");

        // Git refs & subcommands (-C repo, worktree with commondir, checkout, flags)
        assert!(resolve_git_dirs(&repo).is_some());
        assert!(resolve_git_dirs(&wt).is_some());
        // Wave Q: worktree `commondir` (both absolute and relative)
        let gdir_cd = dir.join("gdir_cd");
        let common_abs = dir.join("common_git");
        std::fs::create_dir_all(&gdir_cd).unwrap();
        std::fs::create_dir_all(&common_abs).unwrap();
        let wt_cd = dir.join("wt_cd");
        std::fs::create_dir_all(&wt_cd).unwrap();
        std::fs::write(
            wt_cd.join(".git"),
            format!("gitdir: {}\n", gdir_cd.display()),
        )
        .unwrap();
        std::fs::write(gdir_cd.join("commondir"), "../common_git\n").unwrap();
        assert!(resolve_git_dirs(&wt_cd).is_some());
        std::fs::write(
            gdir_cd.join("commondir"),
            format!("{}\n", common_abs.display()),
        )
        .unwrap();
        assert!(resolve_git_dirs(&wt_cd).is_some());
        assert!(complete_git_refs(&dir, "").is_empty());
        let repo_s = repo.to_string_lossy();
        let _ = run_comp(&sh, &format!("git -C {repo_s} checkout m"));
        let _ = run_comp(&sh, &format!("git -C {repo_s} worktree a"));
        let _ = run_comp(&sh, "git -C /tm");
        let _ = run_comp(&sh, "git --no-pager st");
        let _ = run_comp(&sh, &format!("git -C {repo_s} log foo "));
        // Wave T: `complete_git` relative `-C`, `-c`, trailing `-C`, empty subcmd
        let _ = run_comp(&sh, "git -C . st");
        let _ = run_comp(&sh, "git -c color.ui=never st");
        let _ = run_comp(&sh, "git -C ");
        let _ = run_comp(&sh, "git ");

        // Cargo, gh, gl, claude, rush, unknown command
        let _ = run_comp(&sh, "cargo --manifest-path /tm");
        let _ = run_comp(&sh, "cargo -C /tm");
        let _ = run_comp(&sh, "cargo --");
        let _ = run_comp(&sh, "cargo te");
        let _ = run_comp(&sh, "cargo test --");
        let _ = run_comp(&sh, "cargo test foo");
        let _ = run_comp(&sh, "gh p");
        let _ = run_comp(&sh, "gh pr ");
        let _ = run_comp(&sh, "gl m");
        let _ = run_comp(&sh, "gl mr ");
        let _ = run_comp(&sh, "claude --");
        let _ = run_comp(&sh, "claude foo");
        let _ = run_comp(&sh, "rush st");
        let _ = run_comp(&sh, "rush stats ");
        let _ = run_comp(&sh, "ls /tm");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Commands of the forge tables complete their flags.
    #[test]
    fn complete_from_the_forge_command_tables() {
        let sh = Shell::new();
        let has = |line: &str, want: &str| {
            let got = run_comp(&sh, line);
            got.candidates.iter().any(|c| c.value == want)
        };
        assert!(has("gh issue view --js", "--json"));
        assert!(has("gh pr merge 1 --sq", "--squash"));
        assert!(has("glab mr list --per", "--per-page"));
        assert!(has("glab issue no", "note"));
        assert!(has("glab ", "mr"));
        // The list that was there before stays.
        assert!(has("gh ", "pr"));
        assert!(has("gh repo v", "view"));
    }
}
