//! Disposable experiment, NOT a remote service. Only an isolated local directory and synthetic jobs.
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, thread};

const CAP: usize = 65536;
const MAX_CLIENTS: usize = 8;
type R<T> = io::Result<T>;
fn err(s: &str) -> io::Error {
    io::Error::other(s)
}
fn nonce() -> R<[u8; 16]> {
    let mut b = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}
fn hex(b: &[u8]) -> String {
    b.iter().map(|v| format!("{v:02x}")).collect()
}
fn decode(s: &str) -> R<[u8; 16]> {
    if s.len() != 32 || !s.is_ascii() {
        return Err(err("identifier"));
    }
    let mut b = [0; 16];
    for (i, v) in b.iter_mut().enumerate() {
        *v = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| err("hex"))?;
    }
    Ok(b)
}
fn checked(v: i32) -> R<()> {
    if v == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn win(rows: u16, cols: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}
fn spawn_pty(root: &Path) -> R<(File, Child)> {
    let (mut m, mut s) = (-1, -1);
    // A single-threaded parent allocates both ends before starting workers.
    let w = win(24, 80);
    unsafe {
        checked(libc::openpty(
            &mut m,
            &mut s,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::from_ref(&w).cast_mut(),
        ))?;
    }
    let master = unsafe { File::from_raw_fd(m) };
    let slave = unsafe { File::from_raw_fd(s) };
    unsafe {
        checked(libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC))?;
        checked(libc::fcntl(s, libc::F_SETFD, libc::FD_CLOEXEC))?;
        checked(libc::fcntl(m, libc::F_SETFL, libc::O_NONBLOCK))?;
    }
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-i")
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("ENV", "/dev/null")
        .env("TERM", "xterm-256color")
        .env("PS1", "LAB> ")
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    unsafe {
        cmd.pre_exec(|| {
            checked(libc::setsid())?;
            checked(libc::ioctl(0, libc::TIOCSCTTY as _, 0))
        });
    }
    Ok((master, cmd.spawn()?))
}
#[derive(Default)]
struct Ring {
    end: u64,
    bytes: VecDeque<u8>,
}
impl Ring {
    fn push(&mut self, b: &[u8]) {
        self.end += b.len() as u64;
        let n = (self.bytes.len() + b.len()).saturating_sub(CAP);
        self.bytes.drain(..n);
        self.bytes.extend(b);
    }
    fn page(&self, at: u64) -> (u8, Vec<u8>) {
        let first = self.end - self.bytes.len() as u64;
        if at < first {
            return (3, first.to_be_bytes().to_vec());
        }
        if at > self.end {
            return (4, vec![]);
        }
        (
            0,
            self.bytes
                .iter()
                .skip((at - first) as usize)
                .take(4096)
                .copied()
                .collect(),
        )
    }
}
struct Host {
    master: File,
    ring: Mutex<Ring>,
    id: [u8; 16],
    key: [u8; 16],
    writer: AtomicBool,
    live: AtomicUsize,
    stopping: AtomicBool,
    pid: u32,
}
struct Lease<'a>(&'a AtomicBool);
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}
fn reply(c: &mut UnixStream, code: u8, b: &[u8]) -> R<()> {
    let n = (b.len() as u16).to_be_bytes();
    c.write_all(&[code, n[0], n[1]])?;
    c.write_all(b)
}
fn receive(c: &mut UnixStream) -> R<(u8, Vec<u8>)> {
    let mut h = [0; 3];
    c.read_exact(&mut h)?;
    let n = u16::from_be_bytes([h[1], h[2]]) as usize;
    if n > 4096 {
        return Err(err("reply bound"));
    }
    let mut b = vec![0; n];
    c.read_exact(&mut b)?;
    Ok((h[0], b))
}
fn serve_client(mut c: UnixStream, h: &Host) -> R<()> {
    c.set_nonblocking(false)?;
    c.set_read_timeout(Some(Duration::from_secs(3)))?;
    c.set_write_timeout(Some(Duration::from_secs(1)))?;
    let mut hello = [0; 34];
    c.read_exact(&mut hello)?;
    if hello[0] != 1 {
        return reply(&mut c, 5, b"version");
    }
    if hello[2..18] != h.id {
        return reply(&mut c, 6, b"incarnation");
    }
    let writer = hello[1] == 1;
    let _lease = if writer {
        if hello[18..] != h.key {
            return reply(&mut c, 1, b"authority");
        }
        if h.writer.swap(true, SeqCst) {
            return reply(&mut c, 2, b"writer already acquired");
        }
        Some(Lease(&h.writer))
    } else if hello[1] == 0 {
        None
    } else {
        return reply(&mut c, 1, b"role");
    };
    reply(&mut c, 0, &h.pid.to_be_bytes())?;
    let mut next = 1u64;
    loop {
        let mut head = [0; 11];
        c.read_exact(&mut head)?;
        let op = head[0];
        let seq = u64::from_be_bytes(head[1..9].try_into().unwrap());
        let len = u16::from_be_bytes(head[9..11].try_into().unwrap()) as usize;
        if len > 256 {
            return reply(&mut c, 4, b"request bound");
        }
        let mut b = [0; 256];
        c.read_exact(&mut b[..len])?;
        if op == b'R' && len == 0 {
            let ans = h.ring.lock().unwrap().page(seq);
            reply(&mut c, ans.0, &ans.1)?;
            continue;
        }
        if op == b'T' && len == 0 {
            let end = h.ring.lock().unwrap().end;
            reply(&mut c, 0, &end.to_be_bytes())?;
            continue;
        }
        if !writer {
            reply(&mut c, 1, b"observe only")?;
            continue;
        }
        if seq != next {
            reply(&mut c, 7, b"out of sequence")?;
            continue;
        }
        next += 1; // Never retry ambiguous writes, even if reporting the result fails.
        match (op, len) {
            (b'W', 1..=256) => {
                let n = (&h.master).write(&b[..len]);
                match n {
                    Ok(n) if n == len => reply(&mut c, 0, b"written")?,
                    _ => reply(&mut c, 8, b"unknown or not written")?,
                }
            }
            (b'Z', 4) => {
                let r = u16::from_be_bytes([b[0], b[1]]);
                let col = u16::from_be_bytes([b[2], b[3]]);
                if !(1..=500).contains(&r) || !(1..=500).contains(&col) {
                    reply(&mut c, 4, b"geometry")?;
                    continue;
                }
                let w = win(r, col);
                checked(unsafe { libc::ioctl(h.master.as_raw_fd(), libc::TIOCSWINSZ as _, &w) })?;
                reply(&mut c, 0, b"sized")?;
            }
            (b'X', 0) => {
                let delivered = reply(&mut c, 0, b"stop requested");
                h.stopping.store(true, SeqCst);
                return delivered;
            }
            _ => reply(&mut c, 4, b"unsupported")?,
        }
    }
}
fn serve(root: &Path) -> R<()> {
    let md = fs::symlink_metadata(root)?;
    if !md.is_dir() || md.mode() & 0o077 != 0 || md.uid() != unsafe { libc::geteuid() } {
        return Err(err("private directory required"));
    }
    let path = root.join("sock");
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let (master, mut child) = spawn_pty(root)?;
    let h = Arc::new(Host {
        master,
        ring: Mutex::new(Ring::default()),
        id: nonce()?,
        key: nonce()?,
        writer: AtomicBool::new(false),
        live: AtomicUsize::new(0),
        stopping: AtomicBool::new(false),
        pid: child.id(),
    });
    // Private anonymous pipe to the harness, never part of result logs.
    println!("{} {} {}", hex(&h.id), hex(&h.key), h.pid);
    io::stdout().flush()?;
    let mut buf = [0u8; 8192];
    loop {
        if h.stopping.load(SeqCst) || child.try_wait()?.is_some() {
            break;
        }
        let mut fds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: h.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, 100) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::last_os_error());
        }
        if fds[1].revents != 0
            && let Ok(n) = (&h.master).read(&mut buf)
        {
            h.ring.lock().unwrap().push(&buf[..n]);
        }
        if fds[0].revents != 0 {
            let Ok((c, _)) = listener.accept() else {
                continue;
            };
            if h.live.load(SeqCst) >= MAX_CLIENTS {
                drop(c);
                continue;
            }
            h.live.fetch_add(1, SeqCst);
            let hc = h.clone();
            thread::spawn(move || {
                let _ = serve_client(c, &hc);
                hc.live.fetch_sub(1, SeqCst);
            });
        }
    }
    if child.try_wait()?.is_none() {
        child.kill()?;
    }
    child.wait()?;
    fs::remove_file(path)?;
    Ok(())
}
mod trial;
fn main() -> R<()> {
    let args: Vec<_> = env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("serve") if args.len() == 3 => serve(Path::new(&args[2])),
        Some("hold") => trial::hold(),
        Some("bench") => trial::bench(),
        #[cfg(target_os = "linux")]
        Some("scaling") => trial::scaling(),
        Some("limits") => trial::limits(),
        _ => Err(err("usage: kajo-owner-lab bench | limits")),
    }
}
