//! Issue 198: rush expands `include` and `includeIf` as the official git does.
//!
//! Most cases let the included file set the upstream of `main`. `status -sb` then shows which
//! files were read, and in which order, and rush prints it itself. A condition that git takes as
//! false must print the line without an upstream.

mod common;

use common::settings::{check, Case};

/// Branches `u1`, `u2` and `u3` at `HEAD`, and files `../i1` to `../i3` that make one of them
/// the upstream. `HOME` is `..`.
const FILES: &str = "
git branch u1; git branch u2; git branch u3
for n in 1 2 3; do
    printf '[branch \"main\"]\\nremote = .\\nmerge = refs/heads/u%s\\n' $n >../i$n
done
";

const STATUS: &str = "git status -sb";

fn setup(script: &str) -> &'static str {
    [FILES, script].concat().leak()
}

/// Cases of `status -sb` which rush runs itself.
fn native(settings: &[&str]) -> Vec<Case> {
    cases(settings, true)
}

/// Cases of `status -sb` which rush leaves to git.
fn left(settings: &[&str]) -> Vec<Case> {
    cases(settings, false)
}

fn cases(settings: &[&str], native: bool) -> Vec<Case> {
    settings
        .iter()
        .map(|s| Case(setup(s), STATUS, native))
        .collect()
}

/// Appends lines to the global settings. `%s` in them is the folder `..`.
macro_rules! global {
    ($lines:literal) => {
        concat!(
            "r=$(cd .. && pwd -P)\nprintf \"",
            $lines,
            "\\n\" | sed \"s|@R|$r|g\" >>../global"
        )
    };
}

#[test]
fn include_path() {
    check(
        "include-path",
        &native(&[
            global!("[include]\\npath = i1"),
            global!("[include]\\npath = ~/i1"),
            global!("[include]\\npath = @R/i1"),
            global!("[include]\\npath = \\\"i1\\\" # a comment"),
            global!("[INCLUDE]\\nPath = i1"),
            "git config include.path ../../i1",
            "git config include.path ~/i1",
            // relative to the file that has the line
            "mkdir ../d; cp ../i2 ../d/i1; printf '[include]\\npath = i1\\n' >../d/a
             printf '[include]\\npath = d/a\\n' >>../global",
            // not to the target of a link
            "mkdir ../d; printf '[include]\\npath = i1\\n' >../d/a; cp ../i2 ../d/i1
             ln -s d/a ../a; printf '[include]\\npath = a\\n' >>../global",
            "mkdir ../d; mv ../global ../d/global; ln -s d/global ../global
             printf '[include]\\npath = i1\\n' >>../global",
            // nothing to read
            global!("[include]\\npath = no-such-file"),
            global!("[include]\\npath = i1/below-a-file"),
            global!("[include]\\npath = /dev/null"),
            "ln -s no-such-file ../dangling; printf '[include]\\npath = dangling\\n' >>../global",
            // the section of the including file stays
            global!("[branch \\\"main\\\"]\\nremote = .\\n[include]\\npath = /dev/null\\nmerge = refs/heads/u1"),
            // not an include
            global!("[include \\\"a\\\"]\\npath = i1\\n[includeIf]\\npath = i2"),
            // ten files in a row
            "n=1; while [ $n -lt 10 ]; do printf '[include]\\npath = c%s\\n' $((n+1)) >../c$n; n=$((n+1)); done
             cp ../i1 ../c10; printf '[include]\\npath = c1\\n' >>../global",
        ]),
    );
}

/// A later value replaces an earlier one, at the place of the include. `core.quotePath` tells
/// which of two values is the last one: rush leaves `false` to git, and the name of the new
/// file differs.
#[test]
fn a_later_value_wins() {
    let script = |lines: &str| {
        let files = "printf '[core]\\nquotePath = false\\n' >../raw
            printf '[core]\\nquotePath = true\\n' >../quoted
            echo 1 >é\n";
        &*[files, lines].concat().leak()
    };
    let global = |lines: &str| script(&format!("printf '{lines}\\n' >>../global"));
    let cases = [
        (global("[include]\\npath = raw\\npath = quoted"), true),
        (global("[include]\\npath = quoted\\npath = raw"), false),
        (global("[include]\\npath = raw\\n[core]\\nquotePath = true"), true),
        (global("[core]\\nquotePath = true\\n[include]\\npath = raw"), false),
        (
            script("git config --file ../global include.path raw; git config include.path ../../quoted"),
            true,
        ),
        (
            script("git config include.path ../../raw; git config --file ../global include.path quoted"),
            false,
        ),
    ];
    let cases: Vec<_> = cases
        .iter()
        .map(|(setup, native)| Case(setup, STATUS, *native))
        .collect();
    check("include-order", &cases);
}

#[test]
fn includes_that_rush_leaves_to_git() {
    check(
        "include-left",
        &left(&[
            // git stops at these
            global!("[include]\\npath"),
            global!("[include]\\npath ="),
            global!("[include]\\npath = ."),
            global!("[include]\\npath = global"),
            global!("[include]\\npath = ~no-such-user/i1"),
            "n=1; while [ $n -lt 11 ]; do printf '[include]\\npath = c%s\\n' $((n+1)) >../c$n; n=$((n+1)); done
             cp ../i1 ../c11; printf '[include]\\npath = c1\\n' >>../global",
            "printf '[broken\\n' >../x; printf '[include]\\npath = x\\n' >>../global",
            "printf 'key = 1\\n' >../x; printf '[include]\\npath = x\\n' >>../global",
            // a form that rush does not expand
            global!("[include]\\npath = %%(prefix)/no-such-file"),
            global!("[include]\\npath = :(optional)i1"),
            // git does not read these from an included file when it looks for the repository
            "printf '[core]\\nbare = false\\n' >../x; git config include.path ../../x",
            "printf '[core]\\nworktree = ..\\n' >../x; git config include.path ../../x",
            "printf '[extensions]\\nnoop = 1\\n' >../x; git config include.path ../../x",
        ]),
    );
}

/// The command makes the file that cannot be read, and takes it away again: the helper reads
/// and copies every file of a fixture.
#[test]
fn a_file_that_cannot_be_read_is_left_to_git() {
    let case = |command: &'static str| {
        let script = setup("printf '[include]\\npath = x\\n' >>../global");
        Case(script, command, false)
    };
    check(
        "include-unreadable",
        &[
            case("cp ../i1 ../x; chmod 000 ../x; git status -sb; s=$?; rm -f ../x; exit $s"),
            case("ln -s x ../x; git status -sb; s=$?; rm ../x; exit $s"),
        ],
    );
}

/// A condition `$c` in the global settings that includes `i1`.
macro_rules! when {
    ($condition:literal) => {
        concat!(
            "r=$(cd .. && pwd -P); c=\"",
            $condition,
            "\"\ngit config --file ../global \"includeIf.$c.path\" i1"
        )
    };
}

#[test]
fn gitdir_conditions() {
    check(
        "gitdir",
        &native(&[
            // true
            when!("gitdir:$r/w/.git"),
            when!("gitdir:$r/w/"),
            when!("gitdir:$r/"),
            when!("gitdir:w/.git"),
            when!("gitdir:w/"),
            when!("gitdir:.git"),
            when!("gitdir:**/w/**"),
            when!("gitdir:~/w/.git"),
            when!("gitdir:~/w/"),
            when!("gitdir:~/"),
            when!("gitdir:./w/.git"),
            when!("gitdir:./"),
            when!("gitdir:"),
            when!("gitdir:?/.git"),
            when!("gitdir:$r/*/.git"),
            when!("gitdir:$r/**/.git"),
            when!("gitdir:$r/**"),
            when!("gitdir:$r/w**"),
            when!("gitdir/i:$r/W/.git"),
            when!("gitdir/i:W/"),
            when!("gitdir/i:~/W/"),
            when!("gitdir/i:./W/"),
            // false
            when!("gitdir:$r/w"),
            when!("gitdir:w"),
            when!("gitdir:W/"),
            when!("gitdir:~/W/"),
            when!("gitdir:$r/*"),
            when!("gitdir:$r/w/.git/"),
            when!("gitdir:$r**"),
            when!("gitdir:$r/x**/.git"),
            when!("gitdir:other/"),
            when!("gitdir/i:other/"),
            when!("gitdir:./other/"),
            when!("gitdir: w/"),
            when!("gitdir:/no-such-folder/"),
        ]),
    );
}

#[test]
fn gitdir_in_other_places() {
    let linked = "git worktree add -q -b lw ../lw
        git config --file ../i1 branch.lw.remote .
        git config --file ../i1 branch.lw.merge refs/heads/u1\n";
    let link = "ln -s w ../lnk\n";
    let gitfile = "mv .git ../store; printf 'gitdir: ../store\\n' >.git\n";
    let at = |script: &str, condition: &str, command: &'static str| {
        let condition = format!("git config --file ../global 'includeIf.{condition}.path' i1");
        Case(setup(&[script, &condition].concat()), command, true)
    };
    let linked_status = "git -C ../lw status -sb";
    let in_link = "cd ../lnk && git status -sb";
    check(
        "gitdir-places",
        &[
            at(linked, "gitdir:w/.git/worktrees/", linked_status),
            at(linked, "gitdir:lw/", linked_status),
            at(linked, "gitdir:w/.git", linked_status),
            at(link, "gitdir:lnk/.git", in_link),
            at(link, "gitdir:w/.git", in_link),
            at(link, "gitdir:lnk/.git", STATUS),
            at(link, "gitdir:lnk/.git", "git -C ../lnk status -sb"),
            at("", "gitdir:W/.git", "cd ../W && git status -sb"),
            at(gitfile, "gitdir:store", STATUS),
            at(gitfile, "gitdir:w/.git", STATUS),
            at("", "gitdir:w/.git", "mkdir -p s && cd s && git status -sb"),
        ],
    );
}

#[test]
fn onbranch_conditions() {
    let on = |branch: &str, pattern: &str| {
        let script = format!(
            "git branch -q -m '{branch}'
             for n in 1 2 3; do
                 git config --file ../i$n branch.{branch}.remote .
                 git config --file ../i$n branch.{branch}.merge refs/heads/u$n
             done
             git config --file ../global 'includeIf.onbranch:{pattern}.path' i1"
        );
        Case(setup(&script), STATUS, true)
    };
    let mut cases: Vec<_> = [
        "feature/x/y",
        "feature/",
        "feature/**",
        "feature/*/y",
        "**",
        "**/y",
        "*/*/y",
        "f*/x/y",
        "f?ature/x/y",
        "feature/*",
        "feature",
        "*",
        "y",
        "f**y",
        "Feature/**",
        "x/",
        "",
    ]
    .iter()
    .map(|pattern| on("feature/x/y", pattern))
    .collect();
    cases.push(on("main", "main"));
    cases.push(on("main", "ma*"));
    cases.push(on("main", "other"));
    check("onbranch", &cases);
}

#[test]
fn a_condition_that_is_false_reads_nothing() {
    check(
        "false-reads-nothing",
        &native(&[
            "printf '[broken\\n' >../x; git config --file ../global includeIf.gitdir:other/.path x",
            "git config --file ../global includeIf.gitdir:other/.path .",
            "git config --file ../global includeIf.onbranch:other.path global",
            "git config --file ../global includeIf.gitdir:other/.path '~no-such-user/x'",
            global!("[includeIf \\\"gitdir:other/\\\"]\\npath"),
            "mkfifo ../f; git config --file ../global includeIf.gitdir:other/.path f",
        ]),
    );
}

#[test]
fn conditions_that_rush_leaves_to_git() {
    check(
        "conditions-left",
        &left(&[
            when!("hasconfig:remote.*.url:**"),
            when!("Gitdir:w/"),
            when!("other:w/"),
            when!("gitdir:[w]/.git"),
            when!("onbranch:[m]ain"),
            // a head that is not on a branch in the usual way
            "git symbolic-ref refs/heads/alias refs/heads/main
             git symbolic-ref HEAD refs/heads/alias
             git config --file ../global includeIf.onbranch:main.path i1",
        ]),
    );
}

#[test]
fn nested_and_in_the_settings_of_the_repository() {
    check(
        "include-nested",
        &native(&[
            "git config --file ../a includeIf.onbranch:main.path i1
             git config --file ../global includeIf.gitdir:w/.path a",
            "git config --file ../a includeIf.onbranch:other.path i1
             git config --file ../global includeIf.gitdir:w/.path a",
            "git config includeIf.onbranch:main.path ../../i1",
            "git config includeIf.gitdir:./.path ../../i1",
        ]),
    );
}

/// A hazard in an included file counts as one in the settings themselves.
#[test]
fn what_an_included_file_sets_is_not_missed() {
    let included = |lines: &str, command: &'static str| {
        let script = format!(
            "printf '{lines}\\n' >../x
             git config --file ../global includeIf.gitdir:w/.path x
             git remote add origin ../r.git; echo 2 >>a"
        );
        Case(setup(&script), command, false)
    };
    check(
        "included-hazards",
        &[
            included("[core]\\nquotePath = false", STATUS),
            included("[core]\\nfsmonitor = /usr/bin/false", "git diff"),
            included("[diff]\\nexternal = /usr/bin/true", "git diff"),
            included("[core]\\nfileMode = maybe", STATUS),
            included("[core]\\nhooksPath = hooks", "git push origin main"),
            included(
                "[url \"../x.git\"]\\ninsteadOf = ../r.git",
                "git push origin main",
            ),
        ],
    );
}

#[test]
fn the_usual_commands_with_an_include_if() {
    let script = setup(
        "git config --file ../i1 user.name Other
         git config --file ../global includeIf.gitdir:w/.path i1
         echo 2 >>a",
    );
    let cases: Vec<_> = [
        "git rev-parse HEAD",
        "git rev-parse --abbrev-ref HEAD",
        "git status --short",
        "git diff",
        "git log --oneline",
        "git log -1",
    ]
    .iter()
    .map(|command| Case(script, command, true))
    .collect();
    check("include-commands", &cases);
}

/// Git asks the conditions again for the new worktree, which has its own branch and its own
/// git folder. rush only knows the ones of the repository it is in.
#[test]
fn worktree_add_with_a_condition_is_left_to_git() {
    let command = "git worktree add -q -b feat ../wt && od -c ../wt/a";
    let script = |condition: &str| {
        let lines = format!(
            "git config --file ../i1 core.autocrlf true
             git config --file ../global 'includeIf.{condition}.path' i1"
        );
        setup(&lines)
    };
    check(
        "include-worktree-add",
        &[
            Case(script("onbranch:feat"), command, false),
            Case(script("gitdir:**/.git/worktrees/**"), command, false),
            Case(script("gitdir:other/"), command, false),
        ],
    );
}

/// The settings of a submodule count for the status of the repository around it.
#[test]
fn what_a_submodule_includes_is_not_missed() {
    let submodule = "git init -q --template= -b main ../src
        git -C ../src -c user.name=T -c user.email=t@t.invalid commit -qm c1 --allow-empty
        git -c protocol.file.allow=always submodule --quiet add ../src sub
        git commit -qm sub
        printf '*.log\\n' >../ignored\n";
    let script = |lines: &str| setup(&[submodule, lines].concat());
    let excludes = "echo 1 >sub/x.log
        git config --file ../x core.excludesfile \"$(cd .. && pwd -P)/ignored\"\n";
    let command = "git status --short";
    check(
        "include-submodule",
        &[
            Case(
                script(&[excludes, "git -C sub config include.path \"$(cd .. && pwd -P)/x\""].concat()),
                command,
                false,
            ),
            Case(
                script(&[excludes, "git config --file ../global 'includeIf.gitdir:**/.git/modules/**.path' x"].concat()),
                command,
                false,
            ),
            // nothing that changes what `status` shows
            Case(
                script("git config --file ../x user.name Other; git -C sub config include.path \"$(cd .. && pwd -P)/x\""),
                command,
                true,
            ),
        ],
    );
}

/// A submodule inside `w`, whose own settings the environment of the command picks. `../x` hides
/// the new file in it; `../g2` includes `x` for a submodule, and `../g3` includes `~/y`, which is only below `../h`, with
/// `HOME` at `../h`.
const SUBMODULE: &str = "git init -q --template= -b main ../src
    git -C ../src -c user.name=T -c user.email=t@t.invalid commit -qm c1 --allow-empty
    git -c protocol.file.allow=always submodule --quiet add ../src sub
    git commit -qm sub
    r=$(cd .. && pwd -P)
    printf '*.log\\n' >../ignored; mkdir ../h
    printf '[core]\\nexcludesFile = %s/ignored\\n' \"$r\" >../x; cp ../x ../h/y
    printf '[includeIf \"gitdir:modules/\"]\\npath = x\\n' >../g2
    printf '[includeIf \"gitdir:modules/\"]\\npath = ~/y\\n' >../g3\n";

/// The settings of a submodule are read with the environment of the command, not with the one
/// that rush was started with.
#[test]
fn a_submodule_is_read_with_the_environment_of_the_command() {
    let script = |lines: &str| setup(&[SUBMODULE, lines].concat());
    let untracked = script("echo 1 >sub/x.log");
    let clean_with_hazard = script("cat ../g2 >>../global");
    let in_global = script("echo 1 >sub/x.log; cat ../g3 >>../global");
    let other_file = script("echo 1 >sub/x.log; cp ../g2 ../.gitconfig");
    let case = |setup: &'static str, command: &str, native: bool| {
        Case(setup, command.to_string().leak(), native)
    };
    let g2 = "GIT_CONFIG_GLOBAL=\"$(cd .. && pwd -P)/g2\"";
    let home = "HOME=\"$(cd .. && pwd -P)/h\"";
    check(
        "include-submodule-env",
        &[
            case(untracked, &format!("{g2} git status --short"), false),
            case(
                untracked,
                &format!("export {g2}; git status --short"),
                false,
            ),
            case(
                clean_with_hazard,
                "GIT_CONFIG_GLOBAL=/dev/null git diff",
                true,
            ),
            case(in_global, &format!("{home} git status --short"), false),
            case(
                in_global,
                &format!("export {home}; git status --short"),
                false,
            ),
            // the settings of the command have nothing that the ones of rush have
            case(
                clean_with_hazard,
                "GIT_CONFIG_GLOBAL=/dev/null git status --short",
                true,
            ),
            case(
                clean_with_hazard,
                "export GIT_CONFIG_GLOBAL=/dev/null; git status --short",
                true,
            ),
            // rush still has the variable that the shell no longer has
            case(
                other_file,
                "unset GIT_CONFIG_GLOBAL; git status --short",
                false,
            ),
        ],
    );
}

/// `unset` also counts for the repository itself.
#[test]
fn an_unset_variable_that_picks_the_settings_is_left_to_git() {
    let script = setup("git config --file ../global includeIf.gitdir:w/.path i1");
    check(
        "include-unset",
        &[
            Case(script, "unset GIT_CONFIG_GLOBAL; git status -sb", false),
            Case(script, "unset HOME; git status -sb", false),
        ],
    );
}
