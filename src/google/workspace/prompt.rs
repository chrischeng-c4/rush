//! Line prompts for `auth login` and `auth setup` when no installed gws can
//! show its full-screen lists. Answers are read a byte at a time from
//! descriptor 0, so nothing meant for a later command is consumed.
use crate::google::Env;

/// Whether someone can answer. The switch lets tests drive the prompts with a
/// pipe, in debug builds only.
pub(super) fn attended(env: &Env<'_>, fd: i32) -> bool {
    crate::sys::isatty(fd) || (cfg!(debug_assertions) && env.get("RUSH_GWS_INTERACTIVE").is_some())
}

/// Whether an installed gws can take over an interactive screen.
pub(super) fn original(env: &Env<'_>) -> bool {
    env.nonempty("PATH")
        .is_some_and(|path| crate::shell::Shell::search_path(path, "gws").is_some())
}

pub(super) fn say(text: &str) {
    crate::sys::write_all(2, text.as_bytes());
}

/// One line without its newline. `None` at the end of the input.
pub(super) fn line(question: &str) -> Option<String> {
    say(question);
    let mut bytes = Vec::new();
    loop {
        let mut byte = 0u8;
        let n = unsafe { libc::read(0, (&mut byte as *mut u8).cast(), 1) };
        if n != 1 {
            if bytes.is_empty() {
                return None;
            }
            break;
        }
        if byte == b'\n' || bytes.len() > 4096 {
            break;
        }
        bytes.push(byte);
    }
    Some(String::from_utf8_lossy(&bytes).trim().to_string())
}

fn list(title: &str, items: &[String], marked: &[bool]) {
    say(&format!("\n{title}\n"));
    for (i, item) in items.iter().enumerate() {
        let mark = if marked.get(i) == Some(&true) {
            '*'
        } else {
            ' '
        };
        say(&format!(" {mark}{:>3}) {item}\n", i + 1));
    }
}

/// One of the items, by number. `None`: cancelled.
pub(super) fn choose(title: &str, items: &[String], default: Option<usize>) -> Option<usize> {
    let marked: Vec<bool> = (0..items.len()).map(|i| default == Some(i)).collect();
    list(title, items, &marked);
    loop {
        let answer = line("Number (q to cancel): ")?;
        if answer.is_empty() && default.is_some() {
            return default;
        }
        if answer == "q" {
            return None;
        }
        match answer.parse::<usize>() {
            Ok(n) if (1..=items.len()).contains(&n) => return Some(n - 1),
            _ => say("Enter one of the numbers.\n"),
        }
    }
}

/// Any number of the items; Enter keeps the marked ones. `None`: cancelled.
pub(super) fn select(title: &str, items: &[String], marked: &[bool]) -> Option<Vec<usize>> {
    list(title, items, marked);
    loop {
        let answer = line("Numbers, 'a' for all, Enter for the marked (q to cancel): ")?;
        let kept = || (0..items.len()).filter(|&i| marked[i]).collect();
        match answer.as_str() {
            "" => return Some(kept()),
            "q" => return None,
            "a" => return Some((0..items.len()).collect()),
            _ => {}
        }
        let numbers: Option<Vec<usize>> = answer
            .split([' ', ','])
            .filter(|s| !s.is_empty())
            .map(|s| {
                let n = s.parse::<usize>().ok()?;
                (1..=items.len()).contains(&n).then(|| n - 1)
            })
            .collect();
        match numbers {
            Some(numbers) => return Some(numbers),
            None => say("Enter numbers from the list.\n"),
        }
    }
}
