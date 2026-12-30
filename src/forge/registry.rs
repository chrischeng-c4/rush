//! 指令表的查詢，以及 guard 與補全使用的登記。

use super::spec::Command;

/// 出現在指令路徑之前、會取下一個字的全域參數。
const VALUE_FLAGS: &[&str] = &["-R", "--repo", "--hostname"];

fn paths(command: &Command) -> impl Iterator<Item = &'static [&'static str]> + '_ {
    std::iter::once(command.path).chain(command.aliases.iter().copied())
}

/// `words` 開頭是哪個指令；回傳指令和路徑用掉的字數。
pub fn find<'a>(tables: &[&'a [Command]], words: &[String]) -> Option<(&'a Command, usize)> {
    tables.iter().flat_map(|t| t.iter()).find_map(|command| {
        paths(command)
            .find(|path| {
                words.len() >= path.len() && words.iter().zip(path.iter()).all(|(w, p)| w == p)
            })
            .map(|path| (command, path.len()))
    })
}

/// 登記為破壞性的指令回傳理由。`words` 是程式名之後的字，`None` 是執行前無法得知的字。
/// 路徑之間的參數略過，寧可多擋。
pub fn destructive(tables: &[&[Command]], words: &[Option<String>]) -> Option<&'static str> {
    let mut named = Vec::new();
    let mut i = 0;
    while let Some(word) = words.get(i) {
        match word.as_deref() {
            Some("--") => break,
            Some(w) if VALUE_FLAGS.contains(&w) => i += 1,
            Some(w) if w.starts_with('-') => {}
            Some(w) => named.push(w.to_string()),
            // An unknown word ends the path: nothing after it can be matched.
            None => break,
        }
        i += 1;
    }
    find(tables, &named).and_then(|(command, _)| command.destructive)
}

/// 已輸入 `before` 之後，`word` 可以補成指令表中的哪些子指令或參數。
pub fn complete(tables: &[&[Command]], before: &[String], word: &str) -> Vec<String> {
    let commands = tables.iter().flat_map(|t| t.iter());
    let mut out: Vec<String> = if word.starts_with('-') {
        find(tables, before)
            .map(|(command, _)| {
                command
                    .flags
                    .iter()
                    .map(|f| format!("--{}", f.long))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        commands
            .filter(|c| {
                c.path.len() > before.len() && before.iter().zip(c.path).all(|(w, p)| w == p)
            })
            .map(|c| c.path[before.len()].to_string())
            .collect()
    };
    out.retain(|candidate| candidate.starts_with(word));
    out.sort();
    out.dedup();
    out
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
