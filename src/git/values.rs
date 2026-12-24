//! Issue 290: the values of settings that git accepts. git stops at a boolean, a number or a
//! fixed word that it does not know, so rush leaves a command with such a value to git.
//!
//! The names and their forms come from the behavior of git 2.54. A form here can be narrower
//! than the one of git, never wider: then git runs the command and gives its own answer.

#[derive(Copy, Clone)]
enum Form {
    /// `true`, `false` and the other words for them, `1`, `0` or nothing.
    Bool,
    /// A boolean or a number.
    BoolOrInt,
    /// A boolean or one of these words.
    BoolOr(&'static [&'static str]),
    /// The same, and git reads the words also in capitals.
    BoolOrAnyCase(&'static [&'static str]),
    Word(&'static [&'static str]),
    /// A whole number, with `k`, `m` or `g`.
    Int,
    /// A number that is not negative.
    Size,
    /// A number from the first to the second.
    Range(i64, i64),
    /// `core.abbrev`: `auto`, a word for false, or at least four digits.
    Abbrev,
    /// `core.sharedRepository`
    Shared,
}

/// Whether git may stop at this value. `section` and `key` are in lower case.
pub fn is_bad(section: &str, has_subsection: bool, key: &str, value: &str) -> bool {
    // `[remote.origin]` is the same section as `[remote "origin"]`
    let (section, has_subsection) = match section.split_once('.') {
        Some((first, _)) => (first, true),
        None => (section, has_subsection),
    };
    let form = if has_subsection {
        form_of_part(section, key)
    } else {
        form_of(section, key)
    };
    form.is_some_and(|form| !accepts(form, value))
}

/// A setting of a remote or of a diff driver.
fn form_of_part(section: &str, key: &str) -> Option<Form> {
    Some(match (section, key) {
        (
            "remote",
            "mirror" | "promisor" | "prune" | "prunetags" | "skipdefaultupdate" | "skipfetchall",
        ) => Form::Bool,
        ("diff", "cachetextconv" | "trustexitcode") => Form::Bool,
        ("diff", "binary") => Form::BoolOr(&["auto"]),
        _ => return None,
    })
}

fn form_of(section: &str, key: &str) -> Option<Form> {
    use Form::{Abbrev, Bool, BoolOr, BoolOrAnyCase, BoolOrInt, Int, Range, Shared, Size, Word};
    const COLOR: Form = BoolOrAnyCase(&["always", "never", "auto"]);
    const REFUSE: Form = BoolOr(&["warn", "refuse", "ignore", "updateInstead"]);
    Some(match section {
        "add" => match key {
            "ignoreerrors" => Bool,
            _ => return None,
        },
        "advice" => Bool,
        "branch" => match key {
            "autosetupmerge" => BoolOr(&["always", "inherit", "simple"]),
            "autosetuprebase" => Word(&["always", "never", "local", "remote"]),
            _ => return None,
        },
        "checkout" => match key {
            "workers" | "thresholdforparallelism" => Int,
            _ => return None,
        },
        "color" => match key {
            "pager" => Bool,
            "ui" | "advice" | "branch" | "decorate" | "diff" | "grep" | "interactive" | "push"
            | "remote" | "showbranch" | "status" | "transport" => COLOR,
            _ => return None,
        },
        "commitgraph" => match key {
            "readchangedpaths" => Bool,
            "changedpathsversion" | "generationversion" => Int,
            _ => return None,
        },
        "core" => match key {
            "bare" | "commitgraph" | "filemode" | "fsyncobjectfiles" | "ignorecase"
            | "ignorestat" | "lockfilepid" | "multipackindex" | "precomposeunicode"
            | "prefersymlinkrefs" | "preloadindex" | "protecthfs" | "protectntfs" | "quotepath"
            | "sparsecheckout" | "sparsecheckoutcone" | "symlinks" | "trustctime"
            | "usereplacerefs" | "warnambiguousrefs" => Bool,
            "autocrlf" => BoolOrAnyCase(&["input"]),
            "safecrlf" => BoolOrAnyCase(&["warn"]),
            "logallrefupdates" => BoolOrAnyCase(&["always"]),
            "abbrev" => Abbrev,
            "compression" | "loosecompression" => Range(-1, 9),
            "checkstat" => Word(&["default", "minimal"]),
            "createobject" => Word(&["rename", "link"]),
            "sharedrepository" => Shared,
            "filesreflocktimeout" | "packedrefstimeout" => Int,
            "bigfilethreshold"
            | "deltabasecachelimit"
            | "maxtreedepth"
            | "packedgitlimit"
            | "packedgitwindowsize" => Size,
            _ => return None,
        },
        "diff" => match key {
            "autorefreshindex" | "indentheuristic" | "mnemonicprefix" | "noprefix" | "relative"
            | "suppressblankempty" | "trustexitcode" => Bool,
            "renames" => BoolOr(&["copies", "copy"]),
            "renamelimit" | "statgraphwidth" | "statnamewidth" => Int,
            "context" | "interhunkcontext" => Size,
            "algorithm" => Word(&["default", "minimal", "myers", "patience", "histogram"]),
            "colormoved" => BoolOr(&[
                "default",
                "plain",
                "blocks",
                "zebra",
                "dimmed-zebra",
                "dimmed_zebra",
            ]),
            "colormovedws" => Word(&[
                "no",
                "ignore-space-at-eol",
                "ignore-space-change",
                "ignore-all-space",
                "allow-indentation-change",
            ]),
            "ignoresubmodules" => Word(&["dirty", "untracked", "all", "none"]),
            "wserrorhighlight" => Word(&["", "default", "all", "none", "new", "old", "context"]),
            _ => return None,
        },
        "feature" => match key {
            "experimental" | "manyfiles" => Bool,
            _ => return None,
        },
        "fetch" => match key {
            "writecommitgraph" => Bool,
            "negotiationalgorithm" => Word(&["default", "skipping", "noop", "consecutive"]),
            _ => return None,
        },
        "format" => match key {
            "encodeemailheaders" => Bool,
            "filenamemaxlength" => Int,
            _ => return None,
        },
        "gc" => match key {
            "autodetach" | "writecommitgraph" => Bool,
            _ => return None,
        },
        "grep" => match key {
            "column" | "extendedregexp" | "fullname" | "linenumber" => Bool,
            "patterntype" => Word(&["default", "basic", "extended", "fixed", "perl"]),
            "threads" => Size,
            _ => return None,
        },
        "index" => match key {
            "recordendofindexentries" | "skiphash" | "sparse" => Bool,
            "threads" => BoolOrInt,
            "version" => Range(2, 4),
            _ => return None,
        },
        "log" => match key {
            "abbrevcommit" | "follow" | "mailmap" | "showroot" | "showsignature" => Bool,
            "diffmerges" => Word(&[
                "off",
                "none",
                "on",
                "1",
                "first-parent",
                "separate",
                "combined",
                "c",
                "dense-combined",
                "cc",
                "remerge",
                "r",
                "m",
            ]),
            _ => return None,
        },
        "maintenance" => match key {
            "auto" | "autodetach" => Bool,
            _ => return None,
        },
        "pack" => match key {
            "readreverseindex"
            | "usebitmapboundarytraversal"
            | "usebitmaps"
            | "usepathwalk"
            | "usesparse"
            | "writebitmaphashcache"
            | "writebitmaplookuptable"
            | "writereverseindex" => Bool,
            "allowpackreuse" => BoolOr(&["single", "multi"]),
            "compression" => Range(-1, 9),
            "indexversion" => Range(1, 2),
            "deltacachelimit" | "deltacachesize" | "depth" | "window" => Int,
            "packsizelimit" | "threads" | "windowmemory" => Size,
            _ => return None,
        },
        "protocol" => match key {
            "allow" => Word(&["always", "user"]),
            "version" => Range(0, 2),
            _ => return None,
        },
        "push" => match key {
            "autosetupremote" | "followtags" | "negotiate" | "usebitmaps"
            | "useforceifincludes" => Bool,
            "default" => Word(&[
                "simple", "nothing", "matching", "upstream", "tracking", "current",
            ]),
            // `true` asks for a signed push, or is not a value here
            "gpgsign" => Word(&["", "false", "no", "off", "0", "if-asked"]),
            "recursesubmodules" => {
                Word(&["", "false", "no", "off", "0", "check", "on-demand", "only"])
            }
            _ => return None,
        },
        "receive" => match key {
            "advertiseatomic"
            | "advertisepushoptions"
            | "autogc"
            | "denydeletes"
            | "denynonfastforwards"
            | "fsckobjects"
            | "shallowupdate"
            | "updateserverinfo" => Bool,
            "denycurrentbranch" | "denydeletecurrent" => REFUSE,
            "keepalive" | "unpacklimit" => Int,
            "certnonceslop" | "maxinputsize" => Size,
            _ => return None,
        },
        "repack" => match key {
            "usedeltabaseoffset" => Bool,
            _ => return None,
        },
        "sparse" => match key {
            "expectfilesoutsideofpatterns" => Bool,
            _ => return None,
        },
        "status" => match key {
            "aheadbehind"
            | "branch"
            | "displaycommentprefix"
            | "relativepaths"
            | "short"
            | "showstash" => Bool,
            "renames" => BoolOr(&["copies", "copy"]),
            "renamelimit" => Int,
            "submodulesummary" => BoolOrInt,
            "showuntrackedfiles" => BoolOr(&["no", "normal", "all"]),
            _ => return None,
        },
        "submodule" => match key {
            "propagatebranches" | "recurse" => Bool,
            _ => return None,
        },
        "transfer" => match key {
            "advertisesid" | "fsckobjects" => Bool,
            "unpacklimit" => Int,
            "credentialsinurl" => Word(&["warn", "allow"]),
            _ => return None,
        },
        "user" => match key {
            "useconfigonly" => Bool,
            _ => return None,
        },
        "worktree" => match key {
            "guessremote" | "userelativepaths" => Bool,
            _ => return None,
        },
        _ => return None,
    })
}

fn accepts(form: Form, value: &str) -> bool {
    match form {
        Form::Bool => is_bool(value),
        Form::BoolOrInt => is_bool(value) || number(value).is_some(),
        Form::BoolOr(words) => is_bool(value) || words.contains(&value),
        Form::BoolOrAnyCase(words) => {
            is_bool(value) || words.iter().any(|w| value.eq_ignore_ascii_case(w))
        }
        Form::Word(words) => words.contains(&value),
        Form::Int => number(value).is_some(),
        Form::Size => number(value).is_some_and(|n| n >= 0),
        Form::Range(low, high) => number(value).is_some_and(|n| (low..=high).contains(&n)),
        Form::Abbrev => {
            matches!(value, "" | "auto" | "no" | "off" | "false")
                || number(value).is_some_and(|n| n >= 4)
        }
        Form::Shared => {
            is_bool(value)
                || matches!(
                    value,
                    "umask" | "group" | "all" | "world" | "everybody" | "2" | "0660" | "0640"
                )
        }
    }
}

/// A value with spaces around it was in quotes, and git does not take the spaces away.
fn is_bool(value: &str) -> bool {
    value.is_empty()
        || ["true", "false", "yes", "no", "on", "off", "1", "0"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
}

/// A decimal number that every integer of git can hold, also with its unit. A leading zero
/// makes it octal for git, so it is not one here.
fn number(value: &str) -> Option<i64> {
    let (digits, unit, most) = match value.as_bytes().last()? {
        b'k' | b'K' => (&value[..value.len() - 1], 1 << 10, 6),
        b'm' | b'M' => (&value[..value.len() - 1], 1 << 20, 3),
        b'g' | b'G' => (&value[..value.len() - 1], 1 << 30, 1),
        _ => (value, 1, 9),
    };
    let plain = digits.strip_prefix('-').unwrap_or(digits);
    let is_number = !plain.is_empty()
        && plain.len() <= most
        && plain.bytes().all(|b| b.is_ascii_digit())
        && (plain == "0" || !plain.starts_with('0'));
    is_number
        .then(|| digits.parse::<i64>().ok())?
        .map(|n| n * unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_form_is_never_wider_than_the_one_of_git() {
        let bad = |key: &str, value: &str| {
            let (section, key) = key.split_once('.').unwrap();
            is_bad(section, false, key, value)
        };
        for value in ["maybe", " true", "2", "-1", "1k", "09"] {
            assert!(bad("core.filemode", value), "{value:?}");
        }
        for value in ["", "True", "OFF", "0"] {
            assert!(!bad("core.filemode", value), "{value:?}");
        }
        for value in [
            "",
            "-",
            "09",
            "010",
            "0x10",
            "1.5",
            "+1",
            "1000000000",
            "2g0",
        ] {
            assert_eq!(number(value), None, "{value:?}");
        }
        assert_eq!(number("-1"), Some(-1));
        assert_eq!(number("2k"), Some(2048));
        assert_eq!(number("512M"), Some(512 << 20));
        assert_eq!(number("3g"), Some(3 << 30));
        assert!(!bad("core.abbrev", "4") && bad("core.abbrev", "3"));
        assert!(!bad("core.compression", "-1") && bad("core.compression", "10"));
        assert!(!bad("color.ui", "Always") && bad("push.default", "Simple"));
        assert!(!bad("core.sharedrepository", "0660") && bad("core.sharedrepository", "0400"));
        assert!(!bad("core.editor", "maybe") && !bad("user.name", ""));
        assert!(is_bad("remote", true, "prune", "maybe"));
        assert!(is_bad("remote.origin", false, "prune", "maybe"));
        assert!(!is_bad("branch", true, "remote", "maybe"));
    }
}
