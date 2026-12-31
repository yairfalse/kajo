//! Experimental native Kajo execution owner.
mod client;
mod engine;
mod execution;
mod flow;
pub use client::{Hosted, PaneFrame};
pub use engine::{Key, Shape};
use execution::Execution;
#[cfg(test)]
use execution::resize_requires_retirement;
pub use execution::{Direct, Mark, Matches, Presentation};
pub use execution::{Found, ROW};
mod io;
mod links;
mod marks;
pub use links::Link;
mod look;
pub use look::Heard;
mod signs;
pub use marks::Marked;
mod hand;
use hand::Hand;
pub use hand::Plain;
mod registry;
use engine::Engine;
use io::{bad, hex};
use kajo_client_core::{protocol, submit, view, wire};
use protocol::*;
use std::{
    collections::VecDeque,
    fs,
    io::{Read, Result, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
type Packet = Arc<Vec<u8>>;
/// How long one write may wait for a program that is not reading its terminal. In all it
/// takes less than the caller waits for its answer (`PATIENCE`).
const PTY_WRITE: Duration = Duration::from_millis(250);
/// Every request id this terminal session has answered, so that a repeat is never
/// written again: it gets its original receipt while one of the last 64 is kept, and
/// a duplicate answer after that. Ids are never forgotten or recycled; the
/// session, and so the ledger, ends with its owner.
struct Ledger {
    limit: usize,
    receipts: VecDeque<Receipt>,
    ids: std::collections::HashSet<u64>,
}
impl Ledger {
    const IDS: usize = 1 << 20;
    const RECEIPTS: usize = 64;
    fn new(limit: usize) -> Self {
        Self {
            limit,
            receipts: VecDeque::with_capacity(Self::RECEIPTS),
            ids: Default::default(),
        }
    }
    // The owner handles calls serially. Reserve before touching the PTY and
    // latch allocation failure: a refused id must never succeed on retry.
    fn reserve_id(&mut self) -> bool {
        if self.ids.len() >= self.limit || self.ids.try_reserve(1).is_err() {
            self.limit = self.ids.len();
            return false;
        }
        true
    }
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
const TOO_LONG: &str = "a line of this text is too long for a program that reads whole lines, as a shell does while it starts; nothing was written";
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
type Calls = Arc<Mutex<std::result::Result<SyncSender<Call>, &'static [u8]>>>;
enum Action {
    Continue,
    Stop(&'static [u8]),
    Retire,
}
/// A view: its operation, where its frames go, how many it still takes, whether its
/// connection lives and, once known, the signal that connection gives after each write.
type View = (u8, Tx, u32, Arc<AtomicBool>, Option<Receiver<()>>, bool);
const VIEWS: usize = 12;
/// To a viewer that did not say it draws more than `wire::HOSTED_LIMIT`.
const TOO_LARGE: &str =
    "this terminal is larger than this Kajo can show; update Kajo on this device";
/// What an owner answers, and always has, to an attachment that it does not understand.
const BAD_ATTACH: &str = "invalid attach frame count";
/// Each view of a desktop pane listens for signs too. The rest is for what they ask and type:
/// panes that only watch may never keep the one in control from being heard.
const CONNECTIONS: usize = VIEWS + signs::Teller::MOST + 4;
const CALLS: usize = 64;
const EVENTS: usize = 32;
/// The most output one event carries.
const BLOCK: usize = 8192;
const REAPED: &[u8] = b"stopped; direct child reaped";
const UNAVAILABLE: &[u8] = b"host unavailable, terminal outcome unknown";
const STOPPED: &[u8] = b"terminal stopped";
/// An owner that an older Kajo started says this too.
pub(crate) const UNSUPPORTED: &str = "unsupported operation";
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
    calls
        .lock()
        .unwrap()
        .as_ref()
        .err()
        .copied()
        .unwrap_or(BUSY)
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
            if live.fetch_add(1, Ordering::AcqRel) >= CONNECTIONS {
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
        Err(reason) => Some(*reason),
        Ok(sender) => sender.try_send(call).err().map(|_| BUSY),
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
fn finish_retirement(
    seq: u64,
    seen: Receiver<()>,
    ending: Vec<(Receiver<()>, Arc<UnixStream>)>,
    calls: Calls,
    called: Receiver<Call>,
    reason: &'static [u8],
) {
    *calls.lock().unwrap() = Err(reason);
    let until = Instant::now() + Duration::from_millis(900);
    // Refuse the bounded backlog before waiting for any writes. A slow
    // viewer must not turn a known refusal into an unknown submission.
    let mut replies = vec![seen];
    for Call(_, tx, written, _, _) in called.try_iter() {
        try_send(&tx, frame(ERR, seq, reason));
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

/// Kajo Ink's sixteen ANSI colours: the `KAJO` preset of rust/theme.rs, which a test
/// keeps this copy equal to.
pub const KAJO_ANSI: [u32; 16] = [
    0x2A2825, 0xEE5232, 0x9DB868, 0xF4C300, 0x6F95E0, 0xC68AB8, 0x6FB5B0, 0xD8CFBE, 0x7A756B,
    0xFF6E4A, 0xB5CF7F, 0xFFD83D, 0x93B1F0, 0xDDA6CF, 0x8FD0CA, 0xFFF8EA,
];
/// The palette the host resolves cell colours with, so every viewer shows Kajo's
/// colours: Kajo Ink's sixteen, then the standard 6×6×6 cube and grey ramp.
fn palette() -> [[u8; 3]; 256] {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let mut p = [[0; 3]; 256];
    for (slot, c) in p.iter_mut().zip(KAJO_ANSI) {
        *slot = [(c >> 16) as u8, (c >> 8) as u8, c as u8];
    }
    for i in 0..216 {
        p[16 + i] = [LEVELS[i / 36], LEVELS[i / 6 % 6], LEVELS[i % 6]];
    }
    for i in 0..24 {
        let v = 8 + 10 * i as u8;
        p[232 + i] = [v, v, v];
    }
    p
}

fn terminal() -> Result<Engine> {
    Engine::new(engine::Config {
        cols: 80,
        rows: 24,
        cell_pixels: (9, 18),
        palette: palette(),
        scrollback_bytes: 512 * 1024,
        continuation_bytes: 4096,
        reply_bytes: 8192,
    })
}

fn metadata(s: &engine::Screen) -> [u16; 10] {
    [
        s.cols,
        s.rows,
        s.x,
        s.y,
        s.alternate.into(),
        s.visible.into(),
        s.wrap.into(),
        s.keyboard.into(),
        s.history.min(u16::MAX as usize) as u16,
        s.tracking,
    ]
}

// Width, style, text length, two colour tags and a plain ASCII glyph.
// Styled and multibyte cells can still grow the buffer.
fn row_capacity(columns: u16) -> usize {
    usize::from(columns) * 8
}

fn append_cell(row: &mut Vec<u8>, cell: engine::Cell<'_>) {
    // Most cells are blank or one byte without colour overrides. Append
    // the whole encoding at once instead of growing the row field by field.
    let [lo, hi] = cell.style.to_le_bytes();
    match (cell.text, cell.foreground, cell.background) {
        ([], None, None) => return row.extend_from_slice(&[cell.width, lo, hi, 0, 0, 0, 0]),
        ([c], None, None) => return row.extend_from_slice(&[cell.width, lo, hi, 1, 0, *c, 0, 0]),
        _ => (),
    }
    row.push(cell.width);
    row.extend(cell.style.to_le_bytes());
    row.extend((cell.text.len() as u16).to_le_bytes());
    row.extend_from_slice(cell.text);
    for color in [cell.foreground, cell.background] {
        row.push(color.is_some().into());
        if let Some(rgb) = color {
            row.extend(rgb);
        }
    }
}

fn history(term: &Engine, start: u32, limit: u16) -> Result<(u32, Vec<String>)> {
    let screen = term.screen()?;
    let total = u32::from(metadata(&screen)[8]);
    if limit == 0 || limit > 64 || start > total {
        return Err(bad("invalid history range"));
    }
    let mut lines = vec![];
    let mut bytes = 0usize;
    for y in start..(start + u32::from(limit)).min(total) {
        let (mut row, _) = term.history_line(y)?;
        row.truncate(row.trim_end().len());
        bytes += row.len();
        if bytes > 256 * 1024 {
            return Err(bad("request fewer history rows"));
        }
        lines.push(row);
    }
    Ok((total, lines))
}

// One bounded read at the owner's cut. Never move Ghostty's viewport,
// request control, or scan the remainder in the PTY loop.
fn history_reply(term: &Engine, sequence: u64, q: HistoryRequest) -> Vec<u8> {
    use HistoryError::Unavailable;
    let read = || {
        let screen = term.screen().map_err(|_| Unavailable)?;
        let total = u32::try_from(screen.history).map_err(|_| Unavailable)?;
        let range = q.range(sequence, total)?;
        let mut b = q.ticket.to_le_bytes().to_vec();
        b.push(0);
        b.extend(sequence.to_le_bytes());
        b.extend(total.to_le_bytes());
        for y in range {
            let (line, wraps) = term.history_line(y).map_err(|_| Unavailable)?;
            if b.len() + 3 + line.len() > HISTORY_BYTES {
                return Err(Unavailable);
            }
            b.push(wraps.into());
            b.extend((line.len() as u16).to_le_bytes());
            b.extend(line.as_bytes());
        }
        Ok(b)
    };
    read().unwrap_or_else(|why| q.failure(why))
}

struct Owner {
    exec: Execution,
    /// Since when the program is in the middle of a frame, also if a part of it was shown.
    held: Option<Instant>,
    /// There is output that viewers have not seen.
    unseen: bool,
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

    dropped: u64,
    overruns: u64,
    pty_bytes: u64,
    ledger: Ledger,
    readers: look::Readers,
    teller: signs::Teller,
    /// What readers asked in the middle of a frame, and whom to answer when it is whole.
    looks: Vec<(Vec<u8>, Tx)>,
    /// Bytes written to the terminal for submissions, for `inspect`.
    submitted: u64,
}
fn new_owner(exec: Execution, inc: [u8; 16], key: [u8; 32]) -> Owner {
    Owner {
        exec,
        held: None,
        unseen: false,
        reader_failed: Arc::new(AtomicBool::new(false)),
        stop_outcome: None,
        seq: 0,
        views: vec![],
        ending: vec![],
        ended_at_attach: false,
        inc,
        key,
        lease: None,
        dropped: 0,
        overruns: 0,
        pty_bytes: 0,
        ledger: Ledger::new(Ledger::IDS),
        readers: look::Readers::default(),
        teller: signs::Teller::default(),
        looks: vec![],
        submitted: 0,
    }
}

impl Owner {
    fn render(&mut self, all: bool) -> Result<Vec<u8>> {
        let meta = metadata(&self.exec.term.screen()?);
        let rows = self
            .exec
            .term
            .rows(all, row_capacity(meta[0]), append_cell)
            .map_err(|_| bad("cell outside supported projection limits"))?;
        let b = wire::delta(meta, &rows);
        if b.len() > MAX {
            return Err(bad("projection exceeds frame limit"));
        }
        self.readers.shown(&self.exec.term, self.seq)?;
        Ok(b)
    }
    /// Whether the screen is larger than what a viewer draws that does not say it draws more.
    fn large(&self) -> Result<bool> {
        let screen = self.exec.term.screen()?;
        let [cols, rows] = wire::HOSTED_LIMIT;
        Ok(screen.cols > cols || screen.rows > rows)
    }
    /// Shows what arrived, unless it is a part of a frame. One that takes longer than
    /// `execution::WHOLE` is shown as it is, as a program can forget to end it.
    fn show(&mut self) -> Result<()> {
        self.unseen = true;
        self.show_whole()
    }
    /// Shows what is left to show if no frame is being drawn, or for too long.
    fn show_whole(&mut self) -> Result<()> {
        if self.exec.term.held()? {
            if self.held.get_or_insert_with(Instant::now).elapsed() < execution::WHOLE {
                return Ok(());
            }
            self.exec.term.let_go()?;
        }
        self.held = None;
        self.show_part();
        self.answer_looks();
        Ok(())
    }
    /// Answers the readers with whole screens, as every viewer gets.
    fn answer_looks(&mut self) {
        for (ask, tx) in std::mem::take(&mut self.looks) {
            let (kind, answer) = match self.readers.answer(&mut self.exec.term, &ask, look::SEARCH)
            {
                Ok(answer) => (ACK, answer),
                Err(why) => (ERR, why.to_string().into_bytes()),
            };
            try_send(&tx, frame(kind, self.seq, &answer));
        }
    }
    /// Shows a frame that is not finished as it is. It still has to end in time.
    fn show_part(&mut self) {
        if self.unseen {
            self.event(VT, b"");
        }
    }
    fn event(&mut self, k: u8, p: &[u8]) {
        // An end carries no screen, so it comes after the last one.
        if std::mem::take(&mut self.unseen) && k == END {
            self.event(VT, b"");
        }
        if k == END {
            self.teller.end();
        }
        self.seq += 1;
        if k == RESIZE && !matches!(self.large(), Ok(false)) {
            // Who only watches does not decide the size. It learns why its view ends.
            let why = Arc::new(frame(ERR, self.seq, TOO_LARGE.as_bytes()));
            let before = self.views.len();
            self.views.retain(|(_, tx, _, _, _, large)| {
                if !large {
                    let _ = tx.try_send(why.clone());
                }
                *large
            });
            self.dropped += (before - self.views.len()) as u64;
        }
        let b = if k == END {
            Some(Arc::new(frame(k, self.seq, p)))
        } else if self
            .views
            .iter()
            .any(|(op, _, _, alive, ..)| *op == B && alive.load(Ordering::Acquire))
        {
            match self.render(k == RESIZE) {
                Ok(v) => Some(Arc::new(frame(ROWS, self.seq, &v))),
                // Tell viewers why their view ends; they may attach again later.
                Err(e) => {
                    let why = Arc::new(frame(ERR, self.seq, e.to_string().as_bytes()));
                    for (_, tx, ..) in &self.views {
                        let _ = tx.try_send(why.clone());
                    }
                    None
                }
            }
        } else {
            None
        };
        self.views
            .retain_mut(|(_, tx, remaining, alive, written, _)| {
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
    // Apply a terminal event, including any output produced during Stop.
    fn absorb(&mut self, e: E) -> Result<()> {
        match e {
            E::Bytes(v) => {
                self.pty_bytes += v.len() as u64;
                // Before the last frame begins, the screen is as the program wants it
                // seen until that one ends. One that draws without a rest begins the
                // next frame at once, and would never be seen with a whole one.
                let (seen, rest) = v.split_at(execution::last_frame(&v).unwrap_or(0));
                if !seen.is_empty() {
                    self.exec.feed(seen);
                    self.show()?;
                }
                self.exec.feed(rest);
                self.show()?;
                self.teller.tell(&mut self.exec.term)?
            }
            E::ReadFailure => return Err(bad("PTY read failure; outcome unknown")),
            E::Eof => {
                self.exec.end();
                // The session leader can outlive its last open PTY descriptor.
                // Retire the lease before publishing END, not on child exit.
                self.lease = None;
                self.event(END, b"PTY stream ended, not an observed exit code");
                self.held = None;
                self.answer_looks();
                self.exec.reap()?;
            }
            E::Wake => self.exec.flush_replies(),
        }
        Ok(())
    }
    /// Looks each time: nobody may ask for anything while a job that was left behind draws.
    fn tell_shell(&mut self) -> Result<()> {
        self.exec.reap()?;
        let shell = self.exec.shell();
        self.teller.shell(&mut self.exec.term, shell)
    }
    /// Keep the signalling outcome across retries. The reply is sent only
    /// after reaping and publishing the stop marker, never on a timeout.
    fn begin_stop(&mut self) -> Result<&'static [u8]> {
        if let Some(reply) = self.stop_outcome {
            return Ok(reply);
        }
        let reply: &'static [u8] = if self.exec.status.is_some() {
            // The PID can already have been reused. Only consult the PTY:
            // the reader may not have queued EOF after the last slave closed.
            if self.exec.eof || io::pty_hung_up(&self.exec.master)? {
                REAPED
            } else {
                b"stopped; shell had exited; processes still holding the terminal were not signalled"
            }
        } else if io::stop_groups(&self.exec.master, &self.exec.child)? > 0 {
            b"stopped; direct child reaped; background jobs owned by another user were not signalled"
        } else {
            REAPED
        };
        self.stop_outcome = Some(reply);
        self.exec.retired = true;
        self.exec.flush_replies();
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
            self.exec.reap()?;
            if self.exec.status.is_some() {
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
        if !self.ledger.reserve_id() {
            return Ok(answer(
                Outcome::Refused,
                0,
                "submission ledger full; nothing written; use a new session for submissions",
            ));
        }
        if self
            .lease
            .is_some_and(|(_, expiry)| expiry <= Instant::now())
        {
            self.lease = None;
        }
        let keys = io::line_keys(&self.exec.master);
        let receipt = if self.exec.eof {
            answer(Outcome::Refused, 0, "terminal stream ended")
        } else if !self.lease.as_ref().is_some_and(|x| io::same(&x.0, &r.key)) {
            answer(Outcome::Refused, 0, "current controller lease required")
        } else if self.exec.reap().is_err() || self.exec.status.is_some() {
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
        } else if let Err(why) = self.exec.before_input() {
            answer(Outcome::Refused, 0, why)
        } else if (keys.as_ref()).is_some_and(|keys| !self.exec.line.takes(text, keys)) {
            answer(Outcome::Refused, 0, TOO_LONG)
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
            let (done, error) = io::write_counted(&self.exec.master, text, PTY_WRITE);
            self.submitted += done as u64;
            self.exec.line.wrote(&text[..done], keys.as_ref());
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
    ) -> Result<Action> {
        self.views.retain(|v| v.3.load(Ordering::Acquire));
        if r.op == ID {
            try_send(tx, frame(ACK, self.seq, hex(&self.inc).as_bytes()));
            return Ok(Action::Continue);
        }
        if r.op == SUBMIT {
            let receipt = self.submit(&r, &alive, peer)?;
            try_send(tx, frame(RECEIPT, self.seq, &receipt.encode()));
            return Ok(Action::Continue);
        }
        // The end takes control from everybody, also while a pointer moves or before Return goes
        // up. That typed nothing, so there is nothing to refuse.
        if r.op == HAND
            && r.inc == self.inc
            && (self.exec.eof || self.stop_outcome.is_some())
            && serde_json::from_slice(&r.data).is_ok_and(|hand: Hand| !hand.typed())
        {
            try_send(tx, frame(ACK, self.seq, b"ended"));
            return Ok(Action::Continue);
        }
        let now = self.authorize(&r)?;
        self.exec.reap()?;
        if (self.exec.status.is_some() || self.exec.eof)
            && matches!(r.op, INPUT | KEY | MOUSE | SIZE | INTERRUPT)
        {
            return Err(bad("child ended"));
        }
        self.dispatch(r, tx, alive, now)
    }

    /// ID and SUBMIT have their own authentication and receipt rules. Every other
    /// operation passes these checks in this order before touching the terminal.
    fn authorize(&mut self, r: &Req) -> Result<Instant> {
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
            INPUT | SIZE | INTERRUPT | RELEASE | RENEW | KEY | MOUSE | HAND
        ) && !self.lease.as_ref().is_some_and(|x| io::same(&x.0, &r.key))
        {
            return Err(bad(
                &ControlRefusal::Lost.tag("current controller lease required")
            ));
        }
        Ok(now)
    }

    fn dispatch(
        &mut self,
        r: Req,
        tx: &Tx,
        alive: Arc<AtomicBool>,
        now: Instant,
    ) -> Result<Action> {
        match r.op {
            ACQUIRE => self.acquire(&r, tx, now)?,
            RENEW => {
                self.lease = Some((r.key, now + Duration::from_secs(5)));
                try_send(tx, frame(ACK, self.seq, b"renewed"))
            }
            CAPS => try_send(tx, frame(ACK, self.seq, PROFILE)),
            FEATURES if r.data == HISTORY_V1 => {
                try_send(tx, frame(ACK, self.seq, HISTORY_FEATURES))
            }
            FEATURES => try_send(tx, frame(ACK, self.seq, RECEIPT_V1)),
            PAGE => self.page(&r, tx)?,
            SIGNS => {
                // The shell can have ended since the last look, just now for this call.
                self.tell_shell()?;
                self.teller.begin(&mut self.exec.term, tx, alive)?;
                if self.exec.eof {
                    self.teller.end();
                }
            }
            LOOK => {
                self.looks.push((r.data, tx.clone()));
                if self.held.is_none() {
                    self.answer_looks();
                }
            }
            MOUSE => {
                if r.data.len() != 6 {
                    return Err(bad("invalid pointer"));
                }
                let [button, end, x0, x1, y0, y1]: [u8; 6] = r.data.try_into().unwrap();
                let x = u16::from_le_bytes([x0, x1]);
                let y = u16::from_le_bytes([y0, y1]);
                self.exec.mouse(button, end, x, y)?;
                try_send(tx, frame(ACK, self.seq, b"written"))
            }
            HAND => {
                let hand: Hand = serde_json::from_slice(&r.data)?;
                let ended = self.exec.status.is_some() || self.exec.eof;
                if ended && hand.typed() {
                    return Err(bad("child ended"));
                }
                if !ended {
                    self.exec.hand(&hand)?;
                }
                try_send(tx, frame(ACK, self.seq, b"written"))
            }
            KEY => {
                self.exec.key(&r.data)?;
                try_send(tx, frame(ACK, self.seq, b"written"))
            }
            RELEASE => {
                self.lease = None;
                try_send(tx, frame(ACK, self.seq, b"released"))
            }
            INSPECT => self.inspect(tx)?,
            B => self.attach_view(&r, tx, alive)?,
            INPUT => {
                if r.data.is_empty() {
                    return Err(bad("empty input"));
                }
                self.exec.input(&r.data)?;
                try_send(
                    tx,
                    frame(ACK, self.seq, b"accepted by PTY; app delivery unconfirmed"),
                )
            }
            SIZE => return self.resize_terminal(&r, tx),
            STOP => return self.begin_stop().map(Action::Stop),
            INTERRUPT => {
                self.exec.input(&[3])?;
                try_send(
                    tx,
                    frame(
                        ACK,
                        self.seq,
                        b"interrupt character queued, interpreted by termios",
                    ),
                )
            }
            _ => return Err(bad(UNSUPPORTED)),
        }
        Ok(Action::Continue)
    }

    fn acquire(&mut self, r: &Req, tx: &Tx, now: Instant) -> Result<()> {
        if self.stop_outcome.is_some() {
            return Err(bad("terminal stopping"));
        }
        if self.exec.eof {
            return Err(bad("terminal stream ended"));
        }
        let (ttl, over) = match r.data.as_slice() {
            [ttl @ .., OVER] if ttl.len() == 4 => (ttl, true),
            ttl => (ttl, false),
        };
        if self.lease.is_some() && !over {
            return Err(bad(&ControlRefusal::Busy.tag("controller busy")));
        }
        if self.exec.status.is_some() {
            return Err(bad("child ended"));
        }
        let ttl = u32::from_le_bytes(ttl.try_into().map_err(|_| bad(OLD_LEASE))?);
        if !(100..=5000).contains(&ttl) {
            return Err(bad("lease duration out of bounds"));
        }
        // Whoever had control holds a token that now opens nothing: its next key or renewal
        // is refused, and its relay tells it that it only watches.
        let token = io::random()?;
        self.lease = Some((token, now + Duration::from_millis(ttl.into())));
        try_send(tx, frame(ACK, self.seq, &token));
        Ok(())
    }

    fn page(&mut self, r: &Req, tx: &Tx) -> Result<()> {
        // A sequence stands for one state of the earlier output.
        self.show_part();
        if r.data.len() == 22 {
            let q = HistoryRequest::decode(&r.data).ok_or_else(|| bad("history bounds"))?;
            try_send(
                tx,
                frame(ACK, self.seq, &history_reply(&self.exec.term, self.seq, q)),
            );
            return Ok(());
        }
        if r.data.len() != 14 {
            return Err(bad("history page arguments"));
        }
        let cut = u64::from_le_bytes(r.data[..8].try_into().unwrap());
        if cut != u64::MAX && cut != self.seq {
            return Err(bad("history changed; request a fresh cut"));
        }
        let start = u32::from_le_bytes(r.data[8..12].try_into().unwrap());
        let limit = u16::from_le_bytes(r.data[12..].try_into().unwrap());
        let (total, lines) = history(&self.exec.term, start, limit)?;
        let b = serde_json::to_vec(
            &serde_json::json!({"sequence":self.seq,"start":start,"total":total,"lines":lines}),
        )?;
        try_send(tx, frame(ACK, self.seq, &b));
        Ok(())
    }

    fn inspect(&mut self, tx: &Tx) -> Result<()> {
        let m = self.exec.term.screen()?;
        let msg = format!(
            "incarnation={} pid={} seq={} cols={} rows={} history={} running={} eof={} clients={} owner_pid={} dropped={} bytes={} reply_drops={} paste={} overruns={} controller_active={} exit={} submitted={}",
            hex(&self.inc),
            self.exec.child.id(),
            self.seq,
            m.cols,
            m.rows,
            metadata(&m)[8],
            self.exec.status.is_none(),
            self.exec.eof,
            self.views.len(),
            std::process::id(),
            self.dropped,
            self.pty_bytes,
            self.exec.term.omitted_replies(),
            self.exec.term.paste()?,
            self.overruns,
            self.lease.is_some(),
            self.exec
                .status
                .map(|s| s.to_string().replace(' ', "_"))
                .unwrap_or_else(|| "unknown".into()),
            self.submitted
        );
        try_send(tx, frame(ACK, self.seq, msg.as_bytes()));
        Ok(())
    }

    fn attach_view(&mut self, r: &Req, tx: &Tx, alive: Arc<AtomicBool>) -> Result<()> {
        let (frames, large) = match *r.data.as_slice() {
            [a, b, c, d] => (u32::from_le_bytes([a, b, c, d]), false),
            [a, b, c, d, 1] => (u32::from_le_bytes([a, b, c, d]), true),
            _ => return Err(bad(BAD_ATTACH)),
        };
        if frames != u32::MAX && !(1..=65536).contains(&frames) {
            return Err(bad(BAD_ATTACH));
        }
        if !large && self.large()? {
            return Err(bad(TOO_LARGE));
        }
        if self.views.len() >= VIEWS {
            return Err(bad("subscriber limit"));
        }
        // The whole screen for one takes from what is new for the others.
        self.show_part();
        let (k, data) = (ROWS, self.render(true)?);
        try_send(tx, frame(k, self.seq, &data));
        if frames > 1 && self.exec.eof {
            try_send(tx, frame(END, self.seq, b"PTY ended"));
            self.ended_at_attach = true;
        } else if frames > 1 {
            self.views
                .push((r.op, tx.clone(), frames - 1, alive, None, large));
        }
        Ok(())
    }

    fn resize_terminal(&mut self, r: &Req, tx: &Tx) -> Result<Action> {
        if r.data.len() != 4 {
            return Err(bad("invalid size"));
        }
        let c = u16::from_le_bytes(r.data[..2].try_into().unwrap());
        let rows = u16::from_le_bytes(r.data[2..].try_into().unwrap());
        self.readers.before_resize(&self.exec.term);
        let resized = self.exec.resize(c, rows, wire::LOCAL_LIMIT);
        // One that is refused leaves everything where it was.
        if resized.is_ok() {
            self.readers.resized(&self.exec.term);
        }
        if let Err(e) = resized {
            if !self.exec.retired {
                return Err(e);
            }
            try_send(
                tx,
                frame(ERR, self.seq, b"resize failed; terminal outcome unknown"),
            );
            return Ok(Action::Retire);
        }
        self.event(RESIZE, &r.data);
        try_send(tx, frame(ACK, self.seq, b"resized"));
        Ok(Action::Continue)
    }
}
/// The most lines of earlier output that a terminal keeps, whatever was asked for. Viewers
/// count them in 16 bits, and the engine keeps up to a page more: 4,800 lines of 10 columns.
const MOST_LINES: u32 = 60_000;
const _: () = assert!(MOST_LINES + 4800 <= u16::MAX as u32);

/// Keeps 512 KiB of earlier output, unless it is told how many lines.
fn serve(dir: &Path, lines: Option<u32>) -> Result<()> {
    io::validate_dir(dir)?;
    let dir = dir.canonicalize()?;
    if !dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|s| io::unhex::<16>(s).is_ok())
    {
        return Err(bad("owner requires a published directory"));
    }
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
    let mut exec = Execution::spawn(io::shell(&dir)?)?;
    let kept = lines.map_or(Ok(()), |lines| {
        exec.term.keep_rows(lines.min(MOST_LINES) as usize)
    });
    let read = match kept.and_then(|()| exec.master.try_clone()) {
        Ok(p) => p,
        Err(e) => {
            let _ = exec.child.kill();
            let _ = exec.child.wait();
            return Err(e);
        }
    };
    let (q, rx) = mpsc::sync_channel(EVENTS);
    let (calls, called) = mpsc::sync_channel(CALLS);
    let calls = Arc::new(Mutex::new(Ok(calls)));
    listen(listener, calls.clone(), q.clone());
    let mut owner = new_owner(exec, inc, key);
    let failed = owner.reader_failed.clone();
    thread::spawn(move || read_output(&read, &q, &failed));
    run_owner(&mut owner, &dir, calls, called, rx)?;
    fs::remove_file(dir.join("socket"))?;
    Ok(())
}

/// Hands the output of the terminal to its owner. While the owner writes input it takes
/// none, and a program that answers every character stops reading once its answers have
/// nowhere to go. So collect them meanwhile, as much again as the queue holds: more would
/// only show a flood later.
fn read_output(master: &fs::File, owner: &SyncSender<E>, failed: &AtomicBool) {
    let mut b = [0; BLOCK];
    let mut kept: VecDeque<Vec<u8>> = VecDeque::new();
    let last = loop {
        let wait = if kept.is_empty() { -1 } else { 2 };
        match execution::read_pty(master, &mut b, wait) {
            Ok(Some(0)) => break E::Eof,
            Ok(Some(n)) => match kept.back_mut() {
                Some(block) if block.len() + n <= BLOCK => block.extend_from_slice(&b[..n]),
                _ => kept.push_back(b[..n].to_vec()),
            },
            Ok(None) => (),
            Err(_) => break reader_failure(failed),
        }
        while let Some(block) = kept.pop_front() {
            match owner.try_send(E::Bytes(block)) {
                Ok(()) => (),
                Err(mpsc::TrySendError::Full(E::Bytes(block))) if kept.len() < EVENTS => {
                    kept.push_front(block);
                    break;
                }
                Err(mpsc::TrySendError::Full(block)) => {
                    if owner.send(block).is_err() {
                        return;
                    }
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return,
            }
        }
    };
    for event in kept.into_iter().map(E::Bytes).chain([last]) {
        if owner.send(event).is_err() {
            return;
        }
    }
}

fn run_owner(
    owner: &mut Owner,
    dir: &Path,
    calls: Calls,
    called: Receiver<Call>,
    rx: Receiver<E>,
) -> Result<()> {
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
            let reason = match owner.call(r, &tx, alive, peer.as_ref()) {
                Ok(Action::Retire) => UNAVAILABLE,
                Ok(Action::Stop(reply)) => {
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
                    if let Err(e) = io::publish(dir, "ended", hex(&owner.inc).as_bytes()) {
                        try_send(&tx, frame(ERR, owner.seq, e.to_string().as_bytes()));
                        continue;
                    }
                    if !owner.exec.eof {
                        owner.event(END, b"stopped");
                    }
                    try_send(&tx, frame(ACK, owner.seq, reply));
                    STOPPED
                }
                Ok(Action::Continue) => {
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
                    continue;
                }
                Err(e) => {
                    try_send(&tx, frame(ERR, owner.seq, e.to_string().as_bytes()));
                    continue;
                }
            };
            drop(tx);
            finish_retirement(
                owner.seq,
                seen,
                std::mem::take(&mut owner.ending),
                calls,
                called,
                reason,
            );
            break 'serve;
        }
        owner.tell_shell()?;
        // A program can silently start reading again. Retry only while
        // there is a suffix, still waking immediately for calls and output.
        let wait = if owner.exec.term.pending_replies().is_empty() {
            Duration::from_secs(10)
        } else {
            owner.exec.retry_delay
        };
        let wait = owner.held.map_or(wait, |since| {
            wait.min(execution::WHOLE.saturating_sub(since.elapsed()))
        });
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
                owner.exec.flush_replies();
                owner.exec.reap()?;
                if owner.held.is_some() {
                    owner.show_whole()?;
                }
            }
            Err(_) => break,
        }
    }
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
    let mut s = io::connect(&dir.join("socket"), PATIENCE).map_err(Rpc::NotSent)?;
    io::peer(&s).map_err(Rpc::NotSent)?;
    s.set_read_timeout(Some(PATIENCE)).map_err(Rpc::NotSent)?;
    s.set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(Rpc::NotSent)?;
    r.write(&mut s).map_err(Rpc::NotSent)?;
    protocol::read(&mut s).map_err(Rpc::Lost)
}
/// How long one call waits for its owner.
const PATIENCE: Duration = Duration::from_secs(3);
fn rpc(dir: &Path, r: Req) -> Result<Vec<u8>> {
    rpc_within(dir, r, PATIENCE)
}
/// `rpc` that waits no longer than `patience`, for the owner to take the call and to
/// answer it.
fn rpc_within(dir: &Path, r: Req, patience: Duration) -> Result<Vec<u8>> {
    let end = Instant::now() + patience;
    let mut s = io::connect(&dir.join("socket"), patience)?;
    io::peer(&s)?;
    let left = end
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    s.set_read_timeout(Some(left))?;
    s.set_write_timeout(Some(left.min(Duration::from_secs(2))))?;
    r.write(&mut s)?;
    let (k, _, p) = protocol::read(&mut s)?;
    match k {
        ACK => Ok(p),
        ERR => Err(bad(&String::from_utf8_lossy(&p))),
        _ => Err(bad("unexpected response")),
    }
}
/// Control for `ms`; with `over`, also while another client has it.
fn lease(dir: &Path, inc: [u8; 16], key: [u8; 32], ms: u32, over: bool) -> Result<[u8; 32]> {
    let ask = |more: &[u8]| {
        let data = [&ms.to_le_bytes(), more].concat();
        let op = ACQUIRE;
        rpc(dir, Req { inc, key, op, data })
    };
    let answer = if over {
        take_over(ask(&[OVER]), || ask(&[]))
    } else {
        ask(&[])
    };
    answer?.try_into().map_err(|_| bad("lease response"))
}
/// The owner of a terminal is as old as the terminal. One from before `OVER` says that
/// another client has control, or that the duration is wrong: it is asked the old way, which
/// works unless somebody really has it.
fn take_over(answer: Result<Vec<u8>>, ask: impl FnOnce() -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let busy = |why: &str| ControlRefusal::parse(why.as_bytes()) == ControlRefusal::Busy;
    match answer {
        Err(e) if busy(&e.to_string()) || e.to_string() == OLD_LEASE => match ask() {
            Err(e) if busy(&e.to_string()) => Err(bad(
                "another device has control, and this terminal was started by an older Kajo, which cannot take it over",
            )),
            answer => answer,
        },
        answer => answer,
    }
}
/// After the duration in an ACQUIRE: also from a client that has control now.
const OVER: u8 = 1;
/// What an owner from before `OVER` says to it.
const OLD_LEASE: &str = "lease duration";

pub fn run_host() -> Result<()> {
    registry::entry()
}
#[test]
fn output_is_collected_in_order_while_the_owner_is_busy_but_not_without_end() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    ours.set_nonblocking(true).unwrap();
    theirs.set_nonblocking(true).unwrap();
    let (tx, rx) = mpsc::sync_channel(EVENTS);
    let reader = thread::spawn(move || {
        let master = fs::File::from(std::os::fd::OwnedFd::from(ours));
        read_output(&master, &tx, &AtomicBool::new(false));
    });
    // The owner takes nothing, and the program writes until nothing more goes,
    // or far too much did.
    let (mut sent, mut stuck) = (Vec::new(), 0);
    while stuck < 50 && sent.len() < 4 * EVENTS * BLOCK {
        let block: Vec<u8> = (sent.len()..sent.len() + 1000)
            .map(|n| (n / 7) as u8)
            .collect();
        match (&theirs).write(&block) {
            Ok(n) => {
                sent.extend_from_slice(&block[..n]);
                stuck = 0;
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(5));
                stuck += 1;
            }
        }
    }
    assert!(sent.len() > EVENTS * BLOCK, "{}", sent.len());
    assert!(sent.len() < 4 * EVENTS * BLOCK, "{}", sent.len());
    drop(theirs);
    let (mut got, mut ended) = (Vec::new(), false);
    for event in rx {
        match event {
            E::Bytes(bytes) => got.extend(bytes),
            E::Eof => ended = true,
            _ => panic!("neither output nor its end"),
        }
    }
    assert!(got == sent, "{} of {}", got.len(), sent.len());
    assert!(ended);
    reader.join().unwrap();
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
    #[test]
    fn saturation_never_writes_or_forgets_a_submission() -> Result<()> {
        let exec = Execution::spawn(std::process::Command::new("/bin/cat"))?;
        let mut owner = new_owner(exec, [1; 16], [2; 32]);
        owner.ledger = Ledger::new(65);
        owner.lease = Some(([3; 32], Instant::now() + Duration::from_secs(30)));
        let (peer, _client) = UnixStream::pair()?;
        let mut send = |id: u64| {
            let mut data = id.to_le_bytes().to_vec();
            data.push(b'a');
            let r = Req {
                inc: [1; 16],
                op: SUBMIT,
                key: [3; 32],
                data,
            };
            owner.submit(&r, &AtomicBool::new(true), Some(&peer))
        };
        for id in 1..=65 {
            assert_eq!(send(id)?.outcome, Outcome::Written);
        }
        for id in [66, 66, 67] {
            let r = send(id)?;
            assert_eq!((r.outcome, r.written), (Outcome::Refused, 0));
            assert!(r.why.contains("ledger full"));
        }
        let old = send(1)?;
        assert!(old.repeat && old.outcome == Outcome::Duplicate);
        let recent = send(65)?;
        assert!(recent.repeat && recent.outcome == Outcome::Written);
        assert_eq!(owner.submitted, 65);
        assert_eq!(owner.ledger.ids.len(), 65);
        owner.exec.child.kill()?;
        owner.exec.child.wait()?;
        Ok(())
    }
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
        let mut l = Ledger::new(Ledger::IDS);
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
mod taking_over {
    use super::*;
    #[test]
    fn an_older_owner_is_asked_the_old_way_and_named_as_old_only_while_it_refuses() {
        let busy = || Err(bad(&ControlRefusal::Busy.tag("controller busy")));
        let never = || -> Result<Vec<u8>> { panic!("asked again") };
        // One that knows the request is asked once, whatever it says.
        assert_eq!(take_over(Ok(vec![1]), never).unwrap(), [1]);
        let gone = take_over(Err(bad("host unavailable")), never);
        assert_eq!(gone.unwrap_err().to_string(), "host unavailable");
        // An older one looks at the lease first, and then at the length.
        for old in [busy(), Err(bad(OLD_LEASE))] {
            assert_eq!(take_over(old, || Ok(vec![2])).unwrap(), [2]);
        }
        let why = take_over(busy(), busy).unwrap_err().to_string();
        assert!(why.contains("older Kajo"), "{why}");
        // Not "busy", which offers to take over once more.
        assert_eq!(ControlRefusal::parse(why.as_bytes()), ControlRefusal::Other);
    }
}
#[cfg(test)]
mod control_queue {
    use super::*;
    #[test]
    fn a_stalled_viewer_cannot_delay_a_queued_submissions_refusal() {
        check_retirement(STOPPED);
        check_retirement(UNAVAILABLE);
    }

    fn check_retirement(reason: &'static [u8]) {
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
        let calls = Arc::new(Mutex::new(Ok(calls)));
        let admission = calls.clone();
        let finish = thread::spawn(move || {
            finish_retirement(
                7,
                stopped,
                vec![(stalled, Arc::new(wake))],
                admission,
                called,
                reason,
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
        assert_eq!(overloaded, reason);
        assert_eq!(*response.unwrap(), frame(ERR, 7, reason));
        assert_eq!((kind, text.as_slice()), (ERR, reason));
    }

    #[test]
    fn a_full_control_queue_refuses_in_words_instead_of_closing_silently() {
        let (calls, _held) = mpsc::sync_channel::<Call>(0);
        let calls = Arc::new(Mutex::new(Ok(calls)));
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
    use super::*;

    #[test]
    fn replay_host_projection() {
        let mut t = terminal().unwrap();
        t.resize(12, 3).unwrap();
        let mut grid = wire::View::default();
        for (i, bytes) in [
            "\x1b[?1h\x1b[?1002h\x1b[?1006h\x1b[?2004h\x1b[1;31;48;2;3;4;5m界e\u{301}\x1b[0m\x1b[6n",
            "\r\ntwo\r\nthree\r\nfour\r\nfive",
            "\x1b[?1049h\x1b[?25lalt",
            "\x1b[?1049l\x1b[?25h\x1b[?1l\x1b[?1002l\x1b[?1006l\x1b[?2004l",
        ].into_iter().enumerate() {
            t.feed(bytes.as_bytes());
            let reply = t.take_replies();
            let modes = (t.application_cursor().unwrap(), t.sgr_mouse().unwrap(), t.paste().unwrap());
            let meta = metadata(&t.screen().unwrap());
            let rows = t.rows(i == 0, row_capacity(meta[0]), append_cell).unwrap();
            let frame = wire::delta(meta, &rows);
            grid.apply(&frame).unwrap();
            let history = history(&t, 0, 64).unwrap().1;
            let expected = match i {
                0 => ["界e\u{301}", "", ""],
                2 => ["", "", "    alt"],
                _ => ["three", "four", "five"],
            };
            assert_eq!(view::text(&grid), expected);
            println!("replay {i}: {frame:?} {modes:?} {reply:?} {history:?}");
            match i {
                0 => {
                    assert_eq!(meta, [12, 3, 3, 0, 0, 1, 0, 0, 0, 2]);
                    assert_eq!(modes, (true, true, true));
                    assert_eq!(reply, b"\x1b[1;4R");
                    wire::read_cells(&rows[0].1, 12, |x, w, style, text, fg, bg| {
                        if x == 0 {
                            assert_eq!((w, text), (1, "界"));
                            assert_eq!(style & 1, 1);
                            assert_eq!(fg, Some([0xee, 0x52, 0x32]));
                            assert_eq!(bg, Some([3, 4, 5]));
                        }
                    }).unwrap();
                }
                1 => assert_eq!(history, ["界e\u{301}", "two"]),
                2 => assert_eq!(&meta[4..6], &[1, 0]),
                _ => {
                    assert_eq!(modes, (false, false, false));
                    assert_eq!(meta, [12, 3, 4, 2, 0, 1, 0, 0, 2, 0]);
                }
            }
        }
    }

    #[test]
    fn replies_follow_the_moved_engine_and_drop_only_whole_responses() {
        let mut t = terminal().unwrap();
        t.feed(b"\x1b[6n");
        let mut moved = Box::new(t);
        moved.feed(&b"\x1b[6n".repeat(1365));
        assert_eq!(moved.take_replies(), b"\x1b[1;1R".repeat(1365));
        assert_eq!(moved.omitted_replies(), 1);
        assert!(moved.take_replies().is_empty());
        moved.feed(b"\x1b[?2048h");
        // The text host has no window-size callback for the initial query.
        assert!(moved.take_replies().is_empty());
        moved.resize(12, 3).unwrap();
        assert_eq!(moved.take_replies(), b"\x1b[48;3;12;54;108t");
    }

    #[test]
    fn resize_rollback_preserves_the_unwritten_part_of_an_earlier_reply() {
        let mut t = terminal().unwrap();
        let old = t.screen().unwrap();
        t.feed(b"\x1b[6n");
        t.consume_replies(2);
        let pending = t.pending_replies().len();
        // Model a report emitted by the rejected resize, after a partial DSR.
        t.feed(b"\x1b[5n");
        assert_eq!(&*t.pending_replies(), b"1;1R\x1b[0n");
        assert!(!resize_requires_retirement(&mut t, &old, pending, Ok(())));
        assert_eq!(&*t.pending_replies(), b"1;1R");
    }

    #[test]
    fn after_resize_failure_only_matching_restored_grids_can_continue() {
        let mut t = terminal().unwrap();
        let old = t.screen().unwrap();
        t.feed(b"\x1b[6n");
        assert!(!resize_requires_retirement(&mut t, &old, 0, Ok(())));
        assert!(t.take_replies().is_empty());
        t.feed(b"ok\x1b[6n");
        assert_eq!(t.take_replies(), b"\x1b[1;3R");

        t.feed(b"\x1b[6n");
        assert!(resize_requires_retirement(
            &mut t,
            &old,
            0,
            Err(bad("ioctl"))
        ));
        assert!(t.take_replies().is_empty());

        // Model a failure after the VT changed size and queued a size report.
        t.feed(b"\x1b[?2048h");
        t.resize(90, 28).unwrap();
        assert!(resize_requires_retirement(&mut t, &old, 0, Ok(())));
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn history_never_exposes_concealed_graphemes() {
        let mut term = terminal().unwrap();
        term.resize(20, 3).unwrap();
        term.feed("left\x1b[8mhide界\x1b[28mright\r\nb\r\nc\r\nd".as_bytes());
        assert_eq!(term.history_line(0).unwrap().0, "left      right");
        let q = HistoryRequest {
            ticket: 1,
            sequence: u64::MAX,
            before: u32::MAX,
            limit: 32,
        };
        let page = q.read(&history_reply(&term, 1, q)).unwrap();
        assert!(page.matches("hide").unwrap().is_empty());
        assert_eq!(page.lines[0], "left      right");
    }

    #[test]
    fn history_reads_soft_wraps_and_refuses_a_cut_after_eviction() {
        let mut term = terminal().unwrap();
        term.resize(10, 3).unwrap();
        term.feed("abcdefgh界error\r\nnext\r\nend\r\nmore\r\n".as_bytes());
        let q = HistoryRequest {
            ticket: 1,
            sequence: u64::MAX,
            before: u32::MAX,
            limit: 32,
        };
        let bytes = history_reply(&term, 2, q);
        let page = q.read(&bytes).unwrap();
        assert_eq!(page.lines[0], "abcdefgh界");
        assert_eq!(page.matches("界error").unwrap(), [0]);
        assert!(page.matches("errornext").unwrap().is_empty());
        assert!(page.wraps[0]);
        for n in 0..bytes.len() {
            assert!(q.read(&bytes[..n]).is_err());
        }
        term.feed("gone\r\n".repeat(15000).as_bytes());
        let current = q.read(&history_reply(&term, 3, q)).unwrap();
        assert!(current.total < 15000);
        let oldest = HistoryRequest {
            sequence: 3,
            before: 1,
            ..q
        };
        assert_eq!(
            oldest.read(&history_reply(&term, 3, oldest)).unwrap().lines,
            ["gone"]
        );
        let expired = HistoryRequest {
            sequence: 2,
            before: 1,
            ..q
        };
        assert_eq!(
            expired.read(&history_reply(&term, 3, expired)),
            Err(HistoryError::Expired)
        );
    }

    #[test]
    fn invalid_history_requests_are_errors_not_empty_pages() {
        let t = terminal().unwrap();
        assert!(history(&t, 0, 0).is_err());
        assert!(history(&t, 0, 65).is_err());
        assert!(history(&t, 1, 1).is_err());
        assert!(t.history_line(1).is_err());
        assert!(history(&t, 0, 1).unwrap().1.is_empty());
    }

    #[test]
    fn constructs_pinned_headless_engine() {
        let t = terminal().unwrap();
        assert_eq!(t.screen().unwrap().cols, 80);
    }
}
#[cfg(test)]
mod palette {
    use super::*;
    /// The foreground of each cell of the first row after `bytes`.
    fn foregrounds(bytes: &[u8]) -> Vec<Option<[u8; 3]>> {
        let mut t = terminal().unwrap();
        // Text without a colour of its own says so, whatever the view looks like.
        t.show_in([[1, 2, 3], [4, 5, 6], [7, 8, 9]]).unwrap();
        t.feed(bytes);
        let rows = t.rows(true, 0, append_cell).unwrap();
        let mut fg = vec![];
        wire::read_cells(&rows[0].1, t.screen().unwrap().cols, |_, _, _, _, f, _| {
            fg.push(f)
        })
        .unwrap();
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
    fn a_program_that_asks_gets_the_views_colours_and_hears_when_it_turns_light() {
        let ink = [[0xF2, 0xE8, 0xD5], [0x19, 0x18, 0x16], [0xE8, 0x3B, 0x18]];
        let paper = [ink[1], ink[0], ink[2]];
        let mut e = terminal().unwrap();
        let told = |e: &mut Engine, bytes: &[u8]| {
            e.feed(bytes);
            String::from_utf8(e.take_replies()).unwrap()
        };
        let ask = b"\x1b]10;?\x07\x1b]11;?\x1b\\\x1b]12;?\x07\x1b[?996n";
        // A host has no view of its own, so its engine does not make one up.
        assert_eq!(told(&mut e, ask), "");
        e.show_in(ink).unwrap();
        assert_eq!(
            told(&mut e, ask),
            "\x1b]10;rgb:f2f2/e8e8/d5d5\x07\x1b]11;rgb:1919/1818/1616\x1b\\\
             \x1b]12;rgb:e8e8/3b3b/1818\x07\x1b[?997;1n"
        );
        // Only a program that wants to know hears of it, and only of a change.
        e.show_in(paper).unwrap();
        assert_eq!(told(&mut e, b""), "");
        assert_eq!(told(&mut e, b"\x1b[?996n"), "\x1b[?997;2n");
        assert_eq!(told(&mut e, b"\x1b[?2031h"), "");
        e.show_in(paper).unwrap();
        assert_eq!(told(&mut e, b""), "");
        e.show_in(ink).unwrap();
        assert_eq!(told(&mut e, b""), "\x1b[?997;1n");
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
        assert_eq!(ansi, KAJO_ANSI);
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
        let mut t = terminal().unwrap();
        t.feed("界e\u{301}".as_bytes());
        let rows = t.rows(true, 0, append_cell).unwrap();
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
    fn a_joined_emoji_takes_the_two_cells_of_one_character() {
        let column_after = |t: &mut Engine, text: &str| {
            t.feed(format!("\r{text}").as_bytes());
            t.screen().unwrap().x
        };
        let (family, thumb, flag) = ("👨\u{200d}👩\u{200d}👧", "👍🏽", "🇫🇮");
        let mut t = terminal().unwrap();
        for text in [family, thumb, flag, "😀", "界"] {
            assert_eq!(column_after(&mut t, text), 2, "{text}");
        }
        // A program that counts each part itself can say so, until `reset`.
        t.feed(b"\x1b[?2027l");
        assert_eq!(column_after(&mut t, family), 6);
        t.feed(b"\x1bc");
        assert_eq!(column_after(&mut t, family), 2);
    }
    #[test]
    fn retained_text_has_no_phantom_space_after_a_wide_grapheme() {
        let mut t = terminal().unwrap();
        t.feed("界e\u{301}\r\n".as_bytes());
        for _ in 0..40 {
            t.feed(b"row\r\n");
        }
        assert_eq!(history(&t, 0, 1).unwrap().1, ["界e\u{301}"]);
    }
    #[test]
    fn incomplete_or_duplicate_rows_do_not_mutate_the_last_good_grid() {
        let mut term = terminal().unwrap();
        term.feed(b"stable");
        let rows = term.rows(true, 0, append_cell).unwrap();
        let mut v = wire::View::default();
        v.apply(&wire::delta(metadata(&term.screen().unwrap()), &rows))
            .unwrap();
        let intact = v.clone();
        let mut invalid = wire::delta(metadata(&term.screen().unwrap()), &rows[..1]);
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
