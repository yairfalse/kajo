//! The rows above a shell's screen, as far as they have been read from its host.
use crate::protocol::{HistoryPage, scrolls};

/// The most rows of one page (`HistoryRequest::valid`).
const PAGE: u32 = 32;
/// Rows of a page that are known already, to see that it belongs to them.
const OVERLAP: u32 = 4;

/// One run of rows without a gap, counted as the host counts them: from the oldest it
/// keeps. More output only adds rows at the end, so the numbers stay, until the host drops
/// its oldest (hundreds at once), the terminal is cleared or another width wraps them anew.
/// Only this decides whether the rows an app was told are still right (`sure`, `fresh`).
#[derive(Default)]
pub struct Earlier {
    start: u32,
    rows: Vec<(String, bool)>,
    /// The last screen: its width, how many rows were above it, and its own first one.
    seen: (u16, u32, Vec<u8>),
    /// The rows were compared with the host's, and no screen since has scrolled.
    sure: bool,
    /// A screen can have moved the rows since the last page was asked for.
    moved: bool,
}

/// What a page changed: these rows are known now, and after `fresh` only these.
#[derive(Debug, PartialEq, Eq)]
pub struct Known {
    pub fresh: bool,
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

    /// Each new screen passes here. As many rows above another first row can be others: the
    /// host may have dropped its oldest and printed as many since.
    pub fn saw(&mut self, meta: &[u16; 10], first: &[u8]) {
        let (columns, total) = (meta[0], above(meta));
        let other = first != self.seen.2;
        let gone = columns != self.seen.0 || total < self.seen.1;
        if gone {
            self.rows.clear();
        }
        self.moved |= gone || total == self.seen.1 && other;
        self.sure &= !gone && total == self.seen.1 && !other;
        (self.seen.0, self.seen.1) = (columns, total);
        if other {
            self.seen.2 = first.to_vec();
        }
    }

    pub fn sure(&self) -> bool {
        self.sure
    }

    /// The page to ask for, as the row it ends before and its length, so that the rows from
    /// `top` to the last screen become known; `None` if they are.
    pub fn next(&mut self, top: u32) -> Option<(u32, u16)> {
        let total = self.seen.1;
        if total == 0 {
            return None;
        }
        let before = if self.rows.is_empty() {
            total
        } else if self.end() < total {
            total.min(self.end() + PAGE - OVERLAP)
        } else if !self.sure {
            self.end()
        } else if top < self.start {
            self.end().min(self.start + OVERLAP)
        } else {
            return None;
        };
        self.moved = false;
        Some((before, PAGE as u16))
    }

    /// A page that `next` asked for. Rows that are not what was known at their place mean
    /// that the numbers have moved: what was known is forgotten, never joined to it. `None`
    /// where they can have moved since the page was asked for.
    pub fn take(&mut self, page: &HistoryPage) -> Option<Known> {
        if self.moved {
            return None;
        }
        self.sure = true;
        let rows: Vec<_> = page
            .lines
            .iter()
            .cloned()
            .zip(page.wraps.iter().copied())
            .collect();
        let (start, end) = (page.start, page.start + rows.len() as u32);
        let (from, to) = (start.max(self.start), end.min(self.end()));
        let fits = from < to
            && rows[(from - start) as usize..(to - start) as usize]
                == self.rows[(from - self.start) as usize..(to - self.start) as usize];
        if !fits {
            (self.start, self.rows) = (start, rows.clone());
            return Some(Known {
                fresh: true,
                start,
                rows,
            });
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
        Some(Known {
            fresh: false,
            start,
            rows: new,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host with this output above its screen.
    struct Host {
        rows: Vec<String>,
        columns: u16,
        mouse: u16,
        /// The first row of the screen itself.
        first: &'static str,
    }
    impl Host {
        fn printed(n: usize) -> Self {
            let rows = (0..n).map(|n| format!("row {n}")).collect();
            Self {
                rows,
                columns: 80,
                mouse: 0,
                first: "$",
            }
        }
        fn meta(&self) -> [u16; 10] {
            [
                self.columns,
                24,
                0,
                0,
                0,
                1,
                0,
                0,
                self.rows.len() as u16,
                self.mouse,
            ]
        }
        fn page(&self, (before, limit): (u32, u16)) -> HistoryPage {
            let start = before.saturating_sub(limit.into());
            let lines = self.rows[start as usize..before as usize].to_vec();
            HistoryPage::plain(7, self.rows.len() as u32, start, lines)
        }
    }
    /// Reads on until the rows from `top` are known, as an app does, and answers what it
    /// has then with how many pages that took.
    fn read(
        earlier: &mut Earlier,
        host: &Host,
        top: u32,
        shown: &mut Vec<Option<String>>,
    ) -> usize {
        let mut pages = 0;
        earlier.saw(&host.meta(), host.first.as_bytes());
        while let Some(ask) = earlier.next(top) {
            let known = earlier.take(&host.page(ask)).unwrap();
            if known.fresh {
                shown.clear();
            }
            shown.resize(shown.len().max(host.rows.len()), None);
            for (at, (row, _)) in known.rows.into_iter().enumerate() {
                let place = &mut shown[known.start as usize + at];
                assert!(known.fresh || place.is_none(), "row {at} was told twice");
                *place = Some(row);
            }
            pages += 1;
            assert!(pages < 100, "it never ends");
        }
        assert!(earlier.sure() || host.rows.is_empty());
        pages
    }
    fn all(host: &Host) -> Vec<Option<String>> {
        host.rows.iter().cloned().map(Some).collect()
    }

    #[test]
    fn only_what_is_looked_at_is_read_and_each_row_is_told_once() {
        let (mut earlier, host, mut shown) = (Earlier::default(), Host::printed(200), vec![]);
        assert_eq!(read(&mut earlier, &host, 190, &mut shown), 1);
        assert_eq!(shown.iter().flatten().count(), 32);
        assert_eq!(read(&mut earlier, &host, 170, &mut shown), 0);
        // Four rows of each further page are known already.
        assert_eq!(read(&mut earlier, &host, 0, &mut shown), 6);
        assert_eq!(shown, all(&host));
        // A shell that has printed less than a page, and one that has printed nothing.
        let (host, mut shown) = (Host::printed(3), vec![]);
        assert_eq!(read(&mut Earlier::default(), &host, 0, &mut shown), 1);
        assert_eq!(shown, all(&host));
        let mut none = Earlier::default();
        assert_eq!(read(&mut none, &Host::printed(0), 0, &mut shown), 0);
    }

    #[test]
    fn new_output_joins_what_is_known_without_a_gap() {
        let (mut earlier, mut host, mut shown) = (Earlier::default(), Host::printed(50), vec![]);
        read(&mut earlier, &host, 0, &mut shown);
        host.rows.extend((50..150).map(|n| format!("row {n}")));
        assert_eq!(read(&mut earlier, &host, 40, &mut shown), 4);
        assert_eq!(shown, all(&host));
    }

    #[test]
    fn rows_that_have_moved_are_never_joined_to_others() {
        let (mut earlier, mut host, mut shown) = (Earlier::default(), Host::printed(100), vec![]);
        read(&mut earlier, &host, 0, &mut shown);
        // The host dropped its oldest rows and printed more: as many, but others.
        host.rows.drain(..30);
        host.rows.extend((100..140).map(|n| format!("row {n}")));
        read(&mut earlier, &host, 0, &mut shown);
        assert_eq!(shown, all(&host));
        // Cleared, and printed again.
        let host = Host {
            rows: vec!["new".into(); 5],
            ..host
        };
        read(&mut earlier, &host, 0, &mut shown);
        assert_eq!(shown[..5], all(&host));
        // Another width wraps the same number of rows in another way.
        let host = Host {
            rows: vec!["ne".into(); 5],
            columns: 2,
            ..host
        };
        read(&mut earlier, &host, 0, &mut shown);
        assert_eq!(shown[..5], all(&host));
    }

    #[test]
    fn rows_that_moved_without_a_change_in_their_number_are_noticed() {
        let (mut earlier, mut host, mut shown) = (Earlier::default(), Host::printed(100), vec![]);
        read(&mut earlier, &host, 0, &mut shown);
        // The same screen again, or one more row: nothing is compared twice.
        assert_eq!(read(&mut earlier, &host, 0, &mut shown), 0);
        host.rows.push("row 100".into());
        earlier.saw(&host.meta(), host.first.as_bytes());
        assert!(!earlier.sure());
        assert_eq!(read(&mut earlier, &host, 0, &mut shown), 1);
        // A program paints over the first row in place: one look, and nothing is told twice.
        host.first = "12:00";
        earlier.saw(&host.meta(), host.first.as_bytes());
        assert!(!earlier.sure());
        assert_eq!(read(&mut earlier, &host, 0, &mut shown), 1);
        assert_eq!(shown, all(&host));
        // As many rows were dropped as were printed.
        host.rows.drain(..60);
        host.rows.extend((101..161).map(|n| format!("row {n}")));
        host.first = "row 161";
        read(&mut earlier, &host, 0, &mut shown);
        assert_eq!(shown, all(&host));
    }

    #[test]
    fn after_fewer_rows_nothing_told_before_is_built_upon() {
        let (mut earlier, mut host, mut shown) = (Earlier::default(), Host::printed(100), vec![]);
        read(&mut earlier, &host, 0, &mut shown);
        // `less` came and went. The app has dropped its rows too: all are told again.
        let less = Host {
            rows: vec![],
            mouse: 3,
            ..Host::printed(0)
        };
        earlier.saw(&less.meta(), b"");
        assert!(!earlier.sure());
        earlier.saw(&host.meta(), b"$");
        let ask = earlier.next(0).unwrap();
        assert!(earlier.take(&host.page(ask)).unwrap().fresh);
        // A page that was on its way while rows can have moved is of no use.
        for (rows, first) in [(100, "other"), (99, "other"), (100, "more")] {
            let page = host.page(earlier.next(0).unwrap());
            host.rows.resize(rows, "new".into());
            earlier.saw(&host.meta(), first.as_bytes());
            // More output alone moves none.
            assert_eq!(earlier.take(&page).is_some(), first == "more", "{rows}");
        }
    }

    #[test]
    fn a_program_that_scrolls_by_itself_has_nothing_above() {
        let host = Host {
            mouse: 3,
            ..Host::printed(100)
        };
        let mut earlier = Earlier::default();
        earlier.saw(&host.meta(), b"");
        assert_eq!((above(&host.meta()), earlier.next(0)), (0, None));
        assert_eq!(above(&Host::printed(100).meta()), 100);
    }
}
