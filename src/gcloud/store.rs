//! SQLite and file-backed credential storage compatible with Google Cloud SDK
//! 594.0.1 (`credentials.db`, `access_tokens.db`,
//! `application_default_credentials.json`, and `legacy_credentials/<account>/`).
//!
//! Uses runtime `dlopen` of the system `libsqlite3` (no extra Rust crate) and
//! is only loaded when credential storage is actually accessed, keeping zero
//! startup overhead for all other commands.
//!
//! Ported in part from Google Cloud SDK 594.0.1 (Apache-2.0, Copyright Google LLC):
//! - `lib/googlecloudsdk/core/credentials/creds.py`
//! - `lib/googlecloudsdk/core/credentials/store.py`
//! - `lib/googlecloudsdk/core/config.py`

#![allow(dead_code)]

use std::collections::BTreeSet;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use crate::ipc::{self, Json};

// ---------------------------------------------------------------------------
// Public Types
// ---------------------------------------------------------------------------

/// Errors returned by [`Store`] operations.
///
/// Messages are guaranteed never to include secret material (access tokens,
/// refresh tokens, ID tokens, client secrets, or private keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StoreError {
    /// System `libsqlite3` could not be loaded via `dlopen`.
    LibraryUnavailable(String),
    /// A SQLite operation failed with the given SQLite error code and sanitized message.
    Sqlite { code: i32, message: String },
    /// Filesystem I/O or permission enforcement failed.
    Io(String),
    /// Credential JSON is malformed or missing required fields.
    InvalidCredential(String),
    /// Invalid configuration directory or account identifier.
    InvalidPath(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::LibraryUnavailable(msg) => {
                write!(f, "sqlite3 library unavailable: {msg}")
            }
            StoreError::Sqlite { code, message } => {
                write!(f, "sqlite3 error ({code}): {message}")
            }
            StoreError::Io(msg)
            | StoreError::InvalidCredential(msg)
            | StoreError::InvalidPath(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for StoreError {}

/// Short-lived token cache entry stored in `access_tokens.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedToken {
    /// OAuth2 bearer access token.
    pub(crate) token: String,
    /// UTC Unix timestamp (seconds since epoch) when `token` expires.
    pub(crate) expiry: Option<i64>,
    /// Optional OIDC ID token (JWT) cached alongside the access token.
    pub(crate) id_token: Option<String>,
    /// Optional Reauth Proof Token (RAPT).
    pub(crate) rapt_token: Option<String>,
}

// ---------------------------------------------------------------------------
// Runtime `dlopen` bindings for system `libsqlite3`
// ---------------------------------------------------------------------------

const SQLITE_OK: c_int = 0;
const SQLITE_BUSY: c_int = 5;
const SQLITE_LOCKED: c_int = 6;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;

const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;

const SQLITE_TEXT: c_int = 3;
const SQLITE_BLOB: c_int = 4;
const SQLITE_NULL: c_int = 5;

const SQLITE_TRANSIENT: isize = -1;
const SQLITE_BUSY_TIMEOUT_MS: c_int = 5000;

type FnOpenV2 =
    unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type FnCloseV2 = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnBusyTimeout = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnExec = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_void,
    *mut c_void,
    *mut *mut c_char,
) -> c_int;
type FnFree = unsafe extern "C" fn(*mut c_void);
type FnPrepareV2 = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    c_int,
    *mut *mut c_void,
    *mut *const c_char,
) -> c_int;
type FnBindText = unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, isize) -> c_int;
type FnBindNull = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnStep = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnColumnType = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
type FnColumnBlob = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
type FnColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnFinalize = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnErrmsg = unsafe extern "C" fn(*mut c_void) -> *const c_char;

struct SqliteLib {
    _handle: *mut c_void,
    open_v2: FnOpenV2,
    close_v2: FnCloseV2,
    busy_timeout: FnBusyTimeout,
    exec: FnExec,
    free: FnFree,
    prepare_v2: FnPrepareV2,
    bind_text: FnBindText,
    bind_null: FnBindNull,
    step: FnStep,
    column_type: FnColumnType,
    column_text: FnColumnText,
    column_blob: FnColumnBlob,
    column_bytes: FnColumnBytes,
    finalize: FnFinalize,
    errmsg: FnErrmsg,
}

unsafe impl Send for SqliteLib {}
unsafe impl Sync for SqliteLib {}

static SQLITE_LIB: OnceLock<Result<SqliteLib, String>> = OnceLock::new();

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    let ptr = libc::dlsym(handle, name.as_ptr());
    if ptr.is_null() {
        return Err(format!("dlsym failed for {}", name.to_string_lossy()));
    }
    Ok(std::mem::transmute_copy(&ptr))
}

fn sqlite_lib() -> Result<&'static SqliteLib, StoreError> {
    #[cfg(not(target_os = "macos"))]
    {
        Err(StoreError::LibraryUnavailable(
            "native sqlite3 credential store is only supported on macOS".into(),
        ))
    }
    #[cfg(target_os = "macos")]
    SQLITE_LIB
        .get_or_init(|| unsafe {
            // Only load the system library by exact absolute path; never use
            // relative names or candidates influenced by DYLD_*.
            let handle = libc::dlopen(
                c"/usr/lib/libsqlite3.dylib".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
            if handle.is_null() {
                return Err("dlopen(/usr/lib/libsqlite3.dylib) failed".into());
            }
            Ok(SqliteLib {
                _handle: handle,
                open_v2: load_sym(handle, c"sqlite3_open_v2")?,
                close_v2: load_sym(handle, c"sqlite3_close_v2")?,
                busy_timeout: load_sym(handle, c"sqlite3_busy_timeout")?,
                exec: load_sym(handle, c"sqlite3_exec")?,
                free: load_sym(handle, c"sqlite3_free")?,
                prepare_v2: load_sym(handle, c"sqlite3_prepare_v2")?,
                bind_text: load_sym(handle, c"sqlite3_bind_text")?,
                bind_null: load_sym(handle, c"sqlite3_bind_null")?,
                step: load_sym(handle, c"sqlite3_step")?,
                column_type: load_sym(handle, c"sqlite3_column_type")?,
                column_text: load_sym(handle, c"sqlite3_column_text")?,
                column_blob: load_sym(handle, c"sqlite3_column_blob")?,
                column_bytes: load_sym(handle, c"sqlite3_column_bytes")?,
                finalize: load_sym(handle, c"sqlite3_finalize")?,
                errmsg: load_sym(handle, c"sqlite3_errmsg")?,
            })
        })
        .as_ref()
        .map_err(|e| StoreError::LibraryUnavailable(e.clone()))
}

struct Db {
    lib: &'static SqliteLib,
    raw: *mut c_void,
}

impl Db {
    fn open(path: &Path, writable: bool) -> Result<Self, StoreError> {
        let lib = sqlite_lib()?;
        let c_path = path_to_cstring(path)?;
        let flags = if writable {
            SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE
        } else {
            SQLITE_OPEN_READONLY
        };
        let mut raw = ptr::null_mut();
        let rc = unsafe { (lib.open_v2)(c_path.as_ptr(), &mut raw, flags, ptr::null()) };
        if rc != SQLITE_OK {
            let msg = if raw.is_null() {
                "failed to open sqlite database".into()
            } else {
                let s = unsafe { cstr_lossy((lib.errmsg)(raw)) };
                unsafe {
                    (lib.close_v2)(raw);
                }
                ipc::redact_secrets(&s)
            };
            return Err(StoreError::Sqlite {
                code: rc,
                message: msg,
            });
        }
        unsafe {
            (lib.busy_timeout)(raw, SQLITE_BUSY_TIMEOUT_MS);
        }
        Ok(Self { lib, raw })
    }

    fn errmsg(&self) -> String {
        let msg = unsafe { cstr_lossy((self.lib.errmsg)(self.raw)) };
        ipc::redact_secrets(&msg)
    }

    fn exec(&self, sql: &str) -> Result<(), StoreError> {
        let c_sql = CString::new(sql)
            .map_err(|_| StoreError::InvalidPath("SQL statement contains NUL".into()))?;
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let rc = unsafe {
            (self.lib.exec)(
                self.raw,
                c_sql.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                &mut err_ptr,
            )
        };
        if !err_ptr.is_null() {
            let msg = unsafe { cstr_lossy(err_ptr) };
            unsafe {
                (self.lib.free)(err_ptr.cast());
            }
            if rc != SQLITE_OK {
                return Err(StoreError::Sqlite {
                    code: rc,
                    message: ipc::redact_secrets(&msg),
                });
            }
        }
        if rc != SQLITE_OK {
            return Err(StoreError::Sqlite {
                code: rc,
                message: self.errmsg(),
            });
        }
        Ok(())
    }

    fn prepare(&self, sql: &str) -> Result<Stmt<'_>, StoreError> {
        let c_sql = CString::new(sql)
            .map_err(|_| StoreError::InvalidPath("SQL statement contains NUL".into()))?;
        let mut stmt = ptr::null_mut();
        let rc = unsafe {
            (self.lib.prepare_v2)(
                self.raw,
                c_sql.as_ptr(),
                sql.len() as c_int,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK || stmt.is_null() {
            return Err(StoreError::Sqlite {
                code: rc,
                message: self.errmsg(),
            });
        }
        Ok(Stmt {
            db: self,
            raw: stmt,
        })
    }

    /// Execute a write closure inside `BEGIN IMMEDIATE` ... `COMMIT`, retrying
    /// briefly on transient `SQLITE_BUSY` / `SQLITE_LOCKED` contention.
    fn with_immediate_tx<T, F>(&self, mut f: F) -> Result<T, StoreError>
    where
        F: FnMut(&Db) -> Result<T, StoreError>,
    {
        for attempt in 0..8 {
            match self.exec("BEGIN IMMEDIATE") {
                Ok(()) => {}
                Err(StoreError::Sqlite { code, .. })
                    if (code == SQLITE_BUSY || code == SQLITE_LOCKED) && attempt < 7 =>
                {
                    thread::sleep(Duration::from_millis(25 * (attempt as u64 + 1)));
                    continue;
                }
                Err(e) => return Err(e),
            }
            match f(self) {
                Ok(v) => {
                    if let Err(e) = self.exec("COMMIT") {
                        let _ = self.exec("ROLLBACK");
                        return Err(e);
                    }
                    return Ok(v);
                }
                Err(e) => {
                    let _ = self.exec("ROLLBACK");
                    return Err(e);
                }
            }
        }
        Err(StoreError::Sqlite {
            code: SQLITE_BUSY,
            message: "database is locked".into(),
        })
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                (self.lib.close_v2)(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

struct Stmt<'a> {
    db: &'a Db,
    raw: *mut c_void,
}

impl Stmt<'_> {
    fn bind_text(&self, idx: c_int, val: &str) -> Result<(), StoreError> {
        let rc = unsafe {
            (self.db.lib.bind_text)(
                self.raw,
                idx,
                val.as_ptr().cast(),
                val.len() as c_int,
                SQLITE_TRANSIENT,
            )
        };
        if rc != SQLITE_OK {
            return Err(StoreError::Sqlite {
                code: rc,
                message: self.db.errmsg(),
            });
        }
        Ok(())
    }

    fn bind_opt_text(&self, idx: c_int, val: Option<&str>) -> Result<(), StoreError> {
        match val {
            Some(s) => self.bind_text(idx, s),
            None => {
                let rc = unsafe { (self.db.lib.bind_null)(self.raw, idx) };
                if rc != SQLITE_OK {
                    return Err(StoreError::Sqlite {
                        code: rc,
                        message: self.db.errmsg(),
                    });
                }
                Ok(())
            }
        }
    }

    fn step(&self) -> Result<c_int, StoreError> {
        let rc = unsafe { (self.db.lib.step)(self.raw) };
        if rc == SQLITE_ROW || rc == SQLITE_DONE {
            Ok(rc)
        } else {
            Err(StoreError::Sqlite {
                code: rc,
                message: self.db.errmsg(),
            })
        }
    }

    fn col_text_or_blob(&self, col: c_int) -> Option<String> {
        let ty = unsafe { (self.db.lib.column_type)(self.raw, col) };
        if ty == SQLITE_NULL {
            return None;
        }
        let len = unsafe { (self.db.lib.column_bytes)(self.raw, col) };
        if len < 0 {
            return None;
        }
        let ptr = if ty == SQLITE_BLOB {
            unsafe { (self.db.lib.column_blob)(self.raw, col) }
        } else {
            unsafe { (self.db.lib.column_text)(self.raw, col) }
        };
        if ptr.is_null() {
            return (ty == SQLITE_TEXT || ty == SQLITE_BLOB).then(String::new);
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
        String::from_utf8(slice.to_vec()).ok()
    }
}

impl Drop for Stmt<'_> {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                (self.db.lib.finalize)(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

unsafe fn cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

fn path_to_cstring(path: &Path) -> Result<CString, StoreError> {
    use std::os::unix::ffi::OsStrExt;
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| StoreError::InvalidPath("path contains NUL byte".into()))
}

// ---------------------------------------------------------------------------
// Schema Constants & Private File Helpers
// ---------------------------------------------------------------------------

const ACCESS_TOKEN_COLUMNS: &[(&str, &str)] = &[
    ("account_id", "TEXT PRIMARY KEY"),
    ("access_token", "TEXT"),
    ("token_expiry", "TIMESTAMP"),
    ("rapt_token", "TEXT"),
    ("id_token", "TEXT"),
    ("regional_access_boundary", "TEXT"),
    ("regional_access_boundary_expiry", "TIMESTAMP"),
];

fn ensure_private_dir(dir: &Path) -> Result<(), StoreError> {
    match fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(StoreError::Io(format!(
                "path {} is not a directory",
                dir.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(StoreError::Io(format!(
                "cannot inspect directory {}: {e}",
                dir.display()
            )));
        }
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(dir)
        .map_err(|e| StoreError::Io(format!("cannot create directory {}: {e}", dir.display())))
}

/// Create an empty private (`0o600`) file if absent (never truncating an
/// existing database), or tighten permissions to at most `0o600` (never
/// widening an existing tighter mode such as `0o400`).
/// SQLite copies the main database's mode bits to `-journal` / `-wal` / `-shm`.
fn privatize_db_file(path: &Path) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let current = fs::metadata(path)
                .map_err(|e| StoreError::Io(format!("cannot stat {}: {e}", path.display())))?
                .permissions()
                .mode();
            if current & 0o200 == 0 {
                return Err(StoreError::Io(format!(
                    "database file {} is read-only",
                    path.display()
                )));
            }
            let target = current & 0o600;
            if current & 0o777 != target {
                fs::set_permissions(path, fs::Permissions::from_mode(target)).map_err(|e| {
                    StoreError::Io(format!(
                        "cannot tighten permissions on {}: {e}",
                        path.display()
                    ))
                })?;
            }
        }
        Err(e) => {
            return Err(StoreError::Io(format!(
                "cannot create {}: {e}",
                path.display()
            )));
        }
    }
    tighten_side_files(path);
    Ok(())
}

fn tighten_side_files(db_path: &Path) {
    let base = db_path.as_os_str().to_string_lossy();
    for suffix in ["-journal", "-wal", "-shm"] {
        let side = PathBuf::from(format!("{base}{suffix}"));
        if let Ok(meta) = fs::metadata(&side) {
            let current = meta.permissions().mode();
            let target = current & 0o600;
            if current & 0o777 != target {
                let _ = fs::set_permissions(&side, fs::Permissions::from_mode(target));
            }
        }
    }
}

/// Atomically write `content` to `dest` with permissions capped at `0o600`.
/// When overwriting an existing file, preserves its mode without ever widening
/// it, and creates the temp file with that exact mode from creation.
fn write_private_file(dest: &Path, content: &[u8]) -> Result<(), StoreError> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = dest
        .parent()
        .ok_or_else(|| StoreError::InvalidPath(format!("no parent for {}", dest.display())))?;
    ensure_private_dir(parent)?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| StoreError::InvalidPath(format!("invalid filename {}", dest.display())))?;

    let target_mode = fs::symlink_metadata(dest)
        .ok()
        .filter(|m| m.file_type().is_file())
        .map(|m| m.permissions().mode() & 0o600)
        .unwrap_or(0o600);

    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.rush-tmp-{pid}-{seq}"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(target_mode)
        .open(&tmp)
        .map_err(|e| StoreError::Io(format!("cannot create temp file {}: {e}", tmp.display())))?;

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(content)?;
        file.flush()?;
        file.sync_data()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(StoreError::Io(format!(
            "cannot write {}: {e}",
            dest.display()
        )));
    }
    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(StoreError::Io(format!(
            "cannot replace {}: {e}",
            dest.display()
        )));
    }
    Ok(())
}

fn validate_account(account: &str) -> Result<(), StoreError> {
    if account.is_empty()
        || account == "."
        || account == ".."
        || account.contains('/')
        || account.contains('\\')
        || account.contains('\0')
        || account.chars().any(char::is_control)
    {
        return Err(StoreError::InvalidPath(format!(
            "invalid account identifier: {account:?}"
        )));
    }
    Ok(())
}

fn sort_json(v: &mut Json) {
    match v {
        Json::Object(entries) => {
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (_, val) in entries {
                sort_json(val);
            }
        }
        Json::Array(arr) => arr.iter_mut().for_each(sort_json),
        _ => {}
    }
}

/// Format JSON identically to Python's `json.dumps(obj, sort_keys=True, indent=2, separators=(',', ': '))`.
fn format_sdk_json(val: &Json) -> String {
    let mut sorted = val.clone();
    sort_json(&mut sorted);
    let mut out = String::new();
    crate::gcloud::write_json_pretty(&sorted, 0, &mut out);
    out
}

// ---------------------------------------------------------------------------
// UTC Timestamp Formatting & Parsing (Python `sqlite3` PARSE_DECLTYPES)
// ---------------------------------------------------------------------------

pub(crate) fn format_utc_timestamp(epoch: i64) -> String {
    let t = epoch as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::gmtime_r(&t, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

pub(crate) fn parse_utc_timestamp(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    let trimmed = trimmed
        .strip_suffix('Z')
        .or_else(|| trimmed.strip_suffix("+00:00"))
        .unwrap_or(trimmed);
    // Strip optional fractional seconds (`.123456`)
    let core = trimmed.split('.').next()?;
    if core.len() != 19 || !core.is_ascii() {
        return None;
    }
    let b = core.as_bytes();
    if b[4] != b'-'
        || b[7] != b'-'
        || !(b[10] == b' ' || b[10] == b'T')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year: i32 = core[0..4].parse().ok()?;
    let mon: i32 = core[5..7].parse().ok()?;
    let mday: i32 = core[8..10].parse().ok()?;
    let hour: i32 = core[11..13].parse().ok()?;
    let min: i32 = core[14..16].parse().ok()?;
    let sec: i32 = core[17..19].parse().ok()?;
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&mon)
        || !(1..=31).contains(&mday)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = mon - 1;
    tm.tm_mday = mday;
    tm.tm_hour = hour;
    tm.tm_min = min;
    tm.tm_sec = sec;
    Some(unsafe { libc::timegm(&mut tm) } as i64)
}

// ---------------------------------------------------------------------------
// Store Implementation
// ---------------------------------------------------------------------------

const KNOWN_LEGACY_FILES: &[&str] = &[
    "singlestore_bq.json",
    ".boto",
    "private_key.p12",
    "adc.json",
];
const STALE_LEGACY_FILES: &[&str] = &["singlestore_bq.json", "private_key.p12"];

/// Cross-process exclusive lock shared between token refresh, `activate`,
/// `login`, and `revoke` (`<config_dir>/.rush_token_refresh.lock`, `0o600`).
///
/// Lock order is strictly: `RefreshLock` first, then `config_sentinel`.
pub(crate) struct RefreshLock {
    _file: std::fs::File,
}

impl RefreshLock {
    pub(crate) fn acquire(config_dir: &Path) -> Result<Self, StoreError> {
        use std::os::fd::AsRawFd;
        ensure_private_dir(config_dir)?;
        let lock_path = config_dir.join(".rush_token_refresh.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| {
                StoreError::Io(format!(
                    "cannot open refresh lock {}: {e}",
                    lock_path.display()
                ))
            })?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(StoreError::Io(format!(
                "cannot lock {}: {}",
                lock_path.display(),
                std::io::Error::last_os_error()
            )));
        }
        Ok(Self { _file: file })
    }
}

/// Request for the shared credential-activation write sequence (steps 1–6)
/// used by both `auth activate-service-account` and `auth login` (Work C).
pub(crate) struct ActivateWriteRequest<'a> {
    pub(crate) account: &'a str,
    pub(crate) cred: &'a Json,
    pub(crate) token: Option<&'a CachedToken>,
    pub(crate) update_adc: bool,
    pub(crate) configuration: Option<&'a str>,
    pub(crate) project: Option<&'a str>,
    pub(crate) activate: bool,
}

/// Successful completion of steps 1–6 (`cache_warning` is `Some` when step 6
/// failed to save the new token cache, which is exit 0 with warning).
pub(crate) struct ActivateWriteOutcome {
    pub(crate) cache_warning: Option<String>,
}

/// Exact step at which the shared credential-activation write sequence stopped.
/// No automatic rollback is performed; callers print exact state & remediation.
pub(crate) enum ActivateWriteError {
    Step1TokenClear(StoreError),
    Step2Credential(StoreError),
    Step3Legacy(StoreError),
    Step4Adc(StoreError),
    Step5Config(String),
}

fn is_dir_not_empty_err(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENOTEMPTY) | Some(libc::EEXIST))
}

/// Distinguish `NotFound` (`Ok(None)`) from every other inspection error
/// (`Err(StoreError::Io)` naming `path`). Follows symlinks when `follow` is true.
fn path_state(path: &Path, follow: bool) -> Result<Option<fs::Metadata>, StoreError> {
    let res = if follow {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    };
    match res {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(StoreError::Io(format!(
            "cannot inspect {}: {e}",
            path.display()
        ))),
    }
}

fn access_mode_ok(path: &Path, mode: libc::c_int) -> Result<(), StoreError> {
    let c = CString::new(path.as_os_str().to_string_lossy().as_bytes())
        .map_err(|_| StoreError::InvalidPath(format!("invalid path: {}", path.display())))?;
    let rc = unsafe { libc::access(c.as_ptr(), mode) };
    if rc == 0 {
        Ok(())
    } else {
        Err(StoreError::Io(format!(
            "cannot write {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        )))
    }
}

/// Read-only check verifying the nearest existing directory of `path` is a
/// writable/searchable directory, without creating or modifying anything.
pub(crate) fn check_parent_dir_writable(path: &Path) -> Result<(), StoreError> {
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir.as_os_str().is_empty() {
            return access_mode_ok(Path::new("."), libc::W_OK | libc::X_OK);
        }
        match path_state(dir, true)? {
            Some(meta) => {
                if !meta.is_dir() {
                    return Err(StoreError::Io(format!(
                        "path {} is not a directory",
                        dir.display()
                    )));
                }
                return access_mode_ok(dir, libc::W_OK | libc::X_OK);
            }
            None => {
                cur = dir.parent();
            }
        }
    }
    Err(StoreError::InvalidPath(format!(
        "no existing parent directory for {}",
        path.display()
    )))
}

fn check_db_file_writable(path: &Path) -> Result<(), StoreError> {
    match path_state(path, true)? {
        Some(meta) => {
            if !meta.is_file() {
                return Err(StoreError::Io(format!(
                    "database path {} is not a regular file",
                    path.display()
                )));
            }
            if meta.permissions().mode() & 0o200 == 0 {
                return Err(StoreError::Io(format!(
                    "database file {} is read-only",
                    path.display()
                )));
            }
            access_mode_ok(path, libc::R_OK | libc::W_OK)?;
            check_parent_dir_writable(path)?;
            Ok(())
        }
        None => check_parent_dir_writable(path),
    }
}

fn check_legacy_dir_state(dir: &Path) -> Result<bool, StoreError> {
    match path_state(dir, false)? {
        None => Ok(false),
        Some(meta) if !meta.is_dir() => Err(StoreError::Io(format!(
            "legacy credentials path {} is not a directory",
            dir.display()
        ))),
        Some(_) => Ok(true),
    }
}

/// Handle to a `gcloud` configuration directory's credential and token stores.
///
/// Reads and writes the same `credentials.db`, `access_tokens.db`,
/// `application_default_credentials.json`, and `legacy_credentials/<account>/`
/// files as Google Cloud SDK 594.0.1.
#[derive(Debug, Clone)]
pub(crate) struct Store {
    config_dir: PathBuf,
}

impl Store {
    /// Open a credential store rooted at `config_dir` (`$CLOUDSDK_CONFIG` or
    /// `$HOME/.config/gcloud`).
    ///
    /// Verifies `libsqlite3` availability without eagerly creating database
    /// files on read-only operations; database files and parent directories are
    /// created on write with restrictive permissions (`0o700` dirs, `0o600` files).
    pub(crate) fn open(config_dir: &Path) -> Result<Self, StoreError> {
        if config_dir.as_os_str().is_empty() {
            return Err(StoreError::InvalidPath(
                "gcloud config directory path is empty".into(),
            ));
        }
        let _ = sqlite_lib()?;
        Ok(Self {
            config_dir: config_dir.to_path_buf(),
        })
    }

    /// Return the root `gcloud` configuration directory path.
    pub(crate) fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// Return the path to `credentials.db`.
    pub(crate) fn credentials_db_path(&self) -> PathBuf {
        self.config_dir.join("credentials.db")
    }

    /// Return the path to `access_tokens.db`.
    pub(crate) fn access_tokens_db_path(&self) -> PathBuf {
        self.config_dir.join("access_tokens.db")
    }

    /// Return the path to `application_default_credentials.json`.
    pub(crate) fn adc_path(&self) -> PathBuf {
        self.config_dir.join("application_default_credentials.json")
    }

    /// Return the legacy credentials directory for `account`.
    pub(crate) fn legacy_credentials_dir(&self, account: &str) -> PathBuf {
        let dir_name = if account.is_empty() {
            "default".to_string()
        } else {
            account.replace(':', "")
        };
        self.config_dir.join("legacy_credentials").join(dir_name)
    }

    fn ensure_credentials_schema(db: &Db) -> Result<(), StoreError> {
        db.exec(
            r#"CREATE TABLE IF NOT EXISTS "credentials" (account_id TEXT PRIMARY KEY, value BLOB)"#,
        )
    }

    fn ensure_access_tokens_schema(db: &Db) -> Result<(), StoreError> {
        let mut existing = BTreeSet::new();
        {
            let stmt = db.prepare(r#"PRAGMA table_info("access_tokens")"#)?;
            while stmt.step()? == SQLITE_ROW {
                if let Some(name) = stmt.col_text_or_blob(1) {
                    existing.insert(name);
                }
            }
        }
        if existing.is_empty() {
            let ddl: Vec<String> = ACCESS_TOKEN_COLUMNS
                .iter()
                .map(|(n, ty)| format!("{n} {ty}"))
                .collect();
            db.exec(&format!(
                r#"CREATE TABLE IF NOT EXISTS "access_tokens" ({})"#,
                ddl.join(", ")
            ))
        } else {
            for &(name, ty) in ACCESS_TOKEN_COLUMNS {
                if !existing.contains(name) {
                    db.exec(&format!(
                        r#"ALTER TABLE "access_tokens" ADD COLUMN {name} {ty}"#
                    ))?;
                }
            }
            Ok(())
        }
    }

    /// Step 0 read-only check for shared credential storage (`credentials.db`,
    /// `access_tokens.db`, and optionally `application_default_credentials.json`).
    /// Never creates or modifies any file.
    pub(crate) fn check_common_write_targets(&self, check_adc: bool) -> Result<(), StoreError> {
        check_db_file_writable(&self.credentials_db_path())?;
        check_db_file_writable(&self.access_tokens_db_path())?;
        if check_adc {
            let adc = self.adc_path();
            if let Some(meta) = path_state(&adc, false)? {
                if meta.is_dir() {
                    return Err(StoreError::Io(format!(
                        "ADC path {} is a directory",
                        adc.display()
                    )));
                }
            }
            check_parent_dir_writable(&adc)?;
        }
        Ok(())
    }

    /// Step 0 read-only check for `legacy_credentials/<account>/` and known
    /// legacy filenames (symlinks are allowed; directories are rejected).
    /// Never creates or modifies any file.
    pub(crate) fn check_legacy_write_targets(&self, account: &str) -> Result<(), StoreError> {
        validate_account(account)?;
        let parent = self.config_dir.join("legacy_credentials");
        if check_legacy_dir_state(&parent)? {
            access_mode_ok(&parent, libc::W_OK | libc::X_OK)?;
            let dir = self.legacy_credentials_dir(account);
            if check_legacy_dir_state(&dir)? {
                access_mode_ok(&dir, libc::W_OK | libc::X_OK)?;
                for &name in KNOWN_LEGACY_FILES {
                    let p = dir.join(name);
                    if let Some(meta) = path_state(&p, false)? {
                        if meta.is_dir() {
                            return Err(StoreError::Io(format!(
                                "legacy credential path {} is a directory",
                                p.display()
                            )));
                        }
                    }
                }
            }
        } else {
            check_parent_dir_writable(&parent)?;
        }
        Ok(())
    }

    /// Step 0 read-only check verifying `application_default_credentials.json`
    /// can be inspected and removed (or is absent). Never creates or modifies files.
    pub(crate) fn check_adc_removable(&self) -> Result<(), StoreError> {
        let adc = self.adc_path();
        if let Some(meta) = path_state(&adc, false)? {
            if meta.is_dir() {
                return Err(StoreError::Io(format!(
                    "ADC path {} is a directory",
                    adc.display()
                )));
            }
            check_parent_dir_writable(&adc)?;
        }
        Ok(())
    }

    /// Return the sorted list of account identifiers stored in `credentials.db`.
    /// Only `NotFound` counts as absent; any other inspection error is returned.
    pub(crate) fn accounts(&self) -> Result<Vec<String>, StoreError> {
        let path = self.credentials_db_path();
        if path_state(&path, true)?.is_none() {
            return Ok(Vec::new());
        }
        let db = Db::open(&path, false)?;
        let stmt = match db.prepare(r#"SELECT account_id FROM "credentials" ORDER BY rowid"#) {
            Ok(s) => s,
            Err(StoreError::Sqlite { message, .. }) if message.contains("no such table") => {
                return Ok(Vec::new());
            }
            Err(e) => return Err(e),
        };
        let mut set = BTreeSet::new();
        while stmt.step()? == SQLITE_ROW {
            if let Some(formatted) = stmt.col_text_or_blob(0) {
                let principal = formatted.split('#').next().unwrap_or(&formatted);
                if !principal.is_empty() {
                    set.insert(principal.to_string());
                }
            }
        }
        Ok(set.into_iter().collect())
    }

    /// Load the stored credential JSON for `account` from `credentials.db`.
    /// Only `NotFound` counts as absent; any other inspection error is returned.
    pub(crate) fn credential(&self, account: &str) -> Result<Option<Json>, StoreError> {
        validate_account(account)?;
        let path = self.credentials_db_path();
        if path_state(&path, true)?.is_none() {
            return Ok(None);
        }
        let db = Db::open(&path, false)?;
        let stmt = match db.prepare(r#"SELECT value FROM "credentials" WHERE account_id = ?"#) {
            Ok(s) => s,
            Err(StoreError::Sqlite { message, .. }) if message.contains("no such table") => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        stmt.bind_text(1, account)?;
        if stmt.step()? != SQLITE_ROW {
            return Ok(None);
        }
        let Some(raw) = stmt.col_text_or_blob(0) else {
            return Err(StoreError::InvalidCredential(
                "stored credential row is NULL or non-UTF-8".into(),
            ));
        };
        let json = Json::parse_exact(&raw).map_err(|_| {
            StoreError::InvalidCredential("stored credential row is not valid JSON".into())
        })?;
        Ok(Some(json))
    }

    /// Shared credential-activation write sequence (steps 1–6) called by both
    /// `auth activate-service-account` and `auth login` (Work C).
    ///
    /// Runs under the existing `.rush_token_refresh.lock` (`RefreshLock` first,
    /// then `config_sentinel`). Stops immediately at the failing step with no
    /// automatic rollback. Step 6 cache write failure returns `Ok` with
    /// `cache_warning: Some(...)`.
    pub(crate) fn store_activated_credential(
        &self,
        req: &ActivateWriteRequest<'_>,
    ) -> Result<ActivateWriteOutcome, ActivateWriteError> {
        let _lock =
            RefreshLock::acquire(&self.config_dir).map_err(ActivateWriteError::Step1TokenClear)?;

        // Step 1: delete old token cache for this account first so an updated
        // credential can never reuse a stale token.
        self.remove_access_token(req.account)
            .map_err(ActivateWriteError::Step1TokenClear)?;

        // Step 2: write credentials.db.
        self.write_credential_db_only(req.account, req.cred)
            .map_err(ActivateWriteError::Step2Credential)?;

        // Step 3: update legacy_credentials/<account>/ (stale files removed,
        // adc.json and .boto written; symlinks replaced in place without
        // following them).
        self.write_legacy_credentials(req.account, req.cred)
            .map_err(ActivateWriteError::Step3Legacy)?;

        // Step 4: optional --update-adc write.
        if req.update_adc {
            self.write_adc(req.cred)
                .map_err(ActivateWriteError::Step4Adc)?;
        }

        // Step 5: write core/account (and optional core/project) atomically in
        // a single INI rewrite.
        if req.activate {
            let mut props: Vec<(&str, &str, &str)> = vec![("core", "account", req.account)];
            if let Some(proj) = req.project {
                props.push(("core", "project", proj));
            }
            crate::gcloud::config_write::set_properties(
                &self.config_dir,
                req.configuration,
                &props,
            )
            .map_err(|e| ActivateWriteError::Step5Config(e.to_string()))?;
        }

        // Step 6: best-effort write of the new token cache (failure is exit 0 + warning).
        let cache_warning = if let Some(tok) = req.token {
            self.save_cached_token(req.account, tok)
                .err()
                .map(|e| e.to_string())
        } else {
            None
        };
        Ok(ActivateWriteOutcome { cache_warning })
    }

    fn write_credential_db_only(&self, account: &str, cred: &Json) -> Result<(), StoreError> {
        validate_account(account)?;
        if cred.as_object().is_none() || cred.get_str("type").is_none() {
            return Err(StoreError::InvalidCredential(
                "credential JSON must be an object with a string 'type' field".into(),
            ));
        }
        let db_path = self.credentials_db_path();
        privatize_db_file(&db_path)?;
        let encoded = format_sdk_json(cred);
        let db = Db::open(&db_path, true)?;
        db.with_immediate_tx(|tx| {
            Self::ensure_credentials_schema(tx)?;
            let stmt =
                tx.prepare(r#"REPLACE INTO "credentials" (account_id, value) VALUES (?, ?)"#)?;
            stmt.bind_text(1, account)?;
            stmt.bind_text(2, &encoded)?;
            stmt.step()?;
            Ok(())
        })?;
        drop(db);
        tighten_side_files(&db_path);
        Ok(())
    }

    /// Persist a credential JSON for `account` to `credentials.db` and
    /// `legacy_credentials/<account>/` (`adc.json` and `.boto`).
    pub(crate) fn save_credential(&self, account: &str, cred: &Json) -> Result<(), StoreError> {
        self.write_credential_db_only(account, cred)?;
        self.write_legacy_credentials(account, cred)
    }

    fn write_legacy_credentials(&self, account: &str, cred: &Json) -> Result<(), StoreError> {
        let cred_type = cred.get_str("type").unwrap_or("");
        let dir = self.legacy_credentials_dir(account);
        let _ = check_legacy_dir_state(&dir)?;
        if cred_type == "gce" {
            return Ok(());
        }
        ensure_private_dir(&dir)?;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));

        // Refuse directories at known legacy filenames; symlinks are unlinked/replaced
        // in place without following them.
        for &name in KNOWN_LEGACY_FILES {
            let p = dir.join(name);
            if let Some(meta) = path_state(&p, false)? {
                if meta.is_dir() {
                    return Err(StoreError::Io(format!(
                        "legacy credential path {} is a directory",
                        p.display()
                    )));
                }
            }
        }

        // Remove stale legacy files first, matching SDK `_LegacyGenerator.WriteTemplate`.
        for &name in STALE_LEGACY_FILES {
            let p = dir.join(name);
            match fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(StoreError::Io(format!(
                        "cannot remove {}: {e}",
                        p.display()
                    )));
                }
            }
        }

        let adc_path = dir.join("adc.json");
        let boto_path = dir.join(".boto");
        match cred_type {
            "authorized_user" => {
                let mut fields = Vec::new();
                for k in [
                    "client_id",
                    "client_secret",
                    "refresh_token",
                    "universe_domain",
                ] {
                    if let Some(v) = cred.get_str(k) {
                        fields.push((k.to_string(), Json::Str(v.to_string())));
                    }
                }
                fields.push(("type".to_string(), Json::Str("authorized_user".to_string())));
                write_private_file(&adc_path, format_sdk_json(&Json::Object(fields)).as_bytes())?;

                let cid = cred.get_str("client_id").unwrap_or("");
                let secret = cred.get_str("client_secret").unwrap_or("");
                let refresh = cred.get_str("refresh_token").unwrap_or("");
                let boto = format!(
                    "[OAuth2]\nclient_id = {cid}\nclient_secret = {secret}\n\n[Credentials]\ngs_oauth2_refresh_token = {refresh}"
                );
                write_private_file(&boto_path, boto.as_bytes())?;
            }
            "service_account" => {
                let mut fields = Vec::new();
                for k in [
                    "client_email",
                    "private_key_id",
                    "private_key",
                    "client_id",
                    "token_uri",
                    "universe_domain",
                ] {
                    if let Some(v) = cred.get_str(k) {
                        fields.push((k.to_string(), Json::Str(v.to_string())));
                    }
                }
                fields.push(("type".to_string(), Json::Str("service_account".to_string())));
                write_private_file(&adc_path, format_sdk_json(&Json::Object(fields)).as_bytes())?;

                let boto = format!(
                    "[Credentials]\ngs_service_key_file = {}",
                    adc_path.display()
                );
                write_private_file(&boto_path, boto.as_bytes())?;
            }
            _ => {
                write_private_file(&adc_path, format_sdk_json(cred).as_bytes())?;
            }
        }
        Ok(())
    }

    /// Delete only the `credentials.db` row for `account`.
    /// Only `NotFound` counts as absent.
    pub(crate) fn remove_credential_row_only(&self, account: &str) -> Result<(), StoreError> {
        validate_account(account)?;
        let cred_db = self.credentials_db_path();
        if path_state(&cred_db, true)?.is_none() {
            return Ok(());
        }
        let db = Db::open(&cred_db, true)?;
        db.with_immediate_tx(|tx| {
            match tx.prepare(r#"DELETE FROM "credentials" WHERE account_id = ?"#) {
                Ok(stmt) => {
                    stmt.bind_text(1, account)?;
                    stmt.step()?;
                    Ok(())
                }
                Err(StoreError::Sqlite { message, .. }) if message.contains("no such table") => {
                    Ok(())
                }
                Err(e) => Err(e),
            }
        })?;
        drop(db);
        tighten_side_files(&cred_db);
        Ok(())
    }

    /// Delete only known legacy files (including symlinks masquerading as them,
    /// without following them) inside `legacy_credentials/<account>/`, then
    /// remove the directory only if empty. Never uses `remove_dir_all`.
    pub(crate) fn remove_legacy_known_files(&self, account: &str) -> Result<(), StoreError> {
        validate_account(account)?;
        let legacy_dir = self.legacy_credentials_dir(account);
        let Some(meta) = path_state(&legacy_dir, false)? else {
            return Ok(());
        };
        if !meta.is_dir() {
            return Err(StoreError::Io(format!(
                "legacy credentials path {} is not a directory",
                legacy_dir.display()
            )));
        }
        let mut leftover = Vec::new();
        for &name in KNOWN_LEGACY_FILES {
            let p = legacy_dir.join(name);
            match path_state(&p, false) {
                Ok(None) => {}
                Ok(Some(fm)) if fm.file_type().is_file() || fm.file_type().is_symlink() => {
                    if let Err(e) = fs::remove_file(&p) {
                        leftover.push(format!("{} ({e})", p.display()));
                    }
                }
                Ok(Some(_)) => {
                    leftover.push(format!("{} (is a directory)", p.display()));
                }
                Err(e) => {
                    leftover.push(format!("{} ({e})", p.display()));
                }
            }
        }
        if !leftover.is_empty() {
            return Err(StoreError::Io(format!(
                "could not remove legacy files: {}",
                leftover.join(", ")
            )));
        }
        match fs::remove_dir(&legacy_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound || is_dir_not_empty_err(&e) => {}
            Err(e) => {
                return Err(StoreError::Io(format!(
                    "cannot remove directory {}: {e}",
                    legacy_dir.display()
                )));
            }
        }
        Ok(())
    }

    /// Remove `account` from `access_tokens.db`, `credentials.db`, and known
    /// files inside `legacy_credentials/<account>/` (fixed order: token cache,
    /// then credential row, then legacy files).
    pub(crate) fn remove(&self, account: &str) -> Result<(), StoreError> {
        self.remove_access_token(account)?;
        self.remove_credential_row_only(account)?;
        self.remove_legacy_known_files(account)
    }

    /// Load the cached short-lived token entry for `account` from `access_tokens.db`.
    pub(crate) fn access_token(&self, account: &str) -> Result<Option<CachedToken>, StoreError> {
        validate_account(account)?;
        let path = self.access_tokens_db_path();
        if path_state(&path, true)?.is_none() {
            return Ok(None);
        }
        let db = Db::open(&path, false)?;
        let stmt = match db.prepare(
            r#"SELECT access_token, token_expiry, rapt_token, id_token FROM "access_tokens" WHERE account_id = ?"#,
        ) {
            Ok(s) => s,
            Err(StoreError::Sqlite { message, .. }) if message.contains("no such table") => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        stmt.bind_text(1, account)?;
        if stmt.step()? != SQLITE_ROW {
            return Ok(None);
        }
        let Some(token) = stmt.col_text_or_blob(0).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let expiry = stmt
            .col_text_or_blob(1)
            .and_then(|s| parse_utc_timestamp(&s));
        let rapt_token = stmt.col_text_or_blob(2).filter(|s| !s.is_empty());
        let id_token = stmt.col_text_or_blob(3).filter(|s| !s.is_empty());
        Ok(Some(CachedToken {
            token,
            expiry,
            id_token,
            rapt_token,
        }))
    }

    /// Store an access token and its UTC Unix expiry timestamp (seconds since
    /// epoch) for `account` in `access_tokens.db`, preserving any existing
    /// `id_token` / `rapt_token` columns.
    pub(crate) fn save_access_token(
        &self,
        account: &str,
        token: &str,
        expiry: i64,
    ) -> Result<(), StoreError> {
        self.save_cached_token(
            account,
            &CachedToken {
                token: token.to_string(),
                expiry: Some(expiry),
                id_token: None,
                rapt_token: None,
            },
        )
    }

    /// Store a full [`CachedToken`] (including optional `id_token` and
    /// `rapt_token`) for `account` in `access_tokens.db`.
    pub(crate) fn save_cached_token(
        &self,
        account: &str,
        cached: &CachedToken,
    ) -> Result<(), StoreError> {
        validate_account(account)?;
        let db_path = self.access_tokens_db_path();
        privatize_db_file(&db_path)?;
        let expiry_str = cached.expiry.map(format_utc_timestamp);
        let db = Db::open(&db_path, true)?;
        db.with_immediate_tx(|tx| {
            Self::ensure_access_tokens_schema(tx)?;
            let mut prev_rapt = None;
            let mut prev_id = None;
            let mut prev_rab = None;
            let mut prev_rab_exp = None;
            {
                let sel = tx.prepare(
                    r#"SELECT rapt_token, id_token, regional_access_boundary, regional_access_boundary_expiry FROM "access_tokens" WHERE account_id = ?"#,
                )?;
                sel.bind_text(1, account)?;
                if sel.step()? == SQLITE_ROW {
                    prev_rapt = sel.col_text_or_blob(0);
                    prev_id = sel.col_text_or_blob(1);
                    prev_rab = sel.col_text_or_blob(2);
                    prev_rab_exp = sel.col_text_or_blob(3);
                }
            }
            let rapt = cached.rapt_token.as_deref().or(prev_rapt.as_deref());
            let id_tok = cached.id_token.as_deref().or(prev_id.as_deref());
            let ins = tx.prepare(
                r#"REPLACE INTO "access_tokens" (account_id, access_token, token_expiry, rapt_token, id_token, regional_access_boundary, regional_access_boundary_expiry) VALUES (?, ?, ?, ?, ?, ?, ?)"#,
            )?;
            ins.bind_text(1, account)?;
            ins.bind_text(2, &cached.token)?;
            ins.bind_opt_text(3, expiry_str.as_deref())?;
            ins.bind_opt_text(4, rapt)?;
            ins.bind_opt_text(5, id_tok)?;
            ins.bind_opt_text(6, prev_rab.as_deref())?;
            ins.bind_opt_text(7, prev_rab_exp.as_deref())?;
            ins.step()?;
            Ok(())
        })?;
        drop(db);
        tighten_side_files(&db_path);
        Ok(())
    }

    /// Delete any cached token entry for `account` from `access_tokens.db`.
    pub(crate) fn remove_access_token(&self, account: &str) -> Result<(), StoreError> {
        validate_account(account)?;
        let path = self.access_tokens_db_path();
        if path_state(&path, true)?.is_none() {
            return Ok(());
        }
        let db = Db::open(&path, true)?;
        db.with_immediate_tx(|tx| {
            match tx.prepare(r#"DELETE FROM "access_tokens" WHERE account_id = ?"#) {
                Ok(stmt) => {
                    stmt.bind_text(1, account)?;
                    stmt.step()?;
                    Ok(())
                }
                Err(StoreError::Sqlite { message, .. }) if message.contains("no such table") => {
                    Ok(())
                }
                Err(e) => Err(e),
            }
        })?;
        drop(db);
        tighten_side_files(&path);
        Ok(())
    }

    /// Read `application_default_credentials.json` if present.
    pub(crate) fn read_adc(&self) -> Result<Option<Json>, StoreError> {
        let path = self.adc_path();
        if path_state(&path, true)?.is_none() {
            return Ok(None);
        }
        let text = crate::google::read_text(&path, 1024 * 1024).ok_or_else(|| {
            StoreError::Io(format!(
                "cannot read application default credentials file: {}",
                path.display()
            ))
        })?;
        let json = Json::parse_exact(&text).map_err(|_| {
            StoreError::InvalidCredential(format!(
                "application default credentials file is not valid JSON: {}",
                path.display()
            ))
        })?;
        Ok(Some(json))
    }

    /// Atomically write `application_default_credentials.json` with `0o600`
    /// permissions, returning its path.
    pub(crate) fn write_adc(&self, adc: &Json) -> Result<PathBuf, StoreError> {
        if adc.as_object().is_none() {
            return Err(StoreError::InvalidCredential(
                "ADC JSON must be an object".into(),
            ));
        }
        let path = self.adc_path();
        let text = format_sdk_json(adc);
        write_private_file(&path, text.as_bytes())?;
        Ok(path)
    }

    /// Remove `application_default_credentials.json`. Returns `Ok(true)` if the
    /// file existed and was removed, `Ok(false)` if it did not exist.
    pub(crate) fn remove_adc(&self) -> Result<bool, StoreError> {
        let path = self.adc_path();
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError::Io(format!(
                "cannot remove {}: {e}",
                path.display()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> (PathBuf, Store) {
        let dir =
            std::env::temp_dir().join(format!("rush-gcloud-store-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir).expect("open store");
        (dir, store)
    }

    #[test]
    fn utc_timestamp_roundtrip_and_formats() {
        for ts in [0, 1_700_000_000, 1_800_000_000, 2_524_608_000] {
            let s = format_utc_timestamp(ts);
            assert_eq!(parse_utc_timestamp(&s), Some(ts), "s={s}");
        }
        assert_eq!(
            parse_utc_timestamp("2027-01-01 12:34:56.789012"),
            parse_utc_timestamp("2027-01-01T12:34:56Z")
        );
        assert_eq!(parse_utc_timestamp("not-a-date"), None);
    }

    #[test]
    fn sqlite_credential_token_legacy_and_adc_roundtrip() {
        let (dir, store) = temp_store("roundtrip");
        assert!(store.accounts().unwrap().is_empty());
        assert_eq!(store.credential("alice@example.com").unwrap(), None);
        assert_eq!(store.access_token("alice@example.com").unwrap(), None);
        // Read-only queries do not create DB files.
        assert!(!store.credentials_db_path().exists());
        assert!(!store.access_tokens_db_path().exists());

        let cred = Json::parse_exact(
            r#"{"type":"authorized_user","client_id":"cid","client_secret":"csec","refresh_token":"1//rt","token_uri":"https://oauth2.googleapis.com/token","universe_domain":"googleapis.com"}"#,
        )
        .unwrap();
        store.save_credential("alice@example.com", &cred).unwrap();
        assert_eq!(store.accounts().unwrap(), vec!["alice@example.com"]);
        assert_eq!(
            store
                .credential("alice@example.com")
                .unwrap()
                .unwrap()
                .get_str("client_id"),
            Some("cid")
        );
        assert_eq!(
            fs::metadata(store.credentials_db_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(store
            .legacy_credentials_dir("alice@example.com")
            .join("adc.json")
            .exists());
        assert!(store
            .legacy_credentials_dir("alice@example.com")
            .join(".boto")
            .exists());

        store
            .save_cached_token(
                "alice@example.com",
                &CachedToken {
                    token: "ya29.tok1".into(),
                    expiry: Some(1_800_000_000),
                    id_token: Some("eyJ.id1.sig".into()),
                    rapt_token: Some("rapt1".into()),
                },
            )
            .unwrap();
        let got = store.access_token("alice@example.com").unwrap().unwrap();
        assert_eq!(got.token, "ya29.tok1");
        assert_eq!(got.expiry, Some(1_800_000_000));
        assert_eq!(got.id_token.as_deref(), Some("eyJ.id1.sig"));
        assert_eq!(got.rapt_token.as_deref(), Some("rapt1"));

        // save_access_token preserves existing id_token & rapt_token
        store
            .save_access_token("alice@example.com", "ya29.tok2", 1_800_003_600)
            .unwrap();
        let got2 = store.access_token("alice@example.com").unwrap().unwrap();
        assert_eq!(got2.token, "ya29.tok2");
        assert_eq!(got2.expiry, Some(1_800_003_600));
        assert_eq!(got2.id_token.as_deref(), Some("eyJ.id1.sig"));
        assert_eq!(got2.rapt_token.as_deref(), Some("rapt1"));

        // ADC roundtrip
        let adc = Json::parse_exact(
            r#"{"type":"authorized_user","client_id":"cid","client_secret":"csec","refresh_token":"1//adc"}"#,
        )
        .unwrap();
        let adc_path = store.write_adc(&adc).unwrap();
        assert_eq!(
            fs::metadata(&adc_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            store.read_adc().unwrap().unwrap().get_str("refresh_token"),
            Some("1//adc")
        );
        assert!(store.remove_adc().unwrap());
        assert!(!store.remove_adc().unwrap());

        // Remove cleans credentials.db, access_tokens.db, and legacy_credentials
        store.remove("alice@example.com").unwrap();
        assert!(store.accounts().unwrap().is_empty());
        assert_eq!(store.access_token("alice@example.com").unwrap(), None);
        assert!(!store.legacy_credentials_dir("alice@example.com").exists());

        // Path traversal rejected
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(store.credential(bad).is_err(), "{bad:?}");
        }

        // Overwriting an existing tighter-mode file preserves its mode (never widens)
        let ro_file = dir.join("tight.json");
        write_private_file(&ro_file, b"{}").unwrap();
        fs::set_permissions(&ro_file, fs::Permissions::from_mode(0o400)).unwrap();
        write_private_file(&ro_file, b"{\"ok\":true}").unwrap();
        assert_eq!(
            fs::metadata(&ro_file).unwrap().permissions().mode() & 0o777,
            0o400
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
