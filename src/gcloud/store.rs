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

use std::fmt;
use std::path::{Path, PathBuf};

use crate::ipc::Json;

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
    /// Does not eagerly create database files for read-only callers; database
    /// files and parent directories are created on write with restrictive
    /// permissions (`0o700` dirs, `0o600` files).
    pub(crate) fn open(config_dir: &Path) -> Result<Self, StoreError> {
        if config_dir.as_os_str().is_empty() {
            return Err(StoreError::InvalidPath(
                "gcloud config directory path is empty".into(),
            ));
        }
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

    /// Return the sorted list of account identifiers stored in `credentials.db`.
    pub(crate) fn accounts(&self) -> Result<Vec<String>, StoreError> {
        Err(StoreError::Io(
            "store::Store::accounts not implemented".into(),
        ))
    }

    /// Load the stored credential JSON for `account` from `credentials.db`.
    pub(crate) fn credential(&self, _account: &str) -> Result<Option<Json>, StoreError> {
        Err(StoreError::Io(
            "store::Store::credential not implemented".into(),
        ))
    }

    /// Persist a credential JSON for `account` to `credentials.db` and update
    /// `legacy_credentials/<account>/` (`adc.json` and `.boto`).
    pub(crate) fn save_credential(&self, _account: &str, _cred: &Json) -> Result<(), StoreError> {
        Err(StoreError::Io(
            "store::Store::save_credential not implemented".into(),
        ))
    }

    /// Remove `account` from `credentials.db`, `access_tokens.db`, and
    /// `legacy_credentials/<account>/`.
    pub(crate) fn remove(&self, _account: &str) -> Result<(), StoreError> {
        Err(StoreError::Io(
            "store::Store::remove not implemented".into(),
        ))
    }

    /// Load the cached short-lived token entry for `account` from `access_tokens.db`.
    pub(crate) fn access_token(&self, _account: &str) -> Result<Option<CachedToken>, StoreError> {
        Err(StoreError::Io(
            "store::Store::access_token not implemented".into(),
        ))
    }

    /// Store an access token and its UTC Unix expiry timestamp (seconds since
    /// epoch) for `account` in `access_tokens.db`, preserving any existing
    /// `id_token` / `rapt_token` columns.
    pub(crate) fn save_access_token(
        &self,
        _account: &str,
        _token: &str,
        _expiry: i64,
    ) -> Result<(), StoreError> {
        Err(StoreError::Io(
            "store::Store::save_access_token not implemented".into(),
        ))
    }

    /// Store a full [`CachedToken`] (including optional `id_token` and
    /// `rapt_token`) for `account` in `access_tokens.db`.
    pub(crate) fn save_cached_token(
        &self,
        _account: &str,
        _cached: &CachedToken,
    ) -> Result<(), StoreError> {
        Err(StoreError::Io(
            "store::Store::save_cached_token not implemented".into(),
        ))
    }

    /// Delete any cached token entry for `account` from `access_tokens.db`.
    pub(crate) fn remove_access_token(&self, _account: &str) -> Result<(), StoreError> {
        Err(StoreError::Io(
            "store::Store::remove_access_token not implemented".into(),
        ))
    }

    /// Read `application_default_credentials.json` if present.
    pub(crate) fn read_adc(&self) -> Result<Option<Json>, StoreError> {
        Err(StoreError::Io(
            "store::Store::read_adc not implemented".into(),
        ))
    }

    /// Atomically write `application_default_credentials.json` with `0o600`
    /// permissions, returning its path.
    pub(crate) fn write_adc(&self, _adc: &Json) -> Result<PathBuf, StoreError> {
        Err(StoreError::Io(
            "store::Store::write_adc not implemented".into(),
        ))
    }

    /// Remove `application_default_credentials.json`. Returns `Ok(true)` if the
    /// file existed and was removed, `Ok(false)` if it did not exist.
    pub(crate) fn remove_adc(&self) -> Result<bool, StoreError> {
        Err(StoreError::Io(
            "store::Store::remove_adc not implemented".into(),
        ))
    }
}
