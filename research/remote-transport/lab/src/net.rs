//! The host-side gateway and the glue that lets the synchronous client use an async
//! transport. Only this module and its two siblings need a runtime.
//!
//! The gateway is the authorization point. A transport proves *which device* is
//! talking; the grants file says what that device may do; the owner capability never
//! leaves the host. A device without `control` cannot obtain a lease however well its
//! connection is authenticated.
use crate::{
    bad,
    knp::{self, Kind, Req},
    link::{RecvHalf, SendHalf, read_owner_key},
    mux,
};
use std::{
    collections::HashMap,
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::UnixStream,
    runtime::Handle,
    sync::mpsc,
};

pub struct Ctx {
    pub root: PathBuf,
    /// Give control replies and live state precedence over history and bulk.
    pub prioritize: bool,
}
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Grants {
    pub observe: bool,
    pub control: bool,
    pub stop: bool,
}
impl Grants {
    pub fn none(self) -> bool {
        self == Self::default()
    }
}
/// `ROOT/grants`: one `DEVICE word,word` per line. Read on every stream, so removing a
/// line revokes the device for its next operation; transports also poll it to cut
/// connections that are already open.
pub fn grants(root: &Path, device: &str) -> Grants {
    let mut g = Grants::default();
    let Ok(text) = std::fs::read_to_string(root.join("grants")) else {
        return g;
    };
    for line in text.lines() {
        let mut w = line.split_whitespace();
        if w.next() != Some(device) {
            continue;
        }
        for word in w.next().unwrap_or("").split(',') {
            match word {
                "observe" => g.observe = true,
                "control" => g.control = true,
                "stop" => g.stop = true,
                _ => {}
            }
        }
    }
    g
}
#[derive(PartialEq)]
enum Need {
    Observe,
    Control,
    Stop,
}
fn need(op: u8) -> Option<Need> {
    Some(match op {
        knp::ID | knp::INSPECT | knp::A | knp::B | knp::HISTORY => Need::Observe,
        knp::ACQUIRE | knp::INPUT | knp::SIZE | knp::INTERRUPT | knp::RELEASE => Need::Control,
        knp::STOP => Need::Stop,
        _ => return None,
    })
}

/// Where gateway output goes: a QUIC stream, a mux channel or stdout.
pub trait Sink: Send + 'static {
    fn put(&mut self, b: &[u8]) -> impl Future<Output = io::Result<()>> + Send;
    fn end(&mut self) -> impl Future<Output = io::Result<()>> + Send;
    fn prio(&self, _p: i32) {}
}

async fn refuse(sink: &mut impl Sink, why: &str) -> io::Result<()> {
    sink.put(&knp::frame(knp::ERR, 0, why.as_bytes())).await?;
    sink.end().await
}
async fn read_preamble(r: &mut (impl AsyncRead + Unpin)) -> io::Result<(Kind, String)> {
    let mut h = [0; 5];
    r.read_exact(&mut h).await?;
    if &h[..3] != b"KT1" || h[4] > 32 {
        return Err(bad("preamble"));
    }
    let kind = knp::parse_kind(h[3])?;
    let mut name = vec![0; h[4] as usize];
    r.read_exact(&mut name).await?;
    let name = String::from_utf8(name).map_err(|_| bad("terminal name"))?;
    knp::check_name(&name, kind)?;
    Ok((kind, name))
}
/// Serves one transport stream from `device`.
pub async fn serve_stream(
    ctx: Arc<Ctx>,
    device: Arc<str>,
    mut recv: impl AsyncRead + Unpin + Send + 'static,
    sink: impl Sink,
) -> io::Result<()> {
    let (kind, name) = read_preamble(&mut recv).await?;
    if kind == Kind::Mux {
        serve_mux(ctx, device, recv, sink).await
    } else {
        serve_leaf(ctx, device, kind, name, recv, sink).await
    }
}
async fn serve_leaf(
    ctx: Arc<Ctx>,
    device: Arc<str>,
    kind: Kind,
    name: String,
    mut recv: impl AsyncRead + Unpin + Send,
    mut sink: impl Sink,
) -> io::Result<()> {
    let g = grants(&ctx.root, &device);
    let dir = ctx.root.join(&name);
    match kind {
        Kind::Op => {
            let mut h = [0; knp::REQ_HEAD];
            recv.read_exact(&mut h).await?;
            let (mut req, n) = Req::head(&h)?;
            req.data = vec![0; n];
            recv.read_exact(&mut req.data).await?;
            let allowed = match need(req.op) {
                Some(Need::Observe) => g.observe,
                Some(Need::Control) => g.control,
                Some(Need::Stop) => g.stop,
                None => false,
            };
            if !allowed {
                return refuse(&mut sink, "device grant does not allow this operation").await;
            }
            // The capability is attached here, for an authorized device, and only here.
            if matches!(req.op, knp::ACQUIRE | knp::STOP) {
                req.key = read_owner_key(&dir.join("writer"))?;
            }
            if ctx.prioritize {
                sink.prio(match req.op {
                    knp::HISTORY => -1,
                    knp::A | knp::B => 1,
                    _ => 2,
                });
            }
            let mut host = match UnixStream::connect(dir.join("socket")).await {
                Ok(s) => s,
                Err(_) => return refuse(&mut sink, "no such running terminal").await,
            };
            host.write_all(&req.encode()?).await?;
            let mut buf = vec![0; 64 * 1024];
            let mut gone = [0; 64];
            loop {
                tokio::select! {
                    n = host.read(&mut buf) => {
                        let n = n?;
                        if n == 0 { break }
                        sink.put(&buf[..n]).await?;
                    }
                    // The client sends nothing after its request: any read result
                    // means it finished, reset or vanished. Free the host slot.
                    _ = recv.read(&mut gone) => break,
                }
            }
            sink.end().await
        }
        Kind::Raw => {
            if !g.control {
                return Err(bad("raw stream needs control"));
            }
            let host = UnixStream::connect(dir.join("socket")).await?;
            let (mut hr, mut hw) = host.into_split();
            let mut a = vec![0; 16 * 1024];
            let mut b = vec![0; 16 * 1024];
            loop {
                tokio::select! {
                    n = hr.read(&mut a) => {
                        let n = n?;
                        if n == 0 { break }
                        sink.put(&a[..n]).await?;
                    }
                    n = recv.read(&mut b) => {
                        let n = n?;
                        if n == 0 { break }
                        hw.write_all(&b[..n]).await?;
                    }
                }
            }
            sink.end().await
        }
        Kind::Bulk => {
            if !g.observe {
                return Err(bad("bulk needs observe"));
            }
            let mut n = [0; 8];
            recv.read_exact(&mut n).await?;
            let mut left = u64::from_le_bytes(n).min(1 << 32);
            if ctx.prioritize {
                sink.prio(-2);
            }
            let chunk = vec![0x5a; 64 * 1024];
            while left > 0 {
                let n = left.min(chunk.len() as u64) as usize;
                sink.put(&chunk[..n]).await?;
                left -= n as u64;
            }
            sink.end().await
        }
        Kind::Mux => Err(bad("nested mux")),
    }
}

struct ChanSink {
    chan: u32,
    out: mpsc::Sender<Vec<u8>>,
}
impl Sink for ChanSink {
    async fn put(&mut self, b: &[u8]) -> io::Result<()> {
        for c in b.chunks(mux::CHUNK) {
            self.out
                .send(mux::encode(self.chan, mux::DATA, c))
                .await
                .map_err(|_| io::ErrorKind::BrokenPipe)?
        }
        Ok(())
    }
    async fn end(&mut self) -> io::Result<()> {
        self.out
            .send(mux::encode(self.chan, mux::FIN, &[]))
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}
/// One stream carrying many operations. All channels share one ordered writer: a large
/// reply in front delays everything behind it.
pub async fn serve_mux(
    ctx: Arc<Ctx>,
    device: Arc<str>,
    mut recv: impl AsyncRead + Unpin + Send,
    mut sink: impl Sink,
) -> io::Result<()> {
    let (out, mut frames) = mpsc::channel::<Vec<u8>>(16);
    let writer = tokio::spawn(async move {
        while let Some(f) = frames.recv().await {
            if sink.put(&f).await.is_err() {
                break;
            }
        }
        let _ = sink.end().await;
    });
    let mut chans: HashMap<u32, tokio::io::DuplexStream> = HashMap::new();
    loop {
        let mut h = [0; 9];
        if recv.read_exact(&mut h).await.is_err() {
            break;
        }
        let (chan, typ, n) = mux::head(&h)?;
        let mut p = vec![0; n];
        recv.read_exact(&mut p).await?;
        match typ {
            mux::OPEN => {
                if chans.len() >= 64 {
                    continue;
                }
                let (mut near, mut far) = tokio::io::duplex(64 * 1024);
                near.write_all(&p).await?;
                chans.insert(chan, near);
                let (ctx, device, out) = (ctx.clone(), device.clone(), out.clone());
                tokio::spawn(async move {
                    let sink = ChanSink { chan, out };
                    match read_preamble(&mut far).await {
                        Ok((kind, name)) if kind != Kind::Mux => {
                            let _ = serve_leaf(ctx, device, kind, name, far, sink).await;
                        }
                        _ => {}
                    }
                });
            }
            mux::DATA => {
                if let Some(c) = chans.get_mut(&chan) {
                    let _ = c.write_all(&p).await;
                }
            }
            _ => {
                chans.remove(&chan);
            }
        }
    }
    drop(chans);
    drop(out);
    let _ = writer.await;
    Ok(())
}

impl Sink for tokio::io::Stdout {
    async fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.write_all(b).await?;
        self.flush().await
    }
    async fn end(&mut self) -> io::Result<()> {
        self.flush().await
    }
}
/// The SSH helper: stdin and stdout are one multiplexed stream. The device label comes
/// from the forced command or the caller; SSH authenticated the account, not a device.
pub async fn serve_stdio(ctx: Arc<Ctx>, device: Arc<str>) -> io::Result<()> {
    serve_mux(ctx, device, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Blocking adapters: the synchronous client drives async streams from its own threads.
pub struct BlockRx<R> {
    pub r: R,
    pub h: Handle,
    pub timeout: Option<Duration>,
}
impl<R: AsyncRead + Unpin + Send> RecvHalf for BlockRx<R> {
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (r, t) = (&mut self.r, self.timeout);
        self.h.block_on(async move {
            match t {
                Some(t) => tokio::time::timeout(t, r.read(buf))
                    .await
                    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?,
                None => r.read(buf).await,
            }
        })
    }
    fn set_timeout(&mut self, t: Option<Duration>) {
        self.timeout = t
    }
}
pub struct BlockTx<W> {
    pub w: W,
    pub h: Handle,
}
impl<W: AsyncWrite + Unpin + Send> SendHalf for BlockTx<W> {
    fn send(&mut self, b: &[u8]) -> io::Result<()> {
        let w = &mut self.w;
        self.h.block_on(async move {
            w.write_all(b).await?;
            w.flush().await
        })
    }
    fn finish(&mut self) -> io::Result<()> {
        let w = &mut self.w;
        self.h.block_on(w.shutdown())
    }
}
pub fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
}
