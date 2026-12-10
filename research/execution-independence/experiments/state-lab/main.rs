// Standalone experiment; build exactly as documented, not as a Kajo binary.
mod engine;
mod latency;
mod raster;
mod wire;
use engine::{MAX, Render, Term};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};
use wire::{View, delta, pack, parse, transmit};
fn us(t: Instant) -> u64 {
    t.elapsed().as_micros().try_into().unwrap()
}
fn capture(program: &str, args: &[&str]) -> Vec<u8> {
    let mut p = Command::new("/usr/bin/script")
        .args(["-q", "/dev/null", program])
        .args(args)
        .env_clear()
        .env("TERM", "xterm-256color")
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/sh")
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut bytes = Vec::new();
    p.stdout
        .take()
        .unwrap()
        .take(MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    if bytes.len() > MAX {
        let _ = p.kill();
        let _ = p.wait();
        panic!("fixture exceeded cap")
    }
    assert!(p.wait().unwrap().success());
    bytes
}
fn full(t: &Term, r: &mut Render) -> View {
    let mut v = View::default();
    v.apply(&delta(t.meta(), &r.rows(t, true))).unwrap();
    v
}
fn same(v: &View, o: &View, label: &str) {
    assert_eq!(v.meta, o.meta, "{label} metadata");
    assert_eq!(v.rows.len(), o.rows.len());
    for (i, (a, b)) in v.rows.iter().zip(&o.rows).enumerate() {
        assert!(
            a == b,
            "{label}: row {i}, lengths {} vs {}",
            a.len(),
            b.len()
        )
    }
}
#[derive(Clone)]
enum Event {
    V(Vec<u8>),
    Size(u16, u16),
}
impl Event {
    fn apply(&self, t: &mut Term) {
        match self {
            Self::V(b) => t.feed(b),
            Self::Size(c, r) => t.resize(*c, *r),
        }
    }
    fn wire(&self, seq: u32) -> Vec<u8> {
        match self {
            Self::V(b) => pack(seq, 2, b),
            Self::Size(c, r) => pack(seq, 3, &[c.to_le_bytes(), r.to_le_bytes()].concat()),
        }
    }
}
fn apply_a(t: &mut Term, f: &[u8], seq: u32) {
    let (k, p) = parse(f, seq).unwrap();
    match k {
        2 => t.feed(p),
        3 if p.len() == 4 => t.resize(
            u16::from_le_bytes(p[..2].try_into().unwrap()),
            u16::from_le_bytes(p[2..].try_into().unwrap()),
        ),
        _ => panic!("unexpected A event"),
    }
}
fn run(name: &str, bytes: &[u8], n: usize, dir: &Path) -> Vec<u64> {
    // Snap during a split UTF-8 character with hidden primary content, not at a convenient reset.
    let split = bytes.len() / 2;
    let mut prefix = bytes[..split].to_vec();
    prefix.extend_from_slice(b"\x18\x1b[?1049l\x1b[2J\x1b[HRETAIN_PRIMARY\r\n\x1b[?1049h\x1b[2J\x1b[H\x1b[?2004hpartial: \xe7");
    let mut events = vec![
        Event::V(b"\x95\x8c".to_vec()),
        Event::V(b"\x1b[?1049l".to_vec()),
        Event::Size(68, 19),
    ];
    for chunk in bytes[split..].chunks(2048) {
        events.push(Event::V(chunk.to_vec()))
    }
    events.push(Event::Size(80, 24));
    events.push(Event::V(
        "\x18\x1b[0m\r\nKajo lab: A\u{301} 界 🦀 \x1b[38;2;230;120;40mstate verified\x1b[0m\r\n"
            .as_bytes()
            .to_vec(),
    ));
    let mut host = Term::new();
    let st = Instant::now();
    host.feed(&prefix);
    let mut parser = us(st);
    let now = Instant::now();
    let snap = host.snapshot();
    let enc = us(now);
    let mut a = vec![pack(0, 1, &snap)];
    let now = Instant::now();
    let mut replica = Term::restore(parse(&a[0], 0).unwrap().1).unwrap();
    let restore = us(now);
    if n == 0 && name == "shell" {
        for budget in [None, Some(512 * 1024), Some(8 * 1024 * 1024)] {
            let mut trial = Term::restore_policy(&snap, budget).unwrap();
            events[0].apply(&mut trial);
            events[1].apply(&mut trial);
            eprintln!(
                "history sensitivity: restore budget {budget:?}, after returning to primary {} rows",
                trial.meta()[8]
            );
        }
    }
    assert!(host.paste() && replica.paste());
    assert_eq!(replica.meta()[4], 1);
    let mut ren = Render::new();
    let st = Instant::now();
    let first = delta(host.meta(), &ren.rows(&host, true));
    let bfirst = us(st);
    let mut b = vec![pack(0, 4, &first)];
    let mut observer = View::default();
    let st = Instant::now();
    observer.apply(parse(&b[0], 0).unwrap().1).unwrap();
    let mut bapply = us(st);
    let (mut adelta, mut bdelta) = (0, 0);
    let mut check = Render::new();
    let mut oracle = Term::new();
    oracle.feed(&prefix);
    let mut gold = Render::new();
    let (mut hist, mut grid, mut modes) = (0, 0, 0);
    same(&observer, &full(&replica, &mut check), "at attach");
    for (i, e) in events.iter().enumerate() {
        let seq = i as u32 + 1;
        let st = Instant::now();
        e.apply(&mut host);
        parser += us(st);
        let aa = e.wire(seq);
        let st = Instant::now();
        apply_a(&mut replica, &aa, seq);
        adelta += us(st);
        a.push(aa);
        let st = Instant::now();
        let m = host.meta();
        let bb = pack(
            seq,
            4,
            &delta(m, &ren.rows(&host, m[..2] != observer.meta[..2])),
        );
        bdelta += us(st);
        let st = Instant::now();
        observer.apply(parse(&bb, seq).unwrap().1).unwrap();
        bapply += us(st);
        b.push(bb);
        e.apply(&mut oracle);
        let expected = full(&oracle, &mut gold);
        same(&observer, &expected, "dirty-state client");
        let actual = full(&replica, &mut check);
        if actual.meta[8] != expected.meta[8] {
            hist += 1;
            if n == 0 {
                eprintln!(
                    "DIVERGED {name} event {i}: history {} vs oracle {}",
                    actual.meta[8], expected.meta[8]
                )
            }
        }
        if actual.rows != expected.rows || actual.meta[..8] != expected.meta[..8] {
            grid += 1;
            if n == 0 {
                eprintln!("DIVERGED {name} event {i}: viewport/cursor/mode metadata")
            }
        }
        if replica.paste() != oracle.paste() {
            modes += 1
        }
        if i <= 1 {
            let marker = if i == 0 { "界" } else { "RETAIN_PRIMARY" };
            let mut lines = String::new();
            for row in &observer.rows {
                wire::read_cells(row, observer.meta[0], |_, g, _, _| lines.push_str(g)).unwrap()
            }
            assert!(lines.contains(marker), "{marker}");
        }
    }
    let now = Instant::now();
    let aw = transmit(&a);
    let at = us(now);
    let now = Instant::now();
    let bw = transmit(&b);
    let bt = us(now);
    let st = Instant::now();
    raster::draw(&observer, None);
    let raster = us(st);
    if n == 0 {
        // In addition to separately timed codec and socket slices, reconstruct
        // both clients from only the bytes actually read at the socket receiver.
        let expected_a = full(&replica, &mut check);
        let a_len = a.len();
        wire::receive(&a, || {
            let mut state = None;
            move |i, frame| {
                let (kind, p) = parse(frame, i as u32).unwrap();
                if i == 0 {
                    assert_eq!(kind, 1);
                    state = Some(Term::restore(p).unwrap())
                } else {
                    apply_a(state.as_mut().unwrap(), frame, i as u32)
                }
                if i + 1 == a_len {
                    same(
                        &full(state.as_ref().unwrap(), &mut Render::new()),
                        &expected_a,
                        "received A replica",
                    )
                }
            }
        });
        let expected_b = observer.clone();
        let b_len = b.len();
        wire::receive(&b, || {
            let mut view = View::default();
            move |i, frame| {
                let (kind, p) = parse(frame, i as u32).unwrap();
                assert_eq!(kind, 4);
                view.apply(p).unwrap();
                if i + 1 == b_len {
                    same(&view, &expected_b, "received B projection")
                }
            }
        });
        raster::draw(
            &observer,
            Some(dir.join(format!("{name}.png")).to_str().unwrap()),
        );
        assert!(Term::restore(&snap[..snap.len() - 1]).is_err());
        assert!(parse(&a[1], 0).is_err() && parse(&a[0], 1).is_err());
        let mut bad = a[0].clone();
        bad[0] ^= 1;
        assert!(parse(&bad, 0).is_err());
        bad[0] ^= 1;
        bad[4] ^= 1;
        assert!(parse(&bad, 0).is_err());
        bad[4] ^= 1;
        bad[17..21].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&bad, 0).is_err());
        let old = observer.clone();
        assert!(observer.apply(&first[..first.len() - 1]).is_err());
        assert_eq!(old, observer);
        let mut unseeded = Term::new();
        events[0].apply(&mut unseeded);
        assert_eq!(unseeded.meta()[4], 0);
        assert!(!unseeded.paste()); // a suffix alone cannot establish these modes
        let mut t = Term::new();
        t.feed(b"base\x1b[38;2;");
        let snap = t.snapshot();
        let mut cp = Term::restore(&snap).unwrap();
        for tail in [
            b"120;40;90mcolor".as_slice(),
            b"\x1b[\x18cancelled",
            b"\x1b]52;c;\x07",
        ] {
            t.feed(tail);
            cp.feed(tail)
        }
        same(
            &full(&t, &mut Render::new()),
            &full(&cp, &mut Render::new()),
            "split CSI and cancelled sequence",
        ); // no clipboard callback installed
    }
    vec![
        bytes.len() as u64,
        events.len() as u64,
        prefix.len() as u64
            + events
                .iter()
                .map(|e| match e {
                    Event::V(v) => v.len() as u64,
                    _ => 0,
                })
                .sum::<u64>(),
        parser,
        snap.len() as u64,
        enc,
        restore,
        adelta,
        aw as u64,
        at,
        bfirst,
        bdelta,
        bapply,
        bw as u64,
        bt,
        raster,
        hist,
        grid,
        modes,
    ]
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    if args[1] == "pty-echo" {
        latency::echo(args[2].parse().unwrap());
        return;
    }
    if args[1] == "latency" {
        latency::run(Path::new(&args[2]));
        return;
    }
    if args[1] == "memory" {
        let n: usize = args[2].parse().unwrap();
        assert!(n <= 64);
        let input = if args.len() == 4 {
            fs::read(&args[3]).unwrap()
        } else {
            Vec::new()
        };
        assert!(input.len() <= MAX);
        let mut sessions = Vec::new();
        for _ in 0..n {
            let mut t = Term::new();
            t.feed(&input);
            sessions.push(t)
        }
        std::hint::black_box(&sessions);
        println!(
            "held_terminal_count={n} feed_bytes_per_session={}",
            input.len()
        );
        return;
    }
    if args[1] == "parser" {
        let input = fs::read(&args[2]).unwrap();
        assert!(input.len() <= MAX && !input.is_empty());
        println!("index,bytes,parse_nanoseconds");
        for i in 0..101 {
            let mut term = Term::new();
            let now = Instant::now();
            for _ in 0..80 {
                term.feed(&input)
            }
            let ns = now.elapsed().as_nanos();
            std::hint::black_box(term.meta());
            println!("{i},{},{ns}", input.len() * 80)
        }
        return;
    }
    let dir = Path::new(&args[1]);
    let samples = args[2].parse::<usize>().unwrap();
    assert!((1..=1000).contains(&samples));
    fs::create_dir_all(dir).unwrap();
    let mut traces = Vec::new();
    if let Some(rawdir) = args.get(3) {
        for name in ["shell", "vim", "build"] {
            let data = fs::read(Path::new(rawdir).join(format!("{name}.vt"))).unwrap();
            assert!(!data.is_empty() && data.len() <= MAX);
            traces.push((name, data));
        }
    } else {
        for (name, p, args) in [
            (
                "shell",
                "/bin/sh",
                vec![
                    "-c",
                    "test -t 0 && test -t 1 && printf 'PTY_OK shell\\n'; i=0; while [ $i -lt 1250 ]; do printf 'line %04d %s\\n' \"$i\" 'local-shell combining é 界'; i=$((i+1)); done",
                ],
            ),
            (
                "vim",
                "/usr/bin/vim",
                vec![
                    "-Nu",
                    "NONE",
                    "-i",
                    "NONE",
                    "-n",
                    "--noplugin",
                    "-c",
                    "call setline(1, ['VIM_FIXTURE', 'Unicode 界', 'state lab'])",
                    "-c",
                    "redraw!",
                    "-c",
                    "qa!",
                ],
            ),
        ] {
            let raw = capture(p, &args);
            assert!(raw.len() > 100);
            assert!(raw.windows(if name == "shell" { 6 } else { 11 }).any(|x| x
                == if name == "shell" {
                    b"PTY_OK".as_slice()
                } else {
                    b"VIM_FIXTURE".as_slice()
                }));
            fs::write(dir.join(format!("{name}.vt")), &raw).unwrap();
            traces.push((name, raw))
        }
        // Actual compiler diagnostic generated from a disposable source. Not an existing project build.
        let temp = std::env::temp_dir().join(format!("kajo-state-compile-{}", std::process::id()));
        fs::create_dir(&temp).unwrap();
        let source = temp.join("sample.rs");
        fs::write(&source, "fn main() { let unused_fixture = 17; }").unwrap();
        let compiler = std::env::var("LAB_RUSTC").expect("absolute path to rustc");
        assert!(Path::new(&compiler).is_absolute());
        let remap = format!("--remap-path-prefix={}=/fixture", temp.display());
        let cmd = capture(
            &compiler,
            &[
                "--color=always",
                "--emit=metadata",
                &remap,
                source.to_str().unwrap(),
                "-o",
                temp.join("sample.rmeta").to_str().unwrap(),
            ],
        );
        assert!(String::from_utf8_lossy(&cmd).contains("unused_fixture"));
        fs::write(dir.join("build.vt"), &cmd).unwrap();
        traces.push(("build", cmd));
        fs::remove_dir_all(temp).unwrap();
    }
    let mut log = fs::File::create(dir.join("samples.csv")).unwrap();
    writeln!(log,"workload,index,pty_bytes,events,total_vt_bytes,host_parse_resize_us,snapshot_bytes,snapshot_2pass_us,restore_us,a_tail_apply_us,a_wire_bytes,a_socket_us,b_initial_extract_us,b_tail_extract_pack_us,b_apply_us,b_wire_bytes,b_socket_us,cpu_raster_us,a_history_mismatches,a_viewport_mismatches,a_paste_mismatches").unwrap();
    let mut divergences = 0;
    for n in 0..samples {
        for (name, raw) in &traces {
            let m = run(name, raw, n, dir);
            divergences += m[16..].iter().sum::<u64>();
            writeln!(
                log,
                "{name},{n},{}",
                m.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
            )
            .unwrap()
        }
    }
    println!(
        "Completed {samples} samples/workload. Structured projection matched independent oracle; rejected invalid frame sequence, version, incarnation, oversized length, truncated snapshot and partial row update. A oracle mismatch comparisons: {divergences}."
    );
    if divergences != 0 {
        std::process::exit(4)
    }
}
