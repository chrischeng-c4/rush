//! Word expansion: parameters, command substitution, arithmetic, field splitting, globbing.

use crate::arith;
use crate::ast::*;
use crate::builtins;
use crate::pattern;
use crate::shell::{flow_status, Flow, Kind, Launch, Mode, Shell};
use crate::sys::{self, Io};
use crate::tools;
use crate::zsh;

/// One field of a word: its text, and its pattern if it has one.
pub type Field = (String, Option<String>);

#[derive(PartialEq, Clone, Copy)]
enum Target {
    /// Produce fields: split unquoted expansions and keep glob patterns.
    Fields,
    /// Produce one string.
    Str,
    /// Produce one pattern string: quoted text is escaped.
    Pattern,
}

struct Fb {
    target: Target,
    done: Vec<(String, Option<String>)>,
    text: String,
    /// Pattern form of `text`. It exists only after an unquoted glob character.
    pat: Option<String>,
    present: bool,
    /// The last field ended at IFS white space.
    brk: bool,
    /// zsh rules (see `Opts::zsh`).
    zsh: bool,
    /// The text that arrives now is the output of a command substitution.
    sub: bool,
}

impl Fb {
    fn new(target: Target) -> Fb {
        Fb {
            target,
            done: Vec::new(),
            text: String::new(),
            pat: None,
            present: false,
            brk: false,
            zsh: false,
            sub: false,
        }
    }

    fn quoted(&mut self, s: &str) {
        self.present = true;
        self.brk = false;
        match self.target {
            Target::Pattern => pattern::escape_into(s, &mut self.text),
            _ => {
                self.text.push_str(s);
                if let Some(p) = &mut self.pat {
                    pattern::escape_into(s, p);
                }
            }
        }
    }

    /// Unquoted text: glob characters are active, a backslash is an ordinary character.
    fn lit(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.present = true;
        self.brk = false;
        if self.target == Target::Fields {
            if self.pat.is_none() && pattern::has_glob(s) {
                self.pat = Some(pattern::escape(&self.text));
            }
            if let Some(p) = &mut self.pat {
                for c in s.chars() {
                    if c == '\\' {
                        p.push('\\');
                    }
                    p.push(c);
                }
            }
        }
        self.text.push_str(s);
    }

    fn finish(&mut self, force: bool) {
        if self.present || !self.text.is_empty() || force {
            let t = std::mem::take(&mut self.text);
            let p = self.pat.take();
            self.done.push((t, p));
        }
        self.present = false;
    }

    /// Text from an expansion. In zsh it is never a pattern.
    fn piece(&mut self, s: &str) {
        if !self.zsh {
            self.lit(s);
        } else if !s.is_empty() {
            self.quoted(s);
        }
    }

    /// The result of an unquoted expansion: split it at IFS characters.
    fn split(&mut self, v: &str, ifs: &str) {
        if self.zsh && !self.sub {
            // zsh does not split the value of a parameter
            self.piece(v);
            return;
        }
        if self.target != Target::Fields || ifs.is_empty() || !v.chars().any(|c| ifs.contains(c)) {
            self.piece(v);
            return;
        }
        let mut start = 0;
        for (i, c) in v.char_indices() {
            if !ifs.contains(c) {
                continue;
            }
            if start < i {
                self.piece(&v[start..i]);
            }
            start = i + c.len_utf8();
            if c == ' ' || c == '\t' || c == '\n' {
                if self.present || !self.text.is_empty() {
                    self.finish(false);
                    self.brk = true;
                }
            } else if self.brk && !self.present && self.text.is_empty() {
                self.brk = false;
            } else {
                self.finish(true);
                self.brk = false;
            }
        }
        if start < v.len() {
            self.piece(&v[start..]);
        }
    }
}

fn pure_word(w: &[Part]) -> bool {
    w.iter().all(|p| match p {
        Part::Lit(_) | Part::Quoted(_) | Part::Tilde(_) => true,
        Part::DQ(inner) => pure_word(inner),
        Part::CmdSub(_) | Part::Arith(_) => false,
        Part::Param(pe) => match &pe.op {
            ParamOp::Plain | ParamOp::Length => true,
            ParamOp::Default { word, .. } | ParamOp::Alt { word, .. } => pure_word(word),
            ParamOp::TrimPrefix { word, .. } | ParamOp::TrimSuffix { word, .. } => pure_word(word),
            ParamOp::Replace { pat, rep, .. } => pure_word(pat) && pure_word(rep),
            ParamOp::Assign { .. } | ParamOp::Error { .. } | ParamOp::Substr { .. } => false,
        },
    })
}

const CAPTURE_BUILTINS: &[&str] = &["echo", "printf", "pwd", "true", "false", ":", "test", "["];

fn trim_newlines(mut bytes: Vec<u8>) -> String {
    while bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

impl Shell {
    fn ifs(&self) -> String {
        match self.vars.get("IFS") {
            Some(v) => v.val.clone(),
            None => " \t\n".to_string(),
        }
    }

    pub fn expand_word(&mut self, w: &Word, out: &mut Vec<String>) -> Result<(), Flow> {
        match w.as_slice() {
            [Part::Lit(s)] if !pattern::word_has_glob(s) => {
                out.push(s.clone());
                return Ok(());
            }
            [Part::Quoted(s)] => {
                out.push(s.clone());
                return Ok(());
            }
            _ => {}
        }
        let mut fields = Vec::new();
        self.fields(w, &mut fields)?;
        match self.glob_fields(fields) {
            Ok(names) => {
                out.extend(names);
                Ok(())
            }
            Err(word) => {
                self.no_match(&word);
                Err(Flow::Abort(1))
            }
        }
    }

    /// The fields of a word, with no pathname expansion yet.
    pub fn fields(&mut self, w: &Word, out: &mut Vec<Field>) -> Result<(), Flow> {
        match w.as_slice() {
            [Part::Lit(s)] if !pattern::word_has_glob(s) => {
                out.push((s.clone(), None));
                return Ok(());
            }
            [Part::Quoted(s)] => {
                out.push((s.clone(), None));
                return Ok(());
            }
            _ => {}
        }
        let mut fb = Fb::new(Target::Fields);
        fb.zsh = self.opts.zsh;
        self.walk(w, false, false, &mut fb)?;
        fb.finish(false);
        out.append(&mut fb.done);
        Ok(())
    }

    /// Pathname expansion. `Err`: the word that has no match, which zsh does not accept.
    pub fn glob_fields(&mut self, fields: Vec<Field>) -> Result<Vec<String>, String> {
        let mut out = Vec::with_capacity(fields.len());
        for (text, pat) in fields {
            match pat {
                Some(p) if !self.opts.noglob => {
                    let m = self.matches(&p);
                    if !m.is_empty() {
                        out.extend(m);
                    } else if self.opts.zsh {
                        return Err(text);
                    } else {
                        out.push(text);
                    }
                }
                _ => out.push(text),
            }
        }
        Ok(out)
    }

    /// The files that match a pattern, in the order of the shell.
    fn matches(&self, pat: &str) -> Vec<String> {
        let get = |name: &str| self.get_var(name);
        let read = pattern::Read {
            as_found: self.opts.zsh,
            bytes: self.opts.zsh && zsh::c_ctype(&get),
        };
        let mut names = pattern::glob(pat, read);
        if self.opts.zsh {
            zsh::sort_glob(&mut names, &get);
        }
        names
    }

    pub fn no_match(&self, word: &str) {
        let message = format!("no matches found: {word}");
        zsh::err(None, &message, &message);
    }

    /// True if a pattern with no match in the words of this command stops the command
    /// list in zsh.
    pub fn glob_stops(&self, command: &str) -> bool {
        self.funcs.contains_key(command)
            // the `grep` of the snapshot is a function
            || (command == "grep" && self.opts.grep_fn.is_some())
            || (command != "command" && zsh::BUILTINS.contains(&command))
    }

    /// Expand to one string, with no field splitting and no pathname expansion.
    pub fn expand_str(&mut self, w: &Word) -> Result<String, Flow> {
        match w.as_slice() {
            [] => return Ok(String::new()),
            [Part::Lit(s)] | [Part::Quoted(s)] => return Ok(s.clone()),
            _ => {}
        }
        let mut fb = Fb::new(Target::Str);
        fb.zsh = self.opts.zsh;
        self.walk(w, false, false, &mut fb)?;
        Ok(fb.text)
    }

    /// Expand to a pattern string: quoted characters are escaped.
    pub fn expand_pattern(&mut self, w: &Word) -> Result<String, Flow> {
        let mut fb = Fb::new(Target::Pattern);
        fb.zsh = self.opts.zsh;
        self.walk(w, false, false, &mut fb)?;
        Ok(fb.text)
    }

    fn walk(
        &mut self,
        parts: &[Part],
        quoted: bool,
        split_lit: bool,
        fb: &mut Fb,
    ) -> Result<(), Flow> {
        for p in parts {
            match p {
                Part::Lit(s) => {
                    if quoted {
                        fb.quoted(s);
                    } else if split_lit {
                        let ifs = self.ifs();
                        fb.split(s, &ifs);
                    } else {
                        fb.lit(s);
                    }
                }
                Part::Quoted(s) => fb.quoted(s),
                Part::DQ(inner) => {
                    let only_at = matches!(inner.as_slice(), [Part::Param(pe)] if pe.name == "@" && matches!(pe.op, ParamOp::Plain));
                    if !(only_at && self.positional.is_empty()) {
                        fb.present = true;
                    }
                    self.walk(inner, true, false, fb)?;
                }
                Part::Param(pe) => self.param(pe, quoted, fb)?,
                Part::CmdSub(prog) => {
                    let v = self.cmdsub(prog)?;
                    fb.sub = true;
                    self.emit(&v, quoted, fb);
                    fb.sub = false;
                }
                Part::Arith(inner) => {
                    let mut e = Fb::new(Target::Str);
                    self.walk(inner, true, false, &mut e)?;
                    let s = self.arithmetic(&e.text)?;
                    self.emit(&s, quoted, fb);
                }
                Part::Tilde(user) => {
                    let v = self.tilde(user);
                    fb.quoted(&v);
                }
            }
        }
        Ok(())
    }

    /// The value of `$(( text ))`.
    fn arithmetic(&mut self, text: &str) -> Result<String, Flow> {
        let message = match arith::eval(text, self) {
            Ok(v) => return Ok(v.to_string()),
            Err(m) => m,
        };
        if !self.opts.zsh {
            sys::err(&message);
            return Err(Flow::Abort(1));
        }
        // zsh has fractions and its own messages: it reads the expression again
        let vars: Vec<(String, String)> = text
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter_map(|n| self.vars.get(n).map(|v| (n.to_string(), v.val.clone())))
            .collect();
        let script = format!("print -r -- $(({text}))");
        self.zsh_value(&script, &vars).ok_or(Flow::Abort(1))
    }

    fn emit(&mut self, v: &str, quoted: bool, fb: &mut Fb) {
        if quoted {
            fb.quoted(v);
        } else if fb.target == Target::Fields {
            let ifs = self.ifs();
            fb.split(v, &ifs);
        } else {
            fb.piece(v);
        }
    }

    fn tilde(&self, user: &str) -> String {
        if user.is_empty() {
            return match self.vars.get("HOME") {
                Some(h) => h.val.clone(),
                None => "~".into(),
            };
        }
        let c = sys::cstr(user);
        unsafe {
            let pw = libc::getpwnam(c.as_ptr());
            if !pw.is_null() && !(*pw).pw_dir.is_null() {
                return std::ffi::CStr::from_ptr((*pw).pw_dir)
                    .to_string_lossy()
                    .into_owned();
            }
        }
        format!("~{user}")
    }

    pub fn get_param(&self, name: &str) -> Option<String> {
        let b = name.as_bytes();
        if b.len() == 1 {
            match b[0] {
                b'?' => return Some(self.last_status.to_string()),
                b'#' => return Some(self.positional.len().to_string()),
                b'$' => return Some(self.pid.to_string()),
                b'!' => {
                    return if self.last_bg > 0 {
                        Some(self.last_bg.to_string())
                    } else {
                        None
                    }
                }
                b'0' => return Some(self.arg0.clone()),
                b'-' => {
                    let mut s = String::new();
                    if self.opts.errexit {
                        s.push('e');
                    }
                    if self.opts.noglob {
                        s.push('f');
                    }
                    if self.interactive {
                        s.push('i');
                    }
                    if self.opts.nounset {
                        s.push('u');
                    }
                    if self.opts.xtrace {
                        s.push('x');
                    }
                    return Some(s);
                }
                b'@' | b'*' => {
                    if self.positional.is_empty() {
                        return None;
                    }
                    let sep = if b[0] == b'*' {
                        match self.vars.get("IFS") {
                            Some(v) => v
                                .val
                                .chars()
                                .next()
                                .map(|c| c.to_string())
                                .unwrap_or_default(),
                            None => " ".to_string(),
                        }
                    } else {
                        " ".to_string()
                    };
                    return Some(self.positional.join(&sep));
                }
                _ => {}
            }
        }
        if b[0].is_ascii_digit() {
            let n: usize = name.parse().ok()?;
            return self.positional.get(n.wrapping_sub(1)).cloned();
        }
        self.vars.get(name).map(|v| v.val.clone())
    }

    fn param(&mut self, pe: &ParamExp, quoted: bool, fb: &mut Fb) -> Result<(), Flow> {
        let name = pe.name.as_str();
        let is_list = name == "@" || name == "*";
        if let ParamOp::Plain = pe.op {
            if is_list {
                if quoted && name == "@" && fb.target == Target::Fields {
                    let n = self.positional.len();
                    for i in 0..n {
                        if i > 0 {
                            fb.finish(true);
                        }
                        let a = self.positional[i].clone();
                        fb.quoted(&a);
                    }
                    return Ok(());
                }
                if !quoted && fb.target == Target::Fields {
                    let ifs = self.ifs();
                    let n = self.positional.len();
                    for i in 0..n {
                        if i > 0 {
                            fb.finish(false);
                        }
                        let a = self.positional[i].clone();
                        fb.split(&a, &ifs);
                    }
                    return Ok(());
                }
                let v = self.get_param(name).unwrap_or_default();
                self.emit(&v, quoted, fb);
                return Ok(());
            }
            // the common case: a plain variable
            let b0 = name.as_bytes()[0];
            if b0 == b'_' || b0.is_ascii_alphabetic() {
                if let Some(v) = self.vars.get(name) {
                    if quoted {
                        fb.quoted(&v.val);
                    } else if fb.target == Target::Fields {
                        let val = v.val.clone();
                        let ifs = self.ifs();
                        fb.split(&val, &ifs);
                    } else {
                        fb.piece(&v.val);
                    }
                    return Ok(());
                }
            }
        }
        let val = self.get_param(name);
        let unset_err = |sh: &Shell| -> Result<(), Flow> {
            if sh.opts.nounset && !is_list {
                let m = format!("{name}: parameter not set");
                zsh::err(None, &m, &m);
                return Err(Flow::Abort(1));
            }
            Ok(())
        };
        let is_null = |colon: bool, v: &Option<String>| match v {
            None => true,
            Some(s) => colon && s.is_empty(),
        };
        match &pe.op {
            ParamOp::Plain => {
                if val.is_none() {
                    unset_err(self)?;
                }
                let v = val.unwrap_or_default();
                self.emit(&v, quoted, fb);
            }
            ParamOp::Length => {
                let n = if is_list {
                    self.positional.len()
                } else {
                    if val.is_none() {
                        unset_err(self)?;
                    }
                    let v = val.unwrap_or_default();
                    if self.opts.zsh && zsh::c_ctype(&|name| self.get_var(name)) {
                        v.len()
                    } else {
                        v.chars().count()
                    }
                };
                fb.quoted(&n.to_string());
            }
            ParamOp::Default { colon, word } => {
                if is_null(*colon, &val) {
                    self.walk(word, quoted, !quoted, fb)?;
                } else {
                    let v = val.unwrap_or_default();
                    self.emit(&v, quoted, fb);
                }
            }
            ParamOp::Assign { colon, word } => {
                if is_null(*colon, &val) {
                    let v = self.expand_str(word)?;
                    if !crate::parser::is_name(name) {
                        sys::err(&format!("{name}: cannot assign in this way"));
                        return Err(Flow::Abort(1));
                    }
                    self.set_var(name, v.clone())?;
                    self.emit(&v, quoted, fb);
                } else {
                    let v = val.unwrap_or_default();
                    self.emit(&v, quoted, fb);
                }
            }
            ParamOp::Error { colon, word } => {
                if is_null(*colon, &val) {
                    let mut m = self.expand_str(word)?;
                    if m.is_empty() {
                        m = if self.opts.zsh {
                            "parameter not set".into()
                        } else {
                            "parameter null or not set".into()
                        };
                    }
                    let m = format!("{name}: {m}");
                    zsh::err(None, &m, &m);
                    return Err(Flow::Abort(1));
                }
                let v = val.unwrap_or_default();
                self.emit(&v, quoted, fb);
            }
            ParamOp::Alt { colon, word } => {
                if !is_null(*colon, &val) {
                    self.walk(word, quoted, !quoted, fb)?;
                }
            }
            ParamOp::TrimPrefix { long, word } => {
                if val.is_none() {
                    unset_err(self)?;
                }
                let v = val.unwrap_or_default();
                let pat = self.expand_pattern(word)?;
                let r = trim(&v, &pat, true, *long);
                self.emit(&r, quoted, fb);
            }
            ParamOp::TrimSuffix { long, word } => {
                if val.is_none() {
                    unset_err(self)?;
                }
                let v = val.unwrap_or_default();
                let pat = self.expand_pattern(word)?;
                let r = trim(&v, &pat, false, *long);
                self.emit(&r, quoted, fb);
            }
            ParamOp::Replace { all, pat, rep } => {
                if val.is_none() {
                    unset_err(self)?;
                }
                let v = val.unwrap_or_default();
                let pat = self.expand_pattern(pat)?;
                let rep = self.expand_str(rep)?;
                let r = replace(&v, &pat, &rep, *all);
                self.emit(&r, quoted, fb);
            }
            ParamOp::Substr { off, len } => {
                if val.is_none() {
                    unset_err(self)?;
                }
                let v = val.unwrap_or_default();
                let chars: Vec<char> = v.chars().collect();
                let n = chars.len() as i64;
                let off_s = self.expand_str(off)?;
                let ev = |sh: &mut Shell, e: &str| -> Result<i64, Flow> {
                    arith::eval(e, sh).map_err(|m| {
                        sys::err(&m);
                        Flow::Abort(1)
                    })
                };
                let mut o = ev(self, &off_s)?;
                if o < 0 {
                    o += n;
                    if o < 0 {
                        o = n;
                    }
                }
                let o = o.min(n);
                let end = match len {
                    None => n,
                    Some(l) => {
                        let ls = self.expand_str(l)?;
                        let l = ev(self, &ls)?;
                        if l < 0 {
                            if self.opts.zsh && n + l < o {
                                let m = format!("substring expression: {} < {o}", n + l);
                                zsh::err(None, &m, &m);
                                return Err(Flow::Abort(1));
                            }
                            (n + l).max(o)
                        } else {
                            (o + l).min(n)
                        }
                    }
                };
                let r: String = chars[o as usize..end as usize].iter().collect();
                self.emit(&r, quoted, fb);
            }
        }
        Ok(())
    }

    // ---------- command substitution ----------

    fn read_capture(&mut self, r: i32) -> String {
        let bytes = sys::read_all(r);
        sys::close(r);
        self.internal_fds.retain(|f| *f != r);
        trim_newlines(bytes)
    }

    /// The words of a command whose expansion has no effect. `None`: a pattern has no
    /// match.
    fn pure_argv(&mut self, sc: &SimpleCmd) -> Result<Option<Vec<String>>, Flow> {
        let mut fields = Vec::with_capacity(sc.words.len());
        for w in &sc.words {
            self.fields(w, &mut fields)?;
        }
        Ok(self.glob_fields(fields).ok())
    }

    fn cmdsub_fast(&mut self, prog: &Program) -> Result<Option<String>, Flow> {
        let item = match prog.items.as_slice() {
            [item] if !item.bg => item,
            _ => return Ok(None),
        };
        let ao = &item.andor;
        if !ao.rest.is_empty() || ao.first.negate || ao.first.cmds.len() != 1 {
            return Ok(None);
        }
        let cmd = &ao.first.cmds[0];
        let sc = match cmd {
            Command::Simple(sc) => sc,
            _ => return Ok(None),
        };
        // $(< file)
        if sc.words.is_empty() && sc.assigns.is_empty() && sc.redirs.len() == 1 {
            let r = &sc.redirs[0];
            if r.op == RedirOp::In && r.fd.is_none() && pure_word(&r.word) {
                let path = self.expand_str(&r.word)?;
                let fd = sys::open(&path, libc::O_RDONLY | libc::O_CLOEXEC, 0);
                if fd < 0 {
                    zsh::file_err(None, &path, sys::errno());
                    self.last_status = 1;
                    return Ok(Some(String::new()));
                }
                let bytes = sys::read_all(fd);
                sys::close(fd);
                self.last_status = 0;
                return Ok(Some(trim_newlines(bytes)));
            }
            return Ok(None);
        }
        if self.opts.nounset || self.opts.xtrace || sc.words.is_empty() {
            return Ok(None);
        }
        if !sc.words.iter().all(|w| pure_word(w))
            || !sc.assigns.iter().all(|(_, w)| pure_word(w))
            || !sc
                .redirs
                .iter()
                .all(|r| pure_word(&r.word) && r.op != RedirOp::HereDoc)
        {
            return Ok(None);
        }
        let name = match sc.words[0].as_slice() {
            [Part::Lit(s)] if !pattern::word_has_glob(s) => s.as_str(),
            _ => return Ok(None),
        };
        if self.funcs.contains_key(name) || (self.interactive && self.aliases.contains_key(name)) {
            return Ok(None);
        }
        if name == "grep" && self.opts.grep_fn.is_some() {
            // `run_simple` looks at the input first (`agent::grep_stdin`)
            return Ok(None);
        }
        let plain = sc.assigns.is_empty() && sc.redirs.is_empty();
        if builtins::is_builtin(name) {
            if !plain || !CAPTURE_BUILTINS.contains(&name) {
                return Ok(None);
            }
            // a pattern with no match ends the substitution only: a process of its own
            let argv = match self.pure_argv(sc)? {
                Some(argv) => argv,
                None => return Ok(None),
            };
            // zsh writes to the descriptor, not to the buffer
            if self.opts.zsh && builtins::needs_zsh(&argv[0], &argv[1..]) {
                return Ok(None);
            }
            let mut io = Io::capture();
            let st = flow_status(builtins::run(self, &argv[0], &argv[1..], &mut io));
            self.last_status = st;
            return Ok(Some(trim_newlines(io.buf)));
        }
        if self.classify(cmd) == Kind::Tool && plain {
            let argv = match self.pure_argv(sc)? {
                Some(argv) => argv,
                None => return Ok(None),
            };
            if self.opts.guard {
                if let Some(reason) = crate::guard::deny_argv(&argv) {
                    crate::agent::blocked(&reason);
                }
            }
            let mut io = Io::capture();
            if let Some(st) = tools::run_with_guard(&argv[0], &argv[1..], &mut io, self.opts.guard)
            {
                self.last_status = st;
                return Ok(Some(trim_newlines(io.buf)));
            }
        }
        // one external command: start it directly, with no intermediate shell process
        let (r, w) = match sys::pipe_cloexec() {
            Some(p) => p,
            None => return Ok(None),
        };
        let saved1 = sys::dup_cloexec(1);
        sys::dup2(w, 1);
        sys::close(w);
        self.internal_fds.push(r);
        if saved1 >= 0 {
            self.internal_fds.push(saved1);
        }
        let tools_on = self.opts.tools;
        self.opts.tools = false;
        self.nojob += 1;
        let launched = self.run_simple(sc, Mode::NoWait);
        self.nojob -= 1;
        self.opts.tools = tools_on;
        if saved1 >= 0 {
            sys::dup2(saved1, 1);
            sys::close(saved1);
            self.internal_fds.retain(|f| *f != saved1);
        } else {
            sys::close(1);
        }
        let out = self.read_capture(r);
        let st = match launched {
            Ok(Launch::Pid(p)) => self.wait_pid(p),
            Ok(Launch::Done(s)) => s,
            Err(f) => return Err(f),
        };
        self.last_status = st;
        Ok(Some(out))
    }

    pub fn cmdsub(&mut self, prog: &Program) -> Result<String, Flow> {
        if prog.items.is_empty() {
            self.cmdsub_ran = true;
            self.last_status = 0;
            return Ok(String::new());
        }
        if let Some(out) = self.cmdsub_fast(prog)? {
            self.cmdsub_ran = true;
            return Ok(out);
        }
        let (r, w) = match sys::pipe_cloexec() {
            Some(p) => p,
            None => {
                sys::err(&format!("pipe: {}", sys::strerror(sys::errno())));
                return Err(Flow::Abort(1));
            }
        };
        self.internal_fds.push(r);
        let pid = self.fork();
        if pid == 0 {
            sys::dup2(w, 1);
            sys::close(w);
            let st = flow_status(self.run_program_tail(prog));
            self.child_exit(st);
        }
        sys::close(w);
        let out = self.read_capture(r);
        let st = if pid > 0 { self.wait_pid(pid) } else { 1 };
        self.last_status = st;
        self.cmdsub_ran = true;
        Ok(out)
    }
}

fn has_meta(pat: &str) -> bool {
    pat.bytes().any(|c| matches!(c, b'*' | b'?' | b'[' | b'\\'))
}

/// Remove the shortest or longest prefix or suffix that matches `pat`.
fn trim(v: &str, pat: &str, prefix: bool, long: bool) -> String {
    if !has_meta(pat) {
        let r = if prefix {
            v.strip_prefix(pat)
        } else {
            v.strip_suffix(pat)
        };
        return r.unwrap_or(v).to_string();
    }
    let chars: Vec<char> = v.chars().collect();
    let p = pattern::Pat::new(pat);
    let n = chars.len();
    if prefix {
        let hit = if long {
            (0..=n).rev().find(|i| p.matches(&chars[..*i]))
        } else {
            (0..=n).find(|i| p.matches(&chars[..*i]))
        };
        match hit {
            Some(i) => chars[i..].iter().collect(),
            None => v.to_string(),
        }
    } else {
        let hit = if long {
            (0..=n).find(|i| p.matches(&chars[*i..]))
        } else {
            (0..=n).rev().find(|i| p.matches(&chars[*i..]))
        };
        match hit {
            Some(i) => chars[..i].iter().collect(),
            None => v.to_string(),
        }
    }
}

fn replace(v: &str, pat: &str, rep: &str, all: bool) -> String {
    if pat.is_empty() {
        return v.to_string();
    }
    let chars: Vec<char> = v.chars().collect();
    let p = pattern::Pat::new(pat);
    let n = chars.len();
    let mut out = String::with_capacity(v.len());
    let mut i = 0;
    let mut done = false;
    while i < n {
        if !done {
            if let Some(j) = (i + 1..=n).rev().find(|j| p.matches(&chars[i..*j])) {
                out.push_str(rep);
                i = j;
                if !all {
                    done = true;
                }
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}
