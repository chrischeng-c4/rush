//! gcloud 指令覆蓋表共用模組（epic #391 階段 0）：只用標準函式庫。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const SDK_VERSION: &str = "594.0.1";
pub const SDK_TARBALL_SHA256: &str =
    "2e51f02d41d0d5f405e64f4db55f75dbc71de0c92ee4172c67a3d418427775a1";
pub const SDK_LICENSE: &str = "Apache-2.0";

pub type NewCommand = fn(&Path) -> Command;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FlagSpec {
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CommandEntry {
    pub track: String,
    pub command: String,
    pub impl_kind: String,
    pub has_hooks: bool,
    pub read_only: String,
    pub visibility: String,
    pub flags: Vec<FlagSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    pub track: String,
    pub command: String,
    pub status: String,
    pub route: String,
    pub example: String,
    pub supported_flags: usize,
    pub total_flags: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFiles {
    pub ga: String,
    pub beta: String,
    pub alpha: String,
    pub global_flags: String,
    pub metadata: String,
    pub license: String,
}

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/gcloud_suite")
}

pub fn sha256_hex(_data: &[u8]) -> String {
    unimplemented!("sha256_hex not yet implemented")
}

pub fn generate_from_sdk(
    _sdk_root: &Path,
    _tarball_sha256: Option<&str>,
) -> Result<GeneratedFiles, String> {
    Err("generate_from_sdk not yet implemented".into())
}

pub fn load_metadata(_dir: &Path) -> Result<BTreeMap<String, String>, String> {
    Err("load_metadata not yet implemented".into())
}

pub fn load_global_flags(_dir: &Path) -> Result<Vec<FlagSpec>, String> {
    Err("load_global_flags not yet implemented".into())
}

pub fn load_track(_dir: &Path, _track: &str) -> Result<Vec<CommandEntry>, String> {
    Err("load_track not yet implemented".into())
}

pub fn load_all_commands(_dir: &Path) -> Result<Vec<CommandEntry>, String> {
    Err("load_all_commands not yet implemented".into())
}

pub fn load_status(_dir: &Path) -> Result<Vec<StatusEntry>, String> {
    Err("load_status not yet implemented".into())
}

pub fn format_status_tsv(_entries: &[StatusEntry]) -> String {
    unimplemented!("format_status_tsv not yet implemented")
}

pub fn classify_all(
    _rush_bin: &Path,
    _new_cmd: NewCommand,
    _commands: &[CommandEntry],
    _global_flags: &[FlagSpec],
) -> Result<Vec<StatusEntry>, String> {
    Err("classify_all not yet implemented".into())
}

pub fn verify_status(
    _rush_bin: &Path,
    _new_cmd: NewCommand,
    _commands: &[CommandEntry],
    _global_flags: &[FlagSpec],
    _claimed: &[StatusEntry],
) -> Result<(), Vec<String>> {
    Err(vec!["verify_status not yet implemented".into()])
}

pub fn report(_dir: &Path, _live_status: &[StatusEntry]) -> Result<String, String> {
    Err("report not yet implemented".into())
}
