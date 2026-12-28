// Included inside the macOS daemon. Only the lock owner reads or writes checkpoints.
use std::{
    fs, io,
    os::unix::{fs::PermissionsExt, io::AsRawFd},
};
fn private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || m.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "expected private directory {}",
            path.display()
        )));
    }
    Ok(())
}
fn atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    publish(&stage(path, data)?, path)
}
/// Writes `data` under a temporary name next to `path`, for `publish`.
fn stage(path: &Path, data: &[u8]) -> io::Result<PathBuf> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let written = write_new(&tmp, data);
    if written.is_err() {
        // A part of a file would only take space, on a disk that may be full.
        let _ = fs::remove_file(&tmp);
    }
    written.map(|()| tmp)
}
fn write_new(tmp: &Path, data: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(tmp)?;
    f.write_all(data)?;
    f.sync_all()
}
fn publish(tmp: &Path, path: &Path) -> io::Result<()> {
    fs::rename(tmp, path)?;
    fs::File::open(path.parent().unwrap())?.sync_all()
}
/// Keeps the checkpoint `from` as `to`, without writing its content again: a second name
/// of one file, which `atomic` then replaces and never changes.
fn keep(from: &Path, to: &Path) -> io::Result<()> {
    let tmp = to.with_extension(format!("link.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    if fs::hard_link(from, &tmp).is_err() {
        // A file system without hard links.
        return atomic(to, &fs::read(from)?);
    }
    let renamed = fs::rename(&tmp, to);
    // A rename onto another name of the same file does nothing.
    let _ = fs::remove_file(&tmp);
    renamed
}
/// Replaces `stats.json`, which is written every 2 s, so that no reader sees a part of it.
/// A new file each time costs the file system many times its size, so two files swap their
/// names. Nothing is synced: it is a copy of the `status` reply, and a restart reads
/// `state.json` (#351).
fn swap_in(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::FileExt;
    let next = path.with_extension("next");
    let f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&next)?;
    f.write_all_at(data, 0)?;
    f.set_len(data.len() as u64)?;
    let name = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
    let (from, to) = (name(&next)?, name(path)?);
    // Only two files swap: anything else that has the name is left as it is.
    let swapped = fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        && unsafe {
            libc::renameatx_np(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_SWAP,
            )
        } == 0;
    if swapped {
        return Ok(());
    }
    // The first write, or a file system that cannot swap.
    fs::rename(next, path)
}
fn rows<'a>(j: &'a Json, key: &str) -> &'a [Json] {
    j.get(key).and_then(Json::as_array).unwrap_or_default()
}
fn valid_summary(j: &Json) -> bool {
    [
        "total_calls",
        "total_cpu_us",
        "total_wall_us",
        "estimated_saved_cpu_us",
        "gate_limit",
        "total_gate_wait_us",
        "rush_ext_calls",
        "rush_daemon_calls",
        "rush_inproc_calls",
        "blocked_calls",
        "fallback_zsh_calls",
        "fallback_sh_calls",
        "fallback_bash_calls",
    ]
    .iter()
    .all(|k| j.get_u64(k).is_some())
        && j.get_u64("gate_limit") != Some(0)
}
impl DaemonState {
    fn restore(&mut self, path: PathBuf) -> io::Result<()> {
        private_dir(&path)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.join("state.lock"))?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        self.state_lock = Some(lock);
        self.import(&path)?;
        self.store = path;
        self.history.load(self.store.join("history"), minute())?;
        let mut damaged = false;
        for name in [
            "state.json",
            "state.previous.json",
            "legacy.json",
            "stats.json",
        ] {
            let legacy = matches!(name, "legacy.json" | "stats.json");
            if legacy && damaged {
                break;
            }
            let p = if name == "stats.json" {
                self.dir.join(name)
            } else {
                self.store.join(name)
            };
            let data = match fs::read_to_string(&p) {
                Ok(s) => s,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let Ok(j) = Json::parse(&data) else {
                // With `stats.next` it is the unsynced copy of a daemon that writes a
                // checkpoint first, not the state of an older rush.
                if name == "stats.json" && p.with_extension("next").exists() {
                    continue;
                }
                damaged = true;
                continue;
            };
            if !legacy && j.get("schema").is_some() && j.get_u64("schema") != Some(1) {
                return Err(io::Error::other("unsupported Rush checkpoint schema"));
            }
            if !valid_summary(&j) || (!legacy && j.get_u64("schema") != Some(1)) {
                damaged = true;
                continue;
            }
            if let Some(current) = j.get("current") {
                if self.history.decode_open(current, minute()).is_err() {
                    damaged = true;
                    continue;
                }
                if j.get("build").and_then(|b| b.get_str("build_id")) == Some(env!("RUSH_BUILD_ID"))
                {
                    self.history.upgrade = j.get_u64("upgrade").unwrap_or_else(minute);
                }
            }
            self.primary_valid = name == "state.json";
            // The backup can have the list of a daemon that others followed since.
            if name == "state.json" {
                self.read_running(&j);
            }
            self.legacy = legacy || j.get_bool("legacy") == Some(true);
            macro_rules! load{($($field:ident),*)=>{$(self.$field=j.get_u64(stringify!($field)).unwrap() as _;)*}}
            load!(
                total_calls,
                total_cpu_us,
                total_wall_us,
                estimated_saved_cpu_us,
                gate_limit,
                total_gate_wait_us,
                rush_ext_calls,
                rush_daemon_calls,
                rush_inproc_calls,
                blocked_calls,
                fallback_zsh_calls,
                fallback_sh_calls,
                fallback_bash_calls
            );
            self.requests = Requests::read(&j);
            for f in rows(&j, "top_forms") {
                let (Some(form), Some(route)) = (f.get_str("form"), f.get_str("route")) else {
                    continue;
                };
                self.forms.insert(
                    (form.into(), route.into()),
                    FormStats {
                        route: route.into(),
                        count: f.get_u64("count").unwrap_or_default(),
                        total_cpu_us: f.get_u64("total_cpu_us").unwrap_or_default(),
                        total_wall_us: f.get_u64("total_wall_us").unwrap_or_default(),
                        max_wall_us: f.get_u64("max_wall_us").unwrap_or_default(),
                    },
                );
            }
            self.limit_forms();
            for f in rows(&j, "top_fallbacks") {
                if let (Some(r), Some(n)) = (f.get_str("reason"), f.get_u64("count")) {
                    self.fallbacks.insert(r.into(), n);
                }
            }
            for f in rows(&j, "git_fallbacks") {
                if let (Some(c), Some(r), Some(n)) = (
                    git_name(f, "command"),
                    git_name(f, "reason"),
                    f.get_u64("count"),
                ) {
                    self.git_fallbacks.insert((c, r), n);
                }
            }
            for f in rows(&j, "forge_fallbacks") {
                if let (Some(c), Some(r), Some(n)) = (
                    git_name(f, "command"),
                    git_name(f, "reason"),
                    f.get_u64("count"),
                ) {
                    self.forge_fallbacks.insert((c, r), n);
                }
            }
            return Ok(());
        }
        if damaged {
            Err(io::Error::other("no valid Rush checkpoint"))
        } else {
            Ok(())
        }
    }
    fn checkpoint(&mut self) -> io::Result<()> {
        let Json::Object(mut fields) = self.summary(usize::MAX) else {
            unreachable!()
        };
        fields.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                "daemon_pid"
                    | "uptime_secs"
                    | "sessions"
                    | "gate_active"
                    | "gate_queued"
                    | "state_ok"
                    | "history_skipped"
                    | "active_commands"
                    | "http_pending"
                    | "upgrading"
                    | "candidate"
                    | "import"
            )
        });
        fields.push(("current".into(), self.history.save(minute())?));
        fields.push(("upgrade".into(), number(self.history.upgrade)));
        fields.push(("schema".into(), Json::Int(1)));
        if let Some(running) = self.running_json() {
            fields.push(("running".into(), running));
        }
        let primary = self.store.join("state.json");
        // The new checkpoint is on disk before the backup changes: a full disk leaves
        // two files, not two names of one.
        let new = stage(&primary, Json::Object(fields).to_json_string().as_bytes())?;
        let kept = match self.primary_valid {
            true => keep(&primary, &self.store.join("state.previous.json")),
            false => Ok(()),
        };
        if let Err(e) = kept.and_then(|()| publish(&new, &primary)) {
            // It is as large as the state, on a disk that may be full.
            let _ = fs::remove_file(&new);
            return Err(e);
        }
        self.primary_valid = true;
        Ok(())
    }
}
