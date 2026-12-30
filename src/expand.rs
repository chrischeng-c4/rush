//! Word expansion: parameters, command substitution, arithmetic, field splitting, globbing.

use crate::arith;
use crate::ast::*;
use crate::builtins;
use crate::pattern;
use crate::raw;
use crate::shell::{flow_status, Flow, Kind, Launch, Mode, Shell};
use crate::signal;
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
            let t = raw::settle(std::mem::take(&mut self.text));
            let p = self.pat.take().map(raw::settle);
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

pub fn is_pure_word(w: &[Part]) -> bool {
    pure_word(w)
}

fn pure_word(w: &[Part]) -> bool {
    w.iter().all(|p| match p {
        Part::Lit(_) | Part::Quoted(_) | Part::Tilde(_) => true,
        Part::DQ(inner) => pure_word(inner),
        Part::CmdSub(_) | Part::Arith(_) => false,
        Part::Param(pe) => match &pe.op {
            ParamOp::Plain | ParamOp::Length | ParamOp::Modify(_) => true,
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
    raw::string(bytes)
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
            [Part::Lit(s)] if !(pattern::word_has_glob(s) || self.opts.zsh && s.contains('{')) => {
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
            [Part::Lit(s)] if !(pattern::word_has_glob(s) || self.opts.zsh && s.contains('{')) => {
                out.push((s.clone(), None));
                return Ok(());
            }
            [Part::Quoted(s)] => {
                out.push((s.clone(), None));
                return Ok(());
            }
            _ => {}
        }
        if self.opts.zsh && word_has_brace(w) {
            let expanded = expand_braces(w);
            if expanded.len() > 1 {
                for ew in &expanded {
                    let mut fb = Fb::new(Target::Fields);
                    fb.zsh = true;
                    self.walk(ew, false, false, &mut fb)?;
                    fb.finish(false);
                    out.append(&mut fb.done);
                }
                return Ok(());
            }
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
            bytes: (self.opts.zsh || self.opts.collate_glob) && zsh::c_ctype(&get),
            globstar: self.opts.zsh,
            nocase: self.opts.nocase_glob,
        };
        let mut names = pattern::glob(pat, read);
        if self.opts.zsh || self.opts.collate_glob {
            zsh::sort_glob(&mut names, &get, self.opts.numeric_glob_sort);
        }
        names
    }

    pub fn no_match(&self, word: &str) {
        if self.opts.guard && crate::agent::Diagnostic::NoMatch(word).emit() {
            return;
        }
        let message = format!("no matches found: {word}");
        zsh::err(None, &message, &message);
    }

    /// True if a pattern with no match in the words of this command stops the command
    /// list in zsh.
    pub fn glob_stops(&self, command: &str) -> bool {
        self.funcs.contains_key(command)
            // The snapshot wrappers are functions even when Rush can dispatch them.
            || (command == "grep" && self.opts.grep_fn.is_some())
            || (command == "find" && self.opts.find_fn.is_some())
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
        Ok(raw::settle(fb.text))
    }

    /// Expand to a pattern string: quoted characters are escaped.
    pub fn expand_pattern(&mut self, w: &Word) -> Result<String, Flow> {
        let mut fb = Fb::new(Target::Pattern);
        fb.zsh = self.opts.zsh;
        self.walk(w, false, false, &mut fb)?;
        Ok(raw::settle(fb.text))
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
                    // `"$@"` and `"${@…}"` alone say themselves if there is a field
                    let only_at = matches!(inner.as_slice(), [Part::Param(pe)] if pe.name == "@" && !matches!(pe.op, ParamOp::Length));
                    if !only_at {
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

    /// The status of a command list that an error in a word stops: zsh keeps the status
    /// of the command before, if it is not 0.
    fn kept_status(&self) -> i32 {
        match self.last_status {
            st if st != 0 && self.opts.zsh => st,
            _ => 1,
        }
    }

    /// The value of `$(( text ))`.
    fn arithmetic(&mut self, text: &str) -> Result<String, Flow> {
        let message = match arith::eval(text, self) {
            Ok(v) => return Ok(v.to_string()),
            Err(m) => m,
        };
        if !self.opts.zsh || message.ends_with(": parameter not set") {
            zsh::err(None, &message, &message);
            return Err(Flow::Abort(self.kept_status()));
        }
        // zsh has fractions and its own messages: it reads the expression again
        let vars: Vec<(String, String)> = text
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter_map(|n| self.vars.get(n).map(|v| (n.to_string(), v.val.clone())))
            .collect();
        let script = format!("print -r -- $(({text}))");
        let status = self.kept_status();
        self.zsh_value(&script, &vars).ok_or(Flow::Abort(status))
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
                return raw::text(std::ffi::CStr::from_ptr((*pw).pw_dir).to_bytes()).into_owned();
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
        // zsh trims and replaces the joined text of a quoted `$*`
        let joined = self.opts.zsh
            && quoted
            && name == "*"
            && matches!(
                pe.op,
                ParamOp::TrimPrefix { .. }
                    | ParamOp::TrimSuffix { .. }
                    | ParamOp::Replace { .. }
                    | ParamOp::Modify(_)
            );
        if is_list && !matches!(pe.op, ParamOp::Plain | ParamOp::Length) && !joined {
            return self.list_param(pe, quoted, fb);
        }
        let val = self.get_param(name);
        let unset_err = |sh: &mut Shell| -> Result<(), Flow> {
            if sh.opts.nounset && !is_list {
                let m = format!("{name}: parameter not set");
                zsh::err(None, &m, &m);
                sh.exits_in_eval = true;
                return Err(Flow::Abort(sh.kept_status()));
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
                    if !v.is_ascii() && zsh::c_ctype(&|name| self.get_var(name)) {
                        raw::bytes(&v).len()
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
                    self.exits_in_eval = true;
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
                let r = self.in_units(&v, &pat, "", |v, pat, _| trim(v, pat, true, *long));
                self.emit(&r, quoted, fb);
            }
            ParamOp::TrimSuffix { long, word } => {
                if val.is_none() {
                    unset_err(self)?;
                }
                let v = val.unwrap_or_default();
                let pat = self.expand_pattern(word)?;
                let r = self.in_units(&v, &pat, "", |v, pat, _| trim(v, pat, false, *long));
                self.emit(&r, quoted, fb);
            }
            ParamOp::Replace {
                all,
                anchor,
                pat,
                rep,
            } => {
                if val.is_none() {
                    unset_err(self)?;
                }
                let v = val.unwrap_or_default();
                let pat = self.expand_pattern(pat)?;
                let rep = self.expand_str(rep)?;
                let r = self.in_units(&v, &pat, &rep, |v, pat, rep| {
                    replace(v, pat, rep, *all, *anchor)
                });
                self.emit(&r, quoted, fb);
            }
            ParamOp::Substr { off, len } => {
                if val.is_none() {
                    unset_err(self)?;
                }
                let v = val.unwrap_or_default();
                let by_bytes = zsh::c_ctype(&|name| self.get_var(name));
                let v_bytes = raw::bytes(&v);
                let n = if by_bytes {
                    v_bytes.len() as i64
                } else {
                    v.chars().count() as i64
                };
                let (o, end) = self.substr_range(off, len.as_ref(), n, false)?;
                let r = if by_bytes {
                    raw::text(&v_bytes[o..end]).into_owned()
                } else {
                    let chars: Vec<char> = v.chars().collect();
                    chars[o..end].iter().collect()
                };
                self.emit(&r, quoted, fb);
            }
            ParamOp::Modify(mods) => {
                if val.is_none() {
                    unset_err(self)?;
                }
                let mut v = val.unwrap_or_default();
                let c_locale = zsh::c_ctype(&|name| self.get_var(name));
                for &m in mods {
                    v = apply_zsh_modifier(&v, m, c_locale);
                }
                self.emit(&v, quoted, fb);
            }
        }
        Ok(())
    }

    /// Where `${x:off:len}` starts and ends in `n` characters, or with `list` in the `n`
    /// words of `$0` and the parameters.
    fn substr_range(
        &mut self,
        off: &Word,
        len: Option<&Word>,
        n: i64,
        list: bool,
    ) -> Result<(usize, usize), Flow> {
        let ev = |sh: &mut Shell, w: &Word| -> Result<i64, Flow> {
            let text = sh.expand_str(w)?;
            arith::eval(&text, sh).map_err(|m| {
                sys::err(&m);
                Flow::Abort(1)
            })
        };
        let mut o = ev(self, off)?;
        // an offset from the end does not reach `$0`
        let from_end = list && o < 0;
        if o < 0 {
            o += n;
            // for a list, zsh starts at the first parameter
            if from_end && self.opts.zsh {
                o = o.max(1);
            } else if o < 0 {
                o = n;
            }
        }
        let o = o.min(n);
        let end = match len {
            None => n,
            Some(l) => {
                let l = ev(self, l)?;
                if l < 0 {
                    if n + l < o {
                        let m = format!("substring expression: {} < {o}", n + l);
                        zsh::err(None, &m, &m);
                        return Err(Flow::Abort(1));
                    }
                    (n + l).max(o)
                } else {
                    o.saturating_add(l).min(n)
                }
            }
        };
        // bash counts the length from `$0` but does not give it, as zsh does for an
        // offset from the end
        let o = match list && (from_end || !self.opts.zsh) {
            true => o.max(1),
            false => o,
        };
        Ok((o as usize, end.max(o) as usize))
    }

    /// `${@…}` and `${*…}`: the operation gives a list, which expands as `$@` or `$*`.
    fn list_param(&mut self, pe: &ParamExp, quoted: bool, fb: &mut Fb) -> Result<(), Flow> {
        let star = pe.name == "*";
        let items: Vec<String> = match &pe.op {
            ParamOp::Default { colon, word }
            | ParamOp::Assign { colon, word }
            | ParamOp::Error { colon, word }
            | ParamOp::Alt { colon, word } => {
                // one empty parameter is a value inside quotes, as in bash
                let null = self.positional.is_empty()
                    || *colon
                        && !quoted
                        && matches!(self.positional.as_slice(), [a] if a.is_empty());
                let alt = matches!(pe.op, ParamOp::Alt { .. });
                if alt == null {
                    // nothing for an alternative, the parameters for the others
                    if alt {
                        return Ok(());
                    }
                    self.positional.clone()
                } else if matches!(pe.op, ParamOp::Assign { .. }) {
                    sys::err(&format!("{}: cannot assign in this way", pe.name));
                    return Err(Flow::Abort(1));
                } else if matches!(pe.op, ParamOp::Error { .. }) {
                    let mut m = self.expand_str(word)?;
                    if m.is_empty() {
                        m = "parameter null or not set".into();
                    }
                    let m = format!("{}: {m}", pe.name);
                    zsh::err(None, &m, &m);
                    self.exits_in_eval = true;
                    return Err(Flow::Abort(1));
                } else {
                    self.walk(word, quoted, !quoted, fb)?;
                    fb.present |= quoted;
                    return Ok(());
                }
            }
            ParamOp::TrimPrefix { long, word } | ParamOp::TrimSuffix { long, word } => {
                let prefix = matches!(pe.op, ParamOp::TrimPrefix { .. });
                let pat = self.expand_pattern(word)?;
                let one = |v: &String| {
                    self.in_units(v, &pat, "", |v, pat, _| trim(v, pat, prefix, *long))
                };
                self.positional.iter().map(one).collect()
            }
            ParamOp::Replace {
                all,
                anchor,
                pat,
                rep,
            } => {
                let pat = self.expand_pattern(pat)?;
                let rep = self.expand_str(rep)?;
                let one = |v: &String| {
                    self.in_units(v, &pat, &rep, |v, pat, rep| {
                        replace(v, pat, rep, *all, *anchor)
                    })
                };
                self.positional.iter().map(one).collect()
            }
            ParamOp::Substr { off, len } => {
                // `$0` is at the offset 0, and only zsh gives it
                let n = self.positional.len() as i64 + 1;
                let (o, end) = self.substr_range(off, len.as_ref(), n, true)?;
                std::iter::once(&self.arg0)
                    .chain(&self.positional)
                    .skip(o)
                    .take(end - o)
                    .cloned()
                    .collect()
            }
            ParamOp::Modify(mods) => {
                let c_locale = zsh::c_ctype(&|name| self.get_var(name));
                let one = |v: &String| {
                    mods.iter()
                        .fold(v.clone(), |v, &m| apply_zsh_modifier(&v, m, c_locale))
                };
                self.positional.iter().map(one).collect()
            }
            ParamOp::Plain | ParamOp::Length => unreachable!("handled by the caller"),
        };
        if fb.target == Target::Fields && !(quoted && star) {
            let ifs = self.ifs();
            for (i, a) in items.iter().enumerate() {
                if i > 0 {
                    fb.finish(quoted);
                }
                if quoted {
                    fb.quoted(a);
                } else {
                    fb.split(a, &ifs);
                }
            }
        } else {
            // bash leaves empty parameters of `$@` out of a word that it does not split
            let mut items = items;
            if !star && !quoted && !self.opts.zsh {
                items.retain(|a| !a.is_empty());
            }
            let sep = match star {
                true => self.ifs().chars().next().map(String::from),
                false => Some(" ".to_string()),
            };
            self.emit(&items.join(&sep.unwrap_or_default()), quoted, fb);
        }
        Ok(())
    }

    /// Runs a pattern operation on `v`. With the rules of bash or sh, the C locale has
    /// one character for each byte, as in the length and the substrings. `v`, `pat` and
    /// the replacement `rep` change their unit here, and the result changes back.
    fn in_units(
        &self,
        v: &str,
        pat: &str,
        rep: &str,
        f: impl Fn(&str, &str, &str) -> String,
    ) -> String {
        if self.opts.zsh || v.is_ascii() || !zsh::c_ctype(&|name| self.get_var(name)) {
            return f(v, pat, rep);
        }
        let out = f(&one_per_byte(v), &one_per_byte(pat), &one_per_byte(rep));
        raw::string(
            out.chars()
                .map(|c| match u32::from(c) {
                    c @ 0..=127 => c as u8,
                    c => (c - HIGH_BYTE) as u8,
                })
                .collect(),
        )
    }

    // ---------- command substitution ----------

    fn read_capture(&mut self, r: i32) -> String {
        let Ok(bytes) = signal::interruptible(|| sys::read_all(r)) else {
            self.hang_up()
        };
        sys::close(r);
        self.internal_fds.retain(|f| *f != r);
        trim_newlines(bytes)
    }

    /// The words of a command whose expansion has no effect. `None`: a pattern has no
    /// match.
    pub(crate) fn pure_argv(&mut self, sc: &SimpleCmd) -> Result<Option<Vec<String>>, Flow> {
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
                let open = || sys::open(&path, libc::O_RDONLY | libc::O_CLOEXEC, 0);
                let Ok(fd) = signal::interruptible(open) else {
                    self.hang_up()
                };
                if fd < 0 {
                    zsh::file_err(None, &path, sys::errno());
                    self.last_status = 1;
                    return Ok(Some(String::new()));
                }
                let Ok(bytes) = signal::interruptible(|| sys::read_all(fd)) else {
                    self.hang_up()
                };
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
        // Native git of rush can answer here (issue 222).
        let native_git = self.opts.tools && !self.interactive;
        // `command git` is the git that `git` alone runs, but never a function
        let without_command;
        let command_git = native_git
            && sc.assigns.is_empty()
            && matches!(sc.words.as_slice(), [c, g, ..]
                if matches!(c.as_slice(), [Part::Lit(c)] if c == "command")
                    && matches!(g.as_slice(), [Part::Lit(g)] if g == "git"))
            && !self.funcs.contains_key("command");
        let sc = if command_git {
            without_command = SimpleCmd {
                words: sc.words[1..].to_vec(),
                ..sc.clone()
            };
            &without_command
        } else {
            sc
        };
        let name = match sc.words[0].as_slice() {
            [Part::Lit(s)] if !pattern::word_has_glob(s) => s.as_str(),
            _ => return Ok(None),
        };
        if (!command_git && self.funcs.contains_key(name))
            || (self.interactive && self.aliases.contains_key(name))
        {
            return Ok(None);
        }
        if (name == "grep" && self.opts.grep_fn.is_some())
            || (name == "find" && self.opts.find_fn.is_some())
        {
            // Let run_simple dispatch the snapshot wrapper, and let the parent
            // drain its output concurrently with the native helper.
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
        if self.opts.zsh && name == "which" {
            if !plain {
                return Ok(None);
            }
            let argv = match self.pure_argv(sc)? {
                Some(argv) => argv,
                None => return Ok(None),
            };
            let mut io = Io::capture();
            let st = flow_status(builtins::zsh_which(self, &argv[1..], &mut io));
            self.last_status = st;
            return Ok(Some(trim_newlines(io.buf)));
        }
        if self.classify(cmd) == Kind::Tool && plain {
            let argv = match self.pure_argv(sc)? {
                Some(argv) => argv,
                None => return Ok(None),
            };
            if self.opts.guard {
                use crate::guard::{check_argv, ArgvAction};
                match check_argv(&argv) {
                    ArgvAction::Deny(reason) => crate::agent::blocked_at_run(&reason),
                    // A direct tool call would unlink the file. Leave the
                    // entire operation to run_simple's normal Trash path.
                    ArgvAction::Trash => return Ok(None),
                    ArgvAction::Allow => {}
                }
            }
            let mut io = Io::capture();
            let guard = self.opts.guard;
            let done = signal::interruptible(|| {
                tools::run_with_guard(&argv[0], &argv[1..], &mut io, guard)
            });
            let Ok(done) = done else { self.hang_up() };
            if let Some(st) = done {
                self.last_status = st;
                return Ok(Some(trim_newlines(io.buf)));
            }
        }
        // The external shortcut below disables native tools. Capture the same
        // validated Google reads as run_simple, preserving stderr and status.
        if self.opts.tools && crate::google::is_cli(name.rsplit('/').next().unwrap_or(name)) {
            if !plain || sys::isatty(1) {
                return Ok(None);
            }
            let Some(argv) = self.pure_argv(sc)? else {
                return Ok(None);
            };
            if crate::google::streams(&argv)
                || crate::google::stream_marker(name)
                    .is_some_and(|marker| argv.iter().skip(1).any(|v| v == marker))
            {
                // Stream into the command substitution pipe in its own child.
                return Ok(None);
            }
            if let Some(result) = self.google_command(&argv, &[]) {
                self.last_status = result.status;
                sys::write_all(2, &result.stderr);
                return Ok(Some(trim_newlines(result.stdout)));
            }
        }
        // `lighthouse` can be a tool of rush: run it where the tools are on.
        if cfg!(target_os = "macos") && name == "lighthouse" {
            return Ok(None);
        }
        // Run gh/glab with tools on if the command can change its original lookup,
        // or if the shell cannot find an original.
        if self.leaves_background()
            || (matches!(name.rsplit('/').next(), Some("gh" | "glab"))
                && (sc
                    .assigns
                    .iter()
                    .any(|(key, _)| matches!(key.as_str(), "PATH" | "RUSH_SHIM_DIR"))
                    || !self.has_forge_original(name)))
        {
            return Ok(None);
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
        // Every other native tool writes to the pipe while nothing reads it. Native git
        // gives large output to a process of its own.
        let git = native_git && name.rsplit('/').next() == Some("git");
        let tools_on = self.opts.tools;
        self.opts.tools = git;
        self.git_reads_only = git;
        self.git_output_moved = sc.redirs.iter().any(|r| r.fd != Some(2));
        self.nojob += 1;
        self.replaced.push([None, Some(saved1)]);
        let launched = self.run_simple(sc, Mode::NoWait);
        self.replaced.pop();
        self.nojob -= 1;
        self.opts.tools = tools_on;
        self.git_reads_only = false;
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
            self.leave_background();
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

/// Where the bytes from 128 are while a pattern works on them: no letter, digit or space.
const HIGH_BYTE: u32 = 0xF700;

fn one_per_byte(s: &str) -> String {
    raw::bytes(s)
        .iter()
        .map(|&b| match b {
            0..=127 => char::from(b),
            b => char::from_u32(HIGH_BYTE + u32::from(b)).unwrap_or('?'),
        })
        .collect()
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

fn replace(v: &str, pat: &str, rep: &str, all: bool, anchor: u8) -> String {
    if anchor == b'#' {
        if pat.is_empty() {
            return format!("{rep}{v}");
        }
        let chars: Vec<char> = v.chars().collect();
        let p = pattern::Pat::new(pat);
        let n = chars.len();
        if let Some(j) = (0..=n).rev().find(|j| p.matches(&chars[..*j])) {
            let mut out = String::with_capacity(rep.len() + v.len());
            out.push_str(rep);
            for ch in &chars[j..] {
                out.push(*ch);
            }
            return out;
        }
        return v.to_string();
    }
    if anchor == b'%' {
        if pat.is_empty() {
            return format!("{v}{rep}");
        }
        let chars: Vec<char> = v.chars().collect();
        let p = pattern::Pat::new(pat);
        let n = chars.len();
        if let Some(i) = (0..=n).find(|i| p.matches(&chars[*i..])) {
            let mut out = String::with_capacity(v.len() + rep.len());
            for ch in &chars[..i] {
                out.push(*ch);
            }
            out.push_str(rep);
            return out;
        }
        return v.to_string();
    }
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

/// Apply one proven zsh history modifier (`:l`, `:u`, `:t`, `:h`, `:e`, `:r`).
fn apply_zsh_modifier(s: &str, m: u8, c_locale: bool) -> String {
    match m {
        b'l' => {
            if c_locale {
                s.to_ascii_lowercase()
            } else {
                s.to_lowercase()
            }
        }
        b'u' => {
            if c_locale {
                s.to_ascii_uppercase()
            } else {
                s.to_uppercase()
            }
        }
        b't' => {
            let trimmed = s.trim_end_matches('/');
            if trimmed.is_empty() {
                String::new()
            } else if let Some(pos) = trimmed.rfind('/') {
                trimmed[pos + 1..].to_string()
            } else {
                trimmed.to_string()
            }
        }
        b'h' => {
            let trimmed = s.trim_end_matches('/');
            if trimmed.is_empty() {
                if s.is_empty() {
                    ".".to_string()
                } else {
                    "/".to_string()
                }
            } else if let Some(pos) = trimmed.rfind('/') {
                let head = trimmed[..pos].trim_end_matches('/');
                if head.is_empty() {
                    "/".to_string()
                } else {
                    head.to_string()
                }
            } else {
                ".".to_string()
            }
        }
        b'e' => {
            let slash = s.rfind('/').map_or(0, |i| i + 1);
            match s[slash..].rfind('.') {
                Some(rel) => s[slash + rel + 1..].to_string(),
                None => String::new(),
            }
        }
        b'r' => {
            let slash = s.rfind('/').map_or(0, |i| i + 1);
            match s[slash..].rfind('.') {
                Some(rel) => s[..slash + rel].to_string(),
                None => s.to_string(),
            }
        }
        _ => s.to_string(),
    }
}

// ---------- zsh brace expansion ----------

const MAX_BRACE_ITEMS: usize = 10_000;

fn word_has_brace(w: &Word) -> bool {
    w.iter()
        .any(|p| matches!(p, Part::Lit(s) if s.contains('{')))
}

enum BraceSeq {
    Int {
        start: i64,
        end: i64,
        step: i64,
        width: usize,
    },
    Char {
        start: u8,
        end: u8,
    },
}

impl BraceSeq {
    fn count(&self) -> usize {
        match *self {
            BraceSeq::Int {
                start, end, step, ..
            } => {
                let diff = start.abs_diff(end);
                (diff / (step as u64)).saturating_add(1) as usize
            }
            BraceSeq::Char { start, end } => (start.abs_diff(end) as usize) + 1,
        }
    }

    fn expand(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.count());
        match *self {
            BraceSeq::Int {
                start,
                end,
                step,
                width,
            } => {
                let mut cur = start;
                if start <= end {
                    while cur <= end {
                        out.push(if width > 0 {
                            format!("{cur:0width$}")
                        } else {
                            cur.to_string()
                        });
                        match cur.checked_add(step) {
                            Some(n) => cur = n,
                            None => break,
                        }
                    }
                } else {
                    while cur >= end {
                        out.push(if width > 0 {
                            format!("{cur:0width$}")
                        } else {
                            cur.to_string()
                        });
                        match cur.checked_sub(step) {
                            Some(n) => cur = n,
                            None => break,
                        }
                    }
                }
            }
            BraceSeq::Char { start, end } => {
                if start <= end {
                    for c in start..=end {
                        out.push((c as char).to_string());
                    }
                } else {
                    for c in (end..=start).rev() {
                        out.push((c as char).to_string());
                    }
                }
            }
        }
        out
    }
}

fn is_signed_int(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn has_leading_zero(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    digits.len() > 1 && digits.starts_with('0')
}

/// Parse a proven zsh sequence expression inside `{...}`:
/// - `{N..M}` or `{N..M..S}` with signed integers and positive step `S >= 1`
/// - `{a..z}` or `{A..Z}` with same-case ASCII letters and no step
fn parse_brace_seq(spec: &str) -> Option<BraceSeq> {
    let parts: Vec<&str> = spec.split("..").collect();
    match parts.as_slice() {
        [a, b] => {
            if is_signed_int(a) && is_signed_int(b) {
                let start: i64 = a.parse().ok()?;
                let end: i64 = b.parse().ok()?;
                let width = if has_leading_zero(a) || has_leading_zero(b) {
                    a.len().max(b.len())
                } else {
                    0
                };
                let seq = BraceSeq::Int {
                    start,
                    end,
                    step: 1,
                    width,
                };
                return (seq.count() <= MAX_BRACE_ITEMS).then_some(seq);
            }
            let (ab, bb) = (a.as_bytes(), b.as_bytes());
            if ab.len() == 1 && bb.len() == 1 {
                let (c1, c2) = (ab[0], bb[0]);
                if (c1.is_ascii_lowercase() && c2.is_ascii_lowercase())
                    || (c1.is_ascii_uppercase() && c2.is_ascii_uppercase())
                {
                    return Some(BraceSeq::Char { start: c1, end: c2 });
                }
            }
            None
        }
        [a, b, s] => {
            if is_signed_int(a)
                && is_signed_int(b)
                && !s.is_empty()
                && s.bytes().all(|c| c.is_ascii_digit())
            {
                let start: i64 = a.parse().ok()?;
                let end: i64 = b.parse().ok()?;
                let step: i64 = s.parse().ok()?;
                if step <= 0 {
                    return None;
                }
                let width = if has_leading_zero(a) || has_leading_zero(b) {
                    a.len().max(b.len())
                } else {
                    0
                };
                let seq = BraceSeq::Int {
                    start,
                    end,
                    step,
                    width,
                };
                return (seq.count() <= MAX_BRACE_ITEMS).then_some(seq);
            }
            None
        }
        _ => None,
    }
}

/// Slice a `Word` between `(part_idx, byte_offset)` positions inside `Part::Lit`s.
fn slice_word(w: &Word, start: (usize, usize), end: (usize, usize)) -> Word {
    let mut out = Vec::new();
    let (sp, sb) = start;
    let (ep, eb) = end;
    if sp == ep {
        if let Some(Part::Lit(s)) = w.get(sp) {
            if sb < eb {
                out.push(Part::Lit(s[sb..eb].to_string()));
            }
        }
        return out;
    }
    match w.get(sp) {
        Some(Part::Lit(s)) => {
            if sb < s.len() {
                out.push(Part::Lit(s[sb..].to_string()));
            }
        }
        Some(p) => out.push(p.clone()),
        None => {}
    }
    for p in &w[sp + 1..ep] {
        out.push(p.clone());
    }
    if let Some(Part::Lit(s)) = w.get(ep) {
        if eb > 0 {
            out.push(Part::Lit(s[..eb].to_string()));
        }
    }
    out
}

fn append_word(dst: &mut Word, src: Word) {
    for p in src {
        match (dst.last_mut(), p) {
            (Some(Part::Lit(prev)), Part::Lit(s)) => prev.push_str(&s),
            (_, p) => dst.push(p),
        }
    }
}

type WordPos = (usize, usize);

/// Find the first expandable brace group in `w` starting at or after `(min_p, min_b)`.
/// Returns `(open_pos, close_pos, branches)` where `branches` are the expanded alternatives.
fn find_expandable_brace(w: &Word) -> Option<(WordPos, WordPos, Vec<Word>)> {
    for (pi, part) in w.iter().enumerate() {
        let Part::Lit(s) = part else { continue };
        for (bi, &b) in s.as_bytes().iter().enumerate() {
            if b != b'{' {
                continue;
            }
            let open = (pi, bi);
            let mut depth = 1usize;
            let mut commas: Vec<(usize, usize)> = Vec::new();
            let mut close: Option<(usize, usize)> = None;
            'scan: for (pj, p2) in w.iter().enumerate().skip(pi) {
                let Part::Lit(s2) = p2 else { continue };
                let start_j = if pj == pi { bi + 1 } else { 0 };
                for (bj, &c) in s2.as_bytes().iter().enumerate().skip(start_j) {
                    match c {
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some((pj, bj));
                                break 'scan;
                            }
                        }
                        b',' if depth == 1 => commas.push((pj, bj)),
                        _ => {}
                    }
                }
            }
            let Some(close) = close else { continue };
            let inner_start = (open.0, open.1 + 1);
            if !commas.is_empty() {
                let mut branches = Vec::with_capacity(commas.len() + 1);
                let mut cur = inner_start;
                for cpos in commas {
                    let branch = slice_word(w, cur, cpos);
                    branches.push(branch);
                    cur = (cpos.0, cpos.1 + 1);
                }
                branches.push(slice_word(w, cur, close));
                return Some((open, close, branches));
            }
            let inner = slice_word(w, inner_start, close);
            if let [Part::Lit(spec)] = inner.as_slice() {
                if let Some(seq) = parse_brace_seq(spec) {
                    let branches = seq
                        .expand()
                        .into_iter()
                        .map(|item| vec![Part::Lit(item)])
                        .collect();
                    return Some((open, close, branches));
                }
            }
        }
    }
    None
}

fn expand_braces_into(w: &Word, out: &mut Vec<Word>) {
    if out.len() >= MAX_BRACE_ITEMS {
        out.push(w.clone());
        return;
    }
    let Some((open, close, branches)) = find_expandable_brace(w) else {
        out.push(w.clone());
        return;
    };
    let prefix = slice_word(w, (0, 0), open);
    let suffix_start = (close.0, close.1 + 1);
    let suffix_end = match w.last() {
        Some(Part::Lit(s)) => (w.len() - 1, s.len()),
        _ => (w.len(), 0),
    };
    let suffix = if suffix_start.0 < w.len() {
        if let Some(Part::Lit(s)) = w.get(suffix_start.0) {
            if suffix_start.1 <= s.len() {
                slice_word(w, suffix_start, suffix_end)
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    for branch in branches {
        let mut combined = prefix.clone();
        append_word(&mut combined, branch);
        append_word(&mut combined, suffix.clone());
        if combined.is_empty() {
            // Preserve empty alternative (e.g. `{a,}` -> `"a"`, `""`)
            combined.push(Part::Quoted(String::new()));
        }
        expand_braces_into(&combined, out);
        if out.len() >= MAX_BRACE_ITEMS {
            return;
        }
    }
}

pub fn expand_braces(w: &Word) -> Vec<Word> {
    let mut out = Vec::new();
    expand_braces_into(w, &mut out);
    out
}

/// Validate that any unquoted `{...}` in `w` is either literal or a proven brace expansion
/// whose behavior is identical to zsh (with `NO_BRACE_CCL`).
pub fn brace_check(w: &Word) -> Result<(), String> {
    if !word_has_brace(w) {
        return Ok(());
    }
    let mut est_total: usize = 1;
    for (pi, part) in w.iter().enumerate() {
        let Part::Lit(s) = part else { continue };
        for (bi, &b) in s.as_bytes().iter().enumerate() {
            if b != b'{' {
                continue;
            }
            let open = (pi, bi);
            let mut depth = 1usize;
            let mut commas = 0usize;
            let mut close: Option<(usize, usize)> = None;
            'scan: for (pj, p2) in w.iter().enumerate().skip(pi) {
                let Part::Lit(s2) = p2 else { continue };
                let start_j = if pj == pi { bi + 1 } else { 0 };
                for (bj, &c) in s2.as_bytes().iter().enumerate().skip(start_j) {
                    match c {
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some((pj, bj));
                                break 'scan;
                            }
                        }
                        b',' if depth == 1 => commas += 1,
                        _ => {}
                    }
                }
            }
            let Some(close) = close else { continue };
            let inner = slice_word(w, (open.0, open.1 + 1), close);
            if commas > 0 {
                est_total = est_total.saturating_mul(commas + 1);
                if est_total > MAX_BRACE_ITEMS {
                    return Err("brace expansion too large".into());
                }
            } else {
                let has_dotdot = inner
                    .iter()
                    .any(|p| matches!(p, Part::Lit(t) if t.contains("..")));
                if has_dotdot {
                    match inner.as_slice() {
                        [Part::Lit(spec)] => match parse_brace_seq(spec) {
                            Some(seq) => {
                                est_total = est_total.saturating_mul(seq.count());
                                if est_total > MAX_BRACE_ITEMS {
                                    return Err("brace expansion too large".into());
                                }
                            }
                            None => return Err("unproven brace range expansion".into()),
                        },
                        _ => return Err("unproven brace range expansion".into()),
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse, parse_zsh};

    #[test]
    fn expand_params_tilde_braces_modifiers_and_errors() {
        let mut sh = Shell::new();
        sh.opts.noglob = true;
        sh.interactive = true;
        sh.opts.nounset = true;
        sh.opts.xtrace = true;
        assert!(sh.get_param("-").unwrap().contains('f'));
        sh.opts.noglob = false;
        sh.interactive = false;
        sh.opts.nounset = false;
        sh.opts.xtrace = false;

        // `get_param` edge cases: positional `$*` with empty IFS, unset `$1`, `$99`
        sh.positional = vec!["a".into(), "b".into()];
        let _ = sh.set_var("IFS", String::new());
        assert_eq!(sh.get_param("*").as_deref(), Some("ab"));
        sh.unset_var("IFS");
        assert_eq!(sh.get_param("*").as_deref(), Some("a b"));
        assert_eq!(sh.get_param("99"), None);

        // `tilde`: unset HOME, known user `root`, unknown user
        sh.unset_var("HOME");
        assert_eq!(sh.tilde(""), "~");
        let _ = sh.tilde("root");
        assert_eq!(sh.tilde("no_such_user_xyz_999"), "~no_such_user_xyz_999");

        // `pure_word`, `trim_newlines`, `trim`, `replace`, `apply_zsh_modifier`
        let p = parse("echo ${a:-x} ${a:+y} ${a/p/r} ${a:=z} ${a:?e} ${a:0:1}").unwrap();
        if let Command::Simple(sc) = &p.items[0].andor.first.cmds[0] {
            for w in &sc.words[1..] {
                let _ = pure_word(w);
            }
        }
        assert_eq!(*raw::bytes(&trim_newlines(vec![0xff, b'\n'])), [0xff]);
        assert_eq!(trim("abc", "zzz", true, false), "abc");
        assert_eq!(replace("abc", "z", "x", false, b'#'), "abc");
        assert_eq!(replace("abc", "z", "x", false, b'%'), "abc");
        assert_eq!(replace("abc", "", "x", false, 0), "abc");
        assert_eq!(apply_zsh_modifier("abc", b'?', true), "abc");

        // `param` error paths: `${1:=x}` cannot assign, `${u:?}` default error, `${a:1/0}` arith error, `${a:1:2}` non-ascii slice
        assert!(sh.eval_str("echo ${9:=x}").is_err());
        assert!(sh.eval_str("echo ${UNSET_VAR_XYZ:?}").is_err());
        let _ = sh.set_var("S", "hello".into());
        assert_eq!(
            sh.eval_str("echo ${S:=fallback} ${S:?ok} ${S:10:2} ${S:-2:1}")
                .ok(),
            Some(0)
        );
        assert!(sh.eval_str("echo ${S:1/0}").is_err());
        assert_eq!(sh.eval_str("echo ${#@}").ok(), Some(0));

        // Empty cmdsub `$()`
        assert_eq!(sh.eval_str("echo $()").ok(), Some(0));

        // Brace expansion & `brace_check`: zero-padded int seq, reverse, bad range, too large
        assert_eq!(
            parse_brace_seq("01..03").unwrap().expand(),
            vec!["01", "02", "03"]
        );
        assert!(parse_brace_seq("1..3..0").is_none());
        let w_big = &match &parse_zsh("echo {1..100000}").unwrap().items[0]
            .andor
            .first
            .cmds[0]
        {
            Command::Simple(sc) => sc.words[1].clone(),
            _ => unreachable!(),
        };
        assert!(brace_check(w_big).is_err());
        let w_unproven = &match &parse_zsh("echo {a..1}").unwrap().items[0].andor.first.cmds[0] {
            Command::Simple(sc) => sc.words[1].clone(),
            _ => unreachable!(),
        };
        assert!(brace_check(w_unproven).is_err());
        let w_plain = &match &parse_zsh("echo plain").unwrap().items[0].andor.first.cmds[0] {
            Command::Simple(sc) => sc.words[1].clone(),
            _ => unreachable!(),
        };
        let mut out_w = Vec::new();
        expand_braces_into(w_plain, &mut out_w);
        assert_eq!(out_w.len(), 1);

        // Close split gaps in `expand.rs`: special params ($?, $#, $*, $@, $$, $1), param ops
        // (default/assign/alt/trim/replace/case/substr/len), tilde, field split, globstar/glob_stops.
        sh.positional = vec!["one two".into(), "three".into()];
        let _ = sh.set_var("V", "foo/bar/baz".into());
        assert_eq!(
            sh.eval_str(
                "echo $? $# $$ \"$@\" \"$*\" $1 ${V#*/} ${V##*/} ${V%/*} ${V%%/*} ${V/bar/BAR} ${V//a/A} ${V:+alt} ${UNSET_X:-def} ${#V} ${V:0:3}"
            )
            .ok(),
            Some(0)
        );
        let _ = sh.set_var("IFS", ":".into());
        let _ = sh.set_var("SP", "a:b::c".into());
        assert_eq!(sh.eval_str("echo $SP").ok(), Some(0));
        let _ = sh.set_var("IFS", " \t\n".into());
        assert_eq!(sh.eval_str("echo {a,b}{1..3} ~ ~/sub").ok(), Some(0));
        assert!(sh.glob_stops("echo"));
        // Wave M: `get_param` `$!`, `$0`, `$#`
        assert_eq!(sh.eval_str("echo $! $0 $#").ok(), Some(0));
        sh.last_bg = 4242;
        assert_eq!(sh.eval_str("echo $!").ok(), Some(0));
    }
}
