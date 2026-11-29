use crate::{Error, Result};
use std::{
    io::{self, Read, Write},
    os::fd::{AsRawFd, OwnedFd, RawFd},
    os::unix::{net::UnixStream, process::CommandExt},
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub(crate) struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: ExitStatus,
    pub truncated: bool,
}

fn nonblocking(fd: RawFd) -> io::Result<()> {
    // The descriptor is owned by this invocation and remains open here.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn run(
    command: &mut Command,
    mut input: &[u8],
    limit: usize,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    group: bool,
) -> Result<Output> {
    if group {
        command.process_group(0);
    }
    let (mut stdin, input_fd) = if input.is_empty() {
        (None, Stdio::null())
    } else {
        let (sender, receiver) = UnixStream::pair()?;
        (Some(sender), Stdio::from(OwnedFd::from(receiver)))
    };
    let mut child = command
        .stdin(input_fd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Drop the parent's copy of the child's input socket.
    command.stdin(Stdio::null());
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut truncated = false;
    let deadline = Instant::now() + timeout;
    let result = (|| {
        for fd in [
            stdin.as_ref().map(AsRawFd::as_raw_fd),
            stdout.as_ref().map(AsRawFd::as_raw_fd),
            stderr.as_ref().map(AsRawFd::as_raw_fd),
        ]
        .into_iter()
        .flatten()
        {
            nonblocking(fd)?;
        }
        loop {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(Error::new("Command cancelled."));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Error::new("Command timed out."));
            }
            if stdout.is_none() && stderr.is_none() {
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
            }
            let mut poll = [
                descriptor(stdin.as_ref(), libc::POLLOUT),
                descriptor(stdout.as_ref(), libc::POLLIN),
                descriptor(stderr.as_ref(), libc::POLLIN),
            ];
            // Each descriptor is live for the duration of poll, or -1 (ignored).
            let ready = unsafe {
                libc::poll(
                    poll.as_mut_ptr(),
                    poll.len() as _,
                    remaining.as_millis().clamp(1, 30) as i32,
                )
            };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            if poll[0].revents != 0 {
                match stdin.as_mut().expect("polled stdin").write(input) {
                    Ok(n) => {
                        input = &input[n..];
                        if input.is_empty() {
                            stdin = None;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                        stdin = None;
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            if poll[1].revents != 0 && read(&mut stdout, &mut out, limit)? {
                truncated = true;
                break;
            }
            if poll[2].revents != 0 && read(&mut stderr, &mut err, 8192)? {
                return Err(Error::new("Command diagnostics exceeded the limit."));
            }
        }
        Err(Error::new("Command output exceeded the limit."))
    })();
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            let pid = child.id() as libc::pid_t;
            let target = if group { -pid } else { pid };
            // Give applications such as Git a chance to clean up lockfiles first.
            unsafe { libc::kill(target, libc::SIGTERM) };
            std::thread::sleep(Duration::from_millis(50));
            if group {
                // The child started a process group with its PID; no unrelated process is targeted.
                unsafe { libc::kill(target, libc::SIGKILL) };
            }
            let _ = child.kill();
            let status = child.wait()?;
            if !truncated {
                return Err(error);
            }
            status
        }
    };
    Ok(Output {
        stdout: out,
        stderr: err,
        status,
        truncated,
    })
}

fn descriptor<T: AsRawFd>(stream: Option<&T>, events: i16) -> libc::pollfd {
    libc::pollfd {
        fd: stream.map_or(-1, AsRawFd::as_raw_fd),
        events,
        revents: 0,
    }
}

fn read<T: Read>(stream: &mut Option<T>, output: &mut Vec<u8>, cap: usize) -> Result<bool> {
    let mut chunk = [0; 8192];
    match stream.as_mut().expect("polled stream").read(&mut chunk) {
        Ok(0) => *stream = None,
        Ok(n) => {
            let take = n.min(cap - output.len());
            output.extend_from_slice(&chunk[..take]);
            return Ok(take < n);
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(false)
}
