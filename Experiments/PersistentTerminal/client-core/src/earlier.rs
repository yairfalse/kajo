//! The rows above a shell's screen, as far as they have been read from its host.
use crate::protocol::{HISTORY_BYTES, HistoryPage, scrolls};

/// How many rows of this width to ask for: at most 32 (`HistoryRequest::valid`), and no more
/// than one answer holds when each cell is a character of four bytes.
pub fn page(columns: u16) -> u32 {
    ((HISTORY_BYTES as u32 - 21) / (3 + 4 * u32::from(columns))).min(32)
}

/// One run of rows without a gap, counted as the host counts them: from the oldest it
/// keeps. More output only adds rows at the end, so the numbers stay, until the host drops
/// its oldest (hundreds at once), the terminal is cleared or another width wraps them anew.
/// Their number does not tell: as many can have been printed since, and like ones. So they
/// are kept only while a person reads them (`anew`), and compared as that goes on.
#[derive(Default)]
pub struct Earlier {
    start: u32,
    rows: Vec<(String, bool)>,
    /// The states in which the oldest and the newest of them were compared. The one says
    /// nothing about the other.
    compared: (u64, u64),
    /// The last screen: its state, its width and how many rows are above it.
    seen: (u64, u16, u32),
}

/// What a page changed: these rows are known now, and after `fresh` only these.
#[derive(Debug, PartialEq, Eq)]
pub struct Known {
    pub fresh: bool,
    /// They were compared up to the screen of the page's state.
    pub newest: bool,
    pub start: u32,
    pub rows: Vec<(String, bool)>,
}

/// How many rows there are above a screen. None above a program that scrolls by itself.
pub fn above(meta: &[u16; 10]) -> u32 {
    if scrolls(meta) { 0 } else { meta[8].into() }
}

impl Earlier {
    fn end(&self) -> u32 {
        self.start + self.rows.len() as u32
    }

    /// Each new screen passes here.
    pub fn saw(&mut self, sequence: u64, meta: &[u16; 10]) {
        let (columns, total) = (meta[0], above(meta));
        if columns != self.seen.1 || total < self.seen.2 {
            self.rows.clear();
        }
        self.seen = (sequence, columns, total);
    }

    /// The page to ask for, as the row it ends before and its length, so that the rows from
    /// `top` to the last screen become known and fit to it; `None` if they do. An app that
    /// holds none, as before each reading, starts `anew`. An end that was compared in another
    /// state is compared again by half a page, while the other half goes on, first to what is
    /// looked at: output without a pause does not hold up the reading.
    pub fn next(&mut self, top: u32, anew: bool) -> Option<(u32, u16)> {
        let (sequence, columns, total) = self.seen;
        let page = page(columns);
        let (oldest, newest) = (self.compared.0 == sequence, self.compared.1 == sequence);
        let overlap = |right| if right { 1 } else { page / 2 };
        if anew || self.end() > total {
            self.rows.clear();
        }
        let before = if total == 0 {
            return None;
        } else if self.rows.is_empty() {
            total
        } else if top < self.start {
            self.end().min(self.start + overlap(oldest))
        } else if self.end() < total {
            total.min(self.end() + page - overlap(newest))
        } else if !newest {
            total
        } else {
            return None;
        };
        Some((before, page as u16))
    }

    /// A page that `next` asked for. Rows that are not what was known at their place mean
    /// that the numbers have moved: what was known is forgotten, never joined to it. So do
    /// rows that are all alike, as blank ones, since they would fit anywhere.
    pub fn take(&mut self, page: &HistoryPage) -> Known {
        let rows: Vec<_> = page
            .lines
            .iter()
            .cloned()
            .zip(page.wraps.iter().copied())
            .collect();
        let (start, end) = (page.start, page.start + rows.len() as u32);
        let (from, to) = (start.max(self.start), end.min(self.end()));
        let newest = end == page.total;
        let reaches = (start <= self.start, end >= self.end());
        let right = reaches.0 && self.compared.0 == page.sequence
            || reaches.1 && self.compared.1 == page.sequence;
        let fits = from < to && {
            let both = &rows[(from - start) as usize..(to - start) as usize];
            both == &self.rows[(from - self.start) as usize..(to - self.start) as usize]
                && (right || both.iter().any(|row| row != &both[0]))
        };
        if !fits || reaches.0 {
            self.compared.0 = page.sequence;
        }
        if !fits || reaches.1 {
            self.compared.1 = page.sequence;
        }
        if !fits {
            (self.start, self.rows) = (start, rows.clone());
            return Known {
                fresh: true,
                newest,
                start,
                rows,
            };
        }
        // The page reaches beyond what was known at one of its ends, never at both.
        let (start, new) = if start < self.start {
            let new = rows[..(self.start - start) as usize].to_vec();
            self.rows.splice(..0, new.iter().cloned());
            self.start = start;
            (start, new)
        } else {
            let (at, new) = (self.end(), rows[(to - start) as usize..].to_vec());
            self.rows.extend(new.iter().cloned());
            (at, new)
        };
        Known {
            fresh: false,
            newest,
            start,
            rows: new,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host with this output above its screen, and an app that reads it.
    struct Lab {
        sequence: u64,
        columns: u16,
        mouse: u16,
        rows: Vec<String>,
        earlier: Earlier,
        shown: Vec<Option<String>>,
    }
    fn printed(rows: std::ops::Range<usize>) -> Vec<String> {
        rows.map(|n| format!("row {n}")).collect()
    }
    impl Lab {
        fn new(rows: Vec<String>) -> Self {
            Self {
                sequence: 1,
                columns: 80,
                mouse: 0,
                rows,
                earlier: Earlier::default(),
                shown: vec![],
            }
        }
        /// The terminal has changed, and its new screen has come.
        fn screen(&mut self) {
            self.sequence += 1;
            self.saw();
        }
        fn saw(&mut self) {
            let total = self.rows.len() as u16;
            let meta = [self.columns, 24, 0, 0, 0, 1, 0, 0, total, self.mouse];
            self.earlier.saw(self.sequence, &meta);
        }
        fn page(&self, (before, limit): (u32, u16)) -> HistoryPage {
            let start = before.saturating_sub(limit.into());
            let lines = self.rows[start as usize..before as usize].to_vec();
            HistoryPage::plain(self.sequence, self.rows.len() as u32, start, lines)
        }
        fn ask(&mut self, top: u32) -> HistoryPage {
            let ask = self.earlier.next(top, false).unwrap();
            self.page(ask)
        }
        fn take(&mut self, page: &HistoryPage) -> Known {
            let known = self.earlier.take(page);
            if known.fresh {
                self.shown.clear();
            }
            // A page can come from a state with more rows than there are now.
            let end = known.start as usize + known.rows.len();
            self.shown.resize(self.shown.len().max(end), None);
            for (at, (row, _)) in known.rows.iter().enumerate() {
                let place = &mut self.shown[known.start as usize + at];
                assert!(known.fresh || place.is_none(), "row {at} was told twice");
                *place = Some(row.clone());
            }
            known
        }
        /// Reads on until the rows from `top` are known, as an app does: in how many pages.
        fn read(&mut self, top: u32) -> usize {
            self.saw();
            for pages in 0..100 {
                let Some(ask) = self.earlier.next(top, false) else {
                    return pages;
                };
                self.take(&self.page(ask));
            }
            panic!("it never ends");
        }
        fn all_right(&self) {
            let all: Vec<_> = self.rows.iter().cloned().map(Some).collect();
            assert_eq!(self.shown, all);
        }
    }

    #[test]
    fn only_what_is_looked_at_is_read_and_each_row_is_told_once() {
        let mut lab = Lab::new(printed(0..200));
        assert_eq!(lab.read(190), 1);
        assert_eq!(lab.shown.iter().flatten().count(), 32);
        assert_eq!(lab.read(170), 0);
        // One row of each further page is known already.
        assert_eq!(lab.read(0), 6);
        lab.all_right();
        assert_eq!(lab.read(0), 0);
        // A shell that has printed less than a page, and one that has printed nothing.
        let mut lab = Lab::new(printed(0..3));
        assert_eq!(lab.read(0), 1);
        lab.all_right();
        assert_eq!(Lab::new(vec![]).read(0), 0);
    }

    #[test]
    fn a_wide_screen_is_read_in_pages_that_fit_into_one_answer() {
        for (columns, most) in [(80, 32), (255, 32), (256, 31), (512, 15)] {
            let mut lab = Lab::new(printed(0..100));
            lab.columns = columns;
            lab.saw();
            let (_, rows) = lab.earlier.next(0, true).unwrap();
            let bytes = 21 + usize::from(rows) * (3 + 4 * usize::from(columns));
            assert!(rows == most && bytes <= HISTORY_BYTES, "{columns}: {rows}");
            lab.read(0);
            lab.all_right();
        }
    }

    #[test]
    fn new_output_joins_what_is_known_without_a_gap() {
        let mut lab = Lab::new(printed(0..50));
        lab.read(0);
        lab.rows.extend(printed(50..150));
        lab.screen();
        assert_eq!(lab.read(40), 4);
        lab.all_right();
        // Output without a pause: a screen before each page, and still both ends go on.
        let mut lab = Lab::new(printed(0..200));
        lab.read(190);
        for n in 200..220 {
            lab.rows.push(format!("row {n}"));
            lab.screen();
            let page = lab.ask(0);
            assert!(!lab.take(&page).fresh);
        }
        assert_eq!((lab.earlier.start, lab.earlier.end()), (0, 220));
        lab.all_right();
    }

    #[test]
    fn rows_that_have_moved_are_never_joined_to_others() {
        let mut lab = Lab::new(printed(0..100));
        lab.read(0);
        // Any new screen: one page is compared, and nothing is told twice.
        lab.screen();
        assert_eq!(lab.read(0), 1);
        lab.all_right();
        // The host dropped its oldest and printed as many since, or more. Its screen can
        // look as it did.
        for more in [60, 70, 110] {
            let from = lab.rows.len();
            lab.rows.drain(..60);
            lab.rows
                .extend((0..more).map(|n| format!("{more}: {from} {n}")));
            lab.screen();
            lab.read(0);
            lab.all_right();
        }
        // Blank rows would fit anywhere, in any number.
        for blank in [16, 20, 40] {
            let mut lab = Lab::new(printed(0..100));
            lab.rows.extend(vec![String::new(); blank]);
            lab.read(0);
            let others = (0..100).map(|n| format!("other {n}"));
            lab.rows.splice(..100, others);
            lab.rows.extend(vec![String::new(); 30]);
            lab.screen();
            lab.read(0);
            lab.all_right();
        }
        // A program that writes in place, or a cursor that moves, while a page is on its way.
        lab.screen();
        let page = lab.ask(0);
        lab.screen();
        lab.take(&page);
        assert_eq!(lab.read(0), 1, "it was compared in an older state");
    }

    #[test]
    fn each_reading_starts_anew() {
        let mut lab = Lab::new(printed(0..100));
        lab.read(0);
        // The same command again, in as many rows: its first and last ones are the same.
        for row in &mut lab.rows[40..60] {
            *row = format!("other {row}");
        }
        lab.screen();
        let ask = lab.earlier.next(0, true).unwrap();
        let page = lab.page(ask);
        assert!(lab.take(&page).fresh);
        lab.read(0);
        lab.all_right();
        // Within one reading, rows further up say nothing about those next to the screen.
        let mut lab = Lab::new(printed(0..200));
        lab.read(150);
        lab.rows[199] = "other".into();
        lab.screen();
        let page = lab.ask(100);
        let known = lab.take(&page);
        assert!(!known.fresh && !known.newest);
        lab.read(100);
        assert_eq!(lab.shown[199].as_deref(), Some("other"));
        // Nor do those next to the screen about the ones further up: here only the oldest
        // known row is as it was.
        let mut lab = Lab::new(printed(0..200));
        lab.read(150);
        let oldest = lab.earlier.start as usize;
        for row in &mut lab.rows[oldest + 1..160] {
            *row = format!("other {row}");
        }
        lab.screen();
        assert_eq!(lab.read(150), 1);
        let page = lab.ask(0);
        assert!(lab.take(&page).fresh);
        lab.read(0);
        lab.all_right();
    }

    #[test]
    fn after_fewer_rows_or_another_width_all_is_told_again() {
        let mut lab = Lab::new(printed(0..100));
        lab.read(0);
        // `less` comes and goes. The app may have dropped its rows as well.
        lab.mouse = 3;
        lab.screen();
        assert_eq!((lab.earlier.seen.2, lab.read(0)), (0, 0));
        lab.mouse = 0;
        lab.screen();
        let page = lab.ask(0);
        assert!(lab.take(&page).fresh);
        lab.read(0);
        lab.all_right();
        // Cleared while a page is on its way, which then counts more rows than there are.
        lab.screen();
        let page = lab.ask(0);
        lab.rows = printed(500..505);
        lab.screen();
        lab.take(&page);
        lab.read(0);
        lab.all_right();
        // Another width wraps the same number of rows in another way.
        let mut lab = Lab::new(vec!["ab".into(), "cd".into(), "cd".into()]);
        lab.read(0);
        lab.columns = 2;
        lab.screen();
        let page = lab.ask(0);
        assert!(lab.take(&page).fresh);
    }
}
