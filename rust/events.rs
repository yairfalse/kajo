//! Events the publication thread and background work send to the GTK main
//! loop, and the loop that receives them.

use crate::terminal::SourceRoute;
use gtk::{glib, prelude::*};
use kajo::attention::{issue_attention_token, AttentionSignal};
use kajo::deck::PaneId;
use kajo::{context, inspect, transport::Server, Error, Result, Selection, ViewData, Workspace};
use std::{
    cell::Cell,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::PathBuf,
    sync::{mpsc, Arc},
    thread,
    time::Duration,
};

/// Answers a publisher with the terminal it published from, for Return.
pub(crate) type PublicationAck = mpsc::Sender<Option<SourceRoute>>;

pub(crate) enum Event {
    Ready(PathBuf, Workspace),
    Attention(AttentionSignal, String, mpsc::Sender<Result<SourceRoute>>),
    ReviewOrigin(AttentionSignal, String, mpsc::Sender<Result<SourceRoute>>),
    /// A tool published a result, from the pane the token names.
    Publish(Arc<ViewData>, Option<String>, PublicationAck),
    /// The person asked for a result, from this pane.
    Show(Arc<ViewData>, Option<PaneId>),
    Worktree(String, Result<String>),
    Status(String),
}

#[derive(Clone)]
pub(crate) struct EventSender {
    queue: mpsc::SyncSender<Event>,
    wake: Option<Arc<UnixStream>>,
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

/// The receiving end: events, and the socket that wakes the main loop for each.
pub(crate) struct EventReceiver {
    events: mpsc::Receiver<Event>,
    wake: Option<UnixStream>,
}

/// A bounded event queue whose sender wakes the GTK main loop.
pub(crate) fn channel() -> (EventSender, EventReceiver) {
    let (queue, events) = mpsc::sync_channel(8);
    let (wake_reader, wake_writer) = UnixStream::pair()
        .and_then(|(reader, writer)| {
            reader.set_nonblocking(true)?;
            Ok((Some(reader), Some(Arc::new(writer))))
        })
        .unwrap_or((None, None));
    (
        EventSender {
            queue,
            wake: wake_writer,
        },
        EventReceiver {
            events,
            wake: wake_reader,
        },
    )
}

/// Load the workspace, then serve publications on `server` until it stops.
/// Attention requests and inspections go to the main loop, which answers
/// each before its publisher is acknowledged; Return records them after.
pub(crate) fn serve_publications(
    server: Server,
    path: PathBuf,
    data: PathBuf,
    publisher: EventSender,
) {
    thread::spawn(move || {
        let event = match Workspace::load(&path) {
            Ok(workspace) => Event::Ready(path, workspace),
            Err(error) => Event::Status(format!("Workshop unavailable: {error}")),
        };
        if publisher.send(event).is_err() {
            return;
        }
        if let Err(error) = server.serve(|request| {
            if matches!(request.kind, Selection::Attention | Selection::Review) {
                let signal = AttentionSignal::read(request)?;
                let reason = signal.reason.clone();
                let review = signal.review.clone();
                if let Some(review) = &review {
                    review.check(&data)?;
                }
                let receipt = issue_attention_token()?;
                let (ack, applied) = mpsc::channel();
                let event = if review.is_some() {
                    Event::ReviewOrigin(signal.clone(), receipt.clone(), ack)
                } else {
                    Event::Attention(signal.clone(), receipt.clone(), ack)
                };
                publisher
                    .send(event)
                    .map_err(|_| Error::new("Kajo is closing."))?;
                let (workspace, source) = applied
                    .recv()
                    .map_err(|_| Error::new("Kajo did not accept the attention request."))??;
                let is_review = review.is_some();
                if let Err(error) = context::record_attention_with_review(
                    &data,
                    &workspace,
                    &reason,
                    Some(source),
                    review,
                ) {
                    let _ = publisher.send(Event::Status(format!("Return: {error}")));
                    if is_review {
                        return Err(error);
                    }
                } else if is_review {
                    let (ack, marked) = mpsc::channel();
                    // The durable review is still useful if its origin closed.
                    if publisher
                        .send(Event::Attention(signal, receipt, ack))
                        .is_ok()
                    {
                        let _ = marked.recv();
                    }
                }
                return Ok(());
            }
            let view = Arc::new(inspect(&request)?);
            let (ack, applied) = mpsc::channel();
            publisher
                .send(Event::Publish(view.clone(), request.pane, ack))
                .map_err(|_| Error::new("Kajo is closing."))?;
            let route = applied
                .recv()
                .map_err(|_| Error::new("Kajo did not install the inspection."))?;
            if let Some((workspace, source)) = route {
                if let Err(error) =
                    context::record_publication(&data, &workspace, &view, Some(source))
                {
                    let _ = publisher.send(Event::Status(format!("Return: {error}")));
                }
            }
            Ok(())
        }) {
            let _ = publisher.send(Event::Status(error.to_string()));
        }
    });
}

/// Hand each event to `handle` on the main loop while `window` lives.
pub(crate) fn listen(
    window: &gtk::ApplicationWindow,
    receiver: EventReceiver,
    handle: impl Fn(Event) + 'static,
) {
    let EventReceiver { events, wake } = receiver;
    let weak_window = window.downgrade();
    let dispatch = move || {
        if weak_window.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
        match events.try_recv() {
            Ok(event) => handle(event),
            Err(mpsc::TryRecvError::Disconnected) => return glib::ControlFlow::Break,
            Err(mpsc::TryRecvError::Empty) => {}
        }
        glib::ControlFlow::Continue
    };
    let source = if let Some(mut wake) = wake {
        glib::source::unix_fd_add_local(wake.as_raw_fd(), glib::IOCondition::IN, move |_, _| {
            if wake.read_exact(&mut [0]).is_ok() {
                dispatch()
            } else {
                glib::ControlFlow::Continue
            }
        })
    } else {
        // Still serve the terminal if a wake socket cannot be allocated.
        glib::timeout_add_local(Duration::from_millis(25), dispatch)
    };
    let source = Cell::new(Some(source));
    window.connect_destroy(move |_| {
        if let Some(source) = source.take() {
            source.remove();
        }
    });
}
