//! Why native git left a command to the official git (issue 196). The meaning of each reason
//! is in docs/daemon.md. Every value here is a name from this file, never text of the user.

use std::cell::Cell;

thread_local! {
    static REASON: Cell<&'static str> = const { Cell::new("command") };
}

/// Sets the reason that counts if the command stops from here on.
pub fn stage(reason: &'static str) {
    REASON.set(reason);
}

pub fn reason() -> &'static str {
    REASON.get()
}

/// `on`, and names the reason when it is true.
pub fn gate(on: bool, reason: &'static str) -> bool {
    if on {
        stage(reason);
    }
    on
}

/// Runs a part that has stages of its own, and forgets them if it does not stop the command.
pub fn part<T>(run: impl FnOnce() -> Option<T>) -> Option<T> {
    let before = reason();
    let result = run();
    if result.is_some() {
        stage(before);
    }
    result
}

/// The subcommands of git. Any other word can be an alias, which is a name of the user.
const COMMANDS: &[&str] = &[
    "add",
    "am",
    "annotate",
    "apply",
    "archive",
    "bisect",
    "blame",
    "branch",
    "bundle",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-ref-format",
    "checkout",
    "checkout-index",
    "cherry",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "commit-graph",
    "commit-tree",
    "config",
    "count-objects",
    "credential",
    "describe",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "difftool",
    "fast-export",
    "fast-import",
    "fetch",
    "filter-branch",
    "for-each-ref",
    "format-patch",
    "fsck",
    "gc",
    "grep",
    "hash-object",
    "help",
    "init",
    "interpret-trailers",
    "lfs",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "maintenance",
    "merge",
    "merge-base",
    "merge-file",
    "merge-tree",
    "mergetool",
    "mktree",
    "mv",
    "name-rev",
    "notes",
    "pack-objects",
    "pack-refs",
    "prune",
    "pull",
    "push",
    "range-diff",
    "read-tree",
    "rebase",
    "reflog",
    "remote",
    "repack",
    "replace",
    "request-pull",
    "rerere",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "shortlog",
    "show",
    "show-branch",
    "show-ref",
    "sparse-checkout",
    "stash",
    "status",
    "stripspace",
    "submodule",
    "switch",
    "symbolic-ref",
    "tag",
    "unpack-objects",
    "update-index",
    "update-ref",
    "var",
    "verify-commit",
    "verify-pack",
    "verify-tag",
    "version",
    "whatchanged",
    "worktree",
    "write-tree",
];

/// The subcommand in the words after `git`: a name of the list, `other` or `none`.
fn command(args: &[String]) -> &'static str {
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
            | "--super-prefix" | "--attr-source" => {
                args.next();
            }
            _ if arg.starts_with('-') => {}
            _ => {
                let known = COMMANDS.binary_search(&arg);
                return known.map_or("other", |i| COMMANDS[i]);
            }
        }
    }
    "none"
}

/// Tells the daemon, if there is one, that this command goes to the official git.
pub fn report(argv: &[String]) {
    crate::ipc::send_git_fallback(command(&argv[1..]), reason());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_subcommands_of_git_are_named() {
        assert!(COMMANDS.is_sorted());
        let name = |line: &str| {
            let words: Vec<String> = line.split(' ').map(String::from).collect();
            command(&words)
        };
        assert_eq!(
            name("-C status -c x=log --no-pager --git-dir=x diff a"),
            "diff"
        );
        assert_eq!(name("--git-dir add stash"), "stash");
        assert_eq!(name("mine status"), "other");
        assert_eq!(name("--version"), "none");
        assert_eq!(name("-C"), "none");
    }

    #[test]
    fn a_part_that_works_leaves_the_reason() {
        stage("state");
        assert_eq!(
            part(|| {
                stage("repository");
                Some(1)
            }),
            Some(1)
        );
        assert_eq!(reason(), "state");
        assert_eq!(
            part(|| {
                stage("config-stat");
                None::<u8>
            }),
            None
        );
        assert_eq!(reason(), "config-stat");
    }
}
