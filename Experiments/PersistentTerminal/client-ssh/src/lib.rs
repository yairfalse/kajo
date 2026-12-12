//! The connection a Kajo app uses to reach a host over SSH, in its own process
//! (docs/platform-boundary.md, decision 2). It knows nothing of terminals: it checks the
//! host's key against a pinned one, authenticates with one key file, runs one command
//! on the host (the relay), and carries bytes both ways. No agent, no forwarding, no
//! password, no other key.
//!
//! The app gets the command's output and input as a pair of pipes, so the binding
//! treats SSH like any other route, and a cut connection reads as the end of the
//! output.
use russh::{
    ChannelMsg,
    client::{self, Config, Handler},
    keys::{PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate, load_secret_key},
};
use std::{
    io::{PipeReader, PipeWriter, Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

/// Where and how to reach a host.
pub struct Route {
    /// `host:port`.
    pub address: String,
    pub user: String,
    /// An unencrypted OpenSSH private key, ed25519 for example.
    pub key_file: PathBuf,
    /// The host's public key, as in `known_hosts` or a `.pub` file: `ssh-ed25519 AAAA…`.
    pub host_key: String,
    /// What to run on the host: the relay, such as `kajo-host rpc`.
    pub command: String,
}

/// Accepts only the pinned key, and notes a refusal so the error can say so.
struct Pinned {
    key: PublicKey,
    refused: Arc<AtomicBool>,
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
}

/// Connects and starts `route.command` on the host, within `timeout`. Returns the
/// command's output (ends when the connection or the command ends) and its input
/// (closing it ends the command's input).
pub fn connect(route: &Route, timeout: Duration) -> Result<(PipeReader, PipeWriter), String> {
    let pinned = PublicKey::from_openssh(route.host_key.trim())
        .map_err(|e| format!("the pinned host key is not a public key: {e}"))?;
    let key = load_secret_key(&route.key_file, None)
        .map_err(|e| format!("the key file could not be read: {e}"))?;
    let (output, to_app) = std::io::pipe().map_err(|e| e.to_string())?;
    let (from_app, input) = std::io::pipe().map_err(|e| e.to_string())?;
    let (ready, started) = mpsc::channel();
    let (address, user, command) = (
        route.address.clone(),
        route.user.clone(),
        route.command.clone(),
    );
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
            runtime.block_on(run(
                Setup {
                    address,
                    user,
                    key,
                    pinned,
                    command,
                    timeout,
                },
                ready,
                to_app,
                from_app,
            ));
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
            while let Ok(n) = from_app.read(&mut buf) {
                if n == 0 || tx.blocking_send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    if reading.is_err() {
        return;
    }
    let (mut read_half, write_half) = channel.split();
    let mut input_open = true;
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
            chunk = rx.recv(), if input_open => match chunk {
                Some(bytes) => {
                    if write_half.data(&bytes[..]).await.is_err() {
                        break;
                    }
                }
                None => {
                    input_open = false;
                    let _ = write_half.eof().await;
                }
            },
        }
    }
    // The app sees the end of the output; the host sees the connection go.
    drop(to_app);
    let _ = write_half.close().await;
    let _ = session
        .disconnect(russh::Disconnect::ByApplication, "", "")
        .await;
}
