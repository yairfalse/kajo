use crate::{
    paths::check_private_dir, paths::uid, Error, Request, Result, INSPECTION_TIMEOUT, VERSION,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    os::fd::AsRawFd,
    os::unix::{
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

const FRAME_LIMIT: usize = 1024 * 1024;
pub(crate) const FRAME_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a publisher waits for Kajo's reply: the longest inspection, plus
/// time to read the request, show the result and write the reply.
pub const REPLY_TIMEOUT: Duration =
    Duration::from_secs(INSPECTION_TIMEOUT.as_secs() + 2 * FRAME_TIMEOUT.as_secs());
/// Requests Kajo handles at once; further clients wait in the listen backlog.
pub(crate) const WORKERS: usize = 8;

#[derive(Serialize, Deserialize)]
struct Reply {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn peer(stream: &UnixStream) -> Result<()> {
    let fd = stream.as_raw_fd();
    // Both OSes provide kernel-authenticated peer credentials for connected Unix sockets.
    let user = unsafe {
        #[cfg(target_os = "macos")]
        {
            let (mut user, mut group) = (0, 0);
            (libc::getpeereid(fd, &mut user, &mut group) == 0).then_some(user)
        }
        #[cfg(target_os = "linux")]
        {
            let mut credential = std::mem::MaybeUninit::<libc::ucred>::uninit();
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            if libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                credential.as_mut_ptr().cast(),
                &mut len,
            ) == 0
                && len as usize == std::mem::size_of::<libc::ucred>()
            {
                Some(credential.assume_init().uid)
            } else {
                None
            }
        }
    };
    if user == Some(uid()) {
        Ok(())
    } else {
        Err(Error::new(
            "Kajo only accepts connections from the current user.",
        ))
    }
}

const FRAME_LATE: &str = "Kajo protocol frame timed out.";

fn remaining(deadline: Instant, late: &str) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or_else(|| Error::new(late))
}

fn read_frame<T: DeserializeOwned>(
    stream: &UnixStream,
    timeout: Duration,
    late: &str,
) -> Result<T> {
    let deadline = Instant::now() + timeout;
    let mut frame = Vec::new();
    let mut input = BufReader::new(stream);
    loop {
        if input.buffer().is_empty() {
            wait_readable(stream, deadline, late)?;
        }
        let data = match input.fill_buf() {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        if data.is_empty() {
            // Nothing read at all: the other side closed without replying,
            // which is not a framing problem.
            return Err(Error::new(if frame.is_empty() {
                CLOSED
            } else {
                "Incomplete protocol frame."
            }));
        }
        let newline = data.iter().position(|byte| *byte == b'\n');
        let size = newline.unwrap_or(data.len());
        if size > FRAME_LIMIT - frame.len() {
            return Err(Error::new("Protocol frame exceeds its limit."));
        }
        frame.extend_from_slice(&data[..size]);
        if newline.is_some() {
            return Ok(serde_json::from_slice(&frame)?);
        }
        input.consume(size);
    }
}

/// Wait until `stream` has something to read: data, the end of the stream or
/// an error, which the read then reports. Unlike a socket read timeout, a
/// poll also works once the other side has closed: macOS refuses socket
/// options then, although a reply may still be waiting to be read.
fn wait_readable(stream: &UnixStream, deadline: Instant, late: &str) -> Result<()> {
    loop {
        let wait = remaining(deadline, late)?;
        let mut pending = libc::pollfd {
            fd: stream.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // Round a sub-millisecond remainder up, so the last wait does not spin.
        let millis = wait.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int;
        // `pending` names one descriptor that stays open for the call.
        match unsafe { libc::poll(&mut pending, 1, millis) } {
            0 => continue,
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error.into());
                }
            }
            _ => return Ok(()),
        }
    }
}

const CLOSED: &str = "The other side closed the connection.";

/// Once the other side has closed, writes fail; say that instead of passing
/// on the raw error.
fn closed_or(error: io::Error) -> Error {
    match error.raw_os_error() {
        Some(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN) => Error::new(CLOSED),
        _ => error.into(),
    }
}

/// macOS also refuses socket options on a closed connection, with EINVAL.
/// Only a socket option call means "closed" by it; on a write it is a real
/// argument error.
fn option_closed_or(error: io::Error) -> Error {
    match error.raw_os_error() {
        Some(libc::EINVAL) => Error::new(CLOSED),
        _ => closed_or(error),
    }
}

fn write_frame<T: Serialize>(mut stream: &UnixStream, value: &T) -> Result<()> {
    let mut data = serde_json::to_vec(value)?;
    if data.len() > FRAME_LIMIT {
        return Err(Error::new("Protocol frame exceeds its limit."));
    }
    data.push(b'\n');
    let deadline = Instant::now() + FRAME_TIMEOUT;
    let mut data = data.as_slice();
    while !data.is_empty() {
        stream
            .set_write_timeout(Some(remaining(deadline, FRAME_LATE)?))
            .map_err(option_closed_or)?;
        match stream.write(data) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero).into()),
            Ok(size) => data = &data[size..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(closed_or(error)),
        }
    }
    Ok(())
}

pub fn publish(directory: &Path, request: &Request) -> Result<()> {
    check_private_dir(directory)?;
    let stream = UnixStream::connect(directory.join("socket")).map_err(|error| {
        Error::new(format!(
            "Connect to Kajo (is the desktop app running?): {error}"
        ))
    })?;
    peer(&stream)?;
    write_frame(&stream, request)?;
    let late = format!(
        "Kajo did not reply within {} seconds.",
        REPLY_TIMEOUT.as_secs()
    );
    let reply: Reply = read_frame(&stream, REPLY_TIMEOUT, &late)?;
    if reply.version != VERSION {
        return Err(Error::new("Unsupported reply version."));
    }
    match reply.error {
        Some(error) => Err(Error::new(error)),
        None => Ok(()),
    }
}

/// Wait until this user's Kajo listens at `directory`, for a launcher that
/// returns before the app has started.
pub fn wait_until_listening(directory: &Path, timeout: Duration) -> Result<()> {
    check_private_dir(directory)?;
    let socket = directory.join("socket");
    let deadline = Instant::now() + timeout;
    loop {
        let error = match UnixStream::connect(&socket) {
            // Peer credentials show the listener is this user's, not just a file.
            Ok(stream) => return peer(&stream),
            Err(error) => error,
        };
        // Until the app binds, the socket is missing or left from an earlier run.
        let starting = matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
        );
        if !starting || Instant::now() >= deadline {
            return Err(Error::new(format!(
                "Kajo did not start accepting publications at {} within {} seconds: {error}",
                socket.display(),
                timeout.as_secs_f32()
            )));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    _lock: File,
}

impl Server {
    pub fn bind(directory: &Path) -> Result<Self> {
        check_private_dir(directory)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(directory.join("socket.lock"))?;
        let meta = lock.metadata()?;
        if !meta.is_file() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
            return Err(Error::new("Kajo needs an owner-only instance lock."));
        }
        // Keep the lock alive for the actual lifetime of the socket.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(Error::new(
                "Kajo is already running or its instance lock is unavailable.",
            ));
        }
        let path = directory.join("socket");
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_socket() && meta.uid() == uid() => {
                fs::remove_file(&path)?
            }
            Ok(_) => {
                return Err(Error::new(
                    "Unexpected file at Kajo's socket path; leaving it unchanged.",
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let listener = UnixListener::bind(&path)?;
        let server = Self {
            listener,
            path,
            _lock: lock,
        };
        fs::set_permissions(&server.path, fs::Permissions::from_mode(0o600))?;
        // std configures the listener first; tighten its backlog to the protocol's bound.
        if unsafe { libc::listen(server.listener.as_raw_fd(), 4) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(server)
    }

    /// Accept publications until the listening socket breaks. Up to
    /// `WORKERS` requests run at once, so a slow one does not hold up others.
    pub fn serve(&self, perform: impl Fn(Request) -> Result<()> + Sync) -> Result<()> {
        serve_connections(
            || self.listener.accept().map(|(stream, _)| stream),
            thread::sleep,
            perform,
        )
    }
}

const FIRST_PAUSE: Duration = Duration::from_millis(10);
const LONGEST_PAUSE: Duration = Duration::from_secs(1);

/// Whether a failed `accept` leaves the listener usable.
fn listener_survives(error: &io::Error) -> bool {
    // Only a broken listening socket is permanent. Descriptor, buffer or
    // memory exhaustion and aborted connections clear without a restart.
    !matches!(
        error.raw_os_error(),
        Some(libc::EBADF | libc::EINVAL | libc::ENOTSOCK | libc::EOPNOTSUPP | libc::EFAULT)
    )
}

struct Workers {
    free: Mutex<usize>,
    freed: Condvar,
}

/// A claim on one worker, released when its request is done.
struct Worker<'a>(&'a Workers);

impl Workers {
    fn claim(&self) -> Worker<'_> {
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        while *free == 0 {
            free = self
                .freed
                .wait(free)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *free -= 1;
        Worker(self)
    }
}

impl Drop for Worker<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.0.freed.notify_one();
    }
}

pub(crate) fn serve_connections(
    mut accept: impl FnMut() -> io::Result<UnixStream>,
    mut pause: impl FnMut(Duration),
    perform: impl Fn(Request) -> Result<()> + Sync,
) -> Result<()> {
    let workers = Workers {
        free: Mutex::new(WORKERS),
        freed: Condvar::new(),
    };
    let perform = &perform;
    thread::scope(|scope| {
        let mut delay = FIRST_PAUSE;
        loop {
            // Accept only with a worker free, so excess clients wait in the backlog.
            let worker = workers.claim();
            let error = match accept() {
                Ok(stream) => {
                    delay = FIRST_PAUSE;
                    let spawned = thread::Builder::new()
                        .name("kajo-publication".into())
                        .spawn_scoped(scope, move || {
                            let _worker = worker;
                            // A panicking request must not take the listener down with it.
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                handle(stream, perform)
                            }));
                        });
                    match spawned {
                        Ok(_) => continue,
                        // Thread exhaustion clears like descriptor exhaustion.
                        Err(error) => error,
                    }
                }
                Err(error) => error,
            };
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if !listener_survives(&error) {
                return Err(Error::new(format!(
                    "Kajo stopped accepting publications: {error}. Restart Kajo to publish again."
                )));
            }
            // Clients still waiting in the backlog are accepted after the pause.
            pause(delay);
            delay = (delay * 2).min(LONGEST_PAUSE);
        }
    })
}

/// Raise the soft open-file limit for a long-running app process.
///
/// GUI sessions often start at 256 descriptors, and every terminal pane holds
/// some. Returns the soft limit in effect afterwards.
pub fn raise_open_file_limit() -> io::Result<libc::rlim_t> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // getrlimit and setrlimit only read or write the struct passed here.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if let Some(target) = open_file_target(limit.rlim_cur, limit.rlim_max) {
        let raised = libc::rlimit {
            rlim_cur: target,
            rlim_max: limit.rlim_max,
        };
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raised) } != 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(target);
    }
    Ok(limit.rlim_cur)
}

/// The soft limit to request, if raising `soft` toward `hard` helps.
pub(crate) fn open_file_target(soft: libc::rlim_t, hard: libc::rlim_t) -> Option<libc::rlim_t> {
    const WANTED: libc::rlim_t = 4096;
    let target = WANTED.min(hard);
    (target > soft).then_some(target)
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn handle(stream: UnixStream, perform: impl FnOnce(Request) -> Result<()>) -> Result<()> {
    peer(&stream)?;
    let error = read_frame(&stream, FRAME_TIMEOUT, FRAME_LATE)
        .and_then(perform)
        .err()
        .map(|error| error.to_string().chars().take(4096).collect());
    write_frame(
        &stream,
        &Reply {
            version: VERSION,
            error,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_is_read_after_the_other_side_has_already_closed() {
        // A fast server can answer and close before the publisher starts to
        // read. macOS refuses socket options on such a socket, although the
        // reply is waiting in it, so reading must not depend on one.
        let (reader, writer) = UnixStream::pair().unwrap();
        write_frame(
            &writer,
            &Reply {
                version: VERSION,
                error: Some("handled".into()),
            },
        )
        .unwrap();
        drop(writer);
        let reply: Reply = read_frame(&reader, REPLY_TIMEOUT, "late").unwrap();
        assert_eq!(reply.version, VERSION);
        assert_eq!(reply.error.as_deref(), Some("handled"));
    }

    #[test]
    fn reading_gives_up_at_its_deadline_and_reports_an_early_close() {
        let (reader, writer) = UnixStream::pair().unwrap();
        let started = Instant::now();
        let Err(error) = read_frame::<Reply>(&reader, Duration::from_millis(80), "late") else {
            panic!("a read with nothing to read returned a reply");
        };
        assert_eq!(error.to_string(), "late");
        assert!(started.elapsed() >= Duration::from_millis(80));
        assert!(started.elapsed() < Duration::from_secs(2));

        (&writer).write_all(b"{\"version\":").unwrap();
        drop(writer);
        let Err(error) = read_frame::<Reply>(&reader, REPLY_TIMEOUT, "late") else {
            panic!("half a frame was read as a reply");
        };
        assert_eq!(error.to_string(), "Incomplete protocol frame.");
    }

    #[test]
    fn a_close_before_any_reply_says_the_other_side_closed() {
        let (reader, writer) = UnixStream::pair().unwrap();
        drop(writer);
        let Err(error) = read_frame::<Reply>(&reader, REPLY_TIMEOUT, "late") else {
            panic!("an empty stream was read as a reply");
        };
        assert_eq!(error.to_string(), CLOSED);
    }

    #[test]
    fn writing_to_a_closed_connection_says_so() {
        let (writer, reader) = UnixStream::pair().unwrap();
        drop(reader);
        let error = write_frame(
            &writer,
            &Reply {
                version: VERSION,
                error: None,
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "The other side closed the connection.");
    }
}
