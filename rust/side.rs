//! What is open beside the terminals, and when a published result appears there.
//!
//! The place beside the terminals shows one thing at a time: Workshop, a
//! plugin view, Return or a result. A desktop may also open plugin views and
//! Return in windows of their own, and reports those with `window_opened` and
//! `window_closed`.
//!
//! A tool can publish a result at any moment. It never takes over a view you
//! opened: it waits, and appears once those are closed. Only a newer published
//! result replaces one that waits.
//!
//! The desktop owns the widgets and draws `Side::open`. `R` is its handle on a
//! result: the view itself, or a number it knows the view by.

use crate::{
    deck::{Deck, PaneId},
    Error, Result,
};
use serde::Serialize;

/// What the place beside the terminals shows.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Open<R> {
    Workshop,
    Plugin {
        origin: Option<PaneId>,
    },
    Return {
        workspace: String,
        origin: PaneId,
    },
    /// A result a tool published or you asked for.
    Result {
        result: R,
        origin: Option<PaneId>,
    },
}

/// What closing a view leads to.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Closed {
    /// The pane to go back to: the one the view came from, if it is still open.
    pub back: Option<PaneId>,
    /// What to tell the person when a waiting result took the place.
    pub message: Option<String>,
}

#[derive(Debug)]
struct Waiting<R> {
    result: R,
    title: String,
    origin: Option<PaneId>,
    /// The `opening` when it arrived.
    since: u64,
}

#[derive(Debug)]
pub struct Side<R> {
    open: Option<Open<R>>,
    /// Counts what was opened, so a late answer for an earlier view is told
    /// apart from one for the view that is open now.
    opening: u64,
    /// Views open in windows of their own.
    windows: usize,
    waiting: Option<Waiting<R>>,
}

impl<R> Default for Side<R> {
    fn default() -> Self {
        Self {
            open: None,
            opening: 0,
            windows: 0,
            waiting: None,
        }
    }
}

impl<R> Side<R> {
    pub fn open(&self) -> Option<&Open<R>> {
        self.open.as_ref()
    }

    pub fn opening(&self) -> u64 {
        self.opening
    }

    pub fn waiting(&self) -> Option<&R> {
        self.waiting.as_ref().map(|waiting| &waiting.result)
    }

    /// A tool published a result, from the pane `pane_token` names or, without
    /// one, for the active pane. Returns what to tell the person.
    pub fn publish(
        &mut self,
        deck: &Deck,
        result: R,
        title: &str,
        pane_token: Option<&str>,
    ) -> String {
        let origin = pane_token
            .and_then(|token| deck.pane_by_token(token))
            .map(|pane| pane.id)
            .or(deck.active_id());
        // The newest published result is the one to see, now or later.
        self.waiting = None;
        if self.windows == 0 && matches!(self.open, None | Some(Open::Result { .. })) {
            return self.show(result, title, origin);
        }
        self.waiting = Some(Waiting {
            result,
            title: title.to_owned(),
            origin,
            since: self.opening,
        });
        format!("{title} received. Close the current view to see it.")
    }

    /// Show a result the person asked for, in place of what is open. One that
    /// waits goes on waiting. Returns what to tell the person.
    pub fn show(&mut self, result: R, title: &str, origin: Option<PaneId>) -> String {
        self.replace(Open::Result { result, origin });
        format!("Inspecting {title}.")
    }

    pub fn open_workshop(&mut self) {
        self.replace(Open::Workshop);
    }

    /// `origin` is the pane to go back to; `None` stays wherever you are by then.
    pub fn open_plugin(&mut self, origin: Option<PaneId>) {
        self.replace(Open::Plugin { origin });
    }

    /// Open Return for the active pane's workspace.
    pub fn open_return(&mut self, deck: &Deck) -> Result<()> {
        let pane = deck
            .active()
            .ok_or_else(|| Error::new("Open a terminal to see its Return history."))?;
        self.replace(Open::Return {
            workspace: pane.workspace.clone(),
            origin: pane.id,
        });
        Ok(())
    }

    /// Close what is open. A waiting result takes its place.
    pub fn close(&mut self, deck: &Deck) -> Closed {
        let origin = match self.open.take() {
            None | Some(Open::Workshop) => None,
            Some(Open::Plugin { origin } | Open::Result { origin, .. }) => origin,
            // You may have moved to another workspace while Return was open.
            Some(Open::Return { workspace, origin }) => deck
                .active()
                .is_some_and(|pane| pane.workspace == workspace)
                .then_some(origin),
        };
        Closed {
            back: origin.filter(|id| deck.pane(*id).is_some()),
            message: self.reveal(),
        }
    }

    /// Another workspace came to the front: Return is about the one you left.
    /// Returns what to tell the person when a waiting result took its place.
    pub fn workspace_changed(&mut self, deck: &Deck) -> Option<String> {
        let Some(Open::Return { workspace, .. }) = &self.open else {
            return None;
        };
        if deck
            .active()
            .is_some_and(|pane| pane.workspace == *workspace)
        {
            return None;
        }
        self.open = None;
        self.reveal()
    }

    /// A view opened in a window of its own.
    pub fn window_opened(&mut self) {
        self.windows += 1;
    }

    /// Such a window closed. Returns what to tell the person when a waiting
    /// result appeared.
    pub fn window_closed(&mut self) -> Option<String> {
        self.windows = self.windows.saturating_sub(1);
        self.reveal()
    }

    fn replace(&mut self, open: Open<R>) {
        self.opening += 1;
        self.open = Some(open);
    }

    /// Show the waiting result once nothing is in its way: no window, no view,
    /// and no result the person asked for after it arrived.
    fn reveal(&mut self) -> Option<String> {
        let since = self.waiting.as_ref()?.since;
        let free = match &self.open {
            None => true,
            Some(Open::Result { .. }) => self.opening == since,
            Some(_) => false,
        };
        if !free || self.windows > 0 {
            return None;
        }
        let waiting = self.waiting.take()?;
        Some(self.show(waiting.result, &waiting.title, waiting.origin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck;

    /// A deck with one tab in each of these workspaces, the last one active.
    fn deck(workspaces: &[&str]) -> (Deck, Vec<PaneId>) {
        let mut deck = Deck::default();
        let panes = workspaces
            .iter()
            .map(|workspace| {
                deck.open(deck::Open {
                    directory: (*workspace).into(),
                    workspace: Some((*workspace).into()),
                    ..deck::Open::default()
                })
                .unwrap()
            })
            .collect();
        (deck, panes)
    }

    fn shown<'a>(side: &'a Side<&'static str>) -> Option<&'a str> {
        match side.open() {
            Some(Open::Result { result, .. }) => Some(result),
            _ => None,
        }
    }

    #[test]
    fn a_published_result_appears_beside_the_terminal_and_the_next_one_replaces_it() {
        let (deck, panes) = deck(&["/a", "/b"]);
        let mut side = Side::default();
        let token = deck.pane(panes[0]).unwrap().pane_token.clone();
        assert_eq!(
            side.publish(&deck, "first", "JSON", Some(&token)),
            "Inspecting JSON."
        );
        assert_eq!(shown(&side), Some("first"));
        side.publish(&deck, "second", "Commit", None);
        assert_eq!(shown(&side), Some("second"));
        assert_eq!(side.waiting(), None);
        // The first came from pane 0. The second named none: it is the active pane's.
        assert_eq!(side.close(&deck).back, Some(panes[1]));
        side.publish(&deck, "third", "JSON", Some(&token));
        assert_eq!(side.close(&deck).back, Some(panes[0]));
        // A token no pane has sends the result to the active pane.
        side.publish(&deck, "fourth", "JSON", Some("unknown"));
        assert_eq!(side.close(&deck).back, Some(panes[1]));
        assert!(side.open().is_none());
    }

    #[test]
    fn a_published_result_waits_for_any_view_you_opened_and_appears_when_you_close_it() {
        let (deck, panes) = deck(&["/a"]);
        let views: [fn(&mut Side<&'static str>, &Deck); 3] = [
            |side, _| side.open_workshop(),
            |side, deck| side.open_plugin(deck.active_id()),
            |side, deck| side.open_return(deck).unwrap(),
        ];
        for open in views {
            let mut side = Side::default();
            open(&mut side, &deck);
            let opening = side.opening();
            assert_eq!(
                side.publish(&deck, "result", "JSON", None),
                "JSON received. Close the current view to see it."
            );
            assert_eq!(shown(&side), None, "it took over {:?}", side.open());
            assert_eq!(side.opening(), opening);
            assert_eq!(side.waiting(), Some(&"result"));
            let closed = side.close(&deck);
            assert_eq!(closed.message.as_deref(), Some("Inspecting JSON."));
            assert_eq!(shown(&side), Some("result"));
            assert_eq!(side.waiting(), None);
            assert_eq!(
                side.close(&deck),
                Closed {
                    back: Some(panes[0]),
                    message: None
                }
            );
        }
    }

    #[test]
    fn a_waiting_result_survives_what_you_open_next_until_a_newer_one_replaces_it() {
        let (deck, _) = deck(&["/a"]);
        let mut side = Side::default();
        side.open_plugin(None);
        side.publish(&deck, "old", "JSON", None);
        side.publish(&deck, "new", "JSON", None);
        assert_eq!(side.waiting(), Some(&"new"));
        // Moving on to a result you asked for, then to Workshop, keeps the promise.
        side.show("review", "Worktree changes", None);
        assert_eq!(
            (shown(&side), side.waiting()),
            (Some("review"), Some(&"new"))
        );
        side.open_workshop();
        side.close(&deck);
        assert_eq!((shown(&side), side.waiting()), (Some("new"), None));

        // A newer result that appears at once leaves no older one behind it.
        side.open_plugin(None);
        side.publish(&deck, "old", "JSON", None);
        side.show("review", "Worktree changes", None);
        side.publish(&deck, "newest", "JSON", None);
        assert_eq!((shown(&side), side.waiting()), (Some("newest"), None));
        side.close(&deck);
        assert!(side.open().is_none());
    }

    #[test]
    fn a_published_result_waits_until_the_last_window_of_its_own_closes() {
        let (deck, _) = deck(&["/a"]);
        let mut side = Side::default();
        side.window_opened();
        side.window_opened();
        side.publish(&deck, "result", "JSON", None);
        assert_eq!(side.window_closed(), None);
        assert_eq!(shown(&side), None);
        // What you ask for appears at once, even with a window open.
        side.show("file", "notes.txt", None);
        assert_eq!(shown(&side), Some("file"));
        assert_eq!(side.close(&deck).message, None, "a window is still open");
        assert_eq!(side.window_closed().as_deref(), Some("Inspecting JSON."));
        assert_eq!(shown(&side), Some("result"));

        // It takes the place of a result that was there before it arrived, as it
        // would have with no window open.
        side.window_opened();
        side.publish(&deck, "newer", "JSON", None);
        assert_eq!(shown(&side), Some("result"));
        assert_eq!(side.window_closed().as_deref(), Some("Inspecting JSON."));
        assert_eq!((shown(&side), side.waiting()), (Some("newer"), None));

        // But not of one you asked for since, such as evidence from Return,
        // which closes its window. That one goes first.
        side.window_opened();
        side.publish(&deck, "last", "JSON", None);
        side.show("evidence", "JSON", None);
        assert_eq!(side.window_closed(), None);
        assert_eq!(
            (shown(&side), side.waiting()),
            (Some("evidence"), Some(&"last"))
        );
        side.close(&deck);
        assert_eq!(shown(&side), Some("last"));

        // Closing the last window leaves a view beside the terminals alone.
        side.open_workshop();
        side.window_opened();
        side.publish(&deck, "later", "JSON", None);
        assert_eq!(side.window_closed(), None);
        assert_eq!(side.open(), Some(&Open::Workshop));
        side.close(&deck);
        assert_eq!(shown(&side), Some("later"));
    }

    #[test]
    fn closing_goes_back_to_the_pane_a_view_came_from_only_while_that_makes_sense() {
        let (mut deck, panes) = deck(&["/a", "/b"]);
        let mut side = Side::default();
        side.show("result", "JSON", Some(panes[0]));
        deck.close(panes[0]);
        assert_eq!(side.close(&deck).back, None, "its pane is gone");
        side.open_plugin(None);
        assert_eq!(side.close(&deck).back, None);
        side.open_workshop();
        assert_eq!(side.close(&deck).back, None);

        let other = deck
            .open(deck::Open {
                directory: "/b".into(),
                workspace: Some("/b".into()),
                ..deck::Open::default()
            })
            .unwrap();
        side.open_return(&deck).unwrap();
        deck.activate(panes[1]);
        assert_eq!(side.close(&deck).back, Some(other), "same workspace");
        side.open_return(&deck).unwrap();
        deck.open(deck::Open {
            directory: "/c".into(),
            workspace: Some("/c".into()),
            ..deck::Open::default()
        })
        .unwrap();
        assert_eq!(side.close(&deck).back, None, "you moved to /c");
    }

    #[test]
    fn every_view_that_opens_has_a_number_of_its_own_and_closing_gives_none() {
        let (deck, _) = deck(&["/a"]);
        let mut side = Side::default();
        let opens: [fn(&mut Side<&'static str>, &Deck); 6] = [
            |side, _| side.open_plugin(None),
            |side, _| side.open_plugin(None),
            |side, deck| side.open_return(deck).unwrap(),
            |side, deck| side.open_return(deck).unwrap(),
            |side, _| drop(side.show("one", "JSON", None)),
            |side, _| drop(side.show("two", "JSON", None)),
        ];
        for open in opens {
            let before = side.opening();
            open(&mut side, &deck);
            assert_ne!(side.opening(), before, "{:?}", side.open());
        }
        let before = side.opening();
        side.close(&deck);
        assert_eq!(side.opening(), before);
        // A result that waited is a view that opens, too.
        side.open_plugin(None);
        side.publish(&deck, "waits", "JSON", None);
        let before = side.opening();
        side.close(&deck);
        assert_ne!(side.opening(), before);
    }

    #[test]
    fn return_closes_when_another_workspace_comes_to_the_front() {
        let (mut deck, panes) = deck(&["/a", "/b"]);
        let mut side = Side::default();
        side.open_return(&deck).unwrap();
        side.publish(&deck, "result", "JSON", None);
        assert_eq!(side.workspace_changed(&deck), None);
        assert!(matches!(side.open(), Some(Open::Return { workspace, .. }) if workspace == "/b"));
        deck.activate(panes[0]);
        assert_eq!(
            side.workspace_changed(&deck).as_deref(),
            Some("Inspecting JSON.")
        );
        assert_eq!(shown(&side), Some("result"));
        // Nothing but Return is about one workspace.
        deck.activate(panes[1]);
        assert_eq!(side.workspace_changed(&deck), None);
        assert_eq!(shown(&side), Some("result"));
        assert_eq!(
            Side::<u64>::default()
                .open_return(&Deck::default())
                .unwrap_err()
                .to_string(),
            "Open a terminal to see its Return history."
        );
    }
}
