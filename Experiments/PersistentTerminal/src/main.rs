//! Experimental native Kajo execution owner.
mod client;
mod engine;
mod io;
mod registry;
use engine::Engine;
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
        Arc,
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
/// The emulator's own answers to terminal queries are best effort and must never hold
/// the owner: one attempt, counted as missed if the program is not reading.
const PTY_REPLY: Duration = Duration::ZERO;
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
/// Control travels on its own queue: terminal output can fill the event queue without
/// delaying or losing an interrupt, a stop or an inspection.
/// A request, where to answer it, and how to tell whether its caller is still there.
struct Call(Req, Tx, Receiver<()>, Arc<AtomicBool>, Option<UnixStream>);
/// A view: its operation, where its frames go, how many it still takes, whether its
/// connection lives and, once known, the signal that connection gives after each write.
type View = (u8, Tx, u32, Arc<AtomicBool>, Option<Receiver<()>>);
const CALLS: usize = 64;
const BUSY: &[u8] = b"owner busy; nothing was done; retry";
fn try_send(tx: &Tx, b: Vec<u8>) {
    let _ = tx.try_send(Arc::new(b));
}
fn listen(sock: UnixListener, calls: SyncSender<Call>, q: SyncSender<E>) {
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
                let _ = s.write_all(&frame(ERR, 0, BUSY));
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
fn connection(mut s: UnixStream, calls: SyncSender<Call>, q: SyncSender<E>) -> Result<()> {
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
    if calls
        .try_send(Call(req, tx, seen, alive.0.clone(), s.try_clone().ok()))
        .is_err()
    {
        // Say so. A silent close is indistinguishable from a lost host.
        s.write_all(&frame(ERR, 0, BUSY))?;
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
/// Kajo Ink's sixteen ANSI colours: the `KAJO` preset of rust/theme.rs, which a test
/// keeps this copy equal to.
const KAJO_ANSI: [u32; 16] = [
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

fn append_cell(row: &mut Vec<u8>, cell: engine::Cell<'_>) {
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
        let row = term.history_line(y)?;
        bytes += row.len();
        if bytes > 256 * 1024 {
            return Err(bad("request fewer history rows"));
        }
        lines.push(row);
    }
    Ok((total, lines))
}

// A failed resize need not be atomic. Never forward a report for the
// rejected size or continue serving mismatched PTY and VT grids.
fn resize_requires_retirement(
    term: &mut Engine,
    old: &engine::Screen,
    rollback: Result<()>,
) -> bool {
    drop(term.take_replies());
    rollback.is_err()
        || !term
            .screen()
            .is_ok_and(|s| (s.cols, s.rows) == (old.cols, old.rows))
}

struct Owner {
    term: Engine,
    master: File,
    child: Child,
    status: Option<std::process::ExitStatus>,
    eof: bool,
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
    reply_miss: u64,
    pty_bytes: u64,
    ledger: Ledger,
    /// Bytes written to the terminal for submissions, for `inspect`.
    submitted: u64,
}
impl Owner {
    fn write_replies(&mut self) {
        let bytes = self.term.take_replies();
        if !bytes.is_empty() && io::write_within(&self.master, &bytes, PTY_REPLY).is_err() {
            self.reply_miss = self.reply_miss.saturating_add(1);
        }
    }

    fn render(&mut self, all: bool) -> Result<Vec<u8>> {
        let rows = self
            .term
            .rows(all, append_cell)
            .map_err(|_| bad("cell outside supported projection limits"))?;
        let b = wire::delta(metadata(&self.term.screen()?), &rows);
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
    fn reap(&mut self) -> Result<()> {
        if self.status.is_none() {
            self.status = self.child.try_wait()?
        }
        Ok(())
    }
    /// Returns what was confirmed, for the reply.
    fn stop(&mut self) -> Result<&'static [u8]> {
        self.reap()?;
        if self.status.is_some() && !self.eof {
            // The shell is gone and reaped, so its numeric PID proves nothing any more.
            // Something else still holds the terminal. Do not guess at it: retire the
            // terminal, which closes it, and say exactly that.
            return Ok(b"stopped; shell had exited; processes still holding the terminal were not signalled");
        }
        if self.status.is_none() {
            let foreign = io::stop_groups(&self.master, &self.child)?;
            self.status = Some(self.child.wait()?);
            if foreign > 0 {
                return Ok(b"stopped; direct child reaped; background jobs owned by another user were not signalled");
            }
        }
        Ok(b"stopped; direct child reaped")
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
        let receipt = if !self.lease.as_ref().is_some_and(|x| io::same(&x.0, &r.key)) {
            answer(Outcome::Refused, 0, "current controller lease required")
        } else if self.reap().is_err() || self.status.is_some() || self.eof {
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
    fn call(
        &mut self,
        r: Req,
        tx: &Tx,
        dir: &Path,
        alive: Arc<AtomicBool>,
        peer: Option<&UnixStream>,
    ) -> Result<bool> {
        self.views.retain(|v| v.3.load(Ordering::Acquire));
        if r.op == ID {
            try_send(tx, frame(ACK, self.seq, hex(&self.inc).as_bytes()));
            return Ok(false);
        }
        if r.op == SUBMIT {
            let receipt = self.submit(&r, &alive, peer)?;
            try_send(tx, frame(RECEIPT, self.seq, &receipt.encode()));
            return Ok(false);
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
            return Err(bad("current controller lease required"));
        }
        self.reap()?;
        if self.status.is_some() && matches!(r.op, INPUT | KEY | MOUSE | SIZE | INTERRUPT) {
            return Err(bad("child ended"));
        }
        match r.op {
            ACQUIRE => {
                if self.lease.is_some() {
                    return Err(bad("controller busy"));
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
                let (total, lines) = history(&self.term, start, limit)?;
                let b = serde_json::to_vec(
                    &serde_json::json!({"sequence":self.seq,"start":start,"total":total,"lines":lines}),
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
                let meta = self.term.screen()?;
                if button > 127
                    || end > 1
                    || x == 0
                    || y == 0
                    || x > meta.cols
                    || y > meta.rows
                    || meta.tracking == 0
                {
                    return Err(bad("pointer outside enabled terminal"));
                }
                let bytes = if self.term.sgr_mouse()? {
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
                let app = self.term.application_cursor()?;
                let bytes = match r.data.as_slice() {
                    [k @ (b'A' | b'B' | b'C' | b'D' | b'H' | b'F')] => {
                        vec![27, if app { b'O' } else { b'[' }, *k]
                    }
                    b"paste-start" if self.term.paste()? => b"\x1b[200~".to_vec(),
                    b"paste-end" if self.term.paste()? => b"\x1b[201~".to_vec(),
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
                let m = self.term.screen()?;
                let msg = format!(
                    "incarnation={} pid={} seq={} cols={} rows={} history={} running={} eof={} clients={} owner_pid={} dropped={} bytes={} reply_drops={} paste={} overruns={} controller_active={} exit={} submitted={}",
                    hex(&self.inc),
                    self.child.id(),
                    self.seq,
                    m.cols,
                    m.rows,
                    metadata(&m)[8],
                    self.status.is_none(),
                    self.eof,
                    self.views.len(),
                    std::process::id(),
                    self.dropped,
                    self.pty_bytes,
                    self.reply_miss.saturating_add(self.term.omitted_replies()),
                    self.term.paste()?,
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
                let old = self.term.screen()?;
                io::size(&self.master, c, rows)?;
                if let Err(e) = self.term.resize(c, rows) {
                    let rollback = io::size(&self.master, old.cols, old.rows);
                    if !resize_requires_retirement(&mut self.term, &old, rollback) {
                        return Err(e);
                    }
                    try_send(
                        tx,
                        frame(ERR, self.seq, b"resize failed; terminal outcome unknown"),
                    );
                    return Ok(true);
                }
                self.write_replies();
                self.event(RESIZE, &r.data);
                try_send(tx, frame(ACK, self.seq, b"resized"))
            }
            STOP => {
                if self.stop_outcome.is_none() {
                    self.stop_outcome = Some(self.stop()?);
                    if !self.eof {
                        // Viewers get an explicit end, not a close they must interpret.
                        self.event(END, b"stopped");
                    }
                }
                io::publish(dir, "ended", hex(&self.inc).as_bytes())?;
                try_send(tx, frame(ACK, self.seq, self.stop_outcome.unwrap()));
                return Ok(true);
            }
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
        Ok(false)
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
    let term = terminal()?;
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
    let (q, rx) = mpsc::sync_channel(32);
    let (calls, called) = mpsc::sync_channel(CALLS);
    listen(listener, calls, q.clone());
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
                        let _ = q.send(E::ReadFailure);
                        return;
                    }
                }
                Err(e) if cfg!(target_os = "linux") && e.raw_os_error() == Some(libc::EIO) => break,
                Err(_) => {
                    let _ = q.send(E::ReadFailure);
                    return;
                }
            }
        }
        let _ = q.send(E::Eof);
    });
    let mut owner = Owner {
        term,
        master,
        child,
        status: None,
        eof: false,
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
        reply_miss: 0,
        pty_bytes: 0,
        ledger: Ledger::default(),
        submitted: 0,
    };

    // One event from the terminal. Returns false when the owner should exit.
    fn absorb(owner: &mut Owner, e: E) -> Result<()> {
        match e {
            E::Bytes(v) => {
                owner.term.feed(&v);
                owner.pty_bytes += v.len() as u64;
                owner.write_replies();
                owner.event(VT, &v)
            }
            E::ReadFailure => return Err(bad("PTY read failure; outcome unknown")),
            E::Eof => {
                owner.eof = true;
                owner.event(END, b"PTY stream ended, not an observed exit code");
                owner.reap()?;
            }
            E::Wake => {}
        }
        Ok(())
    }
    let mut pending: Option<E> = None;
    'serve: loop {
        // Calls first, every turn, at most a queue's worth so they cannot starve output
        // either: output is handled in bounded batches between them.
        for _ in 0..CALLS {
            let Ok(Call(r, tx, seen, alive, peer)) = called.try_recv() else {
                break;
            };
            if r.op == STOP {
                // Stop decides from what the terminal has already told us. Take in
                // everything queued first, an end of stream above all.
                if let Some(e) = pending.take() {
                    absorb(&mut owner, e)?;
                }
                while let Ok(e) = rx.try_recv() {
                    absorb(&mut owner, e)?;
                }
            }
            let attached = alive.clone();
            match owner.call(r, &tx, &dir, alive, peer.as_ref()) {
                Ok(true) => {
                    drop(tx);
                    // One bound for the stop's own answer and for the viewers' ends.
                    let until = Instant::now() + Duration::from_millis(900);
                    let _ = seen.recv_timeout(until.saturating_duration_since(Instant::now()));
                    // Every viewer's end is written by its own connection's thread. Wait
                    // for those too, within that bound: a viewer that only sees the
                    // owner go reports a lost host, not a stopped terminal. A connection
                    // that has written everything and gone reads as disconnected.
                    for (written, wake) in owner.ending.drain(..) {
                        // The view's queue is closed by now; wake its connection so it
                        // sees that once the end is written, and goes.
                        let _ = (&*wake).write(&[1]);
                        while written
                            .recv_timeout(until.saturating_duration_since(Instant::now()))
                            .is_ok()
                        {}
                    }
                    // A failed resize can also retire the owner. Never claim a
                    // confirmed stop in that case.
                    let reason: &[u8] = if owner.stop_outcome.is_some() {
                        b"terminal stopped"
                    } else {
                        b"host unavailable, terminal outcome unknown"
                    };
                    while let Ok(Call(_, tx, seen, _, _)) = called.try_recv() {
                        try_send(&tx, frame(ERR, owner.seq, reason));
                        drop(tx);
                        let _ = seen.recv_timeout(Duration::from_millis(100));
                    }
                    break 'serve;
                }
                Ok(false) => {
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
        match pending
            .take()
            .map_or_else(|| rx.recv_timeout(Duration::from_secs(10)), Ok)
        {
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
                absorb(&mut owner, E::Bytes(v))?
            }
            Ok(e) => absorb(&mut owner, e)?,
            Err(mpsc::RecvTimeoutError::Timeout) => {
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
    fn a_full_control_queue_refuses_in_words_instead_of_closing_silently() {
        let (calls, _held) = mpsc::sync_channel::<Call>(0);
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
            let rows = t.rows(i == 0, append_cell).unwrap();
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
    fn after_resize_failure_only_matching_restored_grids_can_continue() {
        let mut t = terminal().unwrap();
        let old = t.screen().unwrap();
        t.feed(b"\x1b[6n");
        assert!(!resize_requires_retirement(&mut t, &old, Ok(())));
        assert!(t.take_replies().is_empty());
        t.feed(b"ok\x1b[6n");
        assert_eq!(t.take_replies(), b"\x1b[1;3R");

        t.feed(b"\x1b[6n");
        assert!(resize_requires_retirement(&mut t, &old, Err(bad("ioctl"))));
        assert!(t.take_replies().is_empty());

        // Model a failure after the VT changed size and queued a size report.
        t.feed(b"\x1b[?2048h");
        t.resize(90, 28).unwrap();
        assert!(resize_requires_retirement(&mut t, &old, Ok(())));
        assert!(t.take_replies().is_empty());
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
        t.feed(bytes);
        let rows = t.rows(true, append_cell).unwrap();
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
        let rows = t.rows(true, append_cell).unwrap();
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
        let rows = term.rows(true, append_cell).unwrap();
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
