//! Small commands that came from cap (`cap/src/command_planner.rs`): `seq`, `id`,
//! `whoami`, `uname`, `hostname`, `env`, `printenv`, `which`.
//!
//! The forms are the forms that cap ran itself. The code that reads the identity, the
//! kernel names and the path is the code of cap; it writes to the `Io` of rush and has
//! no error type of its own. As for every tool: for a form that is not known the function
//! returns `None` before it writes, and the shell starts the real program.

use crate::sys::Io;
use crate::tools::msg;
use std::ffi::CStr;
use std::os::unix::ffi::OsStrExt;

/// `env`, `printenv`, `which` and `uname` read the environment of the process. The shell
/// lets them run only while its own environment is that environment, with no change.
pub fn needs_process_env(name: &str) -> bool {
    matches!(name, "env" | "printenv" | "which" | "uname")
}

fn line(io: &mut Io, s: &str) {
    io.str(s);
    io.write(b"\n");
}

// ---------- seq ----------

/// A whole number as the system `seq` prints it with no change: at most six digits
/// (`seq` prints with `%g`, so 1000000 becomes `1e+06`).
fn seq_number(s: &str) -> Option<i64> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// `seq last`, `seq first last`, `seq first step last`, whole numbers only.
pub fn seq(args: &[String], io: &mut Io) -> Option<i32> {
    let n: Vec<i64> = args.iter().map(|a| seq_number(a)).collect::<Option<_>>()?;
    let (first, step, last) = match n[..] {
        [last] => (1, if last < 1 { -1 } else { 1 }, last),
        [first, last] => (first, if last < first { -1 } else { 1 }, last),
        // a step of zero or of the wrong direction is an error in the system program
        [first, step, last] if (step > 0 && first <= last) || (step < 0 && first >= last) => {
            (first, step, last)
        }
        _ => return None,
    };
    let mut current = first;
    while (step > 0 && current <= last) || (step < 0 && current >= last) {
        let mut b = [0u8; 24];
        io.write(fmt_i64(current, &mut b));
        io.write(b"\n");
        current += step;
    }
    Some(0)
}

fn fmt_i64(v: i64, b: &mut [u8; 24]) -> &[u8] {
    let mut i = b.len();
    let mut u = v.unsigned_abs();
    loop {
        i -= 1;
        b[i] = b'0' + (u % 10) as u8;
        u /= 10;
        if u == 0 {
            break;
        }
    }
    if v < 0 {
        i -= 1;
        b[i] = b'-';
    }
    &b[i..]
}

// ---------- whoami, id ----------

fn effective_user_name() -> Option<String> {
    let uid = unsafe { libc::geteuid() };
    let pw = unsafe { libc::getpwuid(uid) };
    if pw.is_null() {
        return None;
    }
    let name = unsafe { (*pw).pw_name };
    if name.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .to_string(),
    )
}

fn group_name_for_id(gid: libc::gid_t) -> Option<String> {
    let group = unsafe { libc::getgrgid(gid) };
    if group.is_null() {
        return None;
    }
    let name = unsafe { (*group).gr_name };
    if name.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .to_string(),
    )
}

extern "C" {
    /// All the groups of the user. The plain `getgroups` of macOS returns no more than
    /// `NGROUPS_MAX` (16); this variant of it has no limit (see getgroups(2)). `id` of
    /// the system gets its list another way, from `getgrouplist_2` for the user name:
    /// the two gave the same list in the tests, with 16 and with 17 groups.
    #[cfg_attr(target_os = "macos", link_name = "getgroups$DARWIN_EXTSN")]
    #[cfg_attr(not(target_os = "macos"), link_name = "getgroups")]
    fn all_groups(size: libc::c_int, list: *mut libc::gid_t) -> libc::c_int;
}

fn effective_group_ids() -> Result<Vec<libc::gid_t>, &'static str> {
    let count = unsafe { all_groups(0, std::ptr::null_mut()) };
    if count < 0 {
        return Err("id: cannot get groups");
    }
    let mut groups = vec![0 as libc::gid_t; count as usize];
    let read = unsafe { all_groups(count, groups.as_mut_ptr()) };
    if read < 0 {
        return Err("id: cannot get groups");
    }
    groups.truncate(read as usize);
    Ok(groups)
}

fn effective_group_name_list() -> Result<String, &'static str> {
    let mut names = Vec::new();
    for gid in effective_group_ids()? {
        names.push(group_name_for_id(gid).ok_or("id: cannot find name for group ID")?);
    }
    Ok(names.join(" "))
}

fn default_id_value() -> Result<String, &'static str> {
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let user = effective_user_name()
        .map(|name| format!("{uid}({name})"))
        .unwrap_or_else(|| uid.to_string());
    let group = group_name_for_id(gid)
        .map(|name| format!("{gid}({name})"))
        .unwrap_or_else(|| gid.to_string());
    let groups = effective_group_ids()?
        .into_iter()
        .map(|g| {
            group_name_for_id(g)
                .map(|name| format!("{g}({name})"))
                .unwrap_or_else(|| g.to_string())
        })
        .collect::<Vec<_>>()
        .join(",");
    Ok(format!("uid={user} gid={group} groups={groups}"))
}

/// The real and the effective identity are the same; if not, `id` prints more.
fn plain_identity() -> bool {
    unsafe { libc::getuid() == libc::geteuid() && libc::getgid() == libc::getegid() }
}

fn put(io: &mut Io, value: Result<String, &'static str>) -> Option<i32> {
    match value {
        Ok(v) => {
            line(io, &v);
            Some(0)
        }
        Err(message) => {
            msg(io, message);
            Some(1)
        }
    }
}

pub fn whoami(args: &[String], io: &mut Io) -> Option<i32> {
    if !args.is_empty() {
        return None;
    }
    put(
        io,
        effective_user_name().ok_or("whoami: cannot find name for user ID"),
    )
}

/// `id` and `id -u | -un | -g | -gn | -G | -Gn`.
pub fn id(args: &[String], io: &mut Io) -> Option<i32> {
    if !plain_identity() {
        return None;
    }
    let value = match args {
        [] => default_id_value(),
        [flag] => match flag.as_str() {
            "-u" => Ok(unsafe { libc::geteuid() }.to_string()),
            "-un" => effective_user_name().ok_or("id: cannot find name for user ID"),
            "-g" => Ok(unsafe { libc::getegid() }.to_string()),
            "-gn" => group_name_for_id(unsafe { libc::getegid() })
                .ok_or("id: cannot find name for group ID"),
            "-G" => effective_group_ids().map(|g| {
                g.iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
            "-Gn" => effective_group_name_list(),
            _ => return None,
        },
        _ => return None,
    };
    put(io, value)
}

// ---------- uname, hostname ----------

fn c_char_array_to_string(buf: &[libc::c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .to_string()
}

fn processor_from_machine(machine: &str) -> String {
    if cfg!(target_os = "macos") {
        match machine {
            "arm64" | "aarch64" => "arm".to_string(),
            "x86_64" => "i386".to_string(),
            other => other.to_string(),
        }
    } else {
        machine.to_string()
    }
}

/// `uname` with no flag or with one of `-s -n -r -v -m -p -a`.
pub fn uname(args: &[String], io: &mut Io) -> Option<i32> {
    let flag = match args {
        [] => "-s",
        [f] if matches!(f.as_str(), "-s" | "-n" | "-r" | "-v" | "-m" | "-p" | "-a") => f.as_str(),
        _ => return None,
    };
    // the system program lets variables with these names replace a field
    if std::env::vars_os().any(|(k, _)| k.as_bytes().starts_with(b"UNAME_")) {
        return None;
    }
    let mut uts = std::mem::MaybeUninit::<libc::utsname>::zeroed();
    if unsafe { libc::uname(uts.as_mut_ptr()) } != 0 {
        return None;
    }
    let uts = unsafe { uts.assume_init() };
    let (sysname, nodename, release, version, machine) = (
        c_char_array_to_string(&uts.sysname),
        c_char_array_to_string(&uts.nodename),
        c_char_array_to_string(&uts.release),
        c_char_array_to_string(&uts.version),
        c_char_array_to_string(&uts.machine),
    );
    let value = match flag {
        "-s" => sysname,
        "-n" => nodename,
        "-r" => release,
        "-v" => version,
        "-m" => machine,
        "-p" => processor_from_machine(&machine),
        _ => format!("{sysname} {nodename} {release} {version} {machine}"),
    };
    line(io, &value);
    Some(0)
}

pub fn hostname(args: &[String], io: &mut Io) -> Option<i32> {
    if !args.is_empty() {
        return None;
    }
    let mut buf = [0 as libc::c_char; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len() - 1) } != 0 {
        return None;
    }
    let value = c_char_array_to_string(&buf);
    line(io, &value);
    Some(0)
}

// ---------- env, printenv ----------

fn all_variables(io: &mut Io) {
    // each entry as it is, in the order of the process: the system programs do the same
    let mut p = crate::shell::os_environ();
    unsafe {
        while !p.is_null() && !(*p).is_null() {
            io.write(CStr::from_ptr(*p).to_bytes());
            io.write(b"\n");
            p = p.add(1);
        }
    }
}

/// macOS takes the `DYLD_` variables away when it starts a program of the system, so
/// `/usr/bin/env` does not see them. With one of them the real program runs.
fn has_dyld() -> bool {
    std::env::vars_os().any(|(k, _)| k.as_bytes().starts_with(b"DYLD_"))
}

/// `env` with no argument: the list of the environment.
pub fn env(args: &[String], io: &mut Io) -> Option<i32> {
    if !args.is_empty() || has_dyld() {
        return None;
    }
    all_variables(io);
    Some(0)
}

/// `printenv` and `printenv NAME`.
pub fn printenv(args: &[String], io: &mut Io) -> Option<i32> {
    match args {
        [] if has_dyld() => None,
        [] => {
            all_variables(io);
            Some(0)
        }
        [name]
            if !name.is_empty()
                && !name.starts_with('-')
                && !name.contains('=')
                && !name.starts_with("DYLD_") =>
        {
            match std::env::var_os(name) {
                Some(value) => {
                    io.write(value.as_bytes());
                    io.write(b"\n");
                    Some(0)
                }
                None => Some(1),
            }
        }
        _ => None,
    }
}

// ---------- which ----------

/// A regular file that this user can execute, as `/usr/bin/which` tests it.
fn is_program(path: &str) -> bool {
    let c = crate::sys::plain(path);
    if unsafe { libc::access(c.as_ptr(), libc::X_OK) } != 0 {
        return false;
    }
    match crate::tools::stat(path) {
        Some(st) => {
            (st.st_mode & libc::S_IFMT) == libc::S_IFREG
                && (unsafe { libc::getuid() } != 0 || st.st_mode & 0o111 != 0)
        }
        None => false,
    }
}

/// `which NAME...` and `which -a NAME...`; the names have no `/`.
pub fn which(args: &[String], io: &mut Io) -> Option<i32> {
    let (all, names) = match args {
        [flag, names @ ..] if flag == "-a" => (true, names),
        _ => (false, args),
    };
    if names.is_empty()
        || names
            .iter()
            .any(|n| n.is_empty() || n.starts_with('-') || n.contains('/'))
    {
        return None;
    }
    let path = std::env::var("PATH").ok()?;
    if path.is_empty() || path.split(':').any(|d| d.is_empty()) {
        return None;
    }
    let mut status = 0;
    for name in names {
        let mut found = false;
        for dir in path.split(':') {
            let candidate = format!("{dir}/{name}");
            if is_program(&candidate) {
                line(io, &candidate);
                found = true;
                if !all {
                    break;
                }
            }
        }
        if !found {
            status = 1;
        }
    }
    Some(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn captools_error_and_fallback_branches() {
        let mut io = Io::capture();
        assert_eq!(put(&mut io, Err("boom")), Some(1));
        assert_eq!(put(&mut io, Ok("ok".into())), Some(0));
        assert_eq!(whoami(&sv(&[]), &mut io), Some(0));
        assert_eq!(hostname(&sv(&[]), &mut io), Some(0));
        assert_eq!(uname(&sv(&["-a"]), &mut io), Some(0));
        assert!(id(&sv(&["-Z"]), &mut io).is_none());
        assert!(id(&sv(&["root"]), &mut io).is_none());
        assert!(group_name_for_id(999_999).is_none());
        assert_eq!(processor_from_machine("x86_64"), "i386");
        assert_eq!(processor_from_machine("riscv64"), "riscv64");
        assert!(uname(&sv(&["-Z"]), &mut io).is_none());
        assert!(uname(&sv(&["extra"]), &mut io).is_none());
        assert!(hostname(&sv(&["-Z"]), &mut io).is_none());
        assert!(which(&sv(&["-Z", "sh"]), &mut io).is_none());
        assert!(!is_program("/no/such/program"));
    }
}
