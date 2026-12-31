//! Headless VT interpreter. No process, socket, wire protocol or window ownership.
use abi::*;
use std::{
    cell::RefCell,
    ffi::c_void,
    io::{Error, ErrorKind, Result},
    ptr::{null, null_mut},
    rc::Rc,
};

pub struct Config {
    pub cols: u16,
    pub rows: u16,
    pub cell_pixels: (u32, u32),
    pub palette: [[u8; 3]; 256],
    pub scrollback_bytes: usize,
    pub continuation_bytes: usize,
    pub reply_bytes: usize,
}

/// The shape of a cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Shape {
    #[default]
    Block,
    Bar,
    Underline,
}

/// A key as a desktop saw it.
pub struct Key<'a> {
    /// Where it is on the keyboard: a macOS key code, or an XKB one on Linux.
    pub code: u16,
    /// Shift 1, Ctrl 2, Alt 4, Super 8, Caps Lock 16.
    pub mods: u16,
    /// The modifiers that went into making `text`.
    pub consumed: u16,
    pub text: &'a str,
    /// What the key types without modifiers, or 0.
    pub plain: u32,
    /// Released 0, pressed 1, repeated 2.
    pub action: i32,
}

pub struct Screen {
    pub cols: u16,
    pub rows: u16,
    pub x: u16,
    pub y: u16,
    pub alternate: bool,
    pub visible: bool,
    pub wrap: bool,
    pub keyboard: u8,
    pub history: usize,
    pub tracking: u16,
}

pub struct Cell<'a> {
    pub width: u8,
    pub style: u16,
    pub text: &'a [u8],
    pub foreground: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
}

struct Replies {
    buf: Vec<u8>,
    limit: usize,
    omitted: u64,
    /// The bell rang since it was last read.
    rang: bool,
    /// Whether the view has a dark ground, once it is known.
    dark: Option<bool>,
}

// All four frees accept null, so the same path unwinds partial construction.
// The terminal is single-threaded. Its synchronous WRITE_PTY callback may
// run on resize too. Rc keeps the address stable through moves until free.
pub struct Engine {
    term: H,
    state: H,
    iter: H,
    cells: H,
    /// Null until something is searched for.
    search: H,
    /// The match that was gone to. The engine can choose one too, but only the next one in
    /// an order that is not always that of the rows.
    chosen: Option<Chosen>,
    /// What is searched for.
    needle: String,
    pixels: (u32, u32),
    /// The rows to keep above the screen, if a number was given.
    keep: Option<usize>,
    replies: Rc<RefCell<Replies>>,
    #[cfg(test)]
    pub fail_after_resize: bool,
}
/// A cell that the engine follows through output, scrolling and new widths.
pub struct Tracked(H);
impl Drop for Tracked {
    fn drop(&mut self) {
        // This is fine after the terminal is gone too.
        unsafe { ghostty_tracked_grid_ref_free(self.0) }
    }
}

/// One more view of a terminal, beside the live one that everybody shares. It has its own
/// place and search.
pub struct Aside {
    search: H,
    chosen: Option<Chosen>,
    needle: String,
    /// The first row in view, or None at the running screen.
    top: Option<Tracked>,
}
impl Aside {
    /// It was above the running screen when last read, or is again once a full-screen program
    /// is gone.
    pub fn away(&self) -> bool {
        self.top.is_some()
    }
}
impl Default for Aside {
    fn default() -> Self {
        Self {
            search: null_mut(),
            chosen: None,
            needle: String::new(),
            top: None,
        }
    }
}
impl Drop for Aside {
    fn drop(&mut self) {
        // This is fine after the terminal is gone too.
        unsafe { ghostty_search_free(self.search) }
    }
}

/// The formatter's styled output as plain text, with spaces for what is concealed and none
/// at the end of a line.
fn unstyled(styled: &[u8]) -> String {
    let mut text = String::with_capacity(styled.len());
    let mut concealed = false;
    // Cells hold no control characters, so an escape is always the formatter's.
    for (i, piece) in styled.split(|byte| *byte == 0x1b).enumerate() {
        let shown = match piece {
            _ if i == 0 => piece,
            [b'[', rest @ ..] => {
                let end = rest.iter().position(|byte| (0x40..=0x7e).contains(byte));
                let (codes, rest) = rest.split_at(end.unwrap_or(rest.len()));
                let codes = std::str::from_utf8(codes).unwrap_or_default();
                match rest.first() {
                    Some(b'm') => conceals(codes, &mut concealed),
                    // Cells that nothing was written to are stepped over.
                    Some(b'C') => {
                        let cells = codes.parse().unwrap_or(1);
                        text.extend(std::iter::repeat_n(' ', cells));
                    }
                    _ => (),
                }
                rest.get(1..).unwrap_or_default()
            }
            // The end of a link's target. It can be any bytes, and is no text on the screen.
            [b'\\', rest @ ..] => rest,
            _ => &[],
        };
        for c in String::from_utf8_lossy(shown).chars() {
            match c {
                '\r' => (),
                '\n' => {
                    text.truncate(text.trim_end_matches(' ').len());
                    text.push('\n');
                }
                _ => text.push(if concealed { ' ' } else { c }),
            }
        }
    }
    text.truncate(text.trim_end_matches(' ').len());
    text
}

/// What the codes of a style say about concealing.
fn conceals(style: &str, concealed: &mut bool) {
    let mut codes = style.split(';');
    while let Some(code) = codes.next() {
        match code {
            "" | "0" | "28" => *concealed = false,
            "8" => *concealed = true,
            // A colour: the numbers after it are no styles.
            "38" | "48" | "58" => {
                let rest = if codes.next() == Some("5") { 1 } else { 3 };
                codes.by_ref().take(rest).for_each(drop);
            }
            _ => (),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe {
            ghostty_search_free(self.search);
            ghostty_render_state_row_cells_free(self.cells);
            ghostty_render_state_row_iterator_free(self.iter);
            ghostty_render_state_free(self.state);
            ghostty_terminal_free(self.term);
        }
    }
}

/// The first and last cell of a match, and its text.
struct Chosen {
    from: Tracked,
    to: Tracked,
    text: String,
    /// It is on the alternate screen.
    alternate: bool,
}

unsafe extern "C" fn response(_: H, user: H, p: *const u8, n: usize) {
    if user.is_null() || p.is_null() {
        return;
    }
    // No borrow of the slot crosses a call into the terminal.
    let mut slot = unsafe { &*user.cast::<RefCell<Replies>>() }.borrow_mut();
    if n > slot.limit.saturating_sub(slot.buf.len()) {
        slot.omitted = slot.omitted.saturating_add(1);
        return;
    }
    slot.buf
        .extend_from_slice(unsafe { std::slice::from_raw_parts(p, n) });
}

unsafe extern "C" fn bell(_: H, user: H) {
    if !user.is_null() {
        unsafe { &*user.cast::<RefCell<Replies>>() }
            .borrow_mut()
            .rang = true;
    }
}

unsafe extern "C" fn scheme(_: H, user: H, told: *mut i32) -> bool {
    if user.is_null() || told.is_null() {
        return false;
    }
    let Some(dark) = unsafe { &*user.cast::<RefCell<Replies>>() }.borrow().dark else {
        return false;
    };
    unsafe {
        *told = if dark {
            COLOR_SCHEME_DARK
        } else {
            COLOR_SCHEME_LIGHT
        }
    };
    true
}

fn check(code: i32) -> Result<()> {
    match code {
        0 => Ok(()),
        _ => Err(Error::other(format!("VT engine error {code}"))),
    }
}
// A failed constructor need not leave its output usable, even for free.
fn allocate(create: impl FnOnce(&mut H) -> i32) -> Result<H> {
    let mut handle = null_mut();
    check(create(&mut handle))?;
    if handle.is_null() {
        return Err(Error::other("missing VT engine handle"));
    }
    Ok(handle)
}
fn out<T>(v: &mut T) -> H {
    (v as *mut T).cast()
}
fn val<T>(v: &T) -> *const c_void {
    (v as *const T).cast()
}

impl Engine {
    pub fn new(c: Config) -> Result<Self> {
        let mut engine = Self {
            term: null_mut(),
            state: null_mut(),
            iter: null_mut(),
            cells: null_mut(),
            search: null_mut(),
            chosen: None,
            needle: String::new(),
            pixels: c.cell_pixels,
            keep: None,
            #[cfg(test)]
            fail_after_resize: false,
            replies: Rc::new(RefCell::new(Replies {
                buf: Vec::new(),
                limit: c.reply_bytes,
                omitted: 0,
                rang: false,
                dark: None,
            })),
        };
        unsafe {
            engine.term = allocate(|out| ghostty_terminal_new(null(), out, c.cols, c.rows))?;
            let h = engine.term;
            engine.disable_images()?;
            check(ghostty_terminal_set(
                h,
                TERMINAL_OPT_CONTINUATION_MAX_BYTES,
                val(&c.continuation_bytes),
            ))?;
            check(ghostty_terminal_set(
                h,
                TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                val(&c.scrollback_bytes),
            ))?;
            // The library counts each part of a joined emoji, a skin tone or a flag by
            // itself. As one character, like the Ghostty app and programs that draw a screen.
            let joined = Mode {
                mode: 2027,
                value: true,
            };
            check(ghostty_terminal_set(
                h,
                TERMINAL_OPT_MODE_DEFAULT,
                val(&joined),
            ))?;
            check(ghostty_terminal_set(
                h,
                TERMINAL_OPT_COLOR_PALETTE,
                c.palette.as_ptr().cast(),
            ))?;
            // No program can ask for a hollow cursor, so that is how to tell
            // that none asked for a shape, or that one gave it back.
            check(ghostty_terminal_set(
                h,
                TERMINAL_OPT_DEFAULT_CURSOR_STYLE,
                val(&CURSOR_STYLE_BLOCK_HOLLOW),
            ))?;

            // Of a cursor that no program asked for.
            check(ghostty_terminal_set(
                h,
                TERMINAL_OPT_DEFAULT_CURSOR_BLINK,
                val(&true),
            ))?;
            check(ghostty_terminal_set(
                h,
                TERMINAL_OPT_USERDATA,
                Rc::as_ptr(&engine.replies).cast(),
            ))?;
            // Match the GhosttyTerminalWritePtyFn checked against the pinned
            // headers before the untyped option erases the Rust signature.
            let callback: unsafe extern "C" fn(H, H, *const u8, usize) = response;
            check(ghostty_terminal_set(
                h,
                TERMINAL_OPT_WRITE_PTY,
                callback as *const c_void,
            ))?;
            {
                // GhosttyTerminalBellFn, checked in the same way.
                let callback: unsafe extern "C" fn(H, H) = bell;
                check(ghostty_terminal_set(
                    h,
                    TERMINAL_OPT_BELL,
                    callback as *const c_void,
                ))?;
                // And GhosttyTerminalColorSchemeFn.
                let callback: unsafe extern "C" fn(H, H, *mut i32) -> bool = scheme;
                check(ghostty_terminal_set(
                    h,
                    TERMINAL_OPT_COLOR_SCHEME,
                    callback as *const c_void,
                ))?;
            }
            engine.state = allocate(|out| ghostty_render_state_new(null(), out))?;
            engine.iter = allocate(|out| ghostty_render_state_row_iterator_new(null(), out))?;
            engine.cells = allocate(|out| ghostty_render_state_row_cells_new(null(), out))?;
        }
        Ok(engine)
    }

    // No image storage or file/shared-memory access on this text-only engine.
    // UNSUPPORTED is acceptable only for a build without Kitty graphics.
    fn disable_images(&self) -> Result<()> {
        fn setting(code: i32) -> Result<()> {
            if code == UNSUPPORTED {
                Ok(())
            } else {
                check(code)
            }
        }
        unsafe {
            let h = self.term;
            setting(ghostty_terminal_set(
                h,
                TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT,
                val(&0u64),
            ))?;
            for key in [
                TERMINAL_OPT_KITTY_IMAGE_MEDIUM_FILE,
                TERMINAL_OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE,
                TERMINAL_OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM,
            ] {
                setting(ghostty_terminal_set(h, key, null()))?;
            }
            for key in [
                TERMINAL_DATA_KITTY_IMAGE_MEDIUM_FILE,
                TERMINAL_DATA_KITTY_IMAGE_MEDIUM_SHARED_MEM,
            ] {
                let mut enabled = false;
                setting(ghostty_terminal_get(h, key, out(&mut enabled)))?;
                if enabled {
                    return Err(Error::other("unsafe image medium"));
                }
            }
            // Temporary files use a directory string, not a boolean.
            let mut tmp = Str::default();
            setting(ghostty_terminal_get(
                h,
                TERMINAL_DATA_KITTY_IMAGE_MEDIUM_TEMP_FILE,
                out(&mut tmp),
            ))?;
            if tmp.len != 0 {
                return Err(Error::other("unsafe temporary image directory"));
            }
        }
        Ok(())
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        unsafe { ghostty_terminal_vt_write(self.term, bytes.as_ptr(), bytes.len()) }
    }
    // Keep an exclusive borrow of the engine while looking at the buffer:
    // no callback can append to it until the writer has finished.
    pub fn pending_replies(&mut self) -> std::cell::Ref<'_, [u8]> {
        std::cell::Ref::map(self.replies.borrow(), |r| r.buf.as_slice())
    }
    pub fn consume_replies(&mut self, written: usize) {
        self.replies.borrow_mut().buf.drain(..written);
    }
    /// The program took only the start of something that was no reply. The rest goes the same
    /// way, before anything else.
    pub fn owe(&mut self, rest: &[u8]) {
        self.replies.borrow_mut().buf.extend_from_slice(rest);
    }
    pub fn abandon_replies(&mut self) {
        let mut r = self.replies.borrow_mut();
        if !r.buf.is_empty() {
            r.buf.clear();
            r.omitted = r.omitted.saturating_add(1);
        }
    }
    pub fn truncate_replies(&mut self, keep: usize) {
        self.replies.borrow_mut().buf.truncate(keep);
    }
    #[cfg(test)]
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies.borrow_mut().buf)
    }
    /// Whether the bell rang since the last call.
    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.replies.borrow_mut().rang)
    }
    pub fn omitted_replies(&self) -> u64 {
        self.replies.borrow().omitted
    }
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        // A narrower grid wraps into more rows, on longer pages.
        if self.keep.is_some() {
            self.limit_rows(cols.min(self.screen()?.cols))?;
        }
        unsafe {
            check(ghostty_terminal_resize(
                self.term,
                cols,
                rows,
                self.pixels.0,
                self.pixels.1,
            ))?;
        }
        #[cfg(test)]
        if self.fail_after_resize {
            return Err(Error::other("injected failure after VT resize"));
        }
        if self.keep.is_some() {
            self.limit_rows(cols)?;
        }
        Ok(())
    }

    fn mode(&self, mode: u16) -> Result<bool> {
        let mut m = Mode { mode, value: false };
        unsafe {
            check(ghostty_terminal_get(
                self.term,
                TERMINAL_DATA_MODE,
                out(&mut m),
            ))?;
        }
        Ok(m.value)
    }
    pub fn paste(&self) -> Result<bool> {
        self.mode(2004)
    }
    /// Whether the program is in the middle of a frame that it wants shown only as a whole.
    pub fn held(&self) -> Result<bool> {
        self.mode(2026)
    }
    /// Ends that frame for a program that does not.
    pub fn let_go(&mut self) -> Result<()> {
        let shown = Mode {
            mode: 2026,
            value: false,
        };
        unsafe {
            check(ghostty_terminal_set(
                self.term,
                TERMINAL_OPT_MODE,
                val(&shown),
            ))
        }
    }
    /// Whether the wheel sends arrow keys to a full-screen program.
    pub fn alternate_scroll(&self) -> Result<bool> {
        self.mode(1007)
    }
    pub fn application_cursor(&self) -> Result<bool> {
        self.mode(1)
    }
    /// The Kitty keyboard flags of the running program. 0 if it asked for none.
    pub fn keyboard(&self) -> Result<u8> {
        let mut flags = 0u8;
        unsafe {
            check(ghostty_terminal_get(
                self.term,
                TERMINAL_DATA_KITTY_KEYBOARD_FLAGS,
                out(&mut flags),
            ))?;
        }
        Ok(flags)
    }
    /// What `key` sends to a program that asked for the Kitty keyboard
    /// protocol. Empty if that program does not want to hear of it.
    pub fn key(&self, key: &Key) -> Result<Vec<u8>> {
        struct Handles(H, H);
        impl Drop for Handles {
            fn drop(&mut self) {
                unsafe {
                    ghostty_key_event_free(self.1);
                    ghostty_key_encoder_free(self.0);
                }
            }
        }
        let mut handles = Handles(null_mut(), null_mut());
        // The associated text comes as numbers, up to seven digits and a colon each.
        let mut bytes = vec![0u8; 64 + key.text.len() * 8];
        let mut written = 0;
        unsafe {
            handles.0 = allocate(|out| ghostty_key_encoder_new(null(), out))?;
            handles.1 = allocate(|out| ghostty_key_event_new(null(), out))?;
            let Handles(encoder, event) = handles;
            check(ghostty_key_encoder_set_from_terminal(encoder, self.term))?;
            check(ghostty_key_event_set_action(event, key.action))?;
            check(ghostty_key_event_set_key(event, engine_key(key.code)))?;
            check(ghostty_key_event_set_mods(event, key.mods))?;
            check(ghostty_key_event_set_consumed_mods(event, key.consumed))?;
            check(ghostty_key_event_set_unshifted_codepoint(event, key.plain))?;
            // The event borrows the text until it is encoded, below.
            let text = Str {
                ptr: key.text.as_ptr(),
                len: key.text.len(),
            };
            check(ghostty_key_event_set_utf8(event, text))?;
            check(ghostty_key_encoder_encode(
                encoder,
                event,
                bytes.as_mut_ptr(),
                bytes.len(),
                &mut written,
            ))?;
        }
        bytes.truncate(written);
        Ok(bytes)
    }
    pub fn sgr_mouse(&self) -> Result<bool> {
        self.mode(1006)
    }
    pub fn title(&self) -> Result<std::borrow::Cow<'_, str>> {
        let mut title = Str::default();
        // DATA_TITLE borrows a GhosttyString until the next mutation.
        // Copy at most the deck's 256 input scalars worth of UTF-8.
        unsafe {
            check(ghostty_terminal_get(
                self.term,
                TERMINAL_DATA_TITLE,
                out(&mut title),
            ))?;
            if title.len == 0 {
                return Ok("".into());
            }
            if title.ptr.is_null() {
                return Err(Error::other("missing VT title"));
            }
            Ok(String::from_utf8_lossy(std::slice::from_raw_parts(
                title.ptr,
                title.len.min(1024),
            )))
        }
    }

    #[cfg(target_os = "macos")]
    pub fn pointer(&self) -> Result<i32> {
        let mut shape = 0i32;
        // The pinned header specifies GhosttyMouseShape (a C enum).
        unsafe {
            check(ghostty_terminal_get(
                self.term,
                TERMINAL_DATA_MOUSE_SHAPE,
                out(&mut shape),
            ))?
        }
        Ok(shape)
    }

    #[cfg(target_os = "macos")]
    pub fn focus_reporting(&self) -> Result<bool> {
        self.mode(1004)
    }

    /// The view's text, ground and cursor, for a program that asks. One that wants to know
    /// hears it when a light view turns dark or the other way round. Cells do not change:
    /// they still say when they have no colour of their own.
    pub fn show_in(&mut self, colors: [[u8; 3]; 3]) -> Result<()> {
        let keys = [
            TERMINAL_OPT_COLOR_FOREGROUND,
            TERMINAL_OPT_COLOR_BACKGROUND,
            TERMINAL_OPT_COLOR_CURSOR,
        ];
        for (key, color) in keys.into_iter().zip(&colors) {
            check(unsafe { ghostty_terminal_set(self.term, key, val(color)) })?;
        }
        // About how bright the ground is to the eye.
        let [r, g, b] = colors[1].map(u32::from);
        let dark = 2 * r + 5 * g + b < 8 * 128;
        let changed = self.replies.borrow_mut().dark.replace(dark) != Some(dark);
        if changed && self.mode(2031)? {
            let report: &[u8] = if dark {
                b"\x1b[?997;1n"
            } else {
                b"\x1b[?997;2n"
            };
            unsafe {
                response(
                    self.term,
                    Rc::as_ptr(&self.replies).cast_mut().cast(),
                    report.as_ptr(),
                    report.len(),
                )
            };
        }
        Ok(())
    }

    /// Keep at least this many rows above the screen, instead of a number of
    /// bytes. Zero keeps none.
    pub fn keep_rows(&mut self, rows: usize) -> Result<()> {
        self.keep = Some(rows);
        self.limit_rows(self.screen()?.cols)
    }

    /// Tell the engine how many rows to keep on a grid this wide. Its number is
    /// the most it keeps, and it drops whole pages: one page more, and what is
    /// left is never less than was asked for.
    fn limit_rows(&mut self, cols: u16) -> Result<()> {
        // Measured from 10 to 512 columns: 43,610 to 47,750 cells.
        const PAGE_CELLS: usize = 48_000;
        let rows = match self.keep {
            None => return Ok(()),
            Some(0) => 0,
            Some(rows) => rows.saturating_add(PAGE_CELLS.div_ceil(cols.max(1).into())),
        };
        // No bytes at all is what turns the scrollback off.
        let bytes = if rows == 0 { 0 } else { usize::MAX };
        unsafe {
            check(ghostty_terminal_set(
                self.term,
                TERMINAL_OPT_SCROLLBACK_MAX_LINES,
                val(&rows),
            ))?;
            check(ghostty_terminal_set(
                self.term,
                TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                val(&bytes),
            ))
        }
    }

    /// Move the view through the scrollback, up when negative. The engine
    /// stops at both ends. New output leaves a view above the end in place.
    pub fn scroll(&mut self, rows: i32) -> Result<()> {
        let to = Scroll {
            tag: TERMINAL_SCROLL_VIEWPORT_DELTA,
            value: [rows as isize, 0],
        };
        unsafe { check(ghostty_terminal_scroll_viewport(self.term, to)) }
    }

    /// Read the terminal through another view. The live one stays at the running screen, and
    /// still knows which of its rows changed.
    pub fn aside<T>(
        &mut self,
        view: &mut Aside,
        read: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        // The engine marks a changed row once, for whoever reads first. The live view takes its
        // marks now, and its state keeps them until it is drawn. This view cannot know what
        // others took, so it starts from an empty state every time.
        unsafe { check(ghostty_render_state_update(self.state, self.term))? };
        let state = allocate(|out| unsafe { ghostty_render_state_new(null(), out) })?;
        // A full-screen program has nothing above it. The place is for when it is gone.
        let alternate = self.screen()?.alternate;
        let live = std::mem::replace(&mut self.state, state);
        self.trade(view);
        let result = (|| {
            if !alternate && let Some(top) = &view.top {
                // The oldest row there is, if its own is no longer kept.
                let row = self.tracked(top)?.map_or(0, |(row, _)| row);
                self.scroll(-(self.scrolled()?.1.saturating_sub(row) as i32))?;
            }
            let result = read(self)?;
            if !alternate {
                let (up, most) = self.scrolled()?;
                view.top = match up {
                    0 => None,
                    up => Some(self.track((most - up, 0))?),
                };
            }
            Ok(result)
        })();
        let back = (self.scrolled()).and_then(|(up, _)| self.scroll(up as i32));
        self.trade(view);
        unsafe { ghostty_render_state_free(std::mem::replace(&mut self.state, live)) };
        back.and(result)
    }

    fn trade(&mut self, view: &mut Aside) {
        std::mem::swap(&mut self.search, &mut view.search);
        std::mem::swap(&mut self.chosen, &mut view.chosen);
        std::mem::swap(&mut self.needle, &mut view.needle);
    }

    /// How many rows the view is above the running screen, and how many it
    /// can be.
    pub fn scrolled(&self) -> Result<(usize, usize)> {
        let mut bar = Scrollbar::default();
        unsafe {
            check(ghostty_terminal_get(
                self.term,
                TERMINAL_DATA_SCROLLBAR,
                out(&mut bar),
            ))?;
        }
        let most = bar.total.saturating_sub(bar.len);
        Ok((most.saturating_sub(bar.offset) as usize, most as usize))
    }

    /// Search the screen and everything above it for `text`. ASCII letters
    /// match in either case. The same text again keeps what was found, and an
    /// empty one lets go of it.
    pub fn search(&mut self, text: &str) -> Result<()> {
        if self.search.is_null() {
            if text.is_empty() {
                return Ok(());
            }
            unsafe {
                check(ghostty_search_new(
                    std::ptr::null(),
                    &mut self.search,
                    self.term,
                ))?;
            }
        }
        text.clone_into(&mut self.needle);
        let needle = Str {
            ptr: text.as_ptr(),
            len: text.len(),
        };
        unsafe {
            check(ghostty_search_set(
                self.search,
                SEARCH_OPT_NEEDLE,
                val(&needle),
            ))
        }
    }

    /// Do a bounded part of the search. True once it has seen everything.
    pub fn search_step(&mut self) -> Result<bool> {
        let mut status = SEARCH_STATUS_COMPLETE;
        unsafe {
            check(ghostty_search_tick(self.search, &mut status))?;
            if status == SEARCH_STATUS_FEED_REQUIRED {
                check(ghostty_search_feed(self.search))?;
            }
        }
        Ok(status == SEARCH_STATUS_COMPLETE)
    }

    /// Show the terminal as it is now to the search, if there is one.
    pub fn search_feed(&mut self) -> Result<()> {
        if self.search.is_null() {
            return Ok(());
        }
        unsafe { check(ghostty_search_feed(self.search)) }
    }

    /// Go to other matches, up (true) or down, and around at the ends. The first one is the
    /// newest. Down from there is the oldest one, or nowhere if the search has not seen it
    /// yet. Moves the view if the match is not in it. Returns which match it is now, from 1
    /// for the newest or 0 for none, of how many, and whether it went to one.
    pub fn search_go(&mut self, ways: &[bool], seen: bool) -> Result<(usize, usize, bool)> {
        self.search_feed()?;
        let all = self.matches()?;
        let was = self.place_in(&all)?;
        let (mut at, mut went) = (was, false);
        for up in ways {
            at = match at {
                None if all.is_empty() => return Ok((0, 0, false)),
                None => Some(0),
                Some(at) if *up => Some((at + 1) % all.len()),
                Some(0) if !seen => continue,
                Some(at) => Some(at.checked_sub(1).unwrap_or(all.len() - 1)),
            };
            went = true;
        }
        let Some(at) = at else {
            return Ok((0, all.len(), false));
        };
        if !went {
            return Ok((at + 1, all.len(), false));
        }
        let mut ends = Vec::with_capacity(2);
        for cell in [&all[at].start, &all[at].end] {
            let mut place = Place::default();
            check(unsafe {
                ghostty_terminal_point_from_grid_ref(self.term, cell, POINT_TAG_SCREEN, &mut place)
            })?;
            ends.push((place.y as usize, place.x.into()));
        }
        ends.sort_unstable();
        let (from, to) = (self.track(ends[0])?, self.track(ends[1])?);
        self.chosen = Some(Chosen {
            text: self.text(&from, &to)?.unwrap_or_default(),
            from,
            to,
            alternate: self.screen()?.alternate,
        });
        let (up, most) = self.scrolled()?;
        let top = most - up;
        if ends[0].0 < top || ends[1].0 >= top + usize::from(self.screen()?.rows) {
            self.scroll((ends[0].0 as i64 - top as i64) as i32)?;
        }
        Ok((at + 1, all.len(), true))
    }

    /// Begin again at the newest match.
    pub fn search_anew(&mut self) {
        self.chosen = None;
    }

    /// Every match so far, the newest first. Only good until the terminal changes, so feed
    /// the search before.
    fn matches(&self) -> Result<Vec<Selection>> {
        if self.search.is_null() {
            return Ok(Vec::new());
        }
        let mut list = Matches::default();
        let get = |list: &mut Matches| unsafe {
            ghostty_search_get(self.search, SEARCH_DATA_MATCHES, out(list))
        };
        match get(&mut list) {
            OUT_OF_SPACE => (),
            code => return check(code).map(|()| Vec::new()),
        }
        let mut all: Vec<_> = (0..list.len).map(|_| Selection::default()).collect();
        (list.ptr, list.cap) = (all.as_mut_ptr(), all.len());
        check(get(&mut list))?;
        all.truncate(list.len);
        // The running screen can lie on more than one of the engine's pages. It lists what is
        // on those from the oldest page to the newest, and only what is above them in order.
        let mut pages = Vec::new();
        for y in 0..self.screen()?.rows.into() {
            let at = Point {
                tag: POINT_TAG_ACTIVE,
                value: Coordinate {
                    x: 0,
                    y,
                    reserved: 0,
                },
            };
            let mut cell = GridRef::default();
            check(unsafe { ghostty_terminal_grid_ref(self.term, at, &mut cell) })?;
            if pages.last() != Some(&cell.node) {
                pages.push(cell.node);
            }
        }
        let page = |found: &Selection| pages.iter().rposition(|page| *page == found.start.node);
        let end = all.iter().position(|found| page(found).is_none());
        let end = end.unwrap_or(all.len());
        all[..end].sort_by_key(|found| std::cmp::Reverse(page(found)));
        // One that wraps from the page above into the running screen stays in the list when
        // its end is written over. Few are on two pages, so look at each of those.
        let needle = self.needle.trim_end_matches(' ');
        let mut gone = Vec::new();
        for (i, found) in all.iter().enumerate() {
            if found.start.node != found.end.node
                && !self.read(found, true)?.eq_ignore_ascii_case(needle)
            {
                gone.push(i);
            }
        }
        for i in gone.into_iter().rev() {
            all.remove(i);
        }
        Ok(all)
    }

    /// Which of these is the match that was gone to.
    fn place_in(&self, all: &[Selection]) -> Result<Option<usize>> {
        let Some(chosen) = &self.chosen else {
            return Ok(None);
        };
        if self.searched()?.is_none() {
            return Ok(None);
        }
        let mut now = Selection::default();
        for (cell, end) in [(&chosen.from, &mut now.start), (&chosen.to, &mut now.end)] {
            check(unsafe { ghostty_tracked_grid_ref_snapshot(cell.0, end) })?;
        }
        Ok(all.iter().position(|found| *found == now))
    }

    /// How many matches there are so far.
    pub fn search_total(&self) -> Result<usize> {
        let mut total = 0usize;
        if !self.search.is_null() {
            check(unsafe {
                ghostty_search_get(self.search, SEARCH_DATA_TOTAL_MATCHES, out(&mut total))
            })?;
        }
        Ok(total)
    }

    /// Which match was gone to, from 1 for the newest, or 0 for none. None if the search,
    /// which begins again with a new width, has yet to come to it.
    /// Feed the search before.
    pub fn search_at(&self) -> Result<Option<usize>> {
        if self.searched()?.is_none() {
            return Ok(Some(0));
        }
        Ok(self.place_in(&self.matches()?)?.map(|at| at + 1))
    }

    /// The first and last cell of the match that was gone to, as row and column. Rows
    /// count from the oldest one kept. None if other text is there now, perhaps only until
    /// a program has drawn it anew, or if it is on the screen that is not shown.
    pub fn searched(&self) -> Result<Option<[(usize, usize); 2]>> {
        let Some(chosen) = &self.chosen else {
            return Ok(None);
        };
        let (from, to) = (&chosen.from, &chosen.to);
        let there = chosen.alternate == self.screen()?.alternate
            && (self.text(from, to)?).is_some_and(|text| text.eq_ignore_ascii_case(&chosen.text));
        if !there {
            return Ok(None);
        }
        Ok(self
            .tracked(from)?
            .zip(self.tracked(to)?)
            .map(<[_; 2]>::from))
    }

    /// Follow a cell, by its row from the oldest one kept and its column.
    pub fn track(&self, (row, column): (usize, usize)) -> Result<Tracked> {
        let at = Point {
            tag: POINT_TAG_SCREEN,
            value: Coordinate {
                x: column as u16,
                y: row as u32,
                reserved: 0,
            },
        };
        let mut cell = null_mut();
        check(unsafe { ghostty_terminal_grid_ref_track(self.term, at, &mut cell) })?;
        Ok(Tracked(cell))
    }

    /// Where a cell is now, or None if its row is no longer kept.
    pub fn tracked(&self, cell: &Tracked) -> Result<Option<(usize, usize)>> {
        let mut at = Place::default();
        match unsafe { ghostty_tracked_grid_ref_point(cell.0, POINT_TAG_SCREEN, &mut at) } {
            NO_VALUE => Ok(None),
            code => check(code).map(|()| Some((at.y as usize, at.x.into()))),
        }
    }

    /// The text from one cell through another. A wrapped line is one line, spaces at the
    /// end of a line are left out, and concealed text is spaces.
    pub fn text(&self, from: &Tracked, to: &Tracked) -> Result<Option<String>> {
        let mut range = Selection::default();
        for (cell, end) in [(from, &mut range.start), (to, &mut range.end)] {
            match unsafe { ghostty_tracked_grid_ref_snapshot(cell.0, end) } {
                NO_VALUE => return Ok(None),
                code => check(code)?,
            }
        }
        self.read(&range, true).map(Some)
    }

    /// The text of each of these rows, counted from the oldest one kept.
    pub fn lines(&self, first: usize, count: usize) -> Result<Vec<String>> {
        let screen = self.screen()?;
        let end = self.scrolled()?.1 + usize::from(screen.rows);
        let mut lines = Vec::with_capacity(count);
        if first < end && count > 0 {
            let mut range = Selection::default();
            let last = (first + count).min(end) - 1;
            for (y, x, cell) in [
                (first, 0, &mut range.start),
                (last, screen.cols - 1, &mut range.end),
            ] {
                let value = Coordinate {
                    x,
                    y: y as u32,
                    reserved: 0,
                };
                let at = Point {
                    tag: POINT_TAG_SCREEN,
                    value,
                };
                check(unsafe { ghostty_terminal_grid_ref(self.term, at, cell) })?;
            }
            let text = self.read(&range, false)?;
            lines.extend(text.lines().map(str::to_owned));
        }
        // Empty rows at the end are left out.
        lines.resize(count, String::new());
        Ok(lines)
    }

    /// The text in a range, with a wrapped line `joined` or as the rows that it takes.
    fn read(&self, range: &Selection, joined: bool) -> Result<String> {
        struct Formatter(H);
        impl Drop for Formatter {
            fn drop(&mut self) {
                unsafe { ghostty_formatter_free(self.0) }
            }
        }
        let mut made = Formatter(null_mut());
        // Plain output would have the concealed text in it, without a sign of that.
        let (styled, mut size) = (FORMATTER_FORMAT_VT, 0);
        let extras = 0u32;
        unsafe {
            check(ghostty_formatter_terminal_new(
                null(),
                &mut made.0,
                self.term,
            ))?;
            check(ghostty_formatter_set(
                made.0,
                FORMATTER_OPT_UNWRAP,
                (&raw const joined).cast(),
            ))?;
            check(ghostty_formatter_set(
                made.0,
                FORMATTER_OPT_EMIT,
                (&raw const styled).cast(),
            ))?;
            check(ghostty_formatter_set(
                made.0,
                FORMATTER_OPT_EXTRAS,
                (&raw const extras).cast(),
            ))?;
            check(ghostty_formatter_set(
                made.0,
                FORMATTER_OPT_SELECTION,
                (range as *const Selection).cast(),
            ))?;
            match ghostty_formatter_format_buf(made.0, null_mut(), 0, &mut size) {
                OUT_OF_SPACE => (),
                code => return check(code).map(|()| String::new()),
            }
            let mut text = vec![0; size];
            check(ghostty_formatter_format_buf(
                made.0,
                text.as_mut_ptr(),
                size,
                &mut size,
            ))?;
            text.truncate(size);
            Ok(unstyled(&text))
        }
    }

    pub fn screen(&self) -> Result<Screen> {
        // Every untyped C out parameter is paired with its header type here.
        macro_rules! read {
            ($key:ident, $ty:ty) => {{
                let mut value = <$ty>::default();
                unsafe { check(ghostty_terminal_get(self.term, $key, out(&mut value)))? }
                value
            }};
        }
        Ok(Screen {
            cols: read!(TERMINAL_DATA_COLS, u16),
            rows: read!(TERMINAL_DATA_ROWS, u16),
            x: read!(TERMINAL_DATA_CURSOR_X, u16),
            y: read!(TERMINAL_DATA_CURSOR_Y, u16),
            alternate: read!(TERMINAL_DATA_ACTIVE_SCREEN, i32) != 0,
            visible: read!(TERMINAL_DATA_CURSOR_VISIBLE, bool),
            wrap: read!(TERMINAL_DATA_CURSOR_PENDING_WRAP, bool),
            keyboard: read!(TERMINAL_DATA_KITTY_KEYBOARD_FLAGS, u8),
            history: read!(TERMINAL_DATA_SCROLLBACK_ROWS, usize),
            tracking: if self.mode(1003)? {
                3
            } else if self.mode(1002)? {
                2
            } else if self.mode(1000)? {
                1
            } else {
                0
            },
        })
    }
    /// The cursor that the program asks for now, and whether it blinks. The rows that changed
    /// are still to be drawn.
    pub fn cursor(&mut self) -> Result<(Option<Shape>, bool)> {
        unsafe { check(ghostty_render_state_update(self.state, self.term))? };
        Ok((self.cursor_shape()?, self.cursor_blinks()?))
    }
    /// Whether the cursor is to blink, as of the last `look`. It does until a program asks
    /// for a steady one.
    pub fn cursor_blinks(&self) -> Result<bool> {
        let mut blinks = false;
        unsafe {
            check(ghostty_render_state_get(
                self.state,
                RENDER_STATE_DATA_CURSOR_BLINKING,
                out(&mut blinks),
            ))?
        }
        Ok(blinks)
    }
    /// The cursor a program asked for, as of the last `look`.
    pub fn cursor_shape(&self) -> Result<Option<Shape>> {
        let mut style = 0i32;
        // The pinned header specifies GhosttyCursorStyle (a C enum).
        unsafe {
            check(ghostty_render_state_get(
                self.state,
                RENDER_STATE_DATA_CURSOR_VISUAL_STYLE,
                out(&mut style),
            ))?
        }
        Ok(match style {
            CURSOR_STYLE_BAR => Some(Shape::Bar),
            CURSOR_STYLE_BLOCK => Some(Shape::Block),
            CURSOR_STYLE_UNDERLINE => Some(Shape::Underline),
            _ => None,
        })
    }
    pub fn rows(
        &mut self,
        all: bool,
        row_capacity: usize,
        append: impl FnMut(&mut Vec<u8>, Cell<'_>),
    ) -> Result<Vec<(u16, Vec<u8>)>> {
        self.look()?;
        self.seen_rows(all, row_capacity, append)
    }
    /// Keeps the screen as it is now for `seen_rows`, whatever comes after it.
    pub fn look(&mut self) -> Result<()> {
        unsafe { check(ghostty_render_state_update(self.state, self.term)) }
    }
    /// The rows of the last `look`: all of them, or those that changed since this was
    /// last called.
    pub fn seen_rows(
        &mut self,
        all: bool,
        row_capacity: usize,
        mut append: impl FnMut(&mut Vec<u8>, Cell<'_>),
    ) -> Result<Vec<(u16, Vec<u8>)>> {
        unsafe {
            check(ghostty_render_state_get(
                self.state,
                RENDER_STATE_DATA_ROW_ITERATOR,
                out(&mut self.iter),
            ))?;
            let mut result = Vec::new();
            let mut text = [0u8; 4096];
            let mut y = 0;
            while if all {
                ghostty_render_state_row_iterator_next(self.iter)
            } else {
                ghostty_render_state_row_iterator_next_dirty(self.iter, &mut y)
            } {
                let mut row = Vec::with_capacity(row_capacity);
                let mut raw_row = 0u64;
                let mut wraps = false;
                check(ghostty_render_state_row_get(
                    self.iter,
                    RENDER_STATE_ROW_DATA_RAW,
                    out(&mut raw_row),
                ))?;
                check(ghostty_row_get(raw_row, ROW_DATA_WRAP, out(&mut wraps)))?;
                check(ghostty_render_state_row_get(
                    self.iter,
                    RENDER_STATE_ROW_DATA_CELLS,
                    out(&mut self.cells),
                ))?;
                while ghostty_render_state_row_cells_next(self.cells) {
                    let mut raw = 0u64;
                    let mut width = 0i32;
                    let mut style = Style::default();
                    check(ghostty_render_state_row_cells_get(
                        self.cells,
                        RENDER_STATE_ROW_CELLS_DATA_RAW,
                        out(&mut raw),
                    ))?;
                    check(ghostty_cell_get(raw, CELL_DATA_WIDE, out(&mut width)))?;
                    check(ghostty_render_state_row_cells_get(
                        self.cells,
                        RENDER_STATE_ROW_CELLS_DATA_STYLE,
                        out(&mut style),
                    ))?;

                    let mut b = Buf {
                        ptr: text.as_mut_ptr(),
                        cap: text.len(),
                        len: 0,
                    };
                    check(ghostty_render_state_row_cells_get(
                        self.cells,
                        RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                        out(&mut b),
                    ))?;
                    let color = |key| -> Result<Option<[u8; 3]>> {
                        let mut rgb = [0u8; 3];
                        match ghostty_render_state_row_cells_get(self.cells, key, out(&mut rgb)) {
                            NO_VALUE => Ok(None),
                            code => {
                                check(code)?;
                                Ok(Some(rgb))
                            }
                        }
                    };
                    // The pinned style uses bits 0..10. Carry the soft break
                    // with column zero so even wrap-only damage reaches viewers.
                    if wraps && row.is_empty() {
                        style.flags |= 1 << 15;
                    }
                    append(
                        &mut row,
                        Cell {
                            width: width as u8,
                            style: style.flags,
                            text: text
                                .get(..b.len)
                                .ok_or_else(|| Error::other("invalid grapheme length"))?,
                            foreground: color(RENDER_STATE_ROW_CELLS_DATA_FG_COLOR)?,
                            background: color(RENDER_STATE_ROW_CELLS_DATA_BG_COLOR)?,
                        },
                    );
                }
                result.push((y, row));
                y += 1;
            }
            check(ghostty_render_state_clean(self.state))?;
            Ok(result)
        }
    }
    pub fn history_line(&self, y: u32) -> Result<(String, bool)> {
        // A grid lookup alone can cross from scrollback into the active screen.
        let screen = self.screen()?;
        if y as usize >= screen.history {
            return Err(Error::new(ErrorKind::InvalidInput, "invalid history row"));
        }
        let mut row = String::new();
        let wraps = self.walk(POINT_TAG_HISTORY, y, |_, width, text, _| {
            match text {
                // Do not copy its text into any history reply, even for search or
                // accessibility.
                None => (0..width).for_each(|_| row.push(' ')),
                Some([]) => row.push(' '),
                Some(text) => row.extend(text.iter().map(|c| shown(*c))),
            }
            Ok(())
        })?;
        if !wraps {
            row.truncate(row.trim_end_matches(' ').len());
        }
        Ok((row, wraps))
    }

    /// The characters of a row, counted from the oldest one kept, and whether its line goes
    /// on in the next.
    pub fn glyphs(&self, y: usize) -> Result<(Vec<Glyph>, bool)> {
        let mut row = Vec::new();
        let wraps = self.walk(POINT_TAG_SCREEN, y as u32, |x, width, text, cell| {
            row.push(Glyph {
                column: x.into(),
                width,
                text: match text {
                    None | Some([]) => " ".into(),
                    Some(text) => text.iter().map(|c| shown(*c)).collect(),
                },
                link: if text.is_some() {
                    hyperlink(cell)?
                } else {
                    None
                },
            });
            Ok(())
        })?;
        Ok((row, wraps))
    }

    /// Go over the characters of a row: the column, the width, the text unless it is
    /// concealed, and the cell. True if the line goes on in the next row.
    fn walk(
        &self,
        tag: i32,
        y: u32,
        mut visit: impl FnMut(u16, usize, Option<&[u32]>, &GridRef) -> Result<()>,
    ) -> Result<bool> {
        let gone = |what: &str| Error::new(ErrorKind::InvalidData, what);
        let mut wraps = false;
        let mut cp = [0u32; 1024];
        for x in 0..self.screen()?.cols {
            let mut r = GridRef::default();
            let p = Point {
                tag,
                value: Coordinate { x, y, reserved: 0 },
            };
            let mut style = Style::default();
            let (mut raw, mut width, mut n) = (0, 0i32, 0);
            unsafe {
                if ghostty_terminal_grid_ref(self.term, p, &mut r) != 0 {
                    return Err(gone("history reference unavailable"));
                }
                if x == 0 {
                    let mut raw_row = 0;
                    check(ghostty_grid_ref_row(&r, &mut raw_row))?;
                    check(ghostty_row_get(raw_row, ROW_DATA_WRAP, out(&mut wraps)))?;
                }
                if ghostty_grid_ref_cell(&r, &mut raw) != 0
                    || ghostty_cell_get(raw, CELL_DATA_WIDE, out(&mut width)) != 0
                {
                    return Err(gone("history width unavailable"));
                }
                if width >= CELL_WIDE_SPACER_TAIL {
                    continue;
                }
                check(ghostty_grid_ref_style(&r, &mut style))?;
            }
            let cells = if width == CELL_WIDE_WIDE { 2 } else { 1 };
            // SGR 8 conceals the cell.
            if style.flags & STYLE_FLAG_INVISIBLE as u16 != 0 {
                visit(x, cells, None, &r)?;
                continue;
            }
            let code = unsafe { ghostty_grid_ref_graphemes(&r, cp.as_mut_ptr(), cp.len(), &mut n) };
            let Some(text) = cp.get(..n).filter(|_| code == 0) else {
                return Err(gone("history cell exceeds limit"));
            };
            visit(x, cells, Some(text), &r)?;
        }
        Ok(wraps)
    }
}

/// One character with its marks, and the address a program gave it.
pub struct Glyph {
    pub column: usize,
    pub width: usize,
    /// A space if it is blank or concealed.
    pub text: String,
    pub link: Option<String>,
}

fn shown(code: u32) -> char {
    match char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER) {
        c if c.is_control() => ' ',
        c => c,
    }
}

/// The address a program gave a cell. One that is not text is none.
fn hyperlink(cell: &GridRef) -> Result<Option<String>> {
    let mut size = 0;
    match unsafe { ghostty_grid_ref_hyperlink_uri(cell, null_mut(), 0, &mut size) } {
        OUT_OF_SPACE => (),
        code => return check(code).map(|()| None),
    }
    let mut uri = vec![0; size];
    check(unsafe { ghostty_grid_ref_hyperlink_uri(cell, uri.as_mut_ptr(), size, &mut size) })?;
    Ok(String::from_utf8(uri).ok())
}
/// The engine's name for the key at `code`, or 0 if it is not one Kajo sends.
fn engine_key(code: u16) -> i32 {
    KEYS.iter()
        .find(|(mac, xkb, ..)| {
            code == if cfg!(target_os = "macos") {
                *mac
            } else {
                *xkb
            }
        })
        .map_or(0, |(_, _, key, _)| *key)
}

/// macOS and XKB key codes, the engine's number for the key and its name there. From
/// the pinned src/input/keycodes.zig; the qualification test checks numbers and names.
#[rustfmt::skip]
const KEYS: &[(u16, u16, i32, &str)] = &[
    (0x32, 0x31, 1, "BACKQUOTE"),
    (0x2a, 0x33, 2, "BACKSLASH"),
    (0x21, 0x22, 3, "BRACKET_LEFT"),
    (0x1e, 0x23, 4, "BRACKET_RIGHT"),
    (0x2b, 0x3b, 5, "COMMA"),
    (0x1d, 0x13, 6, "DIGIT_0"),
    (0x12, 0x0a, 7, "DIGIT_1"),
    (0x13, 0x0b, 8, "DIGIT_2"),
    (0x14, 0x0c, 9, "DIGIT_3"),
    (0x15, 0x0d, 10, "DIGIT_4"),
    (0x17, 0x0e, 11, "DIGIT_5"),
    (0x16, 0x0f, 12, "DIGIT_6"),
    (0x1a, 0x10, 13, "DIGIT_7"),
    (0x1c, 0x11, 14, "DIGIT_8"),
    (0x19, 0x12, 15, "DIGIT_9"),
    (0x18, 0x15, 16, "EQUAL"),
    (0x0a, 0x5e, 17, "INTL_BACKSLASH"),
    (0x5e, 0x61, 18, "INTL_RO"),
    (0x5d, 0x84, 19, "INTL_YEN"),
    (0x00, 0x26, 20, "A"),
    (0x0b, 0x38, 21, "B"),
    (0x08, 0x36, 22, "C"),
    (0x02, 0x28, 23, "D"),
    (0x0e, 0x1a, 24, "E"),
    (0x03, 0x29, 25, "F"),
    (0x05, 0x2a, 26, "G"),
    (0x04, 0x2b, 27, "H"),
    (0x22, 0x1f, 28, "I"),
    (0x26, 0x2c, 29, "J"),
    (0x28, 0x2d, 30, "K"),
    (0x25, 0x2e, 31, "L"),
    (0x2e, 0x3a, 32, "M"),
    (0x2d, 0x39, 33, "N"),
    (0x1f, 0x20, 34, "O"),
    (0x23, 0x21, 35, "P"),
    (0x0c, 0x18, 36, "Q"),
    (0x0f, 0x1b, 37, "R"),
    (0x01, 0x27, 38, "S"),
    (0x11, 0x1c, 39, "T"),
    (0x20, 0x1e, 40, "U"),
    (0x09, 0x37, 41, "V"),
    (0x0d, 0x19, 42, "W"),
    (0x07, 0x35, 43, "X"),
    (0x10, 0x1d, 44, "Y"),
    (0x06, 0x34, 45, "Z"),
    (0x1b, 0x14, 46, "MINUS"),
    (0x2f, 0x3c, 47, "PERIOD"),
    (0x27, 0x30, 48, "QUOTE"),
    (0x29, 0x2f, 49, "SEMICOLON"),
    (0x2c, 0x3d, 50, "SLASH"),
    (0x33, 0x16, 53, "BACKSPACE"),
    (0x24, 0x24, 58, "ENTER"),
    (0x31, 0x41, 63, "SPACE"),
    (0x30, 0x17, 64, "TAB"),
    (0x75, 0x77, 68, "DELETE"),
    (0x77, 0x73, 69, "END"),
    (0x73, 0x6e, 71, "HOME"),
    (0x72, 0x76, 72, "INSERT"),
    (0x79, 0x75, 73, "PAGE_DOWN"),
    (0x74, 0x70, 74, "PAGE_UP"),
    (0x7d, 0x74, 75, "ARROW_DOWN"),
    (0x7b, 0x71, 76, "ARROW_LEFT"),
    (0x7c, 0x72, 77, "ARROW_RIGHT"),
    (0x7e, 0x6f, 78, "ARROW_UP"),
    (0x52, 0x5a, 80, "NUMPAD_0"),
    (0x53, 0x57, 81, "NUMPAD_1"),
    (0x54, 0x58, 82, "NUMPAD_2"),
    (0x55, 0x59, 83, "NUMPAD_3"),
    (0x56, 0x53, 84, "NUMPAD_4"),
    (0x57, 0x54, 85, "NUMPAD_5"),
    (0x58, 0x55, 86, "NUMPAD_6"),
    (0x59, 0x4f, 87, "NUMPAD_7"),
    (0x5b, 0x50, 88, "NUMPAD_8"),
    (0x5c, 0x51, 89, "NUMPAD_9"),
    (0x45, 0x56, 90, "NUMPAD_ADD"),
    (0xffff, 0x00, 92, "NUMPAD_CLEAR"),
    (0x5f, 0x81, 94, "NUMPAD_COMMA"),
    (0x41, 0x5b, 95, "NUMPAD_DECIMAL"),
    (0x4b, 0x6a, 96, "NUMPAD_DIVIDE"),
    (0x4c, 0x68, 97, "NUMPAD_ENTER"),
    (0x51, 0x7d, 98, "NUMPAD_EQUAL"),
    (0x43, 0x3f, 104, "NUMPAD_MULTIPLY"),
    (0x4e, 0x52, 107, "NUMPAD_SUBTRACT"),
    (0x35, 0x09, 120, "ESCAPE"),
    (0x7a, 0x43, 121, "F1"),
    (0x78, 0x44, 122, "F2"),
    (0x63, 0x45, 123, "F3"),
    (0x76, 0x46, 124, "F4"),
    (0x60, 0x47, 125, "F5"),
    (0x61, 0x48, 126, "F6"),
    (0x62, 0x49, 127, "F7"),
    (0x64, 0x4a, 128, "F8"),
    (0x65, 0x4b, 129, "F9"),
    (0x6d, 0x4c, 130, "F10"),
    (0x67, 0x5f, 131, "F11"),
    (0x6f, 0x60, 132, "F12"),
    (0x69, 0xbf, 133, "F13"),
    (0x6b, 0xc0, 134, "F14"),
    (0x71, 0xc1, 135, "F15"),
    (0x6a, 0xc2, 136, "F16"),
    (0x40, 0xc3, 137, "F17"),
    (0x4f, 0xc4, 138, "F18"),
    (0x50, 0xc5, 139, "F19"),
    (0x5a, 0xc6, 140, "F20"),
    (0xffff, 0xc7, 141, "F21"),
    (0xffff, 0xc8, 142, "F22"),
    (0xffff, 0xc9, 143, "F23"),
    (0xffff, 0xca, 144, "F24"),
];

// Handwritten subset of ghostty/vt.h at 2f1c682. Only the adapter calls C.
mod abi {
    use super::*;
    pub(super) type H = *mut c_void;
    type R = i32;
    // The qualification test checks these same selectors against the pinned C headers.
    macro_rules! selectors {
        ($($(#[$attr:meta])* $key:ident = $value:expr;)*) => {
            $($(#[$attr])* pub(super) const $key: i32 = $value;)*
            #[cfg(test)]
            const SELECTORS: &[(&str, i32)] = &[$($(#[$attr])* (stringify!($key), $key)),*];
        };
    }
    selectors! {
        TERMINAL_OPT_USERDATA = 1;
        TERMINAL_OPT_WRITE_PTY = 2;
        TERMINAL_OPT_BELL = 3;
        TERMINAL_OPT_COLOR_SCHEME = 8;
        TERMINAL_OPT_COLOR_FOREGROUND = 12;
        TERMINAL_OPT_COLOR_BACKGROUND = 13;
        TERMINAL_OPT_COLOR_CURSOR = 14;
        TERMINAL_OPT_COLOR_PALETTE = 15;
        TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT = 16;
        TERMINAL_OPT_KITTY_IMAGE_MEDIUM_FILE = 17;
        TERMINAL_OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE = 18;
        TERMINAL_OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM = 19;
        TERMINAL_OPT_DEFAULT_CURSOR_STYLE = 23;
        TERMINAL_OPT_DEFAULT_CURSOR_BLINK = 24;
        TERMINAL_OPT_SCROLLBACK_MAX_BYTES = 28;
        TERMINAL_OPT_SCROLLBACK_MAX_LINES = 29;
        TERMINAL_OPT_CONTINUATION_MAX_BYTES = 32;
        TERMINAL_OPT_MODE = 35;
        TERMINAL_OPT_MODE_DEFAULT = 34;
        TERMINAL_DATA_COLS = 1;
        TERMINAL_DATA_ROWS = 2;
        TERMINAL_DATA_CURSOR_X = 3;
        TERMINAL_DATA_CURSOR_Y = 4;
        TERMINAL_DATA_CURSOR_PENDING_WRAP = 5;
        TERMINAL_DATA_ACTIVE_SCREEN = 6;
        TERMINAL_DATA_CURSOR_VISIBLE = 7;
        TERMINAL_DATA_KITTY_KEYBOARD_FLAGS = 8;
        TERMINAL_DATA_SCROLLBAR = 9;
        TERMINAL_DATA_TITLE = 12;
        TERMINAL_DATA_SCROLLBACK_ROWS = 15;
        TERMINAL_DATA_KITTY_IMAGE_MEDIUM_FILE = 27;
        TERMINAL_DATA_KITTY_IMAGE_MEDIUM_TEMP_FILE = 28;
        TERMINAL_DATA_KITTY_IMAGE_MEDIUM_SHARED_MEM = 29;
        TERMINAL_DATA_MODE = 37;
        #[cfg(target_os = "macos")]
        TERMINAL_DATA_MOUSE_SHAPE = 41;
        RENDER_STATE_DATA_ROW_ITERATOR = 4;
        RENDER_STATE_DATA_CURSOR_VISUAL_STYLE = 10;
        RENDER_STATE_DATA_CURSOR_BLINKING = 12;
        COLOR_SCHEME_LIGHT = 0;
        COLOR_SCHEME_DARK = 1;
        CURSOR_STYLE_BAR = 0;
        CURSOR_STYLE_BLOCK = 1;
        CURSOR_STYLE_UNDERLINE = 2;
        CURSOR_STYLE_BLOCK_HOLLOW = 3;
        RENDER_STATE_ROW_DATA_RAW = 2;
        ROW_DATA_WRAP = 1;
        RENDER_STATE_ROW_DATA_CELLS = 3;
        RENDER_STATE_ROW_CELLS_DATA_RAW = 1;
        RENDER_STATE_ROW_CELLS_DATA_STYLE = 2;
        RENDER_STATE_ROW_CELLS_DATA_BG_COLOR = 5;
        RENDER_STATE_ROW_CELLS_DATA_FG_COLOR = 6;
        RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8 = 9;
        CELL_DATA_WIDE = 3;
        CELL_WIDE_SPACER_TAIL = 2;
        CELL_WIDE_WIDE = 1;
        STYLE_FLAG_INVISIBLE = 32;
        POINT_TAG_ACTIVE = 0;
        POINT_TAG_SCREEN = 2;
        POINT_TAG_HISTORY = 3;
        SEARCH_STATUS_FEED_REQUIRED = 1;
        SEARCH_STATUS_COMPLETE = 2;
        SEARCH_OPT_NEEDLE = 1;
        SEARCH_DATA_TOTAL_MATCHES = 3;
        SEARCH_DATA_MATCHES = 6;
        TERMINAL_SCROLL_VIEWPORT_DELTA = 2;
        FORMATTER_FORMAT_VT = 1;
        FORMATTER_OPT_EMIT = 1;
        FORMATTER_OPT_UNWRAP = 2;
        FORMATTER_OPT_EXTRAS = 5;
        FORMATTER_OPT_SELECTION = 4;
        NO_VALUE = -4;
        OUT_OF_SPACE = -3;
        UNSUPPORTED = -8;
    }

    #[test]
    #[ignore = "qualification requires KAJO_VT_HEADERS pointing at the pinned C headers"]
    fn pinned_headers() {
        use std::{
            io::Write,
            mem::{align_of, offset_of, size_of},
            process::{Command, Stdio},
        };
        let mut c = String::from("#include <stddef.h>\n#include <ghostty/vt.h>\n");
        for (key, value) in SELECTORS {
            c += &format!("_Static_assert(GHOSTTY_{key} == {value}, \"{key}\");\n");
        }
        for (_, _, key, name) in KEYS {
            c += &format!("_Static_assert(GHOSTTY_KEY_{name} == {key}, \"{name}\");\n");
        }
        macro_rules! layout {
            ($rust:ty, $name:ident $(, $field:ident)*) => {
                let name = stringify!($name);
                c += &format!("_Static_assert(sizeof({name}) == {} && _Alignof({name}) == {}, \"{name}\");\n",
                              size_of::<$rust>(), align_of::<$rust>());
                $(
                    let field = stringify!($field);
                    c += &format!("_Static_assert(offsetof({name}, {field}) == {}, \"{name}.{field}\");\n",
                                  offset_of!($rust, $field));
                )*
            }
        }
        layout!(Buf, GhosttyBuffer, ptr, cap, len);
        layout!(Str, GhosttyString, ptr, len);
        layout!(Mode, GhosttyTerminalModeConfig, mode, value);
        layout!(Style, GhosttyStyle, flags, reserved);
        layout!(Point, GhosttyPoint, tag, value);
        layout!(Coordinate, GhosttyPointValue);
        layout!(GridRef, GhosttyGridRef, node, x, y);
        layout!(Selection, GhosttySelection, start, end, rectangle);
        layout!(Matches, GhosttySelectionBuffer, ptr, cap, len);
        layout!(Place, GhosttyPointCoordinate, x, y);
        layout!(i32, GhosttySearchStatus);
        layout!(i32, GhosttyFormatterFormat);
        layout!(i32, GhosttyFormatterOption);
        layout!(u32, GhosttyFormatterExtras);
        layout!(i32, GhosttyPointTag);
        {
            layout!(Scroll, GhosttyTerminalScrollViewport, tag, value);
            layout!(Scrollbar, GhosttyTerminalScrollbar, total, offset, len);
        }
        layout!([u8; 3], GhosttyColorRgb);
        layout!(u64, GhosttyCell);
        layout!(i32, GhosttyCellWide);
        layout!(i32, GhosttyColorScheme);
        layout!(i32, GhosttyCursorStyle);
        layout!(i32, GhosttyTerminalScreen);
        layout!(i32, GhosttyResult);
        layout!(i32, GhosttyKey);
        layout!(i32, GhosttyKeyAction);
        layout!(u16, GhosttyMods);
        c += &format!(
            "_Static_assert(offsetof(GhosttyPointCoordinate, y) == {}, \"coordinate.y\");\n",
            offset_of!(Coordinate, y)
        );
        c += "void reply(GhosttyTerminal, void *, const uint8_t *, size_t);\nGhosttyTerminalWritePtyFn callback = reply;\nvoid ring(GhosttyTerminal, void *);\nGhosttyTerminalBellFn bell = ring;\nbool scheme(GhosttyTerminal, void *, GhosttyColorScheme *);\nGhosttyTerminalColorSchemeFn colors = scheme;\n";
        let mut cc = Command::new("cc")
            .args(["-std=c11", "-Werror", "-fsyntax-only", "-x", "c", "-I"])
            .arg(std::env::var_os("KAJO_VT_HEADERS").expect("set KAJO_VT_HEADERS"))
            .arg("-")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        cc.stdin.take().unwrap().write_all(c.as_bytes()).unwrap();
        assert!(cc.wait().unwrap().success());
    }
    #[repr(C)]
    pub(super) struct Buf {
        pub ptr: *mut u8,
        pub cap: usize,
        pub len: usize,
    }
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct Str {
        pub ptr: *const u8,
        pub len: usize,
    }
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct Style {
        colors: [[u8; 4]; 3],
        pub flags: u16,
        reserved: u16,
    }
    #[repr(C)]
    pub(super) struct Mode {
        pub mode: u16,
        pub value: bool,
    }
    #[repr(C, align(8))]
    pub(super) struct Coordinate {
        pub x: u16,
        pub y: u32,
        pub reserved: u64,
    }
    #[repr(C)]
    pub(super) struct Point {
        pub tag: i32,
        pub value: Coordinate,
    }
    #[repr(C)]
    #[derive(Default, PartialEq)]
    pub(super) struct GridRef {
        /// The page. Only good for telling whether two cells are in the same one.
        pub node: H,
        x: u16,
        y: u16,
    }
    #[repr(C)]
    #[derive(Default, PartialEq)]
    pub(super) struct Selection {
        pub start: GridRef,
        pub end: GridRef,
        rectangle: bool,
    }
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct Matches {
        pub ptr: *mut Selection,
        pub cap: usize,
        pub len: usize,
    }
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct Place {
        pub x: u16,
        pub y: u32,
    }
    /// Moves by `value` rows, up when negative. The C value is a union of
    /// words, padded to 16 bytes.
    #[repr(C)]
    pub(super) struct Scroll {
        pub tag: i32,
        pub value: [isize; 2],
    }
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct Scrollbar {
        pub total: u64,
        pub offset: u64,
        pub len: u64,
    }
    unsafe extern "C" {
        pub(super) fn ghostty_key_encoder_new(a: *const c_void, e: *mut H) -> R;
        pub(super) fn ghostty_key_encoder_free(e: H);
        pub(super) fn ghostty_key_encoder_set_from_terminal(e: H, t: H) -> R;
        pub(super) fn ghostty_key_encoder_encode(
            e: H,
            event: H,
            buf: *mut u8,
            n: usize,
            written: *mut usize,
        ) -> R;
        pub(super) fn ghostty_key_event_new(a: *const c_void, event: *mut H) -> R;
        pub(super) fn ghostty_key_event_free(event: H);
        pub(super) fn ghostty_key_event_set_action(event: H, action: i32) -> R;
        pub(super) fn ghostty_key_event_set_key(event: H, key: i32) -> R;
        pub(super) fn ghostty_key_event_set_mods(event: H, mods: u16) -> R;
        pub(super) fn ghostty_key_event_set_consumed_mods(event: H, mods: u16) -> R;
        pub(super) fn ghostty_key_event_set_unshifted_codepoint(event: H, plain: u32) -> R;
        pub(super) fn ghostty_key_event_set_utf8(event: H, text: Str) -> R;
        pub(super) fn ghostty_search_new(a: *const c_void, s: *mut H, t: H) -> R;
        pub(super) fn ghostty_search_free(s: H);
        pub(super) fn ghostty_search_tick(s: H, status: *mut i32) -> R;
        pub(super) fn ghostty_search_feed(s: H) -> R;
        pub(super) fn ghostty_search_set(s: H, key: i32, value: *const c_void) -> R;
        pub(super) fn ghostty_search_get(s: H, key: i32, value: *mut c_void) -> R;
        pub(super) fn ghostty_terminal_point_from_grid_ref(
            t: H,
            cell: *const GridRef,
            tag: i32,
            out: *mut Place,
        ) -> R;
        pub(super) fn ghostty_terminal_grid_ref_track(t: H, p: Point, r: *mut H) -> R;
        pub(super) fn ghostty_tracked_grid_ref_free(r: H);
        pub(super) fn ghostty_tracked_grid_ref_point(r: H, tag: i32, out: *mut Place) -> R;
        pub(super) fn ghostty_tracked_grid_ref_snapshot(r: H, out: *mut GridRef) -> R;
        pub(super) fn ghostty_terminal_scroll_viewport(t: H, to: Scroll) -> R;
        pub(super) fn ghostty_terminal_new(
            a: *const c_void,
            out: *mut H,
            cols: u16,
            rows: u16,
        ) -> R;
        pub(super) fn ghostty_terminal_free(t: H);
        pub(super) fn ghostty_terminal_set(t: H, key: i32, value: *const c_void) -> R;
        pub(super) fn ghostty_terminal_get(t: H, key: i32, value: *mut c_void) -> R;
        pub(super) fn ghostty_terminal_vt_write(t: H, data: *const u8, len: usize);
        pub(super) fn ghostty_terminal_resize(t: H, c: u16, r: u16, cw: u32, ch: u32) -> R;
        pub(super) fn ghostty_render_state_new(a: *const c_void, s: *mut H) -> R;
        pub(super) fn ghostty_render_state_free(s: H);
        pub(super) fn ghostty_render_state_update(s: H, t: H) -> R;
        pub(super) fn ghostty_render_state_clean(s: H) -> R;
        pub(super) fn ghostty_render_state_get(s: H, key: i32, value: *mut c_void) -> R;
        pub(super) fn ghostty_render_state_row_iterator_new(a: *const c_void, s: *mut H) -> R;
        pub(super) fn ghostty_render_state_row_iterator_free(s: H);
        pub(super) fn ghostty_render_state_row_iterator_next(s: H) -> bool;
        pub(super) fn ghostty_render_state_row_iterator_next_dirty(s: H, y: *mut u16) -> bool;
        pub(super) fn ghostty_render_state_row_get(s: H, key: i32, value: *mut c_void) -> R;
        pub(super) fn ghostty_render_state_row_cells_new(a: *const c_void, s: *mut H) -> R;
        pub(super) fn ghostty_render_state_row_cells_free(s: H);
        pub(super) fn ghostty_render_state_row_cells_next(s: H) -> bool;
        pub(super) fn ghostty_render_state_row_cells_get(s: H, key: i32, value: *mut c_void) -> R;
        pub(super) fn ghostty_grid_ref_cell(r: *const GridRef, cell: *mut u64) -> i32;
        pub(super) fn ghostty_grid_ref_row(r: *const GridRef, row: *mut u64) -> i32;
        pub(super) fn ghostty_grid_ref_style(r: *const GridRef, style: *mut Style) -> i32;
        pub(super) fn ghostty_row_get(row: u64, key: i32, out: H) -> i32;
        pub(super) fn ghostty_cell_get(cell: u64, key: i32, out: H) -> i32;
        pub(super) fn ghostty_terminal_grid_ref(t: H, p: Point, r: *mut GridRef) -> i32;
        pub(super) fn ghostty_formatter_terminal_new(a: *const c_void, f: *mut H, t: H) -> R;
        pub(super) fn ghostty_formatter_set(f: H, key: i32, value: *const c_void) -> R;
        pub(super) fn ghostty_formatter_format_buf(
            f: H,
            buf: *mut u8,
            n: usize,
            written: *mut usize,
        ) -> R;
        pub(super) fn ghostty_formatter_free(f: H);
        pub(super) fn ghostty_grid_ref_graphemes(
            r: *const GridRef,
            buf: *mut u32,
            n: usize,
            w: *mut usize,
        ) -> i32;
        pub(super) fn ghostty_grid_ref_hyperlink_uri(
            r: *const GridRef,
            buf: *mut u8,
            n: usize,
            w: *mut usize,
        ) -> i32;
    }
}
