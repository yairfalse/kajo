//! Linux terminal pane drawn from Kajo screen state. No VTE parser or generated VT stream.
//! A pane is one widget. Its caller owns the window, the main loop and what a finish means.
use gtk::{gdk, gio, glib, pango, prelude::*};
use kajo_client_core::protocol::LOCAL_PASTE;
use kajo_client_core::reader::in_word;
use kajo_client_core::view::PaintedRow;
use kajo_client_core::wire::LOCAL_LIMIT;
use kajo_host::{
    Direct, Heard, Hosted, KAJO_ANSI, Key as Pressed, Mark, PaneFrame as Frame, Plain, ROW,
};
pub use kajo_host::{Matches, Shape};
mod bar;
mod blink;
mod boxes;
mod links;
mod screen;
use bar::Bar;
use blink::Blink;
use links::Links;
use screen::{Screen, Shown};
#[cfg(feature = "wayland-preview")]
mod preview;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    io::{Error, ErrorKind, Read, Result, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    process::Command,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

/// What a new pane shows.
pub enum Source {
    /// A child of this process. It ends with the pane.
    Shell(Command),
    /// A shell owned by a Kajo host. Closing the pane leaves it running.
    Attached(String),
}

impl Source {
    /// The user's interactive shell.
    pub fn shell() -> Self {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
        let mut cmd = Command::new(shell);
        cmd.arg("-i").env("TERM", "xterm-256color");
        Self::Shell(cmd)
    }
}

/// What a pane tells its owner, from a GTK callback on the main thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A local shell started, with its process ID.
    Started(u32),
    /// The process ID of an attached shell on this computer, or none once it ended. Programs it
    /// left behind can still draw.
    Shell(Option<u32>),
    /// The program set this title, or cleared it.
    Title(String),
    /// The terminal bell rang, once or more.
    Bell,
    /// A local shell exited, with its code unless a signal ended it. Programs
    /// it left behind can still draw until the pane finishes.
    Exited(Option<u8>),
    /// An attached pane has control.
    Hosted,
    /// An attached pane can only watch. Enter takes control. Also sent for each other key
    /// that does nothing because of that.
    ReadOnly,
    /// Enter was pressed for control. It takes a second one.
    Again,
    /// Control could not be taken from another device, and why.
    Refused(String),
    /// What was typed last may have arrived in part, and since then the pane can only watch.
    Unsure,
    /// An attached shell ended. The pane keeps its last screen and never finishes.
    Ended,
    /// The user asked to leave an attached shell.
    Detach,
    /// Ctrl is held over this word, which is no web address. `Pane::leads` says what it is.
    Word(String),
    /// The user clicked on this web address in the output, with Ctrl held, or on a word that
    /// `Pane::leads` gave this name.
    Open(String),
    /// The program is gone. Its last output is drawn, unless the window draws nothing.
    /// Sent once, for a local shell after `Exited`; close the pane for the result. A local
    /// pane still scrolls, searches, selects and wraps what is left.
    Finished,
}

type Listener<T> = RefCell<Option<Box<dyn Fn(T)>>>;

/// Who hears an answer of the worker that is not a frame.
#[derive(Default)]
struct Listeners {
    found: Listener<Matches>,
    /// The selected text, and whether it is for the primary clipboard.
    copied: Listener<Copied>,
    /// The answer to a question for a link, with its number.
    linked: Listener<Linked>,
}

type Linked = (u32, Lead);

/// What is under the pointer.
enum Lead {
    Nothing,
    Web(kajo_host::Link),
    /// The owner knows what it is, if it is anything.
    Word(kajo_host::Link),
}

/// One terminal, with its worker thread. Dropping it stops the worker without
/// waiting. Never drop it inside its own event callback.
pub struct Pane {
    content: gtk::Box,
    area: gtk::DrawingArea,
    im: gtk::IMMulticontext,
    cell: Size,
    visible: Rc<RefCell<Viewport>>,
    tx: Rc<Viewer>,
    closed: Rc<Cell<bool>>,
    hosted: bool,
    hears: Rc<Listeners>,
    _bar: Rc<Bar>,
    _blink: Rc<Blink>,
    _links: Option<Rc<Links>>,
    watch: Option<Watch>,
    owner: Option<std::thread::JoinHandle<Result<()>>>,
}

impl Pane {
    /// GTK must be initialized. The worker starts at once, so a program that asks for the
    /// colors gets those of `look`.
    pub fn open(source: Source, look: Look, notify: impl Fn(Event) + 'static) -> Result<Self> {
        open(source, look, notify)
    }

    /// What a word from `Event::Word` leads to, in the words that the corner of the pane tells
    /// before a click, or that it leads nowhere. A click gives these words back.
    /// `false` if it came too late, and another word or none is under the pointer.
    pub fn leads(&self, word: &str, told: Option<String>) -> bool {
        (self._links.as_ref()).is_some_and(|links| links.answer(word, told))
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.content.upcast_ref()
    }

    /// One cell's width and height, in pixels.
    pub fn cell(&self) -> (i32, i32) {
        let (w, h) = self.cell.get();
        (w as i32, h as i32)
    }

    /// Draw with this font, its rows `spacing` times as high as the font's
    /// own. The shell hears of the new grid.
    pub fn set_font(&self, font: &pango::FontDescription, spacing: f64) {
        let mut face = Face {
            font: font.clone(),
            height: 0.,
        };
        let (w, h) = face.measure(&self.area, spacing);
        if self.visible.borrow().face == face && self.cell.get() == (w, h) {
            return;
        }
        self.visible.borrow_mut().face = face;
        self.cell.set((w, h));
        // Its layer was made for the old cells. GTK draws without it.
        #[cfg(feature = "wayland-preview")]
        self.tx.preview.borrow_mut().take();
        let (width, height) = (self.area.width(), self.area.height());
        if width > 0 && height > 0 {
            self.tx.fit((width, height), (w, h));
        }
        self.area.queue_draw();
    }

    pub fn grab_focus(&self) {
        self.area.grab_focus();
    }

    /// The text a copy would take now, if any is selected.
    pub fn selected_text(&self) -> Option<String> {
        self.visible.borrow().whole()
    }

    /// Draw in these colors, with this cursor.
    pub fn set_look(&self, look: Look) {
        if self.visible.borrow().look == look {
            return;
        }
        self.tx
            .offer(Input::Theme([look.text, look.ground, look.cursor]));
        self.visible.borrow_mut().look = look;
        #[cfg(feature = "wayland-preview")]
        self.tx.preview.borrow_mut().take();
        self.area.queue_draw();
    }

    /// Keep at least this many rows of earlier output in a local shell, 512 KiB
    /// until this is called. A host decides for its own shells.
    pub fn set_scrollback_lines(&self, lines: u32) {
        self.tx.offer(Input::Keep(lines));
    }

    /// Go to the next match of `text`, up or down, from the newest one. ASCII
    /// letters match in either case. `found` hears where the search stands. False if this pane
    /// cannot search: a shell of a host that an older Kajo started.
    pub fn find(&self, text: &str, up: bool, found: impl Fn(Matches) + 'static) -> bool {
        let running = (self.watch.as_ref()).is_some_and(|watch| !watch.finished.get());
        let knows = !self.hosted || self.visible.borrow().frame.view != 0;
        if !knows || !running || text.is_empty() {
            return false;
        }
        self.hears.found.replace(Some(Box::new(found)));
        self.tx.glide.set(Glide::default());
        self.tx.offer(Input::Find(text.to_owned(), up))
    }

    /// End the search and drop its highlight.
    pub fn stop_find(&self) {
        if self.hears.found.take().is_some() {
            self.tx.offer(Input::Find(String::new(), true));
        }
    }

    /// Call once the pane is on screen.
    #[cfg(feature = "wayland-preview")]
    pub fn start_preview(&self) {
        let (w, h) = self.cell.get();
        let layer = preview::Layer::new(&self.area, self.visible.clone(), w, h);
        *self.tx.preview.borrow_mut() = layer;
        let sender = self.tx.clone();
        self.area.connect_unmap(move |_| {
            sender.preview.borrow_mut().take();
        });
    }

    /// Stop the worker and wait for its result.
    pub fn close(mut self) -> Result<()> {
        self.stop();
        match self.owner.take().unwrap().join() {
            Ok(result) => result,
            Err(_) => Err(Error::other("terminal worker panicked")),
        }
    }

    fn stop(&mut self) {
        self.closed.set(true);
        let _ = self.tx.socket.shutdown(Shutdown::Both);
        self.watch.take();
        #[cfg(feature = "wayland-preview")]
        self.tx.preview.borrow_mut().take();
        // The input method and the draw function would keep the widgets alive.
        self.im.set_client_widget(None::<&gtk::Widget>);
        self.area.unset_draw_func();
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Input {
    Text(Vec<u8>),
    // Empty while GTK reads the clipboard. Later keys cannot pass this slot.
    Paste(Vec<u8>),
    Key(u8),
    /// A whole key, for a program that asked for the Kitty keyboard protocol.
    Press(Press),
    Resize(u16, u16),
    Mouse(Mouse),
    /// Rows turned on the wheel in a full-screen program, up when negative.
    Wheel(i32),
    /// Parts of a `ROW` to move the view, up when negative.
    Scroll(i32),
    /// Where to move the view: how many parts of a `ROW` above the running screen.
    Place(i64),
    /// What to search for, and whether to go up. Empty ends the search.
    Find(String, bool),
    /// How many rows to keep above the screen.
    Keep(u32),
    /// The view's text, ground and cursor, for programs that ask.
    Theme([[u8; 3]; 3]),
    /// A change to the selection, with its number.
    Mark(u32, Mark),
    /// Tell which web address a cell leads to: the number of the question, and of the view.
    Link(u32, u32, Hit),
    /// Tell the selected text for the clipboard, or for the primary one, and which copy it is.
    Copy {
        primary: bool,
        copy: u32,
    },
    /// Take control from the device that has it.
    TakeOver,
}

/// A key as it went down or up. The program may have stopped asking for whole keys by the
/// time this is written; then `otherwise` is sent.
struct Press {
    /// The key on the keyboard, and the one that it acts as.
    code: u16,
    acts_as: u16,
    mods: u16,
    text: String,
    plain: u32,
    /// Released 0, pressed 1, repeated 2.
    action: i32,
    otherwise: Option<Box<Input>>,
}

impl Press {
    fn key(&self) -> Pressed<'_> {
        Pressed {
            code: self.acts_as,
            mods: self.mods,
            consumed: if self.text.is_empty() {
                0
            } else {
                self.mods & 1
            },
            text: &self.text,
            plain: self.plain,
            action: self.action,
        }
    }
}

/// A pointer event for the program, in xterm's button codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mouse {
    button: u8,
    up: bool,
    x: u16,
    y: u16,
}

// Batch adjacent text only. Keys must be encoded using the terminal mode
// at their position in the stream. Never hold this lock across PTY I/O.
const CHUNK: usize = 8192;
const HOSTED_PASTE: usize = CHUNK - b"paste:".len();
const SLOTS: usize = 32;
/// Whole keys that share a slot, as the letters of a text do.
const KEYS: usize = 32;

#[derive(Default, PartialEq)]
enum Access {
    Connecting,
    #[default]
    Writable,
    ReadOnly,
    Ended,
}

/// The selected text, as it was after so many changes to the selection.
struct Copied {
    primary: bool,
    marks: u32,
    copy: u32,
    text: String,
}

/// Which copy the clipboard and the primary selection have. Every pane and every other app
/// shares the two, and an answer of the engine can come after the next copy.
#[derive(Default)]
struct Copies {
    /// The number of the last copy that somebody asked for.
    asked: Cell<u32>,
    has: [Cell<u32>; 2],
    watched: Cell<bool>,
}

thread_local!(static COPIES: Rc<Copies> = Rc::default());

impl Copies {
    fn of(widget: &gtk::Widget) -> Rc<Self> {
        let copies = COPIES.with(Rc::clone);
        if !copies.watched.replace(true) {
            let boards = [widget.clipboard(), widget.primary_clipboard()];
            for (i, board) in boards.into_iter().enumerate() {
                let copies = copies.clone();
                board.connect_changed(move |_| copies.has[i].set(copies.ask()));
            }
        }
        copies
    }

    fn ask(&self) -> u32 {
        self.asked.set(self.asked.get() + 1);
        self.asked.get()
    }

    /// Put a copy where it belongs, unless something newer is there.
    fn put(&self, widget: &gtk::Widget, primary: bool, copy: u32, text: &str) {
        let has = &self.has[usize::from(primary)];
        if copy < has.get() {
            return;
        }
        if primary {
            widget.primary_clipboard().set_text(text);
        } else {
            widget.clipboard().set_text(text);
        }
        // It counted as a change by itself, newer than copies that are still to come.
        has.set(copy);
    }
}

/// What the worker has to say apart from frames. A pane in a background tab
/// is never drawn, so this must not wait for the frame slot.
#[derive(Default)]
struct Report {
    started: Option<u32>,
    shell: Option<Option<u32>>,
    title: Option<String>,
    bell: bool,
    exited: Option<Option<u8>>,
    /// Where a search stands.
    found: Option<Matches>,
    /// The selected text, and whether it is for the primary clipboard.
    copied: Vec<Copied>,
    linked: Option<Linked>,
    /// `Hosted`, `ReadOnly`, `Refused` or `Ended`, for an attached pane.
    attached: Option<Event>,
}

impl Report {
    fn is_empty(&self) -> bool {
        self.started.is_none()
            && self.shell.is_none()
            && self.title.is_none()
            && !self.bell
            && self.exited.is_none()
            && self.found.is_none()
            && self.copied.is_empty()
            && self.linked.is_none()
            && self.attached.is_none()
    }

    fn events(self) -> impl Iterator<Item = Event> {
        [
            self.started.map(Event::Started),
            self.shell.map(Event::Shell),
            self.title.map(Event::Title),
            self.bell.then_some(Event::Bell),
            self.exited.map(Event::Exited),
            self.attached,
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Default)]
struct Inbox {
    access: Access,
    /// The shell belongs to a host, which takes a paste in one request.
    hosted: bool,
    pending: VecDeque<Input>,
    /// Something was typed and not sent when another device took control.
    unsent: bool,
    /// The clipboard is still being read for a paste that was dropped with it.
    reading: bool,
    take_over: bool,
    /// What was typed last may have arrived in part, and nobody asked for control since.
    unsure: bool,
    paused: bool,
    resize: Option<(u16, u16)>,
    /// Sends nothing to the program, so it need not wait behind keys.
    scroll: Option<i32>,
    place: Option<i64>,
    keep: Option<u32>,
    theme: Option<[[u8; 3]; 3]>,
    /// Only the last text counts, and every step for it.
    find: VecDeque<(String, bool)>,
    /// Changes to the selection and requests for its text, in order.
    marks: VecDeque<Input>,
    /// Only the cell that the pointer is on now matters.
    link: Option<Input>,
    /// The program is gone, and what it left stays with the worker.
    over: bool,
    /// The worker ended. The pane selects and copies what it shows by itself.
    gone: bool,
    /// Something was typed, so the view goes back to the running screen. Not when the
    /// keys are sent: a search or the wheel may have moved the view since.
    home: bool,
    /// The parts of the Kitty keyboard protocol that the program asked for.
    keyboard: u8,
    /// A host has the shell, and takes whole keys. What the program asked for can be newer than
    /// the screen here, so the host finds out for each key that is not just text.
    whole_keys: bool,
    /// The keys and buttons that are down as far as the program knows.
    down: HashSet<(bool, u16)>,
    report: Report,
}

impl Inbox {
    fn ready(&self) -> bool {
        self.keep.is_some()
            || self.theme.is_some()
            || !self.find.is_empty()
            || !self.marks.is_empty()
            || self.link.is_some()
            || self.scroll.is_some()
            || self.place.is_some()
            || self.take_over
            || self.ready_to_send()
    }

    fn longest_paste(&self) -> usize {
        if self.hosted {
            HOSTED_PASTE
        } else {
            LOCAL_PASTE
        }
    }

    fn ready_to_send(&self) -> bool {
        self.pending.front().is_some_and(|event| !event.waiting())
    }

    fn full(&self) -> bool {
        let keys = (self.pending.iter())
            .filter(|input| matches!(input, Input::Press(_)))
            .count();
        self.pending.len() - keys + keys / KEYS >= SLOTS
    }

    /// What the program is told of a key or button. A failed paste can lose that one went
    /// down. Then it goes down with its first repeat, and never goes up before that.
    fn told(&mut self, mut input: Input) -> Option<Input> {
        let Some(key) = input.key_or_button() else {
            return Some(input);
        };
        if input.lets_go() {
            return self.down.remove(&key).then_some(input);
        }
        if self.down.insert(key)
            && let Input::Press(press) = &mut input
        {
            press.action = 1;
        }
        Some(input)
    }

    fn finish_paste(&mut self, bytes: Option<Vec<u8>>) -> bool {
        if std::mem::take(&mut self.reading) {
            return false;
        }
        if self.access != Access::Writable {
            // Keep the unresolved slot and its suffix for detach accounting.
            return false;
        }
        let Some(at) = self.pending.iter().position(Input::waiting) else {
            return false;
        };
        if bytes.as_ref().is_some_and(Vec::is_empty) {
            self.pending.remove(at);
            return true;
        }
        if let Some(text) = bytes
            && text.len() <= self.longest_paste()
            && std::str::from_utf8(&text).is_ok()
        {
            self.pending[at] = Input::Paste(text);
            return true;
        }
        // A rejected clipboard must never turn a queued Return into a
        // submission of the incomplete line. Preserve geometry, and that keys and
        // buttons went up: nobody will say it again.
        let after = self.pending.split_off(at);
        (self.pending)
            .extend((after.into_iter()).filter(|i| i.lets_go() || matches!(i, Input::Resize(..))));
        if let Some((w, h)) = self.resize.take() {
            self.pending.push_back(Input::Resize(w, h));
        }
        self.paused = true;
        false
    }

    /// Another device has control. What was still to be sent never is: the terminal may have
    /// changed by the time that control comes back.
    fn lose(&mut self, socket: &mut UnixStream) -> Result<()> {
        if self.take_over {
            // Asked for since. The worker has still to send that.
            return Ok(());
        }
        let woken = self.ready();
        self.access = Access::ReadOnly;
        for input in std::mem::take(&mut self.pending) {
            self.unsent |= !input.passes() && !input.lets_go();
            self.reading |= input.waiting();
        }
        self.resize = None;
        // Whoever has control by the time that it comes back never heard of these.
        self.down.clear();
        if woken && !self.ready() {
            socket.read_exact(&mut [0])?;
        }
        Ok(())
    }

    /// The program is gone. Nothing can be typed. Of what was, only the last size still
    /// matters. The worker, who calls this, gets it at once: left here behind a paste that
    /// waited, it would have to be told by a byte that nobody sent.
    fn finish(&mut self) -> Option<(u16, u16)> {
        let woken = self.ready();
        (self.access, self.over) = (Access::Ended, true);
        let size = self.pending.drain(..).rev().find_map(|input| match input {
            Input::Resize(w, h) => Some((w, h)),
            _ => None,
        });
        if woken && !self.ready() {
            // The worker was told that there is something to read.
            self.scroll = Some(0);
        }
        self.resize.take().or(size)
    }

    /// Add to the report. True if the viewer needs waking to read it: an
    /// unread report already has a notice on its way.
    fn tell(&mut self, change: impl FnOnce(&mut Report)) -> bool {
        let empty = self.report.is_empty();
        change(&mut self.report);
        empty
    }

    /// Say where a search stands, unless a newer one is waiting to be asked.
    fn tell_found(&mut self, count: Matches) -> bool {
        if !self.find.is_empty() {
            return false;
        }
        self.tell(|r| r.found = Some(count))
    }

    fn check_detached(&self) -> Result<()> {
        if self.unsent || (self.pending.iter()).any(|input| !input.passes() && !input.lets_go()) {
            return Err(Error::other(
                "Detached with unsent keys. Check the line before continuing.",
            ));
        }
        Ok(())
    }

    fn offer(&mut self, input: Input) -> bool {
        let typed = input.typed();
        let accepted = self.accept(input);
        if typed && accepted {
            // What moved the view before is over. Only a search's end still counts.
            self.home = true;
            let moved = self.scroll.take().is_some() | self.place.take().is_some();
            let woken = moved || !self.find.is_empty();
            self.find.retain(|(text, _)| text.is_empty());
            if woken && !self.ready() {
                // The worker was told that there is something to read.
                self.scroll = Some(0);
            }
        }
        accepted
    }

    fn accept(&mut self, input: Input) -> bool {
        if let Input::Keep(rows) = input {
            self.keep = Some(rows);
            return true;
        }
        if let Input::Theme(colors) = input {
            self.theme = Some(colors);
            return true;
        }
        if let Input::Find(text, up) = input {
            // An empty text ends the search before it. That still counts, so that
            // the same text after it starts from the newest match again.
            let ends = text.is_empty();
            self.find
                .retain(|(waiting, _)| !ends && (waiting.is_empty() || *waiting == text));
            self.find.push_back((text, up));
            self.report.found = None;
            if !ends {
                // Turned before the search, so it must not move the match away.
                (self.scroll, self.place) = (None, None);
            }
            return true;
        }
        if matches!(input, Input::Mark(..) | Input::Copy { .. }) {
            if self.gone {
                return false;
            }
            // Of a drag, only the newest place matters.
            if let (Input::Mark(_, Mark::To { .. }), Some(Input::Mark(_, Mark::To { .. }))) =
                (&input, self.marks.back())
            {
                self.marks.pop_back();
            }
            self.marks.push_back(input);
            return true;
        }
        if let Input::Link(..) = input {
            if !self.gone {
                self.link = Some(input);
            }
            return !self.gone;
        }
        if let Input::Place(up) = input {
            // Wherever the view was going, it goes here.
            (self.place, self.scroll) = (Some(up), None);
            return true;
        }
        if let Input::Scroll(rows) = input {
            // Turns of the wheel add up while the worker is busy.
            self.scroll = Some(self.scroll.unwrap_or(0).saturating_add(rows));
            return true;
        }
        if let Input::TakeOver = input {
            if self.access != Access::ReadOnly {
                return false;
            }
            // Whoever asks looks at the line first. The size goes along, as at the start.
            (self.access, self.unsent) = (Access::Connecting, false);
            (self.take_over, self.unsure) = (true, false);
            return true;
        }
        let wraps = self.over && matches!(input, Input::Resize(..));
        if matches!(self.access, Access::ReadOnly | Access::Ended) && !wraps
            || (self.access == Access::Connecting && !matches!(input, Input::Resize(..)))
            || (self.paused && !matches!(input, Input::Resize(..)) && !input.lets_go())
        {
            return false;
        }
        let full = self.full();
        match (&input, self.pending.back_mut()) {
            // Only the newest place matters, and only the sum of the turns.
            (Input::Mouse(new), Some(Input::Mouse(old)))
                if new.button & 32 != 0 && new.button == old.button =>
            {
                *old = *new;
                return true;
            }
            (Input::Wheel(new), Some(Input::Wheel(old))) => {
                *old = old.saturating_add(*new);
                return true;
            }
            // A lost movement is no reason to stop typing. A release is never
            // lost: its press was accepted, and the program waits for it.
            (Input::Mouse(Mouse { up: false, .. }) | Input::Wheel(_), _) if full => {
                return false;
            }
            _ if input.lets_go() => {
                self.pending.push_back(input);
                return true;
            }
            _ => (),
        }
        if input.waiting() && (self.reading || self.pending.iter().any(Input::waiting)) {
            self.paused = true;
            return false;
        }
        if let Input::Text(bytes) = &input {
            if bytes.len() > CHUNK {
                self.paused = true;
                return false;
            }
            if self.resize.is_none()
                && let Some(Input::Text(tail)) = self.pending.back_mut()
                && bytes.len() <= CHUNK - tail.len()
            {
                tail.extend_from_slice(bytes);
                return true;
            }
        }
        if self.full() {
            // GTK may not send another resize. Reserve the latest geometry
            // for the next free slot, ahead of any later keyboard input.
            if let Input::Resize(w, h) = input {
                self.resize = Some((w, h));
            } else {
                self.paused = true;
            }
            return false;
        }
        self.pending.push_back(input);
        true
    }
}

type Inputs = Arc<Mutex<Inbox>>;

impl Input {
    fn waiting(&self) -> bool {
        matches!(self, Self::Paste(bytes) if bytes.is_empty())
    }

    /// A button or a key goes up.
    /// Which key or mouse button goes down or up here.
    fn key_or_button(&self) -> Option<(bool, u16)> {
        match self {
            Self::Press(press) => Some((true, press.code)),
            // Without the modifiers.
            Self::Mouse(mouse) => Some((false, (mouse.button & !28).into())),
            _ => None,
        }
    }

    fn lets_go(&self) -> bool {
        matches!(
            self,
            Self::Mouse(Mouse { up: true, .. }) | Self::Press(Press { action: 0, .. })
        )
    }

    /// Nobody misses it if it is never sent.
    fn passes(&self) -> bool {
        match self {
            Self::Resize(..) | Self::Wheel(_) => true,
            Self::Mouse(mouse) => mouse.button >= 32,
            _ => false,
        }
    }

    fn typed(&self) -> bool {
        match self {
            Self::Text(_) | Self::Paste(_) | Self::Key(_) => true,
            Self::Press(press) => press.action != 0,
            _ => false,
        }
    }
}

/// What letting go of a key does.
#[derive(Debug, PartialEq, Eq)]
enum Tapped {
    Nothing,
    /// The first of two.
    Once,
    Takes,
    /// An input method used it.
    Kept,
}

/// Enter has to go up twice, with no other key between, before control moves. The first time
/// can be the end of an Enter that was held for something else, or of a line typed by
/// mistake. The second time it was pressed for this: a key that is held goes up only once.
#[derive(Default)]
struct Tap {
    taking: Cell<Option<(u32, Step)>>,
    /// The input method did not keep the last press to itself.
    passed: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Down,
    Up,
    DownAgain,
}

impl Tap {
    /// A key goes down, before the input method has seen it. True if that ends what had begun.
    fn press(&self, code: u32, takes: bool) -> bool {
        let was = self.taking.get();
        let same = was.filter(|(taking, _)| *taking == code);
        let step = match same {
            // It repeats.
            Some((_, step @ (Step::Down | Step::DownAgain))) => step,
            Some((_, Step::Up)) => Step::DownAgain,
            None => Step::Down,
        };
        if !matches!(same, Some((_, Step::Down | Step::DownAgain))) {
            self.passed.set(false);
        }
        self.taking.set(takes.then_some((code, step)));
        was.is_some() && !(takes && same.is_some())
    }

    /// The input method let this key through.
    fn pass(&self, code: u32) {
        if self.taking.get().is_some_and(|(taking, _)| taking == code) {
            self.passed.set(true);
        }
    }

    fn release(&self, code: u32) -> Tapped {
        match self.taking.get() {
            Some((taking, Step::Down | Step::DownAgain))
                if taking == code && !self.passed.get() =>
            {
                self.taking.set(None);
                Tapped::Kept
            }
            Some((taking, Step::Down)) if taking == code => {
                self.taking.set(Some((code, Step::Up)));
                Tapped::Once
            }
            Some((taking, Step::DownAgain)) if taking == code => {
                self.taking.set(None);
                Tapped::Takes
            }
            _ => Tapped::Nothing,
        }
    }

    /// Start over. True if it had begun.
    fn forget(&self) -> bool {
        self.taking.take().is_some()
    }
}

/// An input method uses Enter too, for what it offers. That one was not pressed for control.
fn forget_composed(im: &gtk::IMMulticontext, forget: &Rc<dyn Fn()>) {
    let composed = forget.clone();
    im.connect_commit(move |_, _| composed());
    let (composed, composing) = (forget.clone(), Cell::new(false));
    im.connect_preedit_changed(move |im| {
        // Some say it for every key, also when there is nothing.
        let now = !im.preedit_string().0.is_empty();
        if composing.replace(now) || now {
            composed();
        }
    });
}

/// Enter by itself. With a modifier it is a program's own key.
fn takes_over(key: gdk::Key, state: gdk::ModifierType) -> bool {
    use gdk::ModifierType as M;
    matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
        && !state.intersects(
            M::CONTROL_MASK | M::SHIFT_MASK | M::ALT_MASK | M::SUPER_MASK | M::META_MASK,
        )
}

/// Whether `text` is what this key types by itself.
fn types(key: gdk::Key, text: &str) -> bool {
    key.to_unicode().is_some_and(|own| text.chars().eq([own]))
}

/// How long typing may hold the window for its answer.
const ECHO: Duration = Duration::from_millis(3);

/// One byte in each direction per empty-to-ready transition. The queue
/// and frame slot hold the data, so neither socket can fill under load.
struct Viewer {
    input: Inputs,
    socket: UnixStream,
    glide: Cell<Glide>,
    /// Where the pointer is on the pane. Events of the wheel do not say.
    over: Cell<(f64, f64)>,
    /// The columns and rows the shell was last told of.
    grid: Cell<(u16, u16)>,
    /// The view scrolls because the pointer is held above or below the pane.
    pulling: Cell<bool>,
    /// The keys that a program was told are down, and what each types without modifiers.
    held: RefCell<HashMap<u32, (u16, u32)>>,
    #[cfg(feature = "wayland-preview")]
    preview: RefCell<Option<preview::Layer>>,
}

impl Viewer {
    fn pair() -> Result<(Self, UnixStream)> {
        let (socket, worker) = UnixStream::pair()?;
        socket.set_nonblocking(true)?;
        Ok((
            Self {
                input: Inputs::default(),
                socket,
                glide: Cell::default(),
                over: Cell::default(),
                grid: Cell::default(),
                pulling: Cell::default(),
                held: RefCell::default(),
                #[cfg(feature = "wayland-preview")]
                preview: RefCell::default(),
            },
            worker,
        ))
    }

    /// Tell the shell how many cells the pane has room for, if that changed.
    fn fit(&self, (width, height): (i32, i32), (w, h): (f64, f64)) {
        let count = |length: i32, cell: f64, least: f64, most: u16| {
            (f64::from(length) / cell).floor().clamp(least, most.into()) as u16
        };
        let next = (
            count(width, w, 10., LOCAL_LIMIT[0]),
            count(height, h, 2., LOCAL_LIMIT[1]),
        );
        if self.grid.replace(next) != next {
            self.offer(Input::Resize(next.0, next.1));
        }
    }

    /// The clipboard answered a paste. True if input has to stop for that. A paste from before
    /// control was lost is over, and stops nothing that was typed since.
    fn pasted(&self, text: Option<Vec<u8>>) -> bool {
        !self.update(|queue| queue.finish_paste(text)) && self.input.lock().unwrap().paused
    }

    /// Take control from another device, with the size of this pane.
    fn take_over(&self) -> bool {
        let (w, h) = self.grid.get();
        self.offer(Input::TakeOver) && (w == 0 || self.offer(Input::Resize(w, h)))
    }

    fn offer(&self, input: Input) -> bool {
        // Typing returns to the running screen. Nothing may carry on from there.
        if input.typed() {
            self.glide.set(Glide::default());
        }
        #[cfg(feature = "wayland-preview")]
        let key = input.typed() && !matches!(input, Input::Paste(_));
        let accepted = self.update(|inbox| inbox.offer(input));
        #[cfg(feature = "wayland-preview")]
        if accepted
            && key
            && let Some(layer) = self.preview.borrow_mut().as_mut()
        {
            layer.arm();
        }
        accepted
    }

    /// Send what was typed. A program on this computer usually answers within
    /// 2 ms. GTK runs its frame clock right after each input event and then not
    /// again for a whole refresh, so an answer that is not here yet waits up to
    /// 25 ms to be drawn. Give it a moment, but do not hold the window for one
    /// that is slow. The answer is read as usual, before the clock runs.
    fn type_in(&self, input: Input, hosted: bool) -> bool {
        let down = match &input {
            Input::Press(press) if press.action == 1 => {
                Some((press.code, (press.acts_as, press.plain)))
            }
            _ => None,
        };
        let accepted = self.offer(input);
        // Of a key that was refused, the program hears nothing at all.
        if let Some((code, key)) = down.filter(|_| accepted) {
            self.held.borrow_mut().insert(code.into(), key);
        }
        if accepted && !hosted {
            self.answered(ECHO);
        }
        accepted
    }

    /// Another device has control, and nobody has asked for it here.
    fn watches(&self) -> bool {
        self.input.lock().unwrap().access == Access::ReadOnly
    }

    /// Why keys do nothing in a pane that only watches.
    fn only_watches(&self) -> Event {
        if self.input.lock().unwrap().unsure {
            Event::Unsure
        } else {
            Event::ReadOnly
        }
    }

    /// Whether a key goes to the program whole. One that types `text` goes along with the rest
    /// of it, unless the program is known to ask for more.
    fn goes_whole(&self, text: bool) -> bool {
        let inbox = self.input.lock().unwrap();
        inbox.keyboard != 0 || inbox.whole_keys && !text
    }

    /// The key of `event` for a program that wants whole keys: the `text` it types, or
    /// what it sends to any other program.
    fn whole(&self, event: &gdk::KeyEvent, key: gdk::Key, text: &str, input: Input) -> Input {
        let code = event.keycode();
        let plain = event
            .display()
            .and_then(|display| {
                let bare = gdk::ModifierType::empty();
                display.translate_key(code, bare, event.layout() as i32)
            })
            .and_then(|(plain, ..)| plain.to_unicode());
        // Ctrl with a Hebrew or Russian letter: programs know it by the Latin one.
        let plain = match (plain, key.to_unicode()) {
            (Some(plain), Some(key)) if !plain.is_ascii() && key.is_ascii() => {
                Some(key.to_ascii_lowercase())
            }
            (plain, _) => plain,
        };
        let types = !text.is_empty() || plain.is_some_and(|c| !c.is_control());
        let plain = plain.map_or(0, u32::from);
        let repeated = self.held.borrow().contains_key(&code);
        Input::Press(Press {
            code: code as u16,
            acts_as: acts_as(event.keyval(), code as u16, types),
            mods: key_modifiers(event.modifier_state()),
            text: text.into(),
            plain,
            action: if repeated { 2 } else { 1 },
            otherwise: Some(Box::new(input)),
        })
    }

    /// A key went up. The engine knows whether the program wants to hear of it.
    fn release(&self, code: u32, state: gdk::ModifierType) {
        let held = self.held.borrow_mut().remove(&code);
        if let Some((acts_as, plain)) = held {
            self.offer(Input::Press(Press {
                code: code as u16,
                acts_as,
                mods: key_modifiers(state),
                text: String::new(),
                plain,
                action: 0,
                otherwise: None,
            }));
        }
    }

    /// Nobody will say here when the keys that are down go up, so they go up now.
    fn let_go(&self) {
        let codes: Vec<_> = self.held.borrow().keys().copied().collect();
        for code in codes {
            self.release(code, gdk::ModifierType::empty());
        }
    }

    /// Whether the worker has news, waiting for it at most this long.
    fn answered(&self, limit: Duration) -> bool {
        let mut news = glib::ffi::GPollFD {
            fd: self.socket.as_raw_fd(),
            events: glib::ffi::G_IO_IN as _,
            revents: 0,
        };
        // SAFETY: the one entry and its open descriptor live across the call.
        unsafe { glib::ffi::g_poll(&mut news, 1, limit.as_millis() as i32) > 0 }
    }

    fn update(&self, change: impl FnOnce(&mut Inbox) -> bool) -> bool {
        let mut inbox = self.input.lock().unwrap();
        let ready = inbox.ready();
        let accepted = change(&mut inbox);
        if !ready && inbox.ready() && (&self.socket).write_all(&[1]).is_err() {
            inbox.paused = true;
            let _ = self.socket.shutdown(Shutdown::Both);
            return false;
        }
        accepted
    }
}

impl Inbox {
    #[cfg(test)]
    fn pop(&mut self, socket: &mut UnixStream) -> Result<Option<Input>> {
        Ok(self.take(socket, false)?.1)
    }

    /// Whether to go back to the running screen, and then the next input. While the
    /// program does not read, that is only what concerns the view.
    fn take(&mut self, socket: &mut UnixStream, blocked: bool) -> Result<(bool, Option<Input>)> {
        let home = std::mem::take(&mut self.home);
        if !self.ready() {
            return Ok((home, None));
        }
        let next = if std::mem::take(&mut self.take_over) {
            Some(Input::TakeOver)
        } else if let Some(rows) = self.keep.take() {
            Some(Input::Keep(rows))
        } else if let Some(colors) = self.theme.take() {
            Some(Input::Theme(colors))
        } else if let Some((text, up)) = self.find.pop_front() {
            Some(Input::Find(text, up))
        } else if let Some(mark) = self.marks.pop_front() {
            Some(mark)
        } else if let Some(link) = self.link.take() {
            Some(link)
        } else if let Some(up) = self.place.take() {
            Some(Input::Place(up))
        } else if let Some(rows) = self.scroll.take() {
            Some(Input::Scroll(rows))
        } else if blocked {
            return Ok((home, None));
        } else {
            let mut next = None;
            while next.is_none() && self.ready_to_send() {
                next = self.pending.pop_front().and_then(|input| self.told(input));
            }
            if let Some((w, h)) = self.resize.take() {
                self.pending.push_back(Input::Resize(w, h));
            }
            next
        };
        if !self.ready() {
            // The producer wrote exactly one byte under this same lock.
            socket.read_exact(&mut [0])?;
        }
        Ok((home, next))
    }
}

type Latest = Arc<Mutex<Option<Frame>>>;

#[cfg(test)]
thread_local!(static TURNS: Cell<usize> = const { Cell::new(0) });
#[cfg(test)]
thread_local!(static CUTS: Cell<usize> = const { Cell::new(0) });

/// How an attached pane stands with its host, as far as that is known.
fn standing(
    frame: &mut Frame,
    told: Option<&Event>,
    watches: bool,
    controls: bool,
) -> Option<Event> {
    if frame.ended {
        Some(Event::Ended)
    } else if let Some(why) = frame.refusal.take() {
        Some(Event::Refused(why))
    } else if frame.unsure {
        Some(Event::Unsure)
    } else if watches {
        // Until control is asked for again, what it was refused or lost for stays said.
        (!matches!(told, Some(Event::Refused(_) | Event::Unsure))).then_some(Event::ReadOnly)
    } else {
        controls.then_some(Event::Hosted)
    }
}

fn attached(host: &mut Hosted, rx: Inputs, latest: Latest, mut socket: UnixStream) -> Result<()> {
    let mut told = None;
    // The copies that were asked for, and the last change to the selection.
    let (mut copies, mut marks) = (VecDeque::new(), 0);
    while host.wait_for_activity(socket.as_fd())? {
        let frame = host.read_frame()?;
        let mut report = false;
        if let Some(title) = host.take_title() {
            report |= rx.lock().unwrap().tell(|r| r.title = Some(title));
        }
        if let Some(shell) = host.take_shell() {
            report |= rx.lock().unwrap().tell(|r| r.shell = Some(shell));
        }
        if host.take_bell() {
            report |= rx.lock().unwrap().tell(|r| r.bell = true);
        }
        while let Some(heard) = host.heard() {
            let mut inbox = rx.lock().unwrap();
            match heard {
                Heard::Found(matches) => report |= inbox.tell_found(matches),
                Heard::Copied(text) => {
                    let copy = copies.pop_front();
                    if let (Some((primary, copy, marks)), Some(text)) = (copy, text) {
                        let copied = Copied {
                            primary,
                            marks,
                            copy,
                            text,
                        };
                        report |= inbox.tell(|r| r.copied.push(copied));
                    }
                }
            }
        }
        if frame.is_none() && report && !wake(&mut socket)? {
            return Ok(());
        }
        if let Some(mut frame) = frame {
            if let Some(message) = frame.notice.take() {
                eprintln!("{message}");
            }
            let ended = frame.ended;
            {
                let mut inbox = rx.lock().unwrap();
                inbox.unsure |= frame.unsure;
                if ended {
                    inbox.access = Access::Ended;
                } else if host.watching() {
                    inbox.lose(&mut socket)?;
                } else if host.controls() && inbox.access == Access::ReadOnly {
                    // Writable once its screen is drawn.
                    inbox.access = Access::Connecting;
                }
            }
            // Not from the draw function: a background tab is never drawn.
            let state = standing(&mut frame, told.as_ref(), host.watching(), host.controls());
            if let Some(state) = state.filter(|state| told.as_ref() != Some(state)) {
                told = Some(state.clone());
                report |= rx.lock().unwrap().tell(|r| r.attached = Some(state));
            }
            if !publish(&latest, &mut socket, frame, report)? || ended {
                return Ok(());
            }
        }
        let controls = host.controls();
        if !controls && !host.watching() {
            continue;
        }
        let (home, next) = {
            let mut inbox = rx.lock().unwrap();
            (inbox.keyboard, inbox.whole_keys) = (host.keyboard(), host.whole_keys());
            inbox.take(&mut socket, !controls)?
        };
        if home {
            host.home();
        }
        match next {
            // To look needs no control.
            Some(Input::Scroll(rows)) => host.scroll(rows),
            Some(Input::Place(up)) => host.scroll_to(up),
            Some(Input::Find(text, up)) => host.find(text, up),
            Some(Input::Mark(number, mark)) => {
                marks = number;
                host.mark(number, mark);
            }
            Some(Input::Copy { primary, copy }) => {
                copies.push_back((primary, copy, marks));
                host.copy();
            }
            Some(Input::TakeOver) if !controls => {
                told = None;
                host.take_over()?;
            }
            Some(Input::Resize(w, h)) if controls => host.resize(w, h)?,
            Some(Input::Key(key)) if controls => host.cursor_key(key)?,
            Some(Input::Paste(text)) if controls => host.paste(&text)?,
            Some(Input::Text(text)) if controls => host.text(&text)?,
            Some(Input::Press(mut press)) if controls => {
                let otherwise = press.otherwise.take().and_then(|input| match *input {
                    Input::Key(key) => Some(Plain::Key(key)),
                    Input::Text(text) => Some(Plain::Text(text)),
                    _ => None,
                });
                host.press(&press.key(), otherwise)?;
            }
            Some(Input::Mouse(Mouse { button, up, x, y })) if controls => {
                host.pointer(button, up, x, y)?;
            }
            Some(Input::Wheel(rows)) if controls => host.wheel(rows)?,
            // Only who has control sends these, and only who has not takes it.
            Some(
                Input::Resize(..)
                | Input::Key(_)
                | Input::Paste(_)
                | Input::Text(_)
                | Input::Press(_)
                | Input::Mouse(_)
                | Input::Wheel(_)
                | Input::TakeOver,
            ) => (),
            // A host has its own scrollback and colors, and is not asked for links yet.
            Some(Input::Keep(_) | Input::Theme(_) | Input::Link(..)) | None => (),
        }
    }

    Ok(())
}

fn run(source: Source, rx: Inputs, latest: Latest, socket: UnixStream) -> Result<()> {
    match source {
        Source::Attached(handle) => {
            let mut host = Hosted::open(&handle)?;
            let result = attached(&mut host, rx.clone(), latest, socket);
            result.and(host.detach())?;
            rx.lock().unwrap().check_detached()
        }
        Source::Shell(cmd) => drive(cmd, rx, latest, socket),
    }
}

// Replace only complete frames. Unchanged rows share their allocation.
fn publish(latest: &Latest, socket: &mut UnixStream, frame: Frame, report: bool) -> Result<bool> {
    let empty = latest.lock().unwrap().replace(frame).is_none();
    if empty || report {
        wake(socket)
    } else {
        Ok(true)
    }
}

/// False once the pane is gone.
fn wake(socket: &mut UnixStream) -> Result<bool> {
    if let Err(e) = socket.write_all(&[1]) {
        if matches!(e.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) {
            return Ok(false);
        }
        return Err(e);
    }
    Ok(true)
}

fn drive(cmd: Command, rx: Inputs, latest: Latest, socket: UnixStream) -> Result<()> {
    serve(Direct::spawn(cmd)?, rx, latest, socket)
}

fn serve(mut direct: Direct, rx: Inputs, latest: Latest, mut socket: UnixStream) -> Result<()> {
    // Sent with the first frame, which always wakes the viewer.
    rx.lock().unwrap().report.started = Some(direct.pid());
    // Before its first output is read: a program can ask at once.
    let theme = rx.lock().unwrap().theme;
    if let Some(colors) = theme {
        direct.show_in(colors)?;
    }
    let mut title = String::new();
    let mut exited = false;
    let mut frame = Frame {
        hand: true,
        ..Frame::default()
    };
    let mut initial = true;
    let mut suffix = Vec::new();
    let mut offset = 0;
    let mut draining = false;
    let (mut over, mut last) = (false, false);
    loop {
        #[cfg(test)]
        TURNS.set(TURNS.get() + 1);
        let output = direct.drain_desktop()?;
        let mut dirty = initial || std::mem::take(&mut last);
        let mut interactive = std::mem::take(&mut initial);
        let mut report = false;
        if output || dirty {
            // Before the viewer can see anything of this output, its title included.
            rx.lock().unwrap().keyboard = direct.keyboard()?;
            let now = direct.title()?;
            if now != title {
                title = now.into_owned();
                report |= rx.lock().unwrap().tell(|r| r.title = Some(title.clone()));
            }
        }
        if direct.take_bell() {
            report |= rx.lock().unwrap().tell(|r| r.bell = true);
        }
        if !exited && let Some(status) = direct.status()? {
            exited = true;
            report |= rx.lock().unwrap().tell(|r| r.exited = Some(code(status)));
        }
        let blocked = !draining && offset < suffix.len();
        let (home, next) = rx.lock().unwrap().take(&mut socket, blocked)?;
        if home {
            direct.stop_finding();
            if direct.scroll(i32::MAX)? {
                dirty = true;
                interactive = true;
            }
        }
        if let Some(Input::Keep(rows)) = next {
            direct.keep_rows(rows as usize)?;
            dirty = true;
        }
        if let Some(Input::Theme(colors)) = next {
            direct.show_in(colors)?;
        }
        if let Some(Input::Find(text, up)) = &next {
            direct.find(text, *up)?;
            // The end of a search takes its highlight away.
            dirty = true;
            interactive = true;
        }
        if let Some(count) = direct.find_step()? {
            frame.finds = frame.finds.wrapping_add(1);
            dirty = true;
            interactive = true;
            report |= rx.lock().unwrap().tell_found(count);
        }
        if let Some(Input::Mark(number, mark)) = &next {
            direct.mark(mark.clone())?;
            frame.marks = *number;
            dirty = true;
            interactive = true;
        }
        if let Some(Input::Link(number, view, at)) = next {
            let link = match direct.link(view, at)? {
                Some(link) => Lead::Web(link),
                None => direct.word(view, at)?.map_or(Lead::Nothing, Lead::Word),
            };
            report |= (rx.lock().unwrap()).tell(|r| r.linked = Some((number, link)));
        }
        // Without a selection the clipboard keeps what it has.
        if let Some(Input::Copy { primary, copy }) = next
            && let Some(text) = direct.marked_text()?
        {
            let copied = Copied {
                primary,
                marks: frame.marks,
                copy,
                text,
            };
            report |= (rx.lock().unwrap()).tell(|r| r.copied.push(copied));
        }
        let moved = match next {
            Some(Input::Scroll(rows)) => direct.scroll(rows)?,
            Some(Input::Place(up)) => direct.scroll_to(up)?,
            _ => false,
        };
        dirty |= moved;
        interactive |= moved;
        // Also without the shell: others may use its terminal, or what it left wraps anew.
        if let Some(Input::Resize(w, h)) = next {
            direct.resize(w, h)?;
            dirty = true;
            interactive = true;
        }
        if !draining && !direct.ended() {
            let input = (|| -> Result<()> {
                if offset == suffix.len() {
                    match next {
                        Some(Input::Key(key)) => {
                            suffix = direct.cursor_bytes(key)?;
                            offset = 0;
                        }
                        Some(Input::Press(press)) => {
                            let whole = direct.press_bytes(&press.key())?;
                            suffix = match (whole, press.otherwise.map(|input| *input)) {
                                (Some(whole), _) => whole,
                                (None, Some(Input::Key(key))) => direct.cursor_bytes(key)?,
                                (None, Some(Input::Text(text))) => text,
                                (None, _) => Vec::new(),
                            };
                            offset = 0;
                        }
                        Some(Input::Mouse(Mouse { button, up, x, y })) => {
                            suffix = direct.pointer_bytes(button, up, x, y)?;
                            offset = 0;
                        }
                        Some(Input::Wheel(rows)) => {
                            suffix = direct.wheel_bytes(rows)?;
                            offset = 0;
                        }
                        Some(Input::Paste(text)) => {
                            suffix = direct.paste_bytes(&text)?;
                            offset = 0;
                        }
                        Some(Input::Text(text)) => {
                            suffix = text;
                            offset = 0;
                        }
                        Some(
                            Input::Resize(..)
                            | Input::Scroll(_)
                            | Input::Place(_)
                            | Input::Keep(_)
                            | Input::Theme(_)
                            | Input::Find(..)
                            | Input::Mark(..)
                            | Input::Link(..)
                            | Input::Copy { .. }
                            | Input::TakeOver,
                        )
                        | None => (),
                    }
                }
                if offset < suffix.len() {
                    offset += direct.try_input(&suffix[offset..])?;
                    interactive |= offset == suffix.len();
                }
                Ok(())
            })();
            if let Err(error) = input {
                // A write can race the leader exiting. Its
                // descendants can still have a live PTY and output.
                if direct.status()?.is_none() {
                    return Err(error);
                }
                draining = true;
            }
        }
        let dirty = direct.shows(output, dirty)?;
        if let Some(cut) = direct.present_if_due(dirty, interactive)? {
            #[cfg(test)]
            CUTS.set(CUTS.get() + 1);
            frame.meta = cut.grid.meta;
            if over {
                frame.meta[9] = 0;
            }
            frame.rows.truncate(cut.grid.rows.len());
            for y in cut.repaint() {
                let row = Arc::new(
                    PaintedRow::at(cut.grid, y).ok_or_else(|| Error::other("invalid row"))?,
                );
                if y == frame.rows.len() {
                    frame.rows.push(row);
                } else {
                    frame.rows[y] = row;
                }
            }
            (frame.scrolled, frame.part, frame.found) = (cut.scrolled, cut.part, cut.found);
            (frame.place, frame.blinks) = (cut.place, cut.blinks);
            (frame.shape, frame.view, frame.marked) = (cut.shape, cut.view, cut.marked);
            if let Some(below) = cut.below {
                if below.meta[5] == 1 {
                    (frame.meta[3], frame.meta[5]) = (frame.meta[1], 1);
                }
                let row = PaintedRow::at(below, 0).ok_or_else(|| Error::other("invalid row"))?;
                frame.rows.push(Arc::new(row));
            }
            if !publish(&latest, &mut socket, frame.clone(), report)? {
                return Ok(());
            }
        } else if report && !wake(&mut socket)? {
            return Ok(());
        }
        if !over && direct.ended() {
            // The terminal can close just before the shell is reaped.
            let until = std::time::Instant::now() + Duration::from_millis(250);
            while !exited && std::time::Instant::now() < until {
                if let Some(status) = direct.status()? {
                    exited = true;
                    rx.lock().unwrap().report.exited = Some(code(status));
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            // What it left can be scrolled, searched and copied until the pane closes.
            direct.retire()?;
            suffix.clear();
            // Whatever it left switched on, a program that is gone wants no mouse.
            (over, last, offset) = (true, frame.meta[9] != 0, 0);
            let size = {
                let mut inbox = rx.lock().unwrap();
                if !exited && let Some(status) = direct.status()? {
                    exited = true;
                    inbox.report.exited = Some(code(status));
                }
                inbox.finish()
            };
            if let Some((w, h)) = size {
                direct.resize(w, h)?;
                last = true;
            }
            if !wake(&mut socket)? {
                return Ok(());
            }
            continue;
        }
        // Keys behind the rest of a suffix keep the socket readable, so do not listen then.
        // The view is still looked after, twice a second.
        let blocked = !draining && offset < suffix.len();
        let listen = !blocked || !rx.lock().unwrap().ready_to_send();
        if !direct.wait_for_activity(socket.as_fd(), blocked, listen)? {
            return Ok(());
        }
    }
}

fn code(status: std::process::ExitStatus) -> Option<u8> {
    status.code().and_then(|code| u8::try_from(code).ok())
}

#[link(name = "pangocairo-1.0")]
unsafe extern "C" {
    fn pango_cairo_show_layout(
        cr: *mut gtk::cairo::ffi::cairo_t,
        layout: *mut pango::ffi::PangoLayout,
    );
    fn pango_cairo_show_glyph_string(
        cr: *mut gtk::cairo::ffi::cairo_t,
        font: *mut pango::ffi::PangoFont,
        glyphs: *mut pango::ffi::PangoGlyphString,
    );
}

#[test]
fn async_paste_holds_return_and_rearms_the_worker_only_for_ready_input() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    assert!(viewer.offer(Input::Text(b"before".to_vec())));
    assert!(viewer.offer(Input::Paste(Vec::new())));
    assert!(viewer.offer(Input::Text(vec![13])));
    let mut pop = || viewer.input.lock().unwrap().pop(&mut worker).unwrap();
    assert!(matches!(pop(), Some(Input::Text(v)) if v == b"before"));
    assert!(pop().is_none());
    assert!(viewer.update(|q| q.finish_paste(Some("界".as_bytes().to_vec()))));
    assert!(matches!(pop(), Some(Input::Paste(v)) if v == "界".as_bytes()));
    assert!(matches!(pop(), Some(Input::Text(v)) if v == [13]));
    assert_eq!(
        worker.read(&mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn async_paste_losing_control_remains_accounted_for_at_detach() {
    let (viewer, _) = Viewer::pair().unwrap();
    assert!(viewer.offer(Input::Paste(Vec::new())));
    assert!(viewer.offer(Input::Text(vec![13])));
    viewer.input.lock().unwrap().access = Access::ReadOnly;
    assert!(!viewer.update(|q| q.finish_paste(Some(b"data".to_vec()))));
    let queue = viewer.input.lock().unwrap();
    assert!(!queue.ready());
    assert!(queue.check_detached().is_err());
}

#[test]
fn failed_clipboard_reads_cannot_submit_a_partial_line_or_discard_resize() {
    for bad in [None, Some(vec![0xff]), Some(vec![b'x'; HOSTED_PASTE + 1])] {
        let (viewer, mut worker) = Viewer::pair().unwrap();
        viewer.input.lock().unwrap().hosted = true;
        worker.set_nonblocking(true).unwrap();
        assert!(viewer.offer(Input::Paste(Vec::new())));
        assert!(viewer.offer(Input::Text(vec![13])));
        assert!(viewer.offer(Input::Resize(77, 29)));
        assert!(!viewer.update(|q| q.finish_paste(bad)));
        assert!(!viewer.offer(Input::Text(vec![13])));
        let mut queue = viewer.input.lock().unwrap();
        assert!(matches!(
            queue.pop(&mut worker).unwrap(),
            Some(Input::Resize(77, 29))
        ));
        assert!(queue.pop(&mut worker).unwrap().is_none());
    }
}

#[test]
fn a_shell_here_takes_a_long_paste_and_one_with_control_characters() {
    for text in [
        vec![b'x'; HOSTED_PASTE + 1],
        vec![b'x'; LOCAL_PASTE],
        b"a\x1b[201~b".to_vec(),
    ] {
        let (viewer, mut worker) = Viewer::pair().unwrap();
        worker.set_nonblocking(true).unwrap();
        assert!(viewer.offer(Input::Paste(Vec::new())));
        assert!(viewer.offer(Input::Text(vec![13])));
        assert!(viewer.update(|q| q.finish_paste(Some(text.clone()))));
        let mut queue = viewer.input.lock().unwrap();
        assert!(matches!(queue.pop(&mut worker).unwrap(), Some(Input::Paste(v)) if v == text));
        assert!(matches!(queue.pop(&mut worker).unwrap(), Some(Input::Text(v)) if v == [13]));
    }
    let (viewer, _worker) = Viewer::pair().unwrap();
    assert!(viewer.offer(Input::Paste(Vec::new())));
    assert!(!viewer.update(|q| q.finish_paste(Some(vec![b'x'; LOCAL_PASTE + 1]))));
}

#[test]
fn a_failed_paste_does_not_leave_a_key_or_a_button_down() {
    let press = |code, action| {
        Input::Press(Press {
            code,
            acts_as: code,
            mods: 0,
            text: String::new(),
            plain: 0,
            action,
            otherwise: None,
        })
    };
    let mouse = |button, up| {
        Input::Mouse(Mouse {
            button,
            up,
            x: 1,
            y: 1,
        })
    };
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    let told = |worker: &mut UnixStream| {
        std::iter::from_fn(|| viewer.input.lock().unwrap().pop(worker).unwrap())
            .map(|input| match input {
                Input::Press(press) => ("key", press.code, press.action),
                Input::Mouse(mouse) => ("button", mouse.button.into(), i32::from(!mouse.up)),
                _ => panic!("something else"),
            })
            .collect::<Vec<_>>()
    };
    let offer = |inputs: Vec<Input>| {
        for input in inputs {
            assert!(viewer.offer(input));
        }
    };
    offer(vec![press(1, 1), mouse(0, false), mouse(32, false)]);
    let before = [("key", 1, 1), ("button", 0, 1), ("button", 32, 1)];
    assert_eq!(told(&mut worker), before);
    offer(vec![Input::Paste(Vec::new())]);
    // What was down repeats and goes up. Another key and button go down and up.
    offer(vec![press(1, 2), press(1, 0), press(2, 1), press(2, 0)]);
    offer(vec![mouse(4, true), mouse(2, false), mouse(2, true)]);
    // These two stay down.
    offer(vec![press(3, 1), press(5, 1)]);
    assert!(!viewer.update(|q| q.finish_paste(None)));
    assert_eq!(told(&mut worker), [("key", 1, 0), ("button", 4, 0)]);
    viewer.input.lock().unwrap().paused = false;
    offer(vec![press(3, 2), press(3, 2), press(3, 0), press(5, 0)]);
    let after = [("key", 3, 1), ("key", 3, 2), ("key", 3, 0)];
    assert_eq!(told(&mut worker), after);
}

#[test]
fn a_remapped_key_is_what_it_does_and_a_letter_is_its_place() {
    use gdk::Key;
    for (key, code, types, known) in [
        // The Caps Lock key as Escape, and Escape as a grave accent.
        (Key::Escape, 0x42, false, 0x09),
        (Key::grave, 0x09, true, u16::MAX),
        (Key::Escape, 0x09, false, 0x09),
        (Key::ISO_Left_Tab, 0x17, false, 0x17),
        (Key::BackSpace, 0x42, false, 0x16),
        (Key::Down, 0x2c, false, 0x74),
        // The C key on a Russian keyboard, and the keypad with and without Num Lock.
        (Key::Cyrillic_es, 0x36, true, 0x36),
        (Key::KP_7, 0x4f, true, 0x4f),
        (Key::KP_Home, 0x4f, false, 0x4f),
    ] {
        assert_eq!(acts_as(key, code, types), known, "{key:?} at {code:#x}");
    }
}

#[test]
fn a_ready_paste_uses_one_bracket_pair_before_the_following_return() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", r"stty raw -echo; printf '\033[?2004h'; timeout --foreground 3 dd bs=1 count=16 status=none | od -An -tx1"]);
    let mut direct = Direct::spawn(cmd).unwrap();
    let (tx, worker) = Viewer::pair().unwrap();
    assert!(
        direct
            .wait_for_activity(worker.as_fd(), false, true)
            .unwrap()
    );
    assert!(tx.offer(Input::Paste(Vec::new())));
    assert!(tx.offer(Input::Text(vec![13])));
    assert!(tx.update(|q| q.finish_paste(Some("界".as_bytes().to_vec()))));
    let latest = Latest::default();
    close_at_the_end(&tx);
    serve(direct, tx.input.clone(), latest.clone(), worker).unwrap();
    assert!(shows(
        &latest,
        "1b 5b 32 30 30 7e e7 95 8c 1b 5b 32 30 31 7e 0d"
    ));
}

#[test]
fn a_ready_mode_change_precedes_a_simultaneously_ready_cursor_key() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", r"stty raw -echo; printf '\033[?1h'; timeout --foreground 3 dd bs=1 count=3 status=none | od -An -tx1"]);
    let mut direct = Direct::spawn(cmd).unwrap();
    let (tx, worker) = Viewer::pair().unwrap();
    // Let both sources become readable before the first worker turn.
    assert!(
        direct
            .wait_for_activity(worker.as_fd(), false, true)
            .unwrap()
    );
    assert!(tx.offer(Input::Key(b'A')));
    let latest = Latest::default();
    close_at_the_end(&tx);
    serve(direct, tx.input.clone(), latest.clone(), worker).unwrap();
    assert!(
        shows(&latest, "1b 4f 41"),
        "Up used stale normal cursor mode"
    );
}

#[cfg(test)]
fn shows(latest: &Latest, needle: &str) -> bool {
    latest
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|frame| frame.rows.iter().any(|row| row.text.contains(needle)))
}

#[cfg(test)]
fn wait_for(latest: &Latest, needle: &str) {
    let until = std::time::Instant::now() + Duration::from_secs(3);
    while !shows(latest, needle) {
        assert!(std::time::Instant::now() < until, "missing {needle}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The worker of a shell that ended stays with what the shell left. Close the pane then.
#[cfg(test)]
fn close_at_the_end(viewer: &Viewer) {
    close_once(viewer, || true);
}

/// Close the pane of a shell that ended, but not before it shows this.
#[cfg(test)]
fn close_once(viewer: &Viewer, shown: impl Fn() -> bool + Send + 'static) {
    let (input, socket) = (viewer.input.clone(), viewer.socket.try_clone().unwrap());
    std::thread::spawn(move || {
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while !(input.lock().unwrap().over && shown()) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = socket.shutdown(Shutdown::Both);
    });
}

#[cfg(test)]
fn join<T>(viewer: &Viewer, worker: std::thread::JoinHandle<T>) -> T {
    close_at_the_end(viewer);
    let result = worker.join().unwrap();
    let over = viewer.input.lock().unwrap().over;
    assert!(over, "the shell never ended, or the worker left with it");
    result
}

#[test]
fn slow_draw_coalesces_notices_and_rearms_for_the_final_frame() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "stty -echo; printf FIRST; read a; printf SECOND; read b; printf FINAL",
    ]);
    let (mut viewer, worker) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let output = latest.clone();
    let rx = viewer.input.clone();
    let owner = std::thread::spawn(move || drive(cmd, rx, output, worker));
    viewer.socket.set_nonblocking(false).unwrap();
    viewer
        .socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    viewer.socket.read_exact(&mut [0]).unwrap();
    wait_for(&latest, "FIRST");
    assert!(viewer.offer(Input::Text(vec![13])));
    wait_for(&latest, "SECOND");
    viewer.socket.set_nonblocking(true).unwrap();
    assert_eq!(
        viewer.socket.read(&mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    latest.lock().unwrap().take(); // draw, rearming the slot
    assert!(viewer.offer(Input::Text(vec![13])));
    viewer.socket.set_nonblocking(false).unwrap();
    viewer.socket.read_exact(&mut [0, 0]).unwrap();
    viewer.socket.set_nonblocking(true).unwrap();
    join(&viewer, owner).unwrap();
    assert!(shows(&latest, "FINAL"));
    assert_eq!(
        viewer.socket.read(&mut [0]).unwrap(),
        0,
        "EOF after one notice of the last frame and one of the end"
    );
}

#[test]
fn continuous_output_paces_projections_and_shows_the_tail_before_exit() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "stty -echo; seq 1 32768; printf FINAL; read line; printf DONE",
    ]);
    let latest = Latest::default();
    let (viewer, socket) = Viewer::pair().unwrap();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let start = std::time::Instant::now();
    let worker = std::thread::spawn(move || {
        drive(cmd, rx, output, socket).unwrap();
        CUTS.get()
    });
    // The shell cannot exit (forcing a final frame) until we see the tail.
    wait_for(&latest, "FINAL");
    assert!(shows(&latest, "32768"));
    assert!(viewer.offer(Input::Text(vec![13])));
    let cuts = join(&viewer, worker);
    let elapsed = start.elapsed();
    assert!(shows(&latest, "DONE"));
    // Initial grid, first output, post-input read and EOF can each draw
    // immediately. A slow runner can legitimately produce more frames.
    assert!(
        cuts <= 4 + elapsed.as_millis() as usize / 8,
        "{cuts} frames in {elapsed:?}"
    );
}

#[test]
fn a_pane_shows_only_whole_frames_and_rests_while_one_is_drawn() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "sleep .1; for n in 1 2 3 4 5 6; do printf '\\033[?2026h\\033[HTOP%s\\n' $n; sleep .03; \
         printf 'END%s\\033[?2026l' $n; done; sleep .03; \
         printf '\\033[?2026h\\033[Hstuck'; sleep 1.5; printf DONE",
    ]);
    let latest = Latest::default();
    let (viewer, socket) = Viewer::pair().unwrap();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || {
        drive(cmd, rx, output, socket).unwrap();
        TURNS.get()
    });
    let (mut whole, mut stuck) = (String::new(), false);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !shows(&latest, "DONE") {
        assert!(std::time::Instant::now() < until, "no end");
        let rows: Vec<String> = (latest.lock().unwrap().iter())
            .flat_map(|frame| frame.rows.iter().take(2).map(|row| row.text.clone()))
            .collect();
        if let [top, end] = &rows[..] {
            stuck |= top == "stuck";
            if let Some(n) = top.strip_prefix("TOP") {
                assert_eq!(end, &format!("END{n}"), "half of a frame");
                if !whole.ends_with(n) {
                    whole += n;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let turns = join(&viewer, worker);
    // A busy machine can miss one, but never the last.
    assert!(whole.len() >= 3 && whole.ends_with('6'), "{whole}");
    assert!(stuck, "a frame that never ends was not shown");
    assert!(turns < 150, "{turns} worker turns");
}

#[test]
fn idle_worker_sleeps_but_still_receives_spontaneous_output() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 1; echo AWAKE"]);
    let latest = Latest::default();
    let (viewer, socket) = Viewer::pair().unwrap();
    TURNS.set(0);
    close_at_the_end(&viewer);
    drive(cmd, viewer.input.clone(), latest.clone(), socket).unwrap();
    assert!(
        latest
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .any(|r| r.text.contains("AWAKE"))
    );
    assert!(
        TURNS.get() < 12,
        "{} worker turns for a quiet second",
        TURNS.get()
    );
}

#[test]
fn a_burst_of_character_commits_preserves_every_byte_before_return() {
    let mut input = Inbox::default();
    for _ in 0..256 {
        assert!(input.offer(Input::Text(vec![b'x'])));
    }
    assert!(input.offer(Input::Text(vec![13])));
    let mut bytes = vec![];
    while let Some(Input::Text(chunk)) = input.pending.pop_front() {
        bytes.extend(chunk);
    }
    assert_eq!(bytes, [vec![b'x'; 256], vec![13]].concat());
}

/// A program that wants whole keys gets one at a time, however fast they are typed.
#[test]
fn a_burst_of_whole_keys_preserves_every_one_before_return() {
    let mut inbox = Inbox {
        access: Access::Writable,
        ..Default::default()
    };
    let press = |plain, action| {
        Input::Press(Press {
            code: 0,
            acts_as: 0,
            mods: 0,
            text: String::new(),
            plain,
            action,
            otherwise: None,
        })
    };
    let mut typed = vec![];
    for key in 100..356 {
        for action in [1, 0] {
            assert!(inbox.offer(press(key, action)), "key {key}");
            typed.push((key, action));
        }
    }
    // What needs a slot of its own still has one.
    assert!(inbox.offer(Input::Text(vec![b'x'])));
    assert!(inbox.offer(press(13, 1)));
    typed.extend([(0, 0), (13, 1)]);
    let sent: Vec<_> = (inbox.pending.iter())
        .map(|input| match input {
            Input::Press(press) => (press.plain, press.action),
            _ => (0, 0),
        })
        .collect();
    assert_eq!(sent, typed);
}

#[test]
fn losing_a_key_fences_return_even_after_drain_but_resizes_can_retry() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    for _ in 1..SLOTS {
        assert!(viewer.offer(Input::Key(b'A')));
    }
    assert!(viewer.offer(Input::Text(vec![b'y'])));
    assert!(!viewer.offer(Input::Resize(80, 24)));
    assert!(!viewer.offer(Input::Resize(91, 28)));
    assert!(!viewer.input.lock().unwrap().paused);
    assert!(
        !viewer.offer(Input::Text(vec![b'x'])),
        "text crossed deferred resize"
    );
    let mut pop = || viewer.input.lock().unwrap().pop(&mut worker).unwrap();
    for _ in 1..SLOTS {
        assert!(matches!(pop(), Some(Input::Key(b'A'))));
    }
    assert!(matches!(pop(), Some(Input::Text(b)) if b == b"y"));
    assert!(matches!(pop(), Some(Input::Resize(91, 28))));
    assert!(pop().is_none());
    assert!(
        viewer.offer(Input::Resize(40, 20)),
        "the pause banner needs space"
    );
    assert!(matches!(pop(), Some(Input::Resize(40, 20))));
    assert!(!viewer.offer(Input::Text(vec![13])));
    assert!(viewer.input.lock().unwrap().paused);
}

#[test]
fn closing_a_backlogged_pane_wakes_the_worker_without_spinning_on_queued_keys() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "stty raw -echo; printf READY; exec sleep 5"]);
    let (tx, socket) = Viewer::pair().unwrap();
    let rx = tx.input.clone();
    let latest = Latest::default();
    let output = latest.clone();
    let worker = std::thread::spawn(move || {
        drive(cmd, rx, output, socket).unwrap();
        TURNS.get()
    });
    wait_for(&latest, "READY");
    for _ in 0..8 {
        assert!(tx.offer(Input::Text(vec![b'a'; CHUNK])));
    }
    std::thread::sleep(Duration::from_millis(150));
    assert!(!tx.input.lock().unwrap().pending.is_empty());
    let start = std::time::Instant::now();
    tx.socket.shutdown(Shutdown::Both).unwrap();
    let turns = worker.join().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "close did not interrupt wait"
    );
    assert!(turns < 100, "spun for {turns} turns while blocked");
}

#[test]
fn a_shells_exit_is_reported_while_a_program_it_left_behind_still_draws() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "trap '' HUP; (sleep 2; printf LATER) & exit 4"]);
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    let start = std::time::Instant::now();
    while viewer.input.lock().unwrap().report.exited != Some(Some(4)) {
        assert!(start.elapsed() < Duration::from_millis(1500), "late exit");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!worker.is_finished());
    join(&viewer, worker).unwrap();
    assert!(shows(&latest, "LATER"));
}
#[test]
fn the_end_leaves_the_last_size_and_nothing_to_wait_for() {
    // Behind a paste that waits, and with more than there is room for.
    for front in [b"".to_vec(), b"late".to_vec()] {
        let (viewer, mut worker) = Viewer::pair().unwrap();
        worker.set_nonblocking(true).unwrap();
        assert!(viewer.offer(Input::Paste(front)));
        assert!(viewer.offer(Input::Resize(50, 10)));
        assert!(viewer.offer(Input::Resize(60, 11)));
        let mut inbox = viewer.input.lock().unwrap();
        inbox.resize = Some((70, 12));
        assert_eq!(inbox.finish(), Some((70, 12)));
        assert!(inbox.pop(&mut worker).is_ok(), "it would wait for ever");
        assert!(inbox.pop(&mut worker).unwrap().is_none());
        inbox.pending.push_back(Input::Resize(50, 10));
        inbox.pending.push_back(Input::Resize(60, 11));
        assert_eq!(inbox.finish(), Some((60, 11)));
    }
}

/// It leaves its terminal and lives on. Then nobody can see or stop it.
#[test]
fn a_program_without_its_terminal_is_stopped_at_the_end() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        r"printf 'LEFT\033[?1000h'; exec <&- >&- 2>&-; exec sleep 60",
    ]);
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let report = loop {
        assert!(std::time::Instant::now() < until, "it never ended");
        let mut inbox = viewer.input.lock().unwrap();
        if inbox.over {
            break std::mem::take(&mut inbox.report);
        }
        drop(inbox);
        // The worker tells the rest at once. Look before it can.
        std::hint::spin_loop();
    };
    // The end is told with it, and only once.
    assert_eq!(report.exited, Some(None));
    let process = format!("/proc/{}", report.started.unwrap());
    assert!(!std::path::Path::new(&process).exists(), "it lives on");
    // Nor does it have the mouse any more.
    while !matches!(&*latest.lock().unwrap(), Some(frame) if frame.meta[9] == 0) {
        assert!(std::time::Instant::now() < until, "it has the mouse");
        std::thread::sleep(Duration::from_millis(1));
    }
    join(&viewer, worker).unwrap();
    assert!(shows(&latest, "LEFT"));
    assert_eq!(viewer.input.lock().unwrap().report.exited, None);
}

#[test]
fn keys_that_came_too_late_leave_no_wakeup_behind() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    assert!(viewer.offer(Input::Text(b"late".to_vec())));
    assert_eq!(viewer.input.lock().unwrap().finish(), None);
    // The worker reads what it was woken with, and gets no key.
    let mut take = || {
        let next = viewer.input.lock().unwrap().pop(&mut worker).unwrap();
        let left = worker.read(&mut [0]).map_err(|error| error.kind());
        assert_eq!(left, Err(ErrorKind::WouldBlock), "it would spin");
        next
    };
    assert!(matches!(take(), None | Some(Input::Scroll(0))));
    assert!(!viewer.offer(Input::Text(b"later".to_vec())));
    assert!(take().is_none());
    // The size still matters, and wakes it again.
    assert!(viewer.offer(Input::Resize(90, 20)));
    assert!(matches!(take(), Some(Input::Resize(90, 20))));
}

#[test]
fn resize_and_typing_after_leader_exit_do_not_discard_descendant_output() {
    let (typed, size) = (|| Input::Text(vec![b'x']), || Input::Resize(91, 27));
    for events in [vec![size()], vec![typed()], vec![typed(), size()]] {
        let resized = matches!(events.last(), Some(Input::Resize(..)));
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "trap '' HUP; (sleep .2; echo DRAINING; sleep .4; stty size <&1; echo FINAL) & exit",
        ]);
        let latest = Latest::default();
        let output = latest.clone();
        let (tx, socket) = Viewer::pair().unwrap();
        let rx = tx.input.clone();
        let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
        wait_for(&latest, "DRAINING");
        for event in events {
            assert!(tx.offer(event));
        }
        // A size that waited behind the letter comes in a frame after the end.
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while resized && grid(&latest) != (91, 27) {
            assert!(std::time::Instant::now() < until, "the size is lost");
            std::thread::sleep(Duration::from_millis(1));
        }
        join(&tx, worker).unwrap();
        assert!(shows(&latest, "FINAL"), "lost the final child output");
        if resized {
            assert!(shows(&latest, "27 91"), "the program was not told");
        }
    }
}

#[cfg(test)]
fn grid(latest: &Latest) -> (u16, u16) {
    let latest = latest.lock().unwrap();
    let meta = &latest.as_ref().unwrap().meta;
    (meta[0], meta[1])
}

#[test]
fn a_size_that_comes_with_the_end_still_counts() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "printf LAST"]);
    let mut direct = Direct::spawn(cmd).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while direct.status().unwrap().is_none() {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(Duration::from_millis(1));
    }
    // The first turn of the worker finds the end, and this.
    let latest = Latest::default();
    let (tx, worker) = Viewer::pair().unwrap();
    assert!(tx.offer(Input::Resize(91, 27)));
    close_at_the_end(&tx);
    serve(direct, tx.input.clone(), latest.clone(), worker).unwrap();
    assert!(shows(&latest, "LAST"));
    assert_eq!(grid(&latest), (91, 27));
}

#[test]
fn a_paste_that_waits_for_the_clipboard_at_the_end_holds_up_nothing() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "printf LAST; sleep .3"]);
    let latest = Latest::default();
    let (tx, socket) = Viewer::pair().unwrap();
    let (rx, output) = (tx.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    assert!(tx.offer(Input::Paste(Vec::new())));
    assert!(tx.offer(Input::Resize(91, 27)));
    // The window takes the same lock, so it would stand still with the worker.
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !(tx.input.try_lock()).is_ok_and(|inbox| inbox.over) {
        if std::time::Instant::now() > until {
            let _ = tx.socket.shutdown(Shutdown::Both);
            panic!("the worker keeps the inbox to itself");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    // The shell is over a moment before the last picture is there.
    let shown = latest.clone();
    close_once(&tx, move || grid(&shown) == (91, 27));
    worker.join().unwrap().unwrap();
    assert_eq!(grid(&latest), (91, 27));
}

#[test]
fn a_shell_that_stops_reading_keeps_its_session_and_gets_one_application_cursor_key() {
    let mut cmd = Command::new("/bin/sh");
    // timeout normally puts dd in a background process group, where a
    // terminal read would suspend it with SIGTTIN.
    cmd.args(["-c", r"stty raw -echo; printf '\033[?1hREADY'; sleep 2; timeout --foreground 5 dd bs=1 count=65539 status=none | od -An -tx1"]);
    let latest = Latest::default();
    let output = latest.clone();
    let (tx, socket) = Viewer::pair().unwrap();
    let rx = tx.input.clone();
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    wait_for(&latest, "READY");
    for _ in 0..8 {
        assert!(tx.offer(Input::Text(vec![b'x'; 8192])));
    }
    assert!(tx.offer(Input::Key(b'A')));
    join(&tx, worker).unwrap();
    assert!(
        shows(&latest, "1b 4f 41"),
        "expected one application-mode Up after the backlogged text: {:?}",
        latest
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|r| r.text.trim_end())
            .collect::<Vec<_>>()
    );
}

// Coordinates sort in reading order. Both endpoints include the hit cell.
type Hit = (usize, usize);

/// One cell's width and height in whole pixels, for everything that draws or
/// points at cells. A new font changes it.
type Size = Rc<Cell<(f64, f64)>>;

#[derive(Clone, PartialEq)]
struct Face {
    font: pango::FontDescription,
    /// The font's own row height, or 0 to take the cell's.
    height: f64,
}

impl Default for Face {
    fn default() -> Self {
        Self {
            font: pango::FontDescription::from_string("Monospace 12"),
            height: 0.,
        }
    }
}

impl Face {
    /// Learn the font's height, and return the cell it needs.
    fn measure(&mut self, area: &gtk::DrawingArea, spacing: f64) -> (f64, f64) {
        let layout = area.create_pango_layout(Some("M"));
        layout.set_font_description(Some(&self.font));
        // The nearest pixel, as VTE does. Rounding up would spread the letters.
        let px = |units: i32| (f64::from(units) / f64::from(pango::SCALE)).round().max(1.);
        let (w, h) = layout.size();
        self.height = px(h);
        (px(w), (self.height * spacing).round())
    }
}

#[derive(Default)]
struct Viewport {
    frame: Frame,
    face: Face,
    look: Look,
    anchor: Option<Hit>,
    /// What is selected of the frame.
    selection: Option<(Hit, Hit)>,
    /// The engine of a local shell holds the selection, also what is above or below the
    /// frame.
    marking: bool,
    /// Every change that was asked of it has a number, from 1.
    marks: u32,
    /// Some of it is not in the frame.
    beyond: bool,
    /// All its text, once the engine told it.
    told: Option<String>,
    /// The button is down, and the engine knows where.
    held: bool,
    /// Where the pointer is, if it moved since.
    dragging: Option<(f64, f64)>,
    /// The web address under the pointer while Ctrl is held.
    link: Option<kajo_host::Link>,
    /// Outline the cursor: keys typed now would not reach this terminal.
    hollow: bool,
    /// The cursor blinks, and is not there now.
    off: bool,
}

impl Viewport {
    fn accept(&mut self, next: Frame) {
        let prior = &self.frame;
        let range = |frame: &Frame| frame.found.map(|[from, to]| (from, to));
        // The match is the selection, until the user makes another.
        let new_find = prior.finds != next.finds;
        let follow = new_find || (!self.marking && self.selection == range(prior));
        let own = self.selection.filter(|_| !self.marking);
        if let Some((start, end)) = own.or_else(|| self.anchor.map(|p| (p, p)))
            && (prior.meta[..2] != next.meta[..2]
                || prior.meta[4] != next.meta[4]
                || (prior.meta[8] != next.meta[8] && !(prior.scrolled && next.scrolled))
                || (start.0..=end.0).any(|y| {
                    let (Some(old), Some(new)) = (prior.rows.get(y), next.rows.get(y)) else {
                        return true;
                    };
                    !Arc::ptr_eq(old, new) && (old.runs != new.runs || old.widths != new.widths)
                }))
        {
            self.anchor = None;
            if !self.marking {
                self.selection = None;
            }
        }
        // The frame says what is left of the selection, once it knows of the last change.
        if self.marking && next.marks == self.marks {
            self.marking = next.marked.is_some();
            let marked = next.marked.unwrap_or_default();
            self.selection = marked.at.map(|[from, to]| (from, to));
            self.beyond = marked.cut;
        }
        if follow && (prior.found.is_some() || next.found.is_some()) {
            self.unmark();
            self.selection = range(&next);
        }
        self.frame = next;
    }

    /// What a screen reader gets of it.
    fn shown(&self) -> Shown {
        let Frame { rows, meta, .. } = &self.frame;
        // A program can hide its cursor. It is still where the text goes.
        let near = meta[5] == 1 || !self.frame.scrolled;
        Shown {
            rows: rows.clone(),
            cursor: near.then(|| (meta[3].into(), meta[2].into())),
            selection: self.selection,
        }
    }

    /// Let go of what the engine selected. It hears of it with the next change.
    fn unmark(&mut self) {
        (self.marking, self.beyond, self.told) = (false, false, None);
    }

    /// Ask the engine for a change to the selection. False if a host has the text, or if the
    /// engine is gone.
    fn mark(&mut self, tx: &Viewer, mark: Mark) -> bool {
        if self.frame.view == 0 || !tx.offer(Input::Mark(self.marks + 1, mark)) {
            return false;
        }
        self.marks += 1;
        self.told = None;
        true
    }

    /// The engine is gone. What it has not answered it never will, and the text may have
    /// moved since, so nothing is selected then. The pane can select what is in view.
    fn alone(&mut self) {
        if self.marking && self.frame.marks != self.marks {
            self.selection = None;
            self.unmark();
        }
    }

    /// Select from where the button went down to where the pointer is.
    fn extend(&mut self, tx: &Viewer, (w, h): (f64, f64), height: f64) {
        let Some((x, y)) = self.dragging else {
            return;
        };
        let Some(mut hit) = self.hit(x, y, w, h) else {
            return;
        };
        if tx.input.lock().unwrap().gone {
            self.alone();
            self.unmark();
        }
        if let Some(from) = self.anchor {
            self.selection = Some((from.min(hit), from.max(hit)));
        }
        // Past an edge, everything up to it.
        if y < 0. {
            hit.1 = 0;
        } else if y >= height {
            hit.1 = usize::from(self.frame.meta[0]) - 1;
        }
        let view = self.frame.view;
        self.marking |= self.mark(tx, Mark::To { view, at: [hit; 2] });
    }

    /// The text can come after the next selection was made.
    fn hear(&mut self, copied: Copied) {
        if self.marking && copied.marks == self.marks {
            self.told = Some(copied.text);
        }
    }

    /// The text of the whole selection, if it is known here.
    fn whole(&self) -> Option<String> {
        if self.marking && (self.beyond || self.frame.marks != self.marks) {
            return self.told.clone();
        }
        self.text()
    }

    /// Whether a copy would take anything.
    fn selects(&self) -> bool {
        self.marking || self.selection.is_some()
    }

    /// Put the selected text on a clipboard, now or when the engine told it.
    fn copy(&mut self, tx: &Viewer, widget: &gtk::Widget, primary: bool) {
        if let Some(text) = self.whole() {
            let copies = Copies::of(widget);
            copies.put(widget, primary, copies.ask(), &text);
            // It can be out of view when someone asks next.
            self.told = Some(text);
        } else if self.marking {
            let copy = Copies::of(widget).ask();
            tx.offer(Input::Copy { primary, copy });
        }
    }

    /// How far the rows are drawn above their places, in whole pixels to keep
    /// the letters sharp.
    fn shift(&self, h: f64) -> f64 {
        (f64::from(self.frame.part) / f64::from(ROW) * h).round()
    }

    fn hit(&self, x: f64, y: f64, w: f64, h: f64) -> Option<Hit> {
        let y = y + self.shift(h);
        let last = self.frame.rows.len().checked_sub(1)?;
        let right = usize::from(self.frame.meta[0]).checked_sub(1)?;
        Some((((y / h) as usize).min(last), ((x / w) as usize).min(right)))
    }

    fn columns(&self, y: usize) -> std::ops::Range<usize> {
        let Some(((top, left), (bottom, right))) = self.selection else {
            return 0..0;
        };
        if y < top || y > bottom {
            return 0..0;
        }
        let start = if y == top { left } else { 0 };
        let end = if y == bottom {
            right + 1
        } else {
            usize::from(self.frame.meta[0])
        };
        start..end
    }

    /// Whether each column of a row belongs to a word. Both columns of a wide
    /// character do.
    fn word_columns(&self, y: usize) -> Vec<bool> {
        let mut columns = vec![false; usize::from(self.frame.meta[0])];
        self.frame.rows[y].visit_units(|run, x, width, glyph| {
            // Concealed text stays out, as it does when copied.
            let word = in_word(run, glyph);
            let end = (x + width).min(columns.len());
            if x < end {
                columns[x..end].fill(word);
            }
        });
        columns
    }

    /// Select the word at a cell, through soft wraps. A cell outside any word
    /// is selected alone.
    fn select_word(&mut self, (y, x): Hit) {
        let columns = self.word_columns(y);
        let (mut start, mut end) = ((y, x), (y, x));
        if columns[x] {
            let mut row = columns.clone();
            loop {
                start.1 = row[..start.1].iter().rposition(|w| !w).map_or(0, |i| i + 1);
                if start.1 > 0 || start.0 == 0 || !self.frame.rows[start.0 - 1].wraps() {
                    break;
                }
                row = self.word_columns(start.0 - 1);
                if row.last() != Some(&true) {
                    break;
                }
                start = (start.0 - 1, row.len() - 1);
            }
            row = columns;
            loop {
                let last = row.len() - 1;
                end.1 = row[end.1..]
                    .iter()
                    .position(|w| !w)
                    .map_or(last, |i| end.1 + i - 1);
                if end.1 < last
                    || end.0 + 1 == self.frame.rows.len()
                    || !self.frame.rows[end.0].wraps()
                {
                    break;
                }
                row = self.word_columns(end.0 + 1);
                if row.first() != Some(&true) {
                    break;
                }
                end = (end.0 + 1, 0);
            }
        }
        self.selection = Some((start, end));
    }

    /// Select the whole line at a row, through soft wraps.
    fn select_line(&mut self, y: usize) {
        let rows = &self.frame.rows;
        let top = (0..y)
            .rev()
            .find(|&i| !rows[i].wraps())
            .map_or(0, |i| i + 1);
        let bottom = (y..rows.len() - 1)
            .find(|&i| !rows[i].wraps())
            .unwrap_or(rows.len() - 1);
        let right = usize::from(self.frame.meta[0]) - 1;
        self.selection = Some(((top, 0), (bottom, right)));
    }

    fn text(&self) -> Option<String> {
        let ((top, _), (bottom, _)) = self.selection?;
        let mut out = String::new();
        for y in top..=bottom {
            let row = &self.frame.rows[y];
            out.push_str(&row.copy_columns(self.columns(y), y != bottom));
            if y != bottom && !row.wraps() {
                out.push('\n');
            }
        }
        // A real, blank selection must replace any prior clipboard command.
        Some(out)
    }
}

#[test]
fn a_screen_reader_finds_a_hidden_cursor_but_none_that_is_out_of_view() {
    let mut view = Viewport::default();
    (view.frame.meta[2], view.frame.meta[3], view.frame.meta[5]) = (4, 1, 1);
    assert_eq!(view.shown().cursor, Some((1, 4)));
    // The program hides it.
    view.frame.meta[5] = 0;
    assert_eq!(view.shown().cursor, Some((1, 4)));
    // The view is above the screen, with the cursor in it and without.
    view.frame.scrolled = true;
    assert_eq!(view.shown().cursor, None);
    view.frame.meta[5] = 1;
    assert_eq!(view.shown().cursor, Some((1, 4)));
}

#[test]
fn double_and_triple_clicks_select_words_and_lines_through_soft_wraps() {
    let mut cmd = Command::new("/bin/sh");
    // Ten columns, so the path wraps twice and fills its middle row.
    cmd.args([
        "-c",
        "read go; printf 'x a/b-c.d_e/f~g+h/i j\\r\\n(界界) z\\r\\nend'",
    ]);
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    assert!(viewer.offer(Input::Resize(10, 8)));
    assert!(viewer.offer(Input::Text(vec![b'\n'])));
    close_at_the_end(&viewer);
    drive(cmd, viewer.input.clone(), latest.clone(), socket).unwrap();
    let mut view = Viewport {
        frame: latest.lock().unwrap().take().unwrap(),
        ..Default::default()
    };
    let top = (view.frame.rows.iter())
        .position(|row| row.text.starts_with("x a/"))
        .unwrap();
    let mut word = |y, x| {
        view.select_word((top + y, x));
        view.text().unwrap()
    };
    let path = "a/b-c.d_e/f~g+h/i";
    for (y, x) in [(0, 2), (0, 9), (1, 0), (1, 8)] {
        assert_eq!(word(y, x), path, "at {y}, {x}");
    }
    assert_eq!(word(0, 0), "x");
    // A blank is selected alone, and copies as nothing.
    assert_eq!(word(0, 1), "");
    // Either half of a wide character finds its word; brackets are apart.
    assert_eq!(word(3, 1), "界界");
    assert_eq!(word(3, 4), "界界");
    assert_eq!(word(3, 0), "(");
    for y in 0..3 {
        view.select_line(top + y);
        assert_eq!(view.text().unwrap().trim_end(), format!("x {path} j"));
    }
    view.select_line(top + 4);
    assert_eq!(view.text().unwrap().trim_end(), "end");
}

#[test]
fn an_empty_paste_keeps_the_keys_typed_after_it() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    assert!(viewer.offer(Input::Paste(Vec::new())));
    assert!(viewer.offer(Input::Text(b"after".to_vec())));
    assert!(viewer.update(|q| q.finish_paste(Some(Vec::new()))));
    let mut queue = viewer.input.lock().unwrap();
    assert!(matches!(queue.pop(&mut worker).unwrap(), Some(Input::Text(v)) if v == b"after"));
    assert!(!queue.paused);
}
#[test]
fn selection_joins_only_soft_wraps_and_does_not_follow_replaced_rows() {
    use kajo_client_core::view::Run;
    let row = |s: &str, flags| {
        Arc::new(PaintedRow {
            text: s.into(),
            widths: "000".into(),
            runs: vec![Run {
                x: 0,
                text: s.into(),
                span: None,
                flags,
                fg: None,
                bg: None,
            }],
        })
    };
    let mut frame = Frame::default();
    frame.meta[0] = 3;
    frame.meta[1] = 4;
    frame.rows = vec![
        row("abc", 0x8000),
        row("def", 0),
        row("ghi", 0),
        row("jkl", 0),
    ];
    let mut view = Viewport {
        frame: frame.clone(),
        selection: Some(((0, 1), (2, 0))),
        ..Default::default()
    };
    assert_eq!(view.text().as_deref(), Some("bcdef\ng"));
    assert_eq!(view.hit(400., -3., 10., 20.), Some((0, 2)));
    frame.meta[2] = 1;
    frame.rows[3] = row("zzz", 0);
    view.accept(frame.clone());
    assert_eq!(view.text().as_deref(), Some("bcdef\ng"));
    frame.rows[1] = row("new", 0);
    view.accept(frame.clone());
    assert!(view.text().is_none());
    frame.rows[0] = row("abc", 32);
    view.accept(frame.clone());
    view.selection = Some(((0, 0), (0, 2)));
    assert_eq!(
        view.text().as_deref(),
        Some(""),
        "replace stale clipboard contents"
    );
    // Same visible runs, but a former word gap now holds a wrap spacer.
    frame.rows[0] = row("ab", 0x8000);
    view.accept(frame.clone());
    view.selection = Some(((0, 0), (1, 2)));
    assert_eq!(view.text().as_deref(), Some("ab new"));
    frame.rows[0] = row("ab", 0x8000);
    Arc::get_mut(&mut frame.rows[0]).unwrap().widths = "003".into();
    view.accept(frame);
    assert!(view.text().is_none());
}

#[test]
fn backgrounds_keep_cell_widths_and_selection_without_filling_each_space() {
    use kajo_client_core::view::Run;
    let red = [200, 30, 40];
    let blue = [30, 40, 200];
    let run = |x, text: &str, span, flags| Run {
        x,
        text: text.into(),
        span,
        flags,
        fg: Some(blue),
        bg: Some(red),
    };
    let row = PaintedRow {
        text: String::new(),
        widths: String::new(),
        runs: vec![
            run(0, "é   ", None, 0),
            run(5, "e\u{301}", Some(1), 16 | 32),
            run(6, "界", Some(2), 0),
            run(9, " ".repeat(80).as_str(), None, 0),
        ],
    };
    let mut pixels = [GROUND; 90];
    let mut fills = 0;
    // Start on the continuation and end inside the long run, across a gap.
    backgrounds(&Look::default(), &row, 7..10, |columns, color| {
        pixels[columns].fill(color);
        fills += 1;
    });
    let selected = [0x17, 0x46, 0x9e];
    assert_eq!(&pixels[..6], &[red, red, red, red, GROUND, blue]);
    assert_eq!(&pixels[6..10], &[selected; 4]);
    assert_eq!(&pixels[10..89], &[red; 79]);
    assert_eq!(pixels[89], GROUND);
    assert!(
        fills <= 5,
        "expected at most one fill per run plus selection"
    );
}

// Kajo Ink, as in rust/theme.rs. This prototype has no theme setting yet.
/// The colors of a pane, as red, green and blue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub ground: [u8; 3],
    pub text: [u8; 3],
    pub cursor: [u8; 3],
    /// A letter under a block cursor.
    pub cursor_text: [u8; 3],
    pub selected: [u8; 3],
    pub ansi: [[u8; 3]; 16],
    /// The cursor, unless a program asks for another.
    pub shape: Shape,
}

/// Kajo Ink, which every host draws in.
impl Default for Look {
    fn default() -> Self {
        Self {
            ground: [0x19, 0x18, 0x16],
            text: [0xf2, 0xe8, 0xd5],
            cursor: [0xe8, 0x3b, 0x18],
            cursor_text: [0x19, 0x18, 0x16],
            selected: [0x17, 0x46, 0x9e],
            ansi: KAJO_ANSI.map(rgb),
            shape: Shape::Block,
        }
    }
}

#[cfg(test)]
const GROUND: [u8; 3] = [0x19, 0x18, 0x16];
#[cfg(test)]
const TEXT: [u8; 3] = [0xf2, 0xe8, 0xd5];
#[cfg(test)]
const CURSOR: [u8; 3] = [0xe8, 0x3b, 0x18];
#[cfg(test)]
const SELECTED: [u8; 3] = [0x17, 0x46, 0x9e];

fn rgb(color: u32) -> [u8; 3] {
    let [_, r, g, b] = color.to_be_bytes();
    [r, g, b]
}

impl Look {
    /// Frames carry colors, not their numbers, and the sixteen are always Kajo
    /// Ink's. Find the number again. A program that asks for exactly one of
    /// these in true color gets the theme's too.
    fn themed(&self, color: [u8; 3]) -> [u8; 3] {
        let known = KAJO_ANSI.iter().position(|&ink| rgb(ink) == color);
        known.map_or(color, |number| self.ansi[number])
    }

    /// The colors of a run's letters and of the ground behind them.
    fn colors(&self, run: &kajo_client_core::view::Run) -> ([u8; 3], [u8; 3]) {
        let mut fg = run.fg.map_or(self.text, |color| self.themed(color));
        let mut bg = run.bg.map_or(self.ground, |color| self.themed(color));
        if run.flags & INVERSE != 0 {
            (fg, bg) = (bg, fg);
        }
        if run.flags & FAINT != 0 {
            // The same share of the background as the Mac painter.
            fg = std::array::from_fn(|i| {
                (f64::from(fg[i]) * 0.55 + f64::from(bg[i]) * 0.45).round() as u8
            });
        }
        (fg, bg)
    }
}

// Style bits of `Run::flags`. The engine reports blink; it is painted steady.
const BOLD: u16 = 1;
const ITALIC: u16 = 1 << 1;
const FAINT: u16 = 1 << 2;
const INVERSE: u16 = 1 << 4;
const INVISIBLE: u16 = 1 << 5;
const STRIKE: u16 = 1 << 6;
const OVERLINE: u16 = 1 << 7;
const UNDERLINE: u16 = 7 << 8;
const SINGLE: u16 = 1 << 8;
const LINES: u16 = STRIKE | OVERLINE | UNDERLINE;

// Paint the row in layers: run backgrounds, selection (including gaps),
// then individually clipped glyphs. The whole surface already has the ground.
fn backgrounds(
    look: &Look,
    row: &PaintedRow,
    mut selected: std::ops::Range<usize>,
    mut fill: impl FnMut(std::ops::Range<usize>, [u8; 3]),
) {
    for run in &row.runs {
        let bg = look.colors(run).1;
        if bg == look.ground && run.span.is_none() {
            continue;
        }
        let start = usize::from(run.x);
        let width = run
            .span
            .map(usize::from)
            .unwrap_or_else(|| run.text.chars().count());
        let end = start + width;
        if bg != look.ground {
            fill(start..end, bg);
        }
        // A span is one indivisible glyph, even when only its tail is selected.
        if run.span.is_some() && start < selected.end && end > selected.start {
            selected.start = selected.start.min(start);
            selected.end = selected.end.max(end);
        }
    }
    if !selected.is_empty() {
        fill(selected, look.selected);
    }
}

fn draw(area: &gtk::DrawingArea, cr: &gtk::cairo::Context, view: &Viewport, w: f64, h: f64) {
    draw_while(area, cr, view, w, h, || true, |_, _, _, _| false);
}

/// One laid-out unit. Laying out text costs far more than showing it, and
/// a full screen repeats the same few letters thousands of times.
struct Shaped {
    layout: pango::Layout,
    shift: f64,
    baseline: f64,
    /// The ink's left, top, right and bottom, rounded outwards.
    ink: [f64; 4],
    /// Set when the unit is one glyph, which can be shown with its neighbours.
    single: Option<(pango::Font, pango::GlyphInfo)>,
}

/// Neighbouring glyphs in one font and color, waiting for one call.
#[derive(Default)]
struct Line {
    font: Option<pango::Font>,
    fg: [u8; 3],
    /// Left edge of the first cell, and the baseline.
    start: (f64, f64),
    /// Left edge of the last glyph's cell.
    last: f64,
    glyphs: Vec<pango::GlyphInfo>,
}

/// Places glyphs and lines on the host's cell grid. Local font metrics
/// decide the shape inside a cell, never which column comes next.
struct Pen<'a> {
    cr: &'a gtk::cairo::Context,
    /// Regular, bold, italic, bold italic: indexed by the two lowest flags.
    layouts: [pango::Layout; 4],
    /// Units already laid out for this draw, by the same index as `layouts`.
    shaped: [RefCell<HashMap<Box<str>, Shaped>>; 4],
    line: RefCell<Line>,
    cell: (f64, f64),
    baseline: i32,
    /// Top edges of the underline and strikethrough, and their thickness.
    under: f64,
    strike: f64,
    thin: f64,
}

impl<'a> Pen<'a> {
    fn new(
        area: &gtk::DrawingArea,
        cr: &'a gtk::cairo::Context,
        face: &Face,
        cell: (f64, f64),
    ) -> Self {
        let height = if face.height > 0. {
            face.height
        } else {
            cell.1
        };
        let lead = ((cell.1 - height) / 2.).floor().max(0.);
        let mut font = face.font.clone();
        let metrics = area.pango_context().metrics(Some(&font), None);
        let layouts = [0, BOLD, ITALIC, BOLD | ITALIC].map(|style| {
            font.set_weight(if style & BOLD != 0 {
                pango::Weight::Bold
            } else {
                pango::Weight::Normal
            });
            font.set_style(if style & ITALIC != 0 {
                pango::Style::Italic
            } else {
                pango::Style::Normal
            });
            let layout = area.create_pango_layout(None);
            layout.set_font_description(Some(&font));
            layout.set_auto_dir(false);
            layout
        });
        layouts[0].set_text("M");
        let baseline = layouts[0].baseline() + lead as i32 * pango::SCALE;
        let px = |units: i32| f64::from(units) / f64::from(pango::SCALE);
        let thin = px(metrics.underline_thickness()).round().max(1.);
        let line = |position: i32| px(baseline - position).round().clamp(0., cell.1 - thin);
        Self {
            cr,
            layouts,
            shaped: Default::default(),
            line: Default::default(),
            cell,
            baseline,
            under: line(metrics.underline_position()),
            strike: line(metrics.strikethrough_position()),
            thin,
        }
    }

    fn color(&self, [r, g, b]: [u8; 3]) {
        self.cr
            .set_source_rgb(r as f64 / 255., g as f64 / 255., b as f64 / 255.);
    }

    /// The cells `columns` of row `y` as x, y, width and height.
    fn rect(&self, columns: &std::ops::Range<usize>, y: usize) -> (f64, f64, f64, f64) {
        let (w, h) = self.cell;
        (
            columns.start as f64 * w,
            y as f64 * h,
            columns.len() as f64 * w,
            h,
        )
    }

    fn fill(&self, columns: &std::ops::Range<usize>, y: usize, color: [u8; 3]) {
        let (x, y, w, h) = self.rect(columns, y);
        self.color(color);
        self.cr.rectangle(x, y, w, h);
        let _ = self.cr.fill();
    }

    fn glyph(
        &self,
        flags: u16,
        columns: std::ops::Range<usize>,
        y: usize,
        text: &str,
        fg: [u8; 3],
    ) {
        use glib::translate::ToGlibPtr;
        if text.starts_with(boxes::KNOWN) {
            self.color(fg);
            if boxes::draw(self.cr, text, self.rect(&columns, y)) {
                return;
            }
        }
        let style = usize::from(flags & (BOLD | ITALIC));
        let mut shaped = self.shaped[style].borrow_mut();
        if !shaped.contains_key(text) {
            shaped.insert(text.into(), self.shape(&self.layouts[style], text));
        }
        let unit = &shaped[text];
        let (x, y, w, h) = self.rect(&columns, y);
        if let Some((font, glyph)) = &unit.single
            && unit.ink[0] >= 0.
            && unit.ink[1] >= 0.
            && unit.ink[2] <= w
            && unit.ink[3] <= h
        {
            let mut line = self.line.borrow_mut();
            if line.fg != fg || line.font.as_ref() != Some(font) {
                self.show(&mut line);
            }
            let gap = x - line.last;
            if let Some(last) = line.glyphs.last_mut() {
                // The grid decides where the next glyph starts.
                let width = gap * f64::from(pango::SCALE);
                last.geometry_mut().set_width(width as i32);
            } else {
                line.font = Some(font.clone());
                line.fg = fg;
                line.start = (x, y + unit.shift + unit.baseline);
            }
            line.last = x;
            line.glyphs.push(*glyph);
            return;
        }
        let _ = self.cr.save();
        self.cr.rectangle(x, y, w, h);
        self.cr.clip();
        self.color(fg);
        self.cr.move_to(x, y + unit.shift);
        // SAFETY: GTK owns the context for this draw and the layout
        // stays live on the same thread for this synchronous call.
        unsafe { pango_cairo_show_layout(self.cr.to_raw_none(), unit.layout.to_glib_none().0) };
        let _ = self.cr.restore();
    }

    fn shape(&self, style: &pango::Layout, text: &str) -> Shaped {
        let px = |units: i32| f64::from(units) / f64::from(pango::SCALE);
        let layout = style.copy();
        layout.set_text(text);
        // Styles and fallback fonts can have another ascent. Lines are
        // placed on the regular baseline, so glyphs must sit there too.
        let shift = px(self.baseline - layout.baseline()).round();
        let ink = layout.pixel_extents().0;
        let (left, top) = (f64::from(ink.x()), f64::from(ink.y()) + shift);
        let single = match layout.line_readonly(0).map(|line| line.runs()).as_deref() {
            Some([run]) if layout.line_count() == 1 => match run.glyph_string().glyph_info() {
                [glyph] => Some((run.item().analysis().font(), *glyph)),
                _ => None,
            },
            _ => None,
        };
        Shaped {
            shift,
            baseline: px(layout.baseline()),
            ink: [
                left,
                top,
                left + f64::from(ink.width()),
                top + f64::from(ink.height()),
            ],
            single,
            layout,
        }
    }

    /// Draws the glyphs that are waiting in `line`.
    fn show(&self, line: &mut Line) {
        use glib::translate::{ToGlibPtr, ToGlibPtrMut};
        let Some(font) = line.font.take().filter(|_| !line.glyphs.is_empty()) else {
            return;
        };
        let mut glyphs = pango::GlyphString::new();
        glyphs.set_size(line.glyphs.len() as i32);
        glyphs.glyph_info_mut().copy_from_slice(&line.glyphs);
        line.glyphs.clear();
        self.color(line.fg);
        self.cr.move_to(line.start.0, line.start.1);
        // SAFETY: as for the layout above. The call only reads the glyphs.
        unsafe {
            pango_cairo_show_glyph_string(
                self.cr.to_raw_none(),
                font.to_glib_none().0,
                glyphs.to_glib_none_mut().0,
            );
        }
        self.cr.new_path();
    }

    /// Glyphs may wait to be drawn together. Call this before drawing over them.
    fn flush(&self) {
        self.show(&mut self.line.borrow_mut());
    }

    /// Underline, strikethrough and overline across `columns`, blanks included.
    fn lines(&self, flags: u16, columns: std::ops::Range<usize>, y: usize, fg: [u8; 3]) {
        if flags & LINES == 0 || columns.is_empty() {
            return;
        }
        let (cr, thin, cell) = (self.cr, self.thin, self.cell.0);
        let (left, top, width, height) = self.rect(&columns, y);
        let _ = cr.save();
        cr.rectangle(left, top, width, height);
        cr.clip();
        self.color(fg);
        let line = |at: f64| {
            cr.rectangle(left, top + at, width, thin);
            let _ = cr.fill();
        };
        match (flags & UNDERLINE) >> 8 {
            1 => line(self.under),
            2 => {
                let low = (self.under + thin).min(height - thin);
                line(low);
                line(low - 2. * thin);
            }
            3 => {
                // One wave per cell, so neighbouring runs join.
                let middle = top + (self.under + thin / 2.).min(height - 1.5 * thin);
                cr.set_line_width(thin);
                cr.move_to(left, middle);
                for column in 0..columns.len() {
                    let x = left + column as f64 * cell;
                    let (half, swing) = (cell / 2., 2. * thin);
                    for (from, swing) in [(x, -swing), (x + half, swing)] {
                        cr.curve_to(
                            from + half / 3.,
                            middle + swing,
                            from + 2. * half / 3.,
                            middle + swing,
                            from + half,
                            middle,
                        );
                    }
                }
                let _ = cr.stroke();
            }
            4 | 5 => {
                let (dash, gap) = if (flags & UNDERLINE) >> 8 == 4 {
                    (thin, thin)
                } else {
                    (cell / 2., cell / 4.)
                };
                cr.set_line_width(thin);
                cr.set_dash(&[dash, gap], 0.);
                cr.move_to(left, top + self.under + thin / 2.);
                cr.rel_line_to(width, 0.);
                let _ = cr.stroke();
            }
            _ => (),
        }
        if flags & STRIKE != 0 {
            line(self.strike);
        }
        if flags & OVERLINE != 0 {
            line(0.);
        }
        let _ = cr.restore();
    }

    fn cursor(&self, view: &Viewport) {
        let meta = &view.frame.meta;
        if meta[5] != 1 || view.off {
            return;
        }
        let (at, y) = (usize::from(meta[2]), usize::from(meta[3]));
        let mut under = (0, at..at + 1, String::new());
        if let Some(row) = view.frame.rows.get(y) {
            row.visit_units(|run, x, n, text| {
                if (x..x + n).contains(&at) {
                    under = (run.flags, x..x + n, text.to_owned());
                }
            });
        }
        let (flags, columns, text) = under;
        let look = &view.look;
        let shape = view.frame.shape.unwrap_or(look.shape);
        if shape != Shape::Block {
            let (x, y, w, h) = self.rect(&columns, y);
            // Thick enough to find, and thicker in a large font.
            let line = (h / 12.).round().max(1.);
            self.color(look.cursor);
            match shape {
                Shape::Bar => self.cr.rectangle(x, y, line, h),
                _ => self.cr.rectangle(x, y + h - line, w, line),
            }
            let _ = self.cr.fill();
            return;
        }
        if view.hollow {
            let (x, y, w, h) = self.rect(&columns, y);
            self.color(look.cursor);
            self.cr.set_line_width(1.);
            self.cr.rectangle(x + 0.5, y + 0.5, w - 1., h - 1.);
            let _ = self.cr.stroke();
            return;
        }
        self.fill(&columns, y, look.cursor);
        // A full block in the ground colour would hide the cursor.
        if flags & INVISIBLE == 0 && text != "█" {
            self.glyph(flags, columns.clone(), y, &text, look.cursor_text);
            self.flush();
            self.lines(flags, columns, y, look.cursor_text);
        }
    }
}

fn draw_while(
    area: &gtk::DrawingArea,
    cr: &gtk::cairo::Context,
    view: &Viewport,
    w: f64,
    h: f64,
    ready: impl Fn() -> bool,
    mut defer: impl FnMut(&kajo_client_core::view::Run, usize, usize, &str) -> bool,
) -> bool {
    let pen = Pen::new(area, cr, &view.face, (w, h));
    let look = &view.look;
    pen.color(look.ground);
    let _ = cr.paint();
    if view.frame.part > 0 {
        // Whole rows end here too, so the space below them stays empty.
        let (columns, rows) = (view.frame.meta[0], view.frame.meta[1]);
        cr.rectangle(0., 0., w * f64::from(columns), h * f64::from(rows));
        cr.clip();
        cr.translate(0., -view.shift(h));
    }
    for (y, row) in view.frame.rows.iter().enumerate() {
        if !ready() {
            return false;
        }
        let selected = view.columns(y);
        backgrounds(look, row, selected.clone(), |columns, bg| {
            pen.fill(&columns, y, bg)
        });
        row.visit_units(|run, x, n, s| {
            if run.flags & INVISIBLE != 0 || s == " " || (n == 1 && defer(run, x, y, s)) {
                return;
            }
            let fg = if x < selected.end && x + n > selected.start {
                look.text
            } else {
                look.colors(run).0
            };
            pen.glyph(run.flags, x..x + n, y, s, fg);
        });
        // Lines go over the letters.
        pen.flush();
        for run in &row.runs {
            if run.flags & INVISIBLE != 0 || run.flags & LINES == 0 {
                continue;
            }
            let start = usize::from(run.x);
            let end = start
                + run
                    .span
                    .map_or_else(|| run.text.chars().count(), usize::from);
            // Draw the selected part in the selection's text colour.
            let (from, to) = (
                selected.start.clamp(start, end),
                selected.end.clamp(start, end),
            );
            let fg = look.colors(run).0;
            if from < to {
                pen.lines(run.flags, start..from, y, fg);
                pen.lines(run.flags, from..to, y, look.text);
                pen.lines(run.flags, to..end, y, fg);
            } else {
                pen.lines(run.flags, start..end, y, fg);
            }
        }
        pen.lines(SINGLE, view.leads(y), y, look.text);
    }
    pen.cursor(view);
    true
}

/// Real Pango glyphs, read back from an image. Fonts differ between
/// machines, so compare cells with each other, not with stored pictures.
#[cfg(test)]
fn check_styles(area: &gtk::DrawingArea) {
    use gtk::cairo::{Context, Format, ImageSurface};
    use kajo_client_core::view::Run;
    const W: usize = 12;
    const H: usize = 24;
    let run = |x, text: &str, span, flags| Run {
        x,
        text: text.into(),
        span,
        flags,
        fg: None,
        bg: None,
    };
    let paint = |runs: Vec<Run>, cursor: Option<u16>, change: &dyn Fn(&mut Viewport)| {
        let mut view = Viewport::default();
        view.frame.meta[..2].copy_from_slice(&[8, 1]);
        if let Some(x) = cursor {
            (view.frame.meta[2], view.frame.meta[5]) = (x, 1);
        }
        view.frame.rows.push(Arc::new(PaintedRow {
            text: String::new(),
            widths: "0".repeat(8),
            runs,
        }));
        change(&mut view);
        let mut image = ImageSurface::create(Format::Rgb24, 8 * W as i32, H as i32).unwrap();
        let cr = Context::new(&image).unwrap();
        draw(area, &cr, &view, W as f64, H as f64);
        drop(cr);
        let stride = image.stride() as usize;
        let data = image.data().unwrap();
        // Cells of rows of RGB, left to right.
        (0..8)
            .map(|cell| {
                (0..H)
                    .flat_map(|y| (0..W).map(move |x| y * stride + (cell * W + x) * 4))
                    .map(|at| {
                        let pixel = u32::from_ne_bytes(data[at..at + 4].try_into().unwrap());
                        let [_, r, g, b] = pixel.to_be_bytes();
                        [r, g, b]
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let plain = |_: &mut Viewport| ();
    let ink = |cell: &[[u8; 3]]| cell.iter().filter(|&&p| p != GROUND).count();
    let has = |cell: &[[u8; 3]], color| cell.contains(&color);

    let cells = paint(
        [0, BOLD, ITALIC, FAINT, INVERSE, INVISIBLE | LINES]
            .into_iter()
            .enumerate()
            .map(|(x, flags)| run(x as u16, "H", None, flags))
            .collect(),
        None,
        &plain,
    );
    let light = |cell: &[[u8; 3]]| cell.iter().map(|p| u32::from(p[0])).sum::<u32>();
    assert!(light(&cells[1]) > light(&cells[0]), "bold is heavier");
    assert_ne!(cells[2], cells[0], "italic is slanted");
    assert!(ink(&cells[3]) > 0 && light(&cells[3]) < light(&cells[0]));
    assert_eq!(cells[4][0], TEXT, "inverse swaps the ground");
    assert_eq!(ink(&cells[5]), 0, "concealed text shows nothing");

    // Blank cells show lines alone. Each kind has its own shape.
    let lines = paint(
        [1 << 8, 2 << 8, 3 << 8, 4 << 8, 5 << 8, STRIKE, OVERLINE, 0]
            .into_iter()
            .enumerate()
            .map(|(x, flags)| run(x as u16, " ", None, flags))
            .collect(),
        None,
        &plain,
    );
    for (i, a) in lines[..7].iter().enumerate() {
        assert!(ink(a) > 0, "line {i} is missing");
        for (j, b) in lines.iter().enumerate().skip(i + 1) {
            assert_ne!(a, b, "lines {i} and {j} look the same");
        }
    }
    let first = |cell: &[[u8; 3]]| cell.iter().position(|&p| p != GROUND).unwrap() / W;
    assert_eq!(first(&lines[6]), 0, "overline is at the top");
    assert!(first(&lines[5]) < first(&lines[0]), "strike is above");
    let half = |cell: &[[u8; 3]]| ink(&cell[..H / 2 * W]);
    assert_eq!(half(&lines[0]), 0, "underline stays low");
    assert_eq!(ink(&lines[7]), 0);

    // A selected blank keeps its line, in the selection's colours.
    let picked = paint(vec![run(0, "   ", None, 1 << 8)], None, &|view| {
        view.selection = Some(((0, 1), (0, 1)));
    });
    assert_eq!(picked[0], picked[2]);
    assert!(has(&picked[1], SELECTED) && has(&picked[1], TEXT));
    assert!(!has(&picked[1], GROUND));

    let block = paint(vec![run(0, "HH", None, 0)], Some(1), &plain);
    assert_eq!(block[0], cells[0], "the cursor changed its neighbour");
    assert_eq!(block[1][0], CURSOR);
    assert!(has(&block[1], GROUND), "the letter shows on the cursor");
    assert!(!has(&block[1], TEXT));
    for (text, flags) in [("H", INVISIBLE), ("█", 0)] {
        let cells = paint(vec![run(0, text, None, flags)], Some(0), &plain);
        assert!(cells[0].iter().all(|&p| p == CURSOR), "{text} {flags}");
    }
    let empty = paint(vec![], Some(7), &plain);
    assert!(empty[7].iter().all(|&p| p == CURSOR), "past the last run");
    // Either half of a wide character is the whole character.
    for x in [2, 3] {
        let wide = paint(vec![run(2, "界", Some(2), 0)], Some(x), &plain);
        assert!(wide[2][0] == CURSOR && wide[3][W - 1] == CURSOR);
        assert_eq!(ink(&wide[1]) + ink(&wide[4]), 0);
    }
    let off = paint(vec![run(0, "H", None, 0)], Some(0), &|v| v.off = true);
    assert!(!has(&off[0], CURSOR), "a cursor that blinks is still there");
    assert!(has(&off[0], TEXT), "the letter went with the cursor");
    let hollow = paint(vec![run(0, "H", None, 0)], Some(0), &|v| v.hollow = true);
    assert_eq!(hollow[0][0], CURSOR);
    assert_eq!(hollow[0][W + 1], GROUND, "the outline is not filled");
    assert!(has(&hollow[0], TEXT), "the letter keeps its colour");

    // Spaced rows centre the letters, and lines still meet the next row.
    let mut face = Face::default();
    face.measure(area, 1.);
    let lead = ((H as f64 - face.height) / 2.).floor() as usize;
    assert!(lead > 0, "the font leaves no room to test with");
    let spaced = |text: &str| {
        let runs = || vec![run(0, text, None, 0)];
        let tall = paint(runs(), None, &|view| view.face = face.clone());
        (tall[0].clone(), paint(runs(), None, &plain)[0].clone())
    };
    let (tall, normal) = spaced("H");
    assert_eq!(tall[lead * W..], normal[..(H - lead) * W]);
    assert_eq!(ink(&tall[..lead * W]), 0);
    // No row of the line is missing, however tall the cell is.
    let (tall, normal) = spaced("│");
    for cell in [tall, normal] {
        assert!(cell.chunks(W).all(|row| has(row, TEXT)));
    }

    // A theme replaces every color of the pane, but not a program's own.
    let red = rgb(KAJO_ANSI[1]);
    let own = [1, 2, 3];
    let mut look = Look {
        ground: [250, 250, 250],
        text: [10, 10, 10],
        cursor: [0, 0, 200],
        cursor_text: [200, 200, 0],
        selected: [0, 200, 0],
        shape: Shape::Block,
        ansi: Default::default(),
    };
    look.ansi[1] = [120, 0, 0];
    let filled = |x, bg| Run {
        bg: Some(bg),
        ..run(x, " ", None, 0)
    };
    let runs = vec![
        run(0, "H", None, 0),
        filled(1, red),
        filled(2, own),
        run(3, "H", None, 0),
        run(4, "H", None, 0),
        run(5, "H", None, INVERSE),
    ];
    let themed = paint(runs, Some(3), &|view| {
        view.look = look.clone();
        view.selection = Some(((0, 4), (0, 4)));
    });
    assert!(themed[0][0] == look.ground && has(&themed[0], look.text));
    assert!(themed[1].iter().all(|&p| p == look.ansi[1]));
    assert!(themed[2].iter().all(|&p| p == own));
    assert!(themed[3][0] == look.cursor && has(&themed[3], look.cursor_text));
    assert!(themed[4][0] == look.selected && has(&themed[4], look.text));
    assert_eq!(themed[5][0], look.text);
    assert!(themed[7].iter().all(|&p| p == look.ground));

    // A bar and an underline leave the letter alone, with or without the keyboard.
    for hollow in [false, true] {
        let shape = |shape| {
            let runs = vec![run(0, "H", None, 0)];
            paint(runs, Some(0), &|view| {
                (view.look.shape, view.hollow) = (shape, hollow);
            })
        };
        let (bar, line) = (shape(Shape::Bar), shape(Shape::Underline));
        assert!((0..H).all(|y| bar[0][y * W] == CURSOR && bar[0][y * W + W - 1] != CURSOR));
        assert!(line[0][(H - 1) * W..].iter().all(|&p| p == CURSOR));
        assert!(line[0][..H / 2 * W].iter().all(|&p| p != CURSOR));
        assert!(has(&bar[0], TEXT) && has(&line[0], TEXT));
    }

    // What a program asks for wins, also a block over a chosen bar.
    let asked = |shape, chosen| {
        let runs = vec![run(0, "H", None, 0)];
        paint(runs, Some(0), &|view| {
            (view.frame.shape, view.look.shape) = (shape, chosen);
        })
    };
    let (block, bar) = (Shape::Block, Shape::Bar);
    assert!(asked(Some(bar), block) == asked(None, bar));
    assert!(asked(Some(block), bar) == asked(None, block));
    assert!(asked(None, bar) != asked(None, block));

    // Neighbours are drawn together. Each must look as it does alone, also
    // across gaps, colours and glyphs that leave their cell.
    for style in [0, BOLD, ITALIC, BOLD | ITALIC] {
        let text: Vec<char> = ('!'..='~').chain("界éß→─█gÅ|".chars()).collect();
        for letters in text.chunks(8) {
            let runs: Vec<_> = letters
                .iter()
                .enumerate()
                .map(|(x, c)| Run {
                    fg: (x % 4 == 3).then_some([90, 160, 10]),
                    ..run(x as u16, &c.to_string(), None, style)
                })
                .collect();
            for step in [1, 2] {
                let some: Vec<_> = runs.iter().step_by(step).cloned().collect();
                let together = paint(some.clone(), None, &plain);
                for one in some {
                    let (x, name) = (usize::from(one.x), one.text.clone());
                    let alone = paint(vec![one], None, &plain);
                    assert!(alone[x] == together[x], "{name} in style {style}");
                }
            }
        }
    }
}

/// Run on an isolated display: xvfb-run -a cargo test --locked
/// --manifest-path Experiments/PersistentTerminal/gtk-pane/Cargo.toml
/// -- --ignored gtk_draws
#[test]
#[ignore = "requires a private GTK display"]
fn gtk_draws_the_final_cut_or_times_out_if_the_window_cannot_draw() {
    gtk::init().unwrap();
    // GTK belongs to one thread, so every private display check starts here.
    let area = gtk::DrawingArea::new();
    check_styles(&area);
    #[cfg(feature = "wayland-preview")]
    preview::check_preview_pixels(&area);
    for mapped in [true, false] {
        let area = gtk::DrawingArea::new();
        let window = gtk::Window::builder()
            .child(&area)
            .default_width(400)
            .default_height(180)
            .build();
        let (viewer, socket) = Viewer::pair().unwrap();
        let latest = Latest::default();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf FINAL"]);
        // Both the last notification and EOF precede the very first GTK dispatch.
        close_at_the_end(&viewer);
        drive(cmd, viewer.input.clone(), latest.clone(), socket).unwrap();
        assert!(shows(&latest, "FINAL"));
        let drawn = Rc::new(Cell::new(false));
        let seen = drawn.clone();
        let main = glib::MainLoop::new(None, false);
        let guard = main.clone();
        let watchdog = glib::timeout_add_local_once(Duration::from_secs(3), move || guard.quit());
        if mapped {
            window.present();
        }
        let start = std::time::Instant::now();
        let quit = main.clone();
        let _watch = watch_frames(
            Rc::new(|_| ()),
            Rc::new(move || quit.quit()),
            &area,
            &Rc::new(viewer),
            latest,
            Rc::default(),
            move |area, cr, cut, _| {
                if let Some(frame) = cut {
                    seen.set(frame.rows.iter().any(|row| row.text.contains("FINAL")));
                    draw(
                        area,
                        cr,
                        &Viewport {
                            frame,
                            ..Default::default()
                        },
                        8.,
                        16.,
                    );
                }
            },
        );
        main.run();
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "GTK did not finish before watchdog"
        );
        watchdog.remove();
        assert_eq!(drawn.get(), mapped, "final frame draw for mapped={mapped}");
        if !mapped {
            assert!(
                elapsed >= Duration::from_millis(200),
                "no grace for a pending frame"
            );
        }
        window.destroy();
    }
    check_two_panes_in_one_window();
}

#[cfg(test)]
fn check_two_panes_in_one_window() {
    let shell = |script: &str| {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        Source::Shell(cmd)
    };
    let pump = |what: &str, until: &dyn Fn() -> bool| {
        let start = std::time::Instant::now();
        while !until() {
            assert!(start.elapsed() < Duration::from_secs(3), "{what}");
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let events = Rc::new(RefCell::new(Vec::new()));
    let open = |name: &'static str, script: &str| {
        let events = events.clone();
        Pane::open(shell(script), Look::default(), move |event| {
            events.borrow_mut().push((name, event))
        })
        .unwrap()
    };
    let window = gtk::Window::new();
    let split = gtk::Paned::new(gtk::Orientation::Horizontal);
    window.set_child(Some(&split));
    window.set_default_size(800, 200);
    let short = open("short", r"printf '\033]2;build\007'; read line; exit 3");
    let long = open("long", "exec sleep 60");
    split.set_start_child(Some(short.widget()));
    split.set_end_child(Some(long.widget()));
    window.present();
    pump("panes never appeared", &|| {
        short.area.is_mapped() && long.area.is_mapped()
    });
    pump("no first grid", &|| long.tx.grid.get() != (0, 0));

    // A new font changes the cells and the grid, and the old one brings both back.
    let (old, grid) = (long.cell(), long.tx.grid.get());
    let big = pango::FontDescription::from_string("Monospace 24");
    long.set_font(&big, 1.);
    let new = long.cell();
    assert!(new.0 > old.0 && new.1 > old.1, "{old:?} {new:?}");
    let (width, height) = (long.area.width(), long.area.height());
    let expected = (
        (width / new.0).max(10) as u16,
        (height / new.1).max(2) as u16,
    );
    assert_eq!(long.tx.grid.get(), expected);
    assert!(expected != grid);
    long.set_font(&big, 1.5);
    assert_eq!(
        long.cell(),
        (new.0, (f64::from(new.1) * 1.5).round() as i32)
    );
    long.set_font(&pango::FontDescription::from_string("Monospace 12"), 1.);
    assert_eq!((long.cell(), long.tx.grid.get()), (old, grid));

    // One shell's exit finishes its own pane, once, and leaves the other running.
    assert!(short.tx.offer(Input::Text(vec![b'\n'])));
    pump("short pane never finished", &|| {
        events.borrow().contains(&("short", Event::Finished))
    });
    assert!(!long.owner.as_ref().unwrap().is_finished());
    let gone = short.area.downgrade();
    split.set_start_child(None::<&gtk::Widget>);
    short.close().unwrap();
    pump("closed pane kept its widgets", &|| gone.upgrade().is_none());

    // Dropping a live pane stops its worker and reports nothing more.
    let mut long = long;
    let worker = long.owner.take().unwrap();
    let gone = long.area.downgrade();
    split.set_end_child(None::<&gtk::Widget>);
    drop(long);
    pump("dropped pane kept its worker", &|| worker.is_finished());
    worker.join().unwrap().unwrap();
    pump("dropped pane kept its widgets", &|| {
        gone.upgrade().is_none()
    });
    let of = |name| {
        let events = events.borrow();
        events
            .iter()
            .filter(|(pane, _)| *pane == name)
            .map(|(_, event)| event.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        of("short")[1..],
        [
            Event::Title("build".into()),
            Event::Exited(Some(3)),
            Event::Finished
        ]
    );
    assert!(matches!(of("short")[0], Event::Started(pid) if pid > 0));
    assert!(matches!(of("long")[..], [Event::Started(_)]));

    // A background tab is never drawn, but its titles and exit still arrive.
    let hidden = open(
        "hidden",
        r"printf '\033]2;one\007'; read a; printf '\033]2;two\007'; read b; kill -9 $$",
    );
    let sent = |event: &Event| of("hidden").contains(event);
    pump("no first title", &|| sent(&Event::Title("one".into())));
    assert!(hidden.tx.offer(Input::Text(vec![b'\n'])));
    pump("no later title", &|| sent(&Event::Title("two".into())));
    assert!(hidden.tx.offer(Input::Text(vec![b'\n'])));
    pump("no exit", &|| sent(&Event::Finished));
    assert!(sent(&Event::Exited(None)), "a signal has no exit code");
    assert!(!hidden.area.is_mapped());
    hidden.close().unwrap();
    window.destroy();
}

#[test]
#[ignore = "requires xvfb-run"]
fn gtk_private_clipboards() {
    // Never write to the developer's display, even on a Wayland desktop.
    if std::env::var_os("KAJO_CLIPBOARD_XVFB_CHILD").is_none() {
        let status = Command::new("xvfb-run")
            .arg("-a")
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "gtk_private_clipboards"])
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env("GDK_BACKEND", "x11")
            .env("GDK_SCALE", "1")
            .env("GTK_IM_MODULE", "gtk-im-context-simple")
            .env("KAJO_CLIPBOARD_XVFB_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(std::env::var("GDK_BACKEND").as_deref(), Ok("x11"));
    gtk::init().unwrap();
    assert_eq!(
        gdk::Display::default().unwrap().type_().name(),
        "GdkX11Display"
    );
    let area = gtk::DrawingArea::new();
    let primary = area.primary_clipboard();
    let regular = area.clipboard();
    let read = |clipboard| {
        let read = clipboard_text(clipboard, HOSTED_PASTE);
        glib::MainContext::default().block_on(async {
            glib::future_with_timeout(Duration::from_secs(3), read)
                .await
                .expect("clipboard timed out")
        })
    };
    regular.set_text("unchanged");
    primary.set_text("界e\u{301}\n👩‍💻");
    assert_eq!(read(primary).unwrap(), "界e\u{301}\n👩‍💻".as_bytes());
    assert_eq!(read(regular.clone()).unwrap(), b"unchanged");
    regular.set_text(&"x".repeat(HOSTED_PASTE));
    assert_eq!(read(regular.clone()).unwrap().len(), HOSTED_PASTE);
    regular.set_text(&"x".repeat(HOSTED_PASTE + 1));
    assert!(read(regular.clone()).is_none());
    check_other_owners(&regular, &read);
    check_late_copies(area.upcast_ref(), &read);
    check_clipboard_controls(area, read);
    check_long_selection(read);
    check_scroll_bar();
    check_links();
    check_blinking();
}

/// The clipboard as another app has it. Only an empty one is nothing to paste.
#[cfg(test)]
fn check_other_owners(
    clipboard: &gdk::Clipboard,
    read: &impl Fn(gdk::Clipboard) -> Option<Vec<u8>>,
) {
    let app = gdk::Display::open(None::<&str>).unwrap();
    let theirs = app.clipboard();
    let changes = Rc::new(Cell::new(0));
    let count = changes.clone();
    let changed = clipboard.connect_changed(move |_| count.set(count.get() + 1));
    // GTK tells of a new owner first and of what it has after that.
    let hear = |kind: Option<&str>| {
        app.sync();
        let start = std::time::Instant::now();
        let there = || {
            let formats = clipboard.formats();
            changes.get() > 0
                && !clipboard.is_local()
                && kind.map_or(is_empty(clipboard), |kind| formats.contain_mime_type(kind))
        };
        while !there() {
            assert!(start.elapsed() < Duration::from_secs(8), "no new owner");
            glib::MainContext::default().iteration(false);
        }
        changes.set(0);
    };
    let bytes = |kind: &str, text: &str| {
        let bytes = glib::Bytes::from_owned(text.to_owned());
        gdk::ContentProvider::for_bytes(kind, &bytes)
    };
    let text = |text: &str| bytes("text/plain;charset=utf-8", text);
    theirs.set_content(Some(&text("theirs"))).unwrap();
    hear(Some("text/plain;charset=utf-8"));
    assert_eq!(read(clipboard.clone()).unwrap(), b"theirs");
    let long = "x".repeat(HOSTED_PASTE + 1);
    theirs.set_content(Some(&text(&long))).unwrap();
    hear(Some("text/plain;charset=utf-8"));
    assert_eq!(read(clipboard.clone()), None, "too long");
    theirs
        .set_content(Some(&bytes("image/png", "no text")))
        .unwrap();
    hear(Some("image/png"));
    assert_eq!(read(clipboard.clone()), None, "a picture");
    theirs.set_content(None::<&gdk::ContentProvider>).unwrap();
    hear(None);
    assert_eq!(read(clipboard.clone()).as_deref(), Some(&[][..]), "empty");
    // There was something, but it is gone by the time we ask for it.
    theirs.set_content(Some(&text("gone"))).unwrap();
    hear(Some("text/plain;charset=utf-8"));
    assert!(!is_empty(clipboard));
    theirs.set_content(None::<&gdk::ContentProvider>).unwrap();
    app.sync();
    assert_eq!(read(clipboard.clone()), None, "gone");
    clipboard.disconnect(changed);
    app.close();
}

/// Answers of the engine come in the order they were asked for in each pane, but other
/// panes and apps put something on the clipboard in between.
#[cfg(test)]
fn check_late_copies(widget: &gtk::Widget, read: &impl Fn(gdk::Clipboard) -> Option<Vec<u8>>) {
    let copies = Copies::of(widget);
    let has = |primary: bool, text: &str| {
        let board = if primary {
            widget.primary_clipboard()
        } else {
            widget.clipboard()
        };
        assert_eq!(read(board).unwrap(), text.as_bytes());
    };
    for primary in [false, true] {
        // Two asked for by one pane, and both late.
        let (first, second) = (copies.ask(), copies.ask());
        copies.put(widget, primary, first, "first");
        has(primary, "first");
        copies.put(widget, primary, second, "second");
        has(primary, "second");
        // Another pane had its text at once.
        let late = copies.ask();
        copies.put(widget, primary, copies.ask(), "at once");
        copies.put(widget, primary, late, "late");
        has(primary, "at once");
        // It is not on the other one, so that still gets its own.
        copies.put(widget, !primary, late, "other");
        has(!primary, "other");
        // Somebody else put something there.
        let late = copies.ask();
        if primary {
            widget.primary_clipboard().set_text("theirs");
        } else {
            widget.clipboard().set_text("theirs");
        }
        copies.put(widget, primary, late, "late");
        has(primary, "theirs");
        copies.put(widget, primary, copies.ask(), "after it");
        has(primary, "after it");
    }
}

/// Hold the button above a pane until earlier output has scrolled into view, let go
/// inside, and copy.
#[cfg(test)]
fn check_long_selection(read: impl Fn(gdk::Clipboard) -> Option<Vec<u8>>) {
    let mut cmd = Command::new("/bin/sh");
    let script = r"stty -echo; seq 1001 1300; printf 'key \033[8msecret\033[m\nREADY'; read a; seq 2001 2300; printf THERE; read a; printf '\033[?1000h'";
    cmd.args(["-c", script]);
    let pane = Pane::open(Source::Shell(cmd), Look::default(), |_| ()).unwrap();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    // Room above the pane for the pointer.
    let head = gtk::Label::new(None);
    head.set_size_request(-1, 60);
    content.append(&head);
    pane.widget().set_vexpand(true);
    content.append(pane.widget());
    let window = gtk::Window::builder()
        .title("KajoLongSelection")
        .decorated(false)
        .default_width(400)
        .default_height(300)
        .child(&content)
        .build();
    window.present();
    let pump = |what: &str, until: &dyn Fn() -> bool| {
        let start = std::time::Instant::now();
        while !until() {
            assert!(start.elapsed() < Duration::from_secs(8), "{what}");
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let pointer = |args: &str| {
        let status = Command::new("xdotool")
            .args(args.split_ascii_whitespace())
            .status();
        assert!(status.unwrap().success());
    };
    let number = |y: usize| {
        let view = pane.visible.borrow();
        let row = view.frame.rows.get(y);
        row.and_then(|row| row.text.trim().parse::<usize>().ok())
            .unwrap_or(0)
    };
    let ready = |view: &Viewport| view.frame.rows.iter().any(|r| r.text.contains("READY"));
    pump("no output", &|| ready(&pane.visible.borrow()));
    pump("no rows", &|| {
        let meta = pane.visible.borrow().frame.meta;
        number(2) > 1200 && pane.area.is_mapped() && (meta[0], meta[1]) == pane.tx.grid.get()
    });
    gdk::Display::default().unwrap().sync();
    let last = number(2);
    let h = pane.cell().1;
    // Behind the last digit of the third row.
    let (x, y) = (pane.cell().0 * 7 / 2, 60 + h * 5 / 2);
    pointer(&format!(
        "search --onlyvisible --name ^KajoLongSelection$ windowfocus mousemove --window %1 {x} {y} mousedown 1"
    ));
    pump("no press", &|| pane.visible.borrow().held);
    pointer("search --onlyvisible --name ^KajoLongSelection$ mousemove --window %1 2 20");
    // The pointer does not move again. The view goes on by itself.
    pump("no scrolling", &|| (1..last - 100).contains(&number(1)));
    let inside = 60 + h * 3 / 2;
    pointer(&format!(
        "search --onlyvisible --name ^KajoLongSelection$ mousemove --window %1 2 {inside}"
    ));
    pump("still scrolling", &|| !pane.tx.pulling.get());
    pane.area.primary_clipboard().set_text("old");
    let old = pane.area.primary_clipboard().content();
    pointer("mouseup 1");
    pump("nothing copied", &|| {
        pane.area.primary_clipboard().content() != old
    });
    let lines = |from: usize| -> String {
        let lines: Vec<_> = (from..=last).map(|i| i.to_string()).collect();
        lines.join("\n")
    };
    // The view can have stopped between two rows.
    let under = {
        let (w, h) = pane.cell.get();
        let view = pane.visible.borrow();
        view.hit(2., h * 3. / 2., w, h).unwrap()
    };
    let all = lines(number(under.0));
    assert!(all.len() > 500);
    let text = |bytes: Option<Vec<u8>>| String::from_utf8(bytes.unwrap()).unwrap();
    assert_eq!(text(read(pane.area.primary_clipboard())), all);
    // It is still selected after the view moved away, and a program's hidden text is not in it.
    pane.tx.offer(Input::Scroll(i32::MAX));
    pump("not back", &|| ready(&pane.visible.borrow()));
    assert_eq!(pane.selected_text().as_deref(), Some(all.as_str()));
    let old = pane.area.clipboard().content();
    pointer("key ctrl+shift+c");
    pump("no copy", &|| pane.area.clipboard().content() != old);
    assert_eq!(text(read(pane.area.clipboard())), all);
    // The engine has nothing selected any more, so the clipboard keeps its text.
    pane.tx.offer(Input::Mark(1000, Mark::Clear));
    let copy = u32::MAX;
    pane.tx.offer(Input::Copy {
        primary: false,
        copy,
    });
    pane.tx.offer(Input::Mark(1001, Mark::Clear));
    pump("no clear", &|| pane.visible.borrow().frame.marks == 1001);
    assert_eq!(text(read(pane.area.clipboard())), all);
    // A press alone selects nothing, also while output moves the text under it.
    pointer(&format!(
        "search --onlyvisible --name ^KajoLongSelection$ mousemove --window %1 {x} {y} mousedown 1"
    ));
    pump("no press", &|| pane.visible.borrow().held);
    pane.tx.offer(Input::Text("\r".into()));
    let there = |view: &Viewport| view.frame.rows.iter().any(|r| r.text.contains("THERE"));
    pump("no output under it", &|| there(&pane.visible.borrow()));
    pump("no frame after it", &|| {
        let view = pane.visible.borrow();
        view.frame.marks == view.marks
    });
    assert_eq!(pane.selected_text(), None);
    let marks = pane.visible.borrow().marks;
    pointer("mouseup 1");
    pump("still held", &|| !pane.visible.borrow().held);
    assert_eq!(
        pane.visible.borrow().marks,
        marks + 1,
        "the engine still follows the place of a click"
    );
    // What was all in view when it was copied is known out of view too.
    let line = number(1).to_string();
    let old = pane.area.primary_clipboard().content();
    let top = 60 + h * 3 / 2;
    pointer(&format!(
        "search --onlyvisible --name ^KajoLongSelection$ mousemove --window %1 2 {top} mousedown 1"
    ));
    pointer(&format!(
        "search --onlyvisible --name ^KajoLongSelection$ mousemove --window %1 {x} {top}"
    ));
    pump("nothing selected", &|| {
        let view = pane.visible.borrow();
        view.marking && view.frame.marks == view.marks
    });
    pointer("mouseup 1");
    pump("nothing copied", &|| {
        pane.area.primary_clipboard().content() != old
    });
    assert_eq!(pane.selected_text().as_deref(), Some(line.as_str()));
    pane.tx.offer(Input::Scroll(-50 * ROW));
    pump("it is still in view", &|| pane.visible.borrow().beyond);
    assert_eq!(pane.selected_text().as_deref(), Some(line.as_str()));
    pane.tx.offer(Input::Scroll(i32::MAX));
    pump("not back", &|| there(&pane.visible.borrow()));
    // The shell ends. What it left can be scrolled, searched and copied as before.
    pointer("key Return");
    pump("the shell is still there", &|| {
        pane.tx.input.lock().unwrap().over
    });
    assert!(!pane.tx.offer(Input::Key(b'A')), "typed into nothing");
    pump("the program that is gone has the mouse", &|| {
        pane.visible.borrow().frame.meta[9] == 0
    });
    let select = |row: usize| {
        let y = 60 + h * (2 * row as i32 + 1) / 2;
        let line = number(row).to_string();
        let old = pane.area.primary_clipboard().content();
        for step in [
            format!("mousemove --window %1 2 {y} mousedown 1"),
            format!("mousemove --window %1 {x} {y} mouseup 1"),
        ] {
            pointer(&format!(
                "search --onlyvisible --name ^KajoLongSelection$ {step}"
            ));
        }
        pump("nothing copied from a finished shell", &|| {
            pane.area.primary_clipboard().content() != old
        });
        assert_eq!(text(read(pane.area.primary_clipboard())), line);
        assert_eq!(pane.selected_text().as_deref(), Some(line.as_str()));
    };
    [1, 2, 3].into_iter().for_each(select);
    let top = number(1);
    pointer("key shift+Page_Up");
    pump("no page up after the end", &|| number(1) < top);
    // It moves a little further. A click must not come in between.
    pump("the page never rests", &|| {
        let glide = pane.tx.glide.get();
        (glide.rest, glide.speed) == (0., 0.)
    });
    pane.tx.offer(Input::Scroll(-530 * ROW));
    pump("no scrolling after the end", &|| {
        (1001..1100).contains(&number(1))
    });
    select(1);
    let told = Rc::new(Cell::new(false));
    let hears = told.clone();
    let asked = pane.find("1007", true, move |_| hears.set(true));
    assert!(asked, "it refuses to search after the end");
    pump("no search after the end", &|| {
        told.get() && pane.selected_text().as_deref() == Some("1007")
    });
    pane.stop_find();
    let columns = pane.visible.borrow().frame.meta[0];
    window.set_default_size(300, 300);
    pump("no new width after the end", &|| {
        pane.visible.borrow().frame.meta[0] < columns
    });
    // Without its worker the pane selects by itself, also if a request was never read.
    let _ = pane.tx.socket.shutdown(Shutdown::Both);
    pump("the worker stays", &|| pane.tx.input.lock().unwrap().gone);
    (pane.tx.input.lock().unwrap().pending).push_back(Input::Resize(90, 20));
    [1, 2, 3].into_iter().for_each(select);
    window.destroy();
}

/// A scroll bar comes when the view moves or the pointer is at the edge, moves the view,
/// and goes. Until then the edge belongs to the text and to a program with the mouse.
#[cfg(test)]
fn check_scroll_bar() {
    let mut cmd = Command::new("/bin/sh");
    let script = r"stty -echo; seq 1001 1300; printf READY; read a; printf '\033[?1000hMOUSE'; read a; printf '\033[?1000l\033[?1049hFULL'; read a; printf '\033[?1049l'; read a";
    cmd.args(["-c", script]);
    let pane = Pane::open(Source::Shell(cmd), Look::default(), |_| ()).unwrap();
    let window = gtk::Window::builder()
        .title("KajoScrollBar")
        .decorated(false)
        .default_width(400)
        .default_height(300)
        .child(pane.widget())
        .build();
    window.present();
    let bar = pane._bar.clone();
    // Without it, a bar stays as long as the view is scrolled.
    let settings = bar.widget.settings();
    settings.set_gtk_overlay_scrolling(true);
    let turn = |time: Duration, until: &dyn Fn() -> bool| {
        let start = std::time::Instant::now();
        while !until() && start.elapsed() < time {
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
        until()
    };
    let pump = |what: &str, until: &dyn Fn() -> bool| {
        assert!(turn(Duration::from_secs(8), until), "{what}");
    };
    let pointer = |args: &str| {
        gdk::Display::default().unwrap().sync();
        let status = Command::new("xdotool")
            .args(args.split_ascii_whitespace())
            .status();
        assert!(status.unwrap().success());
    };
    let to = |x: i32, y: i32| {
        pointer(&format!(
            "search --onlyvisible --name ^KajoScrollBar$ mousemove --window %1 {x} {y}"
        ));
    };
    let shows = |text: &str| {
        let view = pane.visible.borrow();
        view.frame.rows.iter().any(|row| row.text.contains(text))
    };
    let place = || pane.visible.borrow().frame.place;
    let bottom = || bar.at.upper() - bar.at.page_size();
    to(100, 100);
    pump("no output", &|| shows("READY") && pane.area.is_mapped());
    pump("no size", &|| {
        let meta = pane.visible.borrow().frame.meta;
        (meta[0], meta[1]) == pane.tx.grid.get()
    });
    turn(Duration::from_millis(100), &|| false);
    assert!(
        !bar.widget.is_visible(),
        "a bar for output that the view follows"
    );

    // It says where the view is, and goes a second after the view came to rest.
    pane.tx.offer(Input::Scroll(-5 * ROW - ROW / 2));
    pump("no bar for a view that moved", &|| bar.widget.is_visible());
    pump("the bar is elsewhere", &|| bar.at.value() == bottom() - 5.5);
    assert_eq!(bottom(), place().1 as f64);
    assert!(turn(Duration::from_secs(3), &|| !bar.widget.is_visible()));
    assert_eq!(place().0, 6, "the view left with the bar");
    // Following a turn of the wheel, it does not stop the view on its way.
    glide(&pane.area, &pane.tx, |glide| glide.rest -= 20.);
    pump("the bar stopped the view", &|| place().0 == 26);
    pump("the bar stays after the wheel", &|| {
        !bar.widget.is_visible()
    });

    // The pointer brings it, holds it there, and drags it to the oldest output.
    let (width, height) = (pane.area.width(), pane.area.height());
    to(width - 3, height - 12);
    pump("no bar under the pointer", &|| bar.widget.is_visible());
    let gone = turn(Duration::from_millis(1500), &|| !bar.widget.is_visible());
    assert!(!gone, "the bar left the pointer");
    // GTK learns that the pointer is on it from the next movement.
    to(width - 4, height - 12);
    pump("GTK missed the bar", &|| {
        bar.widget.has_css_class("hovering")
    });
    pointer("mousedown 1");
    to(width - 3, height / 2);
    pump("a drag moved nothing", &|| place().0 > 50);
    let (at, up) = (bar.at.value(), place().0);
    pane.tx.offer(Input::Scroll(-2 * ROW));
    pump("no scrolling", &|| place().0 == up + 2);
    turn(Duration::from_millis(50), &|| false);
    assert_eq!(bar.at.value(), at, "the knob left the pointer");
    to(width - 3, -40);
    pump("not at the oldest output", &|| {
        shows("1001") && place().0 == place().1
    });
    pointer("mouseup 1");
    assert!(
        pane.visible.borrow().selection.is_none(),
        "the drag selected text"
    );
    to(100, 100);
    pump("the bar stays", &|| !bar.widget.is_visible());

    // At the end, a program that follows the mouse has the edge as well.
    pane.tx.offer(Input::Place(0));
    pump("not at the end", &|| {
        place().0 == 0 && bar.widget.is_visible()
    });
    pump("the bar stays at the end", &|| !bar.widget.is_visible());
    // Where the desktop wants bars that stay, it stays until the view is back.
    settings.set_gtk_overlay_scrolling(false);
    pane.tx.offer(Input::Scroll(-5 * ROW));
    pump("no bar that stays", &|| {
        place().0 == 5 && bar.widget.is_visible()
    });
    let gone = turn(Duration::from_millis(1500), &|| !bar.widget.is_visible());
    assert!(!gone, "the bar left a view of earlier output");
    pane.tx.offer(Input::Place(0));
    pump("the bar stays for a view at the end", &|| {
        place().0 == 0 && !bar.widget.is_visible()
    });
    settings.set_gtk_overlay_scrolling(true);
    pane.tx.offer(Input::Text(b"\n".to_vec()));
    pump("no mouse", &|| shows("MOUSE"));
    to(width - 3, height / 2);
    turn(Duration::from_millis(200), &|| bar.widget.is_visible());
    assert!(
        !bar.widget.is_visible(),
        "the bar took the edge from a program"
    );

    to(100, 100);
    // Back at the end, the bar goes at once.
    pane.tx.offer(Input::Scroll(-5 * ROW));
    pump("no bar over earlier output", &|| bar.widget.is_visible());
    bar.rest();
    pane.tx.offer(Input::Place(0));
    pump("not back at the end", &|| place().0 == 0);
    pump("the bar stays", &|| !bar.widget.is_visible());
    assert!(!bar.rested(), "the bar is over a program's screen");
    // Unless the pointer holds it. Then it goes with the button.
    pane.tx.offer(Input::Scroll(-50 * ROW));
    pump("no bar to drag", &|| bar.widget.is_visible());
    turn(Duration::from_millis(100), &|| false);
    let share = (bar.at.value() + bar.at.page_size() / 2.) / bar.at.upper();
    let knob = (f64::from(height) * share) as i32;
    to(width - 3, knob);
    to(width - 4, knob);
    pump("GTK missed the bar to drag", &|| {
        bar.widget.has_css_class("hovering")
    });
    pointer("mousedown 1");
    pump("not held for the drag", &|| bar.holds());
    to(width - 3, height + 40);
    pump("not dragged to the end", &|| place().0 == 0);
    turn(Duration::from_millis(100), &|| false);
    assert!(bar.widget.is_visible(), "the bar left the pointer's hand");
    pointer("mouseup 1");
    pump("the bar stays", &|| !bar.widget.is_visible());
    assert!(!bar.rested(), "the bar stays over a program's screen");

    // A program takes the whole screen while the pointer holds the bar.
    pane.tx.offer(Input::Scroll(-5 * ROW));
    pump("no bar to hold", &|| bar.widget.is_visible());
    // GTK gives it a place with the next frame.
    turn(Duration::from_millis(100), &|| false);
    let knob = height * 9 / 10;
    to(width - 3, knob);
    to(width - 4, knob);
    pump("GTK missed the bar to hold", &|| {
        bar.widget.has_css_class("hovering")
    });
    pointer("mousedown 1");
    pump("not held", &|| bar.holds());
    pane.tx.offer(Input::Text(b"\n".to_vec()));
    pump("the bar stays", &|| {
        shows("FULL") && !bar.widget.is_visible()
    });
    pointer("mouseup 1");
    to(100, 100);
    turn(Duration::from_millis(100), &|| false);
    pane.tx.offer(Input::Text(b"\n".to_vec()));
    pump("not back", &|| shows("MOUSE"));
    pane.tx.offer(Input::Scroll(-5 * ROW));
    pump("no bar after a full screen", &|| bar.widget.is_visible());
    pump("the bar is stuck", &|| bar.at.value() == bottom() - 5.);
    pump("the bar stays for good", &|| !bar.widget.is_visible());
    window.destroy();
}

/// With Ctrl held, an address is underlined and told, and a click opens what was told.
#[cfg(test)]
fn check_links() {
    use glib::translate::ToGlibPtr;
    let mut cmd = Command::new("/bin/sh");
    let script = r"stty -echo; printf 'see https://a.example/1. \033]8;;https://b.example/2\033\\https://a.example\033]8;;\033\\\nREADY'; read a; printf '\033[H\033[2KGONE'; read a; for i in $(seq 101 160); do echo https://a.example/$i; done; printf END; read a";
    cmd.args(["-c", script]);
    let events = Rc::new(RefCell::new(Vec::new()));
    let heard = events.clone();
    let words = Rc::new(RefCell::new(Vec::new()));
    let asked = words.clone();
    let pane = Pane::open(
        Source::Shell(cmd),
        Look::default(),
        move |event| match event {
            Event::Open(target) => heard.borrow_mut().push(target),
            Event::Word(word) => asked.borrow_mut().push(word),
            _ => (),
        },
    )
    .unwrap();
    let window = gtk::Window::builder()
        .title("KajoLinks")
        .decorated(false)
        .default_width(600)
        .default_height(300)
        .child(pane.widget())
        .build();
    window.present();
    let turn = |time: Duration, until: &dyn Fn() -> bool| {
        let start = std::time::Instant::now();
        while !until() && start.elapsed() < time {
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
        until()
    };
    let pump = |what: &str, until: &dyn Fn() -> bool| {
        assert!(turn(Duration::from_secs(8), until), "{what}");
    };
    let pointer = |args: &str| {
        gdk::Display::default().unwrap().sync();
        let status = Command::new("xdotool")
            .args(args.split_ascii_whitespace())
            .status();
        assert!(status.unwrap().success());
    };
    let (w, h) = pane.cell();
    let to = |column: i32| {
        let (x, y) = (column * w + w / 2, h / 2);
        pointer(&format!(
            "search --onlyvisible --name ^KajoLinks$ mousemove --window %1 {x} {y}"
        ));
    };
    let links = pane._links.clone().unwrap();
    let shows = |text: &str| {
        let view = pane.visible.borrow();
        view.frame.rows.iter().any(|row| row.text.contains(text))
    };
    let link = || pane.visible.borrow().link.clone();
    let pressed = || links.opening.borrow().is_some();
    let told = || {
        let [site, path] = links.told.each_ref().map(|part| part.text());
        let text = format!("{site}{path}").replace('\u{200e}', "");
        (links.hint.is_visible()).then(|| text.trim().to_owned())
    };
    pointer("search --onlyvisible --name ^KajoLinks$ windowfocus");
    pump("no output", &|| shows("READY") && pane.area.is_mapped());
    pump("no size", &|| {
        let meta = pane.visible.borrow().frame.meta;
        (meta[0], meta[1]) == pane.tx.grid.get() && pane.area.has_focus()
    });

    // Without Ctrl there is none, and a click selects.
    to(6);
    pointer("click 1");
    turn(Duration::from_millis(100), &|| false);
    assert_eq!((link(), told()), (None, None));

    // The key alone brings it, under a pointer that is there already. Letting go ends it.
    let first = "https://a.example/1";
    pointer("keydown ctrl");
    pump("no link", &|| told().as_deref() == Some(first));
    assert_eq!(link().unwrap().at, [(0, 4), (0, 22)]);
    pointer("keyup ctrl");
    pump("the link stays", &|| link().is_none() && told().is_none());
    pointer("keydown ctrl");
    pump("no link again", &|| told().as_deref() == Some(first));
    pointer("click 1");
    pump("nothing opened", &|| *events.borrow() == [first]);
    // A double click opens it once.
    turn(Duration::from_millis(600), &|| false);
    pointer("click --repeat 2 --delay 50 1");
    turn(Duration::from_millis(200), &|| false);
    assert_eq!(*events.borrow(), [first, first]);

    // Another one says something else than where it leads, and only that is told and opened.
    let second = "https://b.example/2";
    to(24);
    pump("a link between two", &|| link().is_none());
    to(30);
    pump("no second link", &|| told().as_deref() == Some(second));
    assert_eq!(link().unwrap().at, [(0, 25), (0, 41)]);
    pointer("click 1");
    pump("not opened", &|| events.borrow().last().unwrap() == second);
    assert_eq!(events.borrow().len(), 3);

    // A word that is no address is a link only once the owner says where it leads, and it is
    // asked once. An answer about another word is too late.
    to(1);
    pump("not asked", &|| *words.borrow() == ["see"]);
    to(2);
    turn(Duration::from_millis(200), &|| false);
    assert_eq!((words.borrow().len(), link()), (1, None));
    assert!(!pane.leads("other", Some("/other".into())));
    assert_eq!(told(), None);
    assert!(pane.leads("see", Some("/home/see.txt".into())));
    assert_eq!(told().as_deref(), Some("/home/see.txt"));
    assert_eq!(link().unwrap().at, [(0, 0), (0, 2)]);
    pointer("click 1");
    pump("no file opened", &|| {
        events.borrow().last().unwrap() == "/home/see.txt"
    });
    events.borrow_mut().pop();
    pointer("keyup ctrl");
    pump("the file stays", &|| link().is_none());
    assert!(!pane.leads("see", Some("/home/see.txt".into())));
    assert_eq!(link(), None);
    pointer("keydown ctrl");
    pump("not asked again", &|| words.borrow().len() == 2);
    assert!(pane.leads("see", None));
    assert_eq!(link(), None);

    // Let go elsewhere, or after the text changed, and nothing opens.
    pointer("mousedown 1");
    to(1);
    pointer("mouseup 1");
    pump("a link beside it", &|| link().is_none() && !pressed());
    to(30);
    pump("no link after it", &|| told().as_deref() == Some(second));
    pointer("mousedown 1");
    pump("no press", &pressed);
    pane.tx.offer(Input::Text(b"\n".to_vec()));
    pump("the text stays", &|| shows("GONE"));
    pump("a link to text that is gone", &|| {
        link().is_none() && told().is_none()
    });
    pointer("mouseup 1");
    turn(Duration::from_millis(100), &|| false);
    assert_eq!(events.borrow().len(), 3);

    // The view moves under a pointer that is held still, also by less than a row.
    pane.tx.offer(Input::Text(b"\n".to_vec()));
    pump("no list", &|| shows("END"));
    to(6);
    let under = |part: u16| {
        let view = pane.visible.borrow();
        let row = view.covered(pane.tx.over.get(), (f64::from(w), f64::from(h)));
        let text = row.map(|(row, _)| view.frame.rows[row].text.trim().to_owned());
        text.filter(|_| u32::from(view.frame.part) == u32::from(part))
    };
    let mut seen = Vec::new();
    for (rows, part) in [(-9 * ROW + ROW / 5, ROW / 5), (ROW / 2, ROW / 5 + ROW / 2)] {
        pane.tx.offer(Input::Scroll(rows));
        pump("the hint of another row", &|| {
            let text = under(part.try_into().unwrap());
            text.is_some() && text == told()
        });
        seen.push(told());
    }
    assert_ne!(seen[0], seen[1]);

    // Of a site too long for the pane, the end is seen: that is whose it is.
    let long = format!("https://bank.example.{}", "a".repeat(200));
    let hint = |end: &str, path: &str| {
        let target = format!("{long}{end}{path}");
        let (site, at) = (long.len() + end.len(), [(0, 0), (0, 0)]);
        links.show(Some(kajo_host::Link { target, site, at }));
        turn(Duration::from_millis(60), &|| false);
        assert!(links.hint.width() <= pane.area.width());
        let layout = links.told[0].layout();
        let (width, height) = (links.told[0].width(), links.told[0].height());
        let mut image =
            gtk::cairo::ImageSurface::create(gtk::cairo::Format::Rgb24, width, height).unwrap();
        let cr = gtk::cairo::Context::new(&image).unwrap();
        unsafe { pango_cairo_show_layout(cr.to_raw_none(), layout.to_glib_none().0) };
        drop(cr);
        let pixels = image.data().unwrap();
        pixels.to_vec()
    };
    for path in ["", "/", &"/p".repeat(200)] {
        assert!(
            hint(".b.example", path) != hint(".c.example", path),
            "whose site it is"
        );
    }
    pointer("keyup ctrl");
    window.destroy();
}

/// The cursor blinks as the desktop says, unless a program wants it steady or keys go
/// elsewhere, and after a while nothing wakes the pane any more.
#[cfg(test)]
fn check_blinking() {
    let mut cmd = Command::new("/bin/sh");
    let script = r"stty -echo; printf READY; read a; printf '\033[2 qSTEADY'; read a; printf '\033[5 qBAR'; read a; printf MORE; read a";
    cmd.args(["-c", script]);
    let pane = Pane::open(Source::Shell(cmd), Look::default(), |_| ()).unwrap();
    let window = gtk::Window::builder()
        .title("KajoBlinking")
        .child(pane.widget())
        .build();
    let settings = pane.area.settings();
    settings.set_gtk_cursor_blink(true);
    settings.set_gtk_cursor_blink_time(200);
    settings.set_gtk_cursor_blink_timeout(1);
    window.present();
    pane.grab_focus();
    // How often the cursor came or went in this time.
    let turns = |time: u64| {
        let start = std::time::Instant::now();
        let (mut last, mut turns) = (pane.visible.borrow().off, 0);
        while start.elapsed() < Duration::from_millis(time) {
            glib::MainContext::default().iteration(false);
            let off = pane.visible.borrow().off;
            turns += usize::from(off != last);
            last = off;
            std::thread::sleep(Duration::from_millis(1));
        }
        turns
    };
    let shows = |text: &str| {
        let start = std::time::Instant::now();
        while !(pane.visible.borrow().frame.rows.iter()).any(|row| row.text.contains(text)) {
            assert!(start.elapsed() < Duration::from_secs(8), "no {text}");
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let resting = || !pane._blink.waiting.get() && !pane.visible.borrow().off;
    let enter = || assert!(pane.tx.offer(Input::Text(b"\n".to_vec())));
    shows("READY");
    let count = turns(700);
    assert!((4..=8).contains(&count), "{count} turns in 0.7 s");
    turns(700);
    assert!(resting(), "it blinks on after its time");
    assert_eq!(turns(400), 0);
    enter();
    shows("STEADY");
    assert_eq!(turns(400), 0, "a steady cursor blinks");
    assert!(resting(), "a steady cursor keeps a timer");
    enter();
    shows("BAR");
    assert!(turns(400) > 0, "a program's blinking cursor is steady");
    // Output brings it back at once, not at its next turn.
    settings.set_gtk_cursor_blink_time(2000);
    settings.set_gtk_cursor_blink_timeout(4);
    let hidden = || {
        let start = std::time::Instant::now();
        while !pane.visible.borrow().off {
            assert!(start.elapsed() < Duration::from_secs(8), "it never hides");
            turns(5);
        }
    };
    let xdotool = |args: &str| {
        gdk::Display::default().unwrap().sync();
        let status = Command::new("xdotool")
            .args(["search", "--onlyvisible", "--name", "^KajoBlinking$"])
            .args(args.split_ascii_whitespace())
            .status();
        assert!(status.unwrap().success());
    };
    turns(300);
    // So does a key that shows nothing.
    xdotool("windowfocus");
    turns(100);
    hidden();
    xdotool("key x");
    assert_eq!(turns(200), 1, "a key leaves the cursor hidden");
    // And the keyboard that leaves, for an outline.
    hidden();
    GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
    turns(20);
    let (hollow, off) = {
        let view = pane.visible.borrow();
        (view.hollow, view.off)
    };
    assert!(hollow && !off, "no outline without the keyboard");
    pane.grab_focus();
    hidden();
    enter();
    shows("MORE");
    assert!(!pane.visible.borrow().off, "the cursor is late");
    settings.set_gtk_cursor_blink_time(200);
    settings.set_gtk_cursor_blink_timeout(1);
    turns(1100);
    // However much output there is, one timer.
    let runs = pane._blink.runs.get();
    for _ in 0..50 {
        pane._blink.wake();
    }
    turns(400);
    let runs = pane._blink.runs.get() - runs;
    assert!(runs <= 6, "woke {runs} times in 0.4 s");
    // Its time ends in the middle of a turn, and it does not wait for the next one.
    settings.set_gtk_cursor_blink_time(1800);
    pane._blink.wake();
    hidden();
    let start = std::time::Instant::now();
    while pane.visible.borrow().off {
        turns(5);
    }
    let late = start.elapsed();
    assert!(late < Duration::from_millis(500), "it hid for {late:?}");
    settings.set_gtk_cursor_blink_time(200);
    // Without the keyboard it is an outline, and stays.
    GtkWindowExt::set_focus(&window, None::<&gtk::Widget>);
    turns(150);
    assert_eq!(turns(300), 0, "it blinks without the keyboard");
    assert!(resting(), "it keeps a timer without the keyboard");
    pane.grab_focus();
    assert!(turns(400) > 0, "it stays steady with the keyboard back");
    settings.set_gtk_cursor_blink(false);
    turns(150);
    assert_eq!(turns(300), 0, "it blinks against the desktop's setting");
    settings.set_gtk_cursor_blink(true);
    assert!(turns(400) > 0, "it waits for a key to blink again");
    enter();
    let start = std::time::Instant::now();
    while !pane.tx.input.lock().unwrap().over {
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "the shell is still there"
        );
        glib::MainContext::default().iteration(false);
    }
    turns(150);
    assert!(resting(), "the cursor of a finished shell blinks");
    window.destroy();
}

#[test]
fn a_place_to_go_to_replaces_what_moved_the_view_before() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    let take = |worker: &mut UnixStream| {
        let taken = viewer.input.lock().unwrap().take(worker, false);
        taken.unwrap()
    };
    viewer.offer(Input::Scroll(-9));
    viewer.offer(Input::Place(500));
    viewer.offer(Input::Place(700));
    viewer.offer(Input::Scroll(-3));
    assert!(matches!(
        take(&mut worker),
        (false, Some(Input::Place(700)))
    ));
    assert!(matches!(
        take(&mut worker),
        (false, Some(Input::Scroll(-3)))
    ));
    // A search and typing go elsewhere after it.
    viewer.offer(Input::Place(500));
    viewer.offer(Input::Find("a".into(), true));
    assert!(matches!(take(&mut worker), (false, Some(Input::Find(..)))));
    assert!(matches!(take(&mut worker), (false, None)));
    viewer.offer(Input::Place(500));
    viewer.offer(Input::Text(b"x".to_vec()));
    assert!(matches!(take(&mut worker), (true, Some(Input::Text(_)))));
    assert!(matches!(take(&mut worker), (false, None)));
}

#[cfg(test)]
fn check_clipboard_controls(
    area: gtk::DrawingArea,
    read: impl Fn(gdk::Clipboard) -> Option<Vec<u8>>,
) {
    use kajo_client_core::view::Run;
    let mut frame = Frame::default();
    frame.meta[..2].copy_from_slice(&[5, 1]);
    frame.rows.push(Arc::new(PaintedRow {
        text: "ab界".into(),
        widths: "00120".into(),
        runs: vec![
            Run {
                x: 0,
                text: "ab".into(),
                span: None,
                flags: 0,
                fg: None,
                bg: None,
            },
            Run {
                x: 2,
                text: "界".into(),
                span: Some(2),
                flags: 0,
                fg: None,
                bg: None,
            },
        ],
    }));
    let visible = Rc::new(RefCell::new(Viewport {
        frame,
        ..Default::default()
    }));
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    let viewer = Rc::new(viewer);
    area.set_focusable(true);
    let size = Rc::new(Cell::new((20., 30.)));
    let (_, im) = clipboard_controls(&area, &visible, &viewer, &gtk::Button::new(), &size);
    let committed = Rc::new(RefCell::new(String::new()));
    let received = committed.clone();
    im.connect_commit(move |_, s| received.borrow_mut().push_str(s));
    let window = gtk::Window::builder()
        .title("KajoClipboardTest")
        .decorated(false)
        .default_width(160)
        .default_height(60)
        .child(&area)
        .build();
    window.present();
    area.grab_focus();
    let pump = |until: &dyn Fn() -> bool| {
        glib::MainContext::default().block_on(async {
            glib::future_with_timeout(Duration::from_secs(3), async {
                while !until() {
                    glib::timeout_future(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap()
        });
    };
    let settle = |time| {
        glib::MainContext::default().block_on(glib::timeout_future(time));
    };
    // GTK can map the window before allocating the drawing area. Wait
    // until the first drag point below is actually inside the widget.
    pump(&|| area.is_mapped() && area.width() > 70 && area.height() > 15);
    gdk::Display::default().unwrap().sync();
    let drive = |args: &str| {
        assert!(
            Command::new("xdotool")
                .args(args.split_ascii_whitespace())
                .status()
                .unwrap()
                .success()
        );
    };
    // Drag backwards from the continuation cell, then test each clipboard
    // with different contents so a swapped source cannot pass.
    drive(
        "search --onlyvisible --name ^KajoClipboardTest$ windowfocus mousemove --window %1 70 15 mousedown 1",
    );
    pump(&|| visible.borrow().anchor == Some((0, 3)));
    drive("mousemove_relative -- -40 0 mouseup 1");
    pump(&|| visible.borrow().selection.is_some() && visible.borrow().anchor.is_none());
    assert_eq!(visible.borrow().text().as_deref(), Some("b界"));
    let old = area.clipboard().content();
    drive("key ctrl+shift+c");
    pump(&|| area.clipboard().content() != old);
    assert_eq!(read(area.clipboard()).unwrap(), "b界".as_bytes());
    area.clipboard().set_text("different");
    drive("key ctrl+shift+v");
    let mut take = || {
        pump(&|| viewer.input.lock().unwrap().ready());
        viewer.input.lock().unwrap().pop(&mut worker).unwrap()
    };
    assert!(matches!(take(), Some(Input::Paste(v)) if v == b"different"));
    drive("click 2");
    assert!(matches!(take(), Some(Input::Paste(v)) if v == "b界".as_bytes()));
    // The same by a right click. The menu goes away again, and the pane has the keyboard.
    let menu = || area.first_child().and_downcast::<gtk::PopoverMenu>();
    let shown = || menu().is_some_and(|menu| menu.is_mapped());
    let old = area.clipboard().content();
    drive("click 3");
    pump(&shown);
    drive("key c");
    pump(&|| area.clipboard().content() != old && menu().is_none());
    assert_eq!(read(area.clipboard()).unwrap(), "b界".as_bytes());
    assert!(visible.borrow().selection.is_some() && area.has_focus());
    area.clipboard().set_text("chosen");
    drive("click 3");
    pump(&shown);
    drive("key p");
    assert!(matches!(take(), Some(Input::Paste(v)) if v == b"chosen"));
    pump(&|| menu().is_none());
    // Looked at and left again, it does nothing.
    drive("click 3");
    pump(&shown);
    drive("key Escape");
    pump(&|| menu().is_none());
    assert!(!viewer.input.lock().unwrap().ready());
    // A double click takes the word and a triple click the line. Each goes to
    // the primary selection, and a plain click clears it from the screen.
    area.primary_clipboard().set_text("old");
    drive(
        "search --onlyvisible --name ^KajoClipboardTest$ mousemove --window %1 30 15 click --repeat 2 --delay 40 1",
    );
    pump(&|| visible.borrow().selection == Some(((0, 0), (0, 3))));
    assert_eq!(read(area.primary_clipboard()).unwrap(), "ab界".as_bytes());
    drive("click 1");
    pump(&|| visible.borrow().selection == Some(((0, 0), (0, 4))));
    // Let GTK end the run of clicks, so that the next one is the first.
    settle(Duration::from_secs(1));
    drive("click 1");
    pump(&|| visible.borrow().selection.is_none());
    // With nothing to paste, typing goes on.
    area.clipboard()
        .set_content(None::<&gdk::ContentProvider>)
        .unwrap();
    drive("key ctrl+shift+v");
    settle(Duration::from_millis(500));
    assert!(!viewer.input.lock().unwrap().paused);
    area.clipboard().set_text("different");
    drive("key ctrl+shift+v");
    assert!(matches!(take(), Some(Input::Paste(v)) if v == b"different"));
    assert!(!viewer.input.lock().unwrap().paused);
    // Something which is not text is a failed paste, and pauses it.
    let image = glib::Bytes::from_static(b"not text");
    area.clipboard()
        .set_content(Some(&gdk::ContentProvider::for_bytes("image/png", &image)))
        .unwrap();
    drive("key ctrl+shift+v");
    pump(&|| viewer.input.lock().unwrap().paused);
    viewer.input.lock().unwrap().paused = false;
    area.clipboard().set_text("different");
    // Holding Ctrl+Shift through Unicode entry must not steal C for Copy.
    drive("keydown ctrl keydown shift key u key 0 key 4 key 1 key c keyup shift keyup ctrl");
    pump(&|| committed.borrow().as_str() == "\u{041c}");
    assert_eq!(read(area.clipboard()).unwrap(), b"different");
    window.destroy();
}

/// Stops listening to a worker which has not finished by itself.
struct Watch {
    source: Option<glib::SourceId>,
    finished: Rc<Cell<bool>>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if !self.finished.get()
            && let Some(source) = self.source.take()
        {
            source.remove();
        }
    }
}

/// Tell the news, and whether the program is over. Both come from one look: it can end
/// while the news is told, and then its exit is still to come.
fn tell_news(input: &Inputs, hears: &Listeners, tell: &dyn Fn(Event)) -> bool {
    let (mut news, over) = {
        let mut inbox = input.lock().unwrap();
        (std::mem::take(&mut inbox.report), inbox.over)
    };
    if let (Some(matches), Some(tell)) = (news.found, &*hears.found.borrow()) {
        tell(matches);
    }
    if let Some(tell) = &*hears.copied.borrow() {
        std::mem::take(&mut news.copied).into_iter().for_each(tell);
    }
    if let (Some(link), Some(tell)) = (news.linked.take(), &*hears.linked.borrow()) {
        tell(link);
    }
    news.events().for_each(tell);
    over
}

#[test]
fn a_shell_that_ends_while_the_news_is_told_is_over_only_with_its_exit() {
    let input = Inputs::default();
    input.lock().unwrap().report.started = Some(7);
    let events = RefCell::new(Vec::new());
    let tell = |event: Event| {
        if matches!(event, Event::Started(_)) {
            let mut inbox = input.lock().unwrap();
            inbox.report.exited = Some(Some(3));
            inbox.finish();
        }
        events.borrow_mut().push(event);
    };
    assert!(!tell_news(&input, &Listeners::default(), &tell));
    assert_eq!(events.take(), [Event::Started(7)]);
    assert!(tell_news(&input, &Listeners::default(), &tell));
    assert_eq!(events.take(), [Event::Exited(Some(3))]);
}

fn watch_frames(
    tell: Rc<dyn Fn(Event)>,
    finish: Rc<dyn Fn()>,
    area: &gtk::DrawingArea,
    tx: &Rc<Viewer>,
    latest: Latest,
    hears: Rc<Listeners>,
    paint: impl Fn(&gtk::DrawingArea, &gtk::cairo::Context, Option<Frame>, bool) + 'static,
) -> Watch {
    // Do not empty the slot in the fd callback. While GTK waits for its
    // next frame, newer complete screens replace the same pending cut.
    let pending = Rc::new(Cell::new(false));
    let finished = Rc::new(Cell::new(false));
    let painting = pending.clone();
    let quit_after_draw = Rc::new(Cell::new(false));
    let last = quit_after_draw.clone();
    let done = finish.clone();
    #[cfg(feature = "wayland-preview")]
    let (viewer, mirror) = (tx.clone(), latest.clone());
    area.set_draw_func(move |area, cr, _, _| {
        let cut = if painting.replace(false) {
            latest.lock().unwrap().take()
        } else {
            None
        };
        #[cfg(feature = "wayland-preview")]
        let painted = viewer
            .preview
            .borrow_mut()
            .as_mut()
            .is_some_and(|layer| layer.settle(area, cr, cut.as_ref()));
        #[cfg(not(feature = "wayland-preview"))]
        let painted = false;
        paint(area, cr, cut, painted);
        if last.get() {
            done();
        }
    });
    let done = finish.clone();
    let receiver = tx.clone();
    let view = area.clone();
    let ended = finished.clone();
    let reporter = tx.clone();
    let report = move || tell_news(&reporter.input, &hears, &*tell);
    let source = glib::source::unix_fd_add_local(
        tx.socket.as_raw_fd(),
        glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
        move |_, _| {
            // The app hears of the end once the last frame is drawn.
            let finish = || {
                quit_after_draw.set(true);
                if pending.get() {
                    // A minimized window may never draw the final frame.
                    let finish = done.clone();
                    glib::timeout_add_local_once(Duration::from_millis(250), move || finish());
                } else {
                    done();
                }
            };
            match (&receiver.socket).read(&mut [0]) {
                Ok(1) => {
                    let over = report();
                    pending.set(true);
                    view.queue_draw();
                    #[cfg(feature = "wayland-preview")]
                    if let Some(layer) = receiver.preview.borrow_mut().as_mut() {
                        layer.show(&view, &mirror);
                    }
                    if over && !quit_after_draw.get() {
                        finish();
                    }
                    return glib::ControlFlow::Continue;
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    return glib::ControlFlow::Continue;
                }
                _ => (),
            }
            report();
            ended.set(true);
            receiver.input.lock().unwrap().gone = true;
            // Only a sequence-checked END leaves a hosted screen open. The end of a shell
            // here is known already.
            if receiver.input.lock().unwrap().access != Access::Ended {
                finish();
            }
            glib::ControlFlow::Break
        },
    );
    Watch {
        source: Some(source),
        finished,
    }
}

#[test]
fn what_was_typed_before_control_was_lost_is_never_sent_after_it_comes_back() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    viewer.input.lock().unwrap().hosted = true;
    viewer.grid.set((90, 30));
    // Nothing to take while this pane has control.
    assert!(!viewer.take_over());
    assert!(viewer.offer(Input::Text(b"rm old".to_vec())));
    assert!(viewer.offer(Input::Paste(Vec::new())));
    assert!(viewer.offer(Input::Text(vec![13])));
    viewer.input.lock().unwrap().lose(&mut worker).unwrap();
    // The worker does not wake again for it, and it is accounted for at detach.
    let idle = |worker: &mut UnixStream| {
        let none = worker.read(&mut [0]).unwrap_err().kind();
        assert_eq!(none, ErrorKind::WouldBlock);
    };
    idle(&mut worker);
    assert!(viewer.watches());
    assert!(viewer.input.lock().unwrap().check_detached().is_err());
    assert!(!viewer.offer(Input::Text(vec![b'x'])));
    assert!(viewer.take_over());
    assert!(!viewer.take_over(), "asked twice");
    // An older frame that still says "read-only" does not take the request back.
    let mut inbox = viewer.input.lock().unwrap();
    inbox.lose(&mut worker).unwrap();
    let next = inbox.take(&mut worker, true).unwrap().1;
    assert!(matches!(next, Some(Input::TakeOver)));
    inbox.access = Access::Writable;
    drop(inbox);
    // The clipboard answers for the paste that is gone: not into a newer one.
    assert!(!viewer.offer(Input::Paste(Vec::new())));
    viewer.input.lock().unwrap().paused = false;
    assert!(!viewer.pasted(Some(b"old".to_vec())));
    assert!(viewer.offer(Input::Paste(Vec::new())));
    assert!(!viewer.pasted(Some(b"new".to_vec())));
    let mut inbox = viewer.input.lock().unwrap();
    let first = inbox.pop(&mut worker).unwrap();
    assert!(matches!(first, Some(Input::Resize(90, 30))));
    let second = inbox.pop(&mut worker).unwrap();
    assert!(matches!(second, Some(Input::Paste(v)) if v == b"new"));
    assert!(inbox.pop(&mut worker).unwrap().is_none());
    assert!(inbox.check_detached().is_ok());
    drop(inbox);
    idle(&mut worker);
}

#[test]
fn an_enter_that_an_input_method_used_does_not_count_for_control() {
    gtk::test_synced(|| {
        const ENTER: u32 = 36;
        let (tap, im) = (Rc::new(Tap::default()), gtk::IMMulticontext::new());
        let begun = tap.clone();
        forget_composed(&im, &(Rc::new(move || _ = begun.forget()) as Rc<dyn Fn()>));
        // One that goes on after it, as some do.
        tap.press(ENTER, true);
        im.emit_by_name::<()>("commit", &[&"界"]);
        tap.pass(ENTER);
        assert_eq!(tap.release(ENTER), Tapped::Nothing);
        // It has nothing to do with these two.
        for tapped in [Tapped::Once, Tapped::Takes] {
            tap.press(ENTER, true);
            im.emit_by_name::<()>("preedit-changed", &[]);
            tap.pass(ENTER);
            assert_eq!(tap.release(ENTER), tapped);
        }
    });
}

#[test]
fn control_moves_only_when_enter_goes_up_twice_with_no_other_key_between() {
    use Tapped::{Kept, Nothing, Once, Takes};
    const ENTER: u32 = 36;
    const KEYPAD: u32 = 104;
    const LETTER: u32 = 38;
    let tap = Tap::default();
    let enter = |repeats: usize| {
        for _ in 0..=repeats {
            tap.press(ENTER, true);
            tap.pass(ENTER);
        }
        tap.release(ENTER)
    };
    assert_eq!([enter(0), enter(0)], [Once, Takes]);
    // It starts over after that.
    assert_eq!([enter(0), enter(0)], [Once, Takes]);
    // However long either one is held, and however often it repeats.
    assert_eq!([enter(9), enter(9)], [Once, Takes]);
    // Down since before the pane had the focus, and let go without a repeat.
    assert_eq!(tap.release(ENTER), Nothing);
    assert_eq!(enter(0), Once);
    // Up twice, but down only once.
    assert_eq!(tap.release(ENTER), Nothing);
    assert!(tap.forget());
    // Held for the program while another device takes control.
    assert!(!tap.press(ENTER, false));
    assert_eq!(enter(3), Once);
    // An input method keeps one to itself, without a word: that was not for control.
    assert!(!tap.press(ENTER, true));
    assert_eq!(tap.release(ENTER), Kept);
    assert_eq!([enter(0), enter(0)], [Once, Takes]);
    assert_eq!(enter(0), Once);
    // Two lines typed by mistake. The first key says that it has to start over.
    assert!(tap.press(LETTER, false) && !tap.press(LETTER, false));
    assert_eq!(tap.release(LETTER), Nothing);
    assert_eq!(enter(0), Once);
    // A key that was down already goes up between.
    assert_eq!(tap.release(LETTER), Nothing);
    assert!(tap.press(KEYPAD, true));
    tap.pass(KEYPAD);
    assert_eq!(tap.release(ENTER), Nothing);
    assert_eq!(tap.release(KEYPAD), Once);
    // The focus went elsewhere.
    assert!(tap.forget() && !tap.forget());
    assert_eq!(enter(0), Once);
}

#[test]
fn who_typed_when_the_way_to_the_host_broke_hears_that_and_not_of_another_device() {
    let state = |unsure, refusal: Option<&str>, told: Option<&Event>| {
        let mut frame = Frame {
            unsure,
            refusal: refusal.map(Into::into),
            ..Frame::default()
        };
        standing(&mut frame, told, true, false)
    };
    assert_eq!(state(false, None, None), Some(Event::ReadOnly));
    assert_eq!(state(true, None, None), Some(Event::Unsure));
    // It stays said when the next screen comes.
    assert_eq!(state(false, None, Some(&Event::Unsure)), None);
    assert_eq!(
        state(false, Some("too old"), Some(&Event::Unsure)),
        Some(Event::Refused("too old".into()))
    );
    // Also after a first Enter that led to nothing, until somebody asks for control.
    let (viewer, _worker) = Viewer::pair().unwrap();
    viewer.input.lock().unwrap().access = Access::ReadOnly;
    assert_eq!(viewer.only_watches(), Event::ReadOnly);
    viewer.input.lock().unwrap().unsure = true;
    assert_eq!(viewer.only_watches(), Event::Unsure);
    assert!(viewer.offer(Input::TakeOver));
    assert_eq!(viewer.only_watches(), Event::ReadOnly);
}

#[test]
fn only_enter_by_itself_takes_control() {
    use gdk::{Key, ModifierType as M};
    let none = M::empty();
    assert!(takes_over(Key::Return, none) && takes_over(Key::KP_Enter, M::LOCK_MASK));
    for (key, state) in [
        (Key::Return, M::CONTROL_MASK),
        (Key::Return, M::SHIFT_MASK),
        (Key::Return, M::ALT_MASK),
        (Key::space, none),
        (Key::a, none),
        (Key::Escape, none),
    ] {
        assert!(!takes_over(key, state), "{key:?} {state:?}");
    }
}

#[test]
fn only_geometry_can_wait_for_control_and_no_input_survives_end() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    viewer.input.lock().unwrap().access = Access::Connecting;
    assert!(!viewer.offer(Input::Text(b"ignored".to_vec())));
    assert!(viewer.offer(Input::Resize(72, 18)));
    assert!(viewer.input.lock().unwrap().check_detached().is_ok());
    assert!(!viewer.offer(Input::Key(b'A')));
    viewer.input.lock().unwrap().access = Access::Writable;
    assert!(viewer.offer(Input::Text(vec![13])));
    let mut queue = viewer.input.lock().unwrap();
    assert!(queue.check_detached().is_err());
    assert!(matches!(
        queue.pop(&mut worker).unwrap(),
        Some(Input::Resize(72, 18))
    ));
    assert!(matches!(queue.pop(&mut worker).unwrap(), Some(Input::Text(v)) if v == [13]));
    assert!(queue.pending.is_empty());
    assert!(queue.check_detached().is_ok());
    queue.access = Access::Ended;
    drop(queue);
    assert!(!viewer.offer(Input::Resize(80, 24)));
    assert!(!viewer.offer(Input::Text(vec![13])));
}

// Read one byte past the limit to distinguish an exact fit from a prefix.
/// The text to paste. None if there is some that cannot be pasted: then the paste failed,
/// and what is typed after it has to wait.
fn clipboard_text(
    clipboard: gdk::Clipboard,
    longest: usize,
) -> impl Future<Output = Option<Vec<u8>>> {
    // Nothing to paste is not a failed paste. Only the answer tells: until the owner of an X11
    // clipboard gives one, a full one looks empty too. GTK also reads nothing, without an
    // error, from a picture or from an owner that has just left. So look now, and not when
    // the future first runs.
    let had = !is_empty(&clipboard);
    async move {
        let priority = glib::Priority::DEFAULT;
        let nothing = || (!had && is_empty(&clipboard)).then(Vec::new);
        let types = ["text/plain;charset=utf-8", "text/plain"];
        let Ok((stream, _)) = clipboard.read_future(&types, priority).await else {
            return nothing();
        };
        let mut bytes = Vec::new();
        while bytes.len() <= longest {
            let chunk = stream
                .read_bytes_future((longest + 1 - bytes.len()).min(1 << 20), priority)
                .await
                .ok()?;
            if chunk.is_empty() {
                return if bytes.is_empty() {
                    nothing()
                } else {
                    Some(bytes)
                };
            }
            bytes.extend_from_slice(&chunk);
        }
        None
    }
}

fn is_empty(clipboard: &gdk::Clipboard) -> bool {
    let formats = clipboard.formats();
    formats.types().is_empty() && formats.mime_types().is_empty()
}

fn paste(clipboard: gdk::Clipboard, sender: &Rc<Viewer>, banner: &gtk::Button) {
    if sender.input.lock().unwrap().access != Access::Writable {
        return;
    }
    if !sender.offer(Input::Paste(Vec::new())) {
        banner.set_visible(true);
        clipboard.display().beep();
        return;
    }
    let sender = sender.clone();
    let banner = banner.clone();
    let read = clipboard_text(clipboard, sender.input.lock().unwrap().longest_paste());
    glib::spawn_future_local(async move {
        let text = glib::future_with_timeout(Duration::from_secs(3), read).await;
        let text = text.ok().flatten();
        if sender.pasted(text) {
            banner.set_visible(true);
            gdk::Display::default().unwrap().beep();
        }
    });
}

/// Copy and Paste on a right click. A program that follows the mouse gets the click itself,
/// unless Shift is held.
fn menu(
    visible: &Rc<RefCell<Viewport>>,
    tx: &Rc<Viewer>,
    resume: &gtk::Button,
) -> gtk::GestureClick {
    let click = gtk::GestureClick::new();
    click.set_button(3);
    let (view, sender, banner) = (visible.clone(), tx.clone(), resume.clone());
    click.connect_pressed(move |gesture, _, x, y| {
        let Some(area) = gesture.widget() else {
            return;
        };
        gesture.set_state(gtk::EventSequenceState::Claimed);
        area.grab_focus();
        let copy = gio::SimpleAction::new("copy", None);
        copy.set_enabled(view.borrow().selects());
        let (from, tx, widget) = (view.clone(), sender.clone(), area.downgrade());
        copy.connect_activate(move |_, _| {
            if let Some(widget) = widget.upgrade() {
                from.borrow_mut().copy(&tx, &widget, false);
            }
        });
        let into = gio::SimpleAction::new("paste", None);
        let writable = sender.input.lock().unwrap().access == Access::Writable;
        into.set_enabled(writable && !is_empty(&area.clipboard()));
        let (tx, banner, widget) = (sender.clone(), banner.clone(), area.downgrade());
        into.connect_activate(move |_, _| {
            if let Some(widget) = widget.upgrade() {
                paste(widget.clipboard(), &tx, &banner);
            }
        });
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&copy);
        actions.add_action(&into);
        let items = gio::Menu::new();
        for (name, action, keys) in [
            ("_Copy", "pane.copy", "<Control><Shift>c"),
            ("_Paste", "pane.paste", "<Control><Shift>v"),
        ] {
            let item = gio::MenuItem::new(Some(name), Some(action));
            item.set_attribute_value("accel", Some(&keys.to_variant()));
            items.append_item(&item);
        }
        let menu = gtk::PopoverMenu::from_model(Some(&items));
        menu.insert_action_group("pane", Some(&actions));
        menu.set_has_arrow(false);
        menu.set_halign(gtk::Align::Start);
        menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        menu.set_parent(&area);
        menu.connect_closed(|menu| {
            // Its choice runs after this, and needs it to be there.
            let menu = menu.clone();
            glib::idle_add_local_once(move || {
                let area = menu.parent();
                menu.unparent();
                if let Some(area) = area {
                    area.grab_focus();
                }
            });
        });
        menu.popup();
    });
    click
}

fn clipboard_controls(
    area: &gtk::DrawingArea,
    visible: &Rc<RefCell<Viewport>>,
    tx: &Rc<Viewer>,
    resume: &gtk::Button,
    size: &Size,
) -> (gtk::EventControllerKey, gtk::IMMulticontext) {
    let middle = gtk::GestureClick::new();
    middle.set_button(2);
    let sender = tx.clone();
    let banner = resume.clone();
    middle.connect_pressed(move |gesture, _, _, _| {
        if let Some(widget) = gesture.widget() {
            paste(widget.primary_clipboard(), &sender, &banner);
        }
    });
    area.add_controller(middle);
    area.add_controller(menu(visible, tx, resume));
    // The IM must filter events before either clipboard or terminal keys.
    let keys = gtk::EventControllerKey::new();
    let im = gtk::IMMulticontext::new();
    im.set_client_widget(Some(area));
    keys.set_im_context(Some(&im));
    let focus = gtk::EventControllerFocus::new();
    let context = im.clone();
    focus.connect_enter(move |_| context.focus_in());
    let context = im.clone();
    focus.connect_leave(move |_| {
        context.reset();
        context.focus_out();
    });
    area.add_controller(focus);
    let sender = tx.clone();
    let resume = resume.clone();
    let view = visible.clone();
    keys.connect_key_pressed(move |controller, key, code, state| {
        use gdk::Key;
        use gdk::ModifierType as Mods;
        let key = latin(key, code, state);
        let shortcut = Mods::CONTROL_MASK | Mods::SHIFT_MASK;
        let relevant = shortcut | Mods::ALT_MASK | Mods::META_MASK | Mods::SUPER_MASK;
        if state & relevant == shortcut
            && let Some(widget) = controller.widget()
        {
            match key {
                Key::C | Key::c => {
                    view.borrow_mut().copy(&sender, &widget, false);
                    return glib::Propagation::Stop;
                }
                Key::V | Key::v => {
                    paste(widget.clipboard(), &sender, &resume);
                    return glib::Propagation::Stop;
                }
                _ => (),
            }
        }
        glib::Propagation::Proceed
    });
    area.add_controller(keys.clone());
    let click = gtk::GestureClick::new();
    click.set_button(1);
    let (view, size_now) = (visible.clone(), size.clone());
    let sender = tx.clone();
    click.connect_pressed(move |gesture, presses, x, y| {
        let Some(widget) = gesture.widget() else {
            return;
        };
        widget.grab_focus();
        let mut view = view.borrow_mut();
        let (w, h) = size_now.get();
        let hit = view.hit(x, y, w, h);
        view.anchor = None;
        view.selection = None;
        view.unmark();
        let shows = match (hit, (presses - 1) % 3) {
            (Some(hit), 1) => {
                view.select_word(hit);
                true
            }
            (Some(hit), 2) => {
                view.select_line(hit.0);
                true
            }
            _ => {
                view.anchor = hit;
                false
            }
        };
        if let Some((from, to)) = view.selection.or(hit.map(|hit| (hit, hit))) {
            let at = [from, to];
            let number = view.frame.view;
            let text = shows.then(|| view.text().unwrap_or_default());
            let asked = view.mark(
                &sender,
                Mark::From {
                    view: number,
                    at,
                    text,
                },
            );
            view.marking = asked && shows;
            view.held = asked && !shows;
            view.dragging = None;
        }
        widget.queue_draw();
    });
    area.add_controller(click.clone());
    let drag = gtk::GestureDrag::new();
    drag.set_button(1);
    let (view, size_now) = (visible.clone(), size.clone());
    let sender = tx.clone();
    drag.connect_drag_update(move |gesture, dx, dy| {
        let Some((x, y)) = gesture.start_point() else {
            return;
        };
        let Some(widget) = gesture.widget() else {
            return;
        };
        let (w, h) = size_now.get();
        let (x, y) = (x + dx, y + dy);
        let mut now = view.borrow_mut();
        if now.held {
            now.dragging = Some((x, y));
            let height = f64::from(widget.height());
            now.extend(&sender, (w, h), height);
            if y < 0. || y >= height {
                pull(&widget, &view, &sender, h);
            }
        } else if let (Some(a), Some(b)) = (now.anchor, now.hit(x, y, w, h)) {
            now.selection = Some((a.min(b), a.max(b)));
        }
        widget.queue_draw();
    });
    let view = visible.clone();
    let sender = tx.clone();
    drag.connect_drag_end(move |gesture, _, _| {
        let mut view = view.borrow_mut();
        view.anchor = None;
        if view.held && !view.marking {
            // Only a click. The engine need not follow its place any longer.
            view.mark(&sender, Mark::Clear);
        }
        view.held = false;
        view.dragging = None;
        if let Some(widget) = gesture.widget() {
            view.copy(&sender, &widget, true);
        }
    });
    area.add_controller(drag.clone());
    drag.group_with(&click);
    (keys, im)
}

/// Scroll while the pointer is held above or below the pane, faster further away. The
/// selection grows as other rows come under it.
fn pull(widget: &gtk::Widget, visible: &Rc<RefCell<Viewport>>, tx: &Rc<Viewer>, row: f64) {
    if tx.pulling.replace(true) {
        return;
    }
    let (view, sender) = (visible.clone(), tx.clone());
    widget.add_tick_callback(move |widget, _| {
        let height = f64::from(widget.height());
        let past = match view.borrow().dragging {
            Some((_, y)) if y < 0. => y,
            Some((_, y)) if y >= height => y - height,
            _ => {
                sender.pulling.set(false);
                return glib::ControlFlow::Break;
            }
        };
        let rows = 0.5 + (past.abs() / row / 2.).min(10.);
        let step = (rows * f64::from(ROW)) as i32;
        sender.offer(Input::Scroll(if past < 0. { -step } else { step }));
        glib::ControlFlow::Continue
    });
}

/// Movement of the view that is still to come, in rows, down when positive.
#[derive(Clone, Copy, Default)]
struct Glide {
    /// Left over from the wheel and the paging keys.
    rest: f64,
    /// Rows a second, after fingers leave a moving touchpad.
    speed: f64,
}

impl Glide {
    /// What to move `dt` seconds later, in parts of a row.
    fn step(&mut self, dt: f64) -> i32 {
        // Most of a turn of the wheel shows within a tenth of a second.
        let near = self.rest * (1. - (-dt / 0.05).exp());
        let slower = self.speed * (-dt * 4.).exp();
        // The distance covered while slowing down by that much.
        let rolled = (self.speed - slower) / 4.;
        self.speed = if slower.abs() < 1. { 0. } else { slower };
        self.rest += rolled;
        let row = f64::from(ROW);
        let parts = ((near + rolled) * row).round();
        // The last bit lands exactly, so the wheel always ends on a row.
        let parts = if self.speed == 0. && (self.rest * row - parts).abs() < row / 32. {
            (self.rest * row).round()
        } else {
            parts
        };
        self.rest -= parts / row;
        if self.speed == 0. && (self.rest * row).round() == 0. {
            self.rest = 0.;
        }
        parts as i32
    }

    fn done(&self) -> bool {
        self.rest == 0. && self.speed == 0.
    }
}

/// Continue or start moving the view, one step for each frame on screen.
fn glide(area: &impl IsA<gtk::Widget>, tx: &Rc<Viewer>, change: impl FnOnce(&mut Glide)) {
    let mut now = tx.glide.get();
    let idle = now.done();
    change(&mut now);
    if !area.settings().is_gtk_enable_animations() {
        tx.offer(Input::Scroll((now.rest * f64::from(ROW)).round() as i32));
        return;
    }
    tx.glide.set(now);
    if !idle || now.done() {
        return;
    }
    let sender = tx.clone();
    let last = Cell::new(None);
    area.add_tick_callback(move |_, clock| {
        let time = clock.frame_time();
        // A stalled window must not jump when it draws again.
        let dt = last
            .replace(Some(time))
            .map_or(1. / 60., |last| (time - last) as f64 / 1e6)
            .min(0.1);
        let mut now = sender.glide.get();
        let parts = now.step(dt);
        sender.glide.set(now);
        if parts != 0 {
            sender.offer(Input::Scroll(parts));
        }
        if now.done() {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

/// How fast fingers moved just before they left the touchpad, in rows a
/// second. Fingers that rested first leave no speed.
fn flick(moves: &VecDeque<(u32, f64)>, now: u32) -> f64 {
    let recent = || (moves.iter()).filter(|(time, _)| now.wrapping_sub(*time) <= 100);
    match recent().next() {
        Some((first, _)) if recent().count() > 1 => {
            let rows: f64 = recent().map(|(_, rows)| rows).sum();
            rows * 1000. / f64::from(now.wrapping_sub(*first).max(8))
        }
        _ => 0.,
    }
}

/// How a program on screen takes part in the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Program {
    /// It follows the mouse.
    Mouse,
    /// It fills the screen and only knows keys.
    Keys,
}

impl Viewport {
    /// Who the wheel belongs to, unless it moves the view. Shift keeps the
    /// mouse for the pane, and so does looking at earlier output.
    fn program(&self, state: gdk::ModifierType) -> Option<Program> {
        let meta = &self.frame.meta;
        if !self.frame.hand || self.frame.scrolled || state.contains(gdk::ModifierType::SHIFT_MASK)
        {
            None
        } else if meta[9] > 0 {
            Some(Program::Mouse)
        } else {
            (meta[4] != 0).then_some(Program::Keys)
        }
    }

    /// The cell under a place on the pane, from 1. Outside the grid, the
    /// nearest one.
    fn cell_under(&self, (x, y): (f64, f64), (w, h): (f64, f64)) -> (u16, u16) {
        let cell = |at: f64, size: f64, count: u16| {
            ((at / size).floor() + 1.).clamp(1., count.max(1).into()) as u16
        };
        let [cols, rows, ..] = self.frame.meta;
        (cell(x, w, cols), cell(y, h, rows))
    }
}

/// Where an event is on the pane.
fn place(event: &gdk::Event, area: &gtk::Widget) -> Option<(f64, f64)> {
    let (x, y) = event.position()?;
    let native = area.native()?;
    let (left, top) = native.surface_transform();
    let place = gtk::graphene::Point::new((x - left) as f32, (y - top) as f32);
    let place = native.compute_point(area, &place)?;
    Some((place.x().into(), place.y().into()))
}

fn modifiers(state: gdk::ModifierType) -> u8 {
    use gdk::ModifierType as Mods;
    8 * u8::from(state.contains(Mods::ALT_MASK)) + 16 * u8::from(state.contains(Mods::CONTROL_MASK))
}

/// Gives buttons and movement to a program that follows the mouse, before the
/// pane selects or pastes with them. A press decides for its whole drag.
fn pointer(
    tx: &Rc<Viewer>,
    visible: &Rc<RefCell<Viewport>>,
    size: &Size,
    links: Option<&Rc<Links>>,
) -> gtk::EventControllerLegacy {
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (sender, view, size) = (tx.clone(), visible.clone(), size.clone());
    let held = Cell::new(None);
    let last = Cell::new((0, 0));
    let links = links.map(Rc::downgrade).unwrap_or_default();
    events.connect_event(move |events, event| {
        use gdk::EventType as Type;
        let kind = event.event_type();
        if !matches!(
            kind,
            Type::ButtonPress | Type::ButtonRelease | Type::MotionNotify | Type::EnterNotify
        ) {
            return glib::Propagation::Proceed;
        }
        let Some(area) = events.widget() else {
            return glib::Propagation::Proceed;
        };
        let Some(place) = place(event, &area) else {
            return glib::Propagation::Proceed;
        };
        sender.over.set(place);
        let state = event.modifier_state();
        let ((x, y), follows, level) = {
            let view = view.borrow();
            (
                view.cell_under(place, size.get()),
                view.program(state) == Some(Program::Mouse),
                view.frame.meta[9],
            )
        };
        let send = |button: u8, up| {
            let button = button | modifiers(state);
            last.set((x, y));
            sender.offer(Input::Mouse(Mouse { button, up, x, y }))
        };
        let button = event
            .downcast_ref::<gdk::ButtonEvent>()
            .and_then(|event| u8::try_from(event.button()).ok())
            .filter(|button| (1..=3).contains(button))
            .map(|button| button - 1);
        if held.get().is_none()
            && let Some(links) = links.upgrade()
            && links.event(event, button)
        {
            return glib::Propagation::Stop;
        }
        match (kind, button, held.get()) {
            (Type::ButtonPress, Some(button), None) if follows => {
                area.grab_focus();
                view.borrow_mut().unmark();
                if view.borrow_mut().selection.take().is_some() {
                    area.queue_draw();
                }
                if send(button, false) {
                    held.set(Some(button));
                }
            }
            // Another button during a drag belongs to the program too.
            (Type::ButtonPress, _, Some(_)) => (),
            (Type::ButtonRelease, _, Some(down)) => {
                if button == Some(down) {
                    held.set(None);
                    send(down, true);
                }
            }
            (Type::MotionNotify, _, Some(down)) => {
                if level >= 2 && last.get() != (x, y) {
                    send(32 + down, false);
                }
            }
            (Type::MotionNotify, _, None) if follows && level == 3 => {
                let pressed = gdk::ModifierType::BUTTON1_MASK
                    | gdk::ModifierType::BUTTON2_MASK
                    | gdk::ModifierType::BUTTON3_MASK;
                // A selection that began with Shift is still being dragged.
                if !state.intersects(pressed) && last.get() != (x, y) {
                    send(35, false);
                }
                return glib::Propagation::Proceed;
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    events
}

/// Scrolls with the wheel or a touchpad, three rows for a turn of the wheel.
fn wheel(
    tx: &Rc<Viewer>,
    visible: &Rc<RefCell<Viewport>>,
    size: &Size,
) -> gtk::EventControllerScroll {
    use gtk::EventControllerScrollFlags as Flags;
    let scroll = gtk::EventControllerScroll::new(Flags::VERTICAL | Flags::KINETIC);
    let moves = Rc::new(RefCell::new(VecDeque::new()));
    let sender = tx.clone();
    let recent = moves.clone();
    // A touchpad moves by less than a part of a row at a time.
    let rest = Cell::new(0.);
    let owed = Cell::new(0.);
    let (view, size) = (visible.clone(), size.clone());
    scroll.connect_scroll(move |scroll, _, dy| {
        let h = size.get().1;
        let wheel = scroll.unit() != gdk::ScrollUnit::Surface;
        let state = scroll.current_event_state();
        let program = view.borrow().program(state);
        if let Some(program) = program {
            sender.glide.set(Glide::default());
            let rows = if wheel { dy * 3. } else { dy / h };
            let sum = rows
                + if owed.get() * rows < 0. {
                    0.
                } else {
                    owed.get()
                };
            // A program moves a few rows itself for each turn it is told of.
            let unit = if program == Program::Mouse { 3. } else { 1. };
            let turns = (sum / unit).trunc();
            owed.set(sum - turns * unit);
            let turns = turns as i32;
            if program == Program::Keys {
                if turns != 0 {
                    sender.offer(Input::Wheel(turns));
                }
            } else {
                let (x, y) = view.borrow().cell_under(sender.over.get(), size.get());
                let button = if turns < 0 { 64 } else { 65 } | modifiers(state);
                for _ in 0..turns.unsigned_abs().min(8) {
                    let up = false;
                    sender.offer(Input::Mouse(Mouse { button, up, x, y }));
                }
            }
            return glib::Propagation::Stop;
        }
        if wheel {
            if let Some(area) = scroll.widget() {
                glide(&area, &sender, |glide| {
                    glide.speed = 0.;
                    glide.rest += dy * 3.;
                });
            }
            return glib::Propagation::Stop;
        }
        // Fingers on the touchpad hold the view directly.
        sender.glide.set(Glide::default());
        let mut recent = recent.borrow_mut();
        recent.push_back((scroll.current_event_time(), dy / h));
        if recent.len() > 32 {
            recent.pop_front();
        }
        let parts = rest.get() + dy / h * f64::from(ROW);
        rest.set(parts.fract());
        if parts.trunc() != 0. {
            sender.offer(Input::Scroll(parts as i32));
        }
        glib::Propagation::Stop
    });
    let sender = tx.clone();
    scroll.connect_decelerate(move |scroll, _, _| {
        let moves = std::mem::take(&mut *moves.borrow_mut());
        let speed = flick(&moves, scroll.current_event_time());
        if let Some(area) = scroll.widget() {
            glide(&area, &sender, |glide| glide.speed = speed);
        }
    });
    scroll
}

/// The keys that move the view instead of reaching the program. VTE uses the
/// same ones.
fn scroll_rows(key: gdk::Key, state: gdk::ModifierType, page: u16) -> Option<i32> {
    use gdk::{Key, ModifierType as Mods};
    let relevant = Mods::SHIFT_MASK
        | Mods::ALT_MASK
        | Mods::CONTROL_MASK
        | Mods::SUPER_MASK
        | Mods::META_MASK
        | Mods::HYPER_MASK;
    if state & relevant != Mods::SHIFT_MASK {
        return None;
    }
    match key {
        Key::Page_Up | Key::KP_Page_Up => Some(-i32::from(page)),
        Key::Page_Down | Key::KP_Page_Down => Some(page.into()),
        Key::Home | Key::KP_Home => Some(i32::MIN),
        Key::End | Key::KP_End => Some(i32::MAX),
        _ => None,
    }
}

/// The key a Ctrl chord means. On a Russian or Hebrew layout the C key has no
/// Latin letter, so look for one in the other layouts set up, as VTE does.
fn latin(key: gdk::Key, code: u32, state: gdk::ModifierType) -> gdk::Key {
    let ascii = |key: &gdk::Key| key.to_unicode().map(|letter| letter.is_ascii());
    let Some(display) = gdk::Display::default() else {
        return key;
    };
    if ascii(&key) != Some(false) || !state.contains(gdk::ModifierType::CONTROL_MASK) {
        return key;
    }
    (0..4)
        .filter_map(|layout| display.translate_key(code, state, layout))
        .map(|(key, ..)| key)
        .find(|key| ascii(key) == Some(true))
        .unwrap_or(key)
}

/// The code by which the engine knows a key. A letter goes by its place, so that Ctrl
/// works on every layout. A key that does something goes by what it does, and not by its
/// place if it `types` instead: people swap Escape and Caps Lock, for one.
fn acts_as(key: gdk::Key, code: u16, types: bool) -> u16 {
    use gdk::Key;
    const NO_KEY: u16 = u16::MAX;
    match key {
        Key::Escape => 0x09,
        Key::BackSpace => 0x16,
        Key::Tab | Key::ISO_Left_Tab => 0x17,
        Key::Return => 0x24,
        Key::F1 => 0x43,
        Key::F2 => 0x44,
        Key::F3 => 0x45,
        Key::F4 => 0x46,
        Key::F5 => 0x47,
        Key::F6 => 0x48,
        Key::F7 => 0x49,
        Key::F8 => 0x4a,
        Key::F9 => 0x4b,
        Key::F10 => 0x4c,
        Key::F11 => 0x5f,
        Key::F12 => 0x60,
        Key::Home => 0x6e,
        Key::Up => 0x6f,
        Key::Page_Up => 0x70,
        Key::Left => 0x71,
        Key::Right => 0x72,
        Key::End => 0x73,
        Key::Down => 0x74,
        Key::Page_Down => 0x75,
        Key::Insert => 0x76,
        Key::Delete => 0x77,
        _ if types
            && matches!(code, 0x09 | 0x16 | 0x17 | 0x24 | 0x43..=0x4c | 0x5f | 0x60 | 0x6e..=0x77) =>
        {
            NO_KEY
        }
        _ => code,
    }
}

/// The modifiers as the engine numbers them.
fn key_modifiers(state: gdk::ModifierType) -> u16 {
    use gdk::ModifierType as Mods;
    [
        (Mods::SHIFT_MASK, 1),
        (Mods::CONTROL_MASK, 2),
        (Mods::ALT_MASK, 4),
        (Mods::LOCK_MASK, 16),
    ]
    .into_iter()
    .filter(|(mask, _)| state.contains(*mask))
    .map(|(_, number)| number)
    .sum()
}

/// What a pressed key sends, in xterm's encoding. `None` leaves the key to
/// the window. Plain text arrives through the input method instead.
fn keystroke(key: gdk::Key, state: gdk::ModifierType) -> Option<Input> {
    use gdk::{Key, ModifierType as Mods};
    if state.intersects(Mods::SUPER_MASK | Mods::META_MASK | Mods::HYPER_MASK) {
        return None;
    }
    let has = |modifier| state.contains(modifier);
    let (shift, alt, control) = (
        has(Mods::SHIFT_MASK),
        has(Mods::ALT_MASK),
        has(Mods::CONTROL_MASK),
    );
    let modifiers = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
    // Keys that end in a letter. The host picks the form of the first six
    // when they are unmodified, because programs can change it.
    let letter = match key {
        Key::Up | Key::KP_Up => b'A',
        Key::Down | Key::KP_Down => b'B',
        Key::Right | Key::KP_Right => b'C',
        Key::Left | Key::KP_Left => b'D',
        Key::Home | Key::KP_Home => b'H',
        Key::End | Key::KP_End => b'F',
        Key::F1 | Key::KP_F1 => b'P',
        Key::F2 | Key::KP_F2 => b'Q',
        Key::F3 | Key::KP_F3 => b'R',
        Key::F4 | Key::KP_F4 => b'S',
        _ => 0,
    };
    // Keys that end in a tilde, by number.
    let number = match key {
        Key::Insert | Key::KP_Insert => 2,
        Key::Delete | Key::KP_Delete => 3,
        Key::Page_Up | Key::KP_Page_Up => 5,
        Key::Page_Down | Key::KP_Page_Down => 6,
        Key::F5 => 15,
        Key::F6 => 17,
        Key::F7 => 18,
        Key::F8 => 19,
        Key::F9 => 20,
        Key::F10 => 21,
        Key::F11 => 23,
        Key::F12 => 24,
        _ => 0,
    };
    // VTE scrolls and pastes with these. Don't send them to programs.
    if modifiers == 2 && (matches!(letter, b'H' | b'F') || matches!(number, 2 | 5 | 6)) {
        return None;
    }
    let sequence = match (letter, number, modifiers) {
        (0, 0, _) => None,
        (0, n, 1) => Some(format!("\x1b[{n}~")),
        (0, n, m) => Some(format!("\x1b[{n};{m}~")),
        (b'P'..=b'S', _, 1) => Some(format!("\x1bO{}", char::from(letter))),
        (_, _, 1) => return Some(Input::Key(letter)),
        (_, _, m) => Some(format!("\x1b[1;{m}{}", char::from(letter))),
    };
    if let Some(sequence) = sequence {
        return Some(Input::Text(sequence.into_bytes()));
    }
    let mut bytes = match key {
        Key::Return | Key::KP_Enter => vec![13],
        Key::BackSpace if control => vec![8],
        Key::BackSpace => vec![127],
        Key::ISO_Left_Tab => b"\x1b[Z".to_vec(),
        Key::Tab | Key::KP_Tab if shift => b"\x1b[Z".to_vec(),
        Key::Tab | Key::KP_Tab => vec![9],
        Key::Escape => vec![27],
        _ => {
            let c = key.to_unicode()?;
            if control {
                vec![match c {
                    'a'..='z' | 'A'..='Z' | '[' | '\\' | ']' | '^' | '_' => c as u8 & 31,
                    ' ' | '@' => 0,
                    '/' => 31,
                    _ => return None,
                }]
            } else if alt && !c.is_control() {
                c.to_string().into_bytes()
            } else {
                return None;
            }
        }
    };
    if alt {
        bytes.insert(0, 27);
    }
    Some(Input::Text(bytes))
}

#[test]
fn only_shift_with_a_paging_key_moves_the_view() {
    use gdk::{Key, ModifierType as Mods};
    let shift = Mods::SHIFT_MASK;
    for (key, rows) in [
        (Key::Page_Up, -24),
        (Key::KP_Page_Down, 24),
        (Key::Home, i32::MIN),
        (Key::End, i32::MAX),
    ] {
        // Num Lock and Caps Lock do not count.
        for state in [shift, shift | Mods::LOCK_MASK] {
            assert_eq!(scroll_rows(key, state, 24), Some(rows));
        }
        for state in [Mods::empty(), shift | Mods::CONTROL_MASK, Mods::ALT_MASK] {
            assert_eq!(scroll_rows(key, state, 24), None);
        }
    }
    assert_eq!(scroll_rows(Key::Up, shift, 24), None);
}

#[test]
fn wheel_turns_add_up_and_overtake_keys_without_a_stray_wake_up() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    assert!(viewer.offer(Input::Text(b"x".to_vec())));
    viewer.input.lock().unwrap().paused = true;
    for rows in [-3, -3, 1] {
        assert!(viewer.offer(Input::Scroll(rows)));
    }
    let mut pop = || viewer.input.lock().unwrap().pop(&mut worker).unwrap();
    assert!(matches!(pop(), Some(Input::Scroll(-5))));
    assert!(matches!(pop(), Some(Input::Text(_))));
    // Opposite turns cancel, but the wake-up they sent must still be read.
    assert!(viewer.offer(Input::Scroll(-2)));
    assert!(viewer.offer(Input::Scroll(2)));
    assert!(matches!(pop(), Some(Input::Scroll(0))));
    assert!(pop().is_none());
    assert_eq!(
        worker.read(&mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn a_busy_program_loses_movement_but_never_a_release() {
    let mut inbox = Inbox::default();
    let at = |button, up, x| {
        Input::Mouse(Mouse {
            button,
            up,
            x,
            y: 1,
        })
    };
    assert!(inbox.offer(at(0, false, 1)));
    for x in 2..100 {
        assert!(inbox.offer(at(32, false, x)));
    }
    assert!(inbox.offer(Input::Wheel(-3)));
    assert!(inbox.offer(Input::Wheel(1)));
    assert_eq!(inbox.pending.len(), 3);
    assert!(matches!(
        inbox.pending[1],
        Input::Mouse(Mouse {
            button: 32,
            x: 99,
            ..
        })
    ));
    assert!(matches!(inbox.pending[2], Input::Wheel(-2)));
    while inbox.pending.len() < SLOTS {
        assert!(inbox.offer(Input::Key(b'A')));
    }
    assert!(!inbox.offer(at(32, false, 7)));
    assert!(!inbox.paused, "movement stopped the typing");
    assert!(inbox.offer(at(0, true, 7)));
    let last = inbox.pending.back();
    assert!(matches!(last, Some(Input::Mouse(Mouse { up: true, .. }))));
}

#[test]
fn the_pane_keeps_the_mouse_with_shift_or_above_the_screen() {
    use gdk::ModifierType as Mods;
    let mut view = Viewport::default();
    view.frame.hand = true;
    assert_eq!(view.program(Mods::empty()), None);
    view.frame.meta[4] = 1;
    assert_eq!(view.program(Mods::empty()), Some(Program::Keys));
    view.frame.meta[9] = 1;
    assert_eq!(view.program(Mods::CONTROL_MASK), Some(Program::Mouse));
    assert_eq!(view.program(Mods::SHIFT_MASK), None);
    view.frame.scrolled = true;
    assert_eq!(view.program(Mods::empty()), None);
    // Another device has control: the wheel and a selection are for reading here.
    (view.frame.scrolled, view.frame.hand) = (false, false);
    assert_eq!(view.program(Mods::empty()), None);
}

#[test]
fn a_place_on_the_pane_becomes_the_nearest_cell() {
    let mut view = Viewport::default();
    (view.frame.meta[0], view.frame.meta[1]) = (80, 24);
    let size = (10., 20.);
    assert_eq!(view.cell_under((0., 0.), size), (1, 1));
    assert_eq!(view.cell_under((25., 39.9), size), (3, 2));
    assert_eq!(view.cell_under((-5., 9000.), size), (1, 24));
}

#[test]
fn a_found_match_is_selected_until_the_user_or_a_new_search_changes_that() {
    let mut grid = kajo_client_core::wire::View::default();
    let meta = [1, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    let cell = vec![0, 0, 0, 1, 0, b'x', 0, 0];
    grid.apply_rows(meta, vec![(0, cell)]).unwrap();
    let row = Arc::new(PaintedRow::at(&grid, 0).unwrap());
    let frame = |found, finds| Frame {
        rows: vec![row.clone(); 3],
        meta: [10, 3, 0, 0, 0, 1, 0, 0, 0, 0],
        found,
        finds,
        ..Frame::default()
    };
    let (first, second) = ([(1, 2), (1, 4)], [(0, 2), (0, 4)]);
    let mut view = Viewport::default();
    view.accept(frame(None, 0));
    view.accept(frame(Some(first), 1));
    assert_eq!(view.selection, Some((first[0], first[1])));
    // It moves with the text, and is still there after leaving the view.
    view.accept(frame(Some(second), 1));
    assert_eq!(view.selection, Some((second[0], second[1])));
    view.accept(frame(None, 1));
    assert_eq!(view.selection, None);
    view.accept(frame(Some(first), 1));
    // The user's own selection wins over it.
    view.selection = Some(((2, 0), (2, 1)));
    view.accept(frame(Some(second), 1));
    assert_eq!(view.selection, Some(((2, 0), (2, 1))));
    view.accept(frame(Some(second), 2));
    assert_eq!(view.selection, Some((second[0], second[1])));
    view.accept(frame(None, 2));
    assert_eq!(view.selection, None);
}

#[test]
fn a_key_waits_a_moment_for_its_answer_and_no_longer() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    let key = || Input::Text(b"x".to_vec());
    // Nobody answers. The key counts all the same.
    let start = std::time::Instant::now();
    assert!(viewer.type_in(key(), false));
    let held = start.elapsed();
    assert!(
        (ECHO..Duration::from_millis(500)).contains(&held),
        "{held:?}"
    );
    // Another computer's terminal is never waited for. A busy machine may
    // still take its time, so one quick try of many is enough.
    let quick = |hosted| {
        (0..50).any(|_| {
            let start = std::time::Instant::now();
            viewer.type_in(key(), hosted) && start.elapsed() < ECHO / 2
        })
    };
    assert!(quick(true));
    // An answer ends the wait, and stays there to be read.
    worker.write_all(&[1]).unwrap();
    assert!(viewer.answered(Duration::from_secs(5)));
    assert!(quick(false));
    assert_eq!((&viewer.socket).read(&mut [0]).unwrap(), 1);
    // A closed pane has nothing to wait for either.
    drop(worker);
    assert!(viewer.answered(Duration::from_secs(5)));
}

#[test]
fn a_search_overtakes_keys_and_only_the_last_text_counts() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    assert!(viewer.offer(Input::Text(b"x".to_vec())));
    viewer.input.lock().unwrap().paused = true;
    for (text, up) in [("a", true), ("ab", true), ("ab", false)] {
        assert!(viewer.offer(Input::Find(text.into(), up)));
    }
    let mut pop = || viewer.input.lock().unwrap().pop(&mut worker).unwrap();
    assert!(matches!(pop(), Some(Input::Find(text, true)) if text == "ab"));
    assert!(matches!(pop(), Some(Input::Find(text, false)) if text == "ab"));
    assert!(matches!(pop(), Some(Input::Text(_))));
    assert!(pop().is_none());
    // Closing Find and searching for the same text again starts over.
    for text in ["ab", "", "ab"] {
        assert!(viewer.offer(Input::Find(text.into(), true)));
    }
    let mut pop = || viewer.input.lock().unwrap().pop(&mut worker).unwrap();
    assert!(matches!(pop(), Some(Input::Find(text, _)) if text.is_empty()));
    assert!(matches!(pop(), Some(Input::Find(text, _)) if text == "ab"));
    assert!(pop().is_none());
}

#[test]
fn the_view_goes_back_when_something_is_typed_not_when_it_is_sent() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    worker.set_nonblocking(true).unwrap();
    let find = |text: &str| assert!(viewer.offer(Input::Find(text.into(), true)));
    let text = |text: &str| viewer.offer(Input::Text(text.into()));
    // Reads the one byte that says there is something, once it took the last input.
    let mut take = || {
        viewer
            .input
            .lock()
            .unwrap()
            .take(&mut worker, false)
            .unwrap()
    };
    // A search after some keys overtakes them. When they are sent, the match stays.
    assert!(text("x"));
    find("a");
    assert!(matches!(take(), (true, Some(Input::Find(..)))));
    assert!(matches!(take(), (false, Some(Input::Text(_)))));
    assert!(matches!(take(), (false, None)));
    // So does the wheel. Keys after either of them end it.
    assert!(text("x"));
    assert!(viewer.offer(Input::Scroll(-3)));
    assert!(matches!(take(), (true, Some(Input::Scroll(-3)))));
    find("b");
    assert!(viewer.offer(Input::Scroll(-3)));
    assert!(text("y"));
    assert!(matches!(take(), (true, Some(Input::Text(_)))));
    assert!(matches!(take(), (false, None)));
    // The clipboard has not answered, and the worker was woken for the search.
    find("c");
    assert!(viewer.offer(Input::Paste(vec![])));
    assert!(matches!(take(), (true, Some(Input::Scroll(0)))));
    assert!(matches!(take(), (false, None)));
    assert!(viewer.update(|inbox| inbox.finish_paste(Some(b"z".to_vec()))));
    assert!(matches!(take(), (false, Some(Input::Paste(_)))));
    // Closing Find always counts.
    find("");
    assert!(text("w"));
    assert!(matches!(take(), (true, Some(Input::Find(text, _))) if text.is_empty()));
    assert!(matches!(take(), (false, Some(Input::Text(_)))));
    assert!(matches!(take(), (false, None)));
}

#[test]
fn a_new_search_drops_the_answer_and_the_scrolling_before_it() {
    let mut inbox = Inbox::default();
    let count = Matches {
        at: 1,
        total: 2,
        more: false,
    };
    assert!(inbox.tell_found(count));
    assert!(inbox.offer(Input::Scroll(-9)));
    assert!(inbox.offer(Input::Find("b".into(), true)));
    assert!(inbox.report.found.is_none() && inbox.scroll.is_none());
    // Closing Find moves nothing, so a turn of the wheel counts as ever.
    assert!(inbox.offer(Input::Scroll(-9)));
    assert!(inbox.offer(Input::Find(String::new(), true)));
    assert_eq!(inbox.scroll, Some(-9));
    assert!(!inbox.tell_found(count) && inbox.report.found.is_none());
}

#[test]
fn a_program_that_stops_reading_does_not_stop_find_and_gets_every_byte_later() {
    const BYTES: usize = 16 * CHUNK;
    let mut cmd = Command::new("/bin/sh");
    let script = format!(
        "stty raw -echo; echo needle; seq 1000; printf READY; sleep 2; head -c {BYTES} | wc -c; read end"
    );
    cmd.args(["-c", &script]);
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    wait_for(&latest, "READY");
    for _ in 0..BYTES / CHUNK {
        assert!(viewer.offer(Input::Text(vec![b'x'; CHUNK])));
    }
    let waiting = || viewer.input.lock().unwrap().pending.len();
    std::thread::sleep(Duration::from_millis(300));
    let before = waiting();
    assert!(before > 0, "the program was given everything at once");
    assert!(viewer.offer(Input::Find("needle".into(), true)));
    wait_for(&latest, "needle");
    assert_eq!(waiting(), before, "the program read before Find answered");
    // What is sent now was typed before the search, so the match stays in view.
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while waiting() > 0 {
        assert!(std::time::Instant::now() < until, "the rest was not sent");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(shows(&latest, "needle"));
    assert!(viewer.offer(Input::Scroll(i32::MAX)));
    wait_for(&latest, &BYTES.to_string());
    assert!(viewer.offer(Input::Text(b"\n".to_vec())));
    join(&viewer, worker).unwrap();
}

#[test]
fn keys_end_a_running_search_and_leave_one_that_was_asked_for_after_them() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "stty -echo; echo needle; seq 300000; printf READY; read a; printf DONE; read b; printf '\\033]2;sent\\007'; read c",
    ]);
    let (viewer, socket) = Viewer::pair().unwrap();
    assert!(viewer.offer(Input::Keep(400_000)));
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    let last = |text: &str| {
        let until = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let frame = latest.lock().unwrap().clone().unwrap_or_default();
            if frame.rows.iter().any(|row| row.text.contains(text)) {
                return;
            }
            assert!(std::time::Instant::now() < until, "no {text}");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    last("READY");
    // Type once the worker has the search and no answer yet. That takes many turns, down
    // to the oldest row, but a busy machine may be slower here than there.
    let typed_while_running = || {
        for text in ["", "needle"] {
            assert!(viewer.offer(Input::Find(text.into(), true)));
        }
        loop {
            let mut taken = false;
            let typed = viewer.update(|inbox| {
                taken = inbox.find.is_empty();
                taken && inbox.report.found.is_none() && inbox.offer(Input::Text(b"\n".to_vec()))
            });
            if taken {
                return typed;
            }
            std::thread::yield_now();
        }
    };
    assert!(
        (0..50).any(|_| typed_while_running()),
        "no search was still running"
    );
    last("DONE");
    std::thread::sleep(Duration::from_secs(1));
    let frame = latest.lock().unwrap().clone().unwrap();
    assert!(!frame.scrolled, "the search scrolled away from the prompt");
    assert!(frame.rows.iter().any(|row| row.text.contains("DONE")));
    // Keys typed before a search are sent after it. They leave the match in view.
    assert!(viewer.update(|inbox| {
        inbox.offer(Input::Text(b"\n".to_vec())) && inbox.offer(Input::Find("needle".into(), true))
    }));
    last("needle");
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while viewer.input.lock().unwrap().report.title.as_deref() != Some("sent") {
        assert!(std::time::Instant::now() < until, "the keys were not sent");
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(100));
    let frame = latest.lock().unwrap().clone().unwrap();
    assert!(frame.scrolled && frame.rows.iter().any(|row| row.text.contains("needle")));
    assert!(viewer.offer(Input::Text(b"\n".to_vec())));
    join(&viewer, worker).unwrap();
}

#[test]
fn a_drag_that_outlives_the_shell_still_copies_what_is_in_view() {
    use kajo_client_core::view::Run;
    let (viewer, _socket) = Viewer::pair().unwrap();
    let run = |text: &str| Run {
        x: 0,
        text: text.into(),
        span: None,
        flags: 0,
        fg: None,
        bg: None,
    };
    let row = |text: &str| {
        Arc::new(PaintedRow {
            text: text.into(),
            widths: "0".repeat(text.len()),
            runs: vec![run(text)],
        })
    };
    let mut frame = Frame {
        view: 1,
        rows: vec![row("first"), row("other")],
        ..Default::default()
    };
    frame.meta[..2].copy_from_slice(&[5, 2]);
    let drag = || {
        let mut view = Viewport {
            frame: frame.clone(),
            anchor: Some((0, 1)),
            ..Default::default()
        };
        let at = [(0, 1); 2];
        assert!(view.mark(
            &viewer,
            Mark::From {
                view: 1,
                at,
                text: None
            }
        ));
        view.dragging = Some((15., 25.));
        view.extend(&viewer, (10., 20.), 40.);
        assert!(view.marking && view.marks == 2);
        assert_eq!(view.whole(), None, "the engine has not answered");
        view
    };
    // The answer never comes, so nobody knows what is selected.
    let mut view = drag();
    view.alone();
    assert_eq!((view.marking, view.whole()), (false, None));
    // The answer is there, and the pointer moves on after the end.
    let mut late = drag();
    let mut view = drag();
    view.frame.marks = 2;
    view.beyond = true;
    view.alone();
    assert!(view.marking, "it let go of an answer");
    viewer.input.lock().unwrap().gone = true;
    view.dragging = Some((35., 25.));
    view.extend(&viewer, (10., 20.), 40.);
    assert_eq!(view.whole().as_deref(), Some("irst\nothe"));
    assert_eq!(view.marks, 2);
    // There is no answer, and the last output took the place where the drag began.
    late.anchor = None;
    late.dragging = Some((35., 25.));
    late.extend(&viewer, (10., 20.), 40.);
    assert_eq!((late.marking, late.whole()), (false, None));
}

#[test]
fn a_scrolled_view_keeps_its_place_and_colours_until_something_is_typed() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        r"stty -echo; for i in $(seq 100); do printf '\033[31mrow %d\033[m\n' $i; done
        printf READY; read a; seq 1000 1040; printf MORE; read b; printf DONE; read c",
    ]);
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    let top = |frame: &Frame| frame.rows[0].text.trim_end().to_owned();
    let after = |test: &dyn Fn(&Frame) -> bool| {
        let until = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let frame = latest.lock().unwrap().clone().unwrap_or_default();
            if !frame.rows.is_empty() && test(&frame) {
                return frame;
            }
            assert!(std::time::Instant::now() < until, "no such frame");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let live = after(&|f| f.rows.iter().any(|r| r.text.contains("READY")));
    assert!(!live.scrolled);
    assert_eq!(top(&live), "row 78");

    assert!(viewer.offer(Input::Scroll(-2 * ROW)));
    let up = after(&|f| f.scrolled);
    assert_eq!(top(&up), "row 76");
    assert_eq!(up.meta[5], 0, "the cursor is below the view");
    assert!(up.rows[0].runs[0].fg.is_some(), "history keeps its colours");

    // A selection that the engine holds stays, and is all there when it is copied.
    let mut held = Viewport {
        frame: up.clone(),
        ..Default::default()
    };
    let (view, at) = (up.view, [(0, 0), (0, 2)]);
    assert!(held.mark(
        &viewer,
        Mark::From {
            view,
            at,
            text: Some("row".into()),
        }
    ));
    held.marking = true;
    held.accept(after(&|f| f.marks == 1));
    assert_eq!(held.selection, Some((at[0], at[1])));
    assert_eq!(held.whole().as_deref(), Some("row"));
    viewer.offer(Input::Scroll(-20 * ROW));
    let older = after(&|f| top(f) == "row 56");
    held.accept(older.clone());
    assert_eq!(held.selection, Some(((20, 0), (20, 2))));
    (held.anchor, held.dragging) = (Some((20, 2)), Some((0., -5.)));
    held.extend(&viewer, (10., 20.), 480.);
    // A frame from before that says nothing about it.
    held.accept(older);
    assert_eq!(held.selection, Some(((0, 0), (20, 2))));
    held.accept(after(&|f| f.marks == 2));
    assert_eq!(held.selection, Some(((0, 0), (20, 2))));
    // Only the engine is asked for the text. There is none here yet.
    assert!(!held.beyond && held.whole().unwrap().starts_with("row 56\nrow 57"));
    viewer.offer(Input::Scroll(5 * ROW));
    // The drag began on a row that shows something else now.
    held.accept(after(&|f| top(f) == "row 61"));
    assert!(held.marking && held.anchor.is_none());
    assert_eq!((held.beyond, held.whole()), (true, None));
    viewer.offer(Input::Copy {
        primary: true,
        copy: 7,
    });
    let told = || std::mem::take(&mut viewer.input.lock().unwrap().report.copied);
    let until = std::time::Instant::now() + Duration::from_secs(3);
    let copied = loop {
        match told().pop() {
            Some(copied) => break copied,
            None => assert!(std::time::Instant::now() < until, "no text"),
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let rows: Vec<_> = (56..76).map(|i| format!("row {i}")).collect();
    let text = rows.join("\n") + "\nrow";
    assert_eq!((copied.primary, &copied.text), (true, &text));
    // It is of this selection, and not of one that is made before it comes.
    held.marks += 1;
    let marks = held.marks;
    assert_eq!(copied.copy, 7);
    held.hear(copied);
    assert_eq!(held.whole(), None);
    held.hear(Copied {
        primary: true,
        marks,
        copy: 8,
        text: text.clone(),
    });
    assert_eq!(held.whole(), Some(text));

    // Another place shows other rows, so a selection of only the screen goes.
    let mut view = Viewport {
        frame: up,
        selection: Some(((0, 0), (1, 5))),
        ..Default::default()
    };
    viewer.offer(Input::Scroll(i32::MIN));
    let first = after(&|f| top(f) == "row 1");
    view.accept(first);
    assert!(view.selection.is_none());

    // Typing returns to the running screen, which answers.
    assert!(viewer.offer(Input::Text(vec![b'\n'])));
    let end = after(&|f| f.rows.iter().any(|r| r.text.contains("MORE")));
    assert!(!end.scrolled);
    assert_eq!(end.meta[5], 1);

    // Half a row up, a row more comes with the frame and the cursor is on it.
    assert!(viewer.offer(Input::Scroll(-ROW / 2)));
    let half = after(&|f| f.part > 0);
    assert_eq!((half.part, half.rows.len()), (128, 25));
    assert_eq!((half.meta[3], half.meta[5]), (24, 1));
    assert!(half.scrolled);
    for (y, row) in end.rows.iter().enumerate() {
        assert_eq!(half.rows[y + 1].text, row.text);
    }
    // Another half ends on a row again.
    assert!(viewer.offer(Input::Scroll(-ROW / 2)));
    let whole = after(&|f| f.scrolled && f.part == 0);
    assert_eq!(whole.rows.len(), 24);
    assert_eq!(whole.rows[0].text, half.rows[0].text);

    // The end stops the view: scrolling past it is not remembered.
    assert!(viewer.offer(Input::Scroll(50 * ROW)));
    assert!(viewer.offer(Input::Text(vec![b'\n'])));
    after(&|f| f.rows.iter().any(|r| r.text.contains("DONE")));
    viewer.socket.shutdown(Shutdown::Both).unwrap();
    worker.join().unwrap().unwrap();
}

#[test]
fn output_does_not_move_a_scrolled_view_or_drop_its_selection() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "seq 100; sleep 1; seq 1000 1040; exec sleep 3"]);
    let mut direct = Direct::spawn(cmd).unwrap();
    let frame = |direct: &mut Direct| {
        let cut = direct.present().unwrap();
        let rows = (0..cut.grid.rows.len())
            .map(|y| Arc::new(PaintedRow::at(cut.grid, y).unwrap()))
            .collect();
        let meta = cut.grid.meta;
        Frame {
            rows,
            meta,
            scrolled: cut.scrolled,
            ..Default::default()
        }
    };
    let pump = |direct: &mut Direct, for_: u64| {
        let until = std::time::Instant::now() + Duration::from_millis(for_);
        while std::time::Instant::now() < until {
            direct.pump(Duration::from_millis(20)).unwrap();
        }
    };
    pump(&mut direct, 400);
    assert!(direct.scroll(-10 * ROW).unwrap());
    let before = frame(&mut direct);
    let mut view = Viewport {
        selection: Some(((0, 0), (1, 1))),
        frame: before.clone(),
        ..Default::default()
    };
    let copied = view.text();
    pump(&mut direct, 1200);
    let after = frame(&mut direct);
    assert!(after.meta[8] > before.meta[8], "no new output");
    let text = |f: &Frame| f.rows.iter().map(|r| r.text.clone()).collect::<Vec<_>>();
    assert_eq!(text(&before), text(&after));
    view.accept(after);
    assert_eq!(view.text(), copied);

    // Back at the end, the cursor returns.
    assert!(direct.scroll(i32::MAX).unwrap());
    assert!(!direct.scroll(1).unwrap(), "already at the end");
    let live = frame(&mut direct);
    assert!(text(&live).iter().any(|r| r.trim_end() == "1040"));
    assert_eq!(live.meta[5], 1);
}

#[test]
fn dropping_the_oldest_rows_repaints_a_view_that_shows_them() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "seq 60000; read a; seq 100000 160000; exec sleep 5"]);
    let mut direct = Direct::spawn(cmd).unwrap();
    fn rows(direct: &mut Direct) -> Vec<String> {
        let cut = direct.present().unwrap();
        (0..cut.grid.rows.len())
            .map(|y| PaintedRow::at(cut.grid, y).unwrap().text)
            .collect()
    }
    let settle = |direct: &mut Direct| while direct.pump(Duration::from_millis(300)).unwrap() {};
    settle(&mut direct);
    assert!(direct.scroll(i32::MIN).unwrap());
    let before = rows(&mut direct);
    assert_eq!(direct.try_input(b"\n").unwrap(), 1);
    settle(&mut direct);
    let updated = rows(&mut direct);
    assert_ne!(before, updated, "the oldest rows are still there");
    // Moving away and back reads every row again.
    assert!(direct.scroll(ROW).unwrap() && direct.scroll(-ROW).unwrap());
    assert_eq!(updated, rows(&mut direct));
}

#[test]
fn a_glide_covers_its_distance_exactly_at_any_frame_rate() {
    for hz in [30., 60., 144.] {
        for rows in [3., -3., 24., -45.] {
            let mut glide = Glide {
                rest: rows,
                speed: 0.,
            };
            let (mut moved, mut time) = (0, 0.);
            while !glide.done() {
                let step = glide.step(1. / hz);
                assert!(f64::from(step) * rows >= 0., "moved back");
                moved += step;
                time += 1. / hz;
                assert!(time < 1., "still moving");
            }
            assert_eq!(moved, rows as i32 * ROW, "at {hz} Hz");
        }
        // A flick slows down and stops. The speed is 40 rows a second.
        let mut glide = Glide {
            rest: 0.,
            speed: 40.,
        };
        let mut steps = vec![];
        while !glide.done() {
            steps.push(glide.step(1. / hz));
            assert!(steps.len() < 2 * hz as usize, "never stops");
        }
        let rows = f64::from(steps.iter().sum::<i32>()) / f64::from(ROW);
        assert!((9. ..=10.5).contains(&rows), "{rows} rows at {hz} Hz");
        assert!(steps[0] > steps[steps.len() / 2]);
    }
}

#[test]
fn only_fingers_that_are_still_moving_leave_a_speed() {
    let moves: VecDeque<_> = (0..20).map(|i| (1000 + i * 10, 0.5)).collect();
    let speed = flick(&moves, 1200);
    assert!((45. ..=55.).contains(&speed), "{speed}");
    assert_eq!(flick(&moves, 1400), 0.);
    assert_eq!(flick(&VecDeque::new(), 1400), 0.);
}

#[test]
fn typing_stops_a_glide() {
    let (viewer, _worker) = Viewer::pair().unwrap();
    let moving = Glide {
        rest: 4.,
        speed: 9.,
    };
    viewer.glide.set(moving);
    viewer.offer(Input::Resize(90, 20));
    assert!(!viewer.glide.get().done());
    viewer.offer(Input::Text(b"x".to_vec()));
    assert!(viewer.glide.get().done());
}

#[test]
fn a_program_that_asks_gets_the_colours_of_the_pane() {
    let mut cmd = Command::new("/bin/sh");
    let ask = "printf '\\033]11;?\\007'; head -c 24 | tail -c 20 | head -c 19";
    cmd.arg("-c").arg(format!(
        "stty raw -echo; {ask}; printf ,; head -c 1 >/dev/null; {ask}; printf ,"
    ));
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    // As a pane does at once, and again for every other theme.
    assert!(viewer.offer(Input::Theme([[1; 3], [0x19, 0x18, 0x16], [2; 3]])));
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    let wait = |wanted: &str| {
        let until = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let shown =
                (latest.lock().unwrap().as_ref()).map_or(String::new(), |f| f.rows[0].text.clone());
            if shown.trim_end() == wanted {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "{shown:?}, not {wanted:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let ink = ";rgb:1919/1818/1616,";
    wait(ink);
    assert!(viewer.offer(Input::Theme([[1; 3], [0xf2, 0xe8, 0xd5], [2; 3]])));
    assert!(viewer.offer(Input::Text(b"x".to_vec())));
    wait(&format!("{ink};rgb:f2f2/e8e8/d5d5,"));
    drop(viewer);
    worker.join().unwrap().unwrap();
}

#[test]
fn a_program_that_asks_at_once_gets_the_theme_of_the_settings() {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(
        "stty raw -echo; printf '\\033]11;?\\007'; head -c 24 | tail -c 20 | head -c 19; printf ,",
    );
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    assert!(viewer.offer(Input::Theme([[1; 3], [0xf2, 0xe8, 0xd5], [2; 3]])));
    let worker = std::thread::spawn(move || {
        let direct = Direct::spawn(cmd)?;
        // The question is there before the worker looks for the first time.
        std::thread::sleep(Duration::from_millis(200));
        serve(direct, rx, output, socket)
    });
    let until = std::time::Instant::now() + Duration::from_secs(3);
    let shown =
        || (latest.lock().unwrap().as_ref()).map_or(String::new(), |f| f.rows[0].text.clone());
    while shown().trim_end() != ";rgb:f2f2/e8e8/d5d5," {
        assert!(std::time::Instant::now() < until, "{:?}", shown());
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(viewer);
    worker.join().unwrap().unwrap();
}

#[test]
fn the_number_of_rows_to_keep_can_change_while_a_shell_runs() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "stty -echo; read a; seq 30000; printf FULL; read b; seq 200; printf OFF; read c",
    ]);
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    let rows = || latest.lock().unwrap().as_ref().map_or(0, |f| f.meta[8]);
    let wait = |test: &dyn Fn(u16) -> bool| {
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !test(rows()) {
            assert!(std::time::Instant::now() < until, "{} rows", rows());
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    assert!(viewer.offer(Input::Keep(10_000)));
    assert!(viewer.offer(Input::Text(vec![b'\n'])));
    wait_for(&latest, "FULL");
    wait(&|rows| (9000..12_000).contains(&rows));
    // Fewer rows go at once, under a view that shows them.
    assert!(viewer.offer(Input::Scroll(i32::MIN)));
    assert!(viewer.offer(Input::Keep(2000)));
    wait(&|rows| (1000..4000).contains(&rows));
    // None at all leaves nothing to scroll to.
    assert!(viewer.offer(Input::Keep(0)));
    assert!(viewer.offer(Input::Text(vec![b'\n'])));
    wait_for(&latest, "OFF");
    wait(&|rows| rows == 0);
    viewer.socket.shutdown(Shutdown::Both).unwrap();
    worker.join().unwrap().unwrap();
}

#[test]
fn a_bell_is_reported_but_not_the_one_that_ends_a_title() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        r"printf '\033]0;name\007'; read a; printf '\a\a'; read b",
    ]);
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    let wait = |test: &dyn Fn(&Report) -> bool| {
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !test(&viewer.input.lock().unwrap().report) {
            assert!(std::time::Instant::now() < until, "no such report");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait(&|report| report.title.as_deref() == Some("name"));
    assert!(!viewer.input.lock().unwrap().report.bell);
    assert!(viewer.offer(Input::Text(vec![b'\n'])));
    wait(&|report| report.bell);
    let report = std::mem::take(&mut viewer.input.lock().unwrap().report);
    assert_eq!(report.events().filter(|e| *e == Event::Bell).count(), 1);
    viewer.socket.shutdown(Shutdown::Both).unwrap();
    worker.join().unwrap().unwrap();
}

#[test]
fn composed_text_belongs_to_no_key() {
    use gdk::Key;
    for (key, text, own) in [
        (Key::a, "a", true),
        (Key::A, "A", true),
        (Key::hebrew_shin, "ש", true),
        (Key::space, " ", true),
        // What a dead key and Compose made, and a word that Ctrl+J ended.
        (Key::e, "é", false),
        (Key::j, "한", false),
        (Key::a, "aa", false),
        (Key::Return, "n", false),
    ] {
        assert_eq!(types(key, text), own, "{key:?} {text}");
    }
}

#[test]
fn a_whole_key_counts_as_typing_and_its_release_is_never_lost() {
    let press = |action| {
        Input::Press(Press {
            code: 36,
            acts_as: 36,
            mods: 1,
            text: String::new(),
            plain: 13,
            action,
            otherwise: None,
        })
    };
    let mut inbox = Inbox {
        access: Access::Writable,
        ..Default::default()
    };
    // Typing returns to the running screen. Letting go of a key does not.
    inbox.offer(press(0));
    assert!(!inbox.home);
    inbox.offer(press(1));
    assert!(inbox.home);
    while !inbox.full() {
        assert!(inbox.offer(press(1)));
    }
    assert_eq!(inbox.pending.len(), SLOTS * KEYS);
    assert!(inbox.offer(press(0)) && !inbox.paused);
    assert_eq!(inbox.pending.len(), SLOTS * KEYS + 1);
    assert!(!inbox.offer(press(1)) && inbox.paused);
    // Typing waits now, but what went down before still goes up.
    assert!(inbox.offer(press(0)));
    let mouse = |up| {
        Input::Mouse(Mouse {
            button: 0,
            up,
            x: 1,
            y: 1,
        })
    };
    assert!(inbox.offer(mouse(true)) && !inbox.offer(mouse(false)));
    assert!(!inbox.offer(press(2)) && !inbox.offer(Input::Text(b"x".to_vec())));
    assert_eq!(inbox.pending.len(), SLOTS * KEYS + 3);
}

#[test]
fn a_key_is_held_from_an_accepted_press_until_it_goes_up_or_the_keyboard_leaves() {
    let (viewer, _socket) = Viewer::pair().unwrap();
    let press = |code| {
        Input::Press(Press {
            code,
            acts_as: code + 100,
            mods: 0,
            text: String::new(),
            plain: code.into(),
            action: 1,
            otherwise: None,
        })
    };
    let ups = || {
        let mut inbox = viewer.input.lock().unwrap();
        let mut codes: Vec<_> = (inbox.pending.drain(..))
            .filter_map(|input| match input {
                Input::Press(press) if press.action == 0 => {
                    assert_eq!(press.acts_as, press.code + 100);
                    Some((press.code, press.plain))
                }
                _ => None,
            })
            .collect();
        codes.sort_unstable();
        codes
    };
    {
        let mut inbox = viewer.input.lock().unwrap();
        inbox.access = Access::Writable;
        inbox.paused = true;
    }
    // Its press was refused, so there is nothing to let go of.
    assert!(!viewer.type_in(press(9), true));
    viewer.let_go();
    assert_eq!(ups(), []);
    viewer.input.lock().unwrap().paused = false;
    assert!(viewer.type_in(press(1), true) && viewer.type_in(press(2), true));
    assert!(viewer.type_in(press(3), true));
    viewer.release(1, gdk::ModifierType::empty());
    assert_eq!(ups(), [(1, 1)]);
    viewer.let_go();
    assert_eq!(ups(), [(2, 2), (3, 3)]);
    viewer.let_go();
    assert_eq!(ups(), []);
    // The queue hears of it also while no program asks: one that does may come.
    assert!(viewer.type_in(press(4), true));
    viewer.input.lock().unwrap().keyboard = 0;
    viewer.let_go();
    assert_eq!(ups(), [(4, 4)]);
    assert!(viewer.held.borrow().is_empty());
}

#[test]
fn a_host_finds_out_for_each_key_that_is_not_text_how_the_program_wants_it() {
    let (viewer, _socket) = Viewer::pair().unwrap();
    for (keyboard, whole_keys, goes) in [
        (0, false, [false, false]),
        // The screen can be older than what the program asked for.
        (0, true, [false, true]),
        (1, true, [true, true]),
        (1, false, [true, true]),
    ] {
        let mut inbox = viewer.input.lock().unwrap();
        (inbox.keyboard, inbox.whole_keys) = (keyboard, whole_keys);
        drop(inbox);
        assert_eq!([true, false].map(|text| viewer.goes_whole(text)), goes);
    }
}

#[test]
fn a_program_that_stopped_asking_for_whole_keys_gets_the_usual_bytes() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "stty raw -echo; printf READY; head -c 4 | od -An -tx1; read end",
    ]);
    let (viewer, socket) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let (rx, output) = (viewer.input.clone(), latest.clone());
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    let shows = |text: &str| {
        let until = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let frame = latest.lock().unwrap().clone().unwrap_or_default();
            if frame.rows.iter().any(|row| row.text.contains(text)) {
                return;
            }
            assert!(std::time::Instant::now() < until, "no {text}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    shows("READY");
    // As sent while the last frame still said that a program wants them.
    let press = |code, text: &str, action, otherwise: Option<Input>| {
        viewer.offer(Input::Press(Press {
            code,
            acts_as: code,
            mods: 0,
            text: text.into(),
            plain: 0,
            action,
            otherwise: otherwise.map(Box::new),
        }))
    };
    assert!(press(53, "x", 1, Some(Input::Text(b"x".to_vec()))));
    assert!(press(53, "", 0, None));
    assert!(press(111, "", 1, Some(Input::Key(b'A'))));
    shows("78 1b 5b 41");
    assert!(viewer.offer(Input::Text(b"\n".to_vec())));
    join(&viewer, worker).unwrap();
}

#[test]
fn keys_send_what_xterm_sends() {
    use gdk::{Key, ModifierType as Mods};
    let none = Mods::empty();
    let (shift, alt, control) = (Mods::SHIFT_MASK, Mods::ALT_MASK, Mods::CONTROL_MASK);
    let sent = |key, state| match keystroke(key, state) {
        Some(Input::Text(bytes)) => Some(bytes),
        Some(Input::Key(key)) => Some(vec![b'<', key, b'>']),
        Some(_) => panic!("a key only sends keys and text"),
        None => None,
    };
    for (key, state, expected) in [
        // Lock keys are not modifiers.
        (Key::Up, Mods::LOCK_MASK, "<A>"),
        (Key::Down, none, "<B>"),
        (Key::Right, none, "<C>"),
        (Key::KP_Left, none, "<D>"),
        (Key::Home, none, "<H>"),
        (Key::KP_End, none, "<F>"),
        (Key::Right, control, "\x1b[1;5C"),
        (Key::Up, shift, "\x1b[1;2A"),
        (Key::Left, alt, "\x1b[1;3D"),
        (Key::Home, control | shift, "\x1b[1;6H"),
        (Key::Insert, none, "\x1b[2~"),
        (Key::Delete, none, "\x1b[3~"),
        (Key::KP_Delete, control, "\x1b[3;5~"),
        (Key::Delete, shift, "\x1b[3;2~"),
        (Key::Page_Up, none, "\x1b[5~"),
        (Key::Page_Down, none, "\x1b[6~"),
        (Key::F1, none, "\x1bOP"),
        (Key::F2, none, "\x1bOQ"),
        (Key::F3, none, "\x1bOR"),
        (Key::F4, none, "\x1bOS"),
        (Key::F4, shift, "\x1b[1;2S"),
        (Key::F5, none, "\x1b[15~"),
        (Key::F6, none, "\x1b[17~"),
        (Key::F7, none, "\x1b[18~"),
        (Key::F8, none, "\x1b[19~"),
        (Key::F9, none, "\x1b[20~"),
        (Key::F10, none, "\x1b[21~"),
        (Key::F11, none, "\x1b[23~"),
        (Key::F12, control | alt, "\x1b[24;7~"),
        (Key::Return, none, "\r"),
        (Key::KP_Enter, alt, "\x1b\r"),
        (Key::BackSpace, none, "\x7f"),
        (Key::BackSpace, alt, "\x1b\x7f"),
        (Key::BackSpace, control, "\x08"),
        (Key::Tab, none, "\t"),
        (Key::ISO_Left_Tab, shift, "\x1b[Z"),
        (Key::Escape, none, "\x1b"),
        (Key::b, alt, "\x1bb"),
        (Key::B, alt | shift, "\x1bB"),
        (Key::period, alt, "\x1b."),
        (Key::eacute, alt, "\x1bé"),
        (Key::c, control, "\x03"),
        (Key::C, control | shift, "\x03"),
        (Key::x, control | alt, "\x1b\x18"),
        (Key::space, control, "\0"),
        (Key::bracketleft, control, "\x1b"),
        (Key::bracketright, control, "\x1d"),
        (Key::backslash, control, "\x1c"),
        (Key::underscore, control | shift, "\x1f"),
        (Key::slash, control, "\x1f"),
    ] {
        let sent = sent(key, state).map(|bytes| String::from_utf8(bytes).unwrap());
        assert_eq!(sent.as_deref(), Some(expected), "{key:?} {state:?}");
    }
    for (key, state) in [
        (Key::a, none),
        (Key::A, shift),
        (Key::Shift_L, none),
        (Key::Alt_L, alt),
        (Key::_1, control),
        (Key::c, Mods::SUPER_MASK),
        (Key::Left, Mods::SUPER_MASK),
        (Key::Page_Up, shift),
        (Key::Page_Down, shift),
        (Key::Home, shift),
        (Key::End, shift),
        (Key::Insert, shift),
    ] {
        assert_eq!(sent(key, state), None, "{key:?} {state:?}");
    }
}

fn open(source: Source, look: Look, notify: impl Fn(Event) + 'static) -> Result<Pane> {
    let hosted = matches!(source, Source::Attached(_));
    let closed = Rc::new(Cell::new(false));
    let silent = closed.clone();
    let notify: Rc<dyn Fn(Event)> = Rc::new(move |event| {
        if !silent.get() {
            notify(event);
        }
    });
    let area: gtk::DrawingArea = Screen::new(if hosted {
        "Hosted terminal"
    } else {
        "Terminal"
    })
    .upcast();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let resume =
        gtk::Button::with_label("Input paused: check the incomplete line. Resume (Ctrl+Shift+R)");
    resume.set_visible(false);
    resume.set_focusable(false);
    content.append(&resume);
    let layers = gtk::Overlay::new();
    layers.set_child(Some(&area));
    content.append(&layers);
    let theme = Input::Theme([look.text, look.ground, look.cursor]);
    let mut view = Viewport {
        look,
        ..Viewport::default()
    };
    let cell: Size = Rc::new(Cell::new(view.face.measure(&area, 1.)));
    let visible = Rc::new(RefCell::new(view));
    let latest = Latest::default();
    let output = latest.clone();
    let (viewer, socket) = Viewer::pair()?;
    let tx = Rc::new(viewer);
    let rx = tx.input.clone();
    if hosted {
        let mut inbox = rx.lock().unwrap();
        (inbox.access, inbox.hosted) = (Access::Connecting, true);
    }
    tx.offer(theme);
    let owner = std::thread::spawn(move || run(source, rx, output, socket));
    let sender = tx.clone();
    let size = cell.clone();
    area.connect_resize(move |_, width, height| {
        sender.fit((width, height), size.get());
    });
    let (keys, im) = clipboard_controls(&area, &visible, &tx, &resume, &cell);
    let blink = Blink::new(&area, &visible);
    blink.hear_keys(&area);
    let (view, blinks) = (visible.clone(), Rc::downgrade(&blink));
    let input = tx.input.clone();
    area.connect_has_focus_notify(move |area| {
        let writable = input.lock().unwrap().access == Access::Writable;
        view.borrow_mut().hollow = !(writable && area.has_focus());
        if let Some(blink) = blinks.upgrade() {
            blink.wake();
        }
        area.queue_draw();
    });
    let bar = Bar::new(&area, &visible, &tx);
    layers.add_overlay(&bar.widget);
    area.add_controller(wheel(&tx, &visible, &cell));
    let links = (!hosted).then(|| {
        let links = Links::new(&area, &visible, &tx, &cell, notify.clone());
        layers.add_overlay(&links.hint);
        links
    });
    area.add_controller(pointer(&tx, &visible, &cell, links.as_ref()));
    let sender = tx.clone();
    resume.connect_clicked(move |button| {
        sender.input.lock().unwrap().paused = false;
        button.set_visible(false);
    });
    let sender = tx.clone();
    let banner = resume.clone();
    let typing = keys.downgrade();
    let tell = notify.clone();
    im.connect_commit(move |_, s| {
        if sender.watches() {
            return tell(sender.only_watches());
        }
        if sender.input.lock().unwrap().access != Access::Writable {
            gdk::Display::default().unwrap().beep();
            return;
        }
        let accepted = if s.len() > CHUNK {
            sender.input.lock().unwrap().paused = true;
            false
        } else {
            let mut input = Input::Text(s.as_bytes().to_vec());
            // An input method that answers later has no key to tell of. Nor has text
            // that it made from several keys, whichever one ended it.
            let event = typing.upgrade().and_then(|keys| keys.current_event());
            if let Some(event) = event
                .as_ref()
                .and_then(|e| e.downcast_ref::<gdk::KeyEvent>())
                && event.event_type() == gdk::EventType::KeyPress
                && types(event.keyval(), s)
                && sender.goes_whole(true)
            {
                input = sender.whole(event, gdk::Key::VoidSymbol, s, input);
            }
            sender.type_in(input, hosted)
        };
        if !accepted {
            banner.set_visible(true);
            gdk::Display::default().unwrap().beep();
        }
    });
    let tap = Rc::new(Tap::default());
    let (begun, viewer, tell) = (tap.clone(), tx.clone(), notify.clone());
    let forget: Rc<dyn Fn()> = Rc::new(move || {
        if begun.forget() && viewer.watches() {
            tell(viewer.only_watches());
        }
    });
    forget_composed(&im, &forget);
    let sender = tx.clone();
    let tell = notify.clone();
    let screen = visible.clone();
    if hosted {
        // Before the input method, which keeps some keys to itself.
        let all = gtk::EventControllerKey::new();
        all.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (pressed, viewer, tell) = (tap.clone(), tx.clone(), notify.clone());
        all.connect_key_pressed(move |all, key, code, state| {
            let event = all.current_event();
            let event = event.and_then(|e| e.downcast::<gdk::KeyEvent>().ok());
            // Also a shortcut that no other handler tells of.
            if !event.is_some_and(|key| key.is_modifier())
                && pressed.press(code, viewer.watches() && takes_over(key, state))
                && viewer.watches()
            {
                tell(viewer.only_watches());
            }
            glib::Propagation::Proceed
        });
        let (released, viewer, tell) = (tap.clone(), tx.clone(), notify.clone());
        all.connect_key_released(move |_, _, code, _| match released.release(code) {
            Tapped::Nothing => (),
            Tapped::Once if viewer.watches() => tell(Event::Again),
            Tapped::Kept if viewer.watches() => tell(viewer.only_watches()),
            Tapped::Once | Tapped::Kept => (),
            Tapped::Takes => {
                viewer.take_over();
            }
        });
        area.add_controller(all);
    }
    let pressed = tap.clone();
    keys.connect_key_pressed(move |controller, key, code, state| {
        use gdk::Key;
        let key = latin(key, code, state);
        if hosted
            && matches!(key, Key::D | Key::d)
            && state.contains(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
        {
            tell(Event::Detach);
            return glib::Propagation::Stop;
        }
        // Also after the end.
        let (view, page) = {
            let screen = screen.borrow();
            (screen.frame.view, screen.frame.meta[1])
        };
        if (!hosted || view != 0)
            && let Some(rows) = scroll_rows(key, state, page)
        {
            match controller.widget() {
                Some(area) if rows.abs_diff(0) < u32::from(u16::MAX) => {
                    glide(&area, &sender, |glide| glide.rest += f64::from(rows));
                }
                _ => {
                    sender.glide.set(Glide::default());
                    sender.offer(Input::Scroll(rows));
                }
            }
            return glib::Propagation::Stop;
        }
        if sender.watches() {
            let event = controller.current_event();
            let event = event.and_then(|e| e.downcast::<gdk::KeyEvent>().ok());
            pressed.pass(code);
            if pressed.taking.get().is_none() && !event.is_some_and(|key| key.is_modifier()) {
                tell(sender.only_watches());
            }
            return glib::Propagation::Stop;
        }
        if sender.input.lock().unwrap().access != Access::Writable {
            return glib::Propagation::Stop;
        }
        if matches!(key, Key::R | Key::r)
            && state.contains(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
        {
            let mut queue = sender.input.lock().unwrap();
            if queue.paused {
                queue.paused = false;
                drop(queue);
                resume.set_visible(false);
                return glib::Propagation::Stop;
            }
        }
        let Some(mut input) = keystroke(key, state) else {
            return glib::Propagation::Proceed;
        };
        let event = controller.current_event();
        if let Some(event) = event
            .as_ref()
            .and_then(|e| e.downcast_ref::<gdk::KeyEvent>())
            && sender.goes_whole(false)
        {
            input = sender.whole(event, key, "", input);
        }
        if !sender.type_in(input, hosted) {
            resume.set_visible(true);
            gdk::Display::default().unwrap().beep();
        }
        glib::Propagation::Stop
    });
    let sender = tx.clone();
    keys.connect_key_released(move |_, _, code, state| {
        sender.release(code, state);
    });
    let sender = tx.clone();
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(move |_| {
        sender.let_go();
        forget();
    });
    area.add_controller(focus);
    let finished = Cell::new(false);
    let tell = notify.clone();
    let (view, blinks) = (visible.clone(), Rc::downgrade(&blink));
    let input = tx.input.clone();
    let finish = Rc::new(move || {
        if !finished.replace(true) {
            // The engine of a shell that ended stays, and answers.
            if input.lock().unwrap().gone {
                view.borrow_mut().alone();
            }
            if let Some(blink) = blinks.upgrade() {
                blink.end();
            }
            tell(Event::Finished);
        }
    });
    let screen = visible.clone();
    let size = cell.clone();
    let context = im.clone();
    let input = tx.input.clone();
    let hears = Rc::<Listeners>::default();
    let (view, widget) = (visible.clone(), area.clone());
    hears.copied.replace(Some(Box::new(move |copied| {
        let widget = widget.upcast_ref();
        Copies::of(widget).put(widget, copied.primary, copied.copy, &copied.text);
        view.borrow_mut().hear(copied);
    })));
    let shows = links.as_ref().map(Rc::downgrade).unwrap_or_default();
    let answers = shows.clone();
    hears.linked.replace(Some(Box::new(move |link| {
        if let Some(links) = answers.upgrade() {
            links.hear(link);
        }
    })));
    let (sender, moves) = (tx.clone(), Rc::downgrade(&bar));
    let blinks = Rc::downgrade(&blink);
    let watch = watch_frames(
        notify.clone(),
        finish,
        &area,
        &tx,
        latest,
        hears.clone(),
        move |area, cr, cut, painted| {
            let (w, h) = size.get();
            let fresh = cut.is_some();
            if let Some(cut) = cut {
                if hosted {
                    let mut queue = input.lock().unwrap();
                    if !cut.read_only && queue.access == Access::Connecting {
                        queue.access = Access::Writable;
                    }
                }
                im.set_cursor_location(&gdk::Rectangle::new(
                    i32::from(cut.meta[2]) * w as i32,
                    i32::from(cut.meta[3]) * h as i32,
                    w as i32,
                    h as i32,
                ));
                let mut view = visible.borrow_mut();
                let (before, was, part) = (view.frame.view, view.frame.place.0, view.frame.part);
                view.accept(cut);
                view.off = false;
                let elsewhere = view.frame.view != before;
                let moved = view.frame.place.0 + was > 0 && (elsewhere || view.frame.part != part);
                if let Some(bar) = moves
                    .upgrade()
                    .filter(|bar| moved || bar.widget.is_visible())
                {
                    // This is the middle of a draw, too late to show or place a widget.
                    glib::idle_add_local_once(move || bar.follow(moved));
                }
                if elsewhere {
                    // Under a pointer that is held still there is other text now.
                    view.extend(&sender, (w, h), f64::from(area.height()));
                }
            }
            if let Some(links) = shows.upgrade().filter(|_| fresh) {
                links.follow();
            }
            if !painted {
                let writable = input.lock().unwrap().access == Access::Writable;
                visible.borrow_mut().hollow = !(writable && area.has_focus());
                draw(area, cr, &visible.borrow(), w, h);
            }
            if let Some(screen) = area.downcast_ref::<Screen>() {
                screen.show(visible.borrow().shown());
            }
            if let Some(blink) = blinks.upgrade().filter(|_| fresh) {
                blink.wake();
            }
        },
    );
    Ok(Pane {
        content,
        area,
        im: context,
        cell,
        visible: screen,
        tx,
        closed,
        hosted,
        hears,
        _bar: bar,
        _blink: blink,
        _links: links,
        watch: Some(watch),
        owner: Some(owner),
    })
}
