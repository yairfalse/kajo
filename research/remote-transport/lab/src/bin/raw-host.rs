//! The transport baseline: a PTY whose bytes go straight to whoever is connected.
//! No emulator, no sequence, no state. A client that connects late sees nothing of
//! what came before; that gap is what the structured protocol exists to close.
#[allow(dead_code)]
#[path = "../../../../native-execution/lab/host/io.rs"]
mod hostio;
use std::{
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
    sync::{Arc, Mutex},
    thread,
};

fn main() -> std::io::Result<()> {
    let dir = std::env::args().nth(1).expect("raw-host PRIVATE_DIR");
    let dir = Path::new(&dir);
    hostio::validate_dir(dir)?;
    let listener = UnixListener::bind(dir.join("socket"))?;
    std::fs::set_permissions(dir.join("socket"), std::fs::Permissions::from_mode(0o600))?;
    let (child, master) = hostio::spawn(dir)?;
    println!("ready raw pid={}", child.id());
    let viewer: Arc<Mutex<Option<std::os::unix::net::UnixStream>>> = Arc::default();
    let (mut from_pty, out) = (master.try_clone()?, viewer.clone());
    thread::spawn(move || {
        let mut b = [0; 8192];
        // Always drain, so the program never blocks on an absent viewer.
        while let Ok(n @ 1..) = from_pty.read(&mut b) {
            let mut v = out.lock().unwrap();
            if v.as_mut().is_some_and(|s| s.write_all(&b[..n]).is_err()) {
                *v = None
            }
        }
        std::process::exit(0)
    });
    for s in listener.incoming().flatten() {
        hostio::peer(&s)?;
        *viewer.lock().unwrap() = Some(s.try_clone()?);
        let mut to_pty = master.try_clone()?;
        let mut s = s;
        thread::spawn(move || {
            let mut b = [0; 8192];
            while let Ok(n @ 1..) = s.read(&mut b) {
                if to_pty.write_all(&b[..n]).is_err() {
                    break;
                }
            }
        });
    }
    Ok(())
}
