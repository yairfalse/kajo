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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    #[default]
    Block,
    Bar,
    Underline,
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
    pixels: (u32, u32),
    replies: Rc<RefCell<Replies>>,
    #[cfg(test)]
    pub fail_after_resize: bool,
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
            pixels: c.cell_pixels,
            #[cfg(test)]
            fail_after_resize: false,
            replies: Rc::new(RefCell::new(Replies {
                buf: Vec::new(),
                limit: c.reply_bytes,
                omitted: 0,
                rang: false,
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
    /// Whether the wheel sends arrow keys to a full-screen program.
    pub fn alternate_scroll(&self) -> Result<bool> {
        self.mode(1007)
    }
    pub fn application_cursor(&self) -> Result<bool> {
        self.mode(1)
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

    /// Keep about this many rows above the screen, instead of a number of
    /// bytes. The engine drops whole pages, so the number is not exact.
    pub fn keep_rows(&mut self, rows: usize) -> Result<()> {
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

    /// Show the terminal as it is now to the search, before `searched`.
    pub fn search_feed(&mut self) -> Result<()> {
        unsafe { check(ghostty_search_feed(self.search)) }
    }

    /// Go to the next match, up or down, and around at the ends. The first one
    /// is the newest. Moves the view if the match is not in it. False if there
    /// is none.
    pub fn search_select(&mut self, up: bool) -> Result<bool> {
        let go = if up || self.searched()?.is_none() {
            ghostty_search_select_next
        } else {
            ghostty_search_select_prev
        };
        match unsafe { go(self.search) } {
            NO_VALUE => Ok(false),
            code => check(code).map(|()| true),
        }
    }

    /// Which match is selected, counted from the newest, and how many there are.
    pub fn search_count(&self) -> Result<(usize, usize)> {
        let (mut at, mut total) = (0usize, 0usize);
        if self.search.is_null() {
            return Ok((at, total));
        }
        unsafe {
            check(ghostty_search_get(
                self.search,
                SEARCH_DATA_TOTAL_MATCHES,
                out(&mut total),
            ))?;
            match ghostty_search_get(self.search, SEARCH_DATA_SELECTED_INDEX, out(&mut at)) {
                NO_VALUE => return Ok((0, total)),
                code => check(code)?,
            }
        }
        Ok((at + 1, total))
    }

    /// The first and last cell of the selected match, as row and column. Rows
    /// count from the oldest one kept. Call `search_feed` first if the terminal
    /// changed.
    pub fn searched(&self) -> Result<Option<[(usize, usize); 2]>> {
        if self.search.is_null() {
            return Ok(None);
        }
        let mut found = Selection::default();
        unsafe {
            match ghostty_search_get(self.search, SEARCH_DATA_SELECTED_MATCH, out(&mut found)) {
                NO_VALUE => return Ok(None),
                code => check(code)?,
            }
        }
        let mut ends = [(0, 0); 2];
        for (cell, end) in [&found.start, &found.end].into_iter().zip(&mut ends) {
            let mut at = Place::default();
            unsafe {
                match ghostty_terminal_point_from_grid_ref(
                    self.term,
                    cell,
                    POINT_TAG_SCREEN,
                    &mut at,
                ) {
                    NO_VALUE => return Ok(None),
                    code => check(code)?,
                }
            }
            *end = (at.y as usize, at.x.into());
        }
        ends.sort_unstable();
        Ok(Some(ends))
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
    /// The cursor a program asked for, as of the last `rows`.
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
        mut append: impl FnMut(&mut Vec<u8>, Cell<'_>),
    ) -> Result<Vec<(u16, Vec<u8>)>> {
        unsafe {
            check(ghostty_render_state_update(self.state, self.term))?;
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
        let mut wraps = false;
        let mut cp = [0u32; 1024];
        for x in 0..screen.cols {
            let mut r = GridRef::default();
            let p = Point {
                tag: POINT_TAG_HISTORY,
                value: Coordinate { x, y, reserved: 0 },
            };
            unsafe {
                if ghostty_terminal_grid_ref(self.term, p, &mut r) != 0 {
                    return Err(Error::new(
                        ErrorKind::InvalidData,
                        "history reference unavailable",
                    ));
                }
                if x == 0 {
                    let mut raw_row = 0;
                    check(ghostty_grid_ref_row(&r, &mut raw_row))?;
                    check(ghostty_row_get(raw_row, ROW_DATA_WRAP, out(&mut wraps)))?;
                }
                let mut raw = 0;
                let mut width = 0i32;
                if ghostty_grid_ref_cell(&r, &mut raw) != 0
                    || ghostty_cell_get(raw, CELL_DATA_WIDE, out(&mut width)) != 0
                {
                    return Err(Error::new(
                        ErrorKind::InvalidData,
                        "history width unavailable",
                    ));
                }
                if width >= CELL_WIDE_SPACER_TAIL {
                    continue;
                }
                // SGR 8 conceals the cell. Do not copy its grapheme into
                // any history reply, even for search or accessibility.
                let mut style = Style::default();
                check(ghostty_grid_ref_style(&r, &mut style))?;
                if style.flags & STYLE_FLAG_INVISIBLE as u16 != 0 {
                    row.push(' ');
                    if width == CELL_WIDE_WIDE {
                        row.push(' ');
                    }
                    continue;
                }
                let mut n = 0;
                if ghostty_grid_ref_graphemes(&r, cp.as_mut_ptr(), cp.len(), &mut n) != 0
                    || n > cp.len()
                {
                    return Err(Error::new(
                        ErrorKind::InvalidData,
                        "history cell exceeds limit",
                    ));
                }
                if n == 0 {
                    row.push(' ')
                } else {
                    for c in &cp[..n] {
                        let ch = char::from_u32(*c).unwrap_or(char::REPLACEMENT_CHARACTER);
                        row.push(if ch.is_control() { ' ' } else { ch })
                    }
                }
            }
        }
        if !wraps {
            row.truncate(row.trim_end_matches(' ').len());
        }
        Ok((row, wraps))
    }
}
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
        TERMINAL_OPT_COLOR_PALETTE = 15;
        TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT = 16;
        TERMINAL_OPT_KITTY_IMAGE_MEDIUM_FILE = 17;
        TERMINAL_OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE = 18;
        TERMINAL_OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM = 19;
        TERMINAL_OPT_DEFAULT_CURSOR_STYLE = 23;
        TERMINAL_OPT_SCROLLBACK_MAX_BYTES = 28;
        TERMINAL_OPT_SCROLLBACK_MAX_LINES = 29;
        TERMINAL_OPT_CONTINUATION_MAX_BYTES = 32;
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
        POINT_TAG_SCREEN = 2;
        POINT_TAG_HISTORY = 3;
        SEARCH_STATUS_FEED_REQUIRED = 1;
        SEARCH_STATUS_COMPLETE = 2;
        SEARCH_OPT_NEEDLE = 1;
        SEARCH_DATA_TOTAL_MATCHES = 3;
        SEARCH_DATA_SELECTED_INDEX = 4;
        SEARCH_DATA_SELECTED_MATCH = 5;
        TERMINAL_SCROLL_VIEWPORT_DELTA = 2;
        NO_VALUE = -4;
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
        layout!(Place, GhosttyPointCoordinate, x, y);
        layout!(i32, GhosttySearchStatus);
        layout!(i32, GhosttyPointTag);
        {
            layout!(Scroll, GhosttyTerminalScrollViewport, tag, value);
            layout!(Scrollbar, GhosttyTerminalScrollbar, total, offset, len);
        }
        layout!([u8; 3], GhosttyColorRgb);
        layout!(u64, GhosttyCell);
        layout!(i32, GhosttyCellWide);
        layout!(i32, GhosttyCursorStyle);
        layout!(i32, GhosttyTerminalScreen);
        layout!(i32, GhosttyResult);
        c += &format!(
            "_Static_assert(offsetof(GhosttyPointCoordinate, y) == {}, \"coordinate.y\");\n",
            offset_of!(Coordinate, y)
        );
        c += "void reply(GhosttyTerminal, void *, const uint8_t *, size_t);\nGhosttyTerminalWritePtyFn callback = reply;\nvoid ring(GhosttyTerminal, void *);\nGhosttyTerminalBellFn bell = ring;\n";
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
    #[derive(Default)]
    pub(super) struct GridRef {
        node: H,
        x: u16,
        y: u16,
    }
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct Selection {
        pub start: GridRef,
        pub end: GridRef,
        rectangle: bool,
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
        pub(super) fn ghostty_search_new(a: *const c_void, s: *mut H, t: H) -> R;
        pub(super) fn ghostty_search_free(s: H);
        pub(super) fn ghostty_search_tick(s: H, status: *mut i32) -> R;
        pub(super) fn ghostty_search_feed(s: H) -> R;
        pub(super) fn ghostty_search_select_next(s: H) -> R;
        pub(super) fn ghostty_search_select_prev(s: H) -> R;
        pub(super) fn ghostty_search_set(s: H, key: i32, value: *const c_void) -> R;
        pub(super) fn ghostty_search_get(s: H, key: i32, value: *mut c_void) -> R;
        pub(super) fn ghostty_terminal_point_from_grid_ref(
            t: H,
            cell: *const GridRef,
            tag: i32,
            out: *mut Place,
        ) -> R;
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
        pub(super) fn ghostty_grid_ref_graphemes(
            r: *const GridRef,
            buf: *mut u32,
            n: usize,
            w: *mut usize,
        ) -> i32;
    }
}
