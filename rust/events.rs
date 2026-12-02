//! Events the publication thread and background work send to the GTK main loop.

use crate::terminal::SourceRoute;
use kajo::attention::AttentionSignal;
use kajo::{Error, Result, ViewData, Workspace};
use std::{
    io::Write,
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{mpsc, Arc},
};

pub(crate) type PublicationAck = mpsc::Sender<(Option<SourceRoute>, ViewData)>;

pub(crate) enum Event {
    Ready(PathBuf, Workspace),
    Attention(AttentionSignal, String, mpsc::Sender<Result<SourceRoute>>),
    Present(ViewData, Option<String>, Option<PublicationAck>),
    Worktree(String, Result<String>),
    Status(String),
}

#[derive(Clone)]
pub(crate) struct EventSender {
    pub(crate) queue: mpsc::SyncSender<Event>,
    pub(crate) wake: Option<Arc<UnixStream>>,
}

impl EventSender {
    pub(crate) fn send(&self, event: Event) -> Result<()> {
        self.queue
            .send(event)
            .map_err(|_| Error::new("Kajo is closing."))?;
        if let Some(wake) = &self.wake {
            // One byte per enqueued event; the queue bounds pending writes.
            (&**wake).write_all(&[1])?;
        }
        Ok(())
    }
}
