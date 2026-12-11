//! The portable client core: what a client may show for one hosted terminal, decided
//! from the frames it has verified. No I/O, no terminal engine, no painting: the TTY
//! presenter and the headless watcher both feed it, and a phone client would too.
//!
//! The promise it keeps (docs/execution-backbone.md, "Show Live · Read only"): a frame
//! is shown as live only if it is the whole viewport at sequence s followed by exactly
//! the transitions s+1..n received on the current attachment. Anything else leaves the
//! last good grid untouched and labels it last seen.
use crate::{protocol::*, wire};

/// What the client may say about the grid it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// No attachment yet and nothing seen.
    Disconnected,
    /// Attached, waiting for the first whole viewport.
    Synchronizing,
    /// Following the stream: the grid is the host's state at `seq`.
    Live { seq: u64 },
    /// The host ended the stream at `seq`; the grid is its final state.
    Ended { seq: u64 },
    /// The attachment was lost or refused at `seq`; the grid is evidence of the past.
    LastSeen { seq: u64, why: String },
    /// The attachment was lost or refused before any screen arrived.
    Unavailable { why: String },
}

/// Why a frame was not applied. The grid is unchanged in every case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// From an attachment that has since been retired: ignore it.
    Retired,
    /// The attachment broke; reattach for a fresh cut.
    Lost(String),
}

#[derive(Default, Clone)]
pub struct Replica {
    generation: u64,
    /// The current attachment has not yet delivered its whole viewport.
    awaiting: bool,
    status: Option<Status>,
    bootstrap: u64,
    seq: u64,
    updates: u64,
    grid: wire::View,
}

impl Replica {
    pub fn status(&self) -> Status {
        self.status.clone().unwrap_or(Status::Disconnected)
    }
    pub fn grid(&self) -> &wire::View {
        &self.grid
    }
    /// The host sequence of the whole viewport this attachment started from.
    pub fn first_sequence(&self) -> Option<u64> {
        (!self.grid.rows.is_empty()).then_some(self.bootstrap)
    }
    /// Updates applied on top of that viewport.
    pub fn updates(&self) -> u64 {
        self.updates
    }
    /// Begins a new attachment. Frames from any earlier one are refused from now on.
    /// The previous grid stays visible, labelled last seen, until a whole viewport
    /// arrives.
    pub fn attach(&mut self) -> u64 {
        self.generation += 1;
        if matches!(self.status, Some(Status::Live { .. })) {
            self.retire("reattaching".into());
        }
        if self.grid.rows.is_empty() {
            self.status = Some(Status::Synchronizing);
        }
        self.awaiting = true;
        self.generation
    }
    /// The transport for `generation` failed, closed or was refused without an end
    /// from the host. Before the first screen this makes the terminal unavailable.
    pub fn lost(&mut self, generation: u64, why: &str) {
        if generation == self.generation
            && (self.awaiting || matches!(self.status, Some(Status::Live { .. })))
        {
            self.awaiting = false;
            self.retire(why.into());
        }
    }
    /// One frame as read from attachment `generation`.
    pub fn frame(
        &mut self,
        generation: u64,
        kind: u8,
        seq: u64,
        payload: &[u8],
    ) -> Result<(), Refused> {
        if generation != self.generation {
            return Err(Refused::Retired);
        }
        if self.awaiting {
            // Only a whole viewport can start an attachment. A refusal says why.
            if kind == ERR {
                return self.fail(String::from_utf8_lossy(payload).into_owned());
            }
            if kind != ROWS {
                return self.fail(format!("expected a whole viewport, got frame kind {kind}"));
            }
            let mut fresh = wire::View::default();
            if let Err(e) = fresh.apply(payload) {
                return self.fail(format!("invalid initial viewport: {e}"));
            }
            self.grid = fresh;
            self.bootstrap = seq;
            self.seq = seq;
            self.updates = 0;
            self.awaiting = false;
            self.status = Some(Status::Live { seq });
            return Ok(());
        }
        if !matches!(self.status, Some(Status::Live { .. })) {
            return Err(Refused::Retired);
        }
        match kind {
            ROWS => {
                if self.seq.checked_add(1) != Some(seq) {
                    return self.fail(format!("update gap: had {}, got {seq}", self.seq));
                }
                // `apply` validates the whole update before it changes the grid.
                if let Err(e) = self.grid.apply(payload) {
                    return self.fail(format!("invalid update: {e}"));
                }
                self.seq = seq;
                self.updates += 1;
                self.status = Some(Status::Live { seq });
                Ok(())
            }
            END => {
                // An end at the bootstrap cut is valid only if nothing followed it;
                // a live end must be the next sequence.
                let fits = self.seq.checked_add(1) == Some(seq)
                    || (self.seq == self.bootstrap && seq == self.bootstrap);
                if !fits {
                    return self.fail(format!("final update gap: had {}, got {seq}", self.seq));
                }
                // The end keeps its own sequence, as an attachment made after it reports it.
                self.status = Some(Status::Ended { seq });
                Ok(())
            }
            // The owner numbers every view event from 1, so an error at sequence 0 is
            // the relay's: a refused or partly written command, or its own failure. It
            // is not about the view, which ends only when the owner says so (any other
            // error) or when the transport closes, as it does after a relay failure.
            ERR if seq == 0 => Ok(()),
            ERR => self.fail(String::from_utf8_lossy(payload).into_owned()),
            _ => self.fail(format!("unexpected frame kind {kind}")),
        }
    }
    fn fail(&mut self, why: String) -> Result<(), Refused> {
        self.awaiting = false;
        self.retire(why.clone());
        Err(Refused::Lost(why))
    }
    fn retire(&mut self, why: String) {
        // An end from the host stays true: the grid is still that stream's final state.
        if matches!(self.status, Some(Status::Ended { .. })) {
            return;
        }
        self.status = Some(if self.grid.rows.is_empty() {
            Status::Unavailable { why }
        } else {
            Status::LastSeen { seq: self.seq, why }
        });
    }
}

/// The grid as text, one string per row: wide characters once, their spacer cells
/// skipped, empty cells as spaces. For checks and accessibility, not for painting.
pub fn text(grid: &wire::View) -> Vec<String> {
    grid.rows
        .iter()
        .map(|row| {
            let mut line = String::new();
            let _ = wire::read_cells(row, grid.meta[0], |_, width, _, g, _, _| {
                // Ghostty cell widths: 0 narrow, 1 wide, 2 spacer tail, 3 spacer head.
                if width < 2 {
                    line.push_str(if g.is_empty() { " " } else { g });
                }
            });
            line.trim_end().to_owned()
        })
        .collect()
}

/// Each row's cell widths as digits (0 narrow, 1 wide, 2 spacer tail, 3 spacer head).
pub fn widths(grid: &wire::View) -> Vec<String> {
    grid.rows
        .iter()
        .map(|row| {
            let mut w = String::new();
            let _ = wire::read_cells(row, grid.meta[0], |_, width, _, _, _, _| {
                w.push(char::from(b'0' + width.min(9)))
            });
            w
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cell(text: &str) -> Vec<u8> {
        let mut c = vec![0, 0, 0];
        c.extend((text.len() as u16).to_le_bytes());
        c.extend(text.as_bytes());
        c.extend([0, 0]);
        c
    }
    /// A 2x2 grid update; `rows` lists (row, text of its two cells).
    fn frame(rows: &[(u16, &str)]) -> Vec<u8> {
        let rows: Vec<(u16, Vec<u8>)> = rows
            .iter()
            .map(|(y, t)| {
                let mut r = vec![];
                for ch in t.chars().map(String::from) {
                    r.extend(cell(&ch));
                }
                (*y, r)
            })
            .collect();
        wire::delta([2, 2, 0, 0, 0, 0, 0, 0, 0, 0], &rows)
    }
    fn live(start: u64) -> (Replica, u64) {
        let mut r = Replica::default();
        let g = r.attach();
        r.frame(g, ROWS, start, &frame(&[(0, "ab"), (1, "cd")]))
            .unwrap();
        (r, g)
    }

    #[test]
    fn only_a_whole_viewport_starts_an_attachment() {
        let mut r = Replica::default();
        assert_eq!(r.status(), Status::Disconnected);
        let g = r.attach();
        assert_eq!(r.status(), Status::Synchronizing);
        // A row update is not a starting state.
        assert!(r.frame(g, ROWS, 5, &frame(&[(0, "ab")])).is_err());
        assert!(matches!(r.status(), Status::Unavailable { .. }));
        // Nor is any other kind of frame, even one whose payload would be a whole grid.
        let g = r.attach();
        assert!(r.frame(g, END, 5, &frame(&[(0, "ab"), (1, "cd")])).is_err());
        assert!(matches!(r.status(), Status::Unavailable { .. }));
        let g = r.attach();
        r.frame(g, ROWS, 5, &frame(&[(0, "ab"), (1, "cd")]))
            .unwrap();
        assert_eq!(r.status(), Status::Live { seq: 5 });
        assert_eq!(text(r.grid()), ["ab", "cd"]);
    }

    #[test]
    fn consecutive_updates_are_applied_and_a_gap_keeps_the_last_good_grid() {
        let (mut r, g) = live(5);
        r.frame(g, ROWS, 6, &frame(&[(0, "xy")])).unwrap();
        assert_eq!(text(r.grid()), ["xy", "cd"]);
        // 7 was lost: 8 cannot be applied, because 7 may have changed another row.
        let gap = r.frame(g, ROWS, 8, &frame(&[(1, "zz")]));
        assert!(matches!(gap, Err(Refused::Lost(_))));
        assert_eq!(text(r.grid()), ["xy", "cd"]);
        assert!(matches!(r.status(), Status::LastSeen { seq: 6, .. }));
        // Nothing more is applied to a broken attachment.
        assert_eq!(
            r.frame(g, ROWS, 7, &frame(&[(1, "zz")])),
            Err(Refused::Retired)
        );
    }

    #[test]
    fn a_dropped_update_before_the_end_is_not_shown_as_a_final_screen() {
        let (mut r, g) = live(5);
        r.frame(g, ROWS, 6, &frame(&[(0, "xy")])).unwrap();
        // 7 never arrived; the end came as 8.
        assert!(r.frame(g, END, 8, &[]).is_err());
        assert!(matches!(r.status(), Status::LastSeen { seq: 6, .. }));
    }

    #[test]
    fn an_end_must_follow_the_last_update_or_sit_at_the_bootstrap_cut() {
        // Attaching to a stream that already ended: the end comes at the same sequence.
        let (mut r, g) = live(9);
        r.frame(g, END, 9, &[]).unwrap();
        assert_eq!(r.status(), Status::Ended { seq: 9 });
        // A live end is the next sequence.
        let (mut r, g) = live(9);
        r.frame(g, ROWS, 10, &frame(&[(0, "xy")])).unwrap();
        r.frame(g, END, 11, &[]).unwrap();
        // The end keeps its own sequence, the one a later attachment reports.
        assert_eq!(r.status(), Status::Ended { seq: 11 });
        // After an update, an end at the old sequence is not valid.
        let (mut r, g) = live(9);
        r.frame(g, ROWS, 10, &frame(&[(0, "xy")])).unwrap();
        assert!(r.frame(g, END, 10, &[]).is_err());
    }

    #[test]
    fn a_malformed_replacement_row_changes_nothing() {
        let (mut r, g) = live(5);
        let good = r.grid().clone();
        let mut bad = frame(&[(0, "xy")]);
        // Claim a longer row than was sent.
        let at = 20 + 2;
        bad[at..at + 4].copy_from_slice(&999u32.to_le_bytes());
        assert!(r.frame(g, ROWS, 6, &bad).is_err());
        assert_eq!(r.grid(), &good);
        // A row with an escape character in a cell is refused too.
        let (mut r, g) = live(5);
        let mut esc = frame(&[(0, "xy")]);
        let pos = esc.iter().rposition(|&b| b == b'x').unwrap();
        esc[pos] = 0x1b;
        assert!(r.frame(g, ROWS, 6, &esc).is_err());
        assert_eq!(text(r.grid()), ["ab", "cd"]);
    }

    #[test]
    fn frames_from_a_retired_attachment_never_reach_the_new_one() {
        let (mut r, old) = live(5);
        r.lost(old, "route lost");
        assert!(matches!(r.status(), Status::LastSeen { seq: 5, .. }));
        let new = r.attach();
        // Still last seen until the new attachment delivers a whole viewport.
        assert!(matches!(r.status(), Status::LastSeen { .. }));
        // A late frame from the old attachment, even one that would fit.
        assert_eq!(
            r.frame(old, ROWS, 6, &frame(&[(0, "zz")])),
            Err(Refused::Retired)
        );
        assert_eq!(r.frame(old, END, 6, &[]), Err(Refused::Retired));
        r.frame(new, ROWS, 40, &frame(&[(0, "nn"), (1, "mm")]))
            .unwrap();
        assert_eq!(r.status(), Status::Live { seq: 40 });
        assert_eq!(text(r.grid()), ["nn", "mm"]);
        assert_eq!(
            r.frame(old, ROWS, 41, &frame(&[(0, "zz")])),
            Err(Refused::Retired)
        );
        assert_eq!(text(r.grid()), ["nn", "mm"]);
    }

    #[test]
    fn an_error_from_the_host_ends_the_view_with_its_reason() {
        let (mut r, g) = live(5);
        // The owner numbers the event it could not project, so the error comes as 6.
        assert!(
            r.frame(g, ERR, 6, b"cell outside supported projection limits")
                .is_err()
        );
        match r.status() {
            Status::LastSeen { seq: 5, why } => assert!(why.contains("projection")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_error_at_sequence_zero_answers_a_command_and_leaves_the_view_live() {
        // The relay refuses a command with an error at sequence 0. The owner numbers
        // view events from 1, so after the first screen such an error is not about it.
        let (mut r, g) = live(5);
        assert_eq!(r.frame(g, ERR, 0, b"read-only: take control first"), Ok(()));
        assert_eq!(r.status(), Status::Live { seq: 5 });
        r.frame(g, ROWS, 6, &frame(&[(0, "xy")])).unwrap();
        assert_eq!(text(r.grid()), ["xy", "cd"]);
        // Before the first screen the same error refuses the attachment.
        let mut r = Replica::default();
        let g = r.attach();
        assert!(r.frame(g, ERR, 0, b"no such running terminal").is_err());
        assert!(matches!(r.status(), Status::Unavailable { .. }));
    }

    #[test]
    fn a_reattach_starts_only_from_a_whole_viewport_even_at_the_same_size() {
        let (mut r, _) = live(5);
        let g = r.attach();
        // The same 2x2 geometry but only row 0: laid over the old grid, it would show
        // the old row 1 in a screen the host never had.
        assert!(r.frame(g, ROWS, 40, &frame(&[(0, "nn")])).is_err());
        assert_eq!(text(r.grid()), ["ab", "cd"]);
        assert!(matches!(r.status(), Status::LastSeen { seq: 5, .. }));
    }

    #[test]
    fn an_ended_stream_stays_ended_when_a_later_reattach_fails() {
        let (mut r, g) = live(9);
        r.frame(g, END, 9, &[]).unwrap();
        let g = r.attach();
        r.lost(g, "connection lost; execution outcome unknown");
        assert_eq!(r.status(), Status::Ended { seq: 9 });
        let g = r.attach();
        assert!(r.frame(g, ERR, 0, b"no such running terminal").is_err());
        assert_eq!(r.status(), Status::Ended { seq: 9 });
    }

    #[test]
    fn losing_or_refusing_an_attachment_before_its_first_screen_says_why() {
        let mut r = Replica::default();
        let g = r.attach();
        r.lost(g, "no such running terminal");
        assert_eq!(
            r.status(),
            Status::Unavailable {
                why: "no such running terminal".into()
            }
        );
        let g = r.attach();
        assert_eq!(r.status(), Status::Synchronizing);
        assert!(r.frame(g, ERR, 0, b"stale execution incarnation").is_err());
        assert_eq!(
            r.status(),
            Status::Unavailable {
                why: "stale execution incarnation".into()
            }
        );
    }

    #[test]
    fn the_core_reports_where_an_attachment_started_and_how_many_updates_it_applied() {
        let (mut r, g) = live(5);
        assert_eq!((r.first_sequence(), r.updates()), (Some(5), 0));
        r.frame(g, ROWS, 6, &frame(&[(0, "xy")])).unwrap();
        r.frame(g, ROWS, 7, &frame(&[(1, "zz")])).unwrap();
        assert_eq!((r.first_sequence(), r.updates()), (Some(5), 2));
        let g = r.attach();
        r.frame(g, ROWS, 30, &frame(&[(0, "ab"), (1, "cd")]))
            .unwrap();
        assert_eq!((r.first_sequence(), r.updates()), (Some(30), 0));
    }

    #[test]
    fn wide_characters_appear_once_in_the_text() {
        let mut row = vec![];
        for (w, g) in [(1u8, "界"), (2, ""), (0, "e\u{301}")] {
            row.push(w);
            row.extend([0, 0]);
            row.extend((g.len() as u16).to_le_bytes());
            row.extend(g.as_bytes());
            row.extend([0, 0]);
        }
        let mut v = wire::View::default();
        v.apply(&wire::delta([3, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row)]))
            .unwrap();
        assert_eq!(text(&v), ["界e\u{301}"]);
        assert_eq!(widths(&v), ["120"]);
    }
}
