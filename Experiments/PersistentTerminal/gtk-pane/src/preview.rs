//! Optional one-frame overlay. GTK keeps the parent surface, input, and
//! authoritative draw. Only the child ever commits outside GTK's clock.
use super::{Frame, Latest, Viewport, draw_while};
use gdk4_wayland::{WaylandDisplay, WaylandSurface, prelude::*};
use gtk::{cairo, prelude::*};
use std::{
    cell::RefCell,
    fs::File,
    os::{fd::AsFd, unix::fs::FileExt},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_region::WlRegion,
        wl_registry::{self, WlRegistry},
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};

#[derive(Default)]
struct Globals {
    sub: Option<WlSubcompositor>,
    shm: Option<WlShm>,
}

impl Dispatch<WlRegistry, ()> for Globals {
    fn event(
        s: &mut Self,
        r: &WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = e
        {
            match interface.as_str() {
                "wl_subcompositor" => s.sub = Some(r.bind(name, 1, q, ())),
                "wl_shm" => s.shm = Some(r.bind(name, 1, q, ())),
                _ => (),
            }
        }
    }
}
delegate_noop!(Globals:ignore WlSurface);
delegate_noop!(Globals:ignore WlShm);
delegate_noop!(Globals:ignore WlSubcompositor);
delegate_noop!(Globals:ignore WlSubsurface);
delegate_noop!(Globals:ignore WlRegion);
delegate_noop!(Globals:ignore WlShmPool);

// One slot per child. GDK reads the socket; only a release dispatched on
// this buffer's queue gives us permission to overwrite its backing file.
impl Dispatch<WlBuffer, AtomicBool> for Globals {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        available: &AtomicBool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            available.store(true, Ordering::Relaxed);
        }
    }
}

struct Buffer {
    file: File,
    wl: WlBuffer,
}

impl Buffer {
    fn new(shm: &WlShm, q: &QueueHandle<Globals>, image: &cairo::ImageSurface) -> Option<Self> {
        let file =
            File::from(rustix::fs::memfd_create("kajo", rustix::fs::MemfdFlags::CLOEXEC).ok()?);
        let size = image.height().checked_mul(image.stride())?;
        file.set_len(size as u64).ok()?;
        let pool = shm.create_pool(file.as_fd(), size, q, ());
        let wl = pool.create_buffer(
            0,
            image.width(),
            image.height(),
            image.stride(),
            Format::Argb8888,
            q,
            AtomicBool::new(true),
        );
        pool.destroy();
        Some(Self { file, wl })
    }

    fn available(&self) -> &AtomicBool {
        self.wl.data::<AtomicBool>().expect("preview buffer state")
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.wl.destroy();
    }
}

// Pango serials are local to a context. The same terminal frame can
// need new glyphs after a font change, even at identical geometry.
struct Raster {
    image: cairo::ImageSurface,
    context: gtk::pango::Context,
    serial: u32,
    hollow: bool,
}

enum Preview {
    Shown(Raster),
    // GTK may still use the pixels, but input must target the old viewport.
    Late(Raster, Box<Viewport>),
}

struct Child {
    surface: WlSurface,
    role: WlSubsurface,
    bounds: [i32; 4],
    preview: Option<Preview>,
    buffer: Option<Buffer>,
}

impl Drop for Child {
    fn drop(&mut self) {
        self.role.destroy();
        self.surface.destroy();
    }
}

pub(super) struct Layer {
    queue: EventQueue<Globals>,
    globals: Globals,
    child: Option<Child>,
    visible: Rc<RefCell<Viewport>>,
    cell: (f64, f64),
    key: Option<Instant>,
    last_draw: Instant,
}

// Speculative work is optional. Leave late replies and expensive frames
// to the already queued GTK draw instead of holding up the next input.
const KEY_WINDOW: Duration = Duration::from_millis(12);
const PAINT_BUDGET: Duration = Duration::from_millis(4);

fn current(latest: &Latest, preview: &Viewport) -> bool {
    let Ok(slot) = latest.try_lock() else {
        return false;
    };
    let Some(frame) = slot.as_ref() else {
        return false;
    };
    same_frame(frame, &preview.frame)
}

fn same_frame(frame: &Frame, preview: &Frame) -> bool {
    // Changed rows get a fresh Arc, even when the cursor hasn't moved.
    frame.meta == preview.meta
        && frame.shape == preview.shape
        && frame.rows.len() == preview.rows.len()
        && frame
            .rows
            .iter()
            .zip(&preview.rows)
            .all(|(a, b)| Arc::ptr_eq(a, b))
}

// A key is an opportunity, not an acknowledgement. Never wait for the
// worker or take its slot: another complete frame can replace this one.
fn snapshot(
    latest: &Latest,
    visible: &Viewport,
    key: Option<Instant>,
    now: Instant,
) -> Option<Viewport> {
    if now.duration_since(key?) > KEY_WINDOW
        || visible.anchor.is_some()
        || visible.selection.is_some()
    {
        return None;
    }
    let frame = latest.try_lock().ok()?.clone()?;
    if frame.meta[..2] != visible.frame.meta[..2] {
        return None;
    }
    Some(Viewport {
        frame,
        hollow: visible.hollow,
        ..Default::default()
    })
}

// Subsurfaces aren't clipped to the parent. Only cover an allocated,
// unscaled rectangle fully inside the current native window.
fn bounds(area: &gtk::DrawingArea) -> Option<[i32; 4]> {
    let win = area.native()?.downcast::<gtk::Window>().ok()?;
    let surface = win.surface()?;
    let (sx, sy) = win.surface_transform();
    let p = area.compute_point(&win, &gtk::graphene::Point::new(0., 0.))?;
    let (x, y) = (
        (p.x() as f64 + sx).round() as i32,
        (p.y() as f64 + sy).round() as i32,
    );
    let (w, h) = (area.width(), area.height());
    if !area.is_mapped()
        || surface.scale() != 1.0
        || x < 0
        || y < 0
        || w <= 0
        || h <= 0
        || x.checked_add(w)? > surface.width()
        || y.checked_add(h)? > surface.height()
        || w.checked_mul(h)? > 2_100_000
    {
        return None;
    }
    Some([x, y, w, h])
}

// The preview is an unscaled, opaque image on an integer cell grid.
// Pango still paints each distinct glyph. Defer exact repeats until Cairo
// has finished, then copy only from cells that were actually painted.
fn paint_cells(
    area: &gtk::DrawingArea,
    image: &mut cairo::ImageSurface,
    view: &Viewport,
    cell: (f64, f64),
    fresh: impl Fn() -> bool,
) -> Option<()> {
    let (w, h) = (cell.0 as usize, cell.1 as usize);
    if w == 0 || h == 0 || (w as f64, h as f64) != cell || view.selection.is_some() {
        return None;
    }
    let cols = image.width() as usize / w;
    let rows = image.height() as usize / h;
    let stride = image.stride() as usize;
    let meta = &view.frame.meta;
    let mut first = [None; 94];
    let mut copies = Vec::new();
    let cr = cairo::Context::new(&*image).ok()?;
    let complete = draw_while(
        area,
        &cr,
        view,
        cell.0,
        cell.1,
        &fresh,
        |run, x, y, text| {
            // A repeat is matched by colour alone. Styled glyphs differ.
            if run.flags & (super::BOLD | super::ITALIC | super::LINES) != 0 {
                return false;
            }
            let [c @ b'!'..=b'~'] = text.as_bytes() else {
                return false;
            };
            if x >= cols
                || y >= rows
                || (meta[5] == 1 && (x, y) == (meta[2] as usize, meta[3] as usize))
            {
                return false;
            }
            let offset = y * h * stride + x * w * 4;
            let colors = view.look.colors(run);
            let slot = &mut first[(c - b'!') as usize];
            if let Some((ink, source)) = *slot
                && ink == colors
            {
                copies.push((source, offset));
                return true;
            }
            *slot = Some((colors, offset));
            false
        },
    );
    if !complete {
        return None;
    }
    cr.status().ok()?;
    drop(cr);
    let mut data = image.data().ok()?;
    for batch in copies.chunks(64) {
        if !fresh() {
            return None;
        }
        for &(source, dest) in batch {
            for line in 0..h {
                let offset = line * stride;
                let start = source + offset;
                data.copy_within(start..start + w * 4, dest + offset);
            }
        }
    }
    Some(())
}

impl Layer {
    pub(super) fn new(
        area: &gtk::DrawingArea,
        visible: Rc<RefCell<Viewport>>,
        w: f64,
        h: f64,
    ) -> Option<Self> {
        let display = area
            .display()
            .downcast::<WaylandDisplay>()
            .ok()?
            .wl_display()?;
        let conn = Connection::from_backend(display.backend().upgrade()?);
        let queue = conn.new_event_queue();
        // GDK owns the socket. Collect globals asynchronously, never roundtrip.
        display.get_registry(&queue.handle(), ());
        Some(Self {
            queue,
            globals: Globals::default(),
            child: None,
            visible,
            cell: (w, h),
            key: None,
            last_draw: Instant::now(),
        })
    }

    pub(super) fn arm(&mut self) {
        self.key = Some(Instant::now());
    }

    // A successful handoff still runs GTK's frame bookkeeping, but needs
    // no second Pango layout or glyph pass.
    pub(super) fn settle(
        &mut self,
        area: &gtk::DrawingArea,
        cr: &cairo::Context,
        cut: Option<&Frame>,
    ) -> bool {
        let preview = self.handoff(area, cut);
        let already_visible = matches!(preview, Some(Preview::Shown(_)));
        let painted = preview
            .map(|p| match p {
                Preview::Shown(raster) | Preview::Late(raster, _) => raster.image,
            })
            .or_else(|| self.dense_frame(area, cut?))
            .is_some_and(|image| {
                cr.set_source_surface(&image, 0., 0.)
                    .and_then(|_| cr.paint())
                    .is_ok()
            });
        if cut.is_some() {
            if !already_visible || !painted {
                self.last_draw = Instant::now();
            }
            self.key = None;
        }
        painted
    }

    // A flood stays on GTK's clock. Once GTK has chosen the latest frame,
    // avoid a second expensive glyph pass even if speculation timed out.
    // Sparse frames don't repay allocating and compositing a whole image.
    fn dense_frame(&self, area: &gtk::DrawingArea, cut: &Frame) -> Option<cairo::ImageSurface> {
        const MIN_GLYPHS: usize = 256;
        let visible = self.visible.try_borrow().ok()?;
        if visible.selection.is_some() || visible.anchor.is_some() {
            return None;
        }
        cut.rows
            .iter()
            .flat_map(|row| &row.runs)
            .filter(|run| run.span.is_none() && run.flags & 32 == 0)
            .flat_map(|run| run.text.bytes())
            .filter(u8::is_ascii_graphic)
            .nth(MIN_GLYPHS - 1)?;
        let [_, _, width, height] = bounds(area)?;
        let view = Viewport {
            frame: cut.clone(),
            hollow: visible.hollow,
            ..Default::default()
        };
        let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).ok()?;
        paint_cells(area, &mut image, &view, self.cell, || true)?;
        Some(image)
    }

    fn handoff(&mut self, area: &gtk::DrawingArea, cut: Option<&Frame>) -> Option<Preview> {
        let Some(parent) = area
            .native()
            .and_then(|n| n.surface())
            .and_then(|s| s.downcast::<WaylandSurface>().ok())
        else {
            self.child = None;
            return None;
        };
        // Apply removal atomically with GTK's next parent commit, including
        // cases where GTK would otherwise elide an identical repaint.
        let rect = bounds(area);
        let mut reuse = None;
        if let Some(child) = &mut self.child
            && let Some(preview) = child.preview.take()
        {
            let visible = self.visible.borrow();
            let (raster, source) = match &preview {
                Preview::Shown(raster) => {
                    child.role.set_sync();
                    child.surface.attach(None, 0, 0);
                    child.surface.commit();
                    parent.force_next_commit();
                    (raster, &*visible)
                }
                Preview::Late(raster, view) => (raster, &**view),
            };
            if rect == Some(child.bounds)
                && raster.context == area.pango_context()
                && raster.serial == raster.context.serial()
                && raster.hollow == visible.hollow
                && visible.anchor.is_none()
                && visible.selection.is_none()
                && cut.is_some_and(|frame| same_frame(frame, &source.frame))
            {
                reuse = Some(preview);
            }
        }
        if self.queue.dispatch_pending(&mut self.globals).is_err() {
            self.child = None;
            return None;
        }
        if let Some(rect) = rect {
            self.place(area, &parent, rect);
        }
        reuse
    }

    fn place(
        &mut self,
        area: &gtk::DrawingArea,
        parent: &WaylandSurface,
        rect: [i32; 4],
    ) -> Option<()> {
        if let Some(child) = &mut self.child {
            if child.bounds == rect {
                return Some(());
            }
            child.role.set_position(rect[0], rect[1]);
            if child.bounds[2..] != rect[2..] {
                child.buffer = None;
            }
            child.bounds = rect;
        } else {
            let parent_surface = parent.wl_surface()?;
            let compositor = area
                .display()
                .downcast::<WaylandDisplay>()
                .ok()?
                .wl_compositor()?;
            let sub = self.globals.sub.as_ref()?;
            let q = self.queue.handle();
            let surface = compositor.create_surface(&q, ());
            let empty = compositor.create_region(&q, ());
            surface.set_input_region(Some(&empty));
            empty.destroy();
            let role = sub.get_subsurface(&surface, &parent_surface, &q, ());
            role.set_position(rect[0], rect[1]);
            self.child = Some(Child {
                surface,
                role,
                bounds: rect,
                preview: None,
                buffer: None,
            });
        }
        parent.force_next_commit();
        Some(())
    }

    pub(super) fn show(&mut self, area: &gtk::DrawingArea, latest: &Latest) -> Option<()> {
        let start = Instant::now();
        self.show_with_budget(area, latest, || start.elapsed() < PAINT_BUDGET)
    }

    fn show_with_budget(
        &mut self,
        area: &gtk::DrawingArea,
        latest: &Latest,
        in_budget: impl Fn() -> bool,
    ) -> Option<()> {
        let key = self.key.take()?;
        // Leave continuous output to GTK. An identical handoff isn't new output.
        let now = Instant::now();
        if now.duration_since(self.last_draw) < Duration::from_millis(20) {
            return None;
        }
        let child = self.child.as_mut()?;
        self.queue.dispatch_pending(&mut self.globals).ok()?;
        if child.preview.is_some()
            || bounds(area)? != child.bounds
            || child
                .buffer
                .as_ref()
                .is_some_and(|b| !b.available().load(Ordering::Relaxed))
        {
            return None;
        }
        let shm = self.globals.shm.as_ref()?;
        let view = snapshot(latest, &*self.visible.try_borrow().ok()?, Some(key), now)?;
        let fresh = || in_budget() && key.elapsed() <= KEY_WINDOW;
        let [_, _, width, height] = child.bounds;
        let context = area.pango_context();
        let mut raster = Raster {
            image: cairo::ImageSurface::create(cairo::Format::ARgb32, width, height).ok()?,
            serial: context.serial(),
            hollow: view.hollow,
            context,
        };
        paint_cells(area, &mut raster.image, &view, self.cell, fresh)?;
        if !fresh() {
            child.preview = Some(Preview::Late(raster, view.into()));
            return None;
        }
        if !current(latest, &view) {
            return None;
        }
        let buffer = match &mut child.buffer {
            Some(buffer) => buffer,
            slot => slot.insert(Buffer::new(shm, &self.queue.handle(), &raster.image)?),
        };
        buffer
            .file
            .write_all_at(&raster.image.data().ok()?, 0)
            .ok()?;
        if !fresh() {
            child.preview = Some(Preview::Late(raster, view.into()));
            return None;
        }
        let mut visible = self.visible.try_borrow_mut().ok()?;
        if !current(latest, &view) {
            return None;
        }
        buffer.available().store(false, Ordering::Relaxed);
        child.role.set_desync();
        child.surface.attach(Some(&buffer.wl), 0, 0);
        child.surface.damage(0, 0, width, height);
        child.surface.commit();
        child.preview = Some(Preview::Shown(raster));
        self.last_draw = Instant::now();
        visible.accept(view.frame);
        Some(())
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        self.child = None;
        if let Some(sub) = self.globals.sub.take() {
            sub.destroy()
        }
    }
}

#[test]
fn preview_neither_consumes_nor_waits_for_the_latest_frame() {
    let latest = Latest::default();
    let mut visible = Viewport::default();
    visible.frame.meta[..2].copy_from_slice(&[80, 24]);
    let mut frame = visible.frame.clone();
    frame.meta[2] = 4;
    *latest.lock().unwrap() = Some(frame);
    let now = Instant::now();
    let candidate = |view: &Viewport, key| snapshot(&latest, view, key, now);

    assert!(candidate(&visible, None).is_none());
    assert!(candidate(&visible, Some(now - Duration::from_secs(1))).is_none());
    visible.anchor = Some((0, 0));
    assert!(candidate(&visible, Some(now)).is_none());
    visible.anchor = None;
    visible.selection = Some(((0, 0), (0, 1)));
    assert!(candidate(&visible, Some(now)).is_none());
    visible.selection = None;
    let preview = candidate(&visible, Some(now)).unwrap();
    assert_eq!(preview.frame.meta[2], 4);
    assert!(current(&latest, &preview));

    let mut slot = latest.lock().unwrap();
    assert!(candidate(&visible, Some(now)).is_none());
    slot.as_mut().unwrap().meta[0] = 120;
    drop(slot);
    assert!(!current(&latest, &preview));
    assert!(candidate(&visible, Some(now)).is_none());
    assert_eq!(latest.lock().unwrap().take().unwrap().meta[0], 120);

    // A flood can replace text without changing any cursor metadata.
    let row = || {
        Arc::new(super::PaintedRow {
            text: String::new(),
            widths: "0".repeat(80),
            runs: Vec::new(),
        })
    };
    let mut same_cursor = preview.frame.clone();
    same_cursor.rows.push(row());
    *latest.lock().unwrap() = Some(same_cursor);
    let old = candidate(&visible, Some(now)).unwrap();
    latest.lock().unwrap().as_mut().unwrap().rows[0] = row();
    assert!(!current(&latest, &old));
}

// Use the normal GTK painter as the oracle, including the final partial
// column and row. A cursor in the source or destination must not travel.
#[cfg(test)]
pub(super) fn check_preview_pixels(area: &gtk::DrawingArea) {
    use kajo_client_core::view::Run;
    let run = |x, text: &str, span, flags, fg, bg| Run {
        x,
        text: text.into(),
        span,
        flags,
        fg,
        bg,
    };
    let accent = Some([10, 90, 160]);
    let row = Arc::new(super::PaintedRow {
        text: "AAABAAAA界e\u{301}A".into(),
        widths: "000000000300".into(),
        runs: vec![
            run(0, "AAAB", None, 0, None, None),
            run(4, "A", None, 0, accent, None),
            run(5, "A", None, 0, None, accent),
            run(6, "A", None, 16, None, None),
            run(7, "A", None, 32, None, None),
            run(8, "界", Some(2), 0, None, None),
            run(10, "e\u{301}", Some(1), 0, None, None),
            run(11, "A", None, 0, None, None),
        ],
    });
    let mut view = Viewport::default();
    view.frame.meta[..2].copy_from_slice(&[12, 3]);
    view.frame.meta[5] = 1;
    // The same letter in the same colours, once per style.
    let styled = Arc::new(super::PaintedRow {
        text: "A".repeat(12),
        widths: "0".repeat(12),
        runs: [0, 1, 2, 3, 0, 4, 64, 128, 256, 768, 1024, 0]
            .into_iter()
            .enumerate()
            .map(|(x, flags)| run(x as u16, "A", None, flags, None, None))
            .collect(),
    });
    view.frame.rows = vec![row.clone(), styled, row];
    for (cursor, hollow) in [(0, false), (1, false), (1, true), (4, false), (11, false)] {
        view.hollow = hollow;
        view.frame.meta[2] = cursor;
        let surface = || cairo::ImageSurface::create(cairo::Format::ARgb32, 115, 55).unwrap();
        let mut expected = surface();
        let mut actual = surface();
        super::draw(
            area,
            &cairo::Context::new(&expected).unwrap(),
            &view,
            10.,
            20.,
        );
        paint_cells(area, &mut actual, &view, (10., 20.), || true).unwrap();
        let a = actual.data().unwrap();
        let b = expected.data().unwrap();
        let different = a.iter().zip(b.iter()).position(|(a, b)| a != b);
        assert_eq!(different, None, "first differing byte with cursor {cursor}");
    }

    // No deferred copies: a timeout at the first row still aborts the image.
    let mut sparse = cairo::ImageSurface::create(cairo::Format::ARgb32, 115, 55).unwrap();
    assert!(paint_cells(area, &mut sparse, &view, (10., 20.), || false).is_none());

    // Enough repeats for several batches. Allow the row and one batch,
    // then expire the budget. A partly filled image must not be submitted.
    let text = "M".repeat(160);
    view.frame.meta[..2].copy_from_slice(&[160, 1]);
    view.frame.meta[5] = 0;
    view.frame.rows = vec![Arc::new(super::PaintedRow {
        widths: "0".repeat(text.len()),
        runs: vec![run(0, &text, None, 0, None, None)],
        text,
    })];
    let mut image = cairo::ImageSurface::create(cairo::Format::ARgb32, 1600, 20).unwrap();
    let remaining = std::cell::Cell::new(2usize);
    let fresh = || {
        let n = remaining.get();
        remaining.set(n.saturating_sub(1));
        n > 0
    };
    assert!(
        paint_cells(area, &mut image, &view, (10., 20.), fresh).is_none(),
        "unfinished batch accepted"
    );
    let data = image.data().unwrap();
    let mut unfinished = false;
    for row in data.chunks_exact(1600 * 4) {
        assert_eq!(&row[..40], &row[40..80]);
        unfinished |= row[..40] != row[row.len() - 40..];
    }
    assert!(unfinished, "deadline ignored until all cells were copied");
}

/// Requires private Sway at scale 1, borderless with this window alone.
#[test]
#[ignore = "requires isolated Wayland"]
fn gtk_wayland_preview_hands_back_to_a_newer_complete_frame() {
    use std::process::Command;
    assert_eq!(std::env::var("KAJO_PRIVATE_SWAY").as_deref(), Ok("1"));
    gtk::init().unwrap();
    let area = gtk::DrawingArea::new();
    check_preview_pixels(&area);
    let clicked = Rc::new(std::cell::Cell::new(false));
    let seen = clicked.clone();
    let click = gtk::GestureClick::new();
    click.connect_pressed(move |_, _, _, _| seen.set(true));
    area.add_controller(click);
    let window = gtk::Window::builder()
        .decorated(false)
        .child(&area)
        .default_width(400)
        .default_height(180)
        .build();
    let visible = Rc::new(RefCell::new(Viewport::default()));
    let mut first = super::Frame::default();
    first.meta[..2].copy_from_slice(&[50, 10]);
    first.meta[5] = 1;
    visible.borrow_mut().accept(first.clone());
    let layer = Rc::new(RefCell::new(
        Layer::new(&area, visible.clone(), 8., 16.).expect("Wayland display"),
    ));
    let latest = Latest::default();
    let pending = latest.clone();
    let drawing = layer.clone();
    let screen = visible.clone();
    let full_paints = Rc::new(std::cell::Cell::new(0));
    let paints = full_paints.clone();
    area.set_draw_func(move |area, cr, _, _| {
        let next = pending.lock().unwrap().take();
        let painted = drawing.borrow_mut().settle(area, cr, next.as_ref());
        if let Some(frame) = next {
            if !painted {
                paints.set(paints.get() + 1);
            }
            screen.borrow_mut().accept(frame);
        }
        if !painted {
            super::draw(area, cr, &screen.borrow(), 8., 16.);
        } else {
            // Only the parent has this marker. The opaque child covers it
            // until the compositor applies the handoff.
            cr.set_source_rgb(1., 0., 0.);
            cr.rectangle(8., 12., 8., 4.);
            cr.fill().unwrap();
        }
    });
    let pump = |phase: &str, condition: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !condition() {
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "GTK timed out during {phase}: {:?}",
                bounds(&area)
            );
            gtk::glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    window.present();
    pump("map", &|| {
        if layer.borrow().child.is_none() {
            area.queue_draw();
        }
        window.is_active() && area.is_mapped() && layer.borrow().child.is_some()
    });
    let pixel = |x: i32| {
        area.display().flush();
        let out = Command::new("grim")
            .args(["-t", "ppm", "-g", &format!("{x},15 1x1"), "-"])
            .output()
            .unwrap();
        assert!(out.status.success(), "grim: {:?}", out.stderr);
        assert!(out.stdout.starts_with(b"P6\n1 1\n255\n"));
        <[u8; 3]>::try_from(&out.stdout[out.stdout.len() - 3..]).unwrap()
    };
    pump("initial pixels", &|| pixel(28) == super::GROUND);
    first.meta[2] = 3;
    // A missed budget is a normal fallback. Require an actual successful
    // submission, and do not let GTK consume this frame on a failed attempt.
    let submit = |frame: &Frame| {
        pump("preview", &|| {
            *latest.lock().unwrap() = Some(frame.clone());
            layer.borrow_mut().arm();
            if layer.borrow_mut().show(&area, &latest).is_some() {
                return true;
            }
            // Discard the whole failed trial, including any late image.
            layer.borrow_mut().child.as_mut().unwrap().preview.take();
            latest.lock().unwrap().take();
            false
        })
    };
    submit(&first);
    let showing = || {
        matches!(
            layer.borrow().child.as_ref().unwrap().preview,
            Some(Preview::Shown(_))
        )
    };
    let buffer = || {
        layer
            .borrow()
            .child
            .as_ref()
            .unwrap()
            .buffer
            .as_ref()
            .unwrap()
            .wl
            .clone()
    };
    let original = buffer();
    assert_eq!(visible.borrow().frame.meta[2], 3);
    assert!(showing());
    assert_eq!(pixel(28), super::CURSOR);
    assert!(Command::new("swaymsg")
        .arg("seat seat0 cursor set 28 15; seat seat0 cursor press button1; seat seat0 cursor release button1")
        .status().unwrap().success());
    pump("click", &|| clicked.get());
    assert!(showing());
    first.meta[2] = 8;
    assert!(latest.lock().unwrap().replace(first.clone()).is_some());
    area.queue_draw();
    pump("handoff", &|| visible.borrow().frame.meta[2] == 8);
    assert!(!showing());
    pump("parent pixels", &|| pixel(28) == super::GROUND);
    assert_eq!(pixel(68), super::CURSOR);
    assert_eq!(full_paints.get(), 1, "replacement needs a fresh paint");

    first.meta[2] = 5;
    // Wait for the real release before simulating a compositor that keeps
    // the buffer. No queued release can then race this busy interval.
    let available = original.data::<AtomicBool>().unwrap();
    let wait_available = || {
        pump("buffer release", &|| {
            let mut layer = layer.borrow_mut();
            let Layer { queue, globals, .. } = &mut *layer;
            queue.dispatch_pending(globals).unwrap();
            available.load(Ordering::Relaxed)
                && layer.last_draw.elapsed() >= Duration::from_millis(20)
        })
    };
    wait_available();
    available.store(false, Ordering::Relaxed);
    *latest.lock().unwrap() = Some(first.clone());
    layer.borrow_mut().arm();
    assert!(
        layer.borrow_mut().show(&area, &latest).is_none(),
        "busy buffer reused"
    );
    assert_eq!(visible.borrow().frame.meta[2], 8);
    assert_eq!(latest.lock().unwrap().take().unwrap().meta[2], 5);
    available.store(true, Ordering::Relaxed);
    submit(&first);
    assert_eq!(buffer(), original);
    assert_eq!(pixel(44), super::CURSOR);
    assert_eq!(pixel(28), super::GROUND);
    assert_eq!(pixel(68), super::GROUND);
    assert_eq!(pixel(12), super::GROUND);
    area.queue_draw();
    pump("identical handoff", &|| latest.lock().unwrap().is_none());
    assert!(!showing());
    assert_eq!(full_paints.get(), 1, "identical frame painted twice");
    pump("parent marker", &|| pixel(12) == [255, 0, 0]);
    assert_eq!(pixel(44), super::CURSOR);
    assert_eq!(pixel(28), super::GROUND);
    assert_eq!(pixel(68), super::GROUND);

    // Let one blank row and its cursor finish rasterizing and copying,
    // then expire before submission. GTK alone should present this cut.
    first.rows.push(Arc::new(super::PaintedRow {
        text: String::new(),
        widths: "0".repeat(50),
        runs: vec![],
    }));
    let late = |frame: &Frame| {
        wait_available();
        *latest.lock().unwrap() = Some(frame.clone());
        let checks = std::cell::Cell::new(0);
        layer.borrow_mut().arm();
        assert!(
            layer
                .borrow_mut()
                .show_with_budget(&area, &latest, || {
                    checks.set(checks.get() + 1);
                    checks.get() <= 2
                })
                .is_none()
        );
        assert_eq!(checks.get(), 3);
        assert!(matches!(
            layer.borrow().child.as_ref().unwrap().preview,
            Some(Preview::Late(..))
        ));
        assert!(available.load(Ordering::Relaxed));
    };
    first.meta[2] = 6;
    late(&first);
    assert_eq!(visible.borrow().frame.meta[2], 5);
    assert_eq!(pixel(52), super::GROUND);
    let before = Instant::now();
    area.queue_draw();
    pump("late handoff", &|| pixel(52) == super::CURSOR);
    assert_eq!(full_paints.get(), 1, "late frame painted twice");
    assert!(layer.borrow().last_draw >= before);

    first.meta[2] = 7;
    late(&first);
    first.meta[2] = 9;
    assert!(latest.lock().unwrap().replace(first.clone()).is_some());
    area.queue_draw();
    pump("replacement of late frame", &|| pixel(76) == super::CURSOR);
    assert_eq!(pixel(60), super::GROUND);
    assert_eq!(full_paints.get(), 2);

    first.meta[2] = 7;
    late(&first);
    visible.borrow_mut().selection = Some(((0, 3), (0, 4)));
    area.queue_draw();
    pump("selection over late frame", &|| {
        pixel(28) == [0x17, 0x46, 0x9e]
    });
    assert_eq!(pixel(60), super::CURSOR);
    assert_eq!(full_paints.get(), 3);
    visible.borrow_mut().selection = None;

    // No key, no child commit. GTK should still use the cell painter for
    // a dense frame, then draw normally if a selection is in progress.
    let mut dense = first.clone();
    dense.meta[2] = 8;
    let text = "M".repeat(50);
    let row = Arc::new(super::PaintedRow {
        widths: "0".repeat(50),
        runs: vec![kajo_client_core::view::Run {
            x: 0,
            text: text.clone(),
            span: None,
            flags: 0,
            fg: None,
            bg: None,
        }],
        text,
    });
    dense.rows.resize(10, row.clone());
    *latest.lock().unwrap() = Some(dense.clone());
    area.queue_draw();
    pump("scheduled dense frame", &|| pixel(68) == super::CURSOR);
    assert!(!showing());
    assert_eq!(full_paints.get(), 3);
    visible.borrow_mut().selection = Some(((0, 3), (0, 4)));
    *latest.lock().unwrap() = Some(dense);
    area.queue_draw();
    pump("selected dense frame", &|| pixel(28) == [0x17, 0x46, 0x9e]);
    assert_eq!(full_paints.get(), 4);

    // Keep the frame and geometry fixed but invalidate the glyphs between
    // rendering and handoff. Neither kind of preview is reusable now.
    visible.borrow_mut().selection = None;
    first.rows[0] = row;
    for shown in [true, false] {
        if shown {
            submit(&first);
        } else {
            late(&first);
        }
        let before = full_paints.get();
        area.pango_context().changed();
        area.queue_draw();
        pump("font change", &|| latest.lock().unwrap().is_none());
        assert_eq!(full_paints.get(), before + 1, "stale glyphs, shown={shown}");
    }
    window.destroy();
}
