//! The rows above a shell's screen, as far as they have been read from its host.
use crate::protocol::{HistoryPage, scrolls};

/// The most rows of one page (`HistoryRequest::valid`).
const PAGE: u32 = 32;
/// Rows of a page that are known already, to see that it belongs to them.
const OVERLAP: u32 = 4;

/// One run of rows without a gap, counted as the host counts them: from the oldest it
/// keeps. More output only adds rows at the end, so the numbers stay, until the host drops
/// its oldest (hundreds at once), the terminal is cleared or another width wraps them anew.
#[derive(Default)]
pub struct Earlier {
    columns: u16,
    start: u32,
    rows: Vec<(String, bool)>,
    /// The last screen: how many rows were above it, and its own first one.
    seen: (u32, Vec<u8>),
    /// The numbers may have moved: a whole page of what is known is compared first.
    doubt: bool,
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

    /// Each new screen passes here. Fewer rows above it, or as many above another first row,
    /// can mean that the host dropped its oldest: it may have printed as many since.
    pub fn saw(&mut self, meta: &[u16; 10], first: &[u8]) {
        let total = above(meta);
        let other = first != self.seen.1;
        self.doubt |= total < self.seen.0 || total == self.seen.0 && other;
        self.seen.0 = total;
        if other {
            self.seen.1 = first.to_vec();
        }
    }

    /// The page to ask for, as the row it ends before and its length, so that the rows from
    /// `top` to the screen with this `meta` become known; `None` if they are.
    pub fn next(&mut self, meta: &[u16; 10], top: u32) -> Option<(u32, u16)> {
        let total = above(meta);
        if total == 0 {
            return None;
        }
        if self.columns != meta[0] || self.end() > total {
            (self.columns, self.rows) = (meta[0], vec![]);
        }
        let before = if self.rows.is_empty() {
            total
        } else if self.doubt {
            self.end()
        } else if self.end() < total {
            total.min(self.end() + PAGE - OVERLAP)
        } else if top < self.start {
            self.end().min(self.start + OVERLAP)
        } else {
            return None;
        };
        Some((before, PAGE as u16))
    }

    /// A page that `next` asked for. Rows that are not what was known at their place mean
    /// that the numbers have moved: what was known is forgotten, never joined to it.
    pub fn take(&mut self, page: &HistoryPage) -> Known {
        self.doubt = false;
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
            return Known {
                fresh: true,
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
            start,
            rows: new,
        }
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
    }
    impl Host {
        fn printed(n: usize) -> Self {
            let rows = (0..n).map(|n| format!("row {n}")).collect();
            Self {
                rows,
                columns: 80,
                mouse: 0,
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
        while let Some(ask) = earlier.next(&host.meta(), top) {
            let known = earlier.take(&host.page(ask));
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
        assert_eq!(Earlier::default().next(&Host::printed(0).meta(), 0), None);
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
        assert!(earlier.next(&host.meta(), 0).is_some());
        read(&mut earlier, &host, 0, &mut shown);
        assert_eq!(shown[..5], all(&host));
    }

    #[test]
    fn rows_that_moved_without_a_change_in_their_number_are_noticed() {
        let (mut earlier, mut host, mut shown) = (Earlier::default(), Host::printed(100), vec![]);
        earlier.saw(&host.meta(), b"row 100");
        read(&mut earlier, &host, 0, &mut shown);
        // The same screen again, or one more row: nothing to doubt.
        earlier.saw(&host.meta(), b"row 100");
        assert_eq!(read(&mut earlier, &host, 0, &mut shown), 0);
        host.rows.push("row 100".into());
        earlier.saw(&host.meta(), b"row 101");
        assert_eq!(read(&mut earlier, &host, 0, &mut shown), 1);
        // A program paints over the first row in place: one look, and nothing is told twice.
        earlier.saw(&host.meta(), b"12:00");
        assert_eq!(read(&mut earlier, &host, 0, &mut shown), 1);
        assert_eq!(shown, all(&host));
        // As many rows were dropped as were printed.
        host.rows.drain(..60);
        host.rows.extend((101..161).map(|n| format!("row {n}")));
        earlier.saw(&host.meta(), b"row 161");
        read(&mut earlier, &host, 0, &mut shown);
        assert_eq!(shown, all(&host));
        // They were dropped and more were printed, with an end that is like the one before.
        for row in &mut host.rows[97..] {
            *row = String::new();
        }
        let mut earlier = Earlier::default();
        read(&mut earlier, &host, 0, &mut shown);
        earlier.saw(&host.meta(), b"");
        host.rows.truncate(40);
        earlier.saw(&host.meta(), b"");
        host.rows.extend((200..257).map(|n| format!("row {n}")));
        host.rows.extend(vec![String::new(); 20]);
        earlier.saw(&host.meta(), b"");
        read(&mut earlier, &host, 0, &mut shown);
        assert_eq!(shown, all(&host));
    }

    #[test]
    fn a_program_that_scrolls_by_itself_has_nothing_above() {
        let host = Host {
            mouse: 3,
            ..Host::printed(100)
        };
        assert_eq!(
            (
                above(&host.meta()),
                Earlier::default().next(&host.meta(), 0)
            ),
            (0, None)
        );
        assert_eq!(above(&Host::printed(100).meta()), 100);
    }
}
