//! Xvfb-only closed-loop key -> changed drawable pixel. No access to a person's real display.
use std::ffi::{c_int, c_long, c_uint, c_ulong, c_void};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr, thread,
    time::{Duration, Instant},
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
type D = *mut c_void;
#[link(name = "X11")]
unsafe extern "C" {
    fn XOpenDisplay(s: *const i8) -> D;
    fn XCloseDisplay(d: D) -> c_int;
    fn XKeysymToKeycode(d: D, s: c_ulong) -> u8;
    fn XGetImage(
        d: D,
        w: c_ulong,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
        mask: c_ulong,
        format: c_int,
    ) -> D;
    fn XGetPixel(i: D, x: c_int, y: c_int) -> c_ulong;
    fn XDestroyImage(i: D) -> c_int;
    fn XSync(d: D, discard: c_int) -> c_int;
    fn XFlush(d: D) -> c_int;
}
#[link(name = "libXtst.so.6", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn XTestFakeKeyEvent(d: D, key: c_uint, press: c_int, delay: c_ulong) -> c_int;
}
fn mark(on: bool) -> io::Result<()> {
    let mut o = io::stdout().lock();
    o.write_all(if on {
        b"\x1b[42m\x1b[2J\x1b[H"
    } else {
        b"\x1b[41m\x1b[2J\x1b[H"
    })?;
    // Make the patch explicit: erasing empty cells alone depends on BCE (background-color erase).
    for row in 1..=18 {
        write!(o, "\x1b[{row};1H{:<60}", if on { "B" } else { "A" })?;
    }
    o.flush()
}
fn job(root: &Path) -> R<()> {
    if !Command::new("/usr/bin/stty")
        .args(["raw", "-echo"])
        .status()?
        .success()
    {
        return Err("not a PTY".into());
    }
    mark(false)?;
    fs::write(root.join("ready"), format!("{}", std::process::id()))?;
    if env::var_os("FRAME_FLOOD").is_some() {
        thread::spawn(|| {
            let payload =
                b"\x1b[20;1Hbuild: fixture compiler output in lower screen 0123456789abcdef"
                    .repeat(64);
            loop {
                let mut out = io::stdout().lock();
                if out.write_all(&payload).and_then(|()| out.flush()).is_err() {
                    break;
                }
                drop(out);
                thread::sleep(Duration::from_millis(3));
            }
        });
    }
    let mut v = [0];
    let mut on = false;
    loop {
        io::stdin().read_exact(&mut v)?;
        if v[0] == b'a' {
            on = !on;
            mark(on)?;
        }
    }
}
struct End {
    app: std::process::Child,
    root: PathBuf,
    mux: bool,
}
impl Drop for End {
    fn drop(&mut self) {
        let _ = self.app.kill();
        let _ = self.app.wait();
        if self.mux {
            let _ = Command::new("tmux")
                .arg("-S")
                .arg(self.root.join("mux"))
                .arg("kill-server")
                .status();
        }
    }
}
fn pix(d: D, w: c_ulong) -> R<c_ulong> {
    unsafe {
        let i = XGetImage(d, w, 230, 200, 1, 1, c_long::MAX as c_ulong, 2);
        if i.is_null() {
            return Err("XGetImage".into());
        }
        let p = XGetPixel(i, 0, 0);
        XDestroyImage(i);
        Ok(p)
    }
}
fn trial(d: D, app: &str, base: &Path, round: usize, mux: bool, flood: bool) -> R<()> {
    let root = base.join(format!("d{round}-m{}-f{}", mux as u8, flood as u8));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let mut cmd = Command::new(app);
    cmd.env("KAJO_DATA_DIR", root.join("profile"))
        .env("SHELL", env::current_exe()?)
        .env("FRAME_ROOT", &root)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if mux {
        cmd.env("FRAME_MUX", "1");
    }
    if flood {
        cmd.env("FRAME_FLOOD", "1");
    }
    let start = Instant::now();
    let h = End {
        app: cmd.spawn()?,
        root: root.clone(),
        mux,
    };
    let pid = h.app.id().to_string();
    while !root.join("ready").is_file() {
        if start.elapsed() > Duration::from_secs(10) {
            return Err("fixture PTY readiness timeout".into());
        }
        thread::sleep(Duration::from_millis(2));
    }
    let mode = if mux { "mux" } else { "direct" };
    println!(
        "startup,{mode},{flood},{round},{}",
        start.elapsed().as_micros()
    );
    let search = Command::new("xdotool")
        .args([
            "search",
            "--sync",
            "--onlyvisible",
            "--pid",
            &pid,
            "--name",
            "^Kajo",
        ])
        .output()?;
    let s = std::str::from_utf8(&search.stdout)?
        .lines()
        .next()
        .ok_or("no window")?;
    let w = s.parse()?;
    if !Command::new("xdotool")
        .args(["windowfocus", "--sync", s])
        .status()?
        .success()
    {
        return Err("focus".into());
    }
    thread::sleep(Duration::from_millis(250));
    let off = pix(d, w)?;
    let mut on = None;
    for n in 0..54 {
        let last = pix(d, w)?;
        let begin = Instant::now();
        unsafe {
            let k = XKeysymToKeycode(d, b'a' as c_ulong) as c_uint;
            XTestFakeKeyEvent(d, k, 1, 0);
            XTestFakeKeyEvent(d, k, 0, 0);
            XFlush(d);
        }
        let observed = loop {
            let p = pix(d, w)?;
            if p != last {
                break p;
            }
            if begin.elapsed() > Duration::from_secs(2) {
                return Err(format!("no drawable transition {mode} {flood} {n}").into());
            }
            thread::sleep(Duration::from_micros(250));
        };
        let delta = begin.elapsed().as_micros();
        if n % 2 == 0 {
            let target = *on.get_or_insert(observed);
            if observed != target {
                return Err("unexpected on pixel".into());
            }
        } else if observed != off {
            return Err("unexpected off pixel".into());
        }
        if n >= 4 {
            println!(
                "key_to_xpixel,{mode},{flood},{},{}",
                (round * 50) + n - 4,
                delta
            );
        }
        thread::sleep(Duration::from_millis(8 + (n % 9) as u64));
    }
    drop(h);
    Ok(())
}
fn main() -> R<()> {
    let a: Vec<_> = env::args().collect();
    if a.get(1).is_some_and(|s| s == "-i" || s == "job") {
        let r = PathBuf::from(env::var_os("FRAME_ROOT").ok_or("test directory")?);
        if a[1] == "-i" && env::var_os("FRAME_MUX").is_some() {
            return Err(Command::new("tmux")
                .arg("-S")
                .arg(r.join("mux"))
                .args(["-f", "/dev/null", "new-session", "-s", "fixture"])
                .arg(env::current_exe()?)
                .arg("job")
                .exec()
                .into());
        }
        return job(&r);
    }
    if a.len() != 3 || env::var_os("FRAME_PRIVATE_XVFB").is_none() {
        return Err(
            "Only run under a private xvfb-run: main KAJODESKTOP NEW_TRIAL_DIRECTORY".into(),
        );
    }
    let base = Path::new(&a[2]);
    fs::DirBuilder::new().mode(0o700).create(base)?;
    let d = unsafe { XOpenDisplay(ptr::null()) };
    if d.is_null() {
        return Err("no test display".into());
    }
    println!("metric,path,flood,sample,us");
    for round in 0..2 {
        for &(m, f) in if round == 0 {
            &[(false, false), (true, false), (true, true), (false, true)]
        } else {
            &[(false, true), (true, true), (true, false), (false, false)]
        } {
            trial(d, &a[1], base, round, m, f)?;
        }
    }
    unsafe {
        XSync(d, 0);
        XCloseDisplay(d);
    }
    Ok(())
}
