//! `Date.parse` of V8, for the `unavailable_after` directive (027 section 7.4).
//!
//! Ported from V8 (`src/date/dateparser.h`, `dateparser-inl.h`, `dateparser.cc`),
//! BSD-3-Clause, Copyright 2011 the V8 project authors; rewritten in Rust for rush.

use std::cell::RefCell;
use std::collections::BTreeMap;

const DAY: i64 = 86_400_000;

/// Four days in seconds.
const NEAR: i64 = 4 * 86_400;

/// The offset of another time zone, from the program that knows it.
fn ask(zone: &Option<String>, seconds: i64) -> i64 {
    let mut date = std::process::Command::new("/bin/date");
    date.args(["-r", &seconds.to_string(), "+%z"])
        .stdin(std::process::Stdio::null())
        .env_remove("TZ");
    if let Some(zone) = zone {
        date.env("TZ", zone);
    }
    // `+0800`
    let out = date.output().map(|out| out.stdout).unwrap_or_default();
    let number = String::from_utf8_lossy(&out).trim().parse().unwrap_or(0i64);
    (number / 100 * 60 + number % 100) * 60
}

/// Milliseconds since 1970.
pub(super) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as i64)
}

/// The date and the time in UTC of seconds since 1970.
fn parts(seconds: i64) -> libc::tm {
    // SAFETY: a zeroed `tm` is valid, and `gmtime_r` writes only to it.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&seconds, &mut tm);
        tm
    }
}

/// `Date.toJSON`: `2026-12-21T00:50:58.123Z`.
pub(super) fn iso(time: i64) -> String {
    let tm = parts(time.div_euclid(1000));
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        time.rem_euclid(1000)
    )
}

/// The time zone of a command.
#[derive(Default)]
pub(super) struct Zone {
    /// The `TZ` of the command, when it is not that of this process: libc knows only one, and
    /// a change of the environment is not safe with threads.
    other: Option<Option<String>>,
    /// Answers for `other`, by quarter of an hour: clocks change only between two of them.
    known: RefCell<BTreeMap<i64, i64>>,
}

impl Zone {
    pub fn of(env: &[(String, String)]) -> Zone {
        let given = env.iter().find(|(name, _)| name == "TZ");
        let given = given.map(|(_, value)| value.clone());
        let own = std::env::var("TZ").ok();
        Zone {
            other: (given != own).then_some(given),
            known: RefCell::default(),
        }
    }

    /// Seconds from UTC at a time in seconds since 1970.
    fn offset(&self, seconds: i64) -> i64 {
        let Some(zone) = &self.other else {
            // SAFETY: a zeroed `tm` is valid, and `localtime_r` writes only to it.
            return unsafe {
                let mut tm: libc::tm = std::mem::zeroed();
                match libc::localtime_r(&seconds, &mut tm).is_null() {
                    true => 0,
                    false => tm.tm_gmtoff,
                }
            };
        };
        let quarter = seconds.div_euclid(900);
        let mut known = self.known.borrow_mut();
        let ends = |known: &BTreeMap<i64, i64>| {
            let (from, before) = known.range(..=quarter).next_back()?;
            let (to, after) = known.range(quarter..).next()?;
            (to - from <= 2 * NEAR / 900).then_some((*from, *before, *to, *after))
        };
        // Between two near times with the same offset it does not change.
        while let Some((from, before, to, after)) = ends(&known) {
            if before == after || from == quarter {
                return before;
            }
            let middle = match to - from {
                1 => quarter,
                _ => (from + to) / 2,
            };
            known.insert(middle, ask(zone, middle * 900));
        }
        let offset = ask(zone, seconds);
        known.insert(quarter, offset);
        offset
    }

    /// Is the date before `now`? The text comes from a page, so it must not cost a process
    /// for each date: two days from now, the zone changes nothing.
    pub fn is_past(&self, text: &str, now: i64) -> bool {
        let time = parse(text, |local| {
            if (local - now).abs() > 2 * DAY {
                return local;
            }
            // Every other question is between these two.
            self.offset(now / 1000 - NEAR);
            self.offset(now / 1000 + NEAR);
            self.utc(local)
        });
        time.is_some_and(|time| time < now)
    }

    /// Local milliseconds in UTC. A time that the clock skips or shows twice counts as before
    /// the change.
    pub fn utc(&self, local: i64) -> i64 {
        let seconds = local.div_euclid(1000);
        let around = [-86_400, 86_400].map(|day| self.offset(seconds + day));
        let offset = around
            .into_iter()
            .find(|offset| self.offset(seconds - offset) == *offset)
            .unwrap_or(around[0]);
        local - offset * 1000
    }

    /// `2026-12-21_00-50-58`.
    pub fn name(&self, time: i64) -> String {
        let seconds = time.div_euclid(1000);
        let tm = parts(seconds + self.offset(seconds));
        format!(
            "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

/// The time in milliseconds since 1970, or `None` for an invalid date. `utc` turns a local
/// time into UTC, both in milliseconds.
pub(super) fn parse(text: &str, utc: impl Fn(i64) -> i64) -> Option<i64> {
    let mut scanner = Scanner {
        text: text.chars().collect(),
        at: 0,
    };
    let mut date = Date::default();
    let first = date.iso(&mut scanner)?;
    date.legacy(first, &mut scanner)?;
    let local = date.day()? * DAY + date.time()?;
    let time = match date.offset()? {
        Some(seconds) => local - seconds * 1000,
        None => utc(local),
    };
    (time.abs() <= 100_000_000 * DAY).then_some(time)
}

#[derive(Clone, Copy, PartialEq)]
enum Token {
    End,
    /// The value and the number of digits.
    Number(i64, usize),
    Symbol(char),
    Space,
    Month(i64),
    /// Hours to add.
    HalfDay(i64),
    /// Hours from UTC, and the number of letters: `z` is special.
    Zone(i64, usize),
    /// The `T` between a date and a time.
    T,
    /// A word with no meaning.
    Word,
    Other,
}

struct Scanner {
    text: Vec<char>,
    at: usize,
}

impl Scanner {
    fn peek(&self) -> Token {
        self.scan().0
    }

    fn next(&mut self) -> Token {
        let (token, end) = self.scan();
        self.at = end;
        token
    }

    fn skip(&mut self, symbol: char) -> bool {
        let found = self.peek() == Token::Symbol(symbol);
        if found {
            self.next();
        }
        found
    }

    /// The next token and where it ends.
    fn scan(&self) -> (Token, usize) {
        let rest = &self.text[self.at..];
        let in_word = |c: &char| *c >= 'A' && !super::js::is_space(*c);
        let Some(&c) = rest.first() else {
            return (Token::End, self.at);
        };
        let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 {
            let value = rest[..digits]
                .iter()
                .skip_while(|c| **c == '0')
                .take(9)
                .fold(0, |n, c| n * 10 + i64::from(*c as u8 - b'0'));
            return (Token::Number(value, digits), self.at + digits);
        }
        if matches!(c, ':' | '-' | '+' | '.' | ')') {
            return (Token::Symbol(c), self.at + 1);
        }
        let letters = rest.iter().take_while(|c| in_word(c)).count();
        if letters > 0 {
            let start: String = rest[..letters.min(3)].iter().collect();
            return (
                keyword(&start.to_ascii_lowercase(), letters),
                self.at + letters,
            );
        }
        if super::js::is_space(c) {
            return (Token::Space, self.at + 1);
        }
        if c == '(' {
            let mut open = 0;
            let mut end = 0;
            for c in rest {
                match c {
                    '(' => open += 1,
                    ')' => open -= 1,
                    _ => {}
                }
                end += 1;
                if open == 0 {
                    break;
                }
            }
            return (Token::Other, self.at + end);
        }
        (Token::Other, self.at + 1)
    }
}

/// `start` is the first three letters of a word. Only a month may be longer.
fn keyword(start: &str, letters: usize) -> Token {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    if let Some(month) = MONTHS.iter().position(|m| *m == start) {
        return Token::Month(month as i64 + 1);
    }
    if letters > 3 {
        return Token::Word;
    }
    match start {
        "am" => Token::HalfDay(0),
        "pm" => Token::HalfDay(12),
        "ut" | "utc" | "z" | "gmt" => Token::Zone(0, letters),
        "cdt" | "est" => Token::Zone(-5, letters),
        "cst" | "mdt" => Token::Zone(-6, letters),
        "edt" => Token::Zone(-4, letters),
        "mst" | "pdt" => Token::Zone(-7, letters),
        "pst" => Token::Zone(-8, letters),
        "t" => Token::T,
        _ => Token::Word,
    }
}

const Z: Token = Token::Zone(0, 1);

fn is_minute(n: i64) -> bool {
    (0..60).contains(&n)
}

/// The value of a number of `digits` after the decimal point, in thousandths.
fn milliseconds(value: i64, digits: usize) -> i64 {
    match digits {
        1 => value * 100,
        2 => value * 10,
        3 => value,
        // The scanner keeps 9 digits.
        _ => value / 10i64.pow(digits.min(9) as u32 - 3),
    }
}

#[derive(Default)]
struct Date {
    /// Up to three numbers: year, month and day in the order of the text.
    days: Vec<i64>,
    month: Option<i64>,
    is_iso: bool,
    /// Hour, minute, second and millisecond.
    times: Vec<i64>,
    half_day: Option<i64>,
    sign: Option<i64>,
    zone_hour: Option<i64>,
    zone_minute: Option<i64>,
}

impl Date {
    fn add_day(&mut self, n: i64) -> Option<()> {
        self.days.push(n);
        (self.days.len() <= 3).then_some(())
    }

    fn add_time(&mut self, n: i64) -> Option<()> {
        if self.times.len() == 4 {
            return None;
        }
        self.times.push(n);
        Some(())
    }

    /// The last part; one too many is ignored.
    fn end_time(&mut self, n: i64) {
        self.times.push(n);
        self.times.resize(4, 0);
    }

    /// Can `n` be the next part of the time?
    fn expects(&self, n: i64) -> bool {
        match self.times.len() {
            1 | 2 => is_minute(n),
            3 => (0..1000).contains(&n),
            _ => false,
        }
    }

    fn set_zone(&mut self, hours: i64) {
        self.sign = Some(if hours < 0 { -1 } else { 1 });
        self.zone_hour = Some(hours.abs());
        self.zone_minute = Some(0);
    }

    /// `ParseES5DateTime`: a date of ISO 8601. The result is the first token that is not a
    /// part of one, for the other parser; `None`: the date is invalid.
    fn iso(&mut self, scanner: &mut Scanner) -> Option<Token> {
        match scanner.peek() {
            Token::Symbol(sign @ ('+' | '-')) => {
                let token = scanner.next();
                let Token::Number(year, 6) = scanner.peek() else {
                    return Some(token);
                };
                scanner.next();
                // There is no year -0; the other parser goes on after it.
                if sign == '-' && year == 0 {
                    return Some(token);
                }
                self.add_day(if sign == '-' { -year } else { year })?;
            }
            Token::Number(year, 4) => {
                scanner.next();
                self.add_day(year)?;
            }
            _ => return Some(scanner.next()),
        }
        for most in [12, 31] {
            if !scanner.skip('-') {
                break;
            }
            match scanner.peek() {
                Token::Number(n, 2) if (1..=most).contains(&n) => {
                    scanner.next();
                    self.add_day(n)?;
                }
                _ => return Some(scanner.next()),
            }
        }
        if scanner.peek() == Token::T {
            scanner.next();
            self.iso_time(scanner)?;
        } else if scanner.peek() != Token::End {
            return Some(scanner.next());
        }
        // A date without a time is in UTC, one with a time is local.
        if self.zone_hour.is_none() && self.times.is_empty() {
            self.set_zone(0);
        }
        self.is_iso = true;
        Some(Token::End)
    }

    fn iso_time(&mut self, scanner: &mut Scanner) -> Option<()> {
        let two = |scanner: &mut Scanner, most: i64| match scanner.next() {
            Token::Number(n, 2) if n <= most => Some(n),
            _ => None,
        };
        let hour = two(scanner, 24)?;
        self.add_time(hour)?;
        // 24:00 is the only time with this hour.
        let most = if hour == 24 { 0 } else { 59 };
        if !scanner.skip(':') {
            return None;
        }
        self.add_time(two(scanner, most)?)?;
        if scanner.skip(':') {
            self.add_time(two(scanner, most)?)?;
            if scanner.skip('.') {
                let Token::Number(n, digits) = scanner.next() else {
                    return None;
                };
                if hour == 24 && n > 0 {
                    return None;
                }
                self.add_time(milliseconds(n, digits))?;
            }
        }
        match scanner.next() {
            Token::End => return Some(()),
            Z => self.set_zone(0),
            Token::Symbol(sign @ ('+' | '-')) => {
                self.sign = Some(if sign == '-' { -1 } else { 1 });
                let (hour, minute) = match scanner.next() {
                    Token::Number(n, 4) => (n / 100, n % 100),
                    Token::Number(n, 2) if scanner.skip(':') => (n, two(scanner, 59)?),
                    _ => return None,
                };
                if hour > 23 || !is_minute(minute) {
                    return None;
                }
                self.zone_hour = Some(hour);
                self.zone_minute = Some(minute);
            }
            _ => return None,
        }
        (scanner.next() == Token::End).then_some(())
    }

    /// Every other form, such as `25 Jun 2010 15:00:00 PST`.
    fn legacy(&mut self, first: Token, scanner: &mut Scanner) -> Option<()> {
        let mut has_number = !self.days.is_empty();
        let mut token = first;
        while token != Token::End {
            match token {
                Token::Number(n, _) => {
                    has_number = true;
                    self.legacy_number(n, scanner)?;
                }
                Token::HalfDay(hours) if !self.times.is_empty() => self.half_day = Some(hours),
                Token::Month(month) => {
                    self.month = Some(month);
                    scanner.skip('-');
                }
                Token::Zone(hours, _) if has_number => self.set_zone(hours),
                Token::HalfDay(_) | Token::Zone(..) | Token::T | Token::Word => {
                    // A word is allowed before the first number, but not next to it.
                    if has_number || matches!(scanner.peek(), Token::Number(..)) {
                        return None;
                    }
                }
                Token::Symbol(sign @ ('+' | '-'))
                    if !self.times.is_empty()
                        || (self.zone_hour == Some(0) && self.zone_minute == Some(0)) =>
                {
                    has_number = true;
                    self.legacy_offset(sign, scanner)?;
                }
                Token::Symbol('+' | '-' | ')') if has_number => return None,
                _ => {}
            }
            token = scanner.next();
        }
        Some(())
    }

    fn legacy_number(&mut self, n: i64, scanner: &mut Scanner) -> Option<()> {
        if scanner.skip(':') {
            if scanner.skip(':') {
                if !self.times.is_empty() {
                    return None;
                }
                self.add_time(n)?;
                return self.add_time(0);
            }
            self.add_time(n)?;
            scanner.skip('.');
        } else if scanner.skip('.') && self.expects(n) {
            self.add_time(n)?;
            let Token::Number(n, digits) = scanner.next() else {
                return None;
            };
            self.end_time(milliseconds(n, digits));
        } else if self.zone_hour.is_some() && self.zone_minute.is_none() && is_minute(n) {
            self.zone_minute = Some(n);
        } else if self.expects(n) {
            self.end_time(n);
            if !matches!(
                scanner.peek(),
                Token::End | Token::Space | Z | Token::Symbol('+' | '-')
            ) {
                return None;
            }
        } else {
            self.add_day(n)?;
            scanner.skip('-');
        }
        Some(())
    }

    fn legacy_offset(&mut self, sign: char, scanner: &mut Scanner) -> Option<()> {
        self.sign = Some(if sign == '-' { -1 } else { 1 });
        let (n, digits) = match scanner.peek() {
            Token::Number(n, digits) => {
                scanner.next();
                (n, digits)
            }
            _ => (0, 0),
        };
        (self.zone_hour, self.zone_minute) = match digits {
            _ if scanner.peek() == Token::Symbol(':') => (Some(n), None),
            1 | 2 => (Some(n), Some(0)),
            3 | 4 => (Some(n / 100), Some(n % 100)),
            _ => return None,
        };
        Some(())
    }

    /// Days since 1970.
    fn day(&self) -> Option<i64> {
        if self.days.is_empty() {
            return None;
        }
        let is_day = |n: i64| (1..=31).contains(&n);
        // A part that is missing is 1, also the year.
        let part = |at: usize| self.days.get(at).copied().unwrap_or(1);
        let (mut year, month, day) = match self.month {
            None if self.is_iso || !is_day(part(0)) => (part(0), part(1), part(2)),
            None => (part(2), part(0), part(1)),
            Some(month) if !is_day(part(0)) => (part(0), month, part(1)),
            Some(month) => (part(1), month, part(0)),
        };
        if !self.is_iso {
            year += match year {
                0..=49 => 2000,
                50..=99 => 1900,
                _ => 0,
            };
        }
        // No date can be in a year past the limit, and the days would overflow.
        if !(1..=12).contains(&month) || !is_day(day) || year.abs() > 1_000_000 {
            return None;
        }
        // Days from the first of March of year 0, which ends each cycle of leap years.
        let (y, m) = match month {
            1 | 2 => (year - 1, month + 9),
            _ => (year, month - 3),
        };
        let leap = y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400);
        Some(365 * y + leap + (153 * m + 2) / 5 + day - 1 - 719_468)
    }

    /// Milliseconds of the day.
    fn time(&self) -> Option<i64> {
        let part = |at: usize| self.times.get(at).copied().unwrap_or(0);
        let (mut hour, minute, second, ms) = (part(0), part(1), part(2), part(3));
        if let Some(half_day) = self.half_day {
            if !(0..=12).contains(&hour) {
                return None;
            }
            hour = hour % 12 + half_day;
        }
        let ok = (0..24).contains(&hour) && is_minute(minute) && is_minute(second) && ms < 1000;
        if !ok && (hour != 24 || minute > 0 || second > 0 || ms > 0) {
            return None;
        }
        Some(((hour * 60 + minute) * 60 + second) * 1000 + ms)
    }

    /// Seconds from UTC; `Some(None)`: the time is local.
    fn offset(&self) -> Option<Option<i64>> {
        let Some(sign) = self.sign else {
            return Some(None);
        };
        let hour = self.zone_hour.unwrap_or(0);
        let minute = self.zone_minute.unwrap_or(0);
        // V8 has 32 bits for it, and then refuses what is not a positive `int`.
        let seconds = ((hour * 60 + minute) * 60) as u32;
        let seconds = i32::try_from(seconds).ok()?;
        Some(Some(sign * i64::from(seconds)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighthouse::tests::unit_cases;

    /// The values are those of Node with this `TZ`: 02:30 is skipped in March, and 01:30 is
    /// there twice in November.
    #[test]
    fn times_are_written_as_in_json() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_798_102_258_045), "2026-12-24T08:50:58.045Z");
        assert_eq!(iso(-1), "1969-12-31T23:59:59.999Z");
    }

    #[test]
    fn a_local_time_is_in_the_zone_of_the_command() {
        let zone = Zone::of(&[("TZ".into(), "America/New_York".into())]);
        for (local, want) in [
            (1_772_935_199_000, 1_772_953_199_000),
            (1_772_937_000_000, 1_772_955_000_000),
            (1_772_938_800_000, 1_772_953_200_000),
            (1_793_493_000_000, 1_793_507_400_000),
            (1_793_496_600_000, 1_793_511_000_000),
            (1_793_498_400_000, 1_793_516_400_000),
            (1_782_864_000_500, 1_782_878_400_500),
        ] {
            assert_eq!(zone.utc(local), want, "{local}");
        }
        assert_eq!(zone.name(1_772_953_199_999), "2026-03-08_01-59-59");
        let zone = Zone::of(&[("TZ".into(), "Asia/Kolkata".into())]);
        assert_eq!(zone.name(0), "1970-01-01_05-30-00");
    }

    /// Another `TZ` costs a process for each question, and a page can ask as often as it likes.
    #[test]
    fn a_page_cannot_make_many_questions_about_the_zone() {
        let zone = Zone::of(&[("TZ".into(), "America/New_York".into())]);
        // The clock goes back at 02:00 on November 1; 01:30 counts as the first one.
        let new_york = |local: i64| match local < 1_793_498_400_000 {
            true => local + 4 * 3_600_000,
            false => local + 5 * 3_600_000,
        };
        let now = 1_793_512_000_000;
        for hour in 0..200 {
            for minute in ["00", "01", "30"] {
                let day = 1 + hour / 24;
                let text = format!("{day} nov 2026 {}:{minute}", hour % 24);
                let local = parse(&text, |local| local).unwrap();
                assert_eq!(zone.is_past(&text, now), new_york(local) < now, "{text}");
            }
        }
        for year in 1000..3000 {
            assert_eq!(
                zone.is_past(&format!("1 jan {year} 00:00"), now),
                year < 2027
            );
        }
        assert!(!zone.is_past("never", now));
        let asked = zone.known.borrow().len();
        assert!((3..20).contains(&asked), "{asked}");
        let zone = Zone::of(&[("TZ".into(), "America/New_York".into())]);
        for second in 0..3000 {
            zone.is_past(
                &format!("1 jan {} 00:00:{}", 1000 + second, second % 60),
                now,
            );
        }
        assert!(zone.known.borrow().is_empty());
    }

    #[test]
    fn dates_are_those_of_node() {
        let mut failures = Vec::new();
        for case in unit_cases("dates.json") {
            let text = case.get_str("text").unwrap();
            let got = parse(text, |local| local);
            if got != case.get("time").and_then(|t| t.as_i64()) {
                failures.push(format!("{case:?}: {got:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
