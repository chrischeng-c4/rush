//! 依 cobra／pflag 的規則解析參數。

use super::spec::Command;

#[derive(Debug, Default, PartialEq)]
pub struct Matches {
    pub positionals: Vec<String>,
    /// (參數的長名稱, 值)，依出現順序；布林參數的值是 `true` 或 `false`。
    pub set: Vec<(&'static str, String)>,
}

impl Matches {
    /// 最後一次給的值。
    pub fn get(&self, _long: &str) -> Option<&str> {
        None
    }

    /// 全部的值，依出現順序。
    pub fn all(&self, _long: &str) -> Vec<&str> {
        Vec::new()
    }

    /// 布林參數是否開啟。
    pub fn flag(&self, _long: &str) -> bool {
        false
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Run(Matches),
    Help,
    /// 和原版相同的錯誤訊息（不含用法說明）。
    Error(String),
}

/// `args` 是指令路徑之後的字。
pub fn parse(_command: &Command, _args: &[String]) -> Outcome {
    Outcome::Error("not implemented".into())
}

#[cfg(test)]
mod tests {
    use super::super::spec::Flag;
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
