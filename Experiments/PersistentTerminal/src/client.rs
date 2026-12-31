use crate::{
    Hand, Rpc, bad,
    flow::{Flow, Update},
    io, lease,
    look::{Act, Looking},
    protocol::*,
    registry::{secret, send},
    rpc, rpc_frame, submit, view, wire,
};
use kajo_client_core::session::{Event, Intent, Reason, Session};
use std::{
    env,
    io::{ErrorKind, IsTerminal, Read, Result, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
const LEASE_MS: u32 = 5000;
#[cfg(target_os = "macos")]
#[path = "pane.rs"]
mod pane;
/// One native pane's attachment. Only its worker touches the relay.
pub struct Hosted {
    link: Option<Link>,
    wake: UnixStream,
    rx: mpsc::Receiver<Tagged>,
    core: Session,
    generation: u64,
    renew: Instant,
    notice: Option<String>,
    unsure: bool,
    /// The relay said once whether this pane has control.
    joined: bool,
    /// Control was asked for although another device has it, and no answer has come.
    taking: bool,
    refusal: Option<String>,
    page: Option<std::result::Result<HistoryPage, HistoryError>>,
    look: Looking,
    signs: crate::signs::Heeded,
    /// The columns and rows that there is room for, as last asked for.
    room: (u16, u16),
    #[cfg(target_os = "macos")]
    previous: Vec<Arc<view::PaintedRow>>,
}
impl Hosted {
    /// One lease check, one mode snapshot, one owner write. Older owners
    /// reject the unknown key without typing any part of the paste.
    pub fn paste(&mut self, text: &[u8]) -> Result<()> {
        let text = pasteable(text).map_err(bad)?;
        if text.is_empty() || text.len() > 8192 - b"paste:".len() {
            return Err(bad("invalid paste length"));
        }
        self.send(KEY, &[b"paste:", text.as_bytes()].concat())
    }

    pub fn open(handle: &str) -> Result<Self> {
        use std::os::fd::AsRawFd;
        if handle.is_empty() || handle.len() > 512 || handle.chars().any(char::is_control) {
            return Err(bad("invalid attachment handle"));
        }
        let (notify, wake) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        let (tx, rx) = mpsc::sync_channel(8);
        let mut core = Session::default();
        let generation = core.attach();
        let mut child = Command::new(env::current_exe()?.with_file_name("kajo-host"))
            .arg(if cfg!(target_os = "linux") {
                "pane-rpc"
            } else {
                "rpc"
            })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        // Swift's process does not run Rust's SIGPIPE initialization. Suppress
        // it only on our pipe, including the very first handshake write.
        let fd = child.stdin.as_ref().unwrap().as_raw_fd();
        #[cfg(target_os = "macos")]
        let failed = unsafe { libc::fcntl(fd, libc::F_SETNOSIGPIPE, 1) } == -1;
        #[cfg(not(target_os = "macos"))]
        let failed = false;
        if failed || unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
            let err = std::io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        let mut link = link_child(child, handle, "control", generation, &tx, &notify)?;
        core.asking_features();
        if let Err(e) = send(link.writer(), FEATURES, ASK_HISTORY, REPEAT_TOTAL_V1) {
            let _ = link.finish();
            return Err(e);
        }
        Ok(Self {
            link: Some(link),
            wake,
            rx,
            core,
            generation,
            renew: Instant::now(),
            notice: None,
            unsure: false,
            joined: false,
            taking: false,
            refusal: None,
            page: None,
            // The Mac app does not read this way yet.
            look: if cfg!(target_os = "linux") {
                Looking::new()
            } else {
                Looking::default()
            },
            signs: Default::default(),
            room: (0, 0),
            #[cfg(target_os = "macos")]
            previous: Vec::new(),
        })
    }
    fn send(&mut self, op: u8, bytes: &[u8]) -> Result<()> {
        if !self.core.controls() {
            return Err(bad("hosted pane has no control"));
        }
        let link = self.link.as_mut().unwrap();
        let writer = link.w.as_mut().ok_or_else(|| bad("relay input closed"))?;
        let mut frame = Vec::with_capacity(17 + bytes.len());
        send(&mut frame, op, 0, bytes)?;
        // Not without an end: the relay may be waiting for this pane to read.
        let (done, error) = io::write_counted(&mut *writer, &frame, RELAY_WRITE);
        if error.is_some() || done < frame.len() {
            // The write may have sent just a frame prefix. Never
            // append RELEASE (or any other frame) to that unfinished payload.
            drop(link.w.take());
            #[cfg(target_os = "linux")]
            {
                self.unsure = true;
                self.notice = Some("Relay write failed; input delivery unknown.".into());
                let _ = self.core.intent(Intent::Release);
            }
            // The input pipe can close before the final screen arrives.
            // The CLI's drain checks the sequence and requires an actual END.
            #[cfg(not(target_os = "linux"))]
            if !drain_end(&self.rx, self.generation, &mut self.core, self.generation)? {
                return Err(bad("Relay write failed; input delivery unknown."));
            }
        }
        Ok(())
    }
    fn receive(&mut self) -> Result<bool> {
        if self.core.controls() && self.renew.elapsed() >= Duration::from_secs(1) {
            self.send(RENEW, &[])?;
            self.renew = Instant::now();
        }
        if matches!(self.core.replica.status(), view::Status::Ended { .. }) {
            return Ok(true);
        }
        let mut changed = false;
        for _ in 0..8 {
            match self.wake.read(&mut [0]) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Ok(1) => (),
                _ => return Err(bad("host disconnected; delivery unknown")),
            }
            let (n, f) = self.rx.recv().map_err(|_| bad("host disconnected"))?;
            if n != self.generation {
                continue;
            }
            let (k, seq, p) = f.map_err(|_| bad("host disconnected; delivery unknown"))?;
            if k == ERR && !self.joined {
                return Err(bad(&format!("Could not take control: {}", clean(&p))));
            }
            if k == LOOK {
                self.look.hear(&p);
                continue;
            }
            if k == SIGNS {
                let limit = self.signs.limit();
                changed |= self.signs.hear(&p);
                let (cols, rows) = self.room;
                let more = self.signs.limit() != limit && (cols > limit[0] || rows > limit[1]);
                if more && self.core.controls() {
                    self.resize(cols, rows)?;
                }
                continue;
            }
            let event = self.core.frame(n, k, seq, &p);
            self.joined |= matches!(event, Event::Role(_));
            match event {
                Event::Screen => changed |= self.look.changed(),
                Event::Features => changed = true,
                Event::Page => {
                    if let Some(result) = self.core.history.receive(&p, None) {
                        self.page = Some(result);
                    }
                }
                Event::Role(_) if self.core.controls() => {
                    self.taking = false;
                    changed = true;
                }
                Event::End => {
                    self.look.end();
                    return Ok(true);
                }
                // An answer to what was typed before control was asked for again.
                Event::Refusal(why)
                    if self.taking && (why == ControlRefusal::Lost || p == UNSENT) => {}
                Event::Refusal(_) if self.taking => {
                    self.taking = false;
                    self.refusal = Some(clean(&p));
                    changed = true;
                }
                // The role that came with it says enough.
                Event::Refusal(ControlRefusal::Busy) if cfg!(target_os = "linux") => (),
                Event::Refusal(why) => {
                    // These two say that nothing of it arrived.
                    self.unsure |= why != ControlRefusal::Lost && p != UNSENT;
                    self.notice = Some(format!("Host input may be partial. {}", clean(&p)));
                }
                Event::Lost(_, why) => {
                    return Err(bad(&format!(
                        "Disconnected; input delivery unknown. {}",
                        clean(why.as_bytes())
                    )));
                }
                Event::Role(_) if cfg!(target_os = "linux") => {
                    // The owner revokes the lease at EOF. END can still be in flight.
                    self.notice
                        .get_or_insert_with(|| "Control lost. The pane is now read-only.".into());
                }
                Event::Role(_) => return Err(bad("Control lost; input delivery unknown.")),
                _ => (),
            }
        }
        if self.joined {
            self.look_on();
        }
        changed |= std::mem::take(&mut self.look.fresh);
        Ok(changed && self.joined)
    }
}
impl Drop for Hosted {
    fn drop(&mut self) {
        if let Some(mut link) = self.link.take() {
            if self.core.controls()
                && let Some(writer) = link.w.as_mut()
            {
                let _ = send(writer, RELEASE, 0, &[]);
            }
            let _ = link.finish();
        }
    }
}

#[derive(Clone, Default)]
pub struct PaneFrame {
    pub rows: Vec<Arc<view::PaintedRow>>,
    pub meta: [u16; 10],
    /// The view is above the running screen.
    pub scrolled: bool,
    /// How far the first row is above the top edge, in parts of a `ROW`. If not
    /// zero, one more row follows the grid.
    pub part: u16,
    /// How many rows the view is above the running screen, and the most it can be.
    pub place: (usize, usize),
    /// The match a search stands on, if it is in view.
    pub found: Option<crate::Found>,
    /// The mouse can go to the program from here. Not while another device has control, nor
    /// if a host from before that owns it.
    pub hand: bool,
    /// The cursor a program asked for.
    pub shape: Option<crate::Shape>,
    /// That cursor, or the viewer's own, is to blink.
    pub blinks: bool,
    /// Counts the searches that ended, so the same match can show again.
    pub finds: u32,
    /// The number of this view, for [`crate::Mark`], or 0 if a host has the selection's text.
    pub view: u32,
    /// The number of the last change to the selection that this frame knows of, and what
    /// it shows of the selection.
    pub marks: u32,
    pub marked: Option<crate::Marked>,
    pub ended: bool,
    pub read_only: bool,
    pub notice: Option<String>,
    /// What was typed last may have arrived in part. That ended the control over it.
    pub unsure: bool,
    /// Why control could not be taken from another device.
    pub refusal: Option<String>,
}

/// How long a frame may wait for a relay that is behind to read more. One that keeps reading,
/// however slowly, gets some more of these, as [`crate::io::write_counted`] does.
const RELAY_WRITE: Duration = Duration::from_millis(250);
/// The same for a request about the view. It types nothing, so it can be given up sooner.
const LOOK_WRITE: Duration = Duration::from_millis(50);

impl Hosted {
    pub fn controls(&self) -> bool {
        self.core.controls()
    }

    pub fn text(&mut self, text: &[u8]) -> Result<()> {
        self.send(INPUT, text)
    }

    pub fn cursor_key(&mut self, key: u8) -> Result<()> {
        self.send(KEY, &[key])
    }

    fn hands(&self) -> bool {
        self.controls() && self.signs.hand()
    }

    /// Whether the host takes whole keys, and makes of each what the program wants by then.
    pub fn whole_keys(&self) -> bool {
        self.hands()
    }

    /// The parts of the Kitty keyboard protocol that the program asked for, as of the screen
    /// here. 0 if its host takes no whole keys.
    pub fn keyboard(&self) -> u8 {
        if self.hands() {
            self.core.replica.grid().meta[7] as u8
        } else {
            0
        }
    }

    /// A whole key, and what it is to a program that no longer asks for those.
    pub fn press(&mut self, key: &crate::Key, otherwise: Option<crate::Plain>) -> Result<()> {
        self.hand(&Hand::press(key, otherwise))
    }

    /// A pointer event, in xterm's button codes.
    pub fn pointer(&mut self, button: u8, up: bool, x: u16, y: u16) -> Result<()> {
        self.hand(&Hand::Mouse { button, up, x, y })
    }

    /// Rows turned on the wheel in a full-screen program, up when negative.
    pub fn wheel(&mut self, rows: i32) -> Result<()> {
        self.hand(&Hand::Wheel(rows))
    }

    fn hand(&mut self, hand: &Hand) -> Result<()> {
        if self.controls() && !self.signs.hand() {
            // An owner that never said it takes these gets what it knows.
            return match hand {
                Hand::Press { otherwise, .. } => match otherwise {
                    Some(crate::Plain::Key(key)) => self.cursor_key(*key),
                    Some(crate::Plain::Text(text)) => self.text(text),
                    None => Ok(()),
                },
                _ => Ok(()),
            };
        }
        if hand.passes() && self.behind().is_none_or(|bytes| bytes > 1024) {
            return Ok(());
        }
        self.send(HAND, &serde_json::to_vec(hand)?)
    }

    /// How many bytes the relay has still to read. A full pipe costs the control of the
    /// terminal. Moving the mouse may not do that, nor take the room that a paste needs.
    fn behind(&self) -> Option<usize> {
        use std::os::fd::AsRawFd;
        let writer = self.link.as_ref()?.w.as_ref()?;
        let mut bytes: libc::c_int = 0;
        // SAFETY: the descriptor stays borrowed, and the kernel writes one integer.
        let asked = unsafe { libc::ioctl(writer.as_raw_fd(), libc::FIONREAD, &mut bytes) };
        (asked == 0).then_some(bytes as usize)
    }

    /// Ask for as much of this as the owner takes. If it says later that it takes more, the
    /// rest is asked for then.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        self.room = (cols, rows);
        let [most, tallest] = self.signs.limit();
        let size = [cols.min(most), rows.min(tallest)];
        self.send(SIZE, &size.map(u16::to_le_bytes).concat())
    }

    pub fn read_frame(&mut self) -> Result<Option<PaneFrame>> {
        let changed = self.receive()?;
        let notice = self.notice.take();
        if notice.is_some() {
            // The relay fenced all further commands. Retire our grant too,
            // but keep consuming each notification with its matching frame.
            // A descendant can outlive the shell and keep writing indefinitely.
            let _ = self.core.intent(Intent::Release);
        }
        if !changed && notice.is_none() {
            return Ok(None);
        }
        let live = self.core.replica.grid().meta;
        let view = self.look.view(self.core.replica.sequence());
        let (shape, blinks) = self.signs.cursor();
        let mut frame = PaneFrame {
            meta: live,
            ended: matches!(self.core.replica.status(), view::Status::Ended { .. }),
            place: (0, if view == 0 { 0 } else { live[8].into() }),
            shape,
            blinks,
            finds: self.look.finds,
            view,
            marks: self.look.marks,
            read_only: !self.controls(),
            hand: self.hands(),
            notice,
            unsure: std::mem::take(&mut self.unsure),
            refusal: self.refusal.take(),
            ..PaneFrame::default()
        };
        match &self.look.sight {
            Some(sight) => {
                frame.rows = sight.rows.clone();
                (frame.meta, frame.place, frame.part) = (sight.meta, sight.place, sight.part);
                frame.scrolled = sight.place.0 > 0;
                (frame.found, frame.marked) = (sight.found, sight.marked);
                (frame.shape, frame.blinks) = (sight.shape, sight.blinks);
            }
            None => frame.rows = self.core.replica.painted_rows(),
        }
        Ok(Some(frame))
    }

    /// Send the next request about the view, unless one is on its way.
    fn look_on(&mut self) {
        let Some(ask) = self.look.next() else {
            return;
        };
        let bytes = frame(LOOK, 0, &ask);
        let link = self.link.as_mut().unwrap();
        let written = link
            .w
            .as_mut()
            .map_or(0, |writer| io::write_counted(writer, &bytes, LOOK_WRITE).0);
        if written < bytes.len() {
            // It types nothing, so a full pipe alone is no reason to end the attachment. After
            // a part of a frame nothing else can follow.
            if written > 0 {
                drop(link.w.take());
            }
            self.look.hear(&[]);
        }
    }

    fn look(&mut self, act: Act) {
        self.look.ask(act);
        self.look_on();
    }

    /// Scroll the view by parts of a [`crate::ROW`], up when negative. This and what follows
    /// needs no control. A terminal that an older Kajo started stays as it is.
    pub fn scroll(&mut self, by: i32) {
        self.look(Act::Scroll(by));
    }

    /// Move the view to a place above the running screen, in parts of a [`crate::ROW`].
    pub fn scroll_to(&mut self, up: i64) {
        self.look(Act::Place(up));
    }

    /// Something was typed: back to the running screen, whatever was looked for.
    pub fn home(&mut self) {
        if self.look.away() {
            let full = self.core.replica.grid().meta[4] != 0;
            self.look(Act::Home(full));
        }
    }

    /// Go to the next match of `text`, up or down. An empty text ends the search.
    pub fn find(&mut self, text: String, up: bool) {
        self.look.find(text, up);
        self.look_on();
    }

    /// Change what is selected, as the change with this number.
    pub fn mark(&mut self, number: u32, mark: crate::Mark) {
        self.look.mark(number, mark);
        self.look_on();
    }

    /// Ask for the selected text.
    pub fn copy(&mut self) {
        self.look(Act::Copy);
    }

    /// The title that the program set, if it changed since the last call.
    pub fn take_title(&mut self) -> Option<String> {
        self.signs.take_title()
    }

    /// The process ID of the shell, or none once it ended, if that changed since the last call.
    pub fn take_shell(&mut self) -> Option<Option<u32>> {
        self.signs.take_shell()
    }

    /// Whether the terminal bell rang since the last call.
    pub fn take_bell(&mut self) -> bool {
        self.signs.take_bell()
    }

    /// What was found or copied since.
    pub fn heard(&mut self) -> Option<crate::Heard> {
        self.look.heard.pop_front()
    }

    /// Whether another device has control, as far as is known, and nobody asked for it here.
    pub fn watching(&self) -> bool {
        self.joined && !self.controls() && !self.taking
    }

    /// Asks for control also while another device has it. Nothing typed before is sent.
    pub fn take_over(&mut self) -> Result<()> {
        let asked = self.core.intent(Intent::TakeOver);
        let (op, data) = asked.map_err(|why| bad(why.detail()))?;
        let writer = self.link.as_mut().and_then(|link| link.w.as_mut());
        let writer = writer.ok_or_else(|| bad("relay input closed"))?;
        send(writer, op, 0, &data)?;
        (self.taking, self.renew) = (true, Instant::now());
        Ok(())
    }

    /// Closing stdin asks the local relay to release control. Keep reading
    /// until it exits: otherwise a full frame queue can block that release.
    pub fn detach(mut self) -> Result<()> {
        let mut link = self.link.take().unwrap();
        drop(link.w.take());
        let deadline = Instant::now() + FINISH_LIMIT;
        let mut refusal = None;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok((_, packet)) = self.rx.recv_timeout(left) else {
                break;
            };
            let _ = self.wake.read(&mut [0]);
            match packet {
                Ok((ERR, _, message)) => refusal = Some(clean(&message)),
                Err(_) => break,
                _ => (),
            }
        }
        link.finish_by(deadline)?;
        if let Some(reason) = refusal {
            return Err(bad(&format!("Host input may be partial. {reason}")));
        }
        Ok(())
    }

    /// Ignore queued geometry until control is granted, but always watch for
    /// close. Without control the viewer can still ask to take it over. Idle panes
    /// only need to wake up to renew or time out the grant.
    pub fn wait_for_activity(&self, viewer: std::os::fd::BorrowedFd<'_>) -> Result<bool> {
        use std::os::fd::AsRawFd;
        let mut fds = [
            libc::pollfd {
                fd: self.wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: viewer.as_raw_fd(),
                events: if self.controls() || self.watching() {
                    libc::POLLIN
                } else {
                    0
                },
                revents: 0,
            },
        ];
        loop {
            if self.notice.is_some() {
                return Ok(true);
            }
            let timeout = if self.controls() {
                Duration::from_secs(1)
                    .saturating_sub(self.renew.elapsed())
                    .as_millis() as i32
                    + 1
            } else if self.joined && !self.taking {
                -1
            } else {
                let left = REATTACH_LIMIT
                    .checked_sub(self.renew.elapsed())
                    .ok_or_else(|| bad("host did not confirm attachment"))?;
                left.as_millis() as i32 + 1
            };
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) } >= 0 {
                return Ok(fds[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0);
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
}

struct RelayOutput<W> {
    writer: W,
    ended: bool,
    flow: Flow,
}
type Sink = Arc<Mutex<RelayOutput<std::io::Stdout>>>;
fn emit(out: &Mutex<RelayOutput<impl Write>>, k: u8, n: u64, b: &[u8]) -> Result<()> {
    let mut out = out.lock().map_err(|_| bad("output closed"))?;
    if k == ROWS {
        let next = out.flow.offer(n, b, Instant::now()).map_err(bad)?;
        return update(&mut out, next);
    }
    // The last screen comes before the end, whatever was seen.
    if k == END || k == ERR && n != 0 {
        let rest = out.flow.rest(Instant::now());
        update(&mut out, rest)?;
    }
    // The view and control RPCs race. Order the role with END under the
    // same lock as the frame writes. Receipts can legitimately follow END.
    let payload = if out.ended && k == ACK && b == b"controller" {
        b"observer".as_slice()
    } else {
        b
    };
    send(&mut out.writer, k, n, payload)?;
    out.ended |= k == END;
    Ok(())
}
/// Sends one or several joined updates.
fn update(out: &mut RelayOutput<impl Write>, next: Option<Update>) -> Result<()> {
    match next {
        Some((k, n, p)) => send(&mut out.writer, k, n, &p),
        None => Ok(()),
    }
}
/// A viewer that can say what it has seen: whether it only asked for that, or did it.
fn told(out: &Mutex<RelayOutput<impl Write>>, op: u8, seq: u64) -> Result<()> {
    let mut out = out.lock().map_err(|_| bad("output closed"))?;
    if op == RENEW {
        out.flow.listen();
        return send(&mut out.writer, SEEN, 0, &[]);
    }
    let next = out.flow.seen(seq, Instant::now());
    update(&mut out, next)
}
pub(super) fn bridge(
    dir: &Path,
    inc: [u8; 16],
    policy: &str,
    pane: bool,
    large: bool,
) -> Result<()> {
    let query = |op, key, data| rpc(dir, Req { op, key, inc, data });
    if query(CAPS, [0; 32], vec![])?.as_slice() != PROFILE {
        return Err(bad("incompatible owner profile"));
    }
    // Before the screen, so that a bell which this does not count yet rang in the open tab.
    let mut signs = if pane { ask_signs(dir, inc).ok() } else { None };
    let stands = (signs.as_mut()).and_then(|owner| super::protocol::read(owner).ok());
    let attach = |large: bool| {
        let mut view = UnixStream::connect(dir.join("socket"))?;
        io::peer(&view)?;
        let mut data = u32::MAX.to_le_bytes().to_vec();
        data.extend(large.then_some(1));
        let (op, key) = (B, [0; 32]);
        let req = Req { op, key, inc, data };
        req.write(&mut view)?;
        let first = super::protocol::read(&mut view)?;
        Ok::<_, std::io::Error>((view, first))
    };
    let (mut view, (k, seq, p)) = match attach(large)? {
        // An owner that an older Kajo started has no larger grid, and asks nobody.
        (_, (ERR, _, why)) if large && why == crate::BAD_ATTACH.as_bytes() => attach(false)?,
        answer => answer,
    };
    if k == ERR {
        return Err(bad(&clean(&p)));
    }
    if k != ROWS {
        return Err(bad("initial state unavailable"));
    }
    let out = Arc::new(Mutex::new(RelayOutput {
        writer: std::io::stdout(),
        ended: false,
        flow: Flow::default(),
    }));
    emit(&out, CAPS, seq, PROFILE)?;
    emit(&out, k, seq, &p)?;
    match stands {
        Some((SIGNS, _, said)) => emit(&out, SIGNS, 0, &said)?,
        // It is busy, and gets asked again. One that an older Kajo started refuses again.
        _ => signs = None,
    }
    enum Msg {
        Command(u8, u64, Vec<u8>),
        ViewEnded,
        Done,
        Lost,
        /// The outstanding submission has its receipt.
        Submitted(u64, Vec<u8>),
        History(Vec<u8>),
    }
    let (tx, rx) = mpsc::sync_channel(8);
    // Gone once there is nothing more to hear of what the program tells its tab.
    let (hears, unheard) = mpsc::channel::<()>();
    // Read the view from now on, so the owner never waits on it.
    {
        let tx = tx.clone();
        let out = out.clone();
        thread::spawn(move || {
            let done = relay_view(&mut view, &out, &unheard);
            let _ = tx.send(if done { Msg::ViewEnded } else { Msg::Lost });
        });
    }
    // Also of a shell that has ended: its last title belongs to its last screen.
    if pane {
        let (dir, out) = (dir.to_owned(), out.clone());
        thread::spawn(move || {
            let _ = relay_signs(signs, &dir, inc, &out);
            drop(hears);
        });
    } else {
        drop(hears);
    }
    // Once the owner has seen its PTY end, this view gets an end too (right behind the
    // first screen, or the one sent to every viewer) unless the owner dropped the view.
    // Wait for that outcome before acknowledging the attachment: a client then knows a
    // stream ended before it attached without a timer, and in that case is never told
    // "attached" about a view already lost.
    let ended = || pty_ended(query(INSPECT, [0; 32], vec![]));
    let final_view = || match rx.recv() {
        Ok(Msg::ViewEnded) => emit(&out, ACK, 0, b"observer"),
        _ => Err(bad("host unavailable, terminal outcome unknown")),
    };
    if ended()? {
        return final_view();
    }
    let mut refused = None;
    let mut token = if policy == "control" {
        match lease(dir, inc, secret(dir)?, LEASE_MS, false) {
            Ok(key) => Some(key),
            // A pane shows a terminal that another device types in, and can take it over.
            Err(e) if pane && is_busy(&e.to_string()) => {
                refused = Some(e.to_string());
                None
            }
            // EOF can win between INSPECT and ACQUIRE. Do not lose the
            // final rows or turn a live owner's refusal into an attachment.
            Err(_) if ended()? => return final_view(),
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    let submitted = tx.clone();
    let seen = out.clone();
    thread::spawn(move || {
        let mut r = std::io::stdin().lock();
        while let Ok((op, flags, b)) = super::protocol::read_max(&mut r, 8192) {
            // Not behind the commands: one of them may wait for the owner.
            if op == SEEN || op == RENEW && flags == ASK_SEEN {
                if told(&seen, op, flags).is_err() {
                    break;
                }
                continue;
            }
            if tx.send(Msg::Command(op, flags, b)).is_err() {
                break;
            }
        }
        let _ = tx.send(Msg::Done);
    });
    // One submission outstanding per attachment (docs/input-receipts.md, decision 3).
    let mut outstanding = false;
    let mut reading_history = false;
    let mut repeat_totals = false;
    let mut cli_refusals = false;
    let mut view_ended = false;
    let mut fenced = refused.is_some();
    let mut warned_unsent = false;
    let mut look = None;

    let result = (|| {
        if token.is_some() {
            emit(&out, ACK, 0, b"controller")?
        } else {
            emit(&out, ACK, 0, b"observer")?
        }
        if let Some(why) = refused {
            emit(&out, ERR, 0, why.as_bytes())?;
        }
        let mut last_renewal = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(Msg::Command(op, flags, b)) => {
                    // It stands behind every key that was typed before control was lost.
                    // Those are dropped, and what is typed after it counts again.
                    let over = pane && op == ACQUIRE && b == TAKE_OVER;
                    // The view thread can publish END before its message
                    // reaches this queue. Never forward a key after that cut.
                    if view_ended
                        // What this relay can do is asked right at the start. It types nothing.
                        || (fenced && !over && op != FEATURES && op != LOOK)
                        || (pane && out.lock().map_err(|_| bad("output closed"))?.ended)
                    {
                        let typed = match op {
                            INPUT | KEY | MOUSE => true,
                            HAND => !serde_json::from_slice(&b).is_ok_and(|h: Hand| h.passes()),
                            _ => false,
                        };
                        if pane && !warned_unsent && typed {
                            emit(&out, ERR, 0, UNSENT)?;
                            warned_unsent = true;
                        }
                        continue;
                    }
                    if over {
                        (token, fenced, warned_unsent) = (None, false, false);
                    }
                    let action = (|| -> Result<()> {
                        match op {
                            ACQUIRE if policy != "observe" && token.is_none() => {
                                let over = b == TAKE_OVER;
                                token = Some(lease(dir, inc, secret(dir)?, LEASE_MS, over)?);
                                last_renewal = Instant::now();
                                emit(&out, ACK, 0, b"controller")?;
                            }
                            RENEW => {
                                if let Some(key) = token {
                                    let reply = rpc_frame(
                                        dir,
                                        Req {
                                            op: RENEW,
                                            key,
                                            inc,
                                            data: vec![],
                                        },
                                    );
                                    renewed(reply, &mut last_renewal, Instant::now())?;
                                }
                            }
                            PAGE if b.len() == 22 => {
                                let q = HistoryRequest::decode(&b)
                                    .ok_or_else(|| bad("history bounds"))?;
                                let failed = || q.failure(HistoryError::Unavailable);
                                if reading_history {
                                    emit(&out, PAGE, 0, &failed())?;
                                } else {
                                    let done = submitted.clone();
                                    let root = dir.to_owned();
                                    // No PAGE round trip on the command/renewal path.
                                    reading_history = thread::Builder::new()
                                        .spawn(move || {
                                            let data = rpc(
                                                &root,
                                                Req {
                                                    op: PAGE,
                                                    key: [0; 32],
                                                    inc,
                                                    data: b,
                                                },
                                            )
                                            .unwrap_or_else(|_| {
                                                q.failure(HistoryError::Unavailable)
                                            });
                                            let _ = done.send(Msg::History(data));
                                        })
                                        .is_ok();
                                    if !reading_history {
                                        emit(&out, PAGE, 0, &failed())?;
                                    }
                                }
                            }
                            PAGE => {
                                let p = query(PAGE, [0; 32], b)?;
                                emit(&out, PAGE, 0, &p)?
                            }
                            LOOK if pane => look
                                .get_or_insert_with(|| Look::start(dir, inc, out.clone()))
                                .ask(b)?,
                            RELEASE => {
                                let reply = token.take().map(|t| query(RELEASE, t, vec![]));
                                emit(&out, ACK, 0, b"observer")?;
                                reply.transpose()?;
                            }
                            FEATURES => {
                                repeat_totals = b == REPEAT_TOTAL_V1;
                                cli_refusals = repeat_totals && flags == ASK_CLI_REFUSALS;
                                let history = repeat_totals && flags == ASK_HISTORY;
                                let ask = if history { HISTORY_V1.to_vec() } else { vec![] };
                                let offered = query(FEATURES, [0; 32], ask).unwrap_or_default();
                                let features = match offered.as_slice() {
                                    HISTORY_FEATURES if history => HISTORY_FEATURES,
                                    RECEIPT_V1 => RECEIPT_V1,
                                    _ => b"".as_slice(),
                                };
                                emit(&out, FEATURES, 0, features)?
                            }
                            SUBMIT => {
                                if b.len() < 8 {
                                    return Err(bad("malformed submission"));
                                }
                                let id = u64::from_le_bytes(b[..8].try_into().unwrap());
                                let total = (b.len() - 8) as u32;
                                let refuse = |outcome, why: &str| {
                                    emit(&out, RECEIPT, 0, &relay_receipt(id, total, outcome, why))
                                };
                                match token {
                                    None => {
                                        refuse(Outcome::Refused, "read-only: take control first")?
                                    }
                                    Some(_) if outstanding => refuse(
                                        Outcome::Busy,
                                        "another submission to this terminal is outstanding",
                                    )?,
                                    Some(key) => {
                                        // On its own thread: renewals and other control
                                        // keep flowing while the owner writes.
                                        outstanding = true;
                                        let (done, dir) = (submitted.clone(), dir.to_path_buf());
                                        thread::spawn(move || {
                                            let answer = rpc_frame(
                                                &dir,
                                                Req {
                                                    op: SUBMIT,
                                                    key,
                                                    inc,
                                                    data: b,
                                                },
                                            );
                                            let (seq, receipt) =
                                                receipt_from(id, total, repeat_totals, answer);
                                            let _ = done.send(Msg::Submitted(seq, receipt));
                                        });
                                    }
                                }
                            }
                            // Typing could overtake the submission on its way and,
                            // with Enter, run the line before the submitted text
                            // arrives: refuse it until the receipt, without queueing.
                            HAND if !pane => {
                                return Err(bad("operation denied for attachment"));
                            }
                            INPUT | KEY | MOUSE | HAND if outstanding => {
                                return Err(bad(
                                    "a submission is outstanding; nothing was typed; wait for its receipt",
                                ));
                            }
                            INPUT | KEY | SIZE | MOUSE | HAND => {
                                query(
                                    op,
                                    token.ok_or_else(|| bad("read-only: take control first"))?,
                                    b,
                                )?;
                            }
                            _ => return Err(bad("operation denied for attachment")),
                        }
                        Ok(())
                    })();
                    if let Err(e) = action {
                        // The native pane can already have a Return in this pipe.
                        // After a refusal drain commands without executing them,
                        // but let the view deliver any final rows and END.
                        fenced = pane;
                        if pane && op == RENEW {
                            // A heartbeat racing Stop is not a failed key.
                            // Retire control; END still wins if already sent.
                            emit(&out, ACK, 0, b"observer")?;
                            continue;
                        }
                        if lease_is_gone(&e.to_string()) && token.take().is_some() {
                            emit(&out, ACK, 0, b"observer")?;
                        }
                        let why = e.to_string();
                        let mut reply = Vec::new();
                        if cli_refusals
                            && ControlRefusal::parse(why.as_bytes()) == ControlRefusal::Other
                        {
                            reply.extend_from_slice(if op == PAGE {
                                PAGE_REFUSAL
                            } else {
                                OTHER_REFUSAL
                            });
                        }
                        reply.extend_from_slice(why.as_bytes());
                        emit(&out, ERR, 0, &reply)?
                    }
                }
                Ok(Msg::History(page)) => {
                    reading_history = false;
                    emit(&out, PAGE, 0, &page)?;
                }
                Ok(Msg::Submitted(seq, receipt)) => {
                    outstanding = false;
                    emit(&out, RECEIPT, seq, &receipt)?;
                    if view_ended {
                        return Ok(());
                    }
                }
                // END completes the viewport, not the independent owner RPC.
                // A native pane closes stdin after consuming END. Keep
                // reading until then to account for keys still in the pipe.
                Ok(Msg::ViewEnded) if outstanding || pane => view_ended = true,
                Ok(Msg::ViewEnded) => return Ok(()),
                Ok(Msg::Lost) => return Err(bad("host unavailable, terminal outcome unknown")),
                Ok(Msg::Done) | Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    })();
    drop(look);
    if let Some(t) = token {
        // END means the owner already revoked every lease. Stop can
        // retire its socket before we even see that last frame.
        if pane && out.lock().map_err(|_| bad("output closed"))?.ended {
            return result;
        }
        let release = query(RELEASE, t, vec![]);
        // PTY EOF revokes the lease before END reaches the relay. The
        // owner's explicit "lost" confirms this token is already inactive.
        if pane
            && result.is_ok()
            && let Err(e) = release
            && !lease_is_gone(&e.to_string())
        {
            return Err(e);
        }
    }
    result
}
/// Asks an owner what the program tells its tab: how it stands, and then each change.
fn ask_signs(dir: &Path, inc: [u8; 16]) -> Result<UnixStream> {
    let mut owner = UnixStream::connect(dir.join("socket"))?;
    io::peer(&owner)?;
    let ask = Req {
        op: SIGNS,
        key: [0; 32],
        inc,
        data: vec![],
    };
    // One with too many calls says so and hangs up, perhaps before it was asked.
    let _ = ask.write(&mut owner);
    Ok(owner)
}
/// How soon an owner is asked again for what the program tells its tab.
const ASK_AGAIN: Duration = Duration::from_millis(100);
/// Passes on what the program tells its tab, for as long as both ends are there. An owner that
/// an older Kajo started refuses to say, and then the tab shows what it did before.
fn relay_signs(
    mut asked: Option<UnixStream>,
    dir: &Path,
    inc: [u8; 16],
    out: &Mutex<RelayOutput<impl Write>>,
) -> Result<()> {
    loop {
        let mut owner = match asked.take() {
            Some(owner) => owner,
            None => ask_signs(dir, inc)?,
        };
        while let Ok((kind, _, b)) = super::protocol::read(&mut owner) {
            match kind {
                SIGNS => emit(out, SIGNS, 0, &b)?,
                ERR if b != crate::UNSUPPORTED.as_bytes() => break,
                _ => return Ok(()),
            }
        }
        // It could not keep up, or is busy. If it is gone, there is no socket soon.
        thread::sleep(ASK_AGAIN);
    }
}
/// Reads for this viewer, apart from the commands, so that neither waits for the other.
struct Look {
    asks: Option<mpsc::Sender<Vec<u8>>>,
    left: mpsc::Receiver<()>,
}
impl Look {
    fn start(dir: &Path, inc: [u8; 16], out: Sink) -> Self {
        let (asks, asked) = mpsc::channel::<Vec<u8>>();
        let (leaves, left) = mpsc::channel();
        let dir = dir.to_owned();
        thread::spawn(move || {
            let name: [u8; crate::look::NAME] = io::random()?;
            let ask = |act: &[u8]| Req {
                op: LOOK,
                key: [0; 32],
                inc,
                data: [&name, act].concat(),
            };
            for act in asked {
                // An owner that does not know how, or does not answer, says nothing.
                let answer = rpc(&dir, ask(&act)).unwrap_or_default();
                emit(&out, LOOK, 0, &answer)?;
            }
            // It would keep the place until others need the room.
            let bye = serde_json::to_vec(&Act::Leave)?;
            let _ = crate::rpc_within(&dir, ask(&bye), Self::BYE);
            let _ = leaves.send(());
            Result::Ok(())
        });
        Self {
            asks: Some(asks),
            left,
        }
    }

    const BYE: Duration = Duration::from_millis(100);

    fn ask(&self, act: Vec<u8>) -> Result<()> {
        let asks = self.asks.as_ref().ok_or_else(|| bad("output closed"))?;
        asks.send(act).map_err(|_| bad("output closed"))
    }
}
impl Drop for Look {
    fn drop(&mut self) {
        self.asks = None;
        let _ = self.left.recv_timeout(Self::BYE * 2);
    }
}
/// Whether the owner's status (its INSPECT reply) says its PTY has ended. A status
/// the relay could not read is an error, not "still running": the relay would then
/// acknowledge at once, an end could follow, and a client would show it as live.
fn pty_ended(status: Result<Vec<u8>>) -> Result<bool> {
    let status = status.map_err(|e| {
        bad(&format!(
            "terminal state unknown: {}",
            clean(e.to_string().as_bytes())
        ))
    })?;
    match String::from_utf8_lossy(&status)
        .split(' ')
        .find_map(|w| w.strip_prefix("eof="))
    {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(bad("terminal state unknown: no end-of-stream field")),
    }
}
/// A receipt the relay gives itself, for a submission the owner never wrote.
fn relay_receipt(id: u64, total: u32, outcome: Outcome, why: &str) -> Vec<u8> {
    Receipt {
        id,
        outcome,
        repeat: false,
        written: 0,
        total,
        why: why.into(),
    }
    .encode()
}
/// The receipt to pass on for one submission, from the owner's answer: its own
/// receipt for this id unchanged; "refused" when it refused the request before
/// taking it or the request never left; "unknown" when the answer was lost or is
/// not a receipt for this id.
fn receipt_from(
    id: u64,
    total: u32,
    repeat_totals: bool,
    answer: std::result::Result<(u8, u64, Vec<u8>), Rpc>,
) -> (u64, Vec<u8>) {
    match answer {
        Ok((RECEIPT, seq, p))
            if let Some(r) = Receipt::decode(&p)
                && r.id == id
                && (r.repeat || r.total == total) =>
        {
            if !repeat_totals && r.repeat && r.outcome != Outcome::Duplicate {
                // Older clients ignore a different length or treat an
                // equal-length historical success as a new write.
                return (
                    seq,
                    Receipt {
                        id,
                        total,
                        outcome: Outcome::Duplicate,
                        written: 0,
                        repeat: true,
                        why: "earlier outcome unavailable to this client".into(),
                    }
                    .encode(),
                );
            }
            (seq, p)
        }
        Ok((ERR, _, p)) => (0, relay_receipt(id, total, Outcome::Refused, &clean(&p))),
        Err(Rpc::NotSent(e)) => (
            0,
            relay_receipt(
                id,
                total,
                Outcome::Refused,
                &format!("terminal unavailable: {}", clean(e.to_string().as_bytes())),
            ),
        ),
        Err(Rpc::Lost(e)) => (
            0,
            relay_receipt(
                id,
                total,
                Outcome::Unknown,
                &format!(
                    "no answer from the terminal ({}); it may have been sent",
                    clean(e.to_string().as_bytes())
                ),
            ),
        ),
        Ok(_) => (
            0,
            relay_receipt(
                id,
                total,
                Outcome::Unknown,
                "the terminal's answer was not a receipt for this submission; it may have been sent",
            ),
        ),
    }
}
/// Passes the owner's view frames on until its end (true) or until the view breaks.
fn relay_view(
    view: &mut UnixStream,
    out: &Mutex<RelayOutput<impl Write>>,
    unheard: &mpsc::Receiver<()>,
) -> bool {
    loop {
        match super::protocol::read(view) {
            // The owner says why a view ends (content it cannot project); pass that
            // on before reporting the view as lost.
            Ok((ERR, n, p)) => {
                let _ = emit(out, ERR, n, &p);
                return false;
            }
            Ok((k, n, p)) if k == ROWS || k == END => {
                // A pane stops reading at the end. What the program told its tab comes first,
                // also if the owner has to be asked for it again.
                if k == END {
                    let _ = unheard.recv_timeout(ASK_AGAIN * 10);
                }
                if emit(out, k, n, &p).is_err() {
                    return false;
                }
                if k == END {
                    return true;
                }
            }
            _ => return false,
        }
    }
}
fn inert(s: &str) -> bool {
    s.starts_with('/')
        && s.len() < 512
        && s.split('/').skip(1).all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}
/// A name from the SSH settings, or user@address: never an option or a command.
fn one_machine(alias: &str) -> bool {
    let plain = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && (part.bytes()).all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    let (user, address) = alias.split_once('@').unwrap_or(("me", alias));
    plain(user) && plain(address)
}
/// Runs the helper on a host, for the shell there. A command over SSH often gets a shorter
/// PATH than a terminal does, so the folders where Kajo is installed come after it.
const HELPER: &str = r#"/bin/sh -c 'PATH="$PATH:$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:$HOME/Applications/Kajo.app/Contents/MacOS:/Applications/Kajo.app/Contents/MacOS"; exec kajo-host "$@"' kajo-host"#;
/// Starts the relay, on the host over `ssh` or on this machine, with its errors going
/// to `errors`.
fn start(alias: Option<&str>, errors: Stdio) -> Result<Child> {
    let mut cmd = if let Some(alias) = alias {
        if !one_machine(alias) {
            return Err(bad("invalid SSH alias"));
        }
        let mut c = Command::new("/usr/bin/ssh");
        if let Some(cfg) = env::var_os("KAJO_SSH_CONFIG") {
            c.arg("-F").arg(cfg);
        }
        c.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ServerAliveInterval=10",
            "-o",
            "ServerAliveCountMax=3",
            // Also for a host that takes the connection and then says nothing.
            "-o",
            "ConnectTimeout=10",
            "--",
            alias,
        ]);
        match env::var("KAJO_REMOTE_HOST_BIN") {
            Ok(bin) if bin != "kajo-host" => {
                if !inert(&bin) {
                    return Err(bad("unsafe remote helper path"));
                }
                c.arg(bin);
            }
            _ => {
                c.arg(HELPER);
            }
        }
        c
    } else {
        Command::new(env::current_exe()?)
    };
    cmd.arg("rpc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors)
        .spawn()
}
/// Where a relay that stays open says its errors: `ssh` says nothing over the view it
/// carries.
fn quiet(alias: Option<&str>) -> Stdio {
    alias.map_or_else(Stdio::inherit, |_| Stdio::null())
}
/// Longer than any request takes on a host, stop included. A helper that stalls in the
/// middle of its answer must not keep the caller for good.
const ANSWER: Duration = Duration::from_secs(20);
/// Sends one request over a connection of its own. Returns the host's answer, and
/// whether the connection then ended as it should: without that the answer still
/// holds, such as the handle of a terminal that was created.
fn ask(alias: Option<&str>, request: &[String]) -> Result<(Vec<u8>, bool)> {
    let mut c = start(alias, alias.map_or_else(Stdio::inherit, |_| Stdio::piped()))?;
    let said = c.stderr.take().map(last_words);
    let mut w = c.stdin.take().unwrap();
    let mut out = c.stdout.take().unwrap();
    let (tx, answered) = mpsc::channel();
    thread::spawn(move || tx.send(super::protocol::read(&mut out)));
    let answer = send(&mut w, CAPS, 0, &serde_json::to_vec(request)?).and_then(|()| {
        answered
            .recv_timeout(ANSWER)
            .unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
    });
    drop(w);
    // A connection that stays open must not keep the answer from the caller, nor
    // something that is not Kajo keep the caller.
    let exit = end(&mut c, Duration::from_secs(5))?;
    match (answer, alias) {
        (Ok((ACK, _, b)), _) => Ok((b, exit.success())),
        (Ok((_, _, b)), _) => Err(bad(&clean(&b))),
        // Nothing came back: `ssh` or the shell on the host knows why.
        (Err(e), Some(alias))
            if matches!(e.kind(), ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe) =>
        {
            let said = said.map_or_else(Vec::new, |said| said());
            Err(bad(&unanswered(alias, exit.code(), &said)))
        }
        (Err(e), _) if e.kind() == ErrorKind::TimedOut => Err(bad(&format!(
            "{} gave no answer in {} s; what was asked may still have been done",
            alias.unwrap_or("the host"),
            ANSWER.as_secs()
        ))),
        (Err(e), Some(alias)) => Err(bad(&format!(
            "{alias} did not answer as Kajo does ({e}); a login script there may print text"
        ))),
        (Err(e), None) => Err(e),
    }
}
/// Waits for the relay to end, and kills it if it has not within `patience`.
fn end(c: &mut Child, patience: Duration) -> Result<ExitStatus> {
    let last = Instant::now() + patience;
    loop {
        if let Some(exit) = c.try_wait()? {
            return Ok(exit);
        }
        if Instant::now() > last {
            let _ = c.kill();
            return c.wait();
        }
        thread::sleep(Duration::from_millis(5));
    }
}
/// Follows what `ssh` says, so it can never block on it, and keeps the end of it. The
/// returned call gives that end. It waits only briefly, because a program that `ssh`
/// started for the connection can hold the pipe open after `ssh` has exited.
fn last_words(mut from: impl Read + Send + 'static) -> impl FnOnce() -> Vec<u8> {
    const KEPT: usize = 4096;
    let kept = Arc::new(Mutex::new(vec![]));
    let into = kept.clone();
    let reading = thread::spawn(move || {
        let mut b = [0; KEPT];
        while let Ok(n @ 1..) = from.read(&mut b) {
            let mut kept = into.lock().unwrap();
            kept.extend_from_slice(&b[..n]);
            let over = kept.len().saturating_sub(KEPT);
            kept.drain(..over);
        }
    });
    move || {
        let end = Instant::now() + Duration::from_millis(500);
        while !reading.is_finished() && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        kept.lock().unwrap().clone()
    }
}
/// Why a host gave no answer, in one line. `ssh` exits with 255 for a failure of its
/// own and explains it last; 126 and 127 come from the shell on the host, for a helper
/// it cannot start.
fn unanswered(alias: &str, exit: Option<i32>, said: &[u8]) -> String {
    let lines: Vec<_> = said
        .split(|b| *b == b'\n')
        .map(clean)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let why = match lines.as_slice() {
        [] => "ssh gave no reason".into(),
        // The line before this one says which key, and whether it is new or changed.
        [.., detail, last] if last.starts_with("Host key verification failed") => detail.clone(),
        [.., last] => last.clone(),
    };
    match exit {
        Some(255) => format!("no connection to {alias}: {why}"),
        Some(126 | 127) => format!(
            "{alias} cannot run Kajo's helper: {why}. Install Kajo there, or put the helper's full path in KAJO_REMOTE_HOST_BIN"
        ),
        _ => format!("Kajo's helper on {alias} ended without an answer: {why}"),
    }
}
pub(super) const HELP: &str = "kajo terminal [--ssh ALIAS] new NAME [HOST_DIRECTORY [PROJECT]] [--lines N] | create NAME [HOST_DIRECTORY [PROJECT]] [--lines N] | list | work | inspect HANDLE | attach HANDLE [--control|--observe] | watch HANDLE [--until SEQUENCE | --quiet MS] [--timeout MS] | send HANDLE TEXT [--timeout MS] | history HANDLE [START [LIMIT [SEQUENCE]]] | search HANDLE TEXT | result HANDLE FILE:LINE MESSAGE | stop HANDLE | remove HANDLE [--lost]\nAttached view: Ctrl-] d detach, Ctrl-] a take control, Ctrl-] r release, Ctrl-] h history, Ctrl-] s send a line with a receipt (Enter sends it once, Esc cancels; needs control). An observer never changes the PTY.";
pub(super) fn front(mut a: Vec<String>) -> Result<()> {
    if a.is_empty() || a == ["--help"] {
        println!("{HELP}");
        return Ok(());
    }
    let alias = if a.first().is_some_and(|s| s == "--ssh") {
        if a.len() < 3 {
            return Err(bad(HELP));
        }
        let s = a.remove(1);
        a.remove(0);
        Some(s)
    } else {
        None
    };
    let mut created = None;
    if a.first().is_some_and(|s| s == "new") {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return Err(bad("new needs a terminal; use create for scripting"));
        }
        a[0] = "create".into();
        let (answer, confirmed) = ask(alias.as_deref(), &a)?;
        let id = clean(&answer);
        if !confirmed {
            return Err(bad(&format!("connection ended after creating {id}")));
        }
        if id.len() != 98 || !id.split(':').all(|i| io::unhex::<16>(i).is_ok()) {
            return Err(bad("malformed created handle"));
        }
        eprintln!("Created {id}");
        a = vec!["attach".into(), id.clone(), "--control".into()];
        created = Some(id);
    }
    if a.first().is_some_and(|x| x == "watch") {
        return watch_command(alias.as_deref(), &a[1..]);
    }
    if a.first().is_some_and(|x| x == "send") {
        return send_command(alias.as_deref(), &a[1..]);
    }
    let attach = a.first().is_some_and(|x| x == "attach");
    if attach {
        if !(2..=3).contains(&a.len())
            || !std::io::stdin().is_terminal()
            || !std::io::stdout().is_terminal()
        {
            return Err(bad("attach needs a handle and an interactive terminal"));
        }
        let policy = match a.get(2).map(String::as_str) {
            None => "interactive",
            Some("--control") => "control",
            Some("--observe") => "observe",
            _ => return Err(bad(HELP)),
        };
        // The view has restored the terminal and dropped its frame reader by now, so
        // the relay can finish writing, see its input close and end.
        if let Some(l) = interactive(alias.as_deref(), &a[1], policy)? {
            l.finish()?;
        }
        if let Some(id) = created {
            println!("Detached. Reattach with this handle: {id}");
        }
        return Ok(());
    }
    let (answer, confirmed) = ask(alias.as_deref(), &a)?;
    let (out, partial) = management_output(&a[0], &answer)?;
    println!("{out}");
    if partial {
        std::process::exit(4)
    }
    if !confirmed {
        return Err(bad("connection ended without confirmation"));
    }
    Ok(())
}
/// `send HANDLE TEXT [--timeout MS]`: takes control, submits TEXT once and prints
/// what happened to it as JSON (docs/input-receipts.md). Exit 0 only when every byte
/// was written. Never resends: without a receipt it says "may have been sent".
fn send_command(alias: Option<&str>, args: &[String]) -> Result<()> {
    let (handle, text, rest) = match args {
        [h, t, rest @ ..] => (h, t, rest),
        _ => return Err(bad(HELP)),
    };
    let timeout = match rest {
        [] => Duration::from_secs(10),
        [f, v] if f == "--timeout" => {
            Duration::from_millis(v.parse().map_err(|_| bad("invalid timeout"))?)
        }
        _ => return Err(bad(HELP)),
    };
    let mut c = start(alias, quiet(alias))?;
    let mut w = c.stdin.take().unwrap();
    let r = c.stdout.take().unwrap();
    send(
        &mut w,
        CAPS,
        wire::LARGE,
        &serde_json::to_vec(&["attach", handle.as_str(), "control"])?,
    )?;
    let id = u64::from_le_bytes(io::random::<8>()?);
    let deadline = Instant::now() + timeout;
    let (composer, sequence, problem) =
        submit_once(relay_frames(r), &mut w, id, text.as_bytes(), deadline);
    // Closing the request side ends the relay, which releases control. Kill it only
    // if it does not end: a killed relay leaves its lease to expire.
    drop(w);
    end(&mut c, Duration::from_secs(3))?;
    println!("{}", submit_json(&composer, sequence, problem.as_deref()));
    send_verdict(composer.shown())
}
/// The exit of `send`, in words that never contradict the state it printed.
fn send_verdict(shown: &submit::Shown) -> Result<()> {
    use submit::Shown::*;
    Err(bad(match shown {
        Written { .. } => return Ok(()),
        Repeated(earlier) if matches!(**earlier, Duplicate { .. }) => {
            "duplicate; earlier outcome unavailable"
        }
        Repeated(_) => "earlier receipt; nothing was written again",
        MayHaveBeenSent { .. } => "no receipt: it may have been sent; do not resend it",
        Partly { .. } => "partly written; do not resend the rest",
        Draft | Sending => "nothing was submitted; see state",
        Refused { .. } | Busy { .. } | Duplicate { .. } => "nothing was written; see state",
    }))
}
/// Attaches, learns whether the peer carries receipts, submits once and waits for the
/// receipt or the end. Returns the composer, the receipt's host sequence, and why
/// nothing could be submitted.
fn submit_once(
    rx: mpsc::Receiver<TimedFrame>,
    w: &mut impl Write,
    id: u64,
    text: &[u8],
    deadline: Instant,
) -> (submit::Composer, Option<u64>, Option<String>) {
    let mut session = Session::default();
    let generation = session.attach();
    let mut asked = false;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        // A zero wait still dequeues a ready frame. A paused caller may
        // consume evidence read in time, but must not start a late send.
        let sending = session.composer.shown() == &submit::Shown::Sending;
        let (kind, seq, p) = match rx.recv_timeout(left) {
            Ok((read_at, Ok(frame)))
                if read_at < deadline && (sending || Instant::now() < deadline) =>
            {
                frame
            }
            result => {
                let why = match result {
                    Ok((_, Err(_))) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        "the connection ended before a receipt"
                    }
                    _ if sending => "no receipt before the timeout",
                    _ => "timeout before submitting",
                };
                session.lost(generation, Reason::Transport, why);
                return (session.composer, None, Some(why.into()));
            }
        };
        match session.frame(generation, kind, seq, &p) {
            Event::Role(_) if session.controls() && !asked => {
                session.asking_features();
                if send(w, FEATURES, 0, REPEAT_TOTAL_V1).is_err() {
                    return (session.composer, None, Some("the connection ended".into()));
                }
                asked = true;
            }
            Event::Features | Event::Legacy
                if asked && session.composer.shown() == &submit::Shown::Draft =>
            {
                if !session.controls() {
                    return (session.composer, None, Some("not in control".into()));
                }
                if Instant::now() >= deadline {
                    return (
                        session.composer,
                        None,
                        Some("timeout before submitting".into()),
                    );
                }
                let (op, data) = match session.intent(Intent::Submit { id, text }) {
                    Ok(request) => request,
                    Err(why) => return (session.composer, None, Some(why.detail().into())),
                };
                if send(w, op, 0, &data).is_err() {
                    session.lost(
                        generation,
                        Reason::Transport,
                        "the connection ended while submitting",
                    );
                    return (session.composer, None, None);
                }
            }
            Event::Receipt => return (session.composer, Some(seq), None),
            Event::Lost(_, why) => return (session.composer, None, Some(why)),
            Event::Refusal(_) if !asked => return (session.composer, None, Some(clean(&p))),
            Event::End if session.composer.shown() != &submit::Shown::Sending => {
                return (
                    session.composer,
                    None,
                    Some("the terminal has ended".into()),
                );
            }
            _ => {}
        }
    }
}
fn submit_json(c: &submit::Composer, sequence: Option<u64>, problem: Option<&str>) -> String {
    let submit::Report {
        state,
        written,
        of,
        why,
        repeat,
    } = c.shown().report();
    let why = why.or(problem);
    serde_json::json!({
        "repeat": repeat,
        "state": state,
        "written": written,
        "of": of,
        "sequence": sequence,
        "why": why.map(|w| clean(w.as_bytes())),
    })
    .to_string()
}
/// When a headless watcher prints.
#[derive(Clone, Copy)]
pub(super) enum Target {
    /// At the first verified cut.
    Now,
    /// When the replica is live at exactly this host sequence.
    Sequence(u64),
    /// When the replica is live and no frame has arrived for this long.
    Quiet(Duration),
}
/// `watch HANDLE [--until SEQUENCE | --quiet MS] [--timeout MS]`: a headless,
/// read-only client. Attaches as an observer, follows the stream with the portable
/// core and prints the verified grid as JSON at its target, when the stream ends, or
/// when it is lost or refused. Exit 0 only when the target was reached (see `watch`);
/// the printed status says live, ended, last-seen or unavailable.
fn watch_command(alias: Option<&str>, args: &[String]) -> Result<()> {
    let (handle, rest) = args.split_first().ok_or_else(|| bad(HELP))?;
    let mut target = Target::Now;
    let mut timeout = Duration::from_secs(10);
    let mut it = rest.iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or_else(|| bad(HELP))?;
        match flag.as_str() {
            "--until" => {
                target = Target::Sequence(value.parse().map_err(|_| bad("invalid sequence"))?)
            }
            "--quiet" => {
                target = Target::Quiet(Duration::from_millis(
                    value.parse().map_err(|_| bad("invalid quiet time"))?,
                ))
            }
            "--timeout" => {
                timeout = Duration::from_millis(value.parse().map_err(|_| bad("invalid timeout"))?)
            }
            _ => return Err(bad(HELP)),
        }
    }
    let mut c = start(alias, quiet(alias))?;
    let mut w = c.stdin.take().unwrap();
    let r = c.stdout.take().unwrap();
    send(
        &mut w,
        CAPS,
        wire::LARGE,
        &serde_json::to_vec(&["attach", handle.as_str(), "observe"])?,
    )?;
    let (replica, reached) = watch(r, target, timeout);
    drop(w);
    let _ = c.kill();
    let _ = c.wait();
    println!("{}", watch_json(&replica));
    if reached {
        Ok(())
    } else {
        Err(bad("target not reached; see status"))
    }
}
/// Follows one attachment until `timeout`, which covers the handshake too. Returns
/// the replica and whether the target was reached: a live screen at the target, or a
/// stream the host ended at or before a first cut or quiet target. A stream that ended
/// before `--until SEQUENCE`, or whose first screen is already past it, did not reach
/// it.
///
/// The relay sends its profile, the first screen, then any end the owner had already
/// decided, and only then acknowledges the attachment (`bridge`). So the first screen
/// is answered as live only once that acknowledgement or a later update shows the
/// stream had not ended there, and no timer guesses about an end. A target reached
/// before that is kept, so the screen printed is the one at the target.
pub(super) fn watch(
    reader: impl Read + Send + 'static,
    target: Target,
    timeout: Duration,
) -> (view::Replica, bool) {
    let deadline = Instant::now() + timeout;
    let mut session = Session::default();
    let attachment = session.attach();
    let rx = relay_frames(reader);
    // The replica as it was live at `--until SEQUENCE`, before it was known whether
    // the stream had already ended at that screen.
    let mut at_target: Option<view::Replica> = None;
    loop {
        let confirmed = !session.awaiting_confirmation();
        match (session.replica.status(), target) {
            (view::Status::Ended { seq }, Target::Sequence(u)) => {
                return match at_target.take() {
                    Some(at) if seq != u => (at, true),
                    _ => (session.replica, seq == u),
                };
            }
            (view::Status::Ended { .. }, _) => return (session.replica, true),
            (view::Status::Live { .. }, Target::Now) if confirmed => {
                return (session.replica, true);
            }
            // Sequences rise by one per event, so a live replica cannot skip its target.
            (view::Status::Live { seq }, Target::Sequence(u)) if seq == u => {
                if confirmed {
                    return (session.replica, true);
                }
                at_target = Some(session.replica.clone());
            }
            // Past the target: live there if this replica passed through it. If it
            // started past it, the answer is "not reached", given once it is known
            // whether this screen is live or the stream's end. (A kept target is the
            // first screen, so any later one is already known live.)
            (view::Status::Live { seq }, Target::Sequence(u)) if seq > u && confirmed => {
                return match at_target.take() {
                    Some(at) => (at, true),
                    None => (session.replica, false),
                };
            }
            (
                view::Status::LastSeen { .. }
                | view::Status::Unavailable { .. }
                | view::Status::Disconnected,
                _,
            ) => return (session.replica, false),
            _ => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            session.lost(attachment, Reason::Transport, "timed out before the target");
            continue;
        }
        // A quiet period counts only once the screen is known to be live.
        let live = confirmed && matches!(session.replica.status(), view::Status::Live { .. });
        let wait = match target {
            Target::Quiet(q) if live => left.min(q),
            _ => left,
        };
        let m = match rx.recv_timeout(wait) {
            Ok((_, m)) => m,
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(bad("closed")),
            // Quiet means a whole quiet period passed, not a deadline that cut it short.
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if live && matches!(target, Target::Quiet(q) if q == wait) {
                    return (session.replica, true);
                }
                continue;
            }
        };
        match m {
            Ok((kind, seq, p)) => {
                session.frame(attachment, kind, seq, &p);
            }
            Err(_) => {
                session.lost(
                    attachment,
                    Reason::Transport,
                    "connection lost; execution outcome unknown",
                );
            }
        }
    }
}
pub(super) fn watch_json(replica: &view::Replica) -> String {
    let g = replica.grid();
    let state = replica.status();
    let (status, seq, why) = state.fields();
    let rows = view::Rows::plain(g);
    let mut screen = serde_json::json!({
        "status": status,
        "sequence": seq,
        // The reason can be the host's own text. JSON escapes only C0 controls, so
        // DEL and C1 are removed here, and the text is bounded, like every other
        // reason that reaches the terminal (`refused`, the presenter's notices).
        "why": why.map(|w| clean(w.as_bytes())),
        "first_sequence": replica.first_sequence(),
        "updates": replica.updates(),
        "columns": g.meta[0],
        "rows": g.meta[1],
        "cursor": [g.meta[2], g.meta[3]],
        "alternate_screen": g.meta[4] == 1,
        "cursor_visible": g.meta[5] == 1,
        "history_rows": g.meta[8],
        "mouse": g.meta[9],
    });
    screen["text"] = rows.text.into();
    screen["widths"] = rows.widths.into();
    screen.to_string()
}
pub(super) fn management_output<'a>(operation: &str, b: &'a [u8]) -> Result<(&'a str, bool)> {
    let out = std::str::from_utf8(b)
        .map_err(|_| bad("invalid management response"))?
        .trim_end_matches('\n');
    if out.chars().any(char::is_control) {
        return Err(bad("unsafe management response"));
    }
    let partial = if matches!(
        operation,
        "list" | "work" | "inspect" | "history" | "search"
    ) {
        let v: serde_json::Value = serde_json::from_str(out)?;
        v.get("partial").and_then(|x| x.as_bool()) == Some(true)
    } else {
        false
    };
    // Validate the actual output bytes. JSON reserialization can emit literal C1.
    Ok((out, partial))
}
fn clean(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect()
}
struct Tty(libc::termios);
impl Tty {
    fn new() -> Result<Self> {
        let mut t = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(0, &mut t) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let old = t;
        unsafe { libc::cfmakeraw(&mut t) }
        if unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(old))
    }
}
impl Drop for Tty {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.0);
        }
        let _ = std::io::stdout().write_all(
            b"\x1b[0m\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?25h\x1b[?1049l",
        );
        let _ = std::io::stdout().flush();
    }
}
fn geometry() -> (u16, u16) {
    let mut sz: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(0, libc::TIOCGWINSZ, &mut sz) } < 0 {
        return (80, 24);
    }
    (sz.ws_col.max(1), sz.ws_row.max(2))
}
fn paint(
    old: &wire::View,
    v: &wire::View,
    notice: &str,
    geo: (u16, u16),
    fresh: bool,
) -> Result<()> {
    let out = paint_bytes(old, v, notice, geo, fresh)?;
    let mut w = std::io::stdout().lock();
    w.write_all(&out)?;
    w.flush()
}
fn paint_bytes(
    old: &wire::View,
    v: &wire::View,
    notice: &str,
    geo: (u16, u16),
    fresh: bool,
) -> Result<Vec<u8>> {
    let mut out = b"\x1b[?2026h".to_vec();
    let (cols, rows) = geo;
    let all = fresh || old.meta[..2] != v.meta[..2];
    if all {
        out.extend(b"\x1b[0m\x1b[2J")
    }
    out.extend(b"\x1b[?25l");
    for (y, row) in v.rows.iter().take(usize::from(rows - 1)).enumerate() {
        if !all && old.rows.get(y) == Some(row) {
            continue;
        }
        let mut previous = Vec::new();
        if !all && let Some(row) = old.rows.get(y) {
            wire::read_cells(row, v.meta[0], |_, w, f, s, fg, bg| {
                previous.push((w, f, s, fg, bg))
            })
            .map_err(bad)?;
        }
        let mut last = None;
        let mut next = None;
        wire::read_cells(row, v.meta[0], |x, width, flags, s, fg, bg| {
            if x >= cols
                || width >= 2
                || (width == 1 && x + 1 >= cols)
                || previous.get(x as usize) == Some(&(width, flags, s, fg, bg))
                || (all && s.is_empty() && bg.is_none() && flags == 0)
            {
                return;
            }
            if next != Some(x) {
                write!(out, "\x1b[{};{}H", y + 1, x + 1).unwrap();
            }
            if last != Some((flags, fg, bg)) {
                out.extend(b"\x1b[0");
                for (bit, code) in [
                    (0, 1),
                    (1, 3),
                    (2, 2),
                    (3, 5),
                    (4, 7),
                    (5, 8),
                    (6, 9),
                    (7, 53),
                ] {
                    if flags & (1 << bit) != 0 {
                        write!(out, ";{code}").unwrap()
                    }
                }
                if flags & 0x0700 != 0 {
                    out.extend(b";4")
                }
                for (base, color) in [(38, fg), (48, bg)] {
                    if let Some([r, g, b]) = color {
                        write!(out, ";{base};2;{r};{g};{b}").unwrap()
                    }
                }
                out.push(b'm');
                last = Some((flags, fg, bg));
            }
            out.extend(if s.is_empty() { b" " } else { s.as_bytes() });
            next = if s.is_ascii() { Some(x + 1) } else { None };
        })
        .map_err(bad)?;
    }
    write!(
        out,
        "\x1b[{};1H\x1b[0m\x1b[2K{}",
        rows,
        fit(notice, usize::from(cols.saturating_sub(1)))
    )?;
    if v.meta[5] == 1 && v.meta[2] < cols && v.meta[3] < rows - 1 {
        write!(out, "\x1b[{};{}H\x1b[?25h", v.meta[3] + 1, v.meta[2] + 1)?
    }
    out.extend(b"\x1b[?2026l");
    Ok(out)
}
#[test]
fn a_soft_wrap_does_not_change_cli_underlining() {
    let render = |hi| {
        let grid = wire::View {
            meta: [1, 1, 0, 0, 0, 1, 0, 0, 0, 0],
            rows: vec![vec![0, 0, hi, 1, 0, b'x', 0, 0]],
        };
        paint_bytes(&wire::View::default(), &grid, "", (2, 2), true).unwrap()
    };
    assert_eq!(render(0x80), render(0));
    assert_ne!(render(0x81), render(0x80));
}
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const MOUSE_START: &[u8] = b"\x1b[<";
const MOUSE_LIMIT: usize = 40;

fn mouse_fields(body: &[u8]) -> Option<(u8, u16, u16)> {
    let mut fields = std::str::from_utf8(body).ok()?.split(';');
    let button = fields.next()?.parse().ok()?;
    let x = fields.next()?.parse().ok()?;
    let y = fields.next()?.parse().ok()?;
    (button <= 127 && fields.next().is_none()).then_some((button, x, y))
}

const ESCAPE_KEYS: &[(&[u8], &[u8])] = &[
    (PASTE_START, b"paste-start"),
    (PASTE_END, b"paste-end"),
    (b"\x1b[A", b"A"),
    (b"\x1b[B", b"B"),
    (b"\x1b[C", b"C"),
    (b"\x1b[D", b"D"),
    (b"\x1b[H", b"H"),
    (b"\x1b[F", b"F"),
];

enum Escaped {
    Draft(Draft, Option<submit::Shown>),
    // Number of pending bytes read while history owned the key.
    History(usize),
    // The timer already acted on Esc. Only a paste can reclaim it.
    ExpiredHistory,
}

#[derive(Default)]
struct Keys {
    pending: Vec<u8>,
    // History owns this prefix. Suppress it only if the page goes away.
    retired: usize,
    prefix: bool,
    paste: bool,
    // A standalone Esc cancels immediately. Only an exact continuation of
    // that same Esc into a paste opener can put this line back.
    escaped: Option<Escaped>,
    // History is read-only. Consume a paste there through its closing marker,
    // even if the page goes away in the meantime.
    history_paste: bool,
}
impl Keys {
    fn draft_marker(&self, draft_open: bool) -> bool {
        let marker = if self.paste { PASTE_END } else { PASTE_START };
        (draft_open || self.history_paste || self.escaped.is_some())
            && marker.starts_with(&self.pending)
    }

    fn reattach(&mut self, draft_open: bool) {
        // A local draft outlives the transport. Keep its framing, never a
        // pending command prefix or bytes destined for the previous PTY.
        self.prefix = false;
        if !self.draft_marker(draft_open) {
            self.pending.clear();
            self.retired = 0;
        }
        self.paste &= draft_open || self.history_paste;
    }

    fn needs_timeout(&self, history: bool, draft_open: bool) -> bool {
        // A history-owned control sequence or recognized SGR report is
        // no longer an ambiguous Esc. Both are bounded to 40 bytes.
        if self.retired != 0 || (!self.paste && self.pending.starts_with(MOUSE_START)) {
            return false;
        }
        !self.pending.is_empty()
            && (!self.draft_marker(history || draft_open)
                || (self.pending == [27]
                    && !self.paste
                    && matches!(self.escaped, None | Some(Escaped::History(_)))))
    }

    fn read(&mut self, buf: &[u8], timeout: bool, input: &mut InputContext<'_>) -> Result<bool> {
        let history = input.history.visible().is_some();
        if timeout && self.draft_marker(history || input.draft.is_open()) {
            if self.pending == [27] && !self.paste {
                if history || matches!(self.escaped, Some(Escaped::History(_))) {
                    // The page may have arrived after the Esc was buffered.
                    self.escaped = Some(Escaped::ExpiredHistory);
                    if history {
                        input.history.escape = HistoryEscape::Suspended;
                    } else {
                        input.history.leave();
                    }
                } else if self.escaped.is_none()
                    && let Some(line) = input.draft.open.take()
                {
                    self.escaped = Some(Escaped::Draft(line, input.cancel_draft()));
                }
            }
            return Ok(true);
        }
        if input.history.escape == HistoryEscape::Buffered {
            // More input before the deadline can still resolve a split key.
            input.history.escape = HistoryEscape::None;
        } else if input.history.escape == HistoryEscape::Deferred {
            // The first page arrived while Esc or Esc-[ could still be a
            // mouse prefix. Only that same report can reveal the page.
            match MOUSE_START.strip_prefix(self.pending.as_slice()) {
                Some(rest) if buf.starts_with(rest) => input.history.escape = HistoryEscape::None,
                Some(rest) if rest.starts_with(buf) => {}
                _ => input.history.leave(),
            }
        }
        if let Some(escaped) = self.escaped.take() {
            let rest = &PASTE_START[self.pending.len()..];
            if buf.starts_with(rest) {
                match escaped {
                    Escaped::History(_) | Escaped::ExpiredHistory => {
                        if input.history.page.is_none() {
                            input.history.leave();
                        } else {
                            input.history.escape = HistoryEscape::None;
                        }
                        self.history_paste = true;
                    }
                    Escaped::Draft(line, outcome) => {
                        input.draft.open = Some(line);
                        // A receipt that arrived during the pause always wins.
                        if input.last_outcome.is_none() {
                            *input.last_outcome = outcome;
                        }
                    }
                }
            } else if rest.starts_with(buf) {
                self.escaped = Some(escaped);
            } else if let Escaped::History(owned) = escaped {
                if !history && !input.history.opening() {
                    // Keep the prefix intact until the decoder can tell a
                    // navigation key from a mouse report or literal input.
                    self.retired = owned;
                }
            } else {
                if matches!(escaped, Escaped::ExpiredHistory) {
                    input.history.leave();
                }
                self.pending.remove(0); // Esc already cancelled; process the rest normally.
            }
        }
        let history = input.history.visible().is_some();
        if history {
            // The original destination is still here. Decode the key just
            // as if all its bytes had arrived together.
            self.retired = 0;
        }
        let mut discard = self.history_paste;
        let mut pasting = self.paste;
        let running = self.next(buf, timeout, history, |op, bytes| {
            if op == KEY && bytes == b"paste-start" {
                pasting = true;
                discard |= history;
                if input.history.opening() {
                    input.history.leave();
                    discard = true;
                }
            }
            if pasting {
                let ignore = discard;
                if op == KEY && bytes == b"paste-end" {
                    pasting = false;
                    discard = false;
                }
                if ignore {
                    return Ok(());
                }
            } else if history {
                return input.history_key(op, bytes);
            } else if op == INPUT
                && input.history.opening()
                && let Some(before) = bytes.strip_suffix(&[27])
            {
                // A second key in the same read already disambiguated Esc.
                // Cancel the pending page, not the draft underneath it.
                input.history.leave();
                if before.is_empty() {
                    return Ok(());
                }
                return input.handle(INPUT, before);
            }
            input.handle(op, bytes)
        })?;
        self.history_paste = discard;
        // A refusal can close this page before we even see the full opener.
        let opening = input.history.opening();
        if (history || opening)
            && !self.paste
            && !self.pending.is_empty()
            && PASTE_START.starts_with(&self.pending)
        {
            self.escaped = Some(Escaped::History(self.pending.len()));
            // Retire a reply during the ambiguity, but don't cancel an
            // unanswered request if the next bytes complete a mouse report.
            if opening || self.pending == [27] && input.history.visible().is_some() {
                input.history.escape = HistoryEscape::Buffered;
            }
        } else if history && !self.paste && !self.pending.is_empty() {
            // No longer a possible paste. Finish consuming this sequence
            // locally even if a refusal closes history between reads.
            self.retired = self.pending.len();
        }
        // An incomplete key has not reached DraftState::edit yet. A FEATURES
        // reply before the next read must not send and close its destination.
        if (!self.pending.is_empty() || self.prefix) && input.draft.take_send_when_known() {
            input.draft.status_changed = true;
            input.draft.note = Some("not sent; Enter again");
        }
        Ok(running)
    }

    fn next(
        &mut self,
        buf: &[u8],
        flush: bool,
        history: bool,
        mut op: impl FnMut(u8, &[u8]) -> Result<()>,
    ) -> Result<bool> {
        self.pending.extend_from_slice(buf);
        let mut raw = vec![];
        let mut i = 0;
        while i < self.pending.len() {
            let rem = &self.pending[i..];
            let c = rem[0];
            // A command prefix must never consume the Esc of a paste opener.
            if history || c == 27 {
                self.prefix = false;
            }
            if self.prefix {
                self.prefix = false;
                i += 1;
                match c {
                    b'd' => return Ok(false),
                    b'a' => op(ACQUIRE, &[])?,
                    b'r' => op(RELEASE, &[])?,
                    b'h' => op(PAGE, &[])?,
                    // Opens a draft in the view; never sent as it is.
                    b's' => op(SUBMIT, &[])?,
                    29 => raw.push(29),
                    _ => {}
                }
                continue;
            }
            if c == 29 && !self.paste {
                if !raw.is_empty() {
                    op(INPUT, &raw)?;
                    raw.clear()
                }
                self.prefix = !history;
                i += 1;
                continue;
            }
            if !self.paste && rem.starts_with(MOUSE_START) {
                // Stop at the first non-field byte. Looking ahead for an M/m
                // can eat a new Escape and the start of a bracketed paste.
                let end = MOUSE_START.len()
                    + rem[MOUSE_START.len()..]
                        .iter()
                        .take(MOUSE_LIMIT - MOUSE_START.len())
                        .take_while(|b| b.is_ascii_digit() || **b == b';')
                        .count();
                if end == rem.len() && end < MOUSE_LIMIT && !flush {
                    break;
                }
                if end >= MOUSE_LIMIT || !matches!(rem.get(end), Some(b'M' | b'm')) {
                    i += end;
                    continue;
                }
                if i >= self.retired
                    && let Some((button, x, y)) = mouse_fields(&rem[MOUSE_START.len()..end])
                {
                    if !raw.is_empty() {
                        op(INPUT, &raw)?;
                        raw.clear()
                    }
                    let mut b = vec![button, u8::from(rem[end] == b'm')];
                    b.extend(x.to_le_bytes());
                    b.extend(y.to_le_bytes());
                    op(MOUSE, &b)?;
                }
                i += end + 1;
                continue;
            }
            if c == 27 {
                if !self.paste && rem.get(1) == Some(&27) {
                    // The first Esc is a key of its own, not the prefix
                    // of the second key (e.g. Esc followed by Delete).
                    if i >= self.retired {
                        raw.push(c);
                        op(INPUT, &raw)?;
                        raw.clear();
                    }
                    i += 1;
                    continue;
                }
                let mut matched = false;
                let mut wait = false;
                for &(seq, key) in ESCAPE_KEYS {
                    if self.paste && key != b"paste-end" {
                        continue;
                    }
                    if rem.starts_with(seq) {
                        if !raw.is_empty() {
                            op(INPUT, &raw)?;
                            raw.clear()
                        }
                        if i >= self.retired {
                            op(KEY, key)?;
                        }
                        self.paste = key == b"paste-start";
                        i += seq.len();
                        matched = true;
                        break;
                    }
                    if seq.starts_with(rem) {
                        wait = true
                    }
                }
                if matched {
                    continue;
                }
                // Keep CSI/SS3 parameters with their final byte so edit_draft
                // can skip a split Delete or function key as one sequence.
                if !self.paste && matches!(rem.get(1), Some(b'[' | b'O')) {
                    let end = 2 + rem[2..]
                        .iter()
                        .take(38)
                        .take_while(|b| (0x20..=0x3f).contains(*b))
                        .count();
                    if end == rem.len() && end < 40 && !flush {
                        break;
                    }
                    if i < self.retired {
                        i += end + usize::from(matches!(rem.get(end), Some(0x40..=0x7e)));
                        continue;
                    }
                }
                if wait && !flush {
                    break;
                }
            }
            if i >= self.retired {
                raw.push(c);
            }
            i += 1;
        }
        if !raw.is_empty() {
            op(INPUT, &raw)?
        }
        self.retired = self.retired.saturating_sub(i);
        self.pending.drain(..i);
        Ok(true)
    }
}
/// One connection to the relay: its process and the writing end of its input.
/// Dropping it kills the relay; `finish` lets it end by itself.
struct Link {
    child: Child,
    w: Option<std::process::ChildStdin>,
}
impl Link {
    fn writer(&mut self) -> &mut std::process::ChildStdin {
        self.w.as_mut().expect("a link writes until it is finished")
    }
    /// Closes the relay's input and waits for it, up to `FINISH_LIMIT`. One that does
    /// not end in time is stopped, and any control it held lapses with its lease; ssh
    /// over a slow network can take that long. The error says which of the two it was.
    fn finish(self) -> Result<()> {
        self.finish_by(Instant::now() + FINISH_LIMIT)
    }
    fn finish_by(mut self, end: Instant) -> Result<()> {
        drop(self.w.take());
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(_)) => return Err(bad("connection ended without confirmation")),
                Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(20)),
                Ok(None) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return Err(bad(
                        "the connection did not end within 3 s; stopped it without confirmation",
                    ));
                }
                Err(e) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return Err(bad(&format!(
                        "could not wait for the connection to end ({e}); stopped it without confirmation"
                    )));
                }
            }
        }
    }
}
const FINISH_LIMIT: Duration = Duration::from_secs(3);
impl Drop for Link {
    fn drop(&mut self) {
        if self.w.take().is_some() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
/// Frames from the relay, tagged with the number of the connection that read them.
type Tagged = (u64, Incoming);
/// Starts a relay and asks it to attach `handle` under `policy`. Its frames reach
/// `tx` tagged with `number`, and each one pokes `notify`.
fn link(
    alias: Option<&str>,
    handle: &str,
    policy: &str,
    number: u64,
    tx: &mpsc::SyncSender<Tagged>,
    notify: &UnixStream,
) -> Result<Link> {
    let child = start(alias, quiet(alias))?;
    listened_to(link_child(child, handle, policy, number, tx, notify)?)
}

/// A relay that knows this holds back what goes too far beyond what the viewer has seen.
fn listened_to(mut link: Link) -> Result<Link> {
    // Right behind the attachment, not after the first screen: what a busy terminal wrote
    // meanwhile would be on its way already. If it cannot be sent, reading says why.
    let _ = send(link.writer(), RENEW, ASK_SEEN, &[]);
    Ok(link)
}

fn link_child(
    mut child: Child,
    handle: &str,
    policy: &str,
    number: u64,
    tx: &mpsc::SyncSender<Tagged>,
    notify: &UnixStream,
) -> Result<Link> {
    let mut reader = child.stdout.take().expect("piped output");
    let mut link = Link {
        w: child.stdin.take(),
        child,
    };
    let (tx, mut notify) = (tx.clone(), notify.try_clone()?);
    send(
        link.writer(),
        CAPS,
        wire::LARGE,
        &serde_json::to_vec(&["attach", handle, policy])?,
    )?;
    thread::spawn(move || {
        loop {
            let r = super::protocol::read(&mut reader);
            let done = r.is_err();
            if tx.send((number, r)).is_err() || notify.write_all(&[1]).is_err() || done {
                break;
            }
        }
    });
    Ok(link)
}
/// Where the attached view's connection stands.
#[derive(Clone, Copy)]
enum Phase {
    Live,
    /// Reattaching after a loss: waiting for the profile, then for a whole screen.
    Reattaching {
        since: Instant,
        profile: bool,
        delay: Duration,
    },
    /// Lost; the next attempt is at `at`.
    Waiting {
        at: Instant,
        delay: Duration,
    },
}

impl Phase {
    fn is_live(self) -> bool {
        matches!(self, Self::Live)
    }

    /// The delay to use when a waiting connection is due to be retried.
    fn due(self, now: Instant) -> Option<Duration> {
        match self {
            Self::Waiting { at, delay } if now >= at => Some(delay),
            _ => None,
        }
    }

    fn timed_out(self, now: Instant) -> bool {
        matches!(self, Self::Reattaching { since, .. } if now.saturating_duration_since(since) > REATTACH_LIMIT)
    }

    fn retry_delay(self) -> Duration {
        match self {
            Self::Reattaching { delay, .. } => (delay * 2).min(LAST_RETRY),
            _ => FIRST_RETRY,
        }
    }

    fn schedule_retry(&mut self, now: Instant) {
        let delay = self.retry_delay();
        *self = Self::Waiting {
            at: now + delay,
            delay,
        };
    }

    /// Classify a frame before the session sees it. `Ready` means the caller may
    /// install a fresh attachment and apply the whole screen; it does not change the
    /// phase until that screen has been accepted.
    fn frame(&mut self, kind: u8, payload: &[u8]) -> PhaseFrame {
        match self {
            Self::Reattaching { profile, .. }
                if !*profile && kind == CAPS && payload == PROFILE =>
            {
                *profile = true;
                PhaseFrame::Profile
            }
            Self::Reattaching { profile: true, .. } if kind == ROWS => PhaseFrame::Ready,
            Self::Reattaching { .. } => PhaseFrame::Refused(match kind {
                ERR => clean(payload),
                CAPS => "incompatible attachment profile".into(),
                _ => "its answer was not a screen".into(),
            }),
            Self::Waiting { .. } => PhaseFrame::Wait,
            Self::Live => PhaseFrame::Live,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PhaseFrame {
    Live,
    Wait,
    Profile,
    Ready,
    Refused(String),
}

const FIRST_RETRY: Duration = Duration::from_secs(1);
/// A host that has not said within this whether it confirms sends is said not to have.
const FEATURES_LIMIT: Duration = Duration::from_secs(5);
const LAST_RETRY: Duration = Duration::from_secs(10);
/// A reattachment that has not shown a screen by then counts as lost.
const REATTACH_LIMIT: Duration = Duration::from_secs(15);
/// Ends the attached view. A live relay goes back to the caller, to be asked to end
/// once the view has given the terminal back and stopped reading its frames: waiting
/// for it here, with frames left unread, could block both. One still reattaching is
/// stopped, and leaving while cut off says the outcome is unknown, as before.
fn done(link: Option<Link>, phase: Phase) -> Result<Option<Link>> {
    match phase {
        Phase::Live => Ok(link),
        _ => Err(bad(
            "detached while disconnected; execution outcome unknown",
        )),
    }
}
/// The status line while a draft is open: its end stays visible, control characters
/// show as `·`, and it says whether Enter can send it now.
fn draft_line(draft: &[u8], live: bool, note: Option<&str>, cols: u16) -> String {
    let text: Vec<char> = String::from_utf8_lossy(draft)
        .chars()
        .map(|c| if c.is_control() { '·' } else { c })
        .collect();
    let head = if live { "Send: " } else { "Send (offline): " };
    let width = |s: &str| s.chars().map(columns).sum::<usize>();
    let line = usize::from(cols).saturating_sub(1);
    // The note is cut before the draft gets fewer than DRAFT_MIN columns: what is
    // typed always shows. The draft keeps its end.
    let note_room = line.saturating_sub(width(head) + "_  ()".len() + DRAFT_MIN);
    let tail = format!(
        "_  ({})",
        fit(note.unwrap_or("Enter sends, Esc cancels"), note_room)
    );
    let room = line.saturating_sub(width(head) + width(&tail));
    let mut shown = Vec::new();
    let mut used = 0;
    for &c in text.iter().rev() {
        used += columns(c);
        if used > room {
            break;
        }
        shown.push(c);
    }
    let shown: String = shown.into_iter().rev().collect();
    format!("{head}{shown}{tail}")
}
/// Columns the draft keeps on its line, whatever the note.
const DRAFT_MIN: usize = 8;
/// A send's outcome as a draft's note: short, so the draft beside it shows. The status
/// line, outside a draft, gives it in full.
fn send_short(shown: &submit::Shown) -> String {
    use submit::Shown::*;
    match shown {
        Repeated(earlier) => match **earlier {
            Partly { written, of, .. } => format!("earlier: partly written, {written} of {of}"),
            MayHaveBeenSent { .. } => "earlier: may have been sent".into(),
            Duplicate { .. } => "last: earlier outcome unknown".into(),
            _ => "last: earlier receipt, not resent".into(),
        },
        Draft => "last: nothing sent".into(),
        Sending => "last: awaiting its receipt".into(),
        Written { bytes } => format!("last: written, {bytes} bytes"),
        Partly { written, of, .. } => format!("last: partly written, {written} of {of}"),
        Refused { .. } => "last: refused, not written".into(),
        Busy { .. } => "last: busy, not written".into(),
        Duplicate { .. } => "last: duplicate, not written".into(),
        MayHaveBeenSent { .. } => "last: may have been sent".into(),
    }
}
/// Submits a draft once, followed by a carriage return, on `link`: `Ok(())` once sent,
/// or why the core would not, for a note beside the draft. An empty draft is nothing to
/// send.
fn submit_draft(
    session: &mut Session,
    link: &mut Link,
    draft: &[u8],
    write_failed: &mut bool,
) -> Result<std::result::Result<(), submit::Blocked>> {
    let id = u64::from_le_bytes(io::random::<8>()?);
    // An empty draft sends nothing, not a bare carriage return. The core still answers
    // in its order: a host that has not said about receipts first, then "nothing".
    let text = if draft.is_empty() {
        Vec::new()
    } else {
        [draft, b"\r"].concat()
    };
    Ok(match session.intent(Intent::Submit { id, text: &text }) {
        Ok((kind, data)) => {
            *write_failed = send(link.writer(), kind, 0, &data).is_err();
            Ok(())
        }
        Err(why) => Err(why),
    })
}
/// The note beside a draft: while an Enter waits for the host's answer about
/// receipts, that wait; otherwise the stored note. Derived, so it never outlives it.
fn held_note(held: bool, note: Option<&'static str>) -> Option<&'static str> {
    if held {
        Some("asking about receipts; sends when answered")
    } else {
        note
    }
}
/// Why Enter did not send, short enough to sit beside the draft.
fn refusal_short(why: submit::Blocked) -> &'static str {
    use submit::Blocked::*;
    match why {
        Unsupported => "host cannot confirm sends",
        Outstanding => "last send awaits its receipt",
        Empty => "nothing to send",
        TooLong => "at most 8,184 bytes",
        InvalidText(_) => "UTF-8 text, no control keys",
        AwaitingFeatures => "waiting for receipts",
        Closed | Ended => why.detail(),
    }
}
/// How many terminal columns a character takes: two for wide East Asian text and
/// emoji, none for combining marks and zero-width characters, one otherwise. Close
/// enough for a status line; the screen itself takes widths from the host.
fn columns(c: char) -> usize {
    match c as u32 {
        0x0300..=0x036f
        | 0x1ab0..=0x1aff
        | 0x1dc0..=0x1dff
        | 0x200b..=0x200f
        | 0x20d0..=0x20ff
        | 0xfe00..=0xfe0f
        | 0xfe20..=0xfe2f => 0,
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0xa000..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}
/// `s` cut to at most `cols` terminal columns.
fn fit(s: &str, cols: usize) -> String {
    let mut used = 0;
    s.chars()
        .take_while(|&c| {
            used += columns(c);
            used <= cols
        })
        .collect()
}
/// What the status line says about the last submission, in words that never claim
/// more than its receipt. The host's reasons arrive without control characters.
fn send_said(shown: &submit::Shown) -> String {
    use submit::Shown::*;
    let why = |w: &str| clean(w.as_bytes());
    match shown {
        Repeated(earlier) if matches!(**earlier, Duplicate { .. }) => {
            "Duplicate, not sent again; earlier outcome unavailable".into()
        }
        Repeated(earlier) => format!("Earlier receipt, not sent again: {}", send_said(earlier)),
        Draft => "Nothing sent".into(),
        Sending => "Sending".into(),
        Written { bytes } => format!("Sent: written, {bytes} bytes"),
        Partly {
            written,
            of,
            why: w,
        } => {
            format!(
                "Partly written, {written} of {of} bytes; not resent: {}",
                why(w)
            )
        }
        Refused { why: w } => format!("Not sent, refused: {}", why(w)),
        Busy { why: w } => format!("Not sent, busy: {}", why(w)),
        Duplicate { why: w } => format!("Not sent, duplicate: {}", why(w)),
        MayHaveBeenSent { why: w } => format!("May have been sent; not resent: {}", why(w)),
    }
}
/// The status line outside a draft: the role, then the last send's outcome or the keys
/// this attachment can use. One attached with `--observe` can never take control, so
/// it is offered neither control nor sending.
fn status_of(role: &str, last: Option<&submit::Shown>, can_control: bool) -> String {
    let keys = if can_control {
        "Ctrl-] d detach, a control, r release, s send, h history"
    } else {
        "Ctrl-] d detach, h history"
    };
    match last {
        Some(shown) => format!("{role}  |  {}", send_said(shown)),
        None => format!("{role}  |  {keys}"),
    }
}
/// One key typed into an open draft: what it does to the draft.
#[derive(Debug, PartialEq)]
enum Edit {
    Keep,
    Send,
    Cancel,
}
/// A paste arriving in a draft: whether one is under way, and whether its last byte
/// was a CR, so that a CR LF split across two reads is still one line break.
#[derive(Debug, Default)]
struct Paste {
    on: bool,
    after_cr: bool,
}
/// Applies typed bytes to a draft. Inside a paste, a line break stays in the draft
/// (a CR LF is one) and every other control character, DEL included, is dropped: a
/// paste never sends, cancels or deletes. Outside one, Enter sends; Esc alone or
/// Ctrl-C cancels; an escape sequence typed as part of a line (Delete, a function key,
/// Alt with a key) is skipped; Backspace removes a character; Ctrl-U clears; other
/// control characters are ignored.
fn edit_draft(draft: &mut Vec<u8>, bytes: &[u8], paste: &mut Paste) -> Edit {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        if paste.on {
            let after_cr = std::mem::replace(&mut paste.after_cr, b == b'\r');
            match b {
                b'\r' => draft.push(b'\n'),
                b'\n' if after_cr => {}
                b'\n' | b'\t' => draft.push(b),
                b if b < 0x20 || b == 0x7f => {}
                b => draft.push(b),
            }
            continue;
        }
        match b {
            b'\t' => draft.push(b),
            0x1b => match bytes.get(i) {
                Some(b'[' | b'O') => {
                    // Parameters and intermediates, up to and including the final byte.
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    i += 1;
                }
                Some(_) => i += 1,
                None => return Edit::Cancel,
            },
            0x03 => return Edit::Cancel,
            b'\r' | b'\n' => return Edit::Send,
            0x7f | 0x08 => {
                // Remove one character: its continuation bytes, then its first byte.
                while draft.last().is_some_and(|c| c & 0xc0 == 0x80) {
                    draft.pop();
                }
                draft.pop();
            }
            0x15 => draft.clear(),
            b if b < 0x20 => {}
            b => draft.push(b),
        }
    }
    Edit::Keep
}

/// The editable line and the state that belongs to it. Keeping these fields together
/// prevents a paste or a deferred Enter from outliving the draft that created it.
#[derive(Default)]
struct Draft {
    bytes: Vec<u8>,
    paste: Paste,
}

#[derive(Default)]
struct DraftState {
    open: Option<Draft>,
    send_when_known: bool,
    send_now: bool,
    note: Option<&'static str>,
    status_changed: bool,
}

impl DraftState {
    fn is_open(&self) -> bool {
        self.open.is_some()
    }

    fn bytes(&self) -> Option<&[u8]> {
        self.open.as_ref().map(|draft| draft.bytes.as_slice())
    }

    fn begin(&mut self) {
        if self.open.is_none() {
            self.open = Some(Draft::default());
            self.note = None;
            self.status_changed = true;
        }
    }

    /// Apply one decoded key to the open draft. `None` means a paste marker or an
    /// operation which does not edit text; every key still withdraws a deferred Enter.
    fn edit(&mut self, op: u8, bytes: &[u8]) -> Option<Edit> {
        self.open.as_ref()?;
        self.status_changed = true;
        self.send_when_known = false;
        let draft = self.open.as_mut().unwrap();
        match (op, bytes) {
            (KEY, b"paste-start") => {
                draft.paste = Paste {
                    on: true,
                    after_cr: false,
                };
                None
            }
            (KEY, b"paste-end") => {
                draft.paste = Paste::default();
                None
            }
            (INPUT, _) => Some(edit_draft(&mut draft.bytes, bytes, &mut draft.paste)),
            _ => None,
        }
    }

    fn cancel(&mut self) {
        self.open = None;
        self.note = None;
    }

    fn sent(&mut self) {
        self.open = None;
        self.note = None;
    }

    fn take_send_when_known(&mut self) -> bool {
        std::mem::take(&mut self.send_when_known)
    }

    fn take_send_now(&mut self) -> bool {
        std::mem::take(&mut self.send_now)
    }

    fn take_status_changed(&mut self) -> bool {
        std::mem::take(&mut self.status_changed)
    }

    fn status(&self, live: bool, cols: u16, last: Option<&submit::Shown>) -> Option<String> {
        self.open.as_ref().map(|draft| {
            let note = held_note(self.send_when_known, self.note)
                .map(String::from)
                .or_else(|| last.map(send_short));
            draft_line(&draft.bytes, live, note.as_deref(), cols)
        })
    }
}

/// Submit the open line once and clear it only after the core accepts the request.
/// Both the immediate Enter path and the deferred features path use this cleanup.
fn submit_open_draft(
    draft: &mut DraftState,
    session: &mut Session,
    link: &mut Link,
    write_failed: &mut bool,
) -> Result<std::result::Result<submit::Shown, submit::Blocked>> {
    let result = {
        let bytes = draft
            .bytes()
            .ok_or_else(|| bad("draft closed while submitting"))?;
        submit_draft(session, link, bytes, write_failed)?
    };
    match result {
        Ok(()) => {
            let shown = session.composer.shown().clone();
            draft.sent();
            Ok(Ok(shown))
        }
        Err(why) => Ok(Err(why)),
    }
}

/// A wake-up from the relay is not a keystroke. A timeout lets Keys
/// finish an escape sequence. EOF alone asks to detach.
fn terminal_input(
    stdin: &mut (impl Read + std::os::fd::AsRawFd),
    wake: &mut UnixStream,
    ended: bool,
    deadline: Option<Instant>,
    bytes: &mut [u8],
) -> Result<Option<(usize, bool)>> {
    use std::os::fd::AsRawFd;
    let mut f = [
        libc::pollfd {
            fd: stdin.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: if ended { -1 } else { wake.as_raw_fd() },
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    // Output may keep wake readable indefinitely. Measure from the last
    // keyboard read, not the most recent trip through the relay loop.
    let wait = deadline.map_or(250, |at| {
        at.saturating_duration_since(Instant::now())
            .as_nanos()
            .div_ceil(1_000_000)
            .min(250) as i32
    });
    let rc = unsafe { libc::poll(f.as_mut_ptr(), 2, wait) };
    if rc < 0 {
        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            return Ok(Some((0, false)));
        }
        return Err(std::io::Error::last_os_error());
    }

    if f[1].revents != 0 {
        let mut b = [0; 128];
        let _ = wake.read(&mut b);
    }
    let n = if f[0].revents != 0 {
        let n = stdin.read(bytes)?;
        if n == 0 {
            return Ok(None);
        }
        n
    } else {
        0
    };

    Ok(Some((
        n,
        n == 0 && deadline.is_some_and(|at| Instant::now() >= at),
    )))
}

type CliHistoryPage = (u32, u64, Vec<String>);
// A lone Esc retires incoming page replies immediately. Keep showing
// the current page until the key deadline, then hide it until we know
// whether this was the start of a delayed paste.
#[derive(Default, PartialEq)]
enum HistoryEscape {
    #[default]
    None,
    Buffered,
    Deferred,
    Suspended,
}

#[derive(Default)]
struct CliHistory {
    page: Option<CliHistoryPage>,
    escape: HistoryEscape,
    target: Option<(u32, u64)>,
    // The CLI's short PAGE requests are answered in order. A refresh
    // already on the wire can arrive after q and another Ctrl-] h.
    pending: usize,
}
impl CliHistory {
    fn opening(&self) -> bool {
        self.page.is_none() && self.target.is_some()
    }

    fn visible(&self) -> Option<&CliHistoryPage> {
        self.page
            .as_ref()
            .filter(|_| matches!(self.escape, HistoryEscape::None | HistoryEscape::Buffered))
    }

    fn completes_target(&mut self) -> bool {
        if self.pending == 0 {
            return false;
        }
        self.pending -= 1;
        self.pending == 0 && self.target.is_some()
    }

    fn refuse(&mut self) -> bool {
        if !self.completes_target() {
            return false;
        }
        let show_error = self.escape == HistoryEscape::None;
        self.leave();
        show_error
    }

    fn navigate(&mut self, bytes: &[u8], limit: u16, last: u32) -> Option<(u32, u64)> {
        self.visible()?;
        let (mut start, mut cut) = self.target?;
        let mut request = false;
        for key in bytes {
            match key {
                b'q' | 27 => {
                    self.leave();
                    return None;
                }
                b'[' => start = start.saturating_sub(limit as u32),
                b']' => start = start.saturating_add(limit as u32).min(last),
                b'R' => {
                    start = last;
                    cut = u64::MAX;
                }
                _ => continue,
            }
            request = true;
        }
        if request {
            self.request(start, cut);
            return Some((start, cut));
        }
        None
    }

    fn request(&mut self, start: u32, cut: u64) {
        self.pending += 1;
        self.target = Some((start, cut));
    }

    fn receive(&mut self, data: &[u8]) -> Result<bool> {
        if !self.completes_target() {
            return Ok(false);
        }
        if self.escape == HistoryEscape::Buffered && self.page.is_none() {
            self.escape = HistoryEscape::Deferred;
        } else if self.escape != HistoryEscape::None {
            // A split arrow or paste resumes at the page we actually showed.
            self.target = self.page.as_ref().map(|p| (p.0, p.1));
            return Ok(false);
        }
        let page = read_page(data)?;
        self.target = Some((page.0, page.1));
        self.page = Some(page);
        Ok(self.visible().is_some())
    }

    fn leave(&mut self) {
        self.page = None;
        self.escape = HistoryEscape::None;
        self.target = None;
    }
}
fn read_page(p: &[u8]) -> Result<CliHistoryPage> {
    let v: serde_json::Value = serde_json::from_slice(p)?;
    let lines: Vec<String> = serde_json::from_value(v["lines"].clone())?;
    if lines.len() > 64 || lines.iter().any(|l| l.chars().any(char::is_control)) {
        return Err(bad("invalid history text"));
    }
    Ok((
        v["start"].as_u64().ok_or_else(|| bad("page start"))? as u32,
        v["sequence"].as_u64().ok_or_else(|| bad("page cut"))?,
        lines,
    ))
}
fn paint_history(start: u32, lines: &[String], geo: (u16, u16)) -> Result<()> {
    let mut out = std::io::stdout().lock();
    write!(out, "\x1b[?25l\x1b[0m\x1b[2J")?;
    for (y, line) in lines
        .iter()
        .take(geo.1.saturating_sub(1) as usize)
        .enumerate()
    {
        write!(
            out,
            "\x1b[{};1H{}",
            y + 1,
            line.chars().take(geo.0 as usize).collect::<String>()
        )?
    }
    write!(
        out,
        "\x1b[{};1HHistory from row {start} | [ older ] newer, R refresh, q live",
        geo.1
    )?;
    out.flush()
}
fn final_notice(shown: &submit::Shown, keys_unconfirmed: bool) -> String {
    use submit::Shown::*;
    let mut line = String::from("Terminal stream ended");
    if keys_unconfirmed {
        line.push_str("; last keys unconfirmed");
    }
    match shown {
        Draft => {}
        Sending => line.push_str(" | Awaiting receipt"),
        other => {
            line.push_str(" | ");
            line.push_str(&send_said(other));
        }
    }
    line.push_str(" | Ctrl-] d detach");
    line
}
fn unresolved(shown: &submit::Shown) -> bool {
    use submit::Shown::*;
    match shown {
        Partly { .. } | MayHaveBeenSent { .. } => true,
        Repeated(earlier) => unresolved(earlier),
        _ => false,
    }
}
fn command_notice(p: &[u8], last: Option<&submit::Shown>) -> String {
    match last {
        Some(shown) if unresolved(shown) => {
            format!("{} | {}", send_short(shown), clean(p))
        }
        _ => clean(p),
    }
}

fn lost_notice(
    refusal: Option<&str>,
    keys_unconfirmed: bool,
    last: Option<&submit::Shown>,
) -> String {
    use submit::Shown::*;
    match last {
        Some(MayHaveBeenSent { .. }) =>
            "Connection lost, reconnecting; your send may have been sent, not resent | Ctrl-] d detach".into(),
        Some(shown @ Partly { .. }) => format!("{} | reconnecting | Ctrl-] d detach", send_said(shown)),
        Some(shown) if unresolved(shown) => format!("{} | reconnecting | Ctrl-] d detach", send_short(shown)),
        _ if let Some(why) = refusal => format!(
            "Reattaching refused{}, retrying: {why} | Ctrl-] d detach",
            if keys_unconfirmed { " (last keys unconfirmed)" } else { "" }
        ),
        _ if keys_unconfirmed => "Connection lost, reconnecting; last keys may not have arrived | Ctrl-] d detach".into(),
        _ => "Connection lost, reconnecting | Ctrl-] d detach".into()
    }
}

// Opt in only for this CLI. Older relays ignore the FEATURES sequence.
// Neither tag conveys a lease decision; Busy and Lost keep their own tags.
const ASK_CLI_REFUSALS: u64 = 2;
const PAGE_REFUSAL: &[u8] = b"\x1f\x03";
const OTHER_REFUSAL: &[u8] = b"\x1f\x04";

fn probe_features(link: &mut Link, session: &mut Session) -> Result<()> {
    session.asking_features();
    send(link.writer(), FEATURES, ASK_CLI_REFUSALS, REPEAT_TOTAL_V1)
}

/// State needed to apply one decoded key. The interactive loop keeps the connection
/// and painting orchestration; this context keeps key handling out of that loop.
struct InputContext<'a> {
    history: &'a mut CliHistory,
    session: &'a mut Session,
    link: &'a mut Option<Link>,
    draft: &'a mut DraftState,
    last_outcome: &'a mut Option<submit::Shown>,
    role: &'a mut String,
    notice: &'a mut String,
    write_failed: &'a mut bool,
    keys_unconfirmed: &'a mut bool,
    live: bool,
    can_control: bool,
    ended: bool,
    features_asked: Instant,
    last: u32,
    limit: u16,
}

impl InputContext<'_> {
    fn history_key(&mut self, op: u8, bytes: &[u8]) -> Result<()> {
        if op == INPUT
            && let Some((start, cut)) = self.history.navigate(bytes, self.limit, self.last)
            && let Some(l) = self.link.as_mut()
        {
            *self.write_failed |= page_request(l.writer(), start, self.limit, cut).is_err();
        }
        Ok(())
    }

    fn handle(&mut self, op: u8, b: &[u8]) -> Result<()> {
        if op == SUBMIT {
            self.handle_submit();
            return Ok(());
        }
        // An open draft takes every key but the Ctrl-] commands; nothing typed into
        // it reaches the terminal as typed.
        if self.draft.is_open() && !matches!(op, ACQUIRE | RELEASE | PAGE) {
            return self.handle_draft(op, b);
        }
        self.handle_live(op, b)
    }

    fn handle_submit(&mut self) {
        // An attachment asked for with --observe can never send: no draft.
        if !self.can_control {
            // The role is drawn only while live: after a loss or an end, the
            // notice keeps saying so.
            if self.live && !self.ended {
                *self.notice =
                    format!("{}  |  this view only observes; it cannot send", *self.role);
                self.draft.status_changed = true;
            }
            return;
        }
        // A draft keeps showing the last send's outcome as its note, so a
        // receipt that arrives while typing is seen before the next send.
        self.draft.begin();
    }

    fn cancel_draft(&mut self) -> Option<submit::Shown> {
        self.draft.cancel();
        self.draft.send_when_known = false;
        self.draft.status_changed = true;
        // Cancelling a new draft cannot settle an older send.
        let dismissed = self
            .last_outcome
            .take_if(|s| *s != submit::Shown::Sending && !unresolved(s));
        if self.live && !self.ended {
            *self.notice = status_of(&*self.role, self.last_outcome.as_ref(), self.can_control);
        }
        dismissed
    }

    fn handle_draft(&mut self, op: u8, b: &[u8]) -> Result<()> {
        match self.draft.edit(op, b) {
            Some(Edit::Keep) => self.draft.note = None,
            Some(Edit::Cancel) => {
                self.cancel_draft();
            }
            Some(Edit::Send) => {
                let connected = self.live && !*self.write_failed && !self.ended;
                let note = if !connected {
                    Some("offline; the draft is kept")
                } else if !self.session.controls() {
                    Some("take control first: Ctrl-] a")
                } else if let Some(l) = self.link.as_mut() {
                    match submit_open_draft(
                        &mut *self.draft,
                        &mut *self.session,
                        l,
                        &mut *self.write_failed,
                    )? {
                        Ok(shown) => {
                            *self.last_outcome = Some(shown);
                            *self.notice = status_of(
                                &*self.role,
                                self.last_outcome.as_ref(),
                                self.can_control,
                            );
                            None
                        }
                        Err(submit::Blocked::AwaitingFeatures) => {
                            if self.features_asked.elapsed() > FEATURES_LIMIT {
                                Some("the host gave no receipts answer")
                            } else {
                                self.draft.send_when_known = true;
                                None
                            }
                        }
                        Err(why) => Some(refusal_short(why)),
                    }
                } else {
                    Some("offline; the draft is kept")
                };
                self.draft.note = note;
            }
            None => {}
        }
        Ok(())
    }

    fn handle_live(&mut self, op: u8, b: &[u8]) -> Result<()> {
        // Not connected: dropped here, never kept to send later.
        let connected = self.live && !*self.write_failed;
        let Some(l) = self.link.as_mut().filter(|_| connected) else {
            return Ok(());
        };
        if op == PAGE && !self.ended {
            self.history.request(self.last, u64::MAX);
            *self.write_failed = page_request(l.writer(), self.last, self.limit, u64::MAX).is_err();
            return Ok(());
        }
        if !self.ended {
            if op == ACQUIRE || op == RELEASE {
                let intent = if op == ACQUIRE {
                    Intent::Control
                } else {
                    Intent::Release
                };
                let (kind, data) = self
                    .session
                    .intent(intent)
                    .map_err(|why| bad(why.detail()))?;
                *self.write_failed = send(l.writer(), kind, 0, &data).is_err();
            } else if self.session.controls() {
                *self.write_failed = send(l.writer(), op, 0, b).is_err();
                *self.keys_unconfirmed |= *self.write_failed;
            }
        }
        Ok(())
    }
}

/// The attached view. After a lost connection it reattaches on its own, always as an
/// observer, keeping the last screen until a whole new one arrives; what was typed
/// meanwhile is dropped, never sent later. A refusal is shown and retried, since a
/// busy owner refuses for a moment; the fenced handle never reaches another terminal.
/// An end from the host or a detach stops it. Returns the live relay, if any, for the
/// caller to finish.
///
/// Ctrl-] s opens a draft on the status line, edited here and never sent as typed.
/// Enter submits it once with a receipt, if this view holds control; the receipt, or
/// "may have been sent" when the connection goes first, is what the view then says.
/// Nothing is resent, after a reconnect either.
fn interactive(alias: Option<&str>, handle: &str, policy: &str) -> Result<Option<Link>> {
    // An attachment asked for with `--observe` can never take control.
    let can_control = policy != "observe";
    let again = if policy == "observe" {
        "observe"
    } else {
        "interactive"
    };
    let (tx, rx) = mpsc::sync_channel::<Tagged>(8);
    let (notify, mut wake) = UnixStream::pair()?;
    let mut initial = self::link(alias, handle, policy, 0, &tx, &notify)?;
    let first = || -> Result<(u8, u64, Vec<u8>)> {
        rx.recv()
            .map_err(|_| bad("disconnected; execution outcome unknown"))?
            .1
    };
    let (k, _, b) = first()?;
    if k != CAPS || b != PROFILE {
        return Err(if k == ERR {
            bad(&clean(&b))
        } else {
            bad("incompatible attachment profile")
        });
    }
    let (k, seq, p) = first()?;
    if k != ROWS {
        return Err(bad("missing initial viewport"));
    }
    let mut session = Session::default();
    let mut attachment = session.attach();
    session.frame(attachment, CAPS, 0, &b);
    if let Event::Lost(_, why) = session.frame(attachment, k, seq, &p) {
        return Err(bad(&clean(why.as_bytes())));
    }
    wake.set_nonblocking(true)?;
    let _signals = signals::Guard::install()?;
    let _tty = Tty::new()?;
    {
        let mut out = std::io::stdout().lock();
        out.write_all(b"\x1b[?1049h\x1b[?2004h")?;
        out.flush()?;
    }
    let mut number = 0u64;
    let mut phase = Phase::Live;
    let mut reconnected = false;
    // Keys typed in control may not have arrived before a loss; said until control returns.
    let mut keys_unconfirmed = false;
    let mut geo = geometry();

    let mut notice = "Connecting".to_owned();
    let mut history = CliHistory::default();
    let mut history_painted = false;
    let mut keys = Keys::default();
    let mut last_key_at = Instant::now();
    let mut heartbeat = Instant::now();
    let mut ended = false;
    let mut features_asked = Instant::now();
    let mut write_failed = probe_features(&mut initial, &mut session).is_err();
    let mut link = Some(initial);
    let mut mouse_mode = 0u16;
    // The draft owns its paste state, deferred Enter and status invalidation. The
    // last receipt remains separate: it is evidence about the terminal, not editor state.
    let mut draft = DraftState::default();
    let mut last_outcome: Option<submit::Shown> = None;
    let mut role = String::new();
    paint(
        &Default::default(),
        session.replica.grid(),
        &notice,
        geo,
        true,
    )?;
    loop {
        if signals::STOP.load(std::sync::atomic::Ordering::Relaxed) {
            return done(link, phase);
        }
        let mut old = None;
        // A draft or a send's outcome changed with the last keys: draw the status line.
        let mut redraw = draft.take_status_changed();
        let mut new_page = false;
        if let Some(delay) = phase.due(Instant::now()) {
            number += 1;
            match self::link(alias, handle, again, number, &tx, &notify) {
                Ok(l) => {
                    link = Some(l);
                    phase = Phase::Reattaching {
                        since: Instant::now(),
                        profile: false,
                        delay,
                    };
                }
                Err(_) => {
                    let delay = (delay * 2).min(LAST_RETRY);
                    phase = Phase::Waiting {
                        at: Instant::now() + delay,
                        delay,
                    };
                }
            }
        }
        let was_ended = ended;
        let had_control = session.controls();
        let mut lost = phase.timed_out(Instant::now());
        // The host's reason when it refused a reattachment; shown while retrying.
        let mut refusal = None;
        let finished = ended && session.composer.shown() != &submit::Shown::Sending;
        for _ in 0..if finished || lost { 0 } else { 8 } {
            let (from, msg) = match rx.try_recv() {
                Ok(m) => m,
                Err(_) => break,
            };
            // Anything a superseded connection still delivers is stale.
            if from != number || link.is_none() {
                continue;
            }
            let Ok((k, n, p)) = msg else {
                lost = true;
                break;
            };
            // The final screen is immutable. Only the matching receipt or
            // actual EOF can settle the send. Keep polling the keyboard too.
            if ended {
                if k == RECEIPT && session.frame(attachment, k, n, &p) == Event::Receipt {
                    redraw = true;
                    break;
                }
                continue;
            }
            match phase.frame(k, &p) {
                PhaseFrame::Profile => continue,
                // Reattached: a whole new screen replaces the kept one. The phase
                // becomes Live only after that screen has been accepted.
                PhaseFrame::Ready => {
                    attachment = session.attach();
                    session.frame(attachment, CAPS, 0, PROFILE);
                    if let Event::Lost(_, why) = session.frame(attachment, ROWS, n, &p) {
                        refusal = Some(clean(why.as_bytes()));
                        lost = true;
                        break;
                    }
                    phase = Phase::Live;
                    reconnected = true;
                    // A new connection: ask its host about receipts again before a send.
                    features_asked = Instant::now();
                    if let Some(l) = link.as_mut() {
                        write_failed = probe_features(l, &mut session).is_err();
                    }

                    if draft.take_send_when_known() {
                        draft.note = Some("not sent; Enter again");
                    }
                    keys.reattach(draft.is_open());
                    notice = "Reattached; observing | Ctrl-] d detach".into();
                    old = Some(Default::default());
                    redraw = true;
                    continue;
                }
                PhaseFrame::Refused(why) => {
                    refusal = Some(why);
                    lost = true;
                    break;
                }
                PhaseFrame::Wait => continue,
                PhaseFrame::Live => {}
            }
            // History hides live changes. On return we repaint the whole
            // grid, so no old grid is needed for a cell-by-cell diff.
            if matches!(k, ROWS | JOINED) && history.visible().is_none() {
                old.get_or_insert_with(|| session.replica.grid().clone());
            }
            match session.frame(attachment, k, n, &p) {
                Event::Screen => redraw = true,
                Event::Role(_) => {
                    // The warning about keys stays until this view holds control again.
                    if session.controls() {
                        keys_unconfirmed = false;
                    }
                    role = format!(
                        "{}{}",
                        clean(&p),
                        match (std::mem::take(&mut reconnected), keys_unconfirmed) {
                            (true, true) => " (reconnected, last keys unconfirmed)",
                            (true, false) => " (reconnected)",
                            (false, true) => " (last keys unconfirmed)",
                            (false, false) => "",
                        }
                    );
                    notice = status_of(&role, last_outcome.as_ref(), can_control);
                    if session.controls()
                        && !write_failed
                        && let Some(l) = link.as_mut()
                    {
                        write_failed = resize(l.writer(), geo).is_err();
                    }
                    redraw = true
                }
                Event::Page => {
                    new_page |= history.receive(&p)?;
                }
                // A relay older than receipts refuses the question about them as an
                // unknown operation: Send stays off, and that is no news to show.
                Event::Legacy => {
                    if draft.take_send_when_known() {
                        draft.note = Some(refusal_short(submit::Blocked::Unsupported));
                        redraw = true;
                    }
                }
                Event::Refusal(reason) => {
                    if p.starts_with(PAGE_REFUSAL) {
                        if !history.refuse() {
                            continue;
                        }
                    } else if reason == ControlRefusal::Other && !p.starts_with(OTHER_REFUSAL) {
                        // Older relays cannot distinguish a failed short PAGE
                        // from another command. Never hide an untagged error.
                        history.refuse();
                    }
                    if reason == ControlRefusal::Lost {
                        role = "observer".into();
                        draft.send_when_known = false;
                        history.leave();
                    }
                    notice = command_notice(&p, last_outcome.as_ref());
                    old = Some(Default::default());
                    redraw = true
                }
                Event::End => {
                    ended = true;
                    break;
                }
                Event::Features => {
                    // Within the limit only: past it the Enter is withdrawn, and says so.
                    if draft.take_send_when_known() {
                        if features_asked.elapsed() <= FEATURES_LIMIT {
                            draft.send_now = true;
                        } else {
                            draft.note = Some("not sent; Enter again");
                            redraw = true;
                        }
                    }
                }
                // Only a receipt for the outstanding submission counts.
                Event::Receipt => {
                    last_outcome = Some(session.composer.shown().clone());
                    draft.note = None;
                    notice = status_of(&role, last_outcome.as_ref(), can_control);
                    redraw = true;
                }
                Event::Lost(_, why) => {
                    refusal = Some(clean(why.as_bytes()));
                    lost = true;
                    break;
                }
                Event::Ignore | Event::Profile => {}
            }
        }
        // The relay holds back what goes too far beyond what this view has.
        if !lost
            && !write_failed
            && let Some(seq) = session.seen()
            && let Some(l) = link.as_mut()
        {
            write_failed = send(l.writer(), SEEN, seq, &[]).is_err();
        }
        // The host said it confirms sends after Enter waited for it: send the draft now,
        // if this view still holds control on this connection.
        if draft.take_send_now() && !lost {
            draft.note = match link.as_mut() {
                Some(l) if draft.is_open() && session.controls() && !ended && !write_failed => {
                    match submit_open_draft(&mut draft, &mut session, l, &mut write_failed)? {
                        Ok(shown) => {
                            last_outcome = Some(shown);
                            notice = status_of(&role, last_outcome.as_ref(), can_control);
                            None
                        }
                        Err(why) => Some(refusal_short(why)),
                    }
                }
                _ => Some("not sent; Enter again"),
            };
            redraw = true;
        }
        if draft.send_when_known && features_asked.elapsed() > FEATURES_LIMIT {
            draft.send_when_known = false;
            draft.note = Some("the host gave no receipts answer");
            redraw = true;
        }
        if !ended
            && session.controls()
            && !write_failed
            && heartbeat.elapsed() >= Duration::from_secs(1)
            && let Some(l) = link.as_mut()
        {
            write_failed = send(l.writer(), RENEW, 0, &[]).is_err();
            heartbeat = Instant::now();
        }
        if write_failed && !ended && !lost {
            ended = drain_end(&rx, number, &mut session, attachment)?;
            lost = !ended;
        }
        if ended {
            if lost {
                session.lost(
                    attachment,
                    Reason::Transport,
                    "the connection ended before a receipt",
                );
                lost = false; // EOF after END never schedules reattachment.
                redraw = true;
            }
            if !was_ended {
                if draft.take_send_when_known() {
                    draft.note = Some("not sent; Enter again");
                }
                history.leave();
                old = Some(Default::default());
                redraw = true;
            }
            if matches!(last_outcome, Some(submit::Shown::Sending))
                && session.composer.shown() != &submit::Shown::Sending
            {
                last_outcome = Some(session.composer.shown().clone());
                draft.note = None;
            }
            if redraw {
                notice = final_notice(
                    last_outcome.as_ref().unwrap_or(&submit::Shown::Draft),
                    keys_unconfirmed,
                );
            }
        }
        if lost {
            // Never resend: keys typed while in control may or may not have arrived. The
            // warning outlives failed attempts, until this view holds control again.
            keys_unconfirmed |= had_control || session.controls() || write_failed;
            if draft.take_send_when_known() {
                draft.note = Some("not sent; Enter again");
            }
            // A submission without its receipt may have been sent: say so, never resend.
            let sending = matches!(last_outcome, Some(submit::Shown::Sending));
            session.lost(
                attachment,
                Reason::Transport,
                "the connection was lost before its receipt",
            );
            if sending {
                last_outcome = Some(session.composer.shown().clone());
                draft.note = None;
            }
            link = None;

            write_failed = false;
            history = CliHistory::default();
            phase.schedule_retry(Instant::now());
            notice = lost_notice(refusal.as_deref(), keys_unconfirmed, last_outcome.as_ref());
            old = Some(Default::default());
            redraw = true;
        }
        let desired = if session.controls() && !ended && history.visible().is_none() {
            session.replica.grid().meta[9]
        } else {
            0
        };
        if desired != mouse_mode {
            let mut out = std::io::stdout().lock();
            out.write_all(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l")?;
            if desired > 0 {
                write!(
                    out,
                    "\x1b[?1006h\x1b[?{}h",
                    match desired {
                        1 => 1000,
                        2 => 1002,
                        _ => 1003,
                    }
                )?;
            }
            out.flush()?;
            mouse_mode = desired;
        }
        let g = geometry();
        let changed = g != geo;
        if changed {
            geo = g;
            if session.controls()
                && let Some(l) = link.as_mut()
                && resize(l.writer(), geo).is_err()
            {
                write_failed = true;
                continue;
            }
        }
        let in_history = history.visible().is_some();
        if let Some((start, _, lines)) = history.visible() {
            if new_page || changed || !history_painted {
                paint_history(*start, lines, geo)?;
            }
        } else if redraw || changed || history_painted {
            let status = draft.status(phase.is_live() && !ended, geo.0, last_outcome.as_ref());
            let grid = session.replica.grid();
            paint(
                old.as_ref().unwrap_or(grid),
                grid,
                status.as_deref().unwrap_or(&notice),
                geo,
                changed || history_painted,
            )?;
        }
        history_painted = in_history;
        let mut bytes = [0; 4096];
        let Some((n, timeout)) = terminal_input(
            &mut std::io::stdin(),
            &mut wake,
            ended && session.composer.shown() != &submit::Shown::Sending,
            keys.needs_timeout(in_history, draft.is_open())
                .then(|| last_key_at + Duration::from_millis(18)),
            &mut bytes,
        )?
        else {
            return done(link, phase);
        };
        if n > 0 {
            last_key_at = Instant::now();
        } else if !timeout {
            continue;
        }
        let limit = geo.1.saturating_sub(1).clamp(1, 64);
        let last = (session.replica.grid().meta[8] as u32).saturating_sub(limit as u32);
        let live = phase.is_live();
        let running = {
            let mut input = InputContext {
                history: &mut history,
                session: &mut session,
                link: &mut link,
                draft: &mut draft,
                last_outcome: &mut last_outcome,
                role: &mut role,
                notice: &mut notice,
                write_failed: &mut write_failed,
                keys_unconfirmed: &mut keys_unconfirmed,
                live,
                can_control,
                ended,
                features_asked,
                last,
                limit,
            };
            keys.read(&bytes[..n], timeout, &mut input)?
        };
        if !running {
            return done(link, phase);
        }
    }
}
type Incoming = Result<(u8, u64, Vec<u8>)>;
type TimedFrame = (Instant, Incoming);
fn relay_frames(mut reader: impl Read + Send + 'static) -> mpsc::Receiver<TimedFrame> {
    let (tx, rx) = mpsc::sync_channel(64);
    thread::spawn(move || {
        loop {
            let r = super::protocol::read(&mut reader);
            let done = r.is_err();
            if tx.send((Instant::now(), r)).is_err() || done {
                break;
            }
        }
    });
    rx
}
fn refused(e: &view::Refused) -> std::io::Error {
    match e {
        view::Refused::Retired => bad("frame from a retired attachment"),
        // The reason can be the host's own text: no control characters reach the terminal.
        view::Refused::Lost(why) => bad(&format!("{}; reattach", clean(why.as_bytes()))),
    }
}
/// After our write side failed: keep applying what connection `number` already sent.
/// True on an actual end from the host; false when the connection is gone without
/// one, so the outcome is unknown.
fn drain_end(
    rx: &mpsc::Receiver<Tagged>,
    number: u64,
    session: &mut Session,
    attachment: u64,
) -> Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut ended = matches!(session.replica.status(), view::Status::Ended { .. });
    // Stop at END. The interactive loop handles any later receipt while
    // the final screen is already visible and detach remains responsive.
    while !ended {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let Ok((from, frame)) = rx.recv_timeout(remaining) else {
            break;
        };
        if from != number {
            continue;
        }
        let Ok((kind, n, payload)) = frame else { break };
        match session.frame(attachment, kind, n, &payload) {
            Event::End => ended = true,
            Event::Lost(_, why) => return Err(refused(&view::Refused::Lost(why))),
            _ => {}
        }
    }
    Ok(ended)
}
#[cfg(test)]
mod final_frames {
    use super::*;
    fn row(c: u8) -> Vec<u8> {
        vec![0, 0, 0, 1, 0, c, 0, 0]
    }
    fn live_at(seq: u64) -> (Session, u64) {
        let mut r = Session::default();
        let g = r.attach();
        assert_eq!(r.frame(g, CAPS, 0, PROFILE), Event::Profile);
        let first = wire::delta([1, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row(b'A'))]);
        assert_eq!(r.frame(g, ROWS, seq, &first), Event::Screen);
        (r, g)
    }
    #[cfg(target_os = "linux")]
    fn hosted(link: Option<Link>) -> (Hosted, impl FnMut(u8, u64, Vec<u8>)) {
        let (core, generation) = live_at(7);
        let (mut notify, wake) = UnixStream::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        let (tx, rx) = mpsc::sync_channel(8);
        let pane = Hosted {
            link,
            wake,
            rx,
            core,
            generation,
            renew: Instant::now(),
            notice: None,
            unsure: false,
            joined: false,
            taking: false,
            refusal: None,
            page: None,
            look: Looking::default(),
            signs: Default::default(),
            room: (0, 0),
        };
        let push = move |kind, seq, bytes| {
            tx.send((generation, Ok((kind, seq, bytes)))).unwrap();
            notify.write_all(&[1]).unwrap();
        };
        (pane, push)
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn moving_the_mouse_leaves_room_for_keys_when_the_relay_is_behind() {
        use std::os::fd::AsRawFd;
        let mut relay = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let w = relay.stdin.take();
        let fd = w.as_ref().unwrap().as_raw_fd();
        let size = unsafe {
            assert_ne!(libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK), -1);
            libc::fcntl(fd, libc::F_GETPIPE_SZ)
        };
        let (mut pane, mut push) = hosted(Some(Link { child: relay, w }));
        push(ACK, 0, b"controller".to_vec());
        let frame = pane.read_frame().unwrap().unwrap();
        assert!(!frame.hand && !frame.read_only, "the owner did not say it");
        let key = crate::Key {
            code: 36,
            mods: 1,
            consumed: 0,
            text: "",
            plain: 13,
            action: 1,
        };
        // It gets what it knows: nothing of a click, and Return as text.
        pane.pointer(0, false, 1, 1).unwrap();
        pane.press(&key, None).unwrap();
        assert_eq!(pane.behind(), Some(0));
        pane.press(&key, Some(crate::Plain::Text(b"\r".to_vec())))
            .unwrap();
        assert_eq!(pane.behind(), Some(17 + 1));
        let signs = br#"{"title":"","bells":0,"shape":null,"steady":true,"hand":true}"#;
        push(SIGNS, 0, signs.to_vec());
        assert!(pane.read_frame().unwrap().unwrap().hand);
        for n in 0..5000 {
            pane.pointer(35, false, 1 + n % 80, 1).unwrap();
            pane.wheel(1).unwrap();
        }
        // The longest paste, and what is typed after it. Somebody who has very many pipes
        // gets small ones, which hold half of that.
        let longest = 8192 - b"paste:".len();
        pane.paste(&vec![b'a'; longest.min(size as usize - 4096)])
            .unwrap();
        for _ in 0..8 {
            pane.press(&key, None).unwrap();
        }
        assert!(pane.controls() && pane.notice.is_none());
        pane.link.as_mut().unwrap().child.kill().unwrap();
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn a_pane_asks_an_owner_for_no_more_than_it_takes() {
        let mut relay = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut asked = relay.stdout.take().unwrap();
        let mut size = || {
            let (kind, _, b) = crate::protocol::read(&mut asked).unwrap();
            assert_eq!(kind, SIZE);
            [b[0], b[1], b[2], b[3]]
        };
        let w = relay.stdin.take();
        let (mut pane, mut push) = hosted(Some(Link { child: relay, w }));
        push(ACK, 0, b"controller".to_vec());
        pane.read_frame().unwrap();
        // Nothing is known of the owner yet.
        pane.resize(300, 90).unwrap();
        assert_eq!(size(), [160, 0, 60, 0]);
        let signs = |more: &str| {
            let now = r#"{"title":"","bells":0,"shape":null,"steady":true"#;
            format!("{now}{more}}}").into_bytes()
        };
        // An older one says that it is there, and no more.
        push(SIGNS, 0, signs(r#","hand":true"#));
        pane.read_frame().unwrap();
        pane.resize(80, 90).unwrap();
        assert_eq!(size(), [80, 0, 60, 0]);
        // This one takes more, so it is asked for the rest at once, and only once.
        for bells in [r#","large":true"#, r#","large":true,"hand":true"#] {
            push(SIGNS, 0, signs(bells));
            pane.read_frame().unwrap();
        }
        pane.resize(300, 90).unwrap();
        assert_eq!(size(), [80, 0, 90, 0]);
        assert_eq!(size(), [44, 1, 90, 0]);
        pane.link.as_mut().unwrap().child.kill().unwrap();
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn a_paste_waits_for_a_relay_that_is_behind_and_not_forever() {
        use std::os::fd::AsRawFd;
        for (relay, reads) in [
            ("sleep .1; exec cat > /dev/null", true),
            ("sleep 30", false),
        ] {
            let mut relay = Command::new("/bin/sh")
                .args(["-c", relay])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut w = relay.stdin.take();
            let fd = w.as_ref().unwrap().as_raw_fd();
            // As small as Linux makes them for somebody who has very many. No pipe is smaller
            // than a page, which can be much more. Then only so much of it is free.
            let size = unsafe {
                assert_ne!(libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK), -1);
                libc::fcntl(fd, libc::F_SETPIPE_SZ, 8192)
            };
            let taken = vec![0; usize::try_from(size).unwrap() - 8192];
            w.as_mut().unwrap().write_all(&taken).unwrap();
            let (mut pane, mut push) = hosted(Some(Link { child: relay, w }));
            push(ACK, 0, b"controller".to_vec());
            let signs = br#"{"title":"","bells":0,"shape":null,"steady":true,"hand":true}"#;
            push(SIGNS, 0, signs.to_vec());
            pane.read_frame().unwrap();
            for n in 0..100 {
                pane.pointer(35, false, 1 + n % 80, 1).unwrap();
            }
            let start = Instant::now();
            pane.paste(&[b'a'; 8192 - b"paste:".len()]).unwrap();
            assert_eq!(pane.controls(), reads);
            assert!(start.elapsed() < Duration::from_secs(2));
            pane.link.as_mut().unwrap().child.kill().unwrap();
        }
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn hosted_pane_requires_a_grant_for_live_rows_and_a_contiguous_end_for_final_rows() {
        for end in [None, Some(9), Some(10), Some(513)] {
            let (mut pane, mut push) = hosted(None);
            let final_rows = wire::delta([1, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row(b'B'))]);
            push(ROWS, 8, final_rows);
            assert!(pane.read_frame().unwrap().is_none());
            assert!(pane.text(b"untimely").is_err());
            if let Some(seq) = end {
                push(ACK, 0, b"controller".to_vec());
                push(ERR, 0, b"child ended".to_vec());
                if seq == 513 {
                    let refused = pane.read_frame().unwrap().unwrap();
                    assert!(refused.read_only && !refused.ended && refused.notice.is_some());
                    assert!(pane.text(b"\r").is_err());
                    // The viewer can ask to take over. Without that, only relay
                    // output or viewer close can wake this read-only worker.
                    use std::os::fd::AsFd;
                    let (mut viewer, mut worker) = UnixStream::pair().unwrap();
                    assert!(pane.watching());
                    viewer.write_all(&[1]).unwrap();
                    thread::scope(|scope| {
                        let (done, woke) = mpsc::channel();
                        let (waiting, fd) = (&mut pane, worker.as_fd());
                        scope.spawn(move || done.send(waiting.wait_for_activity(fd)).unwrap());
                        let activity = woke.recv_timeout(Duration::from_secs(2));
                        if activity.is_err() {
                            // Closing is the other way to wake it, so that this can fail.
                            viewer.shutdown(std::net::Shutdown::Both).unwrap();
                        }
                        assert!(activity.unwrap().unwrap());
                    });
                    worker.read_exact(&mut [0]).unwrap();
                    thread::scope(|scope| {
                        let (done, woke) = mpsc::channel();
                        let waiting = &mut pane;
                        let fd = worker.as_fd();
                        scope.spawn(move || done.send(waiting.wait_for_activity(fd)).unwrap());
                        assert!(matches!(
                            woke.recv_timeout(Duration::from_millis(30)),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        ));
                        push(
                            ROWS,
                            9,
                            wire::delta([1, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row(b'B'))]),
                        );
                        let activity = woke.recv_timeout(Duration::from_secs(2));
                        drop(viewer);
                        assert!(activity.unwrap().unwrap());
                    });
                    assert!(pane.read_frame().unwrap().unwrap().read_only);
                    assert!(!pane.wait_for_activity(worker.as_fd()).unwrap());
                    for update in 10..seq {
                        push(
                            ROWS,
                            update,
                            wire::delta([1, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row(b'B'))]),
                        );
                        assert!(pane.read_frame().unwrap().unwrap().read_only);
                    }
                }
                push(END, seq, b"PTY ended".to_vec());
            } else {
                push(ACK, 0, b"controller".to_vec());
            }
            if end == Some(10) {
                assert!(pane.read_frame().is_err());
                continue;
            }
            let frame = pane.read_frame().unwrap().unwrap();
            assert_eq!(frame.rows[0].text, "B");
            assert_eq!(frame.ended, end.is_some());
            assert_eq!(frame.read_only, end.is_some());
            assert_eq!(frame.notice.is_some(), end == Some(9));
            assert_eq!(pane.controls(), end.is_none());
            if !frame.ended {
                // A failed local write may precede the reply to a renewal.
                let _ = pane.core.intent(Intent::Release);
                pane.notice = Some("input delivery unknown".into());
                push(ACK, 0, b"observer".to_vec());
                let lost = pane.read_frame().unwrap().unwrap();
                assert!(lost.read_only);
                assert_eq!(lost.notice.as_deref(), Some("input delivery unknown"));
                drop(push);
                io::wait_for_last_close(&pane.wake);
                assert!(pane.read_frame().is_err(), "EOF is not END");
            }
        }
    }

    /// The relay's answers are pushed here. `cat` stands in for it, and keeps nothing.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_pane_that_takes_over_waits_for_its_own_answer() {
        let (core, generation) = live_at(7);
        let (mut notify, wake) = UnixStream::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        let (tx, rx) = mpsc::sync_channel(8);
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let w = child.stdin.take();
        let mut pane = Hosted {
            link: Some(Link { w, child }),
            wake,
            rx,
            core,
            generation,
            renew: Instant::now(),
            notice: None,
            unsure: false,
            joined: false,
            taking: false,
            refusal: None,
            page: None,
            look: Looking::default(),
            signs: Default::default(),
            room: (0, 0),
        };
        let mut push = |kind, bytes: &[u8]| {
            tx.send((generation, Ok((kind, 0, bytes.to_vec()))))
                .unwrap();
            notify.write_all(&[1]).unwrap();
        };
        let busy = ControlRefusal::Busy.tag("controller busy");
        let lost = ControlRefusal::Lost.tag("control expired");
        // Opened while another device has control: shown, not an error.
        push(ACK, b"observer");
        push(ERR, busy.as_bytes());
        let frame = pane.read_frame().unwrap().unwrap();
        assert!(frame.read_only && frame.refusal.is_none() && pane.watching());
        // What the relay still says of older keys is not the answer.
        pane.take_over().unwrap();
        assert!(!pane.watching());
        push(ERR, UNSENT);
        push(ERR, lost.as_bytes());
        assert!(pane.read_frame().unwrap().is_none());
        assert!(!pane.watching() && !pane.controls());
        push(ERR, b"too old");
        let frame = pane.read_frame().unwrap().unwrap();
        assert_eq!(frame.refusal.as_deref(), Some("too old"));
        assert!(frame.read_only && pane.watching());
        // Asked again, it is granted. Then lost to a key that was only partly written, which
        // leaves the relay's last role as it was, and taken once more.
        for _ in 0..2 {
            pane.take_over().unwrap();
            push(ACK, b"controller");
            assert!(!pane.read_frame().unwrap().unwrap().read_only);
            assert!(pane.controls());
            push(ERR, b"partly written");
            let frame = pane.read_frame().unwrap().unwrap();
            assert!(frame.read_only && frame.notice.is_some() && pane.watching());
            assert!(
                frame.unsure,
                "it reads as if another device had taken control"
            );
        }
        // Refused whole, because another device did take it.
        pane.take_over().unwrap();
        push(ACK, b"controller");
        assert!(!pane.read_frame().unwrap().unwrap().unsure);
        push(ACK, b"observer");
        push(ERR, lost.as_bytes());
        push(ERR, UNSENT);
        let frame = pane.read_frame().unwrap().unwrap();
        assert!(frame.read_only && !frame.unsure && pane.watching());
        pane.take_over().unwrap();
        push(ERR, b"too old");
        let frame = pane.read_frame().unwrap().unwrap();
        assert!(
            frame.refusal.is_some() && pane.watching(),
            "gave up on the terminal"
        );
        // The way to the relay breaks under a key. How much of it arrived, nobody can say.
        pane.take_over().unwrap();
        push(ACK, b"controller");
        assert!(!pane.read_frame().unwrap().unwrap().unsure);
        let relay = &mut pane.link.as_mut().unwrap().child;
        relay.kill().unwrap();
        relay.wait().unwrap();
        pane.text(b"x").unwrap();
        let frame = pane.read_frame().unwrap().unwrap();
        assert!(frame.unsure && frame.read_only && frame.notice.is_some());
    }

    #[test]
    fn a_gap_and_later_refusal_do_not_hide_an_unconfirmed_submission() {
        let (mut s, g) = live_at(7);
        s.frame(g, ACK, 0, b"controller");
        s.frame(g, FEATURES, 0, RECEIPT_V1);
        s.intent(Intent::Submit { id: 1, text: b"x" }).unwrap();
        assert!(matches!(s.frame(g, ROWS, 9, &[]), Event::Lost(..)));
        for why in ["gap", "refused"] {
            let notice = lost_notice(Some(why), true, Some(s.composer.shown()));
            assert!(notice.contains("may have been sent"), "{notice}");
            let g = s.attach();
            s.frame(g, ERR, 0, b"refused");
        }
    }
    #[test]
    fn a_refusal_shows_a_previous_uncertain_or_partial_write() {
        for shown in [
            submit::Shown::MayHaveBeenSent { why: "lost".into() },
            submit::Shown::Partly {
                written: 1,
                of: 2,
                why: "cut".into(),
            },
        ] {
            let line = command_notice(b"denied", Some(&shown));
            assert!(
                line.contains(&send_short(&shown)) && line.contains("denied"),
                "{line}"
            );
        }
    }
    #[test]
    fn only_a_pending_feature_probe_can_be_refused_as_legacy() {
        let (mut s, g) = live_at(7);
        s.frame(g, ACK, 0, b"controller");
        assert_eq!(
            s.frame(g, ERR, 0, b"resize"),
            Event::Refusal(ControlRefusal::Other)
        );
        assert!(!s.composer.features_known());
        s.asking_features();
        assert_eq!(s.frame(g, FEATURES, 0, RECEIPT_V1), Event::Features);
        assert!(s.intent(Intent::Submit { id: 1, text: b"x" }).is_ok());

        let (mut s, g) = live_at(7);
        s.frame(g, ACK, 0, b"controller");
        s.asking_features();
        assert_eq!(s.frame(g, ERR, 0, b"unknown"), Event::Legacy);
        assert_eq!(
            s.frame(g, ERR, 0, b"other"),
            Event::Refusal(ControlRefusal::Other)
        );
    }
    #[test]
    fn a_reason_from_the_host_reaches_the_terminal_without_control_characters() {
        let e = refused(&view::Refused::Lost(
            "\x1b]0;owned\x07\x1b[2Jgone\u{9b}31m".into(),
        ));
        assert!(!e.to_string().chars().any(char::is_control), "{e:?}");
        assert!(e.to_string().contains("gone"), "{e}");
    }
    #[test]
    fn watch_prints_a_reason_from_the_host_without_control_characters_and_bounded() {
        let mut hostile = "\u{9b}2J\x7f\x1b]0;owned\x07gone ".to_owned();
        hostile.push_str(&"x".repeat(10_000));
        // After the first screen: the owner ends the view with this reason.
        let (mut after, g) = live_at(5);
        let _ = after.frame(g, ERR, 6, hostile.as_bytes());
        // Before any screen: the attachment is refused with it.
        let mut before = view::Replica::default();
        let g = before.attach();
        let _ = before.frame(g, ERR, 0, hostile.as_bytes());
        for (status, r) in [("last-seen", &after.replica), ("unavailable", &before)] {
            let out = watch_json(r);
            assert!(!out.chars().any(char::is_control), "{out:?}");
            let v: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["status"], status);
            let why = v["why"].as_str().unwrap();
            assert!(
                why.contains("gone") && why.chars().count() <= 256,
                "{why:?}"
            );
        }
    }
    #[test]
    fn an_earlier_receipt_does_not_confirm_a_later_failed_key_write() {
        let line = final_notice(&submit::Shown::Written { bytes: 3 }, true);
        assert!(
            line.contains("unconfirmed") && line.contains("3 bytes"),
            "{line}"
        );
    }

    #[test]
    fn historical_partial_counts_survive_a_new_draft_and_control_errors() {
        let previous = submit::Shown::Repeated(Box::new(submit::Shown::Partly {
            written: 2,
            of: 6,
            why: "stalled".into(),
        }));
        for line in [
            send_short(&previous),
            command_notice(b"denied", Some(&previous)),
            lost_notice(None, true, Some(&previous)),
        ] {
            assert!(
                line.contains("2 of 6") && line.contains("earlier"),
                "{line}"
            );
        }
    }

    #[test]
    fn end_stops_the_screen_drain_without_blocking_on_an_outstanding_receipt() {
        let (mut s, g) = live_at(7);
        s.frame(g, ACK, 0, b"controller");
        s.frame(g, FEATURES, 0, RECEIPT_V1);
        s.intent(Intent::Submit {
            id: 7,
            text: b"xyz",
        })
        .unwrap();
        let receipt = Receipt {
            id: 7,
            outcome: Outcome::Written,
            written: 3,
            total: 3,
            repeat: false,
            why: String::new(),
        }
        .encode();
        let (tx, rx) = mpsc::channel();
        tx.send((3, Ok((END, 8, vec![])))).unwrap();
        // Even a ready receipt belongs to the interactive loop after END.
        // This checks the boundary without a wall-clock deadline.
        tx.send((3, Ok((RECEIPT, 8, receipt)))).unwrap();
        assert!(drain_end(&rx, 3, &mut s, g).unwrap());
        assert_eq!(s.composer.shown(), &submit::Shown::Sending);
        let (kind, seq, bytes) = rx.try_recv().unwrap().1.unwrap();
        assert_eq!(s.frame(g, kind, seq, &bytes), Event::Receipt);
        assert_eq!(s.composer.shown(), &submit::Shown::Written { bytes: 3 });
        assert_eq!(s.replica.status(), view::Status::Ended { seq: 8 });
    }

    #[test]
    fn closed_input_keeps_final_rows_and_requires_explicit_end() {
        let (tx, rx) = mpsc::channel();
        let update = wire::delta([1, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row(b'X'))]);
        tx.send((3, Ok((ROWS, 8, update)))).unwrap();
        tx.send((3, Ok((END, 9, vec![])))).unwrap();
        drop(tx);
        let (mut r, g) = live_at(7);
        assert!(drain_end(&rx, 3, &mut r, g).unwrap());
        assert_eq!(r.replica.grid().rows, vec![row(b'X')]);
        assert_eq!(r.replica.status(), view::Status::Ended { seq: 9 });
        // No end at all: the connection is lost and the outcome stays unknown.
        let (_tx, rx) = mpsc::channel::<Tagged>();
        let (mut r, g) = live_at(7);
        drop(_tx);
        assert!(!drain_end(&rx, 3, &mut r, g).unwrap());
        assert!(matches!(r.replica.status(), view::Status::Live { seq: 7 }));
        // An end that skips a sequence is a gap, not a final screen.
        let (tx, rx) = mpsc::channel();
        tx.send((3, Ok((END, 10, vec![])))).unwrap();
        let (mut r, g) = live_at(7);
        assert!(drain_end(&rx, 3, &mut r, g).is_err());
    }
    #[test]
    fn while_draining_frames_from_a_superseded_connection_are_ignored() {
        let (tx, rx) = mpsc::channel();
        let stale = wire::delta([1, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row(b'S'))]);
        tx.send((2, Ok((ROWS, 8, stale)))).unwrap();
        tx.send((2, Ok((END, 9, vec![])))).unwrap();
        tx.send((3, Ok((END, 8, vec![])))).unwrap();
        let (mut r, g) = live_at(7);
        assert!(drain_end(&rx, 3, &mut r, g).unwrap());
        assert_eq!(r.replica.grid().rows, vec![row(b'A')]);
        assert_eq!(r.replica.status(), view::Status::Ended { seq: 8 });
    }
    #[test]
    fn while_draining_a_refused_command_is_ignored_and_an_error_from_the_owner_is_not() {
        let (tx, rx) = mpsc::channel();
        tx.send((0, Ok((ERR, 0, b"read-only: take control first".to_vec()))))
            .unwrap();
        tx.send((0, Ok((END, 8, vec![])))).unwrap();
        let (mut r, g) = live_at(7);
        assert!(drain_end(&rx, 0, &mut r, g).unwrap());
        assert_eq!(r.replica.status(), view::Status::Ended { seq: 8 });
        let (tx, rx) = mpsc::channel();
        tx.send((
            0,
            Ok((ERR, 8, b"cell outside supported projection limits".to_vec())),
        ))
        .unwrap();
        tx.send((0, Ok((END, 9, vec![])))).unwrap();
        let (mut r, g) = live_at(7);
        let e = drain_end(&rx, 0, &mut r, g).unwrap_err();
        assert!(e.to_string().contains("projection"), "{e}");
        assert!(matches!(
            r.replica.status(),
            view::Status::LastSeen { seq: 7, .. }
        ));
    }
}
#[cfg(test)]
mod relay_receipts {
    use super::*;
    fn owner(outcome: Outcome, written: u32) -> Vec<u8> {
        Receipt {
            id: 7,
            outcome,
            repeat: false,
            written,
            total: 5,
            why: String::new(),
        }
        .encode()
    }
    fn io_error() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out")
    }
    #[test]
    fn the_owners_receipt_passes_unchanged_and_everything_else_is_said_plainly() {
        // The owner's own receipt for this submission, with its sequence.
        let r = owner(Outcome::Written, 5);
        assert_eq!(
            receipt_from(7, 5, false, Ok((RECEIPT, 42, r.clone()))),
            (42, r)
        );
        let outcome = |answer| Receipt::decode(&receipt_from(7, 5, false, answer).1).unwrap();
        // The owner refused the request before taking it (a full queue, say).
        let r = outcome(Ok((
            ERR,
            3,
            b"owner busy; nothing was done; retry".to_vec(),
        )));
        assert_eq!((r.outcome, r.written), (Outcome::Refused, 0));
        // The request never left: nothing can have been written.
        let r = outcome(Err(Rpc::NotSent(io_error())));
        assert_eq!(r.outcome, Outcome::Refused);
        // It left and its answer was lost: anything may have happened.
        let r = outcome(Err(Rpc::Lost(io_error())));
        assert_eq!(r.outcome, Outcome::Unknown);
        // An answer that is not this submission's receipt proves nothing either.
        for wrong in [
            Ok((RECEIPT, 1, owner(Outcome::Written, 5)[..10].to_vec())),
            Ok((ACK, 1, b"written".to_vec())),
            Ok((RECEIPT, 1, {
                let mut r = owner(Outcome::Written, 5);
                r[0] = 8;
                r
            })),
        ] {
            assert_eq!(outcome(wrong).outcome, Outcome::Unknown);
        }
        // Whatever the relay says carries this submission's id and length.
        let r = outcome(Err(Rpc::Lost(io_error())));
        assert_eq!((r.id, r.total), (7, 5));
    }
}
#[cfg(test)]
mod session_parity {
    use super::*;
    use kajo_client_binding::{
        kajo_client_act, kajo_client_close, kajo_client_free, kajo_client_next, kajo_client_open,
    };
    use serde_json::{Value, json};
    use std::{
        ffi::{CStr, CString, c_char},
        os::fd::IntoRawFd,
    };

    fn answer(p: *mut c_char) -> Value {
        assert!(!p.is_null());
        // SAFETY: the binding owns this JSON string until the paired free.
        unsafe {
            let v = serde_json::from_slice(CStr::from_ptr(p).to_bytes()).unwrap();
            kajo_client_free(p);
            v
        }
    }

    fn ready_relay() -> (mpsc::Sender<TimedFrame>, mpsc::Receiver<TimedFrame>) {
        let (tx, rx) = mpsc::channel();
        let grid = wire::delta(
            [1, 1, 0, 0, 0, 1, 0, 0, 0, 0],
            &[(0, vec![0, 0, 0, 1, 0, b'X', 0, 0])],
        );
        for frame in [
            (CAPS, 0, PROFILE.to_vec()),
            (ROWS, 7, grid),
            (ACK, 0, b"controller".to_vec()),
            (FEATURES, 0, RECEIPT_V1.to_vec()),
        ] {
            tx.send((Instant::now(), Ok(frame))).unwrap();
        }
        (tx, rx)
    }

    #[test]
    fn a_queued_features_answer_cannot_start_a_submission_after_timeout() {
        // The entire handshake queued while this caller was suspended.
        let (_relay, rx) = ready_relay();
        let mut writer = Vec::new();
        let (composer, _, why) = submit_once(rx, &mut writer, 42, b"abc", Instant::now());
        assert!(writer.is_empty(), "sent frames after timeout: {writer:?}");
        assert_eq!(composer.shown(), &submit::Shown::Draft);
        assert!(why.unwrap().contains("timeout"));
    }

    #[test]
    fn a_pause_while_flushing_cannot_send_late_or_hide_a_timely_receipt() {
        // The reader keeps running while the submitter is descheduled.
        // Hold one flush until the deadline, with the answer already queued.
        struct Paused {
            pause_on: u8,
            relay: mpsc::Sender<TimedFrame>,
            deadline: Instant,
            sent: Vec<u8>,
        }
        impl Write for Paused {
            fn write(&mut self, data: &[u8]) -> Result<usize> {
                let (kind, _, _) = read(&mut std::io::Cursor::new(data))?;
                self.sent.push(kind);
                if kind == SUBMIT {
                    let receipt = Receipt {
                        id: 42,
                        outcome: Outcome::Written,
                        written: 3,
                        total: 3,
                        repeat: false,
                        why: String::new(),
                    };
                    self.relay
                        .send((Instant::now(), Ok((RECEIPT, 8, receipt.encode()))))
                        .unwrap();
                }
                Ok(data.len())
            }
            fn flush(&mut self) -> Result<()> {
                if self.sent.last() == Some(&self.pause_on) {
                    thread::sleep(self.deadline.saturating_duration_since(Instant::now()));
                }
                Ok(())
            }
        }
        for pause_on in [FEATURES, SUBMIT] {
            let (relay, rx) = ready_relay();
            let deadline = Instant::now() + Duration::from_millis(250);
            let mut writer = Paused {
                pause_on,
                relay,
                deadline,
                sent: vec![],
            };
            let (composer, _, _) = submit_once(rx, &mut writer, 42, b"abc", deadline);
            if pause_on == FEATURES {
                assert_eq!(writer.sent, [FEATURES]);
                assert_eq!(composer.shown(), &submit::Shown::Draft);
            } else {
                assert_eq!(writer.sent, [FEATURES, SUBMIT]);
                assert_eq!(composer.shown(), &submit::Shown::Written { bytes: 3 });
            }
        }
    }

    #[test]
    fn a_receipt_read_at_or_after_the_deadline_cannot_confirm_a_send() {
        let receipt = Receipt {
            id: 42,
            outcome: Outcome::Written,
            written: 3,
            total: 3,
            repeat: false,
            why: String::new(),
        };
        // Supply the reader's exact timestamps without racing a sleep.
        for delay in [Duration::ZERO, Duration::from_nanos(1)] {
            let (relay, rx) = ready_relay();
            let deadline = Instant::now() + Duration::from_secs(2);
            relay
                .send((deadline + delay, Ok((RECEIPT, 8, receipt.encode()))))
                .unwrap();
            let (composer, seq, _) = submit_once(rx, &mut Vec::new(), 42, b"abc", deadline);
            assert_eq!(seq, None);
            assert!(matches!(
                composer.shown(),
                submit::Shown::MayHaveBeenSent { .. }
            ));
        }
    }

    #[test]
    fn a_timeout_after_submission_is_uncertain_and_never_retried() {
        let (_relay, rx) = ready_relay();
        let mut writer = Vec::new();
        let (composer, seq, _) = submit_once(
            rx,
            &mut writer,
            42,
            b"abc",
            Instant::now() + Duration::from_millis(250),
        );
        assert_eq!(seq, None);
        assert!(
            matches!(composer.shown(), submit::Shown::MayHaveBeenSent { why } if why.contains("timeout"))
        );
        let mut frames = writer.as_slice();
        assert_eq!(read(&mut frames).unwrap().0, FEATURES);
        assert_eq!(read(&mut frames).unwrap().0, SUBMIT);
        assert!(frames.is_empty());
    }

    #[test]
    fn cli_and_binding_show_the_same_evidence_after_the_same_frames() {
        let grid = wire::delta(
            [1, 1, 0, 0, 0, 1, 0, 0, 0, 0],
            &[(0, vec![0, 0, 0, 1, 0, b'X', 0, 0])],
        );
        let start = [
            frame(CAPS, 0, PROFILE),
            frame(ROWS, 7, &grid),
            frame(ACK, 0, b"controller"),
            frame(FEATURES, 0, RECEIPT_V1),
        ]
        .concat();
        for (outcome, repeat, count, state) in [
            (Outcome::Written, false, 3, "written"),
            (Outcome::Written, true, 3, "written"),
            (Outcome::Partly, false, 2, "partly-written"),
            (Outcome::Busy, false, 0, "busy"),
            (Outcome::Refused, false, 0, "refused"),
            (Outcome::Duplicate, true, 0, "duplicate"),
            (Outcome::Unknown, false, 0, "may-have-been-sent"),
        ] {
            let receipt = Receipt {
                id: 42,
                outcome,
                repeat,
                written: count,
                total: 3,
                why: "different words".into(),
            };
            let mut end = frame(END, 8, &[]);
            // Loss after the final screen, with or without a matching receipt.
            if outcome != Outcome::Unknown {
                end.extend(frame(RECEIPT, 8, &receipt.encode()));
            }
            let mut requests = Vec::new();
            let input = std::io::Cursor::new([start.clone(), end.clone()].concat());
            let (c, seq, problem) = submit_once(
                relay_frames(input),
                &mut requests,
                42,
                b"abc",
                Instant::now() + Duration::from_secs(2),
            );
            let cli: Value =
                serde_json::from_str(&submit_json(&c, seq, problem.as_deref())).unwrap();
            assert_eq!(cli["state"], state);
            assert_eq!(cli["repeat"], repeat);
            assert_eq!(
                send_verdict(c.shown()).is_ok(),
                outcome == Outcome::Written && !repeat
            );

            let (local, mut peer) = UnixStream::pair().unwrap();
            let fd = local.into_raw_fd();
            let request =
                CString::new(json!({"read_fd":fd,"write_fd":fd,"handle":"fixture"}).to_string())
                    .unwrap();
            // SAFETY: both descriptors and a valid request are handed to the binding.
            let opened = answer(unsafe { kajo_client_open(request.as_ptr()) });
            let id = opened["session"].as_u64().unwrap();
            peer.write_all(&start).unwrap();
            let action = CString::new(r#"{"act":"submit","id":42,"text":"abc"}"#).unwrap();
            // SAFETY: valid request for this open session.
            assert_eq!(
                answer(unsafe { kajo_client_act(id, action.as_ptr()) })["ok"],
                true
            );
            peer.write_all(&end).unwrap();
            peer.shutdown(std::net::Shutdown::Write).unwrap();
            let mut final_seen = false;
            let mut received = false;
            for _ in 0..6 {
                let v = answer(kajo_client_next(id, 2000));
                match v["event"].as_str() {
                    Some("receipt") => {
                        assert!(!received);
                        received = true;
                        for key in ["state", "written", "of", "repeat", "sequence"] {
                            assert_eq!(v[key], cli[key], "{key} {v} {cli}");
                        }
                    }
                    Some("screen") if v["status"] == "ended" => final_seen = true,
                    Some("disconnected") => {
                        assert_eq!(v["retry"], "stop");
                        break;
                    }
                    Some("screen" | "role") => {}
                    _ => panic!("{v}"),
                }
            }
            kajo_client_close(id);
            assert!(final_seen && received);
        }
    }
}

#[cfg(test)]
mod send_exit {
    use super::*;
    #[test]
    fn a_missing_receipt_is_never_called_not_written() {
        use submit::Shown::*;
        assert!(send_verdict(&Written { bytes: 3 }).is_ok());
        let said = |s| send_verdict(&s).unwrap_err().to_string();
        let lost = said(MayHaveBeenSent { why: "x".into() });
        assert!(
            lost.contains("may have been sent") && !lost.contains("not written"),
            "{lost}"
        );
        assert!(
            said(Partly {
                written: 1,
                of: 3,
                why: "x".into()
            })
            .contains("partly written")
        );
        assert!(said(Refused { why: "x".into() }).contains("nothing was written"));
    }
}
#[cfg(test)]
mod relay_status {
    use super::*;
    #[test]
    fn a_grant_overtaken_by_end_cannot_announce_control_or_hide_a_receipt() {
        let out = Mutex::new(RelayOutput {
            writer: Vec::new(),
            ended: false,
            flow: Flow::default(),
        });
        emit(&out, END, 7, b"PTY ended").unwrap();
        emit(&out, ACK, 0, b"controller").unwrap();
        emit(&out, RECEIPT, 6, b"receipt").unwrap();
        let bytes = out.into_inner().unwrap().writer;
        let mut reader = bytes.as_slice();
        assert_eq!(crate::protocol::read(&mut reader).unwrap().0, END);
        assert_eq!(
            crate::protocol::read(&mut reader).unwrap(),
            (ACK, 0, b"observer".to_vec())
        );
        assert_eq!(
            crate::protocol::read(&mut reader).unwrap(),
            (RECEIPT, 6, b"receipt".to_vec())
        );
    }

    fn sent(out: &Mutex<RelayOutput<Vec<u8>>>) -> Vec<u8> {
        let mut said = std::mem::take(&mut out.lock().unwrap().writer);
        let mut kinds = vec![];
        let mut rest = said.as_mut_slice() as &[u8];
        while let Ok((kind, ..)) = crate::protocol::read(&mut rest) {
            kinds.push(kind);
        }
        kinds
    }
    fn quiet() -> Mutex<RelayOutput<Vec<u8>>> {
        Mutex::new(RelayOutput {
            writer: Vec::new(),
            ended: false,
            flow: Flow::default(),
        })
    }

    #[test]
    fn what_the_program_told_its_tab_last_comes_before_the_end() -> Result<()> {
        let out = quiet();
        let (mut owner, mut view) = UnixStream::pair()?;
        owner.write_all(&crate::frame(END, 7, b"PTY ended"))?;
        let (hears, unheard) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(50));
                emit(&out, SIGNS, 0, b"{}").unwrap();
                drop(hears);
            });
            assert!(relay_view(&mut view, &out, &unheard));
        });
        assert_eq!(sent(&out), [SIGNS, END]);
        // An owner that says no more does not keep a tab open.
        let (_hears, unheard) = mpsc::channel();
        owner.write_all(&crate::frame(END, 8, b"PTY ended"))?;
        assert!(relay_view(&mut view, &out, &unheard));
        assert_eq!(sent(&out), [END]);
        Ok(())
    }

    #[test]
    fn a_busy_owner_is_asked_again_for_what_the_program_tells_its_tab() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("kajo-signs-{}", crate::hex(&io::random::<8>()?)));
        std::fs::create_dir(&dir)?;
        let asked = std::os::unix::net::UnixListener::bind(dir.join("socket"))?;
        asked.set_nonblocking(true)?;
        for (last, told) in [
            (vec![(SIGNS, b"{}".as_slice()), (END, b"")], vec![SIGNS]),
            // One that an older Kajo started.
            (vec![(ERR, crate::UNSUPPORTED.as_bytes())], vec![]),
        ] {
            let out = quiet();
            thread::scope(|scope| {
                let relay = scope.spawn(|| relay_signs(None, &dir, [1; 16], &out));
                // It is busy, then it hangs up without a word.
                for answers in [vec![(ERR, crate::BUSY)], vec![], last] {
                    let mut owner = loop {
                        match asked.accept() {
                            Ok((owner, _)) => break owner,
                            Err(_) => assert!(!relay.is_finished(), "it does not ask again"),
                        }
                        thread::sleep(Duration::from_millis(5));
                    };
                    owner.set_nonblocking(false)?;
                    Req::read(&mut owner)?;
                    for (kind, said) in answers {
                        owner.write_all(&crate::frame(kind, 0, said))?;
                    }
                }
                relay.join().unwrap()
            })?;
            assert_eq!(sent(&out), told);
        }
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn the_relay_fails_closed_when_it_cannot_read_the_terminal_state() {
        let ended = b"incarnation=00 pid=7 seq=4 running=false eof=true clients=1".to_vec();
        let running = b"incarnation=00 pid=7 seq=4 running=true eof=false clients=1".to_vec();
        assert!(pty_ended(Ok(ended)).unwrap());
        assert!(!pty_ended(Ok(running)).unwrap());
        // Not knowing is not "still running": an end it hid could reach a client
        // after the attachment was acknowledged, and be shown as live.
        assert!(pty_ended(Err(bad("owner busy; nothing was done; retry"))).is_err());
        // Nor is a reply that does not say: a status without `eof=` is not "running".
        assert!(pty_ended(Ok(b"incarnation=00 pid=7 seq=4".to_vec())).is_err());
        assert!(pty_ended(Ok(b"eof=maybe".to_vec())).is_err());
    }
}
#[cfg(test)]
mod watching {
    use super::*;
    fn screen(c: u8) -> Vec<u8> {
        wire::delta(
            [1, 1, 0, 0, 0, 0, 0, 0, 0, 0],
            &[(0, vec![0, 0, 0, 1, 0, c, 0, 0])],
        )
    }
    /// Runs `watch` against frames the relay side writes, and fails instead of hanging.
    fn run_replica(
        target: Target,
        timeout_ms: u64,
        relay: impl FnOnce(&mut UnixStream) + Send + 'static,
    ) -> (view::Replica, bool) {
        let (mut host, client) = UnixStream::pair().unwrap();
        thread::spawn(move || relay(&mut host));
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(watch(client, target, Duration::from_millis(timeout_ms)));
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("watch did not end")
    }
    fn run(
        target: Target,
        timeout_ms: u64,
        relay: impl FnOnce(&mut UnixStream) + Send + 'static,
    ) -> (view::Status, bool) {
        let (r, reached) = run_replica(target, timeout_ms, relay);
        (r.status(), reached)
    }
    fn hello(w: &mut UnixStream) {
        send(w, CAPS, 0, PROFILE).unwrap();
    }
    #[test]
    fn a_watch_ends_when_its_first_screen_never_comes() {
        // Nothing at all, not even the profile.
        let (s, ok) = run(Target::Now, 100, |_| thread::sleep(Duration::from_secs(2)));
        assert!(
            !ok && matches!(s, view::Status::Unavailable { .. }),
            "{s:?}"
        );
        // The profile, then silence, with and without time to wait.
        for timeout in [0, 100] {
            let (s, ok) = run(Target::Now, timeout, |w| {
                hello(w);
                thread::sleep(Duration::from_secs(2))
            });
            assert!(
                !ok && matches!(s, view::Status::Unavailable { .. }),
                "{s:?}"
            );
        }
        // The profile, then the connection closes.
        let (s, ok) = run(Target::Now, 2000, hello);
        assert!(
            !ok && matches!(s, view::Status::Unavailable { .. }),
            "{s:?}"
        );
        // A refusal instead of the profile keeps its reason.
        let (s, ok) = run(Target::Now, 2000, |w| {
            send(w, ERR, 0, b"no such running terminal").unwrap()
        });
        assert!(!ok, "{s:?}");
        assert_eq!(
            s,
            view::Status::Unavailable {
                why: "no such running terminal".into()
            }
        );
    }
    #[test]
    fn a_live_screen_is_answered_once_the_relay_has_attached() {
        // The acknowledgement comes 300 ms after the screen: an answer sooner would
        // not have waited for it. A slow machine can only make this later.
        let started = Instant::now();
        let (s, ok) = run(Target::Now, 2000, |w| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            thread::sleep(Duration::from_millis(300));
            send(w, ACK, 0, b"observer").unwrap();
            thread::sleep(Duration::from_secs(2))
        });
        assert!(ok, "{s:?}");
        assert_eq!(s, view::Status::Live { seq: 7 });
        assert!(
            started.elapsed() >= Duration::from_millis(300),
            "answered early"
        );
    }
    #[test]
    fn a_stream_that_ended_before_the_attach_is_reported_as_ended() {
        // The relay delivers an end it knows of before its acknowledgement, however
        // late; the watcher waits for that order, not for a timer.
        let ended = |w: &mut UnixStream| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            thread::sleep(Duration::from_millis(150));
            send(w, END, 7, b"PTY ended").unwrap();
            send(w, ACK, 0, b"observer").unwrap();
        };
        let (s, ok) = run(Target::Now, 2000, ended);
        assert!(ok, "{s:?}");
        assert_eq!(s, view::Status::Ended { seq: 7 });
        let (s, ok) = run(Target::Sequence(7), 2000, ended);
        assert!(ok && s == view::Status::Ended { seq: 7 }, "{s:?}");
        // A later sequence will never come.
        let (s, ok) = run(Target::Sequence(8), 2000, ended);
        assert!(!ok && s == view::Status::Ended { seq: 7 }, "{s:?}");
        // An earlier one has passed, and the screen is still reported as ended.
        let (s, ok) = run(Target::Sequence(5), 2000, ended);
        assert!(!ok && s == view::Status::Ended { seq: 7 }, "{s:?}");
    }
    #[test]
    fn a_live_stream_that_started_past_the_target_is_not_reached_at_once() {
        // Answered as soon as the acknowledgement says the screen is live, not at the
        // deadline.
        let started = Instant::now();
        let (s, ok) = run(Target::Sequence(5), 3000, |w| {
            hello(w);
            send(w, ROWS, 9, &screen(b'a')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            thread::sleep(Duration::from_secs(4))
        });
        assert!(!ok && s == view::Status::Live { seq: 9 }, "{s:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "waited for the deadline"
        );
    }
    #[test]
    fn quiet_is_reached_only_after_a_whole_quiet_period() {
        // Updates every 30 ms until well past the deadline: never quiet, unless a
        // thread stalls for the whole half second.
        let (s, ok) = run(Target::Quiet(Duration::from_millis(500)), 1200, |w| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            for seq in 8..60 {
                thread::sleep(Duration::from_millis(30));
                if send(w, ROWS, seq, &screen(b'b')).is_err() {
                    return;
                }
            }
        });
        assert!(!ok, "{s:?}");
        assert!(matches!(s, view::Status::LastSeen { .. }), "{s:?}");
        // One screen, then silence.
        let (s, ok) = run(Target::Quiet(Duration::from_millis(100)), 2000, |w| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            thread::sleep(Duration::from_secs(2))
        });
        assert!(ok && s == view::Status::Live { seq: 7 }, "{s:?}");
    }
    #[test]
    fn updates_that_arrive_before_the_acknowledgement_still_reach_their_target() {
        // The relay can pass on updates before it acknowledges the attachment.
        let racing = |w: &mut UnixStream| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            send(w, ROWS, 8, &screen(b'b')).unwrap();
            send(w, ROWS, 9, &screen(b'c')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            thread::sleep(Duration::from_secs(2))
        };
        for (u, cell) in [(7, "a"), (8, "b"), (9, "c")] {
            let (r, ok) = run_replica(Target::Sequence(u), 2000, racing);
            assert!(ok, "{u}: {:?}", r.status());
            assert_eq!(r.status(), view::Status::Live { seq: u });
            // The screen printed is the one at the target, not a later one.
            assert_eq!(view::text(r.grid()), [cell], "{u}");
        }
        let (s, ok) = run(Target::Now, 2000, racing);
        assert!(ok && matches!(s, view::Status::Live { .. }), "{s:?}");
    }
    #[test]
    fn a_stream_that_ends_while_watched_reports_the_end_at_its_own_sequence() {
        let ends = |w: &mut UnixStream| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            send(w, ROWS, 8, &screen(b'b')).unwrap();
            send(w, END, 9, b"PTY ended").unwrap();
        };
        // A later attachment to the ended stream reports this end at 9 too.
        let (s, ok) = run(Target::Sequence(9), 2000, ends);
        assert!(ok && s == view::Status::Ended { seq: 9 }, "{s:?}");
        let (s, ok) = run(Target::Sequence(8), 2000, ends);
        assert!(ok && s == view::Status::Live { seq: 8 }, "{s:?}");
    }
}
fn page_request(w: &mut impl Write, start: u32, limit: u16, cut: u64) -> Result<()> {
    let mut b = cut.to_le_bytes().to_vec();
    b.extend(start.to_le_bytes());
    b.extend(limit.to_le_bytes());
    send(w, PAGE, 0, &b)
}
fn resize(w: &mut impl Write, (cols, rows): (u16, u16)) -> Result<()> {
    let mut b = cols.clamp(10, 160).to_le_bytes().to_vec();
    b.extend((rows - 1).clamp(2, 60).to_le_bytes());
    send(w, SIZE, 0, &b)
}
mod signals {
    use std::sync::atomic::{AtomicBool, Ordering};
    pub(super) static STOP: AtomicBool = AtomicBool::new(false);
    extern "C" fn note(_: i32) {
        STOP.store(true, Ordering::Relaxed);
    }
    pub(super) struct Guard(Vec<(i32, libc::sigaction)>);
    impl Guard {
        pub(super) fn install() -> std::io::Result<Self> {
            let mut saved = Self(vec![]);
            for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
                let mut a: libc::sigaction = unsafe { std::mem::zeroed() };
                a.sa_sigaction = note as *const () as usize;
                let mut old = unsafe { std::mem::zeroed() };
                if unsafe { libc::sigaction(sig, &a, &mut old) } < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                saved.0.push((sig, old));
            }
            Ok(saved)
        }
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            for (sig, old) in self.0.drain(..) {
                unsafe {
                    libc::sigaction(sig, &old, std::ptr::null_mut());
                }
            }
        }
    }
}

/// The owner and relay share a monotonic clock on the same host. A grant
/// or renewal expires five seconds after the owner accepts it, no later
/// than five seconds after we receive the ACK. A lost reply might have
/// extended the lease; a refused or unsent request never did.
fn renewed(
    answer: std::result::Result<(u8, u64, Vec<u8>), Rpc>,
    last: &mut Instant,
    now: Instant,
) -> Result<()> {
    let expired = match answer {
        Ok((ACK, _, _)) => {
            *last = now;
            return Ok(());
        }
        Ok((ERR, _, p)) if ControlRefusal::parse(&p) == ControlRefusal::Lost => true,
        Ok((ERR, _, _)) | Err(Rpc::NotSent(_)) => {
            now.duration_since(*last) >= Duration::from_millis(LEASE_MS.into())
        }
        Err(Rpc::Lost(_)) | Ok(_) => {
            *last = now;
            false
        }
    };
    if expired {
        return Err(bad(
            &ControlRefusal::Lost.tag("control expired; take control again")
        ));
    }
    Err(bad("control not renewed yet; last grant unconfirmed"))
}
/// What a pane's relay says once of keys that were on their way when control was lost.
const UNSENT: &[u8] = b"queued input not sent";
fn is_busy(error: &str) -> bool {
    ControlRefusal::parse(error.as_bytes()) == ControlRefusal::Busy
}
fn lease_is_gone(error: &str) -> bool {
    ControlRefusal::parse(error.as_bytes()) == ControlRefusal::Lost
}
#[cfg(test)]
mod renewal {
    use super::*;
    #[test]
    fn an_untagged_refusal_cannot_keep_lapsed_control_forever() {
        let mut last = Instant::now();
        let expiry = last + Duration::from_secs(5);
        let refused = || Ok((ERR, 0, b"any wording".to_vec()));
        let before = expiry - Duration::from_millis(1);
        let why = renewed(refused(), &mut last, before).unwrap_err();
        assert!(!lease_is_gone(&why.to_string()));
        let why = renewed(refused(), &mut last, expiry).unwrap_err();
        assert!(lease_is_gone(&why.to_string()));
        for now in [before, expiry] {
            let why = renewed(Err(Rpc::NotSent(bad("offline"))), &mut last, now).unwrap_err();
            assert_eq!(lease_is_gone(&why.to_string()), now == expiry);
        }

        for reply in [Ok((ACK, 1, vec![])), Err(Rpc::Lost(bad("no reply")))] {
            let _ = renewed(reply, &mut last, before);
            let why = renewed(refused(), &mut last, expiry).unwrap_err();
            assert!(!lease_is_gone(&why.to_string()));
            let lost = ControlRefusal::Lost.tag("changed").into_bytes();
            let why = renewed(Ok((ERR, 0, lost)), &mut last, expiry).unwrap_err();
            assert!(lease_is_gone(&why.to_string()));
        }
    }
    #[test]
    fn only_the_owners_refusal_ends_control() {
        assert!(super::lease_is_gone(
            &super::ControlRefusal::Lost.tag("changed diagnostic")
        ));
        assert!(!super::lease_is_gone("current controller lease required"));
        assert!(!super::lease_is_gone("child ended"));
        assert!(!super::lease_is_gone("owner busy; nothing was done; retry"));
        assert!(!super::lease_is_gone("failed to fill whole buffer"));
        assert!(!super::lease_is_gone("Connection refused (os error 61)"));
    }
}
#[cfg(test)]
mod phase_tests {
    use super::*;

    #[test]
    fn a_view_asks_to_be_told_before_the_first_screen_is_there() -> Result<()> {
        let (tx, rx) = mpsc::sync_channel::<Tagged>(8);
        let (notify, _wake) = UnixStream::pair()?;
        // It says what it is told, and never shows a screen.
        let mut cat = Command::new("/bin/cat");
        cat.stdin(Stdio::piped()).stdout(Stdio::piped());
        let link = link_child(cat.spawn()?, "h", "observe", 0, &tx, &notify)?;
        let mut link = listened_to(link)?;
        for wanted in [(CAPS, wire::LARGE), (RENEW, ASK_SEEN)] {
            let (_, frame) = rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| bad("nothing"))?;
            let (kind, seq, _) = frame?;
            assert_eq!((kind, seq), wanted);
        }
        link.w = None;
        link.child.wait()?;
        Ok(())
    }

    fn reattaching(profile: bool, delay: Duration) -> Phase {
        Phase::Reattaching {
            since: Instant::now(),
            profile,
            delay,
        }
    }

    #[test]
    fn reattachment_accepts_profile_then_a_whole_screen_without_going_live_early() {
        let mut phase = reattaching(false, FIRST_RETRY);
        assert_eq!(phase.frame(CAPS, PROFILE), PhaseFrame::Profile);
        assert!(matches!(phase, Phase::Reattaching { profile: true, .. }));
        assert_eq!(phase.frame(ROWS, b"screen"), PhaseFrame::Ready);
        assert!(!phase.is_live(), "Ready is not acceptance of the screen");
        assert_eq!(
            phase.frame(CAPS, PROFILE),
            PhaseFrame::Refused("incompatible attachment profile".into())
        );
    }

    #[test]
    fn reattachment_refuses_the_wrong_answer_and_waiting_ignores_frames() {
        let mut phase = reattaching(false, FIRST_RETRY);
        assert_eq!(
            phase.frame(ROWS, b"too early"),
            PhaseFrame::Refused("its answer was not a screen".into())
        );
        assert_eq!(
            phase.frame(ERR, b"bad\x1b[2Jnews"),
            PhaseFrame::Refused("bad[2Jnews".into())
        );

        let mut phase = Phase::Waiting {
            at: Instant::now(),
            delay: FIRST_RETRY,
        };
        assert_eq!(phase.frame(ROWS, b"stale"), PhaseFrame::Wait);
        let mut phase = Phase::Live;
        assert_eq!(phase.frame(ROWS, b"live"), PhaseFrame::Live);
    }

    #[test]
    fn retry_due_backoff_cap_and_timeout_are_explicit() {
        let now = Instant::now();
        let mut phase = Phase::Live;
        phase.schedule_retry(now);
        assert_eq!(phase.due(now), None);
        assert_eq!(phase.due(now + FIRST_RETRY), Some(FIRST_RETRY));
        assert!(matches!(
            phase,
            Phase::Waiting { at, delay }
                if at == now + FIRST_RETRY && delay == FIRST_RETRY
        ));

        let mut phase = reattaching(false, Duration::from_secs(6));
        phase.schedule_retry(now);
        assert!(matches!(
            phase,
            Phase::Waiting { at, delay }
                if at == now + LAST_RETRY && delay == LAST_RETRY
        ));

        let phase = Phase::Reattaching {
            since: now,
            profile: false,
            delay: FIRST_RETRY,
        };
        assert!(!phase.timed_out(now + REATTACH_LIMIT));
        assert!(phase.timed_out(now + REATTACH_LIMIT + Duration::from_nanos(1)));
    }
}

#[cfg(test)]
mod drafts {
    use super::*;
    fn with_draft(run: impl FnOnce(&mut InputContext<'_>)) {
        let mut draft = DraftState::default();
        draft.begin();
        let mut input = InputContext {
            history: &mut CliHistory::default(),
            session: &mut Session::default(),
            link: &mut None,
            draft: &mut draft,
            last_outcome: &mut Some(submit::Shown::Written { bytes: 3 }),
            role: &mut String::new(),
            notice: &mut String::new(),
            write_failed: &mut false,
            keys_unconfirmed: &mut false,
            live: true,
            can_control: true,
            ended: false,
            features_asked: Instant::now(),
            last: 0,
            limit: 1,
        };
        run(&mut input);
    }

    fn in_history(run: impl FnOnce(&mut InputContext<'_>)) {
        with_draft(|input| {
            input.history.request(10, u64::MAX);
            input
                .history
                .receive(br#"{"start":10,"sequence":5,"lines":["old"]}"#)
                .unwrap();
            run(input);
        });
    }

    #[test]
    fn a_page_arriving_during_escape_cannot_leave_an_expired_poll_deadline() {
        with_draft(|input| {
            input.draft.cancel();
            let mut keys = Keys::default();
            keys.read(&[27], false, input).unwrap();
            input.history.request(10, u64::MAX);
            input
                .history
                .receive(br#"{"start":10,"sequence":5,"lines":["old"]}"#)
                .unwrap();
            keys.read(&[], true, input).unwrap();
            let visible = input.history.visible().is_some();
            assert!(!keys.needs_timeout(visible, input.draft.is_open()));
            assert!(!visible);
        });
    }

    #[test]
    fn escape_cancels_the_first_history_request_before_a_page_is_visible() {
        for refused in [true, false] {
            for cut in 1..=PASTE_START.len() {
                with_draft(|input| {
                    let mut keys = Keys::default();
                    input.history.request(10, u64::MAX);
                    keys.read(&PASTE_START[..cut], false, input).unwrap();
                    if refused {
                        assert!(
                            !input.history.refuse(),
                            "initial refusal replaced the notice"
                        );
                    } else {
                        assert!(
                            !input
                                .history
                                .receive(br#"{"start":10,"sequence":5,"lines":["late"]}"#)
                                .unwrap()
                        );
                    }
                    assert_eq!(input.history.pending, 0);
                    assert!(input.history.visible().is_none());
                    keys.read(&b"\x1b[200~q\r\x1b[201~"[cut..], false, input)
                        .unwrap();
                    assert_eq!(input.draft.bytes(), Some(&b""[..]));
                });
            }
        }
    }

    #[test]
    fn a_refusal_after_the_escape_deadline_cannot_swallow_literal_arrow_text() {
        in_history(|input| {
            let mut keys = Keys::default();
            input.history.navigate(b"[", 1, 20);
            keys.read(&[27], false, input).unwrap();
            keys.read(&[], true, input).unwrap();
            assert!(!input.history.refuse());
            keys.read(b"[A", false, input).unwrap();
            assert_eq!(input.draft.bytes(), Some(&b"[A"[..]));
        });
    }

    #[test]
    fn a_split_mouse_report_while_opening_history_never_becomes_text() {
        let report = b"\x1b[<0;10;5M";
        for cut in 1..report.len() {
            with_draft(|input| {
                let mut keys = Keys::default();
                input.history.request(10, u64::MAX);
                keys.read(&report[..cut], false, input).unwrap();
                keys.read(&report[cut..], false, input).unwrap();
                keys.read(b"ok", false, input).unwrap();
                assert_eq!(input.draft.bytes(), Some(&b"ok"[..]));
                assert!(
                    input
                        .history
                        .receive(br#"{"start":10,"sequence":5,"lines":["page"]}"#)
                        .unwrap()
                );
            });
        }
    }

    #[test]
    fn split_mouse_coordinates_are_delivered_once_without_trailing_fields() {
        let report = b"\x1b[<32;513;7m";
        for cut in 1..report.len() {
            let mut keys = Keys::default();
            let mut events = Vec::new();
            for bytes in [&report[..cut], &report[cut..], b"\x1b[<0;;1;2M"] {
                keys.next(bytes, false, false, |op, data| {
                    events.push((op, data.to_vec()));
                    Ok(())
                })
                .unwrap();
            }
            assert_eq!(events, [(MOUSE, vec![32, 1, 1, 2, 7, 0])]);
        }
    }

    #[test]
    fn a_truncated_mouse_report_cannot_consume_the_next_paste_opener() {
        for cut in 0..=PASTE_START.len() {
            with_draft(|input| {
                let mut keys = Keys::default();
                keys.read(b"\x1b[<0;", false, input).unwrap();
                if cut > 0 {
                    keys.read(&PASTE_START[..cut], false, input).unwrap();
                }
                keys.read(&b"\x1b[200~more\r\x1b[201~"[cut..], false, input)
                    .unwrap();
                assert_eq!(input.draft.bytes(), Some(&b"more\n"[..]));
                assert!(!input.draft.send_now && !input.draft.send_when_known);
            });
        }
    }

    #[test]
    fn escape_before_delete_cancels_the_page_without_typing_delete() {
        let keys = b"\x1b\x1b[3~";
        for cut in 0..keys.len() {
            with_draft(|input| {
                let mut decoder = Keys::default();
                input.history.request(10, u64::MAX);
                if cut > 0 {
                    decoder.read(&keys[..cut], false, input).unwrap();
                }
                decoder.read(&keys[cut..], false, input).unwrap();
                assert_eq!(input.draft.bytes(), Some(&b""[..]), "split at {cut}");
                assert!(!input.history.opening(), "split at {cut}");
            });
        }
    }

    #[test]
    fn delete_in_visible_history_is_independent_of_read_boundaries() {
        let delete = b"\x1b[3~";
        let remains_visible = |cut| {
            let mut visible = false;
            in_history(|input| {
                let mut keys = Keys::default();
                keys.read(&delete[..cut], false, input).unwrap();
                keys.read(&delete[cut..], false, input).unwrap();
                visible = input.history.visible().is_some();
            });
            visible
        };
        let whole = remains_visible(delete.len());
        for cut in 1..delete.len() {
            assert_eq!(remains_visible(cut), whole, "split at {cut}");
        }
    }

    #[test]
    fn a_refusal_cannot_redirect_a_partial_history_key_to_the_live_pty() {
        for (prefix, tail) in [
            (b"\x1b[3".as_slice(), b"~ok".as_slice()),
            (b"\x1b[<0;", b"10;5Mok"),
        ] {
            in_history(|input| {
                let mut keys = Keys::default();
                input.history.navigate(b"[", 1, 20);
                keys.read(prefix, false, input).unwrap();
                assert!(input.history.refuse());
                if keys.needs_timeout(false, false) {
                    keys.read(&[], true, input).unwrap();
                }
                let mut events = Vec::new();
                keys.next(tail, false, false, |op, bytes| {
                    events.push((op, bytes.to_vec()));
                    Ok(())
                })
                .unwrap();
                assert_eq!(events, [(INPUT, b"ok".to_vec())]);
            });
        }
    }

    #[test]
    fn a_page_arriving_inside_a_mouse_prefix_still_opens_history() {
        let report = b"\x1b[<0;10;5M";
        for cut in 1..MOUSE_START.len() {
            with_draft(|input| {
                let mut keys = Keys::default();
                input.history.request(10, u64::MAX);
                keys.read(&report[..cut], false, input).unwrap();
                assert!(
                    !input
                        .history
                        .receive(br#"{"start":10,"sequence":5,"lines":["page"]}"#)
                        .unwrap()
                );
                assert!(input.history.visible().is_none());
                for byte in report[cut..].chunks(1) {
                    keys.read(byte, false, input).unwrap();
                }
                assert_eq!(input.history.visible().unwrap().0, 10);
                assert_eq!(input.history.navigate(b"[", 1, 20), Some((9, 5)));
            });
        }
    }

    #[test]
    fn an_intervening_page_reply_cannot_turn_a_split_delete_into_text() {
        for cut in [1, 2] {
            for bytewise in [true, false] {
                with_draft(|input| {
                    let mut keys = Keys::default();
                    input.history.request(10, u64::MAX);
                    let key = b"\x1b[3~";
                    keys.read(&key[..cut], false, input).unwrap();
                    assert!(
                        !input
                            .history
                            .receive(br#"{"start":10,"sequence":5,"lines":["late"]}"#)
                            .unwrap()
                    );
                    for part in key[cut..].chunks(if bytewise { 1 } else { key.len() }) {
                        keys.read(part, false, input).unwrap();
                    }
                    keys.read(b"ok", false, input).unwrap();
                    assert_eq!(input.draft.bytes(), Some(&b"ok"[..]));
                });
            }
        }
    }

    #[test]
    fn opening_history_keeps_draft_escape_sequences_intact() {
        for key in [b"\x1b[3~".as_slice(), b"\x1bOP", b"\x1bx"] {
            for cut in 0..key.len() {
                with_draft(|input| {
                    let mut keys = Keys::default();
                    input.history.request(10, u64::MAX);
                    if cut != 0 {
                        keys.read(&key[..cut], false, input).unwrap();
                    }
                    keys.read(&key[cut..], false, input).unwrap();
                    assert_eq!(
                        input.draft.bytes(),
                        Some(&b""[..]),
                        "key {key:?}, cut {cut}"
                    );
                    assert!(input.history.opening());
                });
            }
        }
    }

    #[test]
    fn a_separate_mouse_report_cannot_undo_escape_while_history_opens() {
        let bytes = b"\x1b\x1b[<0;10;5M";
        for cut in 0..bytes.len() {
            with_draft(|input| {
                let mut keys = Keys::default();
                input.history.request(10, u64::MAX);
                if cut != 0 {
                    keys.read(&bytes[..cut], false, input).unwrap();
                }
                keys.read(&bytes[cut..], false, input).unwrap();
                assert!(
                    !input
                        .history
                        .receive(br#"{"start":10,"sequence":5,"lines":["late"]}"#)
                        .unwrap()
                );
                assert_eq!(input.draft.bytes(), Some(&b""[..]));
            });
        }
    }

    #[test]
    fn a_recognized_mouse_report_can_pause_beyond_the_escape_deadline() {
        with_draft(|input| {
            let mut keys = Keys::default();
            input.history.request(10, u64::MAX);
            keys.read(b"\x1b[", false, input).unwrap();
            keys.read(b"<0;", false, input).unwrap();
            if keys.needs_timeout(false, true) {
                keys.read(&[], true, input).unwrap();
            }
            keys.read(b"10;5Mok", false, input).unwrap();
            assert_eq!(input.draft.bytes(), Some(&b"ok"[..]));
            assert!(
                input
                    .history
                    .receive(br#"{"start":10,"sequence":5,"lines":["page"]}"#)
                    .unwrap()
            );
        });
    }

    #[test]
    fn literal_input_after_history_exit_survives_a_partial_paste_match() {
        for cut in 2..PASTE_START.len() {
            in_history(|input| {
                let mut keys = Keys::default();
                keys.read(&[27], false, input).unwrap();
                keys.read(&[], true, input).unwrap();
                let text = &PASTE_START[1..cut];
                keys.read(text, false, input).unwrap();
                keys.read(b"x", false, input).unwrap();
                assert_eq!(input.draft.bytes().unwrap(), [text, b"x"].concat());
            });
        }
    }

    #[test]
    fn a_refusal_cannot_redirect_a_split_arrow_into_the_draft() {
        for cut in 1..3 {
            in_history(|input| {
                let mut keys = Keys::default();
                let arrow = b"\x1b[A";
                input.history.navigate(b"[", 1, 20);
                keys.read(&arrow[..cut], false, input).unwrap();
                input.history.refuse();
                keys.read(&b"\x1b[Aok"[cut..], false, input).unwrap();
                assert_eq!(input.draft.bytes(), Some(&b"ok"[..]));
            });
        }
    }

    #[test]
    fn buffered_escape_retires_a_refusal_before_the_timeout() {
        in_history(|input| {
            let mut keys = Keys::default();
            input.history.navigate(b"[", 1, 20);
            keys.read(&[27], false, input).unwrap();
            assert!(
                !input.history.refuse(),
                "replaced live status before timeout"
            );
            assert_eq!(input.history.pending, 0);
            assert!(input.history.visible().is_none());
            keys.read(b"[200~q\r\x1b[201~", false, input).unwrap();
            assert_eq!(input.draft.bytes(), Some(&b""[..]));
        });
    }

    #[test]
    fn buffered_escape_retires_a_page_before_the_timeout() {
        in_history(|input| {
            let mut keys = Keys::default();
            input.history.navigate(b"[", 1, 20);
            keys.read(&[27], false, input).unwrap();
            let reply = br#"{"start":9,"sequence":5,"lines":["late"]}"#;
            assert!(
                !input.history.receive(reply).unwrap(),
                "painted a cancelled page"
            );
            assert_eq!(input.history.pending, 0);
            assert_eq!(input.history.visible().unwrap().0, 10);
            keys.read(&[], true, input).unwrap();
            assert!(input.history.visible().is_none());
            keys.read(b"[200~q\r\x1b[201~", false, input).unwrap();
            assert_eq!(input.draft.bytes(), Some(&b""[..]));
            assert_eq!(input.history.visible().unwrap().0, 10);
            assert_eq!(input.history.navigate(b"[", 1, 20), Some((9, 5)));
        });
    }

    #[test]
    fn a_split_arrow_leaves_history_navigation_on_the_displayed_page() {
        in_history(|input| {
            let mut keys = Keys::default();
            input.history.navigate(b"[", 1, 20);
            keys.read(&[27], false, input).unwrap();
            assert!(
                !input
                    .history
                    .receive(br#"{"start":9,"sequence":5,"lines":["late"]}"#)
                    .unwrap()
            );
            keys.read(b"[A", false, input).unwrap();
            assert_eq!(input.history.navigate(b"[", 1, 20), Some((9, 5)));
            assert!(
                input
                    .history
                    .receive(br#"{"start":9,"sequence":5,"lines":["new"]}"#)
                    .unwrap()
            );
        });
    }

    #[test]
    fn escape_retires_a_late_page_error_without_replacing_live_status() {
        in_history(|input| {
            let mut keys = Keys::default();
            input.history.navigate(b"[", 1, 20);
            keys.read(&[27], false, input).unwrap();
            keys.read(&[], true, input).unwrap();
            assert!(!input.history.refuse());
            assert_eq!(input.history.pending, 0);
            keys.read(b"[200~notes\x1b[201~", false, input).unwrap();
            assert!(input.history.visible().is_none());
            assert_eq!(input.draft.bytes(), Some(&b""[..]));
        });
    }

    #[test]
    fn a_partial_history_paste_stays_local_if_the_page_is_refused() {
        for cut in 1..PASTE_START.len() {
            in_history(|input| {
                let mut keys = Keys::default();
                input.history.navigate(b"[", 1, 20);
                keys.read(&PASTE_START[..cut], false, input).unwrap();
                input.history.refuse();
                keys.read(&PASTE_START[cut..], false, input).unwrap();
                keys.read(b"notes\x1b[201~", false, input).unwrap();
                assert_eq!(input.draft.bytes(), Some(&b""[..]));
                assert!(input.history.visible().is_none());
            });
        }
    }

    #[test]
    fn history_ignores_command_prefixes_before_paste() {
        in_history(|input| {
            let mut keys = Keys::default();
            keys.read(&[29], false, input).unwrap();
            keys.read(b"\x1b[200~q", false, input).unwrap();
            assert!(input.history.visible().is_some());
        });
    }

    #[test]
    fn a_delayed_opener_restores_the_history_page_not_the_draft() {
        in_history(|input| {
            let mut keys = Keys::default();
            keys.read(&[27], false, input).unwrap();
            keys.read(&[], true, input).unwrap();
            assert!(input.history.visible().is_none());
            keys.read(b"[200~qR\x1b[201~", false, input).unwrap();
            assert!(input.history.visible().is_some());
            assert_eq!(input.draft.bytes(), Some(&b""[..]));
        });
    }
    #[test]
    fn paging_twice_before_a_reply_moves_two_pages() {
        in_history(|input| {
            assert_eq!(input.history.navigate(b"[", 1, 20), Some((9, 5)));
            assert_eq!(input.history.navigate(b"[", 1, 20), Some((8, 5)));
        });
    }

    #[test]
    fn reopening_history_skips_the_previous_views_delayed_refusal() {
        let mut history = CliHistory::default();
        history.request(10, 5);
        history.leave();
        history.request(20, u64::MAX);
        assert!(
            !history.refuse(),
            "a superseded failure must not overwrite live status"
        );
        assert!(
            history
                .receive(br#"{"start":20,"sequence":6,"lines":["new"]}"#)
                .unwrap()
        );
    }

    #[test]
    fn reopening_history_skips_the_previous_views_delayed_refresh() {
        let mut history = CliHistory::default();
        let old = br#"{"start":10,"sequence":5,"lines":["old"]}"#;
        let new = br#"{"start":20,"sequence":6,"lines":["new"]}"#;
        history.request(10, u64::MAX);
        assert!(history.receive(old).unwrap());
        history.request(10, 5);
        history.leave();
        history.request(20, u64::MAX);
        assert!(!history.receive(old).unwrap());
        assert!(history.page.is_none());
        assert!(history.receive(new).unwrap());
        assert_eq!(history.page.unwrap().0, 20);
    }

    #[test]
    fn relay_activity_does_not_postpone_a_pending_escape() {
        let (mut keyboard, mut user) = UnixStream::pair().unwrap();
        let (mut wake, mut relay) = UnixStream::pair().unwrap();
        let mut bytes = [0; 8];
        let deadline = Instant::now();
        relay.write_all(b"screen").unwrap();
        assert_eq!(
            terminal_input(&mut keyboard, &mut wake, false, Some(deadline), &mut bytes).unwrap(),
            Some((0, true))
        );
        user.write_all(b"[").unwrap();
        relay.write_all(b"screen").unwrap();
        assert_eq!(
            terminal_input(&mut keyboard, &mut wake, false, Some(deadline), &mut bytes).unwrap(),
            Some((1, false))
        );
        assert_eq!(bytes[0], b'[');
    }

    #[test]
    fn reattach_preserves_only_local_draft_paste_framing() {
        for marker in [PASTE_START, PASTE_END] {
            for cut in 1..marker.len() {
                with_draft(|input| {
                    let mut keys = Keys::default();
                    if marker == PASTE_END {
                        keys.read(PASTE_START, false, input).unwrap();
                    }
                    keys.read(&marker[..cut], false, input).unwrap();
                    keys.read(&[], true, input).unwrap();
                    keys.reattach(input.draft.is_open());
                    keys.read(&marker[cut..], false, input).unwrap();
                    assert_eq!(input.draft.bytes(), Some(&b""[..]));
                    assert_eq!(
                        input.draft.open.as_ref().unwrap().paste.on,
                        marker == PASTE_START
                    );
                    assert_eq!(
                        *input.last_outcome,
                        Some(submit::Shown::Written { bytes: 3 })
                    );
                    if marker == PASTE_END {
                        input.draft.send_when_known = true;
                        keys.read(&PASTE_START[..cut], false, input).unwrap();
                        assert!(
                            !input.draft.send_when_known,
                            "new input did not withdraw Enter"
                        );
                    }
                });
            }
        }
        for bytes in [b"\x1b[20".as_slice(), b"\x1d", b"\x1b[<1;"] {
            let mut keys = Keys::default();
            keys.next(bytes, false, false, |_, _| Ok(())).unwrap();
            keys.reattach(false);
            assert!(!keys.prefix && keys.pending.is_empty());
        }
    }

    #[test]
    fn typing_edits_the_draft_and_enter_sends_it_except_inside_a_paste() {
        let mut d = Vec::new();
        let mut typed = Paste::default();
        assert_eq!(
            edit_draft(&mut d, "echo é".as_bytes(), &mut typed),
            Edit::Keep
        );
        // Backspace removes the whole character, both bytes of it.
        assert_eq!(edit_draft(&mut d, &[0x7f], &mut typed), Edit::Keep);
        assert_eq!(d, b"echo ");
        // Other control characters do nothing; an escape sequence typed as part of a
        // line (Delete, Alt with a key) is skipped, with what came before it kept.
        assert_eq!(edit_draft(&mut d, b"a\x01\x07", &mut typed), Edit::Keep);
        assert_eq!(
            edit_draft(&mut d, b"b\x1b[3~c\x1bOPd\x1bxe", &mut typed),
            Edit::Keep
        );
        assert_eq!(d, b"echo abcde");
        // Inside a paste: a line break stays, a CR LF is one even split across reads,
        // and Esc, Ctrl-C, DEL and Enter neither cancel, delete nor send.
        let mut paste = Paste {
            on: true,
            after_cr: false,
        };
        assert_eq!(
            edit_draft(&mut d, b"x\r\ny\x1b\x03\x7f\rz\r", &mut paste),
            Edit::Keep
        );
        assert_eq!(edit_draft(&mut d, b"\nw", &mut paste), Edit::Keep);
        assert_eq!(d, b"echo abcdex\ny\nz\nw");
        // Outside one, Enter sends.
        assert_eq!(edit_draft(&mut d, b"\r", &mut typed), Edit::Send);
        // Ctrl-U clears it; Esc alone or Ctrl-C cancels it.
        assert_eq!(edit_draft(&mut d, &[0x15], &mut typed), Edit::Keep);
        assert!(d.is_empty());
        assert_eq!(edit_draft(&mut d, &[0x1b], &mut typed), Edit::Cancel);
        assert_eq!(edit_draft(&mut d, &[0x03], &mut typed), Edit::Cancel);
    }
    #[test]
    fn the_draft_line_shows_its_note_whole_keeps_the_end_and_draws_no_control_characters() {
        let width = |s: &str| s.chars().map(columns).sum::<usize>();
        let line = draft_line(b"ab\ncd\x1b]0;x\x07", true, None, 50);
        assert!(!line.chars().any(char::is_control), "{line:?}");
        assert!(line.starts_with("Send: ab·cd·"), "{line:?}");
        assert!(line.ends_with("(Enter sends, Esc cancels)"), "{line:?}");
        // A long draft gives way to the note; both fit the status line, at 50 columns.
        let long = format!("{}END", "x".repeat(100));
        let note = "take control first: Ctrl-] a";
        let line = draft_line(long.as_bytes(), true, Some(note), 50);
        assert!(line.ends_with(&format!("END_  ({note})")), "{line:?}");
        assert_eq!(width(&line), 49, "{line:?}");
        let line = draft_line(long.as_bytes(), false, Some(note), 80);
        assert!(line.starts_with("Send (offline): "), "{line:?}");
        assert!(line.ends_with(&format!("END_  ({note})")), "{line:?}");
        assert_eq!(width(&line), 79, "{line:?}");
        // Wide text counts two columns a character.
        let wide = "界".repeat(40);
        let line = draft_line(wide.as_bytes(), true, None, 50);
        assert!(width(&line) <= 49, "{} {line:?}", width(&line));
        assert!(line.contains("界_"), "{line:?}");
        // The status line itself is cut by columns, not characters.
        assert_eq!(fit("ab界cd", 3), "ab");
        assert_eq!(fit("ab界cd", 4), "ab界");
        assert_eq!(fit("e\u{301}x", 1), "e\u{301}");
        // A note too long for the line is cut; the draft keeps its columns.
        let note = "a very long note about why this cannot be sent, longer than the line";
        let line = draft_line(b"echo visible", true, Some(note), 50);
        assert!(line.contains(&"echo visible"[12 - DRAFT_MIN..]), "{line:?}");
        assert_eq!(width(&line), 49, "{line:?}");
    }
    #[test]
    fn a_held_enter_shows_its_wait_only_while_it_is_held() {
        let waiting = "asking about receipts; sends when answered";
        assert_eq!(held_note(true, None), Some(waiting));
        assert_eq!(
            held_note(true, Some("take control first: Ctrl-] a")),
            Some(waiting)
        );
        // Withdrawn, by a key, a loss or a late answer: the wait is gone with it.
        assert_eq!(held_note(false, None), None);
        assert_eq!(
            held_note(false, Some("not sent; Enter again")),
            Some("not sent; Enter again")
        );
    }
    #[test]
    fn notes_beside_a_draft_are_short_and_say_no_more_than_the_receipt() {
        use submit::Shown::*;
        let lost = MayHaveBeenSent {
            why: "the connection was lost before its receipt".into(),
        };
        assert_eq!(send_short(&lost), "last: may have been sent");
        assert_eq!(
            send_short(&Written { bytes: 19 }),
            "last: written, 19 bytes"
        );
        assert_eq!(send_short(&Sending), "last: awaiting its receipt");
        for shown in [
            Refused { why: "x".into() },
            Busy { why: "y".into() },
            Duplicate { why: "z".into() },
        ] {
            assert!(send_short(&shown).ends_with("not written"), "{shown:?}");
        }
        // Every refusal the core can give has a short form that fits beside a draft at
        // 50 columns.
        use submit::Blocked::*;
        for why in [
            Unsupported,
            Outstanding,
            Empty,
            TooLong,
            InvalidText("changed"),
            Closed,
            Ended,
            AwaitingFeatures,
        ] {
            assert!(refusal_short(why).len() <= 30, "{why:?}");
        }
    }
    #[test]
    fn a_send_is_described_by_its_receipt_and_never_as_more() {
        use submit::Shown::*;
        assert_eq!(send_said(&Written { bytes: 5 }), "Sent: written, 5 bytes");
        let lost = send_said(&MayHaveBeenSent {
            why: "the connection was lost before its receipt".into(),
        });
        assert!(lost.starts_with("May have been sent; not resent"), "{lost}");
        let partly = send_said(&Partly {
            written: 2,
            of: 5,
            why: "stopped".into(),
        });
        assert!(
            partly.contains("2 of 5") && partly.contains("not resent"),
            "{partly}"
        );
        for shown in [
            Refused {
                why: "x\x1b[2J".into(),
            },
            Busy {
                why: "y\x07".into(),
            },
            Duplicate {
                why: "z\u{9b}".into(),
            },
        ] {
            let said = send_said(&shown);
            assert!(said.starts_with("Not sent"), "{said}");
            assert!(!said.chars().any(char::is_control), "{said:?}");
        }
    }

    #[test]
    fn draft_state_withdraws_deferred_enter_and_keeps_paste_with_its_line() {
        let mut state = DraftState::default();
        assert_eq!(state.edit(INPUT, b"ignored"), None);
        state.begin();
        state.begin();
        assert!(state.take_status_changed());
        assert!(!state.take_status_changed());

        assert_eq!(state.edit(INPUT, b"a"), Some(Edit::Keep));
        state.send_when_known = true;
        assert_eq!(state.edit(KEY, b"paste-start"), None);
        assert!(!state.send_when_known, "any key withdraws a held Enter");
        assert!(state.take_status_changed());
        // A CR LF split across reads is one line break, and paste controls do not send.
        assert_eq!(state.edit(INPUT, b"\r"), Some(Edit::Keep));
        assert_eq!(state.edit(INPUT, b"\n"), Some(Edit::Keep));
        assert_eq!(state.edit(INPUT, b"\x03"), Some(Edit::Keep));
        assert_eq!(state.bytes(), Some(&b"a\n"[..]));
        assert_eq!(state.edit(KEY, b"paste-end"), None);
        assert_eq!(state.edit(INPUT, b"\r"), Some(Edit::Send));

        state.send_now = true;
        assert!(state.take_send_now());
        assert!(!state.take_send_now());
    }

    #[test]
    fn draft_state_cancel_and_sent_close_the_line_and_its_note() {
        let mut state = DraftState::default();
        state.begin();
        assert_eq!(state.edit(INPUT, b"echo"), Some(Edit::Keep));
        state.note = Some("not sent; Enter again");
        assert!(
            state
                .status(true, 80, None)
                .unwrap()
                .contains("not sent; Enter again")
        );
        state.cancel();
        assert!(!state.is_open());
        assert_eq!(state.bytes(), None);
        assert!(state.status(true, 80, None).is_none());

        state.begin();
        assert_eq!(state.edit(INPUT, b"next"), Some(Edit::Keep));
        state.note = Some("host cannot confirm sends");
        state.sent();
        assert!(!state.is_open());
        assert_eq!(state.bytes(), None);
        assert!(state.status(true, 80, None).is_none());
    }
}

#[cfg(test)]
mod host_tests {
    use super::*;

    /// What the shell on a host finds, which SSH gives a short PATH.
    fn found(installed: &[&str], path: &str) -> std::process::Output {
        let at = crate::io::hex(&crate::io::random::<8>().unwrap());
        let home = env::temp_dir().join(format!("kajo-helper-{at}"));
        for folder in installed {
            let folder = home.join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let helper = folder.join("kajo-host");
            // Written by another process: a child that another test starts can hold a file
            // this one writes, which then cannot be run yet.
            let write = r#"printf '#!/bin/sh\necho "$0 $*"\n' > "$1" && /bin/chmod 755 "$1""#;
            let written = Command::new("/bin/sh")
                .args(["-c", write, "sh"])
                .arg(&helper)
                .status();
            assert!(written.unwrap().success());
        }
        let path = path.replace('~', home.to_str().unwrap());
        // This machine may have a Kajo of its own, in any of these or in /usr/bin: look only in
        // the same folders under `home`. The shell and the stand-in need no PATH.
        let helper = HELPER.replace(":/", ":$HOME/");
        let output = Command::new("/bin/sh")
            .args(["-c", &format!("{helper} rpc")])
            .env("HOME", &home)
            .env("PATH", path)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&home);
        output
    }

    #[test]
    fn the_helper_is_found_where_kajo_is_installed_and_the_path_of_the_host_comes_first() {
        let said = |installed: &[&str], path: &str| {
            let output = found(installed, path);
            assert!(output.status.success(), "{installed:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let app = "Applications/Kajo.app/Contents/MacOS";
        for folder in [".local/bin", "usr/local/bin", "opt/homebrew/bin", app] {
            let said = said(&[folder], "~/none");
            assert!(
                said.ends_with(&format!("/{folder}/kajo-host rpc\n")),
                "{said}"
            );
        }
        let said = said(&[".local/bin", "own"], "~/none:~/own");
        assert!(said.ends_with("/own/kajo-host rpc\n"), "{said}");
        // Said as "cannot run Kajo's helper", with the reason.
        assert_eq!(found(&[], "~/none").status.code(), Some(127));
    }

    #[test]
    fn a_machine_is_never_an_option_or_a_command() {
        for good in ["desk", "me@desk", "me@192.0.2.7", "a_b.c-d"] {
            assert!(one_machine(good), "{good}");
        }
        for bad in [
            "", "-oX", "me@-oX", "-me@desk", "@desk", "me@", "a@b@c", "a b", "a;b", "a\n",
        ] {
            assert!(!one_machine(bad), "{bad:?}");
        }
    }
}
