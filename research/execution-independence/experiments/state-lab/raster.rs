// Minimal CPU raster via libcairo's toy text API. No glyph atlas, IME, graphics
// protocol or font fallback guarantee: this is a correctness/expense baseline.
use crate::wire::{View, read_cells};
use std::ffi::{CString, c_char, c_void};
type H = *mut c_void;
#[link(name = "cairo")]
unsafe extern "C" {
    fn cairo_image_surface_create(format: i32, w: i32, h: i32) -> H;
    fn cairo_surface_status(s: H) -> i32;
    fn cairo_status(c: H) -> i32;
    fn cairo_create(s: H) -> H;
    fn cairo_destroy(c: H);
    fn cairo_surface_destroy(s: H);
    fn cairo_set_source_rgb(c: H, r: f64, g: f64, b: f64);
    fn cairo_paint(c: H);
    fn cairo_select_font_face(c: H, f: *const c_char, s: i32, w: i32);
    fn cairo_set_font_size(c: H, s: f64);
    fn cairo_rectangle(c: H, x: f64, y: f64, w: f64, h: f64);
    fn cairo_fill(c: H);
    fn cairo_move_to(c: H, x: f64, y: f64);
    fn cairo_show_text(c: H, s: *const c_char);
    fn cairo_surface_write_to_png(s: H, p: *const c_char) -> i32;
}
unsafe fn color(c: H, rgb: [u8; 3]) {
    unsafe {
        cairo_set_source_rgb(
            c,
            rgb[0] as f64 / 255.,
            rgb[1] as f64 / 255.,
            rgb[2] as f64 / 255.,
        )
    }
}
pub fn draw(v: &View, path: Option<&str>) {
    unsafe {
        let s = cairo_image_surface_create(0, v.meta[0] as i32 * 9, v.meta[1] as i32 * 18);
        assert_eq!(cairo_surface_status(s), 0);
        let c = cairo_create(s);
        color(c, [27, 28, 28]);
        cairo_paint(c);
        cairo_select_font_face(c, c"Menlo".as_ptr(), 0, 0);
        cairo_set_font_size(c, 13.);
        for (y, row) in v.rows.iter().enumerate() {
            read_cells(row, v.meta[0], |x, g, fg, bg| {
                let (xp, yp) = (x as f64 * 9., y as f64 * 18.);
                if let Some(b) = bg {
                    color(c, b);
                    cairo_rectangle(c, xp, yp, 9., 18.);
                    cairo_fill(c)
                }
                if !g.is_empty() {
                    color(c, fg.unwrap_or([235, 230, 220]));
                    cairo_move_to(c, xp, yp + 14.);
                    cairo_show_text(c, CString::new(g).unwrap().as_ptr())
                }
            })
            .unwrap()
        }
        if v.meta[5] != 0 {
            color(c, [241, 170, 66]);
            cairo_rectangle(
                c,
                v.meta[2] as f64 * 9.,
                v.meta[3] as f64 * 18. + 16.,
                9.,
                2.,
            );
            cairo_fill(c)
        }
        assert_eq!(cairo_status(c), 0);
        if let Some(path) = path {
            assert_eq!(
                cairo_surface_write_to_png(s, CString::new(path).unwrap().as_ptr()),
                0
            )
        }
        cairo_destroy(c);
        cairo_surface_destroy(s);
    }
}
