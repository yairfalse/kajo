//! The portable client core: what a client may show for one hosted terminal, decided
//! from the frames it has verified. No I/O, no terminal engine, no painting: the TTY
//! presenter and the headless watcher both feed it, and a phone client would too.
//!
//! The promise it keeps (docs/execution-backbone.md, "Show Live · Read only"): a frame
//! is shown as live only if it is the whole viewport at sequence s followed by exactly
//! the transitions s+1..n received on the current attachment. Anything else leaves the
//! last good grid untouched and labels it last seen.
use crate::{protocol::*, wire};
use std::sync::Arc;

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

impl Status {
    /// The common screen fields for watch and native clients. The caller
    /// sanitizes the diagnostic for its display.
    pub fn fields(&self) -> (&'static str, Option<u64>, Option<&str>) {
        match self {
            Self::Disconnected => ("disconnected", None, None),
            Self::Synchronizing => ("synchronizing", None, None),
            Self::Live { seq } => ("live", Some(*seq), None),
            Self::Ended { seq } => ("ended", Some(*seq), None),
            Self::LastSeen { seq, why } => ("last-seen", Some(*seq), Some(why)),
            Self::Unavailable { why } => ("unavailable", None, Some(why)),
        }
    }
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
    // Created only when a painter asks. Keep one decoded row per position.
    painted: Vec<Option<Arc<PaintedRow>>>,
}

impl Replica {
    pub fn status(&self) -> Status {
        self.status.clone().unwrap_or(Status::Disconnected)
    }
    pub fn grid(&self) -> &wire::View {
        &self.grid
    }
    /// One immutable cut. Unread updates invalidate rows, but never queue
    /// decoded screens. The consumer can build its event after releasing the lock.
    pub fn painted_rows(&mut self) -> Vec<Arc<PaintedRow>> {
        let grid = &self.grid;
        self.painted.resize_with(grid.rows.len(), || None);
        self.painted
            .iter_mut()
            .zip(&grid.rows)
            .map(|(slot, bytes)| {
                Arc::clone(
                    slot.get_or_insert_with(|| {
                        Arc::new(PaintedRow::from_cells(bytes, grid.meta[0]))
                    }),
                )
            })
            .collect()
    }
    /// The host sequence of the whole viewport this attachment started from.
    pub fn first_sequence(&self) -> Option<u64> {
        (!self.grid.rows.is_empty()).then_some(self.bootstrap)
    }
    /// The host sequence of the viewport as it is now.
    pub fn sequence(&self) -> u64 {
        self.seq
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
            self.painted.clear();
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
            ROWS | JOINED => {
                let (first, payload) = match payload.split_first_chunk() {
                    _ if kind == ROWS => (seq, payload),
                    Some((first, rows)) => (u64::from_le_bytes(*first), rows),
                    None => return self.fail("invalid update: no first sequence".into()),
                };
                if self.seq.checked_add(1) != Some(first) || seq < first {
                    return self.fail(format!("update gap: had {}, got {first}", self.seq));
                }
                // `apply` validates the whole update before it changes the grid.
                let changed = match self.grid.apply_tracked(payload) {
                    Ok(rows) => rows,
                    Err(e) => return self.fail(format!("invalid update: {e}")),
                };
                if self.painted.len() != self.grid.rows.len() {
                    self.painted.clear();
                } else {
                    for y in changed.iter() {
                        self.painted[y] = None;
                    }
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
    Rows::collect::<true, false, false>(grid).text
}

/// Each row's cell widths as digits (0 narrow, 1 wide, 2 spacer tail, 3 spacer head).
pub fn widths(grid: &wire::View) -> Vec<String> {
    Rows::collect::<false, true, false>(grid).widths
}

/// A stretch of one row's cells that look alike, for painting: same flags and colours.
/// Either a plain run, one cell per Unicode scalar of `text` (each a narrow, one-scalar
/// grapheme, an empty cell as a space), or one grapheme of `span` cells (wide, or more
/// than one scalar), which a painter must place as a unit.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Run {
    /// The first column.
    pub x: u16,
    pub text: String,
    /// `Some(columns)` for a single grapheme placed as a unit, `None` for a plain run.
    pub span: Option<u16>,
    /// The cell's style flags as the host sends them: bit 0 bold, 1 italic, 2 faint,
    /// 3 blink, 4 inverse, 5 invisible, 6 strikethrough, 7 overline; bits 8 to 10 the
    /// underline style (1 single, 2 double, 3 curly, 4 dotted, 5 dashed).
    /// Bit 15 at column zero means the row soft-wraps to the next one.
    pub flags: u16,
    /// Colour overrides; `None` is the painter's own foreground or background.
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
}

/// Each row as runs, left to right. Cells that show nothing (empty, unstyled, on the
/// default background) and the spacer cells of wide characters have no run.
pub fn runs(grid: &wire::View) -> Vec<Vec<Run>> {
    Rows::collect::<false, false, true>(grid).lines
}

/// Presentations of the same validated grid, decoded together. Watch needs
/// text and widths; the native binding also needs styled runs.
#[derive(Default)]
pub struct Rows {
    pub text: Vec<String>,
    pub widths: Vec<String>,
    pub lines: Vec<Vec<Run>>,
}

pub struct PaintedRow {
    pub text: String,
    pub widths: String,
    pub runs: Vec<Run>,
}

impl PaintedRow {
    /// Visit each painted unit at its host column and width. A run with
    /// a span is indivisible, even when it contains several Unicode scalars.
    pub fn visit_units(&self, mut visit: impl FnMut(&Run, usize, usize, &str)) {
        for run in &self.runs {
            if let Some(span) = run.span {
                visit(run, run.x.into(), span.into(), &run.text);
            } else {
                for (i, c) in run.text.chars().enumerate() {
                    visit(run, run.x as usize + i, 1, c.encode_utf8(&mut [0; 4]));
                }
            }
        }
    }

    pub fn wraps(&self) -> bool {
        self.runs
            .first()
            .is_some_and(|run| run.x == 0 && run.flags & 0x8000 != 0)
    }

    /// Omitted cells leave gaps, not clipboard text. Concealed text is a space for each
    /// character, as the engine has it.
    pub fn copy_columns(&self, columns: std::ops::Range<usize>, continues: bool) -> String {
        if columns.is_empty() {
            return String::new();
        }
        let mut next = columns.start;
        let mut text = String::new();
        self.visit_units(|run, x, width, glyph| {
            if x < columns.end && x + width > columns.start {
                text.extend(std::iter::repeat_n(' ', x.saturating_sub(next)));
                if run.flags & 32 == 0 {
                    text.push_str(glyph);
                } else {
                    text.extend(glyph.chars().map(|_| ' '));
                }
                next = x + width;
            }
        });
        if continues && self.wraps() && columns.end >= self.widths.len() {
            // A blank before a wrap still separates words. A spacer at
            // the right margin for a wide glyph on the next row does not.
            text.extend(
                self.widths
                    .bytes()
                    .skip(next)
                    .filter(|&w| w != b'3')
                    .map(|_| ' '),
            );
        } else {
            text.truncate(text.trim_end_matches(' ').len());
        }
        text
    }

    fn from_cells(bytes: &[u8], columns: u16) -> Self {
        decode_row::<true, true, true>(bytes, columns)
    }

    /// Decode one damaged row of a local execution's validated presentation.
    pub fn at(grid: &wire::View, y: usize) -> Option<Self> {
        grid.rows
            .get(y)
            .map(|row| Self::from_cells(row, grid.meta[0]))
    }
}

fn decode_row<const TEXT: bool, const WIDTHS: bool, const PAINT: bool>(
    row: &[u8],
    cols: u16,
) -> PaintedRow {
    let mut line = String::with_capacity(if TEXT { cols.into() } else { 0 });
    let mut widths = String::with_capacity(if WIDTHS { cols.into() } else { 0 });
    let mut runs: Vec<Run> = Vec::new();
    let mut adjacent = false;
    let _ = wire::read_cells(row, cols, |x, width, flags, g, fg, bg| {
        if WIDTHS {
            widths.push(char::from(b'0' + width));
        }
        let text = if g.is_empty() { " " } else { g };
        if TEXT && width < 2 {
            line.push_str(text);
        }
        if !PAINT || width >= 2 || (g.is_empty() && flags == 0 && bg.is_none()) {
            adjacent = false;
            return;
        }
        // read_cells visits consecutive columns. Skips and indivisible
        // graphemes break a run; never rescan its growing UTF-8 text.
        let unit = width == 1 || text.chars().nth(1).is_some();
        if adjacent
            && !unit
            && let Some(last) = runs.last_mut()
            && (last.flags, last.fg, last.bg) == (flags, fg, bg)
        {
            last.text.push_str(text);
            return;
        }
        adjacent = !unit;
        runs.push(Run {
            x,
            text: text.to_owned(),
            span: unit.then_some(u16::from(width) + 1),
            flags,
            fg,
            bg,
        });
    });

    if TEXT {
        line.truncate(line.trim_end().len());
    }
    PaintedRow {
        text: line,
        widths,
        runs,
    }
}

impl Rows {
    pub fn plain(grid: &wire::View) -> Self {
        Self::collect::<true, true, false>(grid)
    }

    pub fn painted(grid: &wire::View) -> Self {
        Self::collect::<true, true, true>(grid)
    }

    fn collect<const TEXT: bool, const WIDTHS: bool, const PAINT: bool>(grid: &wire::View) -> Self {
        let cols = grid.meta[0];
        let mut rows = Self::default();
        for row in &grid.rows {
            let PaintedRow {
                text: line,
                widths,
                runs,
            } = decode_row::<TEXT, WIDTHS, PAINT>(row, cols);
            if TEXT {
                rows.text.push(line);
            }
            if WIDTHS {
                rows.widths.push(widths);
            }
            if PAINT {
                rows.lines.push(runs);
            }
        }
        rows
    }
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
    fn painted_rows_follow_unread_changes_and_new_attachments() {
        let (mut r, g) = live(5);
        let old = r.painted_rows();
        r.frame(g, ROWS, 6, &frame(&[(0, "ef")])).unwrap();
        r.frame(g, ROWS, 7, &frame(&[(1, "cd")])).unwrap();
        let next = r.painted_rows();
        assert_eq!(next[0].text, "ef");
        assert_eq!(old[0].text, "ab");
        assert!(Arc::ptr_eq(&old[1], &next[1]));
        assert!(r.frame(g, ROWS, 9, &frame(&[(0, "gh")])).is_err());
        assert!(Arc::ptr_eq(&next[0], &r.painted_rows()[0]));
        let fresh = r.attach();
        r.frame(fresh, ROWS, 11, &frame(&[(0, "ij"), (1, "kl")]))
            .unwrap();
        assert_eq!(r.painted_rows()[1].text, "kl");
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
    fn copying_a_soft_wrap_keeps_word_boundaries_but_not_wide_spacers() {
        let grid = styled(&[
            (0, 0x8000, "x", None, None),
            (0, 0, "", None, None),
            (0, 32, "S", None, None),
            (3, 0, "", None, None),
        ]);
        let row = PaintedRow::at(&grid, 0).unwrap();
        assert_eq!(row.copy_columns(0..4, true), "x  ");
        assert_eq!(row.copy_columns(0..4, false), "x");
        assert_eq!(row.copy_columns(0..1, false), "x");
    }

    #[test]
    fn copying_host_columns_keeps_whole_clusters_and_only_visible_text() {
        let grid = styled(&[
            (0, 0x8000, "a", None, None),
            (1, 0, "界", None, None),
            (2, 0, "", None, None),
            (0, 0, "e\u{301}", None, None),
            (0, 0, "", None, None),
            (0, 32, "S", None, None),
            (0, 0, "b", None, None),
            (0, 0, "c", None, None),
            (0, 0, "", None, None),
        ]);
        let row = PaintedRow::at(&grid, 0).unwrap();
        assert!(row.wraps());
        assert_eq!(row.copy_columns(1..2, false), "界");
        assert_eq!(row.copy_columns(2..7, false), "界e\u{301}  b");
        assert_eq!(row.copy_columns(7..9, false), "c");
        assert_eq!(row.copy_columns(3..6, false), "e\u{301}");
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

    /// One row of cells: (width, flags, text, foreground, background).
    type Cell<'a> = (u8, u16, &'a str, Option<[u8; 3]>, Option<[u8; 3]>);
    fn styled(cells: &[Cell]) -> wire::View {
        let mut row = vec![];
        for &(w, flags, g, fg, bg) in cells {
            row.push(w);
            row.extend(flags.to_le_bytes());
            row.extend((g.len() as u16).to_le_bytes());
            row.extend(g.as_bytes());
            for c in [fg, bg] {
                match c {
                    Some(rgb) => {
                        row.push(1);
                        row.extend(rgb)
                    }
                    None => row.push(0),
                }
            }
        }
        let mut v = wire::View::default();
        let cols = cells.len() as u16;
        v.apply(&wire::delta([cols, 1, 0, 0, 0, 0, 0, 0, 0, 0], &[(0, row)]))
            .unwrap();
        v
    }

    #[test]
    fn run_boundaries_follow_cells_not_utf8_bytes_or_invisible_gaps() {
        let grid = styled(&[
            (0, 0, "é", None, None),
            (0, 0, "λ", None, None),
            (0, 0, "", None, None),
            (0, 0, "x", None, None),
            (0, 0, "e\u{301}", None, None),
            (0, 0, "z", None, None),
            (3, 0, "", None, None),
            (0, 0, "q", None, None),
            (0, 0, "", None, None),
        ]);
        assert_eq!(text(&grid), ["éλ xe\u{301}zq"]);
        assert_eq!(widths(&grid), ["000000300"]);
        let lines = runs(&grid);
        let positions: Vec<_> = lines[0]
            .iter()
            .map(|r| (r.x, r.text.as_str(), r.span))
            .collect();
        assert_eq!(
            positions,
            [
                (0, "éλ", None),
                (3, "x", None),
                (4, "e\u{301}", Some(1)),
                (5, "z", None),
                (7, "q", None),
            ]
        );
    }

    #[test]
    fn runs_join_alike_cells_and_place_wide_or_combined_graphemes_as_units() {
        const RED: Option<[u8; 3]> = Some([200, 0, 0]);
        const BLUE: Option<[u8; 3]> = Some([0, 0, 200]);
        let v = styled(&[
            (0, 0, "l", None, None),
            (0, 0, "s", None, None),
            // An empty, unstyled cell shows nothing and breaks the run.
            (0, 0, "", None, None),
            (0, 1, "a", RED, None),
            (0, 1, "b", RED, None),
            // Same look, but a different background: a new run.
            (0, 1, "c", RED, BLUE),
            // An empty cell with a background is painted, as a space.
            (0, 0, "", None, BLUE),
            (1, 0, "界", None, None),
            (2, 0, "", None, None),
            (0, 0, "e\u{301}", None, None),
            // Underlined spaces still show.
            (0, 1 << 8, "", None, None),
            (0, 1 << 8, "", None, None),
            (0, 0, "", RED, None),
        ]);
        let run = |x, text: &str, span, flags, fg, bg| Run {
            x,
            text: text.into(),
            span,
            flags,
            fg,
            bg,
        };
        assert_eq!(
            runs(&v),
            [vec![
                run(0, "ls", None, 0, None, None),
                run(3, "ab", None, 1, RED, None),
                run(5, "c", None, 1, RED, BLUE),
                run(6, " ", None, 0, None, BLUE),
                run(7, "界", Some(2), 0, None, None),
                run(9, "e\u{301}", Some(1), 0, None, None),
                run(10, "  ", None, 1 << 8, None, None),
            ]]
        );
    }
}
