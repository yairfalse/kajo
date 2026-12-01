//! The commands both desktops offer, their shortcuts, and the rules for
//! finding and rebinding them.
//!
//! A desktop maps each command ID to an action and draws what this module
//! says. It never decides what a chord means: chords are stored in one
//! form on both platforms (`primary+shift+n`, where primary is Command on
//! macOS and Control on Linux) and rendered here as a macOS label, a GTK
//! accelerator or an `NSMenuItem` key equivalent.

use crate::plugin::{Bindings, Manifest, PluginCommand};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Mac,
    Linux,
}

impl Platform {
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }
}

/// Keys a chord can end in, by their stored names.
const KEYS: &[(&str, char)] = &[
    ("plus", '+'),
    ("equal", '='),
    ("minus", '-'),
    ("comma", ','),
    ("period", '.'),
    ("bracketleft", '['),
    ("bracketright", ']'),
    ("page_up", '\u{f72c}'),
    ("page_down", '\u{f72d}'),
];

/// A keyboard chord independent of the toolkit. Every chord holds the
/// primary modifier; `control` is the extra Control key on macOS only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Chord {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    pub hyper: bool,
    pub meta: bool,
    /// A letter, a digit, or a name from `KEYS`.
    pub key: String,
}

impl Chord {
    fn single(key: &str) -> Option<char> {
        let mut chars = key.chars();
        match (chars.next(), chars.next()) {
            (Some(ch), None) if ch.is_ascii_lowercase() || ch.is_ascii_digit() => Some(ch),
            _ => None,
        }
    }

    fn key_valid(key: &str) -> bool {
        Self::single(key).is_some() || KEYS.iter().any(|(name, _)| *name == key)
    }

    /// Read a chord in its stored form, or in either desktop's earlier
    /// form: a macOS label such as `⌥⇧⌘K` or a GTK accelerator such as
    /// `<Control><Shift>k`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.starts_with('<') {
            return Self::parse_gtk(text);
        }
        if text.contains('⌘') {
            return Self::parse_mac(text);
        }
        let mut parts = text.split('+').peekable();
        let mut chord = Self::default();
        if parts.next()? != "primary" {
            return None;
        }
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                chord.key = part.to_owned();
                break;
            }
            match part {
                "control" if !chord.control => chord.control = true,
                "alt" if !chord.alt => chord.alt = true,
                "shift" if !chord.shift => chord.shift = true,
                "super" if !chord.super_key => chord.super_key = true,
                "hyper" if !chord.hyper => chord.hyper = true,
                "meta" if !chord.meta => chord.meta = true,
                _ => return None,
            }
        }
        Self::key_valid(&chord.key).then_some(chord)
    }

    fn parse_gtk(text: &str) -> Option<Self> {
        let mut chord = Self::default();
        let mut rest = text;
        let mut primary = false;
        while let Some(end) = rest.strip_prefix('<').and(rest.find('>')) {
            match &rest[1..end] {
                "Control" | "Primary" | "Ctrl" => primary = true,
                "Shift" => chord.shift = true,
                "Alt" => chord.alt = true,
                "Super" => chord.super_key = true,
                "Hyper" => chord.hyper = true,
                "Meta" => chord.meta = true,
                _ => return None,
            }
            rest = &rest[end + 1..];
        }
        chord.key = rest.to_ascii_lowercase();
        (primary && Self::key_valid(&chord.key)).then_some(chord)
    }

    fn parse_mac(text: &str) -> Option<Self> {
        let mut chord = Self::default();
        let mut primary = false;
        let key = text.trim_start_matches(|ch| {
            match ch {
                '⌃' => chord.control = true,
                '⌥' => chord.alt = true,
                '⇧' => chord.shift = true,
                '⌘' => primary = true,
                _ => return false,
            }
            true
        });
        let mut chars = key.chars();
        chord.key = match (chars.next(), chars.next()) {
            (Some('−'), None) => "minus".into(),
            (Some(ch), None) => KEYS.iter().find(|(_, symbol)| *symbol == ch).map_or_else(
                || ch.to_ascii_lowercase().to_string(),
                |(name, _)| name.to_string(),
            ),
            _ => match key {
                "Page Up" => "page_up".into(),
                "Page Down" => "page_down".into(),
                _ => return None,
            },
        };
        (primary && Self::key_valid(&chord.key)).then_some(chord)
    }

    fn symbol(&self) -> char {
        Self::single(&self.key).unwrap_or_else(|| {
            KEYS.iter()
                .find(|(name, _)| *name == self.key)
                .map(|(_, symbol)| *symbol)
                .expect("a chord holds a valid key")
        })
    }

    fn has_linux_modifiers(&self) -> bool {
        self.super_key || self.hyper || self.meta
    }

    /// Whether the user may record this chord on `platform`: a letter or
    /// digit on macOS. Linux needs Shift, because Control alone belongs to
    /// the shell, and so a letter: GTK never matches a digit that Shift
    /// turns into a symbol.
    pub fn recordable(&self, platform: Platform) -> bool {
        Self::single(&self.key).is_some_and(|key| match platform {
            Platform::Mac => !self.has_linux_modifiers(),
            Platform::Linux => self.shift && !self.control && key.is_ascii_lowercase(),
        })
    }

    /// The chord as the desktop shows it beside a command.
    pub fn label(&self, platform: Platform) -> String {
        let key = match self.symbol() {
            '\u{f72c}' => "Page Up".to_owned(),
            '\u{f72d}' => "Page Down".to_owned(),
            '-' if platform == Platform::Mac => "−".to_owned(),
            symbol => symbol.to_ascii_uppercase().to_string(),
        };
        match platform {
            Platform::Mac => format!(
                "{}{}{}⌘{key}",
                if self.control { "⌃" } else { "" },
                if self.alt { "⌥" } else { "" },
                if self.shift { "⇧" } else { "" },
            ),
            Platform::Linux => format!(
                "Ctrl+{}{}{}{}{}{key}",
                if self.alt { "Alt+" } else { "" },
                if self.shift { "Shift+" } else { "" },
                if self.super_key { "Super+" } else { "" },
                if self.hyper { "Hyper+" } else { "" },
                if self.meta { "Meta+" } else { "" },
            ),
        }
    }

    /// The chord for `gtk_application_set_accels_for_action`.
    pub fn gtk_accelerator(&self) -> String {
        let key = match self.key.as_str() {
            "page_up" => "Page_Up",
            "page_down" => "Page_Down",
            key => key,
        };
        format!(
            "<Control>{}{}{}{}{}{key}",
            if self.alt { "<Alt>" } else { "" },
            if self.shift { "<Shift>" } else { "" },
            if self.super_key { "<Super>" } else { "" },
            if self.hyper { "<Hyper>" } else { "" },
            if self.meta { "<Meta>" } else { "" },
        )
    }

    /// The key equivalent and modifier flags for an `NSMenuItem`.
    pub fn mac_key(&self) -> Option<MacKey> {
        (!self.has_linux_modifiers()).then(|| MacKey {
            key_equivalent: self.symbol().to_string(),
            command: true,
            shift: self.shift,
            option: self.alt,
            control: self.control,
        })
    }
}

impl fmt::Display for Chord {
    /// The stored form.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "primary+{}{}{}{}{}{}{}",
            if self.control { "control+" } else { "" },
            if self.alt { "alt+" } else { "" },
            if self.shift { "shift+" } else { "" },
            if self.super_key { "super+" } else { "" },
            if self.hyper { "hyper+" } else { "" },
            if self.meta { "meta+" } else { "" },
            self.key
        )
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct MacKey {
    pub key_equivalent: String,
    pub command: bool,
    pub shift: bool,
    pub option: bool,
    pub control: bool,
}

/// A built-in command. Defaults are stored chords; a command may answer to
/// more than one, such as `primary+plus` and `primary+equal`.
pub struct Builtin {
    pub id: &'static str,
    pub title: &'static str,
    pub detail: &'static str,
    mac: &'static [&'static str],
    linux: &'static [&'static str],
}

impl Builtin {
    pub fn defaults(&self, platform: Platform) -> Vec<Chord> {
        let stored = match platform {
            Platform::Mac => self.mac,
            Platform::Linux => self.linux,
        };
        stored
            .iter()
            .map(|text| Chord::parse(text).expect("built-in defaults parse"))
            .collect()
    }
}

macro_rules! builtins {
    ($( $id:literal, $title:literal, $detail:literal, mac: [$($mac:literal),*], linux: [$($linux:literal),*]; )*) => {
        pub const BUILTINS: &[Builtin] = &[$(Builtin {
            id: concat!("builtin.", $id),
            title: $title,
            detail: $detail,
            mac: &[$($mac),*],
            linux: &[$($linux),*],
        },)*];
    };
}

builtins! {
    "new-shell", "New Shell", "Open another terminal in the current local directory",
        mac: ["primary+t", "primary+shift+t"], linux: ["primary+shift+t"];
    "close-pane", "Close Pane", "Close the active terminal",
        mac: ["primary+w"], linux: ["primary+shift+w"];
    "rename-tab", "Rename Tab", "Name the active tab; leave it blank to use the shell title",
        mac: [], linux: [];
    "move-tab-left", "Move Tab Left", "Move the active tab without restarting its shells",
        mac: [], linux: [];
    "move-tab-right", "Move Tab Right", "Move the active tab without restarting its shells",
        mac: [], linux: [];
    "next-tab", "Next Tab", "Switch live terminal tabs",
        mac: ["primary+shift+bracketright"], linux: ["primary+shift+page_down"];
    "previous-tab", "Previous Tab", "Switch live terminal tabs",
        mac: ["primary+shift+bracketleft"], linux: ["primary+shift+page_up"];
    "split-terminal", "Split Terminal", "Open a second shell alongside the active pane",
        mac: ["primary+d"], linux: ["primary+shift+d"];
    "split-terminal-below", "Split Terminal Below", "Open a second shell below the active pane",
        mac: [], linux: [];
    "focus-other-pane", "Focus Other Pane", "Switch terminals within this tab",
        mac: ["primary+alt+o"], linux: ["primary+shift+o"];
    "widen-pane", "Widen Pane", "Move the terminal divider",
        mac: ["primary+alt+equal"], linux: ["primary+alt+equal"];
    "narrow-pane", "Narrow Pane", "Move the terminal divider",
        mac: ["primary+alt+minus"], linux: ["primary+alt+minus"];
    "back-to-terminal", "Back to Terminal", "Dismiss the current instrument and return to its pane",
        mac: [], linux: [];
    "return", "Return", "See what changed and pick up notes for this workspace",
        mac: [], linux: [];
    "git-graph", "Git Graph", "History of this shell’s repository, or pick one you work in",
        mac: [], linux: [];
    "git-graph-for-another-repository", "Git Graph for Another Repository",
        "Choose from repositories in your shells, workspaces and Workshop",
        mac: [], linux: [];
    "workspaces", "Workspaces", "Find a named or recent local workspace",
        mac: [], linux: [];
    "save-workspace", "Save Workspace", "Name this workspace and save its terminal layout",
        mac: [], linux: [];
    "previous-workspace", "Previous Workspace", "Switch to the last workspace with an open terminal",
        mac: [], linux: [];
    "terminal-settings", "Terminal Settings", "Font, theme, scrollback, and shell",
        mac: ["primary+comma"], linux: [];
    "find-in-terminal", "Find in Terminal", "Search the active pane’s scrollback",
        mac: ["primary+f"], linux: ["primary+shift+f"];
    "next-match", "Next Match", "Find the next match in the active pane",
        mac: ["primary+g"], linux: ["primary+shift+g"];
    "previous-match", "Previous Match", "Find the previous match in the active pane",
        mac: ["primary+shift+g"], linux: ["primary+alt+shift+g"];
    "increase-text-size", "Increase Text Size", "Active terminal",
        mac: ["primary+plus", "primary+equal"], linux: ["primary+plus", "primary+equal"];
    "decrease-text-size", "Decrease Text Size", "Active terminal",
        mac: ["primary+minus"], linux: ["primary+minus"];
    "reset-text-size", "Reset Text Size", "Restore the configured terminal font size",
        mac: ["primary+0"], linux: ["primary+0"];
    "open-worktree-shell", "Open Worktree Shell", "Choose a Git worktree",
        mac: [], linux: [];
    "open-directory-shell", "Open Directory Shell", "Choose a local folder without requiring Git",
        mac: [], linux: [];
    "open-selected-worktree", "Open Selected Worktree", "Use the registered worktree selected in Workshop",
        mac: [], linux: [];
    "start-agent", "Start Agent", "Codex or Claude Code via Toimija",
        mac: ["primary+shift+a"], linux: ["primary+shift+a"];
    "next-attention", "Next Attention", "Jump to a marked terminal",
        mac: ["primary+shift+n"], linux: ["primary+shift+n"];
    "review-changes", "Review Changes", "Staged and unstaged Git diff",
        mac: ["primary+shift+r"], linux: ["primary+shift+r"];
    "open-file", "Open File", "Read-only preview",
        mac: ["primary+p"], linux: ["primary+shift+p"];
    "open-file-reference", "Open File Reference", "Resolve selected path:line in this tab",
        mac: [], linux: [];
    "inspect-commit", "Inspect Commit", "Resolve selected Git hash in this tab",
        mac: ["primary+shift+i"], linux: ["primary+shift+i"];
    "workshop", "Workshop", "Projects and registered worktrees",
        mac: ["primary+shift+k"], linux: [];
    "agent-sessions", "Agent Sessions", "Toimija · Who’s working, why, and where",
        mac: ["primary+shift+s"], linux: ["primary+shift+s"];
    "ohjaa-briefing", "Ohjaa · Briefing", "Accepted knowledge for a worktree",
        mac: [], linux: [];
    "vessa-token-usage", "Vessa · Token Usage", "Local recorded usage by UTC day",
        mac: [], linux: [];
    "sykli-proof-status", "Sykli · Proof Status", "Read local proof and review status",
        mac: [], linux: [];
}

/// The chord that opens the command palette. `reserved` keeps it.
pub fn palette_chord(platform: Platform) -> Chord {
    let stored = match platform {
        Platform::Mac => "primary+k",
        Platform::Linux => "primary+shift+k",
    };
    Chord::parse(stored).expect("the palette chord parses")
}

/// Chords the platform keeps for itself. They cannot be given to a command.
pub fn reserved(platform: Platform) -> Vec<(Chord, &'static str)> {
    let names: &[(&str, &str)] = match platform {
        Platform::Mac => &[
            ("primary+q", "Quit Kajo"),
            ("primary+c", "Copy"),
            ("primary+v", "Paste"),
            ("primary+a", "Select All"),
            ("primary+1", "Tab 1"),
            ("primary+2", "Tab 2"),
            ("primary+3", "Tab 3"),
            ("primary+4", "Tab 4"),
            ("primary+5", "Tab 5"),
            ("primary+6", "Tab 6"),
            ("primary+7", "Tab 7"),
            ("primary+8", "Tab 8"),
            ("primary+9", "Last Tab"),
        ],
        Platform::Linux => &[("primary+shift+c", "Copy"), ("primary+shift+v", "Paste")],
    };
    std::iter::once((palette_chord(platform), "Commands"))
        .chain(
            names.iter().map(|(chord, title)| {
                (Chord::parse(chord).expect("reserved chords parse"), *title)
            }),
        )
        .collect()
}

/// The registry ID of a plugin command.
pub fn plugin_id(provider: &Manifest, command: &PluginCommand) -> String {
    format!("{}.{}", provider.id, command.id)
}

/// The ID a desktop used to derive from a built-in's title. Every
/// `BUILTINS` entry still satisfies it, so saved bindings keep working.
pub fn builtin_id(title: &str) -> String {
    let title = if title == "Inspect Here" {
        "Inspect Commit"
    } else {
        title
    };
    format!(
        "builtin.{}",
        title
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join("-")
    )
}

/// One row of the palette.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub detail: String,
    /// The chord as the desktop shows it; `None` when the command has none.
    pub shortcut: Option<String>,
    /// Whether "Set Shortcut" applies.
    pub bindable: bool,
}

/// Anything the palette can search.
pub trait Searchable {
    fn title(&self) -> &str;
    fn detail(&self) -> &str;
}

impl Searchable for Entry {
    fn title(&self) -> &str {
        &self.title
    }
    fn detail(&self) -> &str {
        &self.detail
    }
}

/// A palette row the desktop made itself, such as a tab or a repository
/// choice, ranked by the same rules as the registry's commands.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub title: String,
    pub detail: String,
}

impl Searchable for Row {
    fn title(&self) -> &str {
        &self.title
    }
    fn detail(&self) -> &str {
        &self.detail
    }
}

/// Palette rows that match `query`, best first: an exact title, a title
/// starting with the query, every word in the title, every word in the
/// title or detail, then a single word abbreviating the title.
pub fn matching<'a, T: Searchable>(entries: &'a [T], query: &str) -> Vec<&'a T> {
    rank(entries, query)
        .into_iter()
        .map(|index| &entries[index])
        .collect()
}

/// The positions in `entries` that match `query`, best first, by the rules
/// of [`matching`]. Rows of equal rank keep their order.
pub fn rank<T: Searchable>(entries: &[T], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return (0..entries.len()).collect();
    }
    let phrase = terms.join(" ");
    let mut ranked: Vec<(u8, usize)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let title = entry.title().to_lowercase();
            let rank = if title == phrase {
                0
            } else if title.starts_with(&phrase) {
                1
            } else if terms.iter().all(|term| title.contains(term)) {
                2
            } else {
                let detail = entry.detail().to_lowercase();
                if terms
                    .iter()
                    .all(|term| title.contains(term) || detail.contains(term))
                {
                    3
                } else if terms.len() == 1
                    && phrase.chars().count() >= 3
                    && abbreviates(&phrase, &title)
                {
                    4
                } else {
                    return None;
                }
            };
            Some((rank, index))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, index)| index).collect()
}

fn abbreviates(query: &str, title: &str) -> bool {
    let mut letters = title.chars();
    query
        .chars()
        .all(|wanted| letters.any(|letter| letter == wanted))
}

/// What the desktop does with a recorded chord.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "choice", rename_all = "snake_case")]
pub enum Choice {
    /// Bind the chord in its stored form.
    Set { chord: String },
    /// Leave the command without a shortcut.
    Clear,
    /// Forget any override and use the default.
    Default,
}

/// The outcome of asking for a binding, before it is saved.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Assignment {
    /// Bindings to save, once any replacement is confirmed.
    pub bindings: Bindings,
    /// The command that holds the chord now, which the user must agree to displace.
    pub replaces: Option<String>,
}

/// One chord that runs a command, in every form a desktop needs.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Key {
    pub stored: String,
    pub label: String,
    pub gtk: String,
    /// `None` when macOS cannot express the chord.
    pub mac: Option<MacKey>,
}

impl Key {
    fn new(chord: &Chord, platform: Platform) -> Self {
        Self {
            stored: chord.to_string(),
            label: chord.label(platform),
            gtk: chord.gtk_accelerator(),
            mac: chord.mac_key(),
        }
    }
}

/// Everything a desktop draws and binds, read once whenever plugins or
/// bindings change, so no keypress waits on the file system.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Snapshot {
    /// Palette rows in registry order, each with the shortcut it shows.
    pub entries: Vec<Entry>,
    /// Every chord that runs each command, first chord first. A command
    /// with no chord is absent.
    pub keys: BTreeMap<String, Vec<Key>>,
    /// What to tell the user before recording a chord.
    pub hint: &'static str,
    /// What could not be read, such as a corrupt shortcuts file. The
    /// snapshot still serves every default, so the desktop stays usable.
    pub warnings: Vec<String>,
}

/// The built-in and plugin commands available in one desktop, with the
/// user's bindings applied.
pub struct Registry {
    platform: Platform,
    builtins: Vec<&'static Builtin>,
    plugins: Vec<Entry>,
    bindings: Bindings,
}

impl Registry {
    /// `available` names the built-ins this desktop implements; unknown
    /// IDs are ignored so a desktop that lacks a command simply omits it.
    pub fn new(
        platform: Platform,
        available: &[&str],
        manifests: &[Manifest],
        bindings: Bindings,
    ) -> Self {
        let plugins = manifests
            .iter()
            .flat_map(|provider| {
                provider
                    .commands
                    .iter()
                    .filter(|command| !command.hidden)
                    .map(move |command| Entry {
                        id: plugin_id(provider, command),
                        title: command.label.clone(),
                        detail: format!(
                            "{} · {}{}",
                            provider.label,
                            command.context.description(),
                            if command.confirm {
                                " · Asks before running"
                            } else {
                                ""
                            }
                        ),
                        shortcut: None,
                        bindable: true,
                    })
            })
            .collect();
        Self {
            platform,
            builtins: BUILTINS
                .iter()
                .filter(|builtin| available.contains(&builtin.id))
                .collect(),
            plugins,
            bindings,
        }
    }

    pub fn bindings(&self) -> &Bindings {
        &self.bindings
    }

    fn title_of(&self, id: &str) -> Option<String> {
        self.builtins
            .iter()
            .find(|builtin| builtin.id == id)
            .map(|builtin| builtin.title.to_owned())
            .or_else(|| {
                self.plugins
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| entry.title.clone())
            })
    }

    fn known(&self, id: &str) -> bool {
        self.title_of(id).is_some()
    }

    fn override_for(&self, id: &str) -> Option<Option<Chord>> {
        let chord = Chord::parse(self.bindings.get(id)?);
        if self.platform == Platform::Mac && chord.as_ref().is_some_and(Chord::has_linux_modifiers)
        {
            return None;
        }
        Some(chord)
    }

    /// Chords a user binding holds, for any command this desktop has.
    fn claimed(&self) -> Vec<Chord> {
        self.bindings
            .iter()
            .filter(|(id, _)| self.known(id))
            .filter_map(|(_, stored)| Chord::parse(stored))
            .collect()
    }

    /// The default chords of `id` that still apply: none once the user
    /// bound or cleared the command, or gave one of them to another command.
    pub fn active_defaults(&self, id: &str) -> Vec<Chord> {
        if self.override_for(id).is_some() {
            return Vec::new();
        }
        let claimed = self.claimed();
        self.builtins
            .iter()
            .find(|builtin| builtin.id == id)
            .map(|builtin| builtin.defaults(self.platform))
            .unwrap_or_default()
            .into_iter()
            .filter(|chord| !claimed.contains(chord))
            .collect()
    }

    /// The chords that run `id`.
    pub fn shortcuts(&self, id: &str) -> Vec<Chord> {
        match self.override_for(id) {
            Some(chord) => chord.into_iter().collect(),
            None => self.active_defaults(id),
        }
    }

    /// The command a pressed chord runs, if any. User bindings win over defaults.
    pub fn command_for(&self, chord: &Chord) -> Option<String> {
        if self.platform == Platform::Mac && chord.has_linux_modifiers() {
            return None;
        }
        let bound = self
            .bindings
            .iter()
            .find(|(id, stored)| self.known(id) && Chord::parse(stored).as_ref() == Some(chord))
            .map(|(id, _)| id.clone());
        bound.or_else(|| {
            self.builtins
                .iter()
                .find(|builtin| self.active_defaults(builtin.id).contains(chord))
                .map(|builtin| builtin.id.to_owned())
        })
    }

    /// Palette rows in registry order, with the shortcut each shows.
    pub fn entries(&self, plugins_only: bool) -> Vec<Entry> {
        let builtins = self
            .builtins
            .iter()
            .filter(|_| !plugins_only)
            .map(|builtin| Entry {
                id: builtin.id.to_owned(),
                title: builtin.title.to_owned(),
                detail: builtin.detail.to_owned(),
                shortcut: None,
                bindable: true,
            });
        builtins
            .chain(self.plugins.iter().cloned())
            .map(|mut entry| {
                entry.shortcut = self
                    .shortcuts(&entry.id)
                    .first()
                    .map(|chord| chord.label(self.platform));
                entry
            })
            .collect()
    }

    /// The palette rows and every command's chords, for a desktop to keep
    /// until plugins or bindings change.
    pub fn snapshot(&self) -> Snapshot {
        let entries = self.entries(false);
        let keys = entries
            .iter()
            .filter_map(|entry| {
                let keys: Vec<Key> = self
                    .shortcuts(&entry.id)
                    .iter()
                    .map(|chord| Key::new(chord, self.platform))
                    .collect();
                (!keys.is_empty()).then(|| (entry.id.clone(), keys))
            })
            .collect();
        Snapshot {
            entries,
            keys,
            hint: self.recording_hint(),
            warnings: Vec::new(),
        }
    }

    /// Work out the bindings that give `id` the user's choice. A chord the
    /// platform keeps is refused; one another command holds is reported in
    /// `replaces`, and that command loses it when the result is saved.
    pub fn assign(&self, id: &str, choice: &Choice) -> Result<Assignment> {
        let title = self
            .title_of(id)
            .ok_or_else(|| Error::new("That command is not available."))?;
        let mut bindings = self.bindings.clone();
        let mut replaces = None;
        match choice {
            Choice::Clear => {
                bindings.insert(id.to_owned(), String::new());
            }
            Choice::Default => {
                bindings.remove(id);
            }
            Choice::Set { chord } => {
                let chord = Chord::parse(chord)
                    .filter(|chord| chord.recordable(self.platform))
                    .ok_or_else(|| Error::new(self.recording_hint()))?;
                if let Some((_, owner)) = reserved(self.platform)
                    .iter()
                    .find(|(held, _)| *held == chord)
                {
                    return Err(Error::new(format!(
                        "{} is reserved for {owner}. Choose another shortcut.",
                        chord.label(self.platform)
                    )));
                }
                let other = self.command_for(&chord).filter(|other| other != id);
                if let Some(other) = other {
                    replaces = self.title_of(&other);
                    bindings.insert(other, String::new());
                }
                bindings.insert(id.to_owned(), chord.to_string());
            }
        }
        let _ = title;
        Ok(Assignment { bindings, replaces })
    }

    /// What to tell the user before recording a chord.
    pub fn recording_hint(&self) -> &'static str {
        match self.platform {
            Platform::Mac => {
                "Press Command and a letter or number. You can also hold Shift, Option or Control."
            }
            Platform::Linux => "Press Ctrl+Shift and a letter. You can also hold Alt.",
        }
    }
}

/// The plugins and shortcuts a registry is built from, as read from the
/// data directory.
pub struct Sources {
    pub manifests: Vec<Manifest>,
    pub bindings: Bindings,
    /// What could not be read and was left out, as lines to show the user.
    pub warnings: Vec<String>,
}

impl Sources {
    /// Read plugins and shortcuts for a snapshot. What cannot be read is left
    /// out and named in `warnings`, so a corrupt shortcuts file leaves every
    /// default working.
    pub fn read() -> Self {
        let mut warnings = Vec::new();
        let manifests = crate::plugin::load_current().unwrap_or_else(|error| {
            warnings.push(format!("Plugins: {error}"));
            Vec::new()
        });
        let bindings = Self::bindings().unwrap_or_else(|error| {
            warnings.push(format!("Shortcuts: {error}"));
            Bindings::new()
        });
        Self {
            manifests,
            bindings,
            warnings,
        }
    }

    /// Read plugins and shortcuts for an assignment, or fail when either
    /// cannot be read, so a file Kajo could not read is never overwritten.
    pub fn read_all() -> Result<Self> {
        Ok(Self {
            manifests: crate::plugin::load_current()
                .map_err(|error| Error::new(format!("Plugins: {error}")))?,
            bindings: Self::bindings()
                .map_err(|error| Error::new(format!("Shortcuts: {error}")))?,
            warnings: Vec::new(),
        })
    }

    fn bindings() -> Result<Bindings> {
        crate::plugin::load_bindings(&crate::Locations::resolve()?.data)
    }

    pub fn registry(self, platform: Platform, available: &[&str]) -> Registry {
        Registry::new(platform, available, &self.manifests, self.bindings)
    }

    /// The registry's snapshot, carrying what could not be read.
    pub fn snapshot(&self, platform: Platform, available: &[&str]) -> Snapshot {
        let mut snapshot =
            Registry::new(platform, available, &self.manifests, self.bindings.clone()).snapshot();
        snapshot.warnings = self.warnings.clone();
        snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{Context, OutputFormat, PluginCommand};
    use std::collections::HashSet;

    fn chord(text: &str) -> Chord {
        Chord::parse(text).unwrap_or_else(|| panic!("{text} does not parse"))
    }

    fn all_builtin_ids() -> Vec<&'static str> {
        BUILTINS.iter().map(|builtin| builtin.id).collect()
    }

    fn registry(platform: Platform, bindings: &[(&str, &str)]) -> Registry {
        let provider = Manifest {
            version: 1,
            id: "example.review".into(),
            label: "Example".into(),
            executable: "/bin/cat".into(),
            arguments: vec![],
            output: OutputFormat::Json,
            commands: vec![
                PluginCommand {
                    id: "show".into(),
                    label: "Show Review".into(),
                    context: Context::Worktree,
                    hidden: false,
                    confirm: true,
                },
                PluginCommand {
                    id: "open".into(),
                    label: "Open".into(),
                    context: Context::None,
                    hidden: true,
                    confirm: false,
                },
            ],
        };
        Registry::new(
            platform,
            &all_builtin_ids(),
            &[provider],
            bindings
                .iter()
                .map(|(id, chord)| (id.to_string(), chord.to_string()))
                .collect(),
        )
    }

    #[test]
    fn chords_round_trip_through_the_stored_form_and_both_legacy_forms() {
        for (stored, mac, gtk) in [
            ("primary+shift+n", "⇧⌘N", "<Control><Shift>n"),
            ("primary+alt+equal", "⌥⌘=", "<Control><Alt>equal"),
            ("primary+minus", "⌘−", "<Control>minus"),
            (
                "primary+shift+page_down",
                "⇧⌘Page Down",
                "<Control><Shift>Page_Down",
            ),
            (
                "primary+control+alt+shift+k",
                "⌃⌥⇧⌘K",
                "<Control><Alt><Shift>k",
            ),
            ("primary+0", "⌘0", "<Control>0"),
        ] {
            let parsed = chord(stored);
            assert_eq!(parsed.to_string(), stored);
            assert_eq!(parsed.label(Platform::Mac), mac, "{stored}");
            assert_eq!(parsed.gtk_accelerator(), gtk, "{stored}");
            assert_eq!(Chord::parse(mac), Some(parsed.clone()), "{mac}");
            if !parsed.control {
                assert_eq!(Chord::parse(gtk), Some(parsed.clone()), "{gtk}");
            }
        }
        assert_eq!(chord("⌘+").to_string(), "primary+plus");
        assert_eq!(chord("⌘-").to_string(), "primary+minus");
        assert_eq!(chord("<Primary><Shift>t").to_string(), "primary+shift+t");
        assert_eq!(
            chord("primary+shift+t").label(Platform::Linux),
            "Ctrl+Shift+T"
        );
        assert_eq!(
            chord("primary+alt+shift+g").label(Platform::Linux),
            "Ctrl+Alt+Shift+G"
        );
        assert_eq!(
            chord("primary+shift+bracketright").mac_key(),
            Some(MacKey {
                key_equivalent: "]".into(),
                command: true,
                shift: true,
                option: false,
                control: false,
            })
        );
        for (modifier, stored_modifier) in
            [("Super", "super"), ("Hyper", "hyper"), ("Meta", "meta")]
        {
            let gtk = format!("<Shift><Control><{modifier}>x");
            let saved = format!("primary+shift+{stored_modifier}+x");
            let parsed = chord(&gtk);
            assert_eq!(parsed.to_string(), saved);
            assert_eq!(Chord::parse(&saved), Some(parsed.clone()));
            assert_eq!(
                parsed.gtk_accelerator(),
                format!("<Control><Shift><{modifier}>x")
            );
            assert_eq!(
                parsed.label(Platform::Linux),
                format!("Ctrl+Shift+{modifier}+X")
            );
            assert!(parsed.recordable(Platform::Linux));
            assert!(!parsed.recordable(Platform::Mac));
            assert_eq!(parsed.mac_key(), None);
        }
        for bad in [
            "",
            "n",
            "shift+n",
            "primary+",
            "primary+n+shift",
            "primary+shift+shift+n",
            "primary+f1",
            "<Shift>n",
            "⇧N",
            "⌘NN",
            "primary+ß",
        ] {
            assert_eq!(Chord::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn recordable_chords_follow_each_platforms_shell_conventions() {
        assert!(chord("primary+t").recordable(Platform::Mac));
        assert!(chord("primary+control+alt+shift+7").recordable(Platform::Mac));
        assert!(!chord("primary+plus").recordable(Platform::Mac));
        assert!(chord("primary+shift+t").recordable(Platform::Linux));
        assert!(chord("primary+alt+shift+t").recordable(Platform::Linux));
        assert!(
            !chord("primary+t").recordable(Platform::Linux),
            "Ctrl+T belongs to the shell"
        );
        assert!(!chord("primary+control+shift+t").recordable(Platform::Linux));
        assert!(
            !chord("primary+shift+5").recordable(Platform::Linux),
            "GTK never matches a digit Shift turns into a symbol"
        );
        assert!(chord("primary+shift+5").recordable(Platform::Mac));
        assert!(!platform_hint_names_numbers(Platform::Linux));
        assert!(platform_hint_names_numbers(Platform::Mac));
    }

    fn platform_hint_names_numbers(platform: Platform) -> bool {
        Registry::new(platform, &[], &[], Bindings::new())
            .recording_hint()
            .contains("number")
    }

    #[test]
    fn every_builtin_has_a_title_derived_id_and_unique_defaults_per_platform() {
        let mut ids = HashSet::new();
        for builtin in BUILTINS {
            assert_eq!(builtin.id, builtin_id(builtin.title), "{}", builtin.title);
            assert!(ids.insert(builtin.id), "duplicate {}", builtin.id);
        }
        assert_eq!(builtin_id("Inspect Here"), "builtin.inspect-commit");
        for platform in [Platform::Mac, Platform::Linux] {
            let mut seen = HashSet::new();
            for builtin in BUILTINS {
                for default in builtin.defaults(platform) {
                    assert!(
                        seen.insert(default.clone()),
                        "{platform:?}: {default} is a default twice"
                    );
                    assert!(
                        !reserved(platform).iter().any(|(held, _)| *held == default),
                        "{platform:?}: {default} is both a default and reserved"
                    );
                }
            }
        }
    }

    #[test]
    fn the_palette_ranks_exact_then_prefix_then_title_words_then_detail_then_abbreviations() {
        let entries = registry(Platform::Mac, &[]).entries(false);
        let titles = |query: &str| -> Vec<String> {
            matching(&entries, query)
                .into_iter()
                .map(|entry| entry.title.clone())
                .collect()
        };
        assert_eq!(titles("")[0], "New Shell");
        assert_eq!(titles("git graph")[0], "Git Graph");
        assert_eq!(titles("git graph")[1], "Git Graph for Another Repository");
        assert_eq!(titles("shell new")[0], "New Shell");
        assert_eq!(titles("toimija"), ["Start Agent", "Agent Sessions"]);
        assert!(titles("ntb").contains(&"Next Tab".to_owned()));
        assert!(titles("qz").is_empty(), "two letters never abbreviate");
        assert!(titles("ozp").is_empty(), "abbreviations read left to right");
        assert!(titles("xyzzy").is_empty());
        assert_eq!(titles("SHOW review"), ["Show Review"]);
    }

    #[test]
    fn plugin_commands_join_the_palette_with_their_provider_and_context() {
        let registry = registry(Platform::Linux, &[]);
        let plugins = registry.entries(true);
        assert_eq!(plugins.len(), 1, "hidden commands stay out");
        assert_eq!(plugins[0].id, "example.review.show");
        assert_eq!(
            plugins[0].detail,
            "Example · Active worktree · Asks before running"
        );
        assert!(plugins[0].bindable);
        let all = registry.entries(false);
        assert_eq!(all.len(), BUILTINS.len() + 1);
    }

    #[test]
    fn shortcuts_show_defaults_until_the_user_overrides_clears_or_claims_them() {
        let open = registry(Platform::Mac, &[]);
        assert_eq!(
            open.shortcuts("builtin.new-shell"),
            [chord("primary+t"), chord("primary+shift+t")]
        );
        assert_eq!(open.entries(false)[0].shortcut.as_deref(), Some("⌘T"));
        assert_eq!(
            open.command_for(&chord("primary+equal")).as_deref(),
            Some("builtin.increase-text-size")
        );

        let cleared = registry(Platform::Mac, &[("builtin.new-shell", "")]);
        assert!(cleared.shortcuts("builtin.new-shell").is_empty());
        assert_eq!(cleared.command_for(&chord("primary+t")), None);

        let rebound = registry(
            Platform::Mac,
            &[
                ("example.review.show", "primary+t"),
                ("builtin.find-in-terminal", "⌥⌘F"),
            ],
        );
        assert_eq!(
            rebound.active_defaults("builtin.new-shell"),
            [chord("primary+shift+t")],
            "only the claimed default steps aside"
        );
        assert_eq!(
            rebound.command_for(&chord("primary+t")).as_deref(),
            Some("example.review.show")
        );
        assert_eq!(
            rebound.shortcuts("builtin.find-in-terminal"),
            [chord("primary+alt+f")]
        );
        assert_eq!(rebound.command_for(&chord("primary+f")), None);
        let shown = rebound.entries(true);
        assert_eq!(shown[0].shortcut.as_deref(), Some("⌘T"));

        let linux = registry(
            Platform::Linux,
            &[("builtin.start-agent", "<Control><Shift><Alt>a")],
        );
        assert_eq!(
            linux
                .entries(false)
                .iter()
                .find(|e| e.id == "builtin.start-agent")
                .unwrap()
                .shortcut
                .as_deref(),
            Some("Ctrl+Alt+Shift+A")
        );
        assert_eq!(
            linux.command_for(&chord("primary+shift+t")).as_deref(),
            Some("builtin.new-shell")
        );
    }

    #[test]
    fn a_binding_for_a_plugin_this_desktop_no_longer_has_does_not_claim_a_default() {
        let registry = registry(Platform::Mac, &[("gone.plugin.show", "primary+t")]);
        assert_eq!(
            registry.shortcuts("builtin.new-shell"),
            [chord("primary+t"), chord("primary+shift+t")]
        );
        assert_eq!(
            registry.command_for(&chord("primary+t")).as_deref(),
            Some("builtin.new-shell")
        );
    }

    #[test]
    fn a_legacy_super_binding_runs_on_linux_and_mac_keeps_its_default() {
        let bindings = [("builtin.new-shell", "<Shift><Control><Super>x")];
        let modified = chord("primary+shift+super+x");
        let linux = registry(Platform::Linux, &bindings);
        assert_eq!(
            linux.shortcuts("builtin.new-shell").as_slice(),
            std::slice::from_ref(&modified)
        );
        assert_eq!(
            linux.command_for(&modified).as_deref(),
            Some("builtin.new-shell")
        );
        assert_eq!(linux.command_for(&chord("primary+shift+x")), None);

        let mac = registry(Platform::Mac, &bindings);
        assert_eq!(
            mac.shortcuts("builtin.new-shell"),
            [chord("primary+t"), chord("primary+shift+t")]
        );
        assert_eq!(mac.command_for(&modified), None);
    }

    #[test]
    fn assigning_refuses_reserved_chords_reports_replacements_and_saves_the_rest() {
        let registry = registry(Platform::Mac, &[]);
        let set = |chord: &str| Choice::Set {
            chord: chord.into(),
        };

        let error = registry
            .assign("builtin.new-shell", &set("primary+k"))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "⌘K is reserved for Commands. Choose another shortcut."
        );
        let error = registry
            .assign("builtin.new-shell", &set("primary+plus"))
            .unwrap_err()
            .to_string();
        assert_eq!(error, registry.recording_hint());
        assert!(registry.assign("builtin.missing", &Choice::Clear).is_err());

        let free = registry
            .assign("example.review.show", &set("primary+shift+x"))
            .unwrap();
        assert_eq!(free.replaces, None);
        assert_eq!(free.bindings["example.review.show"], "primary+shift+x");

        let taken = registry.assign("example.review.show", &set("⌘T")).unwrap();
        assert_eq!(taken.replaces.as_deref(), Some("New Shell"));
        assert_eq!(
            taken.bindings["builtin.new-shell"], "",
            "the old owner is cleared, not left ambiguous"
        );
        assert_eq!(taken.bindings["example.review.show"], "primary+t");

        let same = registry
            .assign("builtin.new-shell", &set("primary+t"))
            .unwrap();
        assert_eq!(same.replaces, None, "a command may keep its own chord");

        let cleared = registry
            .assign("builtin.new-shell", &Choice::Clear)
            .unwrap();
        assert_eq!(cleared.bindings["builtin.new-shell"], "");
        let restored = Registry::new(Platform::Mac, &all_builtin_ids(), &[], cleared.bindings)
            .assign("builtin.new-shell", &Choice::Default)
            .unwrap();
        assert!(!restored.bindings.contains_key("builtin.new-shell"));

        assert_eq!(palette_chord(Platform::Mac).label(Platform::Mac), "⌘K");
        assert_eq!(
            palette_chord(Platform::Linux).gtk_accelerator(),
            "<Control><Shift>k"
        );
        let linux = self::registry(Platform::Linux, &[]);
        let error = linux
            .assign("builtin.new-shell", &set("primary+shift+k"))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "Ctrl+Shift+K is reserved for Commands. Choose another shortcut."
        );
        let error = linux
            .assign("builtin.new-shell", &set("primary+t"))
            .unwrap_err()
            .to_string();
        assert_eq!(error, linux.recording_hint());
    }

    #[test]
    fn a_desktop_without_a_command_neither_lists_it_nor_lets_its_chord_fire() {
        let registry = Registry::new(
            Platform::Linux,
            &["builtin.new-shell"],
            &[],
            Bindings::new(),
        );
        assert_eq!(registry.entries(false).len(), 1);
        assert_eq!(registry.command_for(&chord("primary+shift+d")), None);
        assert!(registry
            .assign("builtin.split-terminal", &Choice::Clear)
            .is_err());
    }
}
