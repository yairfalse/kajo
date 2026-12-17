//! The portable client core for submissions: what a client may say happened to text
//! it submitted, decided only from the peer's features and receipts. No I/O.
//!
//! The promise (docs/input-receipts.md): each submission is shown as exactly one of
//! sending, written, partly written, refused, busy, duplicate or "may have been
//! sent", and changes only on evidence. A lost connection never becomes a receipt,
//! and nothing here resends.
use crate::protocol::*;

/// Local decisions, before any request is sent. Never infer one from a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    Closed,
    Ended,
    AwaitingFeatures,
    Unsupported,
    Outstanding,
    Empty,
    TooLong,
    InvalidText(&'static str),
}
impl Blocked {
    pub fn detail(self) -> &'static str {
        match self {
            Self::Closed => "the session is closed",
            Self::Ended => "the terminal has ended",
            Self::AwaitingFeatures => "not yet known whether this host confirms submissions",
            Self::Unsupported => "this terminal's host cannot confirm submissions",
            Self::Outstanding => "a submission is still outstanding",
            Self::Empty => "nothing to submit",
            Self::TooLong => "a submission carries at most 8,184 bytes",
            Self::InvalidText(why) => why,
        }
    }
}

/// What the client may say about its latest submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// Nothing submitted yet.
    Draft,
    /// Submitted; no receipt yet.
    Sending,
    /// Evidence about an older use of this id, never a new write.
    Repeated(Box<Shown>),
    /// Every byte entered the terminal driver. Not that a program read or acted on it.
    Written { bytes: u32 },
    /// Some bytes entered, then it stopped. Never resend the rest.
    Partly { written: u32, of: u32, why: String },
    /// Nothing was written.
    Refused { why: String },
    /// Another submission to this terminal was outstanding; nothing was written.
    Busy { why: String },
    /// The id was used before and its outcome is no longer kept; nothing was written.
    Duplicate { why: String },
    /// No receipt: it may or may not have reached the terminal. Never resent.
    MayHaveBeenSent { why: String },
}

/// Stable receipt fields for both JSON presenters. The wording is never a discriminator.
pub struct Report<'a> {
    pub state: &'static str,
    pub written: Option<u32>,
    pub of: Option<u32>,
    pub why: Option<&'a str>,
    pub repeat: bool,
}
impl Shown {
    pub fn report(&self) -> Report<'_> {
        use Shown::*;
        let (state, written, of, why) = match self {
            Draft => ("unavailable", None, None, None),
            Sending => ("sending", None, None, None),
            Written { bytes } => ("written", Some(*bytes), Some(*bytes), None),
            Partly { written, of, why } => (
                "partly-written",
                Some(*written),
                Some(*of),
                Some(why.as_str()),
            ),
            Busy { why } => ("busy", Some(0), None, Some(why.as_str())),
            Refused { why } => ("refused", Some(0), None, Some(why.as_str())),
            Duplicate { why } => ("duplicate", Some(0), None, Some(why.as_str())),
            MayHaveBeenSent { why } => ("may-have-been-sent", None, None, Some(why.as_str())),
            Repeated(earlier) => {
                return Report {
                    repeat: true,
                    ..earlier.report()
                };
            }
        };
        Report {
            state,
            written,
            of,
            why,
            repeat: false,
        }
    }
}

#[derive(Debug)]
pub struct Composer {
    /// Whether the peer carries receipts; `None` until it says.
    receipts: Option<bool>,
    /// The submission awaiting its receipt: request id and byte count.
    pending: Option<(u64, u32)>,
    shown: Shown,
}

impl Default for Composer {
    fn default() -> Self {
        Self {
            receipts: None,
            pending: None,
            shown: Shown::Draft,
        }
    }
}

impl Composer {
    pub(crate) fn reset_features(&mut self) {
        self.receipts = None;
    }
    pub fn features_known(&self) -> bool {
        self.receipts.is_some()
    }
    pub fn shown(&self) -> &Shown {
        &self.shown
    }
    /// The peer's `FEATURES` answer.
    pub fn features(&mut self, payload: &[u8]) {
        self.receipts = Some(payload.split(|b| *b == b',').any(|f| f == RECEIPT_V1));
    }
    /// The peer refused to say: it predates receipts, so Send stays off.
    pub fn legacy(&mut self) {
        self.receipts = Some(false);
    }
    /// The request data for `SUBMIT`, or why this cannot be submitted now.
    pub fn submit(&mut self, id: u64, text: &[u8]) -> Result<Vec<u8>, Blocked> {
        match self.receipts {
            Some(true) => {}
            Some(false) => return Err(Blocked::Unsupported),
            None => return Err(Blocked::AwaitingFeatures),
        }
        if self.pending.is_some() {
            return Err(Blocked::Outstanding);
        }
        if text.is_empty() {
            return Err(Blocked::Empty);
        }
        if text.len() > SUBMIT_MAX {
            return Err(Blocked::TooLong);
        }
        submittable(text).map_err(Blocked::InvalidText)?;
        self.pending = Some((id, text.len() as u32));
        self.shown = Shown::Sending;
        let mut data = id.to_le_bytes().to_vec();
        data.extend(text);
        Ok(data)
    }
    /// One `RECEIPT` frame. A malformed receipt, or one for any submission but the
    /// outstanding one, changes nothing and returns false.
    pub fn receipt(&mut self, payload: &[u8]) -> bool {
        let (Some(r), Some((id, total))) = (Receipt::decode(payload), self.pending) else {
            return false;
        };
        // A reused id names the old submission, whose length may differ.
        if r.id != id || (!r.repeat && r.total != total) {
            return false;
        }
        self.pending = None;
        let shown = match r.outcome {
            Outcome::Written => Shown::Written { bytes: r.written },
            Outcome::Partly => Shown::Partly {
                written: r.written,
                of: r.total,
                why: r.why,
            },
            Outcome::Refused => Shown::Refused { why: r.why },
            Outcome::Busy => Shown::Busy { why: r.why },
            Outcome::Duplicate => Shown::Duplicate { why: r.why },
            Outcome::Unknown => Shown::MayHaveBeenSent { why: r.why },
        };
        self.shown = if r.repeat {
            Shown::Repeated(Box::new(shown))
        } else {
            shown
        };
        true
    }
    /// The connection ended. A submission without its receipt may have been sent.
    pub fn lost(&mut self, why: &str) {
        if self.pending.take().is_some() {
            self.shown = Shown::MayHaveBeenSent { why: why.into() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ready() -> Composer {
        let mut c = Composer::default();
        c.features(RECEIPT_V1);
        c
    }
    fn receipt(id: u64, outcome: Outcome, written: u32, total: u32) -> Vec<u8> {
        Receipt {
            id,
            outcome,
            repeat: false,
            written,
            total,
            why: "because".into(),
        }
        .encode()
    }

    #[test]
    fn send_is_off_until_the_peer_says_it_carries_receipts() {
        let mut c = Composer::default();
        assert!(c.submit(1, b"ls\n").is_err());
        c.legacy();
        assert!(
            c.submit(1, b"ls\n").is_err(),
            "an old peer never offers Send"
        );
        let mut c = Composer::default();
        c.features(b"");
        assert!(c.submit(1, b"ls\n").is_err());
        assert_eq!(c.shown(), &Shown::Draft);
        let mut c = ready();
        let data = c.submit(7, b"ls\n").unwrap();
        assert_eq!(data[..8], 7u64.to_le_bytes());
        assert_eq!(&data[8..], b"ls\n");
        assert_eq!(c.shown(), &Shown::Sending);
    }

    #[test]
    fn each_outcome_is_shown_as_its_receipt_says() {
        for (outcome, written, shown) in [
            (Outcome::Written, 3, Shown::Written { bytes: 3 }),
            (
                Outcome::Partly,
                1,
                Shown::Partly {
                    written: 1,
                    of: 3,
                    why: "because".into(),
                },
            ),
            (
                Outcome::Refused,
                0,
                Shown::Refused {
                    why: "because".into(),
                },
            ),
            (
                Outcome::Busy,
                0,
                Shown::Busy {
                    why: "because".into(),
                },
            ),
            (
                Outcome::Duplicate,
                0,
                Shown::Duplicate {
                    why: "because".into(),
                },
            ),
            (
                Outcome::Unknown,
                0,
                Shown::MayHaveBeenSent {
                    why: "because".into(),
                },
            ),
        ] {
            let mut c = ready();
            c.submit(9, b"ls\n").unwrap();
            assert!(c.receipt(&receipt(9, outcome, written, 3)));
            assert_eq!(c.shown(), &shown);
        }
    }

    #[test]
    fn only_a_receipt_for_the_outstanding_submission_counts() {
        let mut c = ready();
        // No submission yet: a receipt says nothing.
        assert!(!c.receipt(&receipt(9, Outcome::Written, 3, 3)));
        c.submit(9, b"ls\n").unwrap();
        // Another id, another length, a malformed one: all ignored.
        assert!(!c.receipt(&receipt(8, Outcome::Written, 3, 3)));
        assert!(!c.receipt(&receipt(9, Outcome::Written, 4, 4)));
        assert!(!c.receipt(b"not a receipt"));
        assert_eq!(c.shown(), &Shown::Sending);
        assert!(c.receipt(&receipt(9, Outcome::Written, 3, 3)));
        // A second copy of it changes nothing.
        assert!(!c.receipt(&receipt(9, Outcome::Refused, 0, 3)));
        assert_eq!(c.shown(), &Shown::Written { bytes: 3 });
    }

    #[test]
    fn one_submission_at_a_time() {
        let mut c = ready();
        c.submit(1, b"a\n").unwrap();
        assert!(c.submit(2, b"b\n").is_err());
        c.receipt(&receipt(1, Outcome::Written, 2, 2));
        assert!(c.submit(2, b"b\n").is_ok());
    }

    #[test]
    fn repeated_success_is_historical_even_for_different_text() {
        let mut c = ready();
        c.submit(9, b"new").unwrap();
        let mut earlier = receipt(9, Outcome::Written, 3, 3);
        earlier[9] = 1;
        assert!(c.receipt(&earlier));
        assert_eq!(
            c.shown(),
            &Shown::Repeated(Box::new(Shown::Written { bytes: 3 }))
        );
    }

    #[test]
    fn a_lost_connection_before_the_receipt_may_have_sent_it_and_nothing_is_resent() {
        let mut c = ready();
        c.lost("connection lost");
        assert_eq!(c.shown(), &Shown::Draft, "nothing was outstanding");
        c.submit(1, b"rm -r build\n").unwrap();
        c.lost("connection lost");
        assert_eq!(
            c.shown(),
            &Shown::MayHaveBeenSent {
                why: "connection lost".into()
            }
        );
        // The receipt arriving afterwards, on a retired connection, is not applied.
        assert!(!c.receipt(&receipt(1, Outcome::Written, 12, 12)));
        // A new submission is a new request: the client chooses to send it.
        assert!(c.submit(2, b"ls\n").is_ok());
    }

    #[test]
    fn control_characters_are_not_submitted() {
        let mut c = ready();
        assert!(c.submit(1, b"ls\x03").is_err());
        assert_eq!(c.shown(), &Shown::Draft, "nothing is outstanding");
        assert!(c.submit(1, b"ls\n").is_ok());
    }
    #[test]
    fn empty_and_oversized_text_is_not_submitted() {
        let mut c = ready();
        assert!(c.submit(1, b"").is_err());
        assert!(c.submit(1, &vec![b'x'; SUBMIT_MAX + 1]).is_err());
        assert!(c.submit(1, &vec![b'x'; SUBMIT_MAX]).is_ok());
    }
}
