//! Verified Claude Code find dispatch. Keep the native bfs executable and
//! ordering, and let Rush manage the surrounding pipeline.
use crate::ast::{Part, SimpleCmd};
use crate::sys;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const TEMPLATE: &str = include_str!("../tests/fixtures/claude_find_function.txt");
const TEMPLATE_2_1_358: &str = include_str!("../tests/fixtures/claude_find_function_v2.1.358.txt");
const JOBS: &str = r" ! \builtin jobs -Z \_ 2>/dev/null;";
pub(crate) const PRUNE_DELETE_MSG: &str = "find: -prune does nothing with -delete, because -delete visits each folder's contents first. Nothing was deleted. Use -exec rm {} + in place of -delete.";

pub(crate) struct MatchedFind {
    pub paths: [String; 2],
    pub reject_prune_delete: bool,
}

/// Match the entire function, including the binding between each -x check and
/// the program it actually calls. Only known templates and the two jobs variants are allowed.
pub(crate) fn programs(text: &str, home: &str) -> Option<MatchedFind> {
    let (parent, _) = home.rsplit_once('/')?;
    if parent.is_empty() || !literal_path(home) {
        return None;
    }
    let start = text
        .match_indices("function find {\n")
        .find(|(i, _)| *i == 0 || text.as_bytes()[i - 1] == b'\n')?
        .0;
    let tail = &text[start..];
    let end = tail.find("\n}")? + 2;
    if !tail[end..].is_empty() && !tail[end..].starts_with('\n') {
        return None;
    }
    let body = &tail[..end];
    let mut checks = body.lines().filter_map(|line| {
        line.strip_prefix("  if [[ -x ")
            .or_else(|| line.strip_prefix("  elif [[ -x "))?
            .strip_suffix(" ]]; then")
    });
    let first = checks.next()?;
    let second = checks.next()?;
    let executable = |word: &str| {
        let path = crate::agent::unquote_value(word)?;
        (path.starts_with('/')
            && !path.contains(['\0', '\n', '\r'])
            && (word.starts_with('\'') || literal_path(word)))
        .then_some(path)
    };
    let paths = [executable(first)?, executable(second)?];
    for (template, reject_prune_delete) in [(TEMPLATE, false), (TEMPLATE_2_1_358, true)] {
        let expected = expand_template(template.trim_end(), home, parent, first, second);
        if body == expected || body == expected.replace(JOBS, "") {
            return Some(MatchedFind {
                paths,
                reject_prune_delete,
            });
        }
    }
    None
}

/// Single-pass template marker replacement so substituted values containing literal
/// `@HOME@`, `@PARENT@`, `@CLAUDE1@`, or `@CLAUDE2@` are never re-scanned or double-replaced.
fn expand_template(template: &str, home: &str, parent: &str, first: &str, second: &str) -> String {
    let mut out = String::with_capacity(template.len() + 256);
    let mut rest = template;
    while let Some(i) = rest.find('@') {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        let matched = [
            ("@HOME@", home),
            ("@PARENT@", parent),
            ("@CLAUDE1@", first),
            ("@CLAUDE2@", second),
        ]
        .into_iter()
        .find_map(|(k, v)| after.strip_prefix(k).map(|r| (v, r)));
        if let Some((v, r)) = matched {
            out.push_str(v);
            rest = r;
        } else {
            out.push('@');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

fn literal_path(s: &str) -> bool {
    s.starts_with('/')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_.-@".contains(&b))
}

/// Only literal roots and read-only predicates. Validate before any stage
/// begins. In particular an unquoted glob must not introduce extra options.
pub(crate) fn supported(sc: &SimpleCmd, args: &[Option<String>]) -> bool {
    if !sc.assigns.is_empty() || sc.words[1..].iter().flatten().any(|part| {
        matches!(part, Part::Lit(s) if s.contains(['*', '?', '[', '{', '}']) || s.starts_with('='))
    }) {
        return false;
    }
    let mut i = 0;
    while let Some(Some(a)) = args.get(i) {
        if a.starts_with('-') || a.is_empty() || matches!(a.as_str(), "!" | "(" | ")" | ",") {
            break;
        }
        i += 1;
    }
    if i == 0 {
        return false;
    }
    while i < args.len() {
        let value = args.get(i + 1).and_then(Option::as_deref);
        match args[i].as_deref() {
            Some("-name" | "-iname") if value.is_some() => {}
            Some("-type") if matches!(value, Some("f" | "d" | "l")) => {}
            Some("-maxdepth" | "-mindepth")
                if value
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) => {}
            Some("-print" | "-print0") => return i + 1 == args.len(),
            _ => return false,
        }
        i += 2;
    }
    true
}

/// The snapshot maps signals and exit codes above 127 to 2.
pub(crate) fn status(code: i32) -> i32 {
    if code > 127 {
        2
    } else {
        code
    }
}

/// Both Claude wrappers select from the same two paths. File permissions can
/// change independently of the snapshot, so check them at execution time.
pub(crate) struct Programs {
    pub paths: [String; 2],
    pub home: String,
    pub reject_prune_delete: bool,
}

impl Programs {
    pub fn executable(&self) -> Option<&str> {
        self.paths.iter().map(String::as_str).find(|p| {
            p.starts_with('/') && unsafe { libc::access(sys::cstr(p).as_ptr(), libc::X_OK) } == 0
        })
    }

    pub fn rejects_prune_delete(&self, args: &[String], ifs: Option<&str>) -> bool {
        if !self.reject_prune_delete || args.is_empty() {
            return false;
        }
        let sep = match ifs {
            None => " ",
            Some("") => "",
            Some(s) => &s[..s.chars().next().map_or(0, char::len_utf8)],
        };
        let joined = format!(" {} ", args.join(sep));
        joined.contains(" -prune ") && joined.contains(" -delete ")
    }

    pub fn bfs_argv(&self, args: &[String]) -> Vec<String> {
        let mut argv = Vec::with_capacity(args.len() + 24);
        argv.extend(["bfs", "-S", "dfs", "-regextype", "findutils-default"].map(String::from));
        let named = args.iter().any(|s| {
            s.contains("Containers")
                || s.contains("containers")
                || matches!(
                    s.as_str(),
                    "-exec"
                        | "-execdir"
                        | "-ok"
                        | "-okdir"
                        | "-delete"
                        | "-rm"
                        | "-fprint"
                        | "-fprint0"
                        | "-fprintf"
                        | "-fls"
                        | "-print0"
                )
        });
        if !named {
            let home = &self.home;
            let library = format!("{home}/Library");
            // The wrapper prepends each exclusion, in reverse order.
            let mut excludes = false;
            for base in ["Group Containers", "Containers"] {
                let dir = format!("{library}/{base}");
                if Path::new(&dir).exists() {
                    excludes = true;
                    argv.extend(
                        [
                            "-exclude",
                            "(",
                            "-type",
                            "d",
                            "-name",
                            base,
                            "-iname",
                            base,
                            "-samefile",
                            &dir,
                            ")",
                        ]
                        .map(String::from),
                    );
                }
            }
            if excludes {
                let parent = home.rsplit_once('/').unwrap().0;
                let roots = ["/", parent, home.as_str(), library.as_str()];
                let explicit = args.iter().any(|s| {
                    roots.contains(&s.as_str())
                        || s.strip_suffix('/')
                            .is_some_and(|path| path != "/" && roots.contains(&path))
                });
                let here = args.iter().any(|s| s == "." || s == "./")
                    && std::fs::metadata(".").is_ok_and(|cwd| {
                        roots.iter().any(|r| {
                            std::fs::metadata(r)
                                .is_ok_and(|d| (d.dev(), d.ino()) == (cwd.dev(), cwd.ino()))
                        })
                    });
                if explicit || here {
                    sys::err_raw("find: skips ~/Library/Containers and ~/Library/Group Containers (data from other apps). To search one, give its path.");
                }
            }
        }
        argv.extend_from_slice(args);
        argv
    }
}
