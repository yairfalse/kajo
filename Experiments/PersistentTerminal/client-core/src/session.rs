//! One ordered attachment. Transport and the editor live in the callers.
use crate::{
    protocol::*,
    submit::{Blocked, Composer},
    view::{Refused, Replica, Status},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Controller,
    Observer,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Transport,
    InvalidStream,
    /// Its machine has no such terminal any more.
    Gone,
    Background,
    Locked,
    Identity,
    Configuration,
    Authorization,
    Final,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    Backoff,
    Foreground,
    Stop,
}
impl Reason {
    pub fn retry(self) -> Retry {
        match self {
            Self::Transport | Self::InvalidStream => Retry::Backoff,
            Self::Background | Self::Locked => Retry::Foreground,
            Self::Gone
            | Self::Identity
            | Self::Configuration
            | Self::Authorization
            | Self::Final => Retry::Stop,
        }
    }
}

pub enum Intent<'a> {
    Control,
    /// Control, also from the device that has it now.
    TakeOver,
    Release,
    Submit {
        id: u64,
        text: &'a [u8],
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Ignore,
    Profile,
    Screen,
    End,
    Role(Role),
    Features,
    Legacy,
    Receipt,
    Refusal(ControlRefusal),
    Page,
    Lost(Reason, String),
}

#[derive(Default)]
pub struct History {
    pub available: bool,
    ticket: u64,
    pending: Option<HistoryRequest>,
    cut: Option<(u64, u32)>,
    prefix: Option<(u32, String, bool)>,
}

// Only the first logical line can continue a retained soft wrap.
fn live_prefix(replica: &Replica) -> Result<String, HistoryError> {
    let mut prefix = String::new();
    let grid = replica.grid();
    for row in &grid.rows {
        let mut wraps = false;
        let mut end = prefix.len();
        crate::wire::read_cells(row, grid.meta[0], |x, width, flags, glyph, _, _| {
            if x == 0 {
                wraps = flags & (1 << 15) != 0;
            }
            if width < 2 {
                let blank = glyph.is_empty() || flags & 32 != 0;
                if prefix.len() < 512 {
                    if blank {
                        prefix.push(' ');
                        if width == 1 {
                            prefix.push(' ');
                        }
                    } else {
                        prefix.push_str(glyph);
                    }
                }
                // Scan through the last cell even after the prefix fills:
                // a later glyph makes preceding spaces significant.
                if !blank && !glyph.trim_end_matches(' ').is_empty() {
                    end = prefix.len();
                }
            }
        })
        .map_err(|_| HistoryError::Unavailable)?;
        if !wraps {
            prefix.truncate(end);
            break;
        }
        if prefix.len() >= 512 {
            break;
        }
    }
    Ok(prefix)
}

impl History {
    pub fn request(
        &mut self,
        older: Option<(u64, u32)>,
        limit: u16,
    ) -> Result<HistoryRequest, &'static str> {
        if !self.available {
            return Err("history unavailable");
        }
        if self.pending.is_some() {
            return Err("history request pending");
        }
        if let Some((seq, before)) = older
            && !self
                .cut
                .is_some_and(|(cut, total)| cut == seq && before <= total)
        {
            return Err("history expired");
        }
        let (sequence, before) = older.unwrap_or((u64::MAX, u32::MAX));
        self.ticket = self.ticket.wrapping_add(1);
        let request = HistoryRequest {
            ticket: self.ticket,
            sequence,
            before,
            limit,
        };
        if !request.valid() {
            return Err("invalid history range");
        }
        if older.is_none() {
            self.cut = None;
            self.prefix = None;
        }
        self.pending = Some(request);
        Ok(request)
    }

    /// A page is on its way.
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    /// The rows before one of those above a live screen, whose sequence and number of
    /// earlier rows are a cut of their own.
    pub fn above(
        &mut self,
        (sequence, total): (u64, u32),
        before: u32,
        limit: u16,
    ) -> Result<HistoryRequest, &'static str> {
        if self.pending.is_none() {
            (self.cut, self.prefix) = (Some((sequence, total)), None);
        }
        self.request(Some((sequence, before)), limit)
    }

    pub fn receive(
        &mut self,
        bytes: &[u8],
        live: Option<&Replica>,
    ) -> Option<Result<HistoryPage, HistoryError>> {
        let request = self.pending.take()?;
        let result = request.read(bytes).and_then(|mut page| {
            if self
                .cut
                .is_some_and(|cut| cut != (page.sequence, page.total))
            {
                return Err(HistoryError::Expired);
            }
            self.cut = Some((page.sequence, page.total));
            if let Some((at, text, missing_live)) = self.prefix.take()
                && request.before == at
                && page.wraps.last() == Some(&true)
            {
                page.continuation = text;
                page.missing_live = missing_live;
            }
            // The matching frame can arrive between browsing a page and
            // searching its predecessor. Keep the known newer rows first.
            if let Some(replica) = live
                && (page.missing_live || page.start + page.lines.len() as u32 == page.total)
                && page.wraps.last() == Some(&true)
            {
                if replica.status() != (Status::Live { seq: page.sequence })
                    || replica.grid().meta[4] != 0
                {
                    // This is still a valid browse. Defer expiry until a
                    // search actually needs the missing part of the wrap.
                    page.missing_live = true;
                } else {
                    page.continuation.push_str(&live_prefix(replica)?);
                    page.missing_live = false;
                }
            }
            // A search term is bounded to 512 UTF-8 bytes. Keep at most
            // that many scalars before the first hard line break.
            let mut prefix = String::new();
            for (line, wrap) in page.lines.iter().zip(&page.wraps) {
                prefix.push_str(line);
                if !wrap || prefix.len() >= 512 {
                    break;
                }
            }
            let continues = page.wraps.iter().all(|w| *w);
            if continues {
                prefix.push_str(&page.continuation);
            }
            self.prefix = Some((
                page.start,
                prefix.chars().take(512).collect(),
                continues && page.missing_live,
            ));
            Ok(page)
        });
        if result.is_err() {
            self.cut = None;
        }
        Some(result)
    }
}

#[derive(Default)]
pub struct Session {
    pub replica: Replica,
    pub history: History,
    pub composer: Composer,
    generation: u64,
    profile: bool,
    awaiting_features: bool,
    role: Option<Role>,
    released: bool,
    closed: bool,
    /// The relay listens to what this viewer has seen, and what it was last told.
    listens: bool,
    told: u64,
}

impl Session {
    pub fn attach(&mut self) -> u64 {
        self.composer.lost("the connection ended before a receipt");
        self.composer.reset_features();
        self.history = History::default();
        self.generation = self.replica.attach();
        self.profile = false;
        self.awaiting_features = false;
        self.closed = false;
        self.role = None;
        self.released = false;
        (self.listens, self.told) = (false, 0);
        self.generation
    }

    /// The newest update, to tell a relay that listens to it: once each.
    pub fn seen(&mut self) -> Option<u64> {
        let Status::Live { seq } = self.replica.status() else {
            return None;
        };
        (self.listens && seq > self.told).then(|| {
            self.told = seq;
            seq
        })
    }

    /// Send this probe before any other command: legacy relays reply with
    /// an untagged command refusal, indistinguishable from a refused resize.
    pub fn asking_features(&mut self) {
        self.awaiting_features = true;
    }

    /// What the relay last acknowledged, not permission to type or renew.
    pub fn acknowledged_role(&self) -> Option<Role> {
        self.role
    }

    /// An already-ended terminal starts with a whole grid too. Its END
    /// precedes the role acknowledgement. A later update also proves that
    /// the initial grid was not the final one.
    pub fn awaiting_confirmation(&self) -> bool {
        self.role.is_none()
            && self.replica.updates() == 0
            && matches!(self.replica.status(), Status::Live { .. })
    }

    pub fn controls(&self) -> bool {
        !self.released
            && self.role == Some(Role::Controller)
            && matches!(self.replica.status(), Status::Live { .. })
    }

    pub fn intent(&mut self, intent: Intent<'_>) -> Result<(u8, Vec<u8>), Blocked> {
        if self.closed {
            return Err(Blocked::Closed);
        }
        match intent {
            Intent::Control | Intent::TakeOver => {
                // Older relays can drop the token without an observer ACK.
                // A new grant must not look like a duplicate of the old one.
                if self.released && self.role == Some(Role::Controller) {
                    self.role = None;
                }
                self.released = false;
                let over = matches!(intent, Intent::TakeOver);
                Ok((ACQUIRE, if over { TAKE_OVER.to_vec() } else { vec![] }))
            }
            Intent::Release => {
                // Still deliver an in-flight grant to settle a cancellation,
                // but never use or renew it after giving control back.
                self.released = true;
                Ok((RELEASE, vec![]))
            }
            Intent::Submit { id, text } => {
                if matches!(self.replica.status(), Status::Ended { .. }) {
                    return Err(Blocked::Ended);
                }
                self.composer.submit(id, text).map(|p| (SUBMIT, p))
            }
        }
    }

    /// Retire the entire generation, not just its grid. Only physical loss
    /// settles a pending submission: END can precede the command's answer.
    pub fn lost(&mut self, generation: u64, reason: Reason, why: &str) -> Event {
        if self.closed || generation != self.generation {
            return Event::Ignore;
        }
        self.closed = true;
        self.history.available = false;
        self.role = None;
        self.replica.lost(generation, why);
        self.composer.lost(why);
        let reason = if matches!(self.replica.status(), Status::Ended { .. }) {
            Reason::Final
        } else {
            reason
        };
        Event::Lost(reason, why.to_owned())
    }

    pub fn frame(&mut self, generation: u64, kind: u8, seq: u64, p: &[u8]) -> Event {
        if generation != self.generation || self.closed {
            return Event::Ignore;
        }
        if !self.profile {
            if kind == CAPS && p == PROFILE {
                self.profile = true;
                return Event::Profile;
            }
            let why = if kind == ERR {
                String::from_utf8_lossy(p)
            } else {
                "incompatible or missing attachment profile".into()
            };
            let reason = if kind == ERR && seq == GONE {
                Reason::Gone
            } else {
                Reason::InvalidStream
            };
            return self.lost(generation, reason, &why);
        }
        match kind {
            ACK => {
                let role = match p {
                    b"controller" if matches!(self.replica.status(), Status::Ended { .. }) => {
                        return Event::Ignore;
                    }
                    b"controller" => Role::Controller,
                    b"observer" => Role::Observer,
                    _ => return Event::Ignore,
                };
                if self.role.replace(role) == Some(role) {
                    return Event::Ignore;
                }
                Event::Role(role)
            }
            FEATURES => {
                self.awaiting_features = false;
                self.history.available = p.split(|v| *v == b',').any(|v| v == HISTORY_V1);
                self.composer.features(p);
                Event::Features
            }
            ERR if seq == 0
                && self.role.is_some()
                && self.awaiting_features
                && ControlRefusal::parse(p) == ControlRefusal::Other =>
            {
                self.awaiting_features = false;
                self.composer.legacy();
                Event::Legacy
            }
            RECEIPT => {
                if self.composer.receipt(p) {
                    Event::Receipt
                } else {
                    Event::Ignore
                }
            }
            PAGE => Event::Page,
            SEEN => {
                self.listens = true;
                Event::Ignore
            }
            _ => match self.replica.frame(generation, kind, seq, p) {
                Err(Refused::Lost(why)) => self.lost(generation, Reason::InvalidStream, &why),
                _ if kind == ERR && seq == 0 => {
                    let code = ControlRefusal::parse(p);
                    if code == ControlRefusal::Lost && self.controls() {
                        // A relay that retired its token first acknowledged
                        // "observer". Without that ACK it may still reject
                        // every ACQUIRE. Reattach rather than reusing it.
                        return self.lost(
                            generation,
                            Reason::InvalidStream,
                            "relay did not confirm release of expired control",
                        );
                    }
                    Event::Refusal(code)
                }
                Err(Refused::Retired) => Event::Ignore,
                Ok(()) if kind == END => Event::End,
                Ok(()) => Event::Screen,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{submit::Shown, wire};

    fn attach(s: &mut Session) -> u64 {
        let g = s.attach();
        let grid = wire::delta(
            [1, 1, 0, 0, 0, 1, 0, 0, 0, 0],
            &[(0, vec![0, 0, 0, 1, 0, b'X', 0, 0])],
        );
        assert_eq!(s.frame(g, CAPS, 0, PROFILE), Event::Profile);
        assert_eq!(s.frame(g, ROWS, 5, &grid), Event::Screen);
        assert_eq!(s.frame(g, ACK, 0, b"observer"), Event::Role(Role::Observer));
        s.frame(g, FEATURES, 0, RECEIPT_V1);
        g
    }

    #[test]
    fn a_profile_without_row_wraps_cannot_supply_a_screen_or_control() {
        let mut s = Session::default();
        let g = s.attach();
        let old = b"kajo.cells/1:rows,rgb,style,width,grapheme,history,key-v1,mouse-v1";
        assert!(matches!(
            s.frame(g, CAPS, 0, old),
            Event::Lost(Reason::InvalidStream, _)
        ));
        assert_eq!(s.frame(g, ACK, 0, b"controller"), Event::Ignore);
        assert!(!s.controls());
    }

    #[test]
    fn a_retired_attachment_cannot_grant_control_or_settle_a_new_send() {
        let mut s = Session::default();
        let old = attach(&mut s);
        s.frame(old, ACK, 0, b"controller");
        s.intent(Intent::Submit {
            id: 7,
            text: b"old",
        })
        .unwrap();
        assert!(matches!(
            s.lost(old, Reason::Transport, "changed"),
            Event::Lost(Reason::Transport, _)
        ));
        let new = attach(&mut s);
        assert!(matches!(s.composer.shown(), Shown::MayHaveBeenSent { .. }));
        assert_eq!(s.frame(old, ACK, 0, b"controller"), Event::Ignore);
        assert!(!s.controls());
        s.frame(new, ACK, 0, b"controller");
        s.intent(Intent::Submit {
            id: 8,
            text: b"new",
        })
        .unwrap();
        let answer = Receipt {
            id: 8,
            outcome: Outcome::Written,
            repeat: false,
            written: 3,
            total: 3,
            why: String::new(),
        }
        .encode();
        assert_eq!(s.frame(old, RECEIPT, 6, &answer), Event::Ignore);
        assert_eq!(s.lost(old, Reason::Transport, "stale"), Event::Ignore);
        assert_eq!(s.composer.shown(), &Shown::Sending);
        assert!(s.controls());
        assert_eq!(s.frame(new, END, 6, &[]), Event::End);
        assert!(!s.controls());
        assert_eq!(s.frame(new, RECEIPT, 6, &answer), Event::Receipt);
        assert_eq!(s.composer.shown(), &Shown::Written { bytes: 3 });
        assert!(matches!(
            s.lost(new, Reason::Transport, "closed"),
            Event::Lost(Reason::Final, _)
        ));
    }

    #[test]
    fn release_stops_control_even_if_the_grant_is_still_on_its_way() {
        for delayed in [false, true] {
            let mut s = Session::default();
            let g = attach(&mut s);
            s.intent(Intent::Control).unwrap();
            if delayed {
                s.intent(Intent::Release).unwrap();
            }
            assert_eq!(
                s.frame(g, ACK, 0, b"controller"),
                Event::Role(Role::Controller)
            );
            if !delayed {
                assert!(s.controls());
                s.intent(Intent::Release).unwrap();
            }
            assert!(!s.controls());
            s.intent(Intent::Control).unwrap();
            assert!(!s.controls());
            assert_eq!(
                s.frame(g, ACK, 0, b"controller"),
                Event::Role(Role::Controller)
            );
            assert!(s.controls());
        }
    }

    #[test]
    fn only_an_attachment_can_be_answered_with_a_terminal_that_is_gone() {
        for (number, reason) in [
            (0, Reason::InvalidStream),
            (GONE, Reason::Gone),
            (2, Reason::InvalidStream),
        ] {
            let mut s = Session::default();
            let g = s.attach();
            assert_eq!(
                s.frame(g, ERR, number, b"why"),
                Event::Lost(reason, "why".into())
            );
        }
        assert_eq!(
            (Reason::Gone.retry(), Reason::InvalidStream.retry()),
            (Retry::Stop, Retry::Backoff)
        );
        // Once attached, the number says nothing.
        let mut s = Session::default();
        let g = attach(&mut s);
        let later = s.frame(g, ERR, GONE, b"no wheel");
        assert!(!matches!(later, Event::Lost(Reason::Gone, _)), "{later:?}");
    }

    #[test]
    fn only_a_tagged_lease_loss_changes_the_role() {
        let mut s = Session::default();
        let g = attach(&mut s);
        s.frame(g, ACK, 0, b"controller");
        s.frame(g, ERR, 0, b"current controller lease required");
        assert!(s.controls());
        let lost = ControlRefusal::Lost.tag("other words");
        assert!(matches!(
            s.frame(g, ERR, 0, lost.as_bytes()),
            Event::Lost(Reason::InvalidStream, _)
        ));
        assert!(!s.controls());
        assert!(matches!(s.replica.status(), Status::LastSeen { .. }));
        assert!(matches!(s.intent(Intent::Control), Err(Blocked::Closed)));

        let g = attach(&mut s);
        s.frame(g, ACK, 0, b"controller");
        assert_eq!(s.frame(g, ACK, 0, b"observer"), Event::Role(Role::Observer));
        assert_eq!(
            s.frame(g, ERR, 0, lost.as_bytes()),
            Event::Refusal(ControlRefusal::Lost)
        );
        assert!(!s.controls());
        assert!(matches!(s.replica.status(), Status::Live { .. }));
        assert_eq!(s.intent(Intent::Control), Ok((ACQUIRE, vec![])));
        let over = Ok((ACQUIRE, TAKE_OVER.to_vec()));
        assert_eq!(s.intent(Intent::TakeOver), over);
    }
}
