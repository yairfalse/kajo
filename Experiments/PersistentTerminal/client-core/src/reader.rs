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

    /// What turns this text into the next, from the top down. It tells the least: rows that
    /// stayed or only moved are not told again, unless that leaves so many pieces that it is
    /// a new page.
    pub fn changes(&self, next: &Page) -> Vec<Change> {
        let pieces = self.apart(next, &pairs(&self.lines(), &next.lines()));
        if pieces.len() > PIECES {
            return self.apart(next, &[]);
        }
        pieces
    }

    /// The rows without the blanks and the line break at their ends.
    fn lines(&self) -> Vec<&[char]> {
        let text = |c: &char| !matches!(c, ' ' | '\n');
        (0..self.rows.len())
            .map(|y| self.row(y))
            .map(|row| &row[..row.iter().rposition(text).map_or(0, |at| at + 1)])
            .collect()
    }

    /// What differs if these rows became each other, given from the top down.
    fn apart(&self, next: &Page, pairs: &[(usize, usize)]) -> Vec<Change> {
        // What stays: the start and the end of each pair, and those of the text.
        let same = pairs.iter().flat_map(|&(a, b)| {
            let (old, new) = (self.row(a), next.row(b));
            let (front, back) = ends(old, new);
            let (a, b) = (self.rows[a], next.rows[b]);
            let last = (a + old.len() - back, b + new.len() - back, back);
            [(a, b, front), last]
        });
        let same = same.filter(|&(_, _, count)| count > 0);
        let mut changes = vec![];
        let (mut old, mut new) = (0, 0);
        for (a, b, count) in same.chain([(self.len(), next.len(), 0)]) {
            if old < a || new < b {
                changes.push(Change {
                    at: new,
                    gone: a - old,
                    new: next.text[new..b].to_vec(),
                });
            }
            (old, new) = (a + count, b + count);
        }
        changes
    }
}

/// More changes than this at once are a new page.
const PIECES: usize = 8;

/// How many characters are the same at the start, and then at the end.
fn ends(old: &[char], new: &[char]) -> (usize, usize) {
    // Similar rows are long and many, so first many characters at a time.
    const STEP: usize = 16;
    let steps = old.chunks_exact(STEP).zip(new.chunks_exact(STEP));
    let front = steps.take_while(|(a, b)| a == b).count() * STEP;
    let rest = old[front..].iter().zip(&new[front..]);
    let front = front + rest.take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[front..], &new[front..]);
    let steps = old.rchunks_exact(STEP).zip(new.rchunks_exact(STEP));
    let back = steps.take_while(|(a, b)| a == b).count() * STEP;
    let (old, new) = (&old[..old.len() - back], &new[..new.len() - back]);
    let rest = old.iter().rev().zip(new.iter().rev());
    (front, back + rest.take_while(|(a, b)| a == b).count())
}

/// What it costs if one row became the other: the characters that must be told, and those
/// that stay. So a counter that ticks is told as such, also twice on a page, but rows that
/// each look like the next one have moved up. It is a guess, as 1, 2 that became 2, 3 may be
/// either. What is told makes the next page both ways.
///
/// The row only grew or shrank, or at least half of it stayed: else what differs would make
/// no sense alone.
fn between(old: &[char], new: &[char]) -> Option<usize> {
    let (front, back) = ends(old, new);
    let (same, long) = (front + back, old.len().max(new.len()));
    let told = old.len() + new.len() - 2 * same;
    let cost = if told == 0 { 0 } else { told + same };
    (same + told == long || 2 * same >= long).then_some(cost)
}

/// Which rows became each other, so that the least is told of all others and of what differs
/// in these.
fn pairs(old: &[&[char]], new: &[&[char]]) -> Vec<(usize, usize)> {
    // Most frames change one row. The equal ones around it need no search.
    let top = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (gone, came) = (&old[top..], &new[top..]);
    let end = gone.iter().rev().zip(came.iter().rev());
    let end = end.take_while(|(a, b)| a == b).count();
    let (gone, came) = (&gone[..gone.len() - end], &came[..came.len() - end]);

    // The least from each pair of rows on. A row that goes or comes has a line break too.
    let wide = came.len() + 1;
    let mut least = vec![0; (gone.len() + 1) * wide];
    for a in (0..=gone.len()).rev() {
        for b in (0..=came.len()).rev() {
            let (row, other) = (gone.get(a), came.get(b));
            let becomes = row.zip(other).and_then(|(old, new)| between(old, new));
            let ways = [
                row.map(|row| row.len() + 1 + least[(a + 1) * wide + b]),
                other.map(|row| row.len() + 1 + least[a * wide + b + 1]),
                becomes.map(|cost| cost + least[(a + 1) * wide + b + 1]),
            ];
            least[a * wide + b] = ways.into_iter().flatten().min().unwrap_or(0);
        }
    }
    let mut pairs: Vec<_> = (0..top).map(|y| (y, y)).collect();
    let (mut a, mut b) = (0, 0);
    while a < gone.len() && b < came.len() {
        let here = least[a * wide + b];
        // Of equals, whole rows that go or come are the fewest pieces.
        if gone[a].len() + 1 + least[(a + 1) * wide + b] == here {
            a += 1;
        } else if came[b].len() + 1 + least[a * wide + b + 1] == here {
            b += 1;
        } else {
            pairs.push((top + a, top + b));
            (a, b) = (a + 1, b + 1);
        }
    }
    pairs.extend((1..=end).rev().map(|y| (old.len() - y, new.len() - y)));
    pairs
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
    fn rows_between_two_changes_are_not_told() {
        let old = page(&["12:01", "one", "", "two", "$ l"], (4, 3));
        let new = page(&["12:02", "one", "", "two", "$ ls"], (4, 4));
        assert_eq!(told(&old, &new), ["-1", "+2", "+s"]);
        // Also if the rows between them move up.
        let new = page(&["12:02", "", "two", "$ l", "$"], (4, 2));
        assert_eq!(told(&old, &new), ["-1", "+2", "-one\n", "+\n$ "]);
        // Rows that are alike are not taken for ones that moved.
        let (old, new) = (page(&["10%", "20%"], (1, 3)), page(&["20%", "20%"], (1, 3)));
        assert_eq!(told(&old, &new), ["-1", "+2"]);
        let (old, new) = (
            page(&["a 1", "b 1", "b 1"], (0, 0)),
            page(&["a 1", "b 2", "b 1"], (0, 0)),
        );
        assert_eq!(told(&old, &new), ["-1", "+2"]);
    }

    #[test]
    fn a_row_that_became_another_is_told_whole_unless_half_of_it_stayed() {
        let old = page(&["one", "the cat", "two"], (0, 0));
        let new = page(&["one!", "then dog", "two!"], (0, 0));
        assert_eq!(told(&old, &new), ["+!", "-the cat\n", "+then dog\n", "+!"]);
        let new = page(&["one!", "the car", "two!"], (0, 0));
        assert_eq!(told(&old, &new), ["+!", "-t", "+r", "+!"]);
        let new = page(&["one", "the", "two and some more"], (0, 0));
        assert_eq!(told(&old, &new), ["- cat", "+ and some more"]);
    }

    #[test]
    fn long_rows_are_compared_to_the_letter() {
        let row =
            |at: usize| -> Vec<char> { (0..50).map(|x| if x == at { 'x' } else { '.' }).collect() };
        for at in 0..50 {
            assert_eq!(ends(&row(at), &row(99)), (at, 49 - at));
            assert_eq!(ends(&row(at)[..=at], &row(99)), (at, 0));
        }
        assert_eq!(ends(&row(99), &row(99)[..33]), (33, 0));
    }

    #[test]
    fn a_few_counters_that_tick_have_not_moved() {
        let old = page(&["Downloading 10%", "Next", "Downloading 20%"], (0, 0));
        let new = page(&["Downloading 20%", "Next", "Downloading 30%"], (0, 0));
        assert_eq!(told(&old, &new), ["-1", "+2", "-2", "+3"]);
        let old = page(&["item 1", "", "", "item 2"], (0, 0));
        let new = page(&["item 2", "", "", "item 3"], (0, 0));
        assert_eq!(told(&old, &new), ["-1", "+2", "-2", "+3"]);
    }

    #[test]
    fn numbered_lines_that_move_up_are_not_new_digits() {
        for count in [2, 4, 9, 30] {
            let line = |at: usize| format!("processing item {at:02}");
            let show = |from: usize| {
                let lines: Vec<_> = (from..from + count).map(line).collect();
                page(
                    &lines.iter().map(String::as_str).collect::<Vec<_>>(),
                    (0, 0),
                )
            };
            let last = format!("+\n{}", line(count + 1));
            assert_eq!(told(&show(1), &show(2)), [format!("-{}\n", line(1)), last]);
        }
    }

    #[test]
    fn a_line_that_stayed_is_not_told_again_for_blank_rows_that_moved() {
        let old = page(&["a", "b", "Important status", "", "", "end"], (0, 0));
        let new = page(&["", "", "Important status", "c", "d", "end"], (0, 0));
        assert_eq!(told(&old, &new), ["-a", "-b", "+c", "+d"]);
    }

    #[test]
    fn many_changes_at_once_are_a_new_page() {
        let rows = |odd: &str, changed: usize| {
            let text = |y: usize| match y % 2 {
                1 if y / 2 < changed => format!("{odd} {y}"),
                _ => format!("same {y}"),
            };
            let rows: Vec<_> = (0..40).map(|y| row(&text(y))).collect();
            Page::new(&rows, None, None)
        };
        assert_eq!(rows("old", 8).changes(&rows("new", 8)).len(), 8);
        assert_eq!(rows("old", 9).changes(&rows("new", 9)).len(), 1);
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
    fn what_is_told_makes_the_next_page_and_no_more_than_the_rows_that_differ() {
        let mut seed = 7_u32;
        let mut pick = |below: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % below
        };
        let words = [
            "",
            "",
            "a",
            "a b",
            "ab",
            "b",
            "ab\\",
            "\u{754c}",
            "Next",
            "item 1",
            "item 2",
            "loading 10%",
            "loading 20%",
            "an important status",
        ];
        let size = |changes: &[Change]| -> usize {
            let each = changes.iter().map(|change| change.gone + change.new.len());
            each.sum()
        };
        // From the first row that differs to the last.
        let between = |old: &Page, new: &Page| {
            let rows = |page: &Page| -> Vec<Vec<char>> {
                let rows = 0..page.rows.len();
                rows.map(|y| page.row(y).to_vec()).collect()
            };
            let (mut old, mut new) = (rows(old), rows(new));
            for _ in 0..2 {
                while !old.is_empty() && old.last() == new.last() {
                    old.pop();
                    new.pop();
                }
                old.reverse();
                new.reverse();
            }
            old.iter().chain(&new).map(Vec::len).sum::<usize>()
        };
        let mut rows = vec![""; 6];
        let mut old = page(&rows, (0, 0));
        for _ in 0..40_000 {
            // Some rows change, and sometimes all move up.
            for _ in 0..=pick(4) {
                rows[pick(6)] = words[pick(words.len())];
            }
            if pick(3) == 0 {
                rows.rotate_left(1);
                rows[5] = words[pick(words.len())];
            }
            let new = page(&rows, (pick(6), pick(4)));
            let said = told(&old, &new);
            assert!(size(&old.changes(&new)) <= between(&old, &new), "{said:?}");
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
