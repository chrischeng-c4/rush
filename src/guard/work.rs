//! One limit for all the work of a judgement. Some commands make the guard look at the same
//! text again and again, in more ways than the single limits count. The work is counted
//! where all of them go through, so that the same command always has the same result.

use std::cell::Cell;

/// A byte of text that is read is one unit. A word of a command that is judged costs so many
/// more: it can need a look at the file system.
pub(super) const WORD: usize = 100;

/// How much work one judgement does. See docs/issues/035-guard-variables.md.
pub(super) const LIMIT: usize = 60_000_000;

pub(super) const TOO_LARGE: &str =
    "the command is too large or too deeply nested to check; split it into smaller commands";

thread_local! {
    static OPEN: Cell<u32> = const { Cell::new(0) };
    static USED: Cell<usize> = const { Cell::new(0) };
}

/// Lasts as long as one judgement. Only the outermost one starts to count.
pub(super) struct Judgement;

impl Judgement {
    pub fn start() -> Judgement {
        if OPEN.get() == 0 {
            USED.set(0);
        }
        OPEN.set(OPEN.get() + 1);
        Judgement
    }
}

impl Drop for Judgement {
    fn drop(&mut self) {
        OPEN.set(OPEN.get() - 1);
    }
}

/// Before work of `units`: false if the judgement is past its limit. Its result is then a
/// denial, whatever the rest of it finds, so nothing more has to be looked at.
pub(super) fn charge(units: usize) -> bool {
    if over() {
        return false;
    }
    USED.set(USED.get().saturating_add(units));
    !over()
}

pub(super) fn over() -> bool {
    USED.get() > LIMIT
}

#[cfg(test)]
pub(super) fn used() -> usize {
    USED.get()
}

#[cfg(test)]
mod tests {
    use super::{used, LIMIT, TOO_LARGE};
    use crate::guard::{check, Verdict};

    fn judged(script: &str) -> Verdict {
        check(&crate::parser::parse(script).unwrap())
    }

    fn spaced(prefix: &str, count: usize) -> String {
        (0..count).map(|n| format!(" {prefix}{n}")).collect()
    }

    /// The limit ended the judgement, and not much was done past it.
    fn ends_at_the_limit(script: &str) {
        let verdict = judged(script);
        assert!(
            matches!(&verdict, Verdict::Deny(why) if why == TOO_LARGE),
            "{verdict:?} after {}",
            used()
        );
        assert!(used() <= LIMIT + 2 * script.len() + 1_000_000, "{}", used());
    }

    fn nested_find(levels: usize) -> String {
        "find . -exec ".repeat(levels)
    }

    /// Issue 298: many names that all mean the same to a rule are not compared anew for
    /// each command.
    #[test]
    fn many_names_of_one_kind_cost_little() {
        let names = spaced("delete", 8000);
        let script = format!("A='{names}'; {}", "git log \"$A\"; ".repeat(1000));
        let verdict = judged(&script);
        assert!(!matches!(&verdict, Verdict::Deny(why) if why == TOO_LARGE));
        assert!(used() > 0 && used() < LIMIT / 2, "{}", used());
    }

    #[test]
    fn a_find_that_is_judged_again_for_each_command_ends() {
        let find = format!("{}true{}", nested_find(7), " -exec true".repeat(150));
        for count in [200, 2000] {
            ends_at_the_limit(&format!("A='{find}'; {}", "eval \"$A\"; ".repeat(count)));
        }
    }

    #[test]
    fn many_exec_behind_nested_ones_end() {
        let script = format!("{}true{}", nested_find(7), " -exec true".repeat(5000));
        ends_at_the_limit(&script);
    }

    #[test]
    fn a_long_string_behind_nested_find_ends() {
        let text = "echo a; ".repeat(19_000);
        ends_at_the_limit(&format!("A='{}'; $A sh -c '{text}'", nested_find(8)));
    }

    #[test]
    fn past_the_limit_the_command_is_denied() {
        // nothing in it is guarded
        let script = format!("echo{}", spaced("a", LIMIT / super::WORD + 1));
        ends_at_the_limit(&script);
    }

    /// The largest of the normal long loops that were measured: it has room to spare.
    #[test]
    fn the_largest_normal_loop_stays_allowed() {
        let body: String = [
            r#"git -C "$p" status --short "$p/src""#,
            r#"git -C "$p" log --oneline -5"#,
            r#"gh pr list --repo "o/$p" --limit 5"#,
            r#"gh api "repos/o/$p/pulls""#,
            r#"git log --grep="$p" --oneline"#,
            r#"grep -rn "$p" src"#,
            r#"git -C "$p" push origin HEAD"#,
            r#"git -C "$p" checkout main"#,
            r#"git -C "$p" branch -a"#,
            r#"git -C "$p" clean -n"#,
            r#"find "$p" -name "*.rs""#,
            r#"git add "$p/src""#,
        ]
        .iter()
        .map(|line| format!("  {line}\n"))
        .collect();
        let script = format!(
            "for p in{}; do\n{}done",
            spaced("pkg", 200),
            body.repeat(30)
        );
        assert_eq!(judged(&script), Verdict::Allow);
        assert!(used() * 5 <= LIMIT, "{}", used());
    }
}
