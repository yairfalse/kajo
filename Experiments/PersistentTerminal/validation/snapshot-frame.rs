//! Fixture-only KNP1 A viewer for the synthetic pixel benchmark; never installed.
//! snapshot_reference contains the unmodified modules at e6e0202; link its verified VT library.
#[allow(dead_code)]
mod engine {
    include!("snapshot_reference/engine.rs");
}
#[allow(dead_code)]
mod protocol {
    include!("snapshot_reference/protocol.rs");
}
mod io {
    pub fn bad(s: &str) -> std::io::Error {
        std::io::Error::other(s)
    }
}
use protocol::*;
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
fn req(dir: &Path, inc: [u8; 16], op: u8, key: [u8; 32], data: Vec<u8>) -> R<UnixStream> {
    let mut s = UnixStream::connect(dir.join("socket"))?;
    Req { inc, key, op, data }.write(&mut s)?;
    Ok(s)
}
fn hex<const N: usize>(s: &str) -> R<[u8; N]> {
    if s.len() != 2 * N || !s.is_ascii() {
        return Err("bad hex".into());
    }
    let mut b = [0; N];
    for (i, x) in b.iter_mut().enumerate() {
        *x = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)?
    }
    Ok(b)
}
fn call(dir: &Path, inc: [u8; 16], op: u8, key: [u8; 32], data: Vec<u8>) -> R<Vec<u8>> {
    let mut s = req(dir, inc, op, key, data)?;
    let (k, _, b) = read(&mut s)?;
    if k != ACK {
        return Err("research owner refused".into());
    }
    Ok(b)
}
fn draw(t: &engine::Term, r: &mut engine::Render, first: bool) -> R<()> {
    let mut b = b"\x1b[?2026h\x1b[?25l".to_vec();
    for (y, row) in r.rows(t, first) {
        write!(b, "\x1b[{};1H", y + 1)?;
        let mut p = row.as_slice();
        let mut attrs = None;
        while let Some((&n, q)) = p.split_first() {
            let text = q.get(..n as usize).ok_or("bad cell")?;
            p = &q[n as usize..];
            let mut colors = [None, None];
            for c in &mut colors {
                match p.split_first() {
                    Some((0, q)) => p = q,
                    Some((1, q)) if q.len() >= 3 => {
                        *c = Some([q[0], q[1], q[2]]);
                        p = &q[3..]
                    }
                    _ => return Err("bad rgb".into()),
                }
            }
            if attrs != Some(colors) {
                b.extend(b"\x1b[0");
                for (k, c) in [38, 48].into_iter().zip(colors) {
                    if let Some([r, g, z]) = c {
                        write!(b, ";{k};2;{r};{g};{z}")?
                    }
                }
                b.push(b'm');
                attrs = Some(colors)
            }
            if text.is_empty() {
                b.push(b' ')
            } else if text.iter().all(|x| (32..127).contains(x)) {
                b.extend(text)
            } else {
                return Err("non-fixture text".into());
            }
        }
    }
    b.extend(b"\x1b[?2026l");
    let mut out = std::io::stdout().lock();
    out.write_all(&b)?;
    out.flush()?;
    Ok(())
}
fn main() -> R<()> {
    if env::var_os("FRAME_PRIVATE_XVFB").is_none() {
        return Err("private fixture only".into());
    }
    let root = env::current_dir()?;
    let dir = root.join("owner");
    let inc = hex(&fs::read_to_string(root.join("research-inc"))?)?;
    let key = hex(&fs::read_to_string(dir.join("writer"))?)?;
    let mut s = req(&dir, inc, A, [0; 32], 65536u32.to_le_bytes().to_vec())?;
    let (k, mut seq, b) = read(&mut s)?;
    if k != SNAP {
        return Err("expected snapshot".into());
    }
    let mut t = engine::Term::restore(&b).map_err(|_| "snapshot restore")?;
    let mut r = engine::Render::new();
    if !Command::new("stty")
        .args(["raw", "-echo"])
        .status()?
        .success()
    {
        return Err("missing tty".into());
    }
    let mut out = std::io::stdout().lock();
    out.write_all(b"\x1b[?1049h\x1b[2J")?;
    out.flush()?;
    drop(out);
    draw(&t, &mut r, true)?;
    // The tested legacy owner grants a short lease per input. Never retry the input itself.
    thread::spawn(move || {
        let mut b = [0];
        while std::io::stdin().read_exact(&mut b).is_ok() {
            if b[0] != b'a' {
                continue;
            }
            let ok = (|| -> R<()> {
                let token = call(&dir, inc, ACQUIRE, key, 2000u32.to_le_bytes().to_vec())?
                    .try_into()
                    .map_err(|_| "lease")?;
                call(&dir, inc, INPUT, token, b.to_vec())?;
                call(&dir, inc, RELEASE, token, vec![])?;
                Ok(())
            })();
            if ok.is_err() {
                break;
            }
        }
    });
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let (tx, rx) = std::sync::mpsc::sync_channel(32);
    thread::spawn(move || {
        while let Ok(f) = read(&mut s) {
            if tx.send(f).is_err() {
                break;
            }
        }
    });
    'frames: loop {
        let first = rx.recv().map_err(|_| "research owner stream closed")?;
        let mut resized = false;
        for (k, n, p) in std::iter::once(first).chain(rx.try_iter().take(31)) {
            if seq.checked_add(1) != Some(n) {
                return Err("gap".into());
            }
            seq = n;
            match k {
                VT => t.feed(&p),
                RESIZE if p.len() == 4 => t.resize(
                    u16::from_le_bytes(p[..2].try_into()?),
                    u16::from_le_bytes(p[2..].try_into()?),
                ),
                END => break 'frames,
                _ => return Err("unexpected frame".into()),
            }
            resized |= k == RESIZE;
        }
        draw(&t, &mut r, resized)?;
    }
    Command::new("stty")
        .arg("sane")
        .stderr(Stdio::null())
        .status()?;
    Ok(())
}
