//! Issue 288: which requests of bash rush takes over.
//!
//! A request that only reads is checked by the list of forms that differ
//! (`check_request_cmd` and the others in `agent`). A request that can delete, or can do
//! something else that the guard looks at, is also taken over only if all of it is written
//! in the forms below, which were compared with bash: a list of what differs has no end,
//! and there a difference changes which files are removed.

use crate::ast::*;
use crate::guard::literal;
use std::collections::HashSet;

/// Commands that only read and print, and builtins that change the shell.
const READS: &[&str] = &[
    ":", "[", "test", "true", "false", "echo", "printf", "pwd", "cd", "export", "readonly",
    "local", "set", "shift", "exit", "return", "break", "continue", "unset", "umask", "wait",
    "cat", "ls", "head", "tail", "wc", "grep", "egrep", "fgrep", "cut", "tr", "date", "basename",
    "dirname", "sleep", "which", "type", "uname", "id", "whoami", "seq", "od",
];

/// Commands that run code of their arguments or of a file, or set variables from input.
const RUNS_OR_READS_CODE: &[&str] = &[
    "eval",
    ".",
    "source",
    "trap",
    "read",
    "mapfile",
    "readarray",
    "declare",
    "typeset",
    "getopts",
    "readonly",
    "alias",
    "unalias",
    "exec",
    "command",
    "builtin",
    "let",
    "enable",
    "hash",
];

/// Names to which bash gives a value itself, or whose assignment it does not keep.
const OF_BASH: &[&str] = &[
    "_",
    "PWD",
    "OLDPWD",
    "SHLVL",
    "RANDOM",
    "SECONDS",
    "LINENO",
    "OPTIND",
    "OPTARG",
    "OPTERR",
    "UID",
    "EUID",
    "PPID",
    "GROUPS",
    "DIRSTACK",
    "FUNCNAME",
    "PIPESTATUS",
    "REPLY",
    "histchars",
    "auto_resume",
    "SHELLOPTS",
];

fn of_bash(name: &str) -> bool {
    name.starts_with("BASH") || OF_BASH.contains(&name)
}

/// The programs of a request: its preamble and its command.
pub fn taken_over(programs: &[&Program]) -> bool {
    let mut all = All::default();
    programs.iter().for_each(|p| all.program(p));
    let only_reads = all.commands.iter().all(|sc| all.reads(sc));
    only_reads || all.compared()
}

/// Every simple command, loop and redirection of a request.
#[derive(Default)]
struct All<'a> {
    commands: Vec<&'a SimpleCmd>,
    redirs: Vec<&'a Redirect>,
    loops: Vec<(&'a str, Option<&'a [Word]>)>,
    functions: HashSet<&'a str>,
    /// `case`, `[[`, or a part that runs in a subshell: a subshell, a pipeline, `&`.
    /// A command that is refused there lets the request go on, with another status.
    other: bool,
}

impl<'a> All<'a> {
    fn program(&mut self, prog: &'a Program) {
        for item in &prog.items {
            let pipelines =
                std::iter::once(&item.andor.first).chain(item.andor.rest.iter().map(|(_, p)| p));
            self.other |= item.bg;
            for pipeline in pipelines {
                self.other |= pipeline.cmds.len() > 1;
                pipeline.cmds.iter().for_each(|cmd| self.command(cmd));
            }
        }
    }

    fn command(&mut self, cmd: &'a Command) {
        match cmd {
            Command::Simple(sc) => {
                self.commands.push(sc);
                sc.assigns.iter().for_each(|(_, w)| self.word(w));
                sc.words.iter().for_each(|w| self.word(w));
                sc.redirs.iter().for_each(|r| self.redirect(r));
            }
            Command::Compound(compound, redirs) => {
                redirs.iter().for_each(|r| self.redirect(r));
                match compound {
                    Compound::Brace(p) => self.program(p),
                    Compound::Subshell(p) => {
                        self.other = true;
                        self.program(p);
                    }
                    Compound::If { conds, els } => {
                        for (cond, body) in conds {
                            self.program(cond);
                            self.program(body);
                        }
                        if let Some(els) = els {
                            self.program(els);
                        }
                    }
                    Compound::While { cond, body, .. } => {
                        self.program(cond);
                        self.program(body);
                    }
                    Compound::For {
                        var, words, body, ..
                    } => {
                        self.loops.push((var, words.as_deref()));
                        words.iter().flatten().for_each(|w| self.word(w));
                        self.program(body);
                    }
                    Compound::Case { word, arms, .. } => {
                        self.other = true;
                        self.word(word);
                        for (patterns, body) in arms {
                            patterns.iter().for_each(|w| self.word(w));
                            self.program(body);
                        }
                    }
                    Compound::Cond { .. } => self.other = true,
                }
            }
            Command::FuncDef(name, body, _) => {
                self.functions.insert(name);
                self.command(body);
            }
        }
    }

    fn redirect(&mut self, r: &'a Redirect) {
        self.redirs.push(r);
        self.word(&r.word);
    }

    /// The commands of the substitutions in a word.
    fn word(&mut self, parts: &'a [Part]) {
        for part in parts {
            match part {
                Part::CmdSub(prog) => self.program(prog),
                Part::DQ(inner) | Part::Arith(inner) => self.word(inner),
                Part::Param(pe) => match &pe.op {
                    ParamOp::Default { word, .. }
                    | ParamOp::Assign { word, .. }
                    | ParamOp::Error { word, .. }
                    | ParamOp::Alt { word, .. }
                    | ParamOp::TrimPrefix { word, .. }
                    | ParamOp::TrimSuffix { word, .. } => self.word(word),
                    ParamOp::Replace { pat, rep, .. } => {
                        self.word(pat);
                        self.word(rep);
                    }
                    ParamOp::Substr { off, len } => {
                        self.word(off);
                        if let Some(len) = len {
                            self.word(len);
                        }
                    }
                    ParamOp::Plain | ParamOp::Length | ParamOp::Modify(_) => {}
                },
                Part::Lit(_) | Part::Quoted(_) | Part::Tilde(_) => {}
            }
        }
    }

    fn reads(&self, sc: &SimpleCmd) -> bool {
        // a redirection to a name that is not written here can empty any file
        let writes_fixed = sc.redirs.iter().all(|r| literal(&r.word).is_some());
        // `PATH` decides what a name runs
        let path = sc.assigns.iter().any(|(n, _)| n == "PATH");
        // `command` and `builtin` only name what follows
        let first = sc
            .words
            .iter()
            .find(|w| !matches!(literal(w).as_deref(), Some("command" | "builtin")));
        let name = match first {
            None => return writes_fixed && !path,
            Some(w) => literal(w),
        };
        writes_fixed
            && !path
            && !sc.words.iter().any(|w| starts_with_text(w, "PATH="))
            && name.is_some_and(|n| READS.contains(&&*n) || self.functions.contains(&*n))
    }

    /// True if all of the request is written in the forms that were compared.
    fn compared(&self) -> bool {
        if self.other {
            return false;
        }
        let (set, plain) = self.assigned();
        let forms = Forms { set, plain };
        self.commands.iter().all(|sc| forms.command(sc))
            && !self.loops.iter().any(|(var, _)| of_bash(var))
            && self
                .loops
                .iter()
                .all(|(_, words)| words.iter().copied().flatten().all(|w| forms.word(w, true)))
            && self.redirs.iter().all(|r| {
                !matches!(r.op, RedirOp::HereDoc | RedirOp::HereStr) && forms.word(&r.word, false)
            })
    }

    /// The names whose every value is written in the request, without `?`, `[` or other
    /// than ASCII, so that bash and rush split it and match it in the same way.
    fn assigned(&self) -> (HashSet<String>, HashSet<String>) {
        let plain = |w: &Vec<Part>| {
            text(w).is_some_and(|s| {
                s.is_ascii()
                    && !s.contains(['?', '[', '\\', '~', '{'])
                    && !s.starts_with(".*")
                    && !s.contains("/.*")
            })
        };
        let mut names = HashSet::new();
        let mut all_plain = true;
        for sc in &self.commands {
            for (name, value) in &sc.assigns {
                names.insert(name.clone());
                all_plain &= plain(value);
            }
            let name = sc.words.first().and_then(literal);
            let args = sc.words.iter().skip(1);
            match name.as_deref() {
                Some("export" | "readonly" | "local") => {
                    for w in args {
                        let n = text(w).and_then(|s| s.split_once('=').map(|(n, _)| n.to_string()));
                        names.extend(n);
                        all_plain &= plain(w);
                    }
                }
                Some("set") => all_plain &= args.into_iter().all(plain),
                Some(n) if self.functions.contains(n) => all_plain &= args.into_iter().all(plain),
                _ => {}
            }
        }
        for (var, words) in &self.loops {
            names.insert(var.to_string());
            all_plain &= words.iter().copied().flatten().all(plain);
        }
        let set = names.clone();
        // a name of the environment has a value before the request gives it one
        names.retain(|n| all_plain && std::env::var_os(n).is_none());
        if all_plain {
            // the positional parameters have no value before `set` or a call
            names.extend((1..10).map(|n| n.to_string()));
        }
        (set, names)
    }
}

struct Forms {
    /// The names that the request gives a value.
    set: HashSet<String>,
    /// Those that can be used without quotes.
    plain: HashSet<String>,
}

impl Forms {
    fn command(&self, sc: &SimpleCmd) -> bool {
        // the locale and `IFS` change how words are split and matched
        let setting = |n: &str| n == "IFS" || n == "LANG" || n.starts_with("LC_");
        // bash stops at an assignment to some of its own names
        if sc.assigns.iter().any(|(n, _)| setting(n) || of_bash(n))
            || !sc.assigns.iter().all(|(_, w)| self.word(w, false))
        {
            return false;
        }
        let Some((first, args)) = sc.words.split_first() else {
            return true;
        };
        // `[` is a name, and no pattern
        let Some(name) = literal(first).filter(|_| matches!(&first[..], [Part::Lit(_)])) else {
            return false;
        };
        if RUNS_OR_READS_CODE.contains(&&*name)
            || name == "printf" && args.iter().any(|w| starts_with_text(w, "-v"))
        {
            return false;
        }
        let changes = matches!(name.as_str(), "export" | "local" | "unset");
        args.iter().all(|w| {
            if changes && text(w).is_some_and(|s| of_bash(s.split('=').next().unwrap_or(""))) {
                return false;
            }
            let closes = name == "[" && literal(w).is_some_and(|s| s == "]");
            let sets = starts_with_text(w, "IFS=")
                || starts_with_text(w, "LANG=")
                || starts_with_text(w, "LC_");
            closes || !sets && self.word(w, true)
        })
    }

    /// True if bash and rush give a name the same value: one that the request or the
    /// environment sets, or one with a small letter, and none that bash sets itself.
    fn of_the_request(&self, name: &str) -> bool {
        name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
            && !of_bash(name)
            && (name.bytes().any(|b| b.is_ascii_lowercase())
                || self.set.contains(name)
                || std::env::var_os(name).is_some())
    }

    /// Fixed text, a parameter with no operation, and `*` among fixed ASCII text.
    /// `matches` if the word names files.
    fn word(&self, w: &[Part], matches: bool) -> bool {
        let star = matches
            && w.iter()
                .any(|p| matches!(p, Part::Lit(s) if s.contains('*')));
        if star {
            return text(w).is_some_and(|s| {
                s.is_ascii() && !s.contains("**") && !s.starts_with(".*") && !s.contains("/.*")
            }) && w.iter().all(|p| self.part(p, false, matches));
        }
        w.iter().all(|p| self.part(p, false, matches))
    }

    fn part(&self, part: &Part, quoted: bool, matches: bool) -> bool {
        match part {
            Part::Lit(s) if quoted || !matches => quoted || !s.contains('~'),
            Part::Lit(s) => !s.contains(['?', '[', ']', '{', '~']),
            Part::Quoted(_) => true,
            Part::DQ(inner) => inner.iter().all(|p| self.part(p, true, matches)),
            Part::Param(pe) => {
                let name = pe.name.as_str();
                let number = !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit());
                matches!(pe.op, ParamOp::Plain)
                    && match name {
                        "#" | "?" => true,
                        "@" => quoted,
                        // `$0` is the name of the shell
                        _ if number => name != "0" && (quoted || self.plain.contains(name)),
                        _ => self.of_the_request(name) && (quoted || self.plain.contains(name)),
                    }
            }
            Part::CmdSub(_) | Part::Arith(_) | Part::Tilde(_) => false,
        }
    }
}

/// The text of a word that expands nothing.
fn text(w: &[Part]) -> Option<String> {
    w.iter()
        .map(|p| match p {
            Part::Lit(s) | Part::Quoted(s) => Some(s.clone()),
            Part::DQ(inner) => text(inner),
            _ => None,
        })
        .collect()
}

fn starts_with_text(w: &[Part], prefix: &str) -> bool {
    matches!(w.first(), Some(Part::Lit(s) | Part::Quoted(s)) if s.starts_with(prefix))
}
