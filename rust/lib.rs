pub mod attention;
pub mod commands;
pub mod context;
mod core;
pub mod deck;
pub mod git_workbench;
pub mod graph;
pub mod lasting;
pub mod machines;
pub mod navigation;
mod paths;
pub mod plugin;
pub mod preferences;
mod process;
pub mod repositories;
pub mod side;
pub mod theme;
pub mod transport;
pub mod work;
pub mod workbench;
pub mod workflow;
mod workflow_views;

pub use core::*;
pub use paths::*;

mod bridge;

#[cfg(test)]
mod tests;
pub const PANE_TOKEN_ENV: &str = "KAJO_PANE_TOKEN";
