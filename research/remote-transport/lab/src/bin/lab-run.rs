//! Reproduce the research measurements without FIFOs, shared PID files or shell expansion.
use kajo_transport_lab::{
    bad,
    knp::{Kind, check_name},
};
use std::{
    env,
    fs::{DirBuilder, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

fn private_output(dir: &Path, name: &str) -> io::Result<File> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(name))
}
fn new_dir(path: &str) -> io::Result<&Path> {
    let dir = Path::new(path);
    DirBuilder::new().mode(0o700).create(dir)?;
    Ok(dir)
}
struct Job(Child);
impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Job {
    fn start(bin: &Path, args: &[&str], log: &File) -> io::Result<Self> {
        Command::new(bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .spawn()
            .map(Self)
    }
    fn line(&mut self, msg: &str, pause_ms: u64) -> io::Result<()> {
        if let Some(s) = self.0.try_wait()? {
            return Err(bad(format!("fixture exited: {s}")));
        }
        writeln!(
            self.0
                .stdin
                .as_mut()
                .ok_or_else(|| bad("fixture input closed"))?,
            "{msg}"
        )?;
        sleep(Duration::from_millis(pause_ms));
        Ok(())
    }
    fn signal(&mut self, signal: &str) -> io::Result<()> {
        if self.0.try_wait()?.is_some() {
            return Err(bad("fixture exited"));
        }
        let s = Command::new("/bin/kill")
            .args([signal, &self.0.id().to_string()])
            .status()?;
        if s.success() {
            Ok(())
        } else {
            Err(bad("fixture signal failed"))
        }
    }
    fn finish(&mut self) -> io::Result<()> {
        drop(self.0.stdin.take());
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.0.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(bad(format!("fixture exited: {status}")))
                };
            }
            if Instant::now() >= until {
                return Err(bad("fixture did not finish after EOF"));
            }
            sleep(Duration::from_millis(50));
        }
    }
}
fn paths(
    bin: &Path,
    link: &str,
    listen: &str,
    upstream: &str,
    term: &str,
    dest: &str,
) -> io::Result<()> {
    check_name(term, Kind::Op)?;
    let dir = new_dir(dest)?;
    let nl_log = private_output(dir, "netlab.log")?;
    let mut log = private_output(dir, "transcript.log")?;
    let mut nl = Job::start(
        &bin.join("netlab"),
        &[listen, upstream, "delay=10"],
        &nl_log,
    )?;
    sleep(Duration::from_millis(300));
    let mut kt = Job::start(&bin.join("kt"), &[link, "repl"], &log)?;
    let marker = format!("m{}", std::process::id());
    macro_rules! k {
        ($s:expr) => {
            kt.line(&format!($s), 400)?
        };
    }
    macro_rules! path {
        ($s:expr) => {{
            writeln!(log, "[path] {}", $s)?;
            nl.line($s, 200)?;
        }};
    }
    k!("inspect {term}");
    k!("watch {term}");
    k!("say {term} KTM={marker}");
    k!("ping {term} 10");
    k!("status");
    path!("rebind");
    kt.line(&format!("ping {term} 10"), 1500)?;
    k!("stat {term}");
    k!("status");
    k!("rebind 0.0.0.0:0");
    kt.line(&format!("ping {term} 10"), 1500)?;
    k!("stat {term}");
    k!("status");
    path!("drop on");
    sleep(Duration::from_secs(3));
    path!("drop off");
    k!("ping {term} 5");
    k!("stat {term}");
    k!("status");
    k!("say {term} sleep 15; echo woke-$KTM");
    path!("drop on");
    sleep(Duration::from_secs(45));
    path!("drop off");
    sleep(Duration::from_secs(4));
    k!("stat {term}");
    k!("status");
    k!("has {term} woke-{marker}");
    k!("inspect {term}");
    kt.signal("-STOP")?;
    sleep(Duration::from_secs(45));
    kt.signal("-CONT")?;
    sleep(Duration::from_secs(5));
    k!("stat {term}");
    k!("status");
    k!("say {term} echo again-$KTM");
    k!("has {term} again-{marker}");
    k!("inspect {term}");
    k!("early {term}");
    kt.finish()
}
fn measure(bin: &str, dest: &str, link: &str, quick: bool) -> io::Result<()> {
    let dir = new_dir(dest)?;
    let mut summary = private_output(dir, "summary.txt")?;
    let (n, c) = if quick { ("40", "5") } else { ("200", "20") };
    let mut run = |args: &[&str]| -> io::Result<()> {
        writeln!(summary, "## {}", args.join(" "))?;
        let s = Command::new(bin)
            .arg(link)
            .args(args)
            .env("KT_SAMPLES", dir)
            .stdin(Stdio::null())
            .stdout(summary.try_clone()?)
            .stderr(summary.try_clone()?)
            .status()?;
        if s.success() {
            Ok(())
        } else {
            Err(bad(format!("measurement failed: {s}")))
        }
    };
    run(&["connect-bench", c])?;
    for mode in ["B", "A"] {
        run(&["attach-bench", "t1", mode, n])?;
    }
    run(&["raw-bench", "raw1", n])?;
    for extra in [
        &[][..],
        &["flood=t2"],
        &["flood=t2", "floodmode=A"],
        &["hist=t2"],
    ] {
        let mut args = vec!["input-bench", "t1", n, "gap=20"];
        args.extend_from_slice(extra);
        run(&args)?;
    }
    if !link.starts_with("unix:") {
        run(&["input-bench", "t1", n, "gap=20", "bulk=268435456"])?;
    }
    Ok(())
}
fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [op, bin, dir, link] if op == "measure" => measure(bin, dir, link, false),
        [op, bin, dir, link, q] if op == "measure" && q == "quick" => measure(bin, dir, link, true),
        [op, bin, link, listen, upstream, term, dir] if op == "paths" => {
            paths(Path::new(bin), link, listen, upstream, term, dir)
        }
        _ => Err(bad(
            "lab-run measure KT NEW_OUTPUT_DIR LINK [quick] | paths BIN_DIR LINK SHAPER_LISTEN UPSTREAM TERMINAL NEW_OUTPUT_DIR",
        )),
    }
}
