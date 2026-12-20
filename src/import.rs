// Included inside the macOS daemon. `rush --daemon --import-state <folder>` copies
// the state of an old installation. The source is only read; rush may create
// the old lock file in it.

/// No checkpoint or history file of rush is near this size.
const SOURCE_LIMIT: u64 = 64 * 1024 * 1024;

/// Marks history that was copied and that no `state.json` has closed yet.
const IMPORTING: &str = "importing";

enum ImportError {
    /// The source cannot be used. The daemon starts empty.
    Source(&'static str, String),
    /// The own state folder cannot be written. The daemon does not start.
    Own(io::Error),
}

impl From<io::Error> for ImportError {
    fn from(e: io::Error) -> Self {
        ImportError::Own(e)
    }
}

fn invalid(why: impl std::fmt::Display) -> ImportError {
    ImportError::Source("invalid", why.to_string())
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `false` when the folder does not exist. An error when it cannot be trusted.
fn source_dir(path: &Path) -> Result<bool, ImportError> {
    match fs::symlink_metadata(path) {
        Ok(_) if ipc::trusted_daemon_dir(path) => Ok(true),
        Ok(_) => Err(invalid(format!(
            "{} is not a private folder of this user",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(invalid(e)),
    }
}

/// Reads a regular file without following a link. `None` when it does not exist.
fn source_file(path: &Path) -> Result<Option<Vec<u8>>, ImportError> {
    use std::io::Read;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let mut file = match file {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(invalid(format!("{}: {e}", path.display()))),
    };
    let mut data = Vec::new();
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(invalid(format!("{} is not a file", path.display())));
    }
    // One byte more shows a file over the limit, also one that still grows.
    (&mut file)
        .take(SOURCE_LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(invalid)?;
    if data.len() as u64 > SOURCE_LIMIT {
        return Err(invalid(format!("{} is too large", path.display())));
    }
    Ok(Some(data))
}

/// The newest checkpoint of the source that loads, as `restore` would choose it.
fn source_checkpoint(source: &Path, names: &[&str]) -> Result<Vec<u8>, ImportError> {
    let mut damaged = false;
    for name in names {
        let Some(data) = source_file(&source.join(name))? else {
            continue;
        };
        let legacy = matches!(*name, "legacy.json" | "stats.json");
        let Ok(json) = Json::parse(&String::from_utf8_lossy(&data)) else {
            damaged = true;
            continue;
        };
        if !legacy && json.get("schema").is_some() && json.get_u64("schema") != Some(1) {
            return Err(invalid(format!("unknown schema in {name}")));
        }
        let minutes_load = json
            .get("current")
            .is_none_or(|c| History::default().decode(c, minute()).is_ok());
        if !valid_summary(&json)
            || (!legacy && json.get_u64("schema") != Some(1))
            || !minutes_load
        {
            damaged = true;
            continue;
        }
        let Json::Object(mut fields) = json else {
            unreachable!("a valid summary is an object")
        };
        fields.retain(|(k, _)| k != "schema" && k != "import" && !(legacy && k == "legacy"));
        fields.push(("schema".into(), Json::Int(1)));
        if legacy {
            fields.push(("legacy".into(), Json::Bool(true)));
        }
        return Ok(Json::Object(fields).to_json_string().into_bytes());
    }
    Err(if damaged {
        invalid("no valid checkpoint")
    } else {
        ImportError::Source("none", "no state file".into())
    })
}

/// Copies `source` into the empty `store`: the history first, `state.json` last.
fn import_from(source: &Path, store: &Path) -> Result<(), ImportError> {
    const STATE: [&str; 3] = ["state.json", "state.previous.json", "legacy.json"];
    // A trailing slash would follow a link to the folder.
    let source: PathBuf = source.components().collect();
    let source = source.as_path();
    if !source_dir(source)? {
        return Err(ImportError::Source("none", "no such folder".into()));
    }
    let (lock_name, names): (_, &[&str]) = if STATE.iter().any(|n| exists(&source.join(n))) {
        ("state.lock", &STATE)
    } else if exists(&source.join("stats.json")) {
        ("daemon.lock", &["stats.json"])
    } else {
        return Err(ImportError::Source("none", "no state file".into()));
    };
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source.join(lock_name))
        .map_err(invalid)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = io::Error::last_os_error();
        return Err(if e.kind() == io::ErrorKind::WouldBlock {
            ImportError::Source("locked", "the old daemon still runs".into())
        } else {
            invalid(e)
        });
    }

    let checkpoint = source_checkpoint(source, names)?;
    // Everything is read before the first write, so a bad file leaves no part.
    let mut history = Vec::new();
    let dir = source.join("history");
    if lock_name == "state.lock" && source_dir(&dir)? {
        for entry in fs::read_dir(&dir).map_err(invalid)? {
            let name = entry.map_err(invalid)?.file_name();
            if !is_history_file(&name.to_string_lossy()) {
                continue;
            }
            if let Some(data) = source_file(&dir.join(&name))? {
                history.push((name, data));
            }
        }
    }

    fs::File::create(store.join(IMPORTING))?;
    let own = store.join("history");
    private_dir(&own)?;
    for (name, data) in history {
        atomic(&own.join(name), &data)?;
    }
    atomic(&store.join("state.json"), &checkpoint)?;
    Ok(())
}

impl DaemonState {
    /// Runs under the locks of this daemon, before its history is loaded.
    fn import(&mut self, store: &Path) -> io::Result<()> {
        let own = ["state.json", "state.previous.json", "legacy.json"]
            .iter()
            .any(|n| exists(&store.join(n)));
        // An interrupted import left a part of another history. Remove it.
        // The mark exists only from the first copied file to the first use of
        // `state.json`, so without a state file all history here is that copy.
        if exists(&store.join(IMPORTING)) {
            if !own {
                if let Ok(entries) = fs::read_dir(store.join("history")) {
                    for entry in entries.flatten() {
                        if is_history_file(&entry.file_name().to_string_lossy()) {
                            fs::remove_file(entry.path())?;
                        }
                    }
                }
            }
            fs::remove_file(store.join(IMPORTING))?;
        }
        let Some(source) = self.import_source.take() else {
            return Ok(());
        };
        if own || exists(&self.dir.join("stats.json")) {
            self.import = Some("none");
            return Ok(());
        }
        self.import = Some(match import_from(&source, store) {
            Ok(()) => {
                fs::remove_file(store.join(IMPORTING))?;
                "ok"
            }
            Err(ImportError::Own(e)) => return Err(e),
            Err(ImportError::Source(result, why)) => {
                sys::err(&format!(
                    "import of {}: {result} ({why}); starting with an empty state",
                    source.display()
                ));
                result
            }
        });
        Ok(())
    }
}
