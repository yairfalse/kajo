//! Single-threaded PTY and Ghostty state. No registry, lease, socket or renderer.
use super::{Engine, PTY_WRITE, REPLY_FAILED, REPLY_PENDING, RETRY_MIN, bad, engine, io, terminal};
use std::{
    fs::File,
    io::{Read, Result},
    os::fd::AsRawFd,
    process::{Child, Command, ExitStatus},
    time::Duration,
};

// A failed resize need not be atomic. Never forward a report for the
// rejected size or continue serving mismatched PTY and VT grids.
pub(super) fn resize_requires_retirement(
    term: &mut Engine,
    old: &engine::Screen,
    pending_before_resize: usize,
    rollback: Result<()>,
) -> bool {
    // A previous reply may already be partly in the PTY. Only discard
    // bytes appended by the rejected resize, never that earlier suffix.
    term.truncate_replies(pending_before_resize);
    rollback.is_err()
        || !term
            .screen()
            .is_ok_and(|s| (s.cols, s.rows) == (old.cols, old.rows))
}

pub(super) struct Execution {
    pub term: Engine,
    pub master: File,
    pub child: Child,
    pub status: Option<ExitStatus>,
    pub eof: bool,
    pub retired: bool,
    reply_failed: bool,
    pub retry_delay: Duration,
}

impl Execution {
    pub fn spawn(cmd: Command) -> Result<Self> {
        // Engine initialization must succeed before the command can run.
        let term = terminal()?;
        let (child, master) = io::in_pty(cmd)?;
        Ok(Self::new(term, master, child))
    }
    pub fn new(term: Engine, master: File, child: Child) -> Self {
        Self {
            term,
            master,
            child,
            status: None,
            eof: false,
            retired: false,
            reply_failed: false,
            retry_delay: RETRY_MIN,
        }
    }
    pub fn feed(&mut self, data: &[u8]) {
        self.term.feed(data);
        self.flush_replies();
    }
    pub fn end(&mut self) {
        self.eof = true;
        self.flush_replies();
    }
    pub(super) fn reap(&mut self) -> Result<()> {
        if self.status.is_none() {
            self.status = self.child.try_wait()?
        }
        Ok(())
    }

    /// The callback appends only whole reports to this bounded buffer. The
    /// driver may accept any prefix, even just ESC [. Keep the exact suffix
    /// ahead of later replies and never wait here for the child to read.
    pub(super) fn flush_replies(&mut self) {
        if self.term.pending_replies().is_empty() {
            return;
        }
        if !self.eof && !self.retired && !self.reply_failed {
            let (done, error) =
                io::write_counted(&self.master, &self.term.pending_replies(), Duration::ZERO);
            self.term.consume_replies(done);
            if error.is_none() {
                self.retry_delay = if done > 0 {
                    RETRY_MIN
                } else {
                    (self.retry_delay * 2).min(Duration::from_millis(250))
                };
                return;
            }
            // After a hard error we cannot safely resume input behind a
            // possibly incomplete control sequence. Inspection and Stop stay live.
            self.reply_failed = true;
        }
        self.term.abandon_replies();
    }

    fn input_ready(&mut self) -> std::result::Result<bool, &'static str> {
        self.flush_replies();
        if self.reply_failed {
            Err(REPLY_FAILED)
        } else {
            Ok(self.term.pending_replies().is_empty())
        }
    }

    pub(super) fn before_input(&mut self) -> std::result::Result<(), &'static str> {
        self.input_ready()?.then_some(()).ok_or(REPLY_PENDING)
    }

    pub fn input(&mut self, bytes: &[u8]) -> Result<()> {
        self.before_input().map_err(bad)?;
        io::write_within(&self.master, bytes, PTY_WRITE)
    }

    pub fn key(&mut self, key: &[u8]) -> Result<()> {
        self.input(&self.key_bytes(key)?)
    }

    fn key_bytes(&self, key: &[u8]) -> Result<Vec<u8>> {
        let app = self.term.application_cursor()?;
        let bytes = match key {
            [k @ (b'A' | b'B' | b'C' | b'D' | b'H' | b'F')] => {
                vec![27, if app { b'O' } else { b'[' }, *k]
            }
            b"paste-start" if self.term.paste()? => b"\x1b[200~".to_vec(),
            b"paste-end" if self.term.paste()? => b"\x1b[201~".to_vec(),
            b"paste-start" | b"paste-end" => vec![],
            _ => return Err(bad("unknown key")),
        };

        Ok(bytes)
    }

    pub fn mouse(&mut self, button: u8, end: u8, x: u16, y: u16) -> Result<()> {
        let meta = self.term.screen()?;
        if button > 127
            || end > 1
            || x == 0
            || y == 0
            || x > meta.cols
            || y > meta.rows
            || meta.tracking == 0
        {
            return Err(bad("pointer outside enabled terminal"));
        }
        let bytes = if self.term.sgr_mouse()? {
            format!("\x1b[<{button};{x};{y}{}", if end == 1 { 'm' } else { 'M' }).into_bytes()
        } else {
            if x > 223 || y > 223 {
                return Err(bad("pointer outside classic mouse range"));
            }
            vec![
                27,
                b'[',
                b'M',
                32 + if end == 1 { (button & 28) | 3 } else { button },
                32 + x as u8,
                32 + y as u8,
            ]
        };

        self.input(&bytes)
    }

    pub fn resize(&mut self, c: u16, rows: u16) -> Result<()> {
        if !(10..=160).contains(&c) || !(2..=60).contains(&rows) {
            return Err(bad("size outside limits"));
        }
        let old = self.term.screen()?;
        io::size(&self.master, c, rows)?;
        let pending = self.term.pending_replies().len();
        if let Err(e) = self.term.resize(c, rows) {
            let rollback = io::size(&self.master, old.cols, old.rows);
            if !resize_requires_retirement(&mut self.term, &old, pending, rollback) {
                return Err(e);
            }

            self.retired = true;
            return Err(bad("resize failed; terminal outcome unknown"));
        }
        self.flush_replies();
        Ok(())
    }
}

/// One bounded read. WouldBlock and an interrupted poll are not EOF.
pub(super) fn read_pty(mut reader: &File, b: &mut [u8], timeout_ms: i32) -> Result<Option<usize>> {
    for polled in [false, true] {
        match reader.read(b) {
            Ok(n) => return Ok(Some(n)),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Ok(None),
            Err(e) if cfg!(target_os = "linux") && e.raw_os_error() == Some(libc::EIO) => {
                return Ok(Some(0));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => (),
            Err(e) => return Err(e),
        }
        if polled || timeout_ms == 0 {
            break;
        }
        let mut p = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        match unsafe { libc::poll(&mut p, 1, timeout_ms) } {
            0 => break,
            -1 => {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
                break;
            }
            _ => (),
        }
    }
    Ok(None)
}

/// A local terminal owned by one desktop worker. Construct, pump, write and
/// drop it on that worker, never on a UI thread. There is no detached owner.
/// Give this worker sole responsibility for waiting on its child.
pub struct Direct {
    // Taken only on drop, to close the master before waiting for the child.
    inner: Option<Execution>,
    // Keep reports behind a partial input, without owning a second copy.
    remaining: usize,
}

impl Direct {
    pub fn spawn(cmd: Command) -> Result<Self> {
        Ok(Self {
            inner: Some(Execution::spawn(cmd)?),
            remaining: 0,
        })
    }
    pub fn pid(&self) -> u32 {
        self.inner.as_ref().unwrap().child.id()
    }
    pub fn ended(&self) -> bool {
        self.inner.as_ref().unwrap().eof
    }
    pub fn status(&mut self) -> Result<Option<ExitStatus>> {
        let e = self.inner.as_mut().unwrap();
        e.reap()?;
        Ok(e.status)
    }
    /// Read at most one block; true for new output or the transition to EOF.
    /// Drain through EOF even if the child has already exited.
    pub fn pump(&mut self, timeout: Duration) -> Result<bool> {
        let e = self.inner.as_mut().unwrap();
        // A descendant can keep the PTY open after the shell exits.
        // Reap the leader independently, without discarding final output.
        e.reap()?;
        if e.retired {
            return Err(bad("terminal unavailable"));
        }
        if e.eof {
            return Ok(false);
        }
        let timeout = if e.term.pending_replies().is_empty() {
            timeout
        } else {
            timeout.min(e.retry_delay)
        };
        let mut buf = [0; 8192];
        match read_pty(
            &e.master,
            &mut buf,
            timeout.as_millis().min(i32::MAX as u128) as i32,
        ) {
            Ok(Some(0)) => e.end(),
            Ok(Some(n)) if self.remaining != 0 => e.term.feed(&buf[..n]),
            Ok(Some(n)) => e.feed(&buf[..n]),
            Ok(None) => {
                if self.remaining == 0 {
                    e.flush_replies();
                }
                return Ok(false);
            }
            Err(err) => {
                e.retired = true;
                return Err(err);
            }
        }
        Ok(true)
    }
    fn live(&mut self) -> Result<&mut Execution> {
        let e = self.inner.as_mut().unwrap();
        e.reap()?;
        if e.retired || e.eof || e.status.is_some() {
            return Err(bad("terminal unavailable"));
        }
        Ok(e)
    }
    fn idle(&mut self) -> Result<&mut Execution> {
        if self.remaining != 0 {
            return Err(bad("complete the current input first"));
        }
        self.live()
    }
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        self.idle()?.resize(cols, rows)
    }
    /// One nonblocking input attempt. Advance only by the returned count.
    /// On a short write (including zero), pump output and retry just the
    /// suffix before sending any further input. Never replay a prefix.
    pub fn try_input(&mut self, bytes: &[u8]) -> Result<usize> {
        use std::io::{ErrorKind, Write};
        let remaining = self.remaining;
        if remaining != 0 && bytes.len() != remaining {
            return Err(bad("expected the unwritten input suffix"));
        }
        let e = self.live()?;
        if remaining == 0 && !e.input_ready().map_err(bad)? {
            return Ok(0);
        }
        let written = match (&e.master).write(bytes) {
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                return Ok(0);
            }
            result => result?,
        };
        if written == bytes.len() {
            e.flush_replies();
        }
        self.remaining = bytes.len() - written;
        Ok(written)
    }
    /// Encode the entire paste for one try_input sequence. A mode change
    /// during the paste must not remove its closing delimiter.
    pub fn paste_bytes(&mut self, text: &[u8]) -> Result<Vec<u8>> {
        // A pasted delimiter must never be able to end the bracket early.
        super::protocol::submittable(text).map_err(bad)?;
        let e = self.idle()?;
        let mut bytes = e.key_bytes(b"paste-start")?;
        bytes.extend_from_slice(text);
        bytes.extend(e.key_bytes(b"paste-end")?);
        Ok(bytes)
    }
    /// A cursor key (A/B/C/D/H/F).
    pub fn key(&mut self, key: &[u8]) -> Result<()> {
        if key.len() != 1 {
            return Err(bad("expected a cursor key"));
        }
        self.idle()?.key(key)
    }
    pub fn mouse(&mut self, button: u8, release: bool, x: u16, y: u16) -> Result<()> {
        self.idle()?.mouse(button, release.into(), x, y)
    }
    /// In-process cell rows; no delta packet, socket, or second emulator.
    pub fn snapshot(&mut self) -> Result<super::wire::View> {
        let e = self.inner.as_mut().unwrap();
        if e.retired {
            return Err(bad("terminal unavailable"));
        }
        let rows = e.term.rows(true, super::append_cell)?;
        let meta = super::metadata(&e.term.screen()?);
        Ok(super::wire::View {
            meta,
            rows: rows.into_iter().map(|(_, cells)| cells).collect(),
        })
    }
}
impl Drop for Direct {
    fn drop(&mut self) {
        let Execution {
            master, mut child, ..
        } = self.inner.take().unwrap();
        drop(master);
        // Normal terminal close first. A shell ignoring hangup cannot keep
        // the worker waiting indefinitely for a voluntary exit.
        let until = std::time::Instant::now() + Duration::from_millis(250);
        loop {
            match child.try_wait() {
                // In particular, ECHILD means the PID may no longer be ours.
                Err(_) | Ok(Some(_)) => return,
                Ok(None) if std::time::Instant::now() >= until => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        if child.kill().is_ok() {
            let _ = child.wait();
        } else {
            // A failed signal is not evidence that a blocking wait can finish.
            let _ = child.try_wait();
        }
    }
}

#[test]
fn pumping_reaps_the_shell_without_a_status_request_and_keeps_final_output() -> Result<()> {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "printf final; exit 23"]);
    let mut d = Direct::spawn(cmd)?;
    let until = std::time::Instant::now() + Duration::from_secs(3);
    while !d.ended() || d.inner.as_ref().unwrap().status.is_none() {
        assert!(std::time::Instant::now() < until, "missing exit or PTY end");
        d.pump(Duration::from_millis(10))?;
        if d.ended() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(d.status()?.unwrap().code(), Some(23));
    assert_eq!(super::view::text(&d.snapshot()?)[0], "final");
    Ok(())
}
