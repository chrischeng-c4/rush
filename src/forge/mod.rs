//! `gh` 與 `glab` 的共用層（docs/issues/026 第 3A 節）。

pub mod args;
pub mod exec;
pub mod original;
#[cfg(target_os = "macos")]
pub mod pagination;
#[cfg(target_os = "macos")]
pub mod proxy;
pub mod registry;
pub mod spec;
