//! Xvfb-only closed-loop key -> changed drawable pixel. No access to a person's real display.
use std::ffi::{c_int, c_long, c_uint, c_ulong, c_void};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        process::CommandExt,
    },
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
// Run in place of the interactive shell. Measure Kajo (our parent), not
// the shell, X server, or nested Wayland compositor.
fn resources(root: &Path) -> R<()> {
    let field = |path: &str, name: &str| -> R<u64> {
        Ok(fs::read_to_string(path)?
            .lines()
            .find_map(|s| s.strip_prefix(name))
            .and_then(|s| s.split_whitespace().next())
            .ok_or("missing process status field")?
            .parse()?)
    };
    let pid = field("/proc/self/status", "PPid:")?;
    let rss = || field(&format!("/proc/{pid}/status"), "VmRSS:");
    let cpu = || -> R<u64> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
        // utime and stime are fields 14 and 15, after the parenthesized comm.
        let mut fields = stat
            .rsplit_once(')')
            .ok_or("invalid stat")?
            .1
            .split_whitespace();
        let user: u64 = fields.nth(11).ok_or("missing utime")?.parse()?;
        Ok(user + fields.next().ok_or("missing stime")?.parse::<u64>()?)
    };
    thread::sleep(Duration::from_millis(1100));
    let size = Command::new("stty")
        .arg("size")
        .stdin(Stdio::inherit())
        .output()?;
    let grid = std::str::from_utf8(&size.stdout)?.trim().replace(' ', "x");
    if !size.status.success() || grid.is_empty() {
        return Err("missing grid size".into());
    }
    let start = Instant::now();
    let before = cpu()?;
    thread::sleep(Duration::from_secs(2));
    let ticks = cpu()?.checked_sub(before).ok_or("CPU clock reversed")?;
    let idle = start.elapsed().as_micros();
    let initial = rss()?;
    let block = b"0123456789abcdefghijklmnopqrstuvwxyz ABCDEFGHIJKLMNOPQRSTUVWXYZ\r\n".repeat(512);
    let mut out = io::stdout().lock();
    let start = Instant::now();
    for _ in 0..32 {
        out.write_all(&block)?;
    }
    out.flush()?;
    unsafe extern "C" {
        fn tcdrain(fd: c_int) -> c_int;
    }
    // SAFETY: fd 1 is the PTY verified by stty above.
    if unsafe { tcdrain(1) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let drain = start.elapsed().as_micros();
    thread::sleep(Duration::from_millis(500));
    fs::write(
        root.join("usage.tmp"),
        format!("{grid},{ticks},{idle},{initial},{drain},{}", rss()?),
    )?;
    fs::rename(root.join("usage.tmp"), root.join("usage"))?;
    Ok(())
}
/// The second tab's shell: paint at once, then say which engine draws it.
fn tab(root: &Path) -> R<()> {
    mark(true)?;
    fs::write(root.join("tab-ready"), "")?;
    print!("\x1b[>q\x1b[c");
    io::stdout().flush()?;
    // Every engine answers the second question, so its end is the end of both.
    let mut answer = vec![];
    while answer.last() != Some(&b'c') {
        let mut byte = [0];
        io::stdin().read_exact(&mut byte)?;
        answer.push(byte[0]);
    }
    fs::write(root.join("engine.tmp"), answer.escape_ascii().to_string())?;
    fs::rename(root.join("engine.tmp"), root.join("engine"))?;
    let (mut byte, mut on) = ([0], true);
    loop {
        io::stdin().read_exact(&mut byte)?;
        if byte[0] == b'a' {
            on = !on;
            mark(on)?;
        }
    }
}
fn job(root: &Path) -> R<()> {
    if !Command::new("/usr/bin/stty")
        .args(["raw", "-echo"])
        .status()?
        .success()
    {
        return Err("not a PTY".into());
    }
    if env::var_os("KPT_TABS_ONLY").is_some() && root.join("ready").exists() {
        return tab(root);
    }
    let ime = root.join("test-ime").exists();
    if ime {
        std::io::stdout().write_all(b"\x1b[?1h")?;
    }
    mark(false)?;
    fs::write(root.join("ready"), format!("{}", std::process::id()))?;
    if env::var_os("KPT_RESOURCE_ONLY").is_some() {
        resources(root)?;
    }
    if ime {
        let mut proof = [0; 5];
        std::io::stdin().read_exact(&mut proof)?;
        fs::write(root.join("observed-input"), proof)?;
    }
    if env::var_os("FRAME_FLOOD").is_some() || root.join("flood").is_file() {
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
        if let Ok(id) = fs::read_to_string(self.root.join("handle")) {
            if let Some(bin) = env::var_os("KPT_BINARY") {
                let _ = Command::new(bin)
                    .env("KAJO_HOST_HOME", self.root.join("host"))
                    .args(["stop", id.trim()])
                    .status();
            }
        }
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
fn trial(d: D, app: &str, base: &Path, round: usize, kind: u8, flood: bool) -> R<()> {
    let mux = kind == 1;
    let root = base.join(format!("d{round}-m{kind}-f{}", flood as u8));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let ime = kind == 2 && env::var_os("KPT_INPUT_ONLY").is_some();
    if ime {
        fs::write(root.join("test-ime"), b"synthetic")?;
    }
    // Keep the owner outside the window's process tree; stop only this trial's owner.
    let mut legacy = None;
    if kind == 3 {
        let bin = env::var("KPT_RESEARCH_HOST")?;
        let dir = root.join("owner");
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("launch-cwd"))?
            .write_all(root.as_os_str().as_encoded_bytes())?;
        let child = Command::new(&bin)
            .arg("serve")
            .arg(&dir)
            .stdout(Stdio::null())
            .spawn()?;
        struct Guard(std::process::Child, String, PathBuf, Option<String>);
        impl Drop for Guard {
            fn drop(&mut self) {
                if let Some(id) = &self.3 {
                    let _ = Command::new(&self.1)
                        .arg("stop")
                        .arg(&self.2)
                        .arg(id)
                        .stdout(Stdio::null())
                        .status();
                }
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut guard = Guard(child, bin.clone(), dir.clone(), None);
        let id = (0..100)
            .find_map(|_| {
                let o = Command::new(&bin).arg("identify").arg(&dir).output().ok()?;
                if o.status.success() {
                    String::from_utf8(o.stdout)
                        .ok()?
                        .split_whitespace()
                        .nth(1)
                        .map(str::to_owned)
                } else {
                    thread::sleep(Duration::from_millis(10));
                    None
                }
            })
            .ok_or("research owner startup")?;
        guard.3 = Some(id.clone());
        fs::write(root.join("research-inc"), &id)?;
        fs::write(root.join("frame-job"), b"synthetic")?;
        if flood {
            fs::write(root.join("flood"), b"synthetic")?;
        }
        let exe = env::current_exe()?;
        let path = exe.to_str().ok_or("fixture path")?;
        if !path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
        {
            return Err("unsafe fixture path".into());
        }
        if !Command::new(&bin)
            .arg("input")
            .arg(&dir)
            .arg(&id)
            .arg(format!("exec {path} job\n"))
            .stdout(Stdio::null())
            .status()?
            .success()
        {
            return Err("research input refused".into());
        }
        legacy = Some(guard);
    }
    let cage = env::var_os("KPT_TEST_CAGE");
    let mut cmd = if let Some(ref binary) = cage {
        let mut c = Command::new(binary);
        c.arg("--")
            .arg(app)
            .env("GDK_BACKEND", "wayland")
            .env("WLR_BACKENDS", "x11")
            .env("WLR_RENDERER", "pixman");
        c
    } else {
        private(app)
    };
    cmd.env("KAJO_DATA_DIR", root.join("profile"))
        .env("SHELL", env::current_exe()?)
        .env("FRAME_ROOT", &root)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if kind == 2 {
        cmd.env("FRAME_HOSTED", "1")
            .env("KAJO_HOST_HOME", root.join("host"));
        fs::write(root.join("frame-job"), b"synthetic")?;
        if flood {
            fs::write(root.join("flood"), b"synthetic")?;
        }
    }
    if mux {
        cmd.env("FRAME_MUX", "1");
    }
    if kind == 3 {
        cmd.env("FRAME_SNAPSHOT", "1");
    }
    if ime {
        cmd.env("GTK_IM_MODULE", "gtk-im-context-simple");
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
    if env::var_os("KPT_RESOURCE_ONLY").is_some() {
        while !root.join("usage").is_file() {
            if start.elapsed() > Duration::from_secs(12) {
                return Err("incomplete resource sample".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        println!("{round},{}", fs::read_to_string(root.join("usage"))?);
        return Ok(());
    }
    let mode = match kind {
        1 => "mux",
        2 => "native",
        3 => "snapshot",
        _ => "direct",
    };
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
            if cage.is_some() { ".*" } else { "^Kajo" },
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
    if ime {
        if !Command::new("xdotool")
            .args([
                "key",
                "--clearmodifiers",
                "ctrl+shift+u",
                "e",
                "9",
                "Return",
                "Up",
            ])
            .status()?
            .success()
        {
            return Err("input injection".into());
        }
        let file = root.join("observed-input");
        for _ in 0..150 {
            if file.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let b = fs::read(file)?;
        if b != b"\xc3\xa9\x1bOA" {
            return Err(format!("incorrect composed input/application cursor: {b:x?}").into());
        }
        println!(
            "PASS GTK Unicode composition and host application-mode Up delivered exact bytes c3 a9 1b 4f 41"
        );
        return Ok(());
    }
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
                "{},{mode},{flood},{},{}",
                if cage.is_some() {
                    "key_to_wayland_composited_pixel"
                } else {
                    "key_to_xpixel"
                },
                (round * 50) + n - 4,
                delta
            );
        }
        thread::sleep(Duration::from_millis(8 + (n % 9) as u64));
    }
    drop(h);
    drop(legacy);
    Ok(())
}
/// Open a second tab through the command palette and time it, then its key echo.
/// The app on the private X display. Without this GTK prefers Wayland, and in a
/// Wayland session the window opens on the person's own desktop.
fn private(app: &str) -> Command {
    let mut c = Command::new(app);
    c.env("GDK_BACKEND", "x11").env_remove("WAYLAND_DISPLAY");
    c
}
fn tab_trial(d: D, app: &str, base: &Path, round: usize, name: &str, title: &str) -> R<()> {
    let root = base.join(format!("{name}{round}"));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let h = End {
        app: private(app)
            .env("KAJO_DATA_DIR", root.join("profile"))
            .env("SHELL", env::current_exe()?)
            .env("FRAME_ROOT", &root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()?,
        root: root.clone(),
        mux: false,
    };
    let wait = |file: &str| -> R<()> {
        let start = Instant::now();
        while !root.join(file).is_file() {
            if start.elapsed() > Duration::from_secs(10) {
                return Err(format!("no {file} in {name} {round}").into());
            }
            thread::sleep(Duration::from_micros(500));
        }
        Ok(())
    };
    let xdotool = |args: &[&str]| -> R<String> {
        let out = Command::new("xdotool").args(args).output()?;
        if !out.status.success() {
            return Err(format!("xdotool {args:?}").into());
        }
        Ok(String::from_utf8(out.stdout)?)
    };
    wait("ready")?;
    let pid = h.app.id().to_string();
    let found = xdotool(&[
        "search",
        "--sync",
        "--onlyvisible",
        "--pid",
        &pid,
        "--name",
        "^Kajo",
    ])?;
    let id = found.lines().next().ok_or("no window")?;
    let w: c_ulong = id.parse()?;
    xdotool(&["windowfocus", "--sync", id])?;
    thread::sleep(Duration::from_millis(400));
    xdotool(&["key", "--clearmodifiers", "ctrl+shift+k"])?;
    thread::sleep(Duration::from_millis(300));
    xdotool(&["type", "--delay", "8", title])?;
    thread::sleep(Duration::from_millis(300));
    if root.join("tab-ready").exists() {
        return Err("the tab opened before Return".into());
    }
    let press = |key: c_ulong| unsafe {
        let k = XKeysymToKeycode(d, key) as c_uint;
        XTestFakeKeyEvent(d, k, 1, 0);
        XTestFakeKeyEvent(d, k, 0, 0);
        XFlush(d);
    };
    // The palette and the first tab's red are not green. The second tab paints green at once.
    let green = |p: c_ulong| (p >> 8 & 0xff) > (p >> 16 & 0xff) + 10;
    let begin = Instant::now();
    press(0xff0d);
    let until = |colour: bool, start: Instant| -> R<Duration> {
        while green(pix(d, w)?) != colour {
            if start.elapsed() > Duration::from_secs(5) {
                return Err(format!("no picture in {name} {round}").into());
            }
            thread::sleep(Duration::from_micros(250));
        }
        Ok(start.elapsed())
    };
    let picture = until(true, begin)?;
    wait("engine")?;
    let engine = fs::read_to_string(root.join("engine"))?;
    // The app falls back to VTE wherever it was not told otherwise.
    if engine.to_lowercase().contains("ghostty") != (name == "ghostty") {
        return Err(format!("the {name} tab says it is {engine}").into());
    }
    println!("tab_first_picture,{name},{round},{}", picture.as_micros());
    thread::sleep(Duration::from_millis(400));
    for n in 0..54 {
        let start = Instant::now();
        press(b'a' as c_ulong);
        let shown = until(n % 2 == 1, start)?;
        if n >= 4 {
            println!(
                "tab_key_to_xpixel,{name},{},{}",
                round * 50 + n - 4,
                shown.as_micros()
            );
        }
        thread::sleep(Duration::from_millis(8 + n as u64 % 9));
    }
    Ok(())
}
fn main() -> R<()> {
    let a: Vec<_> = env::args().collect();
    if a.get(1).is_some_and(|s| s == "-i" || s == "job") {
        let r = env::var_os("FRAME_ROOT")
            .map(PathBuf::from)
            .unwrap_or(env::current_dir()?);
        if env::var_os("FRAME_ROOT").is_none() && !r.join("frame-job").is_file() {
            return Err("fixture path required".into());
        }
        if env::var_os("FRAME_SNAPSHOT").is_some() {
            return Err(Command::new(
                env::var_os("KPT_RESEARCH_VIEW").ok_or("missing comparison viewer")?,
            )
            .current_dir(&r)
            .exec()
            .into());
        }
        if env::var_os("FRAME_HOSTED").is_some() {
            let bin = env::var_os("KPT_BINARY").ok_or("no KPT_BINARY")?;
            let o = Command::new(&bin)
                .arg("create")
                .arg("frame")
                .arg(&r)
                .output()?;
            if !o.status.success() {
                return Err(String::from_utf8_lossy(&o.stderr).to_string().into());
            }
            let id = String::from_utf8(o.stdout)?;
            fs::write(r.join("handle"), id.trim())?;
            return Err(Command::new(bin)
                .args(["attach", id.trim(), "--control"])
                .exec()
                .into());
        }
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
    let input = env::var_os("KPT_INPUT_ONLY").is_some();
    let direct = env::var_os("KPT_DIRECT_ONLY").is_some();
    let snapshot = env::var_os("KPT_SNAPSHOT_ONLY").is_some();
    let usage = env::var_os("KPT_RESOURCE_ONLY").is_some();
    let tabs = env::var_os("KPT_TABS_ONLY").is_some();
    if [input, direct, snapshot, usage, tabs]
        .into_iter()
        .filter(|v| *v)
        .count()
        > 1
    {
        return Err("select only one of input, direct, snapshot, resource or tab trials".into());
    }
    let base = Path::new(&a[2]);
    fs::DirBuilder::new().mode(0o700).create(base)?;
    let d = unsafe { XOpenDisplay(ptr::null()) };
    if d.is_null() {
        return Err("no test display".into());
    }
    if usage {
        println!("sample,grid,idle_ticks,idle_us,idle_rss_kib,drain_us,after_rss_kib");
        for round in 0..5 {
            trial(d, &a[1], base, round, 0, false)?;
        }
        return Ok(());
    }
    if tabs {
        println!("metric,tab,sample,us");
        for round in 0..6 {
            let mut order = [("vte", "New Shell"), ("ghostty", "New Ghostty Shell")];
            if round % 2 == 1 {
                order.reverse();
            }
            for (name, title) in order {
                tab_trial(d, &a[1], base, round, name, title)?;
            }
        }
        return Ok(());
    }
    println!("metric,path,flood,sample,us");
    if input {
        return trial(d, &a[1], base, 0, 2, false);
    }
    if direct || snapshot {
        let kind = if direct { 0 } else { 3 };
        let mut failures = vec![];
        for round in 0..2 {
            for flood in [round == 1, round == 0] {
                if let Err(e) = trial(d, &a[1], base, round, kind, flood) {
                    eprintln!("failed trial {round} flood={flood}: {e}");
                    failures.push(e.to_string());
                }
            }
        }
        return if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; ").into())
        };
    }
    for round in 0..2 {
        for &(m, f) in if round == 0 {
            &[
                (0, false),
                (1, false),
                (2, false),
                (2, true),
                (1, true),
                (0, true),
            ]
        } else {
            &[
                (0, true),
                (1, true),
                (2, true),
                (2, false),
                (1, false),
                (0, false),
            ]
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
