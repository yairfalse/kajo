//! The narrow binding a native app uses to show a persistent terminal and send to it
//! (docs/platform-boundary.md; the C declarations are in include/kajo_client.h). Five
//! functions, open, act, next, close and free, take and return JSON. Every answer is an
//! owned string the app frees with `kajo_client_free`: the app never holds a file
//! descriptor of ours, a pointer into our state, or a callback. Not a frozen ABI.
//!
//! All `unsafe` is here: reading the app's strings, taking its descriptors, and
//! ignoring SIGPIPE. The client core itself forbids it.

mod session;

use serde_json::{Value, json};
pub use session::Session;
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char, c_int},
    fs::File,
    io::Read,
    os::fd::{AsRawFd, FromRawFd},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

/// Each open session, with the descriptor it reads from: kept open here until the
/// session is closed, so shutting it down then can never reach a reused descriptor.
type Open = BTreeMap<u64, (Arc<Session>, Arc<File>)>;
static SESSIONS: Mutex<Open> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

unsafe extern "C" {
    fn signal(signum: c_int, handler: usize) -> usize;
    fn shutdown(fd: c_int, how: c_int) -> c_int;
}
/// SIGPIPE, SIG_IGN and SHUT_RDWR, the same on macOS, iOS and Linux.
const SIGPIPE: c_int = 13;
const SIG_IGN: usize = 1;
const SHUT_RDWR: c_int = 2;

/// The read side, shared between the session's reader and the table above.
struct Reading(Arc<File>);
impl Read for Reading {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(buf)
    }
}

/// Attaches, observing, to a hosted terminal. See include/kajo_client.h.
///
/// # Safety
/// `request` is null or a NUL-terminated string that stays valid during the call. The
/// descriptors it names are handed over: the session closes them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kajo_client_open(request: *const c_char) -> *mut c_char {
    // SAFETY: as documented above.
    answer(match unsafe { open(request) } {
        Ok(id) => json!({"session": id}),
        Err(why) => json!({"error": why}),
    })
}

unsafe fn open(request: *const c_char) -> Result<u64, String> {
    // SAFETY: the caller's promise, passed on.
    let r = unsafe { read(request) }?;
    let handle = r["handle"].as_str().ok_or("the request needs a handle")?;
    let (rfd, wfd) = (fd(&r["read_fd"])?, fd(&r["write_fd"])?);
    // A relay that vanished must be an error on write, not a signal that ends the app.
    // SAFETY: signal() with a valid signal number and SIG_IGN.
    unsafe { signal(SIGPIPE, SIG_IGN) };
    // SAFETY: the caller hands these descriptors over; nothing else closes them now.
    let reader = Arc::new(unsafe { File::from_raw_fd(rfd) });
    let writer = if wfd == rfd {
        reader.try_clone().map_err(|e| e.to_string())?
    } else {
        // SAFETY: as above.
        unsafe { File::from_raw_fd(wfd) }
    };
    let session = Session::open(handle, Reading(reader.clone()), writer)?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    sessions().insert(id, (Arc::new(session), reader));
    Ok(id)
}

/// `{"act": "control" | "release" | "submit", ...}` for an open session.
///
/// # Safety
/// `intent` is null or a NUL-terminated string that stays valid during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kajo_client_act(session: u64, intent: *const c_char) -> *mut c_char {
    // SAFETY: as documented above.
    let outcome = find(session).and_then(|s| s.act(&unsafe { read(intent) }?));
    answer(match outcome {
        Ok(()) => json!({"ok": true}),
        Err(why) => json!({"error": why}),
    })
}

/// The session's next event, waiting up to `timeout_ms`.
#[unsafe(no_mangle)]
pub extern "C" fn kajo_client_next(session: u64, timeout_ms: u32) -> *mut c_char {
    answer(match find(session) {
        Ok(s) => s.next(Duration::from_millis(timeout_ms.into())),
        Err(why) => json!({"error": why}),
    })
}

/// Ends the session and forgets it. Closing an unknown session does nothing.
#[unsafe(no_mangle)]
pub extern "C" fn kajo_client_close(session: u64) {
    let Some((s, reading)) = sessions().remove(&session) else {
        return;
    };
    s.close();
    // One socket for both directions stays open while the reader holds its copy, and
    // the reader waits on it: shut it down so both ends see the end. On a pipe this
    // fails harmlessly; closing the write side above already ends the relay.
    // SAFETY: `reading` keeps the descriptor open until this returns.
    unsafe { shutdown(reading.as_raw_fd(), SHUT_RDWR) };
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
        .map(|(s, _)| s.clone())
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
