//! Experimental native Kajo execution owner.
mod client;
mod io;
mod registry;
#[allow(dead_code)]
mod engine {
    include!("engine.rs");
    pub struct Replies {
        pub buf: Vec<u8>,
        pub omitted: u64,
    }
    unsafe extern "C" fn response(_: H, user: H, p: *const u8, n: usize) {
        if user.is_null() || p.is_null() {
            return;
        }
        let slot = unsafe { &mut *user.cast::<Replies>() };
        if n > 8192 - slot.buf.len() {
            slot.omitted = slot.omitted.saturating_add(1);
            return;
        }
        slot.buf
            .extend_from_slice(unsafe { std::slice::from_raw_parts(p, n) })
    }
    pub fn bind_replies(t: &mut Term, r: &mut Replies) {
        unsafe {
            ok(ghostty_terminal_set(t.0, 1, out(r)));
            ok(ghostty_terminal_set(t.0, 2, response as *const c_void))
        }
    }
}
use engine::{Render, Term};
use io::{bad, hex};
use kajo_client_core::{protocol, submit, view, wire};
use protocol::*;
use std::{
    fs::{self, File},
    io::{Read, Result, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    process::Child,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
type Packet = Arc<Vec<u8>>;
/// How long one write may wait for a program that is not reading its terminal.
const PTY_WRITE: Duration = Duration::from_millis(250);
/// Every request id this terminal session has answered, so that a repeat is never
/// written again: it gets its original receipt while one of the last 64 is kept, and
/// a duplicate answer after that. Ids are never forgotten (eight bytes each); the
/// session, and so the ledger, ends with its owner.
#[derive(Default)]
struct Ledger {
    receipts: std::collections::VecDeque<Receipt>,
    ids: std::collections::HashSet<u64>,
}
impl Ledger {
    const RECEIPTS: usize = 64;
    /// `None`: never seen. `Some(None)`: seen, receipt no longer kept.
    fn seen(&self, id: u64) -> Option<Option<&Receipt>> {
        if let Some(r) = self.receipts.iter().find(|r| r.id == id) {
            return Some(Some(r));
        }
        self.ids.contains(&id).then_some(None)
    }
    fn record(&mut self, r: Receipt) {
        self.ids.insert(r.id);
        if self.receipts.len() == Self::RECEIPTS {
            self.receipts.pop_front();
        }
        self.receipts.push_back(r);
    }
}
const REPLY_PENDING: &str = "terminal reply pending; no input written";
const REPLY_FAILED: &str = "terminal reply failed; input disabled";
const RETRY_MIN: Duration = Duration::from_millis(5);
#[derive(Clone)]
struct Tx {
    queue: SyncSender<Packet>,
    signal: Arc<UnixStream>,
}
impl Tx {
    fn try_send(&self, p: Packet) -> std::result::Result<(), mpsc::TrySendError<Packet>> {
        self.queue.try_send(p)?;
        let _ = (&*self.signal).write(&[1]);
        Ok(())
    }
}
enum E {
    Bytes(Vec<u8>),
    Eof,
    ReadFailure,
    /// A call is waiting in the control queue.
    Wake,
}
fn reader_failure(failed: &AtomicBool) -> E {
    // The following send may block behind a full queue. Stop must see
    // the failure even if its bounded drain cannot reach that event.
    failed.store(true, Ordering::Release);
    E::ReadFailure
}
/// Control travels on its own queue: terminal output can fill the event queue without
/// delaying or losing an interrupt, a stop or an inspection.
/// A request, where to answer it, and how to tell whether its caller is still there.
struct Call(Req, Tx, Receiver<()>, Arc<AtomicBool>, Option<UnixStream>);
// All connections share one sender so closing admission and taking the last
// backlog cannot race. Never hold the lock over a socket operation.
type Calls = Arc<Mutex<Option<SyncSender<Call>>>>;
/// A view: its operation, where its frames go, how many it still takes, whether its
/// connection lives and, once known, the signal that connection gives after each write.
type View = (u8, Tx, u32, Arc<AtomicBool>, Option<Receiver<()>>);
const CALLS: usize = 64;
const EVENTS: usize = 32;
const REAPED: &[u8] = b"stopped; direct child reaped";
const STOPPED: &[u8] = b"terminal stopped";
const BUSY: &[u8] = b"owner busy; nothing was done; retry";

// Take at most the backlog that could have been present when Stop arrived.
// Waiting for an empty queue could follow a busy writer forever.
fn queued_at_stop(rx: &Receiver<E>) -> impl Iterator<Item = E> + '_ {
    rx.try_iter().take(EVENTS)
}

fn try_send(tx: &Tx, b: Vec<u8>) {
    let _ = tx.try_send(Arc::new(b));
}
fn at_capacity(calls: &Calls) -> &'static [u8] {
    if calls.lock().unwrap().is_none() {
        STOPPED
    } else {
        BUSY
    }
}
fn listen(sock: UnixListener, calls: Calls, q: SyncSender<E>) {
    let live = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        for s in sock.incoming() {
            let mut s = match s {
                Ok(s) => s,
                Err(_) => {
                    // Out of descriptors or similar: wait for some to free, do not spin.
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
            };
            if live.fetch_add(1, Ordering::AcqRel) >= 16 {
                live.fetch_sub(1, Ordering::AcqRel);
                let _ = s.set_write_timeout(Some(Duration::from_millis(100)));
                let _ = s.write_all(&frame(ERR, 0, at_capacity(&calls)));
                continue;
            }
            let live = live.clone();
            let q = q.clone();
            let calls = calls.clone();
            thread::spawn(move || {
                struct Guard(Arc<AtomicUsize>);
                impl Drop for Guard {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::AcqRel);
                    }
                }
                let _guard = Guard(live);
                let _ = connection(s, calls, q);
            });
        }
    });
}
fn connection(mut s: UnixStream, calls: Calls, q: SyncSender<E>) -> Result<()> {
    io::peer(&s)?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_millis(500)))?;
    let req = Req::read(&mut s)?;
    let (queue, rx) = mpsc::sync_channel(4);
    let (signal, mut wake) = UnixStream::pair()?;
    signal.set_nonblocking(true)?;
    wake.set_nonblocking(true)?;
    let tx = Tx {
        queue,
        signal: Arc::new(signal),
    };
    let (done, seen) = mpsc::sync_channel(1);
    struct Alive(Arc<AtomicBool>);
    impl Drop for Alive {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release)
        }
    }
    let alive = Alive(Arc::new(AtomicBool::new(true)));
    let call = Call(req, tx, seen, alive.0.clone(), s.try_clone().ok());
    let refused = match calls.lock().unwrap().as_ref() {
        None => Some(STOPPED),
        Some(sender) => sender.try_send(call).err().map(|_| BUSY),
    };
    if let Some(why) = refused {
        // A silent close is indistinguishable from a lost host.
        s.write_all(&frame(ERR, 0, why))?;
        return Ok(());
    }
    // If the event queue is full the owner is working and checks calls after each batch.
    let _ = q.try_send(E::Wake);
    use std::os::fd::AsRawFd;
    loop {
        match rx.try_recv() {
            Ok(b) => {
                s.write_all(&b)?;
                let _ = done.try_send(());
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let mut f = [
            libc::pollfd {
                fd: s.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        if unsafe { libc::poll(f.as_mut_ptr(), 2, -1) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if f[0].revents != 0 {
            break;
        }
        if f[1].revents != 0 {
            let mut b = [0; 64];
            let _ = wake.read(&mut b);
        }
    }
    Ok(())
}
fn finish_stop(
    seq: u64,
    seen: Receiver<()>,
    ending: Vec<(Receiver<()>, Arc<UnixStream>)>,
    calls: Calls,
    called: Receiver<Call>,
) {
    calls.lock().unwrap().take();
    let until = Instant::now() + Duration::from_millis(900);
    // Refuse the bounded backlog before waiting for any writes. A slow
    // viewer must not turn a known refusal into an unknown submission.
    let mut replies = vec![seen];
    for Call(_, tx, written, _, _) in called.try_iter() {
        try_send(&tx, frame(ERR, seq, STOPPED));
        replies.push(written);
    }
    // View queues are now closed. Wake each writer so it exits after END.
    for (_, wake) in &ending {
        let _ = wake.as_ref().write(&[1]);
    }
    for written in replies {
        let _ = written.recv_timeout(until.saturating_duration_since(Instant::now()));
    }
    // A view may have earlier frames in flight. Wait for its writer to
    // disconnect, not just for the first frame, under the same deadline.
    for (written, _) in ending {
        while written
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .is_ok()
        {}
    }
}

struct Owner {
    term: Term,
    render: Render,
    master: File,
    child: Child,
    status: Option<std::process::ExitStatus>,
    eof: bool,
    reader_failed: Arc<AtomicBool>,
    stop_outcome: Option<&'static [u8]>,
    seq: u64,
    views: Vec<View>,
    /// Views that were sent their end: each connection's write signal and its wake-up,
    /// until the end is written.
    ending: Vec<(Receiver<()>, Arc<UnixStream>)>,
    /// The call being served attached to an ended terminal and was sent its end.
    ended_at_attach: bool,
    inc: [u8; 16],
    key: [u8; 32],
    lease: Option<([u8; 32], Instant)>,

    replies: Box<engine::Replies>,
    dropped: u64,
    overruns: u64,
    reply_failed: bool,
    retry_delay: Duration,
    pty_bytes: u64,
    ledger: Ledger,
    /// Bytes written to the terminal for submissions, for `inspect`.
    submitted: u64,
}
fn new_owner(
    term: Term,
    render: Render,
    master: File,
    child: Child,
    inc: [u8; 16],
    key: [u8; 32],
) -> Owner {
    let mut owner = Owner {
        term,
        render,
        master,
        child,
        status: None,
        eof: false,
        reader_failed: Arc::new(AtomicBool::new(false)),
        stop_outcome: None,
        seq: 0,
        views: vec![],
        ending: vec![],
        ended_at_attach: false,
        inc,
        key,
        lease: None,
        replies: Box::new(engine::Replies {
            buf: Vec::new(),
            omitted: 0,
        }),
        dropped: 0,
        overruns: 0,
        reply_failed: false,
        retry_delay: RETRY_MIN,
        pty_bytes: 0,
        ledger: Ledger::default(),
        submitted: 0,
    };
    engine::bind_replies(&mut owner.term, &mut owner.replies);
    owner
}

impl Owner {
    fn render(&mut self, all: bool) -> Result<Vec<u8>> {
        let rows = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.render.rows(&self.term, all)
        }))
        .map_err(|_| bad("cell outside supported projection limits"))?;
        let b = wire::delta(self.term.meta(), &rows);
        if b.len() > MAX {
            return Err(bad("projection exceeds frame limit"));
        }
        Ok(b)
    }
    fn event(&mut self, k: u8, p: &[u8]) {
        self.seq += 1;
        let b = if k == END {
            Some(Arc::new(frame(k, self.seq, p)))
        } else if self
            .views
            .iter()
            .any(|(op, _, _, alive, _)| *op == B && alive.load(Ordering::Acquire))
        {
            match self.render(k == RESIZE) {
                Ok(v) => Some(Arc::new(frame(ROWS, self.seq, &v))),
                // Tell viewers why their view ends; they may attach again later.
                Err(e) => {
                    let why = Arc::new(frame(ERR, self.seq, e.to_string().as_bytes()));
                    for (_, tx, _, _, _) in &self.views {
                        let _ = tx.try_send(why.clone());
                    }
                    None
                }
            }
        } else {
            None
        };
        self.views.retain_mut(|(_, tx, remaining, alive, written)| {
            if !alive.load(Ordering::Acquire) {
                return false;
            }
            let x = b.as_ref();
            let keep = x.is_some_and(|p| match tx.try_send(p.clone()) {
                Ok(()) => {
                    if k == END
                        && let Some(written) = written.take()
                    {
                        self.ending.push((written, tx.signal.clone()));
                    }
                    true
                }
                Err(mpsc::TrySendError::Full(_)) => {
                    self.overruns += 1;
                    false
                }
                Err(_) => false,
            });
            if !keep {
                self.dropped += 1
            }
            if *remaining != u32::MAX {
                *remaining -= 1;
            }
            keep && *remaining > 0 && k != END
        });
    }
    /// The callback appends only whole reports to this bounded buffer. The
    /// driver may accept any prefix, even just ESC [. Keep the exact suffix
    /// ahead of later replies and never wait here for the child to read.
    fn flush_replies(&mut self) {
        let replies = &mut self.replies;
        if replies.buf.is_empty() {
            return;
        }
        if !self.eof && self.stop_outcome.is_none() && !self.reply_failed {
            let (done, error) = io::write_counted(&self.master, &replies.buf, Duration::ZERO);
            replies.buf.drain(..done);
            if error.is_none() {
                self.retry_delay = if done > 0 {
                    RETRY_MIN
                } else {
                    (self.retry_delay * 2).min(Duration::from_millis(250))
                };
                return;
            }
            // After a hard error we cannot safely resume input behind a
            // possibly incomplete control sequence. Inspection and Stop stay live.
            self.reply_failed = true;
        }
        replies.buf.clear();
        replies.omitted = replies.omitted.saturating_add(1);
    }

    fn before_input(&mut self) -> std::result::Result<(), &'static str> {
        self.flush_replies();
        if self.reply_failed {
            Err(REPLY_FAILED)
        } else if !self.replies.buf.is_empty() {
            Err(REPLY_PENDING)
        } else {
            Ok(())
        }
    }

    // Apply a terminal event, including any output produced during Stop.
    fn absorb(&mut self, e: E) -> Result<()> {
        match e {
            E::Bytes(v) => {
                self.term.feed(&v);
                self.pty_bytes += v.len() as u64;
                self.flush_replies();
                self.event(VT, &v)
            }
            E::ReadFailure => return Err(bad("PTY read failure; outcome unknown")),
            E::Eof => {
                self.eof = true;
                // The session leader can outlive its last open PTY descriptor.
                // Retire the lease before publishing END, not on child exit.
                self.lease = None;
                self.flush_replies();
                self.event(END, b"PTY stream ended, not an observed exit code");
                self.reap()?;
            }
            E::Wake => self.flush_replies(),
        }
        Ok(())
    }
    fn reap(&mut self) -> Result<()> {
        if self.status.is_none() {
            self.status = self.child.try_wait()?
        }
        Ok(())
    }
    /// Keep the signalling outcome across retries. The reply is sent only
    /// after reaping and publishing the stop marker, never on a timeout.
    fn begin_stop(&mut self) -> Result<&'static [u8]> {
        if let Some(reply) = self.stop_outcome {
            return Ok(reply);
        }
        let reply: &'static [u8] = if self.status.is_some() {
            // The PID can already have been reused. Only consult the PTY:
            // the reader may not have queued EOF after the last slave closed.
            if self.eof || io::pty_hung_up(&self.master)? {
                REAPED
            } else {
                b"stopped; shell had exited; processes still holding the terminal were not signalled"
            }
        } else if io::stop_groups(&self.master, &self.child)? > 0 {
            b"stopped; direct child reaped; background jobs owned by another user were not signalled"
        } else {
            REAPED
        };
        self.stop_outcome = Some(reply);
        self.flush_replies();
        Ok(reply)
    }

    /// On macOS even a killed writer can be waiting for PTY output to
    /// drain. Blocking in wait() here strands the reader on a full queue.
    fn await_exit(&mut self, events: &Receiver<E>) -> Result<bool> {
        // Signalling has succeeded. Even if reaping times out, the old
        // controller must never write to the retiring terminal again.
        self.lease = None;
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            self.reap()?;
            if self.status.is_some() {
                // Exit can race a last batch of bytes, EOF or a fatal reader
                // error. Check that backlog before confirming the stop.
                for event in queued_at_stop(events) {
                    self.absorb(event)?;
                }
                if self.reader_failed.load(Ordering::Acquire) {
                    self.absorb(E::ReadFailure)?;
                }
                return Ok(true);
            }
            if Instant::now() >= until {
                return Ok(false);
            }
            match events.recv_timeout(Duration::from_millis(2)) {
                Ok(event) => self.absorb(event)?,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(_) => return Err(bad("PTY reader disconnected during Stop")),
            }
        }
    }
    /// Answers one submission. After its id is read, every path gives exactly one
    /// receipt; only a request too short to carry an id is an error.
    fn submit(
        &mut self,
        r: &Req,
        caller: &AtomicBool,
        peer: Option<&UnixStream>,
    ) -> Result<Receipt> {
        if r.data.len() < 8 {
            return Err(bad("malformed submission"));
        }
        let id = u64::from_le_bytes(r.data[..8].try_into().unwrap());
        let text = &r.data[8..];
        let total = text.len() as u32;
        let answer = |outcome, written, why: &str| Receipt {
            id,
            outcome,
            repeat: false,
            written,
            total,
            why: why.into(),
        };
        // The ledger belongs to this incarnation.
        if r.inc != self.inc {
            return Ok(answer(Outcome::Refused, 0, "stale execution incarnation"));
        }
        // A repeat gets its original receipt even without the current lease: nothing
        // is written either way, and "refused" would say the text was not written
        // when it may have been, inviting the duplicate this ledger exists to prevent.
        match self.ledger.seen(id) {
            Some(Some(earlier)) => {
                return Ok(Receipt {
                    repeat: true,
                    ..earlier.clone()
                });
            }
            Some(None) => {
                return Ok(Receipt {
                    repeat: true,
                    ..answer(
                        Outcome::Duplicate,
                        0,
                        "this request id was used before; its outcome is no longer kept",
                    )
                });
            }
            None => {}
        }
        if self
            .lease
            .is_some_and(|(_, expiry)| expiry <= Instant::now())
        {
            self.lease = None;
        }
        let receipt = if self.eof {
            answer(Outcome::Refused, 0, "terminal stream ended")
        } else if !self.lease.as_ref().is_some_and(|x| io::same(&x.0, &r.key)) {
            answer(Outcome::Refused, 0, "current controller lease required")
        } else if self.reap().is_err() || self.status.is_some() {
            answer(Outcome::Refused, 0, "the terminal has ended")
        } else if text.is_empty() {
            answer(Outcome::Refused, 0, "empty submission")
        } else if let Err(why) = submittable(text) {
            answer(Outcome::Refused, 0, why)
        } else if peer.is_none() {
            // Its socket could not be kept to ask (out of descriptors): do not write
            // for a caller whose presence cannot be checked.
            answer(
                Outcome::Refused,
                0,
                "the owner could not check that the caller is still there; nothing was written",
            )
        } else if let Err(why) = self.before_input() {
            answer(Outcome::Refused, 0, why)
        } else if !caller.load(Ordering::Acquire) || peer.is_some_and(io::peer_closed) {
            // The caller gave up waiting (a relay says "may have been sent" after its
            // patience) and may already be submitting the next one: never write this
            // one behind its back. Its socket is asked directly, right now: the flag
            // is set only once the connection's own thread notices.
            answer(
                Outcome::Refused,
                0,
                "the caller is gone; nothing was written",
            )
        } else {
            let (done, error) = io::write_counted(&self.master, text, PTY_WRITE);
            self.submitted += done as u64;
            let why = match &error {
                Some(e) => format!("{done} of {total} bytes reached the terminal, then: {e}"),
                None if done < text.len() => {
                    format!(
                        "the program is not reading: {done} of {total} bytes reached the terminal"
                    )
                }
                None => String::new(),
            };
            match done {
                0 => answer(Outcome::Refused, 0, &why),
                n if n == text.len() => answer(Outcome::Written, total, ""),
                n => answer(Outcome::Partly, n as u32, &why),
            }
        };
        self.ledger.record(receipt.clone());
        Ok(receipt)
    }
    /// Only an authorized Stop returns a pending reply. The serve loop must
    /// still confirm child exit and record the stop before acknowledging it.
    fn call(
        &mut self,
        r: Req,
        tx: &Tx,
        alive: Arc<AtomicBool>,
        peer: Option<&UnixStream>,
    ) -> Result<Option<&'static [u8]>> {
        self.views.retain(|v| v.3.load(Ordering::Acquire));
        if r.op == ID {
            try_send(tx, frame(ACK, self.seq, hex(&self.inc).as_bytes()));
            return Ok(None);
        }
        if r.op == SUBMIT {
            let receipt = self.submit(&r, &alive, peer)?;
            try_send(tx, frame(RECEIPT, self.seq, &receipt.encode()));
            return Ok(None);
        }
        if r.inc != self.inc {
            return Err(bad("stale execution incarnation"));
        }
        let now = Instant::now();
        if self.lease.is_some_and(|(_, expiry)| expiry <= now) {
            self.lease = None;
        }
        if matches!(r.op, ACQUIRE | STOP) && !io::same(&r.key, &self.key) {
            return Err(bad("owner capability required"));
        }
        if matches!(
            r.op,
            INPUT | SIZE | INTERRUPT | RELEASE | RENEW | KEY | MOUSE
        ) && !self.lease.as_ref().is_some_and(|x| io::same(&x.0, &r.key))
        {
            return Err(bad(
                &ControlRefusal::Lost.tag("current controller lease required")
            ));
        }
        self.reap()?;
        if (self.status.is_some() || self.eof)
            && matches!(r.op, INPUT | KEY | MOUSE | SIZE | INTERRUPT)
        {
            return Err(bad("child ended"));
        }
        if matches!(r.op, INPUT | KEY | MOUSE | INTERRUPT) {
            self.before_input().map_err(bad)?;
        }
        match r.op {
            ACQUIRE => {
                if self.stop_outcome.is_some() {
                    return Err(bad("terminal stopping"));
                }
                if self.eof {
                    return Err(bad("terminal stream ended"));
                }
                if self.lease.is_some() {
                    return Err(bad(&ControlRefusal::Busy.tag("controller busy")));
                }
                if self.status.is_some() {
                    return Err(bad("child ended"));
                }
                let ttl = u32::from_le_bytes(r.data.try_into().map_err(|_| bad("lease duration"))?);
                if !(100..=5000).contains(&ttl) {
                    return Err(bad("lease duration out of bounds"));
                }
                let token = io::random()?;
                self.lease = Some((token, now + Duration::from_millis(ttl.into())));
                try_send(tx, frame(ACK, self.seq, &token));
            }
            RENEW => {
                self.lease = Some((r.key, now + Duration::from_secs(5)));
                try_send(tx, frame(ACK, self.seq, b"renewed"))
            }
            CAPS => try_send(tx, frame(ACK, self.seq, PROFILE)),
            FEATURES => try_send(tx, frame(ACK, self.seq, RECEIPT_V1)),
            PAGE => {
                if r.data.len() != 14 {
                    return Err(bad("history page arguments"));
                }
                let cut = u64::from_le_bytes(r.data[..8].try_into().unwrap());
                if cut != u64::MAX && cut != self.seq {
                    return Err(bad("history changed; request a fresh cut"));
                }
                let start = u32::from_le_bytes(r.data[8..12].try_into().unwrap());
                let limit = u16::from_le_bytes(r.data[12..].try_into().unwrap());
                let lines = self.term.history(start, limit)?;
                let b = serde_json::to_vec(
                    &serde_json::json!({"sequence":self.seq,"start":start,"total":self.term.meta()[8],"lines":lines}),
                )?;
                try_send(tx, frame(ACK, self.seq, &b))
            }
            MOUSE => {
                if r.data.len() != 6 {
                    return Err(bad("invalid pointer"));
                }
                let [button, end, x0, x1, y0, y1]: [u8; 6] = r.data.try_into().unwrap();
                let x = u16::from_le_bytes([x0, x1]);
                let y = u16::from_le_bytes([y0, y1]);
                let meta = self.term.meta();
                if button > 127
                    || end > 1
                    || x == 0
                    || y == 0
                    || x > meta[0]
                    || y > meta[1]
                    || meta[9] == 0
                {
                    return Err(bad("pointer outside enabled terminal"));
                }
                let bytes = if self.term.mode(1006) {
                    format!("\x1b[<{button};{x};{y}{}", if end == 1 { 'm' } else { 'M' })
                        .into_bytes()
                } else {
                    if x > 223 || y > 223 {
                        return Err(bad("pointer outside classic mouse range"));
                    }
                    vec![
                        27,
                        b'[',
                        b'M',
                        32 + if end == 1 { (button & 28) | 3 } else { button },
                        32 + x as u8,
                        32 + y as u8,
                    ]
                };
                io::write_within(&self.master, &bytes, PTY_WRITE)?;
                try_send(tx, frame(ACK, self.seq, b"written"))
            }
            KEY => {
                let app = self.term.mode(1);
                let bytes = match r.data.as_slice() {
                    [k @ (b'A' | b'B' | b'C' | b'D' | b'H' | b'F')] => {
                        vec![27, if app { b'O' } else { b'[' }, *k]
                    }
                    b"paste-start" if self.term.paste() => b"\x1b[200~".to_vec(),
                    b"paste-end" if self.term.paste() => b"\x1b[201~".to_vec(),
                    b"paste-start" | b"paste-end" => vec![],
                    _ => return Err(bad("unknown key")),
                };
                io::write_within(&self.master, &bytes, PTY_WRITE)?;
                try_send(tx, frame(ACK, self.seq, b"written"))
            }
            RELEASE => {
                self.lease = None;
                try_send(tx, frame(ACK, self.seq, b"released"))
            }
            INSPECT => {
                let m = self.term.meta();
                let msg = format!(
                    "incarnation={} pid={} seq={} cols={} rows={} history={} running={} eof={} clients={} owner_pid={} dropped={} bytes={} reply_drops={} paste={} overruns={} controller_active={} exit={} submitted={}",
                    hex(&self.inc),
                    self.child.id(),
                    self.seq,
                    m[0],
                    m[1],
                    m[8],
                    self.status.is_none(),
                    self.eof,
                    self.views.len(),
                    std::process::id(),
                    self.dropped,
                    self.pty_bytes,
                    self.replies.omitted,
                    self.term.paste(),
                    self.overruns,
                    self.lease.is_some(),
                    self.status
                        .map(|s| s.to_string().replace(' ', "_"))
                        .unwrap_or_else(|| "unknown".into()),
                    self.submitted
                );
                try_send(tx, frame(ACK, self.seq, msg.as_bytes()));
            }
            B => {
                let frames = u32::from_le_bytes(
                    r.data
                        .as_slice()
                        .try_into()
                        .map_err(|_| bad("invalid attach frame count"))?,
                );
                if frames != u32::MAX && !(1..=65536).contains(&frames) {
                    return Err(bad("invalid attach frame count"));
                }
                if self.views.len() >= 12 {
                    return Err(bad("subscriber limit"));
                }
                let (k, data) = (ROWS, self.render(true)?);
                try_send(tx, frame(k, self.seq, &data));
                if frames > 1 && self.eof {
                    try_send(tx, frame(END, self.seq, b"PTY ended"));
                    self.ended_at_attach = true;
                } else if frames > 1 {
                    self.views.push((r.op, tx.clone(), frames - 1, alive, None));
                }
            }
            INPUT => {
                if r.data.is_empty() {
                    return Err(bad("empty input"));
                }
                io::write_within(&self.master, &r.data, PTY_WRITE)?;
                try_send(
                    tx,
                    frame(ACK, self.seq, b"accepted by PTY; app delivery unconfirmed"),
                )
            }
            SIZE => {
                if r.data.len() != 4 {
                    return Err(bad("invalid size"));
                }
                let c = u16::from_le_bytes(r.data[..2].try_into().unwrap());
                let rows = u16::from_le_bytes(r.data[2..].try_into().unwrap());
                if !(10..=160).contains(&c) || !(2..=60).contains(&rows) {
                    return Err(bad("size outside limits"));
                }
                io::size(&self.master, c, rows)?;
                self.term.resize(c, rows);
                self.flush_replies();
                self.event(RESIZE, &r.data);
                try_send(tx, frame(ACK, self.seq, b"resized"))
            }
            STOP => return self.begin_stop().map(Some),
            INTERRUPT => {
                io::write_within(&self.master, &[3], PTY_WRITE)?;
                try_send(
                    tx,
                    frame(
                        ACK,
                        self.seq,
                        b"interrupt character queued, interpreted by termios",
                    ),
                )
            }
            _ => return Err(bad("unsupported operation")),
        }
        Ok(None)
    }
}
fn serve(dir: &Path) -> Result<()> {
    io::validate_dir(dir)?;
    let dir = dir.canonicalize()?;
    let _lifetime = registry::lock(&dir)?;
    let inc = io::unhex(
        std::str::from_utf8(&io::private_read(&dir.join("incarnation"), 32)?)
            .map_err(|_| bad("invalid launch fence"))?,
    )?;
    let key = io::random()?;
    // No stale socket replacement. Catalogue allocates a fresh private directory per attempt.
    if dir.join("writer").exists() {
        return Err(bad("refusing to reuse an attempt directory"));
    }
    let listener = UnixListener::bind(dir.join("socket"))?;
    fs::set_permissions(dir.join("socket"), fs::Permissions::from_mode(0o600))?;
    io::create(&dir.join("writer"), hex(&key).as_bytes())?;
    // Verify the engine and policy before launching any process.
    let term = Term::new();
    let render = Render::new();
    let (mut child, master) = io::spawn(&dir)?;
    let mut read = match master.try_clone() {
        Ok(p) => p,
        Err(e) => {
            child.kill().ok();
            child.wait().ok();
            return Err(e);
        }
    };
    use std::os::fd::AsRawFd;
    let fd = master.as_raw_fd();
    if unsafe {
        libc::fcntl(
            fd,
            libc::F_SETFL,
            libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK,
        )
    } < 0
    {
        let e = std::io::Error::last_os_error();
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let (q, rx) = mpsc::sync_channel(EVENTS);
    let (calls, called) = mpsc::sync_channel(CALLS);
    let calls = Arc::new(Mutex::new(Some(calls)));
    listen(listener, calls.clone(), q.clone());
    let mut owner = new_owner(term, render, master, child, inc, key);
    let failed = owner.reader_failed.clone();
    thread::spawn(move || {
        let mut b = [0; 8192];
        loop {
            match read.read(&mut b) {
                Ok(0) => break,
                Ok(n) => {
                    if q.send(E::Bytes(b[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let mut p = libc::pollfd {
                        fd: read.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    if unsafe { libc::poll(&mut p, 1, -1) } < 0
                        && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                    {
                        let _ = q.send(reader_failure(&failed));
                        return;
                    }
                }
                Err(e) if cfg!(target_os = "linux") && e.raw_os_error() == Some(libc::EIO) => break,
                Err(_) => {
                    let _ = q.send(reader_failure(&failed));
                    return;
                }
            }
        }
        let _ = q.send(E::Eof);
    });
    let mut pending: Option<E> = None;
    'serve: loop {
        // Calls first, every turn, at most a queue's worth so they cannot starve output
        // either: output is handled in bounded batches between them.
        for _ in 0..CALLS {
            let Ok(Call(r, tx, seen, alive, peer)) = called.try_recv() else {
                break;
            };
            if r.op == STOP {
                // Preserve pending output and any EOF already queued, in order.
                if let Some(e) = pending.take() {
                    owner.absorb(e)?;
                }
                for e in queued_at_stop(&rx) {
                    owner.absorb(e)?;
                }
            }
            let attached = alive.clone();
            match owner.call(r, &tx, alive, peer.as_ref()) {
                Ok(Some(reply)) => {
                    // Terminal read failures are fatal here as in the main loop.
                    // A late exit or failed publication, by contrast, can be retried.
                    if !owner.await_exit(&rx)? {
                        try_send(
                            &tx,
                            frame(
                                ERR,
                                owner.seq,
                                b"shell exit unconfirmed; input disabled; retry Stop",
                            ),
                        );
                        continue;
                    }
                    if let Err(e) = io::publish(&dir, "ended", hex(&owner.inc).as_bytes()) {
                        try_send(&tx, frame(ERR, owner.seq, e.to_string().as_bytes()));
                        continue;
                    }
                    if !owner.eof {
                        owner.event(END, b"stopped");
                    }
                    try_send(&tx, frame(ACK, owner.seq, reply));
                    drop(tx);
                    finish_stop(owner.seq, seen, owner.ending, calls, called);
                    break 'serve;
                }
                Ok(None) => {
                    if std::mem::take(&mut owner.ended_at_attach) {
                        // An end sent at attach is waited for like any other. Forget
                        // the connections that have gone since.
                        owner.ending.retain(|(written, _)| {
                            !matches!(written.try_recv(), Err(mpsc::TryRecvError::Disconnected))
                        });
                        owner.ending.push((seen, tx.signal.clone()));
                    } else if let Some(view) = owner
                        .views
                        .last_mut()
                        .filter(|view| view.4.is_none() && Arc::ptr_eq(&view.3, &attached))
                    {
                        view.4 = Some(seen);
                    }
                }
                Err(e) => try_send(&tx, frame(ERR, owner.seq, e.to_string().as_bytes())),
            }
        }
        // A program can silently start reading again. Retry only while
        // there is a suffix, still waking immediately for calls and output.
        let wait = if owner.replies.buf.is_empty() {
            Duration::from_secs(10)
        } else {
            owner.retry_delay
        };
        match pending.take().map_or_else(|| rx.recv_timeout(wait), Ok) {
            Ok(E::Bytes(mut v)) => {
                let deadline = Instant::now() + Duration::from_millis(2);
                while v.len() < 256 * 1024 && Instant::now() < deadline {
                    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(E::Bytes(b)) => v.extend(b),
                        // A call arrived: finish this batch now and serve it.
                        Ok(E::Wake) => break,
                        Ok(other) => {
                            pending = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                owner.absorb(E::Bytes(v))?
            }
            Ok(e) => owner.absorb(e)?,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                owner.flush_replies();
                owner.reap()?;
            }
            Err(_) => break,
        }
    }
    fs::remove_file(dir.join("socket"))?;
    Ok(())
}
/// Why a call to the owner has no answer: the request never left (nothing can have
/// happened), or it left and its answer was lost (anything may have happened).
#[derive(Debug)]
pub(crate) enum Rpc {
    NotSent(std::io::Error),
    Lost(std::io::Error),
}
/// One call to the owner, returning its raw answer frame. A request that fails to
/// leave whole is never read as one by the owner, so it counts as not sent.
fn rpc_frame(dir: &Path, r: Req) -> std::result::Result<(u8, u64, Vec<u8>), Rpc> {
    let mut s = UnixStream::connect(dir.join("socket")).map_err(Rpc::NotSent)?;
    io::peer(&s).map_err(Rpc::NotSent)?;
    s.set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(Rpc::NotSent)?;
    s.set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(Rpc::NotSent)?;
    r.write(&mut s).map_err(Rpc::NotSent)?;
    protocol::read(&mut s).map_err(Rpc::Lost)
}
fn rpc(dir: &Path, r: Req) -> Result<Vec<u8>> {
    let mut s = UnixStream::connect(dir.join("socket"))?;
    io::peer(&s)?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    r.write(&mut s)?;
    let (k, _, p) = protocol::read(&mut s)?;
    match k {
        ACK => Ok(p),
        ERR => Err(bad(&String::from_utf8_lossy(&p))),
        _ => Err(bad("unexpected response")),
    }
}
fn lease(dir: &Path, inc: [u8; 16], key: [u8; 32], ms: u32) -> Result<[u8; 32]> {
    rpc(
        dir,
        Req {
            inc,
            key,
            op: ACQUIRE,
            data: ms.to_le_bytes().to_vec(),
        },
    )?
    .try_into()
    .map_err(|_| bad("lease response"))
}

fn main() {
    if let Err(e) = registry::entry() {
        eprintln!("kajo terminal: {e}");
        std::process::exit(1)
    }
}
#[test]
fn stop_does_not_follow_a_producer_that_keeps_refilling_the_queue() {
    let (tx, rx) = mpsc::sync_channel(EVENTS);
    for _ in 0..EVENTS {
        tx.try_send(E::Wake).unwrap();
    }
    let mut drained = 0;
    for _ in queued_at_stop(&rx) {
        drained += 1;
        assert!(drained <= EVENTS, "Stop followed fresh output");
        tx.try_send(E::Bytes(vec![1])).unwrap();
    }
    assert_eq!(drained, EVENTS);
}

#[cfg(test)]
mod ledger {
    use super::*;
    fn written(id: u64) -> Receipt {
        Receipt {
            id,
            outcome: Outcome::Written,
            repeat: false,
            written: 3,
            total: 3,
            why: String::new(),
        }
    }
    #[test]
    fn a_repeated_id_finds_its_receipt_then_only_its_id_and_never_nothing() {
        let mut l = Ledger::default();
        assert_eq!(l.seen(1), None);
        l.record(written(1));
        assert_eq!(l.seen(1), Some(Some(&written(1))));
        // 64 later receipts push it out; its id is still remembered.
        for id in 2..=65 {
            l.record(written(id));
        }
        assert_eq!(l.seen(1), Some(None));
        assert_eq!(l.seen(65), Some(Some(&written(65))));
        // However many follow, the id itself is never forgotten: a repeat of it can
        // never be written again in this terminal session.
        for id in 66..=5000 {
            l.record(written(id));
        }
        assert_eq!(l.seen(1), Some(None));
        assert_eq!(l.seen(2), Some(None));
        assert_eq!(l.seen(5001), None);
    }
}
#[cfg(test)]
mod control_queue {
    use super::*;
    #[test]
    fn a_stalled_viewer_cannot_delay_a_queued_submissions_refusal() {
        let (calls, called) = mpsc::sync_channel(1);
        let (queue, reply) = mpsc::sync_channel(1);
        let (signal, _peer) = UnixStream::pair().unwrap();
        let (written, seen) = mpsc::sync_channel(1);
        let request = || Req {
            op: SUBMIT,
            inc: [0; 16],
            key: [0; 32],
            data: vec![0; 8],
        };
        let tx = Tx {
            queue,
            signal: Arc::new(signal),
        };
        calls
            .try_send(Call(
                request(),
                tx,
                seen,
                Arc::new(AtomicBool::new(true)),
                None,
            ))
            .unwrap();
        let (ack, stopped) = mpsc::sync_channel(1);
        ack.send(()).unwrap();
        let (wake, mut viewer) = UnixStream::pair().unwrap();
        let (hold, stalled) = mpsc::sync_channel(1);
        let calls = Arc::new(Mutex::new(Some(calls)));
        let admission = calls.clone();
        let finish = thread::spawn(move || {
            finish_stop(
                7,
                stopped,
                vec![(stalled, Arc::new(wake))],
                admission,
                called,
            );
        });
        // The owner has reached the viewer's write barrier. Keep it there
        // until we check what the submission's connection can already send.
        viewer.read_exact(&mut [0]).unwrap();
        let response = reply.try_recv();
        // A later call must see a closed terminal, not be admitted into a
        // queue the owner will never service or told to retry as busy.
        let (mut client, server) = UnixStream::pair().unwrap();
        request().write(&mut client).unwrap();
        let (q, _events) = mpsc::sync_channel(1);
        let overloaded = at_capacity(&calls);
        connection(server, calls, q).unwrap();
        let (kind, _, text) = protocol::read(&mut client).unwrap();
        drop(hold);
        drop(written);
        finish.join().unwrap();
        assert_eq!(overloaded, STOPPED);
        assert_eq!(*response.unwrap(), frame(ERR, 7, b"terminal stopped"));
        assert_eq!(
            (kind, text.as_slice()),
            (ERR, b"terminal stopped".as_slice())
        );
    }

    #[test]
    fn a_full_control_queue_refuses_in_words_instead_of_closing_silently() {
        let (calls, _held) = mpsc::sync_channel::<Call>(0);
        let calls = Arc::new(Mutex::new(Some(calls)));
        let (q, _events) = mpsc::sync_channel(1);
        let (mut client, server) = UnixStream::pair().unwrap();
        Req {
            op: INSPECT,
            inc: [0; 16],
            key: [0; 32],
            data: vec![],
        }
        .write(&mut client)
        .unwrap();
        connection(server, calls, q).unwrap();
        let (kind, _, text) = protocol::read(&mut client).unwrap();
        assert_eq!((kind, text.as_slice()), (ERR, BUSY));
    }
}
#[cfg(test)]
mod vt_check {
    #[test]
    fn constructs_pinned_headless_engine() {
        let t = super::Term::new();
        assert_eq!(t.meta()[0], 80);
    }
}
#[cfg(test)]
mod palette {
    use super::*;
    /// The foreground of each cell of the first row after `bytes`.
    fn foregrounds(bytes: &[u8]) -> Vec<Option<[u8; 3]>> {
        let mut t = Term::new();
        t.feed(bytes);
        let rows = Render::new().rows(&t, true);
        let mut fg = vec![];
        wire::read_cells(&rows[0].1, t.meta()[0], |_, _, _, _, f, _| fg.push(f)).unwrap();
        fg
    }
    #[test]
    fn the_host_resolves_ansi_colours_with_kajo_inks_palette() {
        let fg = foregrounds(b"\x1b[31mr\x1b[91mR\x1b[33my\x1b[38;5;196mc\x1b[38;5;244mg\x1b[0md");
        assert_eq!(
            fg[..6],
            [
                Some([0xEE, 0x52, 0x32]),
                Some([0xFF, 0x6E, 0x4A]),
                Some([0xF4, 0xC3, 0x00]),
                Some([255, 0, 0]),
                Some([128, 128, 128]),
                None,
            ]
        );
        // A full reset, and a program's palette change undone with OSC 104, come back to
        // Kajo's colours, not the engine's default.
        let red = Some([0xEE, 0x52, 0x32]);
        assert_eq!(foregrounds(b"\x1bc\x1b[31mr")[0], red);
        assert_eq!(
            foregrounds(b"\x1b]4;1;rgb:00/00/ff\x07\x1b]104\x07\x1b[31mr")[0],
            red
        );
        assert_eq!(
            foregrounds(b"\x1b]4;1;rgb:00/00/ff\x07\x1b[31mr")[0],
            Some([0, 0, 255])
        );
    }
    #[test]
    fn the_hosts_sixteen_colours_are_those_of_kajo_ink_in_the_shared_theme() {
        // Read at run time from the repository root above the current directory, so only
        // the gate task that runs this test depends on the file (it declares it).
        let mut root = std::env::current_dir().unwrap();
        while !root.join("rust/theme.rs").is_file() {
            assert!(root.pop(), "no rust/theme.rs above the current directory");
        }
        let theme = &fs::read_to_string(root.join("rust/theme.rs")).unwrap();
        let preset = &theme[theme.find("const KAJO: Preset").expect("the KAJO preset")..];
        let list = &preset[preset.find("ansi: [").unwrap() + 7..];
        let list = &list[..list.find(']').unwrap()];
        let named = |name: &str| {
            let at = theme
                .find(&format!("pub const {name}: u32 = 0x"))
                .expect(name);
            let hex = &theme[at..].split("0x").nth(1).unwrap()[..6];
            u32::from_str_radix(hex, 16).unwrap()
        };
        // Line comments and digit separators are formatting, not colours.
        let list: String = list
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
            .replace('_', "");
        let ansi: Vec<u32> = list
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| match t.strip_prefix("0x") {
                Some(hex) => u32::from_str_radix(hex, 16).unwrap(),
                None => named(t),
            })
            .collect();
        assert_eq!(ansi, engine::KAJO_ANSI);
    }
}
#[cfg(test)]
mod display_contract {
    use super::*;
    #[test]
    fn printed_management_json_preserves_escaped_control_and_partial_status() {
        let escaped = r#"{"name":"\u009b","partial":true}"#;
        assert_eq!(
            client::management_output("list", escaped.as_bytes()).unwrap(),
            (escaped, true)
        );
        assert!(client::management_output("list", "{\"name\":\"\u{9b}\"}".as_bytes()).is_err());
    }
    #[test]
    fn wide_cluster_and_continuation_are_host_fields() {
        let mut t = Term::new();
        t.feed("界e\u{301}".as_bytes());
        let mut render = Render::new();
        let rows = render.rows(&t, true);
        let mut cells = vec![];
        wire::read_cells(&rows[0].1, 80, |x, w, _, s, _, _| {
            if x < 3 {
                cells.push((w, s.to_owned()))
            }
        })
        .unwrap();
        assert_eq!(cells[0], (1, "界".into()));
        assert_eq!(cells[1].0, 2);
        assert_eq!(cells[2], (0, "e\u{301}".into()));
    }
    #[test]
    fn retained_text_has_no_phantom_space_after_a_wide_grapheme() {
        let mut t = Term::new();
        t.feed("界e\u{301}\r\n".as_bytes());
        for _ in 0..40 {
            t.feed(b"row\r\n");
        }
        assert_eq!(t.history(0, 1).unwrap(), ["界e\u{301}"]);
    }
    #[test]
    fn incomplete_or_duplicate_rows_do_not_mutate_the_last_good_grid() {
        let mut term = Term::new();
        term.feed(b"stable");
        let mut r = Render::new();
        let rows = r.rows(&term, true);
        let mut v = wire::View::default();
        v.apply(&wire::delta(term.meta(), &rows)).unwrap();
        let intact = v.clone();
        let mut invalid = wire::delta(term.meta(), &rows[..1]);
        invalid.extend_from_within(20..);
        assert!(v.apply(&invalid).is_err());
        assert_eq!(v, intact);
        for end in [0, 1, 19, 22, invalid.len() - 1] {
            assert!(v.apply(&invalid[..end]).is_err());
            assert_eq!(v, intact);
        }
    }
    #[test]
    fn untrusted_cell_cannot_emit_local_escape() {
        let mut text = vec![0, 0, 0, 1, 0, 27, 0, 0];
        assert!(wire::read_cells(&text, 1, |_, _, _, _, _, _| {}).is_err());
        text[5] = b'a';
        assert!(wire::read_cells(&text, 1, |_, _, _, _, _, _| {}).is_ok());
    }
}
