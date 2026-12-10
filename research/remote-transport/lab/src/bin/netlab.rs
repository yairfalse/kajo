//! A userspace UDP path for experiments: delay, a bandwidth cap with a bounded queue,
//! blackout, and a new source port on demand (what a NAT rebinding or a network switch
//! looks like to the far end). No root, no kernel shaping. One client at a time.
//!
//! netlab LISTEN UPSTREAM [delay=MS] [kbit=N] [queue_ms=N]
//! stdin: drop on|off · rebind · delay MS · kbit N · record N FILE · replay FILE · stats
use std::{
    collections::VecDeque,
    io::{BufRead, Write},
    net::{SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

struct Shape {
    delay_ms: AtomicU64,
    kbit: AtomicU64,
    queue_ms: AtomicU64,
    drop: AtomicBool,
    sent: AtomicU64,
    dropped: AtomicU64,
    bytes: AtomicU64,
}
type Out = Box<dyn Fn(&[u8]) + Send>;
type Queue = Arc<Mutex<VecDeque<(Instant, Vec<u8>)>>>;
/// Datagrams still to capture, those captured, and the file to write them to.
type Recording = Arc<Mutex<Option<(usize, Vec<Vec<u8>>, String)>>>;
/// One direction: a FIFO whose head leaves when its rate slot and delay have passed.
fn lane(shape: Arc<Shape>, out: Out) -> impl Fn(Vec<u8>) + Send + Clone {
    let q: Queue = Arc::default();
    let free = Arc::new(Mutex::new(Instant::now()));
    let (q2, s2) = (q.clone(), shape.clone());
    thread::spawn(move || {
        loop {
            let head = q2.lock().unwrap().front().map(|x| x.0);
            match head {
                Some(at) if at <= Instant::now() => {
                    let (_, p) = q2.lock().unwrap().pop_front().unwrap();
                    if !s2.drop.load(Ordering::Relaxed) {
                        s2.sent.fetch_add(1, Ordering::Relaxed);
                        s2.bytes.fetch_add(p.len() as u64, Ordering::Relaxed);
                        out(&p);
                    } else {
                        s2.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Some(at) => thread::sleep((at - Instant::now()).min(Duration::from_micros(500))),
                None => thread::sleep(Duration::from_micros(200)),
            }
        }
    });
    move |p: Vec<u8>| {
        let now = Instant::now();
        let kbit = shape.kbit.load(Ordering::Relaxed);
        let mut f = free.lock().unwrap();
        let start = (*f).max(now);
        // Tail drop once the backlog exceeds the configured queue time.
        if kbit > 0 && start - now > Duration::from_millis(shape.queue_ms.load(Ordering::Relaxed)) {
            shape.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let cost = (p.len() as u64 * 8000)
            .checked_div(kbit)
            .map_or(Duration::ZERO, Duration::from_micros);
        *f = start + cost;
        let at = *f + Duration::from_millis(shape.delay_ms.load(Ordering::Relaxed));
        q.lock().unwrap().push_back((at, p));
    }
}
fn main() -> std::io::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let num = |k: &str, d: u64| {
        a.iter()
            .find_map(|x| x.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
            .and_then(|v| v.parse().ok())
            .unwrap_or(d)
    };
    let upstream: SocketAddr = a[2].parse().expect("upstream");
    let listen = Arc::new(UdpSocket::bind(&a[1])?);
    let shape = Arc::new(Shape {
        delay_ms: num("delay", 0).into(),
        kbit: num("kbit", 0).into(),
        queue_ms: num("queue_ms", 100).into(),
        drop: false.into(),
        sent: 0.into(),
        dropped: 0.into(),
        bytes: 0.into(),
    });
    let client: Arc<Mutex<Option<SocketAddr>>> = Arc::default();
    let up: Arc<Mutex<Arc<UdpSocket>>> =
        Arc::new(Mutex::new(Arc::new(UdpSocket::bind("0.0.0.0:0")?)));
    let record: Recording = Arc::default();

    let (l2, c2) = (listen.clone(), client.clone());
    let to_client = lane(
        shape.clone(),
        Box::new(move |p| {
            if let Some(c) = *c2.lock().unwrap() {
                let _ = l2.send_to(p, c);
            }
        }),
    );
    let up2 = up.clone();
    let to_server = lane(
        shape.clone(),
        Box::new(move |p| {
            let _ = up2.lock().unwrap().send_to(p, upstream);
        }),
    );
    let from_server = move |sock: Arc<UdpSocket>, to_client: Box<dyn Fn(Vec<u8>) + Send>| {
        thread::spawn(move || {
            let mut b = [0; 65536];
            while let Ok((n, _)) = sock.recv_from(&mut b) {
                to_client(b[..n].to_vec());
            }
        });
    };
    from_server(up.lock().unwrap().clone(), Box::new(to_client.clone()));
    let rec = record.clone();
    thread::spawn(move || {
        let mut b = [0; 65536];
        while let Ok((n, from)) = listen.recv_from(&mut b) {
            *client.lock().unwrap() = Some(from);
            let mut r = rec.lock().unwrap();
            if let Some((left, got, file)) = r.as_mut() {
                got.push(b[..n].to_vec());
                *left -= 1;
                if *left == 0 {
                    let mut f = std::fs::File::create(&*file).unwrap();
                    for p in got.iter() {
                        f.write_all(&(p.len() as u32).to_le_bytes()).unwrap();
                        f.write_all(p).unwrap();
                    }
                    *r = None;
                }
            }
            drop(r);
            to_server(b[..n].to_vec());
        }
    });
    println!("ready netlab");
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let w: Vec<&str> = line.split(' ').collect();
        match w[0] {
            "drop" => shape.drop.store(w.get(1) == Some(&"on"), Ordering::Relaxed),
            "delay" => shape
                .delay_ms
                .store(w[1].parse().unwrap_or(0), Ordering::Relaxed),
            "kbit" => shape
                .kbit
                .store(w[1].parse().unwrap_or(0), Ordering::Relaxed),
            "rebind" => {
                let s = Arc::new(UdpSocket::bind("0.0.0.0:0")?);
                *up.lock().unwrap() = s.clone();
                from_server(s, Box::new(to_client.clone()));
            }
            "record" => {
                *record.lock().unwrap() =
                    Some((w[1].parse().unwrap_or(1), Vec::new(), w[2].to_string()))
            }
            "replay" => {
                // An attacker's view: resend captured datagrams from a fresh address.
                let data = std::fs::read(w[1])?;
                let s = UdpSocket::bind("0.0.0.0:0")?;
                let (mut at, mut n) = (0, 0);
                while at + 4 <= data.len() {
                    let len = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
                    s.send_to(&data[at + 4..at + 4 + len], upstream)?;
                    at += 4 + len;
                    n += 1;
                }
                println!("replayed datagrams={n}");
            }
            _ => {}
        }
        println!(
            "netlab {line} -> sent={} dropped={} bytes={}",
            shape.sent.load(Ordering::Relaxed),
            shape.dropped.load(Ordering::Relaxed),
            shape.bytes.load(Ordering::Relaxed)
        );
    }
    // Stay up after stdin closes: scripts that only need a fixed shape give no commands.
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}
