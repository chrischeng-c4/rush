//! What `/usr/bin/grep` finds in a line that is not valid in the character set of the
//! locale (docs/issues/031-grep-invalid-bytes.md).
//!
//! `grep` gives each line to `regexec` of the system. That reads one character after
//! another, and an invalid byte is an error if it is read before the result is known;
//! for `grep` such a line does not match. How far it reads depends on the engine, so the
//! engine itself answers here. It is asked only for a line that the search of rush takes
//! for a match: a line with no match there has none in `grep` either. The exception is a
//! set that has more characters in the system than in rush, where it has only ASCII:
//! `[[:alpha:]]`, and with `-i` each set (`[k]` has the Kelvin sign too).

use crate::text::Locale;
use std::cell::OnceCell;

/// `grep` looks for a NUL in the first piece of the input, of at most this size.
const FIRST_PIECE: usize = 32 << 10;

/// True if `grep` takes the input that starts with `data` for a binary file.
pub fn is_binary(data: &[u8]) -> bool {
    data[..data.len().min(FIRST_PIECE)].contains(&0)
}

/// The literal that finds in a binary file what `grep` finds: there each byte is one
/// character, so `é` is the byte E9. A character that no byte is becomes a newline, which
/// no line has.
pub fn literal_of_bytes(needle: &[u8]) -> Vec<u8> {
    String::from_utf8_lossy(needle)
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'\n'))
        .collect()
}

/// A pattern as the command has it.
pub struct Source {
    pub text: String,
    pub literal: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub ere: bool,
}

impl Source {
    pub fn literal(text: &str) -> Source {
        Source {
            text: text.to_string(),
            literal: true,
            ere: false,
        }
    }
}

/// The default accepts each line: the C locale, where no byte is invalid.
#[derive(Default)]
pub struct Judge {
    /// `None`: the C locale.
    locale: Option<Locale>,
    icase: bool,
    /// `-o`: `regexec` gives the place of the match, and reads on to find it.
    places: bool,
    /// A set of a pattern can have more characters than in rush.
    wider: bool,
    sources: Vec<Source>,
    engine: OnceCell<Option<engine::Engine>>,
}

impl Judge {
    pub fn new(locale: Locale, sources: Vec<Source>, icase: bool, places: bool) -> Judge {
        Judge {
            locale: Some(locale),
            icase,
            places,
            wider: sources
                .iter()
                .any(|s| !s.literal && s.text.contains(if icase { "[" } else { "[:" })),
            sources,
            engine: OnceCell::new(),
        }
    }

    /// The input is binary: from now on no byte is invalid. True if some were before, and
    /// the patterns must change to those of bytes.
    pub fn binary(&mut self) -> bool {
        cfg!(target_os = "macos") && self.locale.take().is_some()
    }

    /// The engine of the system, if it has to answer for this line. `found`: the answer
    /// of rush.
    pub fn engine(&self, line: &[u8], found: bool) -> Option<&engine::Engine> {
        let locale = self.locale?;
        if (!found && !self.wider) || line.is_ascii() {
            return None;
        }
        if locale == Locale::Utf8 && !self.wider && std::str::from_utf8(line).is_ok() {
            return None;
        }
        self.engine
            .get_or_init(|| engine::Engine::new(&self.sources, self.icase, self.places))
            .as_ref()
    }

    /// The answer for a line that the search of rush takes for a match.
    pub fn confirm(&self, line: &[u8]) -> bool {
        self.engine(line, true).is_none_or(|e| e.is_match(line))
    }
}

#[cfg(target_os = "macos")]
pub mod engine {
    use super::Source;
    use std::ffi::{c_char, c_int, c_void, CString};

    // <_regex.h>
    #[repr(C)]
    struct Compiled {
        magic: c_int,
        groups: usize,
        end: *const c_char,
        guts: *mut c_void,
    }
    #[repr(C)]
    struct Place {
        start: libc::off_t,
        end: libc::off_t,
    }
    const REG_EXTENDED: c_int = 0o1;
    const REG_ICASE: c_int = 0o2;
    const REG_NOSUB: c_int = 0o4;
    const REG_NEWLINE: c_int = 0o10;
    const REG_LITERAL: c_int = 0o20;
    const REG_ENHANCED: c_int = 0o400;
    const REG_STARTEND: c_int = 0o4;
    extern "C" {
        fn regcomp(re: *mut Compiled, pattern: *const c_char, flags: c_int) -> c_int;
        fn regexec(
            re: *const Compiled,
            text: *const c_char,
            places: usize,
            place: *mut Place,
            flags: c_int,
        ) -> c_int;
        fn regfree(re: *mut Compiled);
    }

    /// The patterns, compiled with the flags that `grep` gives.
    pub struct Engine {
        locale: libc::locale_t,
        patterns: Vec<Compiled>,
    }

    impl Drop for Engine {
        fn drop(&mut self) {
            unsafe {
                for re in &mut self.patterns {
                    regfree(re);
                }
                libc::freelocale(self.locale);
            }
        }
    }

    impl Engine {
        pub(super) fn new(sources: &[Source], icase: bool, places: bool) -> Option<Engine> {
            // the locale of the environment, as `setlocale(LC_ALL, "")` of `grep`; if the
            // system does not have it, `grep` stays in the C locale
            let locale = unsafe {
                let all = libc::LC_ALL_MASK;
                let env = libc::newlocale(all, c"".as_ptr(), std::ptr::null_mut());
                if env.is_null() {
                    libc::newlocale(all, c"C".as_ptr(), std::ptr::null_mut())
                } else {
                    env
                }
            };
            if locale.is_null() {
                return None;
            }
            let mut engine = Engine {
                locale,
                patterns: Vec::with_capacity(sources.len()),
            };
            for s in sources {
                let pattern = CString::new(s.text.as_str()).ok()?;
                let mut flags = REG_NEWLINE | REG_ENHANCED;
                for (set, flag) in [
                    (s.literal, REG_LITERAL),
                    (s.ere && !s.literal, REG_EXTENDED),
                    (icase, REG_ICASE),
                    (!places, REG_NOSUB),
                ] {
                    if set {
                        flags |= flag;
                    }
                }
                let mut re: Compiled = unsafe { std::mem::zeroed() };
                let status =
                    engine.in_locale(|| unsafe { regcomp(&mut re, pattern.as_ptr(), flags) });
                if status != 0 {
                    return None;
                }
                engine.patterns.push(re);
            }
            Some(engine)
        }

        /// Both calls take the character set from the locale of the thread. The rest of
        /// rush keeps its own.
        fn in_locale(&self, call: impl FnOnce() -> c_int) -> c_int {
            unsafe {
                let before = libc::uselocale(self.locale);
                let status = call();
                libc::uselocale(before);
                status
            }
        }

        fn exec(&self, re: &Compiled, line: &[u8], from: usize) -> Option<(usize, usize)> {
            let mut place = Place {
                start: from as libc::off_t,
                end: line.len() as libc::off_t,
            };
            let text = line.as_ptr().cast();
            let status =
                self.in_locale(|| unsafe { regexec(re, text, 1, &mut place, REG_STARTEND) });
            (status == 0).then_some((place.start as usize, place.end as usize))
        }

        pub fn is_match(&self, line: &[u8]) -> bool {
            self.patterns
                .iter()
                .any(|re| self.exec(re, line, 0).is_some())
        }

        /// The first match of one pattern at or after `from`.
        pub fn find(&self, pattern: usize, line: &[u8], from: usize) -> Option<(usize, usize)> {
            self.exec(&self.patterns[pattern], line, from)
        }
    }
}

/// The rules were measured on macOS only: elsewhere the answer of rush stays.
#[cfg(not(target_os = "macos"))]
pub mod engine {
    use super::Source;

    pub enum Engine {}

    impl Engine {
        pub(super) fn new(_: &[Source], _: bool, _: bool) -> Option<Engine> {
            None
        }
        pub fn is_match(&self, _: &[u8]) -> bool {
            match *self {}
        }
        pub fn find(&self, _: usize, _: &[u8], _: usize) -> Option<(usize, usize)> {
            match *self {}
        }
    }
}
