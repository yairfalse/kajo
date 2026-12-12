// Narrow handwritten ABI for the exact upstream revision in README.md.
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
};
type H = *mut c_void;
type R = i32;
#[repr(C)]
struct Buf {
    ptr: *mut u8,
    cap: usize,
    len: usize,
}
unsafe extern "C" {
    fn ghostty_terminal_new(a: *const c_void, out: *mut H, cols: u16, rows: u16) -> R;
    fn ghostty_terminal_free(t: H);
    fn ghostty_terminal_set(t: H, key: i32, value: *const c_void) -> R;
    fn ghostty_terminal_get(t: H, key: i32, value: *mut c_void) -> R;
    fn ghostty_terminal_vt_write(t: H, data: *const u8, len: usize);
    fn ghostty_terminal_resize(t: H, c: u16, r: u16, cw: u32, ch: u32) -> R;
    fn ghostty_render_state_new(a: *const c_void, s: *mut H) -> R;
    fn ghostty_render_state_free(s: H);
    fn ghostty_render_state_update(s: H, t: H) -> R;
    fn ghostty_render_state_clean(s: H) -> R;
    fn ghostty_render_state_get(s: H, key: i32, value: *mut c_void) -> R;
    fn ghostty_render_state_row_iterator_new(a: *const c_void, s: *mut H) -> R;
    fn ghostty_render_state_row_iterator_free(s: H);
    fn ghostty_render_state_row_iterator_next(s: H) -> bool;
    fn ghostty_render_state_row_iterator_next_dirty(s: H, y: *mut u16) -> bool;
    fn ghostty_render_state_row_get(s: H, key: i32, value: *mut c_void) -> R;
    fn ghostty_render_state_row_cells_new(a: *const c_void, s: *mut H) -> R;
    fn ghostty_render_state_row_cells_free(s: H);
    fn ghostty_render_state_row_cells_next(s: H) -> bool;
    fn ghostty_render_state_row_cells_get(s: H, key: i32, value: *mut c_void) -> R;
}
#[track_caller]
fn ok(r: R) {
    assert_eq!(r, 0, "Ghostty C call failed");
}
fn out<T>(v: &mut T) -> H {
    (v as *mut T).cast()
}
fn val<T>(v: &T) -> *const c_void {
    (v as *const T).cast()
}
const CONT: usize = 4096;
pub const MAX: usize = 4 * 1024 * 1024;
/// Kajo Ink's sixteen ANSI colours: the `KAJO` preset of rust/theme.rs, which a test
/// keeps this copy equal to.
pub const KAJO_ANSI: [u32; 16] = [
    0x2A2825, 0xEE5232, 0x9DB868, 0xF4C300, 0x6F95E0, 0xC68AB8, 0x6FB5B0, 0xD8CFBE, 0x7A756B,
    0xFF6E4A, 0xB5CF7F, 0xFFD83D, 0x93B1F0, 0xDDA6CF, 0x8FD0CA, 0xFFF8EA,
];
/// The palette the host resolves cell colours with, so every viewer shows Kajo's
/// colours: Kajo Ink's sixteen, then the standard 6×6×6 cube and grey ramp.
pub fn palette() -> [[u8; 3]; 256] {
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
pub struct Term(H);
impl Drop for Term {
    fn drop(&mut self) {
        unsafe { ghostty_terminal_free(self.0) }
    }
}
impl Term {
    pub fn new() -> Self {
        unsafe {
            let mut h = null_mut();
            ok(ghostty_terminal_new(null(), &mut h, 80, 24));
            let rc = ghostty_terminal_set(h, 16, val(&0u64));
            assert!(rc == 0 || rc == -8, "cannot disable image storage: {rc}");
            // File and shared memory use bool. Temp-file medium uses a GhosttyString directory, not bool.
            for k in [17, 18, 19] {
                let rc = ghostty_terminal_set(h, k, null());
                assert!(rc == 0 || rc == -8, "disable image medium {k}: {rc}");
            }
            for k in [27, 29] {
                let mut enabled = false;
                let rc = ghostty_terminal_get(h, k, out(&mut enabled));
                assert!(
                    rc == -8 || (rc == 0 && !enabled),
                    "unsafe image medium {k}: {rc}"
                );
            }
            #[repr(C)]
            struct GhosttyString {
                ptr: *const u8,
                len: usize,
            }
            let mut tmp = GhosttyString {
                ptr: null(),
                len: 0,
            };
            let rc = ghostty_terminal_get(h, 28, out(&mut tmp));
            assert!(
                rc == -8 || (rc == 0 && tmp.len == 0),
                "unsafe temporary image directory"
            );
            ok(ghostty_terminal_set(h, 32, val(&CONT)));
            ok(ghostty_terminal_set(h, 28, val(&(512 * 1024usize))));
            // GHOSTTY_TERMINAL_OPT_COLOR_PALETTE: 256 GhosttyColorRgb, three bytes each.
            let p = palette();
            ok(ghostty_terminal_set(h, 15, p.as_ptr().cast()));
            Self(h)
        }
    }
    pub fn feed(&mut self, b: &[u8]) {
        unsafe { ghostty_terminal_vt_write(self.0, b.as_ptr(), b.len()) }
    }
    pub fn resize(&mut self, c: u16, r: u16) {
        unsafe { ok(ghostty_terminal_resize(self.0, c, r, 9, 18)) }
    }
    fn get<T: Default>(&self, k: i32) -> T {
        unsafe {
            let mut v = T::default();
            ok(ghostty_terminal_get(self.0, k, out(&mut v)));
            v
        }
    }
    pub fn meta(&self) -> [u16; 10] {
        [
            self.get(1),
            self.get(2),
            self.get(3),
            self.get(4),
            self.get::<i32>(6) as u16,
            self.get::<bool>(7) as u16,
            self.get::<bool>(5) as u16,
            self.get::<u8>(8) as u16,
            self.get::<usize>(15).min(u16::MAX as usize) as u16,
            if self.mode(1003) {
                3
            } else if self.mode(1002) {
                2
            } else if self.mode(1000) {
                1
            } else {
                0
            },
        ]
    }
}
// Rows carry complete UTF-8 graphemes and resolved foreground/background overrides,
// not font glyphs or VT sequences. One length byte bounds a cell in this experiment.
pub struct Render {
    state: H,
    iter: H,
    cells: H,
}
impl Drop for Render {
    fn drop(&mut self) {
        unsafe {
            ghostty_render_state_row_cells_free(self.cells);
            ghostty_render_state_row_iterator_free(self.iter);
            ghostty_render_state_free(self.state)
        }
    }
}
impl Render {
    pub fn new() -> Self {
        unsafe {
            let (mut state, mut iter, mut cells) = (null_mut(), null_mut(), null_mut());
            ok(ghostty_render_state_new(null(), &mut state));
            ok(ghostty_render_state_row_iterator_new(null(), &mut iter));
            ok(ghostty_render_state_row_cells_new(null(), &mut cells));
            Self { state, iter, cells }
        }
    }
    pub fn rows(&mut self, t: &Term, all: bool) -> Vec<(u16, Vec<u8>)> {
        unsafe {
            ok(ghostty_render_state_update(self.state, t.0));
            ok(ghostty_render_state_get(self.state, 4, out(&mut self.iter)));
            let mut result = Vec::new();
            let mut y = 0;
            while if all {
                ghostty_render_state_row_iterator_next(self.iter)
            } else {
                ghostty_render_state_row_iterator_next_dirty(self.iter, &mut y)
            } {
                let mut row = Vec::new();
                ok(ghostty_render_state_row_get(
                    self.iter,
                    3,
                    out(&mut self.cells),
                ));
                while ghostty_render_state_row_cells_next(self.cells) {
                    let mut raw = 0u64;
                    let mut width = 0i32;
                    let mut style = [0u16; 8];
                    ok(ghostty_render_state_row_cells_get(
                        self.cells,
                        1,
                        out(&mut raw),
                    ));
                    ok(ghostty_cell_get(raw, 3, out(&mut width)));
                    ok(ghostty_render_state_row_cells_get(
                        self.cells,
                        2,
                        out(&mut style),
                    ));
                    row.push(width as u8);
                    row.extend(style[6].to_le_bytes());
                    let mut text = [0u8; 4096];
                    let mut b = Buf {
                        ptr: text.as_mut_ptr(),
                        cap: text.len(),
                        len: 0,
                    };
                    ok(ghostty_render_state_row_cells_get(
                        self.cells,
                        9,
                        out(&mut b),
                    ));
                    row.extend((b.len as u16).to_le_bytes());
                    row.extend_from_slice(&text[..b.len]);
                    for k in [6, 5] {
                        let mut rgb = [0u8; 3];
                        match ghostty_render_state_row_cells_get(self.cells, k, out(&mut rgb)) {
                            0 => {
                                row.push(1);
                                row.extend_from_slice(&rgb)
                            }
                            -4 => row.push(0),
                            v => panic!("color {v}"),
                        }
                    }
                }
                result.push((y, row));
                y += 1;
            }
            ok(ghostty_render_state_clean(self.state));
            result
        }
    }
}
impl Term {
    pub fn paste(&self) -> bool {
        self.mode(2004)
    }
    pub fn mode(&self, number: u16) -> bool {
        #[repr(C)]
        struct M {
            mode: u16,
            value: bool,
        }
        let mut m = M {
            mode: number,
            value: false,
        };
        unsafe { ok(ghostty_terminal_get(self.0, 37, out(&mut m))) }
        m.value
    }
}
#[repr(C)]
struct Point {
    tag: i32,
    pad: u32,
    xy: u64,
    reserved: u64,
}
#[repr(C)]
struct GridRef {
    node: H,
    x: u16,
    y: u16,
}
unsafe extern "C" {
    fn ghostty_grid_ref_cell(r: *const GridRef, cell: *mut u64) -> i32;
    fn ghostty_cell_get(cell: u64, key: i32, out: H) -> i32;
    fn ghostty_terminal_grid_ref(t: H, p: Point, r: *mut GridRef) -> i32;
    fn ghostty_grid_ref_graphemes(r: *const GridRef, buf: *mut u32, n: usize, w: *mut usize)
    -> i32;
}
impl Term {
    pub fn history(&self, start: u32, limit: u16) -> std::io::Result<Vec<String>> {
        let m = self.meta();
        if limit == 0 || limit > 64 || start > u32::from(m[8]) {
            return Err(crate::io::bad("invalid history range"));
        }
        let mut lines = vec![];
        let mut total = 0usize;
        for y in start..(start + u32::from(limit)).min(u32::from(m[8])) {
            let mut row = String::new();
            for x in 0..m[0] {
                let mut r = GridRef {
                    node: null_mut(),
                    x: 0,
                    y: 0,
                };
                let p = Point {
                    tag: 3,
                    pad: 0,
                    xy: u64::from(x) | (u64::from(y) << 32),
                    reserved: 0,
                };
                unsafe {
                    if ghostty_terminal_grid_ref(self.0, p, &mut r) != 0 {
                        return Err(crate::io::bad("history reference unavailable"));
                    }
                    let mut raw = 0;
                    let mut width = 0i32;
                    if ghostty_grid_ref_cell(&r, &mut raw) != 0
                        || ghostty_cell_get(raw, 3, out(&mut width)) != 0
                    {
                        return Err(crate::io::bad("history width unavailable"));
                    }
                    if width >= 2 {
                        continue;
                    }
                    let mut cp = [0u32; 1024];
                    let mut n = 0;
                    if ghostty_grid_ref_graphemes(&r, cp.as_mut_ptr(), cp.len(), &mut n) != 0
                        || n > cp.len()
                    {
                        return Err(crate::io::bad("history cell exceeds limit"));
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
            let row = row.trim_end().to_owned();
            total += row.len();
            if total > 256 * 1024 {
                return Err(crate::io::bad("request fewer history rows"));
            }
            lines.push(row);
        }
        Ok(lines)
    }
}
