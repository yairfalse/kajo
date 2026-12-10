//! The application operations. Written once against `Link`; identical on every transport.
use crate::{
    bad,
    knp::{self, Kind, Req},
    link::{Link, Stream},
};
use std::{io, time::Duration};

pub const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Terminal<'a> {
    pub link: &'a dyn Link,
    pub name: &'a str,
    pub inc: [u8; 16],
}
fn start(link: &dyn Link, name: &str, r: &Req) -> io::Result<Stream> {
    let mut s = link.open(name, Kind::Op)?;
    s.tx.send(&r.encode()?)?;
    s.rx.set_timeout(Some(TIMEOUT));
    Ok(s)
}
pub fn call(link: &dyn Link, name: &str, r: &Req) -> io::Result<(u64, Vec<u8>)> {
    let mut s = start(link, name, r)?;
    match knp::read_frame(&mut s)? {
        (knp::ACK, seq, p) => Ok((seq, p)),
        (knp::ERR, _, p) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            String::from_utf8_lossy(&p).into_owned(),
        )),
        _ => Err(bad("unexpected response")),
    }
}
/// Discovery only: a name is not proof of continuity. Callers pin the answer.
pub fn identify(link: &dyn Link, name: &str) -> io::Result<[u8; 16]> {
    let r = Req {
        op: knp::ID,
        inc: [0; 16],
        key: [0; 32],
        data: vec![],
    };
    crate::unhex(&String::from_utf8_lossy(&call(link, name, &r)?.1))
}
impl<'a> Terminal<'a> {
    pub fn discover(link: &'a dyn Link, name: &'a str) -> io::Result<Self> {
        Ok(Self {
            link,
            name,
            inc: identify(link, name)?,
        })
    }
    fn req(&self, op: u8, key: [u8; 32], data: Vec<u8>) -> Req {
        Req {
            op,
            inc: self.inc,
            key,
            data,
        }
    }
    pub fn inspect(&self) -> io::Result<String> {
        let (_, p) = call(
            self.link,
            self.name,
            &self.req(knp::INSPECT, [0; 32], vec![]),
        )?;
        Ok(String::from_utf8_lossy(&p).into_owned())
    }
    /// A local link presents the owner capability; a remote one presents nothing and
    /// its gateway decides from the device's grants.
    pub fn acquire(&self, ms: u32) -> io::Result<[u8; 32]> {
        let key = self.link.owner_key(self.name)?;
        let r = self.req(knp::ACQUIRE, key, ms.to_le_bytes().to_vec());
        call(self.link, self.name, &r)?
            .1
            .try_into()
            .map_err(|_| bad("lease response"))
    }
    pub fn release(&self, lease: [u8; 32]) -> io::Result<()> {
        call(self.link, self.name, &self.req(knp::RELEASE, lease, vec![])).map(drop)
    }
    /// Returns the host sequence at admission. Admission is not delivery; never retried.
    pub fn input(&self, lease: [u8; 32], bytes: &[u8]) -> io::Result<u64> {
        Ok(call(
            self.link,
            self.name,
            &self.req(knp::INPUT, lease, bytes.to_vec()),
        )?
        .0)
    }
    pub fn resize(&self, lease: [u8; 32], cols: u16, rows: u16) -> io::Result<u64> {
        let d = [cols.to_le_bytes(), rows.to_le_bytes()].concat();
        Ok(call(self.link, self.name, &self.req(knp::SIZE, lease, d))?.0)
    }
    pub fn stop(&self) -> io::Result<()> {
        let key = self.link.owner_key(self.name)?;
        call(self.link, self.name, &self.req(knp::STOP, key, vec![])).map(drop)
    }
    /// Returns the coverage receipt line and the raw sequenced event bytes.
    pub fn history(&self, from: u64) -> io::Result<(String, Vec<u8>)> {
        let r = self.req(knp::HISTORY, [0; 32], from.to_le_bytes().to_vec());
        let (_, p) = call(self.link, self.name, &r)?;
        let cut = p
            .iter()
            .position(|&b| b == b'\n')
            .ok_or_else(|| bad("history receipt"))?;
        Ok((
            String::from_utf8_lossy(&p[..cut]).into_owned(),
            p[cut + 1..].to_vec(),
        ))
    }
    /// `mode` is `knp::A` (snapshot then VT bytes) or `knp::B` (structured rows).
    pub fn attach(&self, mode: u8, frames: u32) -> io::Result<Attach> {
        let r = self.req(mode, [0; 32], frames.to_le_bytes().to_vec());
        let mut stream = start(self.link, self.name, &r)?;
        let (kind, seq, first) = knp::read_frame(&mut stream)?;
        match kind {
            knp::SNAP | knp::ROWS => Ok(Attach {
                stream,
                seq,
                first,
                bytes: 0,
            }),
            knp::ERR => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                String::from_utf8_lossy(&first).into_owned(),
            )),
            _ => Err(bad("invalid attach response")),
        }
    }
}
/// A live view: full state at `seq`, then every later event in order or an error.
pub struct Attach {
    pub stream: Stream,
    pub seq: u64,
    pub first: Vec<u8>,
    pub bytes: u64,
}
impl Attach {
    /// The next ordered event. A gap is an error: discard the view and attach again.
    pub fn event(&mut self) -> io::Result<(u8, u64, Vec<u8>)> {
        let (k, seq, p) = knp::read_frame(&mut self.stream)?;
        if self.seq.checked_add(1) != Some(seq) {
            return Err(bad("sequence gap; reattach"));
        }
        self.seq = seq;
        self.bytes += p.len() as u64 + 17;
        Ok((k, seq, p))
    }
    pub fn set_timeout(&mut self, t: Option<Duration>) {
        self.stream.rx.set_timeout(t)
    }
}
