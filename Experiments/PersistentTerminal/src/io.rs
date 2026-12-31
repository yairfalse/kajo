// UNIX-only research boundary. No TCP listener and no shell command from metadata.
use std::ffi::c_ulong;
#[cfg(target_os = "linux")]
use std::ffi::c_void;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
#[repr(C)]
struct Win {
    row: u16,
    col: u16,
    x: u16,
    y: u16,
}
unsafe extern "C" {
    fn setsid() -> i32;
    fn ioctl(fd: i32, req: c_ulong, ...) -> i32;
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
/// Connects to the socket at `path` within `patience`. A process that has stopped
/// accepts nothing, and once its queue is full Linux keeps a caller waiting without
/// end; the send timeout, set before connecting, bounds that wait. macOS refuses.
pub fn connect(path: &Path, patience: Duration) -> io::Result<UnixStream> {
    let name = path.as_os_str().as_bytes();
    // SAFETY: an all-zero address is a valid one to fill in.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    // One byte stays zero, to end the name.
    if name.len() >= address.sun_path.len() || name.contains(&0) {
        return Err(bad("socket path"));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in address.sun_path.iter_mut().zip(name) {
        *to = *from as libc::c_char;
    }
    // SAFETY: a plain call; the descriptor is owned from here on.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just opened, and nothing else has it.
    let s = UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) });
    // SAFETY: flags of a descriptor this function owns.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    s.set_write_timeout(Some(patience))?;
    // SAFETY: a filled-in address of the size given, which outlives the call.
    let done = unsafe {
        libc::connect(
            fd,
            (&raw const address).cast(),
            size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if done == 0 {
        Ok(s)
    } else {
        Err(io::Error::last_os_error())
    }
}
#[test]
fn connecting_to_a_stopped_process_with_a_full_queue_ends_in_time() {
    let path = std::env::temp_dir().join(format!("kajo-full-{}", std::process::id()));
    let _ = fs::remove_file(&path);
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    // The shortest queue there is. Nobody accepts, so callers that left stay in it.
    // SAFETY: a socket this test owns.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    assert!(connect(&path, Duration::from_millis(100)).is_ok());
    let asked = std::time::Instant::now();
    let full = (0..200).find_map(|_| connect(&path, Duration::from_millis(100)).err());
    let took = asked.elapsed();
    let _ = fs::remove_file(&path);
    assert!(full.is_some(), "the queue never filled");
    assert!(took < Duration::from_secs(2), "it waited {took:?}");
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
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)?;
    let m = f.metadata()?;
    if !m.is_file() || m.uid() != uid() || m.mode() & 0o077 != 0 || m.len() > limit as u64 {
        return Err(bad("invalid private data file"));
    }
    let mut data = Vec::new();
    f.take(limit as u64 + 1).read_to_end(&mut data)?;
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
/// Install a complete private record; a failed write never publishes a prefix.
pub fn publish(dir: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    let pending = dir.join(format!("pending-{}", hex(&random::<16>()?)));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&pending)?;
    let install = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        fs::rename(&pending, dir.join(name))
    })();
    if let Err(e) = install {
        let _ = fs::remove_file(pending);
        return Err(e);
    }
    File::open(dir)?.sync_all()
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
/// These speak of the terminal or the connection from which a shell was asked for, which may
/// be gone long before it. A pane's tokens would let it answer for another tab, and other
/// terminals take commands for the pane that is named here. Only names that are known.
const ELSEWHERE: &[&str] = &[
    "KAJO_ATTENTION_TOKEN",
    "KAJO_PANE_TOKEN",
    "SSH_CLIENT",
    "SSH_CONNECTION",
    "SSH_ORIGINAL_COMMAND",
    "SSH_TTY",
    "ALACRITTY_LOG",
    "ALACRITTY_SOCKET",
    "ALACRITTY_WINDOW_ID",
    "GHOSTTY_BIN_DIR",
    "GHOSTTY_RESOURCES_DIR",
    "GHOSTTY_SHELL_FEATURES",
    "GNOME_TERMINAL_SCREEN",
    "GNOME_TERMINAL_SERVICE",
    "ITERM_PROFILE",
    "ITERM_SESSION_ID",
    "LC_TERMINAL",
    "LC_TERMINAL_VERSION",
    "TERM_SESSION_ID",
    "KITTY_LISTEN_ON",
    "KITTY_PID",
    "KITTY_PUBLIC_KEY",
    "KITTY_WINDOW_ID",
    "KONSOLE_DBUS_SERVICE",
    "KONSOLE_DBUS_SESSION",
    "KONSOLE_DBUS_WINDOW",
    "KONSOLE_VERSION",
    "TERMINATOR_DBUS_NAME",
    "TERMINATOR_DBUS_PATH",
    "TERMINATOR_UUID",
    "TILIX_ID",
    "WEZTERM_EXECUTABLE",
    "WEZTERM_PANE",
    "WEZTERM_UNIX_SOCKET",
    "STY",
    "TMUX",
    "TMUX_PANE",
    "WINDOW",
    "ZELLIJ",
    "ZELLIJ_PANE_ID",
    "ZELLIJ_SESSION_NAME",
    "TERM_PROGRAM_VERSION",
    "VTE_VERSION",
    "WINDOWID",
];

/// The shell of this terminal, with the environment of whoever asked for it, as in any other
/// tab: without it Git finds no SSH agent, and nothing can open a window.
pub fn shell(dir: &Path) -> io::Result<Command> {
    let cwd = PathBuf::from(optional(dir, "cwd", 4096)?.ok_or_else(|| bad("missing cwd"))?);
    std::env::var_os("HOME").ok_or_else(|| bad("no host home"))?;
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    if !Path::new(&shell).is_absolute() || !cwd.is_absolute() {
        return Err(bad("expected absolute shell and cwd"));
    }
    let mut cmd = Command::new(&shell);
    cmd.arg("-i")
        .env("SHELL", shell)
        .env("PWD", &cwd)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("TERM_PROGRAM", "Kajo")
        .current_dir(cwd);
    if std::env::var_os("PATH").is_none() {
        cmd.env("PATH", "/usr/bin:/bin");
    }
    for name in ELSEWHERE {
        cmd.env_remove(name);
    }
    if let Some(characters) = characters(|k| std::env::var_os(k), installed) {
        cmd.env("LC_CTYPE", characters);
    }
    Ok(cmd)
}

/// What `LC_CTYPE` a shell gets when nothing says which characters a terminal has, as in an
/// app started from the Dock or a login over SSH. Without it "ü" is two characters to a
/// shell, and it misplaces the cursor. Dates, sorting and messages stay as they are.
/// `Sources/MacTerminals.swift` has the same rule for tabs of the Mac app.
fn characters(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    installed: impl Fn(&std::ffi::CStr) -> bool,
) -> Option<&'static str> {
    // An empty one counts as none, as for the system.
    let said = |k| var(k).is_some_and(|v| !v.is_empty());
    if ["LC_ALL", "LC_CTYPE", "LANG"].into_iter().any(said) {
        return None;
    }
    // The first is of no country and on most machines, also those reached from here by an
    // `ssh` that passes it on. A name that is not installed makes programs complain.
    [c"C.UTF-8", c"en_US.UTF-8"]
        .into_iter()
        .find(|name| installed(name))
        .and_then(|name| name.to_str().ok())
}

fn installed(locale: &std::ffi::CStr) -> bool {
    let found =
        unsafe { libc::newlocale(libc::LC_CTYPE_MASK, locale.as_ptr(), std::ptr::null_mut()) };
    if found.is_null() {
        return false;
    }
    unsafe { libc::freelocale(found) };
    true
}

#[test]
fn a_shell_is_told_of_utf_8_only_when_nothing_else_says_which_characters() {
    let all = |_: &std::ffi::CStr| true;
    let given = |set: &'static [(&str, &str)]| {
        move |k: &str| {
            set.iter()
                .find(|(name, _)| *name == k)
                .map(|(_, v)| v.into())
        }
    };
    assert_eq!(characters(given(&[]), all), Some("C.UTF-8"));
    assert_eq!(characters(given(&[("LANG", "")]), all), Some("C.UTF-8"));
    for said in [
        &[("LANG", "de_DE.UTF-8")] as &'static [_],
        &[("LC_CTYPE", "C")],
        &[("LC_ALL", "C"), ("LANG", "")],
    ] {
        assert_eq!(characters(given(said), all), None, "{said:?}");
    }
    let old = |name: &std::ffi::CStr| name == c"en_US.UTF-8";
    assert_eq!(characters(given(&[]), old), Some("en_US.UTF-8"));
    assert_eq!(characters(given(&[]), |_| false), None);
    assert!(installed(c"C") && !installed(c"no_SUCH.UTF-8"));
}

/// macOS can refuse a new PTY when another program opens one at the same moment: a few
/// times in ten thousand, with a number that only its kernel uses, EREDRIVEOPEN.
fn again<T>(mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..100 {
        match open() {
            Err(e) if e.raw_os_error() == Some(-6) => std::thread::yield_now(),
            result => return result,
        }
    }
    open()
}

#[test]
fn a_new_pty_is_asked_for_again_only_when_the_kernel_says_so() {
    let mut answers = vec![Ok(7), Err(-6), Err(-6)];
    let open = || answers.pop().unwrap().map_err(io::Error::from_raw_os_error);
    assert_eq!(again(open).unwrap(), 7);
    for (code, times) in [(libc::EACCES, 1), (-6, 101)] {
        let mut asked = 0;
        let result = again(|| {
            asked += 1;
            Err::<(), _>(io::Error::from_raw_os_error(code))
        });
        let code_then = result.unwrap_err().raw_os_error();
        assert_eq!((code_then, asked), (Some(code), times));
    }
}

// openpty followed by fcntl leaves a window where an unrelated plugin
// launch can inherit the master or slave across exec and suppress EOF/HUP.
fn open_pair() -> io::Result<(File, File)> {
    let master = again(|| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/dev/ptmx")
    })?;
    let fd = master.as_raw_fd();
    // SAFETY: fd is a live PTY master, borrowed until its peer is open.
    if unsafe { libc::grantpt(fd) < 0 || libc::unlockpt(fd) < 0 } {
        return Err(io::Error::last_os_error());
    }
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    #[cfg(target_os = "linux")]
    let peer = unsafe { libc::ioctl(fd, libc::TIOCGPTPEER, flags) };
    #[cfg(target_os = "macos")]
    let peer = {
        // Darwin sys/ttycom.h: TIOCPTYGNAME = _IOC(IOC_OUT, 't', 83, 128).
        // Unlike ptsname(), the buffer isn't shared with another thread.
        const TIOCPTYGNAME: c_ulong = 0x40807453;
        let mut path = [0i8; 129];
        if unsafe { ioctl(fd, TIOCPTYGNAME, path.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        unsafe { libc::open(path.as_ptr(), flags) }
    };
    if peer < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: either open returned a new descriptor owned by this scope.
    let slave = unsafe { File::from_raw_fd(peer) };
    size(&master, 80, 24)?;
    Ok((master, slave))
}

/// Starts `cmd` as the leader of a new session whose controlling terminal is a new
/// PTY, and returns it with the PTY's master side.
pub fn in_pty(mut cmd: Command) -> io::Result<(Child, File)> {
    let (master, slave) = open_pair()?;
    cmd.stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    unsafe {
        cmd.pre_exec(|| {
            // A terminal's programs get the default signal handling, whatever this
            // process inherited: started under nohup or as a background job it has
            // SIGINT and SIGQUIT ignored, and an ignored signal survives exec, so the
            // interrupt character would stop nothing in the terminal.
            for signal in [
                libc::SIGINT,
                libc::SIGQUIT,
                libc::SIGTERM,
                libc::SIGHUP,
                libc::SIGTSTP,
                libc::SIGTTIN,
                libc::SIGTTOU,
                libc::SIGCHLD,
            ] {
                libc::signal(signal, libc::SIG_DFL);
            }
            // A desktop worker can also have blocked these signals. A
            // disposition reset alone leaves that mask in place across exec.
            let mut empty: libc::sigset_t = std::mem::zeroed();
            if libc::sigemptyset(&mut empty) < 0
                || libc::sigprocmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut()) < 0
                || setsid() < 0
                || ioctl(0, SETTTY, 0) < 0
            {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
    };
    Ok((cmd.spawn()?, master))
}
/// Sample the master without waiting or competing with the reader for final bytes.
/// A hangup can arrive with POLLIN: there may still be output to read.
pub fn pty_hung_up(master: &File) -> io::Result<bool> {
    let mut p = libc::pollfd {
        fd: master.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: p describes one live descriptor borrowed for the duration of poll.
    if unsafe { libc::poll(&mut p, 1, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if p.revents & (libc::POLLNVAL | libc::POLLERR) != 0 {
        return Err(bad("cannot confirm PTY state during Stop"));
    }
    Ok(p.revents & libc::POLLHUP != 0)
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
/// Every process the kernel lists now; on macOS this includes exited, unreaped ones.
fn all_pids() -> io::Result<Vec<i32>> {
    #[cfg(target_os = "linux")]
    let pids: Vec<i32> = fs::read_dir("/proc")?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    #[cfg(target_os = "macos")]
    let pids: Vec<i32> = {
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if n <= 0 {
            return Err(bad("cannot list processes; Stop not confirmed"));
        }
        let mut buf = vec![0i32; n as usize + 256];
        let n = unsafe {
            libc::proc_listallpids(buf.as_mut_ptr().cast(), (buf.len() * 4) as libc::c_int)
        };
        if n <= 0 {
            return Err(bad("cannot list processes; Stop not confirmed"));
        }
        buf.truncate(n as usize);
        buf
    };
    Ok(pids)
}
/// Whether a process that has not exited is in group `pgid`. macOS answers `getpgid`
/// for an exited, unreaped process with "no such process", so those do not count.
/// macOS only: Linux signals such a group without error, and there a refused group
/// can be another user's job hidden from `/proc` (hidepid), which must not count as
/// gone.
#[cfg(target_os = "macos")]
fn group_has_live_member(pgid: i32) -> io::Result<bool> {
    Ok(all_pids()?
        .into_iter()
        .any(|p| p > 1 && unsafe { libc::getpgid(p) } == pgid))
}
/// Process groups whose session is `sid`, read from the kernel now.
fn session_groups(sid: i32) -> io::Result<Vec<i32>> {
    let pids = all_pids()?;
    let mut groups = Vec::new();
    for pid in pids {
        if pid > 1 && unsafe { libc::getsid(pid) } == sid {
            let group = unsafe { libc::getpgid(pid) };
            // Asked again after reading the group: a PID that exited and was reused
            // in between no longer answers with this session.
            if group > 1 && unsafe { libc::getsid(pid) } == sid && !groups.contains(&group) {
                groups.push(group);
            }
        }
    }
    Ok(groups)
}
/// Returns how many background groups of the session could not be signalled because
/// they belong to someone else (a job started with sudo, say). They are reported, not
/// treated as a failed Stop: the shell and everything this user owns is ended.
pub fn stop_groups(master: &File, child: &Child) -> io::Result<usize> {
    let signal = |pgid: i32, sig: i32| -> io::Result<()> {
        if pgid <= 1 {
            return Err(bad("invalid process group"));
        }
        if unsafe { kill(-pgid, sig) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::ESRCH) => Ok(()),
            // macOS refuses a signal to a group whose members have all exited but are
            // not reaped, as when the paused shell has not collected its last job.
            // Nothing in such a group is left to end.
            #[cfg(target_os = "macos")]
            Some(libc::EPERM) if !group_has_live_member(pgid)? => Ok(()),
            _ => Err(e),
        }
    };
    let pid = child.id() as i32;
    if pid <= 1 || unsafe { kill(pid, libc::SIGSTOP) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let result = (|| {
        // SIGSTOP delivery is asynchronous. Until the kernel acknowledges it, a
        // command list in this shell can launch a successor process group.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut info,
                    libc::WSTOPPED | libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                )
            };
            if rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error());
            }
            if rc == 0 && info.si_code == libc::CLD_STOPPED {
                break;
            }
            if rc == 0 && info.si_code != 0 {
                return Err(bad("shell ended during Stop; inspect its state"));
            }
            if std::time::Instant::now() >= deadline {
                return Err(bad("shell pause unconfirmed; Stop not confirmed"));
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // Only sample the live PTY after the shell can no longer hand it off.
        let fg = unsafe { tcgetpgrp(master.as_raw_fd()) };
        if fg < 0 {
            return Err(io::Error::last_os_error());
        }
        if fg > 1 && fg != pid {
            signal(fg, libc::SIGKILL)?;
        }
        // Background jobs are in the shell's session too. The shell is stopped and
        // unreaped, so its PID still names exactly this session. Jobs can fork while
        // we work, so look again until a pass finds nothing new.
        let mut seen = vec![pid, fg];
        let mut foreign = 0;
        for _ in 0..5 {
            let fresh: Vec<i32> = session_groups(pid)?
                .into_iter()
                .filter(|g| !seen.contains(g))
                .collect();
            if fresh.is_empty() {
                break;
            }
            for group in fresh {
                seen.push(group);
                match signal(group, libc::SIGKILL) {
                    Ok(()) => {}
                    Err(e) if e.raw_os_error() == Some(libc::EPERM) => foreign += 1,
                    Err(e) => return Err(e),
                }
            }
        }
        signal(pid, libc::SIGKILL)?;
        Ok(foreign)
    })();
    // Child has not been reaped: its numeric PID cannot have been reused.
    if result.is_err() {
        unsafe {
            kill(pid, libc::SIGCONT);
        }
    }
    result
}

/// Compares secrets without stopping at the first different byte.
pub fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}
/// Whether the other end of `s` has closed, asked without blocking or consuming
/// anything: a peek that finds the end of the stream.
pub fn peer_closed(s: &UnixStream) -> bool {
    let mut b = [0u8; 1];
    let n = unsafe {
        libc::recv(
            s.as_raw_fd(),
            b.as_mut_ptr().cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    n == 0
        || (n < 0
            && !matches!(
                io::Error::last_os_error().kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ))
}
/// How many times its patience a write takes at most.
const SLOWEST: u32 = 8;
/// Writes as much of `b` as a terminal or a pipe accepts, and says how much that was. It waits
/// `patience` for the program to read more, and `SLOWEST` times that in all: a shell can
/// need a while for a long line, but the caller waits too. The count is exact: these bytes
/// entered the driver. Any error comes with the count before it.
pub fn write_counted(
    mut f: impl Write + std::os::fd::AsFd,
    b: &[u8],
    patience: std::time::Duration,
) -> (usize, Option<io::Error>) {
    let fd = f.as_fd().as_raw_fd();
    let room = |left: std::time::Duration| {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        unsafe { libc::poll(&mut p, 1, left.as_micros().div_ceil(1000) as i32) };
    };
    count_written(|b| f.write(b), room, b, patience)
}
fn count_written(
    mut write: impl FnMut(&[u8]) -> io::Result<usize>,
    room: impl Fn(std::time::Duration),
    b: &[u8],
    patience: std::time::Duration,
) -> (usize, Option<io::Error>) {
    let start = std::time::Instant::now();
    let mut read = start;
    let mut done = 0;
    while done < b.len() {
        let full = match write(&b[done..]) {
            Ok(0) => break,
            Ok(n) => {
                done += n;
                read = std::time::Instant::now();
                false
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => false,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => true,
            Err(e) => return (done, Some(e)),
        };
        let left = patience
            .saturating_sub(read.elapsed())
            .min((patience * SLOWEST).saturating_sub(start.elapsed()));
        if left.is_zero() {
            break;
        }
        if full {
            room(left);
        }
    }
    (done, None)
}
/// The longest line, with its end, that reaches a program that reads whole lines. The
/// system drops what is over without an error: on macOS most often the whole line, on
/// Linux the end of a command that then runs without it.
pub const LINE: usize = if cfg!(target_os = "macos") {
    1024
} else {
    4096
};

/// What keys do to the line that a terminal collects.
pub struct LineKeys {
    /// They finish the line or take it back.
    ends: Vec<u8>,
    /// They take back a character, and a word.
    erase: Option<u8>,
    erase_word: Option<u8>,
    /// The key after it is a character like others.
    quote: Option<u8>,
    /// A character can have several bytes.
    utf8: bool,
}

/// These keys while the program in front reads whole lines, as a shell does while it starts.
/// None when it reads keys.
pub fn line_keys(master: &File) -> Option<LineKeys> {
    /// What the system stores for a key that is switched off.
    const OFF: u8 = if cfg!(target_os = "macos") { 0xff } else { 0 };
    // SAFETY: the descriptor is open, and the call only fills the structure.
    let mode = unsafe {
        let mut mode: libc::termios = std::mem::zeroed();
        (libc::tcgetattr(master.as_raw_fd(), &mut mode) == 0).then_some(mode)?
    };
    let (input, local) = (mode.c_iflag, mode.c_lflag);
    if local & libc::ICANON == 0 {
        return None;
    }
    let key = |key: usize| Some(mode.c_cc[key]).filter(|&key| key != OFF);
    let more = |it: usize| key(it).filter(|_| local & libc::IEXTEN != 0);
    let mut ends = Vec::new();
    if input & libc::INLCR == 0 {
        ends.push(b'\n');
    }
    if input & libc::ICRNL != 0 && input & libc::IGNCR == 0 {
        ends.push(b'\r');
    }
    ends.extend(
        [libc::VEOF, libc::VEOL, libc::VKILL]
            .map(key)
            .iter()
            .flatten(),
    );
    ends.extend(more(libc::VEOL2));
    if local & libc::ISIG != 0 && local & libc::NOFLSH == 0 {
        ends.extend(
            [libc::VINTR, libc::VQUIT, libc::VSUSP]
                .map(key)
                .iter()
                .flatten(),
        );
    }
    Some(LineKeys {
        ends,
        erase: key(libc::VERASE),
        erase_word: more(libc::VWERASE),
        quote: more(libc::VLNEXT),
        utf8: input & libc::IUTF8 != 0,
    })
}

/// The unfinished line that a terminal holds for a program that reads whole lines.
#[derive(Clone, Default)]
pub struct Line {
    bytes: Vec<u8>,
    quoted: bool,
    /// The terminal has dropped a part of it.
    pub cut: bool,
}

impl Line {
    /// Whether the terminal takes all of `text` behind it.
    pub fn takes(&self, text: &[u8], keys: &LineKeys) -> bool {
        let mut line = self.clone();
        text.iter().all(|&key| line.key(key, keys))
    }

    /// `text` was written, with the keys as they were then. A program that reads keys
    /// takes everything at once.
    pub fn wrote(&mut self, text: &[u8], keys: Option<&LineKeys>) {
        match keys {
            None => *self = Self::default(),
            Some(keys) => text.iter().for_each(|&key| {
                self.key(key, keys);
            }),
        }
    }

    /// False if the terminal drops it.
    fn key(&mut self, key: u8, keys: &LineKeys) -> bool {
        let is = |it: Option<u8>| it == Some(key);
        if std::mem::take(&mut self.quoted) {
            return self.put(key);
        }
        if keys.ends.contains(&key) {
            *self = Self::default();
        } else if is(keys.quote) {
            self.quoted = true;
        } else if is(keys.erase) {
            self.back(keys.utf8);
        } else if is(keys.erase_word) {
            self.back_a_word(keys.utf8);
        } else {
            return self.put(key);
        }
        true
    }

    fn put(&mut self, byte: u8) -> bool {
        let room = self.bytes.len() + 1 < LINE;
        if room {
            self.bytes.push(byte);
        }
        self.cut |= !room;
        room
    }

    /// Where its last character begins.
    fn last(&self, utf8: bool) -> Option<usize> {
        let begins = |it: &u8| !utf8 || it & 0xc0 != 0x80;
        self.bytes.iter().rposition(begins)
    }

    fn back(&mut self, utf8: bool) {
        self.bytes.truncate(self.last(utf8).unwrap_or(0));
    }

    /// macOS goes back to a space. Linux goes back over everything to the last letters and
    /// numbers, and to where they begin; it knows them by their first byte, as in Latin-1.
    fn back_a_word(&mut self, utf8: bool) {
        let mac = cfg!(target_os = "macos");
        let of_a_word = |it: u8| match it {
            _ if mac => !b" \t".contains(&it),
            0xd7 | 0xf7 => false,
            _ => it.is_ascii_alphanumeric() || it == b'_' || it >= 0xc0,
        };
        let mut word = false;
        while let Some(last) = self.last(utf8) {
            let inside = of_a_word(self.bytes[last]);
            if word && !inside {
                break;
            }
            word |= inside;
            self.bytes.truncate(last);
        }
    }
}

#[test]
fn the_line_that_is_counted_is_the_one_that_the_system_gives_to_the_program() -> io::Result<()> {
    let folder = std::env::temp_dir().join(format!("kajo-line-{}", hex(&random::<8>()?)));
    std::fs::create_dir(&folder)?;
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        "stty -echo iutf8 erase '^?' werase '^W' lnext '^V' kill '^U'; echo > on; exec cat > got",
    ]);
    let (mut child, master) = in_pty({
        cmd.current_dir(&folder);
        cmd
    })?;
    let send = |text: &[u8]| {
        let (done, error) = write_counted(&master, text, std::time::Duration::from_secs(5));
        all_written(done, text.len(), error)
    };
    let start = std::time::Instant::now();
    while !folder.join("on").exists() && start.elapsed().as_secs() < 5 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let keys = [
        "a", "bc", "ü", "ש", ".", " ", "\x7f", "\x7f", "\x17", "\x16\x15", "\x16\x7f", "\x15",
    ];
    let (mut line, mut wanted, mut number) = (Line::default(), Vec::new(), 7u32);
    for _ in 0..300 {
        for _ in 0..30 {
            number = number.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let key = keys[(number >> 16) as usize % keys.len()].as_bytes();
            let known = line_keys(&master).expect("it reads whole lines");
            send(key)?;
            line.wrote(key, Some(&known));
        }
        wanted.extend(&line.bytes);
        wanted.push(b'\n');
        send(b"\n")?;
        line.wrote(b"\n", line_keys(&master).as_ref());
        assert!(line.bytes.is_empty());
    }
    send(b"\x04")?;
    child.wait()?;
    let got = std::fs::read(folder.join("got"))?;
    std::fs::remove_dir_all(&folder)?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    for (at, (got, wanted)) in std::iter::zip(text(&got).lines(), text(&wanted).lines()).enumerate()
    {
        assert_eq!(got, wanted, "line {at}");
    }
    assert_eq!(got.len(), wanted.len());
    Ok(())
}

/// What to tell the caller after `write_counted` took `done` of `all` bytes. The error says
/// how much went in: the caller must not resend.
pub fn all_written(done: usize, all: usize, error: Option<io::Error>) -> io::Result<()> {
    match error {
        None if done == all => Ok(()),
        None => Err(bad(&format!(
            "the program is not reading: {done} of {all} bytes reached the terminal; do not retry"
        ))),
        Some(e) => Err(io::Error::new(
            e.kind(),
            format!("{done} of {all} bytes reached the terminal, then: {e}; do not retry"),
        )),
    }
}
// A concurrently forked test child can hold a copy until exec, even
// with CLOEXEC. Establish the last close before testing our immediate
// probes. Request no readable events: final PTY bytes must stay queued.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn wait_for_last_close(peer: &impl AsRawFd) {
    let mut fd = libc::pollfd {
        fd: peer.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: the single descriptor stays borrowed for the whole poll.
    let ready = unsafe { libc::poll(&mut fd, 1, 1000) };
    assert_eq!(ready, 1, "timed out or failed waiting for the last close");
    assert_eq!(fd.revents, libc::POLLHUP);
}

#[cfg(test)]
mod stopping {
    use super::*;
    #[test]
    fn a_stop_timeout_fences_writes_and_retry_keeps_the_signalling_result() {
        use crate::{ACQUIRE, Arc, AtomicBool, Instant, Outcome, Req, SUBMIT, Tx, mpsc};
        // Stand in for a signalled child the kernel has not yet finished
        // exiting. Keep its PTY writable so an erroneous write would succeed.
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("10");
        let (child, master) = in_pty(cmd).unwrap();
        let mut owner = crate::new_owner(
            crate::Execution::new(crate::terminal().unwrap(), master, child),
            [0; 16],
            [0; 32],
        );
        let token = [1; 32];
        owner.lease = Some((token, Instant::now() + std::time::Duration::from_secs(5)));
        let warning = b"stopped; direct child reaped; background jobs owned by another user were not signalled";
        owner.stop_outcome = Some(warning);
        let (_events, rx) = mpsc::sync_channel(1);
        assert!(!owner.await_exit(&rx).unwrap());
        let alive = Arc::new(AtomicBool::new(true));
        let (peer, signal) = UnixStream::pair().unwrap();
        let submit = Req {
            op: SUBMIT,
            inc: owner.inc,
            key: token,
            data: b"12345678x".to_vec(),
        };
        let receipt = owner.submit(&submit, &alive, Some(&peer)).unwrap();
        let acquire = Req {
            op: ACQUIRE,
            inc: owner.inc,
            key: owner.key,
            data: 500u32.to_le_bytes().to_vec(),
        };
        let (queue, _replies) = mpsc::sync_channel(1);
        let tx = Tx {
            queue,
            signal: Arc::new(signal),
        };
        let grant = owner.call(acquire, &tx, alive, None);
        owner.exec.child.kill().unwrap();
        owner.exec.child.wait().unwrap();
        owner.exec.reap().unwrap();
        assert_eq!(owner.begin_stop().unwrap(), warning);
        assert_eq!((receipt.outcome, owner.submitted), (Outcome::Refused, 0));
        assert!(owner.lease.is_none());
        assert!(grant.is_err());
    }

    fn exited_owner(output: &str) -> crate::Owner {
        let mut cmd = Command::new("/usr/bin/printf");
        cmd.arg(output);
        let (mut child, master) = in_pty(cmd).unwrap();
        assert!(child.wait().unwrap().success());
        #[cfg(target_os = "linux")]
        wait_for_last_close(&master);
        let mut owner = crate::new_owner(
            crate::Execution::new(crate::terminal().unwrap(), master, child),
            [0; 16],
            [0; 32],
        );
        owner.exec.reap().unwrap();
        owner
    }

    #[test]
    fn a_failed_resize_retires_without_claiming_a_stop_or_writing_the_backlog() {
        use crate::{
            Arc, AtomicBool, B, Call, ERR, Instant, Mutex, Req, SIZE, SUBMIT, Tx, UNAVAILABLE,
            frame, mpsc,
        };
        let mut term = crate::terminal().unwrap();
        term.fail_after_resize = true;
        let dir =
            std::env::temp_dir().join(format!("kajo-resize-{}", hex(&random::<16>().unwrap())));
        fs::create_dir(&dir).unwrap();
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("10");
        let (child, master) = in_pty(cmd).unwrap();
        let mut owner =
            crate::new_owner(crate::Execution::new(term, master, child), [0; 16], [0; 32]);
        let key = [1; 32];
        owner.lease = Some((key, Instant::now() + std::time::Duration::from_secs(5)));
        let (sender, called) = mpsc::sync_channel(2);
        let (queue, replies) = mpsc::sync_channel(4);
        let (signal, peer) = UnixStream::pair().unwrap();
        let tx = Tx {
            queue,
            signal: Arc::new(signal),
        };
        let alive = Arc::new(AtomicBool::new(true));
        // Observe both calls and the viewer on one queue to catch a spurious END.
        owner
            .views
            .push((B, tx.clone(), u32::MAX, alive.clone(), None, false));
        for (op, data) in [(SIZE, vec![90, 0, 28, 0]), (SUBMIT, b"12345678x".to_vec())] {
            let req = Req {
                op,
                inc: owner.inc,
                key,
                data,
            };
            sender
                .try_send(Call(
                    req,
                    tx.clone(),
                    mpsc::sync_channel(1).1,
                    alive.clone(),
                    Some(peer.try_clone().unwrap()),
                ))
                .unwrap();
        }
        let calls = Arc::new(Mutex::new(Ok(sender)));
        let result = crate::run_owner(
            &mut owner,
            &dir,
            calls.clone(),
            called,
            mpsc::sync_channel(1).1,
        );
        // Ask the kernel while the slave is still open, not the VT grid
        // which deliberately changed size before reporting the failure.
        let mut size = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe { libc::ioctl(owner.exec.master.as_raw_fd(), libc::TIOCGWINSZ, &mut size) };
        let _ = owner.exec.child.kill();
        owner.exec.child.wait().unwrap();
        result.unwrap();
        assert!(!dir.join("ended").try_exists().unwrap());
        fs::remove_dir(dir).unwrap();
        assert_eq!(rc, 0);
        assert_eq!((size.ws_col, size.ws_row), (80, 24));
        assert_eq!(owner.submitted, 0);
        assert_eq!(crate::at_capacity(&calls), UNAVAILABLE);
        assert_eq!(
            *replies.try_recv().unwrap(),
            frame(ERR, 0, b"resize failed; terminal outcome unknown")
        );
        assert_eq!(*replies.try_recv().unwrap(), frame(ERR, 0, UNAVAILABLE));
        assert!(replies.try_recv().is_err());
    }

    #[test]
    fn a_hard_reply_error_fences_input_even_after_the_buffer_is_cleared() {
        let mut owner = exited_owner("");
        // A read-only descriptor forces a hard error instead of backpressure.
        let master = std::mem::replace(&mut owner.exec.master, File::open("/dev/null").unwrap());
        owner.absorb(crate::E::Bytes(b"\x1b[6n".to_vec())).unwrap();
        assert!(owner.exec.term.pending_replies().is_empty());
        assert_eq!(owner.exec.term.omitted_replies(), 1);
        assert_eq!(owner.exec.before_input(), Err(crate::REPLY_FAILED));
        owner.exec.master = master;
        assert_eq!(owner.exec.before_input(), Err(crate::REPLY_FAILED));
        assert_eq!(owner.begin_stop().unwrap(), crate::REAPED);
    }

    #[test]
    fn a_full_queue_cannot_hide_a_reader_failure_from_stop() {
        let mut owner = exited_owner("");
        let (events, rx) = std::sync::mpsc::sync_channel(crate::EVENTS);
        for _ in 0..crate::EVENTS {
            events.try_send(crate::E::Wake).unwrap();
        }
        let failure = crate::reader_failure(&owner.reader_failed);
        assert!(matches!(
            events.try_send(failure),
            Err(std::sync::mpsc::TrySendError::Full(_))
        ));
        assert!(owner.await_exit(&rx).is_err());
    }

    #[test]
    fn a_queued_reader_failure_prevents_confirmation_even_after_exit() {
        let mut owner = exited_owner("");
        let (events, rx) = std::sync::mpsc::sync_channel(2);
        events.send(crate::E::Bytes(b"last".to_vec())).unwrap();
        events.send(crate::E::ReadFailure).unwrap();
        let error = owner.await_exit(&rx).unwrap_err();
        assert!(error.to_string().contains("PTY read failure"));
        assert_eq!(owner.pty_bytes, 4);
    }

    #[test]
    fn reaping_before_the_reader_runs_is_not_evidence_of_a_holder() {
        for output in ["", "last line"] {
            let mut owner = exited_owner(output);
            // No reader has run, so there is no queued EOF. There can even
            // be final output waiting on the master after the slave closes.
            assert_eq!(owner.begin_stop().unwrap(), b"stopped; direct child reaped");
        }
    }

    const STAND_IN: &str = "KAJO_TEST_STAND_IN_SHELL";
    /// Run by the test below in its own process, as the leader of a PTY session: a
    /// stand-in shell that gives the terminal to a job, lets the job exit and never
    /// reaps it, as a real shell paused by Stop at that moment cannot. Writes the job's
    /// PID to the file `STAND_IN` names.
    #[test]
    #[ignore = "a helper process, started by the Stop test below"]
    fn stand_in_shell_for_the_stop_test() {
        let Some(ready) = std::env::var_os(STAND_IN) else {
            return;
        };
        let job = unsafe {
            let mut go = [0; 2];
            assert_eq!(libc::pipe(go.as_mut_ptr()), 0);
            let job = libc::fork();
            if job == 0 {
                // Only async-signal-safe calls between fork and exit: this process
                // has other threads.
                libc::close(go[1]);
                libc::setpgid(0, 0);
                let mut b = 0u8;
                libc::read(go[0], (&raw mut b).cast(), 1);
                libc::_exit(0);
            }
            assert!(job > 0);
            libc::close(go[0]);
            libc::setpgid(job, job);
            assert_eq!(libc::tcsetpgrp(0, job), 0, "{}", io::Error::last_os_error());
            libc::write(go[1], b"x".as_ptr().cast(), 1);
            libc::close(go[1]);
            job
        };
        std::thread::sleep(std::time::Duration::from_secs(1));
        fs::write(ready, format!("{job}\n")).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
    #[test]
    fn stop_ends_a_shell_whose_foreground_job_exited_but_is_not_yet_reaped() {
        let ready = std::env::temp_dir().join(format!("kajo-zombie-fg-{}", std::process::id()));
        let _ = fs::remove_file(&ready);
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--ignored",
            "--exact",
            "io::stopping::stand_in_shell_for_the_stop_test",
            "--nocapture",
        ])
        .env(STAND_IN, &ready);
        /// Ends the stand-in shell and removes its file even when an assertion fails.
        struct Cleanup(Child, std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
                let _ = fs::remove_file(&self.1);
            }
        }
        let (shell, master) = in_pty(cmd).unwrap();
        let shell = Cleanup(shell, ready.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let job: i32 = loop {
            if let Ok(s) = fs::read_to_string(&ready)
                && let Ok(job) = s.trim().parse()
            {
                break job;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "stand-in shell not ready"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        // The terminal's foreground group is the exited, unreaped job.
        assert_eq!(unsafe { tcgetpgrp(master.as_raw_fd()) }, job);
        let stopped = stop_groups(&master, &shell.0);
        drop(shell);
        assert_eq!(stopped.unwrap(), 0, "nothing in that group was left to end");
    }
}
#[cfg(test)]
mod writes {
    use super::*;
    use std::os::fd::{FromRawFd, OwnedFd};
    fn pipe() -> (File, File) {
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        unsafe {
            libc::fcntl(fds[1], libc::F_SETFL, libc::O_NONBLOCK);
            (
                File::from(OwnedFd::from_raw_fd(fds[0])),
                File::from(OwnedFd::from_raw_fd(fds[1])),
            )
        }
    }
    #[test]
    fn a_write_larger_than_the_buffer_completes_once_the_reader_catches_up() {
        let (mut r, w) = pipe();
        let data = vec![7u8; 1 << 20];
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            let mut got = Vec::new();
            r.read_to_end(&mut got).unwrap();
            got.len()
        });
        let (done, error) = write_counted(&w, &data, std::time::Duration::from_secs(5));
        all_written(done, data.len(), error).unwrap();
        drop(w);
        assert_eq!(reader.join().unwrap(), data.len());
    }
    /// Writes 1 MiB for `patience` to someone who takes 128 KiB every 40 ms, `times` times.
    fn slowly(patience: u64, times: usize) -> (usize, std::time::Duration) {
        let (mut r, w) = pipe();
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let reader = std::thread::spawn(move || {
            let mut some = vec![0; 128 << 10];
            for _ in 0..times {
                std::thread::sleep(std::time::Duration::from_millis(40));
                if r.read_exact(&mut some).is_err() {
                    break;
                }
            }
            let _ = ended.recv();
        });
        let start = std::time::Instant::now();
        let patience = std::time::Duration::from_millis(patience);
        let (done, error) = write_counted(&w, &vec![7; 1 << 20], patience);
        let took = start.elapsed();
        assert!(error.is_none(), "{error:?}");
        drop((w, end));
        reader.join().unwrap();
        (done, took)
    }
    #[test]
    fn a_write_waits_for_a_slow_reader_but_not_for_ever() {
        // Longer than its patience, as something is read all the time.
        let (done, took) = slowly(150, 9);
        assert_eq!(done, 1 << 20);
        assert!(took > std::time::Duration::from_millis(200), "{took:?}");
        // One that stops reading is given up soon after.
        let (done, took) = slowly(150, 3);
        assert!(done > 256 << 10 && done < 1 << 20, "{done}");
        assert!(took < std::time::Duration::from_millis(900), "{took:?}");
    }
    #[test]
    fn a_write_ends_even_if_the_reader_always_takes_a_little() {
        let (r, w) = pipe();
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let reader = std::thread::spawn(move || {
            let mut r = r;
            let mut little = [0; 8 << 10];
            while ended.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
                std::thread::sleep(std::time::Duration::from_millis(5));
                let _ = r.read(&mut little);
            }
        });
        let start = std::time::Instant::now();
        let patience = std::time::Duration::from_millis(40);
        let (done, _) = write_counted(&w, &vec![7; 16 << 20], patience);
        let took = start.elapsed();
        drop((end, w));
        reader.join().unwrap();
        assert!(done < 16 << 20);
        assert!(took >= patience * (SLOWEST - 1), "{took:?}");
        assert!(took < patience * (SLOWEST + 8), "{took:?}");
    }
    #[test]
    fn a_write_ends_even_if_the_terminal_is_never_full() {
        let patience = std::time::Duration::from_millis(5);
        let slow = |answer: fn() -> io::Result<usize>| {
            let start = std::time::Instant::now();
            let write = |_: &[u8]| {
                std::thread::sleep(std::time::Duration::from_millis(1));
                answer()
            };
            let (done, error) = count_written(write, |_| (), &[7; 1000], patience);
            assert!(error.is_none(), "{error:?}");
            (done, start.elapsed())
        };
        // A byte at a time.
        let (done, took) = slow(|| Ok(1));
        assert!(done > 0 && done < 1000, "{done}");
        assert!(took >= patience * SLOWEST, "{took:?}");
        // Interrupted every time.
        assert_eq!(slow(|| Err(io::ErrorKind::Interrupted.into())).0, 0);
    }
    #[test]
    fn a_write_nobody_reads_reports_how_much_went_in() {
        let (_r, w) = pipe();
        let (done, error) = write_counted(
            &w,
            &vec![7u8; 1 << 20],
            std::time::Duration::from_millis(30),
        );
        let e = all_written(done, 1 << 20, error).unwrap_err().to_string();
        // "…: N of 1048576 bytes reached the terminal…": some went in, not all.
        let n: usize = e
            .split(": ")
            .nth(1)
            .and_then(|s| s.split(' ').next())
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("no byte count in: {e}"));
        assert!(e.contains(" of 1048576 bytes reached the terminal"), "{e}");
        assert!(n > 0 && n < 1 << 20, "{e}");
    }
    #[test]
    fn a_counted_write_says_exactly_how_many_bytes_went_in() {
        let (mut r, w) = pipe();
        // Nobody reads: some of it fits in the pipe, the rest does not.
        let (n, e) = write_counted(
            &w,
            &vec![7u8; 1 << 20],
            std::time::Duration::from_millis(30),
        );
        assert!(e.is_none() && n > 0 && n < 1 << 20, "{n} {e:?}");
        let mut got = vec![0; n + 1];
        let mut read = 0;
        use std::io::Read;
        unsafe { libc::fcntl(r.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        while let Ok(k) = r.read(&mut got[read..]) {
            if k == 0 {
                break;
            }
            read += k;
        }
        assert_eq!(read, n, "the count is what the reader can read, no more");
        // Everything fits: the whole count.
        let (n, e) = write_counted(&w, b"abc", std::time::Duration::from_millis(30));
        assert_eq!((n, e.is_none()), (3, true));
    }
    #[test]
    fn a_closed_peer_is_seen_at_once_and_an_open_one_is_not() {
        let (a, b) = UnixStream::pair().unwrap();
        assert!(!peer_closed(&a), "open, nothing sent");
        (&b).write_all(b"x").unwrap();
        assert!(!peer_closed(&a), "open, data waiting");
        // A caller's request is read whole before this question is asked.
        let mut x = [0u8; 1];
        (&a).read_exact(&mut x).unwrap();
        drop(b);
        #[cfg(target_os = "linux")]
        wait_for_last_close(&a);
        assert!(peer_closed(&a), "closed");
    }
    #[test]
    fn secrets_compare_equal_only_when_every_byte_matches() {
        let a = [9u8; 32];
        let mut b = a;
        assert!(same(&a, &b));
        b[31] ^= 1;
        assert!(!same(&a, &b));
    }
}
