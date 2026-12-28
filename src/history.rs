use std::collections::BTreeMap;
const WEEK: u64 = 10080;
const KEYS: [&str; 10] = [
    "rush_inproc",
    "rush_daemon",
    "rush_ext",
    "blocked",
    "fallback_zsh",
    "fallback_bash",
    "fallback_sh",
    "cpu_us",
    "wall_us",
    "gate_wait_us",
];
fn minute() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 60
}
fn is_history_file(s: &str) -> bool {
    s.len() == 16
        && s.ends_with(".jsonl")
        && s.bytes().take(10).enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}
fn day(m: u64) -> String {
    let secs = (m * 60) as libc::time_t;
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    unsafe {
        libc::gmtime_r(&secs, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02}.jsonl",
        1900 + tm.tm_year,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}
/// Adds `lines` to the history file of one day. A part of a line that an earlier append
/// left is closed first, so it costs only itself.
fn append(path: &Path, lines: &str) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    let mut f = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(path)?;
    let len = f.metadata()?.len();
    let mut last = *b"\n";
    if len > 0 {
        f.read_exact_at(&mut last, len - 1)?;
    }
    let start: &[u8] = if last == *b"\n" { b"" } else { b"\n" };
    let written = f
        .write_all(&[start, lines.as_bytes()].concat())
        .and_then(|()| f.sync_all());
    if written.is_err() {
        let _ = f.set_len(len);
    }
    written?;
    if len == 0 {
        fs::File::open(path.parent().unwrap())?.sync_all()?;
    }
    Ok(())
}
fn number(n: u64) -> Json {
    Json::Int(n.min(i64::MAX as u64) as i64)
}
/// The position in `KEYS` of the counter for a route.
fn route_index(route: &str) -> usize {
    let route = match route {
        "rush_daemon_auth" => "rush_daemon",
        route => route,
    };
    KEYS[..7].iter().position(|r| *r == route).unwrap_or(2)
}
fn percent(part: u64, total: u64) -> Json {
    if total == 0 {
        Json::Null
    } else {
        Json::Float((1000. * part as f64 / total as f64).round() / 10.)
    }
}
/// The records that have a layer. The first five are how a request ended, and their sum is
/// the number of requests.
#[derive(Default, Clone, Copy)]
struct Requests([u64; 7]);
impl Requests {
    const KEYS: [&'static str; 7] = [
        "rush_inproc",
        "rush_daemon",
        "rush_ext",
        "blocked",
        "fallback",
        "outer",
        "bypass",
    ];
    fn record(&mut self, cmd: &ActiveCmd) {
        let at = match cmd.layer {
            None => return,
            Some(Layer::Request) => route_index(&cmd.route).min(4),
            Some(Layer::Outer) => 5,
            Some(Layer::Bypass) => 6,
        };
        self.0[at] = self.0[at].saturating_add(1);
    }
    fn add(&mut self, other: &Self) {
        for (a, b) in self.0.iter_mut().zip(other.0) {
            *a = a.saturating_add(b)
        }
    }
    /// `requests` in `fields`, when there is anything to show.
    fn write(&self, fields: &mut Vec<(String, Json)>) {
        if self.0 == [0; 7] {
            return;
        }
        let sum = |end: usize| self.0[..end].iter().fold(0u64, |a, b| a.saturating_add(*b));
        let mut own = vec![("total".into(), number(sum(5)))];
        let counts = Self::KEYS.iter().zip(self.0);
        own.extend(counts.map(|(k, n)| ((*k).into(), number(n))));
        let shares = [("m1", 4), ("m2", 2)].map(|(k, end)| (k.into(), percent(sum(end), sum(5))));
        own.splice(6..6, shares);
        fields.push(("requests".into(), Json::Object(own)));
    }
    /// All zero when `j` is from a version without the field.
    fn read(j: &Json) -> Self {
        let count = |k| j.get("requests").and_then(|r| r.get_u64(k)).unwrap_or(0);
        Requests(Self::KEYS.map(count))
    }
}
#[derive(Default, Clone)]
struct Counts {
    n: [u64; 10],
    requests: Requests,
    reasons: BTreeMap<String, u64>,
}
impl Counts {
    fn add(&mut self, c: &Self) {
        for (a, b) in self.n.iter_mut().zip(c.n) {
            *a = a.saturating_add(b)
        }
        self.requests.add(&c.requests);
        for (k, v) in &c.reasons {
            *self.reasons.entry(k.clone()).or_default() += v
        }
    }
    fn calls(&self) -> u64 {
        self.n[..7].iter().sum()
    }
    fn pct(&self, end: usize) -> Json {
        percent(self.n[..end].iter().sum(), self.calls())
    }
    fn json(&self) -> Json {
        let mut fields: Vec<_> = KEYS
            .iter()
            .zip(self.n)
            .map(|(k, n)| ((*k).into(), number(n)))
            .collect();
        let mut reasons: Vec<_> = self.reasons.iter().collect();
        reasons.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        fields.extend([
            ("calls".into(), number(self.calls())),
            ("m1".into(), self.pct(4)),
            ("m2".into(), self.pct(2)),
            ("fallbacks".into(), number(self.n[4..7].iter().sum())),
            (
                "reasons".into(),
                Json::Object(
                    reasons
                        .into_iter()
                        .map(|(k, v)| (k.clone(), number(*v)))
                        .collect(),
                ),
            ),
        ]);
        self.requests.write(&mut fields);
        Json::Object(fields)
    }
    fn read(j: &Json) -> Self {
        let mut c = Self {
            requests: Requests::read(j),
            ..Self::default()
        };
        for (k, n) in KEYS.iter().zip(&mut c.n) {
            *n = j.get_u64(k).unwrap_or(0)
        }
        if let Some(rs) = j.get("reasons").and_then(Json::as_object) {
            for (k, v) in rs {
                c.reasons.insert(k.clone(), v.as_u64().unwrap_or(0));
            }
        }
        c
    }
}
#[derive(Default)]
struct History {
    // A minute can contain multiple clients and a daemon upgrade.
    buckets: BTreeMap<u64, BTreeMap<(String, String), Counts>>,
    skipped: u64,
    upgrade: u64,
    last_saved: u64,
    /// The minutes that changed since they were read or appended.
    unsaved: std::collections::BTreeSet<u64>,
    /// The day of the oldest kept minute, when the files before it were last removed.
    pruned: Option<u64>,
    path: PathBuf,
}
impl History {
    fn touch(&mut self, m: u64) {
        self.unsaved.insert(m);
        self.buckets
            .entry(m)
            .or_default()
            .entry(("".into(), env!("RUSH_BUILD_ID").into()))
            .or_default();
    }
    fn record(&mut self, m: u64, cmd: &ActiveCmd, cpu: u64, wall: u64, wait: u64) {
        self.unsaved.insert(m);
        let c = self
            .buckets
            .entry(m)
            .or_default()
            .entry((cmd.build.clone(), env!("RUSH_BUILD_ID").into()))
            .or_default();
        let idx = route_index(&cmd.route);
        c.n[idx] += 1;
        c.requests.record(cmd);
        c.n[7] += cpu;
        c.n[8] += wall;
        c.n[9] += wait;
        if idx >= 4 && !cmd.reason.is_empty() {
            *c.reasons.entry(cmd.reason.clone()).or_default() += 1
        }
    }
    fn encode(&self, m: u64) -> Json {
        Json::Object(vec![
            ("minute".into(), number(m)),
            (
                "lanes".into(),
                Json::Array(
                    self.buckets[&m]
                        .iter()
                        .map(|((c, d), v)| {
                            Json::Array(vec![Json::Str(c.clone()), Json::Str(d.clone()), v.json()])
                        })
                        .collect(),
                ),
            ),
        ])
    }
    fn decode(&mut self, j: &Json, now: u64) -> io::Result<()> {
        let bad = || io::Error::other("invalid history");
        let m = j.get_u64("minute").ok_or_else(bad)?;
        if m > now || now - m >= WEEK {
            return Ok(());
        }
        let mut lanes = BTreeMap::new();
        for row in j.get("lanes").and_then(Json::as_array).ok_or_else(bad)? {
            let [c, d, v] = row.as_array().ok_or_else(bad)? else {
                return Err(bad());
            };
            lanes.insert(
                (
                    c.as_str().ok_or_else(bad)?.into(),
                    d.as_str().ok_or_else(bad)?.into(),
                ),
                Counts::read(v),
            );
        }
        self.buckets.insert(m, lanes);
        self.unsaved.insert(m);
        Ok(())
    }
    fn load(&mut self, path: PathBuf, now: u64) -> io::Result<()> {
        self.path = path;
        private_dir(&self.path)?;
        self.upgrade = now;
        for f in fs::read_dir(&self.path)? {
            let f = f?;
            let name = f.file_name().to_string_lossy().into_owned();
            if !is_history_file(&name) || !f.file_type()?.is_file() {
                continue;
            }
            if name < day(now.saturating_sub(WEEK - 1)) {
                fs::remove_file(f.path())?;
                continue;
            }
            // A damaged line, including invalid UTF-8, is a gap, not a
            // reason to drop other minutes or take the Gate offline.
            let bytes = fs::read(f.path())?;
            for raw in bytes.split(|c| *c == b'\n').filter(|raw| !raw.is_empty()) {
                let valid = std::str::from_utf8(raw)
                    .ok()
                    .and_then(|line| Json::parse(line).ok())
                    .is_some_and(|row| self.decode(&row, now).is_ok());
                if !valid {
                    self.skipped += 1;
                }
            }
        }
        self.unsaved.clear();
        Ok(())
    }
    /// Appends the completed minutes that are not in a file yet, and returns the current one.
    fn save(&mut self, now: u64) -> io::Result<Json> {
        self.touch(now);
        self.buckets.retain(|m, _| *m <= now);
        let cutoff = now.saturating_sub(WEEK - 1);
        self.buckets = self.buckets.split_off(&cutoff);
        self.unsaved.retain(|m| self.buckets.contains_key(m));
        // Set before the writes, so that a failed one does not come back at once.
        self.last_saved = now;
        // Once for each day, as `load` does: a file goes when its whole day is old.
        if self.pruned != Some(cutoff / 1440) {
            for f in fs::read_dir(&self.path)? {
                let f = f?;
                let name = f.file_name().to_string_lossy().into_owned();
                if is_history_file(&name) && name < day(cutoff) && f.file_type()?.is_file() {
                    fs::remove_file(f.path())?;
                }
            }
            self.pruned = Some(cutoff / 1440);
        }
        while let Some(&first) = self.unsaved.first().filter(|&&m| m < now) {
            let end = ((first / 1440 + 1) * 1440).min(now);
            let minutes: Vec<u64> = self.unsaved.range(first..end).copied().collect();
            let lines = minutes
                .iter()
                .map(|&m| self.encode(m).to_json_string() + "\n")
                .collect::<String>();
            append(&self.path.join(day(first)), &lines)?;
            for m in minutes {
                self.unsaved.remove(&m);
            }
        }
        Ok(self.encode(now))
    }
    /// The minute that a checkpoint holds. When a file of history has it too, the one
    /// with more calls counts: the checkpoint may be older, or newer after the clock went
    /// back.
    fn decode_open(&mut self, j: &Json, now: u64) -> io::Result<()> {
        let mut open = History::default();
        open.decode(j, now)?;
        let calls = |lanes: &BTreeMap<(String, String), Counts>| {
            lanes.values().map(Counts::calls).sum::<u64>()
        };
        for (m, lanes) in open.buckets {
            if self
                .buckets
                .get(&m)
                .is_none_or(|read| calls(&lanes) > calls(read))
            {
                self.buckets.insert(m, lanes);
                self.unsaved.insert(m);
            }
        }
        Ok(())
    }
    fn window(&self, end: u64, len: u64) -> Json {
        self.filtered_window(end, len, false)
    }
    fn filtered_window(&self, end: u64, len: u64, current_build: bool) -> Json {
        let start = end.saturating_sub(len);
        let mut sum = Counts::default();
        let mut versions = BTreeMap::<(String, String), Counts>::new();
        let width = len.div_ceil(30).max(1);
        let mut series = Vec::new();
        let mut covered = 0;
        let mut previous_daemon: Option<&str> = None;
        for a in (start..end).step_by(width as usize) {
            let mut bucket = Counts::default();
            let b = (a + width).min(end);
            let mut count = 0;
            let mut changed = false;
            for (_, lanes) in self.buckets.range(a..b) {
                count += 1;
                for (key, c) in lanes {
                    if current_build && key.1 != env!("RUSH_BUILD_ID") {
                        continue;
                    }
                    if key.0.is_empty() {
                        changed |= previous_daemon.is_some_and(|id| id != key.1);
                        previous_daemon = Some(&key.1);
                    }
                    if !key.0.is_empty() {
                        bucket.add(c);
                        versions.entry(key.clone()).or_default().add(c)
                    }
                }
            }
            sum.add(&bucket);
            covered += count;
            series.push(Json::Array(vec![
                number(a),
                bucket.pct(4),
                bucket.pct(2),
                number(count),
                number(b - a),
                Json::Bool(changed || (a..b).contains(&self.upgrade)),
            ]));
        }
        let Json::Object(mut fields) = sum.json() else {
            unreachable!()
        };
        fields.extend([
            ("start_minute".into(), number(start)),
            ("end_minute".into(), number(end)),
            ("minutes".into(), number(len)),
            ("covered".into(), number(covered)),
            ("series".into(), Json::Array(series)),
            (
                "versions".into(),
                Json::Array(
                    versions
                        .into_iter()
                        .map(|((client, daemon), v)| {
                            Json::Object(vec![
                                ("client".into(), Json::Str(client)),
                                ("daemon".into(), Json::Str(daemon)),
                                ("stats".into(), v.json()),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]);
        Json::Object(fields)
    }
    fn query(&self, req: &Json, now: u64) -> Json {
        let len = match req.get_u64("minutes").unwrap_or(30) {
            0 => (now.saturating_sub(self.upgrade) + 1).min(WEEK),
            n => n.min(WEEK),
        };
        let end = now + 1;
        Json::Object(vec![
            ("ok".into(), Json::Bool(true)),
            (
                "current".into(),
                self.filtered_window(end, len, req.get_u64("minutes") == Some(0)),
            ),
            ("previous".into(), self.window(end.saturating_sub(len), len)),
        ])
    }
}
impl DaemonState {
    fn extra_rpc(&mut self, op: &str, req: &Json) -> Option<String> {
        if let Some(r) = self.control(op, req) {
            return Some(r);
        }
        let mut response = match op {
            "history" => {
                let now = minute();
                self.history.touch(now);
                self.history.query(req, now)
            }
            "clear_history" => {
                let path = self.history.path.clone();
                let cleared = (|| -> io::Result<()> {
                    for item in fs::read_dir(&path)? {
                        let p = item?.path();
                        if p.file_name()
                            .is_some_and(|n| is_history_file(&n.to_string_lossy()))
                        {
                            fs::remove_file(p)?;
                        }
                    }
                    self.history = History {
                        path,
                        upgrade: minute(),
                        ..History::default()
                    };
                    self.checkpoint()?;
                    self.checkpoint()
                })();
                Json::Object(vec![("ok".into(), Json::Bool(cleared.is_ok()))])
            }
            _ => return None,
        }
        .to_json_string();
        response.push('\n');
        Some(response)
    }
}
#[cfg(test)]
#[test]
fn time_windows() {
    let mut h = History {
        upgrade: 14400,
        ..Default::default()
    };
    for m in [1, 14369, 14370, 14399, 14400] {
        h.touch(m);
    }
    let mut c = ActiveCmd {
        pid: 0,
        session_id: String::new(),
        start_mono_ns: 0,
        route: "rush_ext".into(),
        build: "a".into(),
        reason: String::new(),
        form: String::new(),
        exec_handoff: false,
        layer: None,
        born: None,
    };
    h.record(14370, &c, 1, 1, 0);
    h.record(14399, &c, 1, 1, 0);
    c.build = "b".into();
    c.route = "fallback_zsh".into();
    h.record(14400, &c, 1, 1, 0);
    let w = h.window(14401, 30);
    assert_eq!(w.get_u64("calls"), Some(2));
    assert_eq!(w.get_f64("m1"), Some(50.));
    assert_eq!(rows(&w, "versions").len(), 2);
    assert_eq!(h.window(14371, 30).get_u64("calls"), Some(1));
    assert_eq!(h.window(14401, WEEK).get_u64("covered"), Some(4));
    assert_ne!(day(14399), day(14400));
}

#[cfg(test)]
#[test]
fn rollover_retention_and_replay() {
    let path = std::env::temp_dir().join(format!("rush-history-test-{}", std::process::id()));
    let mut h = History::default();
    h.load(path.clone(), 14399).unwrap();
    h.touch(14399);
    h.save(14399).unwrap();
    h.touch(14400);
    let open = h.save(14400).unwrap();
    assert!(path.join(day(14399)).is_file());
    let mut restored = History::default();
    restored.load(path.clone(), 14400).unwrap();
    restored.decode(&open, 14400).unwrap();
    restored.decode(&open, 14400).unwrap();
    assert_eq!(restored.buckets.len(), 2);
    restored.save(14399 + WEEK).unwrap();
    assert!(!path.join(day(14399)).exists());
    assert!(path.join(day(14400)).exists());
    assert_eq!(
        restored.window(14400 + WEEK, WEEK).get_u64("covered"),
        Some(2)
    );
    fs::remove_dir_all(path).unwrap();
}

#[cfg(test)]
#[test]
fn a_completed_minute_is_appended_once() {
    use std::os::unix::fs::MetadataExt;
    let path = std::env::temp_dir().join(format!("rush-history-append-{}", std::process::id()));
    let start = 20 * 1440;
    let file = path.join(day(start));
    let lines = || fs::read_to_string(&file).unwrap().lines().count();
    let mut h = History::default();
    h.load(path.clone(), start).unwrap();
    h.touch(start);
    h.save(start).unwrap();
    h.save(start + 1).unwrap();
    let inode = fs::metadata(&file).unwrap().ino();
    let first = fs::read(&file).unwrap();
    h.save(start + 2).unwrap();
    h.save(start + 2).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
    assert!(fs::read(&file).unwrap().starts_with(&first));
    assert_eq!(lines(), 2);

    // An append that was cut off: the next minute starts on its own line.
    let mut cut = fs::read(&file).unwrap();
    cut.extend_from_slice(b"{\"minute\":");
    fs::write(&file, cut).unwrap();
    h.save(start + 3).unwrap();
    let mut restored = History::default();
    restored.load(path.clone(), start + 3).unwrap();
    assert_eq!((restored.buckets.len(), restored.skipped), (3, 1));
    // Minutes that were read from a file are not written again.
    let before = fs::read(&file).unwrap();
    restored.save(start + 3).unwrap();
    assert_eq!(fs::read(&file).unwrap(), before);

    // Old minutes leave memory. Their file goes when the whole day is old.
    restored.save(start + 1 + WEEK).unwrap();
    assert!(fs::read(&file).unwrap().starts_with(&before));
    assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
    assert!(restored.buckets.keys().all(|&m| m > start + 1));
    restored.save(start + 1440 + WEEK).unwrap();
    assert!(!file.exists());
    fs::remove_dir_all(path).unwrap();
}
