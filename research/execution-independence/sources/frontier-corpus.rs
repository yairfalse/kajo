//! Standalone research probe; see frontier.md for the two pinned inputs.
use alacritty_terminal::{
    event::VoidListener,
    index::{Column, Line},
    term::{test::TermSize, Config, Term},
    vte::ansi::Processor,
};
use std::ffi::{c_char, c_int, c_void};

#[repr(C)]
struct Rect {
    start_row: c_int,
    end_row: c_int,
    start_col: c_int,
    end_col: c_int,
}

#[link(name = "vterm", kind = "static")]
extern "C" {
    fn vterm_new(rows: c_int, cols: c_int) -> *mut c_void;
    fn vterm_set_utf8(vt: *mut c_void, enabled: c_int);
    fn vterm_obtain_screen(vt: *mut c_void) -> *mut c_void;
    fn vterm_screen_enable_altscreen(screen: *mut c_void, enabled: c_int);
    fn vterm_screen_reset(screen: *mut c_void, hard: c_int);
    fn vterm_input_write(vt: *mut c_void, bytes: *const c_char, len: usize) -> usize;
    fn vterm_screen_get_chars(screen: *mut c_void, out: *mut u32, len: usize, rect: Rect) -> usize;
    fn vterm_free(vt: *mut c_void);
}

fn libvterm_cell(input: &[u8], chunk_size: usize) -> Vec<u32> {
    let mut first = [0; 32];
    // One owned instance, no callbacks, one live screen belonging to it.
    // The C function receives the length of the actual output allocation.
    unsafe {
        let vt = vterm_new(4, 24);
        assert!(!vt.is_null());
        vterm_set_utf8(vt, 1);
        let screen = vterm_obtain_screen(vt);
        assert!(!screen.is_null());
        vterm_screen_enable_altscreen(screen, 1);
        vterm_screen_reset(screen, 1);
        for chunk in input.chunks(chunk_size) {
            assert_eq!(
                vterm_input_write(vt, chunk.as_ptr().cast(), chunk.len()),
                chunk.len()
            );
        }
        let cell = Rect {
            start_row: 0,
            end_row: 1,
            start_col: 0,
            end_col: 1,
        };
        let n = vterm_screen_get_chars(screen, first.as_mut_ptr(), first.len(), cell);
        vterm_free(vt);
        first[..n].to_vec()
    }
}

fn alacritty_cell(input: &[u8], chunk_size: usize) -> Vec<u32> {
    let size = TermSize::new(24, 4);
    let mut term = Term::new(Config::default(), &size, VoidListener);
    let mut parser: Processor = Processor::new();
    for chunk in input.chunks(chunk_size) {
        parser.advance(&mut term, chunk);
    }
    let cell = &term.grid()[Line(0)][Column(0)];
    std::iter::once(cell.c)
        .chain(cell.zerowidth().unwrap_or_default().iter().copied())
        .map(u32::from)
        .collect()
}

fn main() {
    let cases = [
        ("ascii", "A".to_owned()),
        (
            "alternate_roundtrip",
            "A\x1b[?1049h\x1b[HX\x1b[?1049l".to_owned(),
        ),
        ("utf8", "é".to_owned()),
        ("combining", format!("A{}", "\u{0301}".repeat(12))),
    ];
    for (name, input) in cases {
        let input = input.as_bytes();
        let a = alacritty_cell(input, input.len());
        let v = libvterm_cell(input, input.len());
        assert_eq!(a, alacritty_cell(input, 1), "{name}: Alacritty chunking");
        assert_eq!(v, libvterm_cell(input, 1), "{name}: libvterm chunking");
        if name == "combining" {
            assert_eq!((a.len(), v.len()), (10, 6), "pinned retention limits");
        } else {
            let expected = if name == "utf8" { 'é' } else { 'A' };
            assert_eq!(a, vec![expected as u32]);
            assert_eq!(a, v);
        }
        println!("{name}\twhole_and_1_byte_agree\talacritty={a:?}\tlibvterm={v:?}");
    }
}
