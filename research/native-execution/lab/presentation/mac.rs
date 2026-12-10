//! Direct calls to Apple's public C frameworks. All CF/CT create/copy objects have owners.
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    ptr,
};
type Obj = *const c_void;
#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    at: isize,
    len: isize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct XY {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    origin: XY,
    size: XY,
}
const UTF8: u32 = 0x08000100;
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(o: Obj);
    static kCFBooleanTrue: Obj;
    fn CFStringCreateWithBytes(a: Obj, s: *const u8, n: isize, enc: u32, external: u8) -> Obj;
    fn CFStringGetLength(s: Obj) -> isize;
    fn CFStringGetCString(s: Obj, dst: *mut c_char, n: isize, encoding: u32) -> u8;
    fn CFAttributedStringCreateMutable(a: Obj, max: isize) -> Obj;
    fn CFAttributedStringReplaceString(o: Obj, r: Range, s: Obj);
    fn CFAttributedStringSetAttribute(o: Obj, r: Range, key: Obj, v: Obj);
    fn CFArrayGetCount(o: Obj) -> isize;
    fn CFArrayGetValueAtIndex(o: Obj, i: isize) -> Obj;
    fn CFDictionaryGetValue(o: Obj, key: Obj) -> Obj;
}
#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    static kCTFontAttributeName: Obj;
    static kCTForegroundColorFromContextAttributeName: Obj;
    fn CTFontCreateWithName(name: Obj, size: f64, matrix: Obj) -> Obj;
    fn CTFontCopyPostScriptName(font: Obj) -> Obj;
    fn CTLineCreateWithAttributedString(s: Obj) -> Obj;
    fn CTLineDraw(line: Obj, c: Obj);
    fn CTLineGetGlyphRuns(line: Obj) -> Obj;
    fn CTLineGetTypographicBounds(
        line: Obj,
        ascent: *mut f64,
        descent: *mut f64,
        leading: *mut f64,
    ) -> f64;
    fn CTRunGetAttributes(run: Obj) -> Obj;
    fn CTRunGetGlyphCount(run: Obj) -> isize;
    fn CTRunGetGlyphs(run: Obj, range: Range, buf: *mut u16);
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> Obj;
    fn CGColorSpaceRelease(o: Obj);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        w: usize,
        h: usize,
        bpc: usize,
        stride: usize,
        space: Obj,
        info: u32,
    ) -> Obj;
    fn CGContextRelease(o: Obj);
    fn CGContextSetRGBFillColor(c: Obj, r: f64, g: f64, b: f64, a: f64);
    fn CGContextFillRect(c: Obj, r: Rect);
    fn CGContextClipToRect(c: Obj, r: Rect);
    fn CGContextSaveGState(c: Obj);
    fn CGContextRestoreGState(c: Obj);
    fn CGContextSetTextPosition(c: Obj, x: f64, y: f64);
    fn CGContextFlush(c: Obj);
}
struct Owned(Obj);
impl Owned {
    fn new(o: Obj) -> Self {
        assert!(!o.is_null());
        Self(o)
    }
    fn string(s: &str) -> Self {
        unsafe {
            Self::new(CFStringCreateWithBytes(
                ptr::null(),
                s.as_ptr(),
                s.len() as isize,
                UTF8,
                0,
            ))
        }
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}
struct Shape {
    line: Owned,
    fonts: String,
    missing: usize,
}
fn shaped(font: Obj, s: &str) -> Shape {
    unsafe {
        let text = Owned::string(s);
        let attrs = Owned::new(CFAttributedStringCreateMutable(ptr::null(), 0));
        CFAttributedStringReplaceString(attrs.0, Range { at: 0, len: 0 }, text.0);
        let chars = Range {
            at: 0,
            len: CFStringGetLength(text.0),
        };
        CFAttributedStringSetAttribute(attrs.0, chars, kCTFontAttributeName, font);
        CFAttributedStringSetAttribute(
            attrs.0,
            chars,
            kCTForegroundColorFromContextAttributeName,
            kCFBooleanTrue,
        );
        let line = Owned::new(CTLineCreateWithAttributedString(attrs.0));
        let runs = CTLineGetGlyphRuns(line.0);
        let mut fonts = Vec::new();
        let mut missing = 0;
        for i in 0..CFArrayGetCount(runs) {
            let run = CFArrayGetValueAtIndex(runs, i);
            let name = Owned::new(CTFontCopyPostScriptName(CFDictionaryGetValue(
                CTRunGetAttributes(run),
                kCTFontAttributeName,
            )));
            let mut buf = [0i8; 256];
            if CFStringGetCString(name.0, buf.as_mut_ptr(), 256, UTF8) != 0 {
                fonts.push(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned());
            }
            let n = CTRunGetGlyphCount(run) as usize;
            if n > 0 {
                let mut glyphs = vec![0u16; n];
                CTRunGetGlyphs(
                    run,
                    Range {
                        at: 0,
                        len: n as isize,
                    },
                    glyphs.as_mut_ptr(),
                );
                missing += glyphs.iter().filter(|&&g| g == 0).count();
            }
        }
        Shape {
            line,
            fonts: fonts.join("+"),
            missing,
        }
    }
}
pub const NAME: &str = "CoreText/CoreGraphics RGB bitmap";
pub struct Painter {
    c: Obj,
    buf: Vec<u8>,
    w: usize,
    h: usize,
    font: Owned,
    cache: BTreeMap<String, Shape>,
}
impl Painter {
    pub fn new(w: usize, h: usize) -> Self {
        unsafe {
            let mut buf = vec![0; w * h * 4];
            let cs = CGColorSpaceCreateDeviceRGB();
            assert!(!cs.is_null());
            // Explicit byte order: R,G,B,premultiplied-alpha.
            let c = CGBitmapContextCreate(buf.as_mut_ptr().cast(), w, h, 8, w * 4, cs, 0x4001);
            CGColorSpaceRelease(cs);
            assert!(!c.is_null());
            let name = Owned::string("Menlo-Regular");
            let font = Owned::new(CTFontCreateWithName(name.0, 16., ptr::null()));
            Self {
                c,
                buf,
                w,
                h,
                font,
                cache: BTreeMap::new(),
            }
        }
    }
    fn rect(&self, x: usize, y: usize, w: usize, h: usize) -> Rect {
        Rect {
            origin: XY {
                x: x as f64,
                y: (self.h - y - h) as f64,
            },
            size: XY {
                x: w as f64,
                y: h as f64,
            },
        }
    }
    fn color(&self, rgb: [u8; 3]) {
        unsafe {
            CGContextSetRGBFillColor(
                self.c,
                rgb[0] as f64 / 255.,
                rgb[1] as f64 / 255.,
                rgb[2] as f64 / 255.,
                1.,
            )
        }
    }
    pub fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, rgb: [u8; 3]) {
        self.color(rgb);
        unsafe { CGContextFillRect(self.c, self.rect(x, y, w, h)) }
    }
    pub fn begin_row(&mut self, y: usize, h: usize) {
        unsafe {
            CGContextSaveGState(self.c);
            CGContextClipToRect(self.c, self.rect(0, y, self.w, h))
        }
    }
    pub fn end_row(&mut self) {
        unsafe { CGContextRestoreGState(self.c) }
    }
    pub fn text(&mut self, x: usize, y: usize, s: &str, rgb: [u8; 3]) {
        self.color(rgb);
        if !self.cache.contains_key(s) {
            self.cache.insert(s.to_owned(), shaped(self.font.0, s));
        }
        unsafe {
            CGContextSetTextPosition(self.c, x as f64, (self.h - y - 18) as f64);
            CTLineDraw(self.cache[s].line.0, self.c)
        }
    }
    pub fn flush(&mut self) {
        unsafe { CGContextFlush(self.c) }
    }
    pub fn rgb(&self) -> Vec<u8> {
        self.buf
            .chunks_exact(4)
            .flat_map(|p| p[..3].iter().copied())
            .collect()
    }
    pub fn audit(&self) -> Vec<(String, String, usize)> {
        self.cache
            .iter()
            .map(|(s, sh)| (s.clone(), sh.fonts.clone(), sh.missing))
            .collect()
    }
    pub fn widths(&self) -> Vec<(String, f64)> {
        self.cache
            .iter()
            .map(|(s, sh)| {
                let n = ptr::null_mut();
                (s.clone(), unsafe {
                    CTLineGetTypographicBounds(sh.line.0, n, n, n)
                })
            })
            .collect()
    }
}
impl Drop for Painter {
    fn drop(&mut self) {
        unsafe { CGContextRelease(self.c) }
    }
}
