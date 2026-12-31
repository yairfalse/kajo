//! Updates on their way to a viewer over a slow connection.
//!
//! A program can change its screen faster than a connection carries it. What was sent waits
//! in the buffers of SSH and of the network, where nobody can take it back, and the viewer
//! falls ever further behind. So a viewer says what it has, only so much is on the way
//! beyond that, and what does not fit is joined to one update: the newest screen.
//!
//! How much that is depends on the connection, so it grows while the answers come as fast
//! as ever and shrinks when they take longer: then a queue is building up somewhere.
use super::protocol::{JOINED, ROWS};
use super::wire;
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

/// What may be on the way unseen on any connection: an eighth of a second at 1 Mbit/s.
const LEAST: usize = 16 * 1024;
/// And on the best one: 40 Mbit/s to another continent and back.
const MOST: usize = 1024 * 1024;
/// What SSH and the network add to an update, about.
const EXTRA: usize = 64;
/// An answer that takes this much longer than the fastest had to queue.
const QUEUED: Duration = Duration::from_millis(60);

/// Kind, sequence and payload of a frame.
pub type Update = (u8, u64, Vec<u8>);

#[derive(Default)]
pub struct Flow {
    /// The viewer says what it has. Everything goes at once to one that does not.
    listens: bool,
    /// Sequence, size and time of what the viewer has not seen yet.
    way: VecDeque<(u64, usize, Instant)>,
    /// How much more than `LEAST` may be on the way.
    more: usize,
    fastest: Option<Duration>,
    joined: Option<Joined>,
}

/// The newest version of every row that changed from `first` to `last`.
struct Joined {
    first: u64,
    last: u64,
    meta: [u16; 10],
    rows: BTreeMap<u16, Vec<u8>>,
}

impl Flow {
    pub fn listen(&mut self) {
        self.listens = true;
    }

    /// The next update from the owner, and what to send now.
    pub fn offer(
        &mut self,
        seq: u64,
        p: &[u8],
        now: Instant,
    ) -> Result<Option<Update>, &'static str> {
        if self.joined.is_none() && self.room(p.len()) {
            self.sent(seq, p.len(), now);
            return Ok(Some((ROWS, seq, p.to_vec())));
        }
        let (meta, rows) = wire::parts(p)?;
        let joined = self.joined.get_or_insert(Joined {
            first: seq,
            last: seq - 1,
            meta,
            rows: BTreeMap::new(),
        });
        // The viewer could no longer notice that one is missing.
        if joined.last + 1 != seq {
            return Err("an update is missing");
        }
        if joined.meta[..2] != meta[..2] {
            // A new size comes with every row.
            joined.rows.clear();
        }
        (joined.last, joined.meta) = (seq, meta);
        for (y, row) in rows {
            joined.rows.insert(y, row.to_vec());
        }
        Ok(self.next(now))
    }

    /// The viewer has everything up to `seq`: what to send now.
    pub fn seen(&mut self, seq: u64, now: Instant) -> Option<Update> {
        let (mut bytes, mut took) = (0, None);
        while let Some((_, size, since)) = self.way.pop_front_if(|(sent, ..)| *sent <= seq) {
            bytes += size;
            took = Some(now.saturating_duration_since(since));
        }
        if let Some(took) = took {
            let fastest = self.fastest.map_or(took, |fastest| fastest.min(took));
            self.fastest = Some(fastest);
            if took > fastest + QUEUED {
                self.more /= 2;
            } else if self.joined.is_some() {
                // Something waits although nothing queues.
                self.more = (self.more + bytes / 4).min(MOST - LEAST);
            }
        }
        self.next(now)
    }

    /// What still waits, before the end.
    pub fn rest(&mut self, now: Instant) -> Option<Update> {
        let joined = self.joined.take()?;
        let rows: Vec<_> = joined.rows.into_iter().collect();
        let mut p = joined.first.to_le_bytes().to_vec();
        p.extend(wire::delta(joined.meta, &rows));
        self.sent(joined.last, p.len(), now);
        Some((JOINED, joined.last, p))
    }

    fn next(&mut self, now: Instant) -> Option<Update> {
        let bytes = self.joined.as_ref()?.rows.values().map(Vec::len).sum();
        self.room(bytes).then(|| self.rest(now))?
    }

    /// One update can always go, however large it is.
    fn room(&self, bytes: usize) -> bool {
        let way: usize = self.way.iter().map(|(_, bytes, _)| bytes).sum();
        way == 0 || way + bytes + EXTRA <= LEAST + self.more
    }

    fn sent(&mut self, seq: u64, bytes: usize, now: Instant) {
        if self.listens {
            self.way.push_back((seq, bytes + EXTRA, now));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ACK, CAPS, END, PROFILE};
    use kajo_client_core::session::{Event, Session};

    const COLS: u16 = 32;
    fn row(text: u8) -> Vec<u8> {
        (0..COLS)
            .flat_map(|_| [0, 1, 0, 1, 0, text, 0, 0])
            .collect()
    }
    /// An update of a screen of `height` rows that shows `text` in `rows`.
    fn update(height: u16, rows: impl IntoIterator<Item = u16>, text: u8) -> Vec<u8> {
        let rows: Vec<_> = rows.into_iter().map(|y| (y, row(text))).collect();
        wire::delta([COLS, height, 0, 0, 0, 1, 0, 0, 0, 0], &rows)
    }
    fn viewer(height: u16) -> (Session, u64) {
        let mut s = Session::default();
        let g = s.attach();
        s.frame(g, CAPS, 0, PROFILE);
        assert_eq!(
            s.frame(g, ROWS, 1, &update(height, 0..height, b'-')),
            Event::Screen
        );
        s.frame(g, ACK, 0, b"observer");
        (s, g)
    }
    fn text(s: &Session) -> String {
        s.replica.grid().rows.iter().map(|r| r[5] as char).collect()
    }

    /// Offers changes of row 0 until one waits, and says which.
    fn fill(flow: &mut Flow, s: &mut Session, g: u64, height: u16, mut seq: u64) -> u64 {
        while let Some((k, n, p)) = offer(flow, seq, &update(height, [0], b'a')) {
            assert_eq!((k, n), (ROWS, seq));
            assert_eq!(s.frame(g, k, n, &p), Event::Screen);
            seq += 1;
            assert!(seq < 1000, "nothing ever waits");
        }
        seq
    }
    fn offer(flow: &mut Flow, seq: u64, p: &[u8]) -> Option<Update> {
        flow.offer(seq, p, Instant::now()).unwrap()
    }

    #[test]
    fn without_a_word_from_the_viewer_every_update_goes_at_once() {
        let mut flow = Flow::default();
        for seq in 2..200 {
            let p = update(2, 0..2, b'a');
            assert_eq!(offer(&mut flow, seq, &p), Some((ROWS, seq, p)));
        }
        assert_eq!(flow.rest(Instant::now()), None);
    }

    #[test]
    fn a_viewer_that_falls_behind_gets_the_newest_of_each_row_next() {
        let ((mut s, g), now) = (viewer(3), Instant::now());
        let mut flow = Flow::default();
        flow.listen();
        let first = fill(&mut flow, &mut s, g, 3, 2);
        for seq in first + 1..=200 {
            let (y, text) = ((seq % 3) as u16, b'a' + (seq % 26) as u8);
            assert_eq!(offer(&mut flow, seq, &update(3, [y], text)), None);
        }
        let (k, n, p) = flow.seen(9, now).unwrap();
        assert_eq!((k, n), (JOINED, 200));
        assert_eq!(s.frame(g, k, n, &p), Event::Screen);
        // The last updates: 198 for row 0, 199 for row 1, 200 for row 2.
        let shown = |seq: u64| (b'a' + (seq % 26) as u8) as char;
        assert_eq!(
            text(&s),
            [198, 199, 200].map(shown).iter().collect::<String>()
        );
        // It goes on as before.
        assert_eq!(flow.seen(200, now), None);
        let p = update(3, [0], b'!');
        assert_eq!(offer(&mut flow, 201, &p), Some((ROWS, 201, p.clone())));
        assert_eq!(s.frame(g, ROWS, 201, &p), Event::Screen);
    }

    #[test]
    fn one_update_goes_however_large_it_is() {
        let mut flow = Flow::default();
        flow.listen();
        let large = vec![0; 2 * MOST];
        assert!(offer(&mut flow, 2, &large).is_some());
        assert_eq!(offer(&mut flow, 3, &update(2, [0], b'a')), None);
        assert_eq!(flow.seen(2, Instant::now()).unwrap().1, 3);
    }

    #[test]
    fn the_largest_screen_is_joined_too() {
        let height = wire::LOCAL_LIMIT[1];
        let (mut s, g) = viewer(height);
        let mut flow = Flow::default();
        flow.listen();
        let first = fill(&mut flow, &mut s, g, height, 2);
        let next = update(height, 0..height, b'z');
        assert_eq!(offer(&mut flow, first + 1, &next), None);
        let (k, n, p) = flow.seen(first - 1, Instant::now()).unwrap();
        assert_eq!((k, n), (JOINED, first + 1));
        assert_eq!(s.frame(g, k, n, &p), Event::Screen);
        assert_eq!(text(&s), "z".repeat(height.into()));
    }

    #[test]
    fn a_new_size_replaces_what_waited() {
        let (mut s, g) = viewer(3);
        let mut flow = Flow::default();
        flow.listen();
        let first = fill(&mut flow, &mut s, g, 3, 2);
        assert_eq!(offer(&mut flow, first + 1, &update(3, [2], b'x')), None);
        assert_eq!(offer(&mut flow, first + 2, &update(2, 0..2, b'b')), None);
        assert_eq!(offer(&mut flow, first + 3, &update(2, [1], b'c')), None);
        let (k, n, p) = flow.seen(first - 1, Instant::now()).unwrap();
        assert_eq!(s.frame(g, k, n, &p), Event::Screen);
        assert_eq!(text(&s), "bc");
    }

    #[test]
    fn the_last_screen_goes_before_the_end() {
        let (mut s, g) = viewer(2);
        let mut flow = Flow::default();
        flow.listen();
        let first = fill(&mut flow, &mut s, g, 2, 2);
        assert_eq!(offer(&mut flow, first + 1, &update(2, [1], b'z')), None);
        let (k, n, p) = flow.rest(Instant::now()).unwrap();
        assert_eq!(s.frame(g, k, n, &p), Event::Screen);
        assert_eq!(s.frame(g, END, first + 2, b""), Event::End);
        assert_eq!(text(&s), "az");
        assert_eq!(flow.rest(Instant::now()), None);
    }

    #[test]
    fn a_missing_update_is_noticed_on_both_sides() {
        let ((mut s, g), now) = (viewer(2), Instant::now());
        let mut flow = Flow::default();
        flow.listen();
        let first = fill(&mut flow, &mut s, g, 2, 2);
        let p = update(2, [0], b'a');
        assert!(flow.offer(first + 2, &p, now).is_err());
        // And one between the last update and the joined ones.
        let (mut s, g) = viewer(2);
        let (k, n, p) = flow.rest(now).unwrap();
        assert!(matches!(s.frame(g, k, n, &p), Event::Lost(..)));
    }

    /// A program that fills a screen of about 16 KiB every 35 ms, for ten seconds, and a
    /// link that carries `rate` bytes in a millisecond, given the time, and takes `delay`
    /// ms each way. Returns when each update arrives and how old it is then.
    fn link(rate: impl Fn(usize) -> usize, delay: usize) -> Vec<(usize, usize)> {
        let (start, screen) = (Instant::now(), update(60, 0..60, b'a'));
        let at = |ms: usize| start + Duration::from_millis(ms as u64);
        let mut flow = Flow::default();
        flow.listen();
        let (mut free, mut way, mut answers) = (0, VecDeque::new(), VecDeque::new());
        let mut arrived = Vec::new();
        for ms in 0..10_000 {
            let mut go = |next: Option<Update>, way: &mut VecDeque<(usize, u64)>| {
                if let Some((_, n, p)) = next {
                    free = free.max(ms) + p.len().div_ceil(rate(ms));
                    way.push_back((free + delay, n));
                }
            };
            // Update n is made at (n - 2) * 35 ms.
            if ms % 35 == 0 {
                let next = flow.offer(2 + (ms / 35) as u64, &screen, at(ms));
                go(next.unwrap(), &mut way);
            }
            while let Some((_, n)) = way.pop_front_if(|(when, _)| *when <= ms) {
                answers.push_back((ms + delay, n));
                arrived.push((ms, ms - (n as usize - 2) * 35));
            }
            while let Some((_, n)) = answers.pop_front_if(|(when, _)| *when <= ms) {
                go(flow.seen(n, at(ms)), &mut way);
            }
        }
        arrived
    }
    /// How many arrive a second, and the greatest age, in the last four seconds.
    fn settled(arrived: &[(usize, usize)]) -> (usize, usize) {
        let last = arrived.iter().filter(|(when, _)| *when >= 6_000);
        (
            last.clone().count() / 4,
            last.map(|(_, age)| *age).max().unwrap(),
        )
    }

    #[test]
    fn a_slow_link_shows_the_newest_screen() {
        // 1 Mbit/s, a quarter of what the program makes: a screen alone takes 126 ms.
        let (count, oldest) = settled(&link(|_| 125, 50));
        assert!(count >= 5 && oldest < 350, "{count} a second, {oldest} ms");
    }

    #[test]
    fn a_good_link_shows_every_screen_however_far_it_goes() {
        let screen = update(60, 0..60, b'a').len();
        // 100, 20 and 5 Mbit/s.
        for (rate, delay) in [
            (12_500, 10),
            (12_500, 50),
            (12_500, 150),
            (2_500, 25),
            (625, 30),
        ] {
            let (count, oldest) = settled(&link(|_| rate, delay));
            assert_eq!(count, 28, "at {rate} and {delay}");
            // One may still have waited for the next.
            let way = delay + screen.div_ceil(rate);
            assert!(
                oldest <= way + 35,
                "{oldest} ms, not {way}, at {rate} and {delay}"
            );
        }
    }

    #[test]
    fn a_link_that_becomes_slow_catches_up_with_the_newest_screen() {
        let arrived = link(|ms| if ms < 4_000 { 12_500 } else { 125 }, 50);
        let (count, oldest) = settled(&arrived);
        assert!(count >= 4 && oldest < 350, "{count} a second, {oldest} ms");
        // And one that becomes good shows them all again.
        let arrived = link(|ms| if ms < 4_000 { 125 } else { 12_500 }, 50);
        assert_eq!(settled(&arrived).0, 28);
    }
}
