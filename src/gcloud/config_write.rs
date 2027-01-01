//! Reading, writing, and managing `gcloud` named configurations and INI
//! property files (`$CLOUDSDK_CONFIG/active_config`,
//! `$CLOUDSDK_CONFIG/configurations/config_<name>`, and `config_sentinel`).
//!
//! Ported in part from Google Cloud SDK 594.0.1 (Apache-2.0, Copyright Google LLC):
//! - `lib/googlecloudsdk/core/configurations/named_configs.py`
//! - `lib/googlecloudsdk/core/configurations/properties_file.py`
//! - `lib/googlecloudsdk/core/properties/parsers.py`

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConfigError {
    InvalidName(String),
    ReadOnlyConfiguration(String),
    NotFound(String),
    AlreadyExists(String),
    ActiveConfiguration(String),
    ActiveInFile(String),
    InvalidProperty(String),
    InvalidValue(String),
    Io(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::InvalidName(name) => write!(
                f,
                "Invalid name [{name}] for a configuration.  Except for special cases (NONE), configuration names start with a lower case letter and contain only lower case letters a-z, digits 0-9, and hyphens '-'."
            ),
            ConfigError::ReadOnlyConfiguration(name) => {
                write!(f, "Properties in configuration [{name}] cannot be set.")
            }
            ConfigError::NotFound(msg)
            | ConfigError::AlreadyExists(msg)
            | ConfigError::ActiveConfiguration(msg)
            | ConfigError::ActiveInFile(msg)
            | ConfigError::InvalidProperty(msg)
            | ConfigError::InvalidValue(msg)
            | ConfigError::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NamedConfig {
    pub(crate) name: String,
    pub(crate) is_active: bool,
    pub(crate) properties: BTreeMap<String, BTreeMap<String, String>>,
}

/// Persist a single property in the target `gcloud` configuration INI file.
///
/// - `config_dir`: path to `$CLOUDSDK_CONFIG` (or `$HOME/.config/gcloud`).
/// - `configuration`: optional configuration name override (from `--configuration`
///   or `CLOUDSDK_ACTIVE_CONFIG_NAME`). Pass `None` to use the active configuration
///   from `active_config` (auto-creating `default` if none exists yet).
/// - `section`: property section name (e.g. `"core"`).
/// - `property`: property name within the section (e.g. `"account"`).
/// - `value`: property value to write (must not contain CR, LF, or NUL).
pub(crate) fn set_property(
    _config_dir: &Path,
    _configuration: Option<&str>,
    _section: &str,
    _property: &str,
    _value: &str,
) -> Result<(), ConfigError> {
    Err(ConfigError::Io(
        "config_write::set_property not implemented".into(),
    ))
}

/// Remove a single property from the target `gcloud` configuration INI file.
pub(crate) fn unset_property(
    _config_dir: &Path,
    _configuration: Option<&str>,
    _section: &str,
    _property: &str,
) -> Result<(), ConfigError> {
    Err(ConfigError::Io(
        "config_write::unset_property not implemented".into(),
    ))
}

pub(crate) fn list_configurations(
    _config_dir: &Path,
    _active_override: Option<&str>,
) -> Result<Vec<NamedConfig>, ConfigError> {
    Err(ConfigError::Io(
        "config_write::list_configurations not implemented".into(),
    ))
}

pub(crate) fn create_configuration(
    _config_dir: &Path,
    _name: &str,
    _activate: bool,
) -> Result<(), ConfigError> {
    Err(ConfigError::Io(
        "config_write::create_configuration not implemented".into(),
    ))
}

pub(crate) fn activate_configuration(_config_dir: &Path, _name: &str) -> Result<(), ConfigError> {
    Err(ConfigError::Io(
        "config_write::activate_configuration not implemented".into(),
    ))
}

pub(crate) fn describe_configuration(
    _config_dir: &Path,
    _active_override: Option<&str>,
    _name: &str,
) -> Result<NamedConfig, ConfigError> {
    Err(ConfigError::Io(
        "config_write::describe_configuration not implemented".into(),
    ))
}

pub(crate) fn rename_configuration(
    _config_dir: &Path,
    _active_override: Option<&str>,
    _old_name: &str,
    _new_name: &str,
) -> Result<(), ConfigError> {
    Err(ConfigError::Io(
        "config_write::rename_configuration not implemented".into(),
    ))
}

pub(crate) fn delete_configurations(
    _config_dir: &Path,
    _active_override: Option<&str>,
    _names: &[&str],
) -> Result<Vec<String>, ConfigError> {
    Err(ConfigError::Io(
        "config_write::delete_configurations not implemented".into(),
    ))
}
