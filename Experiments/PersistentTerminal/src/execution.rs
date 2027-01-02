//! Single-threaded PTY and Ghostty state. No registry, lease, socket or renderer.
use super::{
    Engine, Hand, PTY_WRITE, REPLY_FAILED, REPLY_PENDING, RETRY_MIN, TOO_LONG, bad, engine, io,
    terminal,
};
use crate::wire::{LOCAL_LIMIT, RowSet};
use std::{
    fs::File,
    io::{Read, Result},
    os::fd::AsRawFd,
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

// A failed resize need not be atomic. Never forward a report for the
// rejected size or continue serving mismatched PTY and VT grids.
pub(super) fn resize_requires_retirement(
    term: &mut Engine,
    old: &engine::Screen,
    pending_before_resize: usize,
    rollback: Result<()>,
) -> bool {
    // A previous reply may already be partly in the PTY. Only discard
    // bytes appended by the rejected resize, never that earlier suffix.
    term.truncate_replies(pending_before_resize);
    rollback.is_err()
        || !term
            .screen()
            .is_ok_and(|s| (s.cols, s.rows) == (old.cols, old.rows))
}

pub(super) struct Execution {
    pub term: Engine,
    pub master: File,
    pub child: Child,
    pub status: Option<ExitStatus>,
    pub eof: bool,
    pub retired: bool,
    reply_failed: bool,
    pub retry_delay: Duration,
    /// What was written of an unfinished line, for a program that reads whole lines.
    pub line: io::Line,
}

impl Execution {
    pub fn spawn(cmd: Command) -> Result<Self> {
        // Engine initialization must succeed before the command can run.
        let term = terminal()?;
        let (child, master) = io::in_pty(cmd)?;
        Ok(Self::new(term, master, child))
    }
    pub fn new(term: Engine, master: File, child: Child) -> Self {
        Self {
            term,
            master,
            child,
            status: None,
            eof: false,
            retired: false,
            reply_failed: false,
            retry_delay: RETRY_MIN,
            line: Default::default(),
        }
    }
    pub fn feed(&mut self, data: &[u8]) {
        self.term.feed(data);
        self.flush_replies();
    }
    pub fn end(&mut self) {
        self.eof = true;
        self.flush_replies();
    }
    pub(super) fn reap(&mut self) -> Result<()> {
        if self.status.is_none() {
            self.status = self.child.try_wait()?
        }
        Ok(())
    }

    /// The callback appends only whole reports to this bounded buffer. The
    /// driver may accept any prefix, even just ESC [. Keep the exact suffix
    /// ahead of later replies and never wait here for the child to read.
    pub(super) fn flush_replies(&mut self) {
        if self.term.pending_replies().is_empty() {
            return;
        }
        if !self.eof && !self.retired && !self.reply_failed {
            let keys = io::line_keys(&self.master);
            let replies = self.term.pending_replies();
            let (done, error) = io::write_counted(&self.master, &replies, Duration::ZERO);
            self.line.wrote(&replies[..done], keys.as_ref());
            drop(replies);
            self.term.consume_replies(done);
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
        self.term.abandon_replies();
    }

    fn input_ready(&mut self) -> std::result::Result<bool, &'static str> {
        self.flush_replies();
        if self.reply_failed {
            Err(REPLY_FAILED)
        } else {
            Ok(self.term.pending_replies().is_empty())
        }
    }

    pub(super) fn before_input(&mut self) -> std::result::Result<(), &'static str> {
        self.input_ready()?.then_some(()).ok_or(REPLY_PENDING)
    }

    pub fn input(&mut self, bytes: &[u8]) -> Result<()> {
        self.before_input().map_err(bad)?;
        let keys = io::line_keys(&self.master);
        if (keys.as_ref()).is_some_and(|keys| !self.line.takes(bytes, keys)) {
            return Err(bad(TOO_LONG));
        }
        let (done, error) = io::write_counted(&self.master, bytes, PTY_WRITE);
        self.line.wrote(&bytes[..done], keys.as_ref());
        io::all_written(done, bytes.len(), error)
    }

    pub fn key(&mut self, key: &[u8]) -> Result<()> {
        if let Some(text) = key.strip_prefix(b"paste:") {
            return self.input(&self.paste_bytes(text)?);
        }
        self.input(&self.key_bytes(key)?)
    }

    fn paste_bytes(&self, text: &[u8]) -> Result<Vec<u8>> {
        super::protocol::submittable(text).map_err(bad)?;
        let mut bytes = self.key_bytes(b"paste-start")?;
        bytes.extend_from_slice(text);
        bytes.extend(self.key_bytes(b"paste-end")?);
        Ok(bytes)
    }

    pub(super) fn key_bytes(&self, key: &[u8]) -> Result<Vec<u8>> {
        let app = self.term.application_cursor()?;
        let bytes = match key {
            [k @ (b'A' | b'B' | b'C' | b'D' | b'H' | b'F')] => {
                vec![27, if app { b'O' } else { b'[' }, *k]
            }
            b"paste-start" if self.term.paste()? => b"\x1b[200~".to_vec(),
            b"paste-end" if self.term.paste()? => b"\x1b[201~".to_vec(),
            b"paste-start" | b"paste-end" => vec![],
            _ => return Err(bad("unknown key")),
        };

        Ok(bytes)
    }

    /// What a key sends to a program that asked for the Kitty keyboard protocol, or
    /// `None` if the program in front did not.
    pub(super) fn press_bytes(&self, key: &super::Key) -> Result<Option<Vec<u8>>> {
        if self.term.keyboard()? == 0 {
            return Ok(None);
        }
        self.term.key(key).map(Some)
    }

    /// What a pointer event sends to a program that follows the mouse, in
    /// xterm's button codes. Nothing if the program did not ask for this
    /// kind: a queued event may outlive the program or its grid.
    pub(super) fn pointer_bytes(&self, button: u8, up: bool, x: u16, y: u16) -> Result<Vec<u8>> {
        let screen = self.term.screen()?;
        let needed = match button & !28 {
            35 => 3,
            32..=34 => 2,
            _ => 1,
        };
        if screen.tracking < needed || x > screen.cols || y > screen.rows {
            return Ok(Vec::new());
        }
        self.mouse_bytes(button, up.into(), x, y)
    }

    /// The arrow keys that stand for `rows` turned on the wheel, up when
    /// negative, in a full-screen program that does not follow the mouse. A program may have
    /// begun to since the wheel was turned.
    pub(super) fn wheel_bytes(&self, rows: i32) -> Result<Vec<u8>> {
        let key = self.wheel_key(rows < 0)?.unwrap_or_default();
        Ok(key.repeat(rows.unsigned_abs().min(60) as usize))
    }

    /// Say to the program what a pane's keys and mouse did. What only passes is dropped if the
    /// program does not read. Anything else was typed, and fails as that does.
    pub(super) fn hand(&mut self, hand: &Hand) -> Result<()> {
        let bytes = hand.bytes(self)?;
        if bytes.is_empty() {
            return Ok(());
        }
        if !hand.passes() {
            return self.input(&bytes);
        }
        if !matches!(self.input_ready(), Ok(true)) {
            return Ok(());
        }
        // Movement alone must not fill a line that the program reads as a whole.
        let keys = io::line_keys(&self.master);
        if (keys.as_ref()).is_some_and(|keys| !self.line.takes(&bytes, keys)) {
            return Ok(());
        }
        // What is wrong with the terminal, whoever types next hears.
        let (done, _) = io::write_counted(&self.master, &bytes, Duration::ZERO);
        self.line.wrote(&bytes[..done], keys.as_ref());
        if done > 0 {
            // Half of it would garble what comes after it.
            self.term.owe(&bytes[done..]);
        }
        Ok(())
    }

    /// A pointer event of a viewer. Only here is it known what the program wants at the
    /// moment the wheel arrives: a viewer that sent arrow keys itself could type them into
    /// the shell a program has just left.
    pub fn mouse(&mut self, button: u8, end: u8, x: u16, y: u16) -> Result<()> {
        if let (64 | 65, 0, Some(key)) = (button, end, self.wheel_key(button == 64)?) {
            return self.input(&key);
        }
        self.input(&self.mouse_bytes(button, end, x, y)?)
    }

    /// The arrow key that stands for one row of the wheel in a full-screen program that does
    /// not follow the mouse, unless it wants none (mode 1007).
    fn wheel_key(&self, up: bool) -> Result<Option<Vec<u8>>> {
        let screen = self.term.screen()?;
        if screen.tracking != 0 || !screen.alternate || !self.term.alternate_scroll()? {
            return Ok(None);
        }
        self.key_bytes(if up { b"A" } else { b"B" }).map(Some)
    }

    pub(super) fn mouse_bytes(&self, button: u8, end: u8, x: u16, y: u16) -> Result<Vec<u8>> {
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
            format!("\x1b[<{button};{x};{y}{}", if end == 1 { 'm' } else { 'M' }).into_bytes()
        } else {
            // One byte holds each position, so a program that asked for this
            // format cannot be told about the far cells of a large grid.
            if x > 223 || y > 223 {
                return Ok(Vec::new());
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

        Ok(bytes)
    }

    /// The process ID of the shell, until it is known to have ended.
    pub(super) fn shell(&self) -> Option<u32> {
        self.status.is_none().then(|| self.child.id())
    }
    pub fn resize(&mut self, c: u16, rows: u16, limit: [u16; 2]) -> Result<()> {
        if !(10..=limit[0]).contains(&c) || !(2..=limit[1]).contains(&rows) {
            return Err(bad("size outside limits"));
        }
        let old = self.term.screen()?;
        io::size(&self.master, c, rows)?;
        let pending = self.term.pending_replies().len();
        if let Err(e) = self.term.resize(c, rows) {
            let rollback = io::size(&self.master, old.cols, old.rows);
            if !resize_requires_retirement(&mut self.term, &old, pending, rollback) {
                return Err(e);
            }

            self.retired = true;
            return Err(bad("resize failed; terminal outcome unknown"));
        }
        self.flush_replies();
        Ok(())
    }
}

/// One bounded read. WouldBlock and an interrupted poll are not EOF.
pub(super) fn read_pty(mut reader: &File, b: &mut [u8], timeout_ms: i32) -> Result<Option<usize>> {
    for polled in [false, true] {
        match reader.read(b) {
            Ok(n) => return Ok(Some(n)),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Ok(None),
            Err(e) if cfg!(target_os = "linux") && e.raw_os_error() == Some(libc::EIO) => {
                return Ok(Some(0));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => (),
            Err(e) => return Err(e),
        }
        if polled || timeout_ms == 0 {
            break;
        }
        let mut p = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        match unsafe { libc::poll(&mut p, 1, timeout_ms) } {
            0 => break,
            -1 => {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
                break;
            }
            _ => (),
        }
    }
    Ok(None)
}

/// A complete validated viewport borrowed until the next worker operation.
/// A new painter must paint the entire grid. A continuing painter may use
/// repaint() if it presented the previous frame, including its cursor.
pub struct Presentation<'a> {
    pub grid: &'a super::wire::View,
    pub(crate) damage: RowSet,
    /// The view is above the running screen.
    pub scrolled: bool,
    /// How many rows it is above it, and how many it can be.
    pub place: (usize, usize),
    /// How far the first row is above the top edge, in parts of a [`ROW`].
    pub part: u16,
    /// The row that comes into view at the bottom while `part` is not zero,
    /// as a grid of one row with its own cursor.
    pub below: Option<&'a super::wire::View>,
    /// The match a search stands on, if it is in view.
    pub found: Option<Found>,
    /// The cursor a program asked for. None is for the viewer to choose.
    pub shape: Option<super::Shape>,
    /// That cursor, or the viewer's own, is to blink.
    pub blinks: bool,
    /// The number of this view, for [`Mark`]. It stays until other rows are on top.
    pub view: u32,
    /// What this view shows of the selection.
    pub marked: Option<super::Marked>,
}

/// A change to the selection. Cells are a row and a column in the view with that number.
/// Of a view that was not among the last few, they select nothing.
#[derive(Clone, Debug)]
pub enum Mark {
    /// Begin at a cell, where nothing is selected until it extends. Or at the first and last
    /// one of a word or a line, with its text in that view. If other text is there by now,
    /// nothing is selected.
    From {
        view: u32,
        at: Found,
        text: Option<String>,
    },
    /// Select from there through these cells.
    To {
        view: u32,
        at: Found,
    },
    /// Select everything, with all the earlier output.
    All,
    Clear,
}

/// Where a search stands. Zeros if it found nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Matches {
    /// Which match is selected, counted from the newest.
    pub at: usize,
    pub total: usize,
    /// There can be older ones that were not looked for yet.
    pub more: bool,
}

/// How many matches to find ahead of the selected one. The engine goes through
/// all it knows for every frame, and one letter can match millions of times.
const AHEAD: usize = 1000;

/// The first and last cell of a match in a view, as row and column. Both are
/// in the match.
pub type Found = [(usize, usize); 2];

/// The parts of a row a view can scroll by.
pub const ROW: i32 = 256;

impl Presentation<'_> {
    pub fn repaint(&self) -> impl Iterator<Item = usize> + '_ {
        self.damage.iter()
    }
}

#[derive(Default)]
struct Surface {
    grid: super::wire::View,
    damage: RowSet,
    valid: bool,
    scrolled: bool,
    place: (usize, usize),
    part: u16,
    below: Option<super::wire::View>,
    found: Option<Found>,
    shape: Option<super::Shape>,
    blinks: bool,
    marks: super::marks::Marks,
    view: u32,
    marked: Option<super::Marked>,
    /// What the engine looked at and `take` did not read yet: the state of the grid, and
    /// of the row below it.
    seen: Option<[[u16; 10]; 2]>,
}

impl Surface {
    fn refresh(&mut self, term: &mut Engine) -> Result<()> {
        self.look(term)?;
        self.take(term)
    }

    /// Keeps the view as it is now, to be read by `take` after more output. That costs a
    /// program little that draws many more frames than anyone can see.
    fn look(&mut self, term: &mut Engine) -> Result<()> {
        self.found = found(term)?;
        let mut meta = super::metadata(&term.screen()?);
        // The engine places the cursor on the running screen. Move it with a
        // view that is scrolled up, until it leaves the grid.
        let next = {
            let next = [
                meta[0], 1, meta[2], 0, meta[4], 0, meta[6], meta[7], 0, meta[9],
            ];
            self.place = term.scrolled()?;
            let up = self.place.0;
            self.scrolled = up > 0;
            if up == 0 {
                self.part = 0;
            }
            let (y, rows) = (usize::from(meta[3]) + up, usize::from(meta[1]));
            let visible = std::mem::take(&mut meta[5]);
            if y < rows {
                (meta[3], meta[5]) = (y as u16, visible);
                next
            } else {
                let mut next = next;
                next[5] = if y == rows { visible } else { 0 };
                next
            }
        };
        term.look()?;
        let shown = usize::from(meta[1]) + usize::from(self.part > 0);
        (self.view, self.marked) = self.marks.show(term, shown, meta[0])?;
        self.seen = Some([meta, next]);
        if self.part > 0 {
            // The row below is only there now.
            self.take(term)?;
        }
        Ok(())
    }

    fn take(&mut self, term: &mut Engine) -> Result<()> {
        let Some([meta, next]) = self.seen.take() else {
            return Ok(());
        };
        let old = self.grid.meta;
        // Extracting rows consumes the engine's dirty flags. On any failure
        // rebuild from a full cut, never apply a delta to a stale base.
        let full = !std::mem::take(&mut self.valid) || old[..2] != meta[..2] || old[4] != meta[4];
        let rows = term.seen_rows(full, super::row_capacity(meta[0]), super::append_cell)?;
        if full && rows.len() != usize::from(meta[1]) {
            return Err(bad("incomplete viewport"));
        }
        let shape = term.cursor_shape()?;
        self.blinks = term.cursor_blinks()?;
        let changed = self.grid.apply_rows(meta, rows).map_err(bad)?;
        if full {
            self.damage = RowSet::first(meta[1]);
        } else {
            self.damage.union(changed);
            if old[2..6] != meta[2..6] || self.shape != shape {
                for m in [old, meta] {
                    if m[5] != 0 {
                        self.damage.insert(m[3]);
                    }
                }
            }
        }
        self.shape = shape;
        self.valid = true;
        {
            self.below = None;
            if self.part > 0 {
                // Reading another view takes the dirty flags of this one.
                self.valid = false;
                term.scroll(1)?;
                let rows = term.rows(true, super::row_capacity(meta[0]), super::append_cell);
                term.scroll(-1)?;
                let (_, last) = rows?.pop().ok_or_else(|| bad("incomplete viewport"))?;
                let mut below = super::wire::View::default();
                below.apply_rows(next, vec![(0, last)]).map_err(bad)?;
                self.below = Some(below);
            }
        }
        Ok(())
    }

    fn present(&mut self) -> Presentation<'_> {
        Presentation {
            grid: &self.grid,
            damage: std::mem::take(&mut self.damage),
            scrolled: self.scrolled,
            place: self.place,
            part: self.part,
            below: self.below.as_ref(),
            shape: self.shape,
            blinks: self.blinks,
            view: self.view,
            marked: self.marked,
            found: self.found.and_then(|[from, to]| {
                let last = self.grid.rows.len() - usize::from(self.below.is_none());
                let edge = (last, usize::from(self.grid.meta[0]) - 1);
                (from.0 <= last).then_some([from, to.min(edge)])
            }),
        }
    }
}

/// Pace projections, never the PTY. The engine retains changed rows until
/// present(). Only outstanding damage needs a timer: the last bytes of a
/// burst may be followed by silence, not another readable edge.
#[derive(Default)]
pub(super) struct FrameClock {
    pub(super) next: Option<Instant>,
}

impl FrameClock {
    pub(super) const FRAME: Duration = Duration::from_millis(8);

    pub(super) fn ready(&mut self, now: Instant, pending: bool, urgent: bool) -> bool {
        if !urgent && (!pending || self.next.is_some_and(|at| now < at)) {
            return false;
        }
        // An input turn also releases the following read for immediate echo.
        self.next = (!urgent).then(|| now + Self::FRAME);
        true
    }

    pub(super) fn timeout(&self, now: Instant, pending: bool, normal: i32) -> i32 {
        if pending && let Some(next) = self.next {
            let ns = next.saturating_duration_since(now).as_nanos();
            return normal.min(ns.div_ceil(1_000_000) as i32);
        }
        normal
    }
}

/// How long a program can take for a frame that it wants shown only as a whole.
pub(super) const WHOLE: Duration = Duration::from_secs(1);
const FRAME_BEGINS: &[u8] = b"\x1b[?2026h";

/// Where the last such frame begins in this output.
pub(super) fn last_frame(output: &[u8]) -> Option<usize> {
    let size = FRAME_BEGINS.len();
    output
        .windows(size)
        .rposition(|bytes| bytes == FRAME_BEGINS)
}

/// A frame that the program has not finished.
#[derive(Default)]
struct Held {
    since: Option<Instant>,
    /// The surface has the screen from before it, which was not presented yet.
    whole: bool,
    /// The same, and the viewer was not told.
    fresh: bool,
    /// There is output that the viewer was not told of.
    withheld: bool,
    /// The end of the last block, as the mark can be cut in two.
    tail: Vec<u8>,
}

impl Held {
    /// Where to stop feeding this block to look at a whole screen.
    fn begins(&mut self, block: &[u8]) -> Option<usize> {
        let most = FRAME_BEGINS.len() - 1;
        let head = &block[..block.len().min(most)];
        self.tail.extend(head);
        let cut = last_frame(&self.tail).map(|_| 0);
        if block.len() >= most {
            self.tail.clear();
            self.tail.extend(&block[block.len() - most..]);
        } else {
            self.tail.drain(..self.tail.len().saturating_sub(most));
        }
        last_frame(block).or(cut)
    }
}

/// How long a line that the terminal would cut waits for a shell to start. A program that
/// reads whole lines for good then gets what the system leaves of it, as anywhere else.
const LINE_PATIENCE: Duration = Duration::from_secs(3);
/// How often to look whether it can go.
pub(super) const LINE_LOOK: i32 = 10;

/// Where the selected match is in the view, cut to its first row.
fn found(term: &mut Engine) -> Result<Option<Found>> {
    let Some([from, to]) = term.searched()? else {
        return Ok(None);
    };
    let (up, most) = term.scrolled()?;
    let top = most - up;
    let Some(end) = to.0.checked_sub(top) else {
        return Ok(None);
    };
    let start = (from.0.checked_sub(top)).map_or((0, 0), |y| (y, from.1));
    Ok(Some([start, (end, to.1)]))
}

/// How one viewer reads a terminal: where its view is, what it selected and what it looks
/// for. None of it reaches the program.
#[derive(Default)]
pub(crate) struct Reading {
    surface: Surface,
    /// Which ways to go, up or down, once the running search has seen enough.
    finding: Vec<bool>,
    /// What the search is for, and whether it has seen everything.
    sought: (String, bool),
    /// Where the view was before the first answer that the viewer has not shown: rows
    /// above the running screen, of how many, and the part of one.
    #[cfg(target_os = "macos")]
    unseen: Option<((usize, usize), u16)>,
}

impl Reading {
    pub(crate) fn before_resize(&mut self, term: &Engine) -> Result<()> {
        // The engine begins its search again.
        self.sought.1 = false;
        self.surface.marks.end_if_changed(term)
    }

    pub(crate) fn resized(&mut self, term: &Engine) -> Result<()> {
        self.surface.marks.resized(term)
    }

    /// Forget the searches without an answer, so that none moves the view later.
    pub(crate) fn stop_finding(&mut self) {
        self.finding.clear();
    }

    /// It sees the running screen as everybody does: it stands there, and has selected
    /// nothing and looks for nothing.
    pub(crate) fn rests(&self, term: &Engine) -> Result<bool> {
        let marks = self.surface.marks.any();
        Ok(!marks && self.sought.0.is_empty() && term.scrolled()?.0 == 0)
    }

    /// See [`Marks::number`].
    pub(crate) fn number(&mut self) -> &mut u32 {
        self.surface.marks.number()
    }

    /// The number here of a view that was shown elsewhere, by its first row now.
    pub(crate) fn adopt(&mut self, term: &Engine, first: (usize, usize)) -> Result<u32> {
        self.surface.marks.adopt(term, first)
    }

    /// The whole view, for a viewer that cannot be told of changes alone.
    pub(crate) fn show(&mut self, term: &mut Engine) -> Result<Presentation<'_>> {
        self.surface.valid = false;
        self.surface.refresh(term)?;
        Ok(self.surface.present())
    }

    /// Scroll the view by parts of a [`ROW`], up when negative. True if it
    /// moved. Works after the shell has ended, because it sends nothing.
    pub(crate) fn scroll(&mut self, term: &mut Engine, by: i32) -> Result<bool> {
        self.move_view(term, |from| from - i64::from(by))
    }

    /// Move the view to a place above the running screen, in parts of a [`ROW`].
    pub(crate) fn scroll_to(&mut self, term: &mut Engine, up: i64) -> Result<bool> {
        self.move_view(term, |_| up)
    }

    fn move_view(&mut self, term: &mut Engine, to: impl FnOnce(i64) -> i64) -> Result<bool> {
        let row = i64::from(ROW);
        let (up, most) = term.scrolled()?;
        // The engine stands on the row at the top edge, or the one just above
        // it. So even a view less than a row up is held still.
        let part = if up == 0 { 0 } else { self.surface.part };
        let from = up as i64 * row - i64::from(part);
        let to = to(from).clamp(0, most as i64 * row);
        let rows = (to + row - 1) / row;
        term.scroll((up as i64 - rows) as i32)?;
        self.surface.part = (rows * row - to) as u16;
        // Every row may show another line now.
        self.surface.valid &= to == from;
        Ok(to != from)
    }

    /// Change what is selected. The next view shows it.
    pub(crate) fn mark(&mut self, term: &Engine, mark: Mark) -> Result<()> {
        let marks = &mut self.surface.marks;
        match mark {
            Mark::From { view, at, text } => marks.begin(term, view, at, text.as_deref()),
            Mark::To { view, at } => marks.extend(term, view, at),
            Mark::All => marks.all(term),
            Mark::Clear => {
                marks.clear();
                Ok(())
            }
        }
    }

    /// The selected text, with what is not in view.
    pub(crate) fn marked_text(&mut self, term: &Engine) -> Result<Option<String>> {
        self.surface.marks.text(term)
    }

    /// Go to the next match of `text`, up or down, once `find_step` has looked
    /// far enough. Asking again before that goes further. An empty text ends
    /// the search.
    pub(crate) fn find(&mut self, term: &mut Engine, text: &str, up: bool) -> Result<()> {
        term.search(text)?;
        if self.sought.0 != text {
            term.search_anew();
            self.sought = (text.to_owned(), false);
            self.finding.clear();
        }
        if !text.is_empty() {
            self.finding.push(up);
        }
        Ok(())
    }

    /// A search has no answer yet: `find_step` is due.
    pub(crate) fn searching(&self) -> bool {
        !self.finding.is_empty()
    }

    /// Go back to where the view was before the answers that the viewer never showed.
    #[cfg(target_os = "macos")]
    pub(crate) fn go_back(&mut self, term: &mut Engine) -> Result<()> {
        if let Some(((up, most), part)) = self.unseen.take() {
            let (now, all) = term.scrolled()?;
            // Output since then is below a view that was scrolled up.
            let to = if up == 0 {
                0
            } else {
                (up + all).saturating_sub(most)
            };
            term.scroll((now as i64 - to as i64) as i32)?;
            self.surface.part = part;
            self.surface.valid = false;
        }
        Ok(())
    }

    /// Search for a moment. When that ends the search, the answer is where
    /// it stands now.
    pub(crate) fn find_step(&mut self, term: &mut Engine) -> Result<Option<Matches>> {
        if self.finding.is_empty() {
            return Ok(None);
        }
        let start = Instant::now();
        // It learns only here that there is more output, or a new width. After that this can
        // be None until the search has come that far.
        term.search_feed()?;
        let at = term.search_at()?;
        loop {
            // The total can be less than before.
            let ahead = at.map(|at| term.search_total().map(|total| total.saturating_sub(at)));
            if ahead
                .transpose()?
                .is_some_and(|ahead| ahead > AHEAD.max(self.finding.len()))
            {
                break;
            }
            if term.search_step()? {
                self.sought.1 = true;
                break;
            }
            if start.elapsed() > Duration::from_millis(2) {
                return Ok(None);
            }
        }
        let before = term.scrolled()?;
        #[cfg(target_os = "macos")]
        self.unseen.get_or_insert((before, self.surface.part));
        // This also looks at what arrived since.
        let ways = std::mem::take(&mut self.finding);
        let (at, total, moved) = term.search_go(&ways, self.sought.1)?;
        if moved {
            // Rows line up with the top edge, so none of the match is cut off.
            self.surface.part = 0;
            self.surface.valid = false;
            // With its surroundings, rather than at the edge.
            if term.scrolled()? != before
                && let Some([(y, _), _]) = found(term)?
            {
                term.scroll(y as i32 - i32::from(term.screen()?.rows / 2))?;
            }
        }
        let more = !self.sought.1;
        Ok(Some(Matches { at, total, more }))
    }
}

/// A local terminal owned by one desktop worker. Construct, pump, write and
/// drop it on that worker, never on a UI thread. There is no detached owner.
/// Give this worker sole responsibility for waiting on its child.
pub struct Direct {
    reading: Reading,
    clock: FrameClock,
    deferred: bool,
    held: Held,
    // Taken only on drop, to close the master before waiting for the child.
    inner: Option<Execution>,
    // Keep reports behind a partial input, without owning a second copy.
    remaining: usize,
    /// Since when input waits because a line of it is too long.
    long: Option<Instant>,
}

/// Whether nothing but shells runs in this process group, as at a prompt. A pager in a
/// pipeline, in a script or in the place of a shell is something else.
#[cfg(target_os = "macos")]
fn only_shells(group: libc::pid_t) -> bool {
    let mut members = [0 as libc::pid_t; 256];
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: both calls write no more than they are told there is room for.
    let count = unsafe {
        let size = size_of_val(&members) as i32;
        libc::proc_listpgrppids(group, members.as_mut_ptr().cast(), size)
    };
    let count = usize::try_from(count).unwrap_or(0).min(members.len());
    members[..count].iter().all(|&pid| {
        let length =
            unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        // One that is gone by now does not count.
        let path = &path[..usize::try_from(length).unwrap_or(0)];
        let name = path.rsplit(|&b| b == b'/').next().unwrap_or_default();
        // Some are installed as zsh-5.9.
        let name = name.split(|&b| b == b'-').next().unwrap_or_default();
        let shells = "sh bash zsh fish ksh dash tcsh csh nu";
        path.is_empty() || shells.split(' ').any(|shell| shell.as_bytes() == name)
    })
}

impl Direct {
    #[cfg(test)]
    pub(crate) fn engine(&mut self) -> &mut Engine {
        &mut self.inner.as_mut().unwrap().term
    }

    #[cfg(target_os = "macos")]
    pub(super) fn desktop(&mut self) -> &mut Execution {
        self.inner.as_mut().unwrap()
    }

    pub fn spawn(cmd: Command) -> Result<Self> {
        Ok(Self {
            inner: Some(Execution::spawn(cmd)?),
            reading: Reading::default(),
            clock: FrameClock::default(),
            deferred: false,
            held: Held::default(),
            remaining: 0,
            long: None,
        })
    }
    pub fn pid(&self) -> u32 {
        self.inner.as_ref().unwrap().child.id()
    }
    /// A program may want Page Up and Page Down: one with the full screen or the cursor
    /// keys for itself, or one that reads single keys. A shell at its prompt does that too,
    /// but wants to be scrolled. So does one over ssh, which only its request for bracketed
    /// paste gives away, and any program that asks for that and leaves the screen to all.
    #[cfg(target_os = "macos")]
    pub(crate) fn takes_pages(&self) -> Result<bool> {
        let e = self.inner.as_ref().unwrap();
        if e.term.screen()?.alternate || e.term.application_cursor()? {
            return Ok(true);
        }
        let fd = e.master.as_raw_fd();
        // SAFETY: the master is open, and both calls only read.
        let (known, mode, front) = unsafe {
            let mut mode: libc::termios = std::mem::zeroed();
            let known = libc::tcgetattr(fd, &mut mode) == 0;
            (known, mode, libc::tcgetpgrp(fd))
        };
        let reads_keys = known && mode.c_lflag & libc::ICANON == 0;
        Ok(reads_keys && !e.term.paste()? && !only_shells(front))
    }
    /// The title the running program last set, empty until it sets one.
    pub fn title(&self) -> Result<std::borrow::Cow<'_, str>> {
        self.inner.as_ref().unwrap().term.title()
    }
    /// The parts of the Kitty keyboard protocol that the program asked for, 0 if none.
    pub fn keyboard(&self) -> Result<u8> {
        self.inner.as_ref().unwrap().term.keyboard()
    }
    /// Whether the terminal bell rang since the last call.
    pub fn take_bell(&mut self) -> bool {
        self.inner.as_mut().unwrap().term.take_bell()
    }
    pub fn ended(&self) -> bool {
        self.inner.as_ref().unwrap().eof
    }
    pub fn status(&mut self) -> Result<Option<ExitStatus>> {
        let e = self.inner.as_mut().unwrap();
        e.reap()?;
        Ok(e.status)
    }
    /// Read at most one block; true for new output or the transition to EOF.
    /// Drain through EOF even if the child has already exited.
    pub fn pump(&mut self, timeout: Duration) -> Result<bool> {
        Ok(self.pump_block(timeout)?.is_some())
    }

    // None means dry, Some(0) is the transition to EOF.
    pub(super) fn pump_block(&mut self, timeout: Duration) -> Result<Option<usize>> {
        // A descendant can keep the PTY open after the shell exits.
        // Reap the leader independently, without discarding final output.
        self.inner.as_mut().unwrap().reap()?;
        self.read_block(timeout)
    }

    /// Sleep until the PTY, a viewer command or a pending write needs service.
    /// The viewer's socket is a notification only; the PTY stays with its owner.
    /// A closed viewer must interrupt even a write waiting behind a full PTY.
    pub fn wait_for_activity(
        &mut self,
        wake: std::os::fd::BorrowedFd<'_>,
        writing: bool,
        listen: bool,
    ) -> Result<bool> {
        let ended = self.ended();
        let patience = self.patience(500);
        // The terminal takes bytes all the time, but the program is not ready for them.
        let waits = writing && self.line_waits();
        let e = self.inner.as_mut().unwrap();
        let replies = self.remaining == 0 && !e.term.pending_replies().is_empty();
        // A descendant can hold the PTY open silently after leader exit.
        // Keep reaping bounded, but don't wake for queued keys behind a suffix.
        let timeout = if replies {
            patience.min(e.retry_delay.as_millis() as i32)
        } else {
            patience
        };
        let timeout = self.clock.timeout(Instant::now(), self.deferred, timeout);
        let timeout = if waits {
            timeout.min(LINE_LOOK)
        } else {
            timeout
        };
        // A search goes on between two looks at the terminal and the viewer.
        let timeout = match self.reading.finding.is_empty() {
            // Only the viewer can want something now.
            true if ended => -1,
            true => timeout,
            false => 0,
        };
        let mut fds = [
            libc::pollfd {
                fd: if ended { -1 } else { e.master.as_raw_fd() },
                events: libc::POLLIN
                    | if writing && !replies && !waits {
                        libc::POLLOUT
                    } else {
                        0
                    },
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: if listen { libc::POLLIN } else { 0 },
                revents: 0,
            },
        ];
        // SAFETY: both descriptors and poll entries live across this call.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) } < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        Ok(fds[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0)
    }

    /// Apply ready output before encoding a new key, with a bounded turn
    /// for each desktop. Check the leader once, even on a dry drain.
    pub fn drain_desktop(&mut self) -> Result<bool> {
        self.drain_blocks::<0>(|_| {})
    }

    // Darwin often splits one large write into 1 KiB reads with a brief
    // gap between them. Retry only after progress, within the same turn
    // budget. Never block for data or retry past a blocked reply.
    pub(super) fn drain_blocks<const RETRIES: u8>(
        &mut self,
        mut observe: impl FnMut(usize),
    ) -> Result<bool> {
        let mut packed = false;
        self.drain_with::<RETRIES>(|d, timeout, retry| {
            // On Apple Silicon back-to-back reads often exhaust both
            // retries before the writer can refill the PTY. Space out
            // only those probes, not the first read or a short tail.
            if cfg!(all(target_os = "macos", target_arch = "aarch64")) && retry && packed {
                for _ in 0..128 {
                    std::hint::spin_loop();
                }
            }
            let block = d.read_block(timeout)?;
            if let Some(n) = block {
                packed = n >= 1024;
                observe(n);
            }
            Ok(block.is_some())
        })
    }

    fn drain_with<const RETRIES: u8>(
        &mut self,
        mut read: impl FnMut(&mut Self, Duration, bool) -> Result<bool>,
    ) -> Result<bool> {
        let mut changed = false;
        let mut empty = 0;
        let blocks = if cfg!(target_os = "linux") { 16 } else { 32 };
        for _ in 0..blocks {
            if read(self, Duration::ZERO, empty > 0)? {
                changed = true;
                empty = 0;
            } else {
                let e = self.inner.as_mut().unwrap();
                if !changed || empty == RETRIES || e.eof || !e.term.pending_replies().is_empty() {
                    break;
                }
                empty += 1;
            }
        }
        self.inner.as_mut().unwrap().reap()?;
        Ok(changed)
    }

    fn read_block(&mut self, timeout: Duration) -> Result<Option<usize>> {
        let e = self.inner.as_mut().unwrap();
        if e.retired {
            return Err(bad("terminal unavailable"));
        }
        if e.eof {
            return Ok(None);
        }
        let timeout = if e.term.pending_replies().is_empty() {
            timeout
        } else {
            timeout.min(e.retry_delay)
        };
        let mut buf = [0; 8192];
        let block = read_pty(
            &e.master,
            &mut buf,
            timeout.as_millis().min(i32::MAX as u128) as i32,
        )
        .inspect_err(|_| e.retired = true)?;
        match block {
            Some(0) => {
                e.end();
                (self.held.whole, self.held.fresh) = (false, false);
            }
            Some(n) => {
                let begins = self.held.begins(&buf[..n]);
                let (seen, rest) = buf[..n].split_at(begins.unwrap_or(0));
                e.term.feed(seen);
                if begins.is_some() && !e.term.held()? {
                    // One that draws without a rest is never seen between two frames.
                    self.reading.surface.look(&mut e.term)?;
                    self.held.since = None;
                    (self.held.whole, self.held.fresh) = (true, true);
                }
                e.term.feed(rest);
                if self.held.whole && !e.term.held()? {
                    // There is a newer whole one.
                    (self.held.whole, self.held.fresh) = (false, false);
                }
                if self.remaining == 0 {
                    e.flush_replies();
                }
            }
            None if self.remaining == 0 => e.flush_replies(),
            None => (),
        }
        Ok(block)
    }
    fn live(&mut self) -> Result<&mut Execution> {
        let e = self.inner.as_mut().unwrap();
        e.reap()?;
        if e.retired || e.eof || e.status.is_some() {
            return Err(bad("terminal unavailable"));
        }
        Ok(e)
    }
    fn idle(&mut self) -> Result<&mut Execution> {
        if self.remaining != 0 {
            return Err(bad("complete the current input first"));
        }
        self.live()
    }
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        let (reading, e) = (&mut self.reading, self.inner.as_mut().unwrap());
        reading.before_resize(&e.term)?;
        let gone = |e: &Execution| e.eof || e.status.is_some() && !e.retired;
        if !gone(e) {
            let told = if self.remaining != 0 {
                Err(bad("complete the current input first"))
            } else if e.retired {
                Err(bad("terminal unavailable"))
            } else {
                e.resize(cols, rows, LOCAL_LIMIT)
            };
            if told.is_ok() {
                return reading.resized(&e.term);
            }
            // The shell can end at any moment, also just now.
            e.reap()?;
            if !gone(e) {
                return told;
            }
        }
        let limits = (10..=LOCAL_LIMIT[0], 2..=LOCAL_LIMIT[1]);
        if !limits.0.contains(&cols) || !limits.1.contains(&rows) {
            return Err(bad("size outside limits"));
        }
        // Another program may still use its terminal. If none does, there is nobody to
        // tell. What they leave wraps anew either way.
        if !e.eof {
            let _ = io::size(&e.master, cols, rows);
        }
        e.term.resize(cols, rows)?;
        reading.resized(&e.term)
    }

    /// After the end: let go of the terminal and of its program, and keep what it left to
    /// scroll, search and copy.
    pub fn retire(&mut self) -> Result<()> {
        if !self.ended() {
            return Err(bad("the terminal has not ended"));
        }
        let e = self.inner.as_mut().unwrap();
        e.master = File::open("/dev/null")?;
        end(&mut e.child);
        Ok(())
    }
    /// One nonblocking input attempt. Advance only by the returned count.
    /// On a short write (including zero), pump output and retry just the
    /// suffix before sending any further input. Never replay a prefix.
    pub fn try_input(&mut self, bytes: &[u8]) -> Result<usize> {
        use std::io::{ErrorKind, Write};
        let remaining = self.remaining;
        if remaining != 0 && bytes.len() != remaining {
            return Err(bad("expected the unwritten input suffix"));
        }
        let e = self.live()?;
        if remaining == 0 && !e.input_ready().map_err(bad)? {
            return Ok(0);
        }
        let keys = io::line_keys(&e.master);
        // A line that is too long already has waited once.
        let too_long = |keys| !e.line.cut && !e.line.takes(bytes, keys);
        if remaining == 0 && keys.as_ref().is_some_and(too_long) {
            let since = *self.long.get_or_insert_with(Instant::now);
            if since.elapsed() < LINE_PATIENCE {
                return Ok(0);
            }
        }
        let e = self.live()?;
        let written = match (&e.master).write(bytes) {
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                return Ok(0);
            }
            result => result?,
        };
        e.line.wrote(&bytes[..written], keys.as_ref());
        if written == bytes.len() {
            e.flush_replies();
        }
        self.remaining = bytes.len() - written;
        // Not before: the terminal can be full, and the wait does not begin again.
        self.long = None;
        Ok(written)
    }
    /// Whether the input waits until the program can take a line of its length.
    pub(super) fn line_waits(&self) -> bool {
        self.long.is_some()
    }
    /// Encode the entire paste for one try_input sequence. A mode change
    /// during the paste must not remove its closing delimiter.
    pub fn paste_bytes(&mut self, text: &[u8]) -> Result<Vec<u8>> {
        let e = self.idle()?;
        // A pasted delimiter must never be able to end the bracket early.
        let mut text = super::protocol::pasteable(text).map_err(bad)?;
        if !e.term.paste()? {
            // Then every line ends with the key that a person would press.
            text = text.replace('\n', "\r");
        }
        e.paste_bytes(text.as_bytes())
    }
    /// Encode a cursor key once for the same nonblocking suffix handling
    /// as text. Never re-encode partially written keys after a mode change.
    pub fn cursor_bytes(&mut self, key: u8) -> Result<Vec<u8>> {
        self.idle()?.key_bytes(&[key])
    }

    /// What a key sends to a program that asked for the Kitty keyboard protocol, or
    /// `None` if the program in front did not.
    pub fn press_bytes(&mut self, key: &super::Key) -> Result<Option<Vec<u8>>> {
        self.idle()?.press_bytes(key)
    }

    /// A cursor key (A/B/C/D/H/F).
    pub fn key(&mut self, key: &[u8]) -> Result<()> {
        if key.len() != 1 {
            return Err(bad("expected a cursor key"));
        }
        self.idle()?.key(key)
    }
    pub fn mouse(&mut self, button: u8, release: bool, x: u16, y: u16) -> Result<()> {
        self.idle()?.mouse(button, release.into(), x, y)
    }
    /// What a pointer event sends to the program, in xterm's button codes. Often nothing.
    pub fn pointer_bytes(&mut self, button: u8, up: bool, x: u16, y: u16) -> Result<Vec<u8>> {
        let e = self.inner.as_ref().unwrap();
        e.pointer_bytes(button, up, x, y)
    }
    /// What turning the wheel sends to a program that does not follow the mouse.
    pub fn wheel_bytes(&mut self, rows: i32) -> Result<Vec<u8>> {
        self.inner.as_ref().unwrap().wheel_bytes(rows)
    }
    /// Tell programs that ask what the view's text, ground and cursor look like.
    pub fn show_in(&mut self, colors: [[u8; 3]; 3]) -> Result<()> {
        self.inner.as_mut().unwrap().term.show_in(colors)
    }

    /// Keep at least this many rows above the screen. Many fewer than before
    /// drops the oldest at once.
    pub fn keep_rows(&mut self, rows: usize) -> Result<()> {
        // A view of dropped rows now shows others.
        self.reading.surface.valid = false;
        self.inner.as_mut().unwrap().term.keep_rows(rows)
    }

    fn read(&mut self) -> (&mut Reading, &mut Engine) {
        (&mut self.reading, &mut self.inner.as_mut().unwrap().term)
    }

    /// Scroll the view by parts of a [`ROW`], up when negative. True if it
    /// moved. Works after the shell has ended, because it sends nothing.
    pub fn scroll(&mut self, by: i32) -> Result<bool> {
        let (reading, term) = self.read();
        reading.scroll(term, by)
    }

    /// Move the view to a place above the running screen, in parts of a [`ROW`].
    pub fn scroll_to(&mut self, up: i64) -> Result<bool> {
        let (reading, term) = self.read();
        reading.scroll_to(term, up)
    }

    /// Change what is selected. The next view shows it.
    pub fn mark(&mut self, mark: Mark) -> Result<()> {
        let (reading, term) = self.read();
        reading.mark(term, mark)
    }

    /// The web address that a cell of a view leads to, and the cells in that view that do.
    pub fn link(&mut self, view: u32, at: (usize, usize)) -> Result<Option<super::Link>> {
        self.lead(view, at, super::links::at)
    }

    /// The word in a cell of a view that is no web address, and the cells in that view that
    /// show it. It can be the name of a file.
    pub fn word(&mut self, view: u32, at: (usize, usize)) -> Result<Option<super::Link>> {
        self.lead(view, at, super::links::word)
    }

    fn lead(
        &mut self,
        view: u32,
        at: (usize, usize),
        find: fn(&Engine, (usize, usize)) -> Result<Option<super::Link>>,
    ) -> Result<Option<super::Link>> {
        let (reading, term) = self.read();
        let Some((cell, top)) = reading.surface.marks.cell(term, view, at)? else {
            return Ok(None);
        };
        let Some(mut link) = find(term, cell)? else {
            return Ok(None);
        };
        let screen = term.screen()?;
        // With part of a row above the view there is part of another one below.
        let rows = usize::from(screen.rows) + usize::from(reading.surface.below.is_some());
        let last = (rows - 1, usize::from(screen.cols) - 1);
        let [from, to] = link.at;
        link.at = [
            (from.0.checked_sub(top)).map_or((0, 0), |y| (y, from.1)),
            (to.0 - top, to.1).min(last),
        ];
        Ok(Some(link))
    }

    /// The selected text, with what is not in view.
    pub fn marked_text(&mut self) -> Result<Option<String>> {
        let (reading, term) = self.read();
        reading.marked_text(term)
    }

    /// Go to the next match of `text`, up or down, once `find_step` has looked
    /// far enough. Asking again before that goes further. An empty text ends
    /// the search.
    pub fn find(&mut self, text: &str, up: bool) -> Result<()> {
        let (reading, term) = self.read();
        reading.find(term, text, up)
    }

    /// A search has no answer yet: `find_step` is due.
    #[cfg(target_os = "macos")]
    pub(crate) fn searching(&self) -> bool {
        self.reading.searching()
    }

    /// The viewer has shown every answer up to now.
    #[cfg(target_os = "macos")]
    pub(crate) fn seen(&mut self) {
        self.reading.unseen = None;
    }

    /// Go back to where the view was before the answers that the viewer never showed.
    #[cfg(target_os = "macos")]
    pub(crate) fn go_back(&mut self) -> Result<()> {
        let (reading, term) = self.read();
        reading.go_back(term)
    }

    /// Forget the searches without an answer, so that none moves the view later.
    pub fn stop_finding(&mut self) {
        self.reading.stop_finding();
    }

    /// Search for a moment. When that ends the search, the answer is where
    /// it stands now.
    pub fn find_step(&mut self) -> Result<Option<Matches>> {
        let (reading, term) = self.read();
        reading.find_step(term)
    }

    fn refresh(&mut self) -> Result<()> {
        let e = self.inner.as_mut().unwrap();
        if e.retired {
            return Err(bad("terminal unavailable"));
        }
        self.reading.surface.refresh(&mut e.term)
    }

    /// Whether there is something to present, after a read that brought `output` and with
    /// `view` if the user moved or marked the view. Output waits for the end of its frame.
    /// One that takes longer than `WHOLE` is shown as it is, as a program can forget to
    /// end it.
    pub fn shows(&mut self, output: bool, view: bool) -> Result<bool> {
        self.held.withheld |= output;
        let e = self.inner.as_mut().unwrap();
        let mut held = !e.eof && !e.retired && e.term.held()?;
        if held {
            let since = self.held.since.get_or_insert_with(Instant::now);
            if since.elapsed() >= WHOLE {
                e.term.let_go()?;
                held = false;
            }
        }
        if held && !view {
            return Ok(std::mem::take(&mut self.held.fresh));
        }
        if !held {
            self.held.since = None;
        }
        (self.held.whole, self.held.fresh) = (false, false);
        Ok(std::mem::take(&mut self.held.withheld) || view)
    }

    /// How many milliseconds to wait, `normal` at most, if a frame is not finished.
    pub(super) fn patience(&self, normal: i32) -> i32 {
        self.held.since.map_or(normal, |since| {
            let left = WHOLE.saturating_sub(since.elapsed()).as_nanos();
            normal.min(left.div_ceil(1_000_000) as i32)
        })
    }

    /// For a viewer that drains before handling input. Flush on interaction and EOF;
    /// otherwise retain pending damage across turns, including dry polls.
    pub fn present_if_due(
        &mut self,
        changed: bool,
        interactive: bool,
    ) -> Result<Option<Presentation<'_>>> {
        self.deferred |= changed;
        let urgent = interactive || self.ended();
        if !self.clock.ready(Instant::now(), self.deferred, urgent) || !self.deferred {
            return Ok(None);
        }
        self.deferred = false;
        self.present().map(Some)
    }

    /// One local painter consumes accumulated damage; no packet or grid copy.
    pub fn present(&mut self) -> Result<Presentation<'_>> {
        self.read_view()?;
        self.held.whole = false;
        Ok(self.reading.surface.present())
    }

    /// The whole screen from before an unfinished frame, if that was not presented yet.
    fn read_view(&mut self) -> Result<()> {
        if self.held.whole {
            let (reading, term) = self.read();
            return reading.surface.take(term);
        }
        self.refresh()
    }

    /// Independent owned snapshot. Reading it never consumes paint damage.
    pub fn snapshot(&mut self) -> Result<super::wire::View> {
        self.read_view()?;
        Ok(self.reading.surface.grid.clone())
    }
}

#[test]
fn the_last_deferred_row_needs_no_more_bytes_and_input_releases_the_next_echo() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    let now = Instant::now();
    d.clock.next = Some(now + Duration::from_secs(3));
    d.inner.as_mut().unwrap().term.feed(b"last");
    assert!(d.present_if_due(true, false)?.is_none());
    let due = d.clock.next.unwrap();
    let before = due - Duration::from_micros(1100);
    assert_eq!(d.clock.timeout(before, d.deferred, 500), 2);
    assert_eq!(d.clock.timeout(before, d.deferred, 1), 1);
    d.clock.next = Some(now);
    // With no new PTY bytes or input, poll must not take the 500 ms idle path.
    use std::os::{fd::AsFd, unix::net::UnixStream};
    let (wake, _writer) = UnixStream::pair()?;
    let start = Instant::now();
    assert!(d.wait_for_activity(wake.as_fd(), false, true)?);
    assert!(start.elapsed() < Duration::from_millis(250));
    let cut = d.present_if_due(false, false)?.expect("quiet tail");
    assert_eq!(
        super::view::PaintedRow::at(cut.grid, 0).unwrap().text,
        "last"
    );
    assert_eq!(d.clock.timeout(now, d.deferred, 500), 500);
    assert!(d.present_if_due(false, true)?.is_none());
    d.inner.as_mut().unwrap().term.feed(b"!");
    assert!(d.present_if_due(true, false)?.is_some());
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn burst_retries_only_after_progress_and_counts_gaps_against_the_turn() -> Result<()> {
    let mut direct = Direct::spawn(Command::new("/usr/bin/true"))?;
    for (pattern, expected_reads) in [
        ("-+", 1),           // No initial progress.
        ("+--+--+---+", 10), // Each success renews the allowance, not the turn.
        ("+-", 32),          // Even alternating gaps must yield.
    ] {
        let mut blocks = pattern.bytes().cycle();
        let mut reads = 0;
        let mut previous_empty = false;
        let changed = direct.drain_with::<2>(|_, timeout, retry| {
            assert!(timeout.is_zero());
            assert_eq!(retry, previous_empty, "{pattern} after {reads} reads");
            reads += 1;
            previous_empty = blocks.next() == Some(b'-');
            Ok(!previous_empty)
        })?;
        assert_eq!(changed, pattern.starts_with('+'));
        assert_eq!(reads, expected_reads, "{pattern}");
    }
    Ok(())
}

/// End a program whose terminal was closed. One that ignores the hangup cannot keep the
/// worker waiting indefinitely for a voluntary exit.
fn end(child: &mut std::process::Child) {
    let until = std::time::Instant::now() + Duration::from_millis(250);
    loop {
        match child.try_wait() {
            // In particular, ECHILD means the PID may no longer be ours.
            Err(_) | Ok(Some(_)) => return,
            Ok(None) if std::time::Instant::now() >= until => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    if child.kill().is_ok() {
        let _ = child.wait();
    } else {
        // A failed signal is not evidence that a blocking wait can finish.
        let _ = child.try_wait();
    }
}

impl Drop for Direct {
    fn drop(&mut self) {
        let Execution {
            master, mut child, ..
        } = self.inner.take().unwrap();
        drop(master);
        end(&mut child);
    }
}

#[test]
#[ignore = "release stage timings, not presentation latency"]
fn projection_stages() -> Result<()> {
    use super::{append_cell, metadata, row_capacity, view, wire};
    use std::{hint::black_box, time::Instant};
    println!(
        "work,frame,feed_ns,full_ns,incremental_ns,repaint,host_extract_ns,host_rows,payload_bytes,encode_ns,apply_ns,painted_ns,cached_ns"
    );
    for work in ["typing", "cursor", "styled", "scroll"] {
        let (mut reference, mut local, mut host) = (terminal()?, terminal()?, terminal()?);
        let mut surface = Surface::default();
        let mut replica = view::Replica::default();
        let generation = replica.attach();
        let lines: Vec<_> = (0..41)
            .map(|i| format!("{i:02}{}\r\n", "abcdefghij".repeat(11)))
            .collect();
        for t in [&mut reference, &mut local, &mut host] {
            t.resize(120, 40)?;
            t.feed(lines[..40].concat().as_bytes());
        }
        surface.refresh(&mut local)?;
        surface.present();
        let rows = host.rows(true, row_capacity(120), append_cell)?;
        replica
            .frame(
                generation,
                super::ROWS,
                0,
                &wire::delta(metadata(&host.screen()?), &rows),
            )
            .unwrap();
        for i in 0..221 {
            let bytes = match work {
                "typing" => ["\x1b[9;5Ha", "\x1b[9;5Hb"][i % 2],
                "cursor" => ["\x1b[4;1H", "\x1b[31;6H"][i % 2],
                "styled" => [
                    "\x1b[9;5H\x1b[1;31m界e\u{301}\x1b[0m",
                    "\x1b[9;5H\x1b[4;44m界e\u{301}\x1b[0m",
                ][i % 2],
                _ => &lines[i % lines.len()],
            }
            .as_bytes();
            reference.feed(bytes);
            let start = Instant::now();
            let meta = metadata(&reference.screen()?);
            let rows = reference.rows(true, row_capacity(meta[0]), append_cell)?;
            let full = start.elapsed();

            local.feed(bytes);
            let start = Instant::now();
            surface.refresh(&mut local)?;
            let frame = surface.present();
            let incremental = start.elapsed();
            assert_eq!(frame.grid.meta, meta);
            assert!(
                rows.iter()
                    .all(|(y, row)| &frame.grid.rows[usize::from(*y)] == row)
            );

            let start = Instant::now();
            host.feed(bytes);
            let feed = start.elapsed();
            let start = Instant::now();
            let meta = metadata(&host.screen()?);
            let rows = host.rows(false, row_capacity(meta[0]), append_cell)?;
            let extract = start.elapsed();
            let start = Instant::now();
            let p = wire::delta(meta, &rows);
            let encode = start.elapsed();
            let start = Instant::now();
            replica
                .frame(generation, super::ROWS, i as u64 + 1, &p)
                .unwrap();
            let apply = start.elapsed();
            assert_eq!(replica.grid(), frame.grid);
            let start = Instant::now();
            let all = black_box(view::Rows::painted(replica.grid()));
            let painted = start.elapsed();
            let start = Instant::now();
            let cached = black_box(replica.painted_rows());
            let reuse = start.elapsed();
            assert_eq!(all.text.len(), cached.len());
            for (y, row) in cached.iter().enumerate() {
                assert_eq!(row.text, all.text[y]);
                assert_eq!(row.widths, all.widths[y]);
                assert_eq!(row.runs, all.lines[y]);
            }
            if i >= 20 {
                println!(
                    "{work},{i},{},{},{},{},{},{},{},{},{},{},{}",
                    feed.as_nanos(),
                    full.as_nanos(),
                    incremental.as_nanos(),
                    frame.repaint().count(),
                    extract.as_nanos(),
                    rows.len(),
                    p.len(),
                    encode.as_nanos(),
                    apply.as_nanos(),
                    painted.as_nanos(),
                    reuse.as_nanos()
                );
            }
        }
    }
    Ok(())
}

/// How much of a flood is the engine's work: the same output through the engine alone,
/// and through a direct shell's whole path from `cat` to a prepared screen.
#[test]
#[ignore = "release throughput measurement"]
fn flood_stages() -> Result<()> {
    const SIZE: usize = 32 << 20;
    let build = |i: usize| {
        format!(
            "\x1b[1;32m   Compiling\x1b[0m unit-{i} v0.{}.0 (/work/crates/unit-{i})\r\n",
            i % 90
        )
    };
    println!("output,path,run,mib_per_s");
    for (name, line) in [
        (
            "short lines",
            &(|_| "y\r\n".to_string()) as &dyn Fn(usize) -> String,
        ),
        ("build log", &build),
    ] {
        let mut text = String::with_capacity(SIZE + 100);
        for i in 0.. {
            if text.len() >= SIZE {
                break;
            }
            text.push_str(&line(i));
        }
        let path = std::env::temp_dir().join(format!("kajo-flood-{}", std::process::id()));
        // A PTY adds the carriage returns itself.
        std::fs::write(&path, text.replace("\r\n", "\n"))?;
        let cat = || {
            let mut cmd = Command::new("/bin/cat");
            cmd.arg(&path);
            cmd
        };
        for run in 0..5 {
            let rate = |path: &str, bytes: usize, took: Duration| {
                let rate = bytes as f64 / f64::from(1 << 20) / took.as_secs_f64();
                println!("{name},{path},{run},{rate:.0}");
            };
            let mut term = terminal()?;
            let start = Instant::now();
            // What one read from a macOS PTY returns at most.
            for block in text.as_bytes().chunks(1024) {
                term.feed(block);
            }
            rate("engine alone", text.len(), start.elapsed());

            let mut shell = Direct::spawn(cat())?;
            let (mut bytes, mut drawn, start) = (0, Instant::now(), Instant::now());
            while !shell.ended() {
                bytes += shell.pump_block(Duration::from_secs(1))?.unwrap_or(0);
                if drawn.elapsed() >= Duration::from_millis(8) {
                    shell.present()?;
                    drawn = Instant::now();
                }
            }
            rate("whole path", bytes, start.elapsed());
            // macOS repeats a carriage return when its buffer fills just after one, so
            // more bytes can arrive than were written. The end has to look the same.
            assert!(bytes >= text.len(), "part of the output is missing");
            let mut expected = Surface::default();
            expected.refresh(&mut term)?;
            assert_eq!(
                shell.snapshot()?,
                expected.grid,
                "another end of the output"
            );
            let status = loop {
                match shell.status()? {
                    Some(status) => break status,
                    None => std::thread::sleep(Duration::from_millis(1)),
                }
            };
            assert!(status.success(), "cat failed: {status}");
        }
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

#[test]
fn rejected_projection_forces_full_repaint_at_the_previous_size() -> Result<()> {
    let mut term = terminal()?;
    let mut surface = Surface::default();
    surface.refresh(&mut term)?;
    let last = surface.present().grid.clone();

    // Ghostty accepts this geometry, but the shared view rejects it after
    // extraction has cleaned the dirty flags. Keep the last good cut.
    term.resize(LOCAL_LIMIT[0] + 1, 24)?;
    term.feed(b"lost delta");
    assert!(surface.refresh(&mut term).is_err());
    assert_eq!(surface.grid, last);
    term.resize(80, 24)?;
    surface.refresh(&mut term)?;
    let recovered = surface.present();
    assert_eq!(recovered.repaint().count(), 24);
    assert_eq!(super::view::text(recovered.grid)[0], "lost delta");
    Ok(())
}

#[test]
fn changed_rows_match_independent_full_extraction_at_every_cut() -> Result<()> {
    use super::{append_cell, metadata, wire};
    let (mut t, mut reference) = (terminal()?, terminal()?);
    let mut surface = Surface::default();
    let mut painted = wire::View::default();
    for (i, bytes) in [
        "",
        "\x1b[9;5Ha",
        "\x1b[9;5Hb",
        "\x1b[15;3H",
        "\x1b[?25l",
        "\x1b[?25h\x1b[31;1m界e\u{301}\x1b[0m",
        "\x1b[?1049h\x1b[2J\x1b[Halt",
        "\x1b[?1049l",
        "resize",
        "abcdef",
        "\x1b[31mred\x1b[0m\x1b[5;1H",
        "\x1b]4;1;rgb:00/00/ff\x07",
        "\x1b]104\x07",
        "\x1b[2J",
        "\x1bc",
    ]
    .iter()
    .enumerate()
    {
        for engine in [&mut t, &mut reference] {
            if *bytes == "resize" {
                engine.resize(91, 28)?;
            } else {
                engine.feed(bytes.as_bytes())
            }
        }
        let expected = reference.rows(true, 0, append_cell)?;
        let meta = metadata(&reference.screen()?);
        let mut full = wire::View::default();
        full.apply(&wire::delta(meta, &expected)).unwrap();
        surface.refresh(&mut t)?;
        // Skip painting this cut; the cursor moves next.
        if i == 2 {
            continue;
        }
        let frame = surface.present();
        let changed: Vec<_> = frame.repaint().collect();
        match i {
            0 => assert_eq!(changed.len(), 24),
            1 => assert_eq!(changed, [0, 8]),
            3 => assert_eq!(changed, [8, 14]),
            4 => assert_eq!(changed, [14]),
            8 => assert_eq!(changed.len(), 28),
            _ => (),
        }
        painted.meta = frame.grid.meta;
        painted.rows.resize(usize::from(meta[1]), Vec::new());
        for y in changed {
            painted.rows[y] = frame.grid.rows[y].clone();
        }
        assert!(painted == full, "incomplete repaint at {i}");
        assert!(frame.grid == &full, "stale grid at {i}");
        surface.refresh(&mut t)?;
        assert_eq!(surface.present().repaint().count(), 0, "idle at {i}");
    }
    Ok(())
}

#[test]
fn pumping_reaps_the_shell_without_a_status_request_and_keeps_final_output() -> Result<()> {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "printf final; exit 23"]);
    let mut d = Direct::spawn(cmd)?;
    let until = std::time::Instant::now() + Duration::from_secs(3);
    while !d.ended() || d.inner.as_ref().unwrap().status.is_none() {
        assert!(std::time::Instant::now() < until, "missing exit or PTY end");
        d.pump(Duration::from_millis(10))?;
        if d.ended() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(d.status()?.unwrap().code(), Some(23));
    assert_eq!(super::view::text(&d.snapshot()?)[0], "final");
    Ok(())
}

#[test]
fn a_program_gets_only_the_pointer_events_it_asked_for() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    let mut sent = |modes: &str, button, x| {
        let term = &mut d.inner.as_mut().unwrap().term;
        term.feed(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l");
        term.feed(modes.as_bytes());
        String::from_utf8(d.pointer_bytes(button, false, x, 2).unwrap()).unwrap()
    };
    let (press, drag, hover, wheel) = (0, 32, 35, 64);
    for button in [press, drag, hover, wheel] {
        assert_eq!(sent("", button, 3), "");
    }
    let clicks = "\x1b[?1000h\x1b[?1006h";
    assert_eq!(sent(clicks, press | 16, 3), "\x1b[<16;3;2M");
    assert_eq!(sent(clicks, wheel, 3), "\x1b[<64;3;2M");
    assert_eq!(sent(clicks, drag, 3), "");
    let drags = "\x1b[?1002h\x1b[?1006h";
    assert_eq!(sent(drags, drag | 8, 3), "\x1b[<40;3;2M");
    assert_eq!(sent(drags, hover, 3), "");
    assert_eq!(sent("\x1b[?1003h\x1b[?1006h", hover, 3), "\x1b[<35;3;2M");
    // The grid shrank while the event waited.
    assert_eq!(sent(clicks, press, 500), "");
    Ok(())
}

#[test]
fn the_wheel_is_arrow_keys_only_in_a_full_screen_program() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    let mut sent = |modes: &str, rows| {
        d.inner.as_mut().unwrap().term.feed(modes.as_bytes());
        String::from_utf8(d.wheel_bytes(rows).unwrap()).unwrap()
    };
    assert_eq!(sent("", -3), "");
    assert_eq!(sent("\x1b[?1049h", -3), "\x1b[A\x1b[A\x1b[A");
    // less and vim ask for the other form of the arrows.
    assert_eq!(sent("\x1b[?1h", 2), "\x1bOB\x1bOB");
    assert_eq!(sent("\x1b[?1007l", 2), "");
    Ok(())
}

/// What a program gets that writes down its input, for each turn of a viewer's wheel.
#[test]
fn a_viewers_wheel_is_what_the_program_wants_when_it_arrives() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("kajo-wheel-{}", std::process::id()));
    let _ = std::fs::remove_file(&dir);
    let mut program = Command::new("/bin/sh");
    program
        .args(["-c", "stty raw -echo; echo ready; exec cat > \"$0\""])
        .arg(&dir);
    let mut d = Direct::spawn(program)?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !dir.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut want = String::new();
    let mut turn = |modes: &str, button, bytes: Option<&str>| {
        let e = d.inner.as_mut().unwrap();
        e.term.feed(modes.as_bytes());
        assert_eq!(
            e.mouse(button, 0, 3, 2).is_ok(),
            bytes.is_some(),
            "{modes:?}"
        );
        want += bytes.unwrap_or_default();
    };
    // A shell: the arrow would bring back an old command.
    turn("", 64, None);
    turn("\x1b[?1049h", 64, Some("\x1b[A"));
    turn("\x1b[?1h", 65, Some("\x1bOB"));
    // Only the wheel stands for arrows, and not where the program wants none.
    turn("", 0, None);
    turn("\x1b[?1007l", 64, None);
    turn(
        "\x1b[?1007h\x1b[?1000h\x1b[?1006h",
        64,
        Some("\x1b[<64;3;2M"),
    );
    turn("\x1b[?1000l\x1b[?1049l", 64, None);
    let got = || std::fs::read_to_string(&dir).unwrap_or_default();
    while got().len() < want.len() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(got(), want);
    let _ = std::fs::remove_file(&dir);
    Ok(())
}

#[cfg(test)]
fn found_text(d: &mut Direct, text: &str, up: bool) -> Result<(usize, usize, String)> {
    d.find(text, up)?;
    let Matches { at, total, .. } = loop {
        if let Some(count) = d.find_step()? {
            break count;
        }
    };
    let cut = d.present()?;
    let mut seen = String::new();
    if let Some([from, to]) = cut.found {
        for y in from.0..=to.0 {
            let row = super::view::PaintedRow::at(cut.grid, y).unwrap();
            let start = if y == from.0 { from.1 } else { 0 };
            let end = if y == to.0 { to.1 + 1 } else { usize::MAX };
            seen.extend(row.text.chars().take(end).skip(start));
        }
    }
    Ok((at, total, seen))
}

#[test]
fn a_search_goes_up_from_the_newest_match_and_brings_each_into_view() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(20, 5)?;
    for i in 0..60 {
        let line = if i % 20 == 7 { "an Error here" } else { "fine" };
        d.inner
            .as_mut()
            .unwrap()
            .term
            .feed(format!("{line} {i}\r\n").as_bytes());
    }
    let hit = |at| (at, 3, "Error".to_owned());
    assert_eq!(found_text(&mut d, "error", false)?, hit(1));
    assert!(d.present()?.scrolled);
    assert_eq!(found_text(&mut d, "error", true)?, hit(2));
    assert_eq!(found_text(&mut d, "error", true)?, hit(3));
    // Around at the end, and back down.
    assert_eq!(found_text(&mut d, "error", true)?, hit(1));
    assert_eq!(found_text(&mut d, "error", false)?, hit(3));
    assert_eq!(found_text(&mut d, "error", false)?, hit(2));
    // The highlight stays on its words when output and scrolling move them.
    let before = d.present()?.found.unwrap();
    d.inner.as_mut().unwrap().term.feed(b"more\r\nmore\r\n");
    assert_eq!(d.present()?.found, Some(before));
    d.scroll(ROW)?;
    assert_eq!(d.present()?.found.unwrap()[0].0, before[0].0 - 1);
    d.scroll(i32::MAX)?;
    assert_eq!(d.present()?.found, None);

    assert_eq!(found_text(&mut d, "missing", true)?, (0, 0, String::new()));
    d.find("", true)?;
    assert!(d.find_step()?.is_none());
    Ok(())
}

#[test]
fn a_shell_never_keeps_fewer_rows_than_were_asked_for() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(200, 50)?;
    d.keep_rows(500)?;
    let line = [&[b'x'; 100][..], b"\r\n"].concat();
    let mut before = 0;
    for cols in [200, 80, 20, 10, 40, 512, 80] {
        d.resize(cols, 50)?;
        let term = &mut d.inner.as_mut().unwrap().term;
        // A narrower grid wraps what was kept into more rows. A wider one joins
        // them again, and what is gone does not come back.
        let kept = term.screen()?.history;
        assert!(
            kept >= 500 || cols > before,
            "{kept} from {before} to {cols}"
        );
        before = cols;
        term.feed(&line.repeat(12_000));
        let (mut low, mut high) = (usize::MAX, 0);
        for _ in 0..6000 {
            term.feed(b"line\r\n");
            let rows = term.screen()?.history;
            (low, high) = (low.min(rows), high.max(rows));
        }
        let page = 48_000 / usize::from(cols);
        assert!(low >= 500, "{low} at {cols} columns");
        assert!(high <= 501 + page, "{high} at {cols} columns");
        // For the next width to wrap.
        term.feed(&line.repeat(2000));
    }
    d.keep_rows(0)?;
    let term = &mut d.inner.as_mut().unwrap().term;
    term.feed(&b"line\r\n".repeat(100));
    assert_eq!(term.screen()?.history, 0);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn a_program_with_the_screen_or_the_cursor_keys_takes_the_page_keys() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    assert!(!d.takes_pages()?);
    for mode in [1049, 1] {
        for (change, takes) in [('h', true), ('l', false)] {
            let bytes = format!("\x1b[?{mode}{change}");
            d.desktop().term.feed(bytes.as_bytes());
            assert_eq!(d.takes_pages()?, takes, "{mode}{change}");
        }
    }
    Ok(())
}

#[test]
fn a_scroll_bar_moves_the_view_to_a_place() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(20, 5)?;
    d.keep_rows(1000)?;
    (d.inner.as_mut().unwrap().term).feed(&b"row\r\n".repeat(60));
    let most = d.present()?.place.1;
    assert!(most >= 50);
    let row = i64::from(ROW);
    // The engine stands on whole rows. A view between two is a part below the upper one.
    for (to, place, part, moves) in [
        (10 * row + 64, 11, 192, true),
        (10 * row + 64, 11, 192, false),
        (3 * row, 3, 0, true),
        (i64::MAX, most, 0, true),
        (-5, 0, 0, true),
    ] {
        assert_eq!(d.scroll_to(to)?, moves, "to {to}");
        let shown = d.present()?;
        assert_eq!((shown.place, shown.part), ((place, most), part), "to {to}");
    }
    Ok(())
}

/// They read single keys, as a program that wants them does.
#[cfg(target_os = "macos")]
#[test]
fn a_shell_inside_a_shell_leaves_the_page_keys() -> Result<()> {
    let mut cmd = Command::new("/bin/zsh");
    cmd.args(["-f", "-i"])
        .env("PS1", "OUTER> ")
        .env("TERM", "xterm-256color");
    let mut d = Direct::spawn(cmd)?;
    d.resize(80, 24)?;
    // The commands show too, so the quotes keep the words out of them.
    fn after(d: &mut Direct, typed: &str, word: &str) -> Result<(bool, bool)> {
        d.try_input(typed.as_bytes())?;
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            d.pump(Duration::from_millis(20))?;
            let shown = d.present()?;
            let rows = (0..shown.grid.rows.len())
                .filter_map(|y| super::view::PaintedRow::at(shown.grid, y))
                .map(|row| row.text.trim_end().to_owned())
                .collect::<Vec<_>>();
            if rows.iter().any(|row| row.contains(word)) {
                break;
            }
            assert!(Instant::now() < end, "no {word} in {rows:#?}");
        }
        let fd = d.inner.as_ref().unwrap().master.as_raw_fd();
        // SAFETY: the master is open.
        let front = unsafe { libc::tcgetpgrp(fd) } as u32;
        Ok((front != d.pid(), d.takes_pages()?))
    }
    // Leave a pager. Until the shell takes the terminal back, it eats what is typed.
    fn quit(d: &mut Direct) -> Result<()> {
        let fd = d.inner.as_ref().unwrap().master.as_raw_fd();
        // SAFETY: the master is open.
        let front = || unsafe { libc::tcgetpgrp(fd) };
        let pager = front();
        d.try_input(b"q")?;
        let end = Instant::now() + Duration::from_secs(8);
        while front() == pager {
            d.pump(Duration::from_millis(20))?;
            assert!(Instant::now() < end, "the pager stays");
        }
        Ok(())
    }
    // It reads keys and says nothing about it.
    fn less(d: &mut Direct, command: &str, word: &str) -> Result<()> {
        let less = "LESS= less -X --no-keypad";
        let typed = command.replace("less", less) + "\r";
        assert_eq!(after(d, &typed, word)?, (true, true), "{command}");
        quit(d)
    }
    assert_eq!(after(&mut d, "", "OUTER>")?, (false, false));
    let zsh = "PS1='IN''NER> ' /bin/zsh -f\r";
    assert_eq!(after(&mut d, zsh, "INNER>")?, (true, false));
    less(&mut d, "print 'ON''E' | less", "ONE")?;
    // A shell feeds it here, and runs it there.
    less(&mut d, "{ print 'TW''O'; sleep .2 } | less", "TWO")?;
    less(
        &mut d,
        "/bin/sh -c \"echo 'THR''EE' | less; true\"",
        "THREE",
    )?;
    // This shell says nothing about pasting.
    let bash = "PS1='BA''SH> ' /bin/bash --norc --noprofile\r";
    assert_eq!(after(&mut d, bash, "BASH>")?, (true, false));
    less(&mut d, "echo 'FO''UR' | less", "FOUR")?;
    // Over ssh a program is in front too, but the prompt behind it asks for pasting.
    let ssh = "printf '\\033[?2004h'; echo 'FI''VE' | LESS= less -X --no-keypad\r";
    assert_eq!(after(&mut d, ssh, "FIVE")?, (true, false));
    quit(&mut d)?;
    // It can also take the place of the first shell.
    assert!(!after(&mut d, "exit\rexit\rprint 'BA''CK'\r", "BACK")?.0);
    let file = std::env::temp_dir().join(format!("kajo-pager-{}", d.pid()));
    std::fs::write(&file, "INSTEAD\n")?;
    let exec = format!("exec env LESS= less -X --no-keypad '{}'\r", file.display());
    let instead = after(&mut d, &exec, "INSTEAD");
    std::fs::remove_file(&file)?;
    assert_eq!(instead?, (false, true));
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn a_dropped_search_goes_back_to_the_view_before_its_unseen_answers() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(20, 5)?;
    d.keep_rows(1000)?;
    let feed = |d: &mut Direct, bytes: &[u8]| d.inner.as_mut().unwrap().term.feed(bytes);
    let top = |d: &mut Direct| -> Result<String> {
        let cut = d.present()?;
        let row = super::view::PaintedRow::at(cut.grid, 0).unwrap();
        Ok(format!("{} {}", row.text.trim_end(), cut.part))
    };
    for i in 0..90 {
        let kind = if i % 30 == 0 { "hit" } else { "row" };
        feed(&mut d, format!("{kind}{i}\r\n").as_bytes());
    }
    for up in [0, 40 * ROW + 64] {
        d.scroll(-up)?;
        let before = top(&mut d)?;
        d.seen();
        // Two answers, one after the other, and output before they are dropped.
        for _ in 0..2 {
            found_text(&mut d, "hit", true)?;
            assert_ne!(top(&mut d)?, before);
        }
        feed(&mut d, b"more\r\n");
        d.find("", true)?;
        d.go_back()?;
        if up == 0 {
            assert!(!d.present()?.scrolled);
        } else {
            assert_eq!(top(&mut d)?, before);
        }
        // An answer that was seen stays.
        found_text(&mut d, "hit", true)?;
        let there = top(&mut d)?;
        d.seen();
        d.go_back()?;
        assert_eq!(top(&mut d)?, there);
        d.scroll(i32::MAX)?;
    }
    Ok(())
}

#[test]
fn searching_again_finds_what_arrived_after_there_was_no_match() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(20, 5)?;
    d.keep_rows(20_000)?;
    let feed = |d: &mut Direct, bytes: &[u8]| d.inner.as_mut().unwrap().term.feed(bytes);
    feed(&mut d, &b"fine\r\n".repeat(30));
    assert_eq!(found_text(&mut d, "late", true)?, (0, 0, String::new()));
    // Still on the screen, and then far up in the history.
    feed(&mut d, b"late\r\n");
    assert_eq!(found_text(&mut d, "late", true)?, (1, 1, "late".into()));
    assert_eq!(found_text(&mut d, "gone", true)?, (0, 0, String::new()));
    feed(&mut d, b"gone\r\n");
    feed(&mut d, &b"fine\r\n".repeat(15_000));
    assert_eq!(found_text(&mut d, "gone", true)?, (1, 1, "gone".into()));
    Ok(())
}

/// An empty terminal and no search. Many new terminals at once can fail to open.
#[cfg(test)]
fn start_over(d: &mut Direct) -> Result<()> {
    d.inner.as_mut().unwrap().term.feed(b"\x1bc");
    d.find("", true)?;
    assert_eq!(d.inner.as_ref().unwrap().term.scrolled()?, (0, 0));
    Ok(())
}

/// The engine keeps rows in pages, and the end of one can be anywhere on the screen.
#[test]
fn matches_are_in_order_wherever_the_engine_cuts_its_pages() -> Result<()> {
    // Wide rows make for short pages, so the last screen lies on more than two.
    for (size, most) in [((80, 24), 700), ((512, 256), 40)] {
        let mut d = Direct::spawn(Command::new("/bin/cat"))?;
        d.resize(size.0, size.1)?;
        d.keep_rows(20_000)?;
        for before in (0..most).step_by(7) {
            start_over(&mut d)?;
            let mut text = "hit 9\r\n".to_owned() + &"row\r\n".repeat(before);
            for n in (0..9).rev() {
                text += &format!("hit {n}\r\n");
                text += &"row\r\n".repeat(usize::from(size.1) / 5);
            }
            d.inner.as_mut().unwrap().term.feed(text.as_bytes());
            let mut go = |up| -> Result<(usize, String)> {
                let (at, total, _) = found_text(&mut d, "hit", up)?;
                assert_eq!(total, 10);
                let cut = d.present()?;
                let row = cut.found.expect("the match is in view")[0].0;
                let row = super::view::PaintedRow::at(cut.grid, row).unwrap();
                Ok((at, row.text.trim_end().to_owned()))
            };
            for n in (0..10).chain([0]) {
                assert_eq!(go(true)?, (n + 1, format!("hit {n}")), "{before}, {size:?}");
            }
            for n in (0..10).rev() {
                assert_eq!(
                    go(false)?,
                    (n + 1, format!("hit {n}")),
                    "{before}, {size:?}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn a_match_whose_text_is_gone_is_not_shown_and_the_next_one_is_the_newest() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(20, 5)?;
    let feed = |d: &mut Direct, bytes: &[u8]| d.inner.as_mut().unwrap().term.feed(bytes);
    feed(&mut d, b"hit 2\r\nhit 1\r\nhit 0");
    for at in 1..=2 {
        assert_eq!(found_text(&mut d, "hit", true)?, (at, 3, "hit".into()));
    }
    // Another program draws over it.
    feed(&mut d, b"\x1b[2;1Hrow");
    assert_eq!(d.present()?.found, None);
    // Or it only draws itself anew.
    feed(&mut d, b"\x1b[2;1Hhit");
    assert_eq!(d.present()?.found, Some([(1, 0), (1, 2)]));
    feed(&mut d, b"\x1b[2;1Hrow");
    assert_eq!(found_text(&mut d, "hit", true)?, (1, 2, "hit".into()));
    assert_eq!(d.present()?.found, Some([(2, 0), (2, 2)]));
    Ok(())
}

/// Its first row can be above the running screen, and on another page than its second one.
#[test]
fn a_wrapped_match_is_gone_when_either_of_its_rows_changes() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(512, 6)?;
    d.keep_rows(20_000)?;
    let feed = |d: &mut Direct, bytes: &[u8]| d.inner.as_mut().unwrap().term.feed(bytes);
    let mut seen = 0;
    // So wide a page has 93 rows, so the two are on different ones at one of these.
    for before in 60..140 {
        // Rows below it, and what is written over which of its rows.
        for (below, other) in [
            (3, "\x1b[2;500Hsome other text"),
            (3, "\x1b[3;1Hsome"),
            (5, "\x1b[1;1Hsome"),
        ] {
            start_over(&mut d)?;
            let text = "row\r\n".repeat(before) + &"x".repeat(510) + "hits";
            feed(&mut d, (text + &"\r\nrow".repeat(below)).as_bytes());
            // The engine does not find every one that is on two pages.
            if found_text(&mut d, "hits", true)?.0 == 0 {
                continue;
            }
            seen += 1;
            assert!(d.present()?.found.is_some(), "{before}, {below}");
            let later = [&b"\x1b[6;1H"[..], &b"\r\nrow".repeat(300)].concat();
            for bytes in [other.as_bytes(), &later] {
                feed(&mut d, bytes);
                assert_eq!(d.present()?.found, None, "{before}, {other:?}");
                // It can still be in the engine's list.
                let now = found_text(&mut d, "hits", true)?;
                assert_eq!(now, (0, 0, String::new()), "{before}, {other:?}");
            }
        }
    }
    assert!(seen > 230, "{seen} of 240");
    Ok(())
}

/// A match on one screen is nowhere on the other.
#[test]
fn a_match_stays_on_its_own_screen() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(20, 5)?;
    let feed = |d: &mut Direct, bytes: &[u8]| d.inner.as_mut().unwrap().term.feed(bytes);
    feed(&mut d, b"row\r\nhit");
    found_text(&mut d, "hit", true)?;
    let there = d.present()?.found;
    feed(&mut d, b"\x1b[?1049h\x1b[2;1Hsome other text, hit");
    assert_eq!(d.present()?.found, None);
    feed(&mut d, b"\x1b[?1049l");
    assert_eq!(d.present()?.found, there);
    // And the other way around.
    feed(&mut d, b"\x1b[?1049h\x1b[2;1Hsome other text, hit");
    assert_eq!(found_text(&mut d, "hit", true)?, (1, 1, "hit".into()));
    feed(&mut d, b"\x1b[?1049l");
    assert_eq!(d.present()?.found, None);
    // One that is above the running screen, as far down as a row of the other one.
    start_over(&mut d)?;
    feed(
        &mut d,
        &[&b"row\r\nhit"[..], &b"\r\nrow".repeat(2000)].concat(),
    );
    found_text(&mut d, "hit", true)?;
    assert!(d.present()?.found.is_some());
    feed(&mut d, b"\x1b[?1049h\x1b[2;1Hsome other text, hit");
    assert_eq!(d.present()?.found, None);
    Ok(())
}

/// Text up in the history does not change, so nothing looks there again.
#[test]
fn a_match_is_looked_at_once_more_when_it_leaves_the_screen() -> Result<()> {
    // The last one leaves through the new size alone: so wide a page has few rows.
    let sizes = [
        ((20, 5), (20, 5)),
        ((20, 5), (12, 5)),
        ((20, 5), (30, 5)),
        ((512, 256), (500, 2)),
    ];
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.keep_rows(20_000)?;
    for (gone, shown) in [(false, false), (false, true), (true, false), (true, true)] {
        for (from, to) in sizes {
            for more in [0, 5000] {
                start_over(&mut d)?;
                d.resize(from.0, from.1)?;
                let feed = |d: &mut Direct, bytes: &[u8]| {
                    d.inner.as_mut().unwrap().term.feed(bytes);
                };
                let below = "\r\nrow".repeat(usize::from(from.1) - 2);
                feed(
                    &mut d,
                    format!("a row\r\na long row, hit{below}").as_bytes(),
                );
                found_text(&mut d, "hit", true)?;
                if gone {
                    feed(&mut d, b"\x1b[2;1Hsome other text\x1b[999;1H");
                }
                if shown {
                    d.present()?;
                }
                // Without a new size, one frame can bring both the other text and the output.
                if to != from {
                    d.resize(to.0, to.1)?;
                }
                feed(&mut d, &b"\r\nrow".repeat(more));
                for _ in 0..2 {
                    d.present()?;
                }
                d.scroll(-i32::MAX)?;
                let at = d.present()?.found;
                let case = format!("{shown}, {from:?} to {to:?}, {more}: {at:?}");
                assert_eq!(at.is_none(), gone, "{case}");
            }
        }
    }
    Ok(())
}

#[test]
fn a_new_width_keeps_the_place_among_the_matches() -> Result<()> {
    for (at, scrolled) in [(1, false), (3, true)] {
        let mut d = Direct::spawn(Command::new("/bin/cat"))?;
        d.resize(20, 5)?;
        d.keep_rows(20_000)?;
        let mut text = String::new();
        for n in (0..6).rev() {
            text += &format!("a long row, hit {n}\r\n{}", "row\r\n".repeat(700 * n));
        }
        d.inner.as_mut().unwrap().term.feed(text.as_bytes());
        let shown = |d: &mut Direct| -> Result<String> {
            let cut = d.present()?;
            let row = cut.found.expect("the match is in view")[1].0;
            let row = super::view::PaintedRow::at(cut.grid, row).unwrap();
            Ok(row.text.trim_end().to_owned())
        };
        for n in 1..=at {
            assert_eq!(found_text(&mut d, "hit", true)?.0, n);
        }
        assert_eq!(d.present()?.scrolled, scrolled);
        // Each long row takes two now, and the engine begins its search again.
        d.resize(12, 5)?;
        if !scrolled {
            assert_eq!(shown(&mut d)?, format!("hit {}", at - 1));
        }
        let (now, total, _) = found_text(&mut d, "hit", true)?;
        assert_eq!((now, total), (at + 1, 6));
        assert_eq!(shown(&mut d)?, format!("hit {at}"));
        // Around the newest one to the oldest, which it has to look for first.
        for n in (1..=at).rev() {
            assert_eq!(found_text(&mut d, "hit", false)?.0, n);
        }
        d.resize(20, 5)?;
        for n in [6, 5] {
            assert_eq!(found_text(&mut d, "hit", false)?.0, n);
        }
    }
    Ok(())
}

#[test]
fn a_new_width_searches_as_far_as_the_place_and_no_further() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(80, 24)?;
    d.keep_rows(20_000)?;
    let lines = "e\r\n".repeat(AHEAD * 5 / 2);
    d.inner.as_mut().unwrap().term.feed(lines.as_bytes());
    let step = |d: &mut Direct, ways: &[bool]| -> Result<(usize, bool)> {
        for up in ways {
            d.find("e", *up)?;
        }
        loop {
            if let Some(found) = d.find_step()? {
                return Ok((found.at, found.more));
            }
        }
    };
    let far = AHEAD * 2;
    assert_eq!(step(&mut d, &vec![true; far])?, (far, true));
    assert_eq!(step(&mut d, &[true])?, (far + 1, false));
    d.resize(79, 24)?;
    assert_eq!(step(&mut d, &[true])?, (far + 2, false));
    assert_eq!(step(&mut d, &vec![false; far + 1])?, (1, false));
    // It knew the oldest one, and has to look for it again.
    d.resize(80, 24)?;
    assert_eq!(step(&mut d, &[false])?, (1, true));
    // The same when the match itself is gone.
    for (ways, now) in [
        (vec![true; far], (far + 1, true)),
        (vec![true], (far + 2, false)),
        (vec![false; far + 1], (1, false)),
    ] {
        assert_eq!(step(&mut d, &ways)?, now);
    }
    d.inner.as_mut().unwrap().term.feed(b"\x1b[H\x1b[J");
    d.resize(79, 24)?;
    assert_eq!(step(&mut d, &[true])?, (1, true));
    Ok(())
}

#[test]
fn a_search_crosses_a_soft_wrap_and_takes_its_text_literally() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(10, 5)?;
    let term = &mut d.inner.as_mut().unwrap().term;
    term.feed("01234567ab[c]*\r\n界界 é\r\n".as_bytes());
    assert_eq!(found_text(&mut d, "b[C]*", true)?, (1, 1, "b[c]*".into()));
    d.find("界 é", true)?;
    while d.find_step()?.is_none() {}
    // A wide letter takes two columns.
    assert_eq!(d.present()?.found, Some([(2, 2), (2, 5)]));
    Ok(())
}

#[test]
fn a_match_longer_than_the_view_is_cut_to_it() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(10, 3)?;
    let long = "abcdefghij".repeat(6);
    let term = &mut d.inner.as_mut().unwrap().term;
    term.feed(format!("{long}\r\n").as_bytes());
    d.find(&long, true)?;
    while d.find_step()?.is_none() {}
    for _ in 0..8 {
        let cut = d.present()?;
        let rows = cut.grid.rows.len();
        if let Some([from, to]) = cut.found {
            assert!(from <= to && to.0 < rows && to.1 < 10, "{from:?} {to:?}");
        }
        d.scroll(-ROW)?;
    }
    assert!(d.present()?.found.is_some());
    Ok(())
}

#[test]
fn a_letter_that_is_everywhere_is_found_a_part_at_a_time() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(80, 24)?;
    d.keep_rows(20_000)?;
    let lines = "e\r\n".repeat(10_000);
    d.inner.as_mut().unwrap().term.feed(lines.as_bytes());
    let mut step = |up| -> Result<Matches> {
        d.find("e", up)?;
        loop {
            if let Some(found) = d.find_step()? {
                return Ok(found);
            }
        }
    };
    let first = step(true)?;
    assert!(first.at == 1 && first.more, "{first:?}");
    assert!((AHEAD..2 * AHEAD).contains(&first.total), "{first:?}");
    // Going up finds more in time, and no sooner.
    for at in 2..=first.total - AHEAD {
        let next = step(true)?;
        assert_eq!((next.at, next.total), (at, first.total));
    }
    let next = (0..2).map(|_| step(true)).last().unwrap()?;
    assert!(next.more && next.total > first.total, "{next:?}");
    Ok(())
}

#[test]
fn a_click_past_what_the_classic_mouse_format_can_say_sends_nothing() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(LOCAL_LIMIT[0], LOCAL_LIMIT[1])?;
    let mut click = |modes: &str, x, y| -> Result<Vec<u8>> {
        d.inner.as_mut().unwrap().term.feed(modes.as_bytes());
        d.pointer_bytes(0, false, x, y)
    };
    assert_eq!(click("\x1b[?1000h", 223, 223)?, b"\x1b[M \xff\xff");
    for (x, y) in [(224, 1), (1, 224), LOCAL_LIMIT.into()] {
        assert_eq!(click("", x, y)?, b"", "{x}, {y}");
    }
    // The newer format has no such limit.
    assert_eq!(click("\x1b[?1006h", 512, 256)?, b"\x1b[<0;512;256M");
    d.mouse(0, false, 512, 256)?;
    d.inner.as_mut().unwrap().term.feed(b"\x1b[?1006l");
    d.mouse(0, false, 512, 256)
}

#[test]
fn going_down_never_goes_around_to_a_match_that_is_only_the_oldest_so_far() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(80, 24)?;
    d.keep_rows(20_000)?;
    let lines = "e\r\n".repeat(10_000);
    d.inner.as_mut().unwrap().term.feed(lines.as_bytes());
    let mut step = |ways: &[bool]| -> Result<Matches> {
        for up in ways {
            d.find("e", *up)?;
        }
        loop {
            if let Some(found) = d.find_step()? {
                return Ok(found);
            }
        }
    };
    assert_eq!(step(&[true])?.at, 1);
    let stays = step(&[false])?;
    assert!(stays.at == 1 && stays.more, "{stays:?}");
    // Presses that come while a search runs all count.
    assert_eq!(step(&[true; 5])?.at, 6);
    assert_eq!(step(&[false, false, true])?.at, 5);
    Ok(())
}

#[test]
fn a_program_chooses_its_cursor_and_gives_the_choice_back() -> Result<()> {
    use super::Shape::{Bar, Block, Underline};
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(20, 5)?;
    let own = d.present()?;
    assert_eq!((own.shape, own.blinks), (None, true));
    for (sent, shape, blinks) in [
        ("\x1b[6 q", Some(Bar), false),
        ("\x1b[4 q", Some(Underline), false),
        ("\x1b[2 q", Some(Block), false),
        ("\x1b[5 q", Some(Bar), true),
        ("\x1b[0 q", None, true),
        ("\x1b[3 q", Some(Underline), true),
        ("\x1b[1 q", Some(Block), true),
        ("\x1b[ q", None, true),
        ("\x1b[6 q", Some(Bar), false),
        // A full reset.
        ("\x1bc", None, true),
        // The blink alone.
        ("\x1b[?12l", None, false),
        ("\x1b[?12h", None, true),
        ("\x1b[?12l\x1b[4 q\x1b[?12h", Some(Underline), true),
        ("\x1b[?12l", Some(Underline), false),
        ("\x1b[0 q", None, true),
    ] {
        d.inner.as_mut().unwrap().term.feed(sent.as_bytes());
        let before = d.reading.surface.shape;
        let cut = d.present()?;
        assert_eq!((cut.shape, cut.blinks), (shape, blinks), "{sent:?}");
        // A viewer that repaints only what changed must draw it anew.
        assert_eq!(cut.repaint().any(|y| y == 0), before != shape, "{sent:?}");
    }
    Ok(())
}

#[test]
fn a_program_that_asks_hears_which_key_was_pressed() -> Result<()> {
    use super::engine::Key;
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.resize(20, 5)?;
    let term = &mut d.inner.as_mut().unwrap().term;
    let mac = cfg!(target_os = "macos");
    let (enter, c, escape, up) = if mac {
        (0x24, 8, 0x35, 0x7e)
    } else {
        (0x24, 0x36, 9, 0x6f)
    };
    let press = |code, mods, text, plain| Key {
        code,
        mods,
        consumed: 0,
        text,
        plain,
        action: 1,
    };
    let release = |code, plain| Key {
        action: 0,
        ..press(code, 0, "", plain)
    };
    assert_eq!(term.keyboard()?, 0);

    // What Claude Code asks for.
    term.feed(b"\x1b[>5u");
    assert_eq!(term.keyboard()?, 5);
    assert_eq!(term.key(&press(enter, 0, "", 13))?, b"\r");
    assert_eq!(term.key(&press(enter, 1, "", 13))?, b"\x1b[13;2u");
    assert_eq!(term.key(&press(c, 0, "c", 99))?, b"c");
    assert_eq!(term.key(&press(c, 2, "", 99))?, b"\x1b[99;5u");
    assert_eq!(term.key(&press(escape, 0, "", 27))?, b"\x1b[27u");
    assert_eq!(term.key(&press(up, 1, "", 0))?, b"\x1b[1;2A");
    assert_eq!(
        term.key(&release(c, 99))?,
        b"",
        "it did not ask for releases"
    );
    // Shift and Option that went into the text are not modifiers of it.
    for (mods, text) in [(1, "C"), (4, "\u{e7}")] {
        let mut typed = press(c, mods, text, 99);
        typed.consumed = mods;
        assert_eq!(term.key(&typed)?, text.as_bytes());
    }

    // What Codex asks for: also releases and repeats.
    term.feed(b"\x1b[<u\x1b[>7u");
    assert_eq!(term.key(&release(c, 99))?, b"\x1b[99;1:3u");
    assert_eq!(term.key(&press(c, 2, "", 99))?, b"\x1b[99;5u");
    let mut up_with_ctrl = release(c, 99);
    up_with_ctrl.mods = 2;
    assert_eq!(term.key(&up_with_ctrl)?, b"\x1b[99;5:3u");
    assert_eq!(term.key(&press(up, 0, "", 0))?, b"\x1b[1;1:1A");
    assert_eq!(term.key(&release(up, 0))?, b"\x1b[1;1:3A");
    let mut held = press(up, 0, "", 0);
    held.action = 2;
    assert_eq!(term.key(&held)?, b"\x1b[1;1:2A");

    // Every key as a code, with its text: the longest answer still fits.
    term.feed(b"\x1b[<u\x1b[>31u");
    let long = "\u{10ffff}".repeat(200);
    assert!(term.key(&press(c, 0, &long, 99))?.len() > 1400);

    term.feed(b"\x1b[<u");
    assert_eq!(term.keyboard()?, 0, "and gives the keyboard back");
    Ok(())
}

/// What a tab shows of `line`, as its first two rows, and how many turns that took.
#[cfg(test)]
fn turns(line: &str, typing: bool) -> Result<(Vec<[String; 2]>, usize)> {
    use std::os::{fd::AsFd, unix::net::UnixStream};
    let mut d = Direct::spawn({
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", line]);
        sh
    })?;
    let (wake, _writer) = UnixStream::pair()?;
    let (mut seen, mut turns) = (vec![], 0);
    while !d.ended() {
        turns += 1;
        let output = d.drain_desktop()?;
        let changed = d.shows(output, false)?;
        if let Some(cut) = d.present_if_due(changed, typing)? {
            let rows = super::view::text(cut.grid);
            seen.push([rows[0].clone(), rows[1].clone()]);
        }
        // After the end it would wait for the viewer alone.
        if !d.ended() {
            assert!(d.wait_for_activity(wake.as_fd(), false, true)?);
        }
    }
    Ok((seen, turns))
}

#[test]
fn a_tab_shows_only_whole_frames_of_a_program_that_marks_them() -> Result<()> {
    // With a rest after each frame, with the next one right behind it, and with a mark
    // that comes in two parts. The user can type all the time.
    for (rest, begin) in [
        ("sleep .03", "'\\033[?2026h'"),
        (":", "'\\033[?2026h'"),
        (":", "'\\033[?20'; sleep .02; printf '26h'"),
    ] {
        for typing in [false, true] {
            let (seen, turns) = turns(
                &format!(
                    "for n in 1 2 3 4 5 6; do printf {begin}; printf '\\033[HTOP%s\\n' $n; sleep .03; \
                     printf 'END%s\\033[?2026l' $n; {rest}; done; sleep .03"
                ),
                typing,
            )?;
            let mut whole = String::new();
            for [top, end] in seen {
                if let Some(n) = top.strip_prefix("TOP") {
                    assert_eq!(end, format!("END{n}"), "half of a frame: {rest} {begin}");
                    if !whole.ends_with(n) {
                        whole += n;
                    }
                }
            }
            // A busy machine can miss one, but never the last.
            let enough = whole.len() >= 3 && whole.ends_with('6');
            assert!(enough, "{whole}: {rest} {begin}");
            assert!(turns < 150, "{turns} turns");
        }
    }
    Ok(())
}

/// Sends `lines` one after another to `script` as a desktop does, and gives the first rows
/// of the last screen, how long it took and in how many turns.
#[cfg(test)]
fn sends(script: &str, lines: &[Vec<u8>], done: &str) -> Result<(Vec<String>, Duration, usize)> {
    use std::os::{fd::AsFd, unix::net::UnixStream};
    let mut d = Direct::spawn({
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", script]);
        sh
    })?;
    let (wake, _writer) = UnixStream::pair()?;
    let (start, mut turns) = (Instant::now(), 0);
    let mut lines = lines.iter();
    let mut rest: &[u8] = lines.next().unwrap();
    loop {
        turns += 1;
        d.drain_desktop()?;
        if rest.is_empty() {
            rest = lines.next().map_or(&[], |line| line);
        }
        if !rest.is_empty() {
            rest = &rest[d.try_input(rest)?..];
        }
        let rows = super::view::text(&d.snapshot()?);
        if rows.iter().any(|row| row.contains(done)) || start.elapsed() > Duration::from_secs(8) {
            return Ok((rows, start.elapsed(), turns));
        }
        assert!(d.wait_for_activity(wake.as_fd(), !rest.is_empty(), true)?);
    }
}

#[test]
fn a_long_line_waits_for_a_program_that_is_still_starting() -> Result<()> {
    let long = [vec![b'a'; 6000], vec![b'\r']].concat();
    let script = "sleep .4; stty raw -echo; head -c 6001 | wc -c; echo done";
    let (rows, took, turns) = sends(script, &[long], "done")?;
    assert!(rows[0].contains("6001"), "{rows:?}");
    assert!(took < LINE_PATIENCE, "{took:?}");
    // It looks often enough to go soon, but does nothing else meanwhile.
    assert!((12..200).contains(&turns), "{turns} turns");
    Ok(())
}

#[test]
fn a_program_that_reads_whole_lines_holds_up_a_long_one_only_for_a_while() -> Result<()> {
    let long = [vec![b'a'; 6000], vec![b'\r']].concat();
    // Ctrl-U first: what is left of a long line fills the terminal on macOS, which then
    // drops Return as well.
    let next = b"\x15next\r".to_vec();
    let script = "stty -echo; while read -r line; do case $line in next) echo done;; esac; done";
    let (rows, took, turns) = sends(script, &[long, next], "done")?;
    assert!(rows.iter().any(|row| row == "done"), "{rows:?}");
    assert!(took >= LINE_PATIENCE, "{took:?}");
    assert!(turns < 1000, "{turns} turns");
    // One that fits goes at once.
    let (_, took, _) = sends(script, &[b"next\r".to_vec()], "done")?;
    assert!(took < LINE_PATIENCE, "{took:?}");
    Ok(())
}

/// Changes how the terminal reads, as a program does.
#[cfg(test)]
fn mode(e: &Execution, change: impl Fn(&mut libc::termios)) -> Result<()> {
    let fd = e.master.as_raw_fd();
    // SAFETY: the master is open and the structure is filled before it is used.
    unsafe {
        let mut mode: libc::termios = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(fd, &mut mode), 0);
        change(&mut mode);
        assert_eq!(libc::tcsetattr(fd, libc::TCSANOW, &mode), 0);
    }
    Ok(())
}

#[test]
fn the_begin_of_a_frame_is_found_wherever_a_read_cuts_it() {
    let output = b"\x1b[?2026hone\x1b[?2026l\x1b[?2026htwo";
    assert_eq!(last_frame(output), Some(19));
    for cut in 20..27 {
        let mut held = Held::default();
        assert_eq!(held.begins(&output[..cut]), Some(0), "{cut}");
        assert_eq!(held.begins(&output[cut..]), Some(0), "{cut}");
        assert_eq!(held.begins(b"three"), None, "{cut}");
    }
    let mut held = Held::default();
    let found: Vec<_> = (output.chunks(1).enumerate())
        .filter_map(|(at, byte)| held.begins(byte).map(|_| at))
        .collect();
    assert_eq!(found, [7, 26]);
}

#[test]
fn a_view_that_is_read_later_is_the_one_that_was_looked_at() -> Result<()> {
    let (mut term, mut reference) = (terminal()?, terminal()?);
    let (mut kept, mut drawn) = (Surface::default(), super::wire::View::default());
    let mut wanted = super::view::text(&drawn);
    let mut number = 7u32;
    let mut random = |below: u32| {
        number = number.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (number >> 16) % below
    };
    for step in 0..3000 {
        let output = match random(8) {
            0 => format!("\r\nline {step}"),
            1 => "\x1b[2J".into(),
            2 => format!("\x1b[?1049{}", if random(2) == 0 { 'h' } else { 'l' }),
            3 => format!("\x1b[{};{}r", 1 + random(5), 8 + random(9)),
            _ => format!("\x1b[{};{}Hat {step}\x1b[K", 1 + random(24), 1 + random(60)),
        };
        term.feed(output.as_bytes());
        reference.feed(output.as_bytes());
        // Some views are never read: a newer one takes their place.
        if random(3) == 0 {
            kept.look(&mut term)?;
            let mut now = Surface::default();
            now.refresh(&mut reference)?;
            wanted = super::view::text(&now.grid);
        }
        if random(4) == 0 && kept.seen.is_some() {
            kept.take(&mut term)?;
            // What a viewer has that repaints only the damaged rows.
            let cut = kept.present();
            drawn.rows.resize(cut.grid.rows.len(), Default::default());
            drawn.meta = cut.grid.meta;
            for y in cut.repaint() {
                drawn.rows[y] = cut.grid.rows[y].clone();
            }
            assert_eq!(super::view::text(&drawn), wanted, "step {step}");
        }
    }
    Ok(())
}

#[test]
fn a_finished_frame_is_presented_even_if_nobody_asked_whether_to() -> Result<()> {
    // Also one that ends with its program.
    for end in ["\\033[?2026l", ""] {
        let mut d = Direct::spawn({
            let mut sh = Command::new("/bin/sh");
            let line = format!("printf '\\033[?2026hhalf'; sleep .2; printf ' and half{end}'");
            sh.args(["-c", &line]);
            sh
        })?;
        while !d.ended() {
            d.pump(Duration::from_millis(10))?;
        }
        assert_eq!(super::view::text(d.present()?.grid)[0], "half and half");
    }
    // And one that begins and ends in a single read, while the program goes on.
    use std::io::Write;
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    let (master, mut program) = std::os::unix::net::UnixStream::pair()?;
    master.set_nonblocking(true)?;
    let master = std::os::fd::OwnedFd::from(master).into();
    let _real = std::mem::replace(&mut d.inner.as_mut().unwrap().master, master);
    program.write_all(b"old\x1b[?2026h and new\x1b[?2026l")?;
    assert!(d.pump(Duration::from_secs(1))?);
    assert_eq!(super::view::text(d.present()?.grid)[0], "old and new");
    // A snapshot leaves the whole screen from before a frame for whoever presents it.
    program.write_all(b"\x1b[Hnext\x1b[K\x1b[?2026h\x1b[Hha")?;
    assert!(d.pump(Duration::from_secs(1))? && d.shows(true, false)?);
    assert_eq!(super::view::text(&d.snapshot()?)[0], "next");
    let cut = d.present()?;
    assert_eq!(super::view::text(cut.grid)[0], "next");
    assert_eq!(cut.repaint().next(), Some(0));
    Ok(())
}

#[test]
fn the_last_of_many_quick_frames_is_shown_while_the_next_one_takes_its_time() -> Result<()> {
    let quick: String = (100..160)
        .map(|n| format!("\\033[?2026h\\033[HTOP{n}\\nEND{n}\\033[?2026l"))
        .collect();
    for _ in 0..5 {
        let line = format!("sleep .05; printf '{quick}\\033[?2026h\\033[Hslow'; sleep .2");
        let (seen, _) = turns(&line, false)?;
        assert!(
            seen.contains(&["TOP159", "END159"].map(String::from)),
            "{seen:?}"
        );
    }
    Ok(())
}

#[test]
fn a_tab_shows_a_frame_that_never_ends_after_a_second() -> Result<()> {
    let begun = Instant::now();
    let (seen, turns) = turns(
        "printf '\\033[?2026hstuck'; sleep 1.6; printf ' end'",
        false,
    )?;
    assert!(begun.elapsed() > Duration::from_millis(1500));
    assert!(seen.iter().any(|[top, _]| top == "stuck"), "{seen:?}");
    assert!(turns < 50, "{turns} turns");
    // At the end there is nothing to wait for.
    let begun = Instant::now();
    let mut d = Direct::spawn({
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", "printf '\\033[?2026hlast'"]);
        sh
    })?;
    while !d.ended() {
        d.pump(Duration::from_millis(10))?;
    }
    assert!(d.shows(true, false)?);
    assert_eq!(super::view::text(d.present()?.grid)[0], "last");
    assert!(begun.elapsed() < WHOLE);
    Ok(())
}

#[test]
fn a_host_refuses_a_line_that_the_terminal_would_cut() -> Result<()> {
    // It says nothing, as nobody reads that here.
    let mut e = Execution::spawn({
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", "exec cat > /dev/null"]);
        sh
    })?;
    mode(&e, |mode| mode.c_lflag &= !libc::ECHO)?;
    let most = io::LINE;
    let line = |n: usize| [vec![b'a'; n], vec![b'\r']].concat();
    let why = e.input(&line(most)).unwrap_err().to_string();
    assert!(why.contains("nothing was written"), "{why}");
    e.input(&line(most - 1))?;
    // Many short ones are no long one, whatever ends them.
    e.input(&b"short\nand short\r".repeat(20))?;
    // What came before in the same line counts, until it is finished or taken back.
    e.input(&vec![b'a'; most / 2])?;
    assert!(e.input(&vec![b'a'; most / 2]).is_err());
    e.input(b"\x15")?;
    e.input(&vec![b'a'; most / 2])?;
    e.input(b"\r")?;
    // Where Return is a character like others, it ends nothing.
    let two = [line(most / 2), line(most / 2)].concat();
    e.input(&two)?;
    mode(&e, |mode| mode.c_iflag &= !libc::ICRNL)?;
    assert!(e.input(&two).is_err());
    e.input(&line(most / 2))?;
    assert!(e.input(&line(most / 2)).is_err());
    e.input(b"\n")?;
    // So does Ctrl-U once another key takes a line back.
    mode(&e, |mode| mode.c_cc[libc::VKILL] = 24)?;
    e.input(&vec![b'a'; most / 2])?;
    e.input(b"\x15")?;
    assert!(e.input(&vec![b'a'; most / 2]).is_err());
    e.input(b"\x18")?;
    // A program that reads keys takes everything, and nothing of it counts later.
    e.input(&vec![b'a'; most / 2])?;
    mode(&e, |mode| mode.c_lflag &= !libc::ICANON)?;
    e.input(&line(most))?;
    e.input(&vec![b'a'; most])?;
    mode(&e, |mode| mode.c_lflag |= libc::ICANON)?;
    e.input(&vec![b'a'; most / 2])?;
    // What only finishes a line is never refused.
    e.line.cut = true;
    e.input(b"\x03")?;
    Ok(())
}

#[test]
fn a_line_can_be_corrected_for_as_long_as_it_takes() -> Result<()> {
    let mut e = Execution::spawn({
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", "exec cat > /dev/null"]);
        sh
    })?;
    mode(&e, |mode| {
        mode.c_lflag = mode.c_lflag & !libc::ECHO | libc::IEXTEN;
        mode.c_iflag |= libc::IUTF8;
        for (key, byte) in [(libc::VERASE, 127), (libc::VWERASE, 23), (libc::VLNEXT, 22)] {
            mode.c_cc[key] = byte;
        }
    })?;
    let full = vec![b'a'; io::LINE - 1];
    e.input(&full)?;
    assert!(e.input(b"a").is_err());
    // A character for each Backspace, and never more than there is.
    e.input(b"\x7f")?;
    e.input(b"b")?;
    assert!(e.input(b"b").is_err());
    e.input(&vec![127; 2 * io::LINE])?;
    e.input(&full)?;
    e.input(&vec![127; io::LINE])?;
    // One of several bytes is one character.
    e.input("ü".repeat(io::LINE / 2 - 1).as_bytes())?;
    e.input(&vec![127; io::LINE / 2 - 1])?;
    e.input(&full)?;
    // Ctrl-W takes the last word and the spaces behind it.
    e.input(b"\x15")?;
    e.input(&[&full[..io::LINE / 2], b" ", &full[..io::LINE / 2 - 3], b" "].concat())?;
    e.input(b"\x17")?;
    e.input(&full[..io::LINE / 2 - 2])?;
    assert!(e.input(b"a").is_err());
    // After Ctrl-V the end of a line is a character like others.
    e.input(b"\x15")?;
    e.input(&full[..io::LINE / 2])?;
    e.input(b"\x16\x15")?;
    assert!(e.input(&full[..io::LINE / 2]).is_err());
    e.input(b"\n")?;
    // What the terminal answers is in the same line.
    e.input(&full[..io::LINE - 3])?;
    e.feed(b"\x1b[6n");
    assert!(e.input(b"aa").is_err());
    Ok(())
}

#[test]
fn moving_the_view_does_not_wait_for_a_frame() -> Result<()> {
    let mut d = Direct::spawn(Command::new("/bin/cat"))?;
    d.engine().feed(b"\x1b[?2026hhalf");
    assert_eq!(d.patience(5000), 5000);
    assert!(!d.shows(true, false)?);
    // Nothing but time can end it, so the next look comes when that is up.
    assert!((500..=1000).contains(&d.patience(5000)));
    assert_eq!(d.patience(5), 5);
    assert!(d.shows(false, true)?);
    assert_eq!(super::view::text(d.present()?.grid)[0], "half");
    // The rest comes with the end, and only once.
    d.engine().feed(b" and half\x1b[?2026l");
    assert!(d.shows(true, false)?);
    assert_eq!(super::view::text(d.present()?.grid)[0], "half and half");
    assert_eq!(d.patience(5000), 5000);
    assert!(!d.shows(false, false)?);
    Ok(())
}

#[test]
fn what_did_not_reach_the_terminal_does_not_count() -> Result<()> {
    let mut e = Execution::spawn({
        let mut sleep = Command::new("/bin/sleep");
        sleep.arg("9");
        sleep
    })?;
    // Finished lines that nobody reads.
    while e.input(b"\n").is_ok() {}
    let keys = io::line_keys(&e.master).unwrap();
    let most = [b'a'; io::LINE - 1];
    e.line.wrote(&most[..most.len() - 5], Some(&keys));
    assert!(e.input(&[b'a'; 3]).is_err());
    assert!(e.input(b"\n").is_err());
    assert!(e.line.takes(&[b'a'; 5], &keys) && !e.line.takes(&[b'a'; 6], &keys));
    Ok(())
}

#[test]
fn a_line_that_waited_once_does_not_hold_up_the_next_keys() -> Result<()> {
    let mut d = Direct::spawn({
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", "exec cat > /dev/null"]);
        sh
    })?;
    d.long = Instant::now().checked_sub(LINE_PATIENCE);
    let (long, mut sent) = ([b'a'; 6000], 0);
    let start = Instant::now();
    while sent < long.len() {
        assert!(start.elapsed() < LINE_PATIENCE, "{sent} went");
        match d.try_input(&long[sent..])? {
            0 => assert!(d.long.is_none() || sent == 0, "it waits again"),
            n => sent += n,
        }
        d.pump(Duration::from_millis(1))?;
    }
    assert_eq!(d.try_input(b"a")?, 1);
    Ok(())
}

#[test]
fn a_full_terminal_does_not_make_a_long_line_wait_again() -> Result<()> {
    let mut d = Direct::spawn({
        let mut sleep = Command::new("/bin/sleep");
        sleep.arg("9");
        sleep
    })?;
    // Finished lines that nobody reads.
    while d.try_input(b"\r")? == 1 {}
    let since = Instant::now().checked_sub(LINE_PATIENCE);
    d.long = since;
    assert_eq!(d.try_input(&[b'a'; 6000])?, 0);
    assert_eq!(d.long, since);
    Ok(())
}
