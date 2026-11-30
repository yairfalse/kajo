pub mod attention;
pub mod context;
mod core;
pub mod git_workbench;
mod paths;
pub mod preferences;
pub mod plugin;
mod process;
pub mod transport;
pub mod workbench;

pub use core::*;
pub use paths::*;

#[cfg(target_os = "macos")]
mod bridge;

#[cfg(test)]
mod tests;
pub const PANE_TOKEN_ENV: &str = "KAJO_PANE_TOKEN";
