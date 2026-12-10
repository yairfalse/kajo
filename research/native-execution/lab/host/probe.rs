// Integration driver, no real profiles or network. Arguments: host, NEW short private dir, results dir.
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
struct Lab {
    h: PathBuf,
    d: PathBuf,
    n: String,
}
impl Lab {
    fn cmd(&self, op: &str, args: &[&str]) -> Command {
        let mut c = Command::new(&self.h);
        c.arg(op).arg(&self.d);
        if op != "identify" && op != "serve" {
            c.arg(&self.n);
        }
        c.args(args);
        c
    }
    fn go(&self, op: &str, args: &[&str]) -> String {
        let o = self.cmd(op, args).output().unwrap();
        assert!(
            o.status.success(),
            "{op}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().into()
    }
    fn denied(&self, op: &str, args: &[&str], why: &str) {
        let o = self.cmd(op, args).output().unwrap();
        assert_eq!(o.status.code(), Some(2));
        assert!(
            String::from_utf8_lossy(&o.stderr).contains(why),
            "{op} {:?}",
            o.stderr
        );
    }
    fn inspect(&self) -> String {
        self.go("inspect", &[])
    }
    fn wait(&self, key: &str, pred: impl Fn(u64) -> bool) -> String {
        let start = Instant::now();
        loop {
            let s = self.inspect();
            if pred(num(&s, key)) {
                return s;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "timeout: {s}");
            thread::sleep(Duration::from_millis(15))
        }
    }
    fn attach(&self, mode: &str, num: &str, out: &Path) -> Child {
        self.cmd("attach", &[mode, num, out.to_str().unwrap()])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }
}
fn num(s: &str, key: &str) -> u64 {
    s.split_whitespace()
        .find_map(|a| a.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("{key}: {s}"))
        .parse()
        .unwrap()
}
fn finished(c: Child) -> String {
    let o = c.wait_with_output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap().trim().into()
}
struct Owned(Child);
impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn main() {
    let a: Vec<_> = std::env::args_os().collect();
    let mut l = Lab {
        h: a[1].clone().into(),
        d: a[2].clone().into(),
        n: String::new(),
    };
    let out = PathBuf::from(&a[3]);
    fs::DirBuilder::new().mode(0o700).create(&l.d).unwrap();
    let mut owner = Owned(l.cmd("serve", &[]).stdout(Stdio::piped()).spawn().unwrap());
    let mut ready = String::new();
    BufReader::new(owner.0.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert!(ready.starts_with("ready "));
    l.n = l
        .go("identify", &[])
        .split_whitespace()
        .nth(1)
        .unwrap()
        .into();
    let initial = l.inspect();
    let pid = num(&initial, "pid");
    println!("ready: {initial}");
    l.go("input",&["stty -echo; PS1=''; printf '\\033[2J\\033[HDETACHED:'; sleep 0.15; printf 'WORK-DONE\\n'\n"]);
    thread::sleep(Duration::from_millis(350));
    assert!(num(&l.inspect(), "seq") > num(&initial, "seq"));
    assert_eq!(num(&l.inspect(), "clients"), 0);
    let id = l.n.clone();
    for (op, args, why) in [
        ("observer-input", vec!["must-not-send"], "lease required"),
        ("observer-resize", vec!["11", "3"], "lease required"),
        ("observer-stop", vec![], "owner capability required"),
        ("observer-interrupt", vec![], "lease required"),
    ] {
        l.denied(op, &args, why)
    }
    l.n = "00".repeat(16);
    l.denied("inspect", &[], "stale execution");
    l.n = id;
    let mut holder = l
        .cmd("hold-control", &["250"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut stdout = BufReader::new(holder.stdout.take().unwrap());
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "acquired");
    l.denied("input", &["NOT_DELIVERED"], "controller busy");
    l.denied("resize", &["11", "3"], "controller busy");
    assert!(holder.wait().unwrap().success());
    l.go("probe-expiry", &[]);
    println!(
        "PASS zero-attached progress, observer denials, stale incarnation, simultaneous second controller rejected, expired lease rejected"
    );
    let freeze = l.inspect();
    let fence = num(&freeze, "seq");
    let ap = l.d.join("live-a.bin");
    let bp = l.d.join("live-b.bin");
    let aa = l.attach("A", "3", &ap);
    let bb = l.attach("B", "3", &bp);
    l.wait("clients", |n| n == 2);
    let p = l.d.join("middle.bin");
    l.go("attach", &["B", "1", p.to_str().unwrap()]);
    l.go("resize", &["71", "20"]);
    l.go("resize", &["72", "20"]);
    let ra = finished(aa);
    let rb = finished(bb);
    assert_eq!(num(&ra, "first"), fence);
    assert_eq!(num(&rb, "first"), fence);
    assert_eq!(num(&ra, "last"), fence + 2);
    assert_eq!(num(&rb, "last"), fence + 2);
    assert_eq!(fs::read(&ap).unwrap(), fs::read(&bp).unwrap());
    println!(
        "live A: {ra}\nlive B: {rb}\nPASS same-fence simultaneous snapshots, two ordered resizes; new B full attach did not steal pending changes; final projections match"
    );
    // One slow foreground command makes attachment happen while an actual PTY producer is still running.
    l.go(
        "input",
        &["printf 'PRODUCER_BEGIN\\n'; sleep .5; printf 'PRODUCER_END\\n'\n"],
    );
    thread::sleep(Duration::from_millis(100));
    let path = l.d.join("crossing.bin");
    let child = l.attach("A", "2", &path);
    l.wait("clients", |n| n == 1);
    let crossed = finished(child);
    println!("live producer cut: {crossed}");
    let f = l.d.join("scratch.bin");
    let mut csv = fs::File::create(out.join("attach.csv")).unwrap();
    writeln!(
        csv,
        "mode,sample,first_seq,wire_bytes,initial_state_us,total_us,caller_wall_us"
    )
    .unwrap();
    for i in 0..101 {
        for mode in if i % 2 == 0 { ["A", "B"] } else { ["B", "A"] } {
            let t = Instant::now();
            let s = l.go("attach", &[mode, "1", f.to_str().unwrap()]);
            let wall = t.elapsed().as_micros();
            writeln!(
                csv,
                "{mode},{i},{},{},{},{},{wall}",
                num(&s, "first"),
                num(&s, "wire_bytes"),
                num(&s, "initial_state_us"),
                num(&s, "total_us")
            )
            .unwrap();
            fs::remove_file(&f).unwrap()
        }
    }
    let mut victims = l.attach("B", "512", &f);
    l.wait("clients", |n| n > 0);
    victims.kill().unwrap();
    victims.wait().unwrap();
    l.wait("clients", |n| n == 0);
    assert_eq!(num(&l.inspect(), "pid"), pid);
    println!("PASS killed observer, same direct PTY child, no residual subscriber");
    l.go("input",&["stty raw -echo min 0 time 3; printf '\\033[5n'; reply=$(dd bs=1 count=4 2>/dev/null | od -An -tx1 | tr -d ' \\n'); stty sane -echo; printf '\\nPTY_RESPONSE_%s\\n' \"$reply\"\n"]);
    thread::sleep(Duration::from_millis(700));
    let early = l.d.join("early-history");
    l.go("history", &["1", early.to_str().unwrap()]);
    let h = fs::read(&early).unwrap();
    assert!(
        h.windows(21).any(|b| b == b"PTY_RESPONSE_1b5b306e"),
        "missing actual engine DSR reply"
    );
    println!("PASS authoritative parser answered DSR, foreground PTY read ESC [ 0 n");
    let mut stalled = l.cmd("stall", &["A", "3000"]).spawn().unwrap();
    l.wait("clients", |n| n == 1);
    let before = num(&l.inspect(), "bytes");
    l.go(
        "input",
        &["yes 1234567890 | head -c 1048576; printf '\\nFLOOD_FINISHED\\n'\n"],
    );
    l.wait("bytes", |v| v > before + 1048576);
    let s = l.wait("overruns", |v| v >= 1);
    let retained = num(&s, "retained");
    assert!(retained <= 262144);
    let late = l.d.join("bounded-history");
    let r = l
        .cmd("history", &["1", late.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(4));
    println!(
        "flood: {s}\nhistory: {}",
        String::from_utf8_lossy(&r.stdout).trim()
    );
    assert!(fs::metadata(late).unwrap().len() <= 262144);
    let _ = stalled.kill();
    let _ = stalled.wait();
    let recovered = l.go("attach", &["B", "1", f.to_str().unwrap()]);
    println!("recovery: {recovered}");
    let after = l.inspect();
    assert_eq!(num(&after, "pid"), pid);
    println!("stop: {}", l.go("stop", &[]));
    assert!(owner.0.wait().unwrap().success());
    assert_eq!(fs::read_to_string(l.d.join("ended")).unwrap(), l.n);
    assert!(!l.d.join("socket").exists());
    println!("PASS owner reaped direct child before known-end marker and removed live socket");
}
