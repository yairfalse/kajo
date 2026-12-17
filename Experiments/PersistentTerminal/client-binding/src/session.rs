//! One attachment to a hosted terminal, for a native app. The client core decides what
//! may be shown (the replica) and what happened to a submission (the composer); this
//! file only carries frames between a relay and the core and turns the core's state
//! into events.
use kajo_client_core::{
    protocol::{
        self, ACK, ACQUIRE, CAPS, ERR, FEATURES, INPUT, KEY, PAGE, PROFILE, RECEIPT, RELEASE,
        RENEW, Receipt, SUBMIT,
    },
    submit::{Composer, Shown},
    view::{self, Refused, Replica, Status},
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{Read, Write},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Events the app has not read yet, beyond the screen, which is only ever the latest.
/// An app that falls this far behind loses the session rather than events.
const PENDING_MAX: usize = 256;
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

#[derive(Default)]
struct State {
    replica: Replica,
    attachment: u64,
    composer: Composer,
    profile: bool,
    /// The relay's latest word on control; `None` until it says.
    controller: Option<bool>,
    /// The relay has answered `FEATURES`, or refused it.
    features: bool,
    /// The screen changed since the app last read it.
    screen: bool,
    pending: VecDeque<Value>,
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

impl Session {
    /// Attaches to `handle`, observing, through a relay that reads requests from
    /// `writer` and writes frames to `reader`.
    pub fn open(
        handle: &str,
        mut reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> Result<Session, String> {
        let mut state = State::default();
        state.attachment = state.replica.attach();
        let attach = attachment(handle)?;
        let session = Session {
            shared: Arc::new((Mutex::new(state), Condvar::new())),
            writer: Arc::new(WriteSide {
                w: Mutex::new(Some(Box::new(writer))),
                closing: AtomicBool::new(false),
            }),
        };
        session.send(CAPS, &attach)?;
        session.send(FEATURES, &[])?;
        let shared = session.shared.clone();
        let writer = session.writer.clone();
        let spawned = |e: std::io::Error| format!("could not start a thread: {e}");
        thread::Builder::new()
            .spawn(move || {
                loop {
                    let frame = protocol::read(&mut reader);
                    let (m, cv) = &*shared;
                    let mut st = lock(m);
                    if st.gone.is_some() {
                        break;
                    }
                    st.take(frame);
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
        let renewing = thread::Builder::new().spawn(move || {
            loop {
                thread::sleep(RENEW_EVERY);
                let (controller, gone) = {
                    let st = lock(&shared.0);
                    (st.controller == Some(true), st.gone.is_some())
                };
                if gone {
                    break;
                }
                if controller && let Err(why) = write(&writer, RENEW, &[]) {
                    // Control cannot be kept: never let the app go on showing it.
                    lock(&shared.0).broken(&why);
                    shared.1.notify_all();
                    break;
                }
            }
        });
        if let Err(e) = renewing {
            // The reader is running: end it too (the caller shuts the socket down).
            session.close();
            return Err(spawned(e));
        }
        Ok(session)
    }

    /// `{"act": "control" | "release" | "submit" | "key", ...}`. Its outcome comes as an event.
    /// A submission answered with an error was not sent; once accepted, its receipt
    /// event is the only outcome, "may have been sent" included.
    pub fn act(&self, intent: &Value) -> Result<(), String> {
        match intent["act"].as_str() {
            Some("control") => self.send(ACQUIRE, &[]),
            Some("release") => self.send(RELEASE, &[]),
            Some("submit") => {
                let id = intent["id"]
                    .as_u64()
                    .ok_or("a submission needs a numeric id")?;
                let text = intent["text"].as_str().ok_or("a submission needs text")?;
                let data = self.compose(id, text.as_bytes())?;
                if self.send(SUBMIT, &data).is_err() {
                    // Part of it may have reached the relay: never call it unsent.
                    let mut st = lock(&self.shared.0);
                    st.lose_submission("the connection ended while submitting");
                    self.shared.1.notify_all();
                }
                Ok(())
            }
            // The keys a phone keyboard lacks, by name: never free bytes. They take the
            // typing path, so they have no receipt; a refusal comes as an event.
            Some("key") => match intent["key"].as_str() {
                Some("interrupt") => self.send(INPUT, &[3]),
                Some("tab") => self.send(INPUT, b"\t"),
                Some("escape") => self.send(INPUT, &[27]),
                Some("up") => self.send(KEY, b"A"),
                Some("down") => self.send(KEY, b"B"),
                Some("right") => self.send(KEY, b"C"),
                Some("left") => self.send(KEY, b"D"),
                _ => Err("unknown key: use interrupt, tab, escape, up, down, left or right".into()),
            },
            _ => Err("unknown act: use control, release, submit or key".into()),
        }
    }

    /// The composer's request for `text`, once the relay has said whether it confirms
    /// submissions (asked when the session opened).
    fn compose(&self, id: u64, text: &[u8]) -> Result<Vec<u8>, String> {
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
            if st.features || Instant::now() >= deadline {
                return st.composer.submit(id, text).map_err(String::from);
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
        let deadline = Instant::now() + timeout;
        let (m, cv) = &*self.shared;
        let mut st = lock(m);
        loop {
            if let Some(e) = st.pending.pop_front() {
                return e;
            }
            if st.screen {
                st.screen = false;
                // A failed bootstrap has no image. Keep the native view's last
                // screen in place and report the failure through disconnected.
                if st.replica.first_sequence().is_some() {
                    return screen(&st.replica);
                }
            }
            if let Some(why) = &st.gone {
                return json!({"event": "disconnected", "why": why});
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
                st.gone = Some("closed".into());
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
        write(&self.writer, kind, data).inspect_err(|why| {
            lock(&self.shared.0).broken(why);
            self.shared.1.notify_all();
        })
    }
}

impl State {
    /// One frame from the relay, or the end of its stream.
    fn take(&mut self, frame: std::io::Result<(u8, u64, Vec<u8>)>) {
        let attachment = self.attachment;
        match frame {
            Ok((CAPS, _, p)) if !self.profile && p == PROFILE => self.profile = true,
            Ok((kind, _, p)) if !self.profile => {
                let why = if kind == ERR {
                    clean(&p)
                } else {
                    "incompatible or missing attachment profile".into()
                };
                self.replica.lost(attachment, &why);
                self.screen = true;
                self.end(why);
            }
            Ok((ACK, _, p)) => {
                let now = match p.as_slice() {
                    b"controller" => true,
                    b"observer" => false,
                    _ => return,
                };
                if self.controller != Some(now) {
                    self.controller = Some(now);
                    let role = if now { "controller" } else { "observer" };
                    self.push(json!({"event": "role", "role": role}));
                }
            }
            Ok((FEATURES, _, p)) => {
                self.composer.features(&p);
                self.features = true;
            }
            // `FEATURES` is the first request after attaching, so the first refusal
            // after the attachment's acknowledgement answers it: a relay that predates
            // receipts. Send stays off.
            Ok((ERR, 0, _)) if !self.features && self.controller.is_some() => {
                self.composer.legacy();
                self.features = true;
            }
            Ok((RECEIPT, seq, p)) => {
                if self.composer.receipt(&p) {
                    // The earlier outcome of a reused id is not a new write: say so.
                    let repeat = Receipt::decode(&p).is_some_and(|r| r.repeat);
                    let e = receipt(self.composer.shown(), Some(seq), repeat);
                    self.push(e);
                }
            }
            Ok((PAGE, _, _)) => {}
            Ok((kind, seq, p)) => match self.replica.frame(attachment, kind, seq, &p) {
                Err(Refused::Lost(why)) => self.broken(&clean(why.as_bytes())),
                // Command replies are independent of view updates. Even after
                // END, the relay can still answer a request made before it.
                Ok(()) | Err(Refused::Retired) if kind == ERR && seq == 0 => {
                    self.push(json!({"event": "refused", "why": clean(&p)}));
                }
                Err(Refused::Retired) => {}
                Ok(()) => self.screen = true,
            },
            Err(_) => {
                self.replica
                    .lost(attachment, "connection lost; execution outcome unknown");
                self.screen = true;
                self.lose_submission("the connection ended before a receipt");
                self.end("the connection ended".into());
            }
        }
    }

    /// A submission without its receipt may have been sent; say so, once.
    fn lose_submission(&mut self, why: &str) {
        if self.composer.shown() == &Shown::Sending {
            self.composer.lost(why);
            let e = receipt(self.composer.shown(), None, false);
            self.push(e);
        }
    }

    /// The session cannot go on: the view is lost, an outstanding submission may have
    /// been sent, and nothing more will arrive.
    fn broken(&mut self, why: &str) {
        if self.gone.is_some() {
            return;
        }
        self.replica.lost(self.attachment, why);
        self.screen = true;
        self.lose_submission(why);
        self.end(why.into());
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

    fn end(&mut self, why: String) {
        if self.gone.is_none() {
            self.gone = Some(why);
        }
    }
}

fn write(side: &WriteSide, kind: u8, data: &[u8]) -> Result<(), String> {
    if data.len() > protocol::MAX {
        return Err("a request too large to send".into());
    }
    let mut guard = lock(&side.w);
    if side.closing.load(Ordering::SeqCst) {
        guard.take();
    }
    let w = guard.as_mut().ok_or("the session is closed")?;
    let written = w
        .write_all(&protocol::frame(kind, 0, data))
        .and_then(|_| w.flush());
    if side.closing.load(Ordering::SeqCst) {
        guard.take();
    }
    written.map_err(|e| format!("the connection ended: {e}"))
}

/// The screen as `kajo terminal watch` prints it, with `"event": "screen"`.
fn screen(r: &Replica) -> Value {
    let g = r.grid();
    let (status, sequence, why) = match r.status() {
        Status::Disconnected => ("disconnected", None, None),
        Status::Synchronizing => ("synchronizing", None, None),
        Status::Live { seq } => ("live", Some(seq), None),
        Status::Ended { seq } => ("ended", Some(seq), None),
        Status::LastSeen { seq, why } => ("last-seen", Some(seq), Some(why)),
        Status::Unavailable { why } => ("unavailable", None, Some(why)),
    };
    json!({
        "event": "screen",
        "status": status,
        "sequence": sequence,
        "why": why.map(|w| clean(w.as_bytes())),
        "columns": g.meta[0],
        "rows": g.meta[1],
        "cursor": [g.meta[2], g.meta[3]],
        "alternate_screen": g.meta[4] == 1,
        "cursor_visible": g.meta[5] == 1,
        "text": view::text(g),
        "widths": view::widths(g),
        "lines": view::runs(g)
            .iter()
            .map(|row| row.iter().map(run).collect())
            .collect::<Vec<Vec<Value>>>(),
    })
}

/// One run for painting: `x` and `text` always; `span`, `flags`, `fg` and `bg` only when
/// they say something (a unit grapheme, a style, a colour override).
fn run(r: &view::Run) -> Value {
    let mut o = json!({"x": r.x, "text": r.text});
    if let Some(span) = r.span {
        o["span"] = json!(span);
    }
    if r.flags != 0 {
        o["flags"] = json!(r.flags);
    }
    for (key, color) in [("fg", r.fg), ("bg", r.bg)] {
        if let Some([red, green, blue]) = color {
            o[key] = json!(format!("#{red:02x}{green:02x}{blue:02x}"));
        }
    }
    o
}

fn receipt(shown: &Shown, sequence: Option<u64>, repeat: bool) -> Value {
    let (state, written, of, why): (_, Option<u32>, Option<u32>, Option<&str>) = match shown {
        Shown::Draft | Shown::Sending => ("sending", None, None, None),
        Shown::Written { bytes } => ("written", Some(*bytes), Some(*bytes), None),
        Shown::Partly { written, of, why } => {
            ("partly-written", Some(*written), Some(*of), Some(why))
        }
        Shown::Refused { why } => ("refused", Some(0), None, Some(why)),
        Shown::Busy { why } => ("busy", Some(0), None, Some(why)),
        Shown::Duplicate { why } => ("duplicate", Some(0), None, Some(why)),
        Shown::MayHaveBeenSent { why } => ("may-have-been-sent", None, None, Some(why)),
    };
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
