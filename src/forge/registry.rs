//! 指令表的查詢，以及 guard 與補全使用的登記。

use super::spec::Command;

/// `words` 開頭是哪個指令；回傳指令和路徑用掉的字數。
pub fn find<'a>(_tables: &[&'a [Command]], _words: &[String]) -> Option<(&'a Command, usize)> {
    None
}

/// 登記為破壞性的指令回傳理由。`words` 是程式名之後的字，`None` 是執行前無法得知的字。
pub fn destructive(_tables: &[&[Command]], _words: &[Option<String>]) -> Option<&'static str> {
    None
}

/// 已輸入 `before` 之後，`word` 可以補成指令表中的哪些子指令或參數。
pub fn complete(_tables: &[&[Command]], _before: &[String], _word: &str) -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::super::spec::Flag;
    use super::*;

    const TABLE: &[Command] = &[
        Command::new(
            &["repo", "view"],
            &[Flag::value("repo", Some('R')), Flag::bool("web", Some('w'))],
        ),
        Command {
            aliases: &[&["repo", "rm"]],
            destructive: Some("`gh repo delete' deletes a repository"),
            ..Command::new(&["repo", "delete"], &[Flag::bool("yes", None)])
        },
    ];

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    fn judged(line: &str) -> Option<&'static str> {
        let words: Vec<Option<String>> = words(line)
            .into_iter()
            .map(|w| (w != "?").then_some(w))
            .collect();
        destructive(&[TABLE], &words)
    }

    #[test]
    fn a_command_is_found_by_its_path_or_alias() {
        let (command, used) = find(&[TABLE], &words("repo delete a/b")).unwrap();
        assert_eq!((command.path, used), (&["repo", "delete"][..], 2));
        let (command, _) = find(&[TABLE], &words("repo rm")).unwrap();
        assert_eq!(command.path, ["repo", "delete"]);
        for line in ["repo", "repo list", "-R a/b repo view", ""] {
            assert!(find(&[TABLE], &words(line)).is_none(), "{line}");
        }
    }

    #[test]
    fn destructive_commands_are_reported_in_every_form() {
        for line in [
            "repo delete a/b",
            "repo rm a/b",
            "-R a/b repo delete",
            "--repo=a/b repo delete",
            "repo -R a/b delete",
            "--hostname h repo delete",
            "repo delete ?",
        ] {
            assert!(judged(line).is_some(), "{line}");
        }
        for line in ["repo view", "repo", "api repo delete", "? delete", ""] {
            assert_eq!(judged(line), None, "{line}");
        }
    }

    #[test]
    fn the_table_completes_subcommands_and_flags() {
        let got = |before: &str, word: &str| complete(&[TABLE], &words(before), word);
        assert_eq!(got("", "re"), ["repo"]);
        assert_eq!(got("repo", ""), ["delete", "view"]);
        assert_eq!(got("repo", "v"), ["view"]);
        assert_eq!(got("repo view", "--"), ["--repo", "--web"]);
        assert_eq!(got("repo view", "--w"), ["--web"]);
        assert_eq!(got("repo view x", "-"), ["--repo", "--web"]);
        assert!(got("repo view", "").is_empty());
        assert!(got("nope", "").is_empty());
    }
}
