//! What a pane tells a program apart from text: whole keys, the mouse and the wheel. Which bytes
//! that makes depends on what the program asked for, and only the owner knows that in time. So
//! the pane says what happened, and the owner makes the bytes.
use crate::{engine::Key, execution::Execution};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, io::Result};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Hand<'a> {
    Press {
        code: u16,
        mods: u16,
        consumed: u16,
        text: Cow<'a, str>,
        plain: u32,
        action: i32,
        otherwise: Option<Plain>,
    },
    /// A pointer event, in xterm's button codes.
    Mouse {
        button: u8,
        up: bool,
        x: u16,
        y: u16,
    },
    /// Rows turned on the wheel in a full-screen program, up when negative.
    Wheel(i32),
}

/// What a key sends to a program that does not ask for whole keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Plain {
    /// A cursor key (A/B/C/D/H/F).
    Key(u8),
    Text(Vec<u8>),
}

impl<'a> Hand<'a> {
    pub fn press(key: &Key<'a>, otherwise: Option<Plain>) -> Self {
        Self::Press {
            code: key.code,
            mods: key.mods,
            consumed: key.consumed,
            text: key.text.into(),
            plain: key.plain,
            action: key.action,
            otherwise,
        }
    }

    /// Movement and the wheel. If one is lost, nobody misses it and what follows still counts.
    pub fn passes(&self) -> bool {
        match self {
            Self::Press { .. } => false,
            Self::Mouse { button, .. } => *button >= 32,
            Self::Wheel(_) => true,
        }
    }

    /// Something was typed or clicked. Once a program or its control is gone, only that is
    /// missing: nobody waits any more to hear that a key went up.
    pub fn typed(&self) -> bool {
        match self {
            Self::Press { action, .. } => *action != 0,
            Self::Mouse { button, up, .. } => !up && *button < 32,
            Self::Wheel(_) => false,
        }
    }

    /// What it sends to the program in front, as that asked. Often nothing.
    pub fn bytes(&self, exec: &Execution) -> Result<Vec<u8>> {
        match self {
            Self::Press {
                code,
                mods,
                consumed,
                text,
                plain,
                action,
                otherwise,
            } => {
                let whole = exec.press_bytes(&Key {
                    code: *code,
                    mods: *mods,
                    consumed: *consumed,
                    text,
                    plain: *plain,
                    action: *action,
                })?;
                Ok(match (whole, otherwise) {
                    (Some(whole), _) => whole,
                    (None, Some(Plain::Key(key))) => exec.key_bytes(&[*key])?,
                    (None, Some(Plain::Text(text))) => text.clone(),
                    (None, None) => Vec::new(),
                })
            }
            Self::Mouse { button, up, x, y } => exec.pointer_bytes(*button, *up, *x, *y),
            Self::Wheel(rows) => exec.wheel_bytes(*rows),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Read,
        process::Command,
        time::{Duration, Instant},
    };

    /// Shift+Return. The key has the same code on both systems.
    fn shift_return(action: i32, otherwise: Option<Plain>) -> Hand<'static> {
        let key = Key {
            code: 36,
            mods: 1,
            consumed: 0,
            text: "",
            plain: 13,
            action,
        };
        Hand::press(&key, otherwise)
    }

    fn mouse(button: u8, x: u16) -> Hand<'static> {
        let (up, y) = (false, 2);
        Hand::Mouse { button, up, x, y }
    }

    #[test]
    fn a_program_hears_of_keys_and_the_mouse_what_it_asks_for_at_that_moment() -> Result<()> {
        let mut exec = Execution::spawn(Command::new("/bin/cat"))?;
        let mut sent = |modes: &str, hand: Hand| {
            exec.term.feed(modes.as_bytes());
            let said = serde_json::to_vec(&hand).unwrap();
            let heard: Hand = serde_json::from_slice(&said).unwrap();
            assert_eq!(heard, hand);
            String::from_utf8(heard.bytes(&exec).unwrap()).unwrap()
        };
        let enter = || shift_return(1, Some(Plain::Text(b"\r".to_vec())));
        assert_eq!(sent("", enter()), "\r");
        // As Claude Code asks, and as it leaves.
        assert_eq!(sent("\x1b[>5u", enter()), "\x1b[13;2u");
        assert_eq!(sent("\x1b[<u", enter()), "\r");
        // Not shown yet, because the program is still drawing.
        assert_eq!(sent("\x1b[?2026h\x1b[>5u", enter()), "\x1b[13;2u");
        assert_eq!(sent("\x1b[<u\x1b[?2026l", enter()), "\r");
        assert_eq!(sent("", shift_return(0, None)), "");
        let up = || shift_return(1, Some(Plain::Key(b'A')));
        assert_eq!(sent("", up()), "\x1b[A");
        assert_eq!(sent("\x1b[?1h", up()), "\x1bOA");
        // A backslash and a quote stand differently in what is said.
        for text in ["\\", "\"", "\u{5e9}"] {
            let key = Key {
                code: 0,
                mods: 0,
                consumed: 0,
                text,
                plain: 0,
                action: 1,
            };
            let typed = Hand::press(&key, Some(Plain::Text(text.into())));
            assert_eq!(sent("", typed.clone()), text);
            assert_eq!(sent("\x1b[>5u", typed), text);
            assert_eq!(sent("\x1b[<u", Hand::Wheel(1)), "");
        }
        assert_eq!(sent("", mouse(0, 3)), "");
        assert_eq!(sent("\x1b[?1000h\x1b[?1006h", mouse(0, 3)), "\x1b[<0;3;2M");
        assert_eq!(sent("", mouse(35, 3)), "", "it did not ask for movement");
        assert_eq!(
            sent("\x1b[?1049h", Hand::Wheel(-2)),
            "",
            "it follows the mouse by now"
        );
        assert_eq!(sent("\x1b[?1000l", Hand::Wheel(-2)), "\x1bOA\x1bOA");
        Ok(())
    }

    #[test]
    fn moving_the_mouse_over_a_program_that_does_not_read_costs_nothing() -> Result<()> {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "stty raw -echo; echo ready; exec cat"]);
        let mut exec = Execution::spawn(cmd)?;
        let program = exec.child.id() as libc::pid_t;
        let signal = |signal| assert_eq!(unsafe { libc::kill(program, signal) }, 0);
        let mut said = Vec::new();
        let mut listen = |exec: &mut Execution, done: &dyn Fn(&[u8]) -> bool| {
            let until = Instant::now() + Duration::from_secs(10);
            while !done(&said) {
                assert!(Instant::now() < until, "{} bytes", said.len());
                let mut some = [0; 4096];
                match exec.master.read(&mut some) {
                    Ok(n) => said.extend(&some[..n]),
                    Err(_) => std::thread::sleep(Duration::from_millis(1)),
                }
            }
        };
        listen(&mut exec, &|said| said.ends_with(b"ready\n"));
        signal(libc::SIGSTOP);
        exec.term.feed(b"\x1b[?1003h\x1b[?1006h\x1b[>5u");
        // More than any terminal keeps, in pieces of different lengths.
        let mut longest = Duration::ZERO;
        for n in 0..30_000 {
            let start = Instant::now();
            exec.hand(&mouse(35, 1 + n % 80))?;
            longest = longest.max(start.elapsed());
        }
        assert!(longest < crate::PTY_WRITE, "it waited {longest:?}");
        // A key may not get lost like that.
        assert!(exec.hand(&shift_return(1, None)).is_err());
        // It reads again, and may hear nothing before what is left of the last movement.
        signal(libc::SIGCONT);
        listen(&mut exec, &|said| said.len() > "ready\n".len());
        exec.hand(&mouse(35, 7))?;
        let until = Instant::now() + Duration::from_secs(5);
        while exec.hand(&shift_return(1, None)).is_err() {
            assert!(Instant::now() < until, "no key goes through");
        }
        listen(&mut exec, &|said| said.ends_with(b"\x1b[13;2u"));
        let heard = String::from_utf8(said).unwrap();
        let moves = heard.strip_prefix("ready\n").unwrap();
        let moves = moves.strip_suffix("\x1b[13;2u").unwrap();
        assert!(moves.len() > 1000, "{}", moves.len());
        for event in moves.split_inclusive('M') {
            let cell = event
                .strip_prefix("\x1b[<35;")
                .and_then(|e| e.strip_suffix(";2M"));
            assert!(cell.is_some_and(|x| x.parse::<u16>().is_ok()), "{event:?}");
        }
        Ok(())
    }

    #[test]
    fn moving_the_mouse_counts_in_a_line_that_the_program_reads_as_a_whole() -> Result<()> {
        for typed in [4000, 0] {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", "stty -echo; echo ready; exec cat"]);
            let mut exec = Execution::spawn(cmd)?;
            let mut said = Vec::new();
            let mut listen = |exec: &mut Execution, end: &[u8]| {
                let until = Instant::now() + Duration::from_secs(10);
                while !said.ends_with(end) {
                    assert!(Instant::now() < until, "{} bytes", said.len());
                    let mut some = [0; 4096];
                    match exec.master.read(&mut some) {
                        Ok(n) => said.extend(&some[..n]),
                        Err(_) => std::thread::sleep(Duration::from_millis(1)),
                    }
                }
                std::mem::take(&mut said)
            };
            listen(&mut exec, b"ready\r\n");
            exec.term.feed(b"\x1b[?1003h\x1b[?1006h");
            for _ in 0..if typed > 0 { 30 } else { 1000 } {
                exec.hand(&mouse(35, 7))?;
            }
            if typed > 0 {
                // It fits by itself, and not behind them.
                assert!(exec.input(&vec![b'x'; typed]).is_err());
            }
            exec.input(b"\n")?;
            let line = String::from_utf8(listen(&mut exec, b"\r\n")).unwrap();
            let events = line.strip_suffix("\r\n").unwrap();
            assert!(!events.is_empty());
            assert_eq!(events.replace("\x1b[<35;7;2M", ""), "", "one was cut");
        }
        Ok(())
    }

    #[test]
    fn moving_the_mouse_as_the_shell_ends_is_no_failed_key() -> Result<()> {
        use crate::{ACK, E, HAND, Req, Tx, mpsc};
        use std::{
            os::unix::net::UnixStream,
            sync::{Arc, atomic::AtomicBool},
        };
        let mut owner = crate::new_owner(
            Execution::spawn(Command::new("/bin/cat"))?,
            [1; 16],
            [2; 32],
        );
        owner.lease = Some(([3; 32], Instant::now() + Duration::from_secs(9)));
        let (queue, answers) = mpsc::sync_channel(4);
        let (signal, _wake) = UnixStream::pair()?;
        let signal = Arc::new(signal);
        let tx = Tx { queue, signal };
        let ask = |owner: &mut crate::Owner, hand: &Hand, inc| {
            let ask = Req {
                op: HAND,
                inc,
                key: [3; 32],
                data: serde_json::to_vec(hand).unwrap(),
            };
            owner.call(ask, &tx, Arc::new(AtomicBool::new(true)), None)
        };
        owner.absorb(E::Eof)?;
        // It was under way with the permit that the end took back.
        for hand in [mouse(35, 7), Hand::Wheel(1)] {
            ask(&mut owner, &hand, [1; 16])?;
            assert_eq!(answers.try_recv().unwrap()[4], ACK);
        }
        ask(&mut owner, &shift_return(0, None), [1; 16])?;
        assert_eq!(answers.try_recv().unwrap()[4], ACK);
        // A click means something, and so does another terminal.
        assert!(ask(&mut owner, &mouse(0, 7), [1; 16]).is_err());
        assert!(ask(&mut owner, &mouse(35, 7), [9; 16]).is_err());
        Ok(())
    }

    #[test]
    fn only_movement_and_the_wheel_may_get_lost_and_only_what_was_typed_is_missing_later() {
        let (button, up, x, y) = (0, true, 1, 2);
        for (hand, passes, typed) in [
            (mouse(0, 1), false, true),
            (mouse(2 + 16, 1), false, true),
            (Hand::Mouse { button, up, x, y }, false, false),
            (mouse(32, 1), true, false),
            (mouse(35 + 8, 1), true, false),
            (mouse(64, 1), true, false),
            (Hand::Wheel(3), true, false),
            (shift_return(1, None), false, true),
            (shift_return(2, None), false, true),
            (shift_return(0, None), false, false),
        ] {
            assert_eq!((hand.passes(), hand.typed()), (passes, typed), "{hand:?}");
        }
    }
}
