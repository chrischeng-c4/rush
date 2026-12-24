//! Finds and starts Chrome with a temporary profile, and leaves nothing of it behind (027
//! section 6).
//!
//! Ported in part from chrome-launcher 1.2.3 (`chrome-finder.js`, `chrome-launcher.js`,
//! `flags.js`), Apache-2.0, Copyright 2016-2017 Google Inc.; rewritten in Rust for rush.

use super::cdp::{self, Cdp, Error};
use super::signals;
use crate::ipc::Json;
use crate::sys;
use std::ffi::{CString, OsString};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// `DEFAULT_FLAGS` of chrome-launcher; its source says what each one is for.
const DEFAULT_FLAGS: &[&str] = &[
    "--disable-features=Translate,OptimizationHints,MediaRouter,DialMediaRouteProvider,\
     CalculateNativeWinOcclusion,InterestFeedContentSuggestions,\
     CertificateTransparencyComponentUpdater,AutofillServerCommunication,\
     PrivacySandboxSettings4",
    "--disable-extensions",
    "--disable-component-extensions-with-background-pages",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-client-side-phishing-detection",
    "--disable-sync",
    "--metrics-recording-only",
    "--disable-default-apps",
    "--mute-audio",
    "--no-default-browser-check",
    "--no-first-run",
    "--disable-backgrounding-occluded-windows",
    "--disable-renderer-backgrounding",
    "--disable-background-timer-throttling",
    "--disable-ipc-flooding-protection",
    "--password-store=basic",
    "--use-mock-keychain",
    "--force-fieldtrials=*BackgroundTracing/default/",
    "--disable-hang-monitor",
    "--disable-prompt-on-repost",
    "--disable-domain-reliability",
    "--propagate-iph-for-testing",
];

/// With this feature Chrome makes a copy of its app outside of the profile, for the case that
/// an update replaces the app. It removes the copy only when it closes by itself, and rush
/// ends it with SIGKILL.
const APP_COPY: &str = "MacAppCodeSignClone";
const DISABLE_FEATURES: &str = "--disable-features";

/// The start of the name of a profile directory, as chrome-launcher has it.
const PREFIX: &str = "lighthouse.";
/// In the profile: the process of rush that uses it.
const OWNER: &str = "rush.pid";

/// The environment of the command; the shell can have other values than its own process.
pub(super) type Env<'a> = &'a [(String, String)];

/// The value of a variable that is set and not empty.
pub(super) fn var<'a>(env: Env<'a>, name: &str) -> Option<&'a str> {
    let value = env.iter().find(|(n, _)| n == name)?.1.as_str();
    (!value.is_empty()).then_some(value)
}

fn os(s: &str) -> OsString {
    OsString::from_vec(sys::cstr(s).into_bytes())
}

pub(super) struct Options<'a> {
    /// What `chrome_flags::split` returned.
    pub flags: &'a [String],
    pub ignore_default_flags: bool,
    pub env: Env<'a>,
    pub cwd: &'a Path,
    /// How long Chrome may take until it answers.
    pub startup: Duration,
}

/// A running Chrome. The fields go in this order: the pipe, all processes, the files, and
/// then a signal that came in the meantime ends rush.
pub(super) struct Chrome {
    pub cdp: Cdp,
    /// Such as `Chrome/159.0.8154.110`.
    pub product: String,
    _processes: Processes,
    _profile: Profile,
    _signals: signals::Hold,
}

impl Chrome {
    pub fn launch(options: &Options) -> Result<Chrome, Error> {
        // Locals go in the reverse order, which is that of the fields.
        let signals = signals::Hold::new();
        let program = find(options.env, options.cwd, Path::new("/Applications"))
            .ok_or_else(|| Error::Failed("No Chrome installations found.".into()))?;
        let profile = Profile::create(options.env, options.cwd)?;
        let (processes, to, from) = start(&program, &profile.dir, options)?;
        let mut cdp = Cdp::new(to, from, processes.leader);
        let version = cdp
            .call(
                "Browser.getVersion",
                Json::Object(Vec::new()),
                options.startup,
            )
            .map_err(|e| match e {
                Error::Closed => Error::Failed(ended_early(processes.leader, &profile.dir)),
                e => e,
            })?;
        Ok(Chrome {
            cdp,
            product: version.get_str("product").unwrap_or_default().to_string(),
            _processes: processes,
            _profile: profile,
            _signals: signals,
        })
    }
}

/// `darwinFast` of chrome-launcher, without its search of the Launch Services database.
fn find(env: Env, cwd: &Path, applications: &Path) -> Option<PathBuf> {
    let named = ["CHROME_PATH", "LIGHTHOUSE_CHROMIUM_PATH"]
        .into_iter()
        .filter_map(|name| var(env, name))
        .map(|path| cwd.join(os(path)));
    let own = var(env, "HOME").map(|home| Path::new(&os(home)).join("Applications"));
    let installed = [Some(applications.to_path_buf()), own]
        .into_iter()
        .flatten()
        .flat_map(|dir| {
            ["Google Chrome Canary", "Google Chrome"]
                .map(|name| dir.join(format!("{name}.app/Contents/MacOS/{name}")))
        });
    named.chain(installed).find(|path| path.exists())
}

fn arguments(dir: &Path, options: &Options) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    if !options.ignore_default_flags {
        args.extend(DEFAULT_FLAGS.iter().map(OsString::from));
    }
    args.push("--remote-debugging-pipe".into());
    let mut profile = OsString::from("--user-data-dir=");
    profile.push(dir);
    args.push(profile);
    let flags = options.flags.iter().map(|flag| os(flag));
    if options.ignore_default_flags {
        args.push(DISABLE_FEATURES.into());
    }
    // Without this and without a flag of the user Chrome opens a window (027 D3).
    if var(options.env, "HEADLESS").is_some() {
        args.push("--headless".into());
    }
    args.extend(flags);
    // Only the last flag of a name counts for Chrome.
    let last = args.iter_mut().rev().find_map(|arg| {
        let value = arg.as_bytes().strip_prefix(DISABLE_FEATURES.as_bytes())?;
        let separator = match value {
            b"" => "=",
            b"=" => "",
            [b'=', ..] => ",",
            _ => return None,
        };
        Some((arg, separator))
    });
    if let Some((arg, separator)) = last {
        arg.push(separator);
        arg.push(APP_COPY);
    }
    args.push("about:blank".into());
    args
}

fn environment(dir: &Path, env: Env) -> Vec<CString> {
    // Without the first, Chrome uses the crash database in the user's own profile. Without
    // the second, it leaves a directory for its socket behind.
    let own = [
        ("BREAKPAD_DUMP_LOCATION", dir.join("Crashpad")),
        ("MAC_CHROMIUM_TMPDIR", dir.to_path_buf()),
    ];
    let mut out: Vec<CString> = env
        .iter()
        .filter(|(name, _)| !own.iter().any(|(n, _)| n == name))
        .map(|(name, value)| sys::cstr(&format!("{name}={value}")))
        .collect();
    out.extend(own.iter().map(|(name, path)| {
        let mut entry = OsString::from(format!("{name}="));
        entry.push(path);
        cstring(entry)
    }));
    out
}

fn cstring(s: impl Into<OsString>) -> CString {
    // None of these strings can have a NUL in it: they were C strings before.
    CString::new(s.into().into_vec()).unwrap_or_default()
}

/// A pipe whose ends are above the numbers that Chrome gets, and close on exec.
fn pipe() -> Result<(OwnedFd, OwnedFd), Error> {
    let failed = || Error::Failed(format!("pipe: {}", std::io::Error::last_os_error()));
    let (read, write) = sys::pipe_cloexec().ok_or_else(failed)?;
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(read), OwnedFd::from_raw_fd(write)) };
    let high = |fd: &OwnedFd| match sys::dup_cloexec(fd.as_raw_fd()) {
        -1 => Err(failed()),
        fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
    };
    Ok((high(&read)?, high(&write)?))
}

/// Chrome in a process group of its own, with the pipe as descriptors 3 and 4 and nothing
/// else of rush.
fn start(
    program: &Path,
    dir: &Path,
    options: &Options,
) -> Result<(Processes, std::fs::File, std::fs::File), Error> {
    let (chrome_reads, to) = pipe()?;
    let (from, chrome_writes) = pipe()?;
    let path = cstring(program);
    let mut args = vec![path.clone()];
    args.extend(arguments(dir, options).into_iter().map(cstring));
    let env = environment(dir, options.env);
    let pointers = |strings: &[CString]| -> Vec<*mut libc::c_char> {
        strings
            .iter()
            .map(|s| s.as_ptr().cast_mut())
            .chain([std::ptr::null_mut()])
            .collect()
    };
    let null = CString::from(c"/dev/null");
    let out = cstring(dir.join("chrome-out.log"));
    let err = cstring(dir.join("chrome-err.log"));
    let write = libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND;
    let mut pid = 0;
    let error = unsafe {
        let mut actions: libc::posix_spawn_file_actions_t = std::mem::zeroed();
        libc::posix_spawn_file_actions_init(&mut actions);
        for (fd, path, flags) in [
            (0, &null, libc::O_RDONLY),
            (1, &out, write),
            (2, &err, write),
        ] {
            libc::posix_spawn_file_actions_addopen(&mut actions, fd, path.as_ptr(), flags, 0o600);
        }
        for (from, fd) in [(&chrome_reads, 3), (&chrome_writes, 4)] {
            libc::posix_spawn_file_actions_adddup2(&mut actions, from.as_raw_fd(), fd);
        }
        let mut attr: libc::posix_spawnattr_t = std::mem::zeroed();
        libc::posix_spawnattr_init(&mut attr);
        let mut signals: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        libc::posix_spawnattr_setsigmask(&mut attr, &signals);
        libc::sigfillset(&mut signals);
        libc::posix_spawnattr_setsigdefault(&mut attr, &signals);
        libc::posix_spawnattr_setpgroup(&mut attr, 0);
        let flags = libc::POSIX_SPAWN_SETPGROUP
            | libc::POSIX_SPAWN_SETSIGMASK
            | libc::POSIX_SPAWN_SETSIGDEF
            | libc::POSIX_SPAWN_CLOEXEC_DEFAULT;
        libc::posix_spawnattr_setflags(&mut attr, flags as libc::c_short);
        let error = libc::posix_spawn(
            &mut pid,
            path.as_ptr(),
            &actions,
            &attr,
            pointers(&args).as_ptr(),
            pointers(&env).as_ptr(),
        );
        libc::posix_spawnattr_destroy(&mut attr);
        libc::posix_spawn_file_actions_destroy(&mut actions);
        error
    };
    if error != 0 {
        return Err(Error::Failed(format!(
            "cannot start {}: {}",
            program.display(),
            sys::strerror(error)
        )));
    }
    let processes = Processes {
        leader: pid,
        dir: dir.to_path_buf(),
    };
    Ok((processes, to.into(), from.into()))
}

/// What to say when Chrome ends or closes the pipe before it answers.
fn ended_early(pid: libc::pid_t, dir: &Path) -> String {
    // The pipe can close a moment before the process is gone.
    let until = Instant::now() + Duration::from_secs(1);
    let exit = loop {
        match cdp::exit_of(pid) {
            None if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            exit => break exit,
        }
    };
    let mut message = match exit {
        Some(exit) => format!("Chrome ended before it was ready ({exit})."),
        None => "Chrome closed the connection before it was ready.".to_string(),
    };
    for line in last_lines(&dir.join("chrome-err.log")) {
        message.push('\n');
        message.push_str(&line);
    }
    message
}

fn last_lines(path: &Path) -> Vec<String> {
    const BYTES: u64 = 4096;
    const LINES: usize = 5;
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(BYTES)))?;
        let mut bytes = Vec::new();
        file.take(BYTES).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let bytes = read().unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(LINES)..]
        .iter()
        // Nothing here may control the terminal.
        .map(|line| line.replace(|c: char| c.is_control(), " "))
        .collect()
}

/// Chrome and what it started. `leader` is a child of rush and the leader of the group.
struct Processes {
    leader: libc::pid_t,
    dir: PathBuf,
}

impl Drop for Processes {
    fn drop(&mut self) {
        // Nobody waited for the leader yet, so its number is still that of our group.
        unsafe { libc::kill(-self.leader, libc::SIGKILL) };
        let start = Instant::now();
        let mut reaped = false;
        while start.elapsed() < Duration::from_secs(5) {
            reaped = reaped
                || unsafe { libc::waitpid(self.leader, std::ptr::null_mut(), libc::WNOHANG) } != 0;
            // The crash handler leaves the group. It ends by itself after Chrome.
            let left = if reaped { self.left() } else { Vec::new() };
            if reaped && left.is_empty() {
                return;
            }
            if start.elapsed() > Duration::from_secs(1) {
                for pid in left {
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        sys::err(&format!(
            "lighthouse: Chrome (process {}) did not end",
            self.leader
        ));
    }
}

impl Processes {
    fn left(&self) -> Vec<libc::pid_t> {
        const PROC_PGRP_ONLY: u32 = 2;
        let group = list(PROC_PGRP_ONLY, self.leader as u32);
        if group.is_empty() {
            users_of(&self.dir)
        } else {
            group
        }
    }
}

fn list(kind: u32, id: u32) -> Vec<libc::pid_t> {
    let size = std::mem::size_of::<libc::pid_t>();
    let mut pids: Vec<libc::pid_t> = vec![0; 1024];
    loop {
        let bytes = (pids.len() * size) as libc::c_int;
        let got = unsafe { libc::proc_listpids(kind, id, pids.as_mut_ptr().cast(), bytes) };
        let count = got.max(0) as usize / size;
        if count < pids.len() {
            pids.truncate(count);
            pids.retain(|&pid| pid > 0);
            return pids;
        }
        pids.resize(pids.len() * 2, 0);
    }
}

/// The processes with an argument `--<name>=<dir>` or `--<name>=<dir>/<path>`: those of the
/// Chrome that uses the profile. A process that only reads a file in it is not one.
fn users_of(dir: &Path) -> Vec<libc::pid_t> {
    const PROC_UID_ONLY: u32 = 4;
    let mut buffer = vec![0u8; 1 << 20];
    let dir = dir.as_os_str().as_bytes();
    let mut pids = list(PROC_UID_ONLY, unsafe { libc::geteuid() });
    pids.retain(|&pid| {
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut size = buffer.len();
        let read = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                3,
                buffer.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        read == 0 && argv(&buffer[..size]).any(|arg| names(arg, dir))
    });
    pids
}

/// The arguments in what `KERN_PROCARGS2` gives: their number, the path of the program,
/// NULs, the arguments, and then the environment.
fn argv(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let (count, rest) = data.split_first_chunk().unwrap_or((&[0; 4], &[]));
    let path = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    let rest = &rest[path..];
    let start = rest.iter().position(|&b| b != 0).unwrap_or(rest.len());
    rest[start..]
        .split(|&b| b == 0)
        .take(i32::from_ne_bytes(*count).max(0) as usize)
}

fn names(arg: &[u8], dir: &[u8]) -> bool {
    let Some(at) = arg.iter().position(|&b| b == b'=') else {
        return false;
    };
    arg.starts_with(b"--")
        && arg[at + 1..]
            .strip_prefix(dir)
            .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
}

/// The directory for the profile of Chrome, its logs and all else that it writes.
struct Profile {
    dir: PathBuf,
}

impl Profile {
    fn create(env: Env, cwd: &Path) -> Result<Profile, Error> {
        let base = match var(env, "TMPDIR") {
            Some(dir) => cwd.join(os(dir)),
            None => system_temp_dir(),
        };
        let failed = |path: &Path, e: std::io::Error| {
            Error::Failed(format!("cannot use {}: {e}", path.display()))
        };
        // Chrome gives its crash handler the path without links.
        let base = base.canonicalize().map_err(|e| failed(&base, e))?;
        remove_stale(&base);
        let mut template = cstring(base.join(format!("{PREFIX}XXXXXXX"))).into_bytes_with_nul();
        if unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) }.is_null() {
            return Err(failed(&base, std::io::Error::last_os_error()));
        }
        template.pop();
        let profile = Profile {
            dir: OsString::from_vec(template).into(),
        };
        let owner = profile.dir.join(OWNER);
        std::fs::write(&owner, std::process::id().to_string()).map_err(|e| failed(&owner, e))?;
        Ok(profile)
    }
}

/// Not `std::env::temp_dir`, which looks at the environment of rush and not of the command.
fn system_temp_dir() -> PathBuf {
    let mut buffer = [0u8; libc::PATH_MAX as usize];
    let size = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    // The size has the NUL at the end in it.
    match size {
        2.. if size <= buffer.len() => OsString::from_vec(buffer[..size - 1].to_vec()).into(),
        _ => "/tmp".into(),
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        for _ in 0..10 {
            match std::fs::remove_dir_all(&self.dir) {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(Duration::from_millis(250)),
            }
        }
        sys::err(&format!(
            "lighthouse: could not delete the temporary directory {}",
            self.dir.display()
        ));
    }
}

/// Remove the profiles of runs that ended without a cleanup, such as by SIGKILL. Whatever
/// may be in use, or is not certainly of rush, stays.
fn remove_stale(base: &Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().as_bytes().starts_with(PREFIX.as_bytes()) {
            continue;
        }
        let dir = entry.path();
        let own = dir.symlink_metadata().is_ok_and(|m| {
            m.is_dir()
                && m.uid() == unsafe { libc::geteuid() }
                && m.permissions().mode() & 0o7777 == 0o700
        });
        if own && owner_is_gone(&dir) && users_of(&dir).is_empty() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

fn owner_is_gone(dir: &Path) -> bool {
    let pid = std::fs::read_to_string(dir.join(OWNER))
        .ok()
        .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
        .filter(|&pid| pid > 0);
    pid.is_some_and(|pid| unsafe { libc::kill(pid, 0) } != 0 && sys::errno() == libc::ESRCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_is_found_in_the_order_of_chrome_launcher() {
        let dir = std::env::temp_dir().join(format!("rush-chrome-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let program = |root: &str, name: &str| {
            let path = dir.join(format!("{root}/{name}.app/Contents/MacOS/{name}"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            path
        };
        let set = |name: &str, value: &str| (name.to_string(), value.to_string());
        let home = set("HOME", dir.join("home").to_str().unwrap());
        let applications = dir.join("Applications");
        let find = |env: &[(String, String)]| find(env, &dir, &applications);
        assert_eq!(find(std::slice::from_ref(&home)), None);
        let mut want = Vec::new();
        // From the last choice to the first.
        for (root, name) in [
            ("home/Applications", "Google Chrome"),
            ("home/Applications", "Google Chrome Canary"),
            ("Applications", "Google Chrome"),
            ("Applications", "Google Chrome Canary"),
        ] {
            want.push(program(root, name));
            assert_eq!(find(std::slice::from_ref(&home)), want.last().cloned());
        }
        std::fs::write(dir.join("a"), "").unwrap();
        std::fs::write(dir.join("b"), "").unwrap();
        let named = |a: &str| {
            [
                home.clone(),
                set("LIGHTHOUSE_CHROMIUM_PATH", "b"),
                set("CHROME_PATH", a),
            ]
        };
        assert_eq!(find(&named("a")), Some(dir.join("a")));
        assert_eq!(find(&named("missing")), Some(dir.join("b")));
        assert_eq!(find(&named("")), Some(dir.join("b")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_an_option_with_the_directory_names_it() {
        let dir = b"/t/lighthouse.a";
        for (arg, want) in [
            (&b"--user-data-dir=/t/lighthouse.a"[..], true),
            (b"--database=/t/lighthouse.a/Crashpad", true),
            (b"--user-data-dir=/t/lighthouse.ab", false),
            (b"/t/lighthouse.a/chrome-err.log", false),
            (b"--x", false),
        ] {
            assert_eq!(names(arg, dir), want, "{}", String::from_utf8_lossy(arg));
        }
    }

    #[test]
    fn the_arguments_of_a_process_are_not_its_environment() {
        let data = b"\x02\0\0\0/bin/x\0\0\0\0x\0--a=/t\0--b=/t\0PATH=/bin\0";
        let args: Vec<&[u8]> = argv(data).collect();
        assert_eq!(args, [&b"x"[..], b"--a=/t"]);
        assert_eq!(argv(b"").count(), 0);
        assert_eq!(argv(b"\x02\0\0\0").filter(|a| !a.is_empty()).count(), 0);
    }
}
