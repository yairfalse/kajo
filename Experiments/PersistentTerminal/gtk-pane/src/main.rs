//! Standalone Linux direct-pane candidate. No VTE parser or generated VT stream.
use gtk::{gdk, glib, pango, prelude::*};
use kajo_client_core::view::PaintedRow;
use kajo_host::Direct;
use std::{
    cell::RefCell,
    io::{Error, Result},
    process::Command,
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

enum Input {
    Text(Vec<u8>),
    Key(u8),
    Resize(u16, u16),
}

#[derive(Clone, Default)]
struct Frame {
    rows: Vec<Arc<PaintedRow>>,
    meta: [u16; 10],
}

type Latest = Arc<Mutex<Option<Frame>>>;

fn run(rx: mpsc::Receiver<Input>, latest: Latest, close: mpsc::Receiver<()>) -> Result<()> {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    let mut cmd = Command::new(shell);
    cmd.arg("-i").env("TERM", "xterm-256color");
    drive(cmd, rx, latest, close)
}

fn drive(
    cmd: Command,
    rx: mpsc::Receiver<Input>,
    latest: Latest,
    close: mpsc::Receiver<()>,
) -> Result<()> {
    let mut direct = Direct::spawn(cmd)?;
    let mut frame = Frame::default();
    let mut dirty = true;
    let mut suffix = Vec::new();
    let mut offset = 0;
    loop {
        if close.try_recv().is_ok() {
            return Ok(());
        }
        if offset == suffix.len() {
            match rx.try_recv() {
                Ok(Input::Resize(w, h)) => {
                    direct.resize(w, h)?;
                    dirty = true;
                }
                Ok(Input::Key(key)) => {
                    suffix = direct.cursor_bytes(key)?;
                    offset = 0;
                }
                Ok(Input::Text(text)) => {
                    suffix = text;
                    offset = 0;
                }
                Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        if offset < suffix.len() {
            // A busy program is not a failed shell. Keep pumping its output;
            // bounded admission and the independent close signal still apply.
            offset += direct.try_input(&suffix[offset..])?;
        }
        dirty |= direct.pump(Duration::from_millis(5))?;
        for _ in 0..15 {
            if direct.ended() || !direct.pump(Duration::ZERO)? {
                break;
            }
            dirty = true;
        }
        if dirty {
            let cut = direct.present()?;
            frame.meta = cut.grid.meta;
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
            // Replace only complete frames. Unchanged rows share their allocation.
            *latest.lock().unwrap() = Some(frame.clone());
            dirty = false;
        }
        if direct.ended() {
            return Ok(());
        }
    }
}

#[link(name = "pangocairo-1.0")]
unsafe extern "C" {
    fn pango_cairo_show_layout(
        cr: *mut gtk::cairo::ffi::cairo_t,
        layout: *mut pango::ffi::PangoLayout,
    );
}

#[test]
fn a_shell_that_stops_reading_keeps_its_session_and_gets_one_application_cursor_key() {
    let mut cmd = Command::new("/bin/sh");
    // timeout normally puts dd in a background process group, where a
    // terminal read would suspend it with SIGTTIN.
    cmd.args(["-c", r"stty raw -echo; printf '\033[?1hREADY'; sleep 2; timeout --foreground 5 dd bs=1 count=65539 status=none | od -An -tx1"]);
    let latest = Latest::default();
    let output = latest.clone();
    let (tx, rx) = mpsc::sync_channel(32);
    let (_closing, close) = mpsc::channel();
    let worker = std::thread::spawn(move || drive(cmd, rx, output, close));
    let shown = |needle: &str| {
        latest
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|frame| frame.rows.iter().any(|row| row.text.contains(needle)))
    };
    let until = std::time::Instant::now() + Duration::from_secs(3);
    while !shown("READY") {
        assert!(std::time::Instant::now() < until, "shell never ready");
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..8 {
        tx.send(Input::Text(vec![b'x'; 8192])).unwrap();
    }
    tx.send(Input::Key(b'A')).unwrap();
    worker.join().unwrap().unwrap();
    assert!(
        shown("1b 4f 41"),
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

fn draw(area: &gtk::DrawingArea, cr: &gtk::cairo::Context, frame: &Frame, w: f64, h: f64) {
    use glib::translate::ToGlibPtr;
    let color =
        |[r, g, b]: [u8; 3]| cr.set_source_rgb(r as f64 / 255., g as f64 / 255., b as f64 / 255.);
    let paper = [22, 24, 28];
    let ink = [232, 232, 226];
    color(paper);
    let _ = cr.paint();
    let layout = area.create_pango_layout(None);
    layout.set_font_description(Some(&pango::FontDescription::from_string("Monospace 12")));
    layout.set_auto_dir(false);
    for (y, row) in frame.rows.iter().enumerate() {
        for run in &row.runs {
            let (mut fg, mut bg) = (run.fg.unwrap_or(ink), run.bg.unwrap_or(paper));
            if run.flags & 16 != 0 {
                std::mem::swap(&mut fg, &mut bg);
            }
            let unit = |x: usize, n: usize, s: &str| {
                let (x, y) = (x as f64 * w, y as f64 * h);
                let _ = cr.save();
                cr.rectangle(x, y, n as f64 * w, h);
                cr.clip();
                color(bg);
                let _ = cr.paint();
                if run.flags & 32 == 0 && s != " " {
                    color(fg);
                    layout.set_text(s);
                    cr.move_to(x, y);
                    // SAFETY: GTK owns the context for this draw and the layout
                    // stays live on the same thread for this synchronous call.
                    unsafe { pango_cairo_show_layout(cr.to_raw_none(), layout.to_glib_none().0) };
                }
                let _ = cr.restore();
            };
            if let Some(span) = run.span {
                unit(run.x.into(), span.into(), &run.text);
            } else {
                for (i, c) in run.text.chars().enumerate() {
                    unit(run.x as usize + i, 1, c.encode_utf8(&mut [0; 4]));
                }
            }
        }
    }
    if frame.meta[5] == 1 {
        color(ink);
        cr.rectangle(
            frame.meta[2] as f64 * w,
            frame.meta[3] as f64 * h + h - 2.,
            w,
            2.,
        );
        let _ = cr.fill();
    }
}

fn main() -> glib::ExitCode {
    if let Err(e) = gtk::init() {
        eprintln!("{e}");
        return glib::ExitCode::FAILURE;
    }
    let area = gtk::DrawingArea::builder().focusable(true).build();
    let metrics = area.create_pango_layout(Some("M"));
    metrics.set_font_description(Some(&pango::FontDescription::from_string("Monospace 12")));
    let (w, h) = metrics.pixel_size();
    let window = gtk::Window::builder()
        .title("Kajo · Direct")
        .default_width(80 * w)
        .default_height(24 * h)
        .child(&area)
        .build();
    let latest = Latest::default();
    let output = latest.clone();
    let (tx, rx) = mpsc::sync_channel(32);
    let (closing, close) = mpsc::channel();
    let (end, ended) = mpsc::channel::<()>();
    let owner = std::thread::spawn(move || {
        let result = run(rx, output, close);
        drop(end);
        result
    });
    let frame = Rc::new(RefCell::new(Frame::default()));
    let visible = frame.clone();
    area.set_draw_func(move |area, cr, _, _| draw(area, cr, &visible.borrow(), w.into(), h.into()));
    let keys = gtk::EventControllerKey::new();
    let im = gtk::IMMulticontext::new();
    im.set_client_widget(Some(&area));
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
    im.connect_commit(move |_, s| {
        if s.len() > 8192 || sender.try_send(Input::Text(s.as_bytes().to_vec())).is_err() {
            gdk::Display::default().unwrap().beep();
        }
    });
    let sender = tx.clone();
    keys.connect_key_pressed(move |_, key, _, state| {
        use gdk::Key;
        let input = match key {
            Key::Return | Key::KP_Enter => Input::Text(vec![13]),
            Key::BackSpace => Input::Text(vec![127]),
            Key::Tab => Input::Text(vec![9]),
            Key::Escape => Input::Text(vec![27]),
            Key::Up => Input::Key(b'A'),
            Key::Down => Input::Key(b'B'),
            Key::Right => Input::Key(b'C'),
            Key::Left => Input::Key(b'D'),
            _ if state.contains(gdk::ModifierType::CONTROL_MASK) => {
                let Some(c) = key.to_unicode().filter(char::is_ascii_alphabetic) else {
                    return glib::Propagation::Proceed;
                };
                Input::Text(vec![(c as u8) & 31])
            }
            _ => return glib::Propagation::Proceed,
        };
        if sender.try_send(input).is_err() {
            gdk::Display::default().unwrap().beep();
        }
        glib::Propagation::Stop
    });
    area.add_controller(keys);
    let loop_ = glib::MainLoop::new(None, false);
    let done = loop_.clone();
    window.connect_close_request(move |_| {
        done.quit();
        glib::Propagation::Proceed
    });
    let done = loop_.clone();
    let weak = area.downgrade();
    let mut size = (0, 0);
    let ticker = glib::timeout_add_local(Duration::from_millis(10), move || {
        if let Err(mpsc::TryRecvError::Disconnected) = ended.try_recv() {
            done.quit();
            return glib::ControlFlow::Continue;
        }
        let Some(area) = weak.upgrade() else {
            done.quit();
            return glib::ControlFlow::Continue;
        };
        let next = (
            (area.width() / w).clamp(10, 160) as u16,
            (area.height() / h).clamp(2, 60) as u16,
        );
        if size != next && tx.try_send(Input::Resize(next.0, next.1)).is_ok() {
            size = next;
        }
        let cut = latest.lock().unwrap().take();
        if let Some(cut) = cut {
            im.set_cursor_location(&gdk::Rectangle::new(
                i32::from(cut.meta[2]) * w,
                i32::from(cut.meta[3]) * h,
                w,
                h,
            ));
            *frame.borrow_mut() = cut;
            area.queue_draw();
        }
        glib::ControlFlow::Continue
    });
    window.present();
    area.grab_focus();
    loop_.run();
    let _ = closing.send(());
    ticker.remove();
    window.set_child(None::<&gtk::Widget>);
    drop(area);
    match owner.join() {
        Ok(Ok(())) => glib::ExitCode::SUCCESS,
        Ok(Err(e)) => {
            eprintln!("{e}");
            glib::ExitCode::FAILURE
        }
        Err(_) => glib::ExitCode::FAILURE,
    }
}
