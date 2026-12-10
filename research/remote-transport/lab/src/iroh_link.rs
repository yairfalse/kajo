//! Device-to-device with Iroh 1.x (noq underneath). The endpoint id is an Ed25519
//! public key: it is both the address and the authenticated identity. Relays forward
//! encrypted QUIC packets; they see who talks to whom, never terminal bytes.
use crate::{
    bad,
    knp::{self, Kind},
    link::{Link, Stream},
    net::{BlockRx, BlockTx, Ctx, Sink, grants, serve_stream},
};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr,
    endpoint::{Connection, QuicTransportConfig, presets},
};
use std::{
    fs, io,
    net::SocketAddr,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

pub const ALPN: &[u8] = b"kajo-lab/knp1";

pub fn secret(dir: &Path) -> io::Result<SecretKey> {
    let p = dir.join("iroh.key");
    if !p.exists() {
        use std::io::Write;
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&p)?
            .write_all(&SecretKey::generate().to_bytes())?;
    }
    let b: [u8; 32] = fs::read(p)?.try_into().map_err(|_| bad("iroh key"))?;
    Ok(SecretKey::from_bytes(&b))
}
/// How an endpoint reaches the world. Nothing here publishes to a discovery service:
/// peers are given an explicit ticket.
#[derive(Clone, Debug)]
pub struct Reach {
    /// `None`: no relay. `Some("n0")`: the public n0 relays. Otherwise a relay URL.
    pub relay: Option<String>,
    /// Refuse direct UDP paths: every packet goes through the relay.
    pub relay_only: bool,
    pub idle: Duration,
    pub keep_alive: Option<Duration>,
}
impl Default for Reach {
    fn default() -> Self {
        Self {
            relay: None,
            relay_only: false,
            idle: Duration::from_secs(30),
            keep_alive: Some(Duration::from_secs(5)),
        }
    }
}
fn any(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}
pub async fn endpoint(key: SecretKey, reach: &Reach, accept: bool) -> io::Result<Endpoint> {
    if let Ok(filter) = std::env::var("KT_TRACE") {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_writer(std::io::stderr)
            .try_init();
    }
    let mode = match reach.relay.as_deref() {
        None => RelayMode::Disabled,
        Some("n0") => RelayMode::Default,
        Some(url) => RelayMode::Custom(RelayMap::from(RelayUrl::from_str(url).map_err(any)?)),
    };
    let mut tc = QuicTransportConfig::builder();
    tc = tc
        .max_idle_timeout(Some(reach.idle.try_into().map_err(any)?))
        .keep_alive_interval(reach.keep_alive.unwrap_or(Duration::ZERO));
    let mut b = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(mode)
        .transport_config(tc.build());
    if accept {
        b = b.alpns(vec![ALPN.to_vec()]);
    }
    if reach.relay_only {
        b = b.clear_ip_transports();
    }
    b.bind().await.map_err(any)
}
/// `ID[;relay=URL][;ip=ADDR]...`
pub fn ticket(addr: &EndpointAddr) -> String {
    let mut t = addr.id.to_string();
    for r in addr.relay_urls() {
        t.push_str(&format!(";relay={r}"));
    }
    for a in addr.ip_addrs() {
        t.push_str(&format!(";ip={a}"));
    }
    t
}
pub fn parse_ticket(t: &str) -> io::Result<EndpointAddr> {
    let mut parts = t.split(';');
    let id = EndpointId::from_str(parts.next().unwrap_or("")).map_err(any)?;
    let mut addrs = Vec::new();
    for p in parts {
        if let Some(u) = p.strip_prefix("relay=") {
            addrs.push(TransportAddr::Relay(RelayUrl::from_str(u).map_err(any)?))
        } else if let Some(a) = p.strip_prefix("ip=") {
            addrs.push(TransportAddr::Ip(SocketAddr::from_str(a).map_err(any)?))
        }
    }
    Ok(EndpointAddr::from_parts(id, addrs))
}
/// The selected path and every open one, e.g. `*ip:1.2.3.4:5 rtt_us=800 | relay:https://…`.
pub fn paths(c: &Connection) -> String {
    let mut out = Vec::new();
    for p in c.paths().iter() {
        let kind = match p.remote_addr() {
            TransportAddr::Ip(a) => format!("ip:{a}"),
            TransportAddr::Relay(u) => format!("relay:{u}"),
            _ => "custom".into(),
        };
        out.push(format!(
            "{}{} rtt_us={}",
            if p.is_selected() { "*" } else { "" },
            kind,
            p.rtt().as_micros()
        ));
    }
    out.join(" | ")
}

impl Sink for iroh::endpoint::SendStream {
    async fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.write_all(b).await.map_err(any)
    }
    async fn end(&mut self) -> io::Result<()> {
        self.finish().map_err(any)
    }
    fn prio(&self, p: i32) {
        let _ = self.set_priority(p);
    }
}
pub async fn gateway(
    ctx: Arc<Ctx>,
    key: SecretKey,
    reach: Reach,
    ready: impl FnOnce(&Endpoint),
) -> io::Result<()> {
    let ep = endpoint(key, &reach, true).await?;
    if reach.relay.is_some() {
        ep.online().await;
    }
    ready(&ep);
    while let Some(incoming) = ep.accept().await {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            // No `into_0rtt` on this side: early data is never read.
            let Ok(conn) = incoming.await else { return };
            let device: Arc<str> = conn.remote_id().to_string().into();
            if grants(&ctx.root, &device).none() {
                conn.close(2u32.into(), b"device not paired");
                return;
            }
            let (watch, root, dev) = (conn.clone(), ctx.root.clone(), device.clone());
            tokio::spawn(async move {
                while watch.close_reason().is_none() {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if grants(&root, &dev).none() {
                        watch.close(3u32.into(), b"device revoked");
                    }
                }
            });
            if std::env::var_os("KT_PATHS").is_some() {
                // Measurement aid: what the host side believes about its paths.
                let c = conn.clone();
                let t0 = Instant::now();
                tokio::spawn(async move {
                    let mut last = String::new();
                    while c.close_reason().is_none() {
                        let now = paths(&c);
                        let shape: String = now
                            .split(" rtt_us=")
                            .map(|x| x.rsplit(' ').next().unwrap_or(""))
                            .collect();
                        if shape != last {
                            eprintln!("{:>7} host-paths {now}", t0.elapsed().as_millis());
                            last = shape;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    eprintln!(
                        "{:>7} host-closed {:?}",
                        t0.elapsed().as_millis(),
                        c.close_reason()
                    );
                });
            }
            while let Ok((send, recv)) = conn.accept_bi().await {
                tokio::spawn(serve_stream(ctx.clone(), device.clone(), recv, send));
            }
        });
    }
    Ok(())
}

pub struct IrohLink {
    rt: tokio::runtime::Runtime,
    pub ep: Endpoint,
    host: EndpointAddr,
    conn: Mutex<Option<Connection>>,
    pub connects: AtomicU32,
    pub last_connect: Mutex<Duration>,
}
impl IrohLink {
    pub fn new(key: SecretKey, host: EndpointAddr, reach: Reach) -> io::Result<Self> {
        let rt = crate::net::runtime()?;
        let ep = rt.block_on(endpoint(key, &reach, false))?;
        Ok(Self {
            rt,
            ep,
            host,
            conn: Mutex::new(None),
            connects: AtomicU32::new(0),
            last_connect: Mutex::new(Duration::ZERO),
        })
    }
    pub fn connection(&self) -> io::Result<Connection> {
        let mut slot = self.conn.lock().unwrap();
        if let Some(c) = slot.as_ref().filter(|c| c.close_reason().is_none()) {
            return Ok(c.clone());
        }
        let t0 = Instant::now();
        let c = self
            .rt
            .block_on(self.ep.connect(self.host.clone(), ALPN))
            .map_err(any)?;
        *self.last_connect.lock().unwrap() = t0.elapsed();
        self.connects.fetch_add(1, Ordering::Relaxed);
        *slot = Some(c.clone());
        Ok(c)
    }
    /// Tells Iroh the local network changed, as the OS would after a Wi-Fi switch.
    pub fn network_change(&self) {
        self.rt.block_on(self.ep.network_change())
    }
}
impl Link for IrohLink {
    fn open(&self, terminal: &str, kind: Kind) -> io::Result<Stream> {
        let pre = knp::preamble(kind, terminal)?;
        let c = self.connection()?;
        let (s, r) = self.rt.block_on(async {
            let (mut s, r) = c.open_bi().await.map_err(any)?;
            s.write_all(&pre).await.map_err(any)?;
            Ok::<_, io::Error>((s, r))
        })?;
        let h = self.rt.handle().clone();
        Ok(Stream {
            rx: Box::new(BlockRx {
                r,
                h: h.clone(),
                timeout: None,
            }),
            tx: Box::new(BlockTx { w: s, h }),
        })
    }
    fn name(&self) -> &'static str {
        "iroh"
    }
    fn status(&self) -> String {
        match self.conn.lock().unwrap().as_ref() {
            Some(c) => format!(
                "{} connects={}",
                paths(c),
                self.connects.load(Ordering::Relaxed)
            ),
            None => "not connected".into(),
        }
    }
    fn sever(&self) {
        if let Some(c) = self.conn.lock().unwrap().take() {
            c.close(0u32.into(), b"client closed");
        }
    }
}
impl Drop for IrohLink {
    fn drop(&mut self) {
        self.rt.block_on(self.ep.close());
    }
}
