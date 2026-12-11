//! Many operations on one byte stream: the "one stream per terminal" architecture, and
//! the only option on transports that offer a single stream (SSH stdio, TCP).
//!
//! Frame: channel u32 LE, type u8, length u32 LE, payload (at most 64 KiB).
//! There is deliberately no per-channel flow control: a full channel queue stops the
//! reader, and so every other channel on the stream. That head-of-line blocking is the
//! property the stream-architecture experiment measures.
use crate::{
    bad,
    knp::{self, Kind},
    link::{Link, Reader, RecvHalf, SendHalf, Stream},
};
use std::{
    collections::HashMap,
    io::{self, Read},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::Duration,
};

pub const OPEN: u8 = 0;
pub const DATA: u8 = 1;
pub const FIN: u8 = 2;
pub const RESET: u8 = 3;
pub const CHUNK: usize = 64 * 1024;
/// Frames queued per channel before the whole stream waits.
pub const QUEUE: usize = 16;

pub fn encode(chan: u32, typ: u8, p: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(9 + p.len());
    f.extend(chan.to_le_bytes());
    f.push(typ);
    f.extend((p.len() as u32).to_le_bytes());
    f.extend(p);
    f
}
pub fn head(h: &[u8; 9]) -> io::Result<(u32, u8, usize)> {
    let n = u32::from_le_bytes(h[5..9].try_into().unwrap()) as usize;
    if n > CHUNK {
        return Err(bad("mux frame over limit"));
    }
    Ok((u32::from_le_bytes(h[..4].try_into().unwrap()), h[4], n))
}

type Channels = Arc<Mutex<HashMap<u32, SyncSender<Option<Vec<u8>>>>>>;
pub struct MuxLink {
    tx: Arc<Mutex<Box<dyn SendHalf>>>,
    channels: Channels,
    next: AtomicU32,
    label: &'static str,
    dead: Arc<AtomicBool>,
}
impl MuxLink {
    /// Takes over one already-open stream. `label` names the carrier in results.
    pub fn over(stream: Stream, label: &'static str) -> Self {
        let channels: Channels = Arc::default();
        let map = channels.clone();
        let dead = Arc::new(AtomicBool::new(false));
        let gone = dead.clone();
        let mut rx = stream.rx;
        thread::spawn(move || {
            let mut r = Reader(rx.as_mut());
            loop {
                let mut h = [0; 9];
                if r.read_exact(&mut h).is_err() {
                    break;
                }
                let Ok((chan, typ, n)) = head(&h) else { break };
                let mut p = vec![0; n];
                if r.read_exact(&mut p).is_err() {
                    break;
                }
                let tx = map.lock().unwrap().get(&chan).cloned();
                match (typ, tx) {
                    // Blocking send: a slow consumer stalls every channel.
                    (DATA, Some(tx)) => {
                        let _ = tx.send(Some(p));
                    }
                    (FIN | RESET, Some(tx)) => {
                        let _ = tx.send(None);
                        map.lock().unwrap().remove(&chan);
                    }
                    _ => {}
                }
            }
            // Carrier gone: end every channel.
            gone.store(true, Ordering::Release);
            for (_, tx) in map.lock().unwrap().drain() {
                let _ = tx.try_send(None);
            }
        });
        Self {
            tx: Arc::new(Mutex::new(stream.tx)),
            channels,
            next: AtomicU32::new(1),
            label,
            dead,
        }
    }
}
impl Link for MuxLink {
    fn open(&self, terminal: &str, kind: Kind) -> io::Result<Stream> {
        if kind == Kind::Mux {
            return Err(bad("nested mux"));
        }
        if self.dead.load(Ordering::Acquire) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let chan = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        self.channels.lock().unwrap().insert(chan, tx);
        let pre = knp::preamble(kind, terminal)?;
        self.tx.lock().unwrap().send(&encode(chan, OPEN, &pre))?;
        Ok(Stream {
            rx: Box::new(ChanRx {
                rx,
                buf: Vec::new(),
                at: 0,
                done: false,
                timeout: None,
            }),
            tx: Box::new(ChanTx {
                chan,
                tx: self.tx.clone(),
            }),
        })
    }
    fn name(&self) -> &'static str {
        self.label
    }
}
struct ChanRx {
    rx: Receiver<Option<Vec<u8>>>,
    buf: Vec<u8>,
    at: usize,
    done: bool,
    timeout: Option<Duration>,
}
impl RecvHalf for ChanRx {
    fn recv(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.at == self.buf.len() {
            if self.done {
                return Ok(0);
            }
            let next = match self.timeout {
                Some(t) => self.rx.recv_timeout(t),
                None => self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match next {
                Ok(Some(p)) => {
                    self.buf = p;
                    self.at = 0
                }
                Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                    self.done = true;
                    return Ok(0);
                }
                Err(RecvTimeoutError::Timeout) => return Err(io::ErrorKind::TimedOut.into()),
            }
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
    fn set_timeout(&mut self, t: Option<Duration>) {
        self.timeout = t
    }
}
struct ChanTx {
    chan: u32,
    tx: Arc<Mutex<Box<dyn SendHalf>>>,
}
impl SendHalf for ChanTx {
    fn send(&mut self, b: &[u8]) -> io::Result<()> {
        for c in b.chunks(CHUNK) {
            self.tx.lock().unwrap().send(&encode(self.chan, DATA, c))?
        }
        Ok(())
    }
    fn finish(&mut self) -> io::Result<()> {
        self.tx.lock().unwrap().send(&encode(self.chan, FIN, &[]))
    }
}
impl Drop for ChanTx {
    fn drop(&mut self) {
        // Tells the gateway to drop its side (a viewer going away must free its slot).
        let _ = self.tx.lock().unwrap().send(&encode(self.chan, RESET, &[]));
    }
}

/// One multiplexed stream per terminal over a transport that could have given each
/// operation its own stream: the architecture under comparison, not a necessity.
pub struct PerTerminal {
    pub inner: Arc<dyn Link>,
    streams: Mutex<HashMap<String, Arc<MuxLink>>>,
}
impl PerTerminal {
    pub fn new(inner: Arc<dyn Link>) -> Self {
        Self {
            inner,
            streams: Mutex::default(),
        }
    }
}
impl Link for PerTerminal {
    fn open(&self, terminal: &str, kind: Kind) -> io::Result<Stream> {
        let mut map = self.streams.lock().unwrap();
        if map
            .get(terminal)
            .is_none_or(|m| m.dead.load(Ordering::Acquire))
        {
            let carrier = self.inner.open("", Kind::Mux)?;
            map.insert(terminal.into(), Arc::new(MuxLink::over(carrier, "mux")));
        }
        map[terminal].open(terminal, kind)
    }
    fn name(&self) -> &'static str {
        "one-stream"
    }
    fn status(&self) -> String {
        self.inner.status()
    }
    fn sever(&self) {
        self.streams.lock().unwrap().clear();
        self.inner.sever()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    #[test]
    fn a_frame_head_round_trips_and_an_oversized_frame_is_refused() {
        let f = encode(7, DATA, b"abc");
        assert_eq!(head(f[..9].try_into().unwrap()).unwrap(), (7, DATA, 3));
        let mut big = f.clone();
        big[5..9].copy_from_slice(&(CHUNK as u32 + 1).to_le_bytes());
        assert!(head(big[..9].try_into().unwrap()).is_err());
    }
    #[test]
    fn two_channels_on_one_stream_each_get_only_their_own_bytes() {
        let (near, far) = UnixStream::pair().unwrap();
        let link = MuxLink::over(
            Stream {
                rx: Box::new(near.try_clone().unwrap()),
                tx: Box::new(near),
            },
            "test",
        );
        let mut a = link.open("t1", Kind::Op).unwrap();
        let mut b = link.open("t2", Kind::Op).unwrap();
        // The far end answers channel 2 first, then channel 1, then ends both.
        use std::io::Write;
        let mut far = far;
        for (chan, text) in [(2u32, &b"second"[..]), (1, b"first")] {
            far.write_all(&encode(chan, DATA, text)).unwrap();
            far.write_all(&encode(chan, FIN, &[])).unwrap();
        }
        let mut got = String::new();
        a.read_to_string(&mut got).unwrap();
        assert_eq!(got, "first");
        got.clear();
        b.read_to_string(&mut got).unwrap();
        assert_eq!(got, "second");
        // Once the carrier is gone, opening fails instead of hanging.
        drop(far);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(link.open("t1", Kind::Op).is_err());
    }
}
