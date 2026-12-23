//! Puts a program in place for a test to run at once.
//!
//! Another test may start a process at any moment, and until that process runs
//! its own program it holds a copy of every file this one has open. A program
//! still open for writing cannot be run ("Text file busy"), so another process
//! writes it, and this one never has it open.
use std::{
    io::{Error, Result, Write},
    path::Path,
    process::{Command, ExitStatus, Stdio},
};

/// Write an executable file.
#[allow(dead_code)]
pub fn write(path: impl AsRef<Path>, body: impl AsRef<[u8]>) -> Result<()> {
    let mut writer = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path.as_ref())
        .stdin(Stdio::piped())
        .spawn()?;
    let sent = writer.stdin.take().unwrap().write_all(body.as_ref());
    done(writer.wait()?)?;
    sent
}

/// Copy an executable file.
#[allow(dead_code)]
pub fn copy(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<()> {
    done(
        Command::new("/bin/cp")
            .args([from.as_ref(), to.as_ref()])
            .status()?,
    )
}

fn done(status: ExitStatus) -> Result<()> {
    if status.success() {
        Ok(())
    } else {
        Err(Error::other(format!("could not place a program: {status}")))
    }
}
