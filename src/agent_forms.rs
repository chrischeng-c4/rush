//! A tool request, or its outer shell, whose form rush does not know (issue 287). Another
//! shell gets the whole text, so the guard looks at all of it. Claude Code can change the
//! form at any time, so what it writes around the command must not stop normal commands.
//! See docs/issues/037-guard-unknown-forms.md.

use crate::agent::{read_file, same_file, verdict_elsewhere, Dialect};
use crate::ast::*;
use crate::guard::{self, literal, Unread, Verdict};
use crate::{parser, raw};
use std::path::Path;

/// Why the guard does not let the shell of `dialect` run the text. `reason`: why rush does
/// not run it.
pub(crate) fn deny(text: &str, dialect: Dialect, reason: &str) -> Option<String> {
    let parse = |text: &str| match dialect {
        Dialect::Zsh => parser::parse_zsh(text),
        _ => parser::parse(text),
    };
    let prog = match parse(text) {
        Ok(prog) => prog,
        Err(e) => return guard::deny_unparsed(&without_probe(text), &e.msg),
    };
    let mut parts = Parts {
        parse: &parse,
        exe: std::env::current_exe().ok().map(raw::os_string),
        put_in: false,
        commands: Vec::new(),
        requests: Vec::new(),
        snapshot: None,
    };
    let mut around = prog.clone();
    parts.list(&mut around);
    let snapshot = (parts.snapshot.take()).and_then(|file| read_file(&file, false));
    let look = || judge(text, dialect, reason, &parse, prog, around, &mut parts);
    match snapshot {
        Some((data, _)) => guard::with_snapshot(&raw::string(data), look),
        None => look(),
    }
}

/// `around` is the text without its known parts.
fn judge(
    text: &str,
    dialect: Dialect,
    reason: &str,
    parse: &dyn Fn(&str) -> Result<Program, parser::ParseError>,
    mut whole: Program,
    around: Program,
    parts: &mut Parts,
) -> Option<String> {
    let (commands, requests) = (
        std::mem::take(&mut parts.commands),
        std::mem::take(&mut parts.requests),
    );
    parts.put_in = true;
    parts.list(&mut whole);
    // for `diskutil`, the text that counts is that of the commands, not the known parts
    if !commands.is_empty() || !requests.is_empty() {
        let inner: Vec<&str> = commands
            .iter()
            .chain(&requests)
            .map(String::as_str)
            .collect();
        whole.diskutil_text = Some(inner.join("\n").into());
    }
    // the text of each part alone, for the rules that can only search it
    let mut rest = text.to_string();
    for part in commands.iter().chain(&requests) {
        rest = without_part(&rest, part);
    }
    let rest = without_probe(&rest);
    for command in &commands {
        if let Err(e) = parse(command) {
            let denied = guard::deny_unparsed(command, &e.msg);
            if denied.is_some() {
                return denied;
            }
        }
    }
    // a file that it reads is only judged here
    let around_it = guard::check(&around);
    let verdict = match &around_it {
        Verdict::Deny(_) | Verdict::Runtime(_) => around_it,
        _ => {
            // the command runs where a `cd` before it leads, if that is certain
            let named = ["CDPATH", "cdpath", "PWD="]
                .iter()
                .any(|n| rest.contains(n));
            let cds = if named {
                Vec::new()
            } else {
                take_cds(&mut whole)
            };
            verdict_elsewhere(&whole, &cds, guard::check(&whole))
        }
    };
    match verdict {
        Verdict::Allow => None,
        Verdict::Deny(why) => Some(why),
        Verdict::Runtime(what) => Some(format!(
            "{what}, and {} runs this command ({reason}), so the guard cannot check it then; only literal paths below the current directory can be deleted then (a new version of Claude Code may need a newer rush)",
            dialect.name()
        )),
        Verdict::Opaque => {
            let unread = |prog: &Program, text: &str| {
                (guard::check(prog) != Verdict::Allow)
                    .then(|| {
                        guard::deny_unread(text, Unread::Name).or_else(|| guard::deny_names(text))
                    })
                    .flatten()
            };
            unread(&around, &rest)
                .or_else(|| commands.iter().find_map(|c| unread(&parse(c).ok()?, c)))
        }
    }
}

/// Takes the known parts out of a list: the command of an `eval`, the request that the
/// prefix gets, and the snapshot.
struct Parts<'a> {
    parse: &'a dyn Fn(&str) -> Result<Program, parser::ParseError>,
    exe: Option<String>,
    /// The commands are put in the place of their `eval`.
    put_in: bool,
    commands: Vec<String>,
    requests: Vec<String>,
    /// The file of the snapshot.
    snapshot: Option<String>,
}

impl Parts<'_> {
    fn list(&mut self, prog: &mut Program) {
        for item in &mut prog.items {
            let rest = item.andor.rest.iter_mut().map(|(_, p)| p);
            for pipeline in std::iter::once(&mut item.andor.first).chain(rest) {
                pipeline.cmds.iter_mut().for_each(|c| self.command(c));
            }
        }
    }

    fn command(&mut self, command: &mut Command) {
        match command {
            Command::Simple(sc) => {
                if let Some(put_in) = self.simple(sc) {
                    let redirs = std::mem::take(&mut sc.redirs);
                    *command = Command::Compound(Compound::Brace(put_in), redirs);
                }
            }
            // what a function has is judged as it is
            Command::FuncDef(..) => {}
            Command::Compound(compound, _) => match compound {
                Compound::Brace(p) | Compound::Subshell(p) => self.list(p),
                Compound::If { conds, els } => {
                    for (cond, body) in conds {
                        self.list(cond);
                        self.list(body);
                    }
                    if let Some(els) = els {
                        self.list(els);
                    }
                }
                Compound::While { cond, body, .. } => {
                    self.list(cond);
                    self.list(body);
                }
                Compound::For { body, .. } => self.list(body),
                Compound::Case { arms, .. } => arms.iter_mut().for_each(|(_, b)| self.list(b)),
                Compound::Cond { .. } => {}
            },
        }
    }

    /// The list to put in the place of the command, if there is one.
    fn simple(&mut self, sc: &mut SimpleCmd) -> Option<Program> {
        if !sc.assigns.is_empty() {
            return None;
        }
        let words: Vec<String> = sc.words.iter().map(literal).collect::<Option<_>>()?;
        let mut words = words.iter().map(String::as_str).collect::<Vec<_>>();
        if words.first() == Some(&"builtin") {
            words.remove(0);
        }
        let nothing = vec![vec![Part::Lit("true".into())]];
        match words.as_slice() {
            ["eval", args @ ..] => {
                let args = args.strip_prefix(&["--"]).unwrap_or(args);
                let text = args.join(" ");
                let parsed = (self.parse)(&text).ok().filter(|_| self.put_in);
                self.commands.push(text);
                sc.words = nothing;
                parsed
            }
            ["source" | ".", file] => {
                let plain = |c: char| c.is_ascii_alphanumeric() || "/_.-+@%,".contains(c);
                let fixed = file.starts_with('/') && file.chars().all(plain);
                let path = Path::new(file);
                // a command behind another file starts where it is, if the file has no `cd`
                let snapshot = fixed && guard::is_claude_snapshot(path);
                if snapshot {
                    self.snapshot = Some(file.to_string());
                }
                if snapshot || fixed && self.put_in && guard::stays_in_directory(path) {
                    sc.words = nothing;
                }
                None
            }
            [program, request] if program.ends_with("/rush-agent") => {
                self.request(program, request).then(|| sc.words = nothing);
                None
            }
            [program, "--agent-prefix", request] => {
                self.request(program, request).then(|| sc.words = nothing);
                None
            }
            _ => None,
        }
    }

    /// `rush-agent` of this rush looks at the request itself.
    fn request(&mut self, program: &str, request: &str) -> bool {
        let this = program.starts_with('/')
            && (self.exe.as_ref()).is_some_and(|exe| same_file(program, exe));
        if this {
            self.requests.push(request.to_string());
        }
        this
    }
}

/// Takes each `cd` to a fixed path out of the first `&&` list. What is judged from where
/// they lead is judged from the current directory too, so it does not matter if one of them
/// runs. But the second one starts where the first one leads only if nothing can skip that.
fn take_cds(prog: &mut Program) -> Vec<String> {
    let mut cds = Vec::new();
    let Some(list) = prog.items.first_mut().map(|item| &mut item.andor) else {
        return cds;
    };
    let rest = list.rest.iter_mut().map(|(and, p)| (*and, p));
    for (and, pipeline) in std::iter::once((true, &mut list.first)).chain(rest) {
        if !and && !cds.is_empty() {
            break;
        }
        let [Command::Simple(sc)] = pipeline.cmds.as_mut_slice() else {
            continue;
        };
        let words: Option<Vec<String>> = sc.words.iter().map(literal).collect();
        let Some([cd, to]) = words.as_deref() else {
            continue;
        };
        let plain = and && sc.assigns.is_empty() && sc.redirs.is_empty() && !pipeline.negate;
        if cd == "cd" && !to.contains('\'') && plain {
            cds.push(format!("cd '{to}'"));
            sc.words = vec![vec![Part::Lit("true".into())]];
        }
    }
    cds
}

/// `text` without one place that has `part` in quotes.
fn without_part(text: &str, part: &str) -> String {
    if part.is_empty() {
        return text.to_string();
    }
    [r#"'"'"'"#, r"'\''"]
        .iter()
        .map(|quote| format!("'{}'", part.replace('\'', quote)))
        .find(|quoted| text.contains(quoted.as_str()))
        .map_or_else(
            || text.replacen(part, "", 1),
            |quoted| text.replacen(&quoted, "''", 1),
        )
}

/// `text` without the name of the program that Claude Code tests with `test -x` and
/// `rm -f`. That is no removal, and the rules that only search the text see an `rm`.
fn without_probe(text: &str) -> String {
    const DIR: &str = "/rm-guard/";
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(DIR) {
        let (before, after) = rest.split_at(at + DIR.len());
        out.push_str(before);
        rest = after;
        let id = rest.bytes().take_while(u8::is_ascii_alphanumeric).count();
        let Some(end) = rest[id..].strip_prefix("/rm") else {
            continue;
        };
        let word = out.rfind([' ', '\n']).map_or(0, |k| k + 1);
        let tested = [" -x ", " -r "].iter().any(|t| out[..word].ends_with(t));
        let end_of_word = end.strip_prefix('\'').unwrap_or(end);
        if tested && end_of_word.starts_with([' ', ';'])
            || end_of_word.starts_with(" -f >/dev/null")
        {
            out.push_str(&rest[..id]);
            rest = end;
        }
    }
    out.push_str(rest);
    out
}
