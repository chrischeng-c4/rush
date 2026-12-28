//! Integer arithmetic for `$(( ... ))`.

use crate::shell::Shell;

struct Arith<'a> {
    s: &'a [u8],
    i: usize,
    sh: &'a mut Shell,
    skip: u32,
    depth: u32,
}

type AR = Result<i64, String>;

pub fn eval(expr: &str, sh: &mut Shell) -> AR {
    eval_depth(expr, sh, 0)
}

fn eval_depth(expr: &str, sh: &mut Shell, depth: u32) -> AR {
    let mut a = Arith {
        s: expr.as_bytes(),
        i: 0,
        sh,
        skip: 0,
        depth,
    };
    a.ws();
    if a.i >= a.s.len() {
        return Ok(0);
    }
    let v = a.comma()?;
    a.ws();
    if a.i < a.s.len() {
        return Err(format!("arithmetic syntax error in `{expr}'"));
    }
    Ok(v)
}

impl<'a> Arith<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn looking(&self, t: &str) -> bool {
        self.s[self.i..].starts_with(t.as_bytes())
    }

    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        if self.looking(t) {
            self.i += t.len();
            true
        } else {
            false
        }
    }

    fn peek_at(&self, n: usize) -> u8 {
        self.s.get(self.i + n).copied().unwrap_or(0)
    }

    fn ident(&mut self) -> Option<String> {
        self.ws();
        let start = self.i;
        if self.i < self.s.len() && (self.s[self.i].is_ascii_alphabetic() || self.s[self.i] == b'_')
        {
            while self.i < self.s.len()
                && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_')
            {
                self.i += 1;
            }
            Some(String::from_utf8_lossy(&self.s[start..self.i]).into_owned())
        } else {
            None
        }
    }

    fn var(&mut self, name: &str) -> AR {
        let v = self.sh.get_var(name);
        if v.is_none() && self.sh.opts.zsh && self.sh.opts.nounset && self.skip == 0 {
            return Err(format!("{name}: parameter not set"));
        }
        let v = v.unwrap_or_default();
        let t = v.trim();
        if t.is_empty() {
            return Ok(0);
        }
        if let Some(n) = int_of(t, self.sh.opts.zsh) {
            return Ok(n);
        }
        if self.depth >= 8 {
            return Err(format!("{name}: expression recursion level exceeded"));
        }
        let t = t.to_string();
        eval_depth(&t, self.sh, self.depth + 1)
    }

    fn set(&mut self, name: &str, v: i64) -> Result<(), String> {
        if self.skip == 0 {
            self.sh
                .set_var(name, v.to_string())
                .map_err(|_| format!("{name}: readonly variable"))?;
        }
        Ok(())
    }

    fn comma(&mut self) -> AR {
        let mut v = self.assign()?;
        while self.eat(",") {
            v = self.assign()?;
        }
        Ok(v)
    }

    fn assign(&mut self) -> AR {
        let save = self.i;
        if let Some(name) = self.ident() {
            self.ws();
            const OPS: &[&str] = &[
                "<<=", ">>=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "=",
            ];
            for op in OPS {
                if self.looking(op) {
                    if *op == "=" && self.peek_at(1) == b'=' {
                        break;
                    }
                    self.i += op.len();
                    let rhs = self.assign()?;
                    let v = if *op == "=" {
                        rhs
                    } else {
                        let cur = self.var(&name)?;
                        self.apply(&op[..op.len() - 1], cur, rhs)?
                    };
                    self.set(&name, v)?;
                    return Ok(v);
                }
            }
        }
        self.i = save;
        self.ternary()
    }

    fn ternary(&mut self) -> AR {
        let c = self.binary(0)?;
        if self.eat("?") {
            if c != 0 {
                let a = self.assign()?;
                if !self.eat(":") {
                    return Err("arithmetic: expected `:'".into());
                }
                self.skip += 1;
                let r = self.ternary();
                self.skip -= 1;
                r?;
                Ok(a)
            } else {
                self.skip += 1;
                let r = self.assign();
                self.skip -= 1;
                r?;
                if !self.eat(":") {
                    return Err("arithmetic: expected `:'".into());
                }
                self.ternary()
            }
        } else {
            Ok(c)
        }
    }

    fn apply(&self, op: &str, l: i64, r: i64) -> AR {
        Ok(match op {
            "+" => l.wrapping_add(r),
            "-" => l.wrapping_sub(r),
            "*" => l.wrapping_mul(r),
            "/" | "%" => {
                if r == 0 {
                    if self.skip > 0 {
                        return Ok(0);
                    }
                    return Err("division by zero".into());
                }
                if op == "/" {
                    l.wrapping_div(r)
                } else {
                    l.wrapping_rem(r)
                }
            }
            "<<" => l.wrapping_shl(r as u32),
            ">>" => l.wrapping_shr(r as u32),
            "&" => l & r,
            "|" => l | r,
            "^" => l ^ r,
            "==" => (l == r) as i64,
            "!=" => (l != r) as i64,
            "<" => (l < r) as i64,
            "<=" => (l <= r) as i64,
            ">" => (l > r) as i64,
            ">=" => (l >= r) as i64,
            _ => return Err(format!("arithmetic: bad operator `{op}'")),
        })
    }

    fn op_at(&mut self, lvl: u32) -> Option<&'static str> {
        self.ws();
        let a = self.peek_at(0);
        let b = self.peek_at(1);
        let c = self.peek_at(2);
        let r = match lvl {
            0 if a == b'|' && b == b'|' => "||",
            1 if a == b'&' && b == b'&' => "&&",
            2 if a == b'|' && b != b'|' && b != b'=' => "|",
            3 if a == b'^' && b != b'=' => "^",
            4 if a == b'&' && b != b'&' && b != b'=' => "&",
            5 if a == b'=' && b == b'=' => "==",
            5 if a == b'!' && b == b'=' => "!=",
            6 if a == b'<' && b == b'=' => "<=",
            6 if a == b'>' && b == b'=' => ">=",
            6 if a == b'<' && b != b'<' => "<",
            6 if a == b'>' && b != b'>' => ">",
            7 if a == b'<' && b == b'<' && c != b'=' => "<<",
            7 if a == b'>' && b == b'>' && c != b'=' => ">>",
            8 if a == b'+' && b != b'=' => "+",
            8 if a == b'-' && b != b'=' => "-",
            9 if a == b'*' && b != b'=' && b != b'*' => "*",
            9 if a == b'/' && b != b'=' => "/",
            9 if a == b'%' && b != b'=' => "%",
            _ => return None,
        };
        self.i += r.len();
        Some(r)
    }

    fn binary(&mut self, lvl: u32) -> AR {
        if lvl == 10 {
            return self.pow();
        }
        let mut l = self.binary(lvl + 1)?;
        while let Some(op) = self.op_at(lvl) {
            match op {
                "||" => {
                    if l != 0 {
                        self.skip += 1;
                        let r = self.binary(lvl + 1);
                        self.skip -= 1;
                        r?;
                        l = 1;
                    } else {
                        l = (self.binary(lvl + 1)? != 0) as i64;
                    }
                }
                "&&" => {
                    if l == 0 {
                        self.skip += 1;
                        let r = self.binary(lvl + 1);
                        self.skip -= 1;
                        r?;
                    } else {
                        l = (self.binary(lvl + 1)? != 0) as i64;
                    }
                }
                _ => {
                    let r = self.binary(lvl + 1)?;
                    l = self.apply(op, l, r)?;
                }
            }
        }
        Ok(l)
    }

    fn pow(&mut self) -> AR {
        let b = self.unary()?;
        if self.eat("**") {
            let e = self.pow()?;
            if e < 0 {
                return Err("exponent less than 0".into());
            }
            return Ok(b.wrapping_pow(e as u32));
        }
        Ok(b)
    }

    fn unary(&mut self) -> AR {
        self.ws();
        let a = self.peek_at(0);
        let b = self.peek_at(1);
        match a {
            b'!' if b != b'=' => {
                self.i += 1;
                Ok((self.unary()? == 0) as i64)
            }
            b'~' => {
                self.i += 1;
                Ok(!self.unary()?)
            }
            b'+' | b'-' if a == b => {
                self.i += 2;
                let name = self
                    .ident()
                    .ok_or("arithmetic: `++'/`--' needs a variable")?;
                let v = self
                    .var(&name)?
                    .wrapping_add(if a == b'+' { 1 } else { -1 });
                self.set(&name, v)?;
                Ok(v)
            }
            b'-' => {
                self.i += 1;
                Ok(self.unary()?.wrapping_neg())
            }
            b'+' => {
                self.i += 1;
                self.unary()
            }
            _ => self.primary(),
        }
    }

    fn primary(&mut self) -> AR {
        self.ws();
        if self.eat("(") {
            let v = self.comma()?;
            if !self.eat(")") {
                return Err("arithmetic: expected `)'".into());
            }
            return Ok(v);
        }
        if self.peek_at(0).is_ascii_digit() {
            let start = self.i;
            while self.i < self.s.len()
                && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'#')
            {
                self.i += 1;
            }
            let t = String::from_utf8_lossy(&self.s[start..self.i]).into_owned();
            return int_of(&t, self.sh.opts.zsh)
                .ok_or_else(|| format!("arithmetic: bad number `{t}'"));
        }
        if let Some(name) = self.ident() {
            let v = self.var(&name)?;
            self.ws();
            let a = self.peek_at(0);
            if (a == b'+' || a == b'-') && self.peek_at(1) == a {
                self.i += 2;
                self.set(&name, v.wrapping_add(if a == b'+' { 1 } else { -1 }))?;
            }
            return Ok(v);
        }
        Err(format!(
            "arithmetic syntax error in `{}'",
            String::from_utf8_lossy(self.s)
        ))
    }
}

/// `parse_int`, but zsh reads a number with a leading zero as decimal.
fn int_of(t: &str, zsh: bool) -> Option<i64> {
    if zsh {
        let (sign, digits) = match t.strip_prefix('-') {
            Some(d) => ("-", d),
            None => ("", t),
        };
        if digits.len() > 1 && digits.bytes().all(|b| b.is_ascii_digit()) {
            let digits = digits.trim_start_matches('0');
            let digits = if digits.is_empty() { "0" } else { digits };
            return parse_int(&format!("{sign}{digits}"));
        }
    } else if t.eq_ignore_ascii_case("0x") {
        // bash reads `0x` with no digit as 0
        return Some(0);
    }
    parse_int(t)
}

/// Parse a shell integer: decimal, `0x` hex, leading-zero octal, or `base#digits`.
pub fn parse_int(t: &str) -> Option<i64> {
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if t.is_empty() {
        return None;
    }
    let v = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i64::from_str_radix(h, 16).ok()?
    } else if let Some((b, d)) = t.split_once('#') {
        let base: u32 = b.parse().ok()?;
        if !(2..=36).contains(&base) {
            return None;
        }
        i64::from_str_radix(d, base).ok()?
    } else if t.len() > 1 && t.starts_with('0') {
        i64::from_str_radix(&t[1..], 8).ok()?
    } else {
        t.parse::<i64>().ok()?
    };
    Some(if neg { v.wrapping_neg() } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arith_operators_recursion_short_circuit_and_bases() {
        let mut sh = Shell::new();
        assert_eq!(eval("   ", &mut sh).unwrap(), 0);
        assert!(eval("1 2", &mut sh).is_err());

        // Comma, assignment, ternary errors, short-circuit `||` & `&&`, `>=`, negative exponent, unary `+`, missing `)`
        assert_eq!(eval("a=1, a+=2, a", &mut sh).unwrap(), 3);
        assert_eq!(eval("1 || (1/0)", &mut sh).unwrap(), 1);
        assert_eq!(eval("0 || 5", &mut sh).unwrap(), 1);
        assert_eq!(eval("0 && (1/0)", &mut sh).unwrap(), 0);
        assert_eq!(eval("5 >= 5", &mut sh).unwrap(), 1);
        assert_eq!(eval("+42", &mut sh).unwrap(), 42);
        assert_eq!(eval("0 ? 1/0 : 7", &mut sh).unwrap(), 7);
        assert!(eval("1 ? 2", &mut sh).is_err());
        assert!(eval("0 ? 2", &mut sh).is_err());
        assert!(eval("2 ** -1", &mut sh).is_err());
        assert!(eval("(1 + 2", &mut sh).is_err());

        // Recursion limit on self-referential variable
        let _ = sh.set_var("LOOP", "LOOP".into());
        assert!(eval("LOOP", &mut sh).is_err());

        // `parse_int` bases & errors
        assert_eq!(parse_int("-16#ff"), Some(-255));
        assert_eq!(parse_int("2#1010"), Some(10));
        assert!(parse_int("").is_none());
        assert!(parse_int("1#0").is_none());
        assert!(parse_int("37#0").is_none());
        assert_eq!(int_of("-0x10", true), Some(-16));
    }
}
