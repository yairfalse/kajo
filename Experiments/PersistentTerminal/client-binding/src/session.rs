//! One attachment to a hosted terminal, for a native app. The client core decides what
//! may be shown (the replica) and what happened to a submission (the composer); this
//! file only carries frames between a relay and the core and turns the core's state
//! into events.
use kajo_client_core::{
    earlier::{self, Earlier},
    protocol::{self, CAPS, ControlRefusal, FEATURES, HistoryPage, INPUT, KEY, RENEW, SIZE},
    session::{Event, Intent, Reason, Retry, Role, Session as Core},
    submit::Shown,
    view, wire,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{Read, Write},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, TryLockError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Events the app has not read yet, beyond the screen, which is only ever the latest.
/// An app that falls this far behind loses the session rather than events.
const PENDING_MAX: usize = 256;
/// Rows that one scroll can ask for: more than a screen moves nothing that is seen.
const SCROLL_MAX: u64 = 60;
/// The relay holds control for 5 s and renews it only when asked.
const RENEW_EVERY: Duration = Duration::from_secs(2);
/// How long a submission waits to learn whether the host confirms submissions.
const FEATURES_WAIT: Duration = Duration::from_secs(2);
/// The relay reads its first request, the attachment, with this limit.
const ATTACH_MAX: usize = 8192;

/// The request side. Closing never waits for it: a write stuck on a relay that stopped
/// reading drops it once that write returns.
#[derive(Default)]
struct WriteSide {
    w: Mutex<Option<Box<dyn Write + Send>>>,
    closing: AtomicBool,
}
type Writer = Arc<WriteSide>;

/// A relay may send a diagnostic *after* its observer ACK. Once control
/// has been held, use the next FEATURES reply as an ordering boundary.
#[derive(Default, PartialEq)]
enum ControlReplies {
    #[default]
    NoFeatures,
    Ready,
    Previous,
    Separating,
}

#[derive(Default)]
struct State {
    core: Core,
    control_replies: ControlReplies,
    attachment: u64,
    /// Why it ended. Some reasons stay until a person has changed something.
    because: Option<Reason>,
    /// The screen changed since the app last read it.
    screen: bool,
    delivery: Delivery,
    pending: VecDeque<Value>,
    handle: String,
    search: Option<String>,
    history: Option<Value>,
    /// The rows above the screen that were read for the app, and whether the page that is
    /// on its way is one of them.
    earlier: Earlier,
    above: bool,
    last_was_history: bool,
    /// Nothing more will arrive, and why.
    gone: Option<String>,
}

/// The attachment request for `handle`, or why it cannot be sent.
pub(crate) fn attachment(handle: &str) -> Result<Vec<u8>, String> {
    let attach =
        serde_json::to_vec(&["attach", handle, "interactive"]).map_err(|e| e.to_string())?;
    if attach.len() > ATTACH_MAX {
        return Err("the handle is too long".into());
    }
    Ok(attach)
}

pub struct Session {
    shared: Arc<(Mutex<State>, Condvar)>,
    writer: Writer,
}

pub(crate) enum Lines {
    Objects,
    Compact,
    Changes(u64),
}

/// One reference per delivered row. Weak identities prevent address reuse
/// without keeping old strings and runs alive while the viewer falls behind.
#[derive(Default)]
struct Delivery {
    frame: u64,
    previous: Vec<Weak<view::PaintedRow>>,
}

impl Delivery {
    fn select(
        &mut self,
        base: u64,
        rows: &mut Vec<Arc<view::PaintedRow>>,
    ) -> (u64, Option<Vec<usize>>) {
        let current: Vec<_> = rows.iter().map(Arc::downgrade).collect();
        let previous = std::mem::replace(&mut self.previous, current);
        let matched = base != 0 && base == self.frame && previous.len() == rows.len();
        self.frame = self.frame.wrapping_add(1).max(1);
        if !matched {
            return (self.frame, None);
        }
        let changed: Vec<_> = self
            .previous
            .iter()
            .zip(previous)
            .enumerate()
            .filter_map(|(y, (new, old))| (!new.ptr_eq(&old)).then_some(y))
            .collect();
        // A geometry change replaces every decoded row. Use a full cut for
        // this and for dense updates that would carry every index.
        if changed.len() == rows.len() {
            return (self.frame, None);
        }
        for (i, &y) in changed.iter().enumerate() {
            rows.swap(i, y);
        }
        rows.truncate(changed.len());
        (self.frame, Some(changed))
    }
}

impl Session {
    /// Attaches to `handle`, observing, through a relay that reads requests from
    /// `writer` and writes frames to `reader`.
    pub fn open(
        handle: &str,
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> Result<Session, String> {
        Self::open_over(handle, reader, writer, || None)
    }

    /// The same over a transport that may know why the relay ended.
    pub(crate) fn open_over(
        handle: &str,
        mut reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        ending: impl Fn() -> Option<(Reason, String)> + Send + 'static,
    ) -> Result<Session, String> {
        let mut state = State::default();
        state.handle = handle.to_owned();
        state.attachment = state.core.attach();
        state.core.asking_features();
        let attach = attachment(handle)?;
        let session = Session {
            shared: Arc::new((Mutex::new(state), Condvar::new())),
            writer: Arc::new(WriteSide {
                w: Mutex::new(Some(Box::new(writer))),
                closing: AtomicBool::new(false),
            }),
        };
        session.send_frames(&protocol::frame(CAPS, wire::LARGE, &attach))?;
        let mut asks = protocol::frame(FEATURES, protocol::ASK_HISTORY, protocol::REPEAT_TOTAL_V1);
        asks.extend(protocol::frame(RENEW, protocol::ASK_SEEN, &[]));
        session.send_frames(&asks)?;
        let shared = session.shared.clone();
        let writer = session.writer.clone();
        let spawned = |e: std::io::Error| format!("could not start a thread: {e}");
        thread::Builder::new()
            .spawn(move || {
                loop {
                    let frame = protocol::read(&mut reader);
                    let ended = frame.is_err().then(&ending).flatten();
                    let (m, cv) = &*shared;
                    let mut st = lock(m);
                    if st.gone.is_some() {
                        break;
                    }
                    match ended {
                        Some((reason, why)) => st.lost(reason, &why),
                        None => st.take(frame),
                    }
                    cv.notify_all();
                    if st.gone.is_some() {
                        // Fence requests (including renewals) already queued behind a
                        // write. Never wait for another read or for the writer lock.
                        writer.closing.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            })
            .map_err(spawned)?;
        let (shared, writer) = (session.shared.clone(), session.writer.clone());
        // Never on the thread that reads: a write waits while a long text is on its way,
        // and what has arrived is shown meanwhile.
        let telling = thread::Builder::new().spawn(move || {
            let (m, cv) = &*shared;
            let mut renewed = Instant::now();
            loop {
                let mut st = lock(m);
                let (seen, renew) = loop {
                    if st.gone.is_some() {
                        return;
                    }
                    let seen = st.core.seen();
                    let left = RENEW_EVERY.saturating_sub(renewed.elapsed());
                    if seen.is_some() || left.is_zero() {
                        break (seen, left.is_zero());
                    }
                    st = (cv.wait_timeout(st, left))
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0;
                };
                let controller = st.core.controls();
                drop(st);
                if let Some(seq) = seen {
                    // A relay that no longer hears this can have sent its last screen
                    // and the end already: the reader goes on, and that tells.
                    let _ = write_frames(&writer, &protocol::frame(protocol::SEEN, seq, &[]));
                }
                if !renew {
                    continue;
                }
                renewed = Instant::now();
                if controller && let Err(why) = write(&writer, RENEW, &[]) {
                    // Control cannot be kept: never let the app go on showing it.
                    lock(m).broken(&why);
                    cv.notify_all();
                    break;
                }
            }
        });
        if let Err(e) = telling {
            // The reader is running: end it too (the caller shuts the socket down).
            session.close();
            return Err(spawned(e));
        }
        Ok(session)
    }

    pub fn capabilities(&self) -> Value {
        let st = lock(&self.shared.0);
        let available = st.core.history.available
            && matches!(st.core.replica.status(), view::Status::Live { .. });
        json!({"ok":true, "known":st.core.composer.features_known(), "history":available, "search":available})
    }

    /// History is read-only. One outstanding request or unread page per attachment.
    fn history(&self, intent: &Value) -> Result<(), String> {
        let query = if intent["act"] == "search" {
            let text = intent["text"].as_str().ok_or("missing search text")?;
            if text.is_empty() || text.len() > 512 || text.chars().any(char::is_control) {
                return Err("invalid search text".into());
            }
            Some(text.to_owned())
        } else {
            None
        };
        let limit = match intent.get("limit") {
            None => None,
            Some(v) => Some(
                v.as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or("invalid history limit")?,
            ),
        };
        let older = match (intent.get("sequence"), intent.get("before")) {
            (None, None) => None,
            (Some(seq), Some(end)) => Some((
                seq.as_u64().ok_or("invalid sequence")?,
                end.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or("invalid history position")?,
            )),
            _ => return Err("history continuation needs sequence and before".into()),
        };
        let mut st = lock(&self.shared.0);
        if !matches!(st.core.replica.status(), view::Status::Live { .. }) {
            return Err("history unavailable".into());
        }
        if st.history.is_some() {
            return Err("read the previous history page first".into());
        }
        let columns = st.core.replica.grid().meta[0];
        let limit = limit.unwrap_or_else(|| kajo_client_core::earlier::page(columns) as u16);
        let request = st.core.history.request(older, limit)?;
        (st.above, st.search) = (false, query);
        drop(st);
        self.send(protocol::PAGE, &request.encode())
    }

    /// The next page of what is above the screen, if the app does not have it all yet.
    fn earlier(&self, intent: &Value) -> Result<(), String> {
        let top = intent["from"].as_u64().and_then(|n| u32::try_from(n).ok());
        let top = top.ok_or("the first row of interest is missing")?;
        let mut st = lock(&self.shared.0);
        let view::Status::Live { seq } = st.core.replica.status() else {
            return Err("the screen is not live".into());
        };
        // The app asks again after each page and each screen, so one at a time is enough.
        if st.history.is_some() || st.core.history.waiting() {
            return Ok(());
        }
        let anew = intent["anew"].as_bool().unwrap_or(false);
        let Some((before, limit)) = st.earlier.next(top, anew) else {
            return Ok(());
        };
        let cut = (seq, earlier::above(&st.core.replica.grid().meta));
        let request = st.core.history.above(cut, before, limit)?;
        (st.above, st.search) = (true, None);
        drop(st);
        self.send(protocol::PAGE, &request.encode())
    }

    /// The wheel, for a program that scrolls by itself. All its rows go in one write.
    fn scroll(&self, intent: &Value) -> Result<(), String> {
        let rows = intent["rows"]
            .as_i64()
            .filter(|rows| *rows != 0 && rows.unsigned_abs() <= SCROLL_MAX)
            .ok_or("a scroll needs a number of rows")?;
        let meta = {
            let st = lock(&self.shared.0);
            if !matches!(st.core.replica.status(), view::Status::Live { .. }) {
                return Err("the screen is not live".into());
            }
            st.core.replica.grid().meta
        };
        if !protocol::scrolls(&meta) {
            return Err("this program does not scroll by itself: ask for history".into());
        }
        // In the middle, unless the finger says where: a program can have several parts.
        let cell = |name: &str, most: u16| {
            let cell = intent[name].as_u64().and_then(|n| u16::try_from(n).ok());
            cell.unwrap_or(most / 2 + 1)
        };
        let at = [cell("column", meta[0]), cell("row", meta[1])];
        let one = protocol::frame(protocol::MOUSE, 0, &protocol::wheel(&meta, rows < 0, at));
        self.send_frames(&one.repeat(rows.unsigned_abs() as usize))
    }

    /// A command's outcome comes as an event.
    /// A submission answered with an error was not sent; once accepted, its receipt
    /// event is the only outcome, "may have been sent" included.
    pub fn act(&self, intent: &Value) -> Result<(), String> {
        match intent["act"].as_str() {
            Some("history" | "search") => self.history(intent),
            Some(action @ ("control" | "take-over" | "release")) => {
                let intent = match action {
                    "control" => Intent::Control,
                    "take-over" => Intent::TakeOver,
                    _ => Intent::Release,
                };
                let mut st = lock(&self.shared.0);
                let (kind, data) = st.core.intent(intent).map_err(|why| why.detail())?;
                let separate =
                    kind == protocol::ACQUIRE && st.control_replies == ControlReplies::Previous;
                if separate {
                    st.control_replies = ControlReplies::Separating;
                }
                drop(st);
                if separate {
                    // Keep both requests on one write; do not wait for the round trip.
                    let mut frames =
                        protocol::frame(FEATURES, protocol::ASK_HISTORY, protocol::REPEAT_TOTAL_V1);
                    frames.extend(protocol::frame(kind, 0, &data));
                    return self.send_frames(&frames);
                }
                self.send(kind, &data)
            }
            Some("submit") => {
                let id = intent["id"]
                    .as_u64()
                    .ok_or("a submission needs a numeric id")?;
                let text = intent["text"].as_str().ok_or("a submission needs text")?;
                let (kind, data) = self.compose(id, text.as_bytes())?;
                // Accepted: any failure is now reported by the single receipt event.
                let _ = self.send(kind, &data);
                Ok(())
            }
            // The keys a phone keyboard lacks, by name: never free bytes. They take the
            // typing path, so they have no receipt; a refusal comes as an event.
            Some("key") => match intent["key"].as_str() {
                Some("interrupt") => self.send(INPUT, &[3]),
                Some("tab") => self.send(INPUT, b"\t"),
                Some("backtab") => self.send(INPUT, b"\x1b[Z"),
                Some("escape") => self.send(INPUT, &[27]),
                Some("backspace") => self.send(INPUT, &[127]),
                Some("up") => self.send(KEY, b"A"),
                Some("down") => self.send(KEY, b"B"),
                Some("right") => self.send(KEY, b"C"),
                Some("left") => self.send(KEY, b"D"),
                _ => Err(
                    "unknown key: use interrupt, tab, backtab, escape, backspace, up, down, left or right"
                        .into(),
                ),
            },
            // The shape of the controller's own screen, as a desktop sends it.
            Some("resize") => {
                let size = |name: &str| {
                    intent[name]
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .filter(|n| *n > 0)
                };
                let (Some(cols), Some(rows)) = (size("cols"), size("rows")) else {
                    return Err("a size needs cols and rows".into());
                };
                self.send(SIZE, &[cols.to_le_bytes(), rows.to_le_bytes()].concat())
            }
            Some("scroll") => self.scroll(intent),
            Some("earlier") => self.earlier(intent),
            _ => Err(
                "unknown act: use capabilities, history, search, control, release, submit, key, resize, scroll or earlier"
                    .into(),
            ),
        }
    }

    /// The composer's request for `text`, once the relay has said whether it confirms
    /// submissions (asked when the session opened).
    fn compose(&self, id: u64, text: &[u8]) -> Result<(u8, Vec<u8>), String> {
        let deadline = Instant::now() + FEATURES_WAIT;
        let (m, cv) = &*self.shared;
        let mut st = lock(m);
        loop {
            if let Some(why) = &st.gone {
                return Err(why.clone());
            }
            // Receipts are never dropped, so they are bounded here instead: one unread
            // at most. The app sees each outcome before it sends again.
            if st.pending.iter().any(|e| e["event"] == "receipt") {
                return Err("read the earlier submission's receipt first".into());
            }
            if st.core.composer.features_known() || Instant::now() >= deadline {
                return st
                    .core
                    .intent(Intent::Submit { id, text })
                    .map_err(|why| why.detail().into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            st = cv
                .wait_timeout(st, left)
                .map(|(g, _)| g)
                .unwrap_or_else(|e| e.into_inner().0);
        }
    }

    /// The next event, waiting up to `timeout`; `{"event": "none"}` if there is none.
    pub fn next(&self, timeout: Duration) -> Value {
        self.next_with(timeout, Lines::Objects)
    }

    pub(crate) fn next_with(&self, timeout: Duration, lines: Lines) -> Value {
        let deadline = Instant::now() + timeout;
        let (m, cv) = &*self.shared;
        let mut st = lock(m);
        loop {
            if let Some(e) = st.pending.pop_front() {
                return e;
            }
            // Alternate if both are ready. Neither continuous output nor a
            // caller paging without a pause can starve the other channel.
            let live = st.screen && !st.core.awaiting_confirmation();
            if (!live || !st.last_was_history)
                && let Some(page) = st.history.take()
            {
                st.last_was_history = true;
                return page;
            }
            if live {
                st.last_was_history = false;
                st.screen = false;
                // A failed bootstrap has no image. Keep the native view's last
                // screen in place and report the failure through disconnected.
                if st.core.replica.first_sequence().is_some() {
                    // Snapshot one sequence under the lock. The relay can apply
                    // the next update while we build the much larger JSON tree.
                    let state = st.core.replica.status();
                    let meta = st.core.replica.grid().meta;
                    let mut rows = st.core.replica.painted_rows();
                    let delivery = match lines {
                        Lines::Changes(base) => Some(st.delivery.select(base, &mut rows)),
                        _ => None,
                    };
                    drop(st);
                    return screen(state, meta, rows, lines, delivery);
                }
            }
            if let Some(why) = &st.gone {
                let stopped = st.because.is_some_and(|it| it.retry() == Retry::Stop);
                let mut end = json!({"event": "disconnected", "why": why, "retry": if stopped { "stop" } else { "backoff" }});
                if st.because == Some(Reason::Gone) {
                    end["reason"] = "terminal-gone".into();
                }
                return end;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return json!({"event": "none"});
            }
            st = cv
                .wait_timeout(st, left)
                .map(|(g, _)| g)
                .unwrap_or_else(|e| e.into_inner().0);
        }
    }

    /// Ends the session. Closing the request side ends the relay, which releases control.
    pub fn close(&self) {
        {
            let mut st = lock(&self.shared.0);
            if st.gone.is_none() {
                st.broken("closed");
            }
        }
        self.shared.1.notify_all();
        self.writer.closing.store(true, Ordering::SeqCst);
        match self.writer.w.try_lock() {
            Ok(mut w) => drop(w.take()),
            Err(TryLockError::Poisoned(e)) => drop(e.into_inner().take()),
            // A write is under way; it drops the request side when it returns.
            Err(TryLockError::WouldBlock) => {}
        }
    }

    /// Sends one request. A connection that cannot take it ends the session.
    fn send(&self, kind: u8, data: &[u8]) -> Result<(), String> {
        if let Some(why) = &lock(&self.shared.0).gone {
            return Err(why.clone());
        }
        if data.len() > protocol::MAX {
            return Err("a request too large to send".into());
        }
        self.send_frames(&protocol::frame(kind, 0, data))
    }

    fn send_frames(&self, frames: &[u8]) -> Result<(), String> {
        write_frames(&self.writer, frames).inspect_err(|why| {
            lock(&self.shared.0).broken(why);
            self.shared.1.notify_all();
        })
    }
}

impl State {
    /// One frame from the relay, or the end of its stream.
    fn take(&mut self, frame: std::io::Result<(u8, u64, Vec<u8>)>) {
        let Ok((kind, seq, p)) = frame else {
            self.broken("connection lost; execution outcome unknown");
            return;
        };
        let sending = self.core.composer.shown() == &Shown::Sending;
        match self.core.frame(self.attachment, kind, seq, &p) {
            Event::Ignore | Event::Profile | Event::Legacy => {}
            Event::Page => {
                // A browse can be followed by a search on the next page.
                if let Some(page) = self.core.history.receive(&p, Some(&self.core.replica)) {
                    if std::mem::take(&mut self.above) {
                        self.history = Some(self.known(page));
                        return;
                    }
                    let result = page.and_then(|page| {
                        let hits = self
                            .search
                            .as_deref()
                            .map(|q| page.matches(q))
                            .transpose()?;
                        Ok((page, hits))
                    });
                    let mut event = match result {
                        Err(protocol::HistoryError::Expired) => json!({"status":"expired"}),
                        Err(protocol::HistoryError::Unavailable) => json!({"status":"unavailable"}),
                        Ok((page, hits)) => {
                            json!({"status":if page.total == 0 {"empty"} else {"ready"},
                                "start":page.start, "total":page.total, "sequence":page.sequence,
                                "partial":page.partial(), "lines":page.lines, "wraps":page.wraps, "matches":hits})
                        }
                    };
                    event["event"] = json!("history");
                    event["handle"] = json!(self.handle);
                    event["query"] = json!(self.search.take());
                    self.history = Some(event);
                }
            }
            Event::Features => {
                self.control_replies = if self.control_replies == ControlReplies::NoFeatures
                    && self.core.acknowledged_role() == Some(Role::Controller)
                {
                    ControlReplies::Previous
                } else {
                    ControlReplies::Ready
                };
            }
            Event::Role(role) => {
                let role = if role == Role::Controller {
                    if self.control_replies != ControlReplies::NoFeatures {
                        self.control_replies = ControlReplies::Previous;
                    }
                    "controller"
                } else {
                    "observer"
                };
                self.push(json!({"event": "role", "role": role}));
            }
            Event::Receipt => self.push(receipt(self.core.composer.shown(), Some(seq))),
            Event::Screen => {
                self.earlier.saw(seq, &self.core.replica.grid().meta);
                self.screen = true;
            }
            Event::End => self.screen = true,
            Event::Refusal(code) => {
                let mut event = json!({"event":"refused", "why":clean(&p)});
                match code {
                    ControlRefusal::Busy => event["reason"] = json!("control-busy"),
                    ControlRefusal::Lost => event["reason"] = json!("lease-lost"),
                    ControlRefusal::Other
                        if matches!(
                            self.control_replies,
                            ControlReplies::Previous | ControlReplies::Separating
                        ) =>
                    {
                        event["reason"] = json!("previous-control");
                    }
                    ControlRefusal::Other => {}
                }
                self.push(event);
            }
            Event::Lost(reason, why) => self.finish(reason, &clean(why.as_bytes()), sending),
        }
    }

    fn known(&mut self, page: Result<HistoryPage, protocol::HistoryError>) -> Value {
        let page = match page {
            Err(protocol::HistoryError::Expired) => {
                return json!({"event":"earlier", "status":"expired"});
            }
            Err(protocol::HistoryError::Unavailable) => {
                return json!({"event":"earlier", "status":"unavailable"});
            }
            Ok(page) => page,
        };
        let known = self.earlier.take(&page);
        let (lines, wraps): (Vec<_>, Vec<_>) = known.rows.into_iter().unzip();
        json!({"event":"earlier", "status":"ready", "sequence":page.sequence, "fresh":known.fresh,
            "newest":known.newest, "start":known.start, "lines":lines, "wraps":wraps})
    }

    fn broken(&mut self, why: &str) {
        self.lost(Reason::Transport, why);
    }

    fn lost(&mut self, reason: Reason, why: &str) {
        let sending = self.core.composer.shown() == &Shown::Sending;
        if let Event::Lost(reason, _) = self.core.lost(self.attachment, reason, why) {
            self.finish(reason, why, sending);
        }
    }

    fn finish(&mut self, reason: Reason, why: &str, sending: bool) {
        self.screen = true;
        if sending {
            self.push(receipt(self.core.composer.shown(), None));
        }
        self.because = Some(reason);
        self.gone = Some(
            if reason == Reason::Final {
                "terminal stream ended"
            } else {
                why
            }
            .into(),
        );
    }

    fn push(&mut self, e: Value) {
        // A receipt is the only outcome of an accepted submission, so it is never
        // dropped; a new submission waits until it is read (`compose`), so at most one
        // is ever unread.
        if e["event"] != "receipt" && self.pending.len() >= PENDING_MAX {
            self.broken("the app fell behind; events went unread");
            return;
        }
        self.pending.push_back(e);
    }
}

fn write(side: &WriteSide, kind: u8, data: &[u8]) -> Result<(), String> {
    if data.len() > protocol::MAX {
        return Err("a request too large to send".into());
    }
    write_frames(side, &protocol::frame(kind, 0, data))
}

fn write_frames(side: &WriteSide, frames: &[u8]) -> Result<(), String> {
    let mut guard = lock(&side.w);
    if side.closing.load(Ordering::SeqCst) {
        guard.take();
    }
    let w = guard.as_mut().ok_or("the session is closed")?;
    let written = w.write_all(frames).and_then(|_| w.flush());
    if side.closing.load(Ordering::SeqCst) {
        guard.take();
    }
    written.map_err(|e| format!("the connection ended: {e}"))
}

/// The screen as `kajo terminal watch` prints it, with `"event": "screen"`.
fn screen(
    state: view::Status,
    meta: [u16; 10],
    rows: Vec<Arc<view::PaintedRow>>,
    lines: Lines,
    delivery: Option<(u64, Option<Vec<usize>>)>,
) -> Value {
    let (status, sequence, why) = state.fields();
    let mut event = json!({
        "event": "screen",
        "status": status,
        "sequence": sequence,
        "why": why.map(|w| clean(w.as_bytes())),
        "columns": meta[0],
        "rows": meta[1],
        "cursor": [meta[2], meta[3]],
        "alternate_screen": meta[4] == 1,
        "cursor_visible": meta[5] == 1,
        "scrolls": protocol::scrolls(&meta),
        "above": earlier::above(&meta),
    });
    if let Some((frame, changed)) = delivery {
        event["frame"] = frame.into();
        if let Some(indices) = changed {
            event["changed"] = indices.into();
        }
    }
    // The event owns its strings. The replica can keep the decoded runs.
    event["text"] = rows.iter().map(|r| Value::String(r.text.clone())).collect();
    event["widths"] = rows
        .iter()
        .map(|r| Value::String(r.widths.clone()))
        .collect();
    let rows = rows.iter().map(|r| r.runs.as_slice());
    match lines {
        Lines::Objects => {
            event["lines"] = rows
                .map(|row| Value::Array(row.iter().map(run).collect()))
                .collect()
        }
        Lines::Compact | Lines::Changes(_) => event["runs"] = rows.map(compact_row).collect(),
    }
    event
}

/// Building and encoding one screen after typing (one new row), scrolling (every row
/// new) or moving the cursor. `make screen-costs` runs it, then gives the events it
/// writes to KAJO_SCREEN_EVENTS to the native half.
#[test]
#[ignore = "release native bridge stage measurements"]
fn native_bridge_stages() {
    let mut events = std::env::var_os("KAJO_SCREEN_EVENTS")
        .map(|path| std::io::BufWriter::new(std::fs::File::create(path).unwrap()));
    println!("style,work,sent,build_us,encode_us,allocations,allocated_bytes,json_bytes");
    for step in [120, 8] {
        let row = |n: usize| {
            let text = format!("{n:08}").repeat(15);
            Arc::new(view::PaintedRow {
                widths: "0".repeat(120),
                runs: (0..120)
                    .step_by(step)
                    .map(|x| view::Run {
                        x,
                        text: text[usize::from(x)..][..step].into(),
                        span: None,
                        flags: if step == 120 { 0 } else { (x / 8) % 4 },
                        fg: (step == 8).then_some([13, 15, x as u8]),
                        bg: None,
                    })
                    .collect(),
                text,
            })
        };
        for work in ["typing", "scrolling", "cursor"] {
            for changes in [false, true] {
                let style = if step == 120 { "plain" } else { "styled" };
                let name = format!(
                    "{style},{work},{}",
                    if changes { "changes" } else { "full" }
                );
                let mut delivery = Delivery::default();
                let mut rows: Vec<_> = (0..40).map(row).collect();
                let mut samples: [Vec<u64>; 5] = Default::default();
                for i in 0..221 {
                    match work {
                        "typing" => rows[5] = row(100 + i),
                        "scrolling" => {
                            rows.remove(0);
                            rows.push(row(100 + i));
                        }
                        _ => {}
                    }
                    let before = super::tests::allocated();
                    let start = Instant::now();
                    let mut cut = rows.clone();
                    // Base 0 is what a viewer without a screen asks with.
                    let base = if changes { delivery.frame } else { 0 };
                    let change = Some(delivery.select(base, &mut cut));
                    let event = screen(
                        view::Status::Live { seq: i as u64 },
                        [120, 40, i as u16 % 120, 5, 0, 1, 0, 0, 0, 0],
                        cut,
                        Lines::Compact,
                        change,
                    );
                    let built = start.elapsed();
                    let start = Instant::now();
                    let json = std::ffi::CString::new(event.to_string()).unwrap();
                    let encoded = start.elapsed();
                    let after = super::tests::allocated();
                    if let Some(events) = &mut events {
                        writeln!(events, "{name}\t{}", json.to_str().unwrap()).unwrap();
                    }
                    if i >= 20 {
                        for (all, one) in samples.iter_mut().zip([
                            built.as_nanos() as u64,
                            encoded.as_nanos() as u64,
                            after.0 - before.0,
                            after.1 - before.1,
                            json.as_bytes().len() as u64,
                        ]) {
                            all.push(one);
                        }
                    }
                }
                let [built, encoded, count, bytes, json] = samples.map(|mut all| {
                    all.sort_unstable();
                    all[all.len() / 2]
                });
                println!(
                    "{name},{:.2},{:.2},{count},{bytes},{json}",
                    built as f64 / 1e3,
                    encoded as f64 / 1e3,
                );
            }
        }
    }
}

/// A row uses one stride throughout, including any plain runs between styles.
fn compact_row(runs: &[view::Run]) -> Value {
    let plain = runs
        .iter()
        .all(|r| r.span.is_none() && r.flags == 0 && r.fg.is_none() && r.bg.is_none());
    let stride = if plain { 2 } else { 6 };
    let mut row = Vec::with_capacity(1 + stride * runs.len());
    row.push(stride.into());
    for r in runs {
        row.push(r.x.into());
        row.push(r.text.clone().into());
        if !plain {
            row.push(r.span.unwrap_or(0).into());
            row.push(r.flags.into());
            for color in [r.fg, r.bg] {
                row.push(
                    color
                        .map_or(-1, |[r, g, b]| i32::from_be_bytes([0, r, g, b]))
                        .into(),
                );
            }
        }
    }
    Value::Array(row)
}

/// One run for painting: omit defaults.
fn run(r: &view::Run) -> Value {
    let mut o = json!({"x": r.x});
    o["text"] = Value::String(r.text.clone());
    if let Some(span) = r.span {
        o["span"] = json!(span);
    }
    if r.flags != 0 {
        o["flags"] = json!(r.flags);
    }
    for (key, color) in [("fg", r.fg), ("bg", r.bg)] {
        if let Some([red, green, blue]) = color {
            o[key] = Value::String(format!("#{red:02x}{green:02x}{blue:02x}"));
        }
    }
    o
}

fn receipt(shown: &Shown, sequence: Option<u64>) -> Value {
    let kajo_client_core::submit::Report {
        state,
        written,
        of,
        why,
        repeat,
    } = shown.report();
    json!({
        "event": "receipt",
        "state": state,
        "written": written,
        "of": of,
        "sequence": sequence,
        "repeat": repeat,
        "why": why.map(|w| clean(w.as_bytes())),
    })
}

/// Host text for display: no control characters (DEL and C1 included), at most 256.
fn clean(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
