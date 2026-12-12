//! The connection a Kajo app uses to reach a host over SSH, in its own process
//! (docs/platform-boundary.md, decision 2). It knows nothing of terminals: it checks the
//! host's key against a pinned one, authenticates with one key file, runs one command
//! on the host (the relay), and carries bytes both ways. No agent, no password, no
//! other key; it requests no forwarding and refuses every channel the host opens.
//!
//! The app gets the command's output and input as a pair of pipes, so the binding
//! treats SSH like any other route, and a cut connection reads as the end of the
//! output. Writing to the input after the connection ended raises SIGPIPE: the caller
//! ignores it (the binding does).
use russh::{
    Channel, ChannelMsg, ChannelOpenFailure,
    client::{self, ChannelOpenHandle, Config, Handler, Msg, Session},
    keys::{Algorithm, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate, load_secret_key},
};
use std::{
    io::{ErrorKind, PipeReader, PipeWriter, Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

/// After the app ends the input, how long the host has to end the command before the
/// channel is closed anyway: a command that ignores the end of its input must not keep
/// the connection, its thread and the socket alive.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// Where and how to reach a host.
pub struct Route {
    /// `host:port`.
    pub address: String,
    pub user: String,
    /// An unencrypted OpenSSH ed25519 private key.
    pub key_file: PathBuf,
    /// The host's ed25519 public key as in a `.pub` file: `ssh-ed25519 AAAA… comment`.
    pub host_key: String,
    /// What the host's login shell runs (`$SHELL -c`): the relay, such as
    /// `kajo-host rpc`. The caller quotes anything it builds into it.
    pub command: String,
}

/// Accepts only the pinned key, and notes a refusal so the error can say so. Refuses
/// every channel the host opens: nothing is forwarded either way.
struct Pinned {
    key: PublicKey,
    refused: Arc<AtomicBool>,
}
async fn refuse(reply: ChannelOpenHandle) -> Result<(), russh::Error> {
    reply
        .reject(ChannelOpenFailure::AdministrativelyProhibited)
        .await;
    Ok(())
}
impl Handler for Pinned {
    type Error = russh::Error;
    async fn check_server_key(
        &mut self,
        offered: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let same = matches!(offered, PublicKeyOrCertificate::PublicKey { key, .. }
            if key.key_data() == self.key.key_data());
        if !same {
            self.refused.store(true, Ordering::SeqCst);
        }
        Ok(same)
    }
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        _: Channel<Msg>,
        _: &str,
        _: u32,
        _: &str,
        _: u32,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        refuse(reply).await
    }
    async fn server_channel_open_forwarded_streamlocal(
        &mut self,
        _: Channel<Msg>,
        _: &str,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        refuse(reply).await
    }
    async fn server_channel_open_agent_forward(
        &mut self,
        _: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        refuse(reply).await
    }
    async fn server_channel_open_unknown(
        &mut self,
        _: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        refuse(reply).await
    }
    async fn server_channel_open_session(
        &mut self,
        _: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        refuse(reply).await
    }
    async fn server_channel_open_direct_tcpip(
        &mut self,
        _: Channel<Msg>,
        _: &str,
        _: u32,
        _: &str,
        _: u32,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        refuse(reply).await
    }
    async fn server_channel_open_direct_streamlocal(
        &mut self,
        _: Channel<Msg>,
        _: &str,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        refuse(reply).await
    }
    async fn server_channel_open_x11(
        &mut self,
        _: Channel<Msg>,
        _: &str,
        _: u32,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        refuse(reply).await
    }
}

/// Connects and starts `route.command` on the host, within `timeout`; blocks the caller
/// meanwhile. Returns the command's output (ends when the connection or the command
/// ends) and its input (closing it ends the command's input, and the channel soon
/// after).
pub fn connect(route: &Route, timeout: Duration) -> Result<(PipeReader, PipeWriter), String> {
    let pinned = PublicKey::from_openssh(route.host_key.trim())
        .map_err(|e| format!("the pinned host key is not a public key: {e}"))?;
    if pinned.algorithm() != Algorithm::Ed25519 {
        return Err("the pinned host key is not ed25519, the only kind this build knows".into());
    }
    let key = load_secret_key(&route.key_file, None)
        .map_err(|e| format!("the key file could not be read: {e}"))?;
    if key.algorithm() != Algorithm::Ed25519 {
        return Err("the key is not ed25519, the only kind this build knows".into());
    }
    let (output, to_app) = std::io::pipe().map_err(|e| e.to_string())?;
    let (from_app, input) = std::io::pipe().map_err(|e| e.to_string())?;
    let (ready, started) = mpsc::channel();
    let setup = Setup {
        address: route.address.clone(),
        user: route.user.clone(),
        key,
        pinned,
        command: route.command.clone(),
        timeout,
    };
    thread::Builder::new()
        .name("kajo-ssh".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => return drop(ready.send(Err(e.to_string()))),
            };
            runtime.block_on(run(setup, ready, to_app, from_app));
        })
        .map_err(|e| format!("could not start a thread: {e}"))?;
    match started.recv_timeout(timeout + Duration::from_secs(1)) {
        Ok(Ok(())) => Ok((output, input)),
        Ok(Err(why)) => Err(why),
        Err(_) => Err("the host did not answer in time".into()),
    }
}

struct Setup {
    address: String,
    user: String,
    key: russh::keys::PrivateKey,
    pinned: PublicKey,
    command: String,
    timeout: Duration,
}

async fn run(
    setup: Setup,
    ready: mpsc::Sender<Result<(), String>>,
    mut to_app: PipeWriter,
    mut from_app: PipeReader,
) {
    let refused = Arc::new(AtomicBool::new(false));
    let handler = Pinned {
        key: setup.pinned,
        refused: refused.clone(),
    };
    let started = tokio::time::timeout(setup.timeout, async {
        let config = Arc::new(Config {
            keepalive_interval: Some(Duration::from_secs(10)),
            keepalive_max: 3,
            nodelay: true,
            ..Default::default()
        });
        let mut session = client::connect(config, setup.address.as_str(), handler)
            .await
            .map_err(|e| {
                if refused.load(Ordering::SeqCst) {
                    "the host's key is not the pinned one".to_string()
                } else {
                    format!("could not connect: {e}")
                }
            })?;
        let key = PrivateKeyWithHashAlg::new(Arc::new(setup.key), None);
        let auth = session
            .authenticate_publickey(setup.user, key)
            .await
            .map_err(|e| format!("could not authenticate: {e}"))?;
        if !auth.success() {
            return Err("the host refused the key".to_string());
        }
        let mut channel = session
            .channel_open_session()
            .await
            .map_err(|e| format!("could not open a session: {e}"))?;
        channel
            .exec(true, setup.command.as_bytes())
            .await
            .map_err(|e| format!("could not run the relay: {e}"))?;
        // Its first answer says whether the host runs it; output may come first.
        let mut early = Vec::new();
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => break,
                Some(ChannelMsg::Failure) => {
                    return Err("the host refused to run the relay".to_string());
                }
                Some(ChannelMsg::Data { data }) => early.extend_from_slice(&data),
                Some(ChannelMsg::Eof | ChannelMsg::Close) | None => {
                    return Err("the connection ended before the relay started".to_string());
                }
                Some(_) => {}
            }
        }
        Ok((session, channel, early))
    })
    .await;
    let (session, channel, early) = match started {
        Ok(Ok(s)) => s,
        Ok(Err(why)) => return drop(ready.send(Err(why))),
        Err(_) => return drop(ready.send(Err("the host did not answer in time".into()))),
    };
    if ready.send(Ok(())).is_err() || to_app.write_all(&early).is_err() {
        return;
    }
    // The app's input, read on a thread of its own: a pipe read blocks.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let reading = thread::Builder::new()
        .name("kajo-ssh-input".into())
        .spawn(move || {
            let mut buf = vec![0; 32 * 1024];
            loop {
                match from_app.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        });
    if reading.is_err() {
        return;
    }
    let (mut read_half, write_half) = channel.split();
    // Input in a task of its own, so waiting for window space never stops the output
    // being read. At the end of input the command's input ends; if the command has not
    // ended the channel after a grace, the connection is given up anyway (the host only
    // closes a channel once the command's output closes).
    let give_up = Arc::new(tokio::sync::Notify::new());
    let ending = give_up.clone();
    let sending = tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if write_half.data(&bytes[..]).await.is_err() {
                return ending.notify_one();
            }
        }
        let _ = write_half.eof().await;
        tokio::time::sleep(CLOSE_GRACE).await;
        let _ = write_half.close().await;
        ending.notify_one();
    });
    loop {
        tokio::select! {
            message = read_half.wait() => match message {
                // Blocking here is bounded: the binding always reads what arrives.
                Some(ChannelMsg::Data { data }) => {
                    if to_app.write_all(&data).is_err() {
                        break;
                    }
                }
                Some(ChannelMsg::Eof | ChannelMsg::Close) | None => break,
                Some(_) => {}
            },
            _ = give_up.notified() => break,
        }
    }
    // The app sees the end of the output; the host sees the connection go.
    drop(to_app);
    sending.abort();
    let _ = session
        .disconnect(russh::Disconnect::ByApplication, "", "")
        .await;
}
