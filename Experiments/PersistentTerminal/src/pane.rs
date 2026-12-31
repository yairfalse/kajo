//! Experimental AppKit adapter. One background thread owns this value from
//! open through drop. Only decoded rows cross into the native view.
use super::*;
use crate::execution::{FrameClock, LINE_LOOK};
use crate::{Direct, Mark, Shape, wire::RowSet};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char};
use std::os::fd::{AsRawFd, RawFd};

#[derive(Deserialize)]
struct Launch {
    program: String,
    args: Vec<String>,
    directory: String,
    environment: std::collections::BTreeMap<String, String>,
    attach: Option<String>,
    /// How many rows of earlier output to keep. A host decides for its own shells.
    keep: Option<u32>,
    /// The view's text, ground and cursor.
    theme: Option<[u32; 3]>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Input(String),
    Paste(String),
    Key(String),
    Press(Press),
    Mouse(u8, bool, u16, u16),
    Size(u16, u16),
    Focus(bool),
    Keep(u32),
    Theme([u32; 3]),
    /// Move the view by parts of a row, up when negative.
    Scroll(i32),
    /// Move it to a place above the running screen, in parts of a row.
    Place(i64),
    /// Rows turned on the wheel in a full-screen program, up when negative.
    Wheel(i32),
    /// Go to the next match of a text, up or down. An empty text ends the search. Frames
    /// carry the number from then on, so that the viewer knows a late one. The last field says
    /// whether the viewer still waits for an answer: ending the search then goes back.
    Find(String, bool, u32, bool),
    /// Change the selection. Frames carry the number from then on, so that the viewer
    /// knows whether they show the change.
    Mark(u32, Marking),
    /// Tell which web address a cell leads to: the number of the question, the view's number,
    /// and the row and column.
    Link(u32, u32, usize, usize),
    History(Option<(u64, u32)>),
}

/// Cells are a view's number, and the row and column of the first and the last one.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Marking {
    /// Begin here. The last field is the text there, if it is selected at once.
    From(u32, [usize; 4], Option<String>),
    To(u32, [usize; 4]),
    All,
    Clear,
    /// Tell the selected text, once.
    Text,
}

/// A key press or release. A program that asked for the Kitty keyboard protocol
/// gets the key itself. Any other gets the cursor key or the bytes it always got.
#[derive(Deserialize)]
struct Press {
    code: u16,
    mods: u16,
    consumed: u16,
    text: String,
    plain: u32,
    action: i32,
    cursor: Option<String>,
    /// Page Up or Page Down: what it scrolls by, unless the program takes these keys.
    page: Option<i32>,
    input: String,
}

/// `limit` is how many rows a page may have. The next one ends that many further down.
fn history_event(limit: u32, page: std::result::Result<HistoryPage, HistoryError>) -> Value {
    match page {
        Ok(page) => json!({"status":if page.total == 0 {"empty"} else {"ready"},
            "sequence":page.sequence,"start":page.start,"total":page.total,
            "newer":(page.start + page.lines.len() as u32 + limit).min(page.total),
            "lines":page.lines,"wraps":page.wraps,"partial":page.partial()}),
        Err(HistoryError::Expired) => json!({"status":"expired"}),
        Err(HistoryError::Unavailable) => json!({"status":"unavailable"}),
    }
}

enum Source {
    Local(Box<Direct>),
    Remote(Box<Hosted>),
}

#[derive(Debug, PartialEq)]
enum Drain {
    One,
    Batch,
    Burst,
    Full,
}

impl Drain {
    fn read(self, direct: &mut Direct, frames: &mut Frames) -> Result<bool> {
        // A dry turn or an ordinary drain clears the run.
        let mut run = std::mem::take(&mut frames.packed_reads);
        let mut observe = |n| {
            run = if n >= 1024 { run.saturating_add(1) } else { 0 };
            frames.packed_reads = run;
        };
        match self {
            Self::One => {
                let block = direct.pump_block(Duration::ZERO)?;
                if let Some(n) = block {
                    observe(n);
                }
                Ok(block.is_some())
            }
            Self::Batch => {
                thread::sleep(Frames::BATCH);
                direct.drain_desktop()
            }
            Self::Burst => {
                // Line-at-a-time writers can produce thousands of tiny
                // reads during fast start. Require a streak in one turn:
                // a short header or tail alone says little about the rate.
                let mut tiny = 0;
                let changed = direct.drain_blocks::<2>(|n| {
                    observe(n);
                    tiny = if (1..128).contains(&n) { tiny + 1 } else { 0 };
                })?;
                if tiny >= 8 {
                    frames.batch_after = None;
                }
                Ok(changed)
            }
            Self::Full => direct.drain_desktop(),
        }
    }
}

/// Bytes for the program, typed by the user: the view goes back to the running screen.
/// True if it was elsewhere.
fn rgb(color: u32) -> [u8; 3] {
    let [_, r, g, b] = color.to_be_bytes();
    [r, g, b]
}

fn typed(d: &mut Direct, pending: &mut VecDeque<u8>, bytes: Vec<u8>) -> Result<bool> {
    let any = !bytes.is_empty();
    *pending = bytes.into();
    if any {
        d.stop_finding();
        d.seen();
    }
    Ok(any && d.scroll(i32::MAX)?)
}

impl Source {
    fn open(config: Launch) -> Result<Self> {
        if let Some(handle) = config.attach {
            return Hosted::open(&handle).map(Box::new).map(Self::Remote);
        }
        let mut command = Command::new(config.program);
        command
            .args(config.args)
            .current_dir(config.directory)
            .env_clear()
            .envs(config.environment);
        let mut direct = Direct::spawn(command)?;
        if let Some(rows) = config.keep {
            direct.keep_rows(rows as usize)?;
        }
        if let Some(theme) = config.theme {
            direct.show_in(theme.map(rgb))?;
        }
        Ok(Self::Local(Box::new(direct)))
    }

    fn wait(&mut self, wake: RawFd, pending: bool, frames: &Frames) -> Result<Drain> {
        let (fd, timeout) = match self {
            // Only the viewer can want something now.
            Self::Local(d) if d.ended() => (-1, -1),
            Self::Local(d) => {
                let e = d.desktop();
                let now = Instant::now();
                let replies = !e.term.pending_replies().is_empty();
                // A sustained writer often wakes poll just to start the
                // batch sleep. Wait once instead. A dry drain restores
                // normal polling, and EOF still goes through the reader.
                if frames.streaming(now)
                    && !pending
                    && !replies
                    && (0..libc::FD_SETSIZE as RawFd).contains(&wake)
                {
                    let pty =
                        (frames.packed_reads >= Frames::PACKED_RUN).then(|| e.master.as_raw_fd());
                    return wait_for_input(wake, frames.stream_wait(), pty);
                }
                (
                    e.master.as_raw_fd(),
                    frames.timeout(now, d.patience(if replies { 5 } else { 500 })),
                )
            }
            Self::Remote(h) => (h.wake.as_raw_fd(), 500),
        };
        // The terminal takes bytes all the time, but the program is not ready for them.
        let waits = pending && matches!(self, Self::Local(d) if d.line_waits());
        let timeout = if waits {
            timeout.min(LINE_LOOK)
        } else {
            timeout
        };
        // A search goes on between two looks at the terminal and the viewer.
        let searching = matches!(self, Self::Local(d) if d.searching());
        let timeout = if searching { 0 } else { timeout };
        let mut fds = [fd, wake].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        if pending {
            if !waits {
                fds[0].events |= libc::POLLOUT;
            }
            // Do not spin on more input behind an unwritten suffix. Closing
            // the wake pipe still interrupts the wait with POLLHUP.
            fds[1].events = 0;
        }
        // Both descriptors are borrowed and stay open on the calling thread.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
        } else if let Self::Local(d) = self {
            return Ok(frames.after_poll(
                Instant::now(),
                fds[0].revents,
                fds[1].revents,
                pending || !d.desktop().term.pending_replies().is_empty(),
            ));
        }
        Ok(Drain::Full)
    }

    fn act(&mut self, action: Action, pending: &mut VecDeque<u8>) -> Result<bool> {
        match action {
            Action::History(_) => unreachable!("history is not terminal input"),
            Action::Size(c, r) => {
                match self {
                    Self::Local(d) => d.resize(c, r)?,
                    Self::Remote(h) => {
                        h.send(SIZE, &[c.to_le_bytes(), r.to_le_bytes()].concat())?
                    }
                }
                return Ok(true);
            }
            Action::Mouse(button, release, x, y) => match self {
                Self::Local(d) => *pending = d.pointer_bytes(button, release, x, y)?.into(),
                Self::Remote(h) => {
                    let mut b = vec![button, release.into()];
                    b.extend(x.to_le_bytes());
                    b.extend(y.to_le_bytes());
                    h.send(MOUSE, &b)?
                }
            },
            Action::Scroll(by) => match self {
                Self::Local(d) => {
                    d.seen();
                    return d.scroll(by);
                }
                Self::Remote(_) => (),
            },
            Action::Place(up) => match self {
                Self::Local(d) => {
                    d.seen();
                    return d.scroll_to(up);
                }
                Self::Remote(_) => (),
            },
            Action::Wheel(rows) => match self {
                Self::Local(d) => *pending = d.wheel_bytes(rows)?.into(),
                Self::Remote(_) => (),
            },
            Action::Find(text, up, _, waiting) => {
                if let Self::Local(d) = self {
                    d.find(&text, up)?;
                    if !waiting {
                        d.seen();
                    } else if text.is_empty() {
                        d.go_back()?;
                    }
                }
                // The end of a search takes its highlight away.
                return Ok(true);
            }
            Action::Mark(_, marking) => {
                let cells = |[top, left, bottom, right]: [usize; 4]| [(top, left), (bottom, right)];
                if let Self::Local(d) = self {
                    match marking {
                        Marking::From(view, at, text) => d.mark(Mark::From {
                            view,
                            at: cells(at),
                            text,
                        })?,
                        Marking::To(view, at) => d.mark(Mark::To {
                            view,
                            at: cells(at),
                        })?,
                        Marking::All => d.mark(Mark::All)?,
                        Marking::Clear => d.mark(Mark::Clear)?,
                        Marking::Text => (),
                    }
                }
                return Ok(true);
            }
            // Its answer is there already, and the next frame has it.
            Action::Link(..) => return Ok(true),
            Action::Key(k) => match self {
                Self::Local(d) => {
                    let bytes = d.desktop().key_bytes(k.as_bytes())?;
                    return typed(d, pending, bytes);
                }
                Self::Remote(h) => h.send(KEY, k.as_bytes())?,
            },
            Action::Press(p) => {
                // Asked for now, as it is written: a program may have changed
                // its mind since the key went down. A host does not tell.
                if let Self::Local(d) = self
                    && d.desktop().term.keyboard()? != 0
                {
                    let bytes = d.desktop().term.key(&crate::engine::Key {
                        code: p.code,
                        mods: p.mods,
                        consumed: p.consumed,
                        text: &p.text,
                        plain: p.plain,
                        action: p.action,
                    })?;
                    if p.action == 0 {
                        *pending = bytes.into();
                        return Ok(false);
                    }
                    return typed(d, pending, bytes);
                } else if let (Some(page), Self::Local(d)) = (p.page, &mut *self)
                    && !d.takes_pages()?
                {
                    d.seen();
                    return d.scroll(page);
                } else if let Some(cursor) = p.cursor {
                    return self.act(Action::Key(cursor), pending);
                } else if !p.input.is_empty() {
                    return self.act(Action::Input(p.input), pending);
                }
            }
            Action::Keep(rows) => {
                if let Self::Local(d) = self {
                    d.keep_rows(rows as usize)?;
                }
                return Ok(true);
            }
            Action::Theme(theme) => {
                if let Self::Local(d) = self {
                    d.show_in(theme.map(rgb))?;
                }
            }
            Action::Focus(focused) => {
                if let Self::Local(d) = self
                    && d.desktop().term.focus_reporting()?
                {
                    pending.extend(if focused { b"\x1b[I" } else { b"\x1b[O" });
                }
            }
            Action::Input(s) => match self {
                Self::Local(d) => return typed(d, pending, s.into_bytes()),
                Self::Remote(h) => h.send(INPUT, s.as_bytes())?,
            },
            Action::Paste(s) => match self {
                Self::Local(d) => {
                    let bytes = d.paste_bytes(s.as_bytes())?;
                    return typed(d, pending, bytes);
                }
                Self::Remote(h) => h.paste(s.as_bytes())?,
            },
        }
        Ok(false)
    }
}

// Darwin poll takes whole milliseconds. Watch the queue edge (or its
// closure) without consuming the byte owned by PaneWorker.
// A packed stream can refill before the timeout. Watch its master too,
// unless the descriptor needs the ordinary timed path outside fd_set.
fn wait_for_input(wake: RawFd, delay: Duration, pty: Option<RawFd>) -> Result<Drain> {
    assert!((0..libc::FD_SETSIZE as RawFd).contains(&wake));
    let pty = pty.filter(|fd| (0..libc::FD_SETSIZE as RawFd).contains(fd));
    let mut timeout = libc::timeval {
        tv_sec: 0,
        tv_usec: delay.subsec_micros() as _,
    };
    // SAFETY: all watched descriptors fit fd_set and remain open
    // on this worker. Inspect the returned set only on success.
    let n = unsafe {
        let mut read: libc::fd_set = std::mem::zeroed();
        libc::FD_SET(wake, &mut read);
        let mut highest = wake;
        if let Some(fd) = pty {
            libc::FD_SET(fd, &mut read);
            highest = highest.max(fd);
        }
        let n = libc::select(
            highest + 1,
            &mut read,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut timeout,
        );
        if n > 0 && !libc::FD_ISSET(wake, &read) {
            return Ok(Drain::Burst);
        }
        n
    };
    if n < 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    // Most timed batches contain one block. Leave any further bytes
    // on the master for the next turn rather than probing an empty
    // queue. Wake, pipe closure and EINTR keep the ordinary drain.
    Ok(if n == 0 { Drain::One } else { Drain::Full })
}

#[derive(Default, PartialEq)]
enum Damage {
    #[default]
    Clean,
    AwaitingRead {
        until: Instant,
        coalesce: bool,
    },
    BeforeWrite,
    AfterWrite,
    Output,
}

// A direct pane can see thousands of short PTY reads per second. Keep
// feeding the engine but limit unsolicited projections to about 120 Hz.
// The engine retains damage until present(); never drop a decoded delta.
#[derive(Default)]
struct Frames {
    packed_reads: u8,
    output_turns: u8,
    last_output: Option<Instant>,
    batch_after: Option<Instant>,
    clock: FrameClock,
    damage: Damage,
    // Both early frames can be queued output. During a flood only,
    // pull one more projection forward, without waking a quiet PTY.
    recheck: Option<Instant>,
    reserve_draw: bool,
    last_activity: (RowSet, u16),
    late_check: Option<Instant>,
}

impl Frames {
    // A paced write can also start with a full KiB. Waking immediately
    // for its short tail defeats batching. Require sustained full reads
    // before watching the PTY, but shorten the timer after just one.
    const PACKED_RUN: u8 = 16;
    const BATCH: Duration = Duration::from_micros(50);
    const FRAME: Duration = FrameClock::FRAME;

    // Let a fresh burst drain at PTY speed for three frame intervals.
    // Neither a projection nor a single empty read restarts the allowance.
    // These are observations, not timers: a quiet pane still blocks in poll.
    fn observe_output(&mut self, now: Instant) {
        if self
            .last_output
            .is_none_or(|last| now.duration_since(last) >= Self::FRAME * 8)
        {
            self.batch_after = Some(now + Self::FRAME * 3);
        }
        self.last_output = Some(now);
    }

    fn has_slack(&self, now: Instant) -> bool {
        self.clock.next.is_some_and(|next| now + Self::BATCH < next)
    }

    fn ordinary_output(&self) -> bool {
        self.damage == Damage::Output && self.recheck.is_none() && self.late_check.is_none()
    }

    // Darwin often delivers a backlogged PTY in 1 KiB chunks. Use that
    // as a scheduling hint, not a capacity or EOF rule.
    // Keep the full batch margin when deciding whether the wait fits.
    fn stream_wait(&self) -> Duration {
        if self.packed_reads > 0 {
            // A zero timeout can outrun the writer, forcing a dry read
            // and another poll. Still give it a chance to refill.
            Duration::from_micros(5)
        } else {
            Self::BATCH
        }
    }

    fn streaming(&self, now: Instant) -> bool {
        self.output_turns >= 4
            && self.ordinary_output()
            && self.has_slack(now)
            && self.batch_after.is_none_or(|start| now >= start)
    }

    // A repeating partial repaint suggests the same stream is still
    // scrolling. A changed footprint is not an echo acknowledgement,
    // but it's a reason to stop spending extra frames on this write.
    fn presented(&mut self, now: Instant, rows: RowSet, height: u16, cursor: u16) -> bool {
        // A cut between text and newline can include the cursor's row
        // or leave it blank. Compare activity, not the exact paint list.
        // A moving cursor damages both its old and new rows; require
        // a stable cursor row too, even if those two dirty bits repeat.
        let mut cursor_row = RowSet::default();
        cursor_row.insert(cursor);
        let mut rows = rows;
        rows.insert(cursor);
        let activity = (rows, cursor);
        let previous = std::mem::replace(&mut self.last_activity, activity);
        if activity != previous || rows == cursor_row || rows == RowSet::first(height) {
            self.late_check = None;
        }
        // Scheduling is not delivery: another write can replace next
        // before the deadline. Keep capping until due or activity changes.
        self.late_check = self.late_check.filter(|at| now < *at);
        if let Some(at) = self.late_check
            && self.clock.next.is_some_and(|next| at < next)
        {
            self.clock.next = Some(at);
            return true;
        }
        false
    }

    fn coalesce(&self) -> bool {
        matches!(self.damage, Damage::AwaitingRead { coalesce: true, .. })
    }

    fn after_poll(&self, now: Instant, pty: i16, wake: i16, writing: bool) -> Drain {
        if pty != libc::POLLIN || wake != 0 || writing || !self.has_slack(now) {
            return Drain::Full;
        }
        if self.batch_after.is_some_and(|start| now < start) {
            // Only bridge brief gaps during the fast start. Keep the
            // ordinary drain for echo checks, including late follow-ups.
            if self.ordinary_output() {
                Drain::Burst
            } else {
                Drain::Full
            }
        } else if self.damage != Damage::Clean {
            Drain::Batch
        } else {
            Drain::Full
        }
    }

    fn timeout(&self, now: Instant, normal: i32) -> i32 {
        self.clock
            .timeout(now, self.damage != Damage::Clean, normal)
    }

    fn after_write(&mut self, now: Instant, output: bool) -> bool {
        self.output_turns = 0;
        self.reserve_draw = false;
        // Only pending output establishes a flood. Writes queued behind
        // this one must neither cancel the first check nor move it later.
        if self.damage == Damage::Output && self.recheck.is_none_or(|at| at <= now) {
            // A previous late check may fall before this early check.
            // Keep both: the intervening frame can predate the new echo.
            self.recheck = Some(now + Duration::from_millis(2));
            if self.late_check.is_none_or(|at| at <= now) {
                self.late_check = Some(now + Duration::from_micros(5500));
            }
        }
        // During a burst even a read just after writing can contain
        // older output. Pull the next frame forward to gather the echo.
        // Without a fresh read the pending damage definitely predates
        // the input: keep polling up to (but never past) its deadline.
        let soon = now + Duration::from_micros(250);
        if !output && matches!(self.damage, Damage::Clean | Damage::AwaitingRead { .. }) {
            // No pending frame. Keep the first read immediate and time
            // the fast follow-up from the most recent completed write.
            self.damage = Damage::AwaitingRead {
                until: soon,
                coalesce: false,
            };
            self.clock.next = None;
            return false;
        }
        // A write and its PTY reads can straddle the deadline. Pending
        // damage still identifies a burst; an old idle deadline does not.
        if let Some(next) = self.clock.next
            && (now < next || (output && self.damage != Damage::Clean))
        {
            if output && next <= soon {
                // Flush the near-due frame now, but don't count it as
                // the response. Even the next read can be queued output.
                // Allow for the synchronous AppKit draw in the handoff.
                // Bound this post-write read opportunity to 4 ms. This
                // doesn't delay a read or start a timer for a quiet PTY.
                self.damage = Damage::AwaitingRead {
                    until: now + Duration::from_millis(4),
                    // A lone earlier frame leaves a deadline too. Its
                    // first echo may be the only read, so draw it now.
                    coalesce: self.damage != Damage::Clean,
                };
                self.clock.next = None;
                return true;
            }
            self.damage = if output {
                Damage::AfterWrite
            } else {
                Damage::BeforeWrite
            };
            self.clock.next = Some(soon.min(next));
            return false;
        }
        self.ready(now, output, true)
    }

    fn ready(&mut self, now: Instant, output: bool, urgent: bool) -> bool {
        self.reserve_draw = false;
        if output {
            if !urgent {
                self.observe_output(now);
            }
            self.output_turns = self.output_turns.saturating_add(1);
            self.damage = match self.damage {
                Damage::AwaitingRead { until, .. } if now < until => Damage::AfterWrite,
                Damage::BeforeWrite | Damage::AfterWrite => Damage::AfterWrite,
                _ => Damage::Output,
            };
        } else {
            self.output_turns = 0;
            if matches!(self.damage, Damage::AwaitingRead { .. }) {
                return false;
            }
        }
        if !self.clock.ready(now, self.damage != Damage::Clean, urgent) {
            return false;
        }
        // A byte stream has no echo acknowledgement. Old damage cannot
        // contain the echo; even fresh reads can be queued output. In
        // the latter case allow one fast follow-up, then pace normally.
        let damage = std::mem::take(&mut self.damage);
        self.output_turns = 0;
        if !urgent && damage != Damage::Output {
            self.clock.next = (damage == Damage::AfterWrite).then(|| now + Self::BATCH);
        }
        // Keep the absolute cap until it is reached, even if queued
        // writes cause intervening projections. Never defer an immediate
        // read or let even a short batch overrun the original check.
        self.recheck = self.recheck.filter(|at| now < *at);
        if let (Some(next), Some(at)) = (self.clock.next, self.recheck)
            && at <= next
        {
            self.clock.next = Some(at);
            self.reserve_draw = true;
        }
        damage != Damage::Clean
    }
}

struct Pane {
    // At most one user action. Keep the unaccepted suffix, not a deadline
    // that would forcibly terminate a healthy but temporarily busy shell.
    /// What the program has not read yet. Taking from the front does not move the rest of a
    /// long paste.
    pending: VecDeque<u8>,
    source: Result<Source>,
    answer: CString,
    serial: u64,
    frames: Frames,
    size: [u16; 2],
    title: String,
    // Output may have advanced since the last frame sent to AppKit.
    history_sequence: u64,
    /// The number of the last search, and of the last change to the selection.
    asked: u32,
    marks: u32,
    /// The answer to a question for a link, until a frame takes it along.
    linked: Option<(u32, Option<crate::Link>)>,
    /// The shell ended, and the viewer knows. Its text stays until the pane closes.
    over: bool,
}

/// Action and wait work completed before a frame is rendered. `interactive` is
/// captured before an action can change the pending input suffix.
struct PreparedStep {
    interactive: bool,
    /// The viewer asked for the selected text.
    tells: bool,
    dirty: bool,
    drain: Drain,
    local_page: Option<HistoryRequest>,
}

/// Remote history can finish without rendering a frame: either its request was
/// written directly, or it already has an error page to return.
enum StepStart {
    Run(PreparedStep),
    Reply(Option<Value>),
}

impl Pane {
    fn prepare(&mut self, wake: RawFd, action: Option<Action>) -> Result<StepStart> {
        let interactive = action.is_some() || !self.pending.is_empty() || self.serial == 0;
        if let Some(Action::Find(_, _, number, _)) = &action {
            self.asked = *number;
        }
        let mut tells = false;
        if let Some(Action::Mark(number, marking)) = &action {
            self.marks = *number;
            tells = matches!(marking, Marking::Text);
        }
        let source = self.source.as_mut().map_err(|e| bad(&e.to_string()))?;
        if let (Some(Action::Link(number, view, row, column)), Source::Local(d)) =
            (&action, &mut *source)
        {
            self.linked = Some((*number, d.link(*view, (*row, *column))?));
        }
        let mut local_page = None;
        let mut drain = Drain::Full;
        let dirty = if let Some(Action::History(older)) = action {
            match source {
                Source::Local(_) => {
                    let (sequence, before) = older.unwrap_or((u64::MAX, u32::MAX));
                    local_page = Some(HistoryRequest {
                        ticket: 0,
                        sequence,
                        before,
                        limit: 32,
                    });
                    false
                }
                Source::Remote(h) => {
                    let page = kajo_client_core::earlier::page(h.core.replica.grid().meta[0]);
                    let result = match h.core.history.request(older, page as u16) {
                        Ok(q) => {
                            // A read must not retire an otherwise healthy attachment if
                            // the non-blocking relay input pipe is full. One atomic write.
                            let bytes = frame(PAGE, 0, &q.encode());
                            if let Some(w) = h.link.as_mut().and_then(|l| l.w.as_mut())
                                && w.write(&bytes).is_ok_and(|n| n == bytes.len())
                            {
                                return Ok(StepStart::Reply(None));
                            }
                            let _ = h.core.history.receive(&[], None);
                            Err(HistoryError::Unavailable)
                        }
                        Err("history expired") => Err(HistoryError::Expired),
                        Err(_) => Err(HistoryError::Unavailable),
                    };
                    return Ok(StepStart::Reply(Some(
                        json!({"history":history_event(page, result)}),
                    )));
                }
            }
        } else if let Some(action) = action {
            match source.act(action, &mut self.pending) {
                Ok(changed) => changed,
                Err(error) => match source {
                    // Closing input does not close the read half. Drain through
                    // EOF even when a queued resize lost the race to exit.
                    Source::Local(d) => {
                        if !d.ended() && d.status()?.is_none() {
                            return Err(error);
                        }
                        true
                    }
                    _ => return Err(error),
                },
            }
        } else {
            if self.serial > 0 || matches!(source, Source::Remote(_)) {
                drain = source.wait(wake, !self.pending.is_empty(), &self.frames)?;
            }
            false
        };
        Ok(StepStart::Run(PreparedStep {
            interactive,
            tells,
            dirty,
            drain,
            local_page,
        }))
    }

    fn step(&mut self, wake: RawFd, action: Option<Action>) -> Result<Option<Value>> {
        let PreparedStep {
            interactive,
            tells,
            dirty,
            drain,
            local_page,
        } = match self.prepare(wake, action)? {
            StepStart::Run(prepared) => prepared,
            StepStart::Reply(reply) => return Ok(reply),
        };
        let source = self.source.as_mut().map_err(|e| bad(&e.to_string()))?;
        let mut indices = Vec::new();
        let mut notice = None;
        let mut page = None;
        let mut text = Vec::new();
        let mut lines = Vec::new();
        let mut push = |y: usize, row: &view::PaintedRow| {
            indices.push(y);
            text.push(row.text.clone());
            lines.push(compact(&row.runs));
        };
        let mut exit = None;
        let mut reaped = false;
        let mut title_changed = false;
        let mut rang = false;
        let mut reserve_late = false;
        // Whether the view is above the running screen, by how many 256ths of a row
        // it starts below the top of one, and the row that shows at the bottom then.
        let (mut scrolled, mut part, mut below) = (false, 0, None);
        // A host does not say yet, and its programs' shapes do not come through either.
        let (mut place, mut blinks) = ((0, 0), true);
        // The match in view that a search stands on, and where it stands if it just ended.
        let (mut found, mut finds) = (None, None);
        // The number of the view, what it shows of the selection, and all its text if asked.
        let (mut view, mut marked, mut told) = (0, None, None);
        let (pid, pointer, cursor, ended, m) = match source {
            Source::Local(d) => {
                let running = d.desktop().status.is_none();
                let mut wrote = false;
                let mut moved = dirty || self.serial == 0;
                if !self.pending.is_empty() {
                    match d.try_input(self.pending.make_contiguous()) {
                        Ok(written) => {
                            self.pending.drain(..written);
                            wrote = self.pending.is_empty();
                        }
                        Err(e) => {
                            if d.status()?.is_none() && !d.ended() {
                                return Err(e);
                            }
                            self.pending.clear();
                            moved = true;
                        }
                    }
                }
                let output = drain.read(d, &mut self.frames)?;
                finds = d.find_step()?;
                moved |= finds.is_some();
                let ended = d.ended();
                if output || moved {
                    self.history_sequence += 1;
                }
                // Even an uninterrupted run of page requests must drain the
                // PTY and deliver fresh live frames between reads.
                if let Some(q) = local_page {
                    let data = crate::history_reply(&d.desktop().term, self.history_sequence, q);
                    page = Some(history_event(q.limit.into(), q.read(&data)));
                }
                let lifecycle = (ended && !self.over)
                    || finds.is_some()
                    || running != d.desktop().status.is_none();
                let changed = d.shows(output, moved)?;
                let now = Instant::now();
                let present = if wrote && !lifecycle {
                    self.frames.after_write(now, changed)
                } else {
                    self.frames.ready(
                        now,
                        changed || lifecycle,
                        (interactive && self.pending.is_empty()) || lifecycle,
                    )
                };
                if !present {
                    return Ok(page.map(|p| json!({"history":p})));
                }
                let mut status = d.status()?;
                if ended {
                    let end = Instant::now() + Duration::from_millis(250);
                    while status.is_none() && Instant::now() < end {
                        thread::sleep(Duration::from_millis(5));
                        status = d.status()?;
                    }
                }
                if ended && !self.over {
                    d.retire()?;
                    self.over = true;
                    // Nobody reads the rest, and it would hold up everything behind it.
                    self.pending.clear();
                }
                reaped = status.is_some();
                exit = status.and_then(|s| s.code());
                // A program that outlived its terminal is gone too now.
                let gone = self.over || status.is_some();
                let pid = if gone { 0 } else { d.pid() };
                let pointer = d.desktop().term.pointer()?;
                rang = d.take_bell();
                let title = d.desktop().term.title()?;
                if title != self.title {
                    self.title = title.into_owned();
                    title_changed = true;
                }
                let cut = d.present()?;
                let meta = cut.grid.meta;
                reserve_late = self.frames.presented(now, cut.damage, meta[1], meta[3]);
                for y in cut.repaint() {
                    let row = view::PaintedRow::at(cut.grid, y)
                        .ok_or_else(|| bad("invalid paint damage"))?;
                    push(y, &row);
                }
                (scrolled, part, found) = (cut.scrolled, cut.part, cut.found);
                (view, marked, place) = (cut.view, cut.marked, cut.place);
                blinks = cut.blinks;
                let mut meta = cut.grid.meta;
                if let Some(row) = cut.below {
                    if row.meta[5] == 1 {
                        (meta[3], meta[5]) = (meta[1], 1);
                    }
                    let row =
                        view::PaintedRow::at(row, 0).ok_or_else(|| bad("invalid row below"))?;
                    below = Some(compact(&row.runs));
                }
                // The numbers of CursorShape in client-app/Screen.swift.
                let cursor = match cut.shape {
                    None => 0,
                    Some(Shape::Block) => 1,
                    Some(Shape::Bar) => 2,
                    Some(Shape::Underline) => 3,
                };
                if tells {
                    told = Some(d.marked_text()?.unwrap_or_default());
                }
                (pid, pointer, cursor, ended, meta)
            }
            Source::Remote(h) => {
                let ready = h.receive()?;
                notice = h.notice.take();
                let limit = kajo_client_core::earlier::page(h.core.replica.grid().meta[0]);
                page = h.page.take().map(|page| history_event(limit, page));
                if !ready {
                    return Ok((notice.is_some() || page.is_some())
                        .then(|| json!({"notice":notice,"history":page})));
                }
                let m = h.core.replica.grid().meta;
                if let view::Status::Live { seq } = h.core.replica.status() {
                    self.history_sequence = seq;
                }
                let next = h.core.replica.painted_rows();
                for (y, row) in next.iter().enumerate() {
                    if self.size != m[..2]
                        || !h.previous.get(y).is_some_and(|old| Arc::ptr_eq(old, row))
                    {
                        push(y, row);
                    }
                }
                h.previous = next;
                (
                    0,
                    8,
                    0,
                    matches!(h.core.replica.status(), view::Status::Ended { .. }),
                    m,
                )
            }
        };
        self.serial += 1;
        let full = self.size != m[..2];
        self.size = [m[0], m[1]];
        let mut event = json!({
            "frame": self.serial, "pid": pid, "exit":exit, "reaped":reaped, "notice":notice, "pointer": pointer, "mouse": m[9],
            "keyboard": m[7],
            "scrollback": m[8], "alternate": m[4] != 0,
            "history_sequence": self.history_sequence,
            "history_available": match source {
                Source::Local(_) => true,
                Source::Remote(h) => h.core.history.available,
            },
            "columns": m[0], "rows": m[1], "cursor": [m[2],m[3]], "cursor_visible": m[5]==1, "cursor_shape": cursor,
            "cursor_blinks": blinks,
            "scrolled": scrolled, "part": part, "place": [place.0, place.1],
            "status": if ended {"ended"} else {"live"}, "text": text, "runs": lines,
        });
        if !full {
            event["changed"] = indices.into()
        }
        if let Some(row) = below {
            event["below"] = row;
        }
        if let Some([(top, left), (bottom, right)]) = found {
            event["match"] = json!([top, left, bottom, right]);
        }
        if let Some(finds) = finds {
            event["finds"] = json!([finds.at, finds.total, finds.more as u8]);
        }
        if self.asked > 0 {
            event["search"] = json!(self.asked);
        }
        event["view"] = json!(view);
        if self.marks > 0 {
            event["mark"] = json!(self.marks);
        }
        if let Some(marked) = marked {
            let at = marked
                .at
                .map(|[(top, left), (bottom, right)]| [top, left, bottom, right]);
            event["marked"] = json!(at.as_ref().map_or(&[][..], |at| &at[..]));
            event["beyond"] = json!(marked.cut);
        }
        if let Some(text) = told {
            // With the number of the request, as it can come with a later view.
            event["marked_text"] = json!((self.marks, text));
        }
        if let Some((number, link)) = self.linked.take() {
            event["link"] = match link {
                Some(link) => {
                    let [(top, left), (bottom, right)] = link.at;
                    json!([number, link.target, link.site, top, left, bottom, right])
                }
                None => json!([number]),
            };
        }
        if let Some(page) = page {
            event["history"] = page;
        }
        if title_changed {
            event["title"] = self.title.as_str().into();
        }
        if rang {
            event["bell"] = true.into();
        }
        // Private direct-view hint. This frame was due during the write,
        // before we've had a chance to gather the response.
        if self.frames.coalesce() {
            event["coalesce"] = true.into();
        }
        if reserve_late {
            event["reserve_draw"] = "late".into();
        } else if self.frames.reserve_draw {
            event["reserve_draw"] = "early".into();
        }
        Ok(Some(event))
    }
}

fn compact(runs: &[view::Run]) -> Value {
    let mut out = Vec::with_capacity(1 + 6 * runs.len());
    out.push(6.into());
    for r in runs {
        out.extend([
            r.x.into(),
            r.text.clone().into(),
            r.span.unwrap_or(0).into(),
            r.flags.into(),
        ]);
        for color in [r.fg, r.bg] {
            out.push(
                color
                    .map_or(-1, |[r, g, b]| i32::from_be_bytes([0, r, g, b]))
                    .into(),
            )
        }
    }
    Value::Array(out)
}

// SAFETY contract in pane.h: strings are borrowed for a call, the handle
// is confined to its owning worker, and the reply lasts until the next call.
#[unsafe(no_mangle)]
unsafe extern "C" fn kajo_pane_open(raw: *const c_char) -> *mut Pane {
    let source = serde_json::from_slice(unsafe { CStr::from_ptr(raw) }.to_bytes())
        .map_err(Into::into)
        .and_then(Source::open);
    Box::into_raw(Box::new(Pane {
        source,
        pending: VecDeque::new(),
        answer: CString::default(),
        serial: 0,
        frames: Frames::default(),
        size: [0, 0],
        title: String::new(),
        history_sequence: 0,
        asked: 0,
        marks: 0,
        linked: None,
        over: false,
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kajo_pane_pending(p: *const Pane) -> bool {
    !unsafe { &*p }.pending.is_empty()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn kajo_pane_step(p: *mut Pane, wake: i32, raw: *const c_char) -> *const c_char {
    let pane = unsafe { &mut *p };
    let result = (|| -> Result<_> {
        let action = if raw.is_null() {
            None
        } else {
            Some(serde_json::from_slice(
                unsafe { CStr::from_ptr(raw) }.to_bytes(),
            )?)
        };
        pane.step(wake, action)
    })();
    let value = match result {
        Ok(None) => return std::ptr::null(),
        Ok(Some(v)) => v,
        Err(e) => json!({"error":e.to_string()}),
    };
    pane.answer = CString::new(value.to_string()).expect("JSON escapes NULs");
    pane.answer.as_ptr()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn kajo_pane_close(p: *mut Pane) {
    drop(unsafe { Box::from_raw(p) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(mask: u64) -> RowSet {
        let mut set = RowSet::default();
        for y in (0..64).filter(|y| mask & (1 << y) != 0) {
            set.insert(y);
        }
        set
    }

    fn shell(script: &str) -> Result<Direct> {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        Direct::spawn(cmd)
    }

    fn pane(d: Direct) -> Pane {
        Pane {
            source: Ok(Source::Local(Box::new(d))),
            pending: VecDeque::new(),
            answer: CString::default(),
            serial: 0,
            frames: Frames::default(),
            size: [0, 0],
            title: String::new(),
            history_sequence: 0,
            asked: 0,
            marks: 0,
            linked: None,
            over: false,
        }
    }

    #[test]
    fn a_shell_keeps_as_many_rows_as_the_settings_say() -> Result<()> {
        let launch = json!({
            "program": "/bin/cat", "args": [], "directory": "/", "environment": {}, "keep": 0
        });
        let mut source = Source::open(serde_json::from_value(launch).unwrap())?;
        let after = |source: &mut Source| -> Result<usize> {
            let Source::Local(d) = source else {
                unreachable!()
            };
            d.desktop().term.feed(&b"line\r\n".repeat(9000));
            Ok(d.desktop().term.screen()?.history)
        };
        assert_eq!(after(&mut source)?, 0, "from the start");
        for rows in [5000, 500] {
            assert!(source.act(Action::Keep(rows), &mut VecDeque::new())?);
            let kept = after(&mut source)?;
            assert!(kept >= rows as usize, "{kept} rows");
        }
        Ok(())
    }

    // A datagram pair preserves block boundaries without a timing race.
    fn block_source() -> Result<(Direct, std::os::unix::net::UnixDatagram)> {
        let mut d = shell("exit 0")?;
        let (master, producer) = std::os::unix::net::UnixDatagram::pair()?;
        master.set_nonblocking(true)?;
        producer.set_nonblocking(true)?;
        d.desktop().master = std::os::fd::OwnedFd::from(master).into();
        Ok((d, producer))
    }

    #[test]
    fn only_a_view_that_the_user_left_alone_goes_back_from_a_dropped_search() -> Result<()> {
        // What the user does before the answer shows, and how the view then stays.
        for (action, scrolled) in [
            (None, true),
            (Some(Action::Scroll(-512)), true),
            (Some(Action::Place(512)), true),
            (Some(Action::Input("x".into())), false),
        ] {
            let mut d = Direct::spawn(Command::new("/bin/cat"))?;
            d.resize(20, 5)?;
            d.keep_rows(1000)?;
            d.desktop().term.feed(b"hit\r\n");
            d.desktop().term.feed(&b"row\r\n".repeat(60));
            d.scroll(-2560)?;
            let start = d.desktop().term.scrolled()?;
            let mut source = Source::Local(Box::new(d));
            let mut pending = VecDeque::new();
            source.act(Action::Find("hit".into(), true, 1, false), &mut pending)?;
            let Source::Local(d) = &mut source else {
                unreachable!()
            };
            while d.find_step()?.is_none() {}
            assert_ne!(
                d.desktop().term.scrolled()?,
                start,
                "the answer moved the view"
            );
            let left_alone = action.is_none();
            if let Some(action) = action {
                source.act(action, &mut pending)?;
            }
            let Source::Local(d) = &mut source else {
                unreachable!()
            };
            let before = d.desktop().term.scrolled()?;
            source.act(Action::Find(String::new(), true, 2, true), &mut pending)?;
            let Source::Local(d) = &mut source else {
                unreachable!()
            };
            assert_eq!(d.present()?.scrolled, scrolled);
            let stays = if left_alone { start } else { before };
            assert_eq!(d.desktop().term.scrolled()?, stays);
            // Dropped before it looked at all: no answer comes later either.
            source.act(Action::Find("hit".into(), true, 3, false), &mut pending)?;
            source.act(Action::Find(String::new(), true, 4, true), &mut pending)?;
            let Source::Local(d) = &mut source else {
                unreachable!()
            };
            assert!(!d.searching() && d.find_step()?.is_none());
            assert_eq!(d.desktop().term.scrolled()?, stays);
        }
        Ok(())
    }

    #[test]
    fn a_packed_stream_wakes_for_output_but_gives_the_queue_priority() -> Result<()> {
        let (direct, producer) = block_source()?;
        let mut source = Source::Local(Box::new(direct));
        let (mut reader, mut writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        let wake = reader.as_raw_fd();
        let mut frames = Frames {
            output_turns: 4,
            damage: Damage::Output,
            clock: FrameClock {
                next: Some(Instant::now() + Duration::from_secs(5)),
            },
            ..Frames::default()
        };
        assert_eq!(source.wait(wake, false, &frames)?, Drain::One);
        assert_eq!(
            wait_for_input(wake, frames.stream_wait(), Some(libc::FD_SETSIZE as RawFd))?,
            Drain::One
        );
        // A paced write can arrive as a full block plus a short tail.
        // The tail must break the run, even just before the threshold.
        let run = [1024; Frames::PACKED_RUN as usize];
        for size in run.into_iter().skip(1).chain([128]).chain(run) {
            producer.send(&[b'a'; 1024][..size])?;
            let drain = source.wait(wake, false, &frames)?;
            assert_eq!(drain, Drain::One);
            let Source::Local(d) = &mut source else {
                unreachable!()
            };
            assert!(drain.read(d, &mut frames)?);
        }
        assert_eq!(source.wait(wake, false, &frames)?, Drain::One);
        producer.send(&[b'a'; 1024])?;
        let drain = source.wait(wake, false, &frames)?;
        assert_eq!(drain, Drain::Burst);
        let Source::Local(d) = &mut source else {
            unreachable!()
        };
        assert!(drain.read(d, &mut frames)?);
        assert!(frames.packed_reads >= Frames::PACKED_RUN);
        producer.send(b"tail")?;
        writer.write_all(b"x")?;
        assert_eq!(source.wait(wake, false, &frames)?, Drain::Full);
        let mut edge = [0];
        reader.read_exact(&mut edge)?;
        assert_eq!(edge, *b"x");
        let drain = source.wait(wake, false, &frames)?;
        assert_eq!(drain, Drain::Burst);
        let Source::Local(d) = &mut source else {
            unreachable!()
        };
        assert!(drain.read(d, &mut frames)?);
        assert_eq!(frames.packed_reads, 0);
        producer.send(b"more")?;
        assert_eq!(source.wait(wake, false, &frames)?, Drain::One);
        frames.packed_reads = Frames::PACKED_RUN;
        writer.shutdown(std::net::Shutdown::Write)?;
        assert_eq!(source.wait(wake, false, &frames)?, Drain::Full);
        Ok(())
    }

    #[test]
    fn only_a_packed_timed_read_shortens_the_next_stream_wait() -> Result<()> {
        let (mut d, producer) = block_source()?;
        let mut frames = Frames::default();
        assert_eq!(frames.stream_wait(), Frames::BATCH);
        producer.send(&[b'a'; 1024])?;
        assert!(Drain::One.read(&mut d, &mut frames)?);
        assert!(!frames.stream_wait().is_zero());
        assert!(frames.stream_wait() < Frames::BATCH);
        producer.send(b"b")?;
        assert!(Drain::One.read(&mut d, &mut frames)?);
        assert_eq!(frames.stream_wait(), Frames::BATCH);
        producer.send(&[b'c'; 1024])?;
        assert!(Drain::One.read(&mut d, &mut frames)?);
        assert!(!Drain::One.read(&mut d, &mut frames)?);
        assert_eq!(frames.stream_wait(), Frames::BATCH);
        Ok(())
    }

    #[test]
    fn a_run_of_tiny_reads_ends_fast_start_but_one_short_tail_does_not() -> Result<()> {
        let (mut d, producer) = block_source()?;
        let now = Instant::now();
        let mut frames = Frames::default();
        frames.ready(now, true, false);
        frames.ready(now, true, false);
        let decision = |f: &Frames| f.after_poll(now, libc::POLLIN, 0, false);
        producer.send(b"x")?;
        assert!(Drain::Burst.read(&mut d, &mut frames)?);
        assert_eq!(decision(&frames), Drain::Burst);
        for _ in 0..8 {
            producer.send(b"x")?;
        }
        assert!(Drain::Burst.read(&mut d, &mut frames)?);
        assert_eq!(decision(&frames), Drain::Batch);
        frames.ready(now + Duration::from_secs(1), true, false);
        frames.ready(now + Duration::from_secs(1), true, false);
        assert_eq!(
            frames.after_poll(now + Duration::from_secs(1), libc::POLLIN, 0, false),
            Drain::Burst
        );
        Ok(())
    }

    #[test]
    fn only_a_readable_burst_without_pending_work_can_retry_a_short_gap() -> Result<()> {
        let mut d = shell("exit 0")?;
        let (master, mut producer) = UnixStream::pair()?;
        master.set_nonblocking(true)?;
        d.desktop().master = std::os::fd::OwnedFd::from(master).into();
        let mut source = Source::Local(Box::new(d));
        let (reader, mut writer) = UnixStream::pair()?;
        let wake = reader.as_raw_fd();
        producer.write_all(b"output")?;
        let later = Instant::now() + Duration::from_secs(5);
        let mut frames = Frames {
            clock: FrameClock { next: Some(later) },
            batch_after: Some(later),
            damage: Damage::Output,
            ..Frames::default()
        };
        assert_eq!(source.wait(wake, true, &frames)?, Drain::Full);
        frames.recheck = Some(later);
        assert_eq!(source.wait(wake, false, &frames)?, Drain::Full);
        frames.recheck = None;
        frames.late_check = Some(later);
        assert_eq!(source.wait(wake, false, &frames)?, Drain::Full);
        frames.late_check = None;
        let drain = source.wait(wake, false, &frames)?;
        assert_eq!(drain, Drain::Burst);
        writer.write_all(b"x")?;
        assert_eq!(source.wait(wake, false, &frames)?, Drain::Full);
        let Source::Local(mut direct) = source else {
            unreachable!()
        };
        assert!(drain.read(&mut direct, &mut frames)?);
        assert!(!Drain::Burst.read(&mut direct, &mut frames)?);
        Ok(())
    }

    #[test]
    fn only_a_streaming_timeout_limits_reads_and_leaves_the_queue_edge_alone() -> Result<()> {
        for packed_reads in [0, Frames::PACKED_RUN] {
            let frames = Frames {
                packed_reads,
                ..Frames::default()
            };
            check_queue_edge(frames.stream_wait())?;
        }
        Ok(())
    }

    fn check_queue_edge(delay: Duration) -> Result<()> {
        let (mut reader, mut writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        assert_eq!(wait_for_input(reader.as_raw_fd(), delay, None)?, Drain::One);
        writer.write_all(b"x")?;
        assert_eq!(
            wait_for_input(reader.as_raw_fd(), delay, None)?,
            Drain::Full
        );
        let mut edge = [0];
        reader.read_exact(&mut edge)?;
        assert_eq!(&edge, b"x");
        // A concurrent fork can hold a duplicate until exec. Signal EOF
        // on the socket itself rather than depending on the last close.
        writer.shutdown(std::net::Shutdown::Write)?;
        assert_eq!(
            wait_for_input(reader.as_raw_fd(), delay, None)?,
            Drain::Full
        );
        assert_eq!(reader.read(&mut edge)?, 0);
        Ok(())
    }

    #[test]
    fn a_streaming_timeout_reads_the_last_block_before_consuming_eof() -> Result<()> {
        // Darwin can hold the shell in close until its PTY is drained.
        // Use a stream pair to queue data and EOF together deterministically.
        let mut direct = shell("exit 23")?;
        let end = Instant::now() + Duration::from_secs(3);
        while direct.status()?.is_none() {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
        let (master, mut writer) = UnixStream::pair()?;
        master.set_nonblocking(true)?;
        writer.write_all(b"last")?;
        writer.shutdown(std::net::Shutdown::Write)?;
        direct.desktop().master = std::os::fd::OwnedFd::from(master).into();
        let mut p = pane(direct);
        let (reader, _writer) = UnixStream::pair()?;
        // Start inside an existing frame, with ample slack on a busy host.
        p.serial = 1;
        p.frames.damage = Damage::Output;
        p.frames.output_turns = 4;
        p.frames.clock.next = Some(Instant::now() + Duration::from_secs(3));
        assert!(p.step(reader.as_raw_fd(), None)?.is_none());
        let frame = p.step(reader.as_raw_fd(), None)?.unwrap();
        assert_eq!(frame["text"][0], "last");
        assert_eq!(frame["status"], "ended");
        assert_eq!(frame["exit"], 23);
        Ok(())
    }

    #[test]
    fn a_streaming_pane_delivers_the_final_row_and_exit() -> Result<()> {
        let mut direct = shell("seq -f '%.0f' 1 50000 && printf tail && exit 23")?;
        let deadline = Instant::now() + Duration::from_secs(8);
        // Force one successful single-block turn without relying on the
        // scheduler to fit four preceding turns into an 8 ms frame.
        while !Drain::One.read(&mut direct, &mut Frames::default())? {
            assert!(Instant::now() < deadline, "missing first block");
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!direct.ended());
        let mut p = pane(direct);
        let (reader, _writer) = UnixStream::pair()?;
        let mut tail = false;
        loop {
            assert!(Instant::now() < deadline, "stream never finished");
            let Some(frame) = p.step(reader.as_raw_fd(), None)? else {
                continue;
            };
            // The final event can be a status-only patch.
            tail |= frame["text"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row == "tail");
            if frame["status"] == "ended" {
                assert!(tail);
                assert_eq!(frame["exit"], 23);
                return Ok(());
            }
        }
    }

    #[test]
    fn a_shell_that_ended_can_be_read_searched_and_copied() -> Result<()> {
        let mut p = pane(shell("seq -f 'line %.0f' 1 200; printf last; exit 23")?);
        let (reader, mut writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        let fd = reader.as_raw_fd();
        let until = Instant::now() + Duration::from_secs(8);
        let end = loop {
            assert!(Instant::now() < until, "it never ended");
            match p.step(fd, None)? {
                Some(frame) if frame["status"] == "ended" => break frame,
                _ => (),
            }
        };
        assert_eq!(end["pid"], 0);
        // Nothing is left of the program, and nothing wakes the pane but its viewer.
        let Ok(Source::Local(d)) = &mut p.source else {
            unreachable!()
        };
        assert!(d.desktop().child.try_wait()?.is_some());
        let device = |of: std::fs::Metadata| std::os::unix::fs::MetadataExt::rdev(&of);
        assert_eq!(
            device(d.desktop().master.metadata()?),
            device(std::fs::metadata("/dev/null")?),
            "the terminal is still open"
        );
        let asleep = Instant::now();
        let viewer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(700));
            writer.write_all(&[1]).map(|()| writer)
        });
        assert!(p.step(fd, None)?.is_none(), "a frame without news");
        assert!(asleep.elapsed() >= Duration::from_millis(690), "it woke");
        let _writer = viewer.join().unwrap()?;
        assert_eq!((&reader).read(&mut [0])?, 1);

        let up = p.step(fd, Some(Action::Scroll(-50 * 256)))?.unwrap();
        assert_eq!(up["status"], "ended");
        assert_eq!(up["place"][0], 50);
        let rows = up["text"].as_array().unwrap();
        assert!(rows.iter().any(|row| row == "line 140"), "{rows:?}");
        p.step(fd, Some(Action::Mark(1, Marking::All)))?;
        let told = p.step(fd, Some(Action::Mark(2, Marking::Text)))?.unwrap();
        let text = told["marked_text"][1].as_str().unwrap();
        assert!(text.starts_with("line 1\nline 2\n") && text.ends_with("line 200\nlast"));
        // A narrower window wraps it anew.
        let size = p.step(fd, Some(Action::Size(10, 30)))?.unwrap();
        assert_eq!((&size["columns"], &size["rows"]), (&json!(10), &json!(30)));
        let mut found = p.step(fd, Some(Action::Find("line 17".into(), true, 1, false)))?;
        while found.as_ref().is_none_or(|frame| frame["finds"].is_null()) {
            assert!(Instant::now() < until, "the search never ended");
            found = p.step(fd, None)?;
        }
        // Lines 17 and 170 to 179.
        assert_eq!(found.unwrap()["finds"], json!([1, 11, 0]));
        // A key that was on its way when the shell ended.
        p.step(fd, Some(Action::Paste("late".into())))?;
        assert!(p.pending.is_empty());
        Ok(())
    }

    /// A pane whose terminal is a socket, to choose what it reads and when it ends.
    /// The real terminal comes along: without it the program would be hung up.
    fn wired(script: &str) -> Result<(Pane, UnixStream, std::fs::File)> {
        let mut direct = shell(script)?;
        let (master, far) = UnixStream::pair()?;
        master.set_nonblocking(true)?;
        let master = std::os::fd::OwnedFd::from(master).into();
        let real = std::mem::replace(&mut direct.desktop().master, master);
        let mut p = pane(direct);
        p.serial = 1;
        Ok((p, far, real))
    }

    #[test]
    fn input_that_was_only_partly_written_does_not_outlive_the_shell() -> Result<()> {
        let (mut p, far, _real) = wired("exec sleep 60")?;
        let (reader, _writer) = UnixStream::pair()?;
        // The program does not read, and then it ends in the turn that tries to write.
        let Ok(Source::Local(d)) = &mut p.source else {
            unreachable!()
        };
        while d.try_input(b"x")? == 1 {}
        p.pending = b"x".to_vec().into();
        far.shutdown(std::net::Shutdown::Write)?;
        let end = p
            .step(reader.as_raw_fd(), Some(Action::Scroll(0)))?
            .unwrap();
        assert_eq!(end["status"], "ended");
        // While input waits, the pane listens to nothing else.
        assert!(p.pending.is_empty());
        Ok(())
    }

    #[test]
    fn a_size_told_the_moment_the_shell_ends_still_counts() -> Result<()> {
        for unread in [false, true] {
            // A socket has no size, as a terminal without programs may not.
            let (mut p, _far, _real) = wired("sleep .3")?;
            let Ok(Source::Local(d)) = &mut p.source else {
                unreachable!()
            };
            if unread {
                let last = (0..100).map(|_| d.try_input(&[b'x'; 5000]).unwrap());
                let last = last.into_iter().find(|written| *written < 5000);
                assert!(last.is_some(), "it takes everything");
            }
            // It ended, and nobody has asked yet.
            let mut info = unsafe { std::mem::zeroed() };
            let ended = libc::WEXITED | libc::WNOWAIT;
            let pid = d.desktop().child.id();
            assert_eq!(
                unsafe { libc::waitid(libc::P_PID, pid, &mut info, ended) },
                0
            );
            assert!(d.desktop().status.is_none());
            for (columns, rows) in [(50, 30), (40, 20)] {
                d.resize(columns, rows)?;
                assert_eq!(d.present()?.grid.meta[..2], [columns, rows]);
            }
        }
        // One that did not end needs a terminal.
        let (mut p, _far, _real) = wired("exec sleep 60")?;
        let Ok(Source::Local(d)) = &mut p.source else {
            unreachable!()
        };
        assert!(d.resize(50, 30).is_err());
        Ok(())
    }

    /// Kajo ended it, so there is no exit of its own to tell of.
    #[test]
    fn a_program_that_closes_its_terminal_and_stays_is_gone_with_the_last_frame() -> Result<()> {
        let (mut p, far, _real) = wired("exec sleep 60")?;
        let Ok(Source::Local(d)) = &mut p.source else {
            unreachable!()
        };
        assert!(d.retire().is_err(), "it let go of a running program");
        let child = d.pid() as i32;
        far.shutdown(std::net::Shutdown::Write)?;
        let (reader, _writer) = UnixStream::pair()?;
        let until = Instant::now() + Duration::from_secs(5);
        let end = loop {
            assert!(Instant::now() < until, "it never ended");
            match p.step(reader.as_raw_fd(), None)? {
                Some(frame) if frame["status"] == "ended" => break frame,
                _ => (),
            }
        };
        assert_eq!((&end["pid"], &end["reaped"]), (&json!(0), &json!(false)));
        assert_eq!(unsafe { libc::kill(child, 0) }, -1, "it still runs");
        Ok(())
    }

    #[test]
    fn a_size_told_after_the_shell_but_before_its_end_still_counts() -> Result<()> {
        let (mut p, far, _real) = wired("exit 0")?;
        let (reader, _writer) = UnixStream::pair()?;
        let Ok(Source::Local(d)) = &mut p.source else {
            unreachable!()
        };
        let until = Instant::now() + Duration::from_secs(3);
        while d.status()?.is_none() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
        // Another program still holds the terminal.
        for size in [(50, 30), (40, 20)] {
            p.step(reader.as_raw_fd(), Some(Action::Size(size.0, size.1)))?;
        }
        far.shutdown(std::net::Shutdown::Write)?;
        let end = loop {
            assert!(Instant::now() < until, "it never ended");
            match p.step(reader.as_raw_fd(), None)? {
                Some(frame) if frame["status"] == "ended" => break frame,
                _ => (),
            }
        };
        assert_eq!((&end["columns"], &end["rows"]), (&json!(40), &json!(20)));
        Ok(())
    }

    #[test]
    fn desktop_drains_reap_the_shell_and_keep_its_last_row() -> Result<()> {
        let mut d = shell("printf final; exit 23")?;
        let end = Instant::now() + Duration::from_secs(3);
        while !d.ended() || d.desktop().status.is_none() {
            assert!(Instant::now() < end, "missing exit or PTY end");
            if !d.drain_desktop()? {
                thread::sleep(Duration::from_millis(1));
            }
        }
        assert_eq!(d.desktop().status.unwrap().code(), Some(23));
        assert_eq!(view::text(&d.snapshot()?)[0], "final");
        Ok(())
    }

    #[test]
    fn a_fresh_burst_drains_immediately_then_batches_until_quiet() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut frames = Frames::default();
        let batch = |f: &Frames, now| f.after_poll(now, libc::POLLIN, 0, false) == Drain::Batch;
        assert!(frames.ready(t, true, false));
        for ms in 1..=4 {
            assert!(!frames.ready(at(ms), true, false));
        }
        assert!(!batch(&frames, at(4)));
        assert!(!frames.streaming(at(4)));

        // Projecting frames must not keep granting another fast start.
        for ms in 5..=28 {
            frames.ready(at(ms), true, false);
        }
        assert!(batch(&frames, at(28)));
        assert!(frames.streaming(at(28)));
        // A single dry drain isn't an idle period.
        assert!(!frames.ready(at(29), false, false));
        assert!(!frames.ready(at(30), true, false));
        assert!(batch(&frames, at(30)));

        assert!(frames.ready(at(110), true, false));
        assert!(!frames.ready(at(111), true, false));
        assert!(!batch(&frames, at(111)));
    }

    #[test]
    fn only_a_sustained_stream_can_batch_before_the_next_readable_edge() {
        let start = Instant::now();
        let t = start + Duration::from_millis(32);
        let at = |us| t + Duration::from_micros(us);
        let mut frames = Frames::default();
        assert!(frames.ready(start, true, false));
        assert!(frames.ready(t, true, false));
        assert!(!frames.ready(at(50), true, false));
        assert!(!frames.streaming(at(50)));
        for us in (100..=500).step_by(50) {
            assert!(!frames.ready(at(us), true, false));
        }
        assert!(frames.streaming(at(500)));
        assert!(!frames.streaming(at(7950)));
        assert!(!frames.ready(at(550), false, false));
        assert!(!frames.streaming(at(550)));
        for us in (600..=1000).step_by(50) {
            assert!(!frames.ready(at(us), true, false));
        }
        assert!(frames.streaming(at(1000)));
        assert!(frames.ready(at(8000), true, false));
        assert!(!frames.ready(at(8100), true, false));
        assert!(!frames.streaming(at(8100)));
        assert!(!frames.after_write(at(8110), false));
        for us in 8111..8120 {
            assert!(!frames.ready(at(us), true, false));
        }
        assert!(!frames.streaming(at(8120)));
    }

    #[test]
    fn after_fast_start_only_wait_for_more_output_when_readable() {
        let start = Instant::now();
        let t = start + Duration::from_millis(32);
        let mut frames = Frames::default();
        assert!(frames.ready(start, true, false));
        let burst = |f: &Frames| f.after_poll(t, libc::POLLIN, 0, false) == Drain::Batch;
        assert!(!burst(&frames));
        assert!(frames.ready(t, true, false));
        assert!(!burst(&frames));
        assert!(!frames.ready(t, true, false));
        assert!(burst(&frames));
        for (pty, wake, writing) in [
            (0, 0, false),
            (libc::POLLIN | libc::POLLHUP, 0, false),
            (libc::POLLIN, libc::POLLIN, false),
            (libc::POLLIN, libc::POLLHUP, false),
            (libc::POLLIN, 0, true),
        ] {
            assert_eq!(frames.after_poll(t, pty, wake, writing), Drain::Full);
        }
        assert_eq!(
            frames.after_poll(t + Duration::from_micros(7999), libc::POLLIN, 0, false),
            Drain::Full
        );
        assert!(frames.ready(t, false, true));
        assert!(!burst(&frames));
    }

    #[test]
    fn a_write_during_a_flood_brings_forward_one_frame_for_the_echo() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        assert!(!frames.ready(t, true, false));
        // The outstanding damage predates the write. A subsequent read
        // can carry the response; a silent program must not strand it.
        assert!(!frames.after_write(t, false));
        assert_eq!(frames.timeout(t, 500), 1);
        assert!(!frames.ready(t + Duration::from_micros(100), true, false));
        let due = t + Duration::from_micros(250);
        assert!(frames.ready(due, false, false));
        assert!(!frames.ready(due, true, false));
        // Never push a near-due frame back, even for repeated input.
        assert!(frames.after_write(due + Duration::from_micros(7900), true));
        assert!(frames.ready(due + Duration::from_micros(7910), true, false));
        assert!(!frames.after_write(due + Duration::from_millis(8), false));
        assert!(frames.ready(due + Duration::from_millis(8), true, false));
    }

    #[test]
    fn flushing_only_pre_write_damage_cannot_throttle_a_late_echo() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        assert!(!frames.ready(t, true, false));
        assert!(!frames.after_write(t, false));
        assert!(!frames.ready(t + Duration::from_micros(150), false, false));
        assert!(frames.ready(t + Duration::from_micros(250), false, false));
        assert!(frames.ready(t + Duration::from_micros(300), true, false));
        assert!(!frames.ready(t + Duration::from_micros(310), true, false));
    }

    #[test]
    fn a_read_after_input_may_still_precede_the_echo() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        assert!(!frames.after_write(t, true));
        let due = t + Duration::from_micros(250);
        assert!(frames.ready(due, true, false));
        // One more read can carry the actual response. Do not spend a
        // full frame interval waiting for it, or unpace the whole flood.
        assert!(frames.ready(due + Duration::from_micros(100), true, false));
        assert!(!frames.ready(due + Duration::from_millis(1), true, false));
    }

    #[test]
    fn late_reader_gets_one_more_frame_only_while_the_same_region_scrolls() {
        let t = Instant::now();
        let write = t + Duration::from_millis(1);
        let at = |us| write + Duration::from_micros(us);
        for (before, first, check, late) in [
            (0b110, 0b110, 0b110, true),
            (0b010, 0b110, 0b010, true),
            (0b110, 0b010, 0b110, true),
            (0b100, 0b100, 0b100, false),
            (0b110, 0b111, 0b110, false),
            (0b110, 0b110, 0b111, false),
            (0b111, 0b111, 0b111, false),
            (0, 0, 0, false),
        ] {
            let mut frames = Frames::default();
            assert!(frames.ready(t, true, false));
            assert!(!frames.presented(t, rows(before), 3, 2));
            assert!(!frames.ready(t, true, false));
            assert!(!frames.after_write(write, true));
            for us in [250, 700] {
                assert!(frames.ready(at(us), true, false));
                assert!(!frames.presented(at(us), rows(first), 3, 2));
            }
            assert!(frames.ready(at(2000), true, false));
            assert_eq!(frames.presented(at(2000), rows(check), 3, 2), late);
            assert_eq!(frames.timeout(at(2000), 500), 500);
            assert!(!frames.ready(at(5499), true, false));
            assert_eq!(frames.ready(at(5500), true, false), late);
            if late {
                assert!(!frames.presented(at(5500), rows(check), 3, 2));
                assert!(!frames.ready(at(13499), true, false));
                assert!(frames.ready(at(13500), false, false));
            }
        }
    }

    #[test]
    fn a_cursor_bouncing_between_rows_is_not_a_scrolling_region() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        assert!(!frames.presented(t, rows(0b110), 3, 1));
        assert!(!frames.ready(t, true, false));
        let write = t + Duration::from_millis(1);
        assert!(!frames.after_write(write, true));
        // The painter must refresh both the old and new cursor rows.
        for (us, cursor) in [(250, 2), (700, 1), (2000, 2)] {
            let now = write + Duration::from_micros(us);
            assert!(frames.ready(now, true, false));
            assert!(!frames.presented(now, rows(0b110), 3, cursor));
        }
        assert!(!frames.ready(write + Duration::from_micros(5500), true, false));
    }

    #[test]
    fn another_write_cannot_postpone_a_reserved_late_frame() {
        let t = Instant::now();
        let at = |us: u64| t + Duration::from_micros(1000 + us);
        for (pending, second) in [(false, 2100), (true, 2100), (true, 4500)] {
            let mut frames = Frames::default();
            assert!(frames.ready(t, true, false));
            assert!(!frames.presented(t, rows(0b110), 3, 2));
            assert!(!frames.ready(t, true, false));
            assert!(!frames.after_write(at(0), true));
            for us in [250, 700, 2000] {
                assert!(frames.ready(at(us), true, false));
                assert_eq!(frames.presented(at(us), rows(0b110), 3, 2), us == 2000);
            }
            if pending {
                assert!(!frames.ready(at(second - 1), true, false));
            }
            assert!(!frames.after_write(at(second), true));
            for us in [second + 250, second + 700] {
                assert!(frames.ready(at(us), true, false));
                frames.presented(at(us), rows(0b110), 3, 2);
            }
            if pending && second == 2100 {
                assert!(frames.ready(at(4100), true, false));
                frames.presented(at(4100), rows(0b110), 3, 2);
            }
            assert!(!frames.ready(at(5499), true, false));
            assert!(frames.ready(at(5500), false, false));
            assert!(!frames.presented(at(5500), rows(0b110), 3, 2));
            if second == 4500 {
                // A late frame for the first key can precede the second echo.
                assert!(frames.reserve_draw);
                assert!(!frames.ready(at(5800), true, false));
                assert!(frames.ready(at(6500), false, false));
                assert!(!frames.reserve_draw);
            }
        }
    }

    #[test]
    fn two_early_flood_frames_can_both_precede_the_child_read() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        assert!(!frames.ready(t, true, false));
        let write = t + Duration::from_millis(1);
        assert!(!frames.after_write(write, true));
        // The program keeps printing for a millisecond before it reads
        // the key. Both of these frames are necessarily older output.
        assert!(frames.ready(write + Duration::from_micros(250), true, false));
        assert!(frames.ready(write + Duration::from_micros(700), true, false));
        assert!(frames.reserve_draw);
        assert_eq!(frames.timeout(write + Duration::from_millis(1), 500), 500);
        assert!(!frames.ready(write + Duration::from_micros(1100), true, false));
        let check = write + Duration::from_millis(2);
        assert!(frames.ready(check, false, false));
        assert!(!frames.reserve_draw);
        // The extra chance is consumed once. Resume the flood limit.
        assert!(!frames.ready(check + Duration::from_millis(7), true, false));
        assert!(frames.ready(check + Duration::from_millis(8), false, false));
    }

    #[test]
    fn queued_writes_keep_the_first_flood_recheck_without_renewing_it() {
        let t = Instant::now();
        let write = t + Duration::from_millis(1);
        for count in 2..=16 {
            let mut frames = Frames::default();
            assert!(frames.ready(t, true, false));
            assert!(!frames.ready(t, true, false));
            assert!(!frames.after_write(write, true));
            // A second queued action flushes the pending frame, but
            // neither write has been read by the child yet.
            assert!(frames.after_write(write + Duration::from_micros(100), true));
            assert!(frames.coalesce());
            if count == 2 {
                assert!(frames.ready(write + Duration::from_micros(400), true, false));
            } else {
                for n in 3..=count {
                    assert!(frames.after_write(write + Duration::from_micros(50 * n), true));
                }
            }
            assert!(frames.ready(write + Duration::from_micros(900), true, false));
            assert!(frames.reserve_draw, "{count} queued writes");
            assert!(!frames.ready(write + Duration::from_micros(1500), true, false));
            assert!(frames.ready(write + Duration::from_millis(2), false, false));
            assert!(!frames.reserve_draw);
        }
    }

    #[test]
    fn a_write_after_the_draw_reservation_cannot_postpone_the_original_check() {
        let t = Instant::now();
        let write = t + Duration::from_millis(1);
        for late in [false, true] {
            let mut frames = Frames::default();
            assert!(frames.ready(t, true, false));
            assert!(!frames.ready(t, true, false));
            assert!(!frames.after_write(write, true));
            let at = |us| write + Duration::from_micros(us);
            assert!(frames.ready(at(250), true, false));
            assert!(frames.ready(at(700), true, false));
            assert!(frames.reserve_draw);
            assert!(!frames.ready(at(800), true, false));
            if late {
                assert!(frames.after_write(at(1900), true));
                assert!(frames.ready(at(1990), true, false));
            } else {
                assert!(!frames.after_write(at(1000), true));
                assert!(frames.ready(at(1250), true, false));
                assert!(frames.ready(at(1500), true, false));
            }
            assert!(!frames.ready(at(1999), true, false));
            assert!(frames.ready(at(2000), false, false));
            assert!(!frames.reserve_draw);
            assert!(!frames.ready(at(3000), true, false));
        }
    }

    #[test]
    fn a_write_just_before_the_deadline_can_beat_the_echo_twice() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        assert!(!frames.ready(t, true, false));
        let write = t + Duration::from_micros(7820);
        // The near-due frame and a fresh read both contain older output.
        assert!(frames.after_write(write, true));
        assert_eq!(frames.timeout(write, 500), 500);
        assert!(frames.ready(write + Duration::from_micros(307), true, false));
        // The child only read the key after those two frames.
        assert!(frames.ready(write + Duration::from_micros(550), true, false));
        assert!(!frames.ready(write + Duration::from_millis(1), true, false));
    }

    #[test]
    fn only_a_near_due_frame_with_prior_damage_can_defer_its_draw() {
        let t = Instant::now();
        for burst in [false, true] {
            let mut frames = Frames::default();
            assert!(frames.ready(t, true, false));
            if burst {
                assert!(!frames.ready(t, true, false));
            }
            assert!(frames.after_write(t + Duration::from_micros(7800), true));
            assert_eq!(frames.coalesce(), burst);
            assert!(frames.ready(t + Duration::from_millis(9), true, false));
            assert!(!frames.coalesce());
        }
    }

    #[test]
    fn crossing_the_deadline_during_a_write_keeps_the_burst_follow_up() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        assert!(!frames.ready(t, true, false));
        let write = t + Duration::from_micros(8009);
        assert!(frames.after_write(write, true));
        assert_eq!(frames.timeout(write, 500), 500);
        assert!(frames.ready(write + Duration::from_micros(1200), true, false));
        assert!(frames.ready(write + Duration::from_micros(2400), true, false));
        assert!(!frames.ready(write + Duration::from_millis(3), true, false));
    }

    #[test]
    fn an_expired_deadline_without_damage_is_not_a_burst() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        let write = t + Duration::from_secs(1);
        assert!(frames.after_write(write, true));
        assert!(frames.ready(write + Duration::from_micros(100), true, false));
        assert!(!frames.ready(write + Duration::from_micros(200), true, false));
    }

    #[test]
    fn painting_a_near_due_frame_does_not_consume_the_fast_follow_up() {
        for (delay, follow_up) in [(1200, true), (4000, false)] {
            let t = Instant::now();
            let mut frames = Frames::default();
            assert!(frames.ready(t, true, false));
            let write = t + Duration::from_micros(7800);
            assert!(frames.after_write(write, true));
            // The synchronous handoff can include painting the first frame.
            let resumed = write + Duration::from_micros(delay);
            assert!(!frames.ready(resumed, false, false));
            assert!(frames.ready(resumed, true, false));
            assert_eq!(
                frames.ready(resumed + Duration::from_micros(100), true, false),
                follow_up
            );
            assert!(!frames.ready(resumed + Duration::from_millis(1), true, false));
        }
    }

    #[test]
    fn a_clean_write_during_a_burst_allows_a_fast_second_read() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        assert!(!frames.after_write(t, false));
        assert_eq!(frames.timeout(t, 500), 500);
        assert!(!frames.ready(t, false, false));
        assert!(frames.ready(t + Duration::from_micros(50), true, false));
        assert!(frames.ready(t + Duration::from_micros(100), true, false));
        assert!(!frames.ready(t + Duration::from_micros(150), true, false));
    }

    #[test]
    fn successive_clean_writes_follow_the_latest_input_without_scheduling_a_draw() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        assert!(!frames.after_write(t, false));
        assert!(!frames.after_write(t + Duration::from_micros(200), false));
        assert_eq!(frames.timeout(t, 500), 500);
        assert!(frames.ready(t + Duration::from_micros(300), true, false));
        assert!(frames.ready(t + Duration::from_micros(350), true, false));
        assert!(!frames.ready(t + Duration::from_micros(400), true, false));
    }

    #[test]
    fn input_never_renews_a_pending_frame_deadline() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        // A read just after writing can still be queued output.
        assert!(!frames.after_write(t, true));
        let due = t + Duration::from_micros(250);
        assert!(!frames.after_write(due - Duration::from_micros(10), false));
        assert!(frames.after_write(due, false));
        // With no recent stream, the first echo remains immediate.
        assert!(frames.after_write(due, true));
        assert_eq!(frames.timeout(due, 500), 500);
    }

    #[test]
    fn a_quiet_tail_flushes_and_input_reopens_the_next_frame() {
        let t = Instant::now();
        let mut frames = Frames::default();
        assert!(frames.ready(t, true, false));
        // A single frame does not start a timer. New output is folded
        // into one pending frame, without moving the deadline.
        assert_eq!(frames.timeout(t, 500), 500);
        assert!(!frames.ready(t, true, false));
        assert_eq!(frames.timeout(t, 5), 5);
        let almost = t + Duration::from_micros(7500);
        assert!(!frames.ready(almost, true, false));
        assert_eq!(frames.timeout(almost, 500), 1);
        let due = t + Duration::from_millis(8);
        assert_eq!(frames.timeout(due, 500), 0);
        assert!(frames.ready(due, false, false));
        assert!(!frames.ready(due, false, false));
        assert_eq!(frames.timeout(due, 500), 500);

        assert!(!frames.ready(due, true, false));
        // Queued input flushes any prior damage. Its echo, arriving on
        // the next read, must not inherit the previous frame's deadline.
        assert!(frames.ready(due, false, true));
        assert!(frames.ready(due, true, false));
        assert!(frames.ready(due, true, true));
    }

    #[test]
    fn a_partial_relay_frame_closes_input_before_cleanup() -> Result<()> {
        let mut child = Command::new("/bin/sleep")
            .arg("1")
            .stdin(Stdio::piped())
            .spawn()?;
        let w = child.stdin.take().unwrap();
        assert_eq!(
            unsafe { libc::fcntl(w.as_raw_fd(), libc::F_SETNOSIGPIPE, 1) },
            0
        );
        assert_eq!(
            unsafe { libc::fcntl(w.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) },
            0
        );
        let mut core = Session::default();
        let generation = core.attach();
        let grid = wire::delta(
            [1, 1, 0, 0, 0, 1, 0, 0, 0, 0],
            &[(0, vec![0, 0, 0, 1, 0, b'X', 0, 0])],
        );
        core.frame(generation, CAPS, 0, PROFILE);
        core.frame(generation, ROWS, 1, &grid);
        core.frame(generation, ACK, 0, b"controller");
        assert!(core.controls());
        let mut h = Hosted {
            link: Some(Link { child, w: Some(w) }),
            wake: UnixStream::pair()?.0,
            rx: mpsc::channel().1,
            core,
            generation,
            renew: Instant::now(),
            notice: None,
            unsure: false,
            joined: false,
            taking: false,
            refusal: None,
            page: None,
            look: Default::default(),
            signs: Default::default(),
            room: (0, 0),
            previous: Vec::new(),
        };
        assert!(h.send(INPUT, &vec![b'x'; 1024 * 1024]).is_err());
        assert!(h.link.as_ref().unwrap().w.is_none());
        Ok(())
    }

    #[test]
    fn pages_of_a_wide_terminal_follow_each_other_in_both_directions() -> Result<()> {
        for columns in [80, 512] {
            let mut term = crate::Engine::new(crate::engine::Config {
                cols: columns,
                rows: 5,
                cell_pixels: (9, 18),
                palette: crate::palette(),
                scrollback_bytes: 8 << 20,
                continuation_bytes: 4096,
                reply_bytes: 8192,
            })?;
            for n in 0..200 {
                term.feed(format!("line {n}\r\n").as_bytes());
            }
            let limit = kajo_client_core::earlier::page(columns);
            assert_eq!(limit < 32, columns == 512);
            let read = |before: u32| {
                let q = HistoryRequest {
                    ticket: 1,
                    sequence: 7,
                    before,
                    limit: limit as u16,
                };
                let page = history_event(limit, q.read(&crate::history_reply(&term, 7, q)));
                let at = |key: &str| page[key].as_u64().unwrap() as u32;
                let end = at("start") + page["lines"].as_array().unwrap().len() as u32;
                (at("start"), end, at("newer"), at("total"))
            };
            let (start, _, newer, total) = read(read(150).0);
            assert_eq!(newer, start + 2 * limit);
            // Down again to the newest row, and none is left out.
            let (mut end, mut next) = (start + limit, newer);
            while end < total {
                let page = read(next);
                assert!(page.0 <= end && page.1 > end, "{page:?} after {end}");
                (end, next) = (page.1, page.2);
            }
        }
        Ok(())
    }

    #[test]
    fn consecutive_history_reads_still_drain_the_direct_pty() -> Result<()> {
        let mut p = pane(shell(
            "printf READY; read line; sleep 0.1; printf 'LIVE'; exec cat",
        )?);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !p.step(-1, None)?.is_some_and(|v| v["text"][0] == "READY") {
            assert!(Instant::now() < deadline);
        }
        p.step(-1, Some(Action::Input("\n".into())))?;
        // The worker never gets an idle turn during this scan.
        loop {
            let event = p.step(-1, Some(Action::History(None)))?.unwrap();
            assert_eq!(event["history"]["status"], "empty");
            if event["text"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r == "LIVE"))
            {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    #[test]
    fn a_pane_shows_only_whole_frames_and_rests_while_one_is_drawn() -> Result<()> {
        let mut p = pane(shell(
            "sleep .1; for n in 1 2 3 4 5 6; do printf '\\033[?2026h\\033[HTOP%s\\n' $n; sleep .03; \
             printf 'END%s\\033[?2026l' $n; done; sleep .03; \
             printf '\\033[?2026h\\033[Hstuck'; sleep 1.5",
        )?);
        let (reader, _writer) = UnixStream::pair()?;
        let mut rows = vec![String::new(); 2];
        let (mut whole, mut stuck, mut steps) = (String::new(), false, 0);
        loop {
            steps += 1;
            let Some(frame) = p.step(reader.as_raw_fd(), None)? else {
                continue;
            };
            for (i, text) in frame["text"].as_array().unwrap().iter().enumerate() {
                let y = frame["changed"]
                    .get(i)
                    .map_or(i as u64, |y| y.as_u64().unwrap());
                if let Some(row) = rows.get_mut(y as usize) {
                    *row = text.as_str().unwrap().to_owned();
                }
            }
            if frame["status"] == "ended" {
                break;
            }
            stuck |= rows[0].starts_with("stuck");
            if let Some(n) = rows[0].strip_prefix("TOP") {
                assert_eq!(rows[1], format!("END{n}"), "half of a frame");
                if !whole.ends_with(n) {
                    whole += n;
                }
            }
        }
        // A busy machine can miss one, but never the last.
        assert!(whole.len() >= 3 && whole.ends_with('6'), "{whole}");
        assert!(stuck, "a frame that never ends was not shown");
        assert!(steps < 150, "{steps} steps");
        Ok(())
    }

    #[test]
    fn a_pane_waits_with_a_long_line_for_a_program_that_is_still_starting() -> Result<()> {
        let mut p = pane(shell(
            "sleep .4; stty raw -echo; head -c 3001 | wc -c; sleep 9",
        )?);
        let (reader, _writer) = UnixStream::pair()?;
        let line = [vec![b'a'; 3000], vec![b'\r']].concat();
        p.pending = line.into();
        let (start, mut steps, mut shown) = (Instant::now(), 0, String::new());
        while !shown.contains("3001") {
            assert!(start.elapsed() < Duration::from_secs(3), "{shown}");
            steps += 1;
            if let Some(frame) = p.step(reader.as_raw_fd(), None)? {
                shown = frame["text"].to_string();
            }
        }
        // It looks often enough to go soon, but does nothing else meanwhile.
        assert!((12..200).contains(&steps), "{steps} steps");
        Ok(())
    }

    #[test]
    fn a_silent_shell_announces_its_pid_before_its_first_byte() -> Result<()> {
        let d = shell("exec sleep 3")?;
        let pid = d.pid();
        let mut p = pane(d);
        assert_eq!(p.step(-1, None)?.unwrap()["pid"], pid);
        Ok(())
    }

    #[test]
    fn a_paused_reader_does_not_lose_the_pane_or_repeat_an_input_prefix() -> Result<()> {
        let mut p = pane(shell(
            "stty raw -echo; printf READY; sleep 3; dd bs=1 count=16384 2>/dev/null | cksum",
        )?);
        let limit = Instant::now() + Duration::from_secs(8);
        loop {
            assert!(Instant::now() < limit);
            if p.step(-1, None)?.is_some_and(|v| v["text"][0] == "READY") {
                break;
            }
        }
        let mut expected = Command::new("cksum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let bytes = "a".repeat(8192) + &"b".repeat(8192);
        expected.stdin.take().unwrap().write_all(bytes.as_bytes())?;
        let output = expected.wait_with_output()?;
        assert!(output.status.success());
        let checksum = String::from_utf8(output.stdout).unwrap();
        let mut frame = p.step(-1, Some(Action::Paste(bytes)))?;
        let mut line = String::new();
        loop {
            if let Some(v) = frame {
                if let Some(s) = v["text"][0].as_str() {
                    line = s.to_owned()
                }
                if v["status"] == "ended" {
                    break;
                }
            }
            assert!(Instant::now() < limit);
            frame = p.step(-1, None)?;
        }
        assert_eq!(line, format!("READY{}", checksum.trim()));
        Ok(())
    }

    /// A program that reads as many bytes as `wanted` has gets exactly those from this paste.
    fn pastes(text: &str, bracketed: bool, wanted: &str) -> Result<()> {
        let file = std::env::temp_dir().join(format!(
            "kajo-paste-{}-{}-{bracketed}",
            std::process::id(),
            text.len()
        ));
        let mode = if bracketed { "\\033[?2004h" } else { "" };
        let mut p = pane(shell(&format!(
            "stty raw -echo; printf '{mode}READY'; head -c {} > '{}'; printf DONE",
            wanted.len(),
            file.display()
        ))?);
        let limit = Instant::now() + Duration::from_secs(20);
        let until = |p: &mut Pane, action, sign: &str| -> Result<()> {
            let mut frame = p.step(-1, action)?;
            while !frame.is_some_and(|v| v["text"][0].as_str().is_some_and(|t| t.ends_with(sign))) {
                assert!(Instant::now() < limit, "no {sign}");
                frame = p.step(-1, None)?;
            }
            Ok(())
        };
        until(&mut p, None, "READY")?;
        until(&mut p, Some(Action::Paste(text.into())), "DONE")?;
        let got = String::from_utf8(std::fs::read(&file)?).unwrap();
        std::fs::remove_file(&file)?;
        if got.len() < 1000 {
            assert_eq!(got, wanted);
        }
        assert!(got == wanted, "{} bytes, not {}", got.len(), wanted.len());
        Ok(())
    }

    #[test]
    fn a_paste_of_megabytes_arrives_whole() -> Result<()> {
        let line = "a line of a long log, with \u{754c} in it\n";
        let text = line.repeat((16 << 20) / line.len());
        pastes(&text, true, &["\x1b[200~", &text, "\x1b[201~"].concat())
    }

    #[test]
    fn a_control_character_in_a_paste_is_a_space_and_no_key() -> Result<()> {
        pastes(
            "a\x03b\x1b[201~c\u{9b}201~d\x7f\te\n",
            true,
            "\x1b[200~a b [201~c 201~d \te\n\x1b[201~",
        )
    }

    #[test]
    fn a_program_without_bracketed_paste_gets_return_for_every_line() -> Result<()> {
        // Ctrl-J is another key than Return to an editor such as nano.
        pastes("one\ntwo\n", false, "one\rtwo\r")?;
        // Copied from Windows, a line break is one line break too.
        pastes("one\r\ntwo\r\n", false, "one\rtwo\r")?;
        pastes("one\r\ntwo", true, "\x1b[200~one\ntwo\x1b[201~")
    }

    #[test]
    fn a_single_host_request_brackets_the_whole_validated_paste() -> Result<()> {
        let mut d = shell("stty raw -echo; printf '\\033[?2004h'; exec cat")?;
        assert!(d.pump(Duration::from_secs(2))?);
        let e = d.desktop();
        assert!(e.key(b"paste:evil\x1b[201~").is_err());
        e.key(b"paste:a\nb")?;
        let mut b = [0; 15];
        let mut read = 0;
        while read < b.len() {
            let n = crate::execution::read_pty(&e.master, &mut b[read..], 2000)?.unwrap();
            assert_ne!(n, 0);
            read += n;
        }
        assert_eq!(&b, b"\x1b[200~a\nb\x1b[201~");
        Ok(())
    }

    #[test]
    fn direct_frames_report_title_changes_and_reset_without_repeating_them() -> Result<()> {
        let mut pane = pane(shell("exec cat")?);
        let mut draw = |text: &[u8]| -> Result<Value> {
            let Source::Local(d) = pane.source.as_mut().unwrap() else {
                unreachable!()
            };
            d.desktop().feed(text);
            Ok(pane.step(-1, Some(Action::Size(40, 12)))?.unwrap())
        };
        assert_eq!(draw(b"\x1b]0;build\x07")?["title"], "build");
        assert!(draw(b"running")?.get("title").is_none());
        assert_eq!(draw("\x1b]2;界\x1b\\".as_bytes())?["title"], "界");
        assert_eq!(draw(b"\x1bc")?["title"], "");
        Ok(())
    }

    #[test]
    fn a_direct_frame_reports_the_bell_once() -> Result<()> {
        let mut pane = pane(shell("exec cat")?);
        let mut draw = |text: &[u8]| -> Result<Value> {
            let Source::Local(d) = pane.source.as_mut().unwrap() else {
                unreachable!()
            };
            d.desktop().feed(text);
            Ok(pane.step(-1, Some(Action::Size(40, 12)))?.unwrap())
        };
        // The end of a title is not a bell.
        assert!(draw(b"\x1b]0;build\x07")?.get("bell").is_none());
        assert_eq!(draw(b"\x07\x07")?["bell"], true);
        assert!(draw(b"running")?.get("bell").is_none());
        Ok(())
    }

    #[test]
    fn a_resize_after_leader_exit_keeps_the_final_screen() -> Result<()> {
        let mut d = shell("printf last; exit 7")?;
        let end = Instant::now() + Duration::from_secs(2);
        while d.status()?.is_none() {
            assert!(Instant::now() < end);
            d.pump(Duration::from_millis(5))?;
        }
        let mut pane = pane(d);
        let frame = pane.step(-1, Some(Action::Size(40, 12)))?.unwrap();
        assert_eq!(frame["text"][0], "last");
        assert_eq!(frame["status"], "ended");
        assert_eq!(frame["exit"], 7);
        Ok(())
    }
}
