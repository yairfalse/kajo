//! Reading a hosted terminal away from its running screen: a viewer's own place in the earlier
//! output, its selection and its search. The owner keeps them and answers with rows, as it
//! does for the running screen. Nothing here reaches the program or moves what other viewers
//! see, so a viewer needs no control for it.
use crate::{
    engine::{Aside, Engine, Shape, Tracked},
    execution::{Found, Mark, Matches, Presentation, Reading},
    io::bad,
    marks::{Marked, Marks},
    view::PaintedRow,
    wire::{self, View},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io::Result,
    sync::Arc,
    time::{Duration, Instant},
};

/// Names a reader. Its relay chooses it.
pub(crate) const NAME: usize = 16;
/// The most text that one request carries; a longer one takes several. A request is 8 KiB at
/// most, and quoting can make two bytes of one.
const TEXT: usize = 3500;

/// How long one answer goes on searching. The owner reads and writes nothing meanwhile. No
/// step begins after that, and one step is as short as in an ordinary tab, which pays for it
/// in the same way.
pub(crate) const SEARCH: Duration = Duration::from_millis(6);

/// The view that a cell is in, as its viewer knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Seen {
    /// The running screen, as it was in this frame.
    Live(u64),
    /// The view with this number in an answer.
    View(u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Act {
    /// Only show it as it is now.
    Stay,
    /// Parts of a `ROW`, up when negative.
    Scroll(i32),
    /// Parts of a `ROW` above the running screen.
    Place(i64),
    /// To the running screen, whatever was looked for, because something was typed. True if
    /// that was in a program that fills the screen: it may have ended by now.
    Home(bool),
    /// The text of the next request begins with this.
    Begin(String),
    Find(String, bool),
    From {
        seen: Seen,
        at: Found,
        text: Option<String>,
    },
    To {
        seen: Seen,
        at: Found,
    },
    All,
    Clear,
    /// Tell the selected text.
    Copy,
    /// The viewer is gone.
    Leave,
}

/// What stands before the rows in an answer.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Answer {
    /// Rows follow. Otherwise the viewer sees the running screen as everybody does, and the
    /// owner has forgotten it.
    reading: bool,
    /// The search goes on when asked again.
    searching: bool,
    place: (usize, usize),
    part: u16,
    view: u32,
    found: Option<Found>,
    marked: Option<Marked>,
    shape: Option<Shape>,
    blinks: bool,
    matches: Option<Matches>,
    copied: Option<String>,
}

impl Answer {
    fn encode(&self, shown: Option<&Presentation>) -> Result<Vec<u8>> {
        let head = serde_json::to_vec(self)?;
        let mut b = (head.len() as u32).to_le_bytes().to_vec();
        b.extend(head);
        if let Some(shown) = shown {
            let rows = |view: &View| {
                let rows = view.rows.iter().cloned().enumerate();
                wire::delta(
                    view.meta,
                    &rows.map(|(y, row)| (y as u16, row)).collect::<Vec<_>>(),
                )
            };
            let grid = rows(shown.grid);
            b.extend((grid.len() as u32).to_le_bytes());
            b.extend(grid);
            b.extend(shown.below.map(rows).unwrap_or_default());
        }
        if b.len() > crate::protocol::MAX {
            return Err(bad("this view is too large"));
        }
        Ok(b)
    }
}

#[derive(Default)]
struct Reader {
    name: [u8; NAME],
    aside: Aside,
    reading: Reading,
    /// What the text of the next request begins with.
    begun: String,
}

/// The readers of one terminal, and where its running screen was in the last frames.
#[derive(Default)]
pub(crate) struct Readers {
    list: Vec<Reader>,
    /// From which frame on, on which screen, and its first row. A viewer points at what it
    /// saw, and output may have moved that since.
    tops: VecDeque<(u64, bool, Tracked)>,
    /// The highest number of a view so far. A reader that comes back to the running screen is
    /// forgotten, but what its viewer sent before can still be on its way.
    number: u32,
}

impl Readers {
    /// More than one terminal has viewers. A relay that dies says no goodbye.
    const MOST: usize = 8;

    /// Viewers get the running screen with this number.
    pub fn shown(&mut self, term: &Engine, frame: u64) -> Result<()> {
        let alternate = term.screen()?.alternate;
        let top = (term.scrolled()?.1, 0);
        let same = match self.tops.back() {
            Some((_, was, first)) => *was == alternate && term.tracked(first)? == Some(top),
            None => false,
        };
        if !same {
            self.tops.push_back((frame, alternate, term.track(top)?));
            if self.tops.len() > Marks::VIEWS {
                self.tops.pop_front();
            }
        }
        Ok(())
    }

    /// Lines will wrap anew. A reader that fails is not worth the size of the terminal.
    pub fn before_resize(&mut self, term: &Engine) {
        (self.list).retain_mut(|reader| reader.reading.before_resize(term).is_ok());
    }

    /// No place in an earlier view means anything now.
    pub fn resized(&mut self, term: &Engine) {
        self.tops.clear();
        (self.list).retain_mut(|reader| reader.reading.resized(term).is_ok());
    }

    /// Answer one request: the name of its reader, and what that does.
    pub fn answer(&mut self, term: &mut Engine, ask: &[u8], patience: Duration) -> Result<Vec<u8>> {
        let (name, act) = ask
            .split_first_chunk::<NAME>()
            .ok_or_else(|| bad("invalid reader"))?;
        let act: Act = serde_json::from_slice(act).map_err(|_| bad("invalid reading"))?;
        let at = self.list.iter().position(|reader| reader.name == *name);
        let known = at.map(|at| self.list.remove(at));
        if act == Act::Leave {
            return Ok(Vec::new());
        }
        let mut reader = known.unwrap_or_else(|| {
            let mut reader = Reader {
                name: *name,
                ..Reader::default()
            };
            *reader.reading.number() = self.number;
            reader
        });
        let act = act.with(&mut reader.begun)?;
        let (away, tops) = (reader.aside.away(), &self.tops);
        let (rests, answer) = term.aside(&mut reader.aside, |term| {
            act.perform(term, &mut reader.reading, tops, away, patience)
        })?;
        self.number = self.number.max(*reader.reading.number());
        if !rests || !reader.begun.is_empty() {
            if self.list.len() == Self::MOST {
                self.list.remove(0);
            }
            self.list.push(reader);
        }
        Ok(answer)
    }
}

impl Act {
    /// With the whole text, if it began in earlier requests.
    fn with(mut self, begun: &mut String) -> Result<Self> {
        match &mut self {
            Self::Begin(text) => {
                // A screen is far smaller.
                if begun.len() + text.len() > crate::protocol::MAX {
                    return Err(bad("this text is too long"));
                }
                begun.push_str(text);
            }
            Self::Find(text, _)
            | Self::From {
                text: Some(text), ..
            } => {
                text.insert_str(0, &std::mem::take(begun));
            }
            _ => begun.clear(),
        }
        Ok(self)
    }

    fn perform(
        self,
        term: &mut Engine,
        reading: &mut Reading,
        tops: &VecDeque<(u64, bool, Tracked)>,
        away: bool,
        patience: Duration,
    ) -> Result<(bool, Vec<u8>)> {
        let alternate = term.screen()?.alternate;
        // Zero is no view, and there nothing is selected.
        let number = |term: &Engine, reading: &mut Reading, seen| -> Result<u32> {
            let frame = match seen {
                Seen::View(number) => return Ok(number),
                Seen::Live(frame) => frame,
            };
            let top = tops.iter().rev().find(|(from, ..)| *from <= frame);
            match top.filter(|(_, was, _)| *was == alternate) {
                Some((_, _, first)) => match term.tracked(first)? {
                    Some(first) => reading.adopt(term, first),
                    None => Ok(0),
                },
                None => Ok(0),
            }
        };
        let mut answer = Answer::default();
        match self {
            Self::Stay | Self::Begin(_) | Self::Leave => (),
            Self::Scroll(by) => drop(reading.scroll(term, by)?),
            Self::Place(up) => drop(reading.scroll_to(term, up)?),
            // To the screen of the program that runs. If that fills it, the shell's place waits
            // behind it, as it does in an ordinary tab: it is not where the person types.
            Self::Home(full) => {
                reading.stop_finding();
                if term.screen()?.alternate == full {
                    reading.scroll(term, i32::MAX)?;
                }
            }
            Self::Find(text, up) => reading.find(term, &text, up)?,
            Self::From { seen, at, text } => {
                let view = number(term, reading, seen)?;
                reading.mark(term, Mark::From { view, at, text })?;
            }
            Self::To { seen, at } => {
                let view = number(term, reading, seen)?;
                reading.mark(term, Mark::To { view, at })?;
            }
            Self::All => reading.mark(term, Mark::All)?,
            Self::Clear => reading.mark(term, Mark::Clear)?,
            Self::Copy => answer.copied = reading.marked_text(term)?,
        }
        let start = Instant::now();
        while answer.matches.is_none() && reading.searching() && start.elapsed() < patience {
            answer.matches = reading.find_step(term)?;
        }
        answer.searching = reading.searching();
        // Its place in the earlier output waits behind a full-screen program.
        if reading.rests(term)? && !(alternate && away) {
            return Ok((true, answer.encode(None)?));
        }
        let shown = reading.show(term)?;
        answer = Answer {
            reading: true,
            place: shown.place,
            part: shown.part,
            view: shown.view,
            found: shown.found,
            marked: shown.marked,
            shape: shown.shape,
            blinks: shown.blinks,
            ..answer
        };
        Ok((false, answer.encode(Some(&shown))?))
    }
}

/// A view that the owner showed to this viewer alone.
pub(crate) struct Sight {
    pub meta: [u16; 10],
    pub rows: Vec<Arc<PaintedRow>>,
    pub place: (usize, usize),
    pub part: u16,
    pub found: Option<Found>,
    pub marked: Option<Marked>,
    pub shape: Option<Shape>,
    pub blinks: bool,
    number: u32,
}

/// The rows are checked as those of the running screen are, and every cell that an answer
/// names must be among them.
fn decode(b: &[u8]) -> Result<(Answer, Option<Sight>)> {
    let torn = || bad("invalid view");
    let part = |b: &[u8]| -> Option<(Vec<u8>, Vec<u8>)> {
        let (length, rest) = b.split_first_chunk()?;
        let (part, rest) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
        Some((part.to_vec(), rest.to_vec()))
    };
    let (head, rest) = part(b).ok_or_else(torn)?;
    let answer: Answer = serde_json::from_slice(&head).map_err(|_| torn())?;
    if !answer.reading {
        return Ok((answer, None));
    }
    let (grid, below) = part(&rest).ok_or_else(torn)?;
    let view = |b: &[u8]| {
        let mut view = View::default();
        view.apply(b).map(|()| view).map_err(bad)
    };
    let grid = view(&grid)?;
    let mut meta = grid.meta;
    let row = |view: &View, y| PaintedRow::at(view, y).map(Arc::new).ok_or_else(torn);
    let rows = (0..grid.rows.len()).map(|y| row(&grid, y));
    let mut rows = rows.collect::<Result<Vec<_>>>()?;
    if !below.is_empty() {
        let below = view(&below)?;
        if below.meta[0] != meta[0] || below.rows.len() != 1 {
            return Err(torn());
        }
        if below.meta[5] == 1 {
            (meta[3], meta[5]) = (meta[1], 1);
        }
        rows.push(row(&below, 0)?);
    }
    let inside = |[from, to]: Found| {
        let columns = usize::from(meta[0]);
        from <= to && to.0 < rows.len() && from.1 < columns && to.1 < columns
    };
    let marked = answer.marked.and_then(|marked| marked.at);
    if i32::from(answer.part) >= crate::ROW
        || (answer.part == 0) != below.is_empty()
        || answer.place.0 > answer.place.1
        || ![answer.found, marked].into_iter().flatten().all(inside)
    {
        return Err(torn());
    }
    let sight = Sight {
        meta,
        rows,
        place: answer.place,
        part: answer.part,
        found: answer.found,
        marked: answer.marked,
        shape: answer.shape,
        blinks: answer.blinks,
        number: answer.view,
    };
    Ok((answer, Some(sight)))
}

/// What a viewer hears apart from the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    Found(Matches),
    /// The text for a copy, in the order in which they were asked for. None if nothing is
    /// selected any more.
    Copied(Option<String>),
}

/// The viewer's side. It has one request on its way at most: what comes meanwhile adds up.
#[derive(Default)]
pub(crate) struct Looking {
    /// This terminal's owner knows how. One that an older Kajo started does not.
    pub can: bool,
    asks: VecDeque<(Act, u32)>,
    /// Whether it asks for a copy, and the last change to the selection before it.
    waiting: Option<(bool, u32)>,
    /// The terminal changed since the last request was sent, or a search goes on.
    stale: bool,
    pub sight: Option<Sight>,
    /// The last change to the selection that an answer knew of, and the last one there was.
    pub marks: u32,
    asked: u32,
    /// Counts the searches that ended.
    pub finds: u32,
    pub heard: VecDeque<Heard>,
    /// An answer came, or it is known that none will.
    pub fresh: bool,
    /// The views that were shown last, by their numbers for the pane.
    views: VecDeque<(u32, Seen)>,
    number: u32,
}

impl Looking {
    /// How many views a press can still mean: some seconds of a program that draws all the
    /// time.
    const VIEWS: usize = 1024;

    /// Ask whether the owner knows how.
    pub fn new() -> Self {
        Self {
            asks: [(Act::Stay, 0)].into(),
            ..Self::default()
        }
    }

    pub fn ask(&mut self, act: Act) {
        if !self.can {
            if act == Act::Copy {
                self.heard.push_back(Heard::Copied(None));
            }
            return;
        }
        match (&act, self.asks.back_mut()) {
            (Act::Scroll(by), Some((Act::Scroll(sum), _))) => {
                *sum = sum.saturating_add(*by);
                return;
            }
            (Act::To { .. }, Some((last @ Act::To { .. }, marks))) => {
                (*last, *marks) = (act, self.asked);
                return;
            }
            _ => (),
        }
        self.asks.push_back((act, self.asked));
    }

    /// A change to the selection, by its number for the pane.
    pub fn mark(&mut self, number: u32, mark: Mark) {
        let seen = |view| {
            let known = self.views.iter().find(|(number, _)| *number == view);
            known.map_or(Seen::View(0), |(_, seen)| *seen)
        };
        let act = match mark {
            Mark::From { view, at, text } => Act::From {
                seen: seen(view),
                at,
                text: text.map(|text| self.begin(text)),
            },
            Mark::To { view, at } => Act::To {
                seen: seen(view),
                at,
            },
            Mark::All => Act::All,
            Mark::Clear => Act::Clear,
        };
        // Not before: the answers to what went ahead know nothing of this change.
        self.asked = number;
        self.ask(act);
    }

    pub fn find(&mut self, text: String, up: bool) {
        let text = self.begin(text);
        self.ask(Act::Find(text, up));
    }

    /// Send what is too long for one request ahead. The rest goes with the request itself.
    fn begin(&mut self, mut text: String) -> String {
        while text.len() > TEXT {
            let rest = text.split_off(text.floor_char_boundary(TEXT));
            self.ask(Act::Begin(std::mem::replace(&mut text, rest)));
        }
        text
    }

    /// The pane shows something else than the running screen, or soon will.
    pub fn away(&self) -> bool {
        self.sight.is_some() || self.waiting.is_some() || !self.asks.is_empty()
    }

    /// The running screen changed. True if the viewer is to see that now.
    pub fn changed(&mut self) -> bool {
        // An answer on its way can be older than this.
        self.stale |= self.sight.is_some() || self.waiting.is_some();
        self.sight.is_none()
    }

    /// The next request, if it is time for one.
    pub fn next(&mut self) -> Option<Vec<u8>> {
        if self.waiting.is_some() {
            return None;
        }
        let (act, marks) = match self.asks.pop_front() {
            Some(ask) => ask,
            None if self.stale => (Act::Stay, self.asked),
            None => return None,
        };
        self.stale = false;
        self.waiting = Some((act == Act::Copy, marks));
        Some(serde_json::to_vec(&act).expect("a request is plain data"))
    }

    /// An answer. An empty one is no answer: the owner does not know how, or it is gone.
    pub fn hear(&mut self, b: &[u8]) {
        let Some((copy, marks)) = self.waiting.take() else {
            return;
        };
        self.fresh = true;
        let Ok((answer, sight)) = decode(b) else {
            let copies = self.asks.drain(..).filter(|(act, _)| *act == Act::Copy);
            for _ in 0..copies.count() + usize::from(copy) {
                self.heard.push_back(Heard::Copied(None));
            }
            (self.sight, self.stale, self.marks) = (None, false, self.asked);
            return;
        };
        (self.can, self.marks, self.sight) = (true, marks, sight);
        // At the running screen the viewer has every change already.
        self.stale = answer.searching || self.stale && self.sight.is_some();
        if copy {
            self.heard.push_back(Heard::Copied(answer.copied));
        }
        if let Some(matches) = answer.matches {
            self.finds = self.finds.wrapping_add(1);
            // The count of a search is not that of the next one, which is still to be asked.
            if !(self.asks.iter()).any(|(act, _)| matches!(act, Act::Find(..))) {
                self.heard.push_back(Heard::Found(matches));
            }
        }
    }

    /// The end of the program. Its owner goes too, and leaves the last screen.
    pub fn end(&mut self) {
        self.hear(&[]);
        (self.can, self.sight) = (false, None);
    }

    /// The number for the pane of the view that it gets now. `live` is the last frame of the
    /// running screen.
    pub fn view(&mut self, live: u64) -> u32 {
        if !self.can {
            return 0;
        }
        // Every frame is another view, as nothing here tells one that scrolled: a full history
        // stays as long as it is. The owner knows which frames stood at the same place.
        let seen = match &self.sight {
            Some(sight) => Seen::View(sight.number),
            None => Seen::Live(live),
        };
        if let Some((number, last)) = self.views.back()
            && *last == seen
        {
            return *number;
        }
        self.number = self.number.wrapping_add(1).max(1);
        self.views.push_back((self.number, seen));
        if self.views.len() > Self::VIEWS {
            self.views.pop_front();
        }
        self.number
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{append_cell, metadata, row_capacity, terminal};

    /// A terminal of a host as its owner has it, with what every viewer gets.
    struct Host {
        term: Engine,
        readers: Readers,
        live: View,
        frame: u64,
    }

    impl Host {
        fn new() -> Self {
            let mut host = Self {
                term: terminal().unwrap(),
                readers: Readers::default(),
                live: View::default(),
                frame: 0,
            };
            host.draw(true);
            host
        }

        fn draw(&mut self, all: bool) {
            self.frame += 1;
            let meta = metadata(&self.term.screen().unwrap());
            let rows = self.term.rows(all, row_capacity(meta[0]), append_cell);
            self.live.apply(&wire::delta(meta, &rows.unwrap())).unwrap();
            self.readers.shown(&self.term, self.frame).unwrap();
        }

        fn resize(&mut self, cols: u16, rows: u16) {
            self.readers.before_resize(&self.term);
            self.term.resize(cols, rows).unwrap();
            self.readers.resized(&self.term);
            self.draw(true);
        }
    }

    fn same(shown: &[Arc<PaintedRow>], own: &[Arc<PaintedRow>], what: &str) {
        assert_eq!(shown.len(), own.len(), "{what}");
        for (y, (shown, own)) in shown.iter().zip(own).enumerate() {
            let cells = |row: &PaintedRow| (row.text.clone(), row.widths.clone(), row.runs.clone());
            assert_eq!(cells(shown), cells(own), "row {y}, {what}");
        }
    }

    /// A viewer of the host, and an ordinary terminal that is to look the same.
    struct Desk {
        name: [u8; NAME],
        look: Looking,
        own: Engine,
        reading: Reading,
        /// The numbers of what it shows now, there and here.
        views: (u32, u32),
        marks: u32,
    }

    impl Desk {
        fn new(name: u8, host: &mut Host) -> Self {
            let mut desk = Self {
                name: [name; NAME],
                look: Looking::new(),
                own: terminal().unwrap(),
                reading: Reading::default(),
                views: (0, 0),
                marks: 0,
            };
            desk.settle(host);
            assert!(desk.look.can);
            desk
        }

        /// Everything asked for is answered.
        fn settle(&mut self, host: &mut Host) {
            self.look.changed();
            while let Some(act) = self.look.next() {
                let ask = [&self.name[..], &act].concat();
                let answer = host.readers.answer(&mut host.term, &ask, SEARCH);
                self.look.hear(&answer.unwrap());
            }
            while self.reading.searching() {
                self.reading.find_step(&mut self.own).unwrap();
            }
        }

        fn mark(&mut self, mark: impl Fn(u32) -> Mark) {
            self.marks += 1;
            self.look.mark(self.marks, mark(self.views.0));
            self.reading.mark(&self.own, mark(self.views.1)).unwrap();
        }

        fn compare(&mut self, host: &mut Host, what: &str) {
            self.settle(host);
            let number = self.look.view(host.frame);
            let own = self.reading.show(&mut self.own).unwrap();
            let painted = |view: &View, y| Arc::new(PaintedRow::at(view, y).unwrap());
            let mut rows: Vec<_> = (0..own.grid.rows.len())
                .map(|y| painted(own.grid, y))
                .collect();
            let mut meta = own.grid.meta;
            if let Some(below) = own.below {
                rows.push(painted(below, 0));
                if below.meta[5] == 1 {
                    (meta[3], meta[5]) = (meta[1], 1);
                }
            }
            match &self.look.sight {
                Some(sight) => {
                    assert_eq!((sight.place, sight.part), (own.place, own.part), "{what}");
                    assert_eq!(
                        (sight.found, sight.marked),
                        (own.found, own.marked),
                        "{what}"
                    );
                    assert_eq!(
                        (sight.shape, sight.blinks),
                        (own.shape, own.blinks),
                        "{what}"
                    );
                    assert_eq!(sight.meta, meta, "{what}");
                    same(&sight.rows, &rows, what);
                }
                None => {
                    assert_eq!(
                        (own.place.0, own.found, own.marked),
                        (0, None, None),
                        "{what}"
                    );
                    let live = (0..host.live.rows.len()).map(|y| painted(&host.live, y));
                    same(&live.collect::<Vec<_>>(), &rows, what);
                    assert_eq!(host.live.meta, meta, "{what}");
                }
            }
            self.views = (number, own.view);
        }
    }

    #[test]
    fn two_readers_and_the_live_view_each_see_what_a_terminal_of_their_own_would_show() {
        let mut host = Host::new();
        let mut desks = [Desk::new(1, &mut host), Desk::new(2, &mut host)];
        let mut seed = 7u32;
        let mut random = |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % below
        };
        let mut size = (80, 24);
        let (mut line, mut away, mut marked, mut found, mut trimmed) = (0, 0, 0, 0, false);
        for step in 0..1200 {
            let what = match random(12) {
                kind @ 0..=3 => {
                    let mut bytes = String::new();
                    let lines = if kind == 0 && random(20) == 0 {
                        4000
                    } else {
                        random(6)
                    };
                    for _ in 0..lines {
                        line += 1;
                        let (color, word) = (31 + line % 6, ["error", "fine", "界e\u{301}"]);
                        let word = word[line as usize % 3];
                        let more = "long ".repeat(random(40) as usize);
                        bytes += &format!("\r\n\x1b[{color}m{word}\x1b[0m {line} {more}");
                    }
                    if random(4) == 0 {
                        let (y, x) = (1 + random(30), 1 + random(80));
                        bytes += &format!("\x1b7\x1b[{y};{x}Hhere\x1b8");
                    }
                    if random(40) == 0 {
                        bytes += "\x1b[?1049hfull screen";
                    } else if random(10) == 0 {
                        bytes += "\x1b[?1049l";
                    }
                    let before = host.term.screen().unwrap().history;
                    host.term.feed(bytes.as_bytes());
                    // The owner answers before it draws, too.
                    if random(2) == 0 {
                        let desk = &mut desks[random(2) as usize];
                        desk.look.ask(Act::Stay);
                        desk.settle(&mut host);
                    }
                    trimmed |= host.term.screen().unwrap().history < before + lines as usize / 2;
                    host.draw(false);
                    for desk in &mut desks {
                        desk.own.feed(bytes.as_bytes());
                    }
                    format!("{lines} lines")
                }
                4 if random(8) == 0 => {
                    size = (20 + random(100) as u16, 4 + random(40) as u16);
                    host.resize(size.0, size.1);
                    for desk in &mut desks {
                        desk.reading.before_resize(&desk.own).unwrap();
                        desk.own.resize(size.0, size.1).unwrap();
                        desk.reading.resized(&desk.own).unwrap();
                        // A reader keeps its row. The engine's own view can go to the running
                        // screen instead, so send both to one place.
                        let up = i64::from(random(3) * random(9000));
                        desk.look.ask(Act::Place(up));
                        desk.reading.scroll_to(&mut desk.own, up).unwrap();
                    }
                    format!("size {size:?}")
                }
                act => {
                    let desk = &mut desks[random(2) as usize];
                    let (own, at) = (&mut desk.own, random(500) as i32);
                    let mut cell = || {
                        let y = random(size.1.into()) as usize;
                        (y, random(size.0.into()) as usize)
                    };
                    let (a, b) = (cell(), cell());
                    match act {
                        4 | 5 => {
                            desk.look.ask(Act::Scroll(-at * 40));
                            desk.reading.scroll(own, -at * 40).unwrap();
                        }
                        6 => {
                            desk.look.ask(Act::Scroll(at * 90));
                            desk.reading.scroll(own, at * 90).unwrap();
                        }
                        7 => {
                            desk.look.ask(Act::Home(own.screen().unwrap().alternate));
                            desk.reading.stop_finding();
                            desk.reading.scroll(own, i32::MAX).unwrap();
                        }
                        8 => {
                            let text = ["error", "", "here"][at as usize % 3];
                            desk.look.find(text.into(), at % 2 == 0);
                            desk.reading.find(own, text, at % 2 == 0).unwrap();
                        }
                        9 => {
                            let at = [a.min(b), a.max(b)];
                            let text = None;
                            desk.mark(|view| Mark::From {
                                view,
                                at,
                                text: text.clone(),
                            });
                            desk.mark(|view| Mark::To { view, at: [b; 2] });
                        }
                        10 => desk.mark(|view| Mark::To { view, at: [a; 2] }),
                        _ if at < 60 => desk.mark(|_| Mark::All),
                        _ => desk.mark(|_| Mark::Clear),
                    }
                    format!("act {act} with {at}, {a:?} and {b:?}")
                }
            };
            for (i, desk) in desks.iter_mut().enumerate() {
                desk.compare(&mut host, &format!("step {step}, desk {i}: {what}"));
                desk.look.ask(Act::Copy);
                desk.settle(&mut host);
                let copied = desk.look.heard.drain(..).filter_map(|heard| match heard {
                    Heard::Copied(text) => Some(text),
                    Heard::Found(_) => None,
                });
                let own = desk.reading.marked_text(&desk.own).unwrap();
                assert_eq!(
                    copied.collect::<Vec<_>>(),
                    [own],
                    "step {step}, desk {i}: {what}"
                );
                if let Some(sight) = &desk.look.sight {
                    away += usize::from(sight.place.0 > 0);
                    marked += usize::from(sight.marked.is_some());
                    found += usize::from(sight.found.is_some());
                }
            }
            // The live view is at the running screen, and nobody else's reading shows in it.
            assert_eq!(host.term.scrolled().unwrap().0, 0);
        }
        // It went to all those places.
        assert!(trimmed && away > 800 && marked > 600 && found > 200);
    }

    fn asked(look: &mut Looking) -> Option<Act> {
        look.next().map(|ask| serde_json::from_slice(&ask).unwrap())
    }

    #[test]
    fn a_pane_of_an_older_owner_stays_as_it_was() {
        let mut look = Looking::new();
        assert_eq!(asked(&mut look), Some(Act::Stay));
        look.hear(&[]);
        look.ask(Act::Scroll(-900));
        look.find("word".into(), true);
        look.ask(Act::Copy);
        assert_eq!(asked(&mut look), None);
        assert_eq!(
            look.heard.drain(..).collect::<Vec<_>>(),
            [Heard::Copied(None)]
        );
        assert!(!look.away() && look.changed());
        // Without a number the pane selects by itself, as it did.
        assert_eq!(look.view(3), 0);
    }

    #[test]
    fn a_viewer_has_one_request_on_its_way_and_the_rest_adds_up() {
        let mut host = Host::new();
        let mut look = Desk::new(1, &mut host).look;
        let to = |x| Act::To {
            seen: Seen::View(1),
            at: [(0, x); 2],
        };
        look.ask(Act::Scroll(-300));
        assert_eq!(asked(&mut look), Some(Act::Scroll(-300)));
        for act in [
            Act::Scroll(-5),
            Act::Scroll(-6),
            to(1),
            to(2),
            Act::Scroll(1),
            to(3),
        ] {
            look.ask(act);
        }
        assert_eq!(asked(&mut look), None);
        let mut sent = Vec::new();
        for _ in 0..5 {
            look.hear(&Answer::default().encode(None).unwrap());
            sent.extend(asked(&mut look));
        }
        assert_eq!(sent, [Act::Scroll(-11), to(2), Act::Scroll(1), to(3)]);
    }

    #[test]
    fn output_under_an_earlier_view_asks_for_it_again_once() {
        let mut host = Host::new();
        let mut desk = Desk::new(1, &mut host);
        host.term.feed("line\r\n".repeat(90).as_bytes());
        host.draw(false);
        assert!(desk.look.changed(), "it is at the running screen");
        assert_eq!(asked(&mut desk.look), None);
        desk.look.ask(Act::Scroll(-900));
        desk.settle(&mut host);
        assert!(desk.look.sight.is_some());
        assert_eq!(asked(&mut desk.look), None);
        assert!(!desk.look.changed() && !desk.look.changed());
        assert_eq!(asked(&mut desk.look), Some(Act::Stay));
        assert_eq!(asked(&mut desk.look), None);
    }

    #[test]
    fn output_that_overtakes_the_first_answer_is_shown_too() {
        for (act, reads) in [(Act::Scroll(-900), true), (Act::Scroll(900), false)] {
            let mut host = Host::new();
            host.term.feed("line\r\n".repeat(90).as_bytes());
            host.draw(false);
            let mut desk = Desk::new(1, &mut host);
            desk.look.ask(act);
            let ask = [&desk.name[..], &desk.look.next().unwrap()].concat();
            let answer = host.readers.answer(&mut host.term, &ask, SEARCH).unwrap();
            // The owner answered, then the program wrote, and that came first.
            host.term.feed(b"\x1b[Hnew");
            host.draw(false);
            assert!(desk.look.changed());
            desk.look.hear(&answer);
            assert_eq!(desk.look.sight.is_some(), reads);
            assert_eq!(asked(&mut desk.look), reads.then_some(Act::Stay));
        }
    }

    #[test]
    fn a_torn_answer_shows_the_running_screen_and_answers_every_copy() {
        let mut host = Host::new();
        host.term.feed("line\r\n".repeat(90).as_bytes());
        host.draw(false);
        let place = serde_json::to_vec(&Act::Scroll(-900)).unwrap();
        let ask = [&[1; NAME][..], &place].concat();
        let good = host.readers.answer(&mut host.term, &ask, SEARCH).unwrap();
        assert!(decode(&good).unwrap().1.is_some());
        for end in 0..good.len() {
            assert!(decode(&good[..end]).is_err(), "{end} of {}", good.len());
        }
        let length = u32::from_le_bytes(*good.first_chunk().unwrap()) as usize;
        let (head, rows) = good[4..].split_at(length);
        let with = |name: &str, value: serde_json::Value| {
            let mut head: serde_json::Value = serde_json::from_slice(head).unwrap();
            head[name] = value;
            let head = serde_json::to_vec(&head).unwrap();
            [&(head.len() as u32).to_le_bytes(), &head[..], rows].concat()
        };
        let cells = |from: [usize; 2], to: [usize; 2]| serde_json::json!([from, to]);
        assert!(decode(&with("found", cells([1, 2], [24, 79]))).is_ok());
        for torn in [
            with("found", cells([1, 2], [25, 0])),
            with("found", cells([1, 80], [2, 0])),
            with("found", cells([1, 2], [2, 80])),
            with("found", cells([2, 0], [1, 0])),
            with("part", 0.into()),
            with("part", crate::ROW.into()),
            with("place", serde_json::json!([9, 8])),
        ] {
            assert!(decode(&torn).is_err());
        }

        let mut look = Desk::new(2, &mut host).look;
        look.ask(Act::Copy);
        assert_eq!(asked(&mut look), Some(Act::Copy));
        look.ask(Act::Scroll(-900));
        look.ask(Act::Copy);
        look.hear(&good[..9]);
        assert_eq!(
            look.heard.drain(..).collect::<Vec<_>>(),
            vec![Heard::Copied(None); 2]
        );
        assert!(!look.away());
        // It knows how, and can be asked again.
        look.ask(Act::Scroll(-900));
        assert_eq!(asked(&mut look), Some(Act::Scroll(-900)));
        look.hear(&good);
        assert!(look.sight.is_some());
        look.end();
        assert!(!look.away() && !look.can);
    }

    #[test]
    fn a_press_far_into_a_long_text_selects_all_of_it_if_it_is_still_there() {
        let long = "word ".repeat(1500);
        // The same words, but for one letter far behind the first request.
        for (output, copied) in [("", Some(long.trim_end())), ("\x1b[41;1HX", None)] {
            let mut host = Host::new();
            host.resize(160, 60);
            host.term.feed(long.as_bytes());
            host.draw(false);
            let mut desk = Desk::new(1, &mut host);
            let view = desk.look.view(host.frame);
            let at = [(0, 0), (46, 159)];
            let text = host.term.text(
                &host.term.track((0, 0)).unwrap(),
                &host.term.track((46, 159)).unwrap(),
            );
            let text = text.unwrap();
            assert!(text.as_ref().unwrap().len() > 2 * TEXT);
            // The program writes before the press arrives.
            host.term.feed(output.as_bytes());
            host.draw(false);
            desk.look.mark(1, Mark::From { view, at, text });
            desk.look.ask(Act::Copy);
            desk.settle(&mut host);
            let heard = desk.look.heard.pop_front();
            let Some(Heard::Copied(text)) = heard else {
                panic!("{heard:?}")
            };
            assert_eq!(text.as_deref().map(str::trim_end), copied);
            // A search can be as long.
            desk.look.find(long.trim_end().into(), true);
            desk.settle(&mut host);
            let heard = desk.look.heard.pop_front();
            let total = usize::from(copied.is_some());
            assert!(matches!(heard, Some(Heard::Found(found)) if found.total == total));
        }
    }

    #[test]
    fn a_press_means_the_line_that_was_shown_there_however_far_it_moved_since() {
        let mut host = Host::new();
        let lines = |range: std::ops::Range<usize>| -> String {
            range.map(|n| format!("line {n}.\r\n")).collect()
        };
        host.term.feed(lines(0..50).as_bytes());
        host.draw(false);
        let mut desk = Desk::new(1, &mut host);
        let shown = desk.look.view(host.frame);
        // A program can change the screen in place all the time.
        for n in 0..100 {
            host.term.feed(format!("\rprompt {n}").as_bytes());
            host.draw(false);
            desk.look.view(host.frame);
        }
        host.term.feed(b"\r");
        host.term.feed(lines(50..57).as_bytes());
        host.draw(false);
        let later = desk.look.view(host.frame);
        assert_ne!(later, shown);
        for (view, line) in [(shown, "line 30."), (later, "line 37.")] {
            let at = [(3, 0), (3, 7)];
            let text = Some(line.to_owned());
            desk.look.mark(1, Mark::From { view, at, text });
            desk.look.ask(Act::Copy);
            desk.settle(&mut host);
            let copied = Heard::Copied(Some(line.to_owned()));
            assert_eq!(desk.look.heard.pop_front(), Some(copied));
        }
    }

    #[test]
    fn a_reader_gets_a_frame_once_it_is_whole_or_the_program_has_ended() -> Result<()> {
        use crate::{ACK, E, Req, Tx, mpsc, protocol::LOOK};
        use std::{os::unix::net::UnixStream, sync::atomic::AtomicBool};
        for end in ["\x1b[?2026l", ""] {
            let exec = crate::Execution::spawn(std::process::Command::new("/bin/cat"))?;
            let mut owner = crate::new_owner(exec, [1; 16], [2; 32]);
            let (queue, answers) = mpsc::sync_channel(4);
            let (signal, _peer) = UnixStream::pair()?;
            let signal = Arc::new(signal);
            let tx = Tx { queue, signal };
            // With all of it selected, a reader gets the screen.
            let ask = |owner: &mut crate::Owner| {
                let mut data = [7; NAME].to_vec();
                data.extend(serde_json::to_vec(&Act::All)?);
                let req = Req {
                    op: LOOK,
                    inc: [1; 16],
                    key: [0; 32],
                    data,
                };
                owner.call(req, &tx, Arc::new(AtomicBool::new(true)), None)
            };
            let read = || -> Option<String> {
                let packet = answers.try_recv().ok()?;
                let (kind, _, answer) = crate::protocol::read(&mut &packet[..]).unwrap();
                assert_eq!(kind, ACK, "{}", String::from_utf8_lossy(&answer));
                let sight = decode(&answer).unwrap().1.unwrap();
                Some(sight.rows[0].text.trim_end().to_owned())
            };
            owner.absorb(E::Bytes(b"old".to_vec()))?;
            ask(&mut owner)?;
            assert_eq!(read().as_deref(), Some("old"));
            owner.absorb(E::Bytes(b"\x1b[?2026h\x1b[Hha".to_vec()))?;
            ask(&mut owner)?;
            assert_eq!(read(), None, "half a frame");
            owner.absorb(E::Bytes(format!("lf{end}").into_bytes()))?;
            if end.is_empty() {
                assert_eq!(read(), None, "half a frame");
                owner.absorb(E::Eof)?;
            }
            assert_eq!(read().as_deref(), Some("half"));
        }
        Ok(())
    }

    #[test]
    fn a_press_on_a_line_that_a_full_history_dropped_selects_no_other() {
        let mut host = Host::new();
        let above = |host: &Host| host.term.scrolled().unwrap().1;
        let mut count = 0;
        let mut print = |host: &mut Host| {
            host.term.feed(format!("line {count:05}.\r\n").as_bytes());
            count += 1;
            count
        };
        // The oldest rows go many at a time.
        let mut before = 0;
        while above(&host) >= before {
            before = above(&host);
            assert!(print(&mut host) < 50_000, "it keeps everything");
        }
        host.draw(false);
        let mut desk = Desk::new(1, &mut host);
        let (shown, kept) = (desk.look.view(host.frame), above(&host));
        let mut printed = print(&mut host);
        while above(&host) != kept {
            printed = print(&mut host);
            assert!(printed < 100_000, "never as many again");
        }
        host.draw(false);
        let now = desk.look.view(host.frame);
        // The cursor is in the last of 24 rows, below what was printed.
        let line = format!("line {:05}", printed - 23 + 3);
        for (view, line) in [(shown, None), (now, Some(line))] {
            let (at, text) = ([(3, 0); 2], None);
            desk.look.mark(1, Mark::From { view, at, text });
            let at = [(3, 9); 2];
            desk.look.mark(2, Mark::To { view, at });
            desk.look.ask(Act::Copy);
            desk.settle(&mut host);
            assert_eq!(desk.look.heard.pop_front(), Some(Heard::Copied(line)));
        }
    }

    #[test]
    fn a_row_that_changed_before_somebody_read_still_reaches_everybody_else() {
        for act in [Act::Stay, Act::Scroll(-900)] {
            let mut host = Host::new();
            host.term.feed("line\r\n".repeat(50).as_bytes());
            host.draw(false);
            let mut desk = Desk::new(1, &mut host);
            for step in 0..3 {
                let output = format!("\x1b[{};1Hchanged {step}", 5 + step);
                host.term.feed(output.as_bytes());
                desk.look.ask(act.clone());
                desk.settle(&mut host);
                host.draw(false);
                let row = PaintedRow::at(&host.live, 4 + step).unwrap();
                assert_eq!(row.text.trim_end(), format!("changed {step}"), "{act:?}");
            }
        }
    }

    #[test]
    fn an_answer_between_the_parts_of_a_long_press_does_not_pass_for_the_press() {
        let mut host = Host::new();
        let mut desk = Desk::new(1, &mut host);
        let (view, at) = (desk.look.view(host.frame), [(0, 0); 2]);
        desk.look.mark(4, Mark::Clear);
        desk.settle(&mut host);
        assert_eq!(desk.look.marks, 4);
        let text = Some("x".repeat(2 * TEXT + 1));
        desk.look.mark(5, Mark::From { view, at, text });
        let mut known = Vec::new();
        while let Some(act) = desk.look.next() {
            let ask = [&desk.name[..], &act].concat();
            let answer = host.readers.answer(&mut host.term, &ask, SEARCH);
            desk.look.hear(&answer.unwrap());
            known.push(desk.look.marks);
        }
        assert_eq!(known, [4, 4, 5]);
    }

    /// What a press on `view` and a drag along the row select.
    fn pressed(host: &mut Host, desk: &mut Desk, view: u32) -> Option<String> {
        let (at, text) = ([(3, 0); 2], None);
        desk.look.mark(1, Mark::From { view, at, text });
        let at = [(3, 7); 2];
        desk.look.mark(2, Mark::To { view, at });
        desk.look.ask(Act::Copy);
        desk.settle(host);
        match desk.look.heard.pop_front() {
            Some(Heard::Copied(text)) => text,
            heard => panic!("{heard:?}"),
        }
    }

    #[test]
    fn a_press_on_a_view_of_another_size_or_screen_selects_nothing() {
        let mut host = Host::new();
        host.term.feed("some words\r\n".repeat(50).as_bytes());
        host.draw(false);
        let mut desk = Desk::new(1, &mut host);
        let shown = |host: &Host, desk: &mut Desk| desk.look.view(host.frame);
        let before = shown(&host, &mut desk);
        assert_eq!(
            pressed(&mut host, &mut desk, before).as_deref(),
            Some("some wor")
        );
        desk.look.ask(Act::Clear);
        host.resize(40, 24);
        desk.settle(&mut host);
        assert_eq!(pressed(&mut host, &mut desk, before), None);
        let normal = shown(&host, &mut desk);
        host.term.feed("\x1b[?1049h\x1b[H".as_bytes());
        host.term.feed("full screen\r\n".repeat(9).as_bytes());
        host.draw(false);
        assert_eq!(pressed(&mut host, &mut desk, normal), None);
        let full = shown(&host, &mut desk);
        assert_eq!(
            pressed(&mut host, &mut desk, full).as_deref(),
            Some("full scr")
        );
        desk.look.ask(Act::Clear);
        desk.settle(&mut host);
        let full = shown(&host, &mut desk);
        host.term.feed(b"\x1b[?1049l");
        host.draw(false);
        assert_eq!(pressed(&mut host, &mut desk, full), None);
    }

    #[test]
    fn a_press_on_a_view_from_before_the_way_back_means_no_later_one() {
        let mut host = Host::new();
        let lines = |n| format!("line {n:03}\r\n");
        (host.term).feed((0..200).map(lines).collect::<String>().as_bytes());
        host.draw(false);
        let mut desk = Desk::new(1, &mut host);
        let up = |desk: &mut Desk, host: &mut Host, by| {
            desk.look.ask(Act::Scroll(by * crate::execution::ROW));
            desk.settle(host);
            desk.look.view(host.frame)
        };
        let before = up(&mut desk, &mut host, -20);
        desk.look.ask(Act::Home(false));
        desk.settle(&mut host);
        let now = up(&mut desk, &mut host, -90);
        assert_eq!(pressed(&mut host, &mut desk, before), None);
        // The fourth of 24 rows, 90 above the one with the cursor.
        assert_eq!(
            pressed(&mut host, &mut desk, now).as_deref(),
            Some("line 090")
        );
    }

    #[test]
    fn typing_in_a_full_screen_program_leaves_the_place_in_the_shell_as_in_an_ordinary_tab() {
        let mut host = Host::new();
        let mut desk = Desk::new(1, &mut host);
        let both = |host: &mut Host, desk: &mut Desk, bytes: &str| {
            host.term.feed(bytes.as_bytes());
            desk.own.feed(bytes.as_bytes());
            host.draw(false);
            desk.compare(host, bytes);
        };
        let lines = (0..200).map(|n| format!("line {n:03}\r\n"));
        both(&mut host, &mut desk, &lines.collect::<String>());
        let up = -20 * crate::execution::ROW;
        desk.look.ask(Act::Scroll(up));
        desk.reading.scroll(&mut desk.own, up).unwrap();
        desk.compare(&mut host, "above the shell");
        both(&mut host, &mut desk, "\x1b[?1049h");
        desk.look.ask(Act::Home(true));
        desk.reading.scroll(&mut desk.own, i32::MAX).unwrap();
        desk.compare(&mut host, "typed in the program");
        both(&mut host, &mut desk, "\x1b[?1049l");
        assert_eq!(desk.look.sight.as_ref().unwrap().place.0, 20);
        // The key that ended the program can get there first.
        desk.look.ask(Act::Home(true));
        desk.compare(&mut host, "typed in a program that has ended");
        assert_eq!(desk.look.sight.as_ref().unwrap().place.0, 20);
        // Typing in the shell itself goes back.
        desk.look.ask(Act::Home(false));
        desk.reading.scroll(&mut desk.own, i32::MAX).unwrap();
        desk.compare(&mut host, "typed in the shell");
        assert!(desk.look.sight.is_none());
    }

    #[test]
    fn a_refused_size_leaves_every_view_where_it_was() -> Result<()> {
        use crate::{B, Req, Tx, mpsc, protocol::LOOK};
        use std::{os::unix::net::UnixStream, sync::atomic::AtomicBool};
        let exec = crate::Execution::spawn(std::process::Command::new("/bin/cat"))?;
        let mut owner = crate::new_owner(exec, [1; 16], [2; 32]);
        let (queue, answers) = mpsc::sync_channel(8);
        let (signal, _peer) = UnixStream::pair()?;
        let signal = Arc::new(signal);
        let tx = Tx { queue, signal };
        let request = |op, data: Vec<u8>| Req {
            op,
            inc: [1; 16],
            key: [0; 32],
            data,
        };
        let alive = || Arc::new(AtomicBool::new(true));
        owner.call(
            request(B, u32::MAX.to_le_bytes().to_vec()),
            &tx,
            alive(),
            None,
        )?;
        owner.absorb(crate::E::Bytes(b"some words".to_vec()))?;
        let frame = owner.seq;
        // It has too few columns.
        let few = [[5u16, 24].map(u16::to_le_bytes).concat(), vec![]].concat();
        assert!(owner.resize_terminal(&request(0, few), &tx).is_err());
        let seen = Seen::Live(frame);
        for act in [
            Act::From {
                seen,
                at: [(0, 0); 2],
                text: None,
            },
            Act::To {
                seen,
                at: [(0, 3); 2],
            },
            Act::Copy,
        ] {
            let ask = [&[7; NAME][..], &serde_json::to_vec(&act)?].concat();
            owner.call(request(LOOK, ask), &tx, alive(), None)?;
        }
        let last = answers.try_iter().last().unwrap();
        let (_, _, answer) = crate::protocol::read(&mut &last[..])?;
        assert_eq!(decode(&answer)?.0.copied.as_deref(), Some("some"));
        Ok(())
    }

    #[test]
    fn a_selection_whose_text_changed_just_before_a_new_size_is_gone() {
        for (output, stays) in [("", true), ("\x1b[4;1HX", false)] {
            let mut host = Host::new();
            host.term.feed("some words\r\n".repeat(50).as_bytes());
            host.draw(false);
            let mut desk = Desk::new(1, &mut host);
            let view = desk.look.view(host.frame);
            assert!(pressed(&mut host, &mut desk, view).is_some());
            host.term.feed(output.as_bytes());
            host.resize(40, 24);
            desk.settle(&mut host);
            assert_eq!(desk.look.sight.is_some(), stays);
        }
    }

    #[test]
    fn a_search_goes_on_over_many_answers_until_something_is_typed() {
        for typed in [false, true] {
            let mut host = Host::new();
            host.term.feed(b"needle\r\n");
            host.term.feed("line\r\n".repeat(900).as_bytes());
            host.draw(false);
            let mut look = Desk::new(1, &mut host).look;
            look.find("needle".into(), true);
            let mut answer = |look: &mut Looking, patience| {
                let act = look.next().expect("nothing asked");
                let ask = [&[1; NAME][..], &act].concat();
                let answer = host.readers.answer(&mut host.term, &ask, patience);
                look.hear(&answer.unwrap());
            };
            // No time to look at all.
            answer(&mut look, Duration::ZERO);
            answer(&mut look, Duration::ZERO);
            if typed {
                look.ask(Act::Home(false));
                answer(&mut look, Duration::ZERO);
                assert_eq!(asked(&mut look), None);
                look.ask(Act::Stay);
            }
            while look.waiting.is_none() && (look.stale || !look.asks.is_empty()) {
                answer(&mut look, SEARCH);
            }
            let found = Heard::Found(Matches {
                at: 1,
                total: 1,
                more: false,
            });
            assert_eq!(look.heard.pop_front(), (!typed).then_some(found));
            let up = look.sight.map_or(0, |sight| sight.place.0);
            assert_eq!(up > 800, !typed, "{up}");
        }
    }

    #[test]
    fn the_count_of_a_search_is_not_told_once_there_is_a_newer_one() {
        let mut host = Host::new();
        host.term.feed(b"one two two\r\n");
        host.draw(false);
        let mut desk = Desk::new(1, &mut host);
        desk.look.find("one".into(), true);
        let ask = [&[1; NAME][..], &desk.look.next().unwrap()].concat();
        let answer = host.readers.answer(&mut host.term, &ask, SEARCH).unwrap();
        // It is typed on while the answer is on its way.
        desk.look.find("two".into(), true);
        desk.look.hear(&answer);
        desk.settle(&mut host);
        let heard: Vec<_> = desk.look.heard.drain(..).collect();
        assert!(
            matches!(heard[..], [Heard::Found(Matches { total: 2, .. })]),
            "{heard:?}"
        );
    }

    #[test]
    fn the_oldest_of_too_many_readers_goes_and_one_that_leaves_makes_room() {
        let mut host = Host::new();
        host.term.feed("line\r\n".repeat(90).as_bytes());
        host.draw(false);
        let mut ask = |name: u8, act: Act| {
            let act = serde_json::to_vec(&act).unwrap();
            let ask = [&[name; NAME][..], &act].concat();
            let answer = host.readers.answer(&mut host.term, &ask, SEARCH).unwrap();
            (!answer.is_empty()).then(|| decode(&answer).unwrap().0.reading)
        };
        for name in 0..8 {
            assert_eq!(ask(name, Act::Scroll(-900)), Some(true));
        }
        assert_eq!(ask(3, Act::Leave), None);
        assert_eq!(ask(8, Act::Scroll(-900)), Some(true));
        assert_eq!(ask(0, Act::Stay), Some(true));
        // Now 1 was not heard of for the longest time.
        assert_eq!(ask(9, Act::Scroll(-900)), Some(true));
        assert_eq!(ask(1, Act::Stay), Some(false));
        assert_eq!(ask(2, Act::Stay), Some(true));
        assert!(
            host.readers
                .answer(&mut host.term, b"short", SEARCH)
                .is_err()
        );
    }
}
