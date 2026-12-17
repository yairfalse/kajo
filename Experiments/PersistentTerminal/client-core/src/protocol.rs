// KPT1 is a local experimental wire version; integer fields are little endian.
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
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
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
pub const PROFILE: &[u8] =
    b"kajo.cells/1:rows,rgb,style,width,grapheme,history,key-v1,mouse-v1,wrap-v1";
/// Asks which capabilities the peer carries (op), and answers with them (frame kind).
pub const FEATURES: u8 = 23;
/// Submits drafted text under a request id; answered by exactly one `RECEIPT`.
pub const SUBMIT: u8 = 24;
/// What happened to one submission (frame kind).
pub const RECEIPT: u8 = 25;
/// The capability that `SUBMIT` and `RECEIPT` are carried end to end.
pub const RECEIPT_V1: &[u8] = b"receipt-v1";
/// In a FEATURES request: this client can consume a historical receipt
/// even if this use of the same ID has a different byte count.
pub const REPEAT_TOTAL_V1: &[u8] = b"repeat-total-v1";
/// The most text one submission carries: a request's 8 KiB less the request id.
pub const SUBMIT_MAX: usize = 8192 - 8;

/// A discriminator on command ERRs only. Plain diagnostic text is never authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlRefusal {
    Busy,
    Lost,
    Other,
}
impl ControlRefusal {
    pub fn parse(bytes: &[u8]) -> Self {
        match bytes {
            [0x1f, 1, ..] => Self::Busy,
            [0x1f, 2, ..] => Self::Lost,
            _ => Self::Other,
        }
    }
    pub fn tag(self, why: &str) -> String {
        let tag = match self {
            Self::Busy => "\x1f\x01",
            Self::Lost => "\x1f\x02",
            Self::Other => "",
        };
        format!("{tag}{why}")
    }
}

/// Whether `text` may be submitted: UTF-8 text, whose only control characters are
/// newline, carriage return and tab. Anything else (Ctrl-C, escape sequences, a
/// bracketed-paste end marker, DEL, C1) would act as keys rather than text; keys keep
/// their own path (docs/input-receipts.md, decision 4).
pub fn submittable(text: &[u8]) -> Result<(), &'static str> {
    let text = std::str::from_utf8(text).map_err(|_| "a submission must be UTF-8 text")?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(
            "a submission is text: no control characters but newline, return and tab; send keys separately",
        );
    }
    Ok(())
}

/// What happened to one submission. Only `Written` and `Partly` wrote anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing was written: the owner or relay refused it first.
    Refused = 0,
    /// Every byte entered the terminal driver.
    Written = 1,
    /// Some bytes entered, then it stopped; never resend the rest.
    Partly = 2,
    /// Another submission to this attachment is outstanding; nothing was written.
    Busy = 3,
    /// The id was used before and its receipt is no longer kept; nothing was written.
    Duplicate = 4,
    /// The request reached the owner but its answer was lost: it may have been sent.
    Unknown = 5,
}

/// A receipt for one request id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub id: u64,
    pub outcome: Outcome,
    /// A repeat of the receipt for an earlier submission with this id.
    pub repeat: bool,
    pub written: u32,
    pub total: u32,
    /// Untrusted text from the peer: filter it before showing it.
    pub why: String,
}

impl Receipt {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = self.id.to_le_bytes().to_vec();
        b.push(self.outcome as u8);
        b.push(u8::from(self.repeat));
        b.extend(self.written.to_le_bytes());
        b.extend(self.total.to_le_bytes());
        b.extend(self.why.as_bytes().iter().take(1024));
        b
    }
    /// Refuses anything that is not a well-formed receipt: a malformed one says
    /// nothing about what happened.
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < 18 || b.len() > 18 + 1024 || b[9] > 1 {
            return None;
        }
        let outcome = match b[8] {
            0 => Outcome::Refused,
            1 => Outcome::Written,
            2 => Outcome::Partly,
            3 => Outcome::Busy,
            4 => Outcome::Duplicate,
            5 => Outcome::Unknown,
            _ => return None,
        };
        let written = u32::from_le_bytes(b[10..14].try_into().ok()?);
        let total = u32::from_le_bytes(b[14..18].try_into().ok()?);
        let wrote = match outcome {
            Outcome::Written => written == total && total > 0,
            Outcome::Partly => written > 0 && written < total,
            _ => written == 0,
        };
        if !wrote || total as usize > SUBMIT_MAX {
            return None;
        }
        Some(Self {
            id: u64::from_le_bytes(b[..8].try_into().ok()?),
            outcome,
            repeat: b[9] == 1,
            written,
            total,
            why: String::from_utf8_lossy(&b[18..]).into_owned(),
        })
    }
}

#[cfg(test)]
mod text_only {
    use super::*;
    #[test]
    fn only_text_is_submittable_with_newline_return_and_tab() {
        for ok in [
            &b"ls -la\n"[..],
            b"a\tb\r\n",
            "\u{754c}e\u{301}\n".as_bytes(),
        ] {
            assert_eq!(submittable(ok), Ok(()), "{ok:?}");
        }
        for (bad, what) in [
            (&b"rm -r build\x03"[..], "Ctrl-C"),
            (b"\x04", "Ctrl-D"),
            (b"\x1b[201~echo out of the paste\n", "bracketed-paste end"),
            (b":q!\x1b", "escape"),
            (b"x\x7f", "DEL"),
            ("\u{9b}31m".as_bytes(), "C1 CSI"),
            (b"\xff\xfe", "not UTF-8"),
        ] {
            assert!(submittable(bad).is_err(), "{what}");
        }
    }
}
#[cfg(test)]
mod receipts {
    use super::*;
    fn receipt(outcome: Outcome, written: u32, total: u32) -> Receipt {
        Receipt {
            id: 0x0102_0304_0506_0708,
            outcome,
            repeat: false,
            written,
            total,
            why: "the program is not reading".into(),
        }
    }
    #[test]
    fn every_outcome_survives_the_wire() {
        for r in [
            receipt(Outcome::Refused, 0, 9),
            receipt(Outcome::Written, 9, 9),
            receipt(Outcome::Partly, 4, 9),
            receipt(Outcome::Busy, 0, 9),
            receipt(Outcome::Duplicate, 0, 9),
            receipt(Outcome::Unknown, 0, 9),
            Receipt {
                repeat: true,
                ..receipt(Outcome::Written, 9, 9)
            },
        ] {
            assert_eq!(Receipt::decode(&r.encode()), Some(r));
        }
    }
    #[test]
    fn a_receipt_whose_counts_contradict_its_outcome_is_refused() {
        let bad = [
            receipt(Outcome::Written, 4, 9),
            receipt(Outcome::Written, 0, 0),
            receipt(Outcome::Partly, 0, 9),
            receipt(Outcome::Partly, 9, 9),
            receipt(Outcome::Refused, 1, 9),
            receipt(Outcome::Busy, 2, 9),
            receipt(Outcome::Unknown, 9, 9),
        ];
        for r in bad {
            assert_eq!(Receipt::decode(&r.encode()), None, "{r:?}");
        }
        let mut b = receipt(Outcome::Written, 9, 9).encode();
        b[8] = 6;
        assert_eq!(Receipt::decode(&b), None, "unknown outcome");
        let mut b = receipt(Outcome::Written, 9, 9).encode();
        b[9] = 2;
        assert_eq!(Receipt::decode(&b), None, "unknown flag");
        assert_eq!(Receipt::decode(&[0; 17]), None, "short");
    }
}
