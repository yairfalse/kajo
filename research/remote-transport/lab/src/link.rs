//! The seam between the application and a transport: open a byte stream to a terminal.
//! Nothing above this trait knows which transport it runs on.
use crate::{bad, knp::Kind, unhex};
use std::{
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::PathBuf,
    time::Duration,
};

pub trait RecvHalf: Send {
    /// Ok(0) is end of stream.
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn set_timeout(&mut self, t: Option<Duration>);
}
pub trait SendHalf: Send {
    fn send(&mut self, b: &[u8]) -> io::Result<()>;
    /// Half-close: no more bytes from this side.
    fn finish(&mut self) -> io::Result<()>;
}
pub struct Stream {
    pub rx: Box<dyn RecvHalf>,
    pub tx: Box<dyn SendHalf>,
}
impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.rx.recv(buf)
    }
}
pub struct Reader<'a>(pub &'a mut dyn RecvHalf);
impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv(buf)
    }
}

pub trait Link: Send + Sync {
    fn open(&self, terminal: &str, kind: Kind) -> io::Result<Stream>;
    /// The owner capability, where this link is entitled to hold it. A remote link
    /// never is: its gateway decides from the device's grants.
    fn owner_key(&self, _terminal: &str) -> io::Result<[u8; 32]> {
        Ok([0; 32])
    }
    fn name(&self) -> &'static str;
    /// Free-form path description (direct, relayed, address) for the measurement log.
    fn status(&self) -> String {
        String::new()
    }
    /// Drops the transport connection without telling the peer, as a crash would.
    fn sever(&self) {}
}

/// The local path: straight to the owner's private socket. No gateway, no preamble.
pub struct UnixLink {
    pub root: PathBuf,
}
impl Link for UnixLink {
    fn open(&self, terminal: &str, kind: Kind) -> io::Result<Stream> {
        crate::knp::check_name(terminal, kind)?;
        if !matches!(kind, Kind::Op | Kind::Raw) {
            return Err(bad("the local path has no gateway stream kinds"));
        }
        let s = UnixStream::connect(self.root.join(terminal).join("socket"))?;
        Ok(Stream {
            rx: Box::new(s.try_clone()?),
            tx: Box::new(s),
        })
    }
    fn owner_key(&self, terminal: &str) -> io::Result<[u8; 32]> {
        read_owner_key(&self.root.join(terminal).join("writer"))
    }
    fn name(&self) -> &'static str {
        "unix"
    }
}
pub fn read_owner_key(p: &std::path::Path) -> io::Result<[u8; 32]> {
    let m = fs::symlink_metadata(p)?;
    if !m.is_file() || m.mode() & 0o077 != 0 || m.len() != 64 {
        return Err(bad("invalid private writer file"));
    }
    unhex(fs::read_to_string(p)?.trim())
}
impl RecvHalf for UnixStream {
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read(buf)
    }
    fn set_timeout(&mut self, t: Option<Duration>) {
        let _ = self.set_read_timeout(t);
    }
}
impl SendHalf for UnixStream {
    fn send(&mut self, b: &[u8]) -> io::Result<()> {
        self.write_all(b)
    }
    fn finish(&mut self) -> io::Result<()> {
        self.shutdown(Shutdown::Write)
    }
}
