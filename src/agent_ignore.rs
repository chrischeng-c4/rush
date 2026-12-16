//! The lines of `.gitignore` files, as the ugrep of `grep --ignore-files` reads them.
//!
//! Measured with the ugrep of Claude Code. It is not the same as git:
//! - A line with no `/` (but at its end) is about a name, in the folder and below it.
//! - A line that starts with `/` is about a path below the folder of the file.
//! - Another line with a `/`, also one that starts with `**/`, is about the whole path
//!   as ugrep prints it, with no `./` at its start.
//! - The last line that matches decides. The lines of a folder come after the lines of
//!   the folders above. A `!` line takes a name back even from `--exclude`,
//!   `--exclude-dir` and the folders that the function excludes.
//!
//! A line with another form than these sends the search to zsh.

use crate::agent_grep::Zsh;

/// The line is about this.
enum About {
    Name,
    /// The path after this many bytes: the folder of the `.gitignore`.
    Below(usize),
    Path,
}

enum Part {
    /// `**`: no folder, one folder or more.
    Folders,
    Glob(Vec<Token>),
}

enum Token {
    Char(char),
    /// `?`
    One,
    /// `*`
    Any,
    Set(bool, Vec<(char, char)>),
}

struct Rule {
    taken_back: bool,
    folders_only: bool,
    about: About,
    parts: Vec<Part>,
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    Ignored,
    TakenBack,
}

/// The lines of the `.gitignore` files of a folder and of the folders above it.
#[derive(Default)]
pub struct Rules(Vec<Rule>);

fn glob(part: &str) -> Option<Part> {
    if part == "**" {
        return Some(Part::Folders);
    }
    if part == "." || part == ".." || part.contains("**") {
        return None;
    }
    let mut tokens = Vec::new();
    let mut chars = part.chars();
    while let Some(c) = chars.next() {
        tokens.push(match c {
            '*' => Token::Any,
            '?' => Token::One,
            '[' => {
                let mut set: Vec<char> = Vec::new();
                loop {
                    match chars.next()? {
                        ']' if !set.is_empty() => break,
                        '[' | ']' => return None,
                        c => set.push(c),
                    }
                }
                let negated = matches!(set[0], '!' | '^');
                let set = &set[usize::from(negated)..];
                if set.is_empty() {
                    return None;
                }
                let mut ranges = Vec::new();
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == '-' {
                        ranges.push((set[i], set[i + 2]));
                        i += 3;
                    } else {
                        ranges.push((set[i], set[i]));
                        i += 1;
                    }
                }
                Token::Set(negated, ranges)
            }
            '{' | '}' | ']' | '\\' => return None,
            c => Token::Char(c),
        });
    }
    Some(Part::Glob(tokens))
}

/// One line. `Ok(None)`: the line says nothing.
fn rule(line: &str, prefix: usize) -> Result<Option<Rule>, Zsh> {
    const FORM: Zsh = "a line of a `.gitignore' that rush does not read";
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    let (taken_back, mut line) = match line.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    // `\#` and `\!` are the characters themselves
    if line.starts_with("\\#") || line.starts_with("\\!") {
        line = &line[1..];
    }
    let folders_only = line.ends_with('/');
    if folders_only {
        line = &line[..line.len() - 1];
    }
    let about = if let Some(rest) = line.strip_prefix('/') {
        line = rest;
        About::Below(prefix)
    } else if line.contains('/') {
        About::Path
    } else {
        About::Name
    };
    if line.is_empty() {
        return Ok(None);
    }
    let parts = line
        .split('/')
        .map(glob)
        .collect::<Option<Vec<Part>>>()
        .ok_or(FORM)?;
    Ok(Some(Rule {
        taken_back,
        folders_only,
        about,
        parts,
    }))
}

fn matches_name(tokens: &[Token], name: &str) -> bool {
    let name: Vec<char> = name.chars().collect();
    let (mut t, mut n) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while n < name.len() {
        let step = match tokens.get(t) {
            Some(Token::Any) => {
                back = Some((t, n));
                t += 1;
                continue;
            }
            Some(Token::Char(c)) => *c == name[n],
            Some(Token::One) => true,
            Some(Token::Set(negated, ranges)) => {
                ranges.iter().any(|(a, b)| (*a..=*b).contains(&name[n])) != *negated
            }
            None => false,
        };
        if step {
            t += 1;
            n += 1;
        } else if let Some((bt, bn)) = back {
            back = Some((bt, bn + 1));
            t = bt + 1;
            n = bn + 1;
        } else {
            return false;
        }
    }
    tokens[t..].iter().all(|x| matches!(x, Token::Any))
}

fn matches_path(parts: &[Part], path: &[&str]) -> bool {
    match parts.first() {
        None => path.is_empty(),
        // at the end: everything inside
        Some(Part::Folders) if parts.len() == 1 => !path.is_empty(),
        Some(Part::Folders) => (0..=path.len()).any(|k| matches_path(&parts[1..], &path[k..])),
        Some(Part::Glob(t)) => {
            path.first().is_some_and(|p| matches_name(t, p))
                && matches_path(&parts[1..], &path[1..])
        }
    }
}

impl Rules {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Forget the lines of the folders that the walk has left.
    pub fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }

    /// Adds the lines of the `.gitignore` of a folder. `prefix`: the start of the shown
    /// paths of the folder.
    pub fn read(&mut self, dir: &str, prefix: &str) -> Result<(), Zsh> {
        const CANNOT: Zsh = "a `.gitignore' that rush cannot read";
        let path = format!("{dir}/.gitignore");
        let meta = std::fs::symlink_metadata(&path).map_err(|_| CANNOT)?;
        if meta.is_dir() {
            return Ok(());
        }
        if !meta.is_file() || meta.len() >= 1 << 20 {
            return Err(CANNOT);
        }
        let data = std::fs::read(&path).map_err(|_| CANNOT)?;
        let text = std::str::from_utf8(&data).map_err(|_| CANNOT)?;
        for line in text.strip_prefix('\u{feff}').unwrap_or(text).split('\n') {
            let line = line.trim_matches(|c: char| c.is_ascii_whitespace());
            self.0.extend(rule(line, prefix.len())?);
        }
        Ok(())
    }

    /// What the lines say about an entry of a folder.
    pub fn decide(&self, name: &str, shown: &str, is_dir: bool) -> Option<Decision> {
        let mut path = shown;
        while let Some(rest) = path.strip_prefix("./") {
            path = rest;
        }
        let split =
            |p: &str, parts: &[Part]| matches_path(parts, &p.split('/').collect::<Vec<_>>());
        let found = self.0.iter().rev().find(|r| {
            (!r.folders_only || is_dir)
                && match r.about {
                    About::Name => {
                        matches!(&r.parts[..], [Part::Folders])
                            || matches!(&r.parts[..], [Part::Glob(t)] if matches_name(t, name))
                    }
                    About::Below(prefix) => split(&shown[prefix..], &r.parts),
                    About::Path => split(path, &r.parts),
                }
        })?;
        Some(if found.taken_back {
            Decision::TakenBack
        } else {
            Decision::Ignored
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rush-unit-ignore-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn glob_and_rule_parsing_and_matching() {
        assert!(matches!(glob("**"), Some(Part::Folders)));
        assert!(glob(".").is_none());
        assert!(glob("..").is_none());
        assert!(glob("a**b").is_none());
        assert!(glob("[").is_none());
        assert!(glob("[]").is_none());
        assert!(glob("[!]").is_none());
        assert!(glob("[a[b]").is_none());
        assert!(glob("a{b}").is_none());
        assert!(glob("a]b").is_none());
        assert!(glob("a\\b").is_none());

        assert!(rule("", 0).unwrap().is_none());
        assert!(rule("# comment", 0).unwrap().is_none());
        assert!(rule("/", 0).unwrap().is_none());
        assert!(rule("a\\b", 0).is_err());

        let r_hash = rule("\\#note", 0).unwrap().unwrap();
        assert!(!r_hash.taken_back);
        assert!(matches!(r_hash.about, About::Name));
        let r_bang = rule("!\\!keep", 0).unwrap().unwrap();
        assert!(r_bang.taken_back);

        // Character ranges, negation, `?`, `*` backtracking
        let Some(Part::Glob(toks)) = glob("a*[0-9]?[!x-z]z") else {
            panic!("expected glob");
        };
        assert!(matches_name(&toks, "a_foo_5_az"));
        assert!(!matches_name(&toks, "a_foo_5_yz"));
        assert!(!matches_name(&toks, "b5az"));
        let Some(Part::Glob(neg_caret)) = glob("[^a-c]*") else {
            panic!("expected glob");
        };
        assert!(matches_name(&neg_caret, "d123"));
        assert!(!matches_name(&neg_caret, "b123"));
        let Some(Part::Glob(exact)) = glob("abc") else {
            panic!("expected glob");
        };
        assert!(matches_name(&exact, "abc"));
        assert!(!matches_name(&exact, "abcd"));

        // Path matching with `**`
        let p_end = vec![Part::Glob(vec![Token::Char('a')]), Part::Folders];
        assert!(matches_path(&p_end, &["a", "b", "c"]));
        assert!(!matches_path(&p_end, &["a"]));
        let p_mid = vec![
            Part::Glob(vec![Token::Char('a')]),
            Part::Folders,
            Part::Glob(vec![Token::Char('z')]),
        ];
        assert!(matches_path(&p_mid, &["a", "z"]));
        assert!(matches_path(&p_mid, &["a", "x", "y", "z"]));
        assert!(!matches_path(&p_mid, &["a", "x"]));
    }

    #[test]
    fn rules_read_decide_and_truncate() {
        let dir = tmp_dir("rules");
        let gi = dir.join(".gitignore");
        std::fs::write(
            &gi,
            "\u{feff}# header\n\
             *.log\n\
             !keep.log\n\
             build/\n\
             /root_only.txt\n\
             sub/**/gen.rs\n\
             **\n\
             !important.txt\n",
        )
        .unwrap();

        let mut rules = Rules::default();
        assert_eq!(rules.len(), 0);
        rules.read(dir.to_str().unwrap(), "").unwrap();
        let base_len = rules.len();
        assert!(base_len >= 6);

        assert_eq!(
            rules.decide("important.txt", "./important.txt", false),
            Some(Decision::TakenBack)
        );
        assert_eq!(
            rules.decide("anything.txt", "anything.txt", false),
            Some(Decision::Ignored)
        );

        // Test anchored & path rules without trailing `**`
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            sub.join(".gitignore"),
            "*.tmp\n!ok.tmp\nonlydir/\n/here.txt\na/b/*.c\n",
        )
        .unwrap();
        let mut r2 = Rules::default();
        r2.read(sub.to_str().unwrap(), "sub/").unwrap();
        let n_sub = r2.len();
        assert_eq!(
            r2.decide("x.tmp", "sub/x.tmp", false),
            Some(Decision::Ignored)
        );
        assert_eq!(
            r2.decide("ok.tmp", "sub/ok.tmp", false),
            Some(Decision::TakenBack)
        );
        assert_eq!(r2.decide("onlydir", "sub/onlydir", false), None);
        assert_eq!(
            r2.decide("onlydir", "sub/onlydir", true),
            Some(Decision::Ignored)
        );
        assert_eq!(
            r2.decide("here.txt", "sub/here.txt", false),
            Some(Decision::Ignored)
        );
        assert_eq!(r2.decide("here.txt", "sub/deep/here.txt", false), None);
        assert_eq!(
            r2.decide("f.c", "./a/b/f.c", false),
            Some(Decision::Ignored)
        );
        r2.truncate(0);
        assert_eq!(r2.len(), 0);
        assert!(n_sub > 0);

        // `.gitignore` as a directory is skipped silently
        let d_gi = dir.join("dir_gi");
        std::fs::create_dir_all(d_gi.join(".gitignore")).unwrap();
        r2.read(d_gi.to_str().unwrap(), "").unwrap();

        // `.gitignore` as a symlink or non-UTF8 returns Err
        let s_gi = dir.join("sym_gi");
        std::fs::create_dir_all(&s_gi).unwrap();
        symlink(&gi, s_gi.join(".gitignore")).unwrap();
        assert!(r2.read(s_gi.to_str().unwrap(), "").is_err());

        let bad_utf8 = dir.join("bad_utf8");
        std::fs::create_dir_all(&bad_utf8).unwrap();
        std::fs::write(bad_utf8.join(".gitignore"), [0xffu8, 0xfe]).unwrap();
        assert!(r2.read(bad_utf8.to_str().unwrap(), "").is_err());
        // Wave V: single-char bracket class `[ab]` in `glob`
        assert!(glob("[ab]c").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
