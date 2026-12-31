//! What the user selected. Its ends belong to the text, not to the screen: they move
//! with it when the view scrolls, output arrives or the lines wrap anew.
use crate::engine::{Engine, Tracked};
use std::{collections::VecDeque, io::Result};

/// A row and a column. In a view, rows count from its first one.
type Cell = (usize, usize);

/// What a view shows of the selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Marked {
    /// The first and the last cell in view, if any is.
    pub at: Option<[Cell; 2]>,
    /// There is more of it above or below.
    pub cut: bool,
}

#[derive(Default)]
pub(crate) struct Marks {
    /// The first cells of the views shown last, and their numbers. A viewer points at
    /// what it saw, and output may have moved that since.
    views: VecDeque<(u32, Tracked)>,
    number: u32,
    alternate: bool,
    on: Option<On>,
}

struct On {
    /// Where it began: a cell, a word or a line.
    anchor: [Tracked; 2],
    /// None while the button is down and nothing is selected yet.
    ends: Option<[Tracked; 2]>,
    /// The text of each row that was on the running screen, as it was when last in view.
    /// Rows above that do not change.
    rows: Vec<String>,
    /// The first of these rows, by its distance from the anchor.
    first: isize,
}

impl On {
    fn new(anchor: [Tracked; 2], ends: Option<[Tracked; 2]>) -> Self {
        Self {
            anchor,
            ends,
            rows: Vec::new(),
            first: 0,
        }
    }

    /// The first and the last cell, or None if nothing is selected or it fell out of the
    /// output that is kept.
    fn range(&self, term: &Engine) -> Result<Option<[Cell; 2]>> {
        let Some([from, to]) = &self.ends else {
            return Ok(None);
        };
        Ok(term
            .tracked(from)?
            .zip(term.tracked(to)?)
            .map(<[_; 2]>::from))
    }

    /// Whether other text is selected now than when it was last in view. It need not be in
    /// view now.
    fn changed(&self, term: &Engine) -> Result<bool> {
        let Some([from, to]) = self.range(term)? else {
            return Ok(self.ends.is_some());
        };
        let Some((anchor, _)) = term.tracked(&self.anchor[0])? else {
            return Ok(true);
        };
        // The oldest of them can be gone.
        let first = anchor as isize + self.first;
        let gone = first.min(0).unsigned_abs().min(self.rows.len());
        let first = first.max(0) as usize;
        let rows = &self.rows[gone..];
        let now = term.lines(first, rows.len())?;
        Ok((first..)
            .zip(rows.iter().zip(&now))
            .any(|(y, (old, now))| (from.0..=to.0).contains(&y) && old != now))
    }

    /// Remember the running screen. Only so many of its rows are `shown`, and the others
    /// stay as they were.
    fn remember(&mut self, term: &Engine, shown: usize) -> Result<()> {
        let Some((anchor, _)) = term.tracked(&self.anchor[0])? else {
            return Ok(());
        };
        let top = term.scrolled()?.1;
        let mut rows = term.lines(top, term.screen()?.rows.into())?;
        let first = top as isize - anchor as isize;
        for (i, row) in rows.iter_mut().enumerate().skip(shown) {
            let old = usize::try_from(first + i as isize - self.first).ok();
            if let Some(old) = old.and_then(|i| self.rows.get_mut(i)) {
                *row = std::mem::take(old);
            }
        }
        (self.rows, self.first) = (rows, first);
        Ok(())
    }
}

impl Marks {
    pub const VIEWS: usize = 8;

    /// Cells of one screen mean nothing on the other. Output can switch between them long
    /// before the next view, so whatever uses a selection asks first.
    fn turn(&mut self, term: &Engine) -> Result<()> {
        let alternate = term.screen()?.alternate;
        if alternate != self.alternate {
            self.alternate = alternate;
            self.on = None;
            self.views.clear();
        }
        Ok(())
    }

    /// Whether something is selected, or a selection has begun.
    pub fn any(&self) -> bool {
        self.on.is_some()
    }

    /// The last number of a view. Another reader goes on from there, so that none stands for
    /// two views.
    pub fn number(&mut self) -> &mut u32 {
        &mut self.number
    }

    /// A view that somebody else showed, by its first row now. Its number here.
    pub fn adopt(&mut self, term: &Engine, first: Cell) -> Result<u32> {
        self.turn(term)?;
        self.push(term, first)?;
        Ok(self.number)
    }

    fn push(&mut self, term: &Engine, first: Cell) -> Result<()> {
        self.number = self.number.wrapping_add(1);
        self.views.push_back((self.number, term.track(first)?));
        if self.views.len() > Self::VIEWS {
            self.views.pop_front();
        }
        Ok(())
    }

    /// Begin at two cells of a view, the first and the last of a word or a line with this
    /// text. Without a text nothing is selected until it extends.
    pub fn begin(
        &mut self,
        term: &Engine,
        view: u32,
        at: [Cell; 2],
        text: Option<&str>,
    ) -> Result<()> {
        self.on = None;
        let Some(at) = self.find(term, view, at)? else {
            return Ok(());
        };
        let track = || Ok::<_, std::io::Error>([term.track(at[0])?, term.track(at[1])?]);
        let mut on = On::new(track()?, None);
        if let Some(text) = text {
            let ends = track()?;
            // A viewer can have spaces after the end of a line, and no concealed text.
            let now = term.text(&ends[0], &ends[1])?.unwrap_or_default();
            if now != text.trim_end_matches(' ') {
                return Ok(());
            }
            on.ends = Some(ends);
        }
        on.remember(term, usize::MAX)?;
        self.on = Some(on);
        Ok(())
    }

    /// Select from where it began through two cells of a view, in either direction.
    pub fn extend(&mut self, term: &Engine, view: u32, at: [Cell; 2]) -> Result<()> {
        self.turn(term)?;
        let Some([first, last]) = self.find(term, view, at)? else {
            return Ok(());
        };
        let Some(on) = &mut self.on else {
            return Ok(());
        };
        let (Some(from), Some(to)) = (term.tracked(&on.anchor[0])?, term.tracked(&on.anchor[1])?)
        else {
            self.on = None;
            return Ok(());
        };
        on.ends = Some([term.track(from.min(first))?, term.track(to.max(last))?]);
        Ok(())
    }

    /// Select everything there is.
    pub fn all(&mut self, term: &Engine) -> Result<()> {
        self.turn(term)?;
        let screen = term.screen()?;
        let last = term.scrolled()?.1 + usize::from(screen.rows) - 1;
        let ends = [(0, 0), (last, usize::from(screen.cols) - 1)];
        let track = || Ok::<_, std::io::Error>([term.track(ends[0])?, term.track(ends[1])?]);
        let mut on = On::new(track()?, Some(track()?));
        on.remember(term, usize::MAX)?;
        self.on = Some(on);
        Ok(())
    }

    /// Lines wrap anew at a new width, and rows come down to a higher screen. Ask whether
    /// text changed before that.
    pub fn resized(&mut self, term: &Engine) -> Result<()> {
        self.views.clear();
        if let Some(on) = &mut self.on {
            on.remember(term, usize::MAX)?;
        }
        Ok(())
    }

    pub fn end_if_changed(&mut self, term: &Engine) -> Result<()> {
        self.turn(term)?;
        if let Some(on) = &self.on
            && on.changed(term)?
        {
            self.on = None;
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        self.on = None;
    }

    /// The selected text, with wrapped lines in one piece. None if it is not the text that
    /// was shown.
    pub fn text(&mut self, term: &Engine) -> Result<Option<String>> {
        self.end_if_changed(term)?;
        match self.on.as_ref().and_then(|on| on.ends.as_ref()) {
            Some([from, to]) => term.text(from, to),
            None => Ok(None),
        }
    }

    /// A new view of `shown` rows: its number, and what it shows of the selection. A selection whose own
    /// text changed is gone.
    pub fn show(
        &mut self,
        term: &Engine,
        shown: usize,
        cols: u16,
    ) -> Result<(u32, Option<Marked>)> {
        self.turn(term)?;
        let (up, most) = term.scrolled()?;
        let top = most - up;
        let same = match self.views.back() {
            Some((_, first)) => term.tracked(first)? == Some((top, 0)),
            None => false,
        };
        if !same {
            self.push(term, (top, 0))?;
        }
        self.end_if_changed(term)?;
        let Some(on) = &mut self.on else {
            return Ok((self.number, None));
        };
        let last = top + shown - 1;
        on.remember(term, (last + 1).saturating_sub(most))?;
        let marked = on.range(term)?.map(|[from, to]| Marked {
            at: (from.0 <= last && to.0 >= top).then(|| {
                let end = (last - top, usize::from(cols) - 1);
                let start = if from.0 < top {
                    (0, 0)
                } else {
                    (from.0 - top, from.1)
                };
                [start, if to.0 > last { end } else { (to.0 - top, to.1) }]
            }),
            cut: from.0 < top || to.0 > last,
        });
        Ok((self.number, marked))
    }

    /// A cell of a view that was shown a moment ago, and that view's first row, both as rows
    /// from the oldest one kept.
    pub fn cell(&mut self, term: &Engine, view: u32, at: Cell) -> Result<Option<(Cell, usize)>> {
        self.turn(term)?;
        let found = self.find(term, view, [at, (0, 0)])?;
        Ok(found.map(|[at, first]| (at, first.0)))
    }

    /// Cells of a view that was shown a moment ago, as rows from the oldest one kept.
    fn find(&self, term: &Engine, view: u32, at: [Cell; 2]) -> Result<Option<[Cell; 2]>> {
        let Some((_, first)) = self.views.iter().find(|(number, _)| *number == view) else {
            return Ok(None);
        };
        let Some((top, _)) = term.tracked(first)? else {
            return Ok(None);
        };
        let screen = term.screen()?;
        let last = term.scrolled()?.1 + usize::from(screen.rows) - 1;
        let cell = |(y, x): Cell| ((top + y).min(last), x.min(usize::from(screen.cols) - 1));
        Ok(Some(at.map(cell)))
    }
}

#[cfg(test)]
mod tests {
    use super::Marked;
    use crate::{Direct, Mark, ROW};
    use std::{io::Result, process::Command};

    /// Twenty columns, five rows and `lines` numbered lines.
    fn lines(lines: std::ops::Range<usize>) -> Result<Direct> {
        let mut d = Direct::spawn(Command::new("/bin/cat"))?;
        d.resize(20, 5)?;
        d.keep_rows(5000)?;
        feed(&mut d, lines);
        Ok(d)
    }

    fn feed(d: &mut Direct, lines: std::ops::Range<usize>) {
        for i in lines {
            write(d, &format!("\r\nline {i}"));
        }
    }

    fn write(d: &mut Direct, text: &str) {
        d.engine().feed(text.as_bytes());
    }

    fn see(d: &mut Direct) -> Result<(u32, Option<Marked>)> {
        let shown = d.present()?;
        Ok((shown.view, shown.marked))
    }

    fn list(lines: impl Iterator<Item = usize>) -> Option<String> {
        let lines: Vec<_> = lines.map(|i| format!("line {i}")).collect();
        Some(lines.join("\n"))
    }

    #[test]
    fn a_drag_selects_what_stands_in_its_cells_by_then_but_a_word_only_what_was_shown() -> Result<()>
    {
        for (word, selected) in [(None, Some("LINE 89")), (Some("line 89"), None)] {
            let mut d = lines(0..90)?;
            let (view, _) = see(&mut d)?;
            // The program writes over the row before the press arrives.
            write(&mut d, "\rLINE");
            let at = [(4, 0), if word.is_some() { (4, 6) } else { (4, 0) }];
            let text = word.map(str::to_owned);
            d.mark(Mark::From { view, at, text })?;
            let at = [(4, 6); 2];
            d.mark(Mark::To { view, at })?;
            assert_eq!(d.marked_text()?.as_deref(), selected);
        }
        Ok(())
    }

    #[test]
    fn a_selection_goes_on_above_the_view_and_moves_with_its_text() -> Result<()> {
        let mut d = lines(0..90)?;
        let (view, _) = see(&mut d)?;
        // Lines 85 to 89 are in view. Nothing is selected by a press alone.
        d.mark(Mark::From {
            view,
            at: [(2, 6); 2],
            text: None,
        })?;
        assert_eq!(see(&mut d)?, (view, None));
        assert_eq!(d.marked_text()?, None);
        d.scroll(-40 * ROW)?;
        let (view, _) = see(&mut d)?;
        d.mark(Mark::To {
            view,
            at: [(1, 0); 2],
        })?;
        let all = Marked {
            at: Some([(1, 0), (4, 19)]),
            cut: true,
        };
        assert_eq!(see(&mut d)?, (view, Some(all)));
        assert_eq!(d.marked_text()?, list(46..88));
        // Output below does not move a view that is scrolled up, nor the selection.
        feed(&mut d, 90..100);
        assert_eq!(see(&mut d)?, (view, Some(all)));
        d.scroll(i32::MAX)?;
        let away = Marked {
            at: None,
            cut: true,
        };
        assert_eq!(see(&mut d)?.1, Some(away));
        d.scroll(-10 * ROW - ROW / 2)?;
        let end = Marked {
            at: Some([(0, 0), (3, 6)]),
            cut: true,
        };
        assert_eq!(see(&mut d)?.1, Some(end));
        assert_eq!(d.marked_text()?, list(46..88));
        // The other way from the same place.
        d.scroll(i32::MAX)?;
        let (view, _) = see(&mut d)?;
        d.mark(Mark::To {
            view,
            at: [(4, 19); 2],
        })?;
        assert_eq!(
            d.marked_text()?,
            Some("7\n".to_owned() + &list(88..100).unwrap())
        );
        d.mark(Mark::Clear)?;
        assert_eq!(see(&mut d)?.1, None);
        assert_eq!(d.marked_text()?, None);
        Ok(())
    }

    #[test]
    fn a_press_means_the_text_that_was_shown_there() -> Result<()> {
        let mut d = lines(0..90)?;
        let (view, _) = see(&mut d)?;
        for (more, text) in [(90, list(86..87)), (93, list(86..87)), (120, None)] {
            // Each line that comes is a view of its own.
            for i in more..more + 3 {
                feed(&mut d, i..i + 1);
                see(&mut d)?;
            }
            d.mark(Mark::From {
                view,
                at: [(1, 0), (1, 6)],
                text: list(86..87),
            })?;
            assert_eq!(d.marked_text()?, text, "after {more}");
        }
        Ok(())
    }

    #[test]
    fn only_a_change_to_its_own_rows_ends_a_selection() -> Result<()> {
        let mut d = lines(0..90)?;
        let begin = |d: &mut Direct| -> Result<()> {
            let (view, _) = see(d)?;
            let top = d.engine().scrolled()?.1;
            let text = Some(d.engine().lines(top + 1, 2)?.join("\n"));
            let at = [(1, 0), (2, 6)];
            d.mark(Mark::From { view, at, text })?;
            assert!(see(d)?.1.is_some());
            Ok(())
        };
        begin(&mut d)?;
        write(&mut d, "\x1b[1;1Hother\x1b[4;1Hother");
        assert!(see(&mut d)?.1.is_some());
        write(&mut d, "\x1b[5;1H\r\nmore");
        let up = Marked {
            at: Some([(0, 0), (1, 6)]),
            cut: false,
        };
        assert_eq!(see(&mut d)?.1, Some(up));
        write(&mut d, "\x1b[2;1Hown");
        assert_eq!(see(&mut d)?.1, None);
        assert_eq!(d.marked_text()?, None);
        // Moved and changed at once.
        begin(&mut d)?;
        write(&mut d, "\x1b[3;1Hmine\x1b[5;1H\r\nnext");
        assert_eq!(see(&mut d)?.1, None);
        // Changed while the view was elsewhere.
        for (row, kept) in [(5, true), (3, false)] {
            begin(&mut d)?;
            d.scroll(-20 * ROW)?;
            assert!(see(&mut d)?.1.is_some());
            write(&mut d, &format!("\x1b[{row};1Hlate"));
            assert_eq!(see(&mut d)?.1.is_some(), kept, "row {row}");
            d.scroll(i32::MAX)?;
            assert_eq!(see(&mut d)?.1.is_some(), kept, "row {row}");
        }
        // Rows that were selected for a moment only can change.
        begin(&mut d)?;
        let (view, _) = see(&mut d)?;
        for last in [4, 2] {
            d.mark(Mark::To {
                view,
                at: [(last, 6); 2],
            })?;
            see(&mut d)?;
        }
        write(&mut d, "\x1b[5;1Hfree");
        see(&mut d)?;
        d.mark(Mark::To {
            view,
            at: [(4, 6); 2],
        })?;
        assert!(see(&mut d)?.1.is_some());
        // The other screen has text of its own.
        begin(&mut d)?;
        write(&mut d, "\x1b[?1049h");
        assert_eq!(see(&mut d)?.1, None);
        write(&mut d, "\x1b[?1049l");
        assert_eq!(see(&mut d)?.1, None);
        Ok(())
    }

    #[test]
    fn text_that_changed_out_of_view_is_not_copied() -> Result<()> {
        // A drag from line 88 into what is above, and then a program writes to a row.
        for (row, more, kept) in [
            (4, "", false),
            (1, "", false),
            (5, "", true),
            // Its row is above the running screen by the time anyone looks.
            (
                4,
                "\x1b[5;1H\r\none\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix",
                false,
            ),
            (
                5,
                "\x1b[5;1H\r\none\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix",
                true,
            ),
        ] {
            for shown in [true, false] {
                let mut d = lines(0..90)?;
                let (view, _) = see(&mut d)?;
                d.mark(Mark::From {
                    view,
                    at: [(3, 6); 2],
                    text: None,
                })?;
                see(&mut d)?;
                // The rows below the view are selected only when they are out of view.
                d.mark(Mark::To {
                    view,
                    at: [(0, 0); 2],
                })?;
                d.scroll(-20 * ROW)?;
                let (view, _) = see(&mut d)?;
                d.mark(Mark::To {
                    view,
                    at: [(0, 0); 2],
                })?;
                assert!(see(&mut d)?.1.is_some());
                write(&mut d, &format!("\x1b[{row};1Hrm -rf{more}"));
                if shown {
                    assert_eq!(see(&mut d)?.1.is_some(), kept, "row {row}, {more:?}");
                }
                let text = kept.then(|| list(65..89).unwrap());
                assert_eq!(d.marked_text()?, text, "row {row}, {more:?}, {shown}");
            }
        }
        Ok(())
    }

    #[test]
    fn a_drag_does_not_take_in_what_changed_out_of_view() -> Result<()> {
        for (row, kept) in [(2, false), (5, true)] {
            let mut d = lines(0..90)?;
            let (view, _) = see(&mut d)?;
            d.mark(Mark::From {
                view,
                at: [(3, 6); 2],
                text: None,
            })?;
            see(&mut d)?;
            // The wheel turns while the button is down, and the pointer moves later.
            d.scroll(-20 * ROW)?;
            see(&mut d)?;
            write(&mut d, &format!("\x1b[{row};1Hrm -rf"));
            let (view, marked) = see(&mut d)?;
            assert_eq!(marked, None);
            d.mark(Mark::To {
                view,
                at: [(0, 0); 2],
            })?;
            let text = kept.then(|| list(65..89).unwrap());
            assert_eq!(d.marked_text()?, text, "row {row}");
            assert_eq!(see(&mut d)?.1.is_some(), kept, "row {row}");
        }
        Ok(())
    }

    /// The two are compared when a line or a word is clicked.
    #[test]
    fn a_viewer_has_the_same_text_as_the_engine() -> Result<()> {
        const PIECES: [&str; 28] = [
            "one",
            "two",
            " ",
            "  ",
            "\t",
            "\r\n",
            "\r\n",
            "界",
            "界界",
            "é",
            "e\u{301}",
            "👩\u{200d}💻",
            "🇫🇮",
            "x\u{200b}y",
            "\u{a0}",
            "a longer piece of text here",
            "\x1b[8m",
            "\x1b[8m",
            "\x1b[0m",
            "\x1b[0m",
            "\x1b[44m",
            "\x1b[K",
            "\x1b[7C",
            "\x1b[3D",
            "\x1b[4X",
            "\x1b[A",
            "\x1b[2P",
            "\x1b[3@",
        ];
        let mut d = Direct::spawn(Command::new("/bin/cat"))?;
        d.resize(20, 6)?;
        let mut seed = 7u64;
        let mut any = |n: usize| {
            for (left, by) in [(true, 13), (false, 7), (true, 17)] {
                seed ^= if left { seed << by } else { seed >> by };
            }
            (seed % n as u64) as usize
        };
        let mut same = 0;
        for _ in 0..1000 {
            let count = 3 + any(28);
            let screen: String = (0..count).map(|_| PIECES[any(PIECES.len())]).collect();
            write(&mut d, "\x1bc");
            write(&mut d, &screen);
            let grid = d.present()?.grid;
            let rows: Vec<_> = (0..6)
                .map(|y| crate::view::PaintedRow::at(grid, y).unwrap())
                .collect();
            let mut top = 0;
            for last in 0..rows.len() {
                if rows[last].wraps() && last + 1 < rows.len() {
                    continue;
                }
                let copy = |y: usize| rows[y].copy_columns(0..20, y != last);
                let here: String = (top..=last).map(copy).collect();
                let term = d.engine();
                let first = term.scrolled()?.1;
                let ends = [
                    term.track((first + top, 0))?,
                    term.track((first + last, 19))?,
                ];
                let there = term.text(&ends[0], &ends[1])?.unwrap();
                // To the engine a blank row that wraps is a line of its own.
                let blank = |y: usize| rows[y].copy_columns(0..20, false).is_empty();
                if !(top..last).any(blank) {
                    assert_eq!(here.trim_end_matches(' '), there, "{screen:?}");
                    same += 1;
                }
                top = last + 1;
            }
        }
        assert!(same > 4000, "{same}");
        Ok(())
    }

    #[test]
    fn a_new_size_does_not_hide_a_change() -> Result<()> {
        for (columns, rows) in [(14, 5), (30, 5), (20, 8), (20, 3)] {
            for (row, kept) in [(4, false), (5, true)] {
                let mut d = lines(0..90)?;
                let (view, _) = see(&mut d)?;
                let at = [(3, 6); 2];
                d.mark(Mark::From {
                    view,
                    at,
                    text: None,
                })?;
                d.scroll(-20 * ROW)?;
                let (view, _) = see(&mut d)?;
                let at = [(0, 0); 2];
                d.mark(Mark::To { view, at })?;
                assert!(see(&mut d)?.1.is_some());
                write(&mut d, &format!("\x1b[{row};1Hrm -rf"));
                d.resize(columns, rows)?;
                let text = kept.then(|| list(65..89).unwrap());
                assert_eq!(d.marked_text()?, text, "{columns}x{rows}, row {row}");
            }
            // Or after the new size, before anyone sees that.
            let mut d = lines(0..90)?;
            let (view, _) = see(&mut d)?;
            let (at, text) = ([(3, 0), (3, 6)], list(88..89));
            d.mark(Mark::From { view, at, text })?;
            see(&mut d)?;
            d.resize(columns, rows)?;
            assert_eq!(d.marked_text()?, list(88..89), "{columns}x{rows}");
            write(&mut d, "\x1b[H\x1b[Jother");
            assert_eq!(d.marked_text()?, None, "{columns}x{rows}");
        }
        Ok(())
    }

    #[test]
    fn a_double_click_selects_the_text_that_was_shown_or_nothing() -> Result<()> {
        let mut d = lines(0..90)?;
        for (other, kept) in [("\x1b[2;1Hrm", true), ("\x1b[3;1Hline  8", false)] {
            let (view, _) = see(&mut d)?;
            write(&mut d, other);
            let (at, text) = ([(2, 0), (2, 6)], list(87..88));
            d.mark(Mark::From { view, at, text })?;
            assert_eq!(d.marked_text()?, list(87..88).filter(|_| kept));
            assert_eq!(see(&mut d)?.1.is_some(), kept);
        }
        write(&mut d, "\x1b[H\x1b[Jecho 'a  b'");
        let (view, _) = see(&mut d)?;
        write(&mut d, "\x1b[H\x1b[Jecho 'a b'");
        let (at, text) = ([(0, 0), (0, 10)], Some("echo 'a  b'".to_owned()));
        d.mark(Mark::From { view, at, text })?;
        assert_eq!(d.marked_text()?, None);
        // A viewer's text has spaces for concealed text, and can have some at the end.
        for (line, text) in [
            ("key \x1b[8msecret\x1b[0m end", "key        end"),
            ("\x1b[44mbar\x1b[K\x1b[0m", "bar                 "),
            ("", ""),
        ] {
            write(&mut d, &format!("\x1b[H\x1b[J{line}"));
            let (view, _) = see(&mut d)?;
            let (at, text) = ([(0, 0), (0, 19)], Some(text.to_owned()));
            d.mark(Mark::From { view, at, text })?;
            assert!(see(&mut d)?.1.is_some(), "{line:?}");
        }
        Ok(())
    }

    #[test]
    fn a_row_that_changed_before_it_was_selected_is_copied_as_it_is() -> Result<()> {
        let mut d = lines(0..90)?;
        let (view, _) = see(&mut d)?;
        d.mark(Mark::From {
            view,
            at: [(4, 6); 2],
            text: None,
        })?;
        see(&mut d)?;
        for text in ["one", "two"] {
            write(&mut d, &format!("\x1b[2;1H\x1b[K{text}"));
            see(&mut d)?;
        }
        d.mark(Mark::To {
            view,
            at: [(1, 0); 2],
        })?;
        see(&mut d)?;
        let text = "two\n".to_owned() + &list(87..90).unwrap();
        assert_eq!(d.marked_text()?, Some(text));
        // A window that grows brings rows down to the running screen, where they can change.
        d.scroll(-3 * ROW)?;
        see(&mut d)?;
        d.mark(Mark::All)?;
        see(&mut d)?;
        d.resize(20, 9)?;
        d.scroll(-30 * ROW)?;
        assert!(see(&mut d)?.1.is_some());
        write(&mut d, "\x1b[1;1Hother");
        assert_eq!(d.marked_text()?, None);
        Ok(())
    }

    #[test]
    fn a_wrapped_line_is_one_line_at_every_width() -> Result<()> {
        let mut d = lines(0..3)?;
        write(
            &mut d,
            "\r\nthis line is longer than a row, 界 too   \r\nend",
        );
        d.mark(Mark::All)?;
        let whole = "\nline 0\nline 1\nline 2\nthis line is longer than a row, 界 too\nend";
        for columns in [20, 11, 60] {
            d.resize(columns, 5)?;
            assert!(see(&mut d)?.1.is_some(), "{columns}");
            assert_eq!(d.marked_text()?.unwrap(), whole, "{columns}");
        }
        // It ends when its text is no longer kept.
        d.keep_rows(0)?;
        for i in 0..40 {
            feed(&mut d, i..i + 1);
        }
        assert_eq!(see(&mut d)?.1, None);
        Ok(())
    }

    #[test]
    fn concealed_text_is_not_copied() -> Result<()> {
        let mut d = lines(0..3)?;
        write(&mut d, "\r\nkey \x1b[8msecret\x1b[0m end");
        // Colour 8 is not that style, and other styles can come with it.
        let grey = "\x1b[38;5;8;48;2;8;8;8;58;5;8mgrey";
        write(
            &mut d,
            &format!("\r\n{grey} \x1b[1;4;8;31mhide\x1b[28m end"),
        );
        write(&mut d, "\x1b[0m\r\n[8m stays\r\n\x1b[8mall\x1b[0m\r\nend");
        d.mark(Mark::All)?;
        let text = d.marked_text()?.unwrap();
        let shown = "key        end\ngrey      end\n[8m stays\n\nend";
        assert_eq!(text, format!("\nline 0\nline 1\nline 2\n{shown}"));
        Ok(())
    }

    #[test]
    fn a_copy_has_what_the_cells_show_and_nothing_else() -> Result<()> {
        // Tabs and cursor moves leave cells that nothing was written to.
        for (written, copied) in [
            ("\tmodified:   foo", "        modified:   foo"),
            ("\tnew file:   x", "        new file:   x"),
            (
                "a\x1b[1;30Hb\x1b[2;4Hc",
                &format!("a{}b\n   c", " ".repeat(28)),
            ),
            ("\x1b[31mred\x1b[0m\tplain", "red     plain"),
            // A background with no text on it, to the end of the line and before text.
            ("\x1b[44mbar\x1b[K\x1b[0m\r\nnext", "bar\nnext"),
            ("\x1b[44m\x1b[K\x1b[1;9Hbar\x1b[0m", "        bar"),
            // Links, one of them with a target that is no text.
            (
                "see \x1b]8;;https://example.com/a\x1b\\this\x1b]8;;\x1b\\ now",
                "see this now",
            ),
            ("\x1b]8;id=1;m[0m\x07\tlink\x1b]8;;\x07.", "        link."),
            // What looks like a style is text here, so the rest stays concealed.
            ("\x1b[8mkey\t;0;28mkey\x1b[0m end", "                  end"),
            ("a\r\n\r\n\r\nb", "a\n\n\nb"),
        ] {
            let mut d = Direct::spawn(Command::new("/bin/cat"))?;
            d.resize(40, 5)?;
            write(&mut d, written);
            d.mark(Mark::All)?;
            assert_eq!(d.marked_text()?.unwrap().trim_end(), copied, "{written:?}");
        }
        let mut d = Direct::spawn(Command::new("/bin/cat"))?;
        d.resize(40, 5)?;
        d.engine()
            .feed(b"a \x1b]8;;http://x/\xff\xfe\x1b\\link\x1b]8;;\x1b\\ b");
        d.mark(Mark::All)?;
        assert_eq!(d.marked_text()?.unwrap().trim_end(), "a link b");
        Ok(())
    }

    #[test]
    fn the_other_screen_has_nothing_of_a_selection_even_before_it_is_shown() -> Result<()> {
        let mut d = lines(0..90)?;
        for (there, back) in [("\x1b[?1049h", "\x1b[?1049l"), ("\x1b[?47h", "\x1b[?47l")] {
            d.mark(Mark::All)?;
            assert!(d.marked_text()?.is_some());
            write(&mut d, there);
            assert_eq!(d.marked_text()?, None);
            write(&mut d, back);
            // A drag that began there, with its button still down.
            let (view, _) = see(&mut d)?;
            let at = [(3, 0); 2];
            let text = Some(String::new());
            let from = Mark::From { view, at, text };
            d.mark(from.clone())?;
            write(&mut d, there);
            d.mark(Mark::To { view, at })?;
            assert_eq!(d.marked_text()?, None);
            d.mark(from)?;
            assert_eq!(d.marked_text()?, None);
            // Everything, before the other screen is shown.
            write(&mut d, back);
            see(&mut d)?;
            write(&mut d, there);
            write(&mut d, "full");
            d.mark(Mark::All)?;
            assert!(d.marked_text()?.is_some());
            write(&mut d, back);
            assert_eq!(d.marked_text()?, None);
            see(&mut d)?;
        }
        Ok(())
    }

    #[test]
    fn a_drag_can_scroll_by_parts_of_a_row() -> Result<()> {
        let mut d = lines(0..90)?;
        let (mut view, _) = see(&mut d)?;
        let at = [(2, 6); 2];
        d.mark(Mark::From {
            view,
            at,
            text: None,
        })?;
        for i in 0..200 {
            d.mark(Mark::To {
                view,
                at: [(0, 0); 2],
            })?;
            let shown = see(&mut d)?.1;
            assert!(shown.is_some(), "gone after {i} steps");
            d.scroll(-115)?;
            let shown = see(&mut d)?;
            assert!(shown.1.is_some(), "gone after scroll {i}");
            view = shown.0;
        }
        assert!(d.marked_text()?.unwrap().ends_with("line 86\nline 87"));
        Ok(())
    }
}
