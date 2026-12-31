//! The narrow binding a native app uses to show a persistent terminal and send to it
//! (docs/platform-boundary.md; the C declarations are in include/kajo_client.h).
//! Both event readers consume the same queue. Every JSON answer is an
//! owned string the app frees with `kajo_client_free`: the app never holds a file
//! descriptor of ours, a pointer into our state, or a callback. Not a frozen ABI.
//!
//! All `unsafe` is here: reading the app's strings, taking its descriptors, and
//! ignoring SIGPIPE. The client core itself forbids it.

mod session;

use libc::{F_GETFD, SIG_IGN, SIGPIPE, fcntl, signal};
use serde_json::{Value, json};
pub use session::Session;
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char, c_int},
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

/// Each session owns one cancellation signal for both directions of its route.
type Ending = Box<dyn FnOnce() + Send>;
/// Asks whether the other side still answers; only a route of our own can.
type Check = Box<dyn Fn() + Send>;
type Open = BTreeMap<u64, (Arc<Session>, Option<Ending>, Option<Check>)>;
static SESSIONS: Mutex<Open> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

/// shutdown() cannot wake a pipe. Both directions wait on the same EOF
/// signal, never consumed, so cancellation also fences a partial write.
struct Descriptor {
    file: File,
    stop: Arc<io::PipeReader>,
}

impl Descriptor {
    fn new(file: File, stop: Arc<io::PipeReader>, access: c_int) -> io::Result<Self> {
        let fd = file.as_raw_fd();
        // SAFETY: file owns fd; preserve all flags other than O_NONBLOCK.
        let flags = unsafe { fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // Poll may wait forever for a pipe end incapable of the operation.
        let mode = flags & libc::O_ACCMODE;
        if mode != access && mode != libc::O_RDWR {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "wrong descriptor direction",
            ));
        }
        // SAFETY: fd is still owned and flags came from this descriptor.
        if unsafe { fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { file, stop })
    }

    fn ready(
        &mut self,
        events: libc::c_short,
        mut op: impl FnMut(&mut File) -> io::Result<usize>,
    ) -> io::Result<usize> {
        let mut fds = [
            libc::pollfd {
                fd: self.stop.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.file.as_raw_fd(),
                events,
                revents: 0,
            },
        ];
        loop {
            // SAFETY: both owned descriptors and the two entries live across poll.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if fds[0].revents != 0 {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "session closed"));
            }
            match op(&mut self.file) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
    }
}

impl Read for Descriptor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ready(libc::POLLIN, |f| f.read(buf))
    }
}

impl Write for Descriptor {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.ready(libc::POLLOUT, |f| f.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

use kajo_client_core::session::{Reason, Retry};
struct OpenFailure(Reason, String);
impl From<String> for OpenFailure {
    fn from(why: String) -> Self {
        Self(Reason::Configuration, why)
    }
}
impl From<&str> for OpenFailure {
    fn from(why: &str) -> Self {
        Self::from(why.to_owned())
    }
}

/// Attaches, observing, to a hosted terminal. See include/kajo_client.h.
///
/// # Safety
/// `request` is null or a NUL-terminated string that stays valid during the call. Once
/// `read_fd` and `write_fd` name open descriptors they are handed over, whatever the
/// answer: the binding closes them, on an error at once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kajo_client_open(request: *const c_char) -> *mut c_char {
    // SAFETY: as documented above.
    answer(match unsafe { open(request) } {
        Ok(id) => json!({"session": id}),
        Err(OpenFailure(reason, why)) => json!({"error":why, "retry":match reason.retry() {
            Retry::Stop => "stop", Retry::Backoff => "backoff", Retry::Foreground => "foreground",
        }}),
    })
}

unsafe fn open(request: *const c_char) -> Result<u64, OpenFailure> {
    // SAFETY: the caller's promise, passed on.
    let r = unsafe { read(request) }?;
    let descriptors = !r["read_fd"].is_null() || !r["write_fd"].is_null();
    if !r["ssh"].is_null() && !descriptors {
        return open_ssh(&r);
    }
    let (rfd, wfd) = (fd(&r["read_fd"])?, fd(&r["write_fd"])?);
    for f in [rfd, wfd] {
        // Adopting a number that names nothing would close someone else's later.
        // SAFETY: F_GETFD only reads the descriptor's flags.
        if unsafe { fcntl(f, F_GETFD) } < 0 {
            return Err(format!("descriptor {f} is not open").into());
        }
    }
    // A relay that vanished must be an error on write, not a signal that ends the app.
    // SAFETY: signal() with a valid signal number and SIG_IGN.
    unsafe { signal(SIGPIPE, SIG_IGN) };
    // From here the descriptors are ours: every error below closes them.
    // SAFETY: the caller hands these open descriptors over; nothing else closes them.
    let reader = unsafe { File::from_raw_fd(rfd) };
    let writer = if wfd == rfd {
        reader
            .try_clone()
            .map_err(|e| OpenFailure(Reason::Transport, e.to_string()))?
    } else {
        // SAFETY: as above.
        unsafe { File::from_raw_fd(wfd) }
    };
    // Descriptors and a route both: the descriptors are taken, so this error closes them.
    if !r["ssh"].is_null() {
        return Err("a request takes descriptors or an ssh route, not both".into());
    }
    let handle = r["handle"].as_str().ok_or("the request needs a handle")?;
    session::attachment(handle)?;
    let transport = |e: io::Error| OpenFailure(Reason::Transport, e.to_string());
    let (stop, cancel) = io::pipe().map_err(transport)?;
    let stop = Arc::new(stop);
    let reader = Descriptor::new(reader, stop.clone(), libc::O_RDONLY).map_err(transport)?;
    let writer = Descriptor::new(writer, stop, libc::O_WRONLY).map_err(transport)?;
    let session =
        Session::open(handle, reader, writer).map_err(|e| OpenFailure(Reason::Transport, e))?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let ending: Ending = Box::new(move || drop(cancel));
    sessions().insert(id, (Arc::new(session), Some(ending), None));
    Ok(id)
}

/// 64 hexadecimal digits as the 32 bytes of a key's seed.
#[cfg(feature = "ssh")]
fn seed(hex: &str) -> Result<[u8; 32], String> {
    let bad = || "the seed is not 64 hexadecimal digits".to_string();
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(bad());
    }
    let mut seed = [0; 32];
    for (byte, pair) in seed.iter_mut().zip(hex.as_bytes().chunks(2)) {
        let pair = std::str::from_utf8(pair).map_err(|_| bad())?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| bad())?;
    }
    Ok(seed)
}

/// The route in a request's `"ssh"`.
#[cfg(feature = "ssh")]
fn route(ssh: &Value) -> Result<kajo_client_ssh::Route, String> {
    let text = |name: &str| {
        ssh[name]
            .as_str()
            .map(String::from)
            .ok_or_else(|| format!("the ssh route needs {name}"))
    };
    Ok(kajo_client_ssh::Route {
        address: text("address")?,
        user: text("user")?,
        key: match (ssh["key_file"].as_str(), ssh["key_seed"].as_str()) {
            (Some(file), None) => kajo_client_ssh::Key::File(file.into()),
            (None, Some(hex)) => kajo_client_ssh::Key::Seed(seed(hex)?),
            _ => return Err("the ssh route needs key_file or key_seed, not both".into()),
        },
        host_key: text("host_key")?,
        command: text("command")?,
    })
}

/// The host's own list of its terminals and of all work that is open there. A host whose
/// Kajo does not know that question yet is asked for its terminals alone.
#[cfg(feature = "ssh")]
fn terminals(route: &kajo_client_ssh::Route) -> Result<Value, String> {
    match request(route, br#"["work"]"#) {
        Err(why) if why.contains("expected create, list") => request(route, br#"["list"]"#),
        answer => answer,
    }
}

/// Why the relay ended, in words for the person, and whether trying again can help.
#[cfg(feature = "ssh")]
fn explain(why: kajo_client_ssh::Why) -> (Reason, String) {
    use kajo_client_ssh::Why;
    match why {
        Why::CannotRun(said) => (
            Reason::Configuration,
            format!("Kajo is not installed there, or its helper cannot run: {said}"),
        ),
        Why::Failed(said) => (
            Reason::Transport,
            format!("Kajo's helper there ended: {said}"),
        ),
    }
}

/// One request to the relay over `route`, one answer, and the connection ends.
#[cfg(feature = "ssh")]
fn request(route: &kajo_client_ssh::Route, question: &[u8]) -> Result<Value, String> {
    use kajo_client_core::protocol::{ACK, CAPS, ERR, frame, read_max};
    use std::io::Write;
    // SAFETY: signal() with a valid signal number and SIG_IGN.
    unsafe { signal(SIGPIPE, SIG_IGN) };
    let mut connection = kajo_client_ssh::connect(route, Duration::from_secs(10))?;
    let hang_up = connection.hang_up.clone();
    // A relay that stays silent is hung up on, which ends the read below.
    let (answered, waiting) = std::sync::mpsc::channel::<()>();
    let late = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (gave_up, cut) = (late.clone(), hang_up.clone());
    std::thread::spawn(move || {
        if waiting.recv_timeout(LIST_WAIT) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            gave_up.store(true, std::sync::atomic::Ordering::SeqCst);
            cut.hang_up();
        }
    });
    let asked = connection
        .input
        .write_all(&frame(CAPS, 0, question))
        .map_err(|e| format!("could not ask the host: {e}"))
        .and_then(|()| {
            read_max(&mut connection.output, LIST_MAX).map_err(|e| {
                let why = connection.ending.why().map(|why| explain(why).1);
                why.unwrap_or_else(|| format!("the host's answer could not be read: {e}"))
            })
        });
    drop(answered);
    hang_up.hang_up();
    if asked.is_err() && late.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("the host did not answer in time".into());
    }
    match asked? {
        (ACK, _, body) => {
            serde_json::from_slice(&body).map_err(|e| format!("the host's list is not JSON: {e}"))
        }
        (ERR, _, why) => Err(format!(
            "the host refused: {}",
            String::from_utf8_lossy(&why)
                .chars()
                .filter(|c| !c.is_control())
                .take(256)
                .collect::<String>()
        )),
        _ => Err("the host answered something else than its list".into()),
    }
}
/// How long a connected relay may take to answer with its list.
#[cfg(feature = "ssh")]
const LIST_WAIT: Duration = Duration::from_secs(5);
/// The most a host's list of its work and terminals may take. The host sends at most 100
/// pieces of work and as many warnings, each with a reason or a folder of up to 4 KiB.
#[cfg(feature = "ssh")]
const LIST_MAX: usize = 1024 * 1024;

/// What an app asks before it has a route: see include/kajo_client.h.
#[cfg(feature = "ssh")]
fn ask(r: &Value) -> Result<Value, String> {
    let text = |name: &str| {
        r[name]
            .as_str()
            .ok_or_else(|| format!("the question needs {name}"))
    };
    match r["ask"].as_str() {
        Some("public-key") => Ok(json!({
            "public_key": kajo_client_ssh::public_line(&seed(text("key_seed")?)?),
        })),
        Some("host-key") => {
            let key = kajo_client_ssh::host_key(text("address")?, Duration::from_secs(10))?;
            Ok(json!({"host_key": key.line, "fingerprint": key.fingerprint}))
        }
        Some("terminals") => Ok(json!({"list": terminals(&route(&r["ssh"])?)?})),
        Some("address") => Ok(json!({"address": kajo_client_ssh::address(text("typed")?)?})),
        _ => Err("ask for address, public-key, host-key or terminals".into()),
    }
}
#[cfg(not(feature = "ssh"))]
fn ask(_: &Value) -> Result<Value, String> {
    Err("this build has no ssh route".into())
}

/// Answers a question about SSH keys. See include/kajo_client.h.
///
/// # Safety
/// `request` is null or a NUL-terminated string that stays valid during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kajo_client_ssh(request: *const c_char) -> *mut c_char {
    // SAFETY: the caller's promise, passed on.
    answer(match unsafe { read(request) }.and_then(|r| ask(&r)) {
        Ok(v) => v,
        Err(why) => json!({"error": why}),
    })
}

/// `{"handle", "ssh": {"address", "user", "key_file" | "key_seed", "host_key",
/// "command"}}`: the binding reaches the host itself, over SSH in its own process, and
/// runs the relay there (docs/platform-boundary.md, decision 2).
#[cfg(feature = "ssh")]
fn open_ssh(r: &Value) -> Result<u64, OpenFailure> {
    let handle = r["handle"].as_str().ok_or("the request needs a handle")?;
    // Before connecting: a handle that cannot be attached ends here, not after SSH.
    session::attachment(handle)?;
    let route = route(&r["ssh"])?;
    // SAFETY: signal() with a valid signal number and SIG_IGN.
    unsafe { signal(SIGPIPE, SIG_IGN) };
    let connection =
        kajo_client_ssh::connect_classified(&route, Duration::from_secs(10)).map_err(|error| {
            use kajo_client_ssh::ConnectError;
            let reason = match &error {
                ConnectError::HostIdentity => Reason::Identity,
                ConnectError::Authorization => Reason::Authorization,
                ConnectError::Configuration(_) => Reason::Configuration,
                ConnectError::Transport(_) => Reason::Transport,
            };
            OpenFailure(reason, error.message())
        })?;
    let hang_up = connection.hang_up.clone();
    let ending = connection.ending;
    let ended = move || ending.why().map(explain);
    let session = Session::open_over(handle, connection.output, connection.input, ended)
        .map_err(|e| OpenFailure(Reason::Transport, e))
        .inspect_err(|_| hang_up.hang_up())?;
    let doubted = hang_up.clone();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    sessions().insert(
        id,
        (
            Arc::new(session),
            Some(Box::new(move || hang_up.hang_up())),
            Some(Box::new(move || doubted.check())),
        ),
    );
    Ok(id)
}
#[cfg(not(feature = "ssh"))]
fn open_ssh(_: &Value) -> Result<u64, OpenFailure> {
    Err("this build has no ssh route".into())
}

/// `{"act": "control" | "release" | "submit" | "key", ...}` for an open session.
///
/// # Safety
/// `intent` is null or a NUL-terminated string that stays valid during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kajo_client_act(session: u64, intent: *const c_char) -> *mut c_char {
    // SAFETY: as documented above.
    let outcome = find(session).and_then(|s| {
        let intent = unsafe { read(intent) }?;
        if intent["act"] == "capabilities" {
            return Ok(s.capabilities());
        }
        s.act(&intent)?;
        Ok(json!({"ok": true}))
    });
    answer(match outcome {
        Ok(value) => value,
        Err(why) => json!({"error": why}),
    })
}

/// The session's next event, waiting up to `timeout_ms`.
#[unsafe(no_mangle)]
pub extern "C" fn kajo_client_next(session: u64, timeout_ms: u32) -> *mut c_char {
    next_event(session, timeout_ms, session::Lines::Objects)
}

/// Same queue and ownership as kajo_client_next, with flat screen rows.
#[unsafe(no_mangle)]
pub extern "C" fn kajo_client_next_compact(session: u64, timeout_ms: u32) -> *mut c_char {
    next_event(session, timeout_ms, session::Lines::Compact)
}

/// As compact, with changed rows relative to the caller's last accepted frame.
#[unsafe(no_mangle)]
pub extern "C" fn kajo_client_next_changes(
    session: u64,
    timeout_ms: u32,
    base: u64,
) -> *mut c_char {
    next_event(session, timeout_ms, session::Lines::Changes(base))
}

fn next_event(session: u64, timeout_ms: u32, lines: session::Lines) -> *mut c_char {
    answer(match find(session) {
        Ok(s) => s.next_with(Duration::from_millis(timeout_ms.into()), lines),
        Err(why) => json!({"error": why}),
    })
}

/// For when the app doubts the connection. See include/kajo_client.h.
#[unsafe(no_mangle)]
pub extern "C" fn kajo_client_check(session: u64) {
    // Only sets a mark for the route's own thread, so the lock is held for a moment.
    if let Some((_, _, Some(check))) = sessions().get(&session) {
        check();
    }
}

/// Interrupt transport, preserving pending events until the reader closes.
#[unsafe(no_mangle)]
pub extern "C" fn kajo_client_cancel(session: u64) {
    let route = sessions()
        .get_mut(&session)
        .map(|(s, ending, _)| (s.clone(), ending.take()));
    if let Some((s, ending)) = route {
        if let Some(end) = ending {
            end();
        }
        s.close();
    }
}

/// Ends the session and forgets it. Never waits on the relay.
/// Closing an unknown session does nothing.
#[unsafe(no_mangle)]
pub extern "C" fn kajo_client_close(session: u64) {
    let Some((s, ending, _)) = sessions().remove(&session) else {
        return;
    };
    // First the route, so a write stuck on it fails now and the reader sees the end.
    if let Some(end) = ending {
        end();
    }
    s.close();
}

/// Frees an answer from this library.
///
/// # Safety
/// `answer` is null or a pointer this library returned and has not been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kajo_client_free(answer: *mut c_char) {
    if !answer.is_null() {
        // SAFETY: as documented above; it came from CString::into_raw.
        drop(unsafe { CString::from_raw(answer) });
    }
}

unsafe fn read(p: *const c_char) -> Result<Value, String> {
    if p.is_null() {
        return Err("no request".into());
    }
    // SAFETY: the caller's promise: NUL-terminated and valid for this call.
    let s = unsafe { CStr::from_ptr(p) }
        .to_str()
        .map_err(|_| "the request is not UTF-8")?;
    serde_json::from_str(s).map_err(|e| format!("the request is not JSON: {e}"))
}

fn fd(v: &Value) -> Result<c_int, String> {
    v.as_i64()
        .and_then(|n| c_int::try_from(n).ok())
        .filter(|n| *n >= 0)
        .ok_or_else(|| "the request needs read_fd and write_fd".into())
}

fn find(session: u64) -> Result<Arc<Session>, String> {
    sessions()
        .get(&session)
        .map(|(s, ..)| s.clone())
        .ok_or_else(|| "no such session".into())
}

fn sessions() -> std::sync::MutexGuard<'static, Open> {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// JSON never contains a NUL byte (it escapes control characters), so this cannot fail.
fn answer(v: Value) -> *mut c_char {
    CString::new(v.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests;
