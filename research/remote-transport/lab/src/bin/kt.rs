//! Driver for every experiment. The same commands run on every link.
//!
//! kt LINK ops TERMINAL                       application conformance transcript
//! kt LINK connect-bench N                    fresh transport + first reply
//! kt LINK attach-bench TERMINAL A|B N        full state on an established transport
//! kt LINK input-bench TERMINAL N [gap=MS] [flood=TERMINAL] [bulk=BYTES] [hist=TERMINAL]
//! kt LINK raw-bench TERMINAL N               unframed PTY echo
//! kt LINK repl                               scripted steps on stdin (see `repl`)
//! kt identity DIR                            this device's public identities
//!
//! LINK: unix:ROOT | ssh:CONFIG,ALIAS,GATEWAY,ROOT,DEVICE
//!     | quic:ADDR,HOSTID,IDDIR[,local=ADDR][,idle=MS][,ka=MS][,early]
//!     | iroh:TICKET,IDDIR[,relay=n0|URL][,relay-only][,idle=MS][,ka=MS]
//!     and any of them with a `+mux` suffix: one multiplexed stream per terminal.
use kajo_transport_lab::{
    bad,
    client::{Attach, Terminal},
    hex,
    knp::{self, Kind},
    link::{Link, UnixLink},
    mux::PerTerminal,
    ssh::SshLink,
};
use std::{
    collections::HashMap,
    io::{self, BufRead, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

type Res<T> = io::Result<T>;
type Action<A, R> = Box<dyn Fn(&A) -> Res<R> + Send + Sync>;
/// A link plus the transport-specific actions the impairment scripts need.
struct Made {
    link: Arc<dyn Link>,
    rebind: Option<Action<str, ()>>,
    early: Option<Action<[u8], bool>>,
}
fn word<'a>(parts: &[&'a str], k: &str) -> Option<&'a str> {
    parts
        .iter()
        .find_map(|p| p.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
}
fn ms(parts: &[&str], k: &str, default: u64) -> Duration {
    Duration::from_millis(
        word(parts, k)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default),
    )
}
fn make(spec: &str) -> Res<Made> {
    let (spec, muxed) = match spec.strip_suffix("+mux") {
        Some(s) => (s, true),
        None => (spec, false),
    };
    let (scheme, rest) = spec.split_once(':').ok_or_else(|| bad("link spec"))?;
    let p: Vec<&str> = rest.split(',').collect();
    let mut made = match scheme {
        "unix" => Made {
            link: Arc::new(UnixLink { root: rest.into() }),
            rebind: None,
            early: None,
        },
        "ssh" if p.len() == 5 => Made {
            link: Arc::new(SshLink::connect(p[0], p[1], &[p[2], "stdio", p[3], p[4]])?),
            rebind: None,
            early: None,
        },
        #[cfg(feature = "quic")]
        "quic" if p.len() >= 3 => {
            use kajo_transport_lab::quic::{Identity, QuicLink, Tuning};
            let me = Identity::load_or_create(std::path::Path::new(p[2]))?;
            let ka = ms(&p, "ka", 5000);
            let tuning = Tuning {
                idle: ms(&p, "idle", 30_000),
                keep_alive: (!ka.is_zero()).then_some(ka),
                early_data: p.contains(&"early"),
            };
            let local = word(&p, "local").unwrap_or("0.0.0.0:0");
            let l = Arc::new(QuicLink::new(
                local.parse().map_err(|_| bad("local address"))?,
                p[0].parse().map_err(|_| bad("host address"))?,
                p[1],
                &me,
                tuning,
            )?);
            let (a, b) = (l.clone(), l.clone());
            Made {
                link: l,
                rebind: Some(Box::new(move |addr| {
                    a.rebind(addr.parse().map_err(|_| bad("address"))?)
                })),
                early: Some(Box::new(move |d| b.try_early(d))),
            }
        }
        #[cfg(feature = "iroh")]
        "iroh" if p.len() >= 2 => {
            use kajo_transport_lab::iroh_link::{IrohLink, Reach, parse_ticket, secret};
            let ka = ms(&p, "ka", 5000);
            let reach = Reach {
                relay: word(&p, "relay").map(str::to_string),
                relay_only: p.contains(&"relay-only"),
                idle: ms(&p, "idle", 30_000),
                keep_alive: (!ka.is_zero()).then_some(ka),
            };
            let l = Arc::new(IrohLink::new(
                secret(std::path::Path::new(p[1]))?,
                parse_ticket(p[0])?,
                reach,
            )?);
            let a = l.clone();
            Made {
                link: l,
                rebind: Some(Box::new(move |_| {
                    a.network_change();
                    Ok(())
                })),
                early: None,
            }
        }
        _ => return Err(bad("unknown or unbuilt link kind")),
    };
    if muxed {
        made.link = Arc::new(PerTerminal::new(made.link));
    }
    Ok(made)
}

/// Nearest rank on a sorted slice.
fn pct(v: &[u128], p: f64) -> u128 {
    v[((p * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1]
}
fn summary(label: &str, link: &dyn Link, v: &mut [u128]) {
    if v.is_empty() {
        println!("{label} link={} n=0", link.name());
        return;
    }
    v.sort_unstable();
    println!(
        "{label} link={} n={} min_us={} p50_us={} p95_us={} p99_us={} max_us={}",
        link.name(),
        v.len(),
        v.iter().min().unwrap(),
        pct(v, 0.50),
        pct(v, 0.95),
        pct(v, 0.99),
        v.iter().max().unwrap()
    );
}
fn samples(label: &str, v: &[u128]) {
    if let Ok(dir) = std::env::var("KT_SAMPLES") {
        let body: String = v.iter().map(|x| format!("{x}\n")).collect();
        let _ = std::fs::write(format!("{dir}/{label}.csv"), body);
    }
}

/// Every application operation once, with the denials that must hold.
fn ops(link: &dyn Link, name: &str) -> Res<()> {
    let t = Terminal::discover(link, name)?;
    println!("ok identify incarnation_len={}", hex(&t.inc).len());
    let before = t.inspect()?;
    println!("ok inspect {}", public(&before));
    let mut view = t.attach(knp::B, 64)?;
    println!(
        "ok attach-b seq={} state_bytes={}",
        view.seq,
        view.first.len()
    );
    let snap = t.attach(knp::A, 1)?;
    println!(
        "ok attach-a seq={} snapshot_bytes={}",
        snap.seq,
        snap.first.len()
    );
    let denied = t
        .input([7; 32], b"x")
        .expect_err("input without a lease was accepted");
    println!("ok input-without-lease refused: {denied}");
    let lease = t.acquire(4000)?;
    println!("ok acquire lease_len={}", lease.len());
    let busy = t.acquire(4000).expect_err("second controller was admitted");
    println!("ok second-controller refused: {busy}");
    let marker = format!("kt{}", hex(&std::process::id().to_le_bytes()));
    let at = t.input(lease, format!("echo {marker}\n").as_bytes())?;
    view.set_timeout(Some(Duration::from_secs(5)));
    let mut events = 0;
    while view.seq <= at || events < 1 {
        view.event()?;
        events += 1;
    }
    println!("ok input admitted_at={at} ordered_updates={events}");
    let at = t.resize(lease, 100, 30)?;
    while view.seq < at {
        view.event()?;
    }
    println!("ok resize 100x30 seq={at}");
    t.resize(lease, 80, 24)?;
    thread::sleep(Duration::from_millis(150));
    let (receipt, raw) = t.history(1)?;
    let seen = raw.windows(marker.len()).any(|w| w == marker.as_bytes());
    println!(
        "ok history {receipt} bytes={} marker_present={seen}",
        raw.len()
    );
    if !seen && receipt.contains("partial=false") {
        return Err(bad("marker missing from complete history"));
    }
    t.release(lease)?;
    let late = t
        .input(lease, b"x")
        .expect_err("released lease was accepted");
    println!("ok released-lease refused: {late}");
    println!("ok inspect {}", public(&t.inspect()?));
    println!("pass ops link={} status=[{}]", link.name(), link.status());
    Ok(())
}
/// Inspect output without the incarnation, which the logs do not need.
fn public(s: &str) -> String {
    s.split(' ')
        .filter(|w| !w.starts_with("incarnation="))
        .collect::<Vec<_>>()
        .join(" ")
}

fn connect_bench(spec: &str, n: usize) -> Res<()> {
    let mut v = Vec::new();
    let mut name = "";
    for _ in 0..n {
        let t0 = Instant::now();
        let made = make(spec)?;
        // First useful reply: discovery of a terminal that need not exist is still a
        // full round trip through transport, gateway and authorization.
        let _ = kajo_transport_lab::client::identify(made.link.as_ref(), "t1");
        v.push(t0.elapsed().as_micros());
        name = made.link.name();
        made.link.sever();
        drop(made);
    }
    samples(&format!("connect-{name}"), &v);
    let made = make(spec)?;
    summary("connect", made.link.as_ref(), &mut v);
    Ok(())
}
fn attach_bench(link: &dyn Link, name: &str, mode: &str, n: usize) -> Res<()> {
    let t = Terminal::discover(link, name)?;
    let op = if mode == "A" { knp::A } else { knp::B };
    let (mut v, mut bytes) = (Vec::new(), 0);
    for _ in 0..n {
        let t0 = Instant::now();
        let a = t.attach(op, 1)?;
        v.push(t0.elapsed().as_micros());
        bytes = a.first.len();
    }
    samples(&format!("attach-{mode}-{}", link.name()), &v);
    summary(
        &format!("attach mode={mode} state_bytes={bytes}"),
        link,
        &mut v,
    );
    Ok(())
}

struct Lease<'a> {
    t: &'a Terminal<'a>,
    held: Option<([u8; 32], Instant)>,
}
impl Lease<'_> {
    /// Leases last at most five seconds and cannot be renewed in KNP1.
    fn get(&mut self) -> Res<[u8; 32]> {
        if let Some((k, at)) = self.held {
            if at.elapsed() < Duration::from_millis(2500) {
                return Ok(k);
            }
            let _ = self.t.release(k);
        }
        let k = self.t.acquire(5000)?;
        self.held = Some((k, Instant::now()));
        Ok(k)
    }
}
/// Background load on other streams of the same transport connection.
struct Load {
    stop: Arc<AtomicBool>,
    bytes: Arc<AtomicU64>,
    evictions: Arc<AtomicU64>,
    threads: Vec<thread::JoinHandle<()>>,
}
impl Load {
    fn start(link: &Arc<dyn Link>, args: &[&str]) -> Res<Self> {
        let mut l = Load {
            stop: Arc::default(),
            bytes: Arc::default(),
            evictions: Arc::default(),
            threads: vec![],
        };
        if let Some(name) = word(args, "flood") {
            let t = Terminal::discover(link.as_ref(), name)?;
            let k = t.acquire(2000)?;
            let secs = word(args, "floodsecs").unwrap_or("12");
            let cmd = format!(
                "perl -e 'alarm {secs}; exec @ARGV' yes kajo-flood-0123456789-0123456789-0123456789\n"
            );
            t.input(k, cmd.as_bytes())?;
            t.release(k)?;
            let (link, name, stop, bytes, ev) = (
                link.clone(),
                name.to_string(),
                l.stop.clone(),
                l.bytes.clone(),
                l.evictions.clone(),
            );
            let mode = if args.contains(&"floodmode=A") {
                knp::A
            } else {
                knp::B
            };
            l.threads.push(thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let Ok(t) = Terminal::discover(link.as_ref(), &name) else {
                        break;
                    };
                    let Ok(mut a) = t.attach(mode, 65536) else {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    };
                    bytes.fetch_add(a.first.len() as u64, Ordering::Relaxed);
                    a.set_timeout(Some(Duration::from_secs(2)));
                    while !stop.load(Ordering::Relaxed) {
                        match a.event() {
                            Ok((_, _, p)) => bytes.fetch_add(p.len() as u64, Ordering::Relaxed),
                            Err(_) => {
                                // The host evicts a viewer that falls four frames behind.
                                ev.fetch_add(1, Ordering::Relaxed);
                                break;
                            }
                        };
                    }
                }
                // The flood ends by its own alarm. A flooded lab host drops calls without
                // a reply (its event queue is full), so an interrupt cannot be relied on.
                let produced = || -> Res<String> {
                    let s = Terminal::discover(link.as_ref(), &name)?.inspect()?;
                    Ok(s.split(' ')
                        .find(|w| w.starts_with("bytes="))
                        .unwrap_or("")
                        .to_string())
                };
                let mut quiet = false;
                for _ in 0..400 {
                    let a = produced();
                    thread::sleep(Duration::from_millis(100));
                    if a.is_ok_and(|a| produced().is_ok_and(|b| a == b)) {
                        quiet = true;
                        break;
                    }
                }
                println!("flood ended_by_itself={quiet}");
            }));
        }
        if let Some(n) = word(args, "bulk").and_then(|v| v.parse::<u64>().ok()) {
            let (link, stop, bytes) = (link.clone(), l.stop.clone(), l.bytes.clone());
            // `bulkon=T` puts the transfer on terminal T's stream in one-stream mode.
            let on = word(args, "bulkon").unwrap_or("").to_string();
            l.threads.push(thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let Ok(mut s) = link.open(&on, Kind::Bulk) else {
                        break;
                    };
                    if s.tx.send(&n.to_le_bytes()).is_err() {
                        break;
                    }
                    let mut b = vec![0; 256 * 1024];
                    while !stop.load(Ordering::Relaxed) {
                        match s.read(&mut b) {
                            Ok(n @ 1..) => bytes.fetch_add(n as u64, Ordering::Relaxed),
                            _ => break,
                        };
                    }
                }
            }));
        }
        if let Some(name) = word(args, "hist") {
            let (link, name, stop, bytes) = (
                link.clone(),
                name.to_string(),
                l.stop.clone(),
                l.bytes.clone(),
            );
            l.threads.push(thread::spawn(move || {
                let Ok(t) = Terminal::discover(link.as_ref(), &name) else {
                    return;
                };
                while !stop.load(Ordering::Relaxed) {
                    match t.history(0) {
                        Ok((_, raw)) => bytes.fetch_add(raw.len() as u64, Ordering::Relaxed),
                        Err(_) => break,
                    };
                }
            }));
        }
        Ok(l)
    }
    fn finish(self, elapsed: Duration) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads {
            let _ = t.join();
        }
        let b = self.bytes.load(Ordering::Relaxed);
        println!(
            "load bytes={} mbit_s={:.1} viewer_evictions={}",
            b,
            b as f64 * 8.0 / 1e6 / elapsed.as_secs_f64(),
            self.evictions.load(Ordering::Relaxed)
        );
    }
}
/// Keystroke to visible state: send one character, time its admission reply and the
/// first ordered state update after it (the tty's echo, parsed by the host).
fn input_bench(link: &Arc<dyn Link>, name: &str, n: usize, args: &[&str]) -> Res<()> {
    let gap = ms(args, "gap", 20);
    let t = Terminal::discover(link.as_ref(), name)?;
    let mut lease = Lease { t: &t, held: None };
    let k = lease.get()?;
    // `cat` keeps the shell out of it: the echo is the line discipline's alone.
    t.input(k, b"cat >/dev/null\n")?;
    thread::sleep(Duration::from_millis(200));
    let mut view = t.attach(knp::B, 65536)?;
    view.set_timeout(Some(Duration::from_secs(10)));
    let has_load = ["flood", "bulk", "hist"]
        .iter()
        .any(|k| word(args, k).is_some());
    let load = Load::start(link, args)?;
    if has_load {
        thread::sleep(Duration::from_millis(500));
    }
    let started = Instant::now();
    let (mut ack, mut echo) = (Vec::new(), Vec::new());
    let wait = |view: &mut Attach, after: u64| -> Res<()> {
        while view.seq <= after {
            view.event()?;
        }
        Ok(())
    };
    // With a flood, stop sampling before its alarm ends it.
    let window = word(args, "flood").map(|_| {
        Duration::from_secs(
            word(args, "floodsecs")
                .and_then(|v| v.parse().ok())
                .unwrap_or(12)
                - 2,
        )
    });
    for i in 0..n {
        if window.is_some_and(|w| started.elapsed() > w) {
            break;
        }
        let k = lease.get()?;
        if i % 40 == 39 {
            let at = t.input(k, b"\n")?;
            wait(&mut view, at)?;
        }
        let t0 = Instant::now();
        let at = t.input(k, b"x")?;
        ack.push(t0.elapsed().as_micros());
        wait(&mut view, at)?;
        echo.push(t0.elapsed().as_micros());
        thread::sleep(gap);
    }
    load.finish(started.elapsed());
    if let Some((k, _)) = lease.held {
        let _ = t.input(k, &[b'\n', 4]);
        let _ = t.release(k);
    }
    let tag: String = args
        .iter()
        .filter(|a| a.contains('='))
        .map(|a| format!("-{a}"))
        .collect();
    samples(&format!("input-ack-{}{tag}", link.name()), &ack);
    samples(&format!("input-echo-{}{tag}", link.name()), &echo);
    summary("input-ack", link.as_ref(), &mut ack);
    summary("input-echo", link.as_ref(), &mut echo);
    println!("status [{}]", link.status());
    Ok(())
}
fn raw_bench(link: &dyn Link, name: &str, n: usize) -> Res<()> {
    let mut s = link.open(name, Kind::Raw)?;
    s.rx.set_timeout(Some(Duration::from_secs(5)));
    s.tx.send(b"cat >/dev/null\n")?;
    thread::sleep(Duration::from_millis(300));
    let mut b = [0; 4096];
    // Drain the prompt and the command echo.
    s.rx.set_timeout(Some(Duration::from_millis(300)));
    while s.read(&mut b).is_ok_and(|n| n > 0) {}
    s.rx.set_timeout(Some(Duration::from_secs(5)));
    let mut v = Vec::new();
    for i in 0..n {
        let t0 = Instant::now();
        s.tx.send(if i % 40 == 39 { b"\n" } else { b"x" })?;
        if s.read(&mut b)? == 0 {
            return Err(bad("raw stream ended"));
        }
        v.push(t0.elapsed().as_micros());
        thread::sleep(Duration::from_millis(20));
    }
    s.tx.send(&[b'\n', 4])?;
    samples(&format!("raw-echo-{}", link.name()), &v);
    summary("raw-echo", link, &mut v);
    Ok(())
}

/// A viewer that reattaches by itself and records what each loss cost.
struct Watch {
    stop: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    attaches: Arc<AtomicU64>,
    last_seq: Arc<AtomicU64>,
}
fn watch(link: Arc<dyn Link>, name: String, t0: Instant) -> Watch {
    let w = Watch {
        stop: Arc::default(),
        frames: Arc::default(),
        attaches: Arc::default(),
        last_seq: Arc::default(),
    };
    let (stop, frames, attaches, last) = (
        w.stop.clone(),
        w.frames.clone(),
        w.attaches.clone(),
        w.last_seq.clone(),
    );
    thread::spawn(move || {
        let mut pinned: Option<[u8; 16]> = None;
        let mut lost: Option<Instant> = None;
        while !stop.load(Ordering::Relaxed) {
            let attempt = (|| -> Res<Attach> {
                let t = Terminal::discover(link.as_ref(), &name)?;
                // Reattach only to the execution first seen, never to a replacement.
                if *pinned.get_or_insert(t.inc) != t.inc {
                    return Err(bad("different incarnation: refusing to reattach"));
                }
                t.attach(knp::B, 65536)
            })();
            let mut a = match attempt {
                Ok(a) => a,
                Err(e) => {
                    if e.to_string().contains("different incarnation") {
                        println!("{:>8} watch {name} REFUSED {e}", t0.elapsed().as_millis());
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            let n = attaches.fetch_add(1, Ordering::Relaxed) + 1;
            let gap = lost.take().map(|l| l.elapsed().as_millis());
            println!(
                "{:>8} watch {name} attached #{n} seq={} missed_seqs={} outage_ms={} status=[{}]",
                t0.elapsed().as_millis(),
                a.seq,
                a.seq.saturating_sub(last.load(Ordering::Relaxed)),
                gap.map_or("-".into(), |g| g.to_string()),
                link.status()
            );
            last.store(a.seq, Ordering::Relaxed);
            a.set_timeout(Some(Duration::from_millis(500)));
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                match a.event() {
                    Ok((_, seq, _)) => {
                        frames.fetch_add(1, Ordering::Relaxed);
                        last.store(seq, Ordering::Relaxed);
                    }
                    Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                    Err(e) => {
                        println!(
                            "{:>8} watch {name} stream lost at seq={}: {e}",
                            t0.elapsed().as_millis(),
                            last.load(Ordering::Relaxed)
                        );
                        lost = Some(Instant::now());
                        break;
                    }
                }
            }
        }
    });
    w
}
/// Scripted steps, one per line, each answered with a timestamped line:
///   id T | inspect T | watch T | stat T | say T TEXT | has T TEXT | ping T N
///   rebind ADDR | status | sever | sleep MS | early T | stop T
fn repl(made: Made) -> Res<()> {
    let link = made.link.clone();
    let t0 = Instant::now();
    let mut watches: HashMap<String, Watch> = HashMap::new();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let w: Vec<&str> = line.splitn(3, ' ').collect();
        let name = w.get(1).copied().unwrap_or("");
        let rest = w.get(2).copied().unwrap_or("");
        let at = t0.elapsed().as_millis();
        let term = || Terminal::discover(link.as_ref(), name);
        let out: Res<String> = (|| match w[0] {
            "id" => Ok(format!("incarnation_sha={}", short(&term()?.inc))),
            "inspect" => Ok(public(&term()?.inspect()?)),
            "watch" => {
                watches.insert(name.into(), watch(link.clone(), name.into(), t0));
                Ok("started".into())
            }
            "stat" => {
                let x = watches.get(name).ok_or_else(|| bad("no watch"))?;
                Ok(format!(
                    "frames={} attaches={} last_seq={}",
                    x.frames.load(Ordering::Relaxed),
                    x.attaches.load(Ordering::Relaxed),
                    x.last_seq.load(Ordering::Relaxed)
                ))
            }
            "say" => {
                let t = term()?;
                let k = t.acquire(2000)?;
                let r = t.input(k, format!("{rest}\n").as_bytes());
                let _ = t.release(k);
                Ok(format!("admitted_at={}", r?))
            }
            "has" => {
                let (receipt, raw) = term()?.history(1)?;
                let n = raw
                    .windows(rest.len())
                    .filter(|x| *x == rest.as_bytes())
                    .count();
                Ok(format!("occurrences={n} {receipt}"))
            }
            "ping" => {
                let t = term()?;
                let mut v = Vec::new();
                for _ in 0..rest.parse().unwrap_or(10) {
                    let s = Instant::now();
                    t.inspect()?;
                    v.push(s.elapsed().as_micros());
                }
                v.sort_unstable();
                Ok(format!(
                    "rtt_p50_us={} max_us={}",
                    pct(&v, 0.5),
                    v[v.len() - 1]
                ))
            }
            "rebind" => {
                made.rebind
                    .as_ref()
                    .ok_or_else(|| bad("link cannot rebind"))?(name)?;
                Ok("rebound".into())
            }
            "early" => {
                let f = made
                    .early
                    .as_ref()
                    .ok_or_else(|| bad("link has no early data"))?;
                let t = term()?;
                let mut d = knp::preamble(Kind::Op, name)?;
                d.extend(
                    knp::Req {
                        op: knp::INSPECT,
                        inc: t.inc,
                        key: [0; 32],
                        data: vec![],
                    }
                    .encode()?,
                );
                Ok(format!("early_data_accepted={}", f(&d)?))
            }
            "status" => Ok(link.status()),
            "sever" => {
                link.sever();
                Ok("severed".into())
            }
            "sleep" => {
                thread::sleep(Duration::from_millis(name.parse().unwrap_or(0)));
                Ok("slept".into())
            }
            "stop" => term()?.stop().map(|_| "stopped".into()),
            _ => Err(bad("unknown step")),
        })();
        match out {
            Ok(s) => println!("{at:>8} {line} -> {s}"),
            Err(e) => println!("{at:>8} {line} -> ERROR {e}"),
        }
        io::stdout().flush()?;
    }
    for w in watches.values() {
        w.stop.store(true, Ordering::Relaxed);
    }
    Ok(())
}
/// Enough of an incarnation to compare two answers, not enough to present one.
fn short(inc: &[u8; 16]) -> String {
    hex(&inc[..3])
}

fn run() -> Res<()> {
    let a: Vec<String> = std::env::args().collect();
    let arg = |n: usize| {
        a.get(n)
            .map(String::as_str)
            .ok_or_else(|| bad("missing argument"))
    };
    let n = |i: usize| -> Res<usize> { arg(i)?.parse().map_err(|_| bad("count")) };
    let (spec, cmd) = (arg(1)?, arg(2)?);
    if spec == "identity" {
        let _dir = std::path::Path::new(cmd);
        #[cfg(feature = "quic")]
        println!(
            "quic {}",
            kajo_transport_lab::quic::Identity::load_or_create(_dir)?.id()
        );
        #[cfg(feature = "iroh")]
        println!(
            "iroh {}",
            kajo_transport_lab::iroh_link::secret(_dir)?.public()
        );
        return Ok(());
    }
    if cmd == "connect-bench" {
        return connect_bench(spec, n(3)?);
    }
    let made = make(spec)?;
    let link = made.link.clone();
    match cmd {
        "ops" => ops(link.as_ref(), arg(3)?),
        "attach-bench" => attach_bench(link.as_ref(), arg(3)?, arg(4)?, n(5)?),
        "input-bench" => {
            let rest: Vec<&str> = a[5..].iter().map(String::as_str).collect();
            input_bench(&link, arg(3)?, n(4)?, &rest)
        }
        "raw-bench" => raw_bench(link.as_ref(), arg(3)?, n(4)?),
        "repl" => repl(made),
        _ => Err(bad("unknown command")),
    }
}
fn main() {
    if let Err(e) = run() {
        eprintln!("kt: {e}");
        std::process::exit(2)
    }
}
