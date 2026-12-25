//! Issue 290: the values of settings that git accepts. git stops at a boolean, a number, a
//! fixed word or a color that it does not know, and at some settings without `=`, so rush
//! leaves a command with such a setting to git.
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
    /// The same, and git reads them also in capitals.
    WordAnyCase(&'static [&'static str]),
    /// Words with commas between them.
    Words(&'static [&'static str]),
    /// The same, with no comma after the last word.
    ExactWords(&'static [&'static str]),
    /// At most two colors and any attributes, with spaces between them.
    Color,
    /// Anything but nothing.
    Text,
    /// rush does not do what git does with this setting.
    Never,
    /// A whole number that fits an `int` of git, with `k`, `m` or `g`.
    Int,
    /// The same, and not negative.
    Count,
    /// A size in bytes, which can be larger.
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
    let (section, has_subsection) = name(section, has_subsection);
    let form = if has_subsection {
        form_of_part(section, key)
    } else {
        form_of(section, key)
    };
    form.is_some_and(|form| !accepts(form, value))
}

/// Whether git may stop at this key without `=`, where it wants a string. The other forms
/// read such a key as `true`.
pub fn needs_value(section: &str, has_subsection: bool, key: &str) -> bool {
    let (section, has_subsection) = name(section, has_subsection);
    if has_subsection {
        return match section {
            "branch" => matches!(key, "merge" | "remote" | "pushremote"),
            "diff" => matches!(key, "command" | "textconv" | "wordregex" | "xfuncname"),
            "filter" => matches!(key, "clean" | "smudge"),
            "remote" => matches!(
                key,
                "fetch"
                    | "followremotehead"
                    | "partialclonefilter"
                    | "proxy"
                    | "proxyauthmethod"
                    | "push"
                    | "pushurl"
                    | "receivepack"
                    | "serveroption"
                    | "tagopt"
                    | "uploadpack"
                    | "vcs"
            ),
            "url" => matches!(key, "insteadof" | "pushinsteadof"),
            _ => false,
        };
    }
    match section {
        "attr" => key == "tree",
        "author" | "committer" | "user" => matches!(key, "name" | "email"),
        "branch" => key == "sort",
        "color" => key == "transport",
        "core" => matches!(
            key,
            "askpass"
                | "attributesfile"
                | "checkroundtripencoding"
                | "commentchar"
                | "commentstring"
                | "editor"
                | "excludesfile"
                | "fsync"
                | "fsyncmethod"
                | "hookspath"
                | "logallrefupdates"
                | "notesref"
                | "untrackedcache"
                | "whitespace"
        ),
        "diff" => matches!(
            key,
            "dirstat" | "dstprefix" | "srcprefix" | "submodule" | "wordregex"
        ),
        "format" => key == "subjectprefix",
        "i18n" => matches!(key, "commitencoding" | "logoutputencoding"),
        "notes" => key == "displayref",
        "pretty" => true,
        "remote" => key == "pushdefault",
        _ => false,
    }
}

/// `[remote.origin]` is the same section as `[remote "origin"]`.
fn name(section: &str, has_subsection: bool) -> (&str, bool) {
    // `diff.color.<slot>` is the old name of `color.diff.<slot>`
    if section == "diff.color" {
        return ("color", true);
    }
    match section.split_once('.') {
        Some((first, _)) => (first, true),
        None => (section, has_subsection),
    }
}

/// A setting with a name in the middle: of a remote, of a diff driver or of a color.
fn form_of_part(section: &str, key: &str) -> Option<Form> {
    Some(match (section, key) {
        (
            "remote",
            "mirror" | "promisor" | "prune" | "prunetags" | "skipdefaultupdate" | "skipfetchall",
        ) => Form::Bool,
        ("diff", "cachetextconv" | "trustexitcode") => Form::Bool,
        ("diff", "binary") => Form::BoolOr(&["auto"]),
        ("remote", "push") => Form::Text,
        // `color.<command>.<slot>`, and the old `diff.color.<slot>`
        ("color", _) => Form::Color,
        _ => return None,
    })
}

fn form_of(section: &str, key: &str) -> Option<Form> {
    use Form::{
        Abbrev, Bool, BoolOr, BoolOrAnyCase, BoolOrInt, Count, ExactWords, Int, Never, Range,
        Shared, Size, Text, Word, WordAnyCase, Words,
    };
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
            "commentchar" | "commentstring" => Text,
            "repositoryformatversion" => Range(i32::MIN.into(), 1),
            "abbrev" => Abbrev,
            "compression" | "loosecompression" => Range(-1, 9),
            "checkstat" => Word(&["default", "minimal"]),
            "createobject" => Word(&["rename", "link"]),
            "sharedrepository" => Shared,
            "filesreflocktimeout" | "packedrefstimeout" => Int,
            "maxtreedepth" => Count,
            "bigfilethreshold"
            | "deltabasecachelimit"
            | "packedgitlimit"
            | "packedgitwindowsize" => Size,
            _ => return None,
        },
        "diff" => match key {
            "autorefreshindex" | "indentheuristic" | "mnemonicprefix" | "noprefix" | "relative"
            | "suppressblankempty" | "trustexitcode" => Bool,
            "renames" => BoolOrAnyCase(&["copies", "copy"]),
            "renamelimit" | "statgraphwidth" | "statnamewidth" => Int,
            "context" | "interhunkcontext" => Count,
            "algorithm" => WordAnyCase(&["default", "minimal", "myers", "patience", "histogram"]),
            "colormoved" => BoolOr(&[
                "default",
                "plain",
                "blocks",
                "zebra",
                "dimmed-zebra",
                "dimmed_zebra",
            ]),
            // `allow-indentation-change` cannot be with the other ways to ignore space
            "colormovedws" => ExactWords(&[
                "no",
                "ignore-space-at-eol",
                "ignore-space-change",
                "ignore-all-space",
            ]),
            "orderfile" => Never,
            // the old name of `color.diff`
            "color" => COLOR,
            "ignoresubmodules" => Word(&["dirty", "untracked", "all", "none"]),
            "wserrorhighlight" => Words(&["", "default", "all", "none", "new", "old", "context"]),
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
            "threads" => Count,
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
            "threads" => Count,
            "packsizelimit" | "windowmemory" => Size,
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
        "splitindex" => match key {
            "maxpercentchange" => Range(0, 100),
            _ => return None,
        },
        "status" => match key {
            "aheadbehind"
            | "branch"
            | "displaycommentprefix"
            | "relativepaths"
            | "short"
            | "showstash" => Bool,
            "renames" => BoolOrAnyCase(&["copies", "copy"]),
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
        Form::BoolOrInt => is_bool(value) || int(value).is_some(),
        Form::BoolOr(words) => is_bool(value) || words.contains(&value),
        Form::BoolOrAnyCase(words) => {
            is_bool(value) || words.iter().any(|w| value.eq_ignore_ascii_case(w))
        }
        Form::Word(words) => words.contains(&value),
        Form::WordAnyCase(words) => words.iter().any(|w| value.eq_ignore_ascii_case(w)),
        // one comma can follow the last word; `""` in the list is for a value with nothing
        Form::Words(words) => {
            (value.is_empty() && words.contains(&""))
                || all_words(value.strip_suffix(',').unwrap_or(value), words)
        }
        Form::ExactWords(words) => all_words(value, words),
        Form::Color => is_color(value),
        Form::Text => !value.is_empty(),
        Form::Never => false,
        Form::Int => int(value).is_some(),
        Form::Count => int(value).is_some_and(|n| n >= 0),
        // git takes no sign here, also not `-0`
        Form::Size => !value.starts_with('-') && number(value).is_some(),
        Form::Range(low, high) => int(value).is_some_and(|n| (low..=high).contains(&n)),
        Form::Abbrev => {
            matches!(value, "" | "auto" | "no" | "off" | "false")
                || int(value).is_some_and(|n| n >= 4)
        }
        Form::Shared => {
            is_bool(value)
                || matches!(value, "umask" | "group" | "all" | "world" | "everybody" | "2")
                // a file mode, which lets the owner read and write
                || (value.len() >= 3
                    && u32::from_str_radix(value, 8).is_ok_and(|mode| mode & 0o600 == 0o600))
        }
    }
}

fn all_words(list: &str, words: &[&str]) -> bool {
    list.split(',')
        .all(|part| !part.is_empty() && words.contains(&part))
}

/// git reads a color name in any case, and an attribute only in small letters.
fn is_color(value: &str) -> bool {
    const COLORS: &[&str] = &[
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    ];
    const ATTRIBUTES: &[&str] = &["bold", "dim", "ul", "blink", "reverse", "italic", "strike"];
    let mut colors = 0;
    // git does not read a form feed as a space
    let mut words = value
        .split([' ', '\t', '\n', '\r'])
        .filter(|word| !word.is_empty());
    words.all(|word| {
        let bare = word.strip_prefix("no-").or_else(|| word.strip_prefix("no"));
        if word == "reset" || ATTRIBUTES.contains(&bare.unwrap_or(word)) {
            return true;
        }
        colors += 1;
        let low = word.to_ascii_lowercase();
        let named = COLORS.contains(&low.strip_prefix("bright").unwrap_or(&low));
        let hex = word.strip_prefix('#').is_some_and(|hex| {
            matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit())
        });
        colors <= 2
            && (named
                || hex
                || matches!(low.as_str(), "normal" | "default")
                // no unit here
                || (word.ends_with(|c: char| c.is_ascii_digit())
                    && number(word).is_some_and(|n| (-1..=255).contains(&n))))
    })
}

/// A value with spaces around it was in quotes, and git does not take the spaces away.
fn is_bool(value: &str) -> bool {
    value.is_empty()
        || ["true", "false", "yes", "no", "on", "off", "1", "0"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
}

/// A decimal number, also with its unit. A leading zero makes it octal for git, so it is not
/// one here.
fn number(value: &str) -> Option<i64> {
    let (digits, unit) = match value.as_bytes().last()? {
        b'k' | b'K' => (&value[..value.len() - 1], 1 << 10),
        b'm' | b'M' => (&value[..value.len() - 1], 1 << 20),
        b'g' | b'G' => (&value[..value.len() - 1], 1 << 30),
        _ => (value, 1),
    };
    let plain = digits.strip_prefix('-').unwrap_or(digits);
    let is_number = !plain.is_empty()
        && plain.bytes().all(|b| b.is_ascii_digit())
        && (plain == "0" || !plain.starts_with('0'));
    is_number
        .then(|| digits.parse::<i64>().ok())?
        .and_then(|n| n.checked_mul(unit))
}

/// A number that fits an `int` of git.
fn int(value: &str) -> Option<i64> {
    number(value).filter(|n| n.unsigned_abs() <= i32::MAX as u64)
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
        for value in ["", "-", "09", "010", "0x10", "1.5", "+1", "2g0"] {
            assert_eq!(number(value), None, "{value:?}");
        }
        assert_eq!(number("-1"), Some(-1));
        assert_eq!(number("2k"), Some(2048));
        assert_eq!(number("512M"), Some(512 << 20));
        assert_eq!(number("3g"), Some(3 << 30));
        assert_eq!(number("99999999999999999999"), None);
        assert_eq!(int("2147483647"), Some(2147483647));
        assert_eq!(int("2g"), None);
        assert!(!bad("diff.context", "1g") && bad("diff.context", "-1"));
        assert!(!bad("core.bigfilethreshold", "3g"));
        assert!(bad("core.packedgitlimit", "-0"));
        assert!(!bad("core.sharedrepository", "644") && bad("core.sharedrepository", "4"));
        assert!(!bad("diff.wserrorhighlight", "old,new,"));
        assert!(bad("diff.wserrorhighlight", "old,,new"));
        assert!(!bad("core.abbrev", "4") && bad("core.abbrev", "3"));
        assert!(!bad("core.compression", "-1") && bad("core.compression", "10"));
        assert!(!bad("color.ui", "Always") && bad("push.default", "Simple"));
        assert!(!bad("core.sharedrepository", "0660") && bad("core.sharedrepository", "0400"));
        assert!(!bad("core.editor", "maybe") && !bad("user.name", ""));
        assert!(is_bad("remote", true, "prune", "maybe"));
        assert!(is_bad("remote.origin", false, "prune", "maybe"));
        assert!(!is_bad("branch", true, "remote", "maybe"));
        for value in [
            "",
            "Red bold",
            "brightRed default",
            "#fff #ff00aa",
            "-1 255 ul",
            "no-bold nodim reset",
        ] {
            assert!(!is_bad("color", true, "new", value), "{value:?}");
        }
        for value in [
            "maybe",
            "BOLD",
            "red blue green",
            "256",
            "-2",
            "#ff00a",
            "bright-red",
            "true",
        ] {
            assert!(is_bad("color", true, "new", value), "{value:?}");
        }
        assert!(is_bad("diff.color", false, "new", "maybe"));
        assert!(bad("diff.colormovedws", "no,") && !bad("diff.colormovedws", "no"));
        assert!(bad("core.commentchar", "") && bad("diff.orderfile", "order"));
        assert!(needs_value("user", false, "name") && needs_value("remote.o", false, "vcs"));
        assert!(!needs_value("core", false, "filemode") && !needs_value("user", true, "name"));
    }
}
