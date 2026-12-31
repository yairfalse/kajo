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
/// Beside an `ERR` that answers an attachment: the terminal is gone, so asking again does not
/// help. An old client does not look at this and asks again.
pub const GONE: u64 = 1;
/// With ACQUIRE: also from a device that has control now. Only for a person who asked for
/// exactly that. A relay that does not know it answers as if it were not there.
pub const TAKE_OVER: &[u8] = b"take-over";
pub const RENEW: u8 = 18;
pub const CAPS: u8 = 19;
pub const PAGE: u8 = 20;
pub const KEY: u8 = 21;
pub const MOUSE: u8 = 22;

/// Whether the program scrolls by itself: it follows the mouse, or it fills the screen.
/// The host keeps no rows of such a program that could be asked for instead.
pub fn scrolls(meta: &[u16; 10]) -> bool {
    meta[9] != 0 || meta[4] == 1
}

/// `MOUSE` for one row turned on the wheel, at a cell counted from one. The owner makes it
/// what the program wants by then, or refuses it.
pub fn wheel(meta: &[u16; 10], earlier: bool, at: [u16; 2]) -> Vec<u8> {
    let mut event = vec![if earlier { 64 } else { 65 }, 0];
    for (cell, most) in at.into_iter().zip([meta[0], meta[1]]) {
        event.extend(cell.clamp(1, most.max(1)).to_le_bytes());
    }
    event
}
pub const PROFILE: &[u8] =
    b"kajo.cells/1:rows,rgb,style,width,grapheme,history,key-v1,mouse-v1,wrap-v1";
/// Asks which capabilities the peer carries (op), and answers with them (frame kind).
pub const FEATURES: u8 = 23;
/// Submits drafted text under a request id; answered by exactly one `RECEIPT`.
pub const SUBMIT: u8 = 24;
/// Reads a terminal away from its running screen, with a selection and a search (op, and the
/// frame kind of each answer). Only between parts of Kajo on the same computer.
pub const LOOK: u8 = 26;
/// Tells what a program says to its tab apart from the screen, now and whenever it changes (op,
/// and the kind of each frame). As local as `LOOK`.
pub const SIGNS: u8 = 27;
/// A whole key, the mouse or the wheel, for the owner to say to the program as that asked. As
/// local as `LOOK`, and only to an owner whose signs say that it takes them.
pub const HAND: u8 = 28;
/// From a viewer: it has every update up to this sequence. From the relay: it listens to
/// that, and lets only so much be on the way unseen.
pub const SEEN: u8 = 29;
/// Several updates in one (frame kind): the first of their sequences, then as `ROWS`. The
/// frame itself has the last.
pub const JOINED: u8 = 30;
/// As the sequence of a `RENEW`: this viewer can say what it has seen. Older relays ignore
/// it there; one that knows it answers `SEEN`.
pub const ASK_SEEN: u64 = 1;
/// What happened to one submission (frame kind).
pub const RECEIPT: u8 = 25;
/// The capability that `SUBMIT` and `RECEIPT` are carried end to end.
pub const RECEIPT_V1: &[u8] = b"receipt-v1";
/// In a FEATURES request: this client can consume a historical receipt
/// even if this use of the same ID has a different byte count.
pub const REPEAT_TOTAL_V1: &[u8] = b"repeat-total-v1";
/// The most text one submission carries: a request's 8 KiB less the request id.
pub const SUBMIT_MAX: usize = 8192 - 8;

/// history-v1 uses PAGE with an exclusive upper row bound. MAX/MAX starts
/// at the newest retained row. Unlike the CLI's 14-byte page, this one
/// carries a ticket and soft wraps, and can never be a control refusal.
pub const HISTORY_V1: &[u8] = b"history-v1";
/// A FEATURES envelope flag. Old relays ignore this field; changing
/// the payload instead would disable their exact repeat-total handshake.
pub const ASK_HISTORY: u64 = 1;
pub const HISTORY_FEATURES: &[u8] = b"receipt-v1,history-v1";
pub const HISTORY_BYTES: usize = 32 * 1024;
#[derive(Clone, Copy, Debug)]
pub struct HistoryRequest {
    pub ticket: u64,
    pub sequence: u64,
    pub before: u32,
    pub limit: u16,
}

#[derive(Debug, PartialEq, Eq)]
pub struct HistoryPage {
    pub sequence: u64,
    pub total: u32,
    pub start: u32,
    pub lines: Vec<String>,
    pub wraps: Vec<bool>,
    // Search context only: never append it to the displayed page.
    pub(crate) continuation: String,
    pub(crate) missing_live: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HistoryError {
    Expired,
    Unavailable,
}

impl HistoryRequest {
    pub fn valid(self) -> bool {
        (1..=32).contains(&self.limit)
            && ((self.sequence == u64::MAX && self.before == u32::MAX)
                || (self.sequence != u64::MAX && (1..=65535).contains(&self.before)))
    }

    pub fn encode(self) -> Vec<u8> {
        let mut b = self.ticket.to_le_bytes().to_vec();
        b.extend(self.sequence.to_le_bytes());
        b.extend(self.before.to_le_bytes());
        b.extend(self.limit.to_le_bytes());
        b
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != 22 {
            return None;
        }
        let q = Self {
            ticket: u64::from_le_bytes(b[..8].try_into().ok()?),
            sequence: u64::from_le_bytes(b[8..16].try_into().ok()?),
            before: u32::from_le_bytes(b[16..20].try_into().ok()?),
            limit: u16::from_le_bytes(b[20..].try_into().ok()?),
        };
        q.valid().then_some(q)
    }

    pub fn range(self, sequence: u64, total: u32) -> Result<std::ops::Range<u32>, HistoryError> {
        if !self.valid() || total > 65535 || sequence == u64::MAX {
            return Err(HistoryError::Unavailable);
        }
        let end = if self.sequence == u64::MAX {
            total
        } else if self.sequence != sequence || self.before > total {
            return Err(HistoryError::Expired);
        } else {
            self.before
        };
        Ok(end.saturating_sub(self.limit.into())..end)
    }

    pub fn failure(self, why: HistoryError) -> Vec<u8> {
        let mut b = self.ticket.to_le_bytes().to_vec();
        b.push(if why == HistoryError::Expired { 1 } else { 2 });
        b
    }

    pub fn read(self, b: &[u8]) -> Result<HistoryPage, HistoryError> {
        use HistoryError::Unavailable;
        if b.len() < 9 || b.len() > HISTORY_BYTES || b[..8] != self.ticket.to_le_bytes() {
            return Err(Unavailable);
        }
        match b[8] {
            1 if b.len() == 9 => return Err(HistoryError::Expired),
            0 if b.len() >= 21 => (),
            _ => return Err(Unavailable),
        }
        let sequence = u64::from_le_bytes(b[9..17].try_into().unwrap());
        let total = u32::from_le_bytes(b[17..21].try_into().unwrap());
        let range = self.range(sequence, total)?;
        let mut page = HistoryPage {
            sequence,
            total,
            start: range.start,
            lines: vec![],
            wraps: vec![],
            continuation: String::new(),
            missing_live: false,
        };
        let mut rest = &b[21..];
        for _ in range {
            if rest.len() < 3 || rest[0] > 1 {
                return Err(Unavailable);
            }
            let n = usize::from(u16::from_le_bytes([rest[1], rest[2]]));
            let line = std::str::from_utf8(rest.get(3..3 + n).ok_or(Unavailable)?)
                .map_err(|_| Unavailable)?;
            if line.chars().any(char::is_control) {
                return Err(Unavailable);
            }
            page.wraps.push(rest[0] == 1);
            page.lines.push(line.to_owned());
            rest = &rest[3 + n..];
        }
        if !rest.is_empty() {
            return Err(Unavailable);
        }
        Ok(page)
    }
}

impl HistoryPage {
    /// A page as a host would send it.
    #[cfg(test)]
    pub(crate) fn plain(sequence: u64, total: u32, start: u32, lines: Vec<String>) -> Self {
        let wraps = vec![false; lines.len()];
        let (continuation, missing_live) = (String::new(), false);
        Self {
            sequence,
            total,
            start,
            lines,
            wraps,
            continuation,
            missing_live,
        }
    }

    pub fn partial(&self) -> bool {
        self.lines.len() != self.total as usize
    }

    /// Literal matches start on physical rows; only known soft wraps
    /// allow a match to continue on the following row.
    pub fn matches(&self, needle: &str) -> Result<Vec<u32>, HistoryError> {
        let mut result = vec![];
        let mut group = String::new();
        let mut offsets = vec![];
        for (i, line) in self.lines.iter().enumerate() {
            offsets.push((group.len(), line.len(), self.start + i as u32));
            group.push_str(line);
            if !self.wraps[i] || i + 1 == self.lines.len() {
                if self.wraps[i] {
                    group.push_str(&self.continuation);
                }
                // One hit per starting row, including overlaps with a
                // match that started on a previous soft-wrapped row.
                for &(at, len, row) in &offsets {
                    if group[at..].find(needle).is_some_and(|p| p < len) {
                        result.push(row);
                    } else if self.wraps[i] && self.missing_live {
                        // Only a proper prefix of the needle ending exactly at
                        // the missing frame can change this row's result.
                        let first = group.len().saturating_sub(needle.len().saturating_sub(1));
                        if (at.max(first)..at + len)
                            .any(|p| needle.as_bytes().starts_with(&group.as_bytes()[p..]))
                        {
                            return Err(HistoryError::Expired);
                        }
                    }
                }
                offsets.clear();
                group.clear();
            }
        }
        Ok(result)
    }
}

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

/// The most bytes a desktop pastes into a shell of its own. A host takes what fits in one
/// request.
pub const LOCAL_PASTE: usize = 16 << 20;

/// `text` as a desktop pastes it. What would act as a key (Ctrl-C, an escape sequence, the
/// end of a bracketed paste) is a space, as in Ghostty, so that the rest still arrives. A
/// line break from Windows is one newline, or it would be Return twice.
pub fn pasteable(text: &[u8]) -> Result<String, &'static str> {
    let text = std::str::from_utf8(text).map_err(|_| "a paste must be UTF-8 text")?;
    let key = |c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t');
    Ok(text.replace("\r\n", "\n").replace(key, " "))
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
    fn history_matches_starting_on_each_row_even_when_they_overlap() {
        let page = HistoryPage {
            sequence: 4,
            total: 17,
            start: 15,
            lines: vec!["界".into(), "界界".into()],
            wraps: vec![true, false],
            continuation: String::new(),
            missing_live: false,
        };
        assert_eq!(page.matches("界界").unwrap(), [15, 16]);
    }

    #[test]
    fn whatever_was_copied_can_be_submitted_once_it_is_pasteable() {
        let every: String = (0..=0x9f).filter_map(char::from_u32).collect();
        let text = pasteable(every.as_bytes()).unwrap();
        assert_eq!(submittable(text.as_bytes()), Ok(()));
        assert_eq!(text.chars().count(), 0xa0);
        assert_eq!(pasteable(b"a\tb\r\n\rc\n").unwrap(), "a\tb\n\rc\n");
        assert_eq!(pasteable(b"x\x1b[201~y").unwrap(), "x [201~y");
        assert!(pasteable(b"\xff\xfe").is_err());
    }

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
