//! What a program tells its tab apart from the screen: a title, the bell and how the cursor is
//! to look. The owner says it to each pane on the same computer that asked, when it changes.
//! It is no part of the sequence of screens, so other viewers never see it.
use crate::{
    Tx,
    engine::{Engine, Shape},
    io::bad,
    protocol::{END, SIGNS, frame},
    wire::{HOSTED_LIMIT, LOCAL_LIMIT},
};
use serde::{Deserialize, Serialize};
use std::{
    io::Result,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Signs {
    pub title: String,
    /// Goes up when the bell rang, so that a pane that missed that still sees it.
    pub bells: u32,
    pub shape: Option<Shape>,
    pub steady: bool,
    /// This owner takes whole keys and the mouse (`HAND`).
    #[serde(default)]
    pub hand: bool,
    /// It takes grids up to `LOCAL_LIMIT`.
    #[serde(default)]
    pub large: bool,
    /// The process ID of the shell while it runs, on this same computer.
    #[serde(default)]
    pub shell: Option<u32>,
}

/// The owner's side.
#[derive(Default)]
pub(crate) struct Teller {
    shell: Option<u32>,
    now: Signs,
    heard_by: Vec<(Tx, Arc<AtomicBool>)>,
}

impl Teller {
    pub const MOST: usize = crate::VIEWS;

    /// Tell this one from now on, and how it stands.
    pub fn begin(&mut self, term: &mut Engine, tx: &Tx, alive: Arc<AtomicBool>) -> Result<()> {
        self.tell(term)?;
        if self.heard_by.len() == Self::MOST {
            return Err(bad("subscriber limit"));
        }
        // Nobody looked while nobody listened. The engine still knows that the bell rang.
        self.now = self.read(term)?;
        crate::try_send(tx, frame(SIGNS, 0, &serde_json::to_vec(&self.now)?));
        self.heard_by.push((tx.clone(), alive));
        Ok(())
    }

    /// The process ID of the shell, or that it ended. Something that it left behind can hold
    /// the terminal open for long after that.
    pub fn shell(&mut self, term: &mut Engine, shell: Option<u32>) -> Result<()> {
        if self.shell == shell {
            return Ok(());
        }
        self.shell = shell;
        self.tell(term)
    }

    /// The program wrote. Say what is different now.
    pub fn tell(&mut self, term: &mut Engine) -> Result<()> {
        (self.heard_by).retain(|(_, alive)| alive.load(Ordering::Acquire));
        if self.heard_by.is_empty() {
            return Ok(());
        }
        let now = self.read(term)?;
        if now != self.now {
            self.now = now;
            let said = Arc::new(frame(SIGNS, 0, &serde_json::to_vec(&self.now)?));
            // One that does not read is let go. Its relay asks again, and misses no bell.
            (self.heard_by).retain(|(tx, _)| tx.try_send(said.clone()).is_ok());
        }
        Ok(())
    }

    /// The program is gone, and has said all of it.
    pub fn end(&mut self) {
        for (tx, _) in self.heard_by.drain(..) {
            crate::try_send(&tx, frame(END, 0, b""));
        }
    }

    fn read(&self, term: &mut Engine) -> Result<Signs> {
        let (shape, blinks) = term.cursor()?;
        Ok(Signs {
            title: term.title()?.into_owned(),
            bells: self.now.bells.wrapping_add(term.take_bell().into()),
            shape,
            steady: !blinks,
            hand: true,
            large: true,
            shell: self.shell,
        })
    }
}

/// The pane's side.
#[derive(Default)]
pub(crate) struct Heeded {
    /// None until the owner said something. One that an older Kajo started never does.
    now: Option<Signs>,
    title: Option<String>,
    shell: Option<Option<u32>>,
    rang: bool,
}

impl Heeded {
    /// True if the cursor is to look different, or the mouse can go to the program from now on.
    pub fn hear(&mut self, b: &[u8]) -> bool {
        let Ok(said) = serde_json::from_slice::<Signs>(b) else {
            return false;
        };
        let was = self.now.take();
        // What rang before the tab was opened is over.
        self.rang |= was.as_ref().is_some_and(|was| was.bells != said.bells);
        if was.as_ref().map_or("", |was| &was.title) != said.title {
            self.title = Some(said.title.clone());
        }
        if was.as_ref().and_then(|was| was.shell) != said.shell {
            self.shell = Some(said.shell);
        }
        let seen = |signs: &Signs| (signs.shape, signs.steady, signs.hand);
        let changed = seen(&was.unwrap_or_default()) != seen(&said);
        self.now = Some(said);
        changed
    }

    /// The cursor's shape, and whether it blinks.
    pub fn cursor(&self) -> (Option<Shape>, bool) {
        (self.now.as_ref()).map_or((None, true), |now| (now.shape, !now.steady))
    }

    /// Whether the owner takes whole keys and the mouse.
    pub fn hand(&self) -> bool {
        self.now.as_ref().is_some_and(|now| now.hand)
    }

    /// The largest grid that the owner takes.
    pub fn limit(&self) -> [u16; 2] {
        match &self.now {
            Some(now) if now.large => LOCAL_LIMIT,
            _ => HOSTED_LIMIT,
        }
    }

    /// The title, if it changed since the last call.
    pub fn take_title(&mut self) -> Option<String> {
        self.title.take()
    }

    /// The process ID of the shell, or none once it ended, if that changed since the last call.
    pub fn take_shell(&mut self) -> Option<Option<u32>> {
        self.shell.take()
    }

    /// Whether the bell rang since the last call.
    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.rang)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{append_cell, terminal};
    use std::{os::unix::net::UnixStream, sync::mpsc};

    struct Ear {
        heard: mpsc::Receiver<Arc<Vec<u8>>>,
        alive: Arc<AtomicBool>,
        heeded: Heeded,
        _wake: UnixStream,
    }

    impl Ear {
        fn new(teller: &mut Teller, term: &mut Engine, room: usize) -> Result<Self> {
            let (queue, heard) = mpsc::sync_channel(room);
            let (signal, wake) = UnixStream::pair()?;
            let signal = Arc::new(signal);
            let alive = Arc::new(AtomicBool::new(true));
            teller.begin(term, &Tx { queue, signal }, alive.clone())?;
            let mut ear = Self {
                heard,
                alive,
                heeded: Heeded::default(),
                _wake: wake,
            };
            ear.listen();
            Ok(ear)
        }

        /// How much was said, and whether the cursor is to look different.
        fn listen(&mut self) -> (usize, bool) {
            let said = self.heard.try_iter().collect::<Vec<_>>();
            let mut changed = false;
            for frame in &said {
                assert_eq!(frame[4], SIGNS);
                changed |= self.heeded.hear(&frame[17..]);
            }
            (said.len(), changed)
        }
    }

    #[test]
    fn a_tab_hears_each_change_once_and_how_it_stood_when_it_opened() -> Result<()> {
        let (mut term, mut teller) = (terminal()?, Teller::default());
        let say = |teller: &mut Teller, term: &mut Engine, output: &str| {
            term.feed(output.as_bytes());
            teller.tell(term).unwrap();
        };
        // Before anybody listened: the title stands, the bell is over.
        say(&mut teller, &mut term, "\x1b]2;building\x07\x07\x1b[5 q");
        let mut ear = Ear::new(&mut teller, &mut term, 8)?;
        assert_eq!(ear.heeded.take_title().as_deref(), Some("building"));
        assert_eq!(ear.heeded.take_title(), None);
        assert!(!ear.heeded.take_bell());
        assert_eq!(ear.heeded.cursor(), (Some(Shape::Bar), true));
        assert!(ear.heeded.hand());
        // Only text.
        say(&mut teller, &mut term, "some words\r\n");
        assert_eq!(ear.listen(), (0, false));
        say(&mut teller, &mut term, "\x07");
        assert_eq!(ear.listen(), (1, false));
        assert!(ear.heeded.take_bell() && !ear.heeded.take_bell());
        assert_eq!(ear.heeded.take_title(), None);
        say(&mut teller, &mut term, "\x1b[2 q");
        assert_eq!(ear.listen(), (1, true));
        assert_eq!(ear.heeded.cursor(), (Some(Shape::Block), false));
        // A second tab hears it all too, and the first hears nothing of that.
        let mut other = Ear::new(&mut teller, &mut term, 8)?;
        assert_eq!(other.heeded.take_title().as_deref(), Some("building"));
        assert_eq!(ear.listen(), (0, false));
        say(&mut teller, &mut term, "\x1b]2;\x07");
        for ear in [&mut ear, &mut other] {
            assert_eq!(ear.listen(), (1, false));
            assert_eq!(ear.heeded.take_title().as_deref(), Some(""));
            assert!(!ear.heeded.take_bell());
        }
        Ok(())
    }

    #[test]
    fn a_tab_that_opens_as_the_shell_ends_does_not_get_its_number() -> Result<()> {
        let exec = crate::Execution::spawn(std::process::Command::new("/bin/cat"))?;
        let mut owner = crate::new_owner(exec, [1; 16], [2; 32]);
        owner.tell_shell()?;
        let shell = owner.exec.child.id();
        let (queue, heard) = mpsc::sync_channel(4);
        let (signal, _wake) = UnixStream::pair()?;
        let signal = Arc::new(signal);
        let tx = Tx { queue, signal };
        for wanted in [Some(shell), None] {
            let ask = crate::Req {
                op: SIGNS,
                inc: [1; 16],
                key: [0; 32],
                data: vec![],
            };
            owner.call(ask, &tx, Arc::new(AtomicBool::new(true)), None)?;
            let said = heard.try_iter().last().unwrap();
            assert_eq!(serde_json::from_slice::<Signs>(&said[17..])?.shell, wanted);
            owner.exec.child.kill()?;
            owner.exec.child.wait()?;
        }
        Ok(())
    }

    #[test]
    fn a_tab_that_asks_after_the_end_hears_how_it_ended_and_that_this_is_all() -> Result<()> {
        let exec = crate::Execution::spawn(std::process::Command::new("/bin/cat"))?;
        let mut owner = crate::new_owner(exec, [1; 16], [2; 32]);
        owner.absorb(crate::E::Bytes(b"\x1b]2;done\x07".to_vec()))?;
        owner.absorb(crate::E::Eof)?;
        let (queue, heard) = mpsc::sync_channel(4);
        let (signal, _wake) = UnixStream::pair()?;
        let signal = Arc::new(signal);
        let ask = crate::Req {
            op: SIGNS,
            inc: [1; 16],
            key: [0; 32],
            data: vec![],
        };
        let alive = Arc::new(AtomicBool::new(true));
        owner.call(ask, &Tx { queue, signal }, alive, None)?;
        let said = heard.try_iter().collect::<Vec<_>>();
        let kinds = said.iter().map(|frame| frame[4]).collect::<Vec<_>>();
        assert_eq!(kinds, [SIGNS, END]);
        let first = serde_json::from_slice::<Signs>(&said[0][17..])?;
        assert_eq!(first.title, "done");
        Ok(())
    }

    #[test]
    fn a_tab_that_does_not_read_is_let_go_and_misses_no_bell() -> Result<()> {
        let (mut term, mut teller) = (terminal()?, Teller::default());
        let mut slow = Ear::new(&mut teller, &mut term, 1)?;
        let mut quick = Ear::new(&mut teller, &mut term, 8)?;
        for n in 0..4 {
            term.feed(format!("\x1b]2;step {n}\x07").as_bytes());
            teller.tell(&mut term)?;
        }
        assert_eq!((slow.listen().0, quick.listen().0), (1, 4));
        assert_eq!(teller.heard_by.len(), 1);
        term.feed(b"\x07");
        teller.tell(&mut term)?;
        // Its relay asks again.
        let again = Ear::new(&mut teller, &mut term, 8)?;
        for said in again.heeded.now.iter() {
            assert!(!slow.heeded.hear(&serde_json::to_vec(said)?));
        }
        assert!(slow.heeded.take_bell());
        assert_eq!(slow.heeded.take_title().as_deref(), Some("step 3"));
        // One that is gone is forgotten, and there is a limit.
        again.alive.store(false, Ordering::Release);
        teller.tell(&mut term)?;
        assert_eq!(teller.heard_by.len(), 1);
        let more = (1..Teller::MOST).map(|_| Ear::new(&mut teller, &mut term, 8));
        let more = more.collect::<Result<Vec<_>>>()?;
        assert!(Ear::new(&mut teller, &mut term, 8).is_err());
        drop(more);
        // At the end each hears that this was all.
        teller.end();
        assert_eq!(quick.heard.try_iter().last().unwrap()[4], END);
        assert!(teller.heard_by.is_empty());
        Ok(())
    }

    #[test]
    fn telling_a_tab_takes_no_changed_row_from_the_screen() -> Result<()> {
        let (mut term, mut teller) = (terminal()?, Teller::default());
        let _ear = Ear::new(&mut teller, &mut term, 8)?;
        term.rows(true, 0, append_cell)?;
        term.feed(b"\x1b[3;1Hhere\x1b]2;title\x07");
        teller.tell(&mut term)?;
        teller.tell(&mut term)?;
        let rows = term.rows(false, 0, append_cell)?;
        assert!(rows.iter().any(|(y, _)| *y == 2), "{rows:?}");
        Ok(())
    }

    #[test]
    fn what_an_owner_says_wrongly_changes_nothing() {
        let mut heeded = Heeded::default();
        assert_eq!(heeded.cursor(), (None, true));
        for said in [&b"{}"[..], b"", b"\xff", b"[1,2]"] {
            assert!(!heeded.hear(said));
        }
        assert_eq!(heeded.take_title(), None);
        assert!(!heeded.take_bell());
        // It says nothing of keys and the mouse, so it gets none.
        let older = br#"{"title":"","bells":0,"shape":null,"steady":true}"#;
        assert!(heeded.hear(older));
        assert!(!heeded.hand() && heeded.take_shell().is_none());
        let newer = br#"{"title":"","bells":0,"shape":null,"steady":true,"hand":true,"shell":7}"#;
        assert!(heeded.hear(newer) && heeded.hand());
        assert!(!heeded.hear(newer));
        assert_eq!(
            (heeded.take_shell(), heeded.take_shell()),
            (Some(Some(7)), None)
        );
        assert!(!heeded.hear(br#"{"title":"","bells":0,"shape":null,"steady":true,"hand":true}"#));
        assert_eq!(
            (heeded.take_shell(), heeded.take_shell()),
            (Some(None), None)
        );
    }
}
