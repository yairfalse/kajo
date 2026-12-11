// KPT1 is a local experimental wire version; integer fields are little endian.
use crate::io::bad;
use std::io::{self, Read, Write};
pub const ID: u8 = 1;
pub const INSPECT: u8 = 2;
pub const B: u8 = 4;
pub const INPUT: u8 = 5;
pub const SIZE: u8 = 6;
pub const STOP: u8 = 7;
pub const INTERRUPT: u8 = 9;
pub const ACQUIRE: u8 = 16;
pub const RELEASE: u8 = 17;
pub const ERR: u8 = 0;
pub const ACK: u8 = 10;

pub const ROWS: u8 = 12;
pub const VT: u8 = 13;
pub const RESIZE: u8 = 14;
pub const END: u8 = 15;
pub const MAX: usize = 4 * 1024 * 1024;
pub struct Req {
    pub op: u8,
    pub inc: [u8; 16],
    pub key: [u8; 32],
    pub data: Vec<u8>,
}
impl Req {
    pub fn read(r: &mut impl Read) -> io::Result<Self> {
        let mut h = [0; 55];
        r.read_exact(&mut h)?;
        if &h[..4] != b"KPT1" {
            return Err(bad("version"));
        }
        let n = u16::from_le_bytes(h[53..55].try_into().unwrap()) as usize;
        if n > 8192 {
            return Err(bad("request over limit"));
        }
        let mut data = vec![0; n];
        r.read_exact(&mut data)?;
        Ok(Self {
            op: h[4],
            inc: h[5..21].try_into().unwrap(),
            key: h[21..53].try_into().unwrap(),
            data,
        })
    }
    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        if self.data.len() > 8192 {
            return Err(bad("request over limit"));
        }
        let mut h = b"KPT1".to_vec();
        h.push(self.op);
        h.extend(self.inc);
        h.extend(self.key);
        h.extend((self.data.len() as u16).to_le_bytes());
        h.extend(&self.data);
        w.write_all(&h)
    }
}
pub fn frame(kind: u8, seq: u64, p: &[u8]) -> Vec<u8> {
    assert!(p.len() <= MAX);
    let mut b = b"KPT1".to_vec();
    b.push(kind);
    b.extend(seq.to_le_bytes());
    b.extend((p.len() as u32).to_le_bytes());
    b.extend(p);
    b
}
pub fn read(r: &mut impl Read) -> io::Result<(u8, u64, Vec<u8>)> {
    read_max(r, MAX)
}
/// Refuses a frame longer than `max` before allocating for it.
pub fn read_max(r: &mut impl Read, max: usize) -> io::Result<(u8, u64, Vec<u8>)> {
    let mut h = [0; 17];
    r.read_exact(&mut h)?;
    if &h[..4] != b"KPT1" {
        return Err(bad("version mismatch"));
    }
    let n = u32::from_le_bytes(h[13..17].try_into().unwrap()) as usize;
    if n > max {
        return Err(bad("oversized response"));
    }
    let mut p = vec![0; n];
    r.read_exact(&mut p)?;
    Ok((h[4], u64::from_le_bytes(h[5..13].try_into().unwrap()), p))
}
pub const RENEW: u8 = 18;
pub const CAPS: u8 = 19;
pub const PAGE: u8 = 20;
pub const KEY: u8 = 21;
pub const MOUSE: u8 = 22;
pub const PROFILE: &[u8] = b"kajo.cells/1:rows,rgb,style,width,grapheme,history,key-v1,mouse-v1";
