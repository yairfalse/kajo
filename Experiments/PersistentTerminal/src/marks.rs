//! What the user selected. Its ends belong to the text, not to the screen: they move
//! with it when the view scrolls, output arrives or the lines wrap anew.
use crate::{
    engine::{Engine, Tracked},
    wire::View,
};
use std::{
    collections::{BTreeMap, VecDeque},
    io::Result,
};

/// A row and a column. In a view, rows count from its first one.
type Cell = (usize, usize);

/// What a view shows of the selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
    columns: u16,
    alternate: bool,
    on: Option<On>,
}

struct On {
    /// Where it began: a cell, a word or a line.
    anchor: [Tracked; 2],
    /// None while the button is down and nothing is selected yet.
    ends: Option<[Tracked; 2]>,
    /// The selected rows in the last view, by their distance from the anchor.
    rows: BTreeMap<isize, Vec<u8>>,
}

impl Marks {
    const VIEWS: usize = 8;

    /// Begin at two cells of a view, the first and the last of a word or a line. Unless
    /// it `shows`, nothing is selected until it extends.
    pub fn begin(&mut self, term: &Engine, view: u32, at: [Cell; 2], shows: bool) -> Result<()> {
        self.on = None;
        let Some(at) = self.find(term, view, at)? else {
            return Ok(());
        };
        let track = || Ok::<_, std::io::Error>([term.track(at[0])?, term.track(at[1])?]);
        self.on = Some(On {
            anchor: track()?,
            ends: if shows { Some(track()?) } else { None },
            rows: BTreeMap::new(),
        });
        Ok(())
    }

    /// Select from where it began through two cells of a view, in either direction.
    pub fn extend(&mut self, term: &Engine, view: u32, at: [Cell; 2]) -> Result<()> {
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
        let screen = term.screen()?;
        let last = term.scrolled()?.1 + usize::from(screen.rows) - 1;
        let ends = [(0, 0), (last, usize::from(screen.cols) - 1)];
        let track = || Ok::<_, std::io::Error>([term.track(ends[0])?, term.track(ends[1])?]);
        self.on = Some(On {
            anchor: track()?,
            ends: Some(track()?),
            rows: BTreeMap::new(),
        });
        Ok(())
    }

    pub fn clear(&mut self) {
        self.on = None;
    }

    /// The selected text, with wrapped lines in one piece.
    pub fn text(&self, term: &Engine) -> Result<Option<String>> {
        match self.on.as_ref().and_then(|on| on.ends.as_ref()) {
            Some([from, to]) => term.text(from, to),
            None => Ok(None),
        }
    }

    /// A new view: its number, and what it shows of the selection. A selection whose own
    /// text changed is gone.
    pub fn show(
        &mut self,
        term: &Engine,
        grid: &View,
        below: Option<&View>,
    ) -> Result<(u32, Option<Marked>)> {
        let (up, most) = term.scrolled()?;
        let top = most - up;
        let (columns, alternate) = (grid.meta[0], grid.meta[4] != 0);
        let wrapped = columns != self.columns;
        if alternate != self.alternate {
            self.on = None;
        }
        if wrapped || alternate != self.alternate {
            self.views.clear();
            (self.columns, self.alternate) = (columns, alternate);
        }
        let same = match self.views.back() {
            Some((_, first)) => term.tracked(first)? == Some((top, 0)),
            None => false,
        };
        if !same {
            self.number = self.number.wrapping_add(1);
            self.views.push_back((self.number, term.track((top, 0))?));
            if self.views.len() > Self::VIEWS {
                self.views.pop_front();
            }
        }
        let marked = self.marked(term, top, wrapped, grid, below)?;
        if marked.is_none() && self.on.as_ref().is_some_and(|on| on.ends.is_some()) {
            self.on = None;
        }
        Ok((self.number, marked))
    }

    fn marked(
        &mut self,
        term: &Engine,
        top: usize,
        wrapped: bool,
        grid: &View,
        below: Option<&View>,
    ) -> Result<Option<Marked>> {
        let Some(on) = &mut self.on else {
            return Ok(None);
        };
        let Some(ends) = &on.ends else {
            return Ok(None);
        };
        // Its text can fall out of the output that is kept.
        let (Some(from), Some(to), Some(anchor)) = (
            term.tracked(&ends[0])?,
            term.tracked(&ends[1])?,
            term.tracked(&on.anchor[0])?,
        ) else {
            return Ok(None);
        };
        let lines = grid
            .rows
            .iter()
            .chain(below.and_then(|view| view.rows.first()));
        let mut rows = BTreeMap::new();
        let mut last = top;
        for (y, line) in (top..).zip(lines) {
            last = y;
            if (from.0..=to.0).contains(&y) {
                let key = y as isize - anchor.0 as isize;
                if !wrapped && on.rows.get(&key).is_some_and(|before| before != line) {
                    return Ok(None);
                }
                rows.insert(key, line.clone());
            }
        }
        on.rows = rows;
        let at = (from.0 <= last && to.0 >= top).then(|| {
            let end = (last - top, usize::from(grid.meta[0]) - 1);
            let start = if from.0 < top {
                (0, 0)
            } else {
                (from.0 - top, from.1)
            };
            [start, if to.0 > last { end } else { (to.0 - top, to.1) }]
        });
        Ok(Some(Marked {
            at,
            cut: from.0 < top || to.0 > last,
        }))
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
    fn a_selection_goes_on_above_the_view_and_moves_with_its_text() -> Result<()> {
        let mut d = lines(0..90)?;
        let (view, _) = see(&mut d)?;
        // Lines 85 to 89 are in view. Nothing is selected by a press alone.
        d.mark(Mark::From {
            view,
            at: [(2, 6); 2],
            shows: false,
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
                shows: true,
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
            d.mark(Mark::From {
                view,
                at: [(1, 0), (2, 6)],
                shows: true,
            })?;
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
        // The other screen has text of its own.
        begin(&mut d)?;
        write(&mut d, "\x1b[?1049h");
        assert_eq!(see(&mut d)?.1, None);
        write(&mut d, "\x1b[?1049l");
        assert_eq!(see(&mut d)?.1, None);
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
    fn a_drag_can_scroll_by_parts_of_a_row() -> Result<()> {
        let mut d = lines(0..90)?;
        let (mut view, _) = see(&mut d)?;
        let at = [(2, 6); 2];
        d.mark(Mark::From {
            view,
            at,
            shows: false,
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
