//! Issue 290: a value of a setting that git does not accept leaves the command to the official
//! git, before any effect. So does a name of the upstream that git prints in another form than
//! rush would.

mod common;

use common::settings::{check, Case};

/// Adds `value` for `key` to the settings of the repository.
fn set(key: &str, value: &str) -> &'static str {
    format!("git config {key} '{value}'").leak()
}

const ADD: &str = "git add b";
const NEW: &str = "echo 2 >b\n";

/// Cases of `git add`: git stops, so the index keeps its content.
fn adds(settings: &[(&str, &str)], native: bool) -> Vec<Case> {
    settings
        .iter()
        .map(|(key, value)| Case([NEW, set(key, value)].concat().leak(), ADD, native))
        .collect()
}

#[test]
fn a_boolean_that_git_does_not_know() {
    let keys = [
        "advice.detachedHead",
        "branch.autoSetupMerge",
        "color.advice",
        "color.pager",
        "core.autocrlf",
        "core.bare",
        "core.fileMode",
        "core.fsyncObjectFiles",
        "core.ignoreCase",
        "core.ignoreStat",
        "core.lockfilePid",
        "core.precomposeUnicode",
        "core.protectHFS",
        "core.protectNTFS",
        "core.quotePath",
        "core.safecrlf",
        "core.sparseCheckout",
        "core.sparseCheckoutCone",
        "core.symlinks",
        "core.trustctime",
        "core.logAllRefUpdates",
        "core.preferSymlinkRefs",
        "core.commitGraph",
        "core.multiPackIndex",
        "core.useReplaceRefs",
        "core.preloadIndex",
        "core.warnAmbiguousRefs",
        "index.sparse",
        "index.skipHash",
        "feature.manyFiles",
        "feature.experimental",
        "pack.useSparse",
        "diff.autoRefreshIndex",
        "user.useConfigOnly",
        "submodule.recurse",
        "color.ui",
        "color.diff",
        "color.status",
    ];
    let cases: Vec<_> = keys.iter().map(|k| (*k, "maybe")).collect();
    check("booleans", &adds(&cases, false));
}

#[test]
fn a_number_or_a_word_that_git_does_not_know() {
    check(
        "numbers",
        &adds(
            &[
                ("core.abbrev", "3"),
                ("core.abbrev", "maybe"),
                ("core.compression", "10"),
                ("core.looseCompression", "maybe"),
                ("core.checkStat", "maybe"),
                ("core.createObject", "maybe"),
                ("core.bigFileThreshold", "-1"),
                ("core.sharedRepository", "maybe"),
                ("core.packedGitLimit", "1.5"),
                ("pack.compression", "maybe"),
                ("index.version", "maybe"),
                ("index.threads", "maybe"),
                ("push.default", "maybe"),
                ("branch.autoSetupRebase", "maybe"),
                ("fetch.negotiationAlgorithm", "maybe"),
                ("diff.algorithm", "maybe"),
                ("diff.context", "-1"),
                // more than an `int` of git can hold
                ("index.threads", "3g"),
                ("diff.context", "2g"),
                ("diff.renameLimit", "2147483648"),
                (
                    "diff.colorMovedWS",
                    "ignore-all-space,allow-indentation-change",
                ),
                ("diff.wsErrorHighlight", "old,,new"),
            ],
            false,
        ),
    );
}

/// The same setting twice: git reads each value, also when a later one is valid.
#[test]
fn an_earlier_value_counts_too() {
    let twice = |key: &str, first: &str, then: &str| {
        let add = format!("git config --add {key} {then}");
        Case(
            [NEW, set(key, first), "\n", &add].concat().leak(),
            ADD,
            false,
        )
    };
    check(
        "twice",
        &[
            twice("core.fileMode", "maybe", "false"),
            twice("core.compression", "maybe", "1"),
            Case(
                "echo 2 >b\nprintf '[core]\\n\\tbare = maybe\\n\\tbare = false\\n' >>.git/config",
                ADD,
                false,
            ),
        ],
    );
}

/// A form that git accepts stays with rush.
#[test]
fn a_value_that_git_accepts_stays_native() {
    let mut cases = adds(
        &[
            ("advice.detachedHead", "off"),
            ("branch.autoSetupMerge", "inherit"),
            ("color.ui", "auto"),
            ("color.diff", "always"),
            ("core.autocrlf", "false"),
            ("core.bare", "No"),
            ("core.fileMode", "TRUE"),
            ("core.logAllRefUpdates", "always"),
            ("core.abbrev", "auto"),
            ("core.abbrev", "12"),
            ("core.compression", "-1"),
            ("core.looseCompression", "9"),
            ("core.bigFileThreshold", "3g"),
            ("core.packedGitLimit", "512m"),
            ("core.sharedRepository", "false"),
            ("index.threads", "true"),
            ("index.version", "2"),
            ("push.default", "simple"),
            ("diff.algorithm", "histogram"),
            ("diff.renames", "copies"),
            ("diff.colorMoved", "zebra"),
            ("diff.context", "5"),
            ("pack.threads", "0"),
            ("receive.denyCurrentBranch", "updateInstead"),
            ("color.status.added", "green bold"),
            ("diff.context", "1000000000"),
            ("core.packedGitLimit", "1024m"),
            ("core.packedGitWindowSize", "2047m"),
            ("core.bigFileThreshold", "10g"),
            ("diff.algorithm", "Histogram"),
            ("diff.renames", "Copies"),
            ("diff.wsErrorHighlight", "old,new"),
            (
                "diff.colorMovedWS",
                "ignore-space-change,ignore-space-at-eol",
            ),
        ],
        true,
    );
    cases.push(Case(
        "echo 2 >b\nprintf '[core]\\n\\tignoreCase\\n' >>.git/config",
        ADD,
        true,
    ));
    check("accepted", &cases);
}

#[test]
fn a_bad_column_stops_worktree_add() {
    check(
        "column",
        &[Case(
            "git config column.ui maybe",
            "git worktree add -q -b w1 ../wt",
            false,
        )],
    );
}

/// The branch `main` follows the branch of the same name on `origin`.
const UP: &str = "git config remote.origin.url ../r.git
    git config remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'
    git config branch.main.remote origin; git config branch.main.merge refs/heads/main
    git update-ref refs/remotes/origin/main HEAD\n";

/// The branch `topic` follows the local branch `main`.
const LOCAL: &str = "git switch -qc topic; git branch -q --set-upstream-to=main\n";

fn status(parts: &[&str], native: bool) -> Case {
    Case(parts.concat().leak(), "git status -sb", native)
}

#[test]
fn an_upstream_with_a_second_meaning() {
    check(
        "upstream",
        &[
            status(&[UP], true),
            status(&[LOCAL], true),
            // a ref of another name, and the name of the branch itself, change nothing
            status(&[UP, "git tag main; git tag origin/other"], true),
            status(&[UP, "git tag origin/main"], false),
            status(&[UP, "git branch origin/main"], false),
            status(&[UP, "git update-ref refs/origin/main HEAD"], false),
            status(
                &[
                    UP,
                    "mkdir -p .git/origin; git rev-parse HEAD >.git/origin/main",
                ],
                false,
            ),
            status(&[UP, "git tag origin/main; git pack-refs --all"], false),
            status(
                &[
                    UP,
                    "git tag origin/main; git config core.warnAmbiguousRefs false",
                ],
                false,
            ),
            status(&[LOCAL, "git tag main"], false),
            status(&[LOCAL, "git update-ref refs/main HEAD"], false),
            // git looks only at the places before the upstream
            status(&[LOCAL, "git update-ref refs/remotes/main HEAD"], true),
            status(&[UP, "git update-ref refs/main HEAD"], true),
        ],
    );
}

/// A clone of an empty repository follows a branch that has no commit yet.
#[test]
fn an_upstream_of_a_branch_without_commits() {
    const EMPTY: &str = "git switch -q --orphan new\n";
    const FOLLOW: &str =
        "git config branch.new.remote origin; git config branch.new.merge refs/heads/new
        git config remote.origin.url ../r.git
        git config remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'\n";
    check(
        "unborn",
        &[status(&[EMPTY], true), status(&[EMPTY, FOLLOW], false)],
    );
}

/// git writes `[gone]` for a name that no ref can have, but the file system opens it.
#[test]
fn an_upstream_with_a_name_that_no_ref_can_have() {
    let merge = |name: &str| {
        let set = format!("git config branch.main.merge '{name}'");
        status(&[UP, &set], false)
    };
    check(
        "name",
        &[
            merge("refs/heads//main"),
            merge("refs/heads/./main"),
            merge("refs/heads/../heads/main"),
        ],
    );
}

/// git reads the format of the repository before all else. It takes a number up to 1.
#[test]
fn a_repository_format_that_git_does_not_accept() {
    const KEY: &str = "core.repositoryformatversion";
    let bad = ["maybe", "", "1k", "2"].map(|v| (KEY, v));
    let mut cases = adds(&bad, false);
    cases.push(Case(
        "echo 2 >b\nprintf '[core]\\n\\trepositoryformatversion\\n' >>.git/config",
        ADD,
        false,
    ));
    cases.extend(adds(&[(KEY, "0"), (KEY, "1"), (KEY, "-1")], true));
    check("format", &cases);
}

/// git reads this value when it writes a split index.
#[test]
fn a_split_index_percentage_that_git_does_not_accept() {
    const KEY: &str = "splitIndex.maxPercentChange";
    let mut cases = adds(
        &[
            (KEY, "maybe"),
            (KEY, ""),
            (KEY, "1k"),
            (KEY, "-1"),
            (KEY, "101"),
        ],
        false,
    );
    for c in &mut cases {
        c.0 = [c.0, "\ngit config core.splitIndex true"].concat().leak();
    }
    cases.extend(adds(&[(KEY, "0"), (KEY, "100")], true));
    check("split", &cases);
}

/// Without `=`, git has no value to read. Some commands stop, `add` does not.
#[test]
fn a_reflog_setting_without_a_value() {
    const SET: &str = "printf '[core]\\n\\tlogallrefupdates\\n' >>.git/config";
    let commands = [
        "git status -sb",
        "git diff",
        "git log -1",
        "git branch -a",
        "git worktree add -q -b w1 ../wt",
        "git push -q ../r.git main",
        "git add a",
    ];
    check("reflog", &commands.map(|c| Case(SET, c, false)));
}

/// This list takes no comma after the last word.
#[test]
fn a_comma_after_the_last_way_to_ignore_space() {
    const KEY: &str = "diff.colorMovedWS";
    let commands = ["git status -sb", "git log -1"];
    let cases: Vec<_> = ["no,", "ignore-all-space,"]
        .iter()
        .flat_map(|v| commands.map(|c| Case(set(KEY, v), c, false)))
        .collect();
    check("comma", &cases);
}

/// A color has no unit, its words have no form feed between them, and `diff.color` is the old
/// name of `color.diff`.
#[test]
fn a_color_that_git_does_not_accept() {
    let printf = |text: &str| {
        let set = format!("printf '{text}\\n' >>.git/config");
        Case(set.leak(), "git diff", false)
    };
    let mut cases = vec![
        printf("[color \"diff\"]\\n\\tmeta = 0k"),
        printf("[color \"diff\"]\\n\\tmeta = -0k"),
        printf("[color \"diff\"]\\n\\tmeta = red\\fbold"),
    ];
    // `diff` leaves any `[diff]` setting to git, `status` does not
    cases.push(Case(
        printf("[diff]\\n\\tcolor = maybe").0,
        "git status -sb",
        false,
    ));
    check("color", &cases);
}
