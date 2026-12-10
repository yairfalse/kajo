//! Install only in a freshly made private scratch directory with a sibling kajo-host.
use std::{env, os::unix::process::CommandExt, process::Command};
fn main() -> std::io::Result<()> {
    if env::args().skip(1).collect::<Vec<_>>() != ["rpc"] {
        return Err(std::io::Error::other("fixture accepts rpc only"));
    }
    let me = env::current_exe()?;
    let d = me.parent().unwrap();
    Err(Command::new(d.join("kajo-host"))
        .arg("rpc")
        .env_clear()
        .env("HOME", d)
        .env("KAJO_HOST_HOME", d.join("catalogue"))
        .env("KAJO_DATA_DIR", d.join("return"))
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/sh")
        .env("LANG", "C.UTF-8")
        .exec())
}
