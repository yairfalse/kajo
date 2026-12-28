//! The key a phone makes, the host key asked for before it is pinned, and IPv6: against
//! OpenSSH's own sshd on `::1`.
use super::*;
use std::{
    fs,
    io::Read,
    net::TcpListener,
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

/// sshd on a free port, once it says that it listens there. That something answers is not
/// enough: another test can have the port for a moment. None if it was taken.
fn listening(dir: &Path) -> Option<(u16, Child)> {
    let free = TcpListener::bind("[::1]:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let log = dir.join("sshd.log");
    let mut child = Command::new("/usr/sbin/sshd")
        .args(["-D", "-e", "-f", "/dev/null", "-p", &port.to_string()])
        .args(["-o", "PermitUserRC=no", "-o", "ListenAddress=::1"])
        .args(["-o", "PidFile=none", "-o", "UsePAM=no"])
        .args(["-o", "StrictModes=no", "-o", "PasswordAuthentication=no"])
        .args(["-o", "KbdInteractiveAuthentication=no", "-o"])
        .arg(format!("HostKey={}", dir.join("host").display()))
        .arg("-o")
        .arg(format!(
            "AuthorizedKeysFile={}",
            dir.join("authorized_keys").display()
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let up = Instant::now();
    loop {
        let ended = child.try_wait().unwrap().is_some();
        let said = fs::read_to_string(&log).unwrap_or_default();
        if !ended && said.contains(&format!("Server listening on ::1 port {port}.")) {
            return Some((port, child));
        }
        if ended && said.contains("Address already in use") {
            return None;
        }
        if ended || up.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            panic!("sshd did not start: {said}");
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
    let (port, child) = (0..5)
        .find_map(|_| listening(&dir))
        .expect("no port for sshd");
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
        relay_started(Some(ChannelMsg::Failure), &mut Vec::new()),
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
