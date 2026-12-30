//! The key a phone makes, the host key asked for before it is pinned, and IPv6: against
//! OpenSSH's own sshd on `::1`.
use super::*;
use std::{
    fs,
    io::Read,
    net::{TcpListener, TcpStream},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Instant,
};

/// RFC 8032, test 1: a private key anyone can look up. It checks the arithmetic and is
/// never authorized on a test server, which runs as this user and gives a shell.
const SEED: [u8; 32] = [
    0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c, 0xc4,
    0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae, 0x7f, 0x60,
];
const SEED_LINE: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea";

#[test]
fn a_seed_gives_the_public_key_of_rfc_8032() {
    assert_eq!(public_line(&SEED), SEED_LINE);
}

struct Sshd {
    dir: PathBuf,
    port: u16,
    child: Child,
    user: String,
}
impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// This run's own key, from the system's random bytes: the only one a test server lets in.
fn secret() -> [u8; 32] {
    static MADE: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    *MADE.get_or_init(|| {
        let mut seed = [0; 32];
        fs::File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut seed)
            .unwrap();
        seed
    })
}

/// Starts sshd on a port that was free, or nothing if another took it meanwhile.
fn started(dir: &Path) -> Option<(u16, Child)> {
    let port = TcpListener::bind("[::1]:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log = fs::File::create(dir.join("sshd.log")).unwrap();
    let mut child = Command::new("/usr/sbin/sshd")
        .args(["-D", "-e", "-f", "/dev/null", "-p", &port.to_string()])
        .args([
            "-o",
            "PermitUserRC=no",
            "-o",
            "ListenAddress=::1",
            "-o",
            "PidFile=none",
        ])
        .args(["-o", "UsePAM=no", "-o", "StrictModes=no"])
        .args([
            "-o",
            "PasswordAuthentication=no",
            "-o",
            "KbdInteractiveAuthentication=no",
        ])
        .arg("-o")
        .arg(format!("HostKey={}", dir.join("host").display()))
        .arg("-o")
        .arg(format!(
            "AuthorizedKeysFile={}",
            dir.join("authorized_keys").display()
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let up = Instant::now();
    // Its own word: a connection could reach whoever took the port first.
    loop {
        let log = fs::read_to_string(dir.join("sshd.log")).unwrap_or_default();
        if log.contains("Server listening on") {
            return Some((port, child));
        }
        let ended = child.try_wait().unwrap().is_some();
        if ended && log.contains("Address already in use") {
            return None;
        }
        if ended || up.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            panic!("sshd did not start: {log}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// sshd as this user on `[::1]`, with its own host key, accepting only `authorized`.
fn sshd(name: &str, authorized: &str) -> Sshd {
    assert!(
        !authorized.contains(SEED_LINE),
        "a test server must not let in a key whose private half is public"
    );
    let dir = std::env::temp_dir().join(format!("kajo-ssh-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "kajo-test", "-f"])
        .arg(dir.join("host"))
        .status()
        .unwrap();
    assert!(made.success());
    fs::write(dir.join("authorized_keys"), format!("{authorized}\n")).unwrap();
    // The port is free only until someone else takes it. Then try another one.
    let (port, child) = (0..5)
        .find_map(|_| started(&dir))
        .expect("sshd found no free port");
    let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap();
    Sshd {
        dir,
        port,
        child,
        user: user.trim().to_owned(),
    }
}

fn route(s: &Sshd, key: Key, host_key: String) -> Route {
    Route {
        address: format!("[::1]:{}", s.port),
        user: s.user.clone(),
        key,
        host_key,
        command: "printf KAJO_OK".into(),
    }
}

#[test]
fn over_ipv6_the_host_key_is_reported_and_a_seed_key_runs_the_command() {
    let s = sshd("seed", &public_line(&secret()));
    let reported = host_key(&format!("[::1]:{}", s.port), Duration::from_secs(5)).unwrap();
    let on_disk = fs::read_to_string(s.dir.join("host.pub")).unwrap();
    let mut parts = on_disk.split_whitespace();
    assert_eq!(
        reported.line,
        format!("{} {}", parts.next().unwrap(), parts.next().unwrap())
    );
    // The fingerprint as OpenSSH prints it: `256 SHA256:… comment (ED25519)`.
    let printed = Command::new("ssh-keygen")
        .arg("-lf")
        .arg(s.dir.join("host.pub"))
        .output()
        .unwrap();
    let printed = String::from_utf8(printed.stdout).unwrap();
    assert_eq!(
        Some(reported.fingerprint.as_str()),
        printed.split_whitespace().nth(1)
    );

    let mut connection = connect(
        &route(&s, Key::Seed(secret()), reported.line),
        Duration::from_secs(5),
    )
    .unwrap();
    let mut said = String::new();
    connection.output.read_to_string(&mut said).unwrap();
    assert_eq!(said, "KAJO_OK");
    // The host's log says who it let in: the refusal test below reads the same log.
    let log = fs::read_to_string(s.dir.join("sshd.log")).unwrap();
    assert!(log.contains("Accepted publickey"), "{log}");
}

#[test]
fn a_refusal_to_run_the_relay_is_not_a_transport_failure() {
    assert!(matches!(
        relay_started(
            Some(ChannelMsg::Failure),
            &mut Vec::new(),
            &Ending::default()
        ),
        Err(ConnectError::Configuration(_))
    ));
}

#[test]
fn a_key_the_host_does_not_know_is_refused() {
    let s = sshd("unknown", &public_line(&secret()));
    let pinned = host_key(&format!("[::1]:{}", s.port), Duration::from_secs(5))
        .unwrap()
        .line;
    let other = connect(
        &route(&s, Key::Seed([7; 32]), pinned),
        Duration::from_secs(5),
    );
    assert_eq!(other.err().as_deref(), Some("the host refused the key"));
}

#[test]
fn a_host_whose_key_is_not_the_pinned_one_is_refused_before_anything_is_sent() {
    let s = sshd("other-host", &public_line(&secret()));
    // A valid but unsupported pin is a local configuration problem, not
    // an outage. Generate it in the server's disposable fixture directory.
    let path = s.dir.join("unsupported");
    assert!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ecdsa", "-N", "", "-f"])
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let unsupported = fs::read_to_string(path.with_extension("pub")).unwrap();
    assert!(matches!(
        connect_classified(
            &route(&s, Key::Seed(secret()), unsupported),
            Duration::from_secs(5)
        ),
        Err(ConnectError::Configuration(_))
    ));
    // A real ed25519 key, the phone's own, but not this host's: the right user key
    // and an authorized line do not help.
    let not_this_host = public_line(&SEED);
    let refused = connect(
        &route(&s, Key::Seed(secret()), not_this_host),
        Duration::from_secs(5),
    );
    assert_eq!(
        refused.err().as_deref(),
        Some("the host's key is not the pinned one")
    );
    // Nothing was authenticated: the host never saw a key from this client.
    let log = fs::read_to_string(s.dir.join("sshd.log")).unwrap();
    assert!(!log.contains("Accepted publickey"), "{log}");
}

#[test]
fn a_host_that_is_not_there_says_so() {
    let port = TcpListener::bind("[::1]:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let why = host_key(&format!("[::1]:{port}"), Duration::from_secs(5))
        .err()
        .unwrap();
    assert!(why.starts_with("could not connect"), "{why}");
}

#[test]
fn canonical_addresses_are_idempotent() {
    for typed in [
        "BOXI.EXAMPLE.",
        "192.0.2.7:8022",
        "0:0:0:0:0:0:0:1",
        "[2001:0DB8:0:0:0:0:0:7]:2222",
    ] {
        let once = address(typed).unwrap();
        assert_eq!(address(&once).as_deref(), Ok(once.as_str()), "{typed}");
    }
}

#[test]
fn a_typed_address_gets_its_port_and_ipv6_its_brackets() {
    for (typed, wanted) in [
        ("boxi", "boxi:22"),
        (" boxi.example:2222 ", "boxi.example:2222"),
        ("BOXI.EXAMPLE", "boxi.example:22"),
        ("boxi.example.", "boxi.example:22"),
        ("192.0.2.7", "192.0.2.7:22"),
        ("192.0.2.7:8022", "192.0.2.7:8022"),
        ("2001:db8::7", "[2001:db8::7]:22"),
        ("2001:0DB8:0:0:0:0:0:7", "[2001:db8::7]:22"),
        ("[2001:db8::7]", "[2001:db8::7]:22"),
        ("[2001:db8::7]:2222", "[2001:db8::7]:2222"),
        ("::1", "[::1]:22"),
        ("0:0:0:0:0:0:0:1", "[::1]:22"),
    ] {
        assert_eq!(address(typed).as_deref(), Ok(wanted), "{typed}");
    }
    for typed in [
        "",
        "boxi:",
        "boxi:0",
        "boxi:70000",
        "[2001:db8::7",
        "[boxi]:22",
        "[2001:db8::7]22",
        "bo xi",
        "user@boxi",
        "boxi;rm",
        ".",
        "boxi..",
        ":22",
    ] {
        assert!(address(typed).is_err(), "{typed}");
    }
}

/// Carries bytes between the app and `port`, and can stop doing so without a word, as a
/// network does. `slow` waits before each piece from the host.
struct Network {
    port: u16,
    silent: Arc<AtomicBool>,
}
impl Network {
    fn to(port: u16, slow: Duration) -> Self {
        let here = TcpListener::bind("[::1]:0").unwrap();
        let network = Self {
            port: here.local_addr().unwrap().port(),
            silent: Arc::default(),
        };
        let silent = network.silent.clone();
        thread::spawn(move || {
            let app = here.accept().unwrap().0;
            let host = TcpStream::connect(("::1", port)).unwrap();
            let carry = |mut from: TcpStream, mut to: TcpStream, wait: Duration| {
                let silent = silent.clone();
                thread::spawn(move || {
                    let mut piece = [0; 16 * 1024];
                    while let Ok(n @ 1..) = from.read(&mut piece) {
                        thread::sleep(wait);
                        // What is lost here is never made up for, and nothing is closed.
                        if !silent.load(Ordering::SeqCst) && to.write_all(&piece[..n]).is_err() {
                            break;
                        }
                    }
                })
            };
            let up = carry(
                app.try_clone().unwrap(),
                host.try_clone().unwrap(),
                Duration::ZERO,
            );
            let _ = carry(host, app, slow).join();
            let _ = up.join();
        });
        network
    }
}

/// Runs `command` through a network of its own.
fn through(name: &str, command: &str, slow: Duration) -> (Sshd, Network, Connection) {
    let s = sshd(name, &public_line(&secret()));
    let offered = host_key(&format!("[::1]:{}", s.port), Duration::from_secs(5)).unwrap();
    let network = Network::to(s.port, slow);
    let mut route = route(&s, Key::Seed(secret()), offered.line);
    route.address = format!("[::1]:{}", network.port);
    route.command = command.into();
    let connection = connect(&route, Duration::from_secs(10)).unwrap();
    (s, network, connection)
}

/// How long until the output ends, at most ten seconds.
fn ends(mut output: PipeReader) -> Option<Duration> {
    let (tell, ended) = mpsc::channel();
    let start = Instant::now();
    thread::spawn(move || {
        let _ = std::io::copy(&mut output, &mut std::io::sink());
        let _ = tell.send(start.elapsed());
    });
    ended.recv_timeout(Duration::from_secs(10)).ok()
}

#[test]
fn a_silent_network_ends_the_connection_soon_and_sooner_when_asked() {
    for asked in [false, true] {
        let (_s, network, c) = through(&format!("silent{asked}"), "cat", Duration::ZERO);
        network.silent.store(true, Ordering::SeqCst);
        if asked {
            c.hang_up.check();
        }
        let took = ends(c.output).expect("it never ended");
        let (least, most) = match asked {
            true => (ANSWER, 2 * QUIET),
            false => (2 * QUIET, 6 * QUIET),
        };
        assert!(
            took >= least.mul_f32(0.9) && took < most,
            "{asked}: {took:?}"
        );
    }
}

#[test]
fn a_connection_that_answers_stays() {
    let (_s, _network, mut c) = through("answers", "cat", Duration::ZERO);
    for _ in 0..3 {
        c.hang_up.check();
        c.hang_up.check();
        thread::sleep(ANSWER);
    }
    // Quiet for longer than a silent one lasts.
    thread::sleep(4 * QUIET);
    c.input.write_all(b"still here").unwrap();
    let mut said = [0; 10];
    c.output.read_exact(&mut said).unwrap();
    assert_eq!(&said, b"still here");
}

#[test]
fn on_a_slow_connection_the_answer_may_wait_behind_the_output() {
    // About a second and a half for all of it, in pieces that never take long.
    let command = "head -c 500000 /dev/zero; cat";
    let (_s, _network, mut c) = through("behind", command, Duration::from_millis(50));
    c.hang_up.check();
    let start = Instant::now();
    let mut all = vec![0; 500_000];
    c.output.read_exact(&mut all).unwrap();
    assert!(start.elapsed() > ANSWER, "too fast to show anything");
    c.input.write_all(b"still here").unwrap();
    let mut said = [0; 10];
    c.output.read_exact(&mut said).unwrap();
    assert_eq!(&said, b"still here");
}

#[test]
fn a_command_that_ended_badly_says_why() {
    let long = format!("printf %0{}d 7 >&2; echo; echo ' ' >&2; exit 3", 9000);
    for (n, command, why) in [
        // The shell's own words differ; that they name the program is what helps.
        (0, "exec no-such-kajo-host rpc", None),
        (
            1,
            "echo first >&2; printf 'no \\033[31mstore\\n\\n' >&2; exit 1",
            Some(Why::Failed("no [31mstore".into())),
        ),
        (2, "exit 4", Some(Why::Failed("exit status 4".into()))),
        (3, &long, Some(Why::Failed("0".repeat(256)))),
    ] {
        let (_s, _network, connection) = through(&format!("why{n}"), command, Duration::ZERO);
        assert!(ends(connection.output).is_some(), "{command}: goes on");
        let said = connection.ending.why();
        assert!(connection.ending.lock().1.len() <= Ending::KEPT);
        match (n, said) {
            (0, Some(Why::CannotRun(said))) => {
                assert!(said.contains("no-such-kajo-host"), "{said}")
            }
            (_, said) => assert_eq!(said, why, "{command}"),
        }
    }
    let (_s, _network, connection) =
        through("why-not", "echo a warning >&2; echo done", Duration::ZERO);
    assert!(ends(connection.output).is_some());
    assert_eq!(connection.ending.why(), None, "nothing went wrong");
}

#[test]
fn the_reason_is_there_as_soon_as_the_output_has_ended() {
    // Both outputs close first, which ends them for the app; the status comes later.
    let (_s, _network, connection) = through(
        "last-word",
        "echo too late >&2; exec 1>&- 2>&-; sleep 0.2; exit 9",
        Duration::ZERO,
    );
    assert!(ends(connection.output).is_some());
    assert_eq!(
        connection.ending.why(),
        Some(Why::Failed("too late".into()))
    );
}
