//! Issue 198: `include` and `includeIf`. The rules come from the behavior of git 2.54, see
//! `docs/issues/014-git-read-commands.md`. Every answer can be "cannot tell", and then the
//! whole command goes to the official git.

use crate::git::config::EnvView;
use crate::git::read::is_ref_name;
use std::collections::VecDeque;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

/// Git stops at more files than this inside each other.
const DEPTH: usize = 10;
/// More included files than this in one load are left to git. Git has no such limit, but
/// files that include each other many times can make it read without an end.
const FILES: usize = 100;

/// Where the repository is, for the conditions.
pub struct Place<'a> {
    /// The `.git` folder, or what the `.git` file names, or the bare repository.
    pub git_dir: &'a Path,
    pub common_dir: &'a Path,
    /// The folder where git looks from and the name that it adds, `.git` or `.`, if git can
    /// also know the repository by the text of `PWD`.
    pub logical: Option<(&'a Path, &'a str)>,
}

/// What one load of the settings needs to follow the includes.
pub struct Includes<'a> {
    pub place: Option<&'a Place<'a>>,
    pub env: &'a EnvView<'a>,
    /// The number of files around the one that is read now.
    pub depth: usize,
    pub files: usize,
}

pub enum Target {
    Read(PathBuf),
    Nothing,
    Unknown,
}

impl<'a> Includes<'a> {
    pub fn new(place: Option<&'a Place<'a>>, env: &'a EnvView<'a>) -> Self {
        Includes {
            place,
            env,
            depth: 0,
            files: 0,
        }
    }

    /// The file that `path = value` in the file `from` stands for.
    pub fn target(&mut self, value: Option<&str>, from: &Path) -> Target {
        let Some(value) = value.filter(|v| !v.is_empty()) else {
            return Target::Unknown;
        };
        // git knows where it is installed, rush does not; `:(` has a meaning in newer gits
        if value.starts_with("%(prefix)/") || value.starts_with(":(") {
            return Target::Unknown;
        }
        let path = if let Some(rest) = value.strip_prefix("~/") {
            let Some(home) = self.home() else {
                return Target::Unknown;
            };
            PathBuf::from(format!("{home}/{rest}"))
        } else if value.starts_with('~') {
            return Target::Unknown;
        } else {
            match from.parent() {
                Some(dir) => dir.join(value),
                None => return Target::Unknown,
            }
        };
        // Git reads a relative path from its own folder, not from the one of rush.
        if !path.is_absolute() {
            return Target::Unknown;
        }
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {
                return Target::Nothing;
            }
            Err(_) => return Target::Unknown,
        };
        if self.depth >= DEPTH || self.files >= FILES {
            return Target::Unknown;
        }
        if path == Path::new("/dev/null") {
            Target::Nothing
        } else if meta.is_file() {
            self.files += 1;
            Target::Read(path)
        } else {
            // a folder is an error, and a pipe would be read before git reads it
            Target::Unknown
        }
    }

    fn home(&self) -> Option<String> {
        self.env.get("HOME").filter(|h| h.starts_with('/'))
    }

    /// Whether `condition`, written in the file `from`, is true. `None` if rush cannot tell.
    pub fn is_true(&self, condition: &str, from: &Path) -> Option<bool> {
        let place = self.place?;
        if let Some(pattern) = condition.strip_prefix("onbranch:") {
            return on_branch(place, pattern);
        }
        let (pattern, any_case) = match condition.strip_prefix("gitdir:") {
            Some(pattern) => (pattern, false),
            None => (condition.strip_prefix("gitdir/i:")?, true),
        };
        if !is_plain(pattern) {
            return None;
        }

        // `base` is compared as text, `pattern` as a pattern
        let (base, mut pattern) = if let Some(rest) = pattern.strip_prefix("./") {
            let file = real_path(from)?;
            let base = format!("{}/", file.parent()?.to_str()?);
            (base, rest.to_string())
        } else if let Some(rest) = pattern.strip_prefix("~/") {
            let home = real_path(Path::new(&self.home()?))?;
            let home = home
                .to_str()
                .filter(|h| is_plain(h) && !h.contains(['*', '?']))?;
            (String::new(), format!("{home}/{rest}"))
        } else if pattern.starts_with('~') {
            return None;
        } else if pattern.starts_with('/') {
            (String::new(), pattern.to_string())
        } else {
            (String::new(), format!("**/{pattern}"))
        };
        if pattern.ends_with('/') || (pattern.is_empty() && !base.is_empty()) {
            pattern.push_str("**");
        }

        let fits = |text: &[u8]| -> Option<bool> {
            let (start, rest) = text.split_at_checked(base.len())?;
            let same = if any_case {
                start.eq_ignore_ascii_case(base.as_bytes())
            } else {
                start == base.as_bytes()
            };
            same.then(|| matches_glob(pattern.as_bytes(), rest, any_case))
        };
        let real = real_path(place.git_dir)?;
        match fits(real.as_os_str().as_encoded_bytes()) {
            Some(true) => Some(true),
            // git does not try the other text if this one is not below the folder
            None => Some(false),
            Some(false) => {
                let logical = place.logical.map(|(top, name)| self.logical(top, name));
                Some(logical.is_some_and(|text| fits(&text) == Some(true)))
            }
        }
    }

    /// `top/name`, with `top` as `PWD` writes it if that is the same folder.
    fn logical(&self, top: &Path, name: &str) -> Vec<u8> {
        let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
        let pwd = self.env.get("PWD").filter(|pwd| {
            pwd.starts_with('/') && id(Path::new(pwd)).is_some_and(|a| Some(a) == id(top))
        });
        let mut text = match pwd {
            Some(pwd) => pwd.into_bytes(),
            None => top.as_os_str().as_encoded_bytes().to_vec(),
        };
        if !text.ends_with(b"/") {
            text.push(b'/');
        }
        text.extend_from_slice(name.as_bytes());
        text
    }
}

/// Classes and escapes are not followed: git folds the case in them in its own way.
fn is_plain(pattern: &str) -> bool {
    !pattern.contains(['[', '\\'])
}

/// The path without links, as git resolves it: a name keeps its letters, also where the file
/// system does not care about the case, unlike with `canonicalize`.
fn real_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let owned = |p: &Path| -> Vec<PathBuf> {
        p.components()
            .map(|c| PathBuf::from(c.as_os_str()))
            .collect()
    };
    let mut rest: VecDeque<PathBuf> = owned(path).into();
    let mut done = PathBuf::new();
    let mut links = 0;
    while let Some(name) = rest.pop_front() {
        match name.components().next()? {
            Component::CurDir => {}
            Component::ParentDir => {
                done.pop();
            }
            Component::RootDir => done = name,
            _ => {
                done.push(&name);
                match std::fs::read_link(&done) {
                    Ok(target) => {
                        links += 1;
                        if links > 32 {
                            return None;
                        }
                        done.pop();
                        for part in owned(&target).into_iter().rev() {
                            rest.push_front(part);
                        }
                    }
                    // not a link
                    Err(e) if e.raw_os_error() == Some(libc::EINVAL) => {}
                    Err(_) => return None,
                }
            }
        }
    }
    Some(done)
}

fn on_branch(place: &Place, pattern: &str) -> Option<bool> {
    if !is_plain(pattern) {
        return None;
    }
    let mut pattern = pattern.to_string();
    if pattern.ends_with('/') {
        pattern.push_str("**");
    }
    let branch = branch(place)?;
    Some(branch.is_some_and(|b| matches_glob(pattern.as_bytes(), b.as_bytes(), false)))
}

/// The branch of `HEAD`, `Some(None)` if it is detached, `None` if it is written in a way
/// that rush does not follow.
fn branch(place: &Place) -> Option<Option<String>> {
    let head = place.git_dir.join("HEAD");
    if head.is_symlink() {
        return None;
    }
    let text = std::fs::read_to_string(head).ok()?;
    let text = text.trim_end();
    let Some(name) = text.strip_prefix("ref:") else {
        let is_id = matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit());
        return is_id.then_some(None);
    };
    let name = name.trim_start();
    let branch = name.strip_prefix("refs/heads/")?;
    if !is_ref_name(name) {
        return None;
    }
    // a branch that is a name for another one
    let file = place.common_dir.join(name);
    if file.is_symlink() || std::fs::read(&file).is_ok_and(|b| b.starts_with(b"ref:")) {
        return None;
    }
    Some(Some(branch.to_string()))
}

#[derive(PartialEq)]
enum Token {
    Byte(u8),
    /// `?`
    One,
    /// `*`: not over a `/`.
    Star,
    /// `**/`: no folder or many.
    Dirs,
    /// `**` at the end: anything.
    Rest,
}

/// The patterns of git for paths, without classes and escapes.
fn matches_glob(pattern: &[u8], text: &[u8], any_case: bool) -> bool {
    let mut tokens = Vec::with_capacity(pattern.len());
    let mut i = 0;
    while i < pattern.len() {
        let stars = pattern[i..].iter().take_while(|b| **b == b'*').count();
        tokens.push(match pattern[i] {
            // two stars go over a `/` only if nothing else shares their part of the path
            b'*' if stars > 1 && (i == 0 || pattern[i - 1] == b'/') => {
                match pattern.get(i + stars) {
                    None => Token::Rest,
                    Some(b'/') => {
                        i += 1;
                        Token::Dirs
                    }
                    Some(_) => Token::Star,
                }
            }
            b'*' => Token::Star,
            b'?' => Token::One,
            byte => Token::Byte(byte),
        });
        i += stars.max(1);
    }

    let same = |a: u8, b: u8| a == b || (any_case && a.eq_ignore_ascii_case(&b));
    // `at[n]`: the tokens so far can match the first `n` bytes
    let mut at = vec![false; text.len() + 1];
    at[0] = true;
    for token in tokens {
        let mut next = vec![false; text.len() + 1];
        let mut before = false;
        for n in 0..=text.len() {
            let last = n.checked_sub(1).map(|p| text[p]);
            next[n] = match token {
                Token::Byte(b) => last.is_some_and(|c| at[n - 1] && same(b, c)),
                Token::One => last.is_some_and(|c| at[n - 1] && c != b'/'),
                Token::Star => at[n] || last.is_some_and(|c| next[n - 1] && c != b'/'),
                Token::Dirs => at[n] || (before && last == Some(b'/')),
                Token::Rest => before || at[n],
            };
            before |= at[n];
        }
        at = next;
    }
    at[text.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stars_go_over_a_slash_only_alone() {
        let is =
            |pattern: &str, text: &str| matches_glob(pattern.as_bytes(), text.as_bytes(), false);
        for (pattern, text) in [
            ("a/**/b", "a/b"),
            ("a/**/b", "a/x/y/b"),
            ("**/b", "b"),
            ("**/b", "x/b"),
            ("a/**", "a/x/y"),
            ("a/***", "a/x/y"),
            ("a**b", "aXb"),
            ("**b", "ab"),
            ("*/b", "x/b"),
            ("?", "x"),
            ("", ""),
        ] {
            assert!(is(pattern, text), "{pattern} {text}");
        }
        for (pattern, text) in [
            ("a/**", "a"),
            ("a**b", "a/b"),
            ("a**/b", "a/x/b"),
            ("**b", "a/b"),
            ("a/*", "a/x/y"),
            ("*/b", "x/y/b"),
            ("**/b", "xb"),
            ("a?b", "a/b"),
            ("", "x"),
        ] {
            assert!(!is(pattern, text), "{pattern} {text}");
        }
        assert!(matches_glob(b"Ab/*", b"aB/x", true));
    }

    #[test]
    fn a_resolved_path_keeps_its_letters() {
        let tmp = std::env::temp_dir().join(format!("rush-include-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Folder")).unwrap();
        std::os::unix::fs::symlink("Folder", tmp.join("link")).unwrap();
        let base = tmp.canonicalize().unwrap();
        assert_eq!(real_path(&tmp.join("link/./")), Some(base.join("Folder")));
        assert_eq!(
            real_path(&tmp.join("Folder/../link")),
            Some(base.join("Folder"))
        );
        assert_eq!(real_path(&tmp.join("no-such-folder")), None);
        assert_eq!(real_path(Path::new("relative")), None);
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
