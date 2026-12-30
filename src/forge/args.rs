//! 依 cobra／pflag 的規則解析參數。

use super::spec::{Command, Flag, Kind};

#[derive(Debug, Default, PartialEq)]
pub struct Matches {
    pub positionals: Vec<String>,
    /// (參數的長名稱, 值)，依出現順序；布林參數的值是 `true` 或 `false`。
    pub set: Vec<(&'static str, String)>,
}

impl Matches {
    /// 最後一次給的值。
    pub fn get(&self, long: &str) -> Option<&str> {
        self.set
            .iter()
            .rev()
            .find(|(name, _)| *name == long)
            .map(|(_, value)| value.as_str())
    }

    /// 全部的值，依出現順序。
    pub fn all(&self, long: &str) -> Vec<&str> {
        self.set
            .iter()
            .filter(|(name, _)| *name == long)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    /// 布林參數是否開啟。
    pub fn flag(&self, long: &str) -> bool {
        self.get(long) == Some("true")
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Run(Matches),
    Help,
    /// 和原版相同的錯誤訊息（不含用法說明）。
    Error(String),
}

/// pflag 的 `strconv.ParseBool`。
fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

fn boolean(flag: &Flag, value: &str) -> Result<String, String> {
    parse_bool(value).map(|b| b.to_string()).ok_or_else(|| {
        let name = match flag.short {
            Some(short) => format!("-{short}, --{}", flag.long),
            None => format!("--{}", flag.long),
        };
        format!(
            "invalid argument \"{value}\" for \"{name}\" flag: strconv.ParseBool: parsing \"{value}\": invalid syntax"
        )
    })
}

/// `args` 是指令路徑之後的字。
pub fn parse(command: &Command, args: &[String]) -> Outcome {
    match scan(command, args) {
        Ok(Some(matches)) => match conflict(command, &matches) {
            Some(message) => Outcome::Error(message),
            None => Outcome::Run(matches),
        },
        Ok(None) => Outcome::Help,
        Err(message) => Outcome::Error(message),
    }
}

/// `Ok(None)`：要求說明。
fn scan(command: &Command, args: &[String]) -> Result<Option<Matches>, String> {
    let mut matches = Matches::default();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            matches.positionals.extend(words.by_ref().cloned());
        } else if let Some(long) = word.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            let Some(flag) = command.flags.iter().find(|f| f.long == name) else {
                if name == "help" {
                    return Ok(None);
                }
                return Err(format!("unknown flag: --{name}"));
            };
            let value = match value {
                Some(value) if flag.kind == Kind::Bool => boolean(flag, value)?,
                Some(value) => value.to_string(),
                None if flag.kind == Kind::Bool => "true".to_string(),
                None => words
                    .next()
                    .ok_or_else(|| format!("flag needs an argument: --{name}"))?
                    .clone(),
            };
            matches.set.push((flag.long, value));
        } else if word.len() > 1 && word.starts_with('-') {
            let mut group = &word[1..];
            while let Some(short) = group.chars().next() {
                let rest = &group[short.len_utf8()..];
                let Some(flag) = command.flags.iter().find(|f| f.short == Some(short)) else {
                    if short == 'h' {
                        return Ok(None);
                    }
                    return Err(format!("unknown shorthand flag: '{short}' in -{group}"));
                };
                // pflag drops the `=` only when something follows it.
                if let Some(value) = rest.strip_prefix('=').filter(|v| !v.is_empty()) {
                    let value = if flag.kind == Kind::Bool {
                        boolean(flag, value)?
                    } else {
                        value.to_string()
                    };
                    matches.set.push((flag.long, value));
                    break;
                }
                if flag.kind == Kind::Bool {
                    matches.set.push((flag.long, "true".to_string()));
                    group = rest;
                    continue;
                }
                let value = if rest.is_empty() {
                    words
                        .next()
                        .ok_or_else(|| format!("flag needs an argument: '{short}' in -{group}"))?
                        .clone()
                } else {
                    rest.to_string()
                };
                matches.set.push((flag.long, value));
                break;
            }
        } else {
            matches.positionals.push(word.clone());
        }
    }
    Ok(Some(matches))
}

fn conflict(command: &Command, matches: &Matches) -> Option<String> {
    for group in command.exclusive {
        let mut set: Vec<&str> = group
            .iter()
            .copied()
            .filter(|name| matches.get(name).is_some())
            .collect();
        if set.len() > 1 {
            set.sort_unstable();
            return Some(format!(
                "if any flags in the group [{}] are set none of the others can be; [{}] were all set",
                group.join(" "),
                set.join(" ")
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLAGS: &[Flag] = &[
        Flag::value("repo", Some('R')),
        Flag::value("title", Some('t')),
        Flag::list("label", Some('l')),
        Flag::bool("draft", Some('d')),
        Flag::bool("merge", Some('m')),
        Flag::bool("squash", Some('s')),
        Flag::bool("silent", None),
    ];
    const CMD: Command = Command {
        exclusive: &[&["merge", "squash"]],
        ..Command::new(&["pr", "test"], FLAGS)
    };

    fn run(words: &[&str]) -> Matches {
        let words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        match parse(&CMD, &words) {
            Outcome::Run(m) => m,
            other => panic!("{words:?}: {other:?}"),
        }
    }

    fn outcome(words: &[&str]) -> Outcome {
        let words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        parse(&CMD, &words)
    }

    #[test]
    fn every_way_to_give_a_value() {
        for words in [
            &["--repo", "a/b"][..],
            &["--repo=a/b"],
            &["-R", "a/b"],
            &["-Ra/b"],
            &["-R=a/b"],
            &["-dR", "a/b"],
            &["-dRa/b"],
        ] {
            assert_eq!(run(words).get("repo"), Some("a/b"), "{words:?}");
        }
        assert_eq!(run(&["--title="]).get("title"), Some(""));
        // As pflag does: the `=` of a short flag is dropped only before a value.
        assert_eq!(run(&["-t="]).get("title"), Some("="));
        assert_eq!(run(&["-dt="]).get("title"), Some("="));
        // A value may look like a flag.
        assert_eq!(run(&["--title", "--web"]).get("title"), Some("--web"));
        assert_eq!(run(&["-t", "-d"]).get("title"), Some("-d"));
    }

    #[test]
    fn booleans_and_positionals() {
        let m = run(&["1", "-ds", "--silent=false", "2"]);
        assert!(m.flag("draft") && m.flag("squash") && !m.flag("silent"));
        assert_eq!(m.positionals, ["1", "2"]);
        for (word, on) in [("1", true), ("T", true), ("FALSE", false), ("0", false)] {
            assert_eq!(run(&[&format!("--draft={word}")]).flag("draft"), on);
        }
        assert_eq!(run(&["--", "-d", "--x"]).positionals, ["-d", "--x"]);
        // A lone `-` is a word, not a flag.
        assert_eq!(run(&["-"]).positionals, ["-"]);
    }

    #[test]
    fn repeated_flags() {
        let m = run(&["-t", "a", "-t", "b", "-l", "x,y", "--label=z"]);
        assert_eq!(m.get("title"), Some("b"));
        assert_eq!(m.all("title"), ["a", "b"]);
        assert_eq!(m.all("label"), ["x,y", "z"]);
    }

    #[test]
    fn errors_say_what_the_original_says() {
        for (words, message) in [
            (&["--nope"][..], "unknown flag: --nope"),
            (&["--nope=1"], "unknown flag: --nope"),
            (&["-dx"], "unknown shorthand flag: 'x' in -x"),
            (&["-xd"], "unknown shorthand flag: 'x' in -xd"),
            (&["--repo"], "flag needs an argument: --repo"),
            (&["-dR"], "flag needs an argument: 'R' in -R"),
            (
                &["--draft=maybe"],
                "invalid argument \"maybe\" for \"-d, --draft\" flag: strconv.ParseBool: parsing \"maybe\": invalid syntax",
            ),
            (
                &["--silent=x"],
                "invalid argument \"x\" for \"--silent\" flag: strconv.ParseBool: parsing \"x\": invalid syntax",
            ),
            (
                &["-m", "-s"],
                "if any flags in the group [merge squash] are set none of the others can be; [merge squash] were all set",
            ),
        ] {
            assert_eq!(outcome(words), Outcome::Error(message.into()), "{words:?}");
        }
    }

    #[test]
    fn help_is_asked_before_anything_runs() {
        for words in [&["--help"][..], &["-h"], &["1", "--help"], &["-dh"]] {
            assert_eq!(outcome(words), Outcome::Help, "{words:?}");
        }
        assert_eq!(run(&["--title", "--help"]).get("title"), Some("--help"));
        assert_eq!(run(&["--", "--help"]).positionals, ["--help"]);
    }
}
