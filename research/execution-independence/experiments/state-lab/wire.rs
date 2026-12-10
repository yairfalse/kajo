// Experiment envelope, NOT a protocol proposal. No network listener or input.
use crate::engine::MAX;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
const MAGIC: &[u8; 4] = b"KSL1";
const INC: u64 = 42; // deterministic test incarnation, never a credential
pub fn pack(seq: u32, kind: u8, p: &[u8]) -> Vec<u8> {
    assert!(p.len() <= MAX);
    let mut f = MAGIC.to_vec();
    f.extend(INC.to_le_bytes());
    f.extend(seq.to_le_bytes());
    f.push(kind);
    f.extend((p.len() as u32).to_le_bytes());
    f.extend(p);
    f
}
pub fn parse(f: &[u8], seq: u32) -> Result<(u8, &[u8]), &'static str> {
    if f.len() < 21 || &f[..4] != MAGIC {
        return Err("version or truncated header");
    }
    if f[4..12] != INC.to_le_bytes() {
        return Err("incarnation");
    }
    if f[12..16] != seq.to_le_bytes() {
        return Err("sequence");
    }
    let n = u32::from_le_bytes(f[17..21].try_into().unwrap()) as usize;
    if n > MAX || f.len() != 21 + n {
        return Err("length");
    }
    Ok((f[16], &f[21..]))
}
pub fn transmit(frames: &[Vec<u8>]) -> usize {
    receive(frames, || |_, _: &[u8]| {})
}
pub fn receive<F>(frames: &[Vec<u8>], make_consumer: impl FnOnce() -> F + Send) -> usize
where
    F: FnMut(usize, &[u8]),
{
    let (mut tx, mut rx) = UnixStream::pair().unwrap();
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut consume = make_consumer();
            let mut bytes = 0;
            for (i, expected) in frames.iter().enumerate() {
                let mut h = [0u8; 21];
                rx.read_exact(&mut h).unwrap();
                let n = u32::from_le_bytes(h[17..21].try_into().unwrap()) as usize;
                assert!(n <= MAX);
                let mut f = h.to_vec();
                f.resize(21 + n, 0);
                rx.read_exact(&mut f[21..]).unwrap();
                parse(&f, i as u32).unwrap();
                assert_eq!(&f, expected);
                consume(i, &f);
                bytes += f.len();
            }
            bytes
        });
        for f in frames {
            tx.write_all(f).unwrap()
        }
        reader.join().unwrap()
    })
}
#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct View {
    pub meta: [u16; 9],
    pub rows: Vec<Vec<u8>>,
}
impl View {
    pub fn apply(&mut self, p: &[u8]) -> Result<(), &'static str> {
        if p.len() < 18 {
            return Err("metadata");
        }
        let mut m = [0; 9];
        for (i, c) in p[..18].chunks_exact(2).enumerate() {
            m[i] = u16::from_le_bytes(c.try_into().unwrap())
        }
        if !(1..=160).contains(&m[0]) || !(1..=60).contains(&m[1]) {
            return Err("dimensions");
        }
        // Validate the whole update before changing a previously usable view.
        let mut data = &p[18..];
        let mut updates = Vec::new();
        let mut seen = [false; 60];
        while !data.is_empty() {
            if data.len() < 6 {
                return Err("row header");
            }
            let y = u16::from_le_bytes(data[..2].try_into().unwrap()) as usize;
            let n = u32::from_le_bytes(data[2..6].try_into().unwrap()) as usize;
            if y >= m[1] as usize || seen[y] || n > data.len() - 6 {
                return Err("row bounds or duplicate");
            }
            seen[y] = true;
            let row = &data[6..6 + n];
            read_cells(row, m[0], |_, _, _, _| {})?;
            updates.push((y, row));
            data = &data[6 + n..];
        }
        if self.meta[..2] != m[..2] && !seen[..m[1] as usize].iter().all(|&x| x) {
            return Err("incomplete geometry change");
        }
        self.meta = m;
        self.rows.resize(m[1] as usize, Vec::new());
        for (y, r) in updates {
            self.rows[y] = r.to_vec()
        }
        Ok(())
    }
}
pub fn delta(m: [u16; 9], rows: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut p = Vec::new();
    for n in m {
        p.extend(n.to_le_bytes())
    }
    for (y, row) in rows {
        p.extend(y.to_le_bytes());
        p.extend((row.len() as u32).to_le_bytes());
        p.extend(row)
    }
    p
}
pub fn read_cells(
    mut p: &[u8],
    cols: u16,
    mut cb: impl FnMut(u16, &str, Option<[u8; 3]>, Option<[u8; 3]>),
) -> Result<(), &'static str> {
    for x in 0..cols {
        let (&n, rest) = p.split_first().ok_or("missing cell")?;
        let n = n as usize;
        if n > rest.len() {
            return Err("grapheme length");
        }
        let s = std::str::from_utf8(&rest[..n]).map_err(|_| "invalid text")?;
        p = &rest[n..];
        let mut colors = [None, None];
        for c in &mut colors {
            let (&tag, rest) = p.split_first().ok_or("color tag")?;
            p = rest;
            match tag {
                0 => {}
                1 if p.len() >= 3 => {
                    *c = Some(p[..3].try_into().unwrap());
                    p = &p[3..]
                }
                _ => return Err("color"),
            }
        }
        cb(x, s, colors[0], colors[1]);
    }
    if p.is_empty() {
        Ok(())
    } else {
        Err("excess cell bytes")
    }
}
