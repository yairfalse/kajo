//! The connection a Kajo app uses to reach a host over SSH, in its own process
//! (docs/platform-boundary.md, decision 2). It knows nothing of terminals: it checks the
//! host's key against a pinned one, authenticates with one key (a file, or the seed a
//! phone keeps in its own key store), runs one command on the host (the relay), and
//! carries bytes both ways. Before a host is pinned, [`host_key`] asks it for its key. No agent, no password, no
//! other key; it requests no forwarding and refuses every channel the host opens.
//!
//! The app gets the command's output and input as a pair of pipes, so the binding
//! treats SSH like any other route, and a cut connection reads as the end of the
//! output. Writing to the input after the connection ended raises SIGPIPE: the caller
//! ignores it (the binding does).
use russh::{
    Channel, ChannelMsg, ChannelOpenFailure,
    client::{self, ChannelOpenHandle, Config, Handler, Msg, Session},
    keys::{
        Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate,
        load_secret_key,
        ssh_key::private::{Ed25519Keypair, KeypairData},
    },
};
use std::{
    io::{ErrorKind, PipeReader, PipeWriter, Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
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
/// After the end of a command's output, how long the host has to report how it ended.
const LAST_WORD: Duration = Duration::from_millis(500);

/// A network can go silent without an error. After this long without a byte from the host
/// it is asked for a sign of life, and as long after that again. If nothing came by the
/// third time the connection ends: 15 seconds in all.
const QUIET: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 5000 });
/// How long the host has to answer [`HangUp::check`]. What still arrives before the answer
/// starts it again: on a slow connection the answer waits behind it.
const ANSWER: Duration = Duration::from_millis(if cfg!(test) { 600 } else { 3000 });

/// Where and how to reach a host.
pub struct Route {
    /// `host:port`.
    pub address: String,
    pub user: String,
    pub key: Key,
    /// The host's ed25519 public key as in a `.pub` file: `ssh-ed25519 AAAA… comment`.
    pub host_key: String,
    /// What the host's login shell runs (`$SHELL -c`): the relay, such as
    /// `kajo-host rpc`. The caller quotes anything it builds into it.
    pub command: String,
}

/// The key the app authenticates with.
pub enum Key {
    /// An unencrypted OpenSSH ed25519 private key.
    File(PathBuf),
    /// An ed25519 seed: 32 random bytes the app made and keeps in its platform's key
    /// store. [`public_line`] gives the line a host authorizes.
    Seed([u8; 32]),
}

fn from_seed(seed: &[u8; 32]) -> Result<PrivateKey, String> {
    PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(seed)), "")
        .map_err(|e| format!("the seed does not make a key: {e}"))
}

/// The public key of `seed` as a host's `authorized_keys` takes it: `ssh-ed25519 AAAA…`.
pub fn public_line(seed: &[u8; 32]) -> String {
    let public = PublicKey::from(Ed25519Keypair::from_seed(seed).public);
    public.to_openssh().expect("an ed25519 public key encodes")
}

/// What a person typed as a machine's address, as [`Route::address`] takes it: a name or
/// an IPv4 or IPv6 address, with port 22 unless one is given. An IPv6 address with a port
/// needs brackets, as in `[2001:db8::7]:2222`; without them it is all address.
///
/// The returned form is the machine identity used by callers: IP addresses are
/// canonical, DNS names are lowercase, and one final DNS root dot is removed. Thus
/// equivalent spellings cannot become different saved machines or pinned keys.
pub fn address(typed: &str) -> Result<String, String> {
    let typed = typed.trim();
    let port = |text: &str| {
        text.parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| format!("{text} is not a port"))
    };
    let (host, port) = if let Some(rest) = typed.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or("an address that opens a bracket closes it")?;
        let port = match after.strip_prefix(':') {
            Some(text) => port(text)?,
            None if after.is_empty() => 22,
            None => return Err("after the bracket comes a colon and a port".into()),
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err("brackets hold an IPv6 address".into());
        }
        (host, port)
    } else if typed.parse::<std::net::Ipv6Addr>().is_ok() {
        (typed, 22)
    } else {
        match typed.rsplit_once(':') {
            Some((host, text)) => (host, port(text)?),
            None => (typed, 22),
        }
    };
    let name = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(ip)) => Ok(format!("[{ip}]:{port}")),
        Ok(std::net::IpAddr::V4(ip)) => Ok(format!("{ip}:{port}")),
        Err(_) if name => {
            // A single final dot is the DNS root, not a different machine. Reject
            // empty or repeated root dots rather than silently rewriting them.
            let host = host.strip_suffix('.').unwrap_or(host);
            if host.is_empty() || host.ends_with('.') {
                return Err("the address is a name or an IP address".into());
            }
            Ok(format!("{}:{port}", host.to_ascii_lowercase()))
        }
        Err(_) => Err("the address is a name or an IP address".into()),
    }
}

/// A host's key, as it offered it.
pub struct HostKey {
    /// As in a `.pub` file, without a comment: what [`Route::host_key`] pins.
    pub line: String,
    /// `SHA256:…`, as `ssh-keygen -l` prints it, for a person to compare.
    pub fingerprint: String,
}

/// Notes the key the host offers and goes no further.
struct Asking(Arc<Mutex<Option<PublicKey>>>);
impl Handler for Asking {
    type Error = russh::Error;
    async fn check_server_key(
        &mut self,
        offered: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        if let PublicKeyOrCertificate::PublicKey { key, .. } = offered {
            *self.0.lock().expect("the lock is not poisoned") = Some(key.clone());
        }
        Ok(false)
    }
}

/// Asks the host at `address` for its key, within `timeout`, and ends the connection
/// there: nothing is authenticated and nothing is sent. The answer is only what that
/// address offered; a person confirms the fingerprint before the app pins it.
pub fn host_key(address: &str, timeout: Duration) -> Result<HostKey, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let offered = Arc::new(Mutex::new(None));
    let handler = Asking(offered.clone());
    let asked = runtime.block_on(async {
        tokio::time::timeout(
            timeout,
            client::connect(Arc::new(Config::default()), address, handler),
        )
        .await
    });
    let key = offered.lock().expect("the lock is not poisoned").take();
    match (key, asked) {
        (Some(key), _) if key.algorithm() == Algorithm::Ed25519 => Ok(HostKey {
            line: key
                .to_openssh()
                .map_err(|e| format!("the host's key does not encode: {e}"))?,
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
        }),
        (Some(_), _) => Err("the host's key is not ed25519, the only kind this build knows".into()),
        (None, Err(_)) => Err("the host did not answer in time".into()),
        (None, Ok(Err(e))) => Err(format!("could not connect: {e}")),
        (None, Ok(Ok(_))) => Err("the host offered no key".into()),
    }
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

/// A started command on the host.
pub struct Connection {
    /// What the command writes; ends when the connection or the command ends.
    pub output: PipeReader,
    /// The command's input; closing it ends the command's input.
    pub input: PipeWriter,
    /// Ends the connection, gracefully if it can.
    pub hang_up: HangUp,
    /// Why the command ended, once its output has.
    pub ending: Ending,
}

/// What the host reported about a command that ended: its exit status, and the end of
/// what it wrote to its error output.
#[derive(Clone, Default)]
pub struct Ending(Arc<Mutex<(Option<u32>, Vec<u8>)>>);

/// Why a command ended without doing what it was asked.
#[derive(Debug, PartialEq, Eq)]
pub enum Why {
    /// The host has no such program, or may not run it: trying again changes nothing.
    CannotRun(String),
    Failed(String),
}

impl Ending {
    /// The most of the error output that is kept.
    const KEPT: usize = 4 * 1024;

    /// Nothing if the host gave no reason: the connection was lost, or all went well.
    pub fn why(&self) -> Option<Why> {
        let ending = self.lock();
        let exit = ending.0.filter(|exit| *exit != 0)?;
        let said = String::from_utf8_lossy(&ending.1);
        let last = said
            .lines()
            .map(|line| line.chars().filter(|c| !c.is_control()).take(256).collect())
            .rfind(|line: &String| !line.trim().is_empty())
            .unwrap_or_else(|| format!("exit status {exit}"));
        // What every shell answers for a program it cannot run or cannot find.
        Some(match exit {
            126 | 127 => Why::CannotRun(last),
            _ => Why::Failed(last),
        })
    }

    fn said(&self, bytes: &[u8]) {
        let said = &mut self.lock().1;
        said.extend_from_slice(bytes);
        let over = said.len().saturating_sub(Self::KEPT);
        said.drain(..over);
    }

    fn exited(&self, status: u32) {
        self.lock().0 = Some(status);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (Option<u32>, Vec<u8>)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Gives the command `CLOSE_GRACE` to end; then the connection is given up, whatever
/// input is still waiting to be sent. Closing the input does the same once the input
/// queued before it has been taken, which a host that stops reading can prevent: to be
/// sure, hang up (the binding always does when a session closes).
#[derive(Clone)]
pub struct HangUp(Arc<Asked>);
#[derive(Default)]
struct Asked {
    end: tokio::sync::Notify,
    check: tokio::sync::Notify,
}
impl HangUp {
    pub fn hang_up(&self) {
        self.0.end.notify_one();
    }
    /// Asks the host for a sign of life and ends the connection if none comes soon. For
    /// when the app has a reason to doubt it: it was away, or the network changed.
    /// Returns at once.
    pub fn check(&self) {
        self.0.check.notify_one();
    }
}

/// Connects and starts `route.command` on the host, within `timeout`; blocks the caller
/// meanwhile.
pub fn connect(route: &Route, timeout: Duration) -> Result<Connection, String> {
    connect_classified(route, timeout).map_err(|e| e.message())
}

#[derive(Debug)]
pub enum ConnectError {
    HostIdentity,
    Authorization,
    Configuration(String),
    Transport(String),
}

impl ConnectError {
    pub fn message(self) -> String {
        match self {
            Self::HostIdentity => "the host's key is not the pinned one".into(),
            Self::Authorization => "the host refused the key".into(),
            Self::Configuration(why) | Self::Transport(why) => why,
        }
    }
}

impl From<String> for ConnectError {
    fn from(why: String) -> Self {
        Self::Transport(why)
    }
}

fn relay_started(
    reply: Option<ChannelMsg>,
    early: &mut Vec<u8>,
    ending: &Ending,
) -> Result<bool, ConnectError> {
    match reply {
        Some(ChannelMsg::Success) => return Ok(true),
        Some(ChannelMsg::Failure) => {
            return Err(ConnectError::Configuration(
                "the host refused to run the relay".into(),
            ));
        }
        Some(ChannelMsg::Data { data }) => early.extend_from_slice(&data),
        Some(ChannelMsg::ExtendedData { data, .. }) => ending.said(&data),
        Some(ChannelMsg::Eof | ChannelMsg::Close) | None => {
            return Err(ConnectError::Transport(
                "the connection ended before the relay started".into(),
            ));
        }
        Some(_) => {}
    }
    Ok(false)
}

pub fn connect_classified(route: &Route, timeout: Duration) -> Result<Connection, ConnectError> {
    let pinned = PublicKey::from_openssh(route.host_key.trim()).map_err(|e| {
        ConnectError::Configuration(format!("the pinned host key is not a public key: {e}"))
    })?;
    if pinned.algorithm() != Algorithm::Ed25519 {
        return Err(ConnectError::Configuration(
            "the pinned host key is not ed25519, the only kind this build knows".into(),
        ));
    }
    let key = match &route.key {
        Key::File(file) => load_secret_key(file, None).map_err(|e| {
            ConnectError::Configuration(format!("the key file could not be read: {e}"))
        })?,
        Key::Seed(seed) => from_seed(seed).map_err(ConnectError::Configuration)?,
    };
    if key.algorithm() != Algorithm::Ed25519 {
        return Err(ConnectError::Configuration(
            "the key is not ed25519, the only kind this build knows".into(),
        ));
    }
    let (output, to_app) = std::io::pipe().map_err(|e| e.to_string())?;
    let (from_app, input) = std::io::pipe().map_err(|e| e.to_string())?;
    let (ready, started) = mpsc::channel();
    let hang_up = HangUp(Arc::default());
    let asked = hang_up.0.clone();
    let ending = Ending::default();
    let reported = ending.clone();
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
                Err(e) => return drop(ready.send(Err(e.to_string().into()))),
            };
            runtime.block_on(run(setup, ready, to_app, from_app, asked, reported));
        })
        .map_err(|e| format!("could not start a thread: {e}"))?;
    match started.recv_timeout(timeout + Duration::from_secs(1)) {
        Ok(Ok(())) => Ok(Connection {
            output,
            input,
            hang_up,
            ending,
        }),
        Ok(Err(why)) => Err(why),
        Err(_) => Err(ConnectError::Transport(
            "the host did not answer in time".into(),
        )),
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
    ready: mpsc::Sender<Result<(), ConnectError>>,
    mut to_app: PipeWriter,
    mut from_app: PipeReader,
    asked: Arc<Asked>,
    ending: Ending,
) {
    let refused = Arc::new(AtomicBool::new(false));
    let handler = Pinned {
        key: setup.pinned,
        refused: refused.clone(),
    };
    let started = tokio::time::timeout(setup.timeout, async {
        let config = Arc::new(Config {
            keepalive_interval: Some(QUIET),
            keepalive_max: 2,
            nodelay: true,
            ..Default::default()
        });
        let mut session = client::connect(config, setup.address.as_str(), handler)
            .await
            .map_err(|e| {
                if refused.load(Ordering::SeqCst) {
                    ConnectError::HostIdentity
                } else {
                    ConnectError::Transport(format!("could not connect: {e}"))
                }
            })?;
        let key = PrivateKeyWithHashAlg::new(Arc::new(setup.key), None);
        let auth = session
            .authenticate_publickey(setup.user, key)
            .await
            .map_err(|e| format!("could not authenticate: {e}"))?;
        if !auth.success() {
            return Err(ConnectError::Authorization);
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
            if relay_started(channel.wait().await, &mut early, &ending)? {
                break;
            }
        }
        Ok((session, channel, early))
    })
    .await;
    let (session, channel, early) = match started {
        Ok(Ok(s)) => s,
        Ok(Err(why)) => return drop(ready.send(Err(why))),
        Err(_) => {
            return drop(ready.send(Err(ConnectError::Transport(
                "the host did not answer in time".into(),
            ))));
        }
    };
    if ready.send(Ok(())).is_err() || to_app.write_all(&early).is_err() {
        return;
    }
    // The app's input, read on a thread of its own: a pipe read blocks.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let input_ended = asked.clone();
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
            input_ended.end.notify_one();
        });
    if reading.is_err() {
        return;
    }
    let (mut read_half, write_half) = channel.split();
    // Input in a task of its own, so waiting for window space never stops the output
    // being read. The end of input reaches the command once what came before is sent.
    let give_up = Arc::new(tokio::sync::Notify::new());
    let failed = give_up.clone();
    let sending = tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if write_half.data(&bytes[..]).await.is_err() {
                return failed.notify_one();
            }
        }
        let _ = write_half.eof().await;
    });
    // Once the app hangs up or ends the input, the command has a grace to end the
    // channel; then the connection is given up, even with input still unsent (a host
    // that stops reading) or a command still running (the host closes a channel only
    // once the command's output closes).
    let mut deadline: Option<tokio::time::Instant> = None;
    // The answer that a check waits for, and until when.
    let mut answer = None;
    let mut until = tokio::time::Instant::now();
    loop {
        let grace = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            message = read_half.wait() => match message {
                // Blocking here is bounded: the binding always reads what arrives.
                Some(ChannelMsg::Data { data }) => {
                    if to_app.write_all(&data).is_err() {
                        break;
                    }
                    until = tokio::time::Instant::now() + ANSWER;
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => ending.said(&data),
                Some(ChannelMsg::ExitStatus { exit_status }) => ending.exited(exit_status),
                // The exit status may come after the end of the output.
                Some(ChannelMsg::Eof) => {
                    let last = tokio::time::Instant::now() + LAST_WORD;
                    deadline = Some(deadline.map_or(last, |d| d.min(last)));
                }
                Some(ChannelMsg::Close) | None => break,
                Some(_) => {}
            },
            _ = give_up.notified() => break,
            _ = asked.end.notified(), if deadline.is_none() => {
                deadline = Some(tokio::time::Instant::now() + CLOSE_GRACE);
            }
            _ = asked.check.notified(), if answer.is_none() => {
                answer = Some(Box::pin(session.send_ping()));
                until = tokio::time::Instant::now() + ANSWER;
            }
            _ = async { answer.as_mut().expect("asked").await }, if answer.is_some() => {
                answer = None;
            }
            _ = tokio::time::sleep_until(until), if answer.is_some() => break,
            _ = grace => break,
        }
    }
    // The app sees the end of the output; the host sees the connection go.
    drop(to_app);
    drop(answer);
    sending.abort();
    let _ = session
        .disconnect(russh::Disconnect::ByApplication, "", "")
        .await;
}

#[cfg(test)]
mod tests;
