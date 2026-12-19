//! Standalone Linux pane candidate. No VTE parser or generated VT stream.
use gtk::{gdk, glib, pango, prelude::*};
use kajo_client_core::view::PaintedRow;
use kajo_host::{Direct, Hosted, PaneFrame as Frame};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io::{Error, ErrorKind, Read, Result, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    process::Command,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

enum Input {
    Text(Vec<u8>),
    Key(u8),
    Resize(u16, u16),
}

// Batch adjacent text only. Keys must be encoded using the terminal mode
// at their position in the stream. Never hold this lock across PTY I/O.
const CHUNK: usize = 8192;
const SLOTS: usize = 32;

#[derive(Default, PartialEq)]
enum Access {
    Connecting,
    #[default]
    Writable,
    ReadOnly,
    Ended,
}

#[derive(Default)]
struct Inbox {
    access: Access,
    pending: VecDeque<Input>,
    paused: bool,
    resize: Option<(u16, u16)>,
}

impl Inbox {
    fn check_detached(&self) -> Result<()> {
        if self.pending.iter().any(|i| !matches!(i, Input::Resize(..))) {
            return Err(Error::other(
                "Detached with unsent keys. Check the line before continuing.",
            ));
        }
        Ok(())
    }

    fn offer(&mut self, input: Input) -> bool {
        if matches!(self.access, Access::ReadOnly | Access::Ended)
            || ((self.access == Access::Connecting || self.paused)
                && !matches!(input, Input::Resize(..)))
        {
            return false;
        }
        if let Input::Text(bytes) = &input {
            if bytes.len() > CHUNK {
                self.paused = true;
                return false;
            }
            if self.resize.is_none()
                && let Some(Input::Text(tail)) = self.pending.back_mut()
                && bytes.len() <= CHUNK - tail.len()
            {
                tail.extend_from_slice(bytes);
                return true;
            }
        }
        if self.pending.len() == SLOTS {
            // GTK may not send another resize. Reserve the latest geometry
            // for the next free slot, ahead of any later keyboard input.
            if let Input::Resize(w, h) = input {
                self.resize = Some((w, h));
            } else {
                self.paused = true;
            }
            return false;
        }
        self.pending.push_back(input);
        true
    }
}

type Inputs = Arc<Mutex<Inbox>>;

/// One byte in each direction per empty-to-ready transition. The queue
/// and frame slot hold the data, so neither socket can fill under load.
struct Viewer {
    input: Inputs,
    socket: UnixStream,
}

impl Viewer {
    fn pair() -> Result<(Self, UnixStream)> {
        let (socket, worker) = UnixStream::pair()?;
        socket.set_nonblocking(true)?;
        Ok((
            Self {
                input: Inputs::default(),
                socket,
            },
            worker,
        ))
    }

    fn offer(&self, input: Input) -> bool {
        let mut inbox = self.input.lock().unwrap();
        let empty = inbox.pending.is_empty();
        if !inbox.offer(input) {
            return false;
        }
        if empty && (&self.socket).write_all(&[1]).is_err() {
            inbox.paused = true;
            let _ = self.socket.shutdown(Shutdown::Both);
            return false;
        }
        true
    }
}

impl Inbox {
    fn pop(&mut self, socket: &mut UnixStream) -> Result<Option<Input>> {
        let Some(next) = self.pending.pop_front() else {
            return Ok(None);
        };
        if let Some((w, h)) = self.resize.take() {
            self.pending.push_back(Input::Resize(w, h));
        }
        if self.pending.is_empty() {
            // The producer wrote exactly one byte under this same lock.
            socket.read_exact(&mut [0])?;
        }
        Ok(Some(next))
    }
}

type Latest = Arc<Mutex<Option<Frame>>>;

#[cfg(test)]
thread_local!(static TURNS: Cell<usize> = const { Cell::new(0) });

fn attached(host: &mut Hosted, rx: Inputs, latest: Latest, mut socket: UnixStream) -> Result<()> {
    while host.wait_for_activity(socket.as_fd())? {
        if let Some(mut frame) = host.read_frame()? {
            if let Some(message) = frame.notice.take() {
                eprintln!("{message}");
            }
            let ended = frame.ended;
            if frame.read_only {
                rx.lock().unwrap().access = if ended {
                    Access::Ended
                } else {
                    Access::ReadOnly
                };
            }
            if !publish(&latest, &mut socket, frame)? || ended {
                return Ok(());
            }
        }
        if host.controls() {
            let next = rx.lock().unwrap().pop(&mut socket)?;
            match next {
                Some(Input::Resize(w, h)) => host.resize(w, h)?,
                Some(Input::Key(key)) => host.cursor_key(key)?,
                Some(Input::Text(text)) => host.text(&text)?,
                None => (),
            }
        }
    }

    Ok(())
}

fn run(handle: Option<String>, rx: Inputs, latest: Latest, socket: UnixStream) -> Result<()> {
    if let Some(handle) = handle {
        let mut host = Hosted::open(&handle)?;
        let result = attached(&mut host, rx.clone(), latest, socket);
        result.and(host.detach())?;
        return rx.lock().unwrap().check_detached();
    }
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    let mut cmd = Command::new(shell);
    cmd.arg("-i").env("TERM", "xterm-256color");
    drive(cmd, rx, latest, socket)
}

// Replace only complete frames. Unchanged rows share their allocation.
fn publish(latest: &Latest, socket: &mut UnixStream, frame: Frame) -> Result<bool> {
    let notify = latest.lock().unwrap().replace(frame).is_none();
    if notify && let Err(e) = socket.write_all(&[1]) {
        if matches!(e.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) {
            return Ok(false);
        }
        return Err(e);
    }
    Ok(true)
}

fn drive(cmd: Command, rx: Inputs, latest: Latest, socket: UnixStream) -> Result<()> {
    serve(Direct::spawn(cmd)?, rx, latest, socket)
}

fn serve(mut direct: Direct, rx: Inputs, latest: Latest, mut socket: UnixStream) -> Result<()> {
    let mut frame = Frame::default();
    let mut dirty = true;
    let mut suffix = Vec::new();
    let mut offset = 0;
    let mut draining = false;
    loop {
        #[cfg(test)]
        TURNS.set(TURNS.get() + 1);
        dirty |= direct.drain_desktop()?;
        let next = if draining || offset == suffix.len() {
            rx.lock().unwrap().pop(&mut socket)?
        } else {
            None
        };
        if !draining && !direct.ended() {
            let input = (|| -> Result<()> {
                if offset == suffix.len() {
                    match next {
                        Some(Input::Resize(w, h)) => {
                            direct.resize(w, h)?;
                            dirty = true;
                        }
                        Some(Input::Key(key)) => {
                            suffix = direct.cursor_bytes(key)?;
                            offset = 0;
                        }
                        Some(Input::Text(text)) => {
                            suffix = text;
                            offset = 0;
                        }
                        None => (),
                    }
                }
                if offset < suffix.len() {
                    offset += direct.try_input(&suffix[offset..])?;
                }
                Ok(())
            })();
            if let Err(error) = input {
                // A resize or write can race the leader exiting. Its
                // descendants can still have a live PTY and output.
                if direct.status()?.is_none() {
                    return Err(error);
                }
                draining = true;
            }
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
            if !publish(&latest, &mut socket, frame.clone())? {
                return Ok(());
            }
            dirty = false;
        }
        if direct.ended()
            || !direct.wait_for_activity(socket.as_fd(), !draining && offset < suffix.len())?
        {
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
fn a_ready_mode_change_precedes_a_simultaneously_ready_cursor_key() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", r"stty raw -echo; printf '\033[?1h'; timeout --foreground 3 dd bs=1 count=3 status=none | od -An -tx1"]);
    let mut direct = Direct::spawn(cmd).unwrap();
    let (tx, worker) = Viewer::pair().unwrap();
    // Let both sources become readable before the first worker turn.
    assert!(direct.wait_for_activity(worker.as_fd(), false).unwrap());
    assert!(tx.offer(Input::Key(b'A')));
    let latest = Latest::default();
    serve(direct, tx.input.clone(), latest.clone(), worker).unwrap();
    assert!(
        shows(&latest, "1b 4f 41"),
        "Up used stale normal cursor mode"
    );
}

#[cfg(test)]
fn shows(latest: &Latest, needle: &str) -> bool {
    latest
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|frame| frame.rows.iter().any(|row| row.text.contains(needle)))
}

#[cfg(test)]
fn wait_for(latest: &Latest, needle: &str) {
    let until = std::time::Instant::now() + Duration::from_secs(3);
    while !shows(latest, needle) {
        assert!(std::time::Instant::now() < until, "missing {needle}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn slow_draw_coalesces_notices_and_rearms_for_the_final_frame() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "stty -echo; printf FIRST; read a; printf SECOND; read b; printf FINAL",
    ]);
    let (mut viewer, worker) = Viewer::pair().unwrap();
    let latest = Latest::default();
    let output = latest.clone();
    let rx = viewer.input.clone();
    let owner = std::thread::spawn(move || drive(cmd, rx, output, worker));
    viewer.socket.set_nonblocking(false).unwrap();
    viewer
        .socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    viewer.socket.read_exact(&mut [0]).unwrap();
    wait_for(&latest, "FIRST");
    assert!(viewer.offer(Input::Text(vec![13])));
    wait_for(&latest, "SECOND");
    viewer.socket.set_nonblocking(true).unwrap();
    assert_eq!(
        viewer.socket.read(&mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    latest.lock().unwrap().take(); // draw, rearming the slot
    assert!(viewer.offer(Input::Text(vec![13])));
    owner.join().unwrap().unwrap();
    viewer.socket.read_exact(&mut [0]).unwrap();
    assert!(shows(&latest, "FINAL"));
    assert_eq!(
        viewer.socket.read(&mut [0]).unwrap(),
        0,
        "EOF after one notice"
    );
}

#[test]
fn idle_worker_sleeps_but_still_receives_spontaneous_output() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 1; echo AWAKE"]);
    let latest = Latest::default();
    let (viewer, socket) = Viewer::pair().unwrap();
    TURNS.set(0);
    drive(cmd, viewer.input.clone(), latest.clone(), socket).unwrap();
    assert!(
        latest
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .any(|r| r.text.contains("AWAKE"))
    );
    assert!(
        TURNS.get() < 12,
        "{} worker turns for a quiet second",
        TURNS.get()
    );
}

#[test]
fn a_burst_of_character_commits_preserves_every_byte_before_return() {
    let mut input = Inbox::default();
    for _ in 0..256 {
        assert!(input.offer(Input::Text(vec![b'x'])));
    }
    assert!(input.offer(Input::Text(vec![13])));
    let mut bytes = vec![];
    while let Some(Input::Text(chunk)) = input.pending.pop_front() {
        bytes.extend(chunk);
    }
    assert_eq!(bytes, [vec![b'x'; 256], vec![13]].concat());
}

#[test]
fn losing_a_key_fences_return_even_after_drain_but_resizes_can_retry() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    for _ in 1..SLOTS {
        assert!(viewer.offer(Input::Key(b'A')));
    }
    assert!(viewer.offer(Input::Text(vec![b'y'])));
    assert!(!viewer.offer(Input::Resize(80, 24)));
    assert!(!viewer.offer(Input::Resize(91, 28)));
    assert!(!viewer.input.lock().unwrap().paused);
    assert!(
        !viewer.offer(Input::Text(vec![b'x'])),
        "text crossed deferred resize"
    );
    let mut pop = || viewer.input.lock().unwrap().pop(&mut worker).unwrap();
    for _ in 1..SLOTS {
        assert!(matches!(pop(), Some(Input::Key(b'A'))));
    }
    assert!(matches!(pop(), Some(Input::Text(b)) if b == b"y"));
    assert!(matches!(pop(), Some(Input::Resize(91, 28))));
    assert!(pop().is_none());
    assert!(
        viewer.offer(Input::Resize(40, 20)),
        "the pause banner needs space"
    );
    assert!(matches!(pop(), Some(Input::Resize(40, 20))));
    assert!(!viewer.offer(Input::Text(vec![13])));
    assert!(viewer.input.lock().unwrap().paused);
}

#[test]
fn closing_a_backlogged_pane_wakes_the_worker_without_spinning_on_queued_keys() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "stty raw -echo; printf READY; exec sleep 5"]);
    let (tx, socket) = Viewer::pair().unwrap();
    let rx = tx.input.clone();
    let latest = Latest::default();
    let output = latest.clone();
    let worker = std::thread::spawn(move || {
        drive(cmd, rx, output, socket).unwrap();
        TURNS.get()
    });
    wait_for(&latest, "READY");
    for _ in 0..8 {
        assert!(tx.offer(Input::Text(vec![b'a'; CHUNK])));
    }
    std::thread::sleep(Duration::from_millis(150));
    assert!(!tx.input.lock().unwrap().pending.is_empty());
    let start = std::time::Instant::now();
    tx.socket.shutdown(Shutdown::Both).unwrap();
    let turns = worker.join().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "close did not interrupt wait"
    );
    assert!(turns < 100, "spun for {turns} turns while blocked");
}

#[test]
fn resize_and_typing_after_leader_exit_do_not_discard_descendant_output() {
    for event in [Input::Resize(91, 27), Input::Text(vec![b'x'])] {
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "trap '' HUP; (sleep .2; echo DRAINING; sleep .4; echo FINAL) & exit",
        ]);
        let latest = Latest::default();
        let output = latest.clone();
        let (tx, socket) = Viewer::pair().unwrap();
        let rx = tx.input.clone();
        let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
        wait_for(&latest, "DRAINING");
        assert!(tx.offer(event));
        worker.join().unwrap().unwrap();
        assert!(shows(&latest, "FINAL"), "lost the final child output");
    }
}

#[test]
fn a_shell_that_stops_reading_keeps_its_session_and_gets_one_application_cursor_key() {
    let mut cmd = Command::new("/bin/sh");
    // timeout normally puts dd in a background process group, where a
    // terminal read would suspend it with SIGTTIN.
    cmd.args(["-c", r"stty raw -echo; printf '\033[?1hREADY'; sleep 2; timeout --foreground 5 dd bs=1 count=65539 status=none | od -An -tx1"]);
    let latest = Latest::default();
    let output = latest.clone();
    let (tx, socket) = Viewer::pair().unwrap();
    let rx = tx.input.clone();
    let worker = std::thread::spawn(move || drive(cmd, rx, output, socket));
    wait_for(&latest, "READY");
    for _ in 0..8 {
        assert!(tx.offer(Input::Text(vec![b'x'; 8192])));
    }
    assert!(tx.offer(Input::Key(b'A')));
    worker.join().unwrap().unwrap();
    assert!(
        shows(&latest, "1b 4f 41"),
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

/// Run on an isolated display: xvfb-run -a cargo test --locked
/// --manifest-path Experiments/PersistentTerminal/gtk-pane/Cargo.toml
/// -- --ignored gtk_draws
#[test]
#[ignore = "requires a private GTK display"]
fn gtk_draws_the_final_cut_or_times_out_if_the_window_cannot_draw() {
    gtk::init().unwrap();
    for mapped in [true, false] {
        let area = gtk::DrawingArea::new();
        let window = gtk::Window::builder()
            .child(&area)
            .default_width(400)
            .default_height(180)
            .build();
        let (viewer, socket) = Viewer::pair().unwrap();
        let latest = Latest::default();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf FINAL"]);
        // Both the last notification and EOF precede the very first GTK dispatch.
        drive(cmd, viewer.input.clone(), latest.clone(), socket).unwrap();
        assert!(shows(&latest, "FINAL"));
        let drawn = Rc::new(Cell::new(false));
        let seen = drawn.clone();
        let main = glib::MainLoop::new(None, false);
        let guard = main.clone();
        let watchdog = glib::timeout_add_local_once(Duration::from_secs(3), move || guard.quit());
        if mapped {
            window.present();
        }
        let start = std::time::Instant::now();
        watch_frames(
            &main,
            &area,
            &Rc::new(viewer),
            latest,
            move |area, cr, cut| {
                if let Some(frame) = cut {
                    draw(area, cr, &frame, 8., 16.);
                    seen.set(frame.rows.iter().any(|row| row.text.contains("FINAL")));
                }
            },
        );
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "GTK did not finish before watchdog"
        );
        watchdog.remove();
        assert_eq!(drawn.get(), mapped, "final frame draw for mapped={mapped}");
        if !mapped {
            assert!(
                elapsed >= Duration::from_millis(200),
                "no grace for a pending frame"
            );
        }
        window.destroy();
    }
}

fn watch_frames(
    loop_: &glib::MainLoop,
    area: &gtk::DrawingArea,
    tx: &Rc<Viewer>,
    latest: Latest,
    paint: impl Fn(&gtk::DrawingArea, &gtk::cairo::Context, Option<Frame>) + 'static,
) {
    // Do not empty the slot in the fd callback. While GTK waits for its
    // next frame, newer complete screens replace the same pending cut.
    let pending = Rc::new(Cell::new(false));
    let finished = Rc::new(Cell::new(false));
    let painting = pending.clone();
    let quit_after_draw = Rc::new(Cell::new(false));
    let last = quit_after_draw.clone();
    let done = loop_.clone();
    area.set_draw_func(move |area, cr, _, _| {
        let cut = if painting.replace(false) {
            latest.lock().unwrap().take()
        } else {
            None
        };
        paint(area, cr, cut);
        if last.get() {
            done.quit();
        }
    });
    let done = loop_.clone();
    let receiver = tx.clone();
    let view = area.clone();
    let ended = finished.clone();
    let source = glib::source::unix_fd_add_local(
        tx.socket.as_raw_fd(),
        glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
        move |_, _| {
            match (&receiver.socket).read(&mut [0]) {
                Ok(1) => {
                    pending.set(true);
                    view.queue_draw();
                    return glib::ControlFlow::Continue;
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    return glib::ControlFlow::Continue;
                }
                _ => (),
            }
            ended.set(true);
            // Only a sequence-checked END leaves a hosted screen open.
            if receiver.input.lock().unwrap().access == Access::Ended {
                return glib::ControlFlow::Break;
            }
            quit_after_draw.set(true);
            if pending.get() {
                // A minimized window may never draw the final frame.
                let quit = done.clone();
                glib::timeout_add_local_once(Duration::from_millis(250), move || quit.quit());
            } else {
                done.quit();
            }
            glib::ControlFlow::Break
        },
    );
    loop_.run();
    if !finished.get() {
        source.remove();
    }
}

fn attachment(args: &[std::ffi::OsString]) -> Result<Option<String>> {
    match args {
        [] => Ok(None),
        [flag, handle] if flag == "--attach" && !handle.is_empty() => handle
            .to_str()
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| Error::other("invalid attachment handle")),
        _ => Err(Error::other(
            "usage: kajo-gtk-pane [--attach HOST:RESOURCE:INCARNATION]",
        )),
    }
}

#[test]
fn a_malformed_attachment_never_launches_a_local_shell() {
    assert_eq!(attachment(&[]).unwrap(), None);
    for args in [
        vec!["--attach"],
        vec!["--attach", ""],
        vec!["typo", "id"],
        vec!["--attach", "id", "extra"],
    ] {
        let args: Vec<_> = args.into_iter().map(Into::into).collect();
        assert!(attachment(&args).is_err());
    }
    assert_eq!(
        attachment(&["--attach".into(), "id".into()])
            .unwrap()
            .as_deref(),
        Some("id")
    );
}

#[test]
fn only_geometry_can_wait_for_control_and_no_input_survives_end() {
    let (viewer, mut worker) = Viewer::pair().unwrap();
    viewer.input.lock().unwrap().access = Access::Connecting;
    assert!(!viewer.offer(Input::Text(b"ignored".to_vec())));
    assert!(viewer.offer(Input::Resize(72, 18)));
    assert!(viewer.input.lock().unwrap().check_detached().is_ok());
    assert!(!viewer.offer(Input::Key(b'A')));
    viewer.input.lock().unwrap().access = Access::Writable;
    assert!(viewer.offer(Input::Text(vec![13])));
    let mut queue = viewer.input.lock().unwrap();
    assert!(queue.check_detached().is_err());
    assert!(matches!(
        queue.pop(&mut worker).unwrap(),
        Some(Input::Resize(72, 18))
    ));
    assert!(matches!(queue.pop(&mut worker).unwrap(), Some(Input::Text(v)) if v == [13]));
    assert!(queue.pending.is_empty());
    assert!(queue.check_detached().is_ok());
    queue.access = Access::Ended;
    drop(queue);
    assert!(!viewer.offer(Input::Resize(80, 24)));
    assert!(!viewer.offer(Input::Text(vec![13])));
}

fn main() -> glib::ExitCode {
    let handle = match attachment(&std::env::args_os().skip(1).collect::<Vec<_>>()) {
        Ok(handle) => handle,
        Err(e) => {
            eprintln!("{e}");
            return glib::ExitCode::FAILURE;
        }
    };
    let hosted = handle.is_some();
    if let Err(e) = gtk::init() {
        eprintln!("{e}");
        return glib::ExitCode::FAILURE;
    }
    let area = gtk::DrawingArea::builder()
        .focusable(true)
        .vexpand(true)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let resume =
        gtk::Button::with_label("Input paused: check the incomplete line. Resume (Ctrl+Shift+R)");
    resume.set_visible(false);
    resume.set_focusable(false);
    content.append(&resume);
    content.append(&area);
    let metrics = area.create_pango_layout(Some("M"));
    metrics.set_font_description(Some(&pango::FontDescription::from_string("Monospace 12")));
    let (w, h) = metrics.pixel_size();
    let window = gtk::Window::builder()
        .title(if hosted {
            "Kajo · Connecting"
        } else {
            "Kajo · Direct"
        })
        .default_width(80 * w)
        .default_height(24 * h)
        .child(&content)
        .build();
    let latest = Latest::default();
    let output = latest.clone();
    let (viewer, socket) = match Viewer::pair() {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("{e}");
            return glib::ExitCode::FAILURE;
        }
    };
    let tx = Rc::new(viewer);
    let rx = tx.input.clone();
    if hosted {
        rx.lock().unwrap().access = Access::Connecting;
    }
    let owner = std::thread::spawn(move || run(handle, rx, output, socket));
    let sender = tx.clone();
    let size = Cell::new((0, 0));
    area.connect_resize(move |_, width, height| {
        let next = (
            (width / w).clamp(10, 160) as u16,
            (height / h).clamp(2, 60) as u16,
        );
        if size.replace(next) != next {
            sender.offer(Input::Resize(next.0, next.1));
        }
    });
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
    resume.connect_clicked(move |button| {
        sender.input.lock().unwrap().paused = false;
        button.set_visible(false);
    });
    let sender = tx.clone();
    let banner = resume.clone();
    im.connect_commit(move |_, s| {
        if sender.input.lock().unwrap().access != Access::Writable {
            gdk::Display::default().unwrap().beep();
            return;
        }
        let accepted = if s.len() > CHUNK {
            sender.input.lock().unwrap().paused = true;
            false
        } else {
            sender.offer(Input::Text(s.as_bytes().to_vec()))
        };
        if !accepted {
            banner.set_visible(true);
            gdk::Display::default().unwrap().beep();
        }
    });
    let sender = tx.clone();
    let pane = window.downgrade();
    keys.connect_key_pressed(move |_, key, _, state| {
        use gdk::Key;
        if hosted
            && matches!(key, Key::D | Key::d)
            && state.contains(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
        {
            if let Some(window) = pane.upgrade() {
                window.close();
            }
            return glib::Propagation::Stop;
        }
        if sender.input.lock().unwrap().access != Access::Writable {
            return glib::Propagation::Stop;
        }
        if matches!(key, Key::R | Key::r)
            && state.contains(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
        {
            let mut queue = sender.input.lock().unwrap();
            if queue.paused {
                queue.paused = false;
                drop(queue);
                resume.set_visible(false);
                return glib::Propagation::Stop;
            }
        }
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
        if !sender.offer(input) {
            resume.set_visible(true);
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
    window.present();
    area.grab_focus();
    let visible = RefCell::new(Frame::default());
    let pane = window.downgrade();
    let input = tx.input.clone();
    watch_frames(&loop_, &area, &tx, latest, move |area, cr, cut| {
        if let Some(cut) = cut {
            if hosted {
                let mut queue = input.lock().unwrap();
                if cut.read_only || queue.access == Access::Connecting {
                    if !cut.read_only {
                        queue.access = Access::Writable;
                    }
                    drop(queue);
                    if let Some(window) = pane.upgrade() {
                        window.set_title(Some(if cut.ended {
                            "Kajo · Hosted — Ended"
                        } else if cut.read_only {
                            "Kajo · Hosted — Read-only"
                        } else {
                            "Kajo · Hosted"
                        }));
                    }
                }
            }
            im.set_cursor_location(&gdk::Rectangle::new(
                i32::from(cut.meta[2]) * w,
                i32::from(cut.meta[3]) * h,
                w,
                h,
            ));
            *visible.borrow_mut() = cut;
        }
        draw(area, cr, &visible.borrow(), w.into(), h.into());
    });
    let _ = tx.socket.shutdown(Shutdown::Both);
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
