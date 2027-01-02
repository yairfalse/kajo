//! The tab and pane model that both desktops render.
//!
//! The deck decides what is open, which pane has focus, what each tab is
//! called and which terminal is asking for attention. A desktop owns the
//! widgets and the PTYs: it tells the deck what happened and draws what the
//! deck says. Nothing here touches GTK, AppKit or a terminal.
//!
//! A pane is one terminal. A tab shows one pane, or a split of two in which
//! the first pane is the tab's owner. Closing the owner promotes the other
//! pane without moving the tab.

use crate::{
    attention::{issue_attention_token, AttentionSignal},
    context::Source,
    navigation::{Entry, Tab as SavedTab},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::Path, time::Duration};

pub const PANE_LIMIT: usize = 12;
const TITLE_LIMIT: usize = 80;
/// A shell that is gone before this did not start well, and what it printed says why.
const FAILED_START: Duration = Duration::from_secs(2);

pub type PaneId = u64;

/// Whether a character only stands for itself: no control and no bidi character.
pub(crate) fn is_plain(ch: char) -> bool {
    !ch.is_control()
        && !matches!(
            ch,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

/// Title text from a program or the user: no control or bidi characters,
/// trimmed, at most 80 characters. `None` means no title.
pub fn clean_title(title: &str) -> Option<String> {
    let text: String = title
        .chars()
        .take(256)
        .filter(|ch| is_plain(*ch))
        .collect::<String>()
        .trim()
        .chars()
        .take(TITLE_LIMIT)
        .collect();
    (!text.is_empty()).then_some(text)
}

/// Whether `path` is inside the checkout at `root`, rather than in a nested
/// checkout or linked worktree below it.
pub fn belongs(path: &Path, root: &Path) -> bool {
    let (Ok(mut directory), Ok(root)) = (path.canonicalize(), root.canonicalize()) else {
        return false;
    };
    if !directory.starts_with(&root) {
        return false;
    }
    while directory != root {
        if directory.join(".git").symlink_metadata().is_ok() {
            return false;
        }
        if !directory.pop() {
            return false;
        }
    }
    true
}

#[derive(Clone, Debug, Serialize)]
pub struct Pane {
    pub id: PaneId,
    /// Routes `kajo attention`. It goes into the shell's environment and is never shown.
    pub attention_token: String,
    /// `KAJO_PANE_TOKEN`, so a publication can return to this pane.
    pub pane_token: String,
    /// Names the pane in Return records.
    pub source_id: String,
    pub directory: String,
    pub worktree: Option<String>,
    pub workspace: String,
    /// The tool label of an agent pane, such as "Claude Code".
    pub agent: Option<String>,
    /// A host runs its program, which goes on when the pane or Kajo closes.
    pub lasting: bool,
    pub finished: bool,
    /// The pane finished because its program could not start.
    pub failed: bool,
    program_title: Option<String>,
    pending: Option<Pending>,
}

/// What a bell says when you jump to it. The terminal rang; it did not say why.
pub const BELL: &str = "Terminal bell";

#[derive(Clone, Debug, Serialize)]
struct Pending {
    order: u64,
    reason: String,
    /// The saved request in Return. A bell has none: there is nothing to answer.
    receipt: Option<String>,
}

impl Pane {
    fn base_title(&self) -> String {
        let name = Path::new(&self.directory)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("Shell");
        match &self.agent {
            Some(agent) => format!("{agent} · {name}"),
            None => name.to_owned(),
        }
    }

    /// What the tab shows for this pane when the user gave the tab no name.
    pub fn display_title(&self) -> String {
        match (&self.program_title, &self.agent) {
            (Some(program), Some(_)) => format!("{} — {program}", self.base_title()),
            (Some(program), None) => program.clone(),
            (None, _) => self.base_title(),
        }
    }

    /// The pane's own title as its row shows it: "(ended)" or "(failed)"
    /// once its program is gone.
    pub fn status_title(&self) -> String {
        let title = self.display_title();
        match (self.finished, self.failed) {
            (true, true) => format!("{title} (failed)"),
            (true, false) => format!("{title} (ended)"),
            (false, _) => title,
        }
    }

    /// The reason of an attention request nobody has answered yet, or `BELL`.
    pub fn attention(&self) -> Option<&str> {
        self.pending.as_ref().map(|pending| pending.reason.as_str())
    }

    pub(crate) fn inherit(&self, child_directory: Option<&str>) -> Inherited {
        let directory = [child_directory, Some(self.directory.as_str())]
            .into_iter()
            .flatten()
            .find(|path| Path::new(path).is_dir())
            .map(str::to_owned);
        let worktree = self
            .worktree
            .clone()
            .filter(|root| Path::new(root).is_dir())
            .filter(|root| {
                directory
                    .as_deref()
                    .is_none_or(|directory| belongs(Path::new(directory), Path::new(root)))
            });
        Inherited {
            directory,
            worktree,
            workspace: Some(self.workspace.clone()),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Tab {
    pub owner: PaneId,
    pub split: Option<PaneId>,
    pub stacked: bool,
    /// A name the user gave the tab; otherwise it shows the owner's title.
    pub name: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Split {
    Beside,
    Stacked,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Open {
    pub directory: String,
    pub worktree: Option<String>,
    /// The workspace this pane belongs to; the worktree, then the directory, by default.
    pub workspace: Option<String>,
    pub agent: Option<String>,
    /// Split the active tab instead of opening a new one.
    pub split: Option<Split>,
    /// See `Pane::lasting`.
    #[serde(default)]
    pub lasting: bool,
}

/// What a new shell inherits from the active pane.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Inherited {
    /// `None` when neither the child's nor the starting directory exists any more.
    pub directory: Option<String>,
    pub worktree: Option<String>,
    pub workspace: Option<String>,
}

/// A saved workspace resolved against the file system, ready to open.
#[derive(Debug, Serialize)]
pub struct Layout {
    pub tabs: Vec<PlannedTab>,
    /// Saved directories that no longer exist.
    pub skipped: usize,
}

#[derive(Debug, Serialize)]
pub struct PlannedTab {
    pub title: Option<String>,
    pub directory: String,
    pub split: Option<String>,
    pub stacked: bool,
}

impl Layout {
    /// A surviving second pane opens as its own tab when the first is gone.
    pub fn prepare(entry: Entry, is_dir: impl Fn(&str) -> bool) -> Result<Self> {
        let mut skipped = 0;
        let mut keep = |directory: String| {
            if is_dir(&directory) {
                Some(directory)
            } else {
                skipped += 1;
                None
            }
        };
        let mut tabs = Vec::new();
        for tab in entry.tabs {
            match (keep(tab.directory), tab.split_directory.and_then(&mut keep)) {
                (Some(directory), split) => tabs.push(PlannedTab {
                    title: tab.title,
                    stacked: split.is_some() && tab.stacked,
                    directory,
                    split,
                }),
                (None, Some(directory)) => tabs.push(PlannedTab {
                    title: tab.title,
                    directory,
                    split: None,
                    stacked: false,
                }),
                (None, None) => {}
            }
        }
        if tabs.is_empty() {
            if !is_dir(&entry.root) {
                return Err(Error::new(
                    "The workspace and its saved terminal directories are unavailable.",
                ));
            }
            tabs.push(PlannedTab {
                title: None,
                directory: entry.root,
                split: None,
                stacked: false,
            });
        }
        Ok(Self { tabs, skipped })
    }

    pub fn pane_count(&self) -> usize {
        self.tabs
            .iter()
            .map(|tab| 1 + usize::from(tab.split.is_some()))
            .sum()
    }
}

/// Everything a desktop needs to draw the tab strip.
#[derive(Debug, Serialize)]
pub struct View {
    pub tabs: Vec<TabView>,
    pub active: Option<PaneId>,
    pub panes: Vec<PaneView>,
    /// `live_workspace_roots`, so a desktop can draw it without asking.
    pub live_roots: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct TabView {
    pub owner: PaneId,
    pub split: Option<PaneId>,
    pub stacked: bool,
    pub title: String,
    /// The name the user gave the tab, if any.
    pub name: Option<String>,
    /// The pane that takes focus when the tab is shown.
    pub preferred: PaneId,
    /// A pane in this tab asked for attention, or rang while out of sight. A desktop
    /// that counts what waits for you counts these tabs.
    pub attention: bool,
}

/// A pane as a desktop draws it.
#[derive(Debug, Serialize)]
pub struct PaneView {
    #[serde(flatten)]
    pub pane: Pane,
    /// The pane's own title, without the tab's name.
    pub title: String,
    /// `title` with "(ended)" or "(failed)" once the program is gone.
    pub status_title: String,
    /// What Return calls this pane (`Deck::return_title`).
    pub return_title: String,
    /// The reason of the attention request nobody has answered yet, or `BELL`.
    pub attention: Option<String>,
}

#[derive(Debug, Default)]
pub struct Deck {
    panes: Vec<Pane>,
    tabs: Vec<Tab>,
    active: Option<PaneId>,
    /// The pane last focused in each tab, by the tab's owner.
    last_focused: HashMap<PaneId, PaneId>,
    /// Panes in focus order, most recent first.
    focus_order: Vec<PaneId>,
    next_id: PaneId,
    attention_sequence: u64,
    /// Nobody can see the active tab: another app is in front, or the window is minimized.
    away: bool,
}

impl Deck {
    pub fn panes(&self) -> &[Pane] {
        &self.panes
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|pane| pane.id == id)
    }

    pub fn active(&self) -> Option<&Pane> {
        self.active.and_then(|id| self.pane(id))
    }

    pub fn active_id(&self) -> Option<PaneId> {
        self.active
    }

    pub fn pane_by_token(&self, pane_token: &str) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.pane_token == pane_token)
    }

    fn tab_index(&self, id: PaneId) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.owner == id || tab.split == Some(id))
    }

    /// The tab that shows `id`.
    pub fn tab_of(&self, id: PaneId) -> Option<&Tab> {
        self.tab_index(id).map(|index| &self.tabs[index])
    }

    pub fn tab_title(&self, tab: &Tab) -> String {
        tab.name.clone().unwrap_or_else(|| {
            self.pane(tab.owner)
                .map(Pane::display_title)
                .unwrap_or_default()
        })
    }

    /// The title Return uses for a pane, naming its position in a split.
    pub fn return_title(&self, id: PaneId) -> Option<String> {
        let tab = self.tab_of(id)?;
        let title = tab
            .name
            .clone()
            .unwrap_or_else(|| self.pane(id).map(Pane::display_title).unwrap_or_default());
        Some(match tab.split {
            None => title,
            Some(_) if tab.owner == id => format!("{title} (first pane)"),
            Some(_) => format!("{title} (second pane)"),
        })
    }

    pub fn view(&self) -> View {
        View {
            tabs: self
                .tabs
                .iter()
                .map(|tab| TabView {
                    owner: tab.owner,
                    split: tab.split,
                    stacked: tab.stacked,
                    title: self.tab_title(tab),
                    name: tab.name.clone(),
                    preferred: self.preferred_pane(tab),
                    attention: [Some(tab.owner), tab.split]
                        .into_iter()
                        .flatten()
                        .filter_map(|id| self.pane(id))
                        .any(|pane| pane.pending.is_some()),
                })
                .collect(),
            active: self.active,
            panes: self
                .panes
                .iter()
                .map(|pane| PaneView {
                    pane: pane.clone(),
                    title: pane.display_title(),
                    status_title: pane.status_title(),
                    return_title: self
                        .return_title(pane.id)
                        .unwrap_or_else(|| pane.display_title()),
                    attention: pane.attention().map(str::to_owned),
                })
                .collect(),
            live_roots: self.live_workspace_roots(),
        }
    }

    pub fn open(&mut self, open: Open) -> Result<PaneId> {
        if self.panes.len() >= PANE_LIMIT {
            return Err(Error::new("Close a terminal before opening another."));
        }
        if !Path::new(&open.directory).is_absolute() || open.directory.contains('\0') {
            return Err(Error::new(
                "The shell needs an absolute starting directory.",
            ));
        }
        let split_owner = match open.split {
            None => None,
            Some(_) => {
                let active = self
                    .active
                    .ok_or_else(|| Error::new("Open a shell before splitting."))?;
                let tab = self.tab_of(active).expect("active pane has a tab");
                if tab.split.is_some() {
                    return Err(Error::new("This tab already has two panes."));
                }
                Some(tab.owner)
            }
        };
        let id = self.next_id;
        self.next_id += 1;
        let workspace = open
            .workspace
            .or_else(|| open.worktree.clone())
            .unwrap_or_else(|| open.directory.clone());
        self.panes.push(Pane {
            id,
            attention_token: issue_attention_token()?,
            pane_token: issue_attention_token()?,
            source_id: issue_attention_token()?,
            directory: open.directory,
            worktree: open.worktree,
            workspace,
            agent: open.agent,
            lasting: open.lasting,
            finished: false,
            failed: false,
            program_title: None,
            pending: None,
        });
        match split_owner {
            Some(owner) => {
                let tab = self
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.owner == owner)
                    .expect("split owner has a tab");
                tab.split = Some(id);
                tab.stacked = open.split == Some(Split::Stacked);
            }
            None => self.tabs.push(Tab {
                owner: id,
                split: None,
                stacked: false,
                name: None,
            }),
        }
        self.activate(id);
        Ok(id)
    }

    /// Make `id` the active pane. Returns false for a pane the deck does not have.
    pub fn activate(&mut self, id: PaneId) -> bool {
        let Some(owner) = self.tab_of(id).map(|tab| tab.owner) else {
            return false;
        };
        self.last_focused.insert(owner, id);
        self.focus_order.retain(|pane| *pane != id);
        self.focus_order.insert(0, id);
        self.active = Some(id);
        self.clear_seen_bells();
        true
    }

    /// The tab in sight, if any: the active one, unless you are away.
    fn tab_in_sight(&self) -> Option<usize> {
        self.active
            .filter(|_| !self.away)
            .and_then(|active| self.tab_index(active))
    }

    /// A bell in the tab in sight has done its work. A tool's request stays until
    /// it is answered.
    fn clear_seen_bells(&mut self) {
        let Some(seen) = self.tab_in_sight() else {
            return;
        };
        for index in 0..self.panes.len() {
            if self.tab_index(self.panes[index].id) == Some(seen) {
                self.panes[index]
                    .pending
                    .take_if(|pending| pending.receipt.is_none());
            }
        }
    }

    /// Whether nobody can see the active tab. Coming back shows it to you.
    /// A desktop that never says is taken to be in sight.
    pub fn set_away(&mut self, away: bool) {
        self.away = away;
        self.clear_seen_bells();
    }

    /// The pane focus goes to when `tab` is shown.
    pub fn preferred_pane(&self, tab: &Tab) -> PaneId {
        self.last_focused
            .get(&tab.owner)
            .copied()
            .filter(|id| Some(*id) == tab.split || *id == tab.owner)
            .unwrap_or(tab.owner)
    }

    /// The other pane of the active tab.
    pub fn other_pane(&self) -> Option<PaneId> {
        let active = self.active?;
        let tab = self.tab_of(active)?;
        let split = tab.split?;
        Some(if active == tab.owner {
            split
        } else {
            tab.owner
        })
    }

    /// The pane to show for the next or previous tab, when there is more than one.
    pub fn cycle(&self, forward: bool) -> Option<PaneId> {
        let count = self.tabs.len();
        let current = self.tab_index(self.active?).filter(|_| count > 1)?;
        let next = if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
        Some(self.preferred_pane(&self.tabs[next]))
    }

    /// Put the tab that shows `id` at `index`, as when a tab is dragged.
    pub fn place_tab(&mut self, id: PaneId, index: usize) -> bool {
        let Some(from) = self.tab_index(id) else {
            return false;
        };
        if index >= self.tabs.len() {
            return false;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(index, tab);
        true
    }

    /// The pane works in the checkout at `worktree`, as when a workspace is
    /// opened as a worktree and an existing shell of it is reused. A pane
    /// that already has a worktree keeps it: it may be in a nested linked
    /// worktree of that workspace, and its actions must stay on that one.
    pub fn set_worktree(&mut self, id: PaneId, worktree: &str) -> bool {
        match self.pane_mut(id) {
            Some(pane) => {
                pane.worktree.get_or_insert_with(|| worktree.to_owned());
                true
            }
            None => false,
        }
    }

    pub fn move_tab(&mut self, offset: isize) -> bool {
        let Some(from) = self.active.and_then(|id| self.tab_index(id)) else {
            return false;
        };
        let Some(to) = from
            .checked_add_signed(offset)
            .filter(|to| *to < self.tabs.len())
        else {
            return false;
        };
        self.tabs.swap(from, to);
        true
    }

    /// The shell's program set a title. Returns whether the tab changed.
    pub fn set_program_title(&mut self, id: PaneId, title: &str) -> bool {
        let title = clean_title(title);
        match self.pane_mut(id) {
            Some(pane) if pane.program_title != title => {
                pane.program_title = title;
                true
            }
            _ => false,
        }
    }

    /// Name the tab that shows `id`; an empty name removes the custom name.
    pub fn set_tab_name(&mut self, id: PaneId, name: &str) -> bool {
        let Some(index) = self.tab_index(id) else {
            return false;
        };
        self.tabs[index].name = clean_title(name);
        true
    }

    /// The pane's process has exited, with `code` unless a signal ended it or nobody
    /// saw how, after it `ran` this long. Returns whether the desktop closes the pane
    /// now. One that may have left something to read stays until you close it.
    pub fn ended(&mut self, id: PaneId, code: Option<u8>, ran: Duration) -> bool {
        let closes = self
            .pane(id)
            .filter(|pane| !pane.finished)
            .is_some_and(|pane| match code {
                Some(0) => true,
                // `exit` in a shell passes on the code of the last command, so the code
                // says nothing about the shell, unless it was gone before you could type.
                Some(_) => pane.agent.is_none() && ran >= FAILED_START,
                // A host tells that its shell ended, not with which code.
                None => pane.lasting && ran >= FAILED_START,
            });
        self.finished(id);
        closes
    }

    fn finished(&mut self, id: PaneId) {
        if let Some(pane) = self.pane_mut(id) {
            pane.finished = true;
            pane.pending = None;
        }
    }

    /// The pane's program could not start. It stays visible until closed.
    pub fn failed(&mut self, id: PaneId) {
        self.finished(id);
        if let Some(pane) = self.pane_mut(id) {
            pane.failed = true;
        }
    }

    /// Whether closing Kajo would end a program.
    pub fn has_live_panes(&self) -> bool {
        self.panes
            .iter()
            .any(|pane| !pane.finished && !pane.lasting)
    }

    /// Remove a pane. Returns the pane to activate when the active one closed.
    pub fn close(&mut self, id: PaneId) -> Option<PaneId> {
        let index = self.tab_index(id)?;
        let tab = self.tabs[index].clone();
        let sibling = tab
            .split
            .filter(|_| tab.owner == id)
            .or(if tab.owner == id {
                None
            } else {
                Some(tab.owner)
            });
        self.panes.retain(|pane| pane.id != id);
        self.focus_order.retain(|pane| *pane != id);
        self.last_focused.remove(&tab.owner);
        match sibling {
            // Closing the owner promotes the other pane without moving the tab.
            Some(sibling) => {
                let entry = &mut self.tabs[index];
                entry.owner = sibling;
                entry.split = None;
                entry.stacked = false;
            }
            None => {
                self.tabs.remove(index);
            }
        }
        if self.active != Some(id) {
            return None;
        }
        let next = sibling.or_else(|| {
            let fallback = self.tabs.get(index.min(self.tabs.len().checked_sub(1)?))?;
            Some(self.preferred_pane(fallback))
        });
        match next {
            Some(next) => {
                self.activate(next);
            }
            None => self.active = None,
        }
        next
    }

    pub fn close_all(&mut self) {
        *self = Self {
            next_id: self.next_id,
            attention_sequence: self.attention_sequence,
            away: self.away,
            ..Self::default()
        };
    }

    /// Note a `kajo attention` request against the pane its token names.
    /// A repeated request keeps the pane's place in the queue.
    pub fn note_attention(
        &mut self,
        signal: AttentionSignal,
        receipt: String,
    ) -> Result<(String, Source)> {
        self.attention_sequence += 1;
        let order = self.attention_sequence;
        let pane = self
            .panes
            .iter_mut()
            .find(|pane| signal.matches(&pane.attention_token) && !pane.finished)
            .ok_or_else(|| Error::new("No open Kajo terminal matches this attention token."))?;
        let order = pane
            .pending
            .as_ref()
            .filter(|pending| pending.receipt.is_some())
            .map_or(order, |pending| pending.order);
        pane.pending = Some(Pending {
            order,
            reason: signal.reason,
            receipt: Some(receipt.clone()),
        });
        Ok((
            pane.workspace.clone(),
            Source {
                terminal: pane.source_id.clone(),
                receipt: Some(receipt),
            },
        ))
    }

    /// The terminal bell rang in a pane. Mark it if its tab is out of sight, until
    /// you go there. Any program can ring, so a bell only marks: it moves nothing,
    /// is not saved, and never replaces a tool's request. Returns whether it marked.
    pub fn bell(&mut self, id: PaneId) -> bool {
        let seen = self.tab_in_sight();
        if seen.is_some() && self.tab_index(id) == seen {
            return false;
        }
        let order = self.attention_sequence + 1;
        let Some(pane) = self
            .pane_mut(id)
            .filter(|pane| !pane.finished && pane.pending.is_none())
        else {
            return false;
        };
        pane.pending = Some(Pending {
            order,
            reason: BELL.into(),
            receipt: None,
        });
        self.attention_sequence = order;
        true
    }

    /// Resolve a live origin without replacing its pending attention. Review
    /// requests use this first and set the mark only after Return saves them.
    pub fn attention_route(
        &self,
        signal: &AttentionSignal,
        receipt: &str,
    ) -> Result<(String, Source)> {
        let pane = self
            .panes
            .iter()
            .find(|pane| signal.matches(&pane.attention_token) && !pane.finished)
            .ok_or_else(|| Error::new("No open Kajo terminal matches this attention token."))?;
        Ok((
            pane.workspace.clone(),
            Source {
                terminal: pane.source_id.clone(),
                receipt: Some(receipt.into()),
            },
        ))
    }

    /// Return reviewed the request `source` names; clear its mark if still current.
    pub fn dismiss_attention(&mut self, workspace: &str, source: &Source) {
        let Some(receipt) = source.receipt.as_deref() else {
            return;
        };
        if let Some(pane) = self.panes.iter_mut().find(|pane| {
            pane.workspace == workspace
                && pane.source_id == source.terminal
                && pane
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.receipt.as_deref() == Some(receipt))
        }) {
            pane.pending = None;
        }
    }

    /// Take the oldest outstanding request, or with none left the oldest bell, and
    /// activate its pane. Any program can ring, so a bell never goes ahead of a tool.
    pub fn next_attention(&mut self) -> Option<(PaneId, String)> {
        let pane = self
            .panes
            .iter_mut()
            .filter(|pane| !pane.finished)
            .filter_map(|pane| {
                pane.pending
                    .as_ref()
                    .map(|pending| (pending.receipt.is_none(), pending.order, pane.id))
            })
            .min()
            .map(|(_, _, id)| id)?;
        let reason = self.pane_mut(pane)?.pending.take()?.reason;
        self.activate(pane);
        Some((pane, reason))
    }

    /// Live panes, most recently focused first.
    pub fn live_panes(&self) -> impl Iterator<Item = &Pane> {
        self.focus_order
            .iter()
            .filter_map(|id| self.pane(*id))
            .filter(|pane| !pane.finished)
    }

    /// Workspaces with a live shell, most recently used first.
    pub fn live_workspace_roots(&self) -> Vec<String> {
        let mut roots: Vec<String> = Vec::new();
        for pane in self.live_panes() {
            if !roots.contains(&pane.workspace) {
                roots.push(pane.workspace.clone());
            }
        }
        roots
    }

    /// The most recently used live pane of `root`.
    pub fn workspace_pane(&self, root: &str) -> Option<PaneId> {
        self.live_panes()
            .find(|pane| pane.workspace == root)
            .map(|pane| pane.id)
    }

    /// The most recently used live pane outside the active workspace.
    pub fn previous_workspace_pane(&self) -> Option<PaneId> {
        let current = self.active().map(|pane| pane.workspace.as_str());
        self.live_panes()
            .find(|pane| Some(pane.workspace.as_str()) != current)
            .map(|pane| pane.id)
    }

    /// The live tabs of `root` as a saved layout. Ended and failed panes are
    /// left out, so restoring never brings them back as live shells; a tab
    /// whose owner ended keeps its live split as its one pane.
    /// `directory_of` reads a live shell's current directory; the starting
    /// directory stands in when it cannot be read.
    pub fn layout(
        &self,
        root: &str,
        directory_of: impl Fn(&Pane) -> Option<String>,
    ) -> Vec<SavedTab> {
        let directory = |id: PaneId| {
            let pane = self.pane(id).filter(|pane| !pane.finished)?;
            Some(directory_of(pane).unwrap_or_else(|| pane.directory.clone()))
        };
        self.tabs
            .iter()
            .filter(|tab| {
                self.pane(tab.owner)
                    .is_some_and(|pane| pane.workspace == root)
            })
            .filter_map(|tab| {
                let (directory, split_directory) =
                    match (directory(tab.owner), tab.split.and_then(directory)) {
                        (Some(owner), split) => (owner, split),
                        (None, Some(split)) => (split, None),
                        (None, None) => return None,
                    };
                Some(SavedTab {
                    title: tab.name.clone(),
                    stacked: split_directory.is_some() && tab.stacked,
                    directory,
                    split_directory,
                })
            })
            .collect()
    }

    /// Whether `layout` fits beside the open panes.
    pub fn check_room(&self, layout: &Layout) -> Result<()> {
        let count = layout.pane_count();
        if self.panes.len() + count > PANE_LIMIT {
            return Err(Error::new(format!(
                "Close some terminals before restoring this workspace ({count} panes)."
            )));
        }
        Ok(())
    }

    /// What a shell opened from the active pane inherits. `child_directory`
    /// is the active shell's current directory, if the desktop can read it.
    pub fn inherit(&self, child_directory: Option<&str>) -> Inherited {
        self.active()
            .map(|pane| pane.inherit(child_directory))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Request;
    use std::fs;

    fn shell(directory: &str) -> Open {
        Open {
            directory: directory.into(),
            ..Open::default()
        }
    }

    fn split(directory: &str) -> Open {
        Open {
            split: Some(Split::Beside),
            ..shell(directory)
        }
    }

    fn signal(deck: &Deck, id: PaneId, reason: &str) -> AttentionSignal {
        let token = &deck.pane(id).unwrap().attention_token;
        AttentionSignal::read(AttentionSignal::request(token, reason).unwrap()).unwrap()
    }

    fn titles(deck: &Deck) -> Vec<String> {
        deck.view().tabs.into_iter().map(|tab| tab.title).collect()
    }

    #[test]
    fn a_new_shell_becomes_the_active_pane_of_a_new_tab_named_after_its_directory() {
        let mut deck = Deck::default();
        let first = deck.open(shell("/tmp/project")).unwrap();
        let second = deck.open(shell("/")).unwrap();
        assert_eq!(deck.active_id(), Some(second));
        assert_eq!(titles(&deck), ["project", "Shell"]);
        assert_eq!(deck.tab_of(first).unwrap().owner, first);
        assert_ne!(
            deck.pane(first).unwrap().attention_token,
            deck.pane(second).unwrap().attention_token
        );
    }

    #[test]
    fn a_relative_directory_is_refused() {
        let mut deck = Deck::default();
        let error = deck.open(shell("project")).unwrap_err().to_string();
        assert_eq!(error, "The shell needs an absolute starting directory.");
    }

    #[test]
    fn the_deck_holds_twelve_panes() {
        let mut deck = Deck::default();
        for _ in 0..PANE_LIMIT {
            deck.open(shell("/tmp")).unwrap();
        }
        let error = deck.open(shell("/tmp")).unwrap_err().to_string();
        assert_eq!(error, "Close a terminal before opening another.");
    }

    #[test]
    fn a_tab_splits_once_and_the_split_shares_the_tab() {
        let mut deck = Deck::default();
        assert_eq!(
            deck.open(split("/tmp")).unwrap_err().to_string(),
            "Open a shell before splitting."
        );
        let owner = deck.open(shell("/tmp/a")).unwrap();
        let peer = deck
            .open(Open {
                split: Some(Split::Stacked),
                ..shell("/tmp/b")
            })
            .unwrap();
        assert_eq!(deck.tabs().len(), 1);
        assert_eq!(deck.tabs()[0].split, Some(peer));
        assert!(deck.tabs()[0].stacked);
        assert_eq!(deck.active_id(), Some(peer));
        assert_eq!(deck.other_pane(), Some(owner));
        assert_eq!(
            deck.open(split("/tmp/c")).unwrap_err().to_string(),
            "This tab already has two panes."
        );
        // The tab is titled after its owner, even while the split is active.
        assert_eq!(titles(&deck), ["a"]);
        assert_eq!(deck.return_title(owner).unwrap(), "a (first pane)");
        assert_eq!(deck.return_title(peer).unwrap(), "b (second pane)");
    }

    #[test]
    fn closing_the_owner_promotes_the_split_and_keeps_the_tab_name_and_position() {
        let mut deck = Deck::default();
        let first = deck.open(shell("/tmp/first")).unwrap();
        let owner = deck.open(shell("/tmp/owner")).unwrap();
        let peer = deck.open(split("/tmp/peer")).unwrap();
        deck.set_tab_name(peer, "Work");
        let last = deck.open(shell("/tmp/last")).unwrap();
        deck.activate(owner);

        assert_eq!(deck.close(owner), Some(peer));
        let tab = &deck.tabs()[1];
        assert_eq!(
            (tab.owner, tab.split, tab.name.as_deref()),
            (peer, None, Some("Work"))
        );
        assert_eq!(deck.active_id(), Some(peer));
        assert_eq!(deck.tabs()[0].owner, first);
        assert_eq!(deck.tabs()[2].owner, last);
    }

    #[test]
    fn closing_the_last_tab_moves_focus_to_the_neighbour_and_then_to_nothing() {
        let mut deck = Deck::default();
        let a = deck.open(shell("/tmp/a")).unwrap();
        let b = deck.open(shell("/tmp/b")).unwrap();
        let c = deck.open(shell("/tmp/c")).unwrap();
        assert_eq!(deck.close(c), Some(b));
        // Closing an inactive pane leaves focus alone.
        assert_eq!(deck.close(a), None);
        assert_eq!(deck.active_id(), Some(b));
        assert_eq!(deck.close(b), None);
        assert_eq!(deck.active_id(), None);
        assert!(deck.tabs().is_empty() && deck.panes().is_empty());
    }

    #[test]
    fn cycling_returns_to_the_pane_last_focused_in_each_tab() {
        let mut deck = Deck::default();
        let owner = deck.open(shell("/tmp/a")).unwrap();
        let peer = deck.open(split("/tmp/b")).unwrap();
        let other = deck.open(shell("/tmp/c")).unwrap();
        assert_eq!(deck.cycle(true), Some(peer));
        assert_eq!(deck.cycle(false), Some(peer));
        deck.activate(owner);
        deck.activate(other);
        assert_eq!(deck.cycle(true), Some(owner));
        let alone = Deck::default();
        assert_eq!(alone.cycle(true), None);
    }

    #[test]
    fn moving_a_tab_swaps_neighbours_and_stops_at_the_edges() {
        let mut deck = Deck::default();
        let a = deck.open(shell("/tmp/a")).unwrap();
        let b = deck.open(shell("/tmp/b")).unwrap();
        assert!(!deck.move_tab(1));
        assert!(deck.move_tab(-1));
        assert_eq!(deck.tabs()[0].owner, b);
        assert_eq!(deck.tabs()[1].owner, a);
        assert!(!deck.move_tab(-1));
    }

    #[test]
    fn the_view_names_each_tab_its_preferred_pane_and_each_pane_its_title() {
        let mut deck = Deck::default();
        let owner = deck.open(shell("/work/kajo")).unwrap();
        let split = deck.open(split("/work/notes")).unwrap();
        deck.set_tab_name(owner, "Release");
        deck.set_program_title(split, "vim notes.md");
        deck.activate(owner);
        deck.activate(split);
        let request = signal(&deck, owner, "Review");
        deck.note_attention(request, "receipt".into()).unwrap();
        let view = deck.view();
        assert_eq!(view.tabs[0].name.as_deref(), Some("Release"));
        assert_eq!(view.tabs[0].title, "Release");
        assert_eq!(view.tabs[0].preferred, split);
        let titles: Vec<_> = view.panes.iter().map(|pane| pane.title.as_str()).collect();
        assert_eq!(titles, ["kajo", "vim notes.md"]);
        assert_eq!(view.panes[0].attention.as_deref(), Some("Review"));
        assert_eq!(view.panes[1].attention, None);
        assert_eq!(view.panes[0].return_title, "Release (first pane)");
        assert_eq!(view.panes[1].return_title, "Release (second pane)");
        assert_eq!(view.live_roots, deck.live_workspace_roots());
        deck.finished(split);
        assert_eq!(deck.view().panes[1].status_title, "vim notes.md (ended)");
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(
            json["panes"][1]["pane_token"],
            deck.pane(split).unwrap().pane_token
        );
        assert_eq!(json["panes"][1]["title"], "vim notes.md");
    }

    #[test]
    fn a_dragged_tab_takes_its_new_place_and_stays_whole() {
        let mut deck = Deck::default();
        let a = deck.open(shell("/a")).unwrap();
        let b = deck.open(shell("/b")).unwrap();
        let split = deck.open(split("/b2")).unwrap();
        let c = deck.open(shell("/c")).unwrap();
        assert!(deck.place_tab(split, 0), "a pane moves its whole tab");
        let owners: Vec<_> = deck.tabs().iter().map(|tab| tab.owner).collect();
        assert_eq!(owners, [b, a, c]);
        assert_eq!(deck.tabs()[0].split, Some(split));
        assert!(deck.place_tab(a, 2));
        let owners: Vec<_> = deck.tabs().iter().map(|tab| tab.owner).collect();
        assert_eq!(owners, [b, c, a]);
        assert!(!deck.place_tab(a, 3), "there is no fourth place");
        assert!(!deck.place_tab(99, 0), "an unknown pane moves nothing");
        assert_eq!(deck.active_id(), Some(c), "dragging does not move focus");
    }

    #[test]
    fn a_reused_shell_takes_the_worktree_it_is_opened_as() {
        let mut deck = Deck::default();
        let id = deck.open(shell("/repo")).unwrap();
        assert_eq!(deck.pane(id).unwrap().worktree, None);
        assert!(deck.set_worktree(id, "/repo"));
        assert_eq!(deck.pane(id).unwrap().worktree.as_deref(), Some("/repo"));
        assert_eq!(
            deck.pane(id).unwrap().workspace,
            "/repo",
            "its workspace is unchanged"
        );
        assert!(!deck.set_worktree(99, "/repo"));
    }

    #[test]
    fn a_reused_shell_keeps_the_worktree_it_already_has() {
        let mut deck = Deck::default();
        let id = deck.open(shell("/repo")).unwrap();
        assert!(deck.set_worktree(id, "/repo/.worktrees/feat"));
        assert!(deck.set_worktree(id, "/repo"));
        assert_eq!(
            deck.pane(id).unwrap().worktree.as_deref(),
            Some("/repo/.worktrees/feat"),
            "opening the workspace as a worktree does not move its checkout"
        );
    }

    #[test]
    fn a_shell_closes_when_it_ends_and_stays_when_it_may_say_why() {
        let (soon, later) = (Duration::from_millis(1999), Duration::from_secs(2));
        let mut deck = Deck::default();
        let mut ends = |agent: Option<&str>, lasting, code, ran| {
            let open = Open {
                agent: agent.map(str::to_owned),
                lasting,
                ..shell("/tmp/a")
            };
            let id = deck.open(open).unwrap();
            let closes = deck.ended(id, code, ran);
            let pane = deck.pane(id).unwrap();
            assert!(pane.finished && !pane.failed);
            // The desktop closes it. Ending twice closes nothing twice.
            assert!(!deck.ended(id, Some(0), later));
            deck.close(id);
            closes
        };
        // `exit` after a command that failed passes on its code.
        for code in [0, 1, 127, 130] {
            assert!(ends(None, false, Some(code), later), "code {code}");
        }
        assert!(ends(None, false, Some(0), Duration::ZERO));
        assert!(!ends(None, false, Some(1), soon), "a failed start");
        assert!(!ends(None, false, None, later), "a signal");

        let agent = Some("Codex");
        assert!(ends(agent, false, Some(0), soon));
        assert!(!ends(agent, false, Some(1), later), "an agent's error");
        assert!(!ends(agent, false, None, later));

        // A host does not say how its shell ended.
        assert!(ends(None, true, None, later));
        assert!(!ends(None, true, None, soon));

        assert!(!deck.ended(99, Some(0), later), "no such pane");
    }

    #[test]
    fn a_pane_that_could_not_start_stays() {
        let mut deck = Deck::default();
        let id = deck.open(shell("/tmp/a")).unwrap();
        deck.failed(id);
        assert!(!deck.ended(id, Some(0), Duration::from_secs(9)));
        assert!(deck.pane(id).unwrap().failed);
    }

    #[test]
    fn a_layout_leaves_out_ended_panes_and_keeps_a_live_split() {
        let mut deck = Deck::default();
        let in_ws = |directory: &str| Open {
            workspace: Some("/ws".into()),
            ..shell(directory)
        };
        let ended = deck.open(in_ws("/ws/ended")).unwrap();
        let owner = deck.open(in_ws("/ws/owner")).unwrap();
        deck.open(Open {
            split: Some(Split::Stacked),
            ..in_ws("/ws/split")
        })
        .unwrap();
        deck.finished(ended);
        deck.finished(owner);
        let saved = deck.layout("/ws", |_| None);
        assert_eq!(saved.len(), 1, "the ended tab is not saved");
        assert_eq!(saved[0].directory, "/ws/split");
        assert_eq!(saved[0].split_directory, None);
        assert!(!saved[0].stacked);
    }

    #[test]
    fn live_panes_follow_focus_and_skip_finished_ones() {
        let mut deck = Deck::default();
        let a = deck.open(shell("/a")).unwrap();
        let b = deck.open(shell("/b")).unwrap();
        let c = deck.open(shell("/c")).unwrap();
        deck.activate(a);
        deck.finished(b);
        let live: Vec<_> = deck.live_panes().map(|pane| pane.id).collect();
        assert_eq!(live, [a, c]);
    }

    #[test]
    fn titles_are_cleaned_and_the_custom_name_wins() {
        let mut deck = Deck::default();
        let id = deck.open(shell("/tmp/repo")).unwrap();
        assert!(deck.set_program_title(id, "  vim \u{202e}README\u{7f}  "));
        assert!(!deck.set_program_title(id, "vim README"));
        assert_eq!(titles(&deck), ["vim README"]);
        deck.set_tab_name(id, &"x".repeat(100));
        assert_eq!(titles(&deck)[0].chars().count(), 80);
        deck.set_tab_name(id, " \n ");
        assert_eq!(titles(&deck), ["vim README"]);
        assert!(deck.set_program_title(id, ""));
        assert_eq!(titles(&deck), ["repo"]);
    }

    #[test]
    fn an_agent_pane_keeps_its_tool_in_the_title() {
        let mut deck = Deck::default();
        let id = deck
            .open(Open {
                agent: Some("Claude Code".into()),
                ..shell("/tmp/repo")
            })
            .unwrap();
        assert_eq!(titles(&deck), ["Claude Code · repo"]);
        deck.set_program_title(id, "editing lib.rs");
        assert_eq!(titles(&deck), ["Claude Code · repo — editing lib.rs"]);
    }

    #[test]
    fn a_bell_marks_only_a_tab_out_of_sight_until_you_go_there() {
        let mut deck = Deck::default();
        let quiet = deck.open(shell("/tmp/quiet")).unwrap();
        let ringing = deck.open(shell("/tmp/ringing")).unwrap();
        let beside = deck.open(split("/tmp/beside")).unwrap();

        // Both panes of the tab on screen are in sight, whichever has focus.
        assert!(!deck.bell(ringing) && !deck.bell(beside));
        assert!(deck.view().tabs.iter().all(|tab| !tab.attention));
        assert!(!deck.bell(999), "a pane the deck does not have");

        deck.activate(quiet);
        assert!(deck.bell(ringing) && deck.bell(beside));
        assert_eq!(deck.active_id(), Some(quiet), "a bell does not move focus");
        let marked: Vec<bool> = deck.view().tabs.iter().map(|tab| tab.attention).collect();
        assert_eq!(marked, [false, true]);

        // Showing the tab shows both panes, so neither has anything left to say.
        deck.activate(ringing);
        assert!(deck.view().tabs.iter().all(|tab| !tab.attention));
        assert_eq!(deck.next_attention(), None);

        // A bell from a program that then ends leaves no mark to jump to.
        deck.activate(quiet);
        assert!(deck.bell(ringing));
        deck.finished(ringing);
        assert!(!deck.bell(ringing));
        assert_eq!(deck.next_attention(), None);
    }

    #[test]
    fn a_bell_while_you_are_away_marks_the_open_tab_until_you_come_back() {
        let mut deck = Deck::default();
        let hidden = deck.open(shell("/tmp/hidden")).unwrap();
        let open = deck.open(shell("/tmp/open")).unwrap();
        let beside = deck.open(split("/tmp/beside")).unwrap();
        let marked = |deck: &Deck| -> Vec<bool> {
            deck.view().tabs.iter().map(|tab| tab.attention).collect()
        };

        deck.set_away(true);
        assert_eq!(marked(&deck), [false, false], "leaving marks nothing");
        assert!(deck.bell(open) && deck.bell(beside) && deck.bell(hidden));
        assert_eq!(marked(&deck), [true, true]);
        assert_eq!(deck.active_id(), Some(beside), "a bell does not move focus");

        // Coming back shows you the open tab only.
        deck.set_away(false);
        assert_eq!(marked(&deck), [true, false]);
        assert!(!deck.bell(open), "you are looking at it again");
    }

    #[test]
    fn coming_back_leaves_a_request_and_a_tab_shown_while_away_keeps_its_bell() {
        let mut deck = Deck::default();
        let ringing = deck.open(shell("/tmp/ringing")).unwrap();
        let ending = deck.open(shell("/tmp/ending")).unwrap();
        assert!(deck.bell(ringing));

        // Its neighbour closes by itself, so the tab is on screen but nobody saw it.
        deck.set_away(true);
        assert_eq!(deck.close(ending), Some(ringing));
        assert_eq!(deck.pane(ringing).unwrap().attention(), Some(BELL));
        deck.set_away(false);
        assert_eq!(deck.pane(ringing).unwrap().attention(), None);

        deck.set_away(true);
        deck.note_attention(signal(&deck, ringing, "Review ready"), "r1".into())
            .unwrap();
        deck.set_away(false);
        assert_eq!(
            deck.pane(ringing).unwrap().attention(),
            Some("Review ready")
        );

        // Closing everything does not bring you back.
        deck.set_away(true);
        deck.close_all();
        let fresh = deck.open(shell("/tmp/fresh")).unwrap();
        assert!(deck.bell(fresh));
    }

    #[test]
    fn a_bell_never_replaces_or_clears_a_request() {
        let mut deck = Deck::default();
        let asking = deck.open(shell("/tmp/asking")).unwrap();
        let ringing = deck.open(shell("/tmp/ringing")).unwrap();
        deck.open(shell("/tmp/here")).unwrap();

        // A bell cannot take the place of what a tool said; a request replaces a bell.
        deck.note_attention(signal(&deck, asking, "Review ready"), "r1".into())
            .unwrap();
        assert!(!deck.bell(asking));
        assert_eq!(deck.pane(asking).unwrap().attention(), Some("Review ready"));
        assert!(deck.bell(ringing));
        deck.note_attention(signal(&deck, ringing, "Tests failed"), "r2".into())
            .unwrap();
        deck.activate(ringing);
        assert_eq!(
            deck.pane(ringing).unwrap().attention(),
            Some("Tests failed"),
            "going to the tab clears a bell, not a request"
        );
    }

    #[test]
    fn next_attention_answers_every_request_before_any_bell() {
        let mut deck = Deck::default();
        let noisy = deck.open(shell("/tmp/noisy")).unwrap();
        let both = deck.open(shell("/tmp/both")).unwrap();
        let asking = deck.open(shell("/tmp/asking")).unwrap();
        let later = deck.open(shell("/tmp/later")).unwrap();
        deck.open(shell("/tmp/here")).unwrap();

        // Any program can ring, so ringing first must not decide where the keys go
        // when a tool asks, nor move the pane's own later request up the queue.
        assert!(deck.bell(noisy) && deck.bell(both));
        deck.note_attention(signal(&deck, asking, "Review ready"), "r1".into())
            .unwrap();
        deck.note_attention(signal(&deck, both, "Tests failed"), "r2".into())
            .unwrap();
        assert!(deck.bell(later));

        assert_eq!(deck.next_attention(), Some((asking, "Review ready".into())));
        assert_eq!(deck.next_attention(), Some((both, "Tests failed".into())));
        assert_eq!(deck.next_attention(), Some((noisy, BELL.into())));
        assert_eq!(deck.next_attention(), Some((later, BELL.into())));
        assert_eq!(deck.next_attention(), None);
    }

    #[test]
    fn closing_panes_keeps_a_hidden_bell_and_clears_a_revealed_one() {
        let mut deck = Deck::default();
        let owner = deck.open(shell("/tmp/owner")).unwrap();
        let beside = deck.open(split("/tmp/beside")).unwrap();
        let here = deck.open(shell("/tmp/here")).unwrap();
        assert!(deck.bell(beside));
        deck.close(owner);
        assert_eq!(deck.pane(beside).unwrap().attention(), Some(BELL));
        // Closing the tab on screen shows the one that rang.
        assert_eq!(deck.close(here), Some(beside));
        assert_eq!(deck.pane(beside).unwrap().attention(), None);
    }

    #[test]
    fn attention_routes_by_token_queues_in_order_and_dismisses_only_the_matching_receipt() {
        let mut deck = Deck::default();
        let a = deck.open(shell("/tmp/a")).unwrap();
        let b = deck.open(shell("/tmp/b")).unwrap();
        let c = deck.open(shell("/tmp/c")).unwrap();
        let (workspace, source) = deck
            .note_attention(signal(&deck, b, "Review ready"), "r1".into())
            .unwrap();
        assert_eq!(workspace, "/tmp/b");
        assert_eq!(source.receipt.as_deref(), Some("r1"));
        deck.note_attention(signal(&deck, a, "Tests failed"), "r2".into())
            .unwrap();
        // A repeated request keeps b's place at the front of the queue.
        deck.note_attention(signal(&deck, b, "Review still ready"), "r3".into())
            .unwrap();
        assert!(deck.view().tabs[1].attention);
        assert_eq!(
            deck.pane(b).unwrap().attention(),
            Some("Review still ready")
        );

        // A stale receipt changes nothing; the current one clears the mark.
        deck.dismiss_attention(&workspace, &source);
        assert!(deck.pane(b).unwrap().attention().is_some());
        deck.dismiss_attention(
            &workspace,
            &Source {
                terminal: source.terminal.clone(),
                receipt: Some("r3".into()),
            },
        );
        assert!(deck.pane(b).unwrap().attention().is_none());

        assert_eq!(deck.next_attention(), Some((a, "Tests failed".into())));
        assert_eq!(deck.active_id(), Some(a));
        assert_eq!(deck.next_attention(), None);

        let error = deck
            .note_attention(
                AttentionSignal::read(AttentionSignal::request(&"0".repeat(32), "x").unwrap())
                    .unwrap(),
                "r4".into(),
            )
            .unwrap_err()
            .to_string();
        assert_eq!(error, "No open Kajo terminal matches this attention token.");

        deck.note_attention(signal(&deck, c, "Done"), "r5".into())
            .unwrap();
        deck.finished(c);
        assert_eq!(
            deck.next_attention(),
            None,
            "a finished pane cannot ask for attention"
        );
    }

    #[test]
    fn workspaces_follow_focus_order_and_skip_finished_panes() {
        let mut deck = Deck::default();
        let a = deck
            .open(Open {
                workspace: Some("/ws/one".into()),
                ..shell("/tmp/a")
            })
            .unwrap();
        let b = deck
            .open(Open {
                workspace: Some("/ws/two".into()),
                ..shell("/tmp/b")
            })
            .unwrap();
        let c = deck
            .open(Open {
                workspace: Some("/ws/one".into()),
                ..shell("/tmp/c")
            })
            .unwrap();
        assert_eq!(deck.live_workspace_roots(), ["/ws/one", "/ws/two"]);
        assert_eq!(deck.workspace_pane("/ws/one"), Some(c));
        assert_eq!(deck.previous_workspace_pane(), Some(b));
        deck.activate(a);
        assert_eq!(deck.workspace_pane("/ws/one"), Some(a));
        deck.finished(b);
        assert_eq!(deck.live_workspace_roots(), ["/ws/one"]);
        assert_eq!(deck.previous_workspace_pane(), None);
        assert_eq!(deck.workspace_pane("/ws/missing"), None);
    }

    #[test]
    fn a_layout_records_the_workspace_tabs_with_live_directories() {
        let mut deck = Deck::default();
        let a = deck
            .open(Open {
                workspace: Some("/ws".into()),
                ..shell("/ws/a")
            })
            .unwrap();
        let b = deck
            .open(Open {
                workspace: Some("/ws".into()),
                ..Open {
                    split: Some(Split::Stacked),
                    ..shell("/ws/b")
                }
            })
            .unwrap();
        deck.set_tab_name(a, "Pair");
        deck.open(shell("/elsewhere")).unwrap();
        let saved = deck.layout("/ws", |pane| (pane.id == b).then(|| "/ws/b/src".to_owned()));
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].title.as_deref(), Some("Pair"));
        assert_eq!(saved[0].directory, "/ws/a");
        assert_eq!(saved[0].split_directory.as_deref(), Some("/ws/b/src"));
        assert!(saved[0].stacked);
    }

    #[test]
    fn preparing_a_layout_skips_missing_directories_and_promotes_a_surviving_split() {
        let entry = Entry {
            root: "/ws".into(),
            name: None,
            tabs: vec![
                SavedTab {
                    title: Some("Gone".into()),
                    directory: "/ws/gone".into(),
                    split_directory: Some("/ws/kept".into()),
                    stacked: true,
                },
                SavedTab {
                    title: None,
                    directory: "/ws/a".into(),
                    split_directory: Some("/ws/b".into()),
                    stacked: true,
                },
                SavedTab {
                    title: None,
                    directory: "/ws/lost".into(),
                    split_directory: None,
                    stacked: false,
                },
            ],
        };
        let layout = Layout::prepare(entry, |path| {
            !path.contains("gone") && !path.contains("lost")
        })
        .unwrap();
        assert_eq!(layout.skipped, 2);
        assert_eq!(layout.pane_count(), 3);
        assert_eq!(layout.tabs[0].directory, "/ws/kept");
        assert!(layout.tabs[0].split.is_none() && !layout.tabs[0].stacked);
        assert_eq!(layout.tabs[0].title.as_deref(), Some("Gone"));
        assert!(layout.tabs[1].stacked);

        let empty = Entry {
            root: "/ws".into(),
            name: None,
            tabs: vec![],
        };
        let layout = Layout::prepare(empty, |_| true).unwrap();
        assert_eq!(layout.tabs[0].directory, "/ws");
        let error = Layout::prepare(
            Entry {
                root: "/ws".into(),
                name: None,
                tabs: vec![],
            },
            |_| false,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "The workspace and its saved terminal directories are unavailable."
        );

        let mut deck = Deck::default();
        for _ in 0..10 {
            deck.open(shell("/tmp")).unwrap();
        }
        let layout = Layout::prepare(
            Entry {
                root: "/ws".into(),
                name: None,
                tabs: vec![
                    SavedTab {
                        title: None,
                        directory: "/ws/a".into(),
                        split_directory: Some("/ws/b".into()),
                        stacked: false,
                    };
                    2
                ],
            },
            |_| true,
        )
        .unwrap();
        assert_eq!(
            deck.check_room(&layout).unwrap_err().to_string(),
            "Close some terminals before restoring this workspace (4 panes)."
        );
    }

    #[test]
    fn a_shell_inherits_the_checkout_only_while_inside_the_same_checkout() {
        let scratch = std::env::temp_dir().join(format!("kajo-deck-{}", std::process::id()));
        let root = scratch.join("repo");
        let nested = root.join("vendor/other");
        let inside = root.join("src");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&inside).unwrap();
        fs::write(root.join(".git"), "").unwrap();
        fs::create_dir(nested.join(".git")).unwrap();
        let path = |dir: &Path| dir.to_str().unwrap().to_owned();

        assert!(belongs(&inside, &root));
        assert!(belongs(&root, &root));
        assert!(
            !belongs(&nested, &root),
            "a nested checkout is its own worktree"
        );
        assert!(!belongs(&scratch, &root));

        let mut deck = Deck::default();
        assert_eq!(deck.inherit(None), Inherited::default());
        deck.open(Open {
            worktree: Some(path(&root)),
            workspace: Some("/ws".into()),
            ..shell(&path(&root))
        })
        .unwrap();
        assert_eq!(
            deck.inherit(Some(&path(&inside))),
            Inherited {
                directory: Some(path(&inside)),
                worktree: Some(path(&root)),
                workspace: Some("/ws".into()),
            }
        );
        assert_eq!(deck.inherit(Some(&path(&nested))).worktree, None);
        // A vanished child directory falls back to where the shell started.
        assert_eq!(
            deck.inherit(Some(&path(&root.join("deleted")))).directory,
            Some(path(&root))
        );
        fs::remove_dir_all(&scratch).unwrap();
    }

    #[test]
    fn close_all_forgets_every_pane_but_never_reuses_an_id() {
        let mut deck = Deck::default();
        let first = deck.open(shell("/tmp")).unwrap();
        deck.open(split("/tmp")).unwrap();
        deck.close_all();
        assert!(deck.panes().is_empty() && deck.tabs().is_empty() && deck.active_id().is_none());
        assert!(!deck.has_live_panes());
        let again = deck.open(shell("/tmp")).unwrap();
        assert!(again > first);
    }

    #[test]
    fn only_programs_that_closing_would_end_count_as_live() {
        let mut deck = Deck::default();
        deck.open(Open {
            lasting: true,
            ..shell("/tmp")
        })
        .unwrap();
        assert!(!deck.has_live_panes());
        let own = deck.open(shell("/tmp")).unwrap();
        assert!(deck.has_live_panes());
        deck.finished(own);
        assert!(!deck.has_live_panes());
        // The Mac app opens panes without saying which kind.
        let open: Open = serde_json::from_str(r#"{"directory":"/tmp"}"#).unwrap();
        assert!(!open.lasting);
    }

    #[test]
    fn a_publication_finds_its_pane_by_pane_token() {
        let mut deck = Deck::default();
        let id = deck.open(shell("/tmp")).unwrap();
        let token = deck.pane(id).unwrap().pane_token.clone();
        assert_eq!(deck.pane_by_token(&token).map(|pane| pane.id), Some(id));
        assert!(deck.pane_by_token("missing").is_none());
        let _ = Request::new(crate::Selection::Json, "1".into(), None);
    }
}
