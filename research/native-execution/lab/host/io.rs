// UNIX-only research boundary. No TCP listener and no shell command from metadata.
use std::ffi::{c_ulong, c_void};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
#[repr(C)]
struct Win {
    row: u16,
    col: u16,
    x: u16,
    y: u16,
}
#[cfg(target_os = "linux")]
#[link(name = "util")]
unsafe extern "C" {}
unsafe extern "C" {
    fn openpty(m: *mut i32, s: *mut i32, name: *mut i8, t: *const c_void, w: *const Win) -> i32;
    fn setsid() -> i32;
    fn ioctl(fd: i32, req: c_ulong, ...) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn geteuid() -> u32;
    fn tcgetpgrp(fd: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}
#[cfg(target_os = "macos")]
const SETTTY: c_ulong = 0x20007461;
#[cfg(target_os = "linux")]
const SETTTY: c_ulong = 0x540e;
#[cfg(target_os = "macos")]
const SIZE: c_ulong = 0x80087467;
#[cfg(target_os = "linux")]
const SIZE: c_ulong = 0x5414;
pub fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
pub fn uid() -> u32 {
    unsafe { geteuid() }
}
pub fn peer(s: &UnixStream) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let (rc, u) = {
        unsafe extern "C" {
            fn getpeereid(fd: i32, u: *mut u32, g: *mut u32) -> i32;
        }
        let (mut u, mut g) = (0, 0);
        (unsafe { getpeereid(s.as_raw_fd(), &mut u, &mut g) }, u)
    };
    #[cfg(target_os = "linux")]
    let (rc, u) = {
        #[repr(C)]
        struct Cred {
            pid: i32,
            uid: u32,
            gid: u32,
        }
        unsafe extern "C" {
            fn getsockopt(fd: i32, level: i32, name: i32, v: *mut c_void, len: *mut u32) -> i32;
        }
        let mut c = Cred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut n = std::mem::size_of::<Cred>() as u32;
        let code =
            unsafe { getsockopt(s.as_raw_fd(), 1, 17, (&mut c as *mut Cred).cast(), &mut n) };
        (code, c.uid)
    };
    if rc < 0 || u != uid() {
        Err(bad("local peer UID mismatch"))
    } else {
        Ok(())
    }
}
pub fn validate_dir(dir: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(dir)?;
    if !dir.is_absolute() || !m.is_dir() || m.uid() != uid() || m.mode() & 0o077 != 0 {
        return Err(bad("expected absolute private directory owned by this UID"));
    }
    Ok(())
}
pub fn private_read(p: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let m = fs::symlink_metadata(p)?;
    if !m.is_file() || m.uid() != uid() || m.mode() & 0o077 != 0 || m.len() > limit as u64 {
        return Err(bad("invalid private data file"));
    }
    let mut data = Vec::new();
    File::open(p)?
        .take(limit as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(bad("file too large"));
    }
    Ok(data)
}
pub fn create(p: &Path, b: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p)?;
    f.write_all(b)?;
    f.sync_all()
}
pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut a = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut a)?;
    Ok(a)
}
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|a| format!("{a:02x}")).collect()
}
pub fn unhex<const N: usize>(s: &str) -> io::Result<[u8; N]> {
    if s.len() != 2 * N || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("bad hexadecimal identifier"));
    }
    let mut a = [0; N];
    for (i, o) in a.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| bad("hex"))?
    }
    Ok(a)
}
fn optional(dir: &Path, k: &str, limit: usize) -> io::Result<Option<String>> {
    match private_read(&dir.join(k), limit) {
        Ok(b) => Ok(Some(
            String::from_utf8(b).map_err(|_| bad("invalid UTF-8 launch setting"))?,
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
pub fn spawn(dir: &Path) -> io::Result<(Child, File)> {
    use std::os::unix::fs::DirBuilderExt;
    let work = dir.join("work");
    fs::DirBuilder::new().mode(0o700).create(&work)?;
    let profile = dir.join("profile");
    fs::DirBuilder::new().mode(0o700).create(&profile)?;
    let cwd = match optional(dir, "launch-cwd", 4096)? {
        Some(p) => {
            let p = PathBuf::from(p);
            if !p.is_absolute() || !p.is_dir() {
                return Err(bad("invalid launch-cwd"));
            }
            p.canonicalize()?
        }
        None => work,
    };
    if cwd == dir.canonicalize()? {
        return Err(bad("control directory is not a working directory"));
    }
    let mut cmd = if let Some(s) = optional(dir, "launch-counter", 20)? {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad("invalid counter seed"));
        }
        let n = s
            .parse::<u64>()
            .map_err(|_| bad("counter seed out of range"))?;
        let exe = std::env::current_exe()?.with_file_name("kajo-fixture-counter");
        let m = fs::symlink_metadata(&exe)?;
        if !m.is_file() || m.mode() & 0o022 != 0 || m.uid() != uid() {
            return Err(bad("untrusted sibling fixture binary"));
        }
        let mut c = Command::new(exe);
        c.arg(n.to_string());
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.arg("-i");
        c
    };
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", profile)
        .env("TERM", "xterm-256color")
        .env("PS1", "lab> ")
        .env("LC_ALL", "C.UTF-8")
        .current_dir(cwd);
    if dir.join("launch-counter").exists() {
        cmd.env("KAJO_FIXTURE_CHECKPOINT", dir.join("counter.checkpoint"));
    }
    let (mut m, mut s) = (-1, -1);
    let w = Win {
        row: 24,
        col: 80,
        x: 720,
        y: 432,
    };
    if unsafe { openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), &w) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let (master, slave) = unsafe { (File::from_raw_fd(m), File::from_raw_fd(s)) };
    for fd in [m, s] {
        if unsafe { fcntl(fd, 2, 1) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    cmd.stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    unsafe {
        cmd.pre_exec(|| {
            if setsid() < 0 || ioctl(0, SETTTY, 0) < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
    };
    Ok((cmd.spawn()?, master))
}
pub fn size(master: &File, c: u16, r: u16) -> io::Result<()> {
    let w = Win {
        row: r,
        col: c,
        x: c * 9,
        y: r * 18,
    };
    if unsafe { ioctl(master.as_raw_fd(), SIZE, &w) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
pub fn signal_groups(master: &File, child: &Child, sig: i32) {
    let fg = unsafe { tcgetpgrp(master.as_raw_fd()) };
    let pid = child.id() as i32;
    if fg > 1 && fg != pid {
        unsafe {
            kill(-fg, sig);
        }
    }
    if pid > 1 {
        unsafe {
            kill(-pid, sig);
        }
    }
}
