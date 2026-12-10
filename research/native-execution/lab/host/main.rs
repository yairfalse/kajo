// Standalone Rust experiment. Compile instructions in README, not Kajo's build.
mod io;
mod protocol;
#[allow(dead_code)]
mod engine {
    include!("../../../execution-independence/experiments/state-lab/engine.rs");
    pub fn snapshot_checked(t: &Term) -> Result<Vec<u8>, &'static str> {
        unsafe {
            let mut n = 0;
            let rc = ghostty_snapshot_encode_buf(t.0, null_mut(), 0, &mut n);
            if rc != -3 || n > MAX {
                return Err("snapshot unavailable or exceeds cap");
            };
            let mut b = vec![0; n];
            if ghostty_snapshot_encode_buf(t.0, b.as_mut_ptr(), n, &mut n) != 0 {
                return Err("snapshot refused");
            }
            Ok(b)
        }
    }
    pub struct Replies {
        pub buf: Vec<u8>,
        pub omitted: u64,
    }
    unsafe extern "C" fn response(_: H, user: H, p: *const u8, n: usize) {
        if user.is_null() || p.is_null() {
            return;
        }
        let slot = unsafe { &mut *user.cast::<Replies>() };
        if n > 8192 - slot.buf.len() {
            slot.omitted = slot.omitted.saturating_add(1);
            return;
        }
        slot.buf
            .extend_from_slice(unsafe { std::slice::from_raw_parts(p, n) })
    }
    pub fn bind_replies(t: &mut Term, r: &mut Replies) {
        unsafe {
            ok(ghostty_terminal_set(t.0, 1, out(r)));
            ok(ghostty_terminal_set(t.0, 2, response as *const c_void))
        }
    }
}
#[allow(dead_code)]
#[path = "../../../execution-independence/experiments/state-lab/wire.rs"]
mod wire;
use engine::{Render, Term};
use io::{bad, hex};
use protocol::*;
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{Read, Result, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    process::Child,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
type Packet = Arc<Vec<u8>>;
type Tx = SyncSender<Packet>;
enum E {
    Bytes(Vec<u8>),
    Eof,
    Call(Req, Tx, Receiver<()>, Arc<AtomicBool>),
}
fn try_send(tx: &Tx, b: Vec<u8>) {
    let _ = tx.try_send(Arc::new(b));
}
fn listen(sock: UnixListener, q: SyncSender<E>) {
    let live = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        for s in sock.incoming().flatten() {
            if live.fetch_add(1, Ordering::AcqRel) >= 16 {
                live.fetch_sub(1, Ordering::AcqRel);
                continue;
            }
            let live = live.clone();
            let q = q.clone();
            thread::spawn(move || {
                struct Guard(Arc<AtomicUsize>);
                impl Drop for Guard {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::AcqRel);
                    }
                }
                let _guard = Guard(live);
                let _ = connection(s, q);
            });
        }
    });
}
fn connection(mut s: UnixStream, q: SyncSender<E>) -> Result<()> {
    io::peer(&s)?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_millis(500)))?;
    let req = Req::read(&mut s)?;
    let (tx, rx) = mpsc::sync_channel(4);
    let (done, seen) = mpsc::sync_channel(1);
    struct Alive(Arc<AtomicBool>);
    impl Drop for Alive {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release)
        }
    }
    let alive = Alive(Arc::new(AtomicBool::new(true)));
    q.try_send(E::Call(req, tx, seen, alive.0.clone()))
        .map_err(|_| bad("busy"))?;
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(b) => {
                s.write_all(&b)?;
                let _ = done.try_send(());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Attachment is output-only after its request. Readability (including HUP) means close.
                #[repr(C)]
                struct Poll {
                    fd: i32,
                    events: i16,
                    revents: i16,
                }
                #[cfg(target_os = "linux")]
                type Nfds = std::ffi::c_ulong;
                #[cfg(target_os = "macos")]
                type Nfds = u32;
                unsafe extern "C" {
                    fn poll(p: *mut Poll, n: Nfds, t: i32) -> i32;
                }
                use std::os::fd::AsRawFd;
                let mut p = Poll {
                    fd: s.as_raw_fd(),
                    events: 1,
                    revents: 0,
                };
                if unsafe { poll(&mut p, 1, 0) } > 0 {
                    break;
                }
            }
        }
    }
    Ok(())
}
struct Owner {
    term: Term,
    render: Render,
    master: File,
    child: Child,
    status: Option<std::process::ExitStatus>,
    eof: bool,
    seq: u64,
    views: Vec<(u8, Tx, u32, Arc<AtomicBool>)>,
    history: VecDeque<(u64, Packet)>,
    retained: usize,
    inc: [u8; 16],
    key: [u8; 32],
    lease: Option<([u8; 32], Instant)>,
    input: SyncSender<Vec<u8>>,
    replies: Box<engine::Replies>,
    dropped: u64,
    overruns: u64,
    reply_miss: u64,
    pty_bytes: u64,
}
impl Owner {
    fn render(&mut self, all: bool) -> Result<Vec<u8>> {
        let rows = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.render.rows(&self.term, all)
        }))
        .map_err(|_| bad("projection exceeds research cell limits"))?;
        Ok(wire::delta(self.term.meta(), &rows))
    }
    fn event(&mut self, k: u8, p: &[u8]) {
        self.seq += 1;
        let f = Arc::new(frame(k, self.seq, p));
        self.retained += f.len();
        self.history.push_back((self.seq, f.clone()));
        while self.retained > 262144 || self.history.len() > 512 {
            self.retained -= self.history.pop_front().unwrap().1.len();
        }
        let b = if k == END {
            Some(f.clone())
        } else if self
            .views
            .iter()
            .any(|(op, _, _, alive)| *op == B && alive.load(Ordering::Acquire))
        {
            match self.render(k == RESIZE) {
                Ok(v) => Some(Arc::new(frame(ROWS, self.seq, &v))),
                Err(_) => None,
            }
        } else {
            None
        };
        self.views.retain_mut(|(op, tx, remaining, alive)| {
            if !alive.load(Ordering::Acquire) {
                return false;
            }
            let x = if *op == A { Some(&f) } else { b.as_ref() };
            let keep = x.is_some_and(|p| match tx.try_send(p.clone()) {
                Ok(()) => true,
                Err(mpsc::TrySendError::Full(_)) => {
                    self.overruns += 1;
                    false
                }
                Err(_) => false,
            });
            if !keep {
                self.dropped += 1
            }
            *remaining -= 1;
            keep && *remaining > 0 && k != END
        });
    }
    fn reap(&mut self) -> Result<()> {
        if self.status.is_none() {
            self.status = self.child.try_wait()?
        }
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        self.reap()?;
        if self.status.is_none() {
            io::signal_groups(&self.master, &self.child, 1);
            for _ in 0..15 {
                thread::sleep(Duration::from_millis(10));
                self.reap()?;
                if self.status.is_some() {
                    break;
                }
            }
        }
        if self.status.is_none() {
            io::signal_groups(&self.master, &self.child, 9);
            self.child.kill().ok();
            self.status = Some(self.child.wait()?)
        }
        Ok(())
    }
    fn oldest(&self) -> u64 {
        self.history.front().map(|x| x.0).unwrap_or(self.seq + 1)
    }
    fn call(&mut self, r: Req, tx: &Tx, dir: &Path, alive: Arc<AtomicBool>) -> Result<bool> {
        self.views.retain(|v| v.3.load(Ordering::Acquire));
        if r.op == ID {
            try_send(tx, frame(ACK, self.seq, hex(&self.inc).as_bytes()));
            return Ok(false);
        }
        if r.inc != self.inc {
            return Err(bad("stale execution incarnation"));
        }
        let now = Instant::now();
        if self.lease.is_some_and(|(_, expiry)| expiry <= now) {
            self.lease = None;
        }
        if matches!(r.op, ACQUIRE | STOP) && r.key != self.key {
            return Err(bad("owner capability required"));
        }
        if matches!(r.op, INPUT | SIZE | INTERRUPT | RELEASE)
            && self.lease.as_ref().map(|x| x.0) != Some(r.key)
        {
            return Err(bad("current controller lease required"));
        }
        self.reap()?;
        if self.status.is_some() && matches!(r.op, INPUT | SIZE | INTERRUPT) {
            return Err(bad("child ended"));
        }
        match r.op {
            ACQUIRE => {
                if self.lease.is_some() {
                    return Err(bad("controller busy"));
                }
                if self.status.is_some() {
                    return Err(bad("child ended"));
                }
                let ttl = u32::from_le_bytes(r.data.try_into().map_err(|_| bad("lease duration"))?);
                if !(100..=5000).contains(&ttl) {
                    return Err(bad("lease duration out of bounds"));
                }
                let token = io::random()?;
                self.lease = Some((token, now + Duration::from_millis(ttl.into())));
                try_send(tx, frame(ACK, self.seq, &token));
            }
            RELEASE => {
                self.lease = None;
                try_send(tx, frame(ACK, self.seq, b"released"))
            }
            INSPECT => {
                let m = self.term.meta();
                let msg = format!(
                    "incarnation={} pid={} seq={} cols={} rows={} history={} running={} eof={} clients={} dropped={} bytes={} oldest={} retained={} reply_drops={} paste={} overruns={} controller_active={} exit={}",
                    hex(&self.inc),
                    self.child.id(),
                    self.seq,
                    m[0],
                    m[1],
                    m[8],
                    self.status.is_none(),
                    self.eof,
                    self.views.len(),
                    self.dropped,
                    self.pty_bytes,
                    self.oldest(),
                    self.retained,
                    self.reply_miss + self.replies.omitted,
                    self.term.paste(),
                    self.overruns,
                    self.lease.is_some(),
                    self.status
                        .map(|s| s.to_string().replace(' ', "_"))
                        .unwrap_or_else(|| "unknown".into())
                );
                try_send(tx, frame(ACK, self.seq, msg.as_bytes()));
            }
            A | B => {
                let frames = u32::from_le_bytes(
                    r.data
                        .as_slice()
                        .try_into()
                        .map_err(|_| bad("invalid attach frame count"))?,
                );
                if !(1..=65536).contains(&frames) {
                    return Err(bad("invalid attach frame count"));
                }
                if self.views.len() >= 12 {
                    return Err(bad("subscriber limit"));
                }
                let (k, data) = if r.op == A {
                    (SNAP, engine::snapshot_checked(&self.term).map_err(bad)?)
                } else {
                    (ROWS, self.render(true)?)
                };
                try_send(tx, frame(k, self.seq, &data));
                if frames > 1 && !self.eof {
                    self.views.push((r.op, tx.clone(), frames - 1, alive));
                }
            }
            HISTORY => {
                let start =
                    u64::from_le_bytes(r.data.try_into().map_err(|_| bad("history start"))?);
                if start > self.seq + 1 {
                    return Err(bad("history cursor ahead"));
                }
                let old = self.oldest();
                let mut p = format!(
                    "oldest={} newest={} requested={} partial={}\n",
                    old,
                    self.seq,
                    start,
                    start < old
                )
                .into_bytes();
                for (seq, f) in &self.history {
                    if *seq >= start {
                        p.extend(&f[..])
                    }
                }
                try_send(tx, frame(ACK, self.seq, &p))
            }
            INPUT => {
                if r.data.is_empty() {
                    return Err(bad("empty input"));
                }
                self.input
                    .try_send(r.data)
                    .map_err(|_| bad("input queue full or closed"))?;
                try_send(
                    tx,
                    frame(ACK, self.seq, b"input queued; not delivery proof"),
                )
            }
            SIZE => {
                if r.data.len() != 4 {
                    return Err(bad("invalid size"));
                }
                let c = u16::from_le_bytes(r.data[..2].try_into().unwrap());
                let rows = u16::from_le_bytes(r.data[2..].try_into().unwrap());
                if !(10..=160).contains(&c) || !(2..=60).contains(&rows) {
                    return Err(bad("size outside limits"));
                }
                io::size(&self.master, c, rows)?;
                self.term.resize(c, rows);
                self.event(RESIZE, &r.data);
                try_send(tx, frame(ACK, self.seq, b"resized"))
            }
            STOP => {
                self.stop()?;
                io::create(&dir.join("ended"), hex(&self.inc).as_bytes())?;
                try_send(tx, frame(ACK, self.seq, b"stopped; direct child reaped"));
                return Ok(true);
            }
            INTERRUPT => {
                self.input
                    .try_send(vec![3])
                    .map_err(|_| bad("input queue full or closed"))?;
                try_send(
                    tx,
                    frame(
                        ACK,
                        self.seq,
                        b"interrupt character queued, interpreted by termios",
                    ),
                )
            }
            _ => return Err(bad("unsupported operation")),
        }
        Ok(false)
    }
}
fn serve(dir: &Path) -> Result<()> {
    io::validate_dir(dir)?;
    let dir = dir.canonicalize()?;
    let inc = io::random()?;
    let key = io::random()?;
    // No stale socket replacement. Catalogue allocates a fresh private directory per attempt.
    if dir.join("writer").exists() {
        return Err(bad("refusing to reuse an attempt directory"));
    }
    let listener = UnixListener::bind(dir.join("socket"))?;
    fs::set_permissions(dir.join("socket"), fs::Permissions::from_mode(0o600))?;
    io::create(&dir.join("writer"), hex(&key).as_bytes())?;
    let (mut child, master) = io::spawn(&dir)?;
    let (mut read, mut write) = match master
        .try_clone()
        .and_then(|r| Ok((r, master.try_clone()?)))
    {
        Ok(p) => p,
        Err(e) => {
            child.kill().ok();
            child.wait().ok();
            return Err(e);
        }
    };
    let (q, rx) = mpsc::sync_channel(32);
    listen(listener, q.clone());
    thread::spawn(move || {
        let mut b = [0; 8192];
        loop {
            match read.read(&mut b) {
                Ok(0) => break,
                Ok(n) => {
                    if q.send(E::Bytes(b[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = q.send(E::Eof);
    });
    let (input, ir) = mpsc::sync_channel::<Vec<u8>>(8);
    thread::spawn(move || {
        while let Ok(v) = ir.recv() {
            if write.write_all(&v).is_err() {
                break;
            }
        }
    });
    let mut owner = Owner {
        term: Term::new(),
        render: Render::new(),
        master,
        child,
        status: None,
        eof: false,
        seq: 0,
        views: vec![],
        history: VecDeque::new(),
        retained: 0,
        inc,
        key,
        lease: None,
        input,
        replies: Box::new(engine::Replies {
            buf: Vec::new(),
            omitted: 0,
        }),
        dropped: 0,
        overruns: 0,
        reply_miss: 0,
        pty_bytes: 0,
    };
    engine::bind_replies(&mut owner.term, &mut owner.replies);
    println!("ready incarnation={} pid={}", hex(&inc), owner.child.id());
    loop {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(E::Bytes(v)) => {
                owner.term.feed(&v);
                owner.pty_bytes += v.len() as u64;
                if !owner.replies.buf.is_empty()
                    && owner
                        .input
                        .try_send(std::mem::take(&mut owner.replies.buf))
                        .is_err()
                {
                    owner.reply_miss += 1
                }
                owner.event(VT, &v)
            }
            Ok(E::Eof) => {
                owner.eof = true;
                owner.event(END, b"PTY stream ended, not an observed exit code");
                owner.reap()?;
            }
            Ok(E::Call(r, tx, seen, alive)) => match owner.call(r, &tx, &dir, alive) {
                Ok(true) => {
                    drop(tx);
                    let _ = seen.recv_timeout(Duration::from_millis(900));
                    break;
                }
                Ok(false) => {}
                Err(e) => try_send(&tx, frame(ERR, owner.seq, e.to_string().as_bytes())),
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {
                owner.reap()?;
            }
            Err(_) => break,
        }
    }
    fs::remove_file(dir.join("socket"))?;
    Ok(())
}
fn rpc(dir: &Path, r: Req) -> Result<Vec<u8>> {
    let mut s = UnixStream::connect(dir.join("socket"))?;
    io::peer(&s)?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    r.write(&mut s)?;
    let (k, _, p) = protocol::read(&mut s)?;
    match k {
        ACK => Ok(p),
        ERR => Err(bad(&String::from_utf8_lossy(&p))),
        _ => Err(bad("unexpected response")),
    }
}
fn lease(dir: &Path, inc: [u8; 16], key: [u8; 32], ms: u32) -> Result<[u8; 32]> {
    rpc(
        dir,
        Req {
            inc,
            key,
            op: ACQUIRE,
            data: ms.to_le_bytes().to_vec(),
        },
    )?
    .try_into()
    .map_err(|_| bad("lease response"))
}
fn execute(args: &[String]) -> Result<i32> {
    let arg = |n: usize| {
        args.get(n)
            .map(String::as_str)
            .ok_or_else(|| bad("missing argument"))
    };
    let cmd = arg(1)?;
    let dir = Path::new(arg(2)?);
    io::validate_dir(dir)?;
    if cmd == "serve" {
        serve(dir)?;
        return Ok(0);
    }
    let op = match cmd {
        "identify" => ID,
        "hold-control" | "probe-expiry" => ACQUIRE,
        "inspect" => INSPECT,
        "stop" | "observer-stop" => STOP,
        "input" | "observer-input" => INPUT,
        "interrupt" | "observer-interrupt" => INTERRUPT,
        "resize" | "observer-resize" => SIZE,
        "attach" | "stall" => match arg(4)? {
            "A" => A,
            "B" => B,
            _ => return Err(bad("mode must be A or B")),
        },
        "history" => HISTORY,
        _ => return Err(bad("unknown operation")),
    };
    let inc = if op == ID {
        [0; 16]
    } else {
        io::unhex(arg(3)?)?
    };
    let mut key = if matches!(op, ACQUIRE | INPUT | SIZE | STOP | INTERRUPT)
        && !cmd.starts_with("observer-")
    {
        let b = io::private_read(&dir.join("writer"), 64)?;
        io::unhex(std::str::from_utf8(&b).map_err(|_| bad("writer encoding"))?)?
    } else {
        [0; 32]
    };
    let data = match op {
        A | B => {
            let n: u32 = if cmd == "stall" {
                65536
            } else {
                arg(5)?.parse().map_err(|_| bad("frame count"))?
            };
            if !(1..=65536).contains(&n) {
                return Err(bad("bad frame count"));
            }
            n.to_le_bytes().to_vec()
        }
        INPUT => arg(4)?.as_bytes().to_vec(),
        SIZE => {
            let a: u16 = arg(4)?.parse().map_err(|_| bad("cols"))?;
            let b: u16 = arg(5)?.parse().map_err(|_| bad("rows"))?;
            [a.to_le_bytes(), b.to_le_bytes()].concat()
        }
        HISTORY => arg(4)?
            .parse::<u64>()
            .map_err(|_| bad("start"))?
            .to_le_bytes()
            .to_vec(),
        _ => vec![],
    };
    if op == ACQUIRE {
        if cmd == "probe-expiry" {
            let k = lease(dir, inc, key, 100)?;
            thread::sleep(Duration::from_millis(220));
            let e = rpc(
                dir,
                Req {
                    inc,
                    key: k,
                    op: SIZE,
                    data: vec![80, 0, 24, 0],
                },
            )
            .expect_err("expired lease accepted");
            if !e.to_string().contains("lease required") {
                return Err(e);
            }
            println!("expired lease refused");
            return Ok(0);
        }
        let ms: u32 = arg(4)?.parse().map_err(|_| bad("hold milliseconds"))?;
        if !(1..=4000).contains(&ms) {
            return Err(bad("hold out of bounds"));
        }
        let k = lease(dir, inc, key, ms + 500)?;
        println!("acquired");
        std::io::stdout().flush()?;
        thread::sleep(Duration::from_millis(ms as u64));
        rpc(
            dir,
            Req {
                inc,
                key: k,
                op: RELEASE,
                data: vec![],
            },
        )?;
        println!("released");
        return Ok(0);
    }
    let auto = matches!(op, INPUT | SIZE | INTERRUPT) && !cmd.starts_with("observer-");
    if auto {
        key = lease(dir, inc, key, 2000)?
    }
    let t0 = Instant::now();
    let mut s = UnixStream::connect(dir.join("socket"))?;
    io::peer(&s)?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    Req { op, inc, key, data }.write(&mut s)?;
    if cmd == "stall" {
        let ms: u64 = arg(5)?.parse().map_err(|_| bad("stall milliseconds"))?;
        if ms > 5000 {
            return Err(bad("stall outside test bound"));
        }
        thread::sleep(Duration::from_millis(ms));
        return Ok(0);
    }
    let (k, start, p) = protocol::read(&mut s)?;
    if auto {
        rpc(
            dir,
            Req {
                inc,
                key,
                op: RELEASE,
                data: vec![],
            },
        )?;
    }
    if k == ERR {
        return Err(bad(&String::from_utf8_lossy(&p)));
    }
    if !matches!(op, A | B) {
        if k != ACK {
            return Err(bad("unexpected response"));
        }
        if op == HISTORY {
            let pos = p
                .iter()
                .position(|&b| b == b'\n')
                .ok_or_else(|| bad("history metadata missing"))?;
            let head = std::str::from_utf8(&p[..pos]).map_err(|_| bad("history metadata"))?;
            io::create(Path::new(arg(5)?), &p[pos + 1..])?;
            println!("{head}");
            return Ok(if head.contains("partial=true") { 4 } else { 0 });
        }
        if op == ID {
            print!("incarnation ")
        }
        println!("{}", String::from_utf8_lossy(&p));
        return Ok(0);
    }
    let count: usize = arg(5)?.parse().map_err(|_| bad("frame count"))?;
    if !(1..=65536).contains(&count) {
        return Err(bad("frame count out of bounds"));
    }
    let mut view = wire::View::default();
    let mut replica = None;
    let mut bytes = p.len() + 17;
    if op == A && k == SNAP {
        replica = Some(Term::restore(&p).map_err(|_| bad("snapshot restore failed"))?)
    } else if op == B && k == ROWS {
        view.apply(&p).map_err(bad)?
    } else {
        return Err(bad("invalid attach response"));
    }
    let attach_us = t0.elapsed().as_micros();
    let mut last = start;
    let mut received = 1;
    while received < count {
        let (k, seq, p) = protocol::read(&mut s)?;
        if last.checked_add(1) != Some(seq) {
            return Err(bad("sequence gap; reattach"));
        }
        last = seq;
        bytes += p.len() + 17;
        received += 1;
        match (k, replica.as_mut()) {
            (VT, Some(t)) => t.feed(&p),
            (RESIZE, Some(t)) if p.len() == 4 => t.resize(
                u16::from_le_bytes(p[..2].try_into().unwrap()),
                u16::from_le_bytes(p[2..].try_into().unwrap()),
            ),
            (ROWS, None) => view.apply(&p).map_err(bad)?,
            (END, _) => break,
            _ => return Err(bad("unexpected attachment update")),
        }
    }
    let payload = if let Some(t) = replica {
        wire::delta(t.meta(), &Render::new().rows(&t, true))
    } else {
        wire::delta(
            view.meta,
            &view
                .rows
                .into_iter()
                .enumerate()
                .map(|(y, r)| (y as u16, r))
                .collect::<Vec<_>>(),
        )
    };
    io::create(Path::new(arg(6)?), &payload)?;
    println!(
        "mode={} first={} last={} frames={} wire_bytes={} initial_state_us={} total_us={} projection_bytes={}",
        if op == A { "A" } else { "B" },
        start,
        last,
        received,
        bytes,
        attach_us,
        t0.elapsed().as_micros(),
        payload.len()
    );
    Ok(0)
}
fn main() {
    match execute(&std::env::args().collect::<Vec<_>>()) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("native-host: {e}");
            std::process::exit(2)
        }
    }
}
