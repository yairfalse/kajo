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
#[link(name = "ghostty-vt")]
unsafe extern "C" {
    fn ghostty_terminal_new(a: *const c_void, out: *mut H, cols: u16, rows: u16) -> R;
    fn ghostty_terminal_free(t: H);
    fn ghostty_terminal_set(t: H, key: i32, value: *const c_void) -> R;
    fn ghostty_terminal_get(t: H, key: i32, value: *mut c_void) -> R;
    fn ghostty_terminal_vt_write(t: H, data: *const u8, len: usize);
    fn ghostty_terminal_resize(t: H, c: u16, r: u16, cw: u32, ch: u32) -> R;
    fn ghostty_snapshot_encode_buf(t: H, b: *mut u8, n: usize, written: *mut usize) -> R;
    fn ghostty_snapshot_decoder_new_buf(a: *const c_void, d: *mut H, buf: *const u8, n: usize)
    -> R;
    fn ghostty_snapshot_decoder_free(d: H);
    fn ghostty_snapshot_decoder_set(d: H, key: i32, value: *const c_void) -> R;
    fn ghostty_snapshot_decoder_decode(d: H, t: *mut H) -> R;
    fn ghostty_snapshot_decoder_ready(d: H, t: *mut H) -> R;
    fn ghostty_snapshot_decoder_next(d: H) -> R;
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
            ok(ghostty_terminal_set(h, 32, val(&CONT)));
            ok(ghostty_terminal_set(h, 28, val(&(512 * 1024usize))));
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
    pub fn meta(&self) -> [u16; 9] {
        [
            self.get(1),
            self.get(2),
            self.get(3),
            self.get(4),
            self.get::<i32>(6) as u16,
            self.get::<bool>(7) as u16,
            self.get::<bool>(5) as u16,
            self.get::<u8>(8) as u16,
            self.get::<usize>(15).try_into().unwrap(),
        ]
    }
    pub fn snapshot(&self) -> Vec<u8> {
        unsafe {
            let mut n = 0;
            assert_eq!(
                ghostty_snapshot_encode_buf(self.0, null_mut(), 0, &mut n),
                -3
            );
            assert!(n <= MAX);
            let mut b = vec![0; n];
            ok(ghostty_snapshot_encode_buf(
                self.0,
                b.as_mut_ptr(),
                n,
                &mut n,
            ));
            b.truncate(n);
            b
        }
    }
    pub fn restore(b: &[u8]) -> Result<Self, i32> {
        Self::restore_policy(b, Some(512 * 1024))
    }
    pub fn restore_policy(b: &[u8], budget: Option<usize>) -> Result<Self, i32> {
        if b.len() > MAX {
            return Err(-99);
        }
        unsafe {
            let mut d = null_mut();
            let mut h = null_mut();
            let r = ghostty_snapshot_decoder_new_buf(null(), &mut d, b.as_ptr(), b.len());
            if r != 0 {
                return Err(r);
            }
            ok(ghostty_snapshot_decoder_set(d, 1, val(&CONT)));
            ok(ghostty_snapshot_decoder_set(d, 2, val(&true)));
            let r = if let Some(max_bytes) = budget {
                let r = ghostty_snapshot_decoder_ready(d, &mut h);
                if r != 0 {
                    r
                } else {
                    ok(ghostty_terminal_set(h, 28, val(&max_bytes)));
                    loop {
                        match ghostty_snapshot_decoder_next(d) {
                            0 => continue,
                            -4 => break 0,
                            err => break err,
                        }
                    }
                }
            } else {
                ghostty_snapshot_decoder_decode(d, &mut h)
            };
            ghostty_snapshot_decoder_free(d);
            if r == 0 {
                Ok(Self(h))
            } else {
                // READY may have handed us a terminal before a bad FINISH. Drop
                // it only after dropping the decoder that borrowed the terminal.
                if !h.is_null() {
                    ghostty_terminal_free(h);
                }
                Err(r)
            }
        }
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
                    let mut text = [0u8; 255];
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
                    row.push(u8::try_from(b.len).unwrap());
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
        #[repr(C)]
        struct M {
            mode: u16,
            value: bool,
        }
        let mut m = M {
            mode: 2004,
            value: false,
        };
        unsafe { ok(ghostty_terminal_get(self.0, 37, out(&mut m))) }
        m.value
    }
}
