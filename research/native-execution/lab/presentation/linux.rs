//! Native Linux text shaping and bitmap rendering, no display server required.
use std::{
    collections::BTreeMap,
    ffi::{c_char, c_int, c_void},
    ptr,
};
type Obj = *mut c_void;
#[link(name = "cairo")]
unsafe extern "C" {
    fn cairo_image_surface_create_for_data(
        data: *mut u8,
        format: c_int,
        w: c_int,
        h: c_int,
        stride: c_int,
    ) -> Obj;
    fn cairo_surface_status(s: Obj) -> c_int;
    fn cairo_surface_destroy(s: Obj);
    fn cairo_surface_flush(s: Obj);
    fn cairo_create(s: Obj) -> Obj;
    fn cairo_status(c: Obj) -> c_int;
    fn cairo_destroy(c: Obj);
    fn cairo_rectangle(c: Obj, x: f64, y: f64, w: f64, h: f64);
    fn cairo_set_source_rgb(c: Obj, r: f64, g: f64, b: f64);
    fn cairo_fill(c: Obj);
    fn cairo_clip(c: Obj);
    fn cairo_move_to(c: Obj, x: f64, y: f64);
    fn cairo_save(c: Obj);
    fn cairo_restore(c: Obj);
}
#[link(name = "pangocairo-1.0")]
unsafe extern "C" {
    fn pango_cairo_create_layout(c: Obj) -> Obj;
    fn pango_cairo_show_layout(c: Obj, l: Obj);
}
#[link(name = "pango-1.0")]
unsafe extern "C" {
    fn pango_font_description_from_string(s: *const c_char) -> Obj;
    fn pango_font_description_set_absolute_size(font: Obj, size: f64);
    fn pango_font_description_free(font: Obj);
    fn pango_layout_set_font_description(l: Obj, font: Obj);
    fn pango_layout_set_text(l: Obj, s: *const c_char, n: c_int);
    fn pango_layout_get_unknown_glyphs_count(l: Obj) -> c_int;
    fn pango_layout_get_baseline(l: Obj) -> c_int;
    fn pango_layout_get_size(l: Obj, width: *mut c_int, height: *mut c_int);
}
#[link(name = "gobject-2.0")]
unsafe extern "C" {
    fn g_object_unref(o: Obj);
}
pub const NAME: &str = "PangoCairo ARGB32 bitmap";
struct Shape {
    l: Obj,
    missing: usize,
    baseline: f64,
}
impl Drop for Shape {
    fn drop(&mut self) {
        unsafe { g_object_unref(self.l) }
    }
}
pub struct Painter {
    buf: Vec<u8>,
    surface: Obj,
    c: Obj,
    font: Obj,
    w: usize,
    cache: BTreeMap<String, Shape>,
}
impl Painter {
    pub fn new(w: usize, h: usize) -> Self {
        unsafe {
            let mut buf = vec![0; w * h * 4];
            let surface = cairo_image_surface_create_for_data(
                buf.as_mut_ptr(),
                0,
                w as c_int,
                h as c_int,
                (w * 4) as c_int,
            );
            assert_eq!(cairo_surface_status(surface), 0);
            let c = cairo_create(surface);
            assert_eq!(cairo_status(c), 0);
            let font = pango_font_description_from_string(c"monospace".as_ptr());
            assert_ne!(font, ptr::null_mut());
            pango_font_description_set_absolute_size(font, 16. * 1024.);
            Self {
                buf,
                surface,
                c,
                font,
                w,
                cache: BTreeMap::new(),
            }
        }
    }
    fn color(&self, rgb: [u8; 3]) {
        unsafe {
            cairo_set_source_rgb(
                self.c,
                rgb[0] as f64 / 255.,
                rgb[1] as f64 / 255.,
                rgb[2] as f64 / 255.,
            )
        }
    }
    pub fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, rgb: [u8; 3]) {
        self.color(rgb);
        unsafe {
            cairo_rectangle(self.c, x as f64, y as f64, w as f64, h as f64);
            cairo_fill(self.c)
        }
    }
    pub fn begin_row(&mut self, y: usize, h: usize) {
        unsafe {
            cairo_save(self.c);
            cairo_rectangle(self.c, 0., y as f64, self.w as f64, h as f64);
            cairo_clip(self.c)
        }
    }
    pub fn end_row(&mut self) {
        unsafe { cairo_restore(self.c) }
    }
    pub fn text(&mut self, x: usize, y: usize, s: &str, rgb: [u8; 3]) {
        self.color(rgb);
        let sh = self.cache.entry(s.to_owned()).or_insert_with(|| unsafe {
            let l = pango_cairo_create_layout(self.c);
            assert!(!l.is_null());
            pango_layout_set_font_description(l, self.font);
            pango_layout_set_text(l, s.as_ptr().cast(), s.len() as c_int);
            Shape {
                l,
                missing: pango_layout_get_unknown_glyphs_count(l) as usize,
                baseline: pango_layout_get_baseline(l) as f64 / 1024.,
            }
        });
        unsafe {
            cairo_move_to(self.c, x as f64, y as f64 + 18. - sh.baseline);
            pango_cairo_show_layout(self.c, sh.l)
        }
    }
    pub fn flush(&mut self) {
        unsafe {
            cairo_surface_flush(self.surface);
            assert_eq!(cairo_status(self.c), 0)
        }
    }
    pub fn rgb(&self) -> Vec<u8> {
        self.buf
            .chunks_exact(4)
            .flat_map(|p| {
                let argb = u32::from_ne_bytes(p.try_into().unwrap());
                [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8]
            })
            .collect()
    }
    pub fn audit(&self) -> Vec<(String, String, usize)> {
        self.cache
            .iter()
            .map(|(s, sh)| {
                (
                    s.clone(),
                    "system monospace + Pango fallback".into(),
                    sh.missing,
                )
            })
            .collect()
    }
    pub fn widths(&self) -> Vec<(String, f64)> {
        self.cache
            .iter()
            .map(|(s, sh)| {
                let mut w = 0;
                unsafe { pango_layout_get_size(sh.l, &mut w, ptr::null_mut()) };
                (s.clone(), w as f64 / 1024.)
            })
            .collect()
    }
}
impl Drop for Painter {
    fn drop(&mut self) {
        self.cache.clear();
        unsafe {
            pango_font_description_free(self.font);
            cairo_destroy(self.c);
            cairo_surface_destroy(self.surface)
        }
    }
}
