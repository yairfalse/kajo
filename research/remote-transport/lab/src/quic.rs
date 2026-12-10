//! Direct QUIC with Quinn. Kajo supplies identity pinning and stream use; Quinn and
//! rustls supply QUIC and every cryptographic primitive.
use crate::{
    bad, hex,
    knp::{self, Kind},
    link::{Link, Stream},
    net::{BlockRx, BlockTx, Ctx, Sink, grants, serve_stream},
};
use quinn::{
    Connection, Endpoint, TransportConfig, VarInt,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use std::{
    fs, io,
    net::SocketAddr,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

pub const ALPN: &[u8] = b"kajo-lab/knp1";

pub struct Identity {
    pub cert: CertificateDer<'static>,
    pub key: Vec<u8>,
}
impl Identity {
    /// A device or host identity is a self-signed certificate; its SHA-256 is the name
    /// peers pin. Lab storage is a 0600 file. A product would use the platform keystore.
    pub fn load_or_create(dir: &Path) -> io::Result<Self> {
        let (c, k) = (dir.join("cert.der"), dir.join("key.der"));
        if !c.exists() {
            fs::create_dir_all(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            let made = rcgen::generate_simple_self_signed(vec!["kajo".to_string()])
                .map_err(|e| bad(e.to_string()))?;
            write_private(&k, &made.signing_key.serialize_der())?;
            write_private(&c, made.cert.der())?;
        }
        Ok(Self {
            cert: CertificateDer::from(fs::read(c)?),
            key: fs::read(k)?,
        })
    }
    pub fn id(&self) -> String {
        fingerprint(&self.cert)
    }
    fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone()))
    }
}
fn write_private(p: &Path, b: &[u8]) -> io::Result<()> {
    use std::io::Write;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p)?
        .write_all(b)
}
pub fn fingerprint(cert: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, cert).as_ref())
}
fn provider() -> Arc<CryptoProvider> {
    // rustls 0.23.48 deprecates ring for lacking post-quantum key exchange; see the
    // dependency study. aws-lc-rs is the supported provider and needs a C toolchain.
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Accepts exactly one host certificate, by fingerprint. No CA, no name check.
#[derive(Debug)]
struct PinnedHost {
    expect: String,
    provider: Arc<CryptoProvider>,
}
impl ServerCertVerifier for PinnedHost {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if fingerprint(end_entity) == self.expect {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("host identity mismatch".into()))
        }
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 only".into()))
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(m, c, d, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
/// Any device may complete the handshake by proving possession of its key. That only
/// names it; what it may do is decided per operation from the grants file.
#[derive(Debug)]
struct AnyDevice(Arc<CryptoProvider>);
impl ClientCertVerifier for AnyDevice {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 only".into()))
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
fn tls_err(e: impl std::fmt::Display) -> io::Error {
    bad(e.to_string())
}

#[derive(Clone, Copy)]
pub struct Tuning {
    pub idle: Duration,
    pub keep_alive: Option<Duration>,
    /// Research switch. A product gateway must leave this false: see the 0-RTT study.
    pub early_data: bool,
}
impl Default for Tuning {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(30),
            keep_alive: Some(Duration::from_secs(5)),
            early_data: false,
        }
    }
}
fn transport(t: Tuning) -> Arc<TransportConfig> {
    let mut c = TransportConfig::default();
    c.max_idle_timeout(Some(t.idle.try_into().expect("idle timeout")));
    c.keep_alive_interval(t.keep_alive);
    Arc::new(c)
}

impl Sink for quinn::SendStream {
    async fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.write_all(b).await.map_err(io::Error::other)
    }
    async fn end(&mut self) -> io::Result<()> {
        self.finish().map_err(io::Error::other)
    }
    fn prio(&self, p: i32) {
        let _ = self.set_priority(p);
    }
}
pub async fn gateway(
    ctx: Arc<Ctx>,
    bind: SocketAddr,
    id: Identity,
    tuning: Tuning,
    ready: impl FnOnce(SocketAddr),
) -> io::Result<()> {
    let p = provider();
    let mut tls = rustls::ServerConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_err)?
        .with_client_cert_verifier(Arc::new(AnyDevice(p)))
        .with_single_cert(vec![id.cert.clone()], id.key())
        .map_err(tls_err)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    // Early data is replayable by anyone who recorded it. Zero means rustls never
    // offers it in a ticket, so no client can send any.
    tls.max_early_data_size = if tuning.early_data { u32::MAX } else { 0 };
    let mut sc = quinn::ServerConfig::with_crypto(Arc::new(
        QuicServerConfig::try_from(tls).map_err(tls_err)?,
    ));
    sc.transport_config(transport(Tuning {
        keep_alive: None,
        ..tuning
    }));
    let ep = Endpoint::server(sc, bind)?;
    ready(ep.local_addr()?);
    while let Some(incoming) = ep.accept().await {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let Ok(conn) = incoming.await else { return };
            let Some(device) = device_of(&conn) else {
                conn.close(VarInt::from_u32(1), b"no device identity");
                return;
            };
            if grants(&ctx.root, &device).none() {
                conn.close(VarInt::from_u32(2), b"device not paired");
                return;
            }
            // Revocation reaches connections that are already open.
            let (watch, root, dev) = (conn.clone(), ctx.root.clone(), device.clone());
            tokio::spawn(async move {
                while watch.close_reason().is_none() {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if grants(&root, &dev).none() {
                        watch.close(VarInt::from_u32(3), b"device revoked");
                    }
                }
            });
            while let Ok((send, recv)) = conn.accept_bi().await {
                tokio::spawn(serve_stream(ctx.clone(), device.clone(), recv, send));
            }
        });
    }
    Ok(())
}
fn device_of(conn: &Connection) -> Option<Arc<str>> {
    let certs = conn
        .peer_identity()?
        .downcast::<Vec<CertificateDer<'static>>>()
        .ok()?;
    Some(fingerprint(certs.first()?).into())
}

pub struct QuicLink {
    rt: tokio::runtime::Runtime,
    ep: Endpoint,
    host: SocketAddr,
    conn: Mutex<Option<Connection>>,
    /// Transport connections made. More than one means a reconnect, not a migration.
    pub connects: AtomicU32,
    pub last_connect: Mutex<Duration>,
}
impl QuicLink {
    pub fn new(
        local: SocketAddr,
        host: SocketAddr,
        host_id: &str,
        me: &Identity,
        tuning: Tuning,
    ) -> io::Result<Self> {
        let rt = crate::net::runtime()?;
        let p = provider();
        let mut tls = rustls::ClientConfig::builder_with_provider(p.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(tls_err)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedHost {
                expect: host_id.to_string(),
                provider: p,
            }))
            .with_client_auth_cert(vec![me.cert.clone()], me.key())
            .map_err(tls_err)?;
        tls.alpn_protocols = vec![ALPN.to_vec()];
        tls.enable_early_data = tuning.early_data;
        let mut cc =
            quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).map_err(tls_err)?));
        cc.transport_config(transport(tuning));
        let ep = {
            let _g = rt.enter();
            let mut ep = Endpoint::client(local)?;
            ep.set_default_client_config(cc);
            ep
        };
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
        let c = self.rt.block_on(async {
            self.ep
                .connect(self.host, "kajo")
                .map_err(io::Error::other)?
                .await
                .map_err(io::Error::other)
        })?;
        *self.last_connect.lock().unwrap() = t0.elapsed();
        self.connects.fetch_add(1, Ordering::Relaxed);
        *slot = Some(c.clone());
        Ok(c)
    }
    /// Moves the client to a new local address, as a network change would.
    pub fn rebind(&self, local: SocketAddr) -> io::Result<()> {
        let _g = self.rt.enter();
        self.ep.rebind(std::net::UdpSocket::bind(local)?)
    }
    /// Attempts a 0-RTT connection and one stream of early data. Returns whether the
    /// host accepted the early data.
    pub fn try_early(&self, early: &[u8]) -> io::Result<bool> {
        self.rt.block_on(async {
            let connecting = self
                .ep
                .connect(self.host, "kajo")
                .map_err(io::Error::other)?;
            match connecting.into_0rtt() {
                Ok((conn, accepted)) => {
                    let (mut s, _r) = conn.open_bi().await.map_err(io::Error::other)?;
                    s.write_all(early).await.map_err(io::Error::other)?;
                    let ok = accepted.await;
                    conn.close(VarInt::from_u32(0), b"");
                    Ok(ok)
                }
                Err(connecting) => {
                    let conn = connecting.await.map_err(io::Error::other)?;
                    conn.close(VarInt::from_u32(0), b"");
                    Ok(false)
                }
            }
        })
    }
}
impl Link for QuicLink {
    fn open(&self, terminal: &str, kind: Kind) -> io::Result<Stream> {
        let pre = knp::preamble(kind, terminal)?;
        let c = self.connection()?;
        let (s, r) = self.rt.block_on(async {
            let (mut s, r) = c.open_bi().await.map_err(io::Error::other)?;
            s.write_all(&pre).await.map_err(io::Error::other)?;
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
        "quic"
    }
    fn status(&self) -> String {
        match self.conn.lock().unwrap().as_ref() {
            Some(c) => format!(
                "direct udp remote={} rtt_us={} connects={}",
                c.remote_address(),
                c.rtt().as_micros(),
                self.connects.load(Ordering::Relaxed)
            ),
            None => "not connected".into(),
        }
    }
    fn sever(&self) {
        if let Some(c) = self.conn.lock().unwrap().take() {
            c.close(VarInt::from_u32(0), b"client closed");
        }
    }
}
