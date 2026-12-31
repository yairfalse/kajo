//! Wire-level acceptance with real processes: no simulated PTY or screen oracle.
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
struct Peer {
    initial_bytes: usize,
    c: Child,
    w: Option<ChildStdin>,
    r: ChildStdout,
    /// The sequence of the last frame.
    seq: u64,
}
impl Drop for Peer {
    fn drop(&mut self) {
        drop(self.w.take());
        let _ = self.c.kill();
        let _ = self.c.wait();
    }
}
impl Peer {
    fn send(&mut self, k: u8, b: &[u8]) -> R<()> {
        self.say(k, 0, b)
    }
    fn say(&mut self, k: u8, seq: u64, b: &[u8]) -> R<()> {
        let w = self.w.as_mut().unwrap();
        w.write_all(b"KPT1")?;
        w.write_all(&[k])?;
        w.write_all(&seq.to_le_bytes())?;
        w.write_all(&(b.len() as u32).to_le_bytes())?;
        w.write_all(b)?;
        w.flush()?;
        Ok(())
    }
    fn readable(&self, timeout_ms: i32) -> R<bool> {
        use std::os::fd::AsRawFd;
        let mut poll = libc::pollfd {
            fd: self.r.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        match unsafe { libc::poll(&mut poll, 1, timeout_ms) } {
            -1 => Err(std::io::Error::last_os_error().into()),
            n => Ok(n > 0),
        }
    }
    fn get(&mut self) -> R<(u8, Vec<u8>)> {
        if !self.readable(8000)? {
            return Err("timeout waiting for a protocol frame".into());
        }
        let mut h = [0; 17];
        self.r.read_exact(&mut h)?;
        assert_eq!(&h[..4], b"KPT1");
        self.seq = u64::from_le_bytes(h[5..13].try_into()?);
        let n = u32::from_le_bytes(h[13..].try_into()?) as usize;
        assert!(n <= 4194304);
        let mut b = vec![0; n];
        self.r.read_exact(&mut b)?;
        Ok((h[4], b))
    }
    fn until(&mut self, k: u8) -> R<Vec<u8>> {
        for _ in 0..128 {
            let (t, b) = self.get()?;
            if t == k {
                return Ok(b);
            }
            if t == 0 {
                return Err(String::from_utf8_lossy(&b).into_owned().into());
            }
        }
        Err("no expected reply".into())
    }
}
struct Lab {
    d: PathBuf,
    bin: String,
}
impl Lab {
    fn cmd(&self) -> Command {
        let mut c = Command::new(&self.bin);
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/sh")
            .env("HOME", &self.d)
            .env("LANG", "C.UTF-8")
            .env("KAJO_HOST_HOME", self.d.join("store"));
        c
    }
    fn cli(&self, args: &[&str]) -> R<String> {
        let o = self.cmd().args(args).output()?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned().into());
        }
        Ok(String::from_utf8(o.stdout)?.trim().to_owned())
    }
    fn attach(&self, id: &str, mode: &str) -> R<Peer> {
        let mut p = self.open(id, mode)?;
        p.until(19)?;
        p.initial_bytes = p.until(12)?.len() + 17;
        p.until(10)?;
        Ok(p)
    }
    /// Asks the relay for an attachment and reads nothing yet.
    fn open(&self, id: &str, mode: &str) -> R<Peer> {
        self.relay(id, mode, "rpc")
    }
    fn relay(&self, id: &str, mode: &str, relay: &str) -> R<Peer> {
        self.relayed(id, mode, relay, 0)
    }
    /// `said` is what the viewer says of itself beside its first frame.
    fn relayed(&self, id: &str, mode: &str, relay: &str, said: u64) -> R<Peer> {
        let mut c = self
            .cmd()
            .arg(relay)
            .stderr(Stdio::null())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut p = Peer {
            initial_bytes: 0,
            seq: 0,
            w: c.stdin.take(),
            r: c.stdout.take().unwrap(),
            c,
        };
        let attach = serde_json::to_vec(&["attach", id, mode])?;
        let first = kajo_client_core::protocol::frame(19, said, &attach);
        p.w.as_mut().unwrap().write_all(&first)?;
        Ok(p)
    }
    fn file(&self, name: &str) -> R<String> {
        let t = Instant::now();
        loop {
            if let Ok(s) = fs::read_to_string(self.d.join(name))
                && !s.trim().is_empty()
            {
                return Ok(s);
            }
            if t.elapsed() > Duration::from_secs(5) {
                return Err(format!("missing {name}").into());
            }
            thread::sleep(Duration::from_millis(10))
        }
    }
}
struct Cleanup<'a>(&'a Lab, &'a str);
impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = self.0.cli(&["stop", self.1]);
        let _ = self.0.cli(&["remove", self.1]);
    }
}
#[cfg(target_os = "linux")]
#[test]
fn pane_relay_never_executes_a_queued_return_after_an_input_refusal() -> R<()> {
    use kajo_client_core::protocol::{ACK, ERR, INPUT, KEY};
    let l = lab("pf")?;
    let id = l.cli(&["create", "fence", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.relay(&id, "control", "pane-rpc")?;
    assert_eq!(p.until(ACK)?, b"controller");
    p.send(INPUT, b"echo unsafe > executed")?;
    p.send(KEY, b"invalid")?;
    p.send(INPUT, b"\r")?;
    assert!(String::from_utf8(p.until(ERR)?)?.contains("unknown key"));
    drop(p.w.take());
    assert!(p.c.wait()?.success());
    let mut next = l.attach(&id, "control")?;
    next.send(INPUT, b"\x15echo ready > barrier\r")?;
    assert_eq!(l.file("barrier")?.trim(), "ready");
    assert!(!l.d.join("executed").exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_desk_pane_takes_a_terminal_back_without_the_keys_it_had_on_the_way() -> R<()> {
    use kajo_client_core::protocol::{ACK, ACQUIRE, ERR, INPUT, RENEW, TAKE_OVER};
    let l = lab("pfo")?;
    let id = l.cli(&["create", "back", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut phone = l.attach(&id, "control")?;
    // Opened while the phone types: shown, and said why it cannot be typed in.
    let mut desk = l.relay(&id, "control", "pane-rpc")?;
    assert_eq!(desk.until(ACK)?, b"observer");
    let why = String::from_utf8(desk.until(ERR)?)?;
    assert!(why.contains("controller busy"), "{why}");
    // What the relay can do is still answered: a pane that waits for that would take a later
    // refusal for the answer.
    desk.send(FEATURES, &[])?;
    desk.until(FEATURES)?;
    // Asking is not enough for a pane that lost control: a key may stand before it.
    desk.send(ACQUIRE, &[])?;
    desk.send(INPUT, b"echo desk > early\r")?;
    assert_eq!(desk.until(ERR)?, b"queued input not sent");
    desk.send(ACQUIRE, TAKE_OVER)?;
    assert_eq!(desk.until(ACK)?, b"controller");
    desk.send(INPUT, b"echo -n desk >> typed\r")?;
    settles_to(&l, "typed", "desk")?;
    // The phone takes it; what the desk has on its way is dropped, and only that.
    phone.send(RENEW, &[])?;
    assert_eq!(phone.until(ACK)?, b"observer");
    phone.until(ERR)?;
    phone.send(ACQUIRE, TAKE_OVER)?;
    assert_eq!(phone.until(ACK)?, b"controller");
    desk.send(INPUT, b"echo -n lost >> typed")?;
    desk.send(INPUT, b"\r")?;
    desk.send(ACQUIRE, TAKE_OVER)?;
    desk.send(INPUT, b"\x15echo -n back >> typed\r")?;
    settles_to(&l, "typed", "deskback")?;
    assert!(!l.d.join("early").exists());
    drop(desk.w.take());
    assert!(desk.c.wait()?.success());
    Ok(())
}

#[test]
fn a_lasting_shell_has_the_environment_of_whoever_asked_for_it() -> R<()> {
    let l = lab("env")?;
    let made = (l.cmd())
        .envs([("SSH_AUTH_SOCK", "/run/agent"), ("MINE", "a b")])
        .envs([("KAJO_PANE_TOKEN", "other"), ("KAJO_ATTENTION_TOKEN", "o")])
        .envs([("SSH_CONNECTION", "1 2 3 4"), ("TMUX", "/tmp/t,1,0")])
        .envs([("KITTY_WINDOW_ID", "3"), ("WEZTERM_PANE", "4")])
        .envs([("WEZTERM_UNIX_SOCKET", "/tmp/w")])
        .envs([("TERM", "dumb"), ("TERM_PROGRAM", "Other"), ("PWD", "/")])
        .args(["create", "env", l.d.to_str().unwrap()])
        .output()?;
    assert!(made.status.success(), "{made:?}");
    let id = String::from_utf8(made.stdout)?.trim().to_owned();
    let _cleanup = Cleanup(&l, &id);
    let mut desk = l.attach(&id, "control")?;
    desk.send(5, b"env > seen; echo yes > done\r")?;
    l.file("done")?;
    let seen = l.file("seen")?;
    let of = |name: &str| {
        (seen.lines().filter_map(|line| line.split_once('=')))
            .find_map(|(key, value)| (key == name).then_some(value))
    };
    assert_eq!(of("SSH_AUTH_SOCK"), Some("/run/agent"));
    assert_eq!(of("MINE"), Some("a b"));
    assert_eq!(of("TERM"), Some("xterm-256color"));
    assert_eq!(of("TERM_PROGRAM"), Some("Kajo"));
    assert_eq!(of("PWD"), fs::canonicalize(&l.d)?.to_str());
    for gone in [
        "KAJO_PANE_TOKEN",
        "KAJO_ATTENTION_TOKEN",
        "SSH_CONNECTION",
        "TMUX",
        "KITTY_WINDOW_ID",
        "WEZTERM_PANE",
        "WEZTERM_UNIX_SOCKET",
    ] {
        assert_eq!(of(gone), None, "{gone}");
    }
    Ok(())
}

/// What stands before the rows in an answer to a reader.
#[cfg(target_os = "linux")]
fn look(pane: &mut Peer, act: serde_json::Value) -> R<serde_json::Value> {
    use kajo_client_core::protocol::LOOK;
    pane.send(LOOK, act.to_string().as_bytes())?;
    let answer = pane.until(LOOK)?;
    let (length, rest) = answer.split_first_chunk().ok_or("no answer")?;
    let head = &rest[..u32::from_le_bytes(*length) as usize];
    Ok(serde_json::from_slice(head)?)
}

#[cfg(target_os = "linux")]
#[test]
fn a_desk_pane_hears_the_title_the_bell_and_the_cursor() -> R<()> {
    use kajo_client_core::protocol::{ACK, END, ERR, INPUT, SIGNS};
    let l = lab("pfh")?;
    let id = l.cli(&["create", "signs", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut desk = l.relay(&id, "control", "pane-rpc")?;
    // Beside the screens, and beside the notice that somebody else has control.
    let hear = |desk: &mut Peer| -> R<serde_json::Value> {
        loop {
            if let (SIGNS, said) = desk.get()? {
                return Ok(serde_json::from_slice(&said)?);
            }
        }
    };
    // A bell counts from when the tab is open. So by then it knows what rang before.
    let mut first = serde_json::Value::Null;
    loop {
        match desk.get()? {
            (SIGNS, said) => first = serde_json::from_slice(&said)?,
            (ACK, _) => break,
            _ => (),
        }
    }
    assert_eq!((&first["title"], &first["bells"]), (&"".into(), &0.into()));
    desk.send(INPUT, b"printf '\\033]2;building\\007\\007\\033[5 q'\r")?;
    let mut said = hear(&mut desk)?;
    while said["bells"] == 0 || said["title"] != "building" || said["shape"] != "Bar" {
        said = hear(&mut desk)?;
    }
    assert_eq!(
        (&said["bells"], &said["steady"]),
        (&1.into(), &false.into())
    );
    // The shell's own number, so that a tab beside this one can start where it is.
    let shell = said["shell"].as_u64().ok_or("no shell")?;
    desk.send(
        INPUT,
        b"mkdir -p sub/way; cd sub/way; echo $$ > ../../number; pwd > ../../moved\r",
    )?;
    l.file("moved")?;
    assert_eq!(l.file("number")?.trim(), shell.to_string());
    let there = fs::read_link(format!("/proc/{shell}/cwd"))?;
    assert_eq!(there, l.d.canonicalize()?.join("sub/way"));
    // One that comes later learns how it stands, though it has no control.
    let mut late = l.relay(&id, "control", "pane-rpc")?;
    assert_eq!(hear(&mut late)?, said);
    // It is no part of the screens' order, so both still end as they should, and know all.
    desk.send(INPUT, b"printf '\\033]2;done\\007'; exit\r")?;
    for pane in [&mut desk, &mut late] {
        let mut title = String::new();
        loop {
            match pane.get()? {
                (END, _) => break,
                // The second was also told, at some point, that the first has control.
                (ERR, why) => assert!(String::from_utf8(why)?.contains("controller busy")),
                (SIGNS, said) => {
                    let said: serde_json::Value = serde_json::from_slice(&said)?;
                    title = said["title"].as_str().unwrap_or_default().into();
                }
                _ => (),
            }
        }
        assert_eq!(title, "done");
        drop(pane.w.take());
        assert!(pane.c.wait()?.success());
    }
    // Whoever opens it after that sees the last screen, and the title that belongs to it.
    let mut after = l.relay(&id, "control", "pane-rpc")?;
    assert_eq!(hear(&mut after)?["title"], "done");
    while after.get()?.0 != END {}
    assert!(after.c.wait()?.success());
    // The number may be another program's by now.
    let inc = id.split(':').nth(2).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let (kind, said) = raw(&l, &id, SIGNS, inc, &[0; 32], &[])?;
        assert_eq!(kind, SIGNS, "{said}");
        let said: serde_json::Value = serde_json::from_str(&said)?;
        if said["shell"].is_null() {
            break;
        }
        // The system can report that a program ended just after its terminal closed.
        assert!(Instant::now() < until, "{said}");
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_desk_pane_hears_that_the_shell_ended_while_something_holds_its_terminal() -> R<()> {
    use kajo_client_core::protocol::{END, INPUT, SIGNS};
    let l = lab("pfq")?;
    let id = l.cli(&["create", "held", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut desk = l.relay(&id, "control", "pane-rpc")?;
    let said: serde_json::Value = serde_json::from_slice(&desk.until(SIGNS)?)?;
    assert!(said["shell"].is_u64(), "{said}");
    // From here on this side is silent, as one that only watches. The job never is.
    let job =
        "(trap '' HUP; for n in 1 2 3 4 5 6 7 8 9 10; do echo $n; sleep .2; done; echo x > left)";
    desk.send(INPUT, format!("{job} & exit\r").as_bytes())?;
    loop {
        if let (SIGNS, said) = desk.get()? {
            let said: serde_json::Value = serde_json::from_slice(&said)?;
            if said["shell"].is_null() {
                break;
            }
        }
    }
    // Before the terminal itself ended.
    assert!(!l.d.join("left").exists());
    desk.until(END)?;
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn as_many_desk_panes_as_there_can_be_leave_room_for_the_one_that_types() -> R<()> {
    use kajo_client_core::protocol::{ACK, INPUT, SIGNS};
    let l = lab("pfm")?;
    let id = l.cli(&["create", "many", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut panes = Vec::new();
    for _ in 0..12 {
        let mut pane = l.relay(&id, "control", "pane-rpc")?;
        // Open, and the first one has control before the next one asks. The host can also give
        // every one of them what it follows beside the screen.
        let (mut open, mut signs) = (false, false);
        while !(open && signs) {
            let kind = pane.get()?.0;
            (open, signs) = (open || kind == ACK, signs || kind == SIGNS);
        }
        panes.push(pane);
    }
    for n in 0..3 {
        panes[0].send(INPUT, format!("echo {n} > typed-{n}\r").as_bytes())?;
        assert_eq!(l.file(&format!("typed-{n}"))?.trim(), n.to_string());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_desk_pane_gives_a_program_whole_keys_and_the_mouse_as_it_asks() -> R<()> {
    use kajo_client_core::protocol::{END, ERR, HAND, INPUT, SIGNS};
    use serde_json::json;
    let l = lab("pfw")?;
    let id = l.cli(&["create", "hand", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut desk = l.relay(&id, "control", "pane-rpc")?;
    let titled = |desk: &mut Peer, title: &str| -> R<()> {
        loop {
            let said: serde_json::Value = serde_json::from_slice(&desk.until(SIGNS)?)?;
            assert_eq!(said["hand"], true);
            if said["title"] == title {
                return Ok(());
            }
        }
    };
    titled(&mut desk, "")?;
    let enter = json!({"Press": {"code": 36, "mods": 1, "consumed": 0, "text": "", "plain": 13,
        "action": 1, "otherwise": {"Text": b"\r"}}});
    let mouse = |button: u8| json!({"Mouse": {"button": button, "up": false, "x": 3, "y": 2}});
    let hand = |desk: &mut Peer, hand: &serde_json::Value| -> R<()> {
        desk.send(HAND, &serde_json::to_vec(hand)?)
    };
    let asks = "\\033[>5u\\033[?1000h\\033[?1006h\\033]2;asks\\007";
    let leaves = "\\033[<u\\033[?1000l\\033]2;left\\007";
    let program = format!(
        "stty raw -echo; printf '{asks}'; head -c 16 > heard; stty sane; printf '{leaves}'\r"
    );
    desk.send(INPUT, program.as_bytes())?;
    titled(&mut desk, "asks")?;
    for event in [&enter, &mouse(35), &mouse(0)] {
        hand(&mut desk, event)?;
    }
    titled(&mut desk, "left")?;
    assert_eq!(l.file("heard")?, "\x1b[13;2u\x1b[<0;3;2M");
    // The shell asks for neither. What comes late is Return again, and nothing.
    desk.send(INPUT, b"echo on > typed")?;
    for event in [&mouse(0), &mouse(64), &enter] {
        hand(&mut desk, event)?;
    }
    assert_eq!(l.file("typed")?.trim(), "on");
    // Nor does moving the mouse over a shell that ends cost the end.
    desk.send(INPUT, b"exit\r")?;
    let mut up = enter.clone();
    up["Press"]["action"] = 0.into();
    up["Press"]["otherwise"] = serde_json::Value::Null;
    for _ in 0..50 {
        if hand(&mut desk, &mouse(35)).is_err() || hand(&mut desk, &up).is_err() {
            break;
        }
    }
    // Nor is letting go of Return, which the shell did get, input that was lost.
    loop {
        match desk.get()? {
            (END, _) => break,
            (ERR, why) => return Err(String::from_utf8(why)?.into()),
            _ => (),
        }
    }
    let _ = hand(&mut desk, &up);
    drop(desk.w.take());
    while let Ok((kind, said)) = desk.get() {
        assert_ne!(kind, ERR, "{}", String::from_utf8_lossy(&said));
    }
    Ok(())
}

/// Reading apart and whole keys are between a pane and its owner. A phone may not rely on them.
#[test]
fn another_computer_cannot_ask_for_a_reader_or_send_whole_keys() -> R<()> {
    use kajo_client_core::protocol::{ACK, ERR, HAND, INPUT, LOOK};
    let l = lab("pfn")?;
    let id = l.cli(&["create", "far", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut phone = l.relay(&id, "control", "rpc")?;
    assert_eq!(phone.until(ACK)?, b"controller");
    for (op, data) in [(LOOK, "\"Stay\""), (HAND, "{\"Wheel\":1}")] {
        phone.send(op, data.as_bytes())?;
        assert_eq!(phone.until(ERR)?, b"operation denied for attachment");
    }
    phone.send(INPUT, b"printf on >> typed\r")?;
    settles_to(&l, "typed", "on")
}

#[cfg(target_os = "linux")]
#[test]
fn a_desk_pane_reads_back_while_another_device_types() -> R<()> {
    use kajo_client_core::protocol::{ACK, ERR, INPUT};
    use serde_json::json;
    let l = lab("pfl")?;
    let id = l.cli(&["create", "read", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut phone = l.attach(&id, "control")?;
    phone.send(INPUT, b"seq -f 'line %g.' 300; echo -n one >> typed\r")?;
    settles_to(&l, "typed", "one")?;
    let mut desk = l.relay(&id, "control", "pane-rpc")?;
    assert_eq!(desk.until(ACK)?, b"observer");
    assert!(String::from_utf8(desk.until(ERR)?)?.contains("controller busy"));
    // At the running screen there is nothing to read apart.
    assert_eq!(look(&mut desk, json!("Stay"))?["reading"], false);
    let up = look(&mut desk, json!({"Place": 50 * kajo_host::ROW}))?;
    assert_eq!(
        (&up["reading"], &up["place"][0]),
        (&json!(true), &json!(50))
    );
    let mut found = look(&mut desk, json!({"Find": ["line 7.", true]}))?;
    while found["searching"] == true {
        found = look(&mut desk, json!("Stay"))?;
    }
    assert_eq!(found["matches"]["total"], 1, "{found}");
    look(&mut desk, json!("All"))?;
    let copied = look(&mut desk, json!("Copy"))?["copied"].clone();
    let copied = copied.as_str().ok_or("nothing copied")?;
    assert!(copied.contains("line 1.\nline 2.\n") && copied.contains("line 300."));
    // The phone still has control, and its output does not move the desk.
    let before = look(&mut desk, json!({"Place": 50 * kajo_host::ROW}))?;
    phone.send(INPUT, b"seq 20; echo -n two >> typed\r")?;
    settles_to(&l, "typed", "onetwo")?;
    let after = look(&mut desk, json!("Stay"))?;
    assert!(after["place"][0].as_u64() >= before["place"][0].as_u64().map(|up| up + 20));
    assert_eq!(look(&mut desk, json!({ "Home": false }))?["place"][0], 0);
    // Nothing selected and the search closed: the running screen again, as everybody has it.
    look(&mut desk, json!("Clear"))?;
    let rest = look(&mut desk, json!({"Find": ["", true]}))?;
    assert_eq!(rest["reading"], false);
    drop(desk.w.take());
    assert!(desk.c.wait()?.success());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn pane_relay_confirms_detach_when_pty_eof_already_revoked_control() -> R<()> {
    use kajo_client_core::protocol::{ACK, END, INPUT};
    let l = lab("pfe")?;
    let id = l.cli(&["create", "exit", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.relay(&id, "control", "pane-rpc")?;
    assert_eq!(p.until(ACK)?, b"controller");
    p.send(INPUT, b"exit\r")?;
    p.until(END)?;
    drop(p.w.take());
    assert!(p.c.wait()?.success());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn pane_relay_losing_a_renewal_before_stop_is_not_a_failed_keystroke() -> R<()> {
    use kajo_client_core::protocol::{ACK, END, RENEW};
    let l = lab("pfr")?;
    let id = l.cli(&["create", "heartbeat", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.relay(&id, "control", "pane-rpc")?;
    assert_eq!(p.until(ACK)?, b"controller");
    // Force the owner to refuse RENEW while the view is still live.
    wait_for("the pane lease to expire", || {
        observed(&l, &id, "controller_active").is_ok_and(|v| v == "false")
    })?;
    p.send(RENEW, &[])?;
    assert_eq!(p.until(ACK)?, b"observer");
    l.cli(&["stop", &id])?;
    p.until(END)?;
    drop(p.w.take());
    assert!(p.c.wait()?.success());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn pane_relay_accepts_end_when_stop_retires_the_owner() -> R<()> {
    use kajo_client_core::protocol::{ACK, END, ERR, INPUT, RENEW};
    let l = lab("pfs")?;
    let id = l.cli(&["create", "retire", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.relay(&id, "control", "pane-rpc")?;
    assert_eq!(p.until(ACK)?, b"controller");
    l.cli(&["stop", &id])?;
    p.until(END)?;
    // The viewer may already have written these before seeing END. Only
    // the queued key needs an undelivered-input warning, not the heartbeat.
    p.send(RENEW, &[])?;
    p.send(INPUT, b"\r")?;
    drop(p.w.take());
    assert_eq!(p.until(ERR)?, b"queued input not sent");
    assert!(p.c.wait()?.success());
    Ok(())
}

#[test]
fn stop_can_be_repeated_until_its_marker_is_recorded() -> R<()> {
    let d = PathBuf::from("/tmp").join(format!("ksm{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "marker", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let marker =
        l.d.join("store")
            .join(id.split(':').nth(1).unwrap())
            .join("ended");
    fs::create_dir(&marker)?;
    // The child is stopped but the record of it cannot be written: not a confirmed stop.
    let unrecorded = l.cli(&["stop", &id]).unwrap_err().to_string();
    assert!(unrecorded.contains("directory"), "{unrecorded}");
    assert!(!l.cli(&["inspect", &id])?.contains("\"state\":\"stopped\""));
    fs::remove_dir(&marker)?;
    // Simulate a short marker left by an interrupted non-atomic write.
    fs::write(&marker, b"short")?;
    assert!(l.cli(&["stop", &id])?.contains("reaped"));
    assert_eq!(fs::read_to_string(&marker)?, id.split(':').nth(2).unwrap());
    l.cli(&["remove", &id])?;
    Ok(())
}
#[test]
fn stop_terminates_hangup_resistant_foreground_job_before_confirming() -> R<()> {
    let d = PathBuf::from("/tmp").join(format!("kg{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "fg", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    {
        let file = fs::File::open(l.d.join("store/lock"))?;
        file.lock()?;
        assert!(l.cli(&["list"])?.contains(&id));
        assert!(l.cli(&["inspect", &id])?.contains("running=true"));
    }
    let mut p = l.attach(&id, "control")?;
    p.send(
        5,
        b"set -m; /bin/sh -c 'trap \"\" HUP; echo $$ > fg; exec /bin/sleep 7'; echo ran > successor\n",
    )?;
    let fg = l.file("fg")?.trim().parse::<i32>()?;
    assert!(fg > 1 && unsafe { libc::getpgid(fg) } == fg);
    let session = unsafe { libc::getsid(fg) };
    assert!(session > 1 && session != fg);
    let stopped = l.cli(&["stop", &id])?;
    assert!(stopped.contains("reaped"));
    l.cli(&["remove", &id])?;
    // A zombie cannot execute. In a guest without a subreaper it may persist in ps.
    let mut running = true;
    for _ in 0..20 {
        if unsafe { libc::kill(fg, 0) } < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                return Err(err.into());
            }
            running = false;
            break;
        }
        let out = Command::new("ps")
            .args(["-o", "stat=", "-p", &fg.to_string()])
            .output()?;
        let state = String::from_utf8(out.stdout)?;
        if out.status.success() && state.trim().starts_with('Z') {
            running = false;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        !l.d.join("successor").exists(),
        "shell advanced its command list during Stop"
    );
    assert!(
        !running,
        "stop confirmed while the foreground job was still executing"
    );
    Ok(())
}
#[test]
fn real_owner_reattaches_to_state_rejects_observer_and_stale_control() -> R<()> {
    let d = PathBuf::from("/tmp")
        .canonicalize()?
        .join(format!("kv{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "shell", l.d.to_str().unwrap(), "test-project"])?;
    let _cleanup = Cleanup(&l, &id);
    let before = l.cli(&["inspect", &id])?;
    assert!(before.contains("running=true"));
    let live = l.cli(&["remove", &id]).unwrap_err().to_string();
    assert!(live.contains("still active"), "{live}");
    let mut p = l.attach(&id, "control")?;
    let mut observer = l.attach(&id, "observe")?;
    observer.send(5, b"touch unexpected\n")?;
    assert!(String::from_utf8(observer.until(0)?)?.contains("read-only"));
    observer.send(6, &[100, 0, 30, 0])?;
    observer.until(0)?;
    observer.send(16, &[])?;
    observer.until(0)?;
    p.send(
        5,
        b"stty -echo; private_value=137; printf '%s:%s' \"$$\" \"$private_value\" > one\n",
    )?;
    let one = l.file("one")?;
    let mut next = l.attach(&id, "interactive")?;
    next.send(16, &[])?;
    assert!(String::from_utf8(next.until(0)?)?.contains("busy"));
    p.send(17, &[])?;
    p.until(10)?;
    next.send(16, &[])?;
    next.until(10)?;
    next.send(6, &[90, 0, 28, 0])?;
    next.send(
        5,
        b"stty size > size; printf '%s:%s' \"$$\" \"$private_value\" > two\n",
    )?;
    assert_eq!(one, l.file("two")?);
    assert_eq!(l.file("size")?.trim(), "28 90");
    next.send(5, b"vim -Nu NONE -i NONE -n\n")?;
    thread::sleep(Duration::from_millis(350));
    next.send(5,b":let g:kajo_proof=137 | call setline(1,'unsaved-kajo') | call writefile([string(getpid())], 'vim-before')\r")?;
    let vim = l.file("vim-before")?;
    drop(next);
    drop(observer);
    drop(p);
    let mut resumed = None;
    for _ in 0..80 {
        if let Ok(p) = l.attach(&id, "control") {
            resumed = Some(p);
            break;
        }
        thread::sleep(Duration::from_millis(90))
    }
    let mut p = resumed.ok_or("control lease did not release")?;
    p.send(5,b":call writefile([string(getpid()),getline(1),string(g:kajo_proof),string(&modified)],'vim-after')\r")?;
    let after = l.file("vim-after")?;
    assert_eq!(
        after.lines().collect::<Vec<_>>(),
        [vim.trim(), "unsaved-kajo", "137", "1"]
    );
    p.send(5, b":q!\r")?;
    thread::sleep(Duration::from_millis(100));
    p.send(
        5,
        b"i=0; while [ $i -lt 45 ]; do echo line-$i; i=$((i+1)); done; echo done > output-end\n",
    )?;
    l.file("output-end")?;
    thread::sleep(Duration::from_millis(150));
    let page = l.cli(&["history", &id, "0", "64"])?;
    let v: serde_json::Value = serde_json::from_str(&page)?;
    assert!(v["total"].as_u64().unwrap() > 0 && page.contains("line-"));
    assert!(l.cli(&["search", &id, "line-1"])?.contains("line-1"));
    let cut = v["sequence"].to_string();
    p.send(5, b"echo advance; echo yes > advanced\n")?;
    l.file("advanced")?;
    thread::sleep(Duration::from_millis(50));
    let moved = l
        .cli(&["history", &id, "0", "2", &cut])
        .unwrap_err()
        .to_string();
    assert!(moved.contains("history changed"), "{moved}");
    drop(p);
    let stop = l.cli(&["stop", &id])?;
    assert!(stop.contains("reaped"));
    assert!(l.cli(&["inspect", &id])?.contains("stopped"));
    assert!(l.attach(&id, "control").is_err());
    l.cli(&["remove", &id])?;
    assert!(l.cli(&["inspect", &id]).is_err());
    assert!(!l.d.join("unexpected").exists());
    println!(
        "original shell {one}, original modified Vim {}, same buffer and app variable, observer denied, controller handed over, history cut refused, stop/reap/remove confirmed",
        vim.trim()
    );
    Ok(())
}
#[test]
fn a_terminal_keeps_as_many_lines_as_it_was_told_when_it_began() -> R<()> {
    let l = lab("phl")?;
    let kept = |name: &str, lines: &[&str], printed: u32| -> R<(u64, String)> {
        let mut args = vec!["create", name, l.d.to_str().unwrap()];
        args.extend(lines);
        let id = l.cli(&args)?;
        let _cleanup = Cleanup(&l, &id);
        let mut pane = l.attach(&id, "control")?;
        // The count does not depend on how long a prompt is, or on what the shell says first.
        let print = format!("clear; seq -f 'line-%.0f-' {printed}; echo yes > {name}\r");
        pane.send(5, print.as_bytes())?;
        l.file(name)?;
        let page = || -> R<serde_json::Value> {
            Ok(serde_json::from_str(&l.cli(&["history", &id, "0", "4"])?)?)
        };
        // The marker can be on disk before the owner has read the last lines.
        let mut total = page()?["total"].as_u64().unwrap();
        loop {
            thread::sleep(Duration::from_millis(100));
            let again = page()?["total"].as_u64().unwrap();
            if std::mem::replace(&mut total, again) == again {
                break;
            }
        }
        Ok((total, page()?["lines"].to_string()))
    };
    // 80 columns: 512 KiB hold far less than this.
    let (usual, _) = kept("usual", &[], 9000)?;
    assert!((100..5000).contains(&usual), "{usual}");
    let (told, oldest) = kept("told", &["--lines", "9500"], 9000)?;
    assert!(told >= 8900, "{told}");
    assert!(oldest.contains("line-1-"), "{oldest}");
    assert_eq!(kept("none", &["--lines", "0"], 9000)?.0, 0);
    // Viewers count lines in 16 bits, so there is an end to it, before that count is full.
    let (most, _) = kept("most", &["--lines", "4000000000"], 70_000)?;
    assert!((60_000..61_000).contains(&most), "{most}");
    let here = l.d.to_str().unwrap();
    for wrong in [
        &["wrong", here, "--lines", ""][..],
        &["wrong", here, "--lines", "-1"],
        &["wrong", here, "--lines", "many"],
        &["wrong", here, "--lines", "4294967296"],
        // Without a number it is not the name of a project.
        &["wrong", here, "--lines"],
        &["wrong", here, "--lines=5"],
        &["wrong", "--lines", "5", here],
        &["wrong", "--lines"],
    ] {
        let error = l.cli(&[&["create"], wrong].concat()).unwrap_err();
        assert!(
            error.to_string().contains("--lines needs a number"),
            "{wrong:?}: {error}"
        );
    }
    assert!(!l.cli(&["list"])?.contains("wrong"));
    // A name can begin alike, as that of a folder.
    let id = l.cli(&["create", "--lines-demo", here, "--lines-too"])?;
    let _cleanup = Cleanup(&l, &id);
    assert!(l.cli(&["list"])?.contains("--lines-demo"));
    Ok(())
}
#[test]
fn owner_crash_is_unknown_not_exit_and_stale_handle_cannot_remove_live_resource() -> R<()> {
    let d = PathBuf::from("/tmp").join(format!("kf{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "crash", l.d.to_str().unwrap()])?;
    let mut p = l.attach(&id, "control")?;
    p.send(
        5,
        b"printf '%s' \"$$\" > shell; printf '%s' \"$PPID\" > owner\n",
    )?;
    let owner = l.file("owner")?.trim().parse::<i32>()?;
    let one_shell = l.file("shell")?;
    assert!(owner > 1);
    let mut stale = id.clone();
    stale.replace_range(66..98, "00000000000000000000000000000000");
    let refused = l.cli(&["stop", &stale]).unwrap_err().to_string();
    assert!(refused.contains("stale execution incarnation"), "{refused}");
    let live = l.cli(&["remove", &id, "--lost"]).unwrap_err().to_string();
    assert!(live.contains("still active"), "{live}");
    assert_eq!(unsafe { libc::kill(owner, libc::SIGKILL) }, 0);
    drop(p);
    for _ in 0..100 {
        if l.cli(&["inspect", &id])?.contains("\"state\":\"unknown\"") {
            break;
        }
        thread::sleep(Duration::from_millis(10))
    }
    use kajo_client_core::protocol::{ERR, GONE};
    // The program's end is unknown, but nobody can open the terminal again, and both the
    // list and whoever attaches are told that.
    let row = |word: &str| -> R<serde_json::Value> {
        let said: serde_json::Value = serde_json::from_str(&l.cli(&[word])?)?;
        Ok(said["terminals"][0].clone())
    };
    for seen in [
        row("list")?,
        serde_json::from_str(&l.cli(&["inspect", &id])?)?,
    ] {
        assert_eq!(
            (&seen["state"], &seen["lost"]),
            (&"unknown".into(), &true.into()),
            "{seen}"
        );
    }
    let turned_away = |id: &str| -> R<(u64, String)> {
        let mut p = l.open(id, "observe")?;
        let why = String::from_utf8(p.until(ERR)?)?;
        Ok((p.seq, why))
    };
    let (number, why) = turned_away(&id)?;
    assert_eq!(number, GONE, "{why}");
    assert!(why.contains("cannot be opened any more"), "{why}");
    assert!(l.cli(&["stop", &id]).is_err());
    let unconfirmed = l.cli(&["remove", &id]).unwrap_err().to_string();
    assert!(
        unconfirmed.contains("requires confirmed stop"),
        "{unconfirmed}"
    );
    // Losing the owner closes the terminal, and the kernel hangs up its shell. The
    // catalogue still says "unknown": nothing observed that exit, so nothing claims it.
    let orphan = one_shell.trim().parse::<i32>()?;
    wait_for("the hung-up shell to end", || gone(orphan))?;
    assert!(l.cli(&["inspect", &id])?.contains("\"state\":\"unknown\""));
    let resource = l.d.join("store").join(id.split(':').nth(1).unwrap());
    fs::write(
        resource.join("pending-00000000000000000000000000000000"),
        b"interrupted",
    )?;
    l.cli(&["remove", &id, "--lost"])?;
    let new = l.cli(&["create", "crash", l.d.to_str().unwrap()])?;
    assert_ne!(new, id);
    let removed = l.cli(&["inspect", &id]).unwrap_err().to_string();
    assert!(
        removed.contains("no terminal with this handle"),
        "{removed}"
    );
    assert_eq!(turned_away(&id)?.0, GONE, "a removed terminal");
    // Another catalogue may still have it: that is no answer about the terminal.
    let elsewhere = format!("{}{}", "0".repeat(32), &id[32..]);
    assert_eq!(turned_away(&elsewhere)?.0, 0, "another host's terminal");
    assert_eq!(row("list")?.get("lost"), None, "one that runs");
    l.cli(&["stop", &new])?;
    assert_eq!(row("list")?.get("lost"), None, "one that was stopped");
    l.cli(&["remove", &new])?;
    Ok(())
}
/// A stopped process, let go on when this is dropped.
struct Frozen(i32);
impl Frozen {
    fn new(pid: i32) -> Self {
        // SAFETY: a signal to an owner this test started.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
        Self(pid)
    }
}
impl Drop for Frozen {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { libc::kill(self.0, libc::SIGCONT) };
    }
}
/// Name, state and what the owner said of each terminal, in the order of the list.
fn listed(l: &Lab) -> R<Vec<(String, String, String)>> {
    let list: serde_json::Value = serde_json::from_str(&l.cli(&["list"])?)?;
    let word = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
    Ok(list["terminals"]
        .as_array()
        .ok_or("no terminals")?
        .iter()
        .map(|t| (word(&t["name"]), word(&t["state"]), word(&t["observed"])))
        .collect())
}
#[test]
fn frozen_terminals_do_not_hold_up_the_list_or_change_what_it_says_of_the_rest() -> R<()> {
    let l = lab("fz")?;
    let dir = l.d.display().to_string();
    let names = ["one", "two", "three", "four", "five", "six"];
    let ids = names
        .iter()
        .map(|n| l.cli(&["create", n, &dir]))
        .collect::<R<Vec<_>>>()?;
    let _cleanup: Vec<_> = ids.iter().map(|id| Cleanup(&l, id)).collect();
    let before = listed(&l)?;
    assert!(before.iter().all(|t| t.1 == "running"), "{before:?}");
    let owner = |name: &str| -> R<i32> {
        let seen = &before.iter().find(|t| t.0 == name).ok_or("not listed")?.2;
        let pid = seen.split(' ').find_map(|w| w.strip_prefix("owner_pid="));
        Ok(pid.ok_or("no owner")?.parse()?)
    };
    // All but one: asked one after another they would take two seconds together.
    let frozen = names[1..]
        .iter()
        .map(|name| Ok(Frozen::new(owner(name)?)))
        .collect::<R<Vec<_>>>()?;
    let asked = Instant::now();
    let during = listed(&l)?;
    let took = asked.elapsed();
    assert!(took < Duration::from_millis(1500), "the list took {took:?}");
    for (name, state, observed) in &during {
        if name != "one" {
            assert_eq!(
                (state.as_str(), observed.as_str()),
                ("unknown", ""),
                "{name}"
            );
        } else {
            assert_eq!(state, "running", "{name}");
        }
    }
    let order = |t: &[(String, String, String)]| t.iter().map(|t| t.0.clone()).collect::<Vec<_>>();
    assert_eq!(order(&during), order(&before), "the list changed its order");
    drop(frozen);
    wait_for("all to answer again", || {
        listed(&l).is_ok_and(|t| t.iter().all(|t| t.1 == "running"))
    })?;
    println!("a list with 5 of 6 terminals frozen took {took:?}");
    Ok(())
}
#[test]
#[ignore = "needs a signed-out agent binary: set KPT_SIGNED_OUT_CODEX and run with --ignored"]
fn signed_out_agent_onboarding_when_requested() -> R<()> {
    let bin = std::env::var_os("KPT_SIGNED_OUT_CODEX")
        .ok_or("KPT_SIGNED_OUT_CODEX is not set; this test proves nothing without it")?;
    let bin = bin.to_str().ok_or("agent path")?;
    assert!(
        bin.starts_with('/')
            && bin
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/@._-".contains(&b))
    );
    let d = PathBuf::from("/tmp").join(format!("ka{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "agent", l.d.to_str().unwrap()])?;
    let check = (|| -> R<()> {
        let mut p = l.attach(&id, "control")?;
        p.send(
            5,
            format!("stty -echo; sh -c 'echo $$ > agentpid; exec {bin}'\n").as_bytes(),
        )?;
        let pid = l.file("agentpid")?;
        thread::sleep(Duration::from_millis(800));
        let status = || {
            Command::new("/bin/ps")
                .args(["-p", pid.trim(), "-o", "pid=,lstart=,comm="])
                .output()
        };
        let before = status()?;
        if !(before.status.success()
            && String::from_utf8_lossy(&before.stdout)
                .to_lowercase()
                .contains("codex"))
        {
            return Err("agent executable not live".into());
        }
        drop(p);
        let _q = l.attach(&id, "observe")?;
        let after = status()?;
        assert_eq!(after.stdout, before.stdout);
        println!(
            "isolated signed-out Codex kept its PID and start time across reconnect; no prompt or transcript captured"
        );
        Ok(())
    })();
    let _ = l.cli(&["stop", &id]);
    let _ = l.cli(&["remove", &id]);
    check
}
#[test]
#[ignore = "explicit timing workload; run with --ignored --nocapture"]
fn resource_metrics() -> R<()> {
    let d = PathBuf::from("/tmp").join(format!("km{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "metrics", l.d.to_str().unwrap()])?;
    let test = (|| -> R<()> {
        let mut c = l.attach(&id, "control")?;
        c.send(5,b"stty -echo; i=0; while [ $i -lt 90 ]; do echo compiler-result-$i; i=$((i+1)); done; echo built > ready\n")?;
        l.file("ready")?;
        thread::sleep(Duration::from_millis(80));
        drop(c);
        let state = l.cli(&["inspect", &id])?;
        let owner = state
            .split("owner_pid=")
            .nth(1)
            .ok_or("no owner PID")?
            .split_whitespace()
            .next()
            .unwrap();
        let ps = |field: &str| -> R<String> {
            let o = Command::new("/bin/ps")
                .args(["-p", owner, "-o", field])
                .output()?;
            if !o.status.success() {
                return Err("owner counter unavailable".into());
            }
            Ok(String::from_utf8(o.stdout)?.trim().to_string())
        };
        println!("metric,sample,value");
        let t = Instant::now();
        println!("owner_cpu_before,0,{}", ps("time=")?);
        thread::sleep(Duration::from_secs(3));
        println!("owner_cpu_after,0,{}", ps("time=")?);
        println!("idle_wall_us,0,{}", t.elapsed().as_micros());
        println!("owner_rss_kib,0,{}", ps("rss=")?);
        for n in 0..101 {
            let t = Instant::now();
            let p = l.attach(&id, "observe")?;
            let us = t.elapsed().as_micros();
            println!(
                "subscribe_helper_us,{n},{us}\ninitial_rows_wire_bytes,{n},{}",
                p.initial_bytes
            );
            drop(p);
            let t = Instant::now();
            let page = l.cli(&["history", &id, "0", "16"])?;
            assert!(page.contains("compiler-result"));
            println!(
                "history_cli_us,{n},{}\nhistory_json_bytes,{n},{}",
                t.elapsed().as_micros(),
                page.len()
            );
        }
        let mut view = l.attach(&id, "observe")?;
        // Fresh writer waits for any abandoned helper's lease rather than overriding it.
        thread::sleep(Duration::from_secs(5));
        let mut c = l.attach(&id, "control")?;
        let observer = thread::spawn(move || -> (usize, usize) {
            let mut wire = 0;
            let mut frames = 0;
            while let Ok((k, b)) = view.get() {
                wire += 17 + b.len();
                frames += 1;
                if k == 15 {
                    break;
                }
            }
            (wire, frames)
        });
        c.send(5,b"i=0; while [ $i -lt 500 ]; do printf 'build:%04d abcdefghijklmnopqrstuvwxyz0123456789\\n' $i; i=$((i+1)); done; exit\n")?;
        let (wire, frames) = observer.join().map_err(|_| "observer")?;
        let state = l.cli(&["inspect", &id])?;
        println!(
            "build500_observer_bytes,0,{wire}\nbuild500_frames_including_end,0,{frames}\nowner_final_rss_kib,0,{}",
            ps("rss=")?
        );
        assert!(state.contains("eof=true"));
        Ok(())
    })();
    let _ = l.cli(&["stop", &id]);
    let _ = l.cli(&["remove", &id]);
    test
}
#[test]
fn existing_project_and_selected_return_result_when_integrated() -> R<()> {
    if std::env::var_os("KPT_PROVE_PROJECT").is_none() {
        return Ok(());
    }
    let d = PathBuf::from("/tmp")
        .join(format!("kj{}", std::process::id()))
        .canonicalize()
        .unwrap_or_else(|_| {
            PathBuf::from("/tmp")
                .canonicalize()
                .unwrap()
                .join(format!("kj{}", std::process::id()))
        });
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let tree = d.join("tree");
    assert!(
        Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .arg(&tree)
            .status()?
            .success()
    );
    fs::write(tree.join("demo.txt"), "fixture\n")?;
    let data = d.join("profile");
    fs::DirBuilder::new().mode(0o700).create(&data)?;
    let uuid = "5fbb79fb-e938-447d-8854-54def280f87b";
    fs::write(
        data.join("workspace.json"),
        serde_json::to_vec(
            &serde_json::json!({"version":1,"projects":[{"id":uuid,"name":"real project","repositories":[tree]}]}),
        )?,
    )?;
    let bin = std::path::Path::new(env!("CARGO_BIN_EXE_kajo-host"));
    let k = bin.with_file_name("kajo");
    let cmd = |args: &[&str]| -> R<String> {
        let o = Command::new(&k)
            .env("KAJO_HOST_HOME", d.join("store"))
            .env("KAJO_DATA_DIR", &data)
            .env("HOME", &d)
            .env("SHELL", "/bin/sh")
            .args(args)
            .output()?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned().into());
        }
        Ok(String::from_utf8(o.stdout)?.trim().into())
    };
    let id = cmd(&["terminal", "create", "context", tree.to_str().unwrap()])?;
    let check = (|| -> R<()> {
        let v: serde_json::Value = serde_json::from_str(&cmd(&["terminal", "inspect", &id])?)?;
        if v["kajo_context_at_creation"]["projects"][0] != uuid {
            return Err("project reference missing".into());
        }
        let r = cmd(&[
            "terminal",
            "result",
            &id,
            "demo.txt:1",
            "Selected diagnostic",
        ])?;
        let content = cmd(&["result", "show", &r])?;
        assert!(content.contains("Selected diagnostic"));
        Ok(())
    })();
    let _ = cmd(&["terminal", "stop", &id]);
    let _ = cmd(&["terminal", "remove", &id]);
    check
}

#[test]
fn a_helper_without_its_kajo_still_lists_its_terminals_and_does_not_call_the_rest_empty() -> R<()> {
    let l = lab("alone")?;
    let bin = l.d.join("kajo-host");
    fs::copy(&l.bin, &bin)?;
    let ask = |args: &[&str]| -> R<(Option<i32>, String)> {
        let cmd = l.cmd();
        let out = Command::new(&bin)
            .env_clear()
            .envs(cmd.get_envs().filter_map(|(k, v)| Some((k, v?))))
            .args(args)
            .output()?;
        Ok((
            out.status.code(),
            String::from_utf8(out.stdout)?.trim().into(),
        ))
    };
    let (_, id) = ask(&["create", "alone", l.d.to_str().unwrap()])?;
    let answer = ask(&["work"]);
    let _ = ask(&["stop", &id]);
    let _ = ask(&["remove", &id]);
    let (code, answer) = answer?;
    let open: serde_json::Value = serde_json::from_str(&answer)?;
    assert_eq!(code, Some(4), "{open}");
    assert!(open["work"].is_null() && open["partial"] == true, "{open}");
    assert_eq!(open["terminals"][0]["handle"], id.as_str(), "{open}");
    assert!(
        open["warnings"][0]
            .as_str()
            .unwrap()
            .contains("update both")
    );
    Ok(())
}

#[test]
fn open_work_names_the_terminal_that_shows_it_and_leaves_out_one_at_its_prompt() -> R<()> {
    // Like the test above, it needs the Kajo core beside the helper.
    if std::env::var_os("KPT_PROVE_PROJECT").is_none() {
        return Ok(());
    }
    let l = lab("work")?;
    let folder = l.d.join("project");
    fs::create_dir(&folder)?;
    let ask = |args: &[&str]| -> R<String> {
        let out = l.cmd().args(args).output()?;
        if !matches!(out.status.code(), Some(0 | 4)) {
            return Err(String::from_utf8_lossy(&out.stderr).into_owned().into());
        }
        Ok(String::from_utf8(out.stdout)?.trim().into())
    };
    let busy = ask(&["create", "busy", folder.to_str().unwrap()])?;
    let _busy = Cleanup(&l, &busy);
    let idle = ask(&["create", "idle", folder.to_str().unwrap()])?;
    let _idle = Cleanup(&l, &idle);
    // In a folder of its own, so that nothing else on this machine looks like it.
    ask(&["send", &busy, "mkdir deep && cd deep && exec sleep 600\n"])?;
    let deep = folder.join("deep");
    let until = Instant::now() + Duration::from_secs(20);
    let (open, row) = loop {
        let open: serde_json::Value = serde_json::from_str(&ask(&["work"])?)?;
        let rows = open["work"].as_array().ok_or("no work")?;
        let row = rows
            .iter()
            .find(|row| row["directory"] == deep.to_str().unwrap());
        // `exec` replaces the shell: before that the shell itself is there.
        if let Some(row) = row.filter(|row| row["program"] == "sleep").cloned() {
            break (open, row);
        }
        if Instant::now() > until {
            return Err(format!("never listed: {open}").into());
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(row["terminal"], busy.as_str());
    assert!(
        !open.to_string().contains("sleep 600"),
        "an argument was told"
    );
    let rows = open["work"].as_array().unwrap();
    assert!(rows.iter().all(|row| row["terminal"] != idle.as_str()));
    let terminals = open["terminals"].as_array().ok_or("no terminals")?;
    for handle in [&busy, &idle] {
        assert!(terminals.iter().any(|row| row["handle"] == handle.as_str()));
    }
    assert_eq!(open["host"], busy.split(':').next().unwrap());
    Ok(())
}

// ---- Review of pull request 46: each test below failed before its fix. ----

fn lab(tag: &str) -> R<Lab> {
    let d = PathBuf::from("/tmp")
        .canonicalize()?
        .join(format!("k{tag}{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    Ok(Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    })
}
impl Drop for Lab {
    fn drop(&mut self) {
        // Only this test's own directory, and only once nothing in it is running.
        let _ = fs::remove_dir_all(&self.d);
    }
}
fn local_shell(l: &Lab) -> R<kajo_host::Direct> {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-i")
        .current_dir(&l.d)
        .env_clear()
        .env("PS1", "local> ")
        .env("TERM", "xterm-256color")
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &l.d)
        .env("LANG", "C.UTF-8");
    Ok(kajo_host::Direct::spawn(cmd)?)
}

fn local_frame(d: &mut kajo_host::Direct, marker: &str) -> R<kajo_client_core::wire::View> {
    let start = Instant::now();
    loop {
        d.pump(Duration::from_millis(100))?;
        let v = d.snapshot()?;
        if kajo_client_core::view::text(&v)
            .iter()
            .any(|line| line.starts_with(marker))
        {
            return Ok(v);
        }
        if d.ended() || start.elapsed() > Duration::from_secs(5) {
            return Err(format!("missing {marker}: {:?}", kajo_client_core::view::text(&v)).into());
        }
    }
}

fn send_local(d: &mut kajo_host::Direct, mut bytes: &[u8]) -> R<()> {
    let start = Instant::now();
    while !bytes.is_empty() {
        let accepted = d.try_input(bytes)?;
        bytes = &bytes[accepted..];
        if !bytes.is_empty() {
            if start.elapsed() > Duration::from_secs(5) {
                return Err("local input stalled".into());
            }
            d.pump(Duration::from_millis(2))?;
        }
    }
    Ok(())
}

fn check_hangup(l: &Lab, mut d: kajo_host::Direct) -> R<()> {
    // Keep the shell executing builtins until HUP: dash can instead exit
    // its prompt on a failed terminal read before evaluating the trap.
    send_local(&mut d, b"trap 'echo hup > hung; exit' HUP; echo $$ > pid; printf '\\033[2J\\033[Hready'; while :; do :; done\n")?;
    local_frame(&mut d, "ready")?;
    let pid = l.file("pid")?.trim().parse::<i32>()?;
    assert_eq!(pid as u32, d.pid());
    assert!(!l.d.join("store").exists());
    drop(d);
    assert_eq!(l.file("hung")?.trim(), "hup");
    assert_eq!(
        unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    Ok(())
}

#[test]
fn direct_and_persistent_agree_on_shell_and_full_screen_cells() -> R<()> {
    let l = lab("directgrid")?;
    let mut d = local_shell(&l)?;
    let id = l.cli(&["create", "grid", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    p.send(6, &[90, 0, 28, 0])?;
    d.resize(90, 28)?;
    // Block on reads at both cuts. Clear the shell prompt and differing command echo.
    let script = "stty -echo; printf '\\033[2J\\033[Hshell %s' \"$(stty size)\"; read x; \
                  printf '\\033[?1049h\\033[2J\\033[H\\033[?1h\\033[31mfull 界e\u{301}'; \
                  read x; printf '\\033[?1049l'; exit\n";
    for (i, (marker, input)) in [("shell 28 90", script), ("full 界e\u{301}", "\n")]
        .into_iter()
        .enumerate()
    {
        p.send(5, input.as_bytes())?;
        send_local(&mut d, input.as_bytes())?;
        let local = local_frame(&mut d, marker)?;
        assert_eq!(&local.meta[..2], &[90, 28]);
        assert_eq!(local.meta[4], i as u16);
        // Reading an owned snapshot must not steal the painter's resize or
        // alternate-screen damage. No output is pumped between these cuts.
        let frame = d.present()?;
        assert_eq!(frame.grid, &local);
        assert_eq!(frame.repaint().count(), 28);
        assert_eq!(d.present()?.repaint().count(), 0);
        wait_for(marker, || cells_of(&l, &id).is_ok_and(|v| v == local))?;
    }
    send_local(&mut d, b"\n")?;
    let start = Instant::now();
    while !d.ended() {
        d.pump(Duration::from_millis(50))?;
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    assert!(d.try_input(b"no").is_err());
    assert_eq!(d.snapshot()?.meta[4], 0);
    Ok(())
}

#[test]
fn direct_program_reads_the_terminal_reply_before_mode_encoded_input() -> R<()> {
    let l = lab("directkeys")?;
    let mut cmd = Command::new("/bin/sh");
    // The program requests a cursor report and then reads the actual
    // bytes from its controlling terminal, without echo or line editing.
    let expected = b"\x1b[1;1R\x1bOA\x1b[200~x\x1b[201~\x1b[<0;2;3M";
    cmd.current_dir(&l.d).arg("-c").arg(format!(
        "stty raw -echo; printf '\\033[?1h\\033[?2004h\\033[?1002h\\033[?1006h\\033[6nready'; dd bs=1 count={} of=received 2>/dev/null; printf '\\033[Hdone'",
        expected.len()));
    let mut d = kajo_host::Direct::spawn(cmd)?;
    local_frame(&mut d, "ready")?;
    d.key(b"A")?;
    // Neither spelling of the closing marker can end the paste early.
    assert_eq!(d.paste_bytes(b"x\x1b[201~")?, b"\x1b[200~x [201~\x1b[201~");
    assert_eq!(d.paste_bytes(b"\xc2\x9b201~")?, b"\x1b[200~ 201~\x1b[201~");
    let paste = d.paste_bytes(b"x")?;
    send_local(&mut d, &paste)?;
    d.mouse(0, false, 2, 3)?;
    local_frame(&mut d, "done")?;
    assert_eq!(fs::read(l.d.join("received"))?, expected);
    Ok(())
}

/// Reads a viewer's screen until it can type and `done` holds.
fn hosted_frame(
    p: &mut Peer,
    v: &mut kajo_client_core::wire::View,
    controls: &mut bool,
    done: impl Fn(&[String]) -> bool,
) -> R<()> {
    while !*controls || !done(&kajo_client_core::view::text(v)) {
        match p.get()? {
            (12, rows) => v.apply(&rows)?,
            (10, role) if role == b"controller" => *controls = true,
            (10, role) if role == b"observer" => return Err("may only watch".into()),
            (0, why) => return Err(String::from_utf8_lossy(&why).into_owned().into()),
            _ => (),
        }
    }
    Ok(())
}

/// Direct and lasting shells take turns, so a machine that slows down does so for both.
#[test]
#[ignore = "release measurement: shell start and input to decoded rows, not display latency"]
fn direct_and_lasting_shell_metrics() -> R<()> {
    let l = lab("shelltime")?;
    let relay = match cfg!(target_os = "linux") {
        true => "pane-rpc",
        false => "rpc",
    };
    let prompt = |rows: &[String]| rows.iter().any(|row| !row.trim().is_empty());
    let echoed = |rows: &[String]| rows.iter().any(|row| row.trim_end().ends_with("hello"));
    let us = |since: Instant| since.elapsed().as_micros();
    println!("metric,sample,us");
    for n in 0..31 {
        // The same shell, arguments and environment as the host gives its own.
        let start = Instant::now();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-i")
            .current_dir(&l.d)
            .env_clear()
            .env("HOME", &l.d)
            .env("SHELL", "/bin/sh")
            .env("KAJO_HOST_HOME", l.d.join("store"))
            .env("PWD", &l.d)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "Kajo")
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8");
        let mut d = kajo_host::Direct::spawn(cmd)?;
        let mut until = |done: &dyn Fn(&[String]) -> bool, input: &[u8]| -> R<u128> {
            let start = Instant::now();
            send_local(&mut d, input)?;
            while !done(&kajo_client_core::view::text(&d.snapshot()?)) {
                assert!(!d.ended() && start.elapsed() < Duration::from_secs(5));
                d.pump(Duration::from_millis(100))?;
            }
            Ok(start.elapsed().as_micros())
        };
        until(&prompt, b"")?;
        println!("direct_first_rows,{n},{}", us(start));
        println!("direct_echo_rows,{n},{}", until(&echoed, b"hello")?);

        let start = Instant::now();
        let id = l.cli(&["create", "timed", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        println!("lasting_created,{n},{}", us(start));
        let mut p = l.relay(&id, "control", relay)?;
        let (mut v, mut controls) = (kajo_client_core::wire::View::default(), false);
        hosted_frame(&mut p, &mut v, &mut controls, prompt)?;
        println!("lasting_first_rows,{n},{}", us(start));
        let start = Instant::now();
        p.send(5, b"hello")?;
        hosted_frame(&mut p, &mut v, &mut controls, echoed)?;
        println!("lasting_echo_rows,{n},{}", us(start));

        // Let go of it as a closed window does, then come back.
        p.send(17, &[])?;
        p.until(10)?;
        drop(p);
        let start = Instant::now();
        let mut p = l.relay(&id, "control", relay)?;
        let (mut v, mut controls) = (kajo_client_core::wire::View::default(), false);
        hosted_frame(&mut p, &mut v, &mut controls, echoed)?;
        println!("lasting_return_rows,{n},{}", us(start));
    }
    Ok(())
}

#[test]
fn closing_one_of_several_concurrent_local_terminals_reaps_only_its_child() -> R<()> {
    let l = lab("localpeers")?;
    let count = 6;
    let barrier = std::sync::Barrier::new(count);
    thread::scope(|scope| {
        for n in 0..count {
            let barrier = &barrier;
            let l = &l;
            scope.spawn(move || {
                if n == 0 {
                    // This dedicated worker exits after the test. Its shell
                    // must not inherit the desktop worker's signal mask.
                    unsafe {
                        let mut mask: libc::sigset_t = std::mem::zeroed();
                        assert_eq!(libc::sigemptyset(&mut mask), 0);
                        assert_eq!(libc::sigaddset(&mut mask, libc::SIGHUP), 0);
                        assert_eq!(
                            libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()),
                            0
                        );
                    }
                }
                barrier.wait();
                let mut d = local_shell(l).unwrap();
                if n == 0 {
                    // A leaked master in a sibling prevents HUP. Do not let
                    // the other terminals exit until the trap has run.
                    for i in 1..count {
                        l.file(&format!("live-{i}")).unwrap();
                    }
                    check_hangup(l, d).unwrap();
                    fs::write(l.d.join("closed"), "closed").unwrap();
                } else {
                    let script = b"printf '\\033[2J\\033[Hready'; read a; \
                                   printf '\\033[Hanswer:%s' \"$a\"\n";
                    send_local(&mut d, script).unwrap();
                    local_frame(&mut d, "ready").unwrap();
                    fs::write(l.d.join(format!("live-{n}")), "live").unwrap();
                    l.file("closed").unwrap();
                    send_local(&mut d, format!("{n}\n").as_bytes()).unwrap();
                    local_frame(&mut d, &format!("answer:{n}")).unwrap();
                }
            });
        }
    });
    Ok(())
}

#[test]
fn direct_paste_preserves_every_byte_while_the_program_echoes_it() -> R<()> {
    let l = lab("directpaste")?;
    let mut cmd = Command::new("/bin/sh");
    cmd.current_dir(&l.d).arg("-c").arg(
        "stty raw -echo; printf ready; dd bs=1 count=1 of=received 2>/dev/null; \
              printf '\\033[6n'; head -c 262149 | tee -a received; printf '\\033[Hdone'",
    );
    let mut d = kajo_host::Direct::spawn(cmd)?;
    local_frame(&mut d, "ready")?;
    let bytes: Vec<_> = (0..32768)
        .flat_map(|i| format!("{i:08x}").into_bytes())
        .collect();
    let paste = d.paste_bytes(&bytes)?;
    send_local(&mut d, &paste)?;
    local_frame(&mut d, "done")?;
    let received = fs::read(l.d.join("received"))?;
    assert_eq!(received.len(), bytes.len() + 6);
    assert_eq!(&received[bytes.len()..], b"\x1b[1;6R");
    assert!(received[..bytes.len()] == bytes);
    Ok(())
}

fn resource(l: &Lab, id: &str) -> PathBuf {
    l.d.join("store").join(id.split(':').nth(1).unwrap())
}
fn wait_for(what: &str, done: impl FnMut() -> bool) -> R<()> {
    wait_up_to(what, Duration::from_secs(8), done)
}
fn wait_up_to(what: &str, within: Duration, mut done: impl FnMut() -> bool) -> R<()> {
    let t = Instant::now();
    while !done() {
        if t.elapsed() > within {
            return Err(format!("timed out waiting for {what}").into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}
fn gone(pid: i32) -> bool {
    if unsafe { libc::kill(pid, 0) } < 0 {
        return true;
    }
    Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            s.trim().is_empty() || s.trim().starts_with('Z')
        })
}
/// One request straight to the owner's socket: what a same-user process can send.
fn raw(l: &Lab, id: &str, op: u8, inc: &str, key: &[u8; 32], data: &[u8]) -> R<(u8, String)> {
    use std::os::unix::net::UnixStream;
    let mut s = UnixStream::connect(resource(l, id).join("socket"))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut h = b"KPT1".to_vec();
    h.push(op);
    for i in 0..16 {
        h.push(u8::from_str_radix(&inc[i * 2..i * 2 + 2], 16)?);
    }
    h.extend(key);
    h.extend((data.len() as u16).to_le_bytes());
    h.extend(data);
    s.write_all(&h)?;
    let mut head = [0; 17];
    s.read_exact(&mut head)?;
    let mut b = vec![0; u32::from_le_bytes(head[13..].try_into()?) as usize];
    s.read_exact(&mut b)?;
    Ok((head[4], String::from_utf8_lossy(&b).into_owned()))
}
fn owner_key(l: &Lab, id: &str) -> R<[u8; 32]> {
    let s = fs::read_to_string(resource(l, id).join("writer"))?;
    let mut k = [0; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)?;
    }
    Ok(k)
}
fn refused(reply: (u8, String), why: &str) {
    assert_eq!(reply.0, 0, "expected a refusal, got {reply:?}");
    assert!(
        reply.1.contains(why),
        "refused for another reason: {}",
        reply.1
    );
}

#[test]
fn the_owner_itself_refuses_a_wrong_key_a_wrong_or_expired_lease_and_a_stale_incarnation() -> R<()>
{
    let l = lab("au")?;
    let id = l.cli(&["create", "authority", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap();
    let key = owner_key(&l, &id)?;
    let none = [0; 32];
    let (acquire, release, input, size, stop, interrupt, renew) = (16, 17, 5, 6, 7, 9, 18);
    // No capability: cannot take control, stop, type, resize or interrupt.
    refused(
        raw(&l, &id, acquire, inc, &none, &1000u32.to_le_bytes())?,
        "owner capability",
    );
    refused(raw(&l, &id, stop, inc, &none, &[])?, "owner capability");
    refused(
        raw(&l, &id, input, inc, &none, b"touch denied\n")?,
        "lease required",
    );
    refused(
        raw(&l, &id, size, inc, &none, &[90, 0, 30, 0])?,
        "lease required",
    );
    refused(raw(&l, &id, interrupt, inc, &none, &[])?, "lease required");
    // The owner capability is not a lease.
    refused(
        raw(&l, &id, input, inc, &key, b"touch denied\n")?,
        "lease required",
    );
    let (kind, _) = raw(&l, &id, acquire, inc, &key, &300u32.to_le_bytes())?;
    assert_eq!(kind, 10);
    // The reply carried the token as bytes; fetch it again in binary form.
    refused(
        raw(&l, &id, acquire, inc, &key, &300u32.to_le_bytes())?,
        "controller busy",
    );
    let mut wrong = key;
    wrong[0] ^= 1;
    refused(
        raw(&l, &id, input, inc, &wrong, b"touch denied\n")?,
        "lease required",
    );
    refused(raw(&l, &id, renew, inc, &wrong, &[])?, "lease required");
    refused(raw(&l, &id, release, inc, &wrong, &[])?, "lease required");
    // Expiry alone, with no release, frees control for the next holder.
    thread::sleep(Duration::from_millis(400));
    let token = raw_token(&l, &id, inc, &key, 150)?;
    let (kind, _) = raw(&l, &id, input, inc, &token, b"echo held > held\n")?;
    assert_eq!(kind, 10);
    l.file("held")?;
    thread::sleep(Duration::from_millis(250));
    refused(
        raw(&l, &id, input, inc, &token, b"touch denied\n")?,
        "lease required",
    );
    refused(raw(&l, &id, renew, inc, &token, &[])?, "lease required");
    // A different incarnation is refused whatever it presents.
    let stale = "00000000000000000000000000000000";
    refused(
        raw(&l, &id, stop, stale, &key, &[])?,
        "stale execution incarnation",
    );
    refused(
        raw(&l, &id, 2, stale, &none, &[])?,
        "stale execution incarnation",
    );
    assert!(!l.d.join("denied").exists());
    assert!(l.cli(&["inspect", &id])?.contains("running=true"));
    Ok(())
}
fn raw_token(l: &Lab, id: &str, inc: &str, key: &[u8; 32], ms: u32) -> R<[u8; 32]> {
    use std::os::unix::net::UnixStream;
    let mut s = UnixStream::connect(resource(l, id).join("socket"))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut h = b"KPT1".to_vec();
    h.push(16);
    for i in 0..16 {
        h.push(u8::from_str_radix(&inc[i * 2..i * 2 + 2], 16)?);
    }
    h.extend(key);
    h.extend(4u16.to_le_bytes());
    h.extend(ms.to_le_bytes());
    s.write_all(&h)?;
    let mut head = [0; 17];
    s.read_exact(&mut head)?;
    assert_eq!(head[4], 10, "lease refused");
    let mut t = [0; 32];
    s.read_exact(&mut t)?;
    Ok(t)
}

#[test]
fn an_interrupt_reaches_a_program_though_the_host_was_started_ignoring_interrupts() -> R<()> {
    use std::os::unix::process::CommandExt;
    let l = lab("ig")?;
    // As under nohup or as a background job of a script: the host inherits SIGINT and
    // SIGQUIT ignored, and would hand that on to every program in its terminals.
    let mut create = l.cmd();
    create.args(["create", "ignoring", l.d.to_str().unwrap()]);
    // SAFETY: signal() is async-signal-safe, with valid signals and SIG_IGN.
    unsafe {
        create.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            libc::signal(libc::SIGQUIT, libc::SIG_IGN);
            Ok(())
        })
    };
    let made = create.output()?;
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let id = String::from_utf8(made.stdout)?.trim().to_owned();
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap();
    let key = owner_key(&l, &id)?;
    let token = raw_token(&l, &id, inc, &key, 5000)?;
    raw(&l, &id, 5, inc, &token, b"echo $$ > shell; sleep 600\n")?;
    let shell = l.file("shell")?;
    // pgrep exits 0 with a child, 1 with none; anything else is no answer at all.
    let running = || {
        let found = Command::new("pgrep")
            .args(["-P", shell.trim()])
            .output()
            .expect("pgrep runs");
        match found.status.code() {
            Some(0) => true,
            Some(1) => false,
            other => panic!("pgrep could not look: {other:?}"),
        }
    };
    wait_for("the program to start", running)?;
    let (kind, _) = raw(&l, &id, 9, inc, &token, &[])?;
    assert_eq!(kind, 10);
    wait_for("the interrupt to end the program", || !running())?;
    assert!(l.cli(&["stop", &id])?.contains("reaped"));
    Ok(())
}

#[test]
fn control_calls_are_answered_while_output_floods() -> R<()> {
    let l = lab("fl")?;
    let id = l.cli(&["create", "flood", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap();
    let key = owner_key(&l, &id)?;
    let token = raw_token(&l, &id, inc, &key, 5000)?;
    raw(
        &l,
        &id,
        5,
        inc,
        &token,
        b"echo $$ > shell; yes flood-flood-flood-flood-flood-flood\n",
    )?;
    l.file("shell")?;
    thread::sleep(Duration::from_millis(300));
    // Every call gets a reply: an answer, or an explicit refusal that says nothing ran.
    // Four callers at once, as several windows and a CLI would be.
    let busy = std::sync::atomic::AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..400 {
                    let (kind, text) = raw(&l, &id, 2, inc, &[0; 32], &[])
                        .expect("a call was dropped without any reply");
                    if kind == 0 {
                        assert!(text.contains("busy"), "{text}");
                        busy.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    } else {
                        assert!(text.contains("running=true"), "{text}");
                    }
                }
            });
        }
    });
    let busy = busy.into_inner();
    assert!(
        busy < 160,
        "{busy} of 1600 inspections were refused as busy"
    );
    // The interrupt reaches the flooding program.
    let (kind, _) = raw(&l, &id, 9, inc, &token, &[])?;
    assert_eq!(kind, 10);
    let (kind, _) = raw(&l, &id, 5, inc, &token, b"echo quiet > quiet\n")?;
    assert_eq!(kind, 10);
    l.file("quiet")?;
    assert!(l.cli(&["stop", &id])?.contains("reaped"));
    Ok(())
}

#[test]
fn stop_ends_background_jobs_of_the_session_and_tells_viewers_it_ended() -> R<()> {
    let l = lab("bg")?;
    let id = l.cli(&["create", "background", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    p.send(5, b"/bin/sleep 300 & echo $! > bg\n")?;
    let bg = l.file("bg")?.trim().parse::<i32>()?;
    assert!(!gone(bg));
    let mut viewer = l.attach(&id, "observe")?;
    assert!(l.cli(&["stop", &id])?.contains("reaped"));
    // An explicit end, not a silent close the viewer must guess about.
    viewer.until(15)?;
    wait_for("the background job to end", || gone(bg))?;
    l.cli(&["remove", &id])?;
    Ok(())
}

/// A viewer that takes each screen as it comes.
struct Watcher(Peer, kajo_client_core::wire::View);
impl Watcher {
    fn new(l: &Lab, id: &str) -> R<Self> {
        let mut peer = l.open(id, "observe")?;
        peer.until(19)?;
        let mut grid = kajo_client_core::wire::View::default();
        grid.apply(&peer.until(12)?)?;
        Ok(Self(peer, grid))
    }
    /// Every screen up to one that says `last`, or to the end of the terminal.
    fn screens(&mut self, last: &str) -> R<Vec<Vec<String>>> {
        let mut seen = vec![];
        for _ in 0..2000 {
            let (kind, body) = self.0.get()?;
            if kind == 15 {
                return Ok(seen);
            }
            if kind == 12 {
                self.1.apply(&body)?;
                seen.push(kajo_client_core::view::text(&self.1));
                if seen.last().unwrap().iter().any(|row| row.contains(last)) {
                    return Ok(seen);
                }
            }
        }
        Err(format!("no {last}").into())
    }
}

#[test]
fn a_viewer_sees_only_whole_frames_of_a_program_that_marks_them() -> R<()> {
    let l = lab("wf")?;
    let id = l.cli(&["create", "frames", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    let mut watcher = Watcher::new(&l, &id)?;
    // With a rest after each frame, and with the next one right behind it.
    for (round, rest) in [("A", "sleep .04"), ("B", ":")] {
        // In a script, as a shell at its prompt can print a complaint about its jobs.
        fs::write(
            l.d.join("frames.sh"),
            format!(
                "clear; for n in 1 2 3 4 5 6 7 8; do printf '\\033[?2026h\\033[HTOP%s\\n' {round}$n
                 sleep .04; printf 'END%s\\033[?2026l' {round}$n; {rest}; done
                 printf '\\nover{round}\\n'"
            ),
        )?;
        p.send(5, b"sh frames.sh\n")?;
        let mut whole = String::new();
        for screen in watcher.screens(&format!("over{round}"))? {
            if let Some(n) = screen[0].strip_prefix(&format!("TOP{round}")) {
                assert_eq!(screen[1], format!("END{round}{n}"), "half of a frame");
                if !whole.ends_with(n) {
                    whole += n;
                }
            }
        }
        // A busy machine can miss one, but never the last.
        assert!(whole.len() >= 4 && whole.ends_with('8'), "{whole}, {rest}");
    }
    Ok(())
}

#[test]
fn a_frame_that_never_ends_is_shown_after_a_second_and_at_the_end() -> R<()> {
    let l = lab("ne")?;
    let id = l.cli(&["create", "stuck", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    let mut watcher = Watcher::new(&l, &id)?;
    p.send(
        5,
        b"printf '\\033[?2026hst%s' uck; echo $$ > held; sleep 3\n",
    )?;
    l.file("held")?;
    let begun = Instant::now();
    watcher.screens("stuck")?;
    let waited = begun.elapsed();
    assert!(
        waited > Duration::from_millis(700) && waited < Duration::from_millis(2500),
        "{waited:?}"
    );
    p.send(5, b"printf '\\033[?2026hb%s' ye; exit\n")?;
    watcher.screens("nothing says this")?;
    let last = kajo_client_core::view::text(&watcher.1);
    assert!(last.iter().any(|row| row.contains("bye")), "{last:?}");
    Ok(())
}

#[test]
fn pages_of_history_are_of_one_state_also_in_the_middle_of_a_frame() -> R<()> {
    let l = lab("hf")?;
    let id = l.cli(&["create", "pages", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    // It waits without starting a program: an interactive shell can complain about one.
    p.send(
        5,
        b"seq 1 60; printf '\\033[?2026hop%s' en; read go; printf more; read go; seq 61 90; echo b > two; sleep 9\n",
    )?;
    wait_for("the frame", || {
        cells_of(&l, &id).is_ok_and(|s| {
            let rows = kajo_client_core::view::text(&s);
            rows.iter().any(|row| row.trim_end() == "open")
        })
    })?;
    // More of it, which nobody has seen: looking would show it. The owner counts what it read.
    let read = || -> R<u64> {
        let said = l.cli(&["inspect", &id])?;
        let count = said
            .split(" bytes=")
            .nth(1)
            .and_then(|it| it.split(' ').next());
        Ok(count.ok_or("no count")?.parse()?)
    };
    let before = read()?;
    p.send(5, b"\n")?;
    let more = b"\r\nmore".len() as u64;
    wait_for("the rest", || read().is_ok_and(|now| now >= before + more))?;
    let page: serde_json::Value = serde_json::from_str(&l.cli(&["history", &id, "0", "4"])?)?;
    let cut = page["sequence"].to_string();
    // Nothing new came, also when the frame has taken too long.
    for wait in [0, 1300] {
        thread::sleep(Duration::from_millis(wait));
        l.cli(&["history", &id, "4", "4", &cut])?;
    }
    p.send(5, b"\n")?;
    l.file("two")?;
    let next = l.cli(&["history", &id, "4", "4", &cut]);
    let why = next.unwrap_err().to_string();
    assert!(why.contains("history changed"), "{why}");
    Ok(())
}

#[test]
fn one_who_comes_in_a_frame_that_never_ends_does_not_delay_what_comes_later() -> R<()> {
    let l = lab("ml")?;
    let id = l.cli(&["create", "late", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    let mut watcher = Watcher::new(&l, &id)?;
    p.send(
        5,
        b"printf '\\033[?2026hop%s' en; echo $$ > held; sleep 2; printf 'aft%s' er; echo $$ > late; sleep 9\n",
    )?;
    l.file("held")?;
    cells_of(&l, &id)?;
    l.file("late")?;
    let begun = Instant::now();
    watcher.screens("after")?;
    assert!(
        begun.elapsed() < Duration::from_millis(600),
        "{:?}",
        begun.elapsed()
    );
    Ok(())
}

#[test]
fn one_who_comes_in_the_middle_of_a_frame_takes_nothing_from_the_others() -> R<()> {
    let l = lab("mf")?;
    let id = l.cli(&["create", "middle", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    let mut watcher = Watcher::new(&l, &id)?;
    p.send(
        5,
        b"clear; printf '\\033[?2026h\\033[5;1Hfi%s\\033[9;1H' rst; echo $$ > held; sleep .5; printf '\\033[6;1Hsec%s\\033[?2026l' ond; sleep 9\n",
    )?;
    l.file("held")?;
    cells_of(&l, &id)?;
    watcher.screens("second")?;
    assert_eq!(watcher.1.rows, cells_of(&l, &id)?.rows);
    Ok(())
}

#[test]
fn every_viewer_is_told_of_a_stop_before_the_owner_goes() -> R<()> {
    // The owner exits right after a stop. Each viewer's end is written by a thread of
    // its own, so the owner must wait for those writes: a viewer that only sees the
    // connection close reports a lost host, not a stopped terminal.
    let l = lab("ev")?;
    for round in 0..12 {
        let id = l.cli(&["create", "viewers", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let mut viewers = (0..8)
            .map(|_| l.attach(&id, "observe"))
            .collect::<R<Vec<_>>>()?;
        assert!(l.cli(&["stop", &id])?.contains("reaped"));
        for (n, viewer) in viewers.iter_mut().enumerate() {
            viewer
                .until(15)
                .map_err(|e| format!("round {round}, viewer {n}: {e}"))?;
        }
        l.cli(&["remove", &id])?;
    }
    Ok(())
}

#[test]
fn a_shell_that_exited_while_a_job_holds_the_terminal_can_still_be_stopped_and_removed() -> R<()> {
    let l = lab("ex")?;
    let id = l.cli(&["create", "exited", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    p.send(
        5,
        b"trap '' HUP; (trap '' HUP; exec /bin/sleep 300) & echo $! > holder; exit\n",
    )?;
    let holder = l.file("holder")?.trim().parse::<i32>()?;
    wait_for("the shell to be seen as exited", || {
        l.cli(&["inspect", &id])
            .is_ok_and(|s| s.contains("running=false"))
    })?;
    assert!(
        !gone(holder),
        "the fixture's holder did not outlive its shell"
    );
    // Where the terminal stays open (Linux) the reply says the holder was left alone;
    // where it already closed (macOS) this is an ordinary confirmed stop.
    let stopped = l.cli(&["stop", &id])?;
    if cfg!(target_os = "linux") {
        assert!(stopped.contains("not signalled"), "{stopped}");
    } else {
        assert!(
            stopped.contains("not signalled") || stopped.contains("reaped"),
            "{stopped}"
        );
    }
    println!("stop after the shell exited with a holder alive: {stopped}");
    assert!(l.cli(&["inspect", &id])?.contains("\"state\":\"stopped\""));
    l.cli(&["remove", &id])?;
    assert!(!gone(holder), "Stop killed the surviving job");
    unsafe { libc::kill(holder, libc::SIGKILL) };
    Ok(())
}

#[test]
fn leftovers_of_an_interrupted_create_or_remove_do_not_stay_in_the_catalogue() -> R<()> {
    let l = lab("lo")?;
    let first = l.cli(&["create", "one", l.d.to_str().unwrap()])?;
    let store = l.d.join("store");
    // A create that died after making its directory and before publishing a record.
    let orphan = store.join("0123456789abcdef0123456789abcdef");
    fs::DirBuilder::new().mode(0o700).create(&orphan)?;
    // All metadata can be present without permission to launch yet.
    let staging = store.join("creating-00112233445566778899aabbccddeeff");
    fs::DirBuilder::new().mode(0o700).create(&staging)?;
    fs::write(staging.join("record"), b"{}")?;
    fs::write(staging.join("incarnation"), b"partial")?;
    let unknown = store.join("creating-11112233445566778899aabbccddeeff");
    fs::DirBuilder::new().mode(0o700).create(&unknown)?;
    fs::write(unknown.join("writer"), b"unknown")?;
    // A remove that died after hiding the entry.
    let retired = store.join("removed-fedcba9876543210fedcba9876543210");
    fs::DirBuilder::new().mode(0o700).create(&retired)?;
    fs::write(retired.join("record"), b"{}")?;
    // A partial list is reported as such and exits 4, never as a complete one.
    let partial = l.cmd().arg("list").output()?;
    assert_eq!(partial.status.code(), Some(4));
    assert!(String::from_utf8(partial.stdout)?.contains("\"partial\":true"));
    let second = l.cli(&["create", "two", l.d.to_str().unwrap()])?;
    assert!(!staging.exists());
    assert!(unknown.join("writer").exists());
    assert_eq!(l.cmd().arg("list").output()?.status.code(), Some(4));
    fs::remove_file(unknown.join("writer"))?;
    fs::remove_dir(unknown)?;
    let listed = l.cli(&["list"])?;
    assert!(listed.contains("\"partial\":false"), "{listed}");
    assert!(!orphan.exists() && !retired.exists());
    for id in [&first, &second] {
        assert!(listed.contains(id.as_str()));
        l.cli(&["stop", id])?;
        l.cli(&["remove", id])?;
    }
    Ok(())
}

#[test]
fn a_result_position_cannot_be_an_option_or_carry_control_characters() -> R<()> {
    let l = lab("rp")?;
    let id = l.cli(&["create", "position", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    for pos in ["--help", "-x:1", "a\u{1b}[2J:1"] {
        let e = l
            .cli(&["result", &id, pos, "message"])
            .unwrap_err()
            .to_string();
        assert!(e.contains("invalid result position"), "{pos:?}: {e}");
    }
    Ok(())
}

#[test]
fn stop_right_after_a_normal_exit_never_claims_something_holds_the_terminal() -> R<()> {
    let l = lab("ne")?;
    for round in 0..5 {
        let id = l.cli(&["create", "normal", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let mut p = l.attach(&id, "control")?;
        p.send(5, b"exit\n")?;
        wait_for("the shell to be seen as exited", || {
            l.cli(&["inspect", &id])
                .is_ok_and(|s| s.contains("running=false"))
        })?;
        let stopped = l.cli(&["stop", &id])?;
        assert!(
            stopped.contains("reaped") && !stopped.contains("not signalled"),
            "round {round}: {stopped}"
        );
        l.cli(&["remove", &id])?;
    }
    Ok(())
}

// ---- Two clients, one host: the first proof of docs/execution-backbone.md ----

/// A headless client in its own process: `kajo-host watch`. Returns its JSON report
/// and whether it exited successfully.
fn watch(l: &Lab, id: &str, target: &[&str]) -> R<(serde_json::Value, bool)> {
    let o = l
        .cmd()
        .args(["watch", id])
        .args(target)
        .args(["--timeout", "8000"])
        .output()?;
    let out = String::from_utf8(o.stdout)?;
    let line = out.lines().last().unwrap_or("");
    let v = serde_json::from_str(line).map_err(|e| format!("watch printed {out:?}: {e}"))?;
    Ok((v, o.status.success()))
}
fn spawn_watch(l: &Lab, id: &str, target: &[&str]) -> R<Child> {
    Ok(l.cmd()
        .args(["watch", id])
        .args(target)
        .args(["--timeout", "15000"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?)
}
fn finish_watch(c: Child) -> R<(serde_json::Value, bool)> {
    let o = c.wait_with_output()?;
    let out = String::from_utf8(o.stdout)?;
    let v = serde_json::from_str(out.lines().last().unwrap_or(""))
        .map_err(|e| format!("watch printed {out:?}: {e}"))?;
    Ok((v, o.status.success()))
}
fn observed(l: &Lab, id: &str, key: &str) -> R<String> {
    let s = l.cli(&["inspect", id])?;
    let v: serde_json::Value = serde_json::from_str(&s)?;
    let obs = v["observed"].as_str().unwrap_or("").to_owned();
    Ok(obs
        .split(' ')
        .find_map(|w| w.strip_prefix(&format!("{key}=")))
        .unwrap_or("")
        .to_owned())
}

#[test]
fn the_same_execution_survives_zero_clients_and_a_replacement_is_not_it() -> R<()> {
    let l = lab("se")?;
    let id = l.cli(&["create", "same", l.d.to_str().unwrap()])?;
    // Stops this terminal even if the test fails before it does so itself: dropping
    // the lab deletes its folder, after which nothing could.
    let _first = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    // A random, unexported shell variable: only the original shell process knows it.
    p.send(
        5,
        b"kajo_secret=$(od -An -N8 -tx8 /dev/urandom | tr -d ' \\n'); printf '%s:%s' \"$$\" \"$kajo_secret\" > before\n",
    )?;
    let before = l.file("before")?;
    let (first, ok) = watch(&l, &id, &[])?;
    assert!(ok && first["status"] == "live", "{first}");
    // Both clients go away.
    drop(p);
    wait_for("zero attachments", || {
        observed(&l, &id, "clients").is_ok_and(|c| c == "0")
            && observed(&l, &id, "controller_active").is_ok_and(|c| c == "false")
    })?;
    // Reattach both: the headless one first, then a writer.
    let (again, ok) = watch(&l, &id, &[])?;
    assert!(ok && again["status"] == "live", "{again}");
    let mut p = l.attach(&id, "control")?;
    p.send(
        5,
        b"printf '%s:%s' \"$$\" \"$kajo_secret\" > after; env | grep -c '^kajo_secret=' > exported\n",
    )?;
    assert_eq!(l.file("after")?, before, "a different shell answered");
    assert_eq!(l.file("exported")?.trim(), "0", "the variable was exported");
    drop(p);
    assert!(l.cli(&["stop", &id])?.contains("reaped"));
    l.cli(&["remove", &id])?;
    // A replacement with the same name is a different execution.
    let replacement = l.cli(&["create", "same", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &replacement);
    assert_ne!(replacement, id);
    // Let the new shell finish printing its prompt before counting its output.
    let mut bytes = observed(&l, &replacement, "bytes")?;
    wait_for("the replacement to go quiet", || {
        thread::sleep(Duration::from_millis(300));
        let now = observed(&l, &replacement, "bytes").unwrap_or_default();
        std::mem::replace(&mut bytes, now) == bytes
    })?;
    assert!(l.attach(&id, "observe").is_err(), "old handle attached");
    let (old, ok) = watch(&l, &id, &[])?;
    assert!(!ok, "old handle watched: {old}");
    assert_eq!(old["status"], "unavailable", "{old}");
    assert!(!old["why"].as_str().unwrap_or("").is_empty(), "{old}");
    // The old handle names a removed resource, so the catalogue refuses it before any
    // owner is reached. These checks confirm the replacement saw none of it (no
    // attachment, no controller, no output growth from echoed input); the owner's own
    // incarnation fence is tested in `the_owner_itself_refuses_…`.
    assert_eq!(observed(&l, &replacement, "clients")?, "0");
    assert_eq!(observed(&l, &replacement, "controller_active")?, "false");
    assert_eq!(observed(&l, &replacement, "bytes")?, bytes);
    println!("same shell {before} after zero clients; the old handle was refused");
    Ok(())
}

const FIXTURE: &str = "KAJO_TEST_FIXTURE";
/// The program the two-client proof runs inside its terminal: this test binary, started
/// by the terminal's shell with `FIXTURE` naming a directory. Wide and combining text,
/// a visit to the alternate screen, then a stable screen, one step at a time so each
/// reaches the clients as its own update, with a pause on the alternate screen until
/// the test, having looked at it, types a line.
#[test]
#[ignore = "a helper program, started inside a terminal by the two-client proof"]
fn fixture_program_for_the_two_client_proof() {
    let Some(dir) = std::env::var_os(FIXTURE).map(PathBuf::from) else {
        return;
    };
    let mut tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .unwrap();
    fn step(tty: &mut fs::File, bytes: &[u8], pause: bool) {
        tty.write_all(bytes).unwrap();
        tty.flush().unwrap();
        if pause {
            thread::sleep(Duration::from_millis(300));
        }
    }
    step(&mut tty, b"\x1b[2J\x1b[H", true);
    step(
        &mut tty,
        "wide:\u{754c}|combining:e\u{301}|end\r\n".as_bytes(),
        true,
    );
    step(
        &mut tty,
        b"\x1b[?1049h\x1b[2J\x1b[Halternate screen text",
        false,
    );
    fs::write(dir.join("on-alt"), "on").unwrap();
    let mut b = [0u8; 1];
    while tty.read(&mut b).unwrap() == 1 && b[0] != b'\n' {}
    step(&mut tty, b"\x1b[?1049l", true);
    step(&mut tty, b"after-alt\r\n", false);
    fs::write(dir.join("fixture-done"), "done").unwrap();
    thread::sleep(Duration::from_secs(60));
}

#[test]
fn two_clients_show_the_same_expected_grid_at_the_same_host_sequence() -> R<()> {
    let l = lab("sv")?;
    let id = l.cli(&["create", "view", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    // The terminal's shell starts this test binary as the fixture program, its own
    // output discarded: the fixture writes to the terminal itself.
    let dir = l.d.display().to_string();
    let exe = std::env::current_exe()?.display().to_string();
    // Typed into an interactive shell: no quote or control character may break it.
    assert!(
        !format!("{dir}{exe}")
            .chars()
            .any(|c| c == '\'' || c.is_control()),
        "{dir} {exe}"
    );
    let fixture = format!(
        "{FIXTURE}='{dir}' '{exe}' --ignored --exact fixture_program_for_the_two_client_proof --nocapture > /dev/null 2>&1\n"
    );
    let mut p = l.attach(&id, "control")?;
    // Both headless clients attach before anything happens: they must follow updates.
    // Quiet for 4 s: long enough that a slow test step cannot end them early.
    let a = spawn_watch(&l, &id, &["--quiet", "4000"])?;
    let b = spawn_watch(&l, &id, &["--quiet", "4000"])?;
    // The writer and both watchers are attached views before anything runs.
    wait_for("three attachments", || {
        observed(&l, &id, "clients").is_ok_and(|c| c == "3")
    })?;
    let start: u64 = observed(&l, &id, "seq")?.parse()?;
    // The writer's control lease lasts 5 s and is renewed only while it holds: renew
    // it before each step, so only a single step slower than 5 s can lose it, and
    // then the resize is refused and the test fails rather than passes.
    p.send(18, &[])?;
    p.send(5, fixture.as_bytes())?;
    l.file("on-alt")?;
    thread::sleep(Duration::from_millis(100));
    // While the program is on the alternate screen, a client sees exactly that.
    let (alt, ok) = watch(&l, &id, &[])?;
    assert!(ok, "{alt}");
    assert_eq!(alt["alternate_screen"], true, "{alt}");
    let on_alt = alt["sequence"]
        .as_u64()
        .ok_or("no alternate-screen sequence")?;
    let alt_text: Vec<String> = serde_json::from_value(alt["text"].clone())?;
    assert_eq!(alt_text[0], "alternate screen text", "{alt}");
    p.send(18, &[])?;
    p.send(5, b"\n")?;
    l.file("fixture-done")?;
    // The writer resizes while both are watching.
    p.send(18, &[])?;
    p.send(6, &[90, 0, 28, 0])?;
    let (a, a_ok) = finish_watch(a)?;
    let (b, b_ok) = finish_watch(b)?;
    let host_seq: u64 = observed(&l, &id, "seq")?.parse()?;
    // A third client attaches afterwards: it gets the same state as a snapshot.
    let (c, c_ok) = watch(&l, &id, &[])?;
    assert!(a_ok && b_ok && c_ok, "{a}\n{b}\n{c}");
    // Independently specified expectation, not just agreement between clients.
    let mut expected_text = vec![
        "wide:界|combining:e\u{301}|end".to_owned(),
        "after-alt".to_owned(),
    ];
    expected_text.resize(28, String::new());
    // Every cell's width: "wide:" narrow, the wide character and its spacer, then
    // "|combining:", e with its accent in one cell, "|end" and the empty rest narrow.
    let mut expected_widths = vec!["0".repeat(90); 28];
    expected_widths[0] = format!("0000012{}", "0".repeat(83));
    // a and b started before the fixture and are live at the host's final sequence.
    // The core shows live only after every update in between, so they applied each
    // one, including the alternate screen at `on_alt`, and the count says so.
    assert!(
        start < on_alt && on_alt < host_seq,
        "{start} {on_alt} {host_seq}"
    );
    for (who, v) in [("a", &a), ("b", &b)] {
        let first = v["first_sequence"].as_u64().ok_or("no first sequence")?;
        assert!(first <= start, "{who} started after the fixture: {v}");
        assert_eq!(
            v["updates"].as_u64(),
            Some(host_seq - first),
            "{who} skipped or repeated updates: {v}"
        );
    }
    assert_eq!(c["first_sequence"].as_u64(), Some(host_seq), "{c}");
    assert_eq!(c["updates"], 0, "{c}");
    for (who, v) in [("a", &a), ("b", &b), ("late", &c)] {
        assert_eq!(v["status"], "live", "{who}: {v}");
        let widths: Vec<String> = serde_json::from_value(v["widths"].clone())?;
        assert_eq!(widths, expected_widths, "{who}");
        assert_eq!(
            v["sequence"].as_u64(),
            Some(host_seq),
            "{who} at another cut: {v}"
        );
        assert_eq!(
            (v["columns"].as_u64(), v["rows"].as_u64()),
            (Some(90), Some(28)),
            "{who}"
        );
        assert_eq!(v["alternate_screen"], false, "{who}");
        assert_eq!(v["cursor"], serde_json::json!([0, 2]), "{who}");
        let text: Vec<String> = serde_json::from_value(v["text"].clone())?;
        assert_eq!(text, expected_text, "{who}");
    }
    // Same screen; they differ only in where they started and how many updates they
    // applied.
    let screen = |v: &serde_json::Value| {
        let mut v = v.clone();
        v["first_sequence"] = serde_json::Value::Null;
        v["updates"] = serde_json::Value::Null;
        v
    };
    assert_eq!(screen(&a), screen(&b));
    assert_eq!(screen(&a), screen(&c));
    // An observer's attempt to resize does not change the program's terminal.
    let mut observer = l.attach(&id, "observe")?;
    observer.send(6, &[100, 0, 30, 0])?;
    observer.until(0)?;
    assert_eq!(observed(&l, &id, "cols")?, "90");
    assert_eq!(observed(&l, &id, "rows")?, "28");
    println!(
        "three clients, one grid at host sequence {host_seq}; a from {} and b from {} applied every update, the alternate screen at {on_alt} included",
        a["first_sequence"], b["first_sequence"]
    );
    Ok(())
}

const VIEW_FIXTURE: &str = "KAJO_TEST_VIEW_FIXTURE";
/// The program the view proof runs inside the terminal it watches: this test binary,
/// started by that terminal's shell. Each step ends with its name on row 8 and waits
/// for the test to type a line.
#[test]
#[ignore = "a helper program, started inside a terminal by the view proof"]
fn fixture_program_for_the_view_proof() {
    if std::env::var_os(VIEW_FIXTURE).is_none() {
        return;
    }
    let mut tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .unwrap();
    let steps = [
        // Every style the view draws, true and palette colours, blank cells with a
        // background, wide and combining text, and a visible cursor away from the text.
        "\x1b[2J\x1b[H\x1b[1;31mbold red\x1b[0m \x1b[3;4mitalic under\x1b[0m \x1b[7minverse\x1b[0m \
         \x1b[9mstruck\x1b[0m \x1b[2mfaint\x1b[0m\r\n\
         \x1b[38;2;10;200;30;48;2;40;40;90mtrue colour\x1b[0m \x1b[32;44mpalette\x1b[0m \x1b[45m   \x1b[0m\r\n\
         wide:\u{754c}\u{754c}|combining:e\u{301}|end\r\n\
         a line that will get shorter\
         \x1b[7;1H\x1b[5mblink\x1b[0m \x1b[53mover\x1b[0m \x1b[8mhidden\x1b[0m\x1b[8;1Hview step 1\x1b[6;3H",
        // Changes over that screen, which the view draws cell by cell: a hidden cursor,
        // a wide character overwritten by two narrow ones, a shorter line, new colour on
        // old text, a wide character where nothing was, a background taken away, and
        // the rest of a line erased with a background colour.
        "\x1b[?25l\x1b[3;6Hab\x1b[4;1Hshort\x1b[K\x1b[1;1H\x1b[0;34mblue\x1b[0m\x1b[5;1H\u{754c}\
         \x1b[2;21H   \x1b[6;10H\x1b[44m\x1b[K\x1b[0m\x1b[8;1Hview step 2\x1b[K",
        // The alternate screen, then back with the cursor shown.
        "\x1b[?1049h\x1b[2J\x1b[Halternate\x1b[8;1Hview step 3",
        "\x1b[?1049l\x1b[?25h\x1b[8;1Hview step 4\x1b[K",
        // The cursor hidden again: only the view handing the terminal back can show it.
        "\x1b[?25l\x1b[8;1Hview step 5\x1b[K",
    ];
    for step in steps {
        tty.write_all(step.as_bytes()).unwrap();
        tty.flush().unwrap();
        let mut b = [0u8; 1];
        while tty.read(&mut b).unwrap() == 1 && b[0] != b'\n' {}
    }
}

/// Keeps control, or takes it again if a slow step let its 5 s lease lapse: a renewal,
/// then an acquisition the relay refuses while the lease is still held.
fn hold(p: &mut Peer) -> R<()> {
    p.send(18, &[])?;
    p.send(16, &[])
}

/// A terminal's cells as a fresh observer first receives them.
fn cells_of(l: &Lab, id: &str) -> R<kajo_client_core::wire::View> {
    let mut p = l.open(id, "observe")?;
    p.until(19)?;
    let mut v = kajo_client_core::wire::View::default();
    v.apply(&p.until(12)?)?;
    Ok(v)
}

type Cell = (u8, u16, String, Option<[u8; 3]>, Option<[u8; 3]>);
/// Rows `0..rows` of `v`, `cols` cells each: width, style, text and colours. A blank
/// cell reads as a space, as it looks.
fn drawn(v: &kajo_client_core::wire::View, rows: usize, cols: u16) -> R<Vec<Vec<Cell>>> {
    v.rows[..rows]
        .iter()
        .map(|row| {
            let mut cells = Vec::new();
            kajo_client_core::wire::read_cells(row, cols, |_, width, flags, text, fg, bg| {
                let text = if text.is_empty() { " " } else { text };
                cells.push((width, flags, text.to_owned(), fg, bg))
            })?;
            Ok(cells)
        })
        .collect()
}

/// Waits until a row of `watched` reads `marker` and the view running in `viewer`
/// shows the same cells and cursor; says which rows differ if it never does.
fn view_shows(l: &Lab, watched: &str, viewer: &str, marker: &str) -> R<()> {
    let cursor =
        |v: &kajo_client_core::wire::View| (v.meta[5] == 1).then_some((v.meta[2], v.meta[3]));
    let t = Instant::now();
    loop {
        // A refusal for a moment (an owner busy answering) is retried like a mismatch.
        let (host, view) = match (cells_of(l, watched), cells_of(l, viewer)) {
            (Ok(host), Ok(view)) => (host, view),
            (host, view) => {
                if t.elapsed() > Duration::from_secs(8) {
                    return Err(format!(
                        "{marker}: no screen from the watched terminal ({:?}) or the viewer ({:?})",
                        host.err().map(|e| e.to_string()),
                        view.err().map(|e| e.to_string())
                    )
                    .into());
                }
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let (cols, rows) = (host.meta[0], usize::from(host.meta[1]));
        let at_marker = kajo_client_core::view::text(&host)
            .iter()
            .any(|r| r == marker);
        let (want, got) = (drawn(&host, rows, cols)?, drawn(&view, rows, cols)?);
        if at_marker && want == got && cursor(&host) == cursor(&view) {
            return Ok(());
        }
        if t.elapsed() > Duration::from_secs(8) {
            // Each differing cell, (width, style, text, foreground, background); at
            // most three per row.
            let cells: Vec<String> = (0..rows)
                .flat_map(|y| {
                    (0..usize::from(cols))
                        .filter(|&x| want[y][x] != got[y][x])
                        .take(3)
                        .map(|x| {
                            format!(
                                "row {y} column {x}: host {:?} view {:?}",
                                want[y][x], got[y][x]
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            return Err(format!(
                "{marker} (reached: {at_marker}): cursor host {:?} view {:?}\n{}",
                cursor(&host),
                cursor(&view),
                cells.join("\n")
            )
            .into());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_attached_view_draws_the_cells_and_cursor_the_host_holds() -> R<()> {
    let l = lab("vw")?;
    let dir = l.d.display().to_string();
    let watched = l.cli(&["create", "watched", &dir])?;
    let _watched = Cleanup(&l, &watched);
    let viewer = l.cli(&["create", "viewer", &dir])?;
    let _viewer = Cleanup(&l, &viewer);
    let exe = std::env::current_exe()?.display().to_string();
    let store = l.d.join("store").display().to_string();
    // Typed into interactive shells: no quote or control character may break them.
    assert!(
        !format!("{exe}{store}{}", l.bin)
            .chars()
            .any(|c| c == '\'' || c.is_control()),
        "{exe} {store} {}",
        l.bin
    );
    let mut w = l.attach(&watched, "control")?;
    let mut v = l.attach(&viewer, "control")?;
    // One row taller: the view keeps its terminal's last row for its status line.
    hold(&mut w)?;
    w.send(6, &[50, 0, 10, 0])?;
    hold(&mut v)?;
    v.send(6, &[50, 0, 11, 0])?;
    wait_for("both sizes", || {
        observed(&l, &watched, "rows").is_ok_and(|r| r == "10")
            && observed(&l, &viewer, "rows").is_ok_and(|r| r == "11")
    })?;
    hold(&mut w)?;
    w.send(
        5,
        format!("{VIEW_FIXTURE}=1 '{exe}' --ignored --exact fixture_program_for_the_view_proof --nocapture > /dev/null 2>&1\n")
            .as_bytes(),
    )?;
    // The view, started by the viewer's shell, draws into the viewer's terminal, whose
    // own engine reads it: what that terminal then holds is what a person would see.
    // It attaches after the first step, so that one is drawn as a fresh screen.
    wait_for("the first step", || {
        cells_of(&l, &watched).is_ok_and(|s| kajo_client_core::view::text(&s)[7] == "view step 1")
    })?;
    hold(&mut v)?;
    v.send(
        5,
        format!(
            "KAJO_HOST_HOME='{store}' '{}' attach {watched} --observe\n",
            l.bin
        )
        .as_bytes(),
    )?;
    view_shows(&l, &watched, &viewer, "view step 1")?;
    // The status line names the role once the relay has acknowledged the attachment,
    // which can come after the first screen.
    wait_for("the status line", || {
        cells_of(&l, &viewer).is_ok_and(|s| {
            kajo_client_core::view::text(&s)[10].starts_with("observer  |  Ctrl-] d detach")
        })
    })?;
    for step in ["view step 2", "view step 3", "view step 4", "view step 5"] {
        hold(&mut w)?;
        w.send(5, b"\n")?;
        view_shows(&l, &watched, &viewer, step)?;
    }
    // Attached with --observe, the view offers no sending: Ctrl-] s opens no draft.
    hold(&mut v)?;
    v.send(5, &[29, b's'])?;
    status_reads(
        &l,
        &viewer,
        "observer  |  this view only observes",
        Duration::from_secs(8),
    )?;
    // Once the terminal has ended, Ctrl-] s leaves the end on the status line: the view
    // does not claim a role again.
    l.cli(&["stop", &watched])?;
    status_reads(&l, &viewer, "Terminal stream ended", Duration::from_secs(8))?;
    hold(&mut v)?;
    v.send(5, &[29, b's'])?;
    thread::sleep(Duration::from_millis(500));
    let status = host_text(&l, &viewer)?[10].clone();
    assert!(status.starts_with("Terminal stream ended"), "{status:?}");
    // Detaching gives the viewer's terminal back: its own screen, and the cursor the
    // view hid for step 5 shown again, then its shell running commands again.
    hold(&mut v)?;
    v.send(5, &[29, b'd'])?;
    wait_for("the viewer's own screen", || {
        cells_of(&l, &viewer).is_ok_and(|s| s.meta[4] == 0 && s.meta[5] == 1)
    })?;
    // Typed while the view may still be ending: the shell's prompt can share the row
    // with its answer ("$ view-42-gone"), while the typed line reads "$((6*7))".
    hold(&mut v)?;
    v.send(5, b"echo view-$((6*7))-gone\n")?;
    wait_for("the shell's answer", || {
        cells_of(&l, &viewer).is_ok_and(|s| {
            kajo_client_core::view::text(&s)
                .iter()
                .any(|r| r.ends_with("view-42-gone"))
        })
    })
    .map_err(|e| format!("{e}; the viewer shows {:#?}", host_text(&l, &viewer)))?;
    println!(
        "the view drew the host's cells and cursor at all five steps, and detaching handed the terminal back"
    );
    Ok(())
}

/// The two terminals of a view test, sized: `watched` 50×10, and `viewer` one row
/// taller for the view's status line. Returns a controlling peer on each.
fn view_terminals(l: &Lab, watched: &str, viewer: &str) -> R<(Peer, Peer)> {
    view_terminals_wide(l, watched, viewer, 50)
}
/// The same, `cols` wide: a status line holds more at 80 columns than at 50.
fn view_terminals_wide(l: &Lab, watched: &str, viewer: &str, cols: u8) -> R<(Peer, Peer)> {
    let mut w = l.attach(watched, "control")?;
    let mut v = l.attach(viewer, "control")?;
    hold(&mut w)?;
    w.send(6, &[cols, 0, 10, 0])?;
    hold(&mut v)?;
    v.send(6, &[cols, 0, 11, 0])?;
    wait_for("both sizes", || {
        observed(l, watched, "rows").is_ok_and(|r| r == "10")
            && observed(l, viewer, "rows").is_ok_and(|r| r == "11")
            && observed(l, viewer, "cols").is_ok_and(|c| c == cols.to_string())
    })?;
    Ok((w, v))
}
#[test]
fn a_silent_child_receives_the_resize_report_without_further_output() -> R<()> {
    let l = lab("rsz")?;
    let id = l.cli(&["create", "resize", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut writer = l.attach(&id, "control")?;
    let expected = "\x1b[48;28;90;504;810t";
    let command = format!(
        "stty raw -echo; printf '\\033[?2048h\\033[2J\\033[Hwaiting'; dd bs=1 count={} of=reply 2>/dev/null && mv reply received\n",
        expected.len()
    );
    writer.send(5, command.as_bytes())?;
    wait_for("the host to parse mode 2048", || {
        host_text(&l, &id).is_ok_and(|lines| lines[0] == "waiting")
    })?;
    writer.send(6, &[90, 0, 28, 0])?;
    assert_eq!(l.file("received")?, expected);
    Ok(())
}

fn pause_reader(l: &Lab, id: &str, inc: &str, token: &[u8; 32], count: usize) -> R<u64> {
    // Make just 512 bytes of room for the reports, independent of PTY
    // capacity. Synchronize by file, not by sending more terminal input.
    let command = b"stty raw -echo; echo ready > ready; \
        while [ ! -f ask ]; do sleep 0.02; done; \
        dd bs=1 count=512 of=prefix 2>/dev/null; cat queries; \
        while [ ! -f drain ]; do sleep 0.02; done; \
        dd bs=1 count=$(cat count) of=tail 2>/dev/null && mv tail received; \
        dd bs=1 count=1 of=next 2>/dev/null\n";
    let (kind, why) = raw(
        l,
        id,
        kajo_client_core::protocol::INPUT,
        inc,
        token,
        command,
    )?;
    assert_eq!(kind, 10, "{why}");
    l.file("ready")?;
    let (_, filled) =
        fill_until_short(|n, text| raw_receipt(l, id, inc, token, &submission(n, text)))?;
    assert!(filled >= 512);
    let queries = format!(
        "\x1b[?2048h\x1b[?1000h\x1b[2J\x1b[H{}waiting",
        "\x1b[6n".repeat(count)
    );
    fs::write(l.d.join("queries"), queries)?;
    fs::write(l.d.join("ask"), "")?;
    wait_for("the host to parse the queries", || {
        host_text(l, id).is_ok_and(|lines| lines[0] == "waiting")
    })?;
    Ok(filled)
}

#[test]
fn stop_does_not_wait_for_an_overflowing_terminal_reply_queue() -> R<()> {
    let l = lab("ovr")?;
    let id = l.cli(&["create", "overflow", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap();
    let token = raw_token(&l, &id, inc, &owner_key(&l, &id)?, 5000)?;
    pause_reader(&l, &id, inc, &token, 16384)?;
    assert!(observed(&l, &id, "reply_drops")?.parse::<u64>()? > 0);
    refused(raw(&l, &id, 5, inc, &token, b"x")?, "terminal reply");
    assert!(l.cli(&["stop", &id])?.contains("reaped"));
    Ok(())
}

#[test]
fn a_paused_reader_gets_whole_terminal_replies_before_later_input() -> R<()> {
    use kajo_client_core::protocol::{INPUT, INTERRUPT, KEY, MOUSE};
    let l = lab("dsr")?;
    let id = l.cli(&["create", "replies", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap();
    let token = raw_token(&l, &id, inc, &owner_key(&l, &id)?, 5000)?;
    let filled = pause_reader(&l, &id, inc, &token, 1360)?;
    // A distinguishable report from a later event must follow the pending suffix.
    let (kind, why) = raw(&l, &id, 6, inc, &token, &[90, 0, 28, 0])?;
    assert_eq!(kind, 10, "{why}");
    let reports = "\x1b[1;1R".repeat(1360) + "\x1b[48;28;90;504;810t";
    assert_eq!(observed(&l, &id, "reply_drops")?, "0");
    let request = submission(1, b"A");
    let receipt = || raw_receipt(&l, &id, inc, &token, &request);
    let r = receipt()?;
    assert_eq!((r.outcome, r.written), (REFUSED, 0), "{r:?}");
    assert!(r.why.contains("terminal reply"), "{r:?}");
    for (op, data) in [
        (INPUT, &b"x"[..]),
        (KEY, b"A"),
        (MOUSE, &[0, 0, 1, 0, 1, 0]),
        (INTERRUPT, &[]),
    ] {
        refused(raw(&l, &id, op, inc, &token, data)?, "terminal reply");
    }
    assert_eq!(submitted(&l, &id)?, filled);

    // Nothing else is printed or sent to the owner until every reply arrives.
    let padding = filled as usize - 512;
    fs::write(l.d.join("count"), (padding + reports.len()).to_string())?;
    fs::write(l.d.join("drain"), "")?;
    let received = l.file("received")?;
    assert_eq!(received.len(), padding + reports.len());
    for (offset, (got, expected)) in received
        .bytes()
        .skip(padding)
        .zip(reports.bytes())
        .enumerate()
    {
        assert_eq!(got, expected, "terminal reply byte {offset}");
    }
    let repeat = receipt()?;
    assert_eq!(
        (repeat.repeat, repeat.outcome, repeat.written),
        (true, REFUSED, 0)
    );
    let fresh = raw_receipt(&l, &id, inc, &token, &submission(2, b"B"))?;
    assert_eq!((fresh.outcome, fresh.written), (WRITTEN, 1));
    assert_eq!(l.file("next")?, "B");
    Ok(())
}

fn host_text(l: &Lab, id: &str) -> R<Vec<String>> {
    Ok(kajo_client_core::view::text(&cells_of(l, id)?))
}
/// Waits until the view's status line, the viewer's last row, starts with `prefix`;
/// says each line it read, in order, if it never does.
fn status_reads(l: &Lab, viewer: &str, prefix: &str, within: Duration) -> R<()> {
    let mut seen: Vec<String> = Vec::new();
    wait_up_to(
        &format!("a status line starting {prefix:?}"),
        within,
        || {
            if let Ok(t) = host_text(l, viewer)
                && seen.last() != Some(&t[10])
            {
                seen.push(t[10].clone());
            }
            seen.last().is_some_and(|s| s.starts_with(prefix))
        },
    )
    .map_err(|e| format!("{e}; it read, in order: {seen:?}").into())
}
/// The relay of the view attached to `handle`: the child of the `attach` process
/// whose arguments name that handle, which only this test's processes do.
fn view_relay(handle: &str) -> R<i32> {
    let ps = Command::new("ps")
        .args(["-A", "-ww", "-o", "pid=,ppid=,command="])
        .output()?;
    let all: Vec<(i32, i32, String)> = String::from_utf8(ps.stdout)?
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(' ')?;
            let (ppid, command) = rest.trim_start().split_once(' ')?;
            Some((pid.parse().ok()?, ppid.parse().ok()?, command.to_owned()))
        })
        .collect();
    let named = format!("attach {handle}");
    let view = all
        .iter()
        .find(|(_, _, command)| command.contains(&named))
        .ok_or("no view process")?
        .0;
    Ok(all
        .iter()
        .find(|(_, parent, _)| *parent == view)
        .ok_or("the view has no relay")?
        .0)
}
/// Takes control in the view (Ctrl-] a), again until the owner lets it: a lease the
/// lost relay held lasts up to 5 s.
fn view_takes_control(l: &Lab, viewer: &str, v: &mut Peer) -> R<()> {
    let t = Instant::now();
    loop {
        hold(v)?;
        v.send(5, &[29, b'a'])?;
        if status_reads(l, viewer, "controller  |", Duration::from_secs(1)).is_ok() {
            return Ok(());
        }
        if t.elapsed() > Duration::from_secs(10) {
            return Err("the view never took control again".into());
        }
    }
}

#[test]
fn after_its_relay_dies_the_view_reattaches_observing_and_drops_what_was_typed() -> R<()> {
    let l = lab("vr")?;
    let dir = l.d.display().to_string();
    let watched = l.cli(&["create", "watched", &dir])?;
    let _watched = Cleanup(&l, &watched);
    let viewer = l.cli(&["create", "viewer", &dir])?;
    let _viewer = Cleanup(&l, &viewer);
    let store = l.d.join("store").display().to_string();
    assert!(
        !format!("{store}{}", l.bin)
            .chars()
            .any(|c| c == '\'' || c.is_control())
    );
    let (mut w, mut v) = view_terminals(&l, &watched, &viewer)?;
    hold(&mut w)?;
    w.send(5, b"echo ready-$((1+1))\n")?;
    wait_for("the watched shell", || {
        host_text(&l, &watched).is_ok_and(|t| t.iter().any(|r| r == "ready-2"))
    })?;
    // The test's own writer steps aside: the view attaches taking control.
    w.send(17, &[])?;
    wait_for("control to be free", || {
        observed(&l, &watched, "controller_active").is_ok_and(|c| c == "false" || c == "0")
    })?;
    hold(&mut v)?;
    v.send(
        5,
        format!(
            "KAJO_HOST_HOME='{store}' '{}' attach {watched} --control\n",
            l.bin
        )
        .as_bytes(),
    )?;
    status_reads(&l, &viewer, "controller  |", Duration::from_secs(8))?;
    view_shows(&l, &watched, &viewer, "ready-2")?;
    hold(&mut v)?;
    v.send(5, b"echo before-$((2+2))\n")?;
    wait_for("typing through the view", || {
        host_text(&l, &watched).is_ok_and(|t| t.iter().any(|r| r == "before-4"))
    })?;
    // The connection goes: its relay is killed while the view holds control.
    let relay = view_relay(&watched)?;
    // SAFETY: a process this test started, found by its own handle.
    assert_eq!(unsafe { libc::kill(relay, libc::SIGKILL) }, 0);
    status_reads(
        &l,
        &viewer,
        "Connection lost, reconnecting; last keys may not",
        Duration::from_secs(8),
    )?;
    // Typed while lost: dropped, never sent once it is back.
    hold(&mut v)?;
    v.send(5, b"echo lost-$((3+3))\n")?;
    // Back as an observer although it first attached taking control, still warning
    // about the keys.
    let back = "observer (reconnected, last keys unconfirmed)  |";
    status_reads(&l, &viewer, back, Duration::from_secs(8))?;
    assert_ne!(view_relay(&watched)?, relay);
    view_shows(&l, &watched, &viewer, "before-4")?;
    // Typed while observing: not sent either. The view drops it itself: had it sent
    // anything, held or new, the host would have answered "read-only" on this line.
    hold(&mut v)?;
    v.send(5, b"echo watching-$((4+4))\n")?;
    thread::sleep(Duration::from_millis(500));
    let status = host_text(&l, &viewer)?[10].clone();
    assert!(status.starts_with(back), "{status:?}");
    view_takes_control(&l, &viewer, &mut v)?;
    hold(&mut v)?;
    v.send(5, b"echo after-$((5+5))\n")?;
    wait_for("typing after taking control again", || {
        host_text(&l, &watched).is_ok_and(|t| t.iter().any(|r| r == "after-10"))
    })
    .map_err(|e| {
        format!(
            "{e}\nwatched: {:#?}\nviewer: {:#?}",
            host_text(&l, &watched),
            host_text(&l, &viewer)
        )
    })?;
    let text = host_text(&l, &watched)?;
    assert!(
        !text
            .iter()
            .any(|r| r.contains("lost") || r.contains("watching")),
        "{text:#?}"
    );
    view_shows(&l, &watched, &viewer, "after-10")?;
    hold(&mut v)?;
    v.send(5, &[29, b'd'])?;
    wait_for("the viewer's own screen", || {
        cells_of(&l, &viewer).is_ok_and(|s| s.meta[4] == 0)
    })?;
    println!(
        "after its relay died the view reattached observing, sent nothing typed meanwhile, and took control again on request"
    );
    Ok(())
}

/// The watched shell has a line on it and its own writer steps aside, so a view can
/// take control.
fn watched_and_free(l: &Lab, watched: &str, w: &mut Peer) -> R<()> {
    hold(w)?;
    w.send(5, b"echo ready-$((1+1))\n")?;
    wait_for("the watched shell", || {
        host_text(l, watched).is_ok_and(|t| t.iter().any(|r| r == "ready-2"))
    })?;
    w.send(17, &[])?;
    wait_for("control to be free", || {
        observed(l, watched, "controller_active").is_ok_and(|c| c == "false" || c == "0")
    })
}
/// How many rows of `id` read exactly `line`.
fn rows_reading(l: &Lab, id: &str, line: &str) -> R<usize> {
    Ok(host_text(l, id)?.iter().filter(|r| *r == line).count())
}
/// Types into the view running in the viewer's terminal.
/// These tests read the screen through other connections. Discard what this one was
/// sent first: once its pipe fills, the relay blocks before the keys behind it.
fn type_in_view(v: &mut Peer, bytes: &[u8]) -> R<()> {
    while v.readable(0)? {
        v.get()?;
    }
    hold(v)?;
    v.send(5, bytes)
}
/// Opens a draft and waits until the view knows whether its host confirms sends:
/// Enter on the empty draft then says there is nothing to send. Before holding the
/// way back, a test needs that answer in. Leaves the draft open and empty.
fn view_knows_about_receipts(l: &Lab, viewer: &str, v: &mut Peer) -> R<()> {
    type_in_view(v, &[29, b's'])?;
    type_in_view(v, b"\r")?;
    wait_for("the host's answer about receipts", || {
        host_text(l, viewer).is_ok_and(|t| t[10].contains("(nothing to send)"))
    })
}

fn controlled_view(l: &Lab, watched: &str, viewer: &str) -> R<Peer> {
    let dir = l.d.display().to_string();
    let (mut w, mut v) = view_terminals_wide(l, watched, viewer, 100)?;
    watched_and_free(l, watched, &mut w)?;
    type_in_view(
        &mut v,
        format!(
            "KAJO_HOST_HOME='{dir}/store' '{}' attach {watched} --control\n",
            l.bin
        )
        .as_bytes(),
    )?;
    status_reads(l, viewer, "controller  |", Duration::from_secs(8))?;
    Ok(v)
}

/// Hold one real owner reply without delaying the view stream or renewals.
fn held_reply(
    l: &Lab,
    watched: &str,
    v: &mut Peer,
    keys: &[u8],
    op: u8,
) -> R<(std::os::unix::net::UnixStream, Vec<u8>)> {
    use kajo_client_core::protocol::{Req, frame, read};
    use std::os::unix::net::{UnixListener, UnixStream};

    let socket = resource(l, watched).join("socket");
    let owner = socket.with_file_name("owner");
    let delay = socket.with_file_name("delay");
    let listener = UnixListener::bind(&delay)?;
    listener.set_nonblocking(true)?;
    fs::rename(&socket, &owner)?;
    let intercept = || -> R<(UnixStream, Req)> {
        fs::rename(&delay, &socket)?;
        type_in_view(v, keys)?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            let (mut caller, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            caller.set_read_timeout(Some(Duration::from_secs(2)))?;
            let request = Req::read(&mut caller)?;
            if request.op == op {
                return Ok((caller, request));
            }
            let mut upstream = UnixStream::connect(&owner)?;
            upstream.set_read_timeout(Some(Duration::from_secs(2)))?;
            request.write(&mut upstream)?;
            let (kind, seq, body) = read(&mut upstream)?;
            caller.write_all(&frame(kind, seq, &body))?;
        }
        Err(format!("the view did not issue operation {op}").into())
    }();
    fs::rename(&owner, &socket)?;
    let (caller, request) = intercept?;
    let mut upstream = UnixStream::connect(socket)?;
    upstream.set_read_timeout(Some(Duration::from_secs(3)))?;
    request.write(&mut upstream)?;
    let (kind, seq, body) = read(&mut upstream)?;
    Ok((caller, frame(kind, seq, &body)))
}

fn view_with_held_receipt(
    l: &Lab,
    watched: &str,
    viewer: &str,
    line: &[u8],
) -> R<(Peer, std::os::unix::net::UnixStream, Vec<u8>)> {
    let mut v = controlled_view(l, watched, viewer)?;
    view_knows_about_receipts(l, viewer, &mut v)?;
    let (caller, answer) = held_reply(l, watched, &mut v, line, SUBMIT)?;
    let (kind, _, body) = kajo_client_core::protocol::read(&mut answer.as_slice())?;
    assert_eq!(kind, RECEIPT);
    assert_eq!(receipt(&body)?.written as usize, line.len());
    Ok((v, caller, answer))
}

#[test]
fn the_view_paints_end_before_a_delayed_exit_receipt_and_then_shows_both() -> R<()> {
    let l = lab("late")?;
    let dir = l.d.display().to_string();
    let watched = l.cli(&["create", "watched", &dir])?;
    let _watched = Cleanup(&l, &watched);
    let viewer = l.cli(&["create", "viewer", &dir])?;
    let _viewer = Cleanup(&l, &viewer);
    let (_v, mut caller, answer) = view_with_held_receipt(&l, &watched, &viewer, b"exit\r")?;
    // Release the receipt as soon as the real view paints END. There is
    // no minimum sleep competing with the owner's RPC deadline.
    status_reads(
        &l,
        &viewer,
        "Terminal stream ended | Awaiting receipt",
        Duration::from_secs(2),
    )?;
    caller.write_all(&answer)?;
    status_reads(
        &l,
        &viewer,
        "Terminal stream ended | Sent: written, 5 bytes",
        Duration::from_secs(5),
    )?;
    assert_eq!(submitted(&l, &watched)?, 5);
    Ok(())
}

#[test]
fn leaving_history_restores_the_live_grid_draft_and_delayed_receipt() -> R<()> {
    let l = lab("hist")?;
    let dir = l.d.display().to_string();
    let watched = l.cli(&["create", "watched", &dir])?;
    let _watched = Cleanup(&l, &watched);
    let viewer = l.cli(&["create", "viewer", &dir])?;
    let _viewer = Cleanup(&l, &viewer);
    let line = b"until test -f go; do sleep 0.05; done; echo result-$((6*7))\r";
    let (mut v, mut caller, answer) = view_with_held_receipt(&l, &watched, &viewer, line)?;
    type_in_view(&mut v, b"\x1dsnext\x1dh")?;
    status_reads(&l, &viewer, "History from row", Duration::from_secs(2))?;
    let cut = observed(&l, &viewer, "seq")?;
    caller.write_all(&answer)?;
    // Neither the receipt nor fresh shell output should repaint a frozen
    // page. Give the viewer time to consume both, then explicitly refresh.
    fs::write(l.d.join("go"), b"")?;
    wait_for("shell output behind history", || {
        rows_reading(&l, &watched, "result-42").is_ok_and(|n| n == 1)
    })?;
    thread::sleep(Duration::from_millis(150));
    assert_eq!(
        observed(&l, &viewer, "seq")?,
        cut,
        "repainted unchanged history"
    );
    type_in_view(&mut v, b"R")?;
    wait_for("explicit history refresh", || {
        observed(&l, &viewer, "seq").is_ok_and(|seq| seq != cut)
    })?;
    type_in_view(&mut v, b"q")?;
    status_reads(
        &l,
        &viewer,
        &format!("Send: next_  (last: written, {} bytes)", line.len()),
        Duration::from_secs(5),
    )?;
    view_shows(&l, &watched, &viewer, "result-42")?;
    assert_eq!(submitted(&l, &watched)?, line.len() as u64);
    Ok(())
}

#[test]
fn a_delayed_history_refusal_does_not_replace_live_status_after_quit() -> R<()> {
    use kajo_client_core::protocol::{ERR, PAGE, read};
    let l = lab("hpr")?;
    let dir = l.d.display().to_string();
    let watched = l.cli(&["create", "watched", &dir])?;
    let _watched = Cleanup(&l, &watched);
    let viewer = l.cli(&["create", "viewer", &dir])?;
    let _viewer = Cleanup(&l, &viewer);
    let mut v = controlled_view(&l, &watched, &viewer)?;
    let wait = Duration::from_secs(5);
    type_in_view(
        &mut v,
        b"until test -f go; do sleep 0.05; done; echo moved-$((6*7))\r",
    )?;
    type_in_view(&mut v, b"\x1dh")?;
    status_reads(&l, &viewer, "History from row", wait)?;
    fs::write(l.d.join("go"), b"")?;
    wait_for("the history cut to expire", || {
        rows_reading(&l, &watched, "moved-42").is_ok_and(|n| n == 1)
    })?;
    let (mut caller, refusal) = held_reply(&l, &watched, &mut v, b"[", PAGE)?;
    let (kind, _, reason) = read(&mut refusal.as_slice())?;
    assert_eq!(kind, ERR);
    assert!(reason.starts_with(b"history changed"));
    type_in_view(&mut v, b"q")?;
    status_reads(&l, &viewer, "controller  |", wait)?;
    caller.write_all(&refusal)?;
    // A second round trip proves the viewer consumed the delayed error.
    type_in_view(&mut v, b"\x1dh")?;
    status_reads(&l, &viewer, "History from row", wait)?;
    type_in_view(&mut v, b"q")?;
    status_reads(&l, &viewer, "controller  |", wait)?;
    Ok(())
}

#[test]
fn pasting_in_history_neither_navigates_nor_edits_the_hidden_draft() -> R<()> {
    let l = lab("hpa")?;
    let dir = l.d.display().to_string();
    let watched = l.cli(&["create", "watched", &dir])?;
    let _watched = Cleanup(&l, &watched);
    let viewer = l.cli(&["create", "viewer", &dir])?;
    let _viewer = Cleanup(&l, &viewer);
    let (mut w, mut v) = view_terminals_wide(&l, &watched, &viewer, 80)?;
    watched_and_free(&l, &watched, &mut w)?;
    type_in_view(
        &mut v,
        format!(
            "KAJO_HOST_HOME='{dir}/store' '{}' attach {watched} --control\n",
            l.bin
        )
        .as_bytes(),
    )?;
    let wait = Duration::from_secs(3);
    status_reads(&l, &viewer, "controller  |", wait)?;
    // The relay refuses the redundant acquisition before answering history.
    type_in_view(&mut v, b"\x1da\x1dsdraft\x1dh")?;
    status_reads(&l, &viewer, "History from row", wait)?;
    for chunk in [b"\x1b[20".as_slice(), b"0~qR", b"[]\x1b[20", b"1~"] {
        type_in_view(&mut v, chunk)?;
        thread::sleep(Duration::from_millis(80));
        assert!(host_text(&l, &viewer)?[10].starts_with("History from row"));
    }
    // Let a lone Escape actually close history before completing the opener.
    type_in_view(&mut v, b"\x1d\x1b")?;
    status_reads(&l, &viewer, "Send: draft_", wait)?;
    type_in_view(&mut v, b"[200~qR\r\x1b[201~")?;
    status_reads(&l, &viewer, "History from row", wait)?;
    // Both navigation keys may arrive in the same PTY read.
    type_in_view(&mut v, b"Rq")?;
    status_reads(&l, &viewer, "Send: draft_", wait)?;
    type_in_view(&mut v, b"ed")?;
    status_reads(&l, &viewer, "Send: drafted_", wait)?;
    assert_eq!(submitted(&l, &watched)?, 0);
    Ok(())
}

#[test]
fn delays_inside_paste_markers_never_send_or_cancel_a_draft() -> R<()> {
    let l = lab("marker")?;
    let dir = l.d.display().to_string();
    let watched = l.cli(&["create", "watched", &dir])?;
    let _watched = Cleanup(&l, &watched);
    let viewer = l.cli(&["create", "viewer", &dir])?;
    let _viewer = Cleanup(&l, &viewer);
    let store = l.d.join("store").display().to_string();
    // 80 columns: a whole pasted draft and its key hints fit on the status line.
    let (mut w, mut v) = view_terminals_wide(&l, &watched, &viewer, 80)?;
    watched_and_free(&l, &watched, &mut w)?;
    type_in_view(
        &mut v,
        format!(
            "KAJO_HOST_HOME='{store}' '{}' attach {watched} --control\n",
            l.bin
        )
        .as_bytes(),
    )?;
    status_reads(&l, &viewer, "controller  |", Duration::from_secs(8))?;
    view_knows_about_receipts(&l, &viewer, &mut v)?;
    for (before, after) in [
        (b"\x1b[20".as_slice(), b"0~a\rb\x1b[201~".as_slice()),
        (b"\x1b", b"[200~a\rb\x1b[201~"),
        (b"\x1b[200~a\rb\x1b[20", b"1~"),
        (b"\x1b[200~a\rb\x1b", b"[201~"),
    ] {
        type_in_view(&mut v, b"echo demo")?;
        status_reads(&l, &viewer, "Send: echo demo_", Duration::from_secs(3))?;
        type_in_view(&mut v, before)?;
        thread::sleep(Duration::from_millis(125));
        type_in_view(&mut v, after)?;
        status_reads(&l, &viewer, "Send: echo demoa·b_", Duration::from_secs(3))?;
        type_in_view(&mut v, b"\x03")?;
        status_reads(&l, &viewer, "controller  |", Duration::from_secs(3))?;
        assert_eq!(submitted(&l, &watched)?, 0);
        assert!(
            !host_text(&l, &watched)?
                .iter()
                .any(|r| r.contains("demo") || r.contains("200~"))
        );
        type_in_view(&mut v, &[29, b's'])?;
    }
    // A real standalone Escape still cancels; the next ordinary key is live.
    type_in_view(&mut v, b"discard")?;
    type_in_view(&mut v, b"\x1b")?;
    status_reads(&l, &viewer, "controller  |", Duration::from_secs(3))?;
    type_in_view(&mut v, b"echo back-$((1+1))\r")?;
    wait_for("normal input after cancellation", || {
        rows_reading(&l, &watched, "back-2").is_ok_and(|n| n == 1)
    })
}

#[test]
fn in_the_view_a_line_is_sent_once_with_its_receipt_and_only_with_control() -> R<()> {
    let l = lab("vd")?;
    let dir = l.d.display().to_string();
    let watched = l.cli(&["create", "watched", &dir])?;
    let _watched = Cleanup(&l, &watched);
    let viewer = l.cli(&["create", "viewer", &dir])?;
    let _viewer = Cleanup(&l, &viewer);
    let store = l.d.join("store").display().to_string();
    // 80 columns: a whole pasted draft and its key hints fit on the status line.
    let (mut w, mut v) = view_terminals_wide(&l, &watched, &viewer, 80)?;
    watched_and_free(&l, &watched, &mut w)?;
    type_in_view(
        &mut v,
        format!(
            "KAJO_HOST_HOME='{store}' '{}' attach {watched} --control\n",
            l.bin
        )
        .as_bytes(),
    )?;
    status_reads(&l, &viewer, "controller  |", Duration::from_secs(8))?;
    // Ctrl-] s opens a draft; what is typed stays in it, off the terminal.
    type_in_view(&mut v, &[29, b's'])?;
    status_reads(&l, &viewer, "Send: _", Duration::from_secs(8))?;
    type_in_view(&mut v, b"echo sent-$((6*7))")?;
    status_reads(
        &l,
        &viewer,
        "Send: echo sent-$((6*7))_",
        Duration::from_secs(8),
    )?;
    let text = host_text(&l, &watched)?;
    assert!(!text.iter().any(|r| r.contains("sent")), "{text:#?}");
    // Enter sends it once, with a carriage return, and the receipt is what it says.
    let line = "echo sent-$((6*7))\r";
    type_in_view(&mut v, b"\r")?;
    status_reads(
        &l,
        &viewer,
        &format!("controller  |  Sent: written, {} bytes", line.len()),
        Duration::from_secs(8),
    )?;
    wait_for("the line's output", || {
        rows_reading(&l, &watched, "sent-42").is_ok_and(|n| n == 1)
    })?;
    assert_eq!(submitted(&l, &watched)?, line.len() as u64);
    let text = host_text(&l, &watched)?;
    assert_eq!(
        text.iter()
            .filter(|r| r.contains("echo sent-$((6*7))"))
            .count(),
        1,
        "{text:#?}"
    );
    // A paste into a draft, while holding control, stays in it whole: its Esc, Ctrl-C
    // and line breaks neither cancel, send nor reach the terminal. Esc then cancels. The
    // new draft shows the last send's outcome as its note.
    type_in_view(&mut v, &[29, b's'])?;
    status_reads(
        &l,
        &viewer,
        &format!("Send: _  (last: written, {} bytes)", line.len()),
        Duration::from_secs(8),
    )?;
    type_in_view(
        &mut v,
        b"\x1b[200~echo pasted-$((2+2))\x1b[31m\x03\r\nsecond-$((3*3))\x1b[201~",
    )?;
    wait_for("the pasted draft", || {
        host_text(&l, &viewer)
            .is_ok_and(|t| t[10].starts_with("Send: echo pasted-$((2+2))[31m·second-$((3*3))_"))
    })?;
    type_in_view(&mut v, &[0x1b])?;
    status_reads(
        &l,
        &viewer,
        "controller  |  Ctrl-] d detach",
        Duration::from_secs(8),
    )?;
    thread::sleep(Duration::from_millis(500));
    let text = host_text(&l, &watched)?;
    assert!(
        !text
            .iter()
            .any(|r| r.contains("pasted") || r.contains("second")),
        "{text:#?}"
    );
    assert_eq!(submitted(&l, &watched)?, line.len() as u64);
    // Without control Enter says so and keeps the draft; Esc then cancels it.
    type_in_view(&mut v, &[29, b'r'])?;
    status_reads(&l, &viewer, "observer  |", Duration::from_secs(8))?;
    type_in_view(&mut v, &[29, b's'])?;
    type_in_view(&mut v, b"echo no-$((1+2))\r")?;
    status_reads(
        &l,
        &viewer,
        "Send: echo no-$((1+2))_  (take control first",
        Duration::from_secs(8),
    )?;
    type_in_view(&mut v, &[0x1b])?;
    status_reads(&l, &viewer, "observer  |", Duration::from_secs(8))?;
    thread::sleep(Duration::from_millis(500));
    assert_eq!(submitted(&l, &watched)?, line.len() as u64);
    assert_eq!(rows_reading(&l, &watched, "no-3")?, 0);
    // A draft open when the terminal ends goes offline, and cancelling it leaves the
    // end on the status line, not a role the view no longer has.
    type_in_view(&mut v, &[29, b's'])?;
    status_reads(&l, &viewer, "Send: _", Duration::from_secs(8))?;
    l.cli(&["stop", &watched])?;
    status_reads(&l, &viewer, "Send (offline): _", Duration::from_secs(8))?;
    type_in_view(&mut v, &[0x1b])?;
    status_reads(&l, &viewer, "Terminal stream ended", Duration::from_secs(8))?;
    println!(
        "a line sent from the view was written once with its receipt; without control nothing was; a draft outlived the terminal's end without claiming a role"
    );
    Ok(())
}

fn final_attachment(l: &Lab, id: &str, mode: &str) -> R<()> {
    use kajo_client_core::protocol::{ACK, CAPS, END, ROWS};
    let mut relay = l.open(id, mode)?;
    for kind in [CAPS, ROWS, END] {
        assert_eq!(relay.get()?.0, kind, "{mode}");
    }
    let (kind, role) = relay.get()?;
    assert_eq!(
        (kind, role.as_slice()),
        (ACK, b"observer".as_slice()),
        "{mode}"
    );
    Ok(())
}

// Linux reports the last slave close even while the session leader lives.
#[cfg(target_os = "linux")]
#[test]
fn pty_eof_ends_control_even_while_the_child_is_running() -> R<()> {
    use kajo_client_core::protocol::{ACQUIRE, RENEW};
    let l = lab("ecl")?;
    let id = l.cli(&["create", "eof", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap();
    let key = owner_key(&l, &id)?;
    let token = raw_token(&l, &id, inc, &key, 5000)?;
    let request = submission(42, b"exec /bin/sleep 30 </dev/null >/dev/null 2>&1\n");
    let sent = raw_receipt(&l, &id, inc, &token, &request)?;
    assert_eq!(sent.outcome, WRITTEN);
    wait_for("the last PTY slave to close", || {
        observed(&l, &id, "eof").is_ok_and(|e| e == "true")
    })?;
    assert_eq!(observed(&l, &id, "running")?, "true");
    assert_eq!(observed(&l, &id, "controller_active")?, "false");
    refused(raw(&l, &id, RENEW, inc, &token, &[])?, "lease required");
    refused(
        raw(&l, &id, ACQUIRE, inc, &key, &5000u32.to_le_bytes())?,
        "ended",
    );
    let repeat = raw_receipt(&l, &id, inc, &token, &request)?;
    assert_eq!(
        (repeat.repeat, repeat.outcome, repeat.written),
        (true, WRITTEN, sent.written)
    );
    let fresh = raw_receipt(&l, &id, inc, &token, &submission(43, b"x"))?;
    assert_eq!((fresh.outcome, fresh.written), (REFUSED, 0));
    assert!(fresh.why.contains("ended"), "{fresh:?}");
    final_attachment(&l, &id, "control")?;
    assert_eq!(observed(&l, &id, "controller_active")?, "false");
    assert!(l.cli(&["stop", &id])?.contains("reaped"));
    Ok(())
}

#[test]
fn attaching_to_an_ended_stream_shows_its_final_screen_as_ended() -> R<()> {
    let l = lab("en")?;
    let id = l.cli(&["create", "ended", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    p.send(5, b"echo last-words; exit\n")?;
    wait_for("the terminal to end", || {
        observed(&l, &id, "eof").is_ok_and(|e| e == "true")
    })?;
    drop(p);
    // The relay delivers the end before it acknowledges the attachment: a client
    // knows without a timer.
    final_attachment(&l, &id, "observe")?;
    final_attachment(&l, &id, "control")?;
    let (v, ok) = watch(&l, &id, &[])?;
    assert!(ok, "{v}");
    assert_eq!(v["status"], "ended", "{v}");
    let text: Vec<String> = serde_json::from_value(v["text"].clone())?;
    assert!(text.iter().any(|t| t.contains("last-words")), "{text:?}");
    // Its final sequence is reached; a later one will never come.
    let last = v["sequence"]
        .as_u64()
        .ok_or("no final sequence")?
        .to_string();
    let (at, ok) = watch(&l, &id, &["--until", &last])?;
    assert!(ok && at["status"] == "ended", "{at}");
    let (later, ok) = watch(&l, &id, &["--until", "999999"])?;
    assert!(!ok, "{later}");
    assert_eq!(later["status"], "ended", "{later}");

    // Pause the real relay after the initial grid, before END. The first
    // screen seen by an app must already be final, just as it is for watch.
    let (input, mut output) = std::io::pipe()?;
    let (held, paused) = std::sync::mpsc::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    let app = bind_through(&l, &id, |mut relay| {
        thread::spawn(move || {
            use kajo_client_core::protocol::{self, END};
            while let Ok((kind, seq, bytes)) = protocol::read(&mut relay) {
                if kind == END && (held.send(()).is_err() || wait.recv().is_err()) {
                    break;
                }
                if output
                    .write_all(&protocol::frame(kind, seq, &bytes))
                    .is_err()
                {
                    break;
                }
            }
        });
        input
    })?;
    paused.recv_timeout(Duration::from_secs(5))?;
    let early = app.next(150)?;
    resume.send(())?;
    assert_eq!(early["event"], "none", "{early}");
    let final_screen = app.until("screen")?;
    assert_eq!(final_screen["status"], "ended");
    assert_eq!(final_screen["sequence"], v["sequence"]);
    assert_eq!(final_screen["text"], v["text"]);
    Ok(())
}

// Input receipts (docs/input-receipts.md): owner, relay and `send`.
const FEATURES: u8 = 23;
const SUBMIT: u8 = 24;
const RECEIPT: u8 = 25;
#[derive(Debug, PartialEq)]
struct Receipt {
    id: u64,
    outcome: u8,
    repeat: bool,
    written: u32,
    total: u32,
    why: String,
}
const REFUSED: u8 = 0;
const WRITTEN: u8 = 1;
const PARTLY: u8 = 2;
const BUSY: u8 = 3;
fn receipt(b: &[u8]) -> R<Receipt> {
    if b.len() < 18 {
        return Err(format!("not a receipt: {b:?}").into());
    }
    Ok(Receipt {
        id: u64::from_le_bytes(b[..8].try_into()?),
        outcome: b[8],
        repeat: b[9] == 1,
        written: u32::from_le_bytes(b[10..14].try_into()?),
        total: u32::from_le_bytes(b[14..18].try_into()?),
        why: String::from_utf8_lossy(&b[18..]).into_owned(),
    })
}
fn submission(id: u64, text: &[u8]) -> Vec<u8> {
    let mut d = id.to_le_bytes().to_vec();
    d.extend(text);
    d
}
/// One request straight to the owner, answered with a receipt.
fn raw_receipt(l: &Lab, id: &str, inc: &str, key: &[u8; 32], data: &[u8]) -> R<Receipt> {
    use std::os::unix::net::UnixStream;
    let mut s = UnixStream::connect(resource(l, id).join("socket"))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut h = b"KPT1".to_vec();
    h.push(SUBMIT);
    for i in 0..16 {
        h.push(u8::from_str_radix(&inc[i * 2..i * 2 + 2], 16)?);
    }
    h.extend(key);
    h.extend((data.len() as u16).to_le_bytes());
    h.extend(data);
    s.write_all(&h)?;
    let mut head = [0; 17];
    s.read_exact(&mut head)?;
    let mut b = vec![0; u32::from_le_bytes(head[13..].try_into()?) as usize];
    s.read_exact(&mut b)?;
    assert_eq!(head[4], RECEIPT, "{}", String::from_utf8_lossy(&b));
    receipt(&b)
}
fn submitted(l: &Lab, id: &str) -> R<u64> {
    Ok(observed(l, id, "submitted")?.parse()?)
}
/// The next receipt on an attachment, skipping the view and acknowledgements.
fn next_receipt(p: &mut Peer) -> R<Receipt> {
    loop {
        let (k, b) = p.get()?;
        match k {
            RECEIPT => return receipt(&b),
            0 => return Err(String::from_utf8_lossy(&b).into_owned().into()),
            _ => {}
        }
    }
}
/// About `bytes` of shell comment lines: whole lines fill a terminal's input queue,
/// and anything that reaches a shell later does nothing.
fn comment_lines(bytes: usize) -> Vec<u8> {
    let line = [&b"#".repeat(63)[..], b"\n"].concat();
    line.repeat(bytes / 64)
}
/// Submits comment lines until one is not written in full: the terminal's input
/// queue is then full. Returns that receipt and the bytes written in all. Terminal
/// input queues differ (about 1 KiB on macOS, about 15 KiB on the Linux guest), so this does
/// not assume a size.
fn fill_until_short(mut submit: impl FnMut(u64, &[u8]) -> R<Receipt>) -> R<(Receipt, u64)> {
    let mut written = 0u64;
    for id in 1000..1032 {
        let r = submit(id, &comment_lines(8128))?;
        written += r.written as u64;
        if r.outcome != WRITTEN {
            return Ok((r, written));
        }
    }
    Err("32 submissions all written: the program is reading".into())
}
/// A program that never reads its terminal, in the foreground: started from a
/// script so the shell's own echo is done before the test goes on.
fn hold_the_terminal(l: &Lab, p: &mut Peer, name: &str) -> R<()> {
    p.send(5, format!("echo on > {name}; exec sleep 30\n").as_bytes())?;
    l.file(name)?;
    thread::sleep(Duration::from_millis(300));
    Ok(())
}

#[test]
fn the_owner_answers_each_submission_once_and_never_writes_an_id_twice() -> R<()> {
    let l = lab("rc")?;
    let id = l.cli(&["create", "receipts", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap();
    let token = raw_token(&l, &id, inc, &owner_key(&l, &id)?, 5000)?;
    let text = b"printf x >> appended\n";
    let n = text.len() as u32;
    let first = raw_receipt(&l, &id, inc, &token, &submission(11, text))?;
    assert_eq!(
        (
            first.id,
            first.outcome,
            first.repeat,
            first.written,
            first.total
        ),
        (11, WRITTEN, false, n, n),
        "{first:?}"
    );
    assert_eq!(l.file("appended")?, "x");
    assert_eq!(submitted(&l, &id)?, n as u64);
    // The same id again: its original receipt, flagged, and nothing written.
    let again = raw_receipt(&l, &id, inc, &token, &submission(11, text))?;
    assert_eq!(
        (again.outcome, again.repeat, again.written),
        (WRITTEN, true, n),
        "{again:?}"
    );
    thread::sleep(Duration::from_millis(300));
    assert_eq!(l.file("appended")?, "x", "the shell ran it twice");
    assert_eq!(submitted(&l, &id)?, n as u64);
    let stale = "00000000000000000000000000000000";
    // The ledger belongs to this incarnation: a stale one is refused first.
    let r = raw_receipt(&l, &id, stale, &token, &submission(11, text))?;
    assert_eq!((r.outcome, r.repeat), (REFUSED, false), "{r:?}");
    // Without the lease a repeat still gets its original receipt: "refused" would say
    // nothing was written, which is false, and nothing is written either way.
    let r = raw_receipt(&l, &id, inc, &[0; 32], &submission(11, text))?;
    assert_eq!(
        (r.outcome, r.repeat, r.written),
        (WRITTEN, true, n),
        "{r:?}"
    );
    // Refusals write nothing and say why.
    for (who, inc, key, data, why) in [
        ("stale", stale, token, submission(12, text), "stale"),
        ("no lease", inc, [0; 32], submission(13, text), "lease"),
        ("empty", inc, token, submission(14, b""), "empty"),
    ] {
        let r = raw_receipt(&l, &id, inc, &key, &data)?;
        assert_eq!((r.outcome, r.written), (REFUSED, 0), "{who}: {r:?}");
        assert!(r.why.contains(why), "{who}: {r:?}");
    }
    assert_eq!(submitted(&l, &id)?, n as u64);
    println!("owner receipts: written {n}, repeat not rewritten, three refusals");
    Ok(())
}

#[test]
fn a_program_that_stops_reading_gets_a_partly_written_receipt() -> R<()> {
    let l = lab("rw")?;
    let id = l.cli(&["create", "partial", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap().to_owned();
    let token = raw_token(&l, &id, &inc, &owner_key(&l, &id)?, 5000)?;
    let (kind, why) = raw(
        &l,
        &id,
        5,
        &inc,
        &token,
        b"echo on > holding; exec sleep 30\n",
    )?;
    assert_eq!(kind, 10, "{why}");
    l.file("holding")?;
    thread::sleep(Duration::from_millis(300));
    let (r, written) =
        fill_until_short(|n, text| raw_receipt(&l, &id, &inc, &token, &submission(n, text)))?;
    assert!(
        r.outcome == PARTLY && r.written > 0 && r.written < r.total,
        "{r:?}"
    );
    assert!(r.why.contains("not reading"), "{r:?}");
    assert_eq!(submitted(&l, &id)?, written);
    println!(
        "partly written: {} of {} bytes reached the terminal, {written} bytes in all",
        r.written, r.total
    );
    Ok(())
}

#[test]
fn a_shell_is_told_of_utf_8_and_of_what_was_chosen_for_it() -> R<()> {
    let l = lab("lu")?;
    let told = |name: &str, chosen: &[(&str, &str)]| -> R<String> {
        let made = (l.cmd().env_remove("LANG").envs(chosen.iter().copied()))
            .args(["create", name, l.d.to_str().unwrap()])
            .output()?;
        let id = String::from_utf8(made.stdout)?.trim().to_owned();
        let say = format!("echo \"$LANG|$LC_CTYPE|$LC_ALL|\" > {name}\n");
        l.cli(&["send", &id, &say])?;
        let told = l.file(name)?.trim().to_owned();
        l.cli(&["stop", &id])?;
        Ok(told)
    };
    // Which of the two names it is depends on the machine.
    let none = told("none", &[])?;
    assert!(["|C.UTF-8||", "|en_US.UTF-8||"].contains(&&*none), "{none}");
    assert_eq!(told("all", &[("LC_ALL", "C")])?, "||C|");
    assert_eq!(told("lang", &[("LANG", "C")])?, "C|||");
    Ok(())
}

#[test]
fn a_viewer_that_falls_behind_gets_the_newest_screen_next_and_the_end() -> R<()> {
    use kajo_client_core::protocol::{ACK, ASK_SEEN, CAPS, END, JOINED, RENEW, ROWS, SEEN};
    use kajo_client_core::session::{Event, Session};
    let l = lab("sl")?;
    let id = l.cli(&["create", "slow", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.open(&id, "observe")?;
    let mut s = Session::default();
    let g = s.attach();
    // Takes in what comes until nothing does, and says how many updates that were.
    let take = |p: &mut Peer, s: &mut Session| -> R<(usize, Option<u8>)> {
        let (mut updates, mut last) = (0, None);
        while p.readable(400)? {
            let (kind, b) = p.get()?;
            let event = s.frame(g, kind, p.seq, &b);
            assert!(!matches!(event, Event::Lost(..)), "{event:?}");
            updates += usize::from(matches!(kind, ROWS | JOINED));
            if !matches!(kind, CAPS | ACK) {
                last = Some(kind);
            }
            if kind == END {
                break;
            }
        }
        Ok((updates, last))
    };
    take(&mut p, &mut s)?;
    p.say(RENEW, ASK_SEEN, &[])?;
    assert_eq!(take(&mut p, &mut s)?, (0, Some(SEEN)));
    let shows = |s: &Session, text: &str| {
        let rows = kajo_client_core::view::text(s.replica.grid());
        rows.iter().any(|row| row.trim_end() == text)
    };
    // Many updates, and the viewer is silent about them.
    let run = "stty -echo; i=0; while [ $i -lt 60 ]; do i=$((i+1)); echo line $i; sleep .01; done; echo y > ran\n";
    l.cmd().args(["send", &id, run]).output()?;
    l.file("ran")?;
    let (updates, last) = take(&mut p, &mut s)?;
    assert!((2..60).contains(&updates), "{updates}");
    assert_eq!(last, Some(ROWS));
    assert!(!shows(&s, "line 60"));
    // It hears of the newest next, in one.
    let seen = s.seen().unwrap();
    p.say(SEEN, seen, &[])?;
    assert_eq!(take(&mut p, &mut s)?, (1, Some(JOINED)));
    assert!(shows(&s, "line 60"));
    assert!(p.seq > seen + 1, "{} after {seen}", p.seq);
    // The last screen and the end come even if it says nothing more.
    let run = "i=0; while [ $i -lt 30 ]; do i=$((i+1)); echo last $i; sleep .01; done; exit\n";
    l.cmd().args(["send", &id, run]).output()?;
    let until = Instant::now() + Duration::from_secs(8);
    while take(&mut p, &mut s)?.1 != Some(END) {
        assert!(Instant::now() < until, "no end");
    }
    assert!(shows(&s, "last 30"));
    Ok(())
}

#[test]
fn an_attached_view_goes_on_as_long_as_the_program_writes() -> R<()> {
    let l = lab("lv")?;
    let dir = l.d.display().to_string();
    let watched = l.cli(&["create", "watched", &dir])?;
    let _watched = Cleanup(&l, &watched);
    let viewer = l.cli(&["create", "viewer", &dir])?;
    let _viewer = Cleanup(&l, &viewer);
    let store = l.d.join("store").display().to_string();
    let attach = format!(
        "KAJO_HOST_HOME='{store}' '{}' attach {watched} --observe\n",
        l.bin
    );
    l.cmd().args(["send", &viewer, &attach]).output()?;
    wait_for("the status line", || {
        cells_of(&l, &viewer).is_ok_and(|s| {
            let rows = kajo_client_core::view::text(&s);
            rows.iter().any(|row| row.starts_with("observer"))
        })
    })?;
    // Far more than the relay lets go without an answer: 150 screens of several KiB.
    let run = "i=0; while [ $i -lt 150 ]; do i=$((i+1)); echo line $i of a program that writes; sleep .01; done\n";
    l.cmd().args(["send", &watched, run]).output()?;
    wait_for("the last line", || {
        cells_of(&l, &viewer).is_ok_and(|s| {
            let rows = kajo_client_core::view::text(&s);
            rows.iter().any(|row| row.starts_with("line 150 of"))
        })
    })
}

#[test]
fn send_says_what_happened_and_the_relay_refuses_what_it_must() -> R<()> {
    let l = lab("rs")?;
    let id = l.cli(&["create", "send", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let text = "printf y > sent\n";
    let o = l.cmd().args(["send", &id, text]).output()?;
    let v: serde_json::Value = serde_json::from_slice(o.stdout.trim_ascii())?;
    assert!(o.status.success(), "{v}");
    assert_eq!(v["state"], "written", "{v}");
    assert_eq!(
        (v["written"].as_u64(), v["of"].as_u64()),
        (Some(16), Some(16))
    );
    assert!(v["sequence"].as_u64().is_some(), "{v}");
    assert_eq!(l.file("sent")?, "y");
    assert_eq!(submitted(&l, &id)?, 16);
    // An observer may ask, and is told it cannot submit.
    let mut viewer = l.attach(&id, "observe")?;
    viewer.send(FEATURES, &[])?;
    assert_eq!(viewer.until(FEATURES)?, b"receipt-v1");
    viewer.send(SUBMIT, &submission(31, b"touch observer-wrote\n"))?;
    let r = next_receipt(&mut viewer)?;
    assert_eq!((r.id, r.outcome), (31, REFUSED), "{r:?}");
    assert!(r.why.contains("read-only"), "{r:?}");
    drop(viewer);
    // Someone else holds control: send cannot take it, and says so.
    let holder = l.attach(&id, "control")?;
    let o = l.cmd().args(["send", &id, "touch held\n"]).output()?;
    let v: serde_json::Value = serde_json::from_slice(o.stdout.trim_ascii())?;
    assert!(!o.status.success(), "{v}");
    assert_eq!(v["state"], "unavailable", "{v}");
    assert!(!v["why"].as_str().unwrap_or("").is_empty(), "{v}");
    drop(holder);
    assert_eq!(submitted(&l, &id)?, 16, "nothing else was written");
    assert!(!l.d.join("observer-wrote").exists() && !l.d.join("held").exists());
    Ok(())
}

#[test]
fn a_line_that_the_terminal_would_cut_is_refused_until_the_program_reads_keys() -> R<()> {
    let l = lab("ll")?;
    let id = l.cli(&["create", "long", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let send = |text: &str| -> R<serde_json::Value> {
        let o = l.cmd().args(["send", &id, text]).output()?;
        Ok(serde_json::from_slice(o.stdout.trim_ascii())?)
    };
    send(
        "echo a > lines; head -n 1 > short; stty raw -echo; echo b > keys; head -c 6000 > long; stty sane; echo c > end\n",
    )?;
    l.file("lines")?;
    let long = "a".repeat(6000);
    let v = send(&long)?;
    assert_eq!(v["state"], "refused", "{v}");
    assert_eq!(v["written"], 0, "{v}");
    assert!(v["why"].as_str().unwrap().contains("whole lines"), "{v}");
    // Nothing of it is in the way of what comes next, but what was sent of a line counts.
    let part = "b".repeat(if cfg!(target_os = "macos") { 600 } else { 2100 });
    assert_eq!(send(&part)?["state"], "written");
    assert_eq!(send(&part)?["state"], "refused");
    send("\n")?;
    l.file("keys")?;
    assert_eq!(l.file("short")?.trim(), part);
    assert_eq!(send(&long)?["state"], "written");
    l.file("end")?;
    assert_eq!(l.file("long")?, long);
    Ok(())
}

#[test]
fn text_arrives_whole_in_a_program_that_answers_every_character() -> R<()> {
    let l = lab("ec")?;
    let id = l.cli(&["create", "echo", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let send = |text: &str| -> R<serde_json::Value> {
        let o = l.cmd().args(["send", &id, text]).output()?;
        Ok(serde_json::from_slice(o.stdout.trim_ascii())?)
    };
    // It reads the next character only when it could write the one before, as a shell
    // does at its prompt.
    send(
        "stty raw -echo; echo a > keys; dd bs=1 count=6000 2> /dev/null && echo b > end; stty sane\n",
    )?;
    l.file("keys")?;
    let v = send(&"a".repeat(6000))?;
    assert_eq!(v["state"], "written", "{v}");
    l.file("end")?;
    Ok(())
}

#[test]
fn a_second_submission_while_one_is_outstanding_is_busy_not_queued() -> R<()> {
    let l = lab("rb")?;
    let id = l.cli(&["create", "busy", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    hold_the_terminal(&l, &mut p, "holding")?;
    p.send(FEATURES, &[])?;
    assert_eq!(p.until(FEATURES)?, b"receipt-v1");
    let (_, before) = fill_until_short(|n, text| {
        p.send(SUBMIT, &submission(n, text))?;
        next_receipt(&mut p)
    })?;
    // The queue is full, so the first waits its 250 ms; the second arrives meanwhile.
    p.send(SUBMIT, &submission(41, &comment_lines(8128)))?;
    p.send(SUBMIT, &submission(42, b"#second\n"))?;
    let a = next_receipt(&mut p)?;
    let b = next_receipt(&mut p)?;
    let (first, second) = if a.id == 41 { (a, b) } else { (b, a) };
    assert_eq!(
        (second.id, second.outcome, second.written),
        (42, BUSY, 0),
        "{second:?}"
    );
    assert!(
        first.id == 41 && matches!(first.outcome, PARTLY | REFUSED),
        "{first:?}"
    );
    assert_eq!(submitted(&l, &id)?, before + first.written as u64);
    // The owner never saw 42: sent again now, it is new to it, not a repeat.
    p.send(SUBMIT, &submission(42, b"#second\n"))?;
    let again = next_receipt(&mut p)?;
    assert_eq!(
        (again.id, again.repeat),
        (42, false),
        "the second was queued: {again:?}"
    );
    Ok(())
}

#[test]
fn an_answer_lost_after_the_write_leaves_one_copy_and_a_resend_is_not_written() -> R<()> {
    let l = lab("rl")?;
    let id = l.cli(&["create", "lost", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let text = b"printf z >> cut\n";
    let n = text.len() as u64;
    let mut p = l.attach(&id, "control")?;
    p.send(FEATURES, &[])?;
    p.until(FEATURES)?;
    p.send(SUBMIT, &submission(51, text))?;
    // The host wrote it; the client goes away before reading the receipt.
    wait_for("the write", || submitted(&l, &id).is_ok_and(|s| s == n))?;
    drop(p);
    assert_eq!(l.file("cut")?, "z");
    // The lost client's control lapses on the owner's clock, as it would after a
    // dropped connection.
    wait_for("control to lapse", || {
        observed(&l, &id, "controller_active").is_ok_and(|c| c == "false")
    })?;
    // A new attachment resends the same request: it is not written again.
    let mut p = l.attach(&id, "control")?;
    p.send(FEATURES, b"repeat-total-v1")?;
    assert_eq!(p.until(FEATURES)?, b"receipt-v1");
    p.send(SUBMIT, &submission(51, text))?;
    let r = next_receipt(&mut p)?;
    assert_eq!((r.id, r.outcome, r.repeat), (51, WRITTEN, true), "{r:?}");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(l.file("cut")?, "z", "written twice");
    assert_eq!(submitted(&l, &id)?, n);
    Ok(())
}

#[test]
#[ignore = "one minute of three concurrent output floods; run in release with --nocapture"]
fn concurrent_owner_soak() -> R<()> {
    let l = lab("soak")?;
    let first = l.cli(&["create", "one", l.d.to_str().unwrap()])?;
    let _one = Cleanup(&l, &first);
    let second = l.cli(&["create", "two", l.d.to_str().unwrap()])?;
    let _two = Cleanup(&l, &second);
    let third = l.cli(&["create", "three", l.d.to_str().unwrap()])?;
    let _three = Cleanup(&l, &third);
    let mut owners = vec![];
    for id in [&first, &second, &third] {
        let stalled = l.attach(id, "observe")?;
        let inc = id.split(':').nth(2).unwrap();
        let token = raw_token(&l, id, inc, &owner_key(&l, id)?, 5000)?;
        let pid = observed(&l, id, "owner_pid")?.parse::<u32>()?;
        assert_eq!(
            raw(&l, id, 5, inc, &token, b"exec yes long-running-build\n")?.0,
            10
        );
        owners.push((id, inc, token, pid, stalled, Vec::new()));
    }
    let start = Instant::now();
    println!("session,elapsed_ms,rss_kib,bytes,clients,receipt_us");
    for n in 1..=120 {
        thread::sleep(Duration::from_millis(500));
        for (i, (id, inc, key, pid, _, times)) in owners.iter_mut().enumerate() {
            assert_eq!(raw(&l, id, 18, inc, key, &[])?.0, 10);
            let t = Instant::now();
            let r = raw_receipt(&l, id, inc, key, &submission(n, b"#ok\n"))?;
            let us = t.elapsed().as_micros();
            assert_eq!((r.id, r.outcome, r.written), (n, WRITTEN, 4));
            times.push(us);
            if n == 1 || n % 10 == 0 {
                let ps = Command::new("/bin/ps")
                    .args(["-p", &pid.to_string(), "-o", "rss="])
                    .output()?;
                assert!(ps.status.success());
                let rss = String::from_utf8(ps.stdout)?.trim().parse::<u64>()?;
                let bytes = observed(&l, id, "bytes")?.parse::<u64>()?;
                let clients = observed(&l, id, "clients")?.parse::<usize>()?;
                println!(
                    "{i},{},{rss},{bytes},{clients},{us}",
                    start.elapsed().as_millis()
                );
            }
        }
    }
    for (i, (id, _, _, _, _, mut times)) in owners.into_iter().enumerate() {
        assert_eq!(observed(&l, id, "submitted")?, "480");
        assert_eq!(observed(&l, id, "clients")?, "0");
        times.sort_unstable();
        let t = Instant::now();
        assert!(l.cli(&["stop", id])?.contains("reaped"));
        println!(
            "owner={i} receipts=120 p50_us={} p95_us={} max_us={} stop_ms={}",
            times[59],
            times[113],
            times[119],
            t.elapsed().as_millis()
        );
    }
    Ok(())
}

#[test]
fn a_receipt_still_comes_promptly_while_output_floods() -> R<()> {
    // Keep an unread observer attached. The writer speaks straight to the
    // owner: the slow view must not delay or swallow its receipt.
    let l = lab("rf")?;
    let id = l.cli(&["create", "flood", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let _stalled = l.attach(&id, "observe")?;
    assert_eq!(observed(&l, &id, "clients")?, "1");
    let inc = id.split(':').nth(2).unwrap().to_owned();
    let token = raw_token(&l, &id, &inc, &owner_key(&l, &id)?, 5000)?;
    // Include the whole interval under pressure: the observer may already
    // have fallen behind by the time the first MiB reaches the owner.
    let start = Instant::now();
    let (kind, why) = raw(&l, &id, 5, &inc, &token, b"echo on > flooding; exec yes\n")?;
    assert_eq!(kind, 10, "{why}");
    l.file("flooding")?;
    // A real flood: over a megabyte of output before anything is submitted.
    wait_for("output to flood", || {
        observed(&l, &id, "bytes").is_ok_and(|b| b.parse::<u64>().unwrap_or(0) > 1 << 20)
    })?;
    let t = Instant::now();
    let r = raw_receipt(&l, &id, &inc, &token, &submission(61, b"#flood\n"))?;
    let took = t.elapsed();
    let total = start.elapsed();
    assert_eq!((r.id, r.outcome, r.written), (61, WRITTEN, 7), "{r:?}");
    assert!(total < Duration::from_secs(2), "{total:?}");
    println!("receipt under output flood: {took:?} from submit, {total:?} from flood start");
    wait_for("the stalled observer to be dropped", || {
        observed(&l, &id, "clients").is_ok_and(|n| n == "0")
    })?;
    // Keep yes running: Stop must not wait for the PTY queue to become idle.
    let stopped = l.cli(&["stop", &id])?;
    assert!(stopped.contains("reaped"), "{stopped}");
    Ok(())
}

#[test]
fn submissions_sent_one_after_another_are_never_busy() -> R<()> {
    // A client that waits for each receipt before the next submission follows the
    // rule, and must never be told another one is outstanding.
    let l = lab("rq")?;
    let id = l.cli(&["create", "sequence", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    p.send(FEATURES, &[])?;
    assert_eq!(p.until(FEATURES)?, b"receipt-v1");
    for n in 0..70u64 {
        let text = format!("#{n}\n");
        p.send(SUBMIT, &submission(100 + n, text.as_bytes()))?;
        let r = next_receipt(&mut p)?;
        assert_eq!(
            (r.id, r.outcome),
            (100 + n, WRITTEN),
            "submission {n}: {r:?}"
        );
    }
    // 70 later receipts: the first one's is no longer kept, its id still is.
    let written = submitted(&l, &id)?;
    // Older apps also mistake same-length repeated success for a fresh write.
    p.send(SUBMIT, &submission(169, b"#ab\n"))?;
    let same = next_receipt(&mut p)?;
    assert_eq!(
        (same.id, same.total, same.repeat, same.outcome, same.written),
        (169, 4, true, 4, 0),
        "{same:?}"
    );
    // This peer sent an empty FEATURES probe. Its receipt-v1 decoder only
    // retires a pending submission when the reply matches its current length.
    let changed = b"#different length\n";
    p.send(SUBMIT, &submission(169, changed))?;
    let old = next_receipt(&mut p)?;
    assert_eq!(
        (old.id, old.total, old.repeat, old.outcome, old.written),
        (169, changed.len() as u32, true, 4, 0),
        "{old:?}"
    );
    p.send(SUBMIT, &submission(100, b"#0\n"))?;
    let r = next_receipt(&mut p)?;
    assert_eq!(
        (r.id, r.outcome, r.repeat, r.written),
        (100, 4, true, 0),
        "{r:?}"
    );
    assert_eq!(submitted(&l, &id)?, written, "a duplicate was written");
    Ok(())
}

#[test]
fn typing_cannot_overtake_an_outstanding_submission() -> R<()> {
    // Enter typed right after a submission must not reach the terminal first and
    // run the line before the submitted text: while it is outstanding, typing is
    // refused, not queued.
    let l = lab("ro")?;
    let id = l.cli(&["create", "order", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    hold_the_terminal(&l, &mut p, "holding")?;
    p.send(FEATURES, &[])?;
    p.until(FEATURES)?;
    fill_until_short(|n, text| {
        p.send(SUBMIT, &submission(n, text))?;
        next_receipt(&mut p)
    })?;
    // This one waits its 250 ms on the full queue; Enter comes right behind it.
    p.send(SUBMIT, &submission(71, &comment_lines(8128)))?;
    p.send(5, b"\n")?;
    let (mut refused, mut receipt) = (None, None);
    while refused.is_none() || receipt.is_none() {
        let (k, b) = p.get()?;
        match k {
            0 => refused = Some(String::from_utf8_lossy(&b).into_owned()),
            RECEIPT => receipt = Some(self::receipt(&b)?),
            _ => {}
        }
    }
    let refused = refused.unwrap();
    assert!(refused.contains("outstanding"), "{refused}");
    assert_eq!(receipt.unwrap().id, 71);
    Ok(())
}

#[test]
fn an_expired_lease_and_an_ended_terminal_write_nothing() -> R<()> {
    let l = lab("re")?;
    let id = l.cli(&["create", "expiry", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap().to_owned();
    let key = owner_key(&l, &id)?;
    // A lease held for 100 ms has expired 200 ms later.
    let token = raw_token(&l, &id, &inc, &key, 100)?;
    thread::sleep(Duration::from_millis(200));
    let r = raw_receipt(&l, &id, &inc, &token, &submission(81, b"touch late\n"))?;
    assert_eq!((r.outcome, r.written), (REFUSED, 0), "{r:?}");
    assert!(r.why.contains("lease"), "{r:?}");
    // The shell exits; submitting to the ended terminal writes nothing.
    let token = raw_token(&l, &id, &inc, &key, 5000)?;
    let (kind, why) = raw(&l, &id, 5, &inc, &token, b"exit\n")?;
    assert_eq!(kind, 10, "{why}");
    wait_for("the terminal to end", || {
        observed(&l, &id, "eof").is_ok_and(|e| e == "true")
    })?;
    let r = raw_receipt(&l, &id, &inc, &token, &submission(82, b"touch after\n"))?;
    assert_eq!((r.outcome, r.written), (REFUSED, 0), "{r:?}");
    assert!(r.why.contains("ended"), "{r:?}");
    assert_eq!(submitted(&l, &id)?, 0);
    Ok(())
}

#[test]
fn a_submission_whose_caller_left_before_it_was_handled_is_not_written() -> R<()> {
    // If the owner is backed up past the relay's patience, the relay says "may have
    // been sent" and goes; its request must not be written later, behind the
    // client's back, while the client may already be submitting the next one.
    let l = lab("rg")?;
    let id = l.cli(&["create", "gone", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap().to_owned();
    let token = raw_token(&l, &id, &inc, &owner_key(&l, &id)?, 5000)?;
    let (kind, why) = raw(
        &l,
        &id,
        5,
        &inc,
        &token,
        b"echo on > holding; exec sleep 30\n",
    )?;
    assert_eq!(kind, 10, "{why}");
    l.file("holding")?;
    thread::sleep(Duration::from_millis(300));
    fill_until_short(|n, text| raw_receipt(&l, &id, &inc, &token, &submission(n, text)))?;
    // The owner spends 250 ms on this one; meanwhile 91 arrives and its caller leaves.
    let busy = {
        let (l, id, inc) = (
            Lab {
                d: l.d.clone(),
                bin: l.bin.clone(),
            },
            id.clone(),
            inc.clone(),
        );
        thread::spawn(move || {
            let r = raw_receipt(&l, &id, &inc, &token, &submission(90, &comment_lines(8128)));
            std::mem::forget(l);
            r.map_err(|e| e.to_string())
        })
    };
    thread::sleep(Duration::from_millis(60));
    {
        use std::os::unix::net::UnixStream;
        let mut s = UnixStream::connect(resource(&l, &id).join("socket"))?;
        let mut h = b"KPT1".to_vec();
        h.push(SUBMIT);
        for i in 0..16 {
            h.push(u8::from_str_radix(&inc[i * 2..i * 2 + 2], 16)?);
        }
        h.extend(token);
        let data = submission(91, b"#left\n");
        h.extend((data.len() as u16).to_le_bytes());
        h.extend(&data);
        s.write_all(&h)?;
        // Long enough for the owner to queue it, well inside its 250 ms on 90.
        thread::sleep(Duration::from_millis(50));
    }
    busy.join().map_err(|_| "busy submission")??;
    // Asked again, 91 is a repeat: its original receipt says why nothing was written.
    let r = raw_receipt(&l, &id, &inc, &token, &submission(91, b"#left\n"))?;
    assert_eq!(
        (r.outcome, r.repeat, r.written),
        (REFUSED, true, 0),
        "{r:?}"
    );
    assert!(r.why.contains("caller"), "{r:?}");
    Ok(())
}

#[test]
fn a_submission_held_up_on_one_terminal_does_not_make_another_busy() -> R<()> {
    let l = lab("ri")?;
    let one = l.cli(&["create", "one", l.d.to_str().unwrap()])?;
    let _one = Cleanup(&l, &one);
    let two = l.cli(&["create", "two", l.d.to_str().unwrap()])?;
    let _two = Cleanup(&l, &two);
    let mut p = l.attach(&one, "control")?;
    hold_the_terminal(&l, &mut p, "holding")?;
    p.send(FEATURES, &[])?;
    p.until(FEATURES)?;
    fill_until_short(|n, text| {
        p.send(SUBMIT, &submission(n, text))?;
        next_receipt(&mut p)
    })?;
    // One is held up for 250 ms; the other terminal takes its submission meanwhile.
    p.send(SUBMIT, &submission(95, &comment_lines(8128)))?;
    let o = l
        .cmd()
        .args(["send", &two, "printf w > other\n"])
        .output()?;
    let v: serde_json::Value = serde_json::from_slice(o.stdout.trim_ascii())?;
    assert_eq!(v["state"], "written", "{v}");
    assert_eq!(l.file("other")?, "w");
    assert_eq!(next_receipt(&mut p)?.id, 95);
    Ok(())
}

#[test]
fn the_owner_refuses_submissions_that_are_not_text() -> R<()> {
    let l = lab("rt")?;
    let id = l.cli(&["create", "text", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap();
    let token = raw_token(&l, &id, inc, &owner_key(&l, &id)?, 5000)?;
    // Escapes, interrupts and a paste break-out would act as keys, not text.
    for (n, bad) in [
        &b"touch broke-out\x1b[201~\n"[..],
        b"sleep 30\x03",
        b"\xff\xfe\n",
    ]
    .into_iter()
    .enumerate()
    {
        let r = raw_receipt(&l, &id, inc, &token, &submission(200 + n as u64, bad))?;
        assert_eq!((r.outcome, r.written), (REFUSED, 0), "{bad:?}: {r:?}");
        assert!(r.why.contains("text"), "{r:?}");
    }
    assert_eq!(submitted(&l, &id)?, 0);
    assert!(!l.d.join("broke-out").exists());
    // Newline, return and tab are text: accepted and written in full. Typed, not
    // pasted, they reach a line editor as the Enter and Tab keys; a comment line keeps
    // that harmless, and return alone runs a command.
    let tab = b"#a\tb\n";
    let r = raw_receipt(&l, &id, inc, &token, &submission(210, tab))?;
    assert_eq!((r.outcome, r.written), (WRITTEN, tab.len() as u32), "{r:?}");
    let ret = b"printf ok > returned\r";
    let r = raw_receipt(&l, &id, inc, &token, &submission(211, ret))?;
    assert_eq!((r.outcome, r.written), (WRITTEN, ret.len() as u32), "{r:?}");
    assert_eq!(l.file("returned")?, "ok");
    assert_eq!(submitted(&l, &id)?, (tab.len() + ret.len()) as u64);
    Ok(())
}

// Handoff with receipts (docs/execution-backbone.md, "Authority across handoff").
/// One request straight to the owner; its answer's kind and raw payload.
fn raw_frame(
    l: &Lab,
    id: &str,
    op: u8,
    inc: &str,
    key: &[u8; 32],
    data: &[u8],
) -> R<(u8, Vec<u8>)> {
    use std::os::unix::net::UnixStream;
    let mut s = UnixStream::connect(resource(l, id).join("socket"))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut h = b"KPT1".to_vec();
    h.push(op);
    for i in 0..16 {
        h.push(u8::from_str_radix(&inc[i * 2..i * 2 + 2], 16)?);
    }
    h.extend(key);
    h.extend((data.len() as u16).to_le_bytes());
    h.extend(data);
    s.write_all(&h)?;
    let mut head = [0; 17];
    s.read_exact(&mut head)?;
    let mut b = vec![0; u32::from_le_bytes(head[13..].try_into()?) as usize];
    s.read_exact(&mut b)?;
    Ok((head[4], b))
}
/// Waits until `name` reads exactly `want`, then a little longer to see it stay so.
fn settles_to(l: &Lab, name: &str, want: &str) -> R<()> {
    let read = || fs::read_to_string(l.d.join(name)).unwrap_or_default();
    wait_for(&format!("{name} to read {want:?}"), || read() == want)?;
    thread::sleep(Duration::from_millis(300));
    assert_eq!(read(), want, "{name} changed afterwards");
    Ok(())
}
/// Takes control for `ms`, or says why not.
fn try_token(l: &Lab, id: &str, inc: &str, key: &[u8; 32], ms: u32) -> R<[u8; 32]> {
    match raw_frame(l, id, 16, inc, key, &ms.to_le_bytes())? {
        (10, b) => Ok(b
            .try_into()
            .map_err(|b: Vec<u8>| format!("a token of {} bytes", b.len()))?),
        (_, why) => Err(String::from_utf8_lossy(&why).into_owned().into()),
    }
}

#[test]
fn after_control_passes_the_old_writer_can_neither_write_resize_nor_release() -> R<()> {
    let l = lab("rh")?;
    let id = l.cli(&["create", "handoff", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let inc = id.split(':').nth(2).unwrap().to_owned();
    let key = owner_key(&l, &id)?;
    let lease_required = |(kind, b): (u8, Vec<u8>), what: &str| {
        let why = String::from_utf8_lossy(&b).into_owned();
        assert_eq!(kind, 0, "{what} was accepted: {why}");
        assert!(why.contains("lease required"), "{what}: {why}");
    };
    // Two clients ask for control together, each for 600 ms. The owner takes them in
    // turn: exactly one gets it and the other is told control is held.
    let start = std::sync::Barrier::new(2);
    let results: Vec<Result<[u8; 32], String>> = thread::scope(|scope| {
        let racers: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    try_token(&l, &id, &inc, &key, 600).map_err(|e| e.to_string())
                })
            })
            .collect();
        racers.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let winners: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
    assert_eq!(winners.len(), 1, "{results:?}");
    let old = *winners[0];
    let lost = results.iter().find_map(|r| r.as_ref().err()).unwrap();
    assert!(lost.contains("controller busy"), "{lost}");
    // The winner submits once.
    let a = b"printf a >> handoff\n";
    let r = raw_receipt(&l, &id, &inc, &old, &submission(1, a))?;
    assert_eq!(r.outcome, WRITTEN, "{r:?}");
    // Its lease runs out (a laptop asleep, a phone out of range); the other client
    // takes control.
    thread::sleep(Duration::from_millis(750));
    let new = try_token(&l, &id, &inc, &key, 5000)?;
    let cols = observed(&l, &id, "cols")?;
    // What the old writer still had on its way arrives now, and does nothing.
    let r = raw_receipt(
        &l,
        &id,
        &inc,
        &old,
        &submission(2, b"printf X >> handoff\n"),
    )?;
    assert_eq!((r.outcome, r.written), (REFUSED, 0), "{r:?}");
    assert!(r.why.contains("lease required"), "{r:?}");
    lease_required(
        raw_frame(&l, &id, 5, &inc, &old, b"printf Y >> handoff\n")?,
        "typing",
    );
    lease_required(
        raw_frame(&l, &id, 6, &inc, &old, &[90, 0, 30, 0])?,
        "resize",
    );
    // A sleeping desk renews on a timer; accepted, that would take control back.
    lease_required(raw_frame(&l, &id, 18, &inc, &old, &[])?, "renewal");
    lease_required(raw_frame(&l, &id, 17, &inc, &old, &[])?, "release");
    assert_eq!(observed(&l, &id, "cols")?, cols, "the old writer resized");
    // None of it cancelled or took over the new writer's control.
    assert_eq!(observed(&l, &id, "controller_active")?, "true");
    let b = b"printf b >> handoff\n";
    let r = raw_receipt(&l, &id, &inc, &new, &submission(3, b))?;
    assert_eq!(r.outcome, WRITTEN, "{r:?}");
    // Only the two writers' own text ran, in order; nothing of the old one's later.
    settles_to(&l, "handoff", "ab")?;
    assert_eq!(submitted(&l, &id)?, (a.len() + b.len()) as u64);
    Ok(())
}

#[test]
fn a_desk_client_whose_control_lapsed_gets_a_refused_receipt_after_a_phone_takes_over() -> R<()> {
    let l = lab("rd")?;
    let id = l.cli(&["create", "desk", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut desk = l.attach(&id, "control")?;
    desk.send(FEATURES, &[])?;
    desk.until(FEATURES)?;
    let a = b"printf a >> desk\n";
    desk.send(SUBMIT, &submission(1, a))?;
    assert_eq!(next_receipt(&mut desk)?.outcome, WRITTEN);
    // The desk stops renewing (asleep); its control lapses on the owner's clock.
    wait_for("the desk's control to lapse", || {
        observed(&l, &id, "controller_active").is_ok_and(|c| c == "false")
    })?;
    let mut phone = l.attach(&id, "control")?;
    phone.send(FEATURES, &[])?;
    phone.until(FEATURES)?;
    // The desk wakes and submits what it had: refused, nothing written.
    desk.send(SUBMIT, &submission(2, b"printf X >> desk\n"))?;
    let r = next_receipt(&mut desk)?;
    assert_eq!((r.outcome, r.written), (REFUSED, 0), "{r:?}");
    assert!(r.why.contains("lease required"), "{r:?}");
    let b = b"printf b >> desk\n";
    phone.send(SUBMIT, &submission(3, b))?;
    assert_eq!(next_receipt(&mut phone)?.outcome, WRITTEN);
    settles_to(&l, "desk", "ab")?;
    assert_eq!(submitted(&l, &id)?, (a.len() + b.len()) as u64);
    Ok(())
}

#[test]
fn a_device_takes_control_only_when_asked_to_and_the_other_can_then_only_watch() -> R<()> {
    use kajo_client_core::protocol::{ACK, ACQUIRE, ERR, RELEASE, RENEW, TAKE_OVER};
    let l = lab("rtc")?;
    let id = l.cli(&["create", "over", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let ready = |policy| -> R<Peer> {
        let mut peer = l.attach(&id, policy)?;
        peer.send(FEATURES, &[])?;
        peer.until(FEATURES)?;
        Ok(peer)
    };
    let role = |peer: &mut Peer| peer.until(ACK);
    let mut desk = ready("control")?;
    let mut phone = ready("interactive")?;
    let a = b"printf a >> over\n";
    desk.send(SUBMIT, &submission(1, a))?;
    assert_eq!(next_receipt(&mut desk)?.outcome, WRITTEN);
    // Asking is refused while the desk has it, and an unknown word is only asking.
    for asked in [b"".as_slice(), b"please"] {
        phone.send(ACQUIRE, asked)?;
        let refused = role(&mut phone).unwrap_err().to_string();
        assert!(refused.contains("controller busy"), "{refused}");
    }
    phone.send(ACQUIRE, TAKE_OVER)?;
    assert_eq!(role(&mut phone)?, b"controller");
    // What the desk still sends is not typed, and it is told that it only watches.
    desk.send(SUBMIT, &submission(2, b"printf X >> over\n"))?;
    let r = next_receipt(&mut desk)?;
    assert_eq!((r.outcome, r.written), (REFUSED, 0), "{r:?}");
    desk.send(RENEW, &[])?;
    assert_eq!(role(&mut desk)?, b"observer");
    let why = String::from_utf8(desk.until(ERR)?)?;
    assert!(why.contains("take control again"), "{why}");
    let b = b"printf b >> over\n";
    phone.send(SUBMIT, &submission(3, b))?;
    assert_eq!(next_receipt(&mut phone)?.outcome, WRITTEN);
    // The desk goes on on the same attachment: refused when it asks, not when it takes.
    desk.send(ACQUIRE, &[])?;
    assert!(role(&mut desk).is_err());
    desk.send(ACQUIRE, TAKE_OVER)?;
    assert_eq!(role(&mut desk)?, b"controller");
    // The phone leaves, which gives back nothing that is not its own any more.
    phone.send(RELEASE, &[])?;
    role(&mut phone)?;
    let c = b"printf c >> over\n";
    desk.send(SUBMIT, &submission(4, c))?;
    assert_eq!(next_receipt(&mut desk)?.outcome, WRITTEN);
    settles_to(&l, "over", "abc")?;
    assert_eq!(submitted(&l, &id)?, (a.len() + b.len() + c.len()) as u64);
    // Who only observes cannot take control either.
    let mut watcher = ready("observe")?;
    watcher.send(ACQUIRE, TAKE_OVER)?;
    assert!(role(&mut watcher).is_err());
    assert_eq!(observed(&l, &id, "controller_active")?, "true");
    Ok(())
}

// ---- The binding (docs/platform-boundary.md): what a native app calls ----
use std::ffi::{CStr, CString, c_char};

/// A session through the C binding over a relay this test starts: the binding takes
/// the relay's pipes, so the app side starts nothing.
struct Bound {
    s: u64,
    /// The relay this test started, if any (none over SSH: the host starts it).
    relay: Option<Child>,
    /// The latest screen event, whichever helper read it: as an app keeps it.
    screen: std::cell::RefCell<Option<serde_json::Value>>,
}
impl Drop for Bound {
    fn drop(&mut self) {
        kajo_client_binding::kajo_client_close(self.s);
        if let Some(relay) = self.relay.as_mut() {
            let _ = relay.kill();
            let _ = relay.wait();
        }
    }
}
fn answer(p: *mut c_char) -> R<serde_json::Value> {
    // SAFETY: the binding's answer, read once and freed once.
    let v = serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str()?)?;
    unsafe { kajo_client_binding::kajo_client_free(p) };
    Ok(v)
}
fn bind(l: &Lab, id: &str) -> R<Bound> {
    bind_through(l, id, std::convert::identity)
}
fn bind_through<T: std::os::fd::IntoRawFd>(
    l: &Lab,
    id: &str,
    output: impl FnOnce(ChildStdout) -> T,
) -> R<Bound> {
    use std::os::fd::IntoRawFd;
    let mut relay = l
        .cmd()
        .arg("rpc")
        .stderr(Stdio::null())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let read_fd = output(relay.stdout.take().unwrap()).into_raw_fd();
    let write_fd = relay.stdin.take().unwrap().into_raw_fd();
    let request = serde_json::json!({"handle": id, "read_fd": read_fd, "write_fd": write_fd});
    let opened = (|| -> R<u64> {
        let c = CString::new(request.to_string())?;
        // SAFETY: a valid C string for the call; the descriptors are handed over.
        let v = answer(unsafe { kajo_client_binding::kajo_client_open(c.as_ptr()) })?;
        Ok(v["session"].as_u64().ok_or_else(|| format!("open: {v}"))?)
    })();
    let s = match opened {
        Ok(s) => s,
        Err(e) => {
            let _ = relay.kill();
            let _ = relay.wait();
            return Err(e);
        }
    };
    Ok(Bound {
        s,
        relay: Some(relay),
        screen: Default::default(),
    })
}
impl Bound {
    fn act(&self, intent: serde_json::Value) -> R<()> {
        let c = CString::new(intent.to_string())?;
        // SAFETY: a valid C string for the call.
        let v = answer(unsafe { kajo_client_binding::kajo_client_act(self.s, c.as_ptr()) })?;
        if v["ok"] == true {
            Ok(())
        } else {
            Err(format!("{intent}: {v}").into())
        }
    }
    fn next(&self, ms: u32) -> R<serde_json::Value> {
        let e = answer(kajo_client_binding::kajo_client_next(self.s, ms))?;
        if e["event"] == "screen" {
            *self.screen.borrow_mut() = Some(e.clone());
        }
        Ok(e)
    }
    /// The first event of this kind, skipping others.
    fn until(&self, event: &str) -> R<serde_json::Value> {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            let e = self.next(500)?;
            if e["event"] == event {
                return Ok(e);
            }
            if e["event"] == "disconnected" || Instant::now() > end {
                return Err(format!("waiting for {event}: {e}").into());
            }
        }
    }
    /// The latest screen, once `quiet` passes with no event.
    fn settled(&self, quiet: u32) -> R<serde_json::Value> {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let e = self.next(quiet)?;
            if e["event"] == "disconnected" || Instant::now() > end {
                return Err(format!("the screen never settled: {e}").into());
            }
            if e["event"] == "none"
                && let Some(screen) = self.screen.borrow().clone()
            {
                return Ok(screen);
            }
        }
    }
}

#[test]
fn history_while_streaming_keeps_observers_read_only_and_receipts_live() -> R<()> {
    use serde_json::json;
    let l = lab("h97")?;
    let id = l.cli(&["create", "history", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let writer = bind(&l, &id)?;
    let a = bind(&l, &id)?;
    let b = bind(&l, &id)?;
    for peer in [&writer, &a, &b] {
        assert_eq!(peer.until("role")?["role"], "observer");
        peer.settled(80)?;
    }
    writer.act(json!({"act":"control"}))?;
    assert_eq!(writer.until("role")?["role"], "controller");
    a.act(json!({"act":"history"}))?;
    assert_eq!(a.until("history")?["status"], "empty");
    let submit = |n: u64, text: &str| -> R<()> {
        writer.act(json!({"act":"submit","id":n,"text":text}))?;
        let receipt = writer.until("receipt")?;
        assert_eq!(receipt["state"], "written", "{receipt}");
        Ok(())
    };
    submit(
        1,
        "stty size > before; i=0; while [ $i -lt 100 ]; do echo failed-界-$i; i=$((i+1)); done; echo ready > flag\n",
    )?;
    l.file("flag")?;
    a.settled(100)?;
    let search = json!({"act":"search","text":"failed-界-","limit":16});
    a.act(search.clone())?;
    let first = a.until("history")?;
    assert_eq!(first["handle"], id);
    assert_eq!(first["partial"], true);
    assert_eq!(first["matches"].as_array().unwrap().len(), 16, "{first}");
    let more =
        json!({"act":"history","sequence":first["sequence"],"before":first["start"],"limit":8});
    a.act(more.clone())?;
    let older = a.until("history")?;
    assert_eq!(older["sequence"], first["sequence"]);
    assert_eq!(
        older["start"].as_u64().unwrap() + 8,
        first["start"].as_u64().unwrap()
    );
    // An independent writer produces more scrollback until we finish measuring.
    submit(
        2,
        "(while test ! -f done; do echo failed-界-stream; sleep 0.02; done) &\n",
    )?;
    wait_for("output stream", || {
        a.next(100).is_ok_and(|e| {
            e["event"] == "screen" && e["sequence"].as_u64() > first["sequence"].as_u64()
        })
    })?;
    a.act(more)?;
    assert_eq!(a.until("history")?["status"], "expired");
    let before = a.screen.borrow().as_ref().unwrap()["sequence"]
        .as_u64()
        .unwrap();
    let mut samples = vec![];
    for i in 0..20 {
        a.act(search.clone())?;
        b.act(json!({"act":"history"}))?;
        writer.act(json!({"act":"history"}))?;
        let start = Instant::now();
        writer.act(json!({"act":"submit","id":3+i,"text":"# still writing\n"}))?;
        let (mut receipt, mut page) = (false, false);
        while !receipt || !page {
            let event = writer.next(2000)?;
            match event["event"].as_str() {
                Some("receipt") => {
                    samples.push(start.elapsed().as_micros());
                    assert_eq!(event["state"], "written");
                    receipt = true;
                }
                Some("history") => {
                    assert_eq!(event["status"], "ready");
                    page = true;
                }
                Some("screen") if start.elapsed() < Duration::from_secs(8) => (),
                _ => panic!("missing page or receipt: {event}"),
            }
        }
        let result = a.until("history")?;
        assert!(
            !result["matches"].as_array().unwrap().is_empty(),
            "{result}"
        );
        assert_eq!(b.until("history")?["status"], "ready");
    }
    let after = a.screen.borrow().as_ref().unwrap()["sequence"]
        .as_u64()
        .unwrap();
    assert!(after > before, "live observer stalled during paging");
    println!("history_load_receipt_us={samples:?}");
    submit(23, "touch done; stty size > after\n")?;
    assert_eq!(l.file("before")?, l.file("after")?);
    Ok(())
}

#[test]
fn through_the_binding_an_app_sees_the_screen_watch_sees_at_the_same_sequence() -> R<()> {
    let l = lab("bw")?;
    let id = l.cli(&["create", "bound", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    {
        // Wide and combining text, written before the app attaches.
        let mut w = l.attach(&id, "control")?;
        w.send(
            5,
            b"printf 'mark \\347\\225\\214 e\\314\\201\\n' > shown; cat shown\n",
        )?;
        l.file("shown")?;
    }
    let b = bind(&l, &id)?;
    assert_eq!(b.until("role")?["role"], "observer");
    let app = b.settled(1500)?;
    let (watched, ok) = watch(&l, &id, &["--quiet", "1500"])?;
    assert!(ok, "{watched}");
    assert_eq!(app["status"], "live", "{app}");
    let text = app["text"].as_array().unwrap();
    assert!(
        text.iter()
            .any(|r| r.as_str().unwrap().contains("mark 界 e\u{301}")),
        "{app}"
    );
    for key in [
        "status",
        "sequence",
        "columns",
        "rows",
        "cursor",
        "alternate_screen",
        "cursor_visible",
        "text",
        "widths",
    ] {
        assert_eq!(app[key], watched[key], "{key}: app {app} watch {watched}");
    }
    Ok(())
}

#[test]
fn through_the_binding_a_missing_update_recovers_observing_without_a_replay() -> R<()> {
    use kajo_client_core::protocol::{self, RECEIPT, ROWS};
    use serde_json::json;

    let l = lab("bgap")?;
    let id = l.cli(&["create", "gap", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    // Keep both directions open. Withhold the receipt and drop just one real
    // update after the app has control. The next one must reveal the gap.
    let (skip, requested) = std::sync::mpsc::channel();
    let (input, mut output) = std::io::pipe()?;
    let mut old = bind_through(&l, &id, |mut relay| {
        thread::spawn(move || {
            while let Ok((kind, seq, bytes)) = protocol::read(&mut relay) {
                if kind == RECEIPT || (kind == ROWS && requested.try_recv().is_ok()) {
                    continue;
                }
                if output
                    .write_all(&protocol::frame(kind, seq, &bytes))
                    .is_err()
                {
                    break;
                }
            }
        });
        input
    })?;
    assert_eq!(old.until("role")?["role"], "observer");
    old.act(json!({"act":"control"}))?;
    assert_eq!(old.until("role")?["role"], "controller");
    let before = old.settled(200)?;
    let text = "printf x >> executed; printf first; sleep 1; printf '\\nRE%s\\n' COVERED\n";
    skip.send(())?;
    old.act(json!({"act":"submit", "id":7, "text":text}))?;
    assert_eq!(old.until("receipt")?["state"], "may-have-been-sent");
    let stale = old.until("screen")?;
    assert_eq!(stale["status"], "last-seen");
    assert_eq!(stale["sequence"], before["sequence"]);
    assert_eq!(stale["lines"], before["lines"]);
    assert!(
        old.until("disconnected")?["why"]
            .as_str()
            .unwrap()
            .contains("update gap")
    );
    assert!(old.relay.as_mut().unwrap().try_wait()?.is_none());
    assert!(old.act(json!({"act":"control"})).is_err());
    drop(old);

    let fresh = bind(&l, &id)?;
    assert_eq!(fresh.until("role")?["role"], "observer");
    let live = fresh.settled(1500)?;
    assert_eq!(live["status"], "live");
    assert!(
        live["text"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row == "RECOVERED")
    );
    settles_to(&l, "executed", "x")?;
    assert_eq!(submitted(&l, &id)?, text.len() as u64);
    Ok(())
}

#[test]
fn through_the_binding_an_app_takes_control_submits_keeps_control_and_releases() -> R<()> {
    let l = lab("bs")?;
    let id = l.cli(&["create", "submit", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let b = bind(&l, &id)?;
    assert_eq!(b.until("role")?["role"], "observer");
    b.act(serde_json::json!({"act": "control"}))?;
    assert_eq!(b.until("role")?["role"], "controller");
    let text = "printf ok > bound\n";
    b.act(serde_json::json!({"act": "submit", "id": 71, "text": text}))?;
    let r = b.until("receipt")?;
    assert_eq!(
        (&r["state"], &r["written"]),
        (
            &serde_json::json!("written"),
            &serde_json::json!(text.len())
        ),
        "{r}"
    );
    assert_eq!(l.file("bound")?, "ok");
    assert_eq!(submitted(&l, &id)?, text.len() as u64);
    // Same id, even with a different payload: this is evidence about the first
    // submission, never permission to clear the new text or count another write.
    b.act(serde_json::json!({"act":"submit", "id":71, "text":"touch repeated\n"}))?;
    let earlier = b.until("receipt")?;
    assert_eq!(earlier["repeat"], true, "{earlier}");
    assert_eq!(earlier["state"], "written");
    assert_eq!(earlier["written"], text.len());
    let other = bind(&l, &id)?;
    assert_eq!(other.until("role")?["role"], "observer");
    other.act(serde_json::json!({"act":"control"}))?;
    assert_eq!(other.until("refused")?["reason"], "control-busy");
    assert_eq!(submitted(&l, &id)?, text.len() as u64);
    assert!(!l.d.join("repeated").exists());
    drop(other);
    // The relay holds control for 5 s; the binding renews it while the app has it.
    thread::sleep(Duration::from_secs(6));
    assert_eq!(observed(&l, &id, "controller_active")?, "true");
    b.act(serde_json::json!({"act": "release"}))?;
    assert_eq!(b.until("role")?["role"], "observer");
    wait_for("control to be released", || {
        observed(&l, &id, "controller_active").is_ok_and(|c| c == "false")
    })?;
    // An observer's submission writes nothing.
    b.act(serde_json::json!({"act": "submit", "id": 72, "text": "printf no > unbound\n"}))?;
    let r = b.until("receipt")?;
    assert_eq!(r["state"], "refused", "{r}");
    assert_eq!(submitted(&l, &id)?, text.len() as u64);
    Ok(())
}

#[test]
fn through_the_binding_a_submission_cut_before_its_receipt_may_have_been_sent() -> R<()> {
    let l = lab("bc")?;
    let id = l.cli(&["create", "cut", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut b = bind(&l, &id)?;
    b.act(serde_json::json!({"act": "control"}))?;
    while b.until("role")?["role"] != "controller" {}
    // A program that never reads, then its terminal's input queue full.
    b.act(
        serde_json::json!({"act": "submit", "id": 1, "text": "echo on > holding; exec sleep 30\n"}),
    )?;
    assert_eq!(b.until("receipt")?["state"], "written");
    l.file("holding")?;
    thread::sleep(Duration::from_millis(300));
    let lines = String::from_utf8(comment_lines(8128))?;
    for n in 1000.. {
        assert!(
            n < 1032,
            "32 submissions all written: the program is reading"
        );
        b.act(serde_json::json!({"act": "submit", "id": n, "text": lines}))?;
        if b.until("receipt")?["state"] != "written" {
            break;
        }
    }
    let before = submitted(&l, &id)?;
    // The owner waits 250 ms on a full queue before answering; the relay dies first.
    b.act(serde_json::json!({"act": "submit", "id": 50, "text": lines}))?;
    b.relay.as_mut().unwrap().kill()?;
    let r = b.until("receipt")?;
    assert_eq!(r["state"], "may-have-been-sent", "{r}");
    let e = loop {
        let e = b.next(2000)?;
        if e["event"] == "disconnected" || e["event"] == "none" {
            break e;
        }
    };
    assert_eq!(e["event"], "disconnected", "{e}");
    // The count did not grow. With the queue full a resend could not be told apart
    // here; that the binding never resends is shown by its unit tests.
    thread::sleep(Duration::from_secs(1));
    assert_eq!(submitted(&l, &id)?, before);
    Ok(())
}

// ---- The small Mac app (docs/platform-boundary.md, step 3 part 3) ----

/// The repository root, found by walking up from the current directory.
#[cfg(target_os = "macos")]
fn repository_root() -> R<PathBuf> {
    let mut d = std::env::current_dir()?;
    loop {
        if d.join("Experiments").is_dir() && d.join("Makefile").is_file() {
            return Ok(d);
        }
        if !d.pop() {
            return Err("no repository root above the current directory".into());
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_native_mac_app_takes_control_submits_and_draws_the_hosts_screen() -> R<()> {
    let app = repository_root()?.join(".build/kajo-client-app");
    if !app.is_file() {
        return Err(format!("{} is missing: run `make client-app`", app.display()).into());
    }
    let l = lab("ma")?;
    let id = l.cli(&["create", "app", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    // The test starts the relay and hands its pipes to the app, which starts nothing.
    let mut relay = l
        .cmd()
        .arg("rpc")
        .stderr(Stdio::null())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let text = "printf app > from-app\n";
    let out = Command::new(&app)
        .args(["--self-test", &id, text])
        .stdin(Stdio::from(relay.stdout.take().unwrap()))
        .stdout(Stdio::from(relay.stdin.take().unwrap()))
        .stderr(Stdio::piped())
        .output()?;
    let _ = relay.kill();
    let _ = relay.wait();
    let err = String::from_utf8(out.stderr)?;
    let report: serde_json::Value = serde_json::from_str(err.lines().last().unwrap_or(""))
        .map_err(|e| format!("the app printed {err:?}: {e}"))?;
    assert!(out.status.success(), "{report}");
    assert_eq!(
        report["roles"],
        serde_json::json!(["observer", "controller", "observer"]),
        "{report}"
    );
    assert_eq!(
        (&report["receipt"]["state"], &report["receipt"]["written"]),
        (
            &serde_json::json!("written"),
            &serde_json::json!(text.len())
        ),
        "{report}"
    );
    assert_eq!(l.file("from-app")?, "app");
    assert_eq!(submitted(&l, &id)?, text.len() as u64);
    // It drew: nothing on the empty view, ink once it held the screen.
    let drawn = &report["drawn"];
    assert_eq!(drawn["blank_ink"], 0, "{report}");
    assert!(drawn["ink"].as_i64().unwrap_or(0) > 0, "{report}");
    // What it drew is the host's screen: watch sees the same text at the same sequence.
    let (watched, ok) = watch(&l, &id, &["--quiet", "1500"])?;
    assert!(ok, "{watched}");
    assert_eq!(drawn["sequence"], watched["sequence"], "{report} {watched}");
    assert_eq!(drawn["rows"], watched["text"], "{report} {watched}");
    assert!(
        watched["text"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("printf app > from-app")),
        "{watched}"
    );
    Ok(())
}

/// One sRGB pixel of a raw RGBA image `w` pixels wide.
#[cfg(target_os = "macos")]
fn pixel(image: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
    let i = (y * w + x) * 4;
    [image[i], image[i + 1], image[i + 2]]
}

#[cfg(target_os = "macos")]
fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(&p, q)| p.abs_diff(q) <= 2)
}

/// "#rrggbb" as bytes.
#[cfg(target_os = "macos")]
fn rgb(hex: &str) -> [u8; 3] {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0);
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

/// What the Mac app painted for a script: its report, the screen as the controller and
/// as an observer see it (raw RGBA), the image width and the cell size in pixels.
#[cfg(target_os = "macos")]
struct Painted {
    report: serde_json::Value,
    controller: Vec<u8>,
    observer: Vec<u8>,
    w: usize,
    cw: usize,
    ch: usize,
}

/// Runs the Mac app's self-test on a new terminal that runs `script` (cleared first),
/// and reads back the images it saved.
#[cfg(target_os = "macos")]
fn painted(tag: &str, script: &str) -> R<Painted> {
    let app = repository_root()?.join(".build/kajo-client-app");
    if !app.is_file() {
        return Err(format!("{} is missing: run `make client-app`", app.display()).into());
    }
    let l = lab(tag)?;
    let id = l.cli(&["create", "paint", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    fs::write(l.d.join("paint.sh"), script)?;
    let images = l.d.join("images");
    fs::create_dir(&images)?;
    let mut relay = l
        .cmd()
        .arg("rpc")
        .stderr(Stdio::null())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let out = Command::new(&app)
        .args(["--self-test", &id, "clear; sh paint.sh\n", "--images"])
        .arg(&images)
        .stdin(Stdio::from(relay.stdout.take().unwrap()))
        .stdout(Stdio::from(relay.stdin.take().unwrap()))
        .stderr(Stdio::piped())
        .output()?;
    let _ = relay.kill();
    let _ = relay.wait();
    let err = String::from_utf8(out.stderr)?;
    let report: serde_json::Value = serde_json::from_str(err.lines().last().unwrap_or(""))
        .map_err(|e| format!("the app printed {err:?}: {e}"))?;
    assert!(out.status.success(), "{report}");
    let n = |v: &serde_json::Value| v.as_u64().unwrap_or(0) as usize;
    let drawn = &report["drawn"];
    let (cw, ch) = (n(&drawn["cell"][0]), n(&drawn["cell"][1]));
    let (w, h) = (n(&drawn["size"][0]), n(&drawn["size"][1]));
    assert!(cw > 0 && ch > 0, "{report}");
    let controller = fs::read(images.join("controller.rgba"))?;
    let observer = fs::read(images.join("observer.rgba"))?;
    assert_eq!((controller.len(), observer.len()), (w * h * 4, w * h * 4));
    Ok(Painted {
        report,
        controller,
        observer,
        w,
        cw,
        ch,
    })
}

#[cfg(target_os = "macos")]
#[test]
fn the_mac_app_paints_the_hosts_colours_joined_lines_and_its_cursor_in_kajo_ink() -> R<()> {
    const GROUND: [u8; 3] = [0x19, 0x18, 0x16];
    const PAPER: [u8; 3] = [0xF2, 0xE8, 0xD5];
    const SIGNAL: [u8; 3] = [0xE8, 0x3B, 0x18];
    // Red text, two cells on a blue ground, a light line, a full block, a wide character
    // with a letter after it; a vertical line on two rows; a rounded corner starting a
    // row, an inverse letter, two underlined spaces and a green outlined wedge; and last
    // the cursor left on a hidden letter while the shell sleeps.
    let Painted {
        report,
        controller,
        observer,
        w,
        cw,
        ch,
    } = painted(
        "mp",
        "printf '\\033[31mRED\\033[0m \\033[44m  \\033[0m ─── █ 界x\\n│ B\\n│ C\\n'\n\
         printf '╭─╮ \\033[7mI\\033[0m \\033[4m  \\033[0m \\033[32m\\356\\202\\261\\033[0m\\n'\n\
         printf 'hid \\033[8mX\\033[0m\\033[D'\n\
         sleep 3\n",
    )?;
    let drawn = &report["drawn"];
    let n = |v: &serde_json::Value| v.as_u64().unwrap_or(0) as usize;
    let rows: Vec<&str> = drawn["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap())
        .collect();
    let y = rows
        .iter()
        .position(|r| r.starts_with("RED"))
        .ok_or(format!("no output row in {report}"))?;
    assert_eq!(rows[y], "RED    ─── █ 界x", "{report}");
    assert!(rows[y + 1] == "│ B" && rows[y + 2] == "│ C", "{report}");
    assert!(
        rows[y + 3].starts_with("╭─╮ I") && rows[y + 4] == "hid X",
        "{report}"
    );
    let at = |image: &[u8], col: usize, row: usize, dx: usize, dy: usize| {
        pixel(image, w, col * cw + dx, row * ch + dy)
    };
    let cell = |col: usize, row: usize| -> Vec<[u8; 3]> {
        (0..ch)
            .flat_map(|dy| (0..cw).map(move |dx| (dx, dy)))
            .map(|(dx, dy)| at(&controller, col, row, dx, dy))
            .collect()
    };
    // The ground is Kajo Ink where nothing is drawn.
    assert_eq!(at(&controller, 60, y, cw / 2, ch / 2), GROUND);
    // The text is in the colour the host resolved for it.
    let runs = drawn["lines"][y].as_array().unwrap();
    let red = rgb(runs.iter().find(|r| r["text"] == "RED").unwrap()["fg"]
        .as_str()
        .ok_or(format!("RED has no colour: {report}"))?);
    assert!(
        (0..3).any(|col| cell(col, y).iter().any(|&p| near(p, red))),
        "no pixel of RED is {red:?}"
    );
    // A background colour fills its cells.
    let blue = rgb(runs.iter().find(|r| r["x"] == 4).unwrap()["bg"]
        .as_str()
        .unwrap_or(""));
    let mut ground = cell(4, y);
    ground.extend(cell(5, y));
    assert!(
        ground.iter().all(|&p| p == blue),
        "the blue cells are not {blue:?}"
    );
    // A full block fills its cell, and the letter after a wide character has its own.
    assert!(cell(11, y).iter().all(|&p| p == PAPER));
    assert!(cell(15, y).iter().any(|&p| near(p, PAPER)), "x is missing");
    assert!(
        cell(13, y)
            .iter()
            .chain(&cell(14, y))
            .any(|&p| near(p, PAPER)),
        "界 is missing"
    );
    // A rounded corner at the start of a row is drawn in the text colour, and an
    // outlined wedge in its own colour.
    assert!(cell(0, y + 3).contains(&PAPER), "╭ is not Paper");
    let green = rgb(drawn["lines"][y + 3]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["x"] == 9)
        .ok_or(format!("no wedge run: {report}"))?["fg"]
        .as_str()
        .unwrap_or(""));
    assert!(
        cell(9, y + 3).iter().any(|&p| near(p, green)),
        "the wedge is not {green:?}"
    );
    // Inverse: mostly Paper. Underline: a whole pixel row of Paper across both cells.
    let inverse = cell(4, y + 3);
    assert!(inverse.iter().filter(|&&p| p == PAPER).count() * 2 > inverse.len());
    assert!(
        (0..ch).any(|dy| (0..2 * cw).all(|dx| at(&controller, 6, y + 3, dx, dy) == PAPER)),
        "no underline"
    );
    // The vertical line runs through both rows with no gap between them.
    let line = (0..cw)
        .find(|&dx| at(&controller, 0, y + 1, dx, ch / 2) == PAPER)
        .ok_or("no vertical line in the first column")?;
    assert!((0..2 * ch).all(|dy| at(&controller, 0, y + 1, line, dy) == PAPER));
    // The cursor: a solid Signal block for the controller, an outline for an observer.
    // It sits on the hidden letter, which neither shows.
    let (cx, cy) = (n(&drawn["cursor"][0]), n(&drawn["cursor"][1]));
    assert_eq!((cx, cy), (4, y + 4), "{report}");
    let block = cell(cx, cy);
    assert!(
        block.iter().all(|&p| p == SIGNAL),
        "the hidden X shows on the block"
    );
    assert_eq!(at(&observer, cx, cy, cw / 2, ch / 2), GROUND);
    assert_eq!(at(&observer, cx, cy, 0, ch / 2), SIGNAL);
    // Snappy: one changed row repaints one row, and a whole screen, this one or a dense
    // one, paints within a 60 Hz frame.
    let paint = &report["paint"];
    assert_eq!(paint["one_row_painted"], serde_json::json!([1]), "{report}");
    assert_eq!(paint["scroll_painted"], serde_json::json!([1]), "{report}");
    for screen in ["full_ms", "dense_ms", "scroll_ms"] {
        assert!(
            paint[screen]["p50"].as_f64().unwrap_or(f64::MAX) < 16.7,
            "{report}"
        );
    }
    assert!(report["submit_to_screen_ms"].as_f64().is_some(), "{report}");
    println!(
        "painted in Kajo Ink: this screen p50 {} ms (p99 {}), a dense screen p50 {} ms (p99 {}), \
         dense scroll p50 {} ms (p99 {}), one changed row p50 {} ms (p99 {}), \
         screens as they came p50 {} ms (max {}, {} screens), \
         warm-up {} ms, submission to screen {} ms",
        paint["full_ms"]["p50"],
        paint["full_ms"]["p99"],
        paint["dense_ms"]["p50"],
        paint["dense_ms"]["p99"],
        paint["scroll_ms"]["p50"],
        paint["scroll_ms"]["p99"],
        paint["one_row_ms"]["p50"],
        paint["one_row_ms"]["p99"],
        paint["update_ms"]["p50"],
        paint["update_ms"]["max"],
        paint["updates"],
        report["warm_ms"],
        report["submit_to_screen_ms"]
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn the_mac_app_cursor_shows_on_a_full_block_and_an_unassigned_character_is_not_blank() -> R<()> {
    const GROUND: [u8; 3] = [0x19, 0x18, 0x16];
    const SIGNAL: [u8; 3] = [0xE8, 0x3B, 0x18];
    // A letter, U+0378 (unassigned), a space and a full block, the cursor moved back
    // onto the block while the shell sleeps.
    let Painted {
        report,
        controller,
        w,
        cw,
        ch,
        ..
    } = painted(
        "mq",
        "printf 'q\\315\\270 \\342\\226\\210\\033[D'\nsleep 3\n",
    )?;
    let drawn = &report["drawn"];
    let rows: Vec<&str> = drawn["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap())
        .collect();
    let y = rows
        .iter()
        .position(|r| r.starts_with('q'))
        .ok_or(format!("no output row in {report}"))?;
    let cell = |col: usize| -> Vec<[u8; 3]> {
        (0..ch)
            .flat_map(|dy| (0..cw).map(move |dx| (dx, dy)))
            .map(|(dx, dy)| pixel(&controller, w, col * cw + dx, y * ch + dy))
            .collect()
    };
    assert_eq!(drawn["cursor"], serde_json::json!([3, y]), "{report}");
    // The controller's block is still Signal on the full block, not covered by it.
    let block = cell(3);
    assert!(
        block.iter().filter(|&&p| p == SIGNAL).count() * 2 > block.len(),
        "the cursor vanished on the full block"
    );
    // A character no font has still shows something.
    assert!(
        cell(1).iter().any(|&p| p != GROUND),
        "U+0378 is painted blank"
    );
    // On a lower half block the block shows through, in the ground colour: Signal above,
    // ground below, as in a progress bar under the cursor.
    let Painted {
        report,
        controller,
        w,
        cw,
        ch,
        ..
    } = painted("mh", "printf 'h \\342\\226\\204\\033[D'\nsleep 3\n")?;
    // This terminal's own row and cursor, not the first one's.
    let y = report["drawn"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .position(|r| r.as_str().unwrap_or("").starts_with("h "))
        .ok_or(format!("no output row in {report}"))?;
    assert_eq!(
        report["drawn"]["cursor"],
        serde_json::json!([2, y]),
        "{report}"
    );
    let half = |rows: std::ops::Range<usize>| {
        rows.flat_map(|dy| (0..cw).map(move |dx| (dx, dy)))
            .map(|(dx, dy)| pixel(&controller, w, 2 * cw + dx, y * ch + dy))
            .collect::<Vec<_>>()
    };
    assert!(
        half(1..ch / 2 - 1).iter().all(|&p| p == SIGNAL),
        "the cursor's upper half is not Signal"
    );
    assert!(
        half(ch / 2 + 2..ch - 1).iter().all(|&p| p == GROUND),
        "the half block does not show on the cursor"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn the_mac_app_reports_its_receipt_when_the_terminal_ends_after_it() -> R<()> {
    let app = repository_root()?.join(".build/kajo-client-app");
    if !app.is_file() {
        return Err(format!("{} is missing: run `make client-app`", app.display()).into());
    }
    let l = lab("me")?;
    let id = l.cli(&["create", "ends", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut relay = l
        .cmd()
        .arg("rpc")
        .stderr(Stdio::null())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    // The submission ends the shell: the stream ends right after its receipt.
    let out = Command::new(&app)
        .args(["--self-test", &id, "exit\n"])
        .stdin(Stdio::from(relay.stdout.take().unwrap()))
        .stdout(Stdio::from(relay.stdin.take().unwrap()))
        .stderr(Stdio::piped())
        .output()?;
    let _ = relay.kill();
    let _ = relay.wait();
    let err = String::from_utf8(out.stderr)?;
    let report: serde_json::Value = serde_json::from_str(err.lines().last().unwrap_or(""))
        .map_err(|e| format!("the app printed {err:?}: {e}"))?;
    // The self-test could not finish, and says so; the receipt is still reported.
    assert!(!out.status.success(), "{report}");
    assert!(report["error"].is_string(), "{report}");
    assert_eq!(report["receipt"]["state"], "written", "{report}");
    assert_eq!(submitted(&l, &id)?, 5);
    Ok(())
}

// ---- The SSH route (docs/platform-boundary.md, step 3 part 4): a real, unprivileged
// sshd on a local port, the binding's own SSH client, and a proxy between them that
// the test can hold in either direction or cut. ----
mod ssh_route {
    use super::*;
    use std::{
        net::{Shutdown, TcpListener, TcpStream},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    /// sshd as this user, with its own host key and one authorized client key, all in
    /// the lab. Stopped when dropped.
    struct Sshd {
        port: u16,
        child: Child,
        host_key: String,
        key_file: String,
        user: String,
    }
    impl Drop for Sshd {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    fn keygen(path: &std::path::Path) -> R<()> {
        let o = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "kajo-test", "-f"])
            .arg(path)
            .output()?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned().into());
        }
        Ok(())
    }
    /// The server and its port, or nothing if another listener has the port.
    fn start_sshd(d: &std::path::Path) -> R<Option<(u16, Child)>> {
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        // `-f /dev/null`: none of this machine's sshd_config; no ~/.ssh/rc either.
        let log = fs::File::create(d.join("sshd.log"))?;
        let mut child = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f", "/dev/null", "-p", &port.to_string()])
            .args(["-o", "PermitUserRC=no"])
            .args(["-o", "ListenAddress=127.0.0.1", "-o", "PidFile=none"])
            .args(["-o", "UsePAM=no", "-o", "StrictModes=no"])
            .args([
                "-o",
                "PasswordAuthentication=no",
                "-o",
                "KbdInteractiveAuthentication=no",
            ])
            .arg("-o")
            .arg(format!("HostKey={}", d.join("host").display()))
            .arg("-o")
            .arg(format!(
                "AuthorizedKeysFile={}",
                d.join("authorized_keys").display()
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()?;
        let up = Instant::now();
        // Its own log, because a connection could reach another test's server.
        while !fs::read_to_string(d.join("sshd.log"))?.contains("Server listening on") {
            if child.try_wait()?.is_some() || up.elapsed() > Duration::from_secs(5) {
                let _ = child.kill();
                let log = fs::read_to_string(d.join("sshd.log")).unwrap_or_default();
                if log.contains("Address already in use") {
                    return Ok(None);
                }
                return Err(format!("sshd did not start: {log}").into());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(Some((port, child)))
    }
    fn sshd(l: &Lab) -> R<Sshd> {
        let d = l.d.join("ssh");
        fs::DirBuilder::new().mode(0o700).create(&d)?;
        keygen(&d.join("host"))?;
        keygen(&d.join("client"))?;
        fs::copy(d.join("client.pub"), d.join("authorized_keys"))?;
        // The port is free only until another test takes it. Then try another one.
        let (port, child) = (0..5)
            .find_map(|_| start_sshd(&d).transpose())
            .ok_or("sshd found no free port")??;
        let user = String::from_utf8(Command::new("id").arg("-un").output()?.stdout)?;
        Ok(Sshd {
            port,
            child,
            host_key: fs::read_to_string(d.join("host.pub"))?,
            key_file: d.join("client").display().to_string(),
            user: user.trim().to_owned(),
        })
    }
    /// The relay as the lab runs it, started by sshd on the host side. It first leaves
    /// a file, `ssh-ran`, so a test can tell whether the host ran anything.
    fn relay_command(l: &Lab) -> String {
        format!(
            "touch '{d}/ssh-ran' && env -i PATH=/usr/bin:/bin SHELL=/bin/sh LANG=C.UTF-8 HOME='{d}' KAJO_HOST_HOME='{d}/store' '{bin}' rpc",
            d = l.d.display(),
            bin = l.bin
        )
    }
    fn bind_ssh(
        l: &Lab,
        id: &str,
        s: &Sshd,
        port: u16,
        host_key: &str,
        key_file: &str,
    ) -> R<Bound> {
        let request = serde_json::json!({
            "handle": id,
            "ssh": {
                "address": format!("127.0.0.1:{port}"),
                "user": s.user,
                "key_file": key_file,
                "host_key": host_key,
                "command": relay_command(l),
            },
        });
        let c = CString::new(request.to_string())?;
        // SAFETY: a valid C string for the call.
        let v = answer(unsafe { kajo_client_binding::kajo_client_open(c.as_ptr()) })?;
        let session = v["session"].as_u64().ok_or_else(|| format!("open: {v}"))?;
        Ok(Bound {
            s: session,
            relay: None,
            screen: Default::default(),
        })
    }

    /// One relayed connection: its two sockets, and whether it was cut.
    type Relayed = (Arc<AtomicBool>, TcpStream, TcpStream);

    /// A TCP relay between the client and sshd that can hold either direction, or cut.
    struct Proxy {
        port: u16,
        up: Arc<AtomicBool>,
        /// Bytes passed on to sshd, over all connections.
        sent: Arc<AtomicUsize>,
        down: Arc<AtomicBool>,
        closed: Arc<AtomicBool>,
        /// Hangs up on whoever connects, as a host does that is there but not serving.
        refusing: Arc<AtomicBool>,
        connections: Arc<Mutex<Vec<Relayed>>>,
    }
    impl Proxy {
        fn to(target: u16) -> R<Proxy> {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let p = Proxy {
                port: listener.local_addr()?.port(),
                up: Default::default(),
                sent: Default::default(),
                down: Default::default(),
                closed: Default::default(),
                refusing: Default::default(),
                connections: Default::default(),
            };
            let refusing = p.refusing.clone();
            let (up, sent, down, closed, connections) = (
                p.up.clone(),
                p.sent.clone(),
                p.down.clone(),
                p.closed.clone(),
                p.connections.clone(),
            );
            thread::spawn(move || {
                for client in listener.incoming().flatten() {
                    if closed.load(Ordering::SeqCst) {
                        break;
                    }
                    if refusing.load(Ordering::SeqCst) {
                        continue;
                    }
                    let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else {
                        continue;
                    };
                    let (Ok(c2), Ok(s2), Ok(c3), Ok(s3)) = (
                        client.try_clone(),
                        server.try_clone(),
                        client.try_clone(),
                        server.try_clone(),
                    ) else {
                        continue;
                    };
                    let cut = Arc::new(AtomicBool::new(false));
                    connections.lock().unwrap().push((cut.clone(), c2, s2));
                    pump(c3, server, up.clone(), cut.clone(), sent.clone());
                    pump(s3, client, down.clone(), cut, Default::default());
                }
            });
            Ok(p)
        }
        /// Cuts the connections there are, dropping what is held, and lets new ones
        /// through unheld.
        fn cut_connections(&self) {
            for (cut, a, b) in self.connections.lock().unwrap().drain(..) {
                cut.store(true, Ordering::SeqCst);
                let _ = a.shutdown(Shutdown::Both);
                let _ = b.shutdown(Shutdown::Both);
            }
            self.up.store(false, Ordering::SeqCst);
            self.down.store(false, Ordering::SeqCst);
        }
        /// Cuts the connections there are and accepts no more.
        fn cut(&self) {
            self.closed.store(true, Ordering::SeqCst);
            self.cut_connections();
            // Wake the accepting thread so it sees it is closed and stops.
            let _ = TcpStream::connect(("127.0.0.1", self.port));
        }
    }
    impl Drop for Proxy {
        fn drop(&mut self) {
            if !self.closed.load(Ordering::SeqCst) {
                self.cut();
            }
        }
    }
    /// Copies one direction; while `held`, keeps what it read instead of passing it on.
    fn pump(
        mut from: TcpStream,
        mut to: TcpStream,
        held: Arc<AtomicBool>,
        cut: Arc<AtomicBool>,
        sent: Arc<AtomicUsize>,
    ) {
        thread::spawn(move || {
            let mut b = [0; 16384];
            loop {
                let n = match from.read(&mut b) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                while held.load(Ordering::SeqCst) && !cut.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(5));
                }
                if cut.load(Ordering::SeqCst) || to.write_all(&b[..n]).is_err() {
                    break;
                }
                sent.fetch_add(n, Ordering::SeqCst);
            }
            let _ = to.shutdown(Shutdown::Write);
        });
    }

    #[test]
    fn the_ssh_route_refuses_a_host_whose_key_is_not_the_pinned_one() -> R<()> {
        let l = lab("sk")?;
        let id = l.cli(&["create", "pinned", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        // Pinned to another key: the client's own public key.
        let other = fs::read_to_string(l.d.join("ssh/client.pub"))?;
        let e = bind_ssh(&l, &id, &s, s.port, &other, &s.key_file)
            .err()
            .ok_or("opened a session with the wrong host key")?;
        assert!(e.to_string().contains("not the pinned one"), "{e}");
        assert!(e.to_string().contains(r#""retry":"stop""#), "{e}");
        assert!(!l.d.join("ssh-ran").exists(), "the host ran the command");
        Ok(())
    }

    #[test]
    fn the_ssh_route_says_so_when_the_host_refuses_the_key() -> R<()> {
        let l = lab("sr")?;
        let id = l.cli(&["create", "refused", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        keygen(&l.d.join("ssh/stranger"))?;
        let stranger = l.d.join("ssh/stranger").display().to_string();
        let e = bind_ssh(&l, &id, &s, s.port, &s.host_key, &stranger)
            .err()
            .ok_or("opened a session with a key the host does not know")?;
        assert!(e.to_string().contains("refused the key"), "{e}");
        assert!(e.to_string().contains(r#""retry":"stop""#), "{e}");
        assert!(!l.d.join("ssh-ran").exists(), "the host ran the command");
        Ok(())
    }

    #[test]
    fn over_ssh_an_app_sees_the_screen_takes_control_submits_and_releases() -> R<()> {
        let l = lab("so")?;
        let id = l.cli(&["create", "over", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        let b = bind_ssh(&l, &id, &s, s.port, &s.host_key, &s.key_file)?;
        assert_eq!(b.until("role")?["role"], "observer");
        assert!(
            l.d.join("ssh-ran").exists(),
            "the marker the refusal tests rely on"
        );
        b.act(serde_json::json!({"act": "control"}))?;
        assert_eq!(b.until("role")?["role"], "controller");
        let text = "printf ssh > over-ssh\n";
        b.act(serde_json::json!({"act": "submit", "id": 81, "text": text}))?;
        let r = b.until("receipt")?;
        assert_eq!(
            (&r["state"], &r["written"]),
            (
                &serde_json::json!("written"),
                &serde_json::json!(text.len())
            ),
            "{r}"
        );
        assert_eq!(l.file("over-ssh")?, "ssh");
        assert_eq!(submitted(&l, &id)?, text.len() as u64);
        // What came over SSH is the host's screen: watch sees it at the same sequence.
        let app = b.settled(1500)?;
        let (watched, ok) = watch(&l, &id, &["--quiet", "1500"])?;
        assert!(ok, "{watched}");
        for key in ["sequence", "text", "widths", "cursor"] {
            assert_eq!(app[key], watched[key], "{key}: app {app} watch {watched}");
        }
        b.act(serde_json::json!({"act": "release"}))?;
        assert_eq!(b.until("role")?["role"], "observer");
        Ok(())
    }

    /// Takes control over SSH through `proxy`, holds one direction, submits `text`.
    fn submit_held(
        l: &Lab,
        id: &str,
        s: &Sshd,
        proxy: &Proxy,
        hold_up: bool,
        text: &str,
    ) -> R<Bound> {
        let b = bind_ssh(l, id, s, proxy.port, &s.host_key, &s.key_file)?;
        b.act(serde_json::json!({"act": "control"}))?;
        while b.until("role")?["role"] != "controller" {}
        if hold_up {
            proxy.up.store(true, Ordering::SeqCst);
        } else {
            proxy.down.store(true, Ordering::SeqCst);
        }
        b.act(serde_json::json!({"act": "submit", "id": 91, "text": text}))?;
        Ok(b)
    }
    /// After a cut: "may have been sent", then the end; then a fresh session, observing,
    /// sends nothing, and the host's count stays `count`.
    fn after_the_cut(l: &Lab, id: &str, s: &Sshd, b: &Bound, count: u64) -> R<()> {
        let r = b.until("receipt")?;
        assert_eq!(r["state"], "may-have-been-sent", "{r}");
        let end = loop {
            let e = b.next(3000)?;
            if e["event"] == "disconnected" || e["event"] == "none" {
                break e;
            }
        };
        assert_eq!(end["event"], "disconnected", "{end}");
        let again = bind_ssh(l, id, s, s.port, &s.host_key, &s.key_file)?;
        assert_eq!(again.until("role")?["role"], "observer");
        thread::sleep(Duration::from_secs(1));
        assert_eq!(submitted(l, id)?, count);
        Ok(())
    }

    #[test]
    fn over_ssh_an_app_that_doubts_a_silent_connection_soon_knows() -> R<()> {
        let l = lab("dc")?;
        let id = l.cli(&["create", "doubt", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        let b = bind_ssh(&l, &id, &s, proxy.port, &s.host_key, &s.key_file)?;
        assert_eq!(b.until("role")?["role"], "observer");
        // Nothing arrives any more, and nothing says so.
        proxy.down.store(true, Ordering::SeqCst);
        let start = Instant::now();
        kajo_client_binding::kajo_client_check(b.s);
        b.until("disconnected")?;
        let took = start.elapsed();
        assert!(took > Duration::from_secs(2), "{took:?}");
        assert!(took < Duration::from_secs(8), "{took:?}");
        // A session that is over, or never was, is no error.
        kajo_client_binding::kajo_client_check(b.s);
        kajo_client_binding::kajo_client_check(u64::MAX);
        Ok(())
    }

    #[test]
    fn over_ssh_an_app_hears_why_the_helper_did_not_run() -> R<()> {
        let mut l = lab("nk")?;
        let s = sshd(&l)?;
        for (bin, why, said, retry) in [
            (
                "/nowhere/kajo-host",
                "Kajo is not installed there, or its helper cannot run: ",
                "/nowhere/kajo-host",
                "stop",
            ),
            (
                "/usr/bin/false",
                "Kajo's helper there ended: ",
                "status 1",
                "backoff",
            ),
        ] {
            l.bin = bin.into();
            let b = bind_ssh(&l, "any", &s, s.port, &s.host_key, &s.key_file)?;
            let end = b.until("disconnected")?;
            let told = end["why"].as_str().unwrap_or_default();
            assert!(told.starts_with(why) && told.contains(said), "{end}");
            assert_eq!(end["retry"], retry, "{end}");
            // Asked for its list, the host has the same to say.
            let question = CString::new(
                serde_json::json!({"ask": "terminals", "ssh": {
                    "address": format!("127.0.0.1:{}", s.port), "user": s.user,
                    "key_file": s.key_file, "host_key": s.host_key,
                    "command": relay_command(&l),
                }})
                .to_string(),
            )?;
            // SAFETY: a valid C string for the call.
            let list = answer(unsafe { kajo_client_binding::kajo_client_ssh(question.as_ptr()) })?;
            assert_eq!(list["error"], told, "{list}");
        }
        Ok(())
    }

    #[test]
    fn over_ssh_a_cut_before_the_host_takes_a_submission_writes_nothing() -> R<()> {
        let l = lab("sa")?;
        let id = l.cli(&["create", "cut-a", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        // The submission is held on its way to the host, and the connection cut.
        let b = submit_held(&l, &id, &s, &proxy, true, "printf a >> cut-a\n")?;
        thread::sleep(Duration::from_millis(300));
        proxy.cut();
        after_the_cut(&l, &id, &s, &b, 0)?;
        assert!(!l.d.join("cut-a").exists(), "the held submission ran");
        Ok(())
    }

    #[test]
    fn over_ssh_a_cut_after_the_host_wrote_a_submission_leaves_one_copy() -> R<()> {
        let l = lab("sb")?;
        let id = l.cli(&["create", "cut-b", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        // The receipt is held on its way back: the host writes, the app hears nothing.
        let text = "printf b >> cut-b\n";
        let b = submit_held(&l, &id, &s, &proxy, false, text)?;
        wait_for("the host to write the submission", || {
            submitted(&l, &id).is_ok_and(|n| n == text.len() as u64)
        })?;
        proxy.cut();
        after_the_cut(&l, &id, &s, &b, text.len() as u64)?;
        assert_eq!(l.file("cut-b")?, "b");
        Ok(())
    }

    #[test]
    fn closing_the_input_ends_the_connection_even_if_the_command_ignores_it() -> R<()> {
        let l = lab("sg")?;
        let s = sshd(&l)?;
        let route = kajo_client_ssh::Route {
            address: format!("127.0.0.1:{}", s.port),
            user: s.user.clone(),
            key: kajo_client_ssh::Key::File(s.key_file.clone().into()),
            host_key: s.host_key.clone(),
            // Reads nothing, so the end of its input changes nothing for it.
            command: "exec sleep 30".into(),
        };
        let c = kajo_client_ssh::connect(&route, Duration::from_secs(10))
            .map_err(|e| format!("connect: {e}"))?;
        let mut output = c.output;
        let closed = Instant::now();
        drop(c.input);
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut b = [0; 64];
            let _ = tx.send(output.read(&mut b).map(|n| n == 0));
        });
        let ended = rx
            .recv_timeout(Duration::from_secs(6))
            .map_err(|_| "the output did not end within 6 s of closing the input")?;
        assert!(ended?, "the command wrote something");
        assert!(
            closed.elapsed() >= Duration::from_secs(1),
            "ended before the grace"
        );
        Ok(())
    }

    #[test]
    fn hanging_up_ends_the_connection_even_with_input_the_host_never_reads() -> R<()> {
        let l = lab("sh")?;
        let s = sshd(&l)?;
        let route = kajo_client_ssh::Route {
            address: format!("127.0.0.1:{}", s.port),
            user: s.user.clone(),
            key: kajo_client_ssh::Key::File(s.key_file.clone().into()),
            host_key: s.host_key.clone(),
            command: "exec sleep 30".into(),
        };
        let c = kajo_client_ssh::connect(&route, Duration::from_secs(10))
            .map_err(|e| format!("connect: {e}"))?;
        let (mut output, mut input, hang_up) = (c.output, c.input, c.hang_up);
        // More input than the channel window and every buffer on the way can hold: the
        // command never reads it, so sending it never finishes.
        thread::spawn(move || {
            let chunk = vec![b'#'; 64 * 1024];
            for _ in 0..128 {
                if input.write_all(&chunk).is_err() {
                    break;
                }
            }
        });
        thread::sleep(Duration::from_millis(500));
        let hung_up = Instant::now();
        hang_up.hang_up();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut b = [0; 64];
            let _ = tx.send(output.read(&mut b).map(|n| n == 0));
        });
        let ended = rx
            .recv_timeout(Duration::from_secs(6))
            .map_err(|_| "the output did not end within 6 s of hanging up")?;
        assert!(ended?, "the command wrote something");
        assert!(
            hung_up.elapsed() >= Duration::from_secs(1),
            "ended before the grace"
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_mac_app_over_ssh_takes_control_submits_and_draws_the_hosts_screen() -> R<()> {
        let app = repository_root()?.join(".build/kajo-client-app");
        if !app.is_file() {
            return Err(format!("{} is missing: run `make client-app`", app.display()).into());
        }
        let l = lab("xm")?;
        let id = l.cli(&["create", "app-ssh", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        let host_key_file = l.d.join("ssh/host.pub");
        let text = "printf mac > over-app\n";
        // The app reaches the host itself; its standard input and output are unused.
        let out = Command::new(&app)
            .args(["--self-test", &id, text, "--ssh"])
            .arg(format!("127.0.0.1:{}", s.port))
            .args([&s.user, &s.key_file])
            .arg(&host_key_file)
            .arg(relay_command(&l))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()?;
        let err = String::from_utf8(out.stderr)?;
        let report: serde_json::Value = serde_json::from_str(err.lines().last().unwrap_or(""))
            .map_err(|e| format!("the app printed {err:?}: {e}"))?;
        assert!(out.status.success(), "{report}");
        assert_eq!(
            report["roles"],
            serde_json::json!(["observer", "controller", "observer"]),
            "{report}"
        );
        assert_eq!(
            (&report["receipt"]["state"], &report["receipt"]["written"]),
            (
                &serde_json::json!("written"),
                &serde_json::json!(text.len())
            ),
            "{report}"
        );
        assert_eq!(l.file("over-app")?, "mac");
        assert_eq!(submitted(&l, &id)?, text.len() as u64);
        assert!(
            l.d.join("ssh-ran").exists(),
            "the relay did not come through sshd"
        );
        let drawn = &report["drawn"];
        assert_eq!(drawn["blank_ink"], 0, "{report}");
        assert!(drawn["ink"].as_i64().unwrap_or(0) > 0, "{report}");
        let (watched, ok) = watch(&l, &id, &["--quiet", "1500"])?;
        assert!(ok, "{watched}");
        assert_eq!(drawn["sequence"], watched["sequence"], "{report} {watched}");
        assert_eq!(drawn["rows"], watched["text"], "{report} {watched}");
        assert!(
            watched["text"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r.as_str().unwrap().contains("printf mac > over-app")),
            "{watched}"
        );
        Ok(())
    }

    /// Runs `command` (output discarded) and stops it after 10 s, so a stuck simctl cannot
    /// hold a test past its own deadline; true if it finished and succeeded.
    #[cfg(target_os = "macos")]
    fn within(command: &mut Command) -> bool {
        let Ok(mut child) = command.stdout(Stdio::null()).stderr(Stdio::null()).spawn() else {
            return false;
        };
        let mut ok = false;
        let _ = wait_up_to("simctl", Duration::from_secs(10), || {
            match child.try_wait() {
                Ok(Some(status)) => {
                    ok = status.success();
                    true
                }
                Ok(None) => false,
                Err(_) => true,
            }
        });
        let _ = child.kill();
        let _ = child.wait();
        ok
    }

    /// Width, height and RGB pixels (top row first) of an uncompressed 24- or 32-bit BMP,
    /// as `simctl io screenshot --type=bmp` writes.
    #[cfg(target_os = "macos")]
    fn bmp(b: &[u8]) -> R<(usize, usize, Vec<[u8; 3]>)> {
        let u32_at = |i: usize| -> R<u32> {
            Ok(u32::from_le_bytes(
                b.get(i..i + 4).ok_or("short BMP")?.try_into()?,
            ))
        };
        if b.get(..2) != Some(b"BM".as_slice()) {
            return Err("not a BMP".into());
        }
        let offset = u32_at(10)? as usize;
        let w = u32_at(18)? as i32;
        let h = u32_at(22)? as i32;
        let bpp = u16::from_le_bytes(b.get(28..30).ok_or("short BMP")?.try_into()?) as usize;
        let compression = u32_at(30)?;
        if !(bpp == 24 || bpp == 32) || !(compression == 0 || compression == 3) || w <= 0 {
            return Err(format!("unexpected BMP: {bpp} bits, compression {compression}").into());
        }
        let (w, rows) = (w as usize, h.unsigned_abs() as usize);
        let stride = (w * bpp / 8).div_ceil(4) * 4;
        let mut pixels = Vec::with_capacity(w * rows);
        for r in 0..rows {
            // Positive height: bottom row first.
            let row = if h > 0 { rows - 1 - r } else { r };
            for x in 0..w {
                let i = offset + row * stride + x * bpp / 8;
                let p = b.get(i..i + 3).ok_or("short BMP")?;
                pixels.push([p[2], p[1], p[0]]);
            }
        }
        Ok((w, rows, pixels))
    }

    /// A booted iPhone simulator's id: `KAJO_SIMULATOR` if set, else a booted iPhone on the
    /// newest iOS runtime, else the newest runtime's first iPhone; booted here if need be
    /// (and left running). Runtimes before iOS 17, the app's minimum, are not used.
    #[cfg(target_os = "macos")]
    fn simulator() -> R<String> {
        let boot = |id: &str| -> R<String> {
            // Booting a booted device fails harmlessly; bootstatus waits until it is up.
            let _ = Command::new("xcrun")
                .args(["simctl", "boot", id])
                .stderr(Stdio::null())
                .status()?;
            let booted = Command::new("xcrun")
                .args(["simctl", "bootstatus", id, "-b"])
                .stdout(Stdio::null())
                .status()?;
            if !booted.success() {
                return Err(format!("simulator {id} did not boot").into());
            }
            Ok(id.to_owned())
        };
        if let Ok(id) = std::env::var("KAJO_SIMULATOR") {
            return boot(&id);
        }
        let out = Command::new("xcrun")
            .args(["simctl", "list", "devices", "available", "-j"])
            .output()?;
        if !out.status.success() {
            return Err(format!("simctl: {}", String::from_utf8_lossy(&out.stderr)).into());
        }
        let list: serde_json::Value = serde_json::from_slice(&out.stdout)?;
        // Runtime keys end in the version: com.apple.CoreSimulator.SimRuntime.iOS-27-2.
        let version = |runtime: &str| -> Option<Vec<u32>> {
            let v = runtime.rsplit_once(".iOS-")?.1;
            v.split('-').map(|n| n.parse().ok()).collect()
        };
        let mut runtimes: Vec<(Vec<u32>, &serde_json::Value)> = list["devices"]
            .as_object()
            .ok_or("simctl listed no devices")?
            .iter()
            .filter_map(|(runtime, devices)| Some((version(runtime)?, devices)))
            .filter(|(v, _)| v.first().is_some_and(|&major| major >= 17))
            .collect();
        runtimes.sort_by(|a, b| b.0.cmp(&a.0));
        let phones: Vec<&serde_json::Value> = runtimes
            .iter()
            .flat_map(|(_, devices)| devices.as_array().into_iter().flatten())
            .filter(|d| d["name"].as_str().unwrap_or("").starts_with("iPhone"))
            .collect();
        let phone = phones
            .iter()
            .find(|d| d["state"] == "Booted")
            .or(phones.first())
            .and_then(|d| d["udid"].as_str())
            .ok_or("no iPhone simulator on iOS 17 or later: install the iOS platform in Xcode")?;
        boot(phone)
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "needs an iPhone simulator; run with `make phone-test`"]
    fn the_phone_app_in_the_simulator_over_ssh_takes_control_submits_and_paints() -> R<()> {
        let app = repository_root()?.join(".build/KajoPhone.app");
        if !app.is_dir() {
            return Err(format!("{} is missing: run `make phone-app`", app.display()).into());
        }
        let phone = simulator()?;
        let installed = Command::new("xcrun")
            .args(["simctl", "install", &phone])
            .arg(&app)
            .status()?;
        assert!(installed.success(), "simctl could not install the app");
        let l = lab("xp")?;
        let id = l.cli(&["create", "phone-ssh", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        let host_key_file = l.d.join("ssh/host.pub");
        let text = "printf phone > over-phone\n";
        // The simulator shares this Mac's network: the app reaches the test's sshd itself.
        // simctl waits for the app to exit; if it has not within a minute, it is stopped.
        let (said_out, said_err) = (l.d.join("phone.out"), l.d.join("phone.err"));
        let mut launch = Command::new("xcrun")
            .args([
                "simctl",
                "launch",
                "--console",
                "--terminate-running-process",
                &phone,
            ])
            .args([
                "app.kajo.phone",
                "--self-test",
                &id,
                text,
                "--hold",
                "4000",
                "--ssh",
            ])
            .arg(format!("127.0.0.1:{}", s.port))
            .args([&s.user, &s.key_file])
            .arg(&host_key_file)
            .arg(relay_command(&l))
            .stdin(Stdio::null())
            .stdout(fs::File::create(&said_out)?)
            .stderr(fs::File::create(&said_err)?)
            .spawn()?;
        // Once the report is out the app holds its window for 4 s: a screenshot of the
        // simulator's screen then shows what the app put there.
        let shot = l.d.join("phone.bmp");
        let reported = || {
            fs::read_to_string(&said_err)
                .unwrap_or_default()
                .lines()
                .chain(fs::read_to_string(&said_out).unwrap_or_default().lines())
                .any(|line| line.contains("\"receipt\""))
        };
        let mut took = false;
        let finished = wait_up_to("the phone app", Duration::from_secs(60), || {
            if !took && reported() {
                took = true;
                within(
                    Command::new("xcrun")
                        .args(["simctl", "io", &phone, "screenshot", "--type=bmp"])
                        .arg(&shot),
                );
                if let Ok(path) = std::env::var("KAJO_PHONE_SCREENSHOT") {
                    within(Command::new("xcrun").args([
                        "simctl",
                        "io",
                        &phone,
                        "screenshot",
                        &path,
                    ]));
                }
            }
            matches!(launch.try_wait(), Ok(Some(_)))
        });
        if finished.is_err() {
            within(Command::new("xcrun").args(["simctl", "terminate", &phone, "app.kajo.phone"]));
            let _ = launch.kill();
            let _ = launch.wait();
        }
        let said = format!(
            "{}{}",
            fs::read_to_string(&said_out).unwrap_or_default(),
            fs::read_to_string(&said_err).unwrap_or_default()
        );
        finished.map_err(|e| format!("{e}: {said:?}"))?;
        let report: serde_json::Value = said
            .lines()
            .rev()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
            .find(|r| r.get("receipt").is_some())
            .ok_or(format!("no report from the phone app: {said:?}"))?;
        assert!(report["error"].is_null(), "{report}");
        assert_eq!(
            report["roles"],
            serde_json::json!(["observer", "controller", "observer"]),
            "{report}"
        );
        assert_eq!(
            (&report["receipt"]["state"], &report["receipt"]["written"]),
            (
                &serde_json::json!("written"),
                &serde_json::json!(text.len())
            ),
            "{report}"
        );
        assert_eq!(l.file("over-phone")?, "phone");
        assert_eq!(submitted(&l, &id)?, text.len() as u64);
        assert!(
            l.d.join("ssh-ran").exists(),
            "the relay did not come through sshd"
        );
        // It painted in its UIView: nothing on the empty view, the host's screen after.
        let drawn = &report["drawn"];
        // The view takes the painted screen's size plus its 6 pt margin on each side, so
        // the scroll view reaches every column and row the host has.
        let points = |v: &serde_json::Value| (v[0].as_f64(), v[1].as_f64());
        let (view, screen) = (points(&drawn["view"]), points(&drawn["screen_points"]));
        assert_eq!(
            view,
            (screen.0.map(|w| w + 12.0), screen.1.map(|h| h + 12.0)),
            "{report}"
        );
        assert_eq!(drawn["blank_ink"], 0, "{report}");
        assert!(drawn["ink"].as_i64().unwrap_or(0) > 0, "{report}");
        let (watched, ok) = watch(&l, &id, &["--quiet", "1500"])?;
        assert!(ok, "{watched}");
        assert_eq!(drawn["sequence"], watched["sequence"], "{report} {watched}");
        assert_eq!(drawn["rows"], watched["text"], "{report} {watched}");
        assert!(
            watched["text"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r.as_str().unwrap().contains("printf phone > over-phone")),
            "{watched}"
        );
        // The iPhone's screen showed the app's view: mostly Kajo Ink, and below the header
        // line Paper text and Signal (the observer's cursor outline). Screenshots may be
        // colour-managed, so colours are matched within a margin.
        let (sw, sh, pixels) = bmp(&fs::read(&shot)?)?;
        let near = |p: [u8; 3], q: [u8; 3]| p.iter().zip(q).all(|(&a, b)| a.abs_diff(b) <= 12);
        // The header line ends about a tenth of the way down; the terminal starts below.
        let below = &pixels[sw * (sh * 12 / 100)..];
        let count = |c: [u8; 3]| below.iter().filter(|&&p| near(p, c)).count();
        let (ink, paper, signal) = (
            count([0x19, 0x18, 0x16]),
            count([0xF2, 0xE8, 0xD5]),
            count([0xE8, 0x3B, 0x18]),
        );
        assert!(
            ink * 2 > below.len(),
            "the screen is not mostly Kajo Ink: {ink} of {}",
            below.len()
        );
        assert!(
            paper > 100 && signal > 10,
            "no text or cursor on screen: {paper} Paper, {signal} Signal"
        );
        assert_eq!(
            report["paint"]["scroll_painted"],
            serde_json::json!([1]),
            "{report}"
        );
        println!(
            "the phone app in the simulator: whole screen p50 {} ms, dense p50 {} ms, \
             dense scroll p50 {} ms, one row p50 {} ms, submission to screen {} ms, warm-up {} ms",
            report["paint"]["full_ms"]["p50"],
            report["paint"]["dense_ms"]["p50"],
            report["paint"]["scroll_ms"]["p50"],
            report["paint"]["one_row_ms"]["p50"],
            report["submit_to_screen_ms"],
            report["warm_ms"]
        );
        watch_cursor(&phone, &l, &s)?;
        stalls(&phone, &l, &s)?;
        wheel(&phone, &l, &s)?;
        above(&phone, &l, &s)?;
        all_work(&phone)
    }

    /// The app's first page with two hosts whose terminals have the same names, the first
    /// of them saved under two addresses: one list of all, what is left of it while one host
    /// is out of reach, the same terminals when it is back, and the way through all of them.
    /// Both hosts are this Mac, so each also sees what runs in the other's terminals: as work
    /// in a window that it cannot open.
    #[cfg(target_os = "macos")]
    fn all_work(phone: &str) -> R<()> {
        let (a, b) = (lab("wa")?, lab("wb")?);
        let mut ids = vec![];
        for (l, names) in [(&a, ["build", "shell"]), (&b, ["build", "shell"])] {
            for name in names {
                ids.push((l, l.cli(&["create", name, l.d.to_str().unwrap()])?));
            }
        }
        let _cleanup: Vec<_> = ids.iter().map(|(l, id)| Cleanup(l, id)).collect();
        let handles: Vec<&str> = ids.iter().map(|(_, id)| id.as_str()).collect();
        // Whatever Toimija runs on this Mac, each host's list is whole: only then does the
        // page say that a terminal is at its prompt.
        for l in [&a, &b] {
            use std::os::unix::fs::PermissionsExt;
            let bin = l.d.join(".local/bin");
            fs::create_dir_all(&bin)?;
            let none = r#"{"sessions":[],"coverage":{"status":"available"}}"#;
            fs::write(bin.join("toimija"), format!("#!/bin/sh\necho '{none}'\n"))?;
            fs::set_permissions(bin.join("toimija"), fs::Permissions::from_mode(0o755))?;
        }
        // "build" builds on each, in a folder of its own; "shell" stays at its prompt.
        for (l, id) in [(&a, handles[0]), (&b, handles[2])] {
            l.cli(&["send", id, "mkdir deep && cd deep && exec sleep 900\n"])?;
        }
        let typed = ids
            .iter()
            .map(|(l, id)| submitted(l, id))
            .collect::<R<Vec<_>>>()?;
        let (sa, sb) = (sshd(&a)?, sshd(&b)?);
        let far = Proxy::to(sb.port)?;
        // The first host once more, under another address, as one at home and one away.
        let away = Proxy::to(sa.port)?;
        let route = |l: &Lab, s: &Sshd, port: u16| {
            serde_json::json!({
                "address": format!("127.0.0.1:{port}"), "user": s.user, "key_file": s.key_file,
                "host_key": s.host_key.trim(), "command": relay_command(l),
            })
        };
        let machines = a.d.join("machines");
        let routes = [
            route(&a, &sa, sa.port),
            route(&b, &sb, far.port),
            route(&a, &sa, away.port),
        ];
        fs::write(&machines, serde_json::to_vec(&routes)?)?;
        let log = a.d.join("work.log");
        let mut launch = Command::new("xcrun")
            .args([
                "simctl",
                "launch",
                "--console",
                "--terminate-running-process",
            ])
            .args([phone, "app.kajo.phone", "--work-probe"])
            .args([&machines, &a.d])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&log)?)
            .spawn()?;
        let check = (|| -> R<()> {
            let said = || fs::read_to_string(&log).unwrap_or_default();
            let mut until = |word: &str| -> R<serde_json::Value> {
                let start = format!("work: {word} ");
                let line = || {
                    let said = said();
                    let at = said.find(&start)? + start.len();
                    let (line, _) = said[at..].split_once('\n')?;
                    Some(line.to_owned())
                };
                wait_up_to(word, Duration::from_secs(60), || {
                    line().is_some() || matches!(launch.try_wait(), Ok(Some(_)))
                })?;
                let line = line().ok_or_else(|| format!("expected {word}: {}", said()))?;
                Ok(serde_json::from_str(&line)?)
            };
            let known = |v: &serde_json::Value, host: usize| -> Vec<String> {
                let handles = v["hosts"][host]["handles"].as_array().unwrap();
                handles
                    .iter()
                    .map(|h| h.as_str().unwrap().to_owned())
                    .collect()
            };
            // Only this test's own: the page has everything else that is open on this Mac too.
            let folder = |l: &Lab| l.d.display().to_string();
            let drawn = |v: &serde_json::Value| -> Vec<String> {
                let rows = v["drawn"].as_array().unwrap();
                let rows = rows.iter().map(|r| r.as_str().unwrap().to_owned());
                rows.filter(|r| r.contains(&folder(&a)) || r.contains(&folder(&b)))
                    .collect()
            };
            // The three parts of the page, each with what runs, here and in the other's
            // terminal, and with the terminal at its prompt.
            let parts = |v: &serde_json::Value, silent: bool| {
                let rows = drawn(v);
                assert_eq!(rows.len(), 9, "{v}");
                for (part, own, other) in [(0, &a, &b), (1, &b, &a), (2, &a, &b)] {
                    let rows = &rows[part * 3..][..3];
                    let state = |word: &str| {
                        let seen =
                            format!(", last seen {}", v["hosts"][part]["seen"].as_str().unwrap());
                        if silent && part == 1 {
                            seen
                        } else {
                            format!(", {word}")
                        }
                    };
                    let one = |start: String, end: &str| {
                        let fits = |r: &&String| r.starts_with(&start) && r.ends_with(&state(end));
                        assert_eq!(rows.iter().filter(fits).count(), 1, "{start} … {end}: {v}");
                    };
                    // What can be opened says which terminal it is in.
                    one(format!("sleep, build · {}/deep · ", folder(own)), "running");
                    one(
                        format!("sleep, {}/deep · ", folder(other)),
                        "in a window there",
                    );
                    one(
                        format!("shell, {}, ", folder(own))
                            .trim_end_matches(", ")
                            .into(),
                        "prompt",
                    );
                }
            };

            let both = until("both")?;
            assert_eq!(known(&both, 0), handles[..2], "{both}");
            assert_eq!(known(&both, 1), handles[2..], "{both}");
            assert_eq!(known(&both, 2), handles[..2], "{both}");
            parts(&both, false);

            far.refusing.store(true, Ordering::SeqCst);
            fs::write(a.d.join("cut"), b"ok")?;
            let cut = until("cut")?;
            assert_eq!(cut["hosts"][0]["stale"], false, "{cut}");
            assert_eq!(cut["hosts"][1]["stale"], true, "{cut}");
            assert_eq!(
                known(&cut, 1),
                handles[2..],
                "a silent host lost its terminals"
            );
            assert_ne!(cut["hosts"][1]["note"], "", "no reason: {cut}");
            parts(&cut, true);

            far.refusing.store(false, Ordering::SeqCst);
            fs::write(a.d.join("back"), b"ok")?;
            let back = until("back")?;
            assert_eq!(
                (known(&back, 0), known(&back, 1)),
                (known(&both, 0), known(&both, 1))
            );
            parts(&back, false);

            let visited = until("visited")?;
            // The first was left with control, which its host has back at once: a lease that
            // was only left to run out would still be there.
            assert_eq!(observed(&a, handles[0], "controller_active")?, "false");
            // Each terminal once, though the first host is there twice.
            assert_eq!(visited["handles"], serde_json::json!(handles), "{visited}");
            let alone = until("alone")?;
            assert_eq!(alone["handles"], serde_json::json!(handles[..2]), "{alone}");
            wait_up_to("the page", Duration::from_secs(10), || {
                matches!(launch.try_wait(), Ok(Some(_)))
            })?;
            assert!(said().contains("work: passed"), "{}", said());
            // Nothing more was submitted, also not where it had control.
            for ((l, id), before) in ids.iter().zip(&typed) {
                assert_eq!(submitted(l, id)?, *before, "something was submitted");
            }
            println!(
                "work: two hosts in one list, one out of reach ({}), both back, through all four terminals, and through one host's two",
                cut["hosts"][1]["note"]
            );
            Ok(())
        })();
        if check.is_err() {
            within(Command::new("xcrun").args(["simctl", "terminate", phone, "app.kajo.phone"]));
            let _ = launch.kill();
        }
        let _ = launch.wait();
        check
    }

    /// The app's own terminal screen while what it sends is held on the way: nothing it says
    /// is untrue, nothing is typed twice or after it was left, and control comes free.
    #[cfg(target_os = "macos")]
    fn stalls(phone: &str, l: &Lab, ssh: &Sshd) -> R<()> {
        let id = l.cli(&["create", "stalls", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(l, &id);
        // Output that goes on and on must not be taken for an answer.
        let flood = bind(l, &id)?;
        flood.act(serde_json::json!({"act":"control"}))?;
        while flood.until("role")?["role"] != "controller" {}
        flood.act(
            serde_json::json!({"act":"submit","id":11,"text":"while [ ! -e enough ]; do yes kajo-flood-kajo-flood | head -5000; done\n"}),
        )?;
        assert_eq!(flood.until("receipt")?["state"], "written");
        flood.act(serde_json::json!({"act":"release"}))?;
        while flood.until("role")?["role"] != "observer" {}
        drop(flood);
        let proxy = Proxy::to(ssh.port)?;
        let log = l.d.join("stalls.log");
        let mut launch = probe(phone, "--stall-probe", &id, l, ssh, proxy.port, &log)?;
        let said = || fs::read_to_string(&log).unwrap_or_default();
        let check = (|| -> R<()> {
            let mut until = |word: &str| -> R<()> {
                let line = format!("stall: {word}\n");
                wait_up_to(word, Duration::from_secs(60), || {
                    said().contains(&line) || matches!(launch.try_wait(), Ok(Some(_)))
                })?;
                if !said().contains(&line) {
                    return Err(format!("expected {word}: {}", said()).into());
                }
                Ok(())
            };
            let answer = |word: &str| fs::write(format!("{}.{word}", ssh.key_file), b"ok");
            let clients = |n: &'static str| {
                wait_for("the host to hear who is there", || {
                    observed(l, &id, "clients").is_ok_and(|c| c == n)
                })
            };
            let printed = || -> R<u64> { Ok(observed(l, &id, "bytes")?.parse()?) };
            until("hold")?;
            // The Tab that asked for control is the only thing typed so far.
            let (before, output) = (submitted(l, &id)?, printed()?);
            proxy.up.store(true, Ordering::SeqCst);
            answer("hold")?;
            until("pass")?;
            let output = printed()? - output;
            assert!(output > 1 << 20, "only {output} bytes printed meanwhile");
            proxy.up.store(false, Ordering::SeqCst);
            answer("pass")?;
            until("hold-again")?;
            // With the first attachment gone, what it sent has arrived, whole and once, or never
            // will. The refused second send never may.
            clients("1")?;
            let first = submitted(l, &id)? - before;
            assert!(
                first == 0 || first == "first".len() as u64,
                "{first} bytes typed"
            );
            // Quiet from here: the host drops a viewer that falls behind, and with it the
            // request that must still arrive after the screen was left.
            fs::write(l.d.join("enough"), b"")?;
            let mut seen = 0;
            wait_for("the output to end", || {
                thread::sleep(Duration::from_millis(200));
                let now = printed().unwrap_or(0);
                std::mem::replace(&mut seen, now) == now && now > 0
            })?;
            proxy.up.store(true, Ordering::SeqCst);
            answer("hold-again")?;
            until("pass-again")?;
            // The host still counts the screen that was left. What that sent last is now passed
            // on to sshd: the only thing asked for since the hold was control.
            assert_eq!(observed(l, &id, "clients")?, "1");
            let sent = proxy.sent.load(Ordering::SeqCst);
            proxy.up.store(false, Ordering::SeqCst);
            clients("0")?;
            assert!(proxy.sent.load(Ordering::SeqCst) > sent, "nothing was held");
            assert_eq!(observed(l, &id, "controller_active")?, "false");
            assert_eq!(
                submitted(l, &id)?,
                before + first,
                "typed after it was left"
            );
            let desk = bind(l, &id)?;
            desk.act(serde_json::json!({"act":"control"}))?;
            while desk.until("role")?["role"] != "controller" {}
            answer("pass-again")?;
            until("passed")?;
            println!(
                "{} ({first} of 5 held bytes were typed)",
                said().lines().rev().nth(1).unwrap_or("")
            );
            Ok(())
        })();
        if check.is_err() {
            within(Command::new("xcrun").args(["simctl", "terminate", phone, "app.kajo.phone"]));
            let _ = launch.kill();
        }
        let _ = launch.wait();
        check
    }

    /// The phone app at one of its checks, reaching the lab over SSH through `port`.
    #[cfg(target_os = "macos")]
    fn probe(
        phone: &str,
        check: &str,
        id: &str,
        l: &Lab,
        ssh: &Sshd,
        port: u16,
        log: &std::path::Path,
    ) -> R<Child> {
        Ok(Command::new("xcrun")
            .args([
                "simctl",
                "launch",
                "--console",
                "--terminate-running-process",
            ])
            .args([phone, "app.kajo.phone", check, id])
            .arg(format!("127.0.0.1:{port}"))
            .args([&ssh.user, &ssh.key_file, &ssh.host_key])
            .arg(relay_command(l))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(log)?)
            .spawn()?)
    }

    /// A program that scrolls by itself, as Claude Code does: it fills the screen, follows
    /// the mouse and here writes down what it gets. A finger and the keys turn its wheel,
    /// and nothing of that reaches the shell once the program has ended.
    #[cfg(target_os = "macos")]
    fn wheel(phone: &str, l: &Lab, ssh: &Sshd) -> R<()> {
        let id = l.cli(&["create", "wheel", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(l, &id);
        let program = r#"stty raw -echo; printf '\033[?1049h\033[?1000h\033[?1006h'
cat <&3 > wheel & while [ ! -e wheeled ]; do sleep 0.1; done; kill $!
printf '\033[?1006l\033[?1000l\033[?1049l'; exec cat <&3 > left"#;
        fs::write(l.d.join("program"), program)?;
        let desk = bind(l, &id)?;
        desk.act(serde_json::json!({"act":"control"}))?;
        while desk.until("role")?["role"] != "controller" {}
        desk.act(serde_json::json!({"act":"submit","id":11,"text":"sh program 3<&0\n"}))?;
        assert_eq!(desk.until("receipt")?["state"], "written");
        // Wider than the phone, so that a finger can also move the screen sideways.
        desk.act(serde_json::json!({"act":"resize","cols":140,"rows":24}))?;
        while desk.settled(200)?["scrolls"] != true {}
        desk.act(serde_json::json!({"act":"release"}))?;
        while desk.until("role")?["role"] != "observer" {}
        let log = l.d.join("wheel.log");
        let mut launch = probe(phone, "--scroll-probe", &id, l, ssh, ssh.port, &log)?;
        let said = || fs::read_to_string(&log).unwrap_or_default();
        let check = (|| -> R<()> {
            let mut told = |word: &str| -> R<String> {
                let start = format!("scroll: {word} ");
                let line = || {
                    said()
                        .lines()
                        .find_map(|l| Some(l.strip_prefix(&start)?.to_owned()))
                };
                wait_up_to(word, Duration::from_secs(30), || {
                    line().is_some() || matches!(launch.try_wait(), Ok(Some(_)))
                })?;
                line().ok_or_else(|| format!("expected {word}: {}", said()).into())
            };
            let answer = |word: &str| fs::write(format!("{}.{word}", ssh.key_file), b"ok");
            let got = |want: &str| {
                let _ = wait_for("the program to get the wheel", || {
                    fs::read_to_string(l.d.join("wheel")).is_ok_and(|got| got.len() >= want.len())
                });
                thread::sleep(Duration::from_millis(200));
                assert_eq!(
                    fs::read_to_string(l.d.join("wheel")).unwrap_or_default(),
                    want
                );
            };
            let finger = format!("\x1b[<64;{}M", told("finger")?).repeat(3);
            got(&finger);
            answer("finger")?;
            let key = told("key")?;
            let (at, rows) = key.rsplit_once(';').ok_or("no rows")?;
            got(&(finger + &format!("\x1b[<65;{at}M").repeat(rows.parse()?)));
            answer("key")?;
            fs::write(l.d.join("wheeled"), b"")?;
            // The Escape pressed after the finger and the key is all that arrives.
            assert_eq!(l.file("left")?, "\x1b", "a shell was scrolled by typing");
            wait_for("the scroll probe to exit", || {
                matches!(launch.try_wait(), Ok(Some(_)))
            })?;
            assert!(said().contains("scroll: passed\n"), "{}", said());
            println!(
                "scroll: 3 rows of a finger and {rows} of a key reached the program, none the shell"
            );
            Ok(())
        })();
        if check.is_err() {
            within(Command::new("xcrun").args(["simctl", "terminate", phone, "app.kajo.phone"]));
            let _ = launch.kill();
        }
        let _ = launch.wait();
        check
    }

    /// A shell's earlier output, read on the phone while the shell prints more.
    #[cfg(target_os = "macos")]
    fn above(phone: &str, l: &Lab, ssh: &Sshd) -> R<()> {
        let id = l.cli(&["create", "above", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(l, &id);
        let desk = bind(l, &id)?;
        desk.act(serde_json::json!({"act":"control"}))?;
        while desk.until("role")?["role"] != "controller" {}
        let print = |id: u32, from: u32, to: u32| -> R<()> {
            let text = format!(
                "clear; i={from}; while [ $i -le {to} ]; do echo row $i; i=$((i+1)); done\n"
            );
            let text = if from == 1 {
                text
            } else {
                text.replace("clear; ", "")
            };
            desk.act(serde_json::json!({"act":"submit","id":id,"text":text}))?;
            while desk.until("receipt")?["state"] != "written" {}
            Ok(())
        };
        // Without a prompt or an echo, the rows are all there is.
        desk.act(serde_json::json!({"act":"submit","id":10,"text":"PS1=; stty -echo\n"}))?;
        assert_eq!(desk.until("receipt")?["state"], "written");
        desk.settled(300)?;
        print(11, 1, 300)?;
        while desk.settled(200)?["above"].as_u64() < Some(200) {}
        let log = l.d.join("above.log");
        let mut launch = probe(phone, "--above-probe", &id, l, ssh, ssh.port, &log)?;
        let said = || fs::read_to_string(&log).unwrap_or_default();
        let check = (|| -> R<()> {
            for word in [
                "above: reading\n",
                "above: full\n",
                "above: clear\n",
                "above: again\n",
                "above: program\n",
                "above: shell\n",
                "above: mark\n",
                "above: other\n",
                "above: last\n",
                "above: passed\n",
            ] {
                wait_up_to(word, Duration::from_secs(60), || {
                    said().contains(word) || matches!(launch.try_wait(), Ok(Some(_)))
                })?;
                if !said().contains(word) {
                    return Err(format!("expected {word}: {}", said()).into());
                }
                if word.contains("reading") {
                    print(12, 301, 350)?;
                } else if word.contains("full") {
                    print(13, 351, 3000)?;
                    let text = "until [ -e clear ]; do sleep 0.1; done; printf '\\033[3J'\n";
                    desk.act(serde_json::json!({"act":"submit","id":14,"text":text}))?;
                    while desk.until("receipt")?["state"] != "written" {}
                } else if word.contains("clear") {
                    fs::write(l.d.join("clear"), b"")?;
                } else if word.contains("again") {
                    print(15, 1, 100)?;
                    // As many rows as before each time, but others.
                    let others = |word: &str, from: u32| {
                        format!(
                            "until [ -e {word} ]; do sleep 0.1; done; printf '\\033[H\\033[2J\\033[3J'; i={from}; \
                             while [ $i -lt {} ]; do echo row $i; i=$((i+1)); done; printf {word}",
                            from + 100
                        )
                    };
                    let text = format!(
                        "until [ -e less ]; do sleep 0.1; done; printf '\\033[?1049h'; \
                         until [ -e shell ]; do sleep 0.1; done; printf '\\033[?1049l'; {}; {}; {}\n",
                        others("mark", 201),
                        others("other", 401),
                        others("last", 601)
                    );
                    desk.act(serde_json::json!({"act":"submit","id":16,"text":text}))?;
                    while desk.until("receipt")?["state"] != "written" {}
                    desk.act(serde_json::json!({"act":"release"}))?;
                } else if word.contains("program") {
                    fs::write(l.d.join("less"), b"")?;
                } else if word.contains("shell") {
                    fs::write(l.d.join("shell"), b"")?;
                } else if word.contains("mark") {
                    fs::write(l.d.join("mark"), b"")?;
                } else if word.contains("other") {
                    fs::write(l.d.join("other"), b"")?;
                } else if word.contains("last") {
                    fs::write(l.d.join("last"), b"")?;
                }
            }
            println!("{}", said().trim());
            Ok(())
        })();
        if check.is_err() {
            within(Command::new("xcrun").args(["simctl", "terminate", phone, "app.kajo.phone"]));
            let _ = launch.kill();
        }
        let _ = launch.wait();
        check
    }

    /// Exercise WatchController, not the self-test presenter. No echo and no
    /// program output between grants: only a role change can repaint the cursor.
    #[cfg(target_os = "macos")]
    fn watch_cursor(phone: &str, l: &Lab, ssh: &Sshd) -> R<()> {
        let id = l.cli(&["create", "cursor", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(l, &id);
        let desk = bind(l, &id)?;
        assert_eq!(desk.until("role")?["role"], "observer");
        desk.act(serde_json::json!({"act":"control"}))?;
        assert_eq!(desk.until("role")?["role"], "controller");
        let text = "stty -echo; printf '\\033[2J\\033[3;4H\\033[?25h'; echo ok > quiet; IFS= read -r line; printf '%s\\n' \"$line\" > ran; stty size > size; printf '\\033[?25l'; sleep 60\n";
        desk.act(serde_json::json!({"act":"submit","id":11,"text":text}))?;
        assert_eq!(desk.until("receipt")?["state"], "written");
        l.file("quiet")?;
        let before = desk.settled(200)?;
        assert_eq!(before["cursor_visible"], true);
        let proxy = Proxy::to(ssh.port)?;
        let log = l.d.join("watch.log");
        let mut launch = probe(phone, "--watch-probe", &id, l, ssh, proxy.port, &log)?;
        let check = (|| -> R<()> {
            let said = || fs::read_to_string(&log).unwrap_or_default();
            let mut phase = |name: &str| -> R<()> {
                wait_up_to(name, Duration::from_secs(20), || {
                    said().contains(name) || matches!(launch.try_wait(), Ok(Some(_)))
                })?;
                if !said().contains(name) {
                    return Err(format!("expected {name}: {}", said()).into());
                }
                Ok(())
            };
            let shape = || -> R<String> {
                Ok(format!(
                    "{} x {}",
                    observed(l, &id, "cols")?,
                    observed(l, &id, "rows")?
                ))
            };
            let desks = shape()?;
            phase("watch: busy")?;
            assert_eq!(
                shape()?,
                desks,
                "a phone that only watched changed the shape"
            );
            desk.act(serde_json::json!({"act":"release"}))?;
            if desk.until("role")?["role"] != "observer" {
                return Err("desk did not release control".into());
            }
            fs::write(format!("{}.released", ssh.key_file), b"ok")?;
            // With control the terminal takes the phone's shape, for whoever watches it.
            phase("watch: shaped")?;
            let phones = shape()?;
            assert_ne!(phones, desks);
            assert!(
                said().contains(&format!("watch: shaped {phones}\n")),
                "the host has {phones}: {}",
                said()
            );
            fs::write(format!("{}.released.shaped", ssh.key_file), b"ok")?;
            phase("watch: holding")?;
            desk.act(serde_json::json!({"act":"control"}))?;
            assert_eq!(desk.until("refused")?["reason"], "control-busy");
            desk.act(serde_json::json!({"act":"take-over"}))?;
            assert_eq!(desk.until("role")?["role"], "controller");
            desk.act(serde_json::json!({"act":"resize","cols":251,"rows":58}))?;
            phase("watch: wide")?;
            desk.act(serde_json::json!({"act":"resize","cols":512,"rows":256}))?;
            phase("watch: largest")?;
            desk.act(serde_json::json!({"act":"resize","cols":80,"rows":24}))?;
            phase("watch: took")?;
            assert_eq!(desk.until("role")?["role"], "observer");
            let before = desk.settled(200)?;
            phase("watch: cut")?;
            if desk.settled(100)?["sequence"] != before["sequence"] {
                return Err("terminal output changed during the cursor probe".into());
            }
            proxy.cut_connections();
            for reason in ["away", "moved"] {
                phase(&format!("watch: silent {reason}"))?;
                proxy.down.store(true, Ordering::SeqCst);
                fs::write(format!("{}.released.{reason}", ssh.key_file), b"ok")?;
                phase(&format!("watch: noticed {reason}"))?;
                proxy.cut_connections();
            }
            phase("watch: final")?;
            // Of the four Tabs asked for, one was refused and one was given up. The other two
            // may arrive: a key has no receipt, so one can still go with the connection.
            let ran = l.file("ran")?;
            let line = ran.trim_start_matches('\t');
            assert!(
                line == "two words\n" && ran.len() - line.len() <= 2,
                "{ran:?}"
            );
            // The program in the terminal was told, and the shape outlived the control.
            assert_eq!(shape()?, phones);
            let (cols, rows) = phones.split_once(" x ").unwrap_or_default();
            assert_eq!(l.file("size")?, format!("{rows} {cols}\n"));
            assert_eq!(desk.settled(100)?["cursor_visible"], false);
            l.cli(&["stop", &id])?;
            phase("watch: passed")?;
            wait_for("the watch probe to exit", || {
                matches!(launch.try_wait(), Ok(Some(_)))
            })?;
            println!(
                "watch: busy, grant, taken over by the desk and back, release, loss, reattach, hidden cursor and final screen matched control and announcements"
            );
            Ok(())
        })();
        if check.is_err() {
            within(Command::new("xcrun").args(["simctl", "terminate", phone, "app.kajo.phone"]));
            let _ = launch.kill();
        }
        let _ = launch.wait();
        check
    }

    /// A running app, its standard error read line by line as it comes; stopped if a
    /// test ends before reading its report.
    #[cfg(target_os = "macos")]
    struct App {
        child: Option<Child>,
        lines: std::sync::mpsc::Receiver<String>,
    }
    #[cfg(target_os = "macos")]
    impl Drop for App {
        fn drop(&mut self) {
            if let Some(mut c) = self.child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    /// The app over SSH through `port`, waiting 1.5 s between taking control and
    /// submitting `text`: the test's window to hold the connection.
    #[cfg(target_os = "macos")]
    fn spawn_app(l: &Lab, id: &str, s: &Sshd, port: u16, text: &str) -> R<App> {
        let app = repository_root()?.join(".build/kajo-client-app");
        if !app.is_file() {
            return Err(format!("{} is missing: run `make client-app`", app.display()).into());
        }
        let mut child = Command::new(&app)
            .args(["--self-test", id, text, "--ssh"])
            .arg(format!("127.0.0.1:{port}"))
            .args([&s.user, &s.key_file])
            .arg(l.d.join("ssh/host.pub"))
            .arg(relay_command(l))
            .args(["--wait-before-submit", "1500"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let err = child.stderr.take().ok_or("no standard error")?;
        let (tx, lines) = std::sync::mpsc::channel();
        thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(App {
            child: Some(child),
            lines,
        })
    }
    /// Until the app says it has heard it has control: only then is the window open.
    #[cfg(target_os = "macos")]
    fn heard_control(app: &App) -> R<()> {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let line = app
                .lines
                .recv_timeout(left)
                .map_err(|_| "the app never said it has control")?;
            if line.contains(r#""progress":"controller""#) {
                return Ok(());
            }
        }
    }
    #[cfg(target_os = "macos")]
    fn app_report(mut app: App) -> R<(serde_json::Value, bool)> {
        let status = app.child.take().ok_or("no app")?.wait()?;
        // The reader ends with the app's standard error; its last line is the report.
        let last = app.lines.iter().last().unwrap_or_default();
        let report = serde_json::from_str(&last)
            .map_err(|e| format!("the app's last line was {last:?}: {e}"))?;
        Ok((report, status.success()))
    }
    /// After a cut: "may have been sent", then a new session observing, and the host
    /// still counting `count` a second later.
    #[cfg(target_os = "macos")]
    fn reconnected_without_resending(l: &Lab, id: &str, app: App, count: u64) -> R<()> {
        let (report, ok) = app_report(app)?;
        assert!(!ok, "the self-test cannot finish after a cut: {report}");
        assert_eq!(report["receipt"]["state"], "may-have-been-sent", "{report}");
        let again = &report["reconnected"];
        assert_eq!(
            (&again["role"], &again["status"]),
            (&serde_json::json!("observer"), &serde_json::json!("live")),
            "{report}"
        );
        assert!(again["sequence"].as_i64().unwrap_or(-1) >= 0, "{report}");
        thread::sleep(Duration::from_secs(1));
        assert_eq!(submitted(l, id)?, count);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_mac_app_after_a_cut_before_the_host_took_it_reconnects_and_sends_nothing() -> R<()> {
        let l = lab("xa")?;
        let id = l.cli(&["create", "app-cut-a", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        let app = spawn_app(&l, &id, &s, proxy.port, "printf a >> app-cut-a\n")?;
        // Once the app has heard it has control, hold its way to the host: its
        // submission, 1.5 s later, is held there; then cut.
        heard_control(&app)?;
        proxy.up.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(2500));
        proxy.cut_connections();
        reconnected_without_resending(&l, &id, app, 0)?;
        assert!(!l.d.join("app-cut-a").exists(), "the held submission ran");
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_mac_app_after_a_cut_after_the_host_wrote_it_reconnects_and_sends_nothing_more() -> R<()>
    {
        let l = lab("xb")?;
        let id = l.cli(&["create", "app-cut-b", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        let text = "printf b >> app-cut-b\n";
        let app = spawn_app(&l, &id, &s, proxy.port, text)?;
        // Once the app has heard it has control, hold the way back: the host writes
        // the submission 1.5 s later, and its receipt is held; then cut.
        heard_control(&app)?;
        proxy.down.store(true, Ordering::SeqCst);
        wait_for("the host to write the submission", || {
            submitted(&l, &id).is_ok_and(|n| n == text.len() as u64)
        })?;
        proxy.cut_connections();
        reconnected_without_resending(&l, &id, app, text.len() as u64)?;
        assert_eq!(l.file("app-cut-b")?, "b");
        Ok(())
    }

    /// What the system `ssh` needs to reach this lab through `port` as `kajo-test`:
    /// a configuration that pins the lab's host key and client key, and the helper to
    /// start on the host, which runs the lab's relay.
    fn ssh_files(l: &Lab, s: &Sshd, port: u16) -> R<(PathBuf, PathBuf)> {
        let d = l.d.join("ssh");
        let known = d.join("known_hosts");
        fs::write(&known, format!("[127.0.0.1]:{port} {}", s.host_key))?;
        let config = d.join("config");
        fs::write(
            &config,
            format!(
                "Host kajo-test\n  HostName 127.0.0.1\n  Port {port}\n  User {}\n  IdentityFile {}\n  IdentitiesOnly yes\n  UserKnownHostsFile {}\n  GlobalKnownHostsFile /dev/null\n",
                s.user,
                s.key_file,
                known.display()
            ),
        )?;
        let helper = d.join("relay");
        fs::write(
            &helper,
            format!(
                "#!/bin/sh\nexec env -i PATH=/usr/bin:/bin SHELL=/bin/sh LANG=C.UTF-8 HOME='{d}' KAJO_HOST_HOME='{d}/store' '{bin}' \"$@\"\n",
                d = l.d.display(),
                bin = l.bin
            ),
        )?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755))?;
        Ok((config, helper))
    }

    #[test]
    fn a_list_over_ssh_says_why_the_host_gave_none() -> R<()> {
        let l = lab("lw")?;
        let id = l.cli(&["create", "far", l.d.to_str().unwrap()])?;
        let _cleanup = Cleanup(&l, &id);
        let s = sshd(&l)?;
        let (config, helper) = ssh_files(&l, &s, s.port)?;
        keygen(&l.d.join("ssh/stranger"))?;
        let good = fs::read_to_string(&config)?;
        let (port, key) = (format!("Port {}", s.port), s.key_file.clone());
        let ssh = |file: &str| l.d.join("ssh").join(file).display().to_string();
        // Nobody listens on the first; the second takes connections and says nothing.
        let closed = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let silent = TcpListener::bind("127.0.0.1:0")?;
        let silent_port = format!("Port {}", silent.local_addr()?.port());
        fs::write(ssh("nobody"), "")?;
        let other = fs::read_to_string(ssh("client.pub"))?;
        fs::write(ssh("changed"), format!("[127.0.0.1]:{} {other}", s.port))?;
        let known = ssh("known_hosts");
        let helper = helper.display().to_string();
        let cases = [
            ("good", good.clone(), helper.clone(), ""),
            (
                "closed",
                good.replace(&port, &format!("Port {closed}")),
                helper.clone(),
                "no connection to kajo-test: ssh: connect to host 127.0.0.1",
            ),
            (
                "silent",
                good.replace(&port, &silent_port),
                helper.clone(),
                "timed out",
            ),
            (
                "unknown key",
                good.replace(&known, &ssh("nobody")),
                helper.clone(),
                "host key is known for",
            ),
            (
                "changed key",
                good.replace(&known, &ssh("changed")),
                helper.clone(),
                "has changed",
            ),
            (
                "refused",
                good.replace(&key, &ssh("stranger")),
                helper.clone(),
                "Permission denied",
            ),
            (
                "no helper",
                good.clone(),
                ssh("missing-helper"),
                "kajo-test cannot run Kajo's helper",
            ),
        ];
        thread::scope(|scope| -> R<()> {
            let runs: Vec<_> = cases
                .iter()
                .enumerate()
                .map(|(i, (name, config, helper, why))| {
                    let (l, file) = (&l, ssh(&format!("config-{i}")));
                    let run = scope.spawn(move || {
                        fs::write(&file, config).map_err(|e| e.to_string())?;
                        l.cmd()
                            .env("KAJO_SSH_CONFIG", &file)
                            .env("KAJO_REMOTE_HOST_BIN", helper)
                            .args(["--ssh", "kajo-test", "list"])
                            .output()
                            .map_err(|e| e.to_string())
                    });
                    (name, why, run)
                })
                .collect();
            for (name, why, run) in runs {
                let o = run.join().map_err(|_| "a run panicked")??;
                let said = String::from_utf8_lossy(&o.stderr).trim().to_owned();
                if why.is_empty() {
                    assert!(o.status.success(), "{name}: {said}");
                    assert!(String::from_utf8_lossy(&o.stdout).contains(&id), "{name}");
                } else {
                    assert_eq!(o.status.code(), Some(1), "{name}: {said}");
                    assert!(o.stdout.is_empty(), "{name} printed a list");
                    assert!(said.contains(why), "{name}: {said}");
                    assert_eq!(said.lines().count(), 1, "{name}: {said}");
                    println!("{name}: {said}");
                }
            }
            Ok(())
        })
    }

    #[test]
    fn a_helper_that_stalls_in_its_answer_is_given_up_on() -> R<()> {
        use std::os::unix::fs::PermissionsExt;
        let l = lab("lz")?;
        let s = sshd(&l)?;
        let (config, _) = ssh_files(&l, &s, s.port)?;
        let path = l.d.join("ssh/stalls");
        // Fewer bytes than the head of an answer.
        fs::write(&path, "#!/bin/sh\nprintf Kajo; exec sleep 60\n")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        let asked = Instant::now();
        let o = l
            .cmd()
            .env("KAJO_SSH_CONFIG", &config)
            .env("KAJO_REMOTE_HOST_BIN", &path)
            .args(["--ssh", "kajo-test", "list"])
            .output()?;
        let said = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(
            asked.elapsed() < Duration::from_secs(40),
            "it waited: {said}"
        );
        assert_eq!(o.status.code(), Some(1), "{said}");
        assert!(said.contains("kajo-test gave no answer in 20 s"), "{said}");
        Ok(())
    }

    #[test]
    fn what_a_host_answers_is_kept_or_refused_whatever_its_connection_does_next() -> R<()> {
        use std::os::unix::fs::PermissionsExt;
        let l = lab("la")?;
        let s = sshd(&l)?;
        let (config, helper) = ssh_files(&l, &s, s.port)?;
        let run = |name: &str, script: &str, args: &[&str]| -> R<std::process::Output> {
            let path = l.d.join("ssh").join(name);
            fs::write(&path, format!("#!/bin/sh\n{script}\n"))?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            Ok(l.cmd()
                .env("KAJO_SSH_CONFIG", &config)
                .env("KAJO_REMOTE_HOST_BIN", &path)
                .args(["--ssh", "kajo-test"])
                .args(args)
                .output()?)
        };
        // The terminal was made, then the connection ended badly: its handle is shown,
        // or nobody could find it again.
        let real = helper.display();
        let dir = l.d.display().to_string();
        let made = run(
            "cut-late",
            &format!("'{real}' \"$@\"; exit 3"),
            &["create", "kept", &dir],
        )?;
        let id = String::from_utf8(made.stdout)?.trim().to_owned();
        let _cleanup = Cleanup(&l, &id);
        let said = String::from_utf8_lossy(&made.stderr).into_owned();
        assert_eq!(made.status.code(), Some(1), "{said}");
        assert!(said.contains("ended without confirmation"), "{said}");
        assert!(l.cli(&["inspect", &id])?.contains("\"state\":\"running\""));
        // The answer came, and the connection stays: the answer is not kept back.
        let asked = Instant::now();
        let stays = run(
            "stays",
            &format!("'{real}' \"$@\"; exec sleep 30"),
            &["list"],
        )?;
        assert!(
            asked.elapsed() < Duration::from_secs(15),
            "the list was kept back"
        );
        assert!(String::from_utf8_lossy(&stays.stdout).contains(&id));
        assert_eq!(stays.status.code(), Some(1));
        // Something else answers, and stays.
        let asked = Instant::now();
        let other = run(
            "not-kajo",
            "echo 'Welcome to this machine, please read the notice'; exec sleep 30",
            &["list"],
        )?;
        let said = String::from_utf8_lossy(&other.stderr).into_owned();
        assert!(
            asked.elapsed() < Duration::from_secs(15),
            "it waited for {said}"
        );
        assert_eq!(other.status.code(), Some(1), "{said}");
        assert!(other.stdout.is_empty());
        println!("a made terminal was kept; something else: {}", said.trim());
        assert!(
            said.contains("kajo-test did not answer as Kajo does"),
            "{said}"
        );
        Ok(())
    }

    /// The view attached to `watched` over the system `ssh`, run by the viewer's
    /// shell, through `port`.
    fn view_over_ssh(
        l: &Lab,
        s: &Sshd,
        port: u16,
        watched: &str,
        viewer: &str,
        v: &mut Peer,
        policy: &str,
    ) -> R<()> {
        let (config, helper) = ssh_files(l, s, port)?;
        hold(v)?;
        v.send(
            5,
            format!(
                "KAJO_SSH_CONFIG='{}' KAJO_REMOTE_HOST_BIN='{}' '{}' --ssh kajo-test attach {watched} {policy}\n",
                config.display(),
                helper.display(),
                l.bin
            )
            .as_bytes(),
        )?;
        let role = if policy == "--control" {
            "controller  |"
        } else {
            "observer  |"
        };
        status_reads(l, viewer, role, Duration::from_secs(10))
    }
    /// Two terminals, one watched with a line on it, the other running the view over
    /// SSH through `proxy`, showing the same cells.
    fn watched_over_ssh(
        l: &Lab,
        s: &Sshd,
        proxy: &Proxy,
        watched: &str,
        viewer: &str,
    ) -> R<(Peer, Peer)> {
        let (mut w, mut v) = view_terminals(l, watched, viewer)?;
        hold(&mut w)?;
        w.send(5, b"echo ready-$((1+1))\n")?;
        wait_for("the watched shell", || {
            host_text(l, watched).is_ok_and(|t| t.iter().any(|r| r == "ready-2"))
        })?;
        view_over_ssh(l, s, proxy.port, watched, viewer, &mut v, "--observe")?;
        view_shows(l, watched, viewer, "ready-2")?;
        Ok((w, v))
    }
    /// After a reattachment the view follows the terminal again, not only its last
    /// screen: a new line appears in it.
    fn view_follows(l: &Lab, watched: &str, viewer: &str, w: &mut Peer) -> R<()> {
        hold(w)?;
        w.send(5, b"echo live-$((6+1))\n")?;
        view_shows(l, watched, viewer, "live-7")
    }

    #[test]
    fn over_ssh_the_view_reattaches_after_a_cut_and_follows_the_terminal() -> R<()> {
        let l = lab("vc")?;
        let dir = l.d.display().to_string();
        let watched = l.cli(&["create", "watched", &dir])?;
        let _watched = Cleanup(&l, &watched);
        let viewer = l.cli(&["create", "viewer", &dir])?;
        let _viewer = Cleanup(&l, &viewer);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        let (mut w, _v) = watched_over_ssh(&l, &s, &proxy, &watched, &viewer)?;
        proxy.cut_connections();
        status_reads(
            &l,
            &viewer,
            "Connection lost, reconnecting |",
            Duration::from_secs(8),
        )?;
        status_reads(
            &l,
            &viewer,
            "observer (reconnected)  |",
            Duration::from_secs(10),
        )?;
        view_shows(&l, &watched, &viewer, "ready-2")?;
        view_follows(&l, &watched, &viewer, &mut w)?;
        println!("over SSH the view reattached after a cut and follows the terminal again");
        Ok(())
    }

    /// The terminal is removed while the view is cut off. Reattaching is refused: the
    /// view says why and keeps trying, attaches to nothing else, and still detaches.
    #[test]
    fn over_ssh_a_view_whose_terminal_was_removed_says_why_and_keeps_trying() -> R<()> {
        let l = lab("vg")?;
        let dir = l.d.display().to_string();
        let watched = l.cli(&["create", "watched", &dir])?;
        let _watched = Cleanup(&l, &watched);
        let viewer = l.cli(&["create", "viewer", &dir])?;
        let _viewer = Cleanup(&l, &viewer);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        let (w, mut v) = watched_over_ssh(&l, &s, &proxy, &watched, &viewer)?;
        drop(w);
        // Cut, and hold the next connection until the terminal is gone.
        proxy.cut_connections();
        proxy.up.store(true, Ordering::SeqCst);
        proxy.down.store(true, Ordering::SeqCst);
        status_reads(
            &l,
            &viewer,
            "Connection lost, reconnecting |",
            Duration::from_secs(8),
        )?;
        l.cli(&["stop", &watched])?;
        l.cli(&["remove", &watched])?;
        proxy.up.store(false, Ordering::SeqCst);
        proxy.down.store(false, Ordering::SeqCst);
        status_reads(
            &l,
            &viewer,
            "Reattaching refused, retrying:",
            Duration::from_secs(20),
        )?;
        // The next attempt is refused and handled too: only a handled refusal leads to
        // the attempt after it (1 s, then 2 s and 4 s apart).
        let attempts = || proxy.connections.lock().map(|c| c.len()).unwrap_or(0);
        let before = attempts();
        wait_up_to("two more attempts", Duration::from_secs(15), || {
            attempts() >= before + 2
        })?;
        status_reads(
            &l,
            &viewer,
            "Reattaching refused, retrying:",
            Duration::from_secs(8),
        )?;
        let said = host_text(&l, &viewer)?[10].clone();
        hold(&mut v)?;
        v.send(5, &[29, b'd'])?;
        // Leaving while cut off says the outcome is unknown, on the restored screen.
        wait_for(
            "the viewer's own screen, saying the outcome is unknown",
            || {
                cells_of(&l, &viewer).is_ok_and(|s| {
                    s.meta[4] == 0
                        && kajo_client_core::view::text(&s)
                            .iter()
                            .any(|r| r.contains("detached while disconnected"))
                })
            },
        )?;
        println!(
            "over SSH a view whose terminal was removed said {said:?}, kept trying, and on detach said the outcome is unknown"
        );
        Ok(())
    }

    /// Detaching from a terminal that keeps writing, while the way to the host is held:
    /// the view gives its terminal back at once, before it waits for the relay, and
    /// waits for the relay no longer than its limit. Waiting first, with the relay's
    /// frames unread, left the review's run hanging over 15 s with the terminal raw.
    #[test]
    fn over_ssh_detaching_from_a_busy_terminal_ends_while_the_way_out_is_held() -> R<()> {
        let l = lab("vb")?;
        let dir = l.d.display().to_string();
        let watched = l.cli(&["create", "watched", &dir])?;
        let _watched = Cleanup(&l, &watched);
        let viewer = l.cli(&["create", "viewer", &dir])?;
        let _viewer = Cleanup(&l, &viewer);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        let (mut w, mut v) = watched_over_ssh(&l, &s, &proxy, &watched, &viewer)?;
        hold(&mut w)?;
        w.send(5, b"yes kajo-stream-$((2+3))\n")?;
        wait_for("the stream", || {
            host_text(&l, &viewer).is_ok_and(|t| t.iter().any(|r| r == "kajo-stream-5"))
        })?;
        proxy.up.store(true, Ordering::SeqCst);
        hold(&mut v)?;
        v.send(5, &[29, b'd'])?;
        // The terminal comes back while the way out is still held.
        let detached = Instant::now();
        wait_up_to(
            "the viewer's own screen while the way out is held",
            Duration::from_millis(1500),
            || cells_of(&l, &viewer).is_ok_and(|s| s.meta[4] == 0),
        )?;
        // The relay cannot end while its end never reaches the host: the view stops it at
        // its 3 s limit, says so, and the shell answers, the way out held all along. The
        // line is typed while the view is still ending, so the shell's prompt can share
        // the row with the answer ("$ free-9"); the typed line reads "free-$((8+1))".
        hold(&mut v)?;
        v.send(5, b"echo free-$((8+1))\n")?;
        wait_up_to(
            "the viewer's shell while the way out is held",
            Duration::from_secs(6),
            || host_text(&l, &viewer).is_ok_and(|t| t.iter().any(|r| r.ends_with("free-9"))),
        )
        .map_err(|e| format!("{e}; the viewer shows {:#?}", host_text(&l, &viewer)))?;
        let ended = detached.elapsed();
        // Only a relay stopped at the limit says this; one that ends by itself with an
        // error says "connection ended without confirmation". Wrapped across rows, so
        // compared without spaces.
        let text: String = host_text(&l, &viewer)?
            .concat()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(text.contains("didnotendwithin3s"), "{text}");
        assert!(ended < Duration::from_secs(8), "{ended:?}");
        proxy.up.store(false, Ordering::SeqCst);
        hold(&mut w)?;
        w.send(5, &[3])?;
        println!(
            "over SSH detaching from a busy terminal gave the terminal back at once and ended at the relay's limit, the way out held"
        );
        Ok(())
    }

    /// The network goes silent without closing anything: the proxy holds every byte
    /// both ways. Only SSH's own keepalive (10 s, three misses) notices; then the view
    /// reattaches. Slow by nature: about 30 to 40 s.
    #[test]
    fn over_ssh_the_view_reattaches_after_the_network_goes_silent() -> R<()> {
        let l = lab("vq")?;
        let dir = l.d.display().to_string();
        let watched = l.cli(&["create", "watched", &dir])?;
        let _watched = Cleanup(&l, &watched);
        let viewer = l.cli(&["create", "viewer", &dir])?;
        let _viewer = Cleanup(&l, &viewer);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        let (mut w, _v) = watched_over_ssh(&l, &s, &proxy, &watched, &viewer)?;
        proxy.up.store(true, Ordering::SeqCst);
        proxy.down.store(true, Ordering::SeqCst);
        let silent = Instant::now();
        status_reads(
            &l,
            &viewer,
            "Connection lost, reconnecting |",
            Duration::from_secs(60),
        )?;
        let noticed = silent.elapsed();
        // The network comes back for the next connection.
        proxy.up.store(false, Ordering::SeqCst);
        proxy.down.store(false, Ordering::SeqCst);
        status_reads(
            &l,
            &viewer,
            "observer (reconnected)  |",
            Duration::from_secs(20),
        )?;
        view_shows(&l, &watched, &viewer, "ready-2")?;
        view_follows(&l, &watched, &viewer, &mut w)?;
        println!(
            "over SSH the view noticed a silent network after {:.1} s and reattached",
            noticed.as_secs_f64()
        );
        Ok(())
    }

    /// A line sent from the view over SSH; the host writes it, its receipt is held,
    /// and the connection is cut. The view says it may have been sent, reattaches, and
    /// sends nothing again: the host counts it once.
    #[test]
    fn over_ssh_a_send_cut_before_its_receipt_may_have_been_sent_and_is_not_resent() -> R<()> {
        let l = lab("vk")?;
        let dir = l.d.display().to_string();
        let watched = l.cli(&["create", "watched", &dir])?;
        let _watched = Cleanup(&l, &watched);
        let viewer = l.cli(&["create", "viewer", &dir])?;
        let _viewer = Cleanup(&l, &viewer);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        // 80 columns: the role, its warning and the send's outcome share the status line.
        let (mut w, mut v) = view_terminals_wide(&l, &watched, &viewer, 80)?;
        watched_and_free(&l, &watched, &mut w)?;
        view_over_ssh(&l, &s, proxy.port, &watched, &viewer, &mut v, "--control")?;
        view_knows_about_receipts(&l, &viewer, &mut v)?;
        type_in_view(&mut v, b"echo once-$((5+6))")?;
        status_reads(
            &l,
            &viewer,
            "Send: echo once-$((5+6))_",
            Duration::from_secs(8),
        )?;
        // Hold the way back: the line reaches the host, its receipt does not.
        proxy.down.store(true, Ordering::SeqCst);
        let line = "echo once-$((5+6))\r";
        type_in_view(&mut v, b"\r")?;
        wait_for("the host to write the line", || {
            submitted(&l, &watched).is_ok_and(|n| n == line.len() as u64)
        })?;
        proxy.cut_connections();
        status_reads(
            &l,
            &viewer,
            "Connection lost, reconnecting; your send may",
            Duration::from_secs(10),
        )?;
        status_reads(
            &l,
            &viewer,
            "observer (reconnected, last keys unconfirmed)  |  May have been sent",
            Duration::from_secs(15),
        )?;
        // Holding control again, the view still sends nothing more: an observer could
        // not have, so only this shows nothing was kept to resend.
        view_takes_control(&l, &viewer, &mut v)?;
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(submitted(&l, &watched)?, line.len() as u64);
        assert_eq!(rows_reading(&l, &watched, "once-11")?, 1);
        println!(
            "over SSH a send cut before its receipt was shown as may have been sent; holding control again, the view sent nothing more and the host wrote it once"
        );
        Ok(())
    }

    /// While a send awaits its receipt, a second draft's Enter is refused. When the
    /// connection is then cut, that draft's note turns to the first send's "may have
    /// been sent", not the older refusal; and the second draft is never written.
    #[test]
    fn over_ssh_a_draft_open_across_a_cut_shows_that_the_last_send_may_have_been_sent() -> R<()> {
        let l = lab("vx")?;
        let dir = l.d.display().to_string();
        let watched = l.cli(&["create", "watched", &dir])?;
        let _watched = Cleanup(&l, &watched);
        let viewer = l.cli(&["create", "viewer", &dir])?;
        let _viewer = Cleanup(&l, &viewer);
        let s = sshd(&l)?;
        let proxy = Proxy::to(s.port)?;
        let (mut w, mut v) = view_terminals_wide(&l, &watched, &viewer, 80)?;
        watched_and_free(&l, &watched, &mut w)?;
        view_over_ssh(&l, &s, proxy.port, &watched, &viewer, &mut v, "--control")?;
        view_knows_about_receipts(&l, &viewer, &mut v)?;
        type_in_view(&mut v, b"echo first-$((1+1))")?;
        status_reads(
            &l,
            &viewer,
            "Send: echo first-$((1+1))_",
            Duration::from_secs(8),
        )?;
        proxy.down.store(true, Ordering::SeqCst);
        let line = "echo first-$((1+1))\r";
        type_in_view(&mut v, b"\r")?;
        wait_for("the host to write the first line", || {
            submitted(&l, &watched).is_ok_and(|n| n == line.len() as u64)
        })?;
        type_in_view(&mut v, &[29, b's'])?;
        type_in_view(&mut v, b"echo second\r")?;
        status_reads(
            &l,
            &viewer,
            "Send: echo second_  (last send awaits its receipt)",
            Duration::from_secs(8),
        )?;
        proxy.cut_connections();
        wait_for("the draft's note after the cut", || {
            host_text(&l, &viewer)
                .is_ok_and(|t| t[10].contains("echo second_  (last: may have been sent)"))
        })?;
        type_in_view(&mut v, &[0x1b])?;
        status_reads(
            &l,
            &viewer,
            "observer (reconnected, last keys unconfirmed)  |",
            Duration::from_secs(15),
        )?;
        view_takes_control(&l, &viewer, &mut v)?;
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(submitted(&l, &watched)?, line.len() as u64);
        assert_eq!(rows_reading(&l, &watched, "first-2")?, 1);
        let text = host_text(&l, &watched)?;
        assert!(!text.iter().any(|r| r.contains("second")), "{text:#?}");
        println!(
            "over SSH a draft open across a cut showed the last send may have been sent; the second draft was never written"
        );
        Ok(())
    }
}

#[test]
fn a_direct_shell_fills_a_grid_larger_than_an_attached_one_may_ask_for() -> R<()> {
    use kajo_client_core::wire::LOCAL_LIMIT;
    let l = lab("largegrid")?;
    let mut d = local_shell(&l)?;
    d.resize(300, 100)?;
    let script = "stty -echo; printf '\\033[2J\\033[Hsize %s' \"$(stty size)\"; read x; \
                  printf '\\033[100;299Hzz\\033[H'; read x\n";
    send_local(&mut d, script.as_bytes())?;
    let grid = local_frame(&mut d, "size 100 300")?;
    assert_eq!(&grid.meta[..2], &[300, 100]);
    assert_eq!(d.present()?.repaint().count(), 100);

    // A change at the last cell repaints that row and the cursor's, no other.
    send_local(&mut d, b"\n")?;
    let start = Instant::now();
    loop {
        d.pump(Duration::from_millis(100))?;
        let frame = d.present()?;
        if kajo_client_core::view::text(frame.grid)[99].ends_with("zz") {
            let rows: Vec<_> = frame.repaint().collect();
            assert!(
                rows.contains(&99) && rows.iter().all(|y| [0, 1, 99].contains(y)),
                "{rows:?}"
            );
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "missing last cell"
        );
    }
    d.resize(LOCAL_LIMIT[0], LOCAL_LIMIT[1])?;
    assert_eq!(d.present()?.repaint().count(), usize::from(LOCAL_LIMIT[1]));
    assert!(d.resize(LOCAL_LIMIT[0] + 1, 24).is_err());
    assert!(d.resize(80, LOCAL_LIMIT[1] + 1).is_err());
    assert_eq!(&d.snapshot()?.meta[..2], &LOCAL_LIMIT);

    // A host takes no more than that either.
    let id = l.cli(&["create", "hosted", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let mut p = l.attach(&id, "control")?;
    for (cols, rows) in [(LOCAL_LIMIT[0] + 1, 24), (80, LOCAL_LIMIT[1] + 1)] {
        p.send(6, &[cols.to_le_bytes(), rows.to_le_bytes()].concat())?;
        let why = String::from_utf8(p.until(0)?)?;
        assert!(why.contains("size outside limits"), "{why}");
    }
    Ok(())
}
/// A terminal outlives the Kajo that started it, and an owner from before large grids
/// refuses to be told of them.
#[test]
fn a_viewer_that_draws_large_grids_opens_a_terminal_of_an_older_kajo() -> R<()> {
    use kajo_client_core::{protocol::Req, wire::LARGE};
    use std::os::unix::net::{UnixListener, UnixStream};
    let l = lab("pho")?;
    let id = l.cli(&["create", "older", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let socket = (fs::read_dir(l.d.join("store"))?.flatten())
        .map(|entry| entry.path().join("socket"))
        .find(|path| path.exists())
        .ok_or("no owner")?;
    let real = socket.with_file_name("real");
    fs::rename(&socket, &real)?;
    let listener = UnixListener::bind(&socket)?;
    let behind = real.clone();
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let owner = behind.clone();
            thread::spawn(move || -> std::io::Result<()> {
                let mut client: UnixStream = client;
                let ask = Req::read(&mut client)?;
                if ask.op == 4 && ask.data.len() != 4 {
                    let no = b"invalid attach frame count";
                    client.write_all(&kajo_client_core::protocol::frame(0, 0, no))?;
                    return Ok(());
                }
                let mut owner = UnixStream::connect(owner)?;
                ask.write(&mut owner)?;
                std::io::copy(&mut owner, &mut client)?;
                Ok(())
            });
        }
    });
    let mut pane = l.relayed(&id, "control", "rpc", LARGE)?;
    pane.until(12)?;
    assert_eq!(pane.until(10)?, b"controller");
    pane.send(5, b"echo yes > typed\r")?;
    assert_eq!(l.file("typed")?.trim(), "yes");
    drop(pane);
    // For the clean-up, which asks the owner itself.
    fs::rename(real, socket)?;
    Ok(())
}
#[test]
fn a_large_terminal_is_for_viewers_that_draw_it() -> R<()> {
    use kajo_client_core::wire::{HOSTED_LIMIT, LARGE, LOCAL_LIMIT, View};
    let l = lab("phb")?;
    let id = l.cli(&["create", "large", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let size = |[cols, rows]: [u16; 2]| [cols.to_le_bytes(), rows.to_le_bytes()].concat();
    // One that says nothing, as every Kajo before this one, and one that draws all.
    let mut old = l.relayed(&id, "observe", "rpc", 0)?;
    let mut desk = l.relayed(&id, "control", "rpc", LARGE)?;
    old.until(10)?;
    desk.until(10)?;
    let shows = |pane: &mut Peer, size: [u16; 2]| -> R<()> {
        let mut view = View::default();
        while view.meta[..2] != size {
            match pane.get()? {
                // A view starts whole at each new size, and this one starts late.
                (12, rows) => drop(view.apply(&rows)),
                (0, why) => return Err(String::from_utf8(why)?.into()),
                _ => (),
            }
        }
        Ok(())
    };
    desk.send(6, &size(HOSTED_LIMIT))?;
    shows(&mut old, HOSTED_LIMIT)?;
    shows(&mut desk, HOSTED_LIMIT)?;
    for wide in [
        [HOSTED_LIMIT[0] + 1, 24],
        [80, HOSTED_LIMIT[1] + 1],
        LOCAL_LIMIT,
    ] {
        // Who watches does not decide the size, and learns why it cannot go on watching.
        desk.send(6, &size(wide))?;
        shows(&mut desk, wide)?;
        let why = shows(&mut old, wide).unwrap_err().to_string();
        assert!(why.contains("update Kajo on this device"), "{why}");
        let mut late = l.relayed(&id, "observe", "rpc", 0)?;
        let why = String::from_utf8(late.until(0)?)?;
        assert!(why.contains("update Kajo on this device"), "{why}");
        desk.send(6, &size([80, 24]))?;
        shows(&mut desk, [80, 24])?;
        old = l.relayed(&id, "observe", "rpc", 0)?;
        old.until(10)?;
    }
    // What a program is told is the same number.
    desk.send(6, &size([300, 90]))?;
    desk.send(5, b"stty size > told\r")?;
    assert_eq!(l.file("told")?.trim(), "90 300");
    Ok(())
}
