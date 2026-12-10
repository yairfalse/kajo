//! SSH fallback: the system `ssh` runs the gateway helper on the host and its stdio is
//! one multiplexed stream. No SSH library, no forwarded socket, no PTY, one TCP flow.
use crate::{
    knp::Kind,
    link::{Link, RecvHalf, SendHalf, Stream},
    mux::MuxLink,
};
use std::{
    io::{self, Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Mutex,
    time::Duration,
};

pub struct SshLink {
    child: Mutex<Child>,
    mux: MuxLink,
}
impl SshLink {
    /// `remote` is the argv run on the host, e.g. `[kt-gateway, stdio, ROOT, LABEL]`.
    /// Every operand is passed as one single-quoted word; none is shell source.
    pub fn connect(config: &str, alias: &str, remote: &[&str]) -> io::Result<Self> {
        let quoted: Vec<String> = remote
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', "'\\''")))
            .collect();
        let mut child = Command::new("ssh")
            .args(["-F", config, "-T", "-o", "BatchMode=yes", alias, "--"])
            .arg(quoted.join(" "))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stream = Stream {
            rx: Box::new(child.stdout.take().unwrap()),
            tx: Box::new(Some(child.stdin.take().unwrap())),
        };
        Ok(Self {
            child: Mutex::new(child),
            mux: MuxLink::over(stream, "ssh"),
        })
    }
}
impl Link for SshLink {
    fn open(&self, terminal: &str, kind: Kind) -> io::Result<Stream> {
        self.mux.open(terminal, kind)
    }
    fn name(&self) -> &'static str {
        "ssh"
    }
    fn status(&self) -> String {
        "tcp, one ssh channel, multiplexed".into()
    }
    fn sever(&self) {
        // Only ever our own child.
        let mut c = self.child.lock().unwrap();
        let _ = c.kill();
        let _ = c.wait();
    }
}
impl Drop for SshLink {
    fn drop(&mut self) {
        self.sever()
    }
}
impl RecvHalf for ChildStdout {
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read(buf)
    }
    // A pipe has no read timeout; channel reads above the mux do.
    fn set_timeout(&mut self, _: Option<Duration>) {}
}
impl SendHalf for Option<ChildStdin> {
    fn send(&mut self, b: &[u8]) -> io::Result<()> {
        let w = self.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        w.write_all(b)?;
        w.flush()
    }
    fn finish(&mut self) -> io::Result<()> {
        self.take();
        Ok(())
    }
}
