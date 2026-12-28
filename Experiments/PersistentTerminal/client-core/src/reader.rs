//! What a screen reader has of the screen: its text with one line per row, the caret and the
//! selection. A change is the characters that left and the ones that came, so that only new
//! text is spoken, also when it moved all other rows up. Offsets count characters.
use crate::view::{PaintedRow, Run};
use std::{borrow::Borrow, ops::Range};

/// A row and a column of the grid.
pub type Cell = (usize, usize);

/// Whether a letter with its marks belongs to a word. Besides letters and digits these are
/// enough for file names, options and links; VTE keeps the same ones. Concealed text is
/// blank.
pub fn in_word(run: &Run, glyph: &str) -> bool {
    let keeps = |c: char| c.is_alphanumeric() || "-#%&+,./=?@\\_~\u{b7}".contains(c);
    run.flags & 32 == 0 && glyph.chars().next().is_some_and(keeps)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Character,
    /// From the start of a word up to the next one.
    Word,
    Line,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    text: Vec<char>,
    /// Where each row begins, and each word in it.
    rows: Vec<usize>,
    words: Vec<usize>,
    pub caret: usize,
    pub selection: Option<Range<usize>>,
}

/// At `at`, `gone` characters leave, and then the `new` ones come.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub at: usize,
    pub gone: usize,
    pub new: Vec<char>,
}

/// The characters of a row before a column. A wide character that the column cuts counts if
/// `cut` is set.
fn before(row: &PaintedRow, column: usize, cut: bool) -> usize {
    let (mut count, mut next) = (0, 0);
    row.visit_units(|_, x, width, glyph| {
        if x < column {
            count += x.saturating_sub(next);
            next = column;
            if cut || x + width <= column {
                count += glyph.chars().count();
                next = x + width;
            }
        }
    });
    count + column.saturating_sub(next)
}

impl Page {
    /// The cursor is none if it is not in view. The selection has its last cell too.
    pub fn new(
        grid: &[impl Borrow<PaintedRow>],
        cursor: Option<Cell>,
        selection: Option<(Cell, Cell)>,
    ) -> Self {
        let (mut page, mut end) = (Self::default(), 0);
        let mut caret = None;
        let (mut from, mut to) = (0, 0);
        for (y, row) in grid.iter().enumerate() {
            let row = row.borrow();
            let start = page.text.len();
            page.rows.push(start);
            page.text
                .extend(row.copy_columns(0..usize::MAX, true).chars());
            let (mut at, mut next, mut inside) = (start, 0, false);
            row.visit_units(|run, x, width, glyph| {
                let word = in_word(run, glyph);
                at += x.saturating_sub(next);
                if word && (!inside || x > next) {
                    page.words.push(at);
                }
                (at, next, inside) = (at + glyph.chars().count(), x + width, word);
            });
            if let Some((_, x)) = cursor.filter(|at| at.0 == y) {
                // Blanks up to the cursor were typed, or are what the next letter comes after.
                let at = start + before(row, x, false);
                page.text.resize(page.text.len().max(at), ' ');
                caret = Some(at);
            }
            let last = page.text.len();
            if let Some((first, _)) = selection.filter(|(at, _)| at.0 == y) {
                from = last.min(start + before(row, first.1, false));
            }
            if let Some((_, back)) = selection.filter(|(_, at)| at.0 == y) {
                to = last.min(start + before(row, back.1 + 1, true));
            }
            if last > start || caret == Some(last) {
                end = last;
            }
            if !row.wraps() {
                page.text.push('\n');
            }
        }
        // Nothing is said of the blank rows below the last text and the cursor.
        page.text.truncate(end);
        page.rows.retain(|&row| row == 0 || row <= end);
        page.caret = caret.unwrap_or(end);
        page.selection = (from < to.min(end)).then(|| from..to.min(end));
        page
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// As much of the range as there is.
    pub fn text(&self, range: Range<usize>) -> String {
        let end = range.end.min(self.len());
        self.text[range.start.min(end)..end].iter().collect()
    }

    /// The character, word or line at an offset. It is empty past the end.
    pub fn around(&self, offset: usize, unit: Unit) -> Range<usize> {
        let end = self.len();
        if offset >= end && unit != Unit::Line {
            return end..end;
        }
        let row = self.rows.partition_point(|&row| row <= offset);
        let line = row.checked_sub(1).map_or(0, |row| self.rows[row]);
        let after = self.rows.get(row).copied().unwrap_or(end);
        let word = self.words.partition_point(|&word| word <= offset);
        let before = word.checked_sub(1).map_or(0, |word| self.words[word]);
        let behind = self.words.get(word).copied().unwrap_or(end);
        match unit {
            Unit::Character => offset..offset + 1,
            Unit::Word => before.max(line)..behind.min(after),
            Unit::Line => line..after,
        }
    }

    /// Make a change. What it removes must still be there when a reader is told, and what it
    /// adds must be there already: do that in two steps then.
    pub fn splice(&mut self, at: usize, gone: usize, new: &[char]) {
        self.text.splice(at..at + gone, new.iter().copied());
    }

    fn row(&self, y: usize) -> &[char] {
        let end = self.rows.get(y + 1).copied().unwrap_or(self.len());
        &self.text[self.rows[y]..end]
    }

    /// Where a row begins, also the one after the last.
    fn start(&self, y: usize) -> usize {
        self.rows.get(y).copied().unwrap_or(self.len())
    }

    /// What turns this text into the next. Rows that only moved are not told again.
    pub fn changes(&self, next: &Page) -> Vec<Change> {
        let same = |a: &[char], b: &[char]| {
            let blank = |c: &&char| matches!(**c, ' ' | '\n');
            a.iter()
                .rev()
                .skip_while(blank)
                .eq(b.iter().rev().skip_while(blank))
        };
        let top = (0..self.rows.len().min(next.rows.len()))
            .take_while(|&y| self.row(y) == next.row(y))
            .count();
        // How much text stands still if so many rows leave at the top, or come there.
        let still = |gone: usize, new: usize| {
            (top + gone..self.rows.len())
                .zip(top + new..next.rows.len())
                .take_while(|&(a, b)| same(self.row(a), next.row(b)))
                .map(|(a, _)| {
                    self.row(a)
                        .iter()
                        .filter(|&&c| !matches!(c, ' ' | '\n'))
                        .count()
                })
                .sum::<usize>()
        };
        let up = (1..self.rows.len().saturating_sub(top)).map(|rows| (rows, 0));
        let down = (1..next.rows.len().saturating_sub(top)).map(|rows| (0, rows));
        let moved = up
            .chain(down)
            .map(|(gone, new)| (still(gone, new), gone, new))
            .filter(|&(text, ..)| text > 0)
            // Of equals the first: the fewest rows, and up before down.
            .reduce(|best, next| if next.0 > best.0 { next } else { best });
        let plain = self.apart(next, top, 0, 0);
        let Some((_, gone, new)) = moved else {
            return plain;
        };
        let shifted = self.apart(next, top, gone, new);
        let told = |changes: &[Change]| {
            changes
                .iter()
                .map(|change| change.gone + change.new.len())
                .sum::<usize>()
        };
        if told(&shifted) < told(&plain) {
            shifted
        } else {
            plain
        }
    }

    /// Below the rows that are the same, so many leave, so many come, and then what differs
    /// is one more change.
    fn apart(&self, next: &Page, top: usize, gone: usize, new: usize) -> Vec<Change> {
        let base = self.start(top);
        let (old, now) = (self.start(top + gone), next.start(top + new));
        let shift = Change {
            at: base,
            gone: old - base,
            new: next.text[base..now].to_vec(),
        };
        let (old, new) = (&self.text[old..], &next.text[now..]);
        let front = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let (old, new) = (&old[front..], &new[front..]);
        let back = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let rest = Change {
            at: now + front,
            gone: old.len() - back,
            new: new[..new.len() - back].to_vec(),
        };
        [shift, rest]
            .into_iter()
            .filter(|change| change.gone > 0 || !change.new.is_empty())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::Run;

    /// A row of narrow letters. One that ends in `\` goes on in the next.
    fn row(text: &str) -> PaintedRow {
        let (text, wraps) = text
            .strip_suffix('\\')
            .map_or((text, false), |text| (text, true));
        PaintedRow {
            text: text.into(),
            widths: "0".repeat(text.chars().count()),
            runs: vec![Run {
                x: 0,
                text: text.into(),
                span: None,
                flags: if wraps { 0x8000 } else { 0 },
                fg: None,
                bg: None,
            }],
        }
    }

    fn page(rows: &[&str], cursor: Cell) -> Page {
        let rows: Vec<_> = rows.iter().map(|text| row(text)).collect();
        Page::new(&rows, Some(cursor), None)
    }

    /// What is told, as "-gone" and "+new", after checking that it adds up.
    fn told(old: &Page, new: &Page) -> Vec<String> {
        let (mut page, mut told) = (old.clone(), vec![]);
        for Change { at, gone, new } in old.changes(new) {
            if gone > 0 {
                told.push(format!("-{}", page.text(at..at + gone)));
            }
            if !new.is_empty() {
                told.push(format!("+{}", new.iter().collect::<String>()));
            }
            page.splice(at, gone, &new);
        }
        assert_eq!(page.text, new.text);
        told
    }

    #[test]
    fn typing_tells_each_letter_and_blank() {
        let start = page(&["$", "", ""], (0, 2));
        assert_eq!((start.text(0..9), start.caret), ("$ ".into(), 2));
        let l = page(&["$ l", "", ""], (0, 3));
        assert_eq!(told(&start, &l), ["+l"]);
        let ll = page(&["$ ll", "", ""], (0, 4));
        assert_eq!(
            l.changes(&ll),
            [Change {
                at: 3,
                gone: 0,
                new: vec!['l']
            }]
        );
        // The row ends in a blank that is only known by the cursor.
        let blank = page(&["$ ll", "", ""], (0, 5));
        assert_eq!(told(&ll, &blank), ["+ "]);
        assert_eq!(told(&blank, &ll), ["- "]);
        assert_eq!(told(&ll, &ll), [""; 0]);
    }

    #[test]
    fn output_is_told_alone_also_when_the_rows_move_up() {
        let before = page(&["$ ls", "", "", ""], (0, 4));
        let after = page(&["$ ls", "file", "$", ""], (2, 2));
        assert_eq!(told(&before, &after), ["+\nfile\n$ "]);
        let full = page(&["one", "two", "three", "$ ls"], (3, 4));
        let after = page(&["three", "$ ls", "file", "$"], (3, 2));
        assert_eq!(told(&full, &after), ["-one\ntwo\n", "+\nfile\n$ "]);
        // A line above and one below that stay do not make it a new screen.
        let bars = page(&["TOP", "one", "two", "three", "BAR"], (3, 5));
        let after = page(&["TOP", "two", "three", "four", "BAR"], (3, 4));
        assert_eq!(told(&bars, &after), ["-one\n", "+four\n"]);
        assert_eq!(told(&after, &bars), ["+one\n", "-four\n"]);
    }

    #[test]
    fn a_change_that_moves_nothing_is_told_where_it_is() {
        let old = page(&["10%", "k", "k"], (0, 0));
        assert_eq!(told(&old, &page(&["20%", "k", "k"], (0, 0))), ["-1", "+2"]);
        let other = page(&["all", "of", "it"], (2, 0));
        assert_eq!(told(&old, &other), ["-10%\nk\nk", "+all\nof\nit"]);
        assert_eq!(told(&old, &Page::default()), ["-10%\nk\nk"]);
        assert_eq!(told(&Page::default(), &old), ["+10%\nk\nk"]);
    }

    /// Numbers that look random and are the same in each run.
    #[test]
    fn what_is_told_always_makes_the_next_page() {
        let mut seed = 7_u32;
        let mut pick = |below: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % below
        };
        let words = ["", "", "a", "a b", "ab", "b", "ab\\", "\u{754c}"];
        let mut make = || {
            let rows: Vec<_> = (0..5).map(|_| words[pick(words.len())]).collect();
            page(&rows, (pick(5), pick(4)))
        };
        let mut old = make();
        for _ in 0..20_000 {
            let new = make();
            told(&old, &new);
            old = new;
        }
    }

    #[test]
    fn characters_words_and_lines_are_found_around_an_offset() {
        let page = page(&["  cat a/b-c >x", "long\\", "er end"], (0, 0));
        let at = |offset, unit| page.text(page.around(offset, unit));
        assert_eq!(page.text(0..99), "  cat a/b-c >x\nlonger end");
        assert_eq!(at(2, Unit::Character), "c");
        assert_eq!(at(0, Unit::Word), "  ");
        assert_eq!(at(3, Unit::Word), "cat ");
        assert_eq!(at(5, Unit::Word), "cat ");
        assert_eq!(at(8, Unit::Word), "a/b-c >");
        assert_eq!(at(14, Unit::Line), "  cat a/b-c >x\n");
        // A row is a line, as it is on the screen, also if the text goes on.
        assert_eq!(at(15, Unit::Line), "long");
        assert_eq!(at(24, Unit::Line), "er end");
        assert_eq!(at(25, Unit::Line), "er end");
        assert_eq!(at(25, Unit::Word), "");
        assert_eq!(at(9_999, Unit::Character), "");
        // The long line is two rows, and a word begins again in the second.
        assert_eq!(at(17, Unit::Word), "long");
        let nothing = Page::default();
        assert_eq!(nothing.around(0, Unit::Line), 0..0);
        assert_eq!(nothing.around(3, Unit::Word), 0..0);
    }

    #[test]
    fn letters_with_marks_stay_in_their_words() {
        let mut row = row("");
        row.runs = vec![
            run(1, "e\u{301}", Some(1)),
            run(2, "cole", None),
            run(8, "a", None),
            run(9, "e\u{301}", Some(1)),
        ];
        let page = Page::new(&[row], None, None);
        let at = |offset| page.text(page.around(offset, Unit::Word));
        assert_eq!((at(0), at(1), at(2)), (" ".into(), at(5), at(6)));
        assert_eq!((&*at(6), &*at(9)), ("e\u{301}cole  ", "ae\u{301}"));
    }

    fn run(x: u16, text: &str, span: Option<u16>) -> Run {
        Run {
            x,
            text: text.into(),
            span,
            flags: 0,
            fg: None,
            bg: None,
        }
    }

    #[test]
    fn wide_letters_count_once_and_selections_take_whole_ones() {
        // Two columns, a letter with a mark, a gap of two, and one more letter.
        let wide = PaintedRow {
            text: String::new(),
            widths: "1200000".into(),
            runs: vec![
                run(0, "\u{754c}", Some(2)),
                run(2, "e\u{301}", Some(1)),
                run(5, "x", None),
            ],
        };
        let select = |from, to| {
            let page = Page::new(std::slice::from_ref(&wide), Some((0, 6)), Some((from, to)));
            assert_eq!((page.len(), page.caret), (6, 6));
            page.selection.clone().map(|range| page.text(range))
        };
        assert_eq!(select((0, 0), (0, 0)).unwrap(), "\u{754c}");
        assert_eq!(select((0, 1), (0, 2)).unwrap(), "\u{754c}e\u{301}");
        assert_eq!(select((0, 2), (0, 9)).unwrap(), "e\u{301}  x");
        // From the second half of a wide letter after a gap, and up to its first.
        let far = PaintedRow {
            text: String::new(),
            widths: "0000120".into(),
            runs: vec![
                run(0, "a", None),
                run(4, "\u{754c}", Some(2)),
                run(6, "b", None),
            ],
        };
        let select_far = |from, to| {
            let page = Page::new(std::slice::from_ref(&far), None, Some((from, to)));
            page.text(page.selection.clone().unwrap())
        };
        assert_eq!(select_far((0, 5), (0, 6)), "\u{754c}b");
        assert_eq!(select_far((0, 1), (0, 4)), "   \u{754c}");
        // What is selected past the text is nothing to read.
        assert_eq!(select((0, 7), (0, 9)), None);
    }

    #[test]
    fn without_a_cursor_in_view_the_caret_is_at_the_end() {
        let rows = [row("one"), row("two"), row("")];
        let page = Page::new(&rows, None, Some(((0, 1), (2, 5))));
        assert_eq!((page.text(0..9), page.caret), ("one\ntwo".into(), 7));
        assert_eq!(page.selection, Some(1..7));
    }
}
