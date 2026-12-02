//! The Workshop's projects and registered worktrees, and where they are saved.

use kajo::{Error, Result, Workspace};
use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct State {
    pub(crate) workspace: Workspace,
    pub(crate) path: Option<PathBuf>,
}

impl State {
    pub(crate) fn save(&mut self, next: Workspace) -> Result<()> {
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| Error::new("Workspace is not available."))?;
        next.save(path)?;
        self.workspace = next;
        Ok(())
    }
}
