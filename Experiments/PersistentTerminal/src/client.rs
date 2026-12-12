use crate::{
    Rpc, bad, io, lease,
    protocol::*,
    registry::{secret, send},
    rpc, rpc_frame, submit, view, wire,
};
use std::{
    env,
    io::{IsTerminal, Read, Result, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
type Sink = Arc<Mutex<std::io::Stdout>>;
fn emit(out: &Sink, k: u8, n: u64, b: &[u8]) -> Result<()> {
    send(&mut *out.lock().map_err(|_| bad("output closed"))?, k, n, b)
}
pub(super) fn bridge(dir: &Path, inc: [u8; 16], policy: &str) -> Result<()> {
    let query = |op, key, data| rpc(dir, Req { op, key, inc, data });
    if query(CAPS, [0; 32], vec![])?.as_slice() != PROFILE {
        return Err(bad("incompatible owner profile"));
    }
    let mut view = UnixStream::connect(dir.join("socket"))?;
    io::peer(&view)?;
    Req {
        op: B,
        key: [0; 32],
        inc,
        data: u32::MAX.to_le_bytes().to_vec(),
    }
    .write(&mut view)?;
    let (k, seq, p) = super::protocol::read(&mut view)?;
    if k == ERR {
        return Err(bad(&clean(&p)));
    }
    if k != ROWS {
        return Err(bad("initial state unavailable"));
    }
    let out = Arc::new(Mutex::new(std::io::stdout()));
    emit(&out, CAPS, seq, PROFILE)?;
    emit(&out, k, seq, &p)?;
    enum Msg {
        Command(u8, Vec<u8>),
        Done,
        Lost,
        /// The outstanding submission has its receipt.
        Submitted,
    }
    let (tx, rx) = mpsc::sync_channel(8);
    // Read the view from now on, so the owner never waits on it.
    {
        let tx = tx.clone();
        let out = out.clone();
        thread::spawn(move || {
            let done = relay_view(&mut view, &out);
            let _ = tx.send(if done { Msg::Done } else { Msg::Lost });
        });
    }
    // Once the owner has seen its PTY end, this view gets an end too (right behind the
    // first screen, or the one sent to every viewer) unless the owner dropped the view.
    // Wait for that outcome before acknowledging the attachment: a client then knows a
    // stream ended before it attached without a timer, and in that case is never told
    // "attached" about a view already lost.
    let ended = pty_ended(query(INSPECT, [0; 32], vec![]))?;
    if ended {
        match rx.recv() {
            // Hand the end on to the loop below, which finishes after acknowledging.
            Ok(Msg::Done) => tx.send(Msg::Done).map_err(|_| bad("relay closed"))?,
            _ => return Err(bad("host unavailable, terminal outcome unknown")),
        }
    }
    let submitted = tx.clone();
    thread::spawn(move || {
        let mut r = std::io::stdin().lock();
        while let Ok((op, _, b)) = super::protocol::read_max(&mut r, 8192) {
            if tx.send(Msg::Command(op, b)).is_err() {
                break;
            }
        }
        let _ = tx.send(Msg::Done);
    });
    let mut token = None;
    // One submission outstanding per attachment (docs/input-receipts.md, decision 3).
    let mut outstanding = false;

    let result = (|| {
        if policy == "control" {
            token = Some(lease(dir, inc, secret(dir)?, 5000)?);
            emit(&out, ACK, 0, b"controller")?
        } else {
            emit(&out, ACK, 0, b"observer")?
        }
        loop {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(Msg::Command(op, b)) => {
                    let action = (|| -> Result<()> {
                        match op {
                            ACQUIRE if policy != "observe" && token.is_none() => {
                                token = Some(lease(dir, inc, secret(dir)?, 5000)?);

                                emit(&out, ACK, 0, b"controller")?;
                            }
                            RENEW => {
                                if let Some(t) = token
                                    && let Err(e) = query(RENEW, t, vec![])
                                {
                                    if !lease_is_gone(&e.to_string()) {
                                        // Busy or unreachable for a moment: the owner may
                                        // still hold this lease. Keep it and say so.
                                        return Err(bad("control not renewed yet; still held"));
                                    }
                                    token = None;
                                    emit(&out, ACK, 0, b"observer")?;
                                    return Err(bad("control expired; take control again"));
                                }
                            }
                            PAGE => {
                                let p = query(PAGE, [0; 32], b)?;
                                emit(&out, PAGE, 0, &p)?
                            }
                            RELEASE => {
                                if let Some(t) = token.take() {
                                    query(RELEASE, t, vec![])?;
                                }
                                emit(&out, ACK, 0, b"observer")?;
                            }
                            FEATURES => {
                                // Carry receipts only when the owner offers them.
                                let offered = query(FEATURES, [0; 32], vec![])
                                    .is_ok_and(|f| f.as_slice() == RECEIPT_V1);
                                emit(&out, FEATURES, 0, if offered { RECEIPT_V1 } else { b"" })?
                            }
                            SUBMIT => {
                                if b.len() < 8 {
                                    return Err(bad("malformed submission"));
                                }
                                let id = u64::from_le_bytes(b[..8].try_into().unwrap());
                                let total = (b.len() - 8) as u32;
                                let refuse = |outcome, why: &str| {
                                    emit(&out, RECEIPT, 0, &relay_receipt(id, total, outcome, why))
                                };
                                match token {
                                    None => {
                                        refuse(Outcome::Refused, "read-only: take control first")?
                                    }
                                    Some(_) if outstanding => refuse(
                                        Outcome::Busy,
                                        "another submission to this terminal is outstanding",
                                    )?,
                                    Some(key) => {
                                        // On its own thread: renewals and other control
                                        // keep flowing while the owner writes.
                                        outstanding = true;
                                        let (out, done, dir) =
                                            (out.clone(), submitted.clone(), dir.to_path_buf());
                                        thread::spawn(move || {
                                            let answer = rpc_frame(
                                                &dir,
                                                Req {
                                                    op: SUBMIT,
                                                    key,
                                                    inc,
                                                    data: b,
                                                },
                                            );
                                            let (seq, receipt) = receipt_from(id, total, answer);
                                            // Clear the outstanding mark before the client
                                            // can see the receipt: the queue is in order,
                                            // so its next submission comes after it.
                                            let _ = done.send(Msg::Submitted);
                                            let _ = emit(&out, RECEIPT, seq, &receipt);
                                        });
                                    }
                                }
                            }
                            // Typing could overtake the submission on its way and,
                            // with Enter, run the line before the submitted text
                            // arrives: refuse it until the receipt, without queueing.
                            INPUT | KEY | MOUSE if outstanding => {
                                return Err(bad(
                                    "a submission is outstanding; nothing was typed; wait for its receipt",
                                ));
                            }
                            INPUT | KEY | SIZE | MOUSE => {
                                query(
                                    op,
                                    token.ok_or_else(|| bad("read-only: take control first"))?,
                                    b,
                                )?;
                            }
                            _ => return Err(bad("operation denied for attachment")),
                        }
                        Ok(())
                    })();
                    if let Err(e) = action {
                        emit(&out, ERR, 0, e.to_string().as_bytes())?
                    }
                }
                Ok(Msg::Submitted) => outstanding = false,
                Ok(Msg::Lost) => return Err(bad("host unavailable, terminal outcome unknown")),
                Ok(Msg::Done) | Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    })();
    if let Some(t) = token {
        let _ = query(RELEASE, t, vec![]);
    }
    result
}
/// Whether the owner's status (its INSPECT reply) says its PTY has ended. A status
/// the relay could not read is an error, not "still running": the relay would then
/// acknowledge at once, an end could follow, and a client would show it as live.
fn pty_ended(status: Result<Vec<u8>>) -> Result<bool> {
    let status = status.map_err(|e| {
        bad(&format!(
            "terminal state unknown: {}",
            clean(e.to_string().as_bytes())
        ))
    })?;
    match String::from_utf8_lossy(&status)
        .split(' ')
        .find_map(|w| w.strip_prefix("eof="))
    {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(bad("terminal state unknown: no end-of-stream field")),
    }
}
/// A receipt the relay gives itself, for a submission the owner never wrote.
fn relay_receipt(id: u64, total: u32, outcome: Outcome, why: &str) -> Vec<u8> {
    Receipt {
        id,
        outcome,
        repeat: false,
        written: 0,
        total,
        why: why.into(),
    }
    .encode()
}
/// The receipt to pass on for one submission, from the owner's answer: its own
/// receipt for this id unchanged; "refused" when it refused the request before
/// taking it or the request never left; "unknown" when the answer was lost or is
/// not a receipt for this id.
fn receipt_from(
    id: u64,
    total: u32,
    answer: std::result::Result<(u8, u64, Vec<u8>), Rpc>,
) -> (u64, Vec<u8>) {
    match answer {
        Ok((RECEIPT, seq, p))
            if Receipt::decode(&p).is_some_and(|r| r.id == id && r.total == total) =>
        {
            (seq, p)
        }
        Ok((ERR, _, p)) => (0, relay_receipt(id, total, Outcome::Refused, &clean(&p))),
        Err(Rpc::NotSent(e)) => (
            0,
            relay_receipt(
                id,
                total,
                Outcome::Refused,
                &format!("terminal unavailable: {}", clean(e.to_string().as_bytes())),
            ),
        ),
        Err(Rpc::Lost(e)) => (
            0,
            relay_receipt(
                id,
                total,
                Outcome::Unknown,
                &format!(
                    "no answer from the terminal ({}); it may have been sent",
                    clean(e.to_string().as_bytes())
                ),
            ),
        ),
        Ok(_) => (
            0,
            relay_receipt(
                id,
                total,
                Outcome::Unknown,
                "the terminal's answer was not a receipt for this submission; it may have been sent",
            ),
        ),
    }
}
/// Passes the owner's view frames on until its end (true) or until the view breaks.
fn relay_view(view: &mut UnixStream, out: &Sink) -> bool {
    loop {
        match super::protocol::read(view) {
            // The owner says why a view ends (content it cannot project); pass that
            // on before reporting the view as lost.
            Ok((ERR, n, p)) => {
                let _ = emit(out, ERR, n, &p);
                return false;
            }
            Ok((k, n, p)) if k == ROWS || k == END => {
                if emit(out, k, n, &p).is_err() {
                    return false;
                }
                if k == END {
                    return true;
                }
            }
            _ => return false,
        }
    }
}
fn inert(s: &str) -> bool {
    s.starts_with('/')
        && s.len() < 512
        && s.split('/').skip(1).all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}
fn start(alias: Option<&str>) -> Result<Child> {
    let mut cmd = if let Some(alias) = alias {
        if alias.is_empty()
            || alias.starts_with('-')
            || !alias
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return Err(bad("invalid SSH alias"));
        }
        let mut c = Command::new("/usr/bin/ssh");
        if let Some(cfg) = env::var_os("KAJO_SSH_CONFIG") {
            c.arg("-F").arg(cfg);
        }
        c.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "ServerAliveInterval=10",
            "-o",
            "ServerAliveCountMax=3",
            "--",
            alias,
        ]);
        let bin = env::var("KAJO_REMOTE_HOST_BIN").unwrap_or_else(|_| "kajo-host".into());
        if bin != "kajo-host" && !inert(&bin) {
            return Err(bad("unsafe remote helper path"));
        }
        c.arg(bin).stderr(Stdio::null());
        c
    } else {
        Command::new(env::current_exe()?)
    };
    cmd.arg("rpc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
}
const HELP: &str = "kajo terminal [--ssh ALIAS] new NAME [HOST_DIRECTORY [PROJECT]] | create NAME [HOST_DIRECTORY [PROJECT]] | list | inspect HANDLE | attach HANDLE [--control|--observe] | watch HANDLE [--until SEQUENCE | --quiet MS] [--timeout MS] | send HANDLE TEXT [--timeout MS] | history HANDLE [START [LIMIT [SEQUENCE]]] | search HANDLE TEXT | result HANDLE FILE:LINE MESSAGE | stop HANDLE | remove HANDLE [--lost]\nAttached view: Ctrl-] d detach, Ctrl-] a take control, Ctrl-] r release, Ctrl-] h history, Ctrl-] s send a line with a receipt (Enter sends it once, Esc cancels; needs control). An observer never changes the PTY.";
pub(super) fn front(mut a: Vec<String>) -> Result<()> {
    if a.is_empty() || a == ["--help"] {
        println!("{HELP}");
        return Ok(());
    }
    let alias = if a.first().is_some_and(|s| s == "--ssh") {
        if a.len() < 3 {
            return Err(bad(HELP));
        }
        let s = a.remove(1);
        a.remove(0);
        Some(s)
    } else {
        None
    };
    let mut created = None;
    if a.first().is_some_and(|s| s == "new") {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return Err(bad("new needs a terminal; use create for scripting"));
        }
        a[0] = "create".into();
        let mut c = start(alias.as_deref())?;
        let mut w = c.stdin.take().unwrap();
        send(&mut w, CAPS, 0, &serde_json::to_vec(&a)?)?;
        drop(w);
        let (k, _, b) = super::protocol::read(&mut c.stdout.take().unwrap())?;
        let exit = c.wait()?;
        if k != ACK || !exit.success() {
            return Err(bad(&clean(&b)));
        }
        let id = clean(&b);
        if id.len() != 98 || !id.split(':').all(|i| io::unhex::<16>(i).is_ok()) {
            return Err(bad("malformed created handle"));
        }
        eprintln!("Created {id}");
        a = vec!["attach".into(), id.clone(), "--control".into()];
        created = Some(id);
    }
    if a.first().is_some_and(|x| x == "watch") {
        return watch_command(alias.as_deref(), &a[1..]);
    }
    if a.first().is_some_and(|x| x == "send") {
        return send_command(alias.as_deref(), &a[1..]);
    }
    let attach = a.first().is_some_and(|x| x == "attach");
    if attach {
        if !(2..=3).contains(&a.len())
            || !std::io::stdin().is_terminal()
            || !std::io::stdout().is_terminal()
        {
            return Err(bad("attach needs a handle and an interactive terminal"));
        }
        let policy = match a.get(2).map(String::as_str) {
            None => "interactive",
            Some("--control") => "control",
            Some("--observe") => "observe",
            _ => return Err(bad(HELP)),
        };
        // The view has restored the terminal and dropped its frame reader by now, so
        // the relay can finish writing, see its input close and end.
        if let Some(l) = interactive(alias.as_deref(), &a[1], policy)? {
            l.finish()?;
        }
        if let Some(id) = created {
            println!("Detached. Reattach with this handle: {id}");
        }
        return Ok(());
    }
    let mut c = start(alias.as_deref())?;
    let mut w = c.stdin.take().unwrap();
    let mut r = c.stdout.take().unwrap();
    send(&mut w, CAPS, 0, &serde_json::to_vec(&a)?)?;
    let res = {
        let (k, _, b) = super::protocol::read(&mut r)?;
        if k == ACK {
            let (out, partial) = management_output(&a[0], &b)?;
            println!("{out}");
            if partial {
                std::process::exit(4)
            }
            Ok(())
        } else {
            Err(bad(&clean(&b)))
        }
    };
    drop(w);
    let x = c.wait()?;
    res?;
    if !x.success() {
        return Err(bad("connection ended without confirmation"));
    }
    Ok(())
}
/// `send HANDLE TEXT [--timeout MS]`: takes control, submits TEXT once and prints
/// what happened to it as JSON (docs/input-receipts.md). Exit 0 only when every byte
/// was written. Never resends: without a receipt it says "may have been sent".
fn send_command(alias: Option<&str>, args: &[String]) -> Result<()> {
    let (handle, text, rest) = match args {
        [h, t, rest @ ..] => (h, t, rest),
        _ => return Err(bad(HELP)),
    };
    let timeout = match rest {
        [] => Duration::from_secs(10),
        [f, v] if f == "--timeout" => {
            Duration::from_millis(v.parse().map_err(|_| bad("invalid timeout"))?)
        }
        _ => return Err(bad(HELP)),
    };
    let mut c = start(alias)?;
    let mut w = c.stdin.take().unwrap();
    let r = c.stdout.take().unwrap();
    send(
        &mut w,
        CAPS,
        0,
        &serde_json::to_vec(&["attach", handle.as_str(), "control"])?,
    )?;
    let id = u64::from_le_bytes(io::random::<8>()?);
    let (composer, sequence, problem) = submit_once(r, &mut w, id, text.as_bytes(), timeout);
    // Closing the request side ends the relay, which releases control. Kill it only
    // if it does not end: a killed relay leaves its lease to expire.
    drop(w);
    let end = Instant::now() + Duration::from_secs(3);
    while c.try_wait()?.is_none() {
        if Instant::now() > end {
            let _ = c.kill();
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = c.wait();
    println!("{}", submit_json(&composer, sequence, problem.as_deref()));
    send_verdict(composer.shown())
}
/// The exit of `send`, in words that never contradict the state it printed.
fn send_verdict(shown: &submit::Shown) -> Result<()> {
    use submit::Shown::*;
    Err(bad(match shown {
        Written { .. } => return Ok(()),
        MayHaveBeenSent { .. } => "no receipt: it may have been sent; do not resend it",
        Partly { .. } => "partly written; do not resend the rest",
        Draft | Sending => "nothing was submitted; see state",
        Refused { .. } | Busy { .. } | Duplicate { .. } => "nothing was written; see state",
    }))
}
/// Attaches, learns whether the peer carries receipts, submits once and waits for the
/// receipt or the end. Returns the composer, the receipt's host sequence, and why
/// nothing could be submitted.
fn submit_once(
    mut reader: impl Read + Send + 'static,
    w: &mut impl Write,
    id: u64,
    text: &[u8],
    timeout: Duration,
) -> (submit::Composer, Option<u64>, Option<String>) {
    let deadline = Instant::now() + timeout;
    let mut composer = submit::Composer::default();
    let (tx, rx) = mpsc::sync_channel::<Incoming>(64);
    thread::spawn(move || {
        loop {
            let r = super::protocol::read(&mut reader);
            let done = r.is_err();
            if tx.send(r).is_err() || done {
                break;
            }
        }
    });
    enum Step {
        Control,
        Features,
        Receipt,
    }
    let mut step = Step::Control;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let frame = match rx.recv_timeout(left) {
            Ok(Ok(f)) => f,
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                composer.lost("the connection ended before a receipt");
                return (composer, None, Some("the connection ended".into()));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                composer.lost("no receipt before the timeout");
                return (composer, None, Some("timed out".into()));
            }
        };
        match (&step, frame) {
            (Step::Control, (ACK, _, p)) if p == b"controller" => {
                if send(w, FEATURES, 0, &[]).is_err() {
                    return (composer, None, Some("the connection ended".into()));
                }
                step = Step::Features;
            }
            (Step::Control, (ERR, _, p)) => return (composer, None, Some(clean(&p))),
            (Step::Features, (FEATURES, _, p)) => composer.features(&p),
            // A relay that predates receipts refuses the question.
            (Step::Features, (ERR, _, _)) => composer.legacy(),
            (Step::Receipt, (RECEIPT, seq, p)) if composer.receipt(&p) => {
                return (composer, Some(seq), None);
            }
            _ => {}
        }
        if matches!(step, Step::Features) && composer.shown() == &submit::Shown::Draft {
            match composer.submit(id, text) {
                Ok(data) => {
                    if send(w, SUBMIT, 0, &data).is_err() {
                        composer.lost("the connection ended while submitting");
                        return (composer, None, None);
                    }
                    step = Step::Receipt;
                }
                // Not yet known: wait for the answer. Known and refused: say why.
                Err(why) if why.starts_with("not yet known") => {}
                Err(why) => return (composer, None, Some(why.into())),
            }
        }
    }
}
fn submit_json(c: &submit::Composer, sequence: Option<u64>, problem: Option<&str>) -> String {
    use submit::Shown::*;
    let (state, written, of, why): (_, Option<u32>, Option<u32>, Option<&str>) = match c.shown() {
        Draft | Sending => ("unavailable", None, None, problem),
        Written { bytes } => ("written", Some(*bytes), Some(*bytes), None),
        Partly { written, of, why } => ("partly-written", Some(*written), Some(*of), Some(why)),
        Refused { why } => ("refused", Some(0), None, Some(why)),
        Busy { why } => ("busy", Some(0), None, Some(why)),
        Duplicate { why } => ("duplicate", Some(0), None, Some(why)),
        MayHaveBeenSent { why } => ("may-have-been-sent", None, None, Some(why)),
    };
    serde_json::json!({
        "state": state,
        "written": written,
        "of": of,
        "sequence": sequence,
        "why": why.map(|w| clean(w.as_bytes())),
    })
    .to_string()
}
/// When a headless watcher prints.
#[derive(Clone, Copy)]
pub(super) enum Target {
    /// At the first verified cut.
    Now,
    /// When the replica is live at exactly this host sequence.
    Sequence(u64),
    /// When the replica is live and no frame has arrived for this long.
    Quiet(Duration),
}
/// `watch HANDLE [--until SEQUENCE | --quiet MS] [--timeout MS]`: a headless,
/// read-only client. Attaches as an observer, follows the stream with the portable
/// core and prints the verified grid as JSON at its target, when the stream ends, or
/// when it is lost or refused. Exit 0 only when the target was reached (see `watch`);
/// the printed status says live, ended, last-seen or unavailable.
fn watch_command(alias: Option<&str>, args: &[String]) -> Result<()> {
    let (handle, rest) = args.split_first().ok_or_else(|| bad(HELP))?;
    let mut target = Target::Now;
    let mut timeout = Duration::from_secs(10);
    let mut it = rest.iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or_else(|| bad(HELP))?;
        match flag.as_str() {
            "--until" => {
                target = Target::Sequence(value.parse().map_err(|_| bad("invalid sequence"))?)
            }
            "--quiet" => {
                target = Target::Quiet(Duration::from_millis(
                    value.parse().map_err(|_| bad("invalid quiet time"))?,
                ))
            }
            "--timeout" => {
                timeout = Duration::from_millis(value.parse().map_err(|_| bad("invalid timeout"))?)
            }
            _ => return Err(bad(HELP)),
        }
    }
    let mut c = start(alias)?;
    let mut w = c.stdin.take().unwrap();
    let r = c.stdout.take().unwrap();
    send(
        &mut w,
        CAPS,
        0,
        &serde_json::to_vec(&["attach", handle.as_str(), "observe"])?,
    )?;
    let (replica, reached) = watch(r, target, timeout);
    drop(w);
    let _ = c.kill();
    let _ = c.wait();
    println!("{}", watch_json(&replica));
    if reached {
        Ok(())
    } else {
        Err(bad("target not reached; see status"))
    }
}
/// Follows one attachment until `timeout`, which covers the handshake too. Returns
/// the replica and whether the target was reached: a live screen at the target, or a
/// stream the host ended at or before a first cut or quiet target. A stream that ended
/// before `--until SEQUENCE`, or whose first screen is already past it, did not reach
/// it.
///
/// The relay sends its profile, the first screen, then any end the owner had already
/// decided, and only then acknowledges the attachment (`bridge`). So the first screen
/// is answered as live only once that acknowledgement or a later update shows the
/// stream had not ended there, and no timer guesses about an end. A target reached
/// before that is kept, so the screen printed is the one at the target.
pub(super) fn watch(
    mut reader: impl Read + Send + 'static,
    target: Target,
    timeout: Duration,
) -> (view::Replica, bool) {
    let deadline = Instant::now() + timeout;
    let mut replica = view::Replica::default();
    let attachment = replica.attach();
    let (tx, rx) = mpsc::sync_channel::<Incoming>(64);
    thread::spawn(move || {
        loop {
            let r = super::protocol::read(&mut reader);
            let done = r.is_err();
            if tx.send(r).is_err() || done {
                break;
            }
        }
    });
    let (mut profile, mut attached) = (false, false);
    // The replica as it was live at `--until SEQUENCE`, before it was known whether
    // the stream had already ended at that screen.
    let mut at_target: Option<view::Replica> = None;
    loop {
        // Acknowledged after any decided end, or updated past the first screen: an
        // ended stream sends nothing after its end, so it had not ended here.
        let confirmed = |seq: u64| attached || replica.first_sequence().is_some_and(|f| seq > f);
        match (replica.status(), target) {
            (view::Status::Ended { seq }, Target::Sequence(u)) => {
                return match at_target.take() {
                    Some(at) if seq != u => (at, true),
                    _ => (replica, seq == u),
                };
            }
            (view::Status::Ended { .. }, _) => return (replica, true),
            (view::Status::Live { seq }, Target::Now) if confirmed(seq) => {
                return (replica, true);
            }
            // Sequences rise by one per event, so a live replica cannot skip its target.
            (view::Status::Live { seq }, Target::Sequence(u)) if seq == u => {
                if confirmed(seq) {
                    return (replica, true);
                }
                at_target = Some(replica.clone());
            }
            // Past the target: live there if this replica passed through it. If it
            // started past it, the answer is "not reached", given once it is known
            // whether this screen is live or the stream's end. (A kept target is the
            // first screen, so any later one is already known live.)
            (view::Status::Live { seq }, Target::Sequence(u)) if seq > u && confirmed(seq) => {
                return match at_target.take() {
                    Some(at) => (at, true),
                    None => (replica, false),
                };
            }
            (
                view::Status::LastSeen { .. }
                | view::Status::Unavailable { .. }
                | view::Status::Disconnected,
                _,
            ) => return (replica, false),
            _ => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            replica.lost(attachment, "timed out before the target");
            continue;
        }
        // A quiet period counts only once the screen is known to be live.
        let live = matches!(replica.status(), view::Status::Live { seq } if confirmed(seq));
        let wait = match target {
            Target::Quiet(q) if live => left.min(q),
            _ => left,
        };
        let m = match rx.recv_timeout(wait) {
            Ok(m) => m,
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(bad("closed")),
            // Quiet means a whole quiet period passed, not a deadline that cut it short.
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if live && matches!(target, Target::Quiet(q) if q == wait) {
                    return (replica, true);
                }
                continue;
            }
        };
        match m {
            Ok((CAPS, _, p)) if !profile && p == PROFILE => profile = true,
            Ok((kind, _, p)) if !profile => replica.lost(
                attachment,
                &if kind == ERR {
                    clean(&p)
                } else {
                    "incompatible or missing attachment profile".into()
                },
            ),
            Ok((ACK, _, _)) => attached = true,
            // Replies to history, feature and submission requests are not the view.
            Ok((PAGE | FEATURES | RECEIPT, _, _)) => {}
            Ok((kind, seq, p)) => {
                let _ = replica.frame(attachment, kind, seq, &p);
            }
            Err(_) => replica.lost(attachment, "connection lost; execution outcome unknown"),
        }
    }
}
pub(super) fn watch_json(replica: &view::Replica) -> String {
    let g = replica.grid();
    let (status, seq, why) = match replica.status() {
        view::Status::Disconnected => ("disconnected", None, None),
        view::Status::Synchronizing => ("synchronizing", None, None),
        view::Status::Live { seq } => ("live", Some(seq), None),
        view::Status::Ended { seq } => ("ended", Some(seq), None),
        view::Status::LastSeen { seq, why } => ("last-seen", Some(seq), Some(why)),
        view::Status::Unavailable { why } => ("unavailable", None, Some(why)),
    };
    serde_json::json!({
        "status": status,
        "sequence": seq,
        // The reason can be the host's own text. JSON escapes only C0 controls, so
        // DEL and C1 are removed here, and the text is bounded, like every other
        // reason that reaches the terminal (`refused`, the presenter's notices).
        "why": why.map(|w| clean(w.as_bytes())),
        "first_sequence": replica.first_sequence(),
        "updates": replica.updates(),
        "columns": g.meta[0],
        "rows": g.meta[1],
        "cursor": [g.meta[2], g.meta[3]],
        "alternate_screen": g.meta[4] == 1,
        "cursor_visible": g.meta[5] == 1,
        "history_rows": g.meta[8],
        "mouse": g.meta[9],
        "text": view::text(g),
        "widths": view::widths(g),
    })
    .to_string()
}
pub(super) fn management_output<'a>(operation: &str, b: &'a [u8]) -> Result<(&'a str, bool)> {
    let out = std::str::from_utf8(b)
        .map_err(|_| bad("invalid management response"))?
        .trim_end_matches('\n');
    if out.chars().any(char::is_control) {
        return Err(bad("unsafe management response"));
    }
    let partial = if matches!(operation, "list" | "inspect" | "history" | "search") {
        let v: serde_json::Value = serde_json::from_str(out)?;
        v.get("partial").and_then(|x| x.as_bool()) == Some(true)
    } else {
        false
    };
    // Validate the actual output bytes. JSON reserialization can emit literal C1.
    Ok((out, partial))
}
fn clean(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect()
}
struct Tty(libc::termios);
impl Tty {
    fn new() -> Result<Self> {
        let mut t = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(0, &mut t) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let old = t;
        unsafe { libc::cfmakeraw(&mut t) }
        if unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(old))
    }
}
impl Drop for Tty {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.0);
        }
        let _ = std::io::stdout().write_all(
            b"\x1b[0m\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?25h\x1b[?1049l",
        );
        let _ = std::io::stdout().flush();
    }
}
fn geometry() -> (u16, u16) {
    let mut sz: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(0, libc::TIOCGWINSZ, &mut sz) } < 0 {
        return (80, 24);
    }
    (sz.ws_col.max(1), sz.ws_row.max(2))
}
fn paint(
    old: &wire::View,
    v: &wire::View,
    notice: &str,
    geo: (u16, u16),
    fresh: bool,
) -> Result<()> {
    let mut out = b"\x1b[?2026h".to_vec();
    let (cols, rows) = geo;
    let all = fresh || old.meta[..2] != v.meta[..2];
    if all {
        out.extend(b"\x1b[0m\x1b[2J")
    }
    out.extend(b"\x1b[?25l");
    for (y, row) in v.rows.iter().take(usize::from(rows - 1)).enumerate() {
        if !all && old.rows.get(y) == Some(row) {
            continue;
        }
        let mut previous = Vec::new();
        if !all && let Some(row) = old.rows.get(y) {
            wire::read_cells(row, v.meta[0], |_, w, f, s, fg, bg| {
                previous.push((w, f, s, fg, bg))
            })
            .map_err(bad)?;
        }
        let mut last = None;
        let mut next = None;
        wire::read_cells(row, v.meta[0], |x, width, flags, s, fg, bg| {
            if x >= cols
                || width >= 2
                || (width == 1 && x + 1 >= cols)
                || previous.get(x as usize) == Some(&(width, flags, s, fg, bg))
                || (all && s.is_empty() && bg.is_none() && flags == 0)
            {
                return;
            }
            if next != Some(x) {
                write!(out, "\x1b[{};{}H", y + 1, x + 1).unwrap();
            }
            if last != Some((flags, fg, bg)) {
                out.extend(b"\x1b[0");
                for (bit, code) in [
                    (0, 1),
                    (1, 3),
                    (2, 2),
                    (3, 5),
                    (4, 7),
                    (5, 8),
                    (6, 9),
                    (7, 53),
                ] {
                    if flags & (1 << bit) != 0 {
                        write!(out, ";{code}").unwrap()
                    }
                }
                if flags >> 8 != 0 {
                    out.extend(b";4")
                }
                for (base, color) in [(38, fg), (48, bg)] {
                    if let Some([r, g, b]) = color {
                        write!(out, ";{base};2;{r};{g};{b}").unwrap()
                    }
                }
                out.push(b'm');
                last = Some((flags, fg, bg));
            }
            out.extend(if s.is_empty() { b" " } else { s.as_bytes() });
            next = if s.is_ascii() { Some(x + 1) } else { None };
        })
        .map_err(bad)?;
    }
    write!(
        out,
        "\x1b[{};1H\x1b[0m\x1b[2K{}",
        rows,
        fit(notice, usize::from(cols.saturating_sub(1)))
    )?;
    if v.meta[5] == 1 && v.meta[2] < cols && v.meta[3] < rows - 1 {
        write!(out, "\x1b[{};{}H\x1b[?25h", v.meta[3] + 1, v.meta[2] + 1)?
    }
    out.extend(b"\x1b[?2026l");
    let mut w = std::io::stdout().lock();
    w.write_all(&out)?;
    w.flush()
}
#[derive(Default)]
struct Keys {
    pending: Vec<u8>,
    prefix: bool,
    paste: bool,
}
impl Keys {
    fn next(
        &mut self,
        buf: &[u8],
        flush: bool,
        mut op: impl FnMut(u8, &[u8]) -> Result<()>,
    ) -> Result<bool> {
        self.pending.extend_from_slice(buf);
        let mut raw = vec![];
        let mut i = 0;
        while i < self.pending.len() {
            let rem = &self.pending[i..];
            let c = rem[0];
            if self.prefix {
                self.prefix = false;
                i += 1;
                match c {
                    b'd' => return Ok(false),
                    b'a' => op(ACQUIRE, &[])?,
                    b'r' => op(RELEASE, &[])?,
                    b'h' => op(PAGE, &[])?,
                    // Opens a draft in the view; never sent as it is.
                    b's' => op(SUBMIT, &[])?,
                    29 => raw.push(29),
                    _ => {}
                }
                continue;
            }
            if c == 29 && !self.paste {
                if !raw.is_empty() {
                    op(INPUT, &raw)?;
                    raw.clear()
                }
                self.prefix = true;
                i += 1;
                continue;
            }
            if !self.paste && rem.starts_with(b"\x1b[<") {
                if let Some(end) = rem.iter().take(40).position(|b| *b == b'M' || *b == b'm') {
                    if let Ok(s) = std::str::from_utf8(&rem[3..end]) {
                        let v: Vec<u16> = s.split(';').filter_map(|s| s.parse().ok()).collect();
                        if let [button, x, y] = v[..]
                            && button <= 127
                        {
                            if !raw.is_empty() {
                                op(INPUT, &raw)?;
                                raw.clear()
                            }
                            let mut b = vec![button as u8, u8::from(rem[end] == b'm')];
                            b.extend(x.to_le_bytes());
                            b.extend(y.to_le_bytes());
                            op(MOUSE, &b)?;
                        }
                    }
                    i += end + 1;
                    continue;
                } else if rem.len() < 40 && !flush {
                    break;
                }
            }
            if c == 27 {
                let mut matched = false;
                let mut wait = false;
                for (seq, key) in [
                    (b"\x1b[200~".as_slice(), b"paste-start".as_slice()),
                    (b"\x1b[201~", b"paste-end"),
                    (b"\x1b[A", b"A"),
                    (b"\x1b[B", b"B"),
                    (b"\x1b[C", b"C"),
                    (b"\x1b[D", b"D"),
                    (b"\x1b[H", b"H"),
                    (b"\x1b[F", b"F"),
                ] {
                    if self.paste && key != b"paste-end" {
                        continue;
                    }
                    if rem.starts_with(seq) {
                        if !raw.is_empty() {
                            op(INPUT, &raw)?;
                            raw.clear()
                        }
                        op(KEY, key)?;
                        self.paste = key == b"paste-start";
                        i += seq.len();
                        matched = true;
                        break;
                    }
                    if seq.starts_with(rem) {
                        wait = true
                    }
                }
                if matched {
                    continue;
                }
                if wait && !flush {
                    break;
                }
            }
            raw.push(c);
            i += 1;
        }
        if !raw.is_empty() {
            op(INPUT, &raw)?
        }
        self.pending.drain(..i);
        Ok(true)
    }
}
/// One connection to the relay: its process and the writing end of its input.
/// Dropping it kills the relay; `finish` lets it end by itself.
struct Link {
    child: Child,
    w: Option<std::process::ChildStdin>,
}
impl Link {
    fn writer(&mut self) -> &mut std::process::ChildStdin {
        self.w.as_mut().expect("a link writes until it is finished")
    }
    /// Closes the relay's input and waits for it, up to `FINISH_LIMIT`. One that does
    /// not end in time is stopped, and any control it held lapses with its lease; ssh
    /// over a slow network can take that long. The error says which of the two it was.
    fn finish(mut self) -> Result<()> {
        drop(self.w.take());
        let end = Instant::now() + FINISH_LIMIT;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(_)) => return Err(bad("connection ended without confirmation")),
                Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(20)),
                Ok(None) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return Err(bad(
                        "the connection did not end within 3 s; stopped it without confirmation",
                    ));
                }
                Err(e) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return Err(bad(&format!(
                        "could not wait for the connection to end ({e}); stopped it without confirmation"
                    )));
                }
            }
        }
    }
}
const FINISH_LIMIT: Duration = Duration::from_secs(3);
impl Drop for Link {
    fn drop(&mut self) {
        if self.w.take().is_some() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
/// Frames from the relay, tagged with the number of the connection that read them.
type Tagged = (u64, Incoming);
/// Starts a relay and asks it to attach `handle` under `policy`. Its frames reach
/// `tx` tagged with `number`, and each one pokes `notify`.
fn link(
    alias: Option<&str>,
    handle: &str,
    policy: &str,
    number: u64,
    tx: &mpsc::SyncSender<Tagged>,
    notify: &UnixStream,
) -> Result<Link> {
    let mut child = start(alias)?;
    let mut reader = child.stdout.take().expect("piped output");
    let mut link = Link {
        w: child.stdin.take(),
        child,
    };
    let (tx, mut notify) = (tx.clone(), notify.try_clone()?);
    send(
        link.writer(),
        CAPS,
        0,
        &serde_json::to_vec(&["attach", handle, policy])?,
    )?;
    thread::spawn(move || {
        loop {
            let r = super::protocol::read(&mut reader);
            let done = r.is_err();
            if tx.send((number, r)).is_err() || notify.write_all(&[1]).is_err() || done {
                break;
            }
        }
    });
    Ok(link)
}
/// Where the attached view's connection stands.
#[derive(Clone, Copy)]
enum Phase {
    Live,
    /// Reattaching after a loss: waiting for the profile, then for a whole screen.
    Reattaching {
        since: Instant,
        profile: bool,
        delay: Duration,
    },
    /// Lost; the next attempt is at `at`.
    Waiting {
        at: Instant,
        delay: Duration,
    },
}
const FIRST_RETRY: Duration = Duration::from_secs(1);
/// A host that has not said within this whether it confirms sends is said not to have.
const FEATURES_LIMIT: Duration = Duration::from_secs(5);
const LAST_RETRY: Duration = Duration::from_secs(10);
/// A reattachment that has not shown a screen by then counts as lost.
const REATTACH_LIMIT: Duration = Duration::from_secs(15);
/// Ends the attached view. A live relay goes back to the caller, to be asked to end
/// once the view has given the terminal back and stopped reading its frames: waiting
/// for it here, with frames left unread, could block both. One still reattaching is
/// stopped, and leaving while cut off says the outcome is unknown, as before.
fn done(link: Option<Link>, phase: Phase) -> Result<Option<Link>> {
    match phase {
        Phase::Live => Ok(link),
        _ => Err(bad(
            "detached while disconnected; execution outcome unknown",
        )),
    }
}
/// The status line while a draft is open: its end stays visible, control characters
/// show as `·`, and it says whether Enter can send it now.
fn draft_line(draft: &[u8], live: bool, note: Option<&str>, cols: u16) -> String {
    let text: Vec<char> = String::from_utf8_lossy(draft)
        .chars()
        .map(|c| if c.is_control() { '·' } else { c })
        .collect();
    let head = if live { "Send: " } else { "Send (offline): " };
    let width = |s: &str| s.chars().map(columns).sum::<usize>();
    let line = usize::from(cols).saturating_sub(1);
    // The note is cut before the draft gets fewer than DRAFT_MIN columns: what is
    // typed always shows. The draft keeps its end.
    let note_room = line.saturating_sub(width(head) + "_  ()".len() + DRAFT_MIN);
    let tail = format!(
        "_  ({})",
        fit(note.unwrap_or("Enter sends, Esc cancels"), note_room)
    );
    let room = line.saturating_sub(width(head) + width(&tail));
    let mut shown = Vec::new();
    let mut used = 0;
    for &c in text.iter().rev() {
        used += columns(c);
        if used > room {
            break;
        }
        shown.push(c);
    }
    let shown: String = shown.into_iter().rev().collect();
    format!("{head}{shown}{tail}")
}
/// Columns the draft keeps on its line, whatever the note.
const DRAFT_MIN: usize = 8;
/// A send's outcome as a draft's note: short, so the draft beside it shows. The status
/// line, outside a draft, gives it in full.
fn send_short(shown: &submit::Shown) -> String {
    use submit::Shown::*;
    match shown {
        Draft => "last: nothing sent".into(),
        Sending => "last: awaiting its receipt".into(),
        Written { bytes } => format!("last: written, {bytes} bytes"),
        Partly { written, of, .. } => format!("last: partly written, {written} of {of}"),
        Refused { .. } => "last: refused, not written".into(),
        Busy { .. } => "last: busy, not written".into(),
        Duplicate { .. } => "last: duplicate, not written".into(),
        MayHaveBeenSent { .. } => "last: may have been sent".into(),
    }
}
/// Submits a draft once, followed by a carriage return, on `link`: `Ok(())` once sent,
/// or why the core would not, for a note beside the draft. An empty draft is nothing to
/// send.
fn submit_draft(
    composer: &mut submit::Composer,
    link: &mut Link,
    draft: &[u8],
    write_failed: &mut bool,
) -> Result<std::result::Result<(), &'static str>> {
    let id = u64::from_le_bytes(io::random::<8>()?);
    // An empty draft sends nothing, not a bare carriage return. The core still answers
    // in its order: a host that has not said about receipts first, then "nothing".
    let text = if draft.is_empty() {
        Vec::new()
    } else {
        [draft, b"\r"].concat()
    };
    Ok(match composer.submit(id, &text) {
        Ok(data) => {
            *write_failed = send(link.writer(), SUBMIT, 0, &data).is_err();
            Ok(())
        }
        Err(why) => Err(why),
    })
}
/// The note beside a draft: while an Enter waits for the host's answer about
/// receipts, that wait; otherwise the stored note. Derived, so it never outlives it.
fn held_note(held: bool, note: Option<&'static str>) -> Option<&'static str> {
    if held {
        Some("asking about receipts; sends when answered")
    } else {
        note
    }
}
/// Why Enter did not send, short enough to sit beside the draft.
fn refusal_short(why: &'static str) -> &'static str {
    match why {
        "this terminal's host cannot confirm submissions" => "host cannot confirm sends",
        "a submission is still outstanding" => "last send awaits its receipt",
        "nothing to submit" => "nothing to send",
        "a submission carries at most 8,184 bytes" => "at most 8,184 bytes",
        "a submission must be UTF-8 text" => "UTF-8 text only",
        w if w.starts_with("a submission is text") => "text only, no control keys",
        w => w,
    }
}
/// How many terminal columns a character takes: two for wide East Asian text and
/// emoji, none for combining marks and zero-width characters, one otherwise. Close
/// enough for a status line; the screen itself takes widths from the host.
fn columns(c: char) -> usize {
    match c as u32 {
        0x0300..=0x036f
        | 0x1ab0..=0x1aff
        | 0x1dc0..=0x1dff
        | 0x200b..=0x200f
        | 0x20d0..=0x20ff
        | 0xfe00..=0xfe0f
        | 0xfe20..=0xfe2f => 0,
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0xa000..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}
/// `s` cut to at most `cols` terminal columns.
fn fit(s: &str, cols: usize) -> String {
    let mut used = 0;
    s.chars()
        .take_while(|&c| {
            used += columns(c);
            used <= cols
        })
        .collect()
}
/// What the status line says about the last submission, in words that never claim
/// more than its receipt. The host's reasons arrive without control characters.
fn send_said(shown: &submit::Shown) -> String {
    use submit::Shown::*;
    let why = |w: &str| clean(w.as_bytes());
    match shown {
        Draft => "Nothing sent".into(),
        Sending => "Sending".into(),
        Written { bytes } => format!("Sent: written, {bytes} bytes"),
        Partly {
            written,
            of,
            why: w,
        } => {
            format!(
                "Partly written, {written} of {of} bytes; not resent: {}",
                why(w)
            )
        }
        Refused { why: w } => format!("Not sent, refused: {}", why(w)),
        Busy { why: w } => format!("Not sent, busy: {}", why(w)),
        Duplicate { why: w } => format!("Not sent, duplicate: {}", why(w)),
        MayHaveBeenSent { why: w } => format!("May have been sent; not resent: {}", why(w)),
    }
}
/// The status line outside a draft: the role, then the last send's outcome or the keys
/// this attachment can use. One attached with `--observe` can never take control, so
/// it is offered neither control nor sending.
fn status_of(role: &str, last: Option<&submit::Shown>, can_control: bool) -> String {
    let keys = if can_control {
        "Ctrl-] d detach, a control, r release, s send, h history"
    } else {
        "Ctrl-] d detach, h history"
    };
    match last {
        Some(shown) => format!("{role}  |  {}", send_said(shown)),
        None => format!("{role}  |  {keys}"),
    }
}
/// One key typed into an open draft: what it does to the draft.
#[derive(Debug, PartialEq)]
enum Edit {
    Keep,
    Send,
    Cancel,
}
/// A paste arriving in a draft: whether one is under way, and whether its last byte
/// was a CR, so that a CR LF split across two reads is still one line break.
#[derive(Debug, Default)]
struct Paste {
    on: bool,
    after_cr: bool,
}
/// Applies typed bytes to a draft. Inside a paste, a line break stays in the draft
/// (a CR LF is one) and every other control character, DEL included, is dropped: a
/// paste never sends, cancels or deletes. Outside one, Enter sends; Esc alone or
/// Ctrl-C cancels; an escape sequence typed as part of a line (Delete, a function key,
/// Alt with a key) is skipped; Backspace removes a character; Ctrl-U clears; other
/// control characters are ignored.
fn edit_draft(draft: &mut Vec<u8>, bytes: &[u8], paste: &mut Paste) -> Edit {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        if paste.on {
            let after_cr = std::mem::replace(&mut paste.after_cr, b == b'\r');
            match b {
                b'\r' => draft.push(b'\n'),
                b'\n' if after_cr => {}
                b'\n' | b'\t' => draft.push(b),
                b if b < 0x20 || b == 0x7f => {}
                b => draft.push(b),
            }
            continue;
        }
        match b {
            b'\t' => draft.push(b),
            0x1b => match bytes.get(i) {
                Some(b'[' | b'O') => {
                    // Parameters and intermediates, up to and including the final byte.
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    i += 1;
                }
                Some(_) => i += 1,
                None => return Edit::Cancel,
            },
            0x03 => return Edit::Cancel,
            b'\r' | b'\n' => return Edit::Send,
            0x7f | 0x08 => {
                // Remove one character: its continuation bytes, then its first byte.
                while draft.last().is_some_and(|c| c & 0xc0 == 0x80) {
                    draft.pop();
                }
                draft.pop();
            }
            0x15 => draft.clear(),
            b if b < 0x20 => {}
            b => draft.push(b),
        }
    }
    Edit::Keep
}
/// The attached view. After a lost connection it reattaches on its own, always as an
/// observer, keeping the last screen until a whole new one arrives; what was typed
/// meanwhile is dropped, never sent later. A refusal is shown and retried, since a
/// busy owner refuses for a moment; the fenced handle never reaches another terminal.
/// An end from the host or a detach stops it. Returns the live relay, if any, for the
/// caller to finish.
///
/// Ctrl-] s opens a draft on the status line, edited here and never sent as typed.
/// Enter submits it once with a receipt, if this view holds control; the receipt, or
/// "may have been sent" when the connection goes first, is what the view then says.
/// Nothing is resent, after a reconnect either.
fn interactive(alias: Option<&str>, handle: &str, policy: &str) -> Result<Option<Link>> {
    // An attachment asked for with `--observe` can never take control.
    let can_control = policy != "observe";
    let again = if policy == "observe" {
        "observe"
    } else {
        "interactive"
    };
    let (tx, rx) = mpsc::sync_channel::<Tagged>(8);
    use std::os::fd::AsRawFd;
    let (notify, mut wake) = UnixStream::pair()?;
    let mut link = Some(self::link(alias, handle, policy, 0, &tx, &notify)?);
    let first = || -> Result<(u8, u64, Vec<u8>)> {
        rx.recv()
            .map_err(|_| bad("disconnected; execution outcome unknown"))?
            .1
    };
    let (k, _, b) = first()?;
    if k != CAPS || b != PROFILE {
        return Err(if k == ERR {
            bad(&clean(&b))
        } else {
            bad("incompatible attachment profile")
        });
    }
    let (k, seq, p) = first()?;
    if k != ROWS {
        return Err(bad("missing initial viewport"));
    }
    let mut replica = view::Replica::default();
    let mut attachment = replica.attach();
    replica
        .frame(attachment, k, seq, &p)
        .map_err(|e| refused(&e))?;
    wake.set_nonblocking(true)?;
    let _signals = signals::Guard::install()?;
    let _tty = Tty::new()?;
    {
        let mut out = std::io::stdout().lock();
        out.write_all(b"\x1b[?1049h\x1b[?2004h")?;
        out.flush()?;
    }
    let mut number = 0u64;
    let mut phase = Phase::Live;
    let mut reconnected = false;
    // Keys typed in control may not have arrived before a loss; said until control returns.
    let mut keys_unconfirmed = false;
    let mut geo = geometry();
    let mut ctl = false;
    let mut notice = "Connecting".to_owned();
    let mut page: Option<(u32, u64, Vec<String>)> = None;
    let mut keys = Keys::default();
    let mut heartbeat = Instant::now();
    let mut ended = false;
    let mut write_failed = false;
    let mut mouse_mode = 0u16;
    // Sending from the view: the open draft, whether a paste is arriving, what this
    // attachment's host says about receipts, and the last send's outcome in words.
    let mut draft: Option<Vec<u8>> = None;
    let mut paste = Paste::default();
    let mut composer = submit::Composer::default();
    // When this connection was asked about receipts, and whether it has answered.
    let mut features_asked: Option<Instant> = None;
    let mut features_known = false;
    // Enter was pressed before the host said whether it confirms sends: the draft is
    // sent once it says yes, unless the draft changes, the connection goes, or the
    // answer does not come within FEATURES_LIMIT.
    let mut send_when_known = false;
    let mut send_now = false;
    let mut last_outcome: Option<submit::Shown> = None;
    let mut role = String::new();
    // Why Enter did not send the open draft, shown in place of its key hints.
    let mut draft_note: Option<&str> = None;
    let mut status_changed = false;
    paint(&Default::default(), replica.grid(), &notice, geo, true)?;
    loop {
        if signals::STOP.load(std::sync::atomic::Ordering::Relaxed) {
            return done(link, phase);
        }
        let mut old = None;
        // A draft or a send's outcome changed with the last keys: draw the status line.
        let mut redraw = std::mem::take(&mut status_changed);
        if let Phase::Waiting { at, delay } = phase
            && Instant::now() >= at
        {
            number += 1;
            match self::link(alias, handle, again, number, &tx, &notify) {
                Ok(l) => {
                    link = Some(l);
                    phase = Phase::Reattaching {
                        since: Instant::now(),
                        profile: false,
                        delay,
                    };
                }
                Err(_) => {
                    let delay = (delay * 2).min(LAST_RETRY);
                    phase = Phase::Waiting {
                        at: Instant::now() + delay,
                        delay,
                    };
                }
            }
        }
        let mut lost =
            matches!(phase, Phase::Reattaching { since, .. } if since.elapsed() > REATTACH_LIMIT);
        // The host's reason when it refused a reattachment; shown while retrying.
        let mut refusal = None;
        for _ in 0..if ended || lost { 0 } else { 8 } {
            let (from, msg) = match rx.try_recv() {
                Ok(m) => m,
                Err(_) => break,
            };
            // Anything a superseded connection still delivers is stale.
            if from != number || link.is_none() {
                continue;
            }
            let Ok((k, n, p)) = msg else {
                lost = true;
                break;
            };
            match phase {
                Phase::Reattaching {
                    since,
                    profile: false,
                    delay,
                } if k == CAPS && p == PROFILE => {
                    phase = Phase::Reattaching {
                        since,
                        profile: true,
                        delay,
                    };
                    continue;
                }
                // Reattached: a whole new screen replaces the kept one.
                Phase::Reattaching { profile: true, .. } if k == ROWS => {
                    attachment = replica.attach();
                    replica
                        .frame(attachment, ROWS, n, &p)
                        .map_err(|e| refused(&e))?;
                    phase = Phase::Live;
                    reconnected = true;
                    // A new connection: ask its host about receipts again before a send.
                    composer = submit::Composer::default();
                    features_asked = None;
                    features_known = false;
                    if std::mem::take(&mut send_when_known) {
                        draft_note = Some("not sent; Enter again");
                    }
                    // Nothing typed while cut off carries over: not a half-typed escape
                    // sequence, not a Ctrl-] waiting for its command key.
                    keys = Keys::default();
                    notice = "Reattached; observing | Ctrl-] d detach".into();
                    old = Some(Default::default());
                    redraw = true;
                    continue;
                }
                Phase::Reattaching { .. } => {
                    refusal = Some(match k {
                        ERR => clean(&p),
                        CAPS => "incompatible attachment profile".into(),
                        _ => "its answer was not a screen".into(),
                    });
                    lost = true;
                    break;
                }
                Phase::Waiting { .. } => continue,
                Phase::Live => {}
            }
            match k {
                ROWS => {
                    old.get_or_insert_with(|| replica.grid().clone());
                    replica
                        .frame(attachment, ROWS, n, &p)
                        .map_err(|e| refused(&e))?;
                    redraw = true
                }
                ACK => {
                    ctl = p == b"controller";
                    // The warning about keys stays until this view holds control again.
                    if ctl {
                        keys_unconfirmed = false;
                    }
                    role = format!(
                        "{}{}",
                        clean(&p),
                        match (std::mem::take(&mut reconnected), keys_unconfirmed) {
                            (true, true) => " (reconnected, last keys unconfirmed)",
                            (true, false) => " (reconnected)",
                            (false, true) => " (last keys unconfirmed)",
                            (false, false) => "",
                        }
                    );
                    notice = status_of(&role, last_outcome.as_ref(), can_control);
                    if ctl
                        && !write_failed
                        && let Some(l) = link.as_mut()
                    {
                        write_failed = resize(l.writer(), geo).is_err();
                    }
                    redraw = true
                }
                PAGE => {
                    let v: serde_json::Value = serde_json::from_slice(&p)?;
                    let lines: Vec<String> = serde_json::from_value(v["lines"].clone())?;
                    if lines.len() > 64 || lines.iter().any(|l| l.chars().any(char::is_control)) {
                        return Err(bad("invalid history text"));
                    }
                    page = Some((
                        v["start"].as_u64().ok_or_else(|| bad("page start"))? as u32,
                        v["sequence"].as_u64().ok_or_else(|| bad("page cut"))?,
                        lines,
                    ));
                    redraw = true;
                }
                // A relay older than receipts refuses the question about them as an
                // unknown operation: Send stays off, and that is no news to show.
                ERR if n == 0
                    && features_asked.is_some()
                    && !features_known
                    && p == b"operation denied for attachment" =>
                {
                    composer.legacy();
                    features_known = true;
                    if std::mem::take(&mut send_when_known) {
                        draft_note = Some(refusal_short(
                            "this terminal's host cannot confirm submissions",
                        ));
                        redraw = true;
                    }
                }
                ERR => {
                    // The core decides: an error from the relay (sequence 0) is a
                    // notice; one from the owner ends this view with its reason.
                    replica
                        .frame(attachment, ERR, n, &p)
                        .map_err(|e| refused(&e))?;
                    notice = clean(&p);
                    page = None;
                    old = Some(Default::default());
                    redraw = true
                }
                END => {
                    replica
                        .frame(attachment, END, n, &[])
                        .map_err(|e| refused(&e))?;
                    ended = true;
                    if std::mem::take(&mut send_when_known) {
                        draft_note = Some("not sent; Enter again");
                    }
                    page = None;
                    old = Some(Default::default());
                    ctl = false;
                    let sending = composer.shown() == &submit::Shown::Sending;
                    composer.lost("the terminal ended before its receipt");
                    if sending {
                        last_outcome = Some(composer.shown().clone());
                        draft_note = None;
                    }
                    notice = if sending {
                        "Terminal stream ended; your send may have been sent | Ctrl-] d detach"
                    } else if write_failed {
                        "Terminal stream ended; last delivery unconfirmed | Ctrl-] d detach"
                    } else {
                        "Terminal stream ended | Ctrl-] d detach"
                    }
                    .into();
                    redraw = true;
                    break;
                }
                FEATURES => {
                    composer.features(&p);
                    features_known = true;
                    // Within the limit only: past it the Enter is withdrawn, and says so.
                    if std::mem::take(&mut send_when_known) {
                        if features_asked.is_some_and(|t| t.elapsed() <= FEATURES_LIMIT) {
                            send_now = true;
                        } else {
                            draft_note = Some("not sent; Enter again");
                            redraw = true;
                        }
                    }
                }
                // Only a receipt for the outstanding submission counts.
                RECEIPT => {
                    if composer.receipt(&p) {
                        // An open draft shows it in place of an older note.
                        last_outcome = Some(composer.shown().clone());
                        draft_note = None;
                        notice = status_of(&role, last_outcome.as_ref(), can_control);
                        redraw = true;
                    }
                }
                _ => return Err(bad("invalid update")),
            }
        }
        // The host said it confirms sends after Enter waited for it: send the draft now,
        // if this view still holds control on this connection.
        if std::mem::take(&mut send_now) && !lost {
            draft_note = match (draft.as_deref(), link.as_mut()) {
                (Some(d), Some(l)) if ctl && !ended && !write_failed => {
                    match submit_draft(&mut composer, l, d, &mut write_failed)? {
                        Ok(()) => {
                            draft = None;
                            last_outcome = Some(composer.shown().clone());
                            notice = status_of(&role, last_outcome.as_ref(), can_control);
                            None
                        }
                        Err(why) => Some(refusal_short(why)),
                    }
                }
                _ => Some("not sent; Enter again"),
            };
            redraw = true;
        }
        if send_when_known && features_asked.is_some_and(|t| t.elapsed() > FEATURES_LIMIT) {
            send_when_known = false;
            draft_note = Some("the host gave no receipts answer");
            redraw = true;
        }
        if !ended
            && ctl
            && !write_failed
            && heartbeat.elapsed() >= Duration::from_secs(1)
            && let Some(l) = link.as_mut()
        {
            write_failed = send(l.writer(), RENEW, 0, &[]).is_err();
            heartbeat = Instant::now();
        }
        // Each connection, once live: learn whether its host confirms sends, so Enter in a
        // draft can send at once.
        if features_asked.is_none()
            && !ended
            && !write_failed
            && matches!(phase, Phase::Live)
            && let Some(l) = link.as_mut()
        {
            features_asked = Some(Instant::now());
            write_failed = send(l.writer(), FEATURES, 0, &[]).is_err();
        }
        if write_failed && !ended && !lost {
            // The relay's read half can close before its last rows reach our reader:
            // apply what it already sent, and end only on an actual host END.
            if drain_end(&rx, number, &mut replica, attachment)? {
                ended = true;
                if std::mem::take(&mut send_when_known) {
                    draft_note = Some("not sent; Enter again");
                }
                ctl = false;
                page = None;
                old = Some(Default::default());
                // A receipt read while draining is not applied: the send stays unknown.
                let sending = composer.shown() == &submit::Shown::Sending;
                composer.lost("the terminal ended before its receipt");
                if sending {
                    last_outcome = Some(composer.shown().clone());
                    draft_note = None;
                }
                notice = if sending {
                    "Terminal stream ended; your send may have been sent | Ctrl-] d detach"
                } else {
                    "Terminal stream ended; last delivery unconfirmed | Ctrl-] d detach"
                }
                .into();
                redraw = true;
            } else {
                lost = true;
            }
        }
        if lost {
            // Never resend: keys typed while in control may or may not have arrived. The
            // warning outlives failed attempts, until this view holds control again.
            keys_unconfirmed |= ctl || write_failed;
            if std::mem::take(&mut send_when_known) {
                draft_note = Some("not sent; Enter again");
            }
            // A submission without its receipt may have been sent: say so, never resend.
            let sending = composer.shown() == &submit::Shown::Sending;
            composer.lost("the connection was lost before its receipt");
            if sending {
                last_outcome = Some(composer.shown().clone());
                draft_note = None;
            }
            let delay = match phase {
                Phase::Reattaching { delay, .. } => (delay * 2).min(LAST_RETRY),
                _ => FIRST_RETRY,
            };
            link = None;
            replica.lost(attachment, "connection lost");
            ctl = false;
            write_failed = false;
            page = None;
            phase = Phase::Waiting {
                at: Instant::now() + delay,
                delay,
            };
            notice = if let Some(why) = refusal {
                format!(
                    "Reattaching refused{}, retrying: {why} | Ctrl-] d detach",
                    if keys_unconfirmed {
                        " (last keys unconfirmed)"
                    } else {
                        ""
                    }
                )
            } else if sending {
                "Connection lost, reconnecting; your send may have been sent, not resent | Ctrl-] d detach"
                    .into()
            } else if keys_unconfirmed {
                "Connection lost, reconnecting; last keys may not have arrived | Ctrl-] d detach"
                    .into()
            } else {
                "Connection lost, reconnecting | Ctrl-] d detach".into()
            };
            old = Some(Default::default());
            redraw = true;
        }
        let desired = if ctl && !ended && page.is_none() {
            replica.grid().meta[9]
        } else {
            0
        };
        if desired != mouse_mode {
            let mut out = std::io::stdout().lock();
            out.write_all(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l")?;
            if desired > 0 {
                write!(
                    out,
                    "\x1b[?1006h\x1b[?{}h",
                    match desired {
                        1 => 1000,
                        2 => 1002,
                        _ => 1003,
                    }
                )?;
            }
            out.flush()?;
            mouse_mode = desired;
        }
        let g = geometry();
        let changed = g != geo;
        if changed {
            geo = g;
            if ctl
                && let Some(l) = link.as_mut()
                && resize(l.writer(), geo).is_err()
            {
                write_failed = true;
                continue;
            }
        }
        if redraw || changed {
            if let Some((start, _, lines)) = &page {
                let mut out = std::io::stdout().lock();
                write!(out, "\x1b[?25l\x1b[0m\x1b[2J")?;
                for (y, line) in lines
                    .iter()
                    .take(geo.1.saturating_sub(1) as usize)
                    .enumerate()
                {
                    write!(
                        out,
                        "\x1b[{};1H{}",
                        y + 1,
                        line.chars().take(geo.0 as usize).collect::<String>()
                    )?
                }
                write!(
                    out,
                    "\x1b[{};1HHistory from row {start} | [ older ] newer, R refresh, q live",
                    geo.1
                )?;
                out.flush()?
            } else {
                let status = match &draft {
                    Some(d) => draft_line(
                        d,
                        matches!(phase, Phase::Live) && !ended,
                        held_note(send_when_known, draft_note)
                            .map(String::from)
                            .or_else(|| last_outcome.as_ref().map(send_short))
                            .as_deref(),
                        geo.0,
                    ),
                    None => notice.clone(),
                };
                paint(
                    old.as_ref().unwrap_or(replica.grid()),
                    replica.grid(),
                    &status,
                    geo,
                    changed,
                )?;
            }
        }
        let mut f = [
            libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if ended { -1 } else { wake.as_raw_fd() },
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe {
            libc::poll(
                f.as_mut_ptr(),
                2,
                if keys.pending.is_empty() { 250 } else { 18 },
            )
        };
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(std::io::Error::last_os_error());
        }
        let mut bytes = [0; 4096];
        if f[1].revents != 0 {
            let mut b = [0; 128];
            let _ = wake.read(&mut b);
        }
        let n = if f[0].revents != 0 {
            let n = std::io::stdin().read(&mut bytes)?;
            if n == 0 {
                return done(link, phase);
            }
            n
        } else {
            0
        };
        let limit = geo.1.saturating_sub(1).clamp(1, 64);
        let last = (replica.grid().meta[8] as u32).saturating_sub(limit as u32);
        if let Some((start, cut, _)) = &page {
            if n > 0 {
                let (s, t) = match bytes[0] {
                    b'q' | 27 => {
                        page = None;
                        let status = match &draft {
                            Some(d) => draft_line(
                                d,
                                matches!(phase, Phase::Live) && !ended,
                                held_note(send_when_known, draft_note)
                                    .map(String::from)
                                    .or_else(|| last_outcome.as_ref().map(send_short))
                                    .as_deref(),
                                geo.0,
                            ),
                            None => notice.clone(),
                        };
                        paint(&Default::default(), replica.grid(), &status, geo, true)?;
                        continue;
                    }
                    b'[' => (start.saturating_sub(limit as u32), *cut),
                    b']' => (start.saturating_add(limit as u32).min(last), *cut),
                    b'R' => (last, u64::MAX),
                    _ => continue,
                };
                if let Some(l) = link.as_mut() {
                    write_failed = page_request(l.writer(), s, limit, t).is_err();
                }
            }
            continue;
        }
        let live = matches!(phase, Phase::Live);
        if !keys.next(&bytes[..n], rc == 0, |op, b| {
            if op == SUBMIT {
                // An attachment asked for with --observe can never send: no draft.
                if !can_control {
                    // The role is drawn only while live: after a loss or an end, the
                    // notice keeps saying so.
                    if live && !ended {
                        notice = format!("{role}  |  this view only observes; it cannot send");
                        status_changed = true;
                    }
                    return Ok(());
                }
                // A draft keeps showing the last send's outcome as its note, so a
                // receipt that arrives while typing is seen before the next send.
                if draft.is_none() {
                    draft = Some(Vec::new());
                    draft_note = None;
                    status_changed = true;
                }
                return Ok(());
            }
            // An open draft takes every key but the Ctrl-] commands; nothing typed into
            // it reaches the terminal as typed.
            if let Some(d) = draft.as_mut()
                && !matches!(op, ACQUIRE | RELEASE | PAGE)
            {
                status_changed = true;
                // Any key, a paste marker too, withdraws an Enter waiting for the host;
                // only Enter itself holds it again.
                send_when_known = false;
                match (op, b) {
                    (KEY, b"paste-start") => {
                        paste = Paste {
                            on: true,
                            after_cr: false,
                        }
                    }
                    (KEY, b"paste-end") => paste = Paste::default(),
                    (INPUT, _) => match edit_draft(d, b, &mut paste) {
                        Edit::Keep => draft_note = None,
                        Edit::Cancel => {
                            draft = None;
                            paste = Paste::default();
                            // An outcome already shown in the draft gives way to the
                            // keys; one still awaited stays. The role is drawn again only
                            // while live: after a loss or an end, the notice says so.
                            if composer.shown() != &submit::Shown::Sending {
                                last_outcome = None;
                            }
                            if live && !ended {
                                notice = status_of(&role, last_outcome.as_ref(), can_control);
                            }
                        }
                        Edit::Send => {
                            let connected = live && !write_failed && !ended;
                            draft_note = if !connected {
                                Some("offline; the draft is kept")
                            } else if !ctl {
                                Some("take control first: Ctrl-] a")
                            } else if let Some(l) = link.as_mut() {
                                match submit_draft(&mut composer, l, d, &mut write_failed)? {
                                    Ok(()) => {
                                        draft = None;
                                        last_outcome = Some(composer.shown().clone());
                                        draft_note = None;
                                        notice =
                                            status_of(&role, last_outcome.as_ref(), can_control);
                                        None
                                    }
                                    Err(why) if why.starts_with("not yet known") => {
                                        if features_asked
                                            .is_some_and(|t| t.elapsed() > FEATURES_LIMIT)
                                        {
                                            Some("the host gave no receipts answer")
                                        } else {
                                            send_when_known = true;
                                            None
                                        }
                                    }
                                    Err(why) => Some(refusal_short(why)),
                                }
                            } else {
                                Some("offline; the draft is kept")
                            };
                        }
                    },
                    _ => {}
                }
                return Ok(());
            }
            // Not connected: dropped here, never kept to send later.
            let Some(l) = link.as_mut().filter(|_| live && !write_failed) else {
                return Ok(());
            };
            if op == PAGE && !ended {
                write_failed = page_request(l.writer(), last, limit, u64::MAX).is_err();
                return Ok(());
            }
            if !ended && (ctl || op == ACQUIRE || op == RELEASE) {
                write_failed = send(l.writer(), op, 0, b).is_err();
            }
            Ok(())
        })? {
            return done(link, phase);
        }
    }
}
type Incoming = Result<(u8, u64, Vec<u8>)>;
fn refused(e: &view::Refused) -> std::io::Error {
    match e {
        view::Refused::Retired => bad("frame from a retired attachment"),
        // The reason can be the host's own text: no control characters reach the terminal.
        view::Refused::Lost(why) => bad(&format!("{}; reattach", clean(why.as_bytes()))),
    }
}
/// After our write side failed: keep applying what connection `number` already sent.
/// True on an actual end from the host; false when the connection is gone without
/// one, so the outcome is unknown.
fn drain_end(
    rx: &mpsc::Receiver<Tagged>,
    number: u64,
    replica: &mut view::Replica,
    attachment: u64,
) -> Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Ok(false);
        };
        let Ok((from, frame)) = rx.recv_timeout(remaining) else {
            return Ok(false);
        };
        if from != number {
            continue;
        }
        let Ok((kind, n, payload)) = frame else {
            return Ok(false);
        };
        match kind {
            ROWS | END | ERR => {
                replica
                    .frame(attachment, kind, n, &payload)
                    .map_err(|e| refused(&e))?;
                if kind == END {
                    return Ok(true);
                }
            }
            ACK | PAGE | FEATURES | RECEIPT => {}
            _ => return Err(bad("invalid final update")),
        }
    }
}
#[cfg(test)]
mod final_frames {
    use super::*;
    fn row(c: u8) -> Vec<u8> {
        vec![0, 0, 0, 1, 0, c, 0, 0]
    }
    fn live_at(seq: u64) -> (view::Replica, u64) {
        let mut r = view::Replica::default();
        let g = r.attach();
        let first = wire::delta([1, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row(b'A'))]);
        r.frame(g, ROWS, seq, &first).unwrap();
        (r, g)
    }
    #[test]
    fn a_reason_from_the_host_reaches_the_terminal_without_control_characters() {
        let e = refused(&view::Refused::Lost(
            "\x1b]0;owned\x07\x1b[2Jgone\u{9b}31m".into(),
        ));
        assert!(!e.to_string().chars().any(char::is_control), "{e:?}");
        assert!(e.to_string().contains("gone"), "{e}");
    }
    #[test]
    fn watch_prints_a_reason_from_the_host_without_control_characters_and_bounded() {
        let mut hostile = "\u{9b}2J\x7f\x1b]0;owned\x07gone ".to_owned();
        hostile.push_str(&"x".repeat(10_000));
        // After the first screen: the owner ends the view with this reason.
        let (mut after, g) = live_at(5);
        let _ = after.frame(g, ERR, 6, hostile.as_bytes());
        // Before any screen: the attachment is refused with it.
        let mut before = view::Replica::default();
        let g = before.attach();
        let _ = before.frame(g, ERR, 0, hostile.as_bytes());
        for (status, r) in [("last-seen", &after), ("unavailable", &before)] {
            let out = watch_json(r);
            assert!(!out.chars().any(char::is_control), "{out:?}");
            let v: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["status"], status);
            let why = v["why"].as_str().unwrap();
            assert!(
                why.contains("gone") && why.chars().count() <= 256,
                "{why:?}"
            );
        }
    }
    #[test]
    fn closed_input_keeps_final_rows_and_requires_explicit_end() {
        let (tx, rx) = mpsc::channel();
        let update = wire::delta([1, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row(b'X'))]);
        tx.send((3, Ok((ROWS, 8, update)))).unwrap();
        tx.send((3, Ok((END, 9, vec![])))).unwrap();
        drop(tx);
        let (mut r, g) = live_at(7);
        assert!(drain_end(&rx, 3, &mut r, g).unwrap());
        assert_eq!(r.grid().rows, vec![row(b'X')]);
        assert_eq!(r.status(), view::Status::Ended { seq: 9 });
        // No end at all: the connection is lost and the outcome stays unknown.
        let (_tx, rx) = mpsc::channel::<Tagged>();
        let (mut r, g) = live_at(7);
        drop(_tx);
        assert!(!drain_end(&rx, 3, &mut r, g).unwrap());
        assert!(matches!(r.status(), view::Status::Live { seq: 7 }));
        // An end that skips a sequence is a gap, not a final screen.
        let (tx, rx) = mpsc::channel();
        tx.send((3, Ok((END, 10, vec![])))).unwrap();
        let (mut r, g) = live_at(7);
        assert!(drain_end(&rx, 3, &mut r, g).is_err());
    }
    #[test]
    fn while_draining_frames_from_a_superseded_connection_are_ignored() {
        let (tx, rx) = mpsc::channel();
        let stale = wire::delta([1, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row(b'S'))]);
        tx.send((2, Ok((ROWS, 8, stale)))).unwrap();
        tx.send((2, Ok((END, 9, vec![])))).unwrap();
        tx.send((3, Ok((END, 8, vec![])))).unwrap();
        let (mut r, g) = live_at(7);
        assert!(drain_end(&rx, 3, &mut r, g).unwrap());
        assert_eq!(r.grid().rows, vec![row(b'A')]);
        assert_eq!(r.status(), view::Status::Ended { seq: 8 });
    }
    #[test]
    fn while_draining_a_refused_command_is_ignored_and_an_error_from_the_owner_is_not() {
        let (tx, rx) = mpsc::channel();
        tx.send((0, Ok((ERR, 0, b"read-only: take control first".to_vec()))))
            .unwrap();
        tx.send((0, Ok((END, 8, vec![])))).unwrap();
        let (mut r, g) = live_at(7);
        assert!(drain_end(&rx, 0, &mut r, g).unwrap());
        assert_eq!(r.status(), view::Status::Ended { seq: 8 });
        let (tx, rx) = mpsc::channel();
        tx.send((
            0,
            Ok((ERR, 8, b"cell outside supported projection limits".to_vec())),
        ))
        .unwrap();
        tx.send((0, Ok((END, 9, vec![])))).unwrap();
        let (mut r, g) = live_at(7);
        let e = drain_end(&rx, 0, &mut r, g).unwrap_err();
        assert!(e.to_string().contains("projection"), "{e}");
        assert!(matches!(r.status(), view::Status::LastSeen { seq: 7, .. }));
    }
}
#[cfg(test)]
mod relay_receipts {
    use super::*;
    fn owner(outcome: Outcome, written: u32) -> Vec<u8> {
        Receipt {
            id: 7,
            outcome,
            repeat: false,
            written,
            total: 5,
            why: String::new(),
        }
        .encode()
    }
    fn io_error() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out")
    }
    #[test]
    fn the_owners_receipt_passes_unchanged_and_everything_else_is_said_plainly() {
        // The owner's own receipt for this submission, with its sequence.
        let r = owner(Outcome::Written, 5);
        assert_eq!(receipt_from(7, 5, Ok((RECEIPT, 42, r.clone()))), (42, r));
        let outcome = |answer| Receipt::decode(&receipt_from(7, 5, answer).1).unwrap();
        // The owner refused the request before taking it (a full queue, say).
        let r = outcome(Ok((
            ERR,
            3,
            b"owner busy; nothing was done; retry".to_vec(),
        )));
        assert_eq!((r.outcome, r.written), (Outcome::Refused, 0));
        // The request never left: nothing can have been written.
        let r = outcome(Err(Rpc::NotSent(io_error())));
        assert_eq!(r.outcome, Outcome::Refused);
        // It left and its answer was lost: anything may have happened.
        let r = outcome(Err(Rpc::Lost(io_error())));
        assert_eq!(r.outcome, Outcome::Unknown);
        // An answer that is not this submission's receipt proves nothing either.
        for wrong in [
            Ok((RECEIPT, 1, owner(Outcome::Written, 5)[..10].to_vec())),
            Ok((ACK, 1, b"written".to_vec())),
            Ok((RECEIPT, 1, {
                let mut r = owner(Outcome::Written, 5);
                r[0] = 8;
                r
            })),
        ] {
            assert_eq!(outcome(wrong).outcome, Outcome::Unknown);
        }
        // Whatever the relay says carries this submission's id and length.
        let r = outcome(Err(Rpc::Lost(io_error())));
        assert_eq!((r.id, r.total), (7, 5));
    }
}
#[cfg(test)]
mod send_exit {
    use super::*;
    #[test]
    fn a_missing_receipt_is_never_called_not_written() {
        use submit::Shown::*;
        assert!(send_verdict(&Written { bytes: 3 }).is_ok());
        let said = |s| send_verdict(&s).unwrap_err().to_string();
        let lost = said(MayHaveBeenSent { why: "x".into() });
        assert!(
            lost.contains("may have been sent") && !lost.contains("not written"),
            "{lost}"
        );
        assert!(
            said(Partly {
                written: 1,
                of: 3,
                why: "x".into()
            })
            .contains("partly written")
        );
        assert!(said(Refused { why: "x".into() }).contains("nothing was written"));
    }
}
#[cfg(test)]
mod relay_status {
    use super::*;
    #[test]
    fn the_relay_fails_closed_when_it_cannot_read_the_terminal_state() {
        let ended = b"incarnation=00 pid=7 seq=4 running=false eof=true clients=1".to_vec();
        let running = b"incarnation=00 pid=7 seq=4 running=true eof=false clients=1".to_vec();
        assert!(pty_ended(Ok(ended)).unwrap());
        assert!(!pty_ended(Ok(running)).unwrap());
        // Not knowing is not "still running": an end it hid could reach a client
        // after the attachment was acknowledged, and be shown as live.
        assert!(pty_ended(Err(bad("owner busy; nothing was done; retry"))).is_err());
        // Nor is a reply that does not say: a status without `eof=` is not "running".
        assert!(pty_ended(Ok(b"incarnation=00 pid=7 seq=4".to_vec())).is_err());
        assert!(pty_ended(Ok(b"eof=maybe".to_vec())).is_err());
    }
}
#[cfg(test)]
mod watching {
    use super::*;
    fn screen(c: u8) -> Vec<u8> {
        wire::delta(
            [1, 1, 0, 0, 0, 0, 0, 0, 0, 0],
            &[(0, vec![0, 0, 0, 1, 0, c, 0, 0])],
        )
    }
    /// Runs `watch` against frames the relay side writes, and fails instead of hanging.
    fn run_replica(
        target: Target,
        timeout_ms: u64,
        relay: impl FnOnce(&mut UnixStream) + Send + 'static,
    ) -> (view::Replica, bool) {
        let (mut host, client) = UnixStream::pair().unwrap();
        thread::spawn(move || relay(&mut host));
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(watch(client, target, Duration::from_millis(timeout_ms)));
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("watch did not end")
    }
    fn run(
        target: Target,
        timeout_ms: u64,
        relay: impl FnOnce(&mut UnixStream) + Send + 'static,
    ) -> (view::Status, bool) {
        let (r, reached) = run_replica(target, timeout_ms, relay);
        (r.status(), reached)
    }
    fn hello(w: &mut UnixStream) {
        send(w, CAPS, 0, PROFILE).unwrap();
    }
    #[test]
    fn a_watch_ends_when_its_first_screen_never_comes() {
        // Nothing at all, not even the profile.
        let (s, ok) = run(Target::Now, 100, |_| thread::sleep(Duration::from_secs(2)));
        assert!(
            !ok && matches!(s, view::Status::Unavailable { .. }),
            "{s:?}"
        );
        // The profile, then silence, with and without time to wait.
        for timeout in [0, 100] {
            let (s, ok) = run(Target::Now, timeout, |w| {
                hello(w);
                thread::sleep(Duration::from_secs(2))
            });
            assert!(
                !ok && matches!(s, view::Status::Unavailable { .. }),
                "{s:?}"
            );
        }
        // The profile, then the connection closes.
        let (s, ok) = run(Target::Now, 2000, hello);
        assert!(
            !ok && matches!(s, view::Status::Unavailable { .. }),
            "{s:?}"
        );
        // A refusal instead of the profile keeps its reason.
        let (s, ok) = run(Target::Now, 2000, |w| {
            send(w, ERR, 0, b"no such running terminal").unwrap()
        });
        assert!(!ok, "{s:?}");
        assert_eq!(
            s,
            view::Status::Unavailable {
                why: "no such running terminal".into()
            }
        );
    }
    #[test]
    fn a_live_screen_is_answered_once_the_relay_has_attached() {
        // The acknowledgement comes 300 ms after the screen: an answer sooner would
        // not have waited for it. A slow machine can only make this later.
        let started = Instant::now();
        let (s, ok) = run(Target::Now, 2000, |w| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            thread::sleep(Duration::from_millis(300));
            send(w, ACK, 0, b"observer").unwrap();
            thread::sleep(Duration::from_secs(2))
        });
        assert!(ok, "{s:?}");
        assert_eq!(s, view::Status::Live { seq: 7 });
        assert!(
            started.elapsed() >= Duration::from_millis(300),
            "answered early"
        );
    }
    #[test]
    fn a_stream_that_ended_before_the_attach_is_reported_as_ended() {
        // The relay delivers an end it knows of before its acknowledgement, however
        // late; the watcher waits for that order, not for a timer.
        let ended = |w: &mut UnixStream| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            thread::sleep(Duration::from_millis(150));
            send(w, END, 7, b"PTY ended").unwrap();
            send(w, ACK, 0, b"observer").unwrap();
        };
        let (s, ok) = run(Target::Now, 2000, ended);
        assert!(ok, "{s:?}");
        assert_eq!(s, view::Status::Ended { seq: 7 });
        let (s, ok) = run(Target::Sequence(7), 2000, ended);
        assert!(ok && s == view::Status::Ended { seq: 7 }, "{s:?}");
        // A later sequence will never come.
        let (s, ok) = run(Target::Sequence(8), 2000, ended);
        assert!(!ok && s == view::Status::Ended { seq: 7 }, "{s:?}");
        // An earlier one has passed, and the screen is still reported as ended.
        let (s, ok) = run(Target::Sequence(5), 2000, ended);
        assert!(!ok && s == view::Status::Ended { seq: 7 }, "{s:?}");
    }
    #[test]
    fn a_live_stream_that_started_past_the_target_is_not_reached_at_once() {
        // Answered as soon as the acknowledgement says the screen is live, not at the
        // deadline.
        let started = Instant::now();
        let (s, ok) = run(Target::Sequence(5), 3000, |w| {
            hello(w);
            send(w, ROWS, 9, &screen(b'a')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            thread::sleep(Duration::from_secs(4))
        });
        assert!(!ok && s == view::Status::Live { seq: 9 }, "{s:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "waited for the deadline"
        );
    }
    #[test]
    fn quiet_is_reached_only_after_a_whole_quiet_period() {
        // Updates every 30 ms until well past the deadline: never quiet, unless a
        // thread stalls for the whole half second.
        let (s, ok) = run(Target::Quiet(Duration::from_millis(500)), 1200, |w| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            for seq in 8..60 {
                thread::sleep(Duration::from_millis(30));
                if send(w, ROWS, seq, &screen(b'b')).is_err() {
                    return;
                }
            }
        });
        assert!(!ok, "{s:?}");
        assert!(matches!(s, view::Status::LastSeen { .. }), "{s:?}");
        // One screen, then silence.
        let (s, ok) = run(Target::Quiet(Duration::from_millis(100)), 2000, |w| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            thread::sleep(Duration::from_secs(2))
        });
        assert!(ok && s == view::Status::Live { seq: 7 }, "{s:?}");
    }
    #[test]
    fn updates_that_arrive_before_the_acknowledgement_still_reach_their_target() {
        // The relay can pass on updates before it acknowledges the attachment.
        let racing = |w: &mut UnixStream| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            send(w, ROWS, 8, &screen(b'b')).unwrap();
            send(w, ROWS, 9, &screen(b'c')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            thread::sleep(Duration::from_secs(2))
        };
        for (u, cell) in [(7, "a"), (8, "b"), (9, "c")] {
            let (r, ok) = run_replica(Target::Sequence(u), 2000, racing);
            assert!(ok, "{u}: {:?}", r.status());
            assert_eq!(r.status(), view::Status::Live { seq: u });
            // The screen printed is the one at the target, not a later one.
            assert_eq!(view::text(r.grid()), [cell], "{u}");
        }
        let (s, ok) = run(Target::Now, 2000, racing);
        assert!(ok && matches!(s, view::Status::Live { .. }), "{s:?}");
    }
    #[test]
    fn a_stream_that_ends_while_watched_reports_the_end_at_its_own_sequence() {
        let ends = |w: &mut UnixStream| {
            hello(w);
            send(w, ROWS, 7, &screen(b'a')).unwrap();
            send(w, ACK, 0, b"observer").unwrap();
            send(w, ROWS, 8, &screen(b'b')).unwrap();
            send(w, END, 9, b"PTY ended").unwrap();
        };
        // A later attachment to the ended stream reports this end at 9 too.
        let (s, ok) = run(Target::Sequence(9), 2000, ends);
        assert!(ok && s == view::Status::Ended { seq: 9 }, "{s:?}");
        let (s, ok) = run(Target::Sequence(8), 2000, ends);
        assert!(ok && s == view::Status::Live { seq: 8 }, "{s:?}");
    }
}
fn page_request(w: &mut impl Write, start: u32, limit: u16, cut: u64) -> Result<()> {
    let mut b = cut.to_le_bytes().to_vec();
    b.extend(start.to_le_bytes());
    b.extend(limit.to_le_bytes());
    send(w, PAGE, 0, &b)
}
fn resize(w: &mut impl Write, (cols, rows): (u16, u16)) -> Result<()> {
    let mut b = cols.clamp(10, 160).to_le_bytes().to_vec();
    b.extend((rows - 1).clamp(2, 60).to_le_bytes());
    send(w, SIZE, 0, &b)
}
mod signals {
    use std::sync::atomic::{AtomicBool, Ordering};
    pub(super) static STOP: AtomicBool = AtomicBool::new(false);
    extern "C" fn note(_: i32) {
        STOP.store(true, Ordering::Relaxed);
    }
    pub(super) struct Guard(Vec<(i32, libc::sigaction)>);
    impl Guard {
        pub(super) fn install() -> std::io::Result<Self> {
            let mut saved = Self(vec![]);
            for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
                let mut a: libc::sigaction = unsafe { std::mem::zeroed() };
                a.sa_sigaction = note as *const () as usize;
                let mut old = unsafe { std::mem::zeroed() };
                if unsafe { libc::sigaction(sig, &a, &mut old) } < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                saved.0.push((sig, old));
            }
            Ok(saved)
        }
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            for (sig, old) in self.0.drain(..) {
                unsafe {
                    libc::sigaction(sig, &old, std::ptr::null_mut());
                }
            }
        }
    }
}

/// Only the owner saying the lease is no longer current ends control. A busy owner or
/// a failed connection does not: dropping the token then would leave the owner holding
/// a lease nobody can use or release.
fn lease_is_gone(error: &str) -> bool {
    error.contains("current controller lease required") || error.contains("child ended")
}
#[cfg(test)]
mod renewal {
    #[test]
    fn only_the_owners_refusal_ends_control() {
        assert!(super::lease_is_gone("current controller lease required"));
        assert!(super::lease_is_gone("child ended"));
        assert!(!super::lease_is_gone("owner busy; nothing was done; retry"));
        assert!(!super::lease_is_gone("failed to fill whole buffer"));
        assert!(!super::lease_is_gone("Connection refused (os error 61)"));
    }
}
#[cfg(test)]
mod drafts {
    use super::*;
    #[test]
    fn typing_edits_the_draft_and_enter_sends_it_except_inside_a_paste() {
        let mut d = Vec::new();
        let mut typed = Paste::default();
        assert_eq!(
            edit_draft(&mut d, "echo é".as_bytes(), &mut typed),
            Edit::Keep
        );
        // Backspace removes the whole character, both bytes of it.
        assert_eq!(edit_draft(&mut d, &[0x7f], &mut typed), Edit::Keep);
        assert_eq!(d, b"echo ");
        // Other control characters do nothing; an escape sequence typed as part of a
        // line (Delete, Alt with a key) is skipped, with what came before it kept.
        assert_eq!(edit_draft(&mut d, b"a\x01\x07", &mut typed), Edit::Keep);
        assert_eq!(
            edit_draft(&mut d, b"b\x1b[3~c\x1bOPd\x1bxe", &mut typed),
            Edit::Keep
        );
        assert_eq!(d, b"echo abcde");
        // Inside a paste: a line break stays, a CR LF is one even split across reads,
        // and Esc, Ctrl-C, DEL and Enter neither cancel, delete nor send.
        let mut paste = Paste {
            on: true,
            after_cr: false,
        };
        assert_eq!(
            edit_draft(&mut d, b"x\r\ny\x1b\x03\x7f\rz\r", &mut paste),
            Edit::Keep
        );
        assert_eq!(edit_draft(&mut d, b"\nw", &mut paste), Edit::Keep);
        assert_eq!(d, b"echo abcdex\ny\nz\nw");
        // Outside one, Enter sends.
        assert_eq!(edit_draft(&mut d, b"\r", &mut typed), Edit::Send);
        // Ctrl-U clears it; Esc alone or Ctrl-C cancels it.
        assert_eq!(edit_draft(&mut d, &[0x15], &mut typed), Edit::Keep);
        assert!(d.is_empty());
        assert_eq!(edit_draft(&mut d, &[0x1b], &mut typed), Edit::Cancel);
        assert_eq!(edit_draft(&mut d, &[0x03], &mut typed), Edit::Cancel);
    }
    #[test]
    fn the_draft_line_shows_its_note_whole_keeps_the_end_and_draws_no_control_characters() {
        let width = |s: &str| s.chars().map(columns).sum::<usize>();
        let line = draft_line(b"ab\ncd\x1b]0;x\x07", true, None, 50);
        assert!(!line.chars().any(char::is_control), "{line:?}");
        assert!(line.starts_with("Send: ab·cd·"), "{line:?}");
        assert!(line.ends_with("(Enter sends, Esc cancels)"), "{line:?}");
        // A long draft gives way to the note; both fit the status line, at 50 columns.
        let long = format!("{}END", "x".repeat(100));
        let note = "take control first: Ctrl-] a";
        let line = draft_line(long.as_bytes(), true, Some(note), 50);
        assert!(line.ends_with(&format!("END_  ({note})")), "{line:?}");
        assert_eq!(width(&line), 49, "{line:?}");
        let line = draft_line(long.as_bytes(), false, Some(note), 80);
        assert!(line.starts_with("Send (offline): "), "{line:?}");
        assert!(line.ends_with(&format!("END_  ({note})")), "{line:?}");
        assert_eq!(width(&line), 79, "{line:?}");
        // Wide text counts two columns a character.
        let wide = "界".repeat(40);
        let line = draft_line(wide.as_bytes(), true, None, 50);
        assert!(width(&line) <= 49, "{} {line:?}", width(&line));
        assert!(line.contains("界_"), "{line:?}");
        // The status line itself is cut by columns, not characters.
        assert_eq!(fit("ab界cd", 3), "ab");
        assert_eq!(fit("ab界cd", 4), "ab界");
        assert_eq!(fit("e\u{301}x", 1), "e\u{301}");
        // A note too long for the line is cut; the draft keeps its columns.
        let note = "a very long note about why this cannot be sent, longer than the line";
        let line = draft_line(b"echo visible", true, Some(note), 50);
        assert!(line.contains(&"echo visible"[12 - DRAFT_MIN..]), "{line:?}");
        assert_eq!(width(&line), 49, "{line:?}");
    }
    #[test]
    fn a_held_enter_shows_its_wait_only_while_it_is_held() {
        let waiting = "asking about receipts; sends when answered";
        assert_eq!(held_note(true, None), Some(waiting));
        assert_eq!(
            held_note(true, Some("take control first: Ctrl-] a")),
            Some(waiting)
        );
        // Withdrawn, by a key, a loss or a late answer: the wait is gone with it.
        assert_eq!(held_note(false, None), None);
        assert_eq!(
            held_note(false, Some("not sent; Enter again")),
            Some("not sent; Enter again")
        );
    }
    #[test]
    fn notes_beside_a_draft_are_short_and_say_no_more_than_the_receipt() {
        use submit::Shown::*;
        let lost = MayHaveBeenSent {
            why: "the connection was lost before its receipt".into(),
        };
        assert_eq!(send_short(&lost), "last: may have been sent");
        assert_eq!(
            send_short(&Written { bytes: 19 }),
            "last: written, 19 bytes"
        );
        assert_eq!(send_short(&Sending), "last: awaiting its receipt");
        for shown in [
            Refused { why: "x".into() },
            Busy { why: "y".into() },
            Duplicate { why: "z".into() },
        ] {
            assert!(send_short(&shown).ends_with("not written"), "{shown:?}");
        }
        // Every refusal the core can give has a short form that fits beside a draft at
        // 50 columns.
        for why in [
            "this terminal's host cannot confirm submissions",
            "a submission is still outstanding",
            "nothing to submit",
            "a submission carries at most 8,184 bytes",
            "a submission must be UTF-8 text",
            "a submission is text: no control characters but newline, return and tab; send keys separately",
        ] {
            assert!(refusal_short(why).len() <= 30, "{why}");
        }
    }
    #[test]
    fn a_send_is_described_by_its_receipt_and_never_as_more() {
        use submit::Shown::*;
        assert_eq!(send_said(&Written { bytes: 5 }), "Sent: written, 5 bytes");
        let lost = send_said(&MayHaveBeenSent {
            why: "the connection was lost before its receipt".into(),
        });
        assert!(lost.starts_with("May have been sent; not resent"), "{lost}");
        let partly = send_said(&Partly {
            written: 2,
            of: 5,
            why: "stopped".into(),
        });
        assert!(
            partly.contains("2 of 5") && partly.contains("not resent"),
            "{partly}"
        );
        for shown in [
            Refused {
                why: "x\x1b[2J".into(),
            },
            Busy {
                why: "y\x07".into(),
            },
            Duplicate {
                why: "z\u{9b}".into(),
            },
        ] {
            let said = send_said(&shown);
            assert!(said.starts_with("Not sent"), "{said}");
            assert!(!said.chars().any(char::is_control), "{said:?}");
        }
    }
}
