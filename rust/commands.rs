//! The commands both desktops offer, their shortcuts, and the rules for
//! finding and rebinding them.
//!
//! A desktop maps each command ID to an action and draws what this module
//! says. It never decides what a chord means: chords are stored in one
//! form on both platforms (`primary+shift+n`, where primary is Command on
//! macOS and Control on Linux) and rendered here as a macOS label, a GTK
//! accelerator or an `NSMenuItem` key equivalent.

use crate::plugin::{Bindings, Manifest};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    fmt,
};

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

    /// Whether the user may record this chord on `platform`. Linux records
    /// letters with Shift because Control alone belongs to the shell.
    pub fn recordable(&self, platform: Platform) -> bool {
        let Some(key) = Self::single(&self.key) else {
            return false;
        };
        match platform {
            Platform::Mac => !self.has_linux_modifiers(),
            Platform::Linux => self.shift && !self.control && key.is_ascii_lowercase(),
        }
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
    "open-selected-worktree", "Open Selected Worktree", "Use the registered worktree selected in Workshop",
        mac: [], linux: [];
    "open-directory-shell", "Open Directory Shell", "Choose a local folder without requiring Git",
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
}

/// Chords the platform keeps for itself. They cannot be given to a command.
/// The chord that opens the command palette. It is reserved, so no binding
/// can take it, and each desktop shows and binds it from here.
pub fn palette_chord(platform: Platform) -> Chord {
    Chord::parse(match platform {
        Platform::Mac => "primary+k",
        Platform::Linux => "primary+shift+k",
    })
    .expect("the palette chord parses")
}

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

/// "A", "A and B", "A, B and C".
/// `text` with every control character and invisible character as a space,
/// so it can neither start a line of its own nor reorder what follows it.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_control() || invisible(ch) {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

/// A path on one line and exactly, so two different paths never read the
/// same: a backslash, a control character, a line separator and an
/// invisible formatting character (bidirectional controls, zero-width
/// characters) are escaped (`\\`, `\n`, `\u{202e}`), and bytes that are
/// not UTF-8 show as `\xff`.
fn exact_path(path: &std::path::Path) -> String {
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(not(unix))]
    let lossy = path.to_string_lossy();
    #[cfg(not(unix))]
    let bytes = lossy.as_bytes();
    let mut shown = String::new();
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if invisible(ch) {
                shown.push_str(&format!("\\u{{{:x}}}", ch as u32));
            } else if ch == '\\' || ch.is_control() {
                shown.extend(ch.escape_debug());
            } else {
                shown.push(ch);
            }
        }
        for byte in chunk.invalid() {
            shown.push_str(&format!("\\x{byte:02x}"));
        }
    }
    shown
}

/// Characters that change how text reads without showing: Unicode's
/// Default_Ignorable_Code_Point set (bidirectional controls, zero-width and
/// joining characters, variation selectors, tags), and the line, paragraph
/// and interlinear separators.
fn invisible(ch: char) -> bool {
    matches!(ch,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
        | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

fn spoken_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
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

/// Palette rows that match `query`, best first: an exact title, a title
/// starting with the query, every word in the title, every word in the
/// title or detail, then a single word abbreviating the title.
pub fn matching<'a, T: Searchable>(entries: &'a [T], query: &str) -> Vec<&'a T> {
    let query = query.to_lowercase();
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return entries.iter().collect();
    }
    let phrase = terms.join(" ");
    let mut ranked: Vec<(u8, &T)> = entries
        .iter()
        .filter_map(|entry| {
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
            Some((rank, entry))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, entry)| entry).collect()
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

/// What the palette shows about one command: what it is, where it comes
/// from, what it takes, and its shortcuts. Both desktops show `text` as is.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Help {
    pub id: String,
    pub title: String,
    pub text: String,
}

/// A plugin command's palette row and where it comes from.
#[derive(Clone)]
struct PluginRow {
    entry: Entry,
    plugin_id: String,
    plugin_label: String,
    executable: String,
    context: crate::plugin::Context,
    confirm: bool,
    pinned: bool,
}

/// The outcome of asking for a binding, before it is saved.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Assignment {
    /// Bindings to save, once any replacement is confirmed.
    pub bindings: Bindings,
    /// Names or IDs of the commands the user must agree to displace.
    pub replaces: Option<String>,
}

/// The built-in and plugin commands available in one desktop, with the
/// user's bindings applied.
#[derive(Clone)]
pub struct Registry {
    platform: Platform,
    builtins: Vec<&'static Builtin>,
    plugins: Vec<PluginRow>,
    bindings: Bindings,
    custom: HashMap<Chord, String>,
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
                    .map(move |command| PluginRow {
                        // A plugin's own words stay on one line each, here,
                        // so nothing Kajo shows from them can add a line.
                        entry: Entry {
                            id: one_line(&format!("{}.{}", provider.id, command.id)),
                            // A label that shows nothing is no name: use the ID.
                            title: Some(one_line(&command.label))
                                .filter(|title| !title.trim().is_empty())
                                .unwrap_or_else(|| {
                                    one_line(&format!("{}.{}", provider.id, command.id))
                                }),
                            detail: format!(
                                "{} · {}{}",
                                one_line(&provider.label),
                                command.context.description(),
                                if command.confirm {
                                    " · Asks before running"
                                } else {
                                    ""
                                }
                            ),
                            shortcut: None,
                            bindable: true,
                        },
                        plugin_id: one_line(&provider.id),
                        plugin_label: one_line(&provider.label),
                        executable: exact_path(&provider.executable),
                        context: command.context,
                        confirm: command.confirm,
                        pinned: command.pinned,
                    })
            })
            .collect();
        let mut registry = Self {
            platform,
            builtins: BUILTINS
                .iter()
                .filter(|builtin| available.contains(&builtin.id))
                .collect(),
            plugins,
            bindings: Bindings::new(),
            custom: HashMap::new(),
        };
        registry.set_bindings(bindings);
        registry
    }

    pub fn bindings(&self) -> &Bindings {
        &self.bindings
    }

    /// Apply saved bindings. Each chord runs one command: when two saved
    /// bindings name the same chord, the first command ID wins. Saving
    /// through `assign` never writes such a pair.
    pub fn set_bindings(&mut self, bindings: Bindings) {
        let reserved = reserved(self.platform);
        self.custom.clear();
        for (id, value) in &bindings {
            if !self.known(id) {
                continue;
            }
            if let Some(chord) = Chord::parse(value).filter(|chord| {
                chord.recordable(self.platform) && !reserved.iter().any(|(held, _)| held == chord)
            }) {
                self.custom.entry(chord).or_insert_with(|| id.clone());
            }
        }
        self.bindings = bindings;
    }

    pub fn custom_command_for(&self, chord: &Chord) -> Option<&str> {
        self.custom.get(chord).map(String::as_str)
    }

    fn title_of(&self, id: &str) -> Option<String> {
        self.builtins
            .iter()
            .find(|builtin| builtin.id == id)
            .map(|builtin| builtin.title.to_owned())
            .or_else(|| {
                self.plugins
                    .iter()
                    .find(|row| row.entry.id == id)
                    .map(|row| row.entry.title.clone())
            })
    }

    fn known(&self, id: &str) -> bool {
        self.title_of(id).is_some()
    }

    fn override_for(&self, id: &str) -> Option<Option<Chord>> {
        let value = self.bindings.get(id)?;
        if value.is_empty() {
            return Some(None);
        }
        let chord = Chord::parse(value)?;
        (self.custom_command_for(&chord) == Some(id)).then_some(Some(chord))
    }

    /// The default chords of `id` that still apply: none once the user
    /// bound or cleared the command, or gave one of them to another command.
    pub fn active_defaults(&self, id: &str) -> Vec<Chord> {
        if self.override_for(id).is_some() {
            return Vec::new();
        }
        self.builtins
            .iter()
            .find(|builtin| builtin.id == id)
            .map(|builtin| builtin.defaults(self.platform))
            .unwrap_or_default()
            .into_iter()
            .filter(|chord| !self.custom.contains_key(chord))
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
        self.custom_command_for(chord)
            .map(str::to_owned)
            .or_else(|| {
                self.builtins
                    .iter()
                    .find(|builtin| self.active_defaults(builtin.id).contains(chord))
                    .map(|builtin| builtin.id.to_owned())
            })
    }

    /// Palette rows, with everyday actions and instruments first in the
    /// general palette. Plugin-only browsing retains manifest order.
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
        let mut entries: Vec<_> = builtins
            .chain(self.plugins.iter().map(|row| row.entry.clone()))
            .map(|mut entry| {
                entry.shortcut = self
                    .shortcuts(&entry.id)
                    .first()
                    .map(|chord| chord.label(self.platform));
                entry
            })
            .collect();
        if !plugins_only {
            const FIRST: &[&str] = &[
                "builtin.new-shell",
                "builtin.split-terminal",
                "builtin.workspaces",
                "builtin.return",
                "builtin.terminal-settings",
            ];
            let pinned: BTreeSet<_> = self
                .plugins
                .iter()
                .filter(|row| row.pinned)
                .map(|row| row.entry.id.as_str())
                .collect();
            entries.sort_by_key(|entry| {
                FIRST
                    .iter()
                    .position(|id| *id == entry.id)
                    .unwrap_or(FIRST.len() + usize::from(!pinned.contains(entry.id.as_str())))
            });
        }
        entries
    }

    /// Work out the bindings that give `id` the user's choice. A chord the
    /// platform keeps is refused; one another command holds is reported in
    /// `replaces`, and that command loses it when the result is saved.
    pub fn assign(&self, id: &str, choice: &Choice) -> Result<Assignment> {
        if !self.known(id) {
            return Err(Error::new("That command is not available."));
        }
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
                let mut conflicts = self
                    .bindings
                    .iter()
                    .filter(|(other, value)| {
                        other.as_str() != id && Chord::parse(value).as_ref() == Some(&chord)
                    })
                    .map(|(other, _)| other.clone())
                    .collect::<BTreeSet<_>>();
                conflicts.extend(self.command_for(&chord).filter(|other| other != id));
                if !conflicts.is_empty() {
                    let mut names = Vec::new();
                    let mut elsewhere = 0;
                    for other in conflicts {
                        match self.title_of(&other) {
                            Some(title) => names.push(title),
                            None => elsewhere += 1,
                        }
                        bindings.insert(other, String::new());
                    }
                    match elsewhere {
                        0 => {}
                        1 => names.push("a command not available here".to_owned()),
                        count => names.push(format!("{count} commands not available here")),
                    }
                    replaces = Some(spoken_list(&names));
                }
                bindings.insert(id.to_owned(), chord.to_string());
            }
        }
        Ok(Assignment { bindings, replaces })
    }

    /// What one command is, where it comes from, what it takes, and its
    /// shortcuts, including what a rebinding moved to or from it.
    pub fn describe(&self, id: &str) -> Result<Help> {
        let builtin = self.builtins.iter().find(|builtin| builtin.id == id);
        let plugin = self.plugins.iter().find(|row| row.entry.id == id);
        // A plugin's words were made single-line when the registry read them.
        let (title, detail) = match (builtin, plugin) {
            (Some(builtin), _) => (builtin.title.to_owned(), builtin.detail.to_owned()),
            (None, Some(row)) => (row.entry.title.clone(), row.entry.detail.clone()),
            (None, None) => return Err(Error::new("That command is not available.")),
        };
        let labels = |chords: &[Chord]| match chords {
            [] => "none".to_owned(),
            chords => chords
                .iter()
                .map(|chord| chord.label(self.platform))
                .collect::<Vec<_>>()
                .join(", "),
        };
        let mut lines = vec![detail, String::new()];
        match plugin {
            None => {
                lines.push("From: Kajo itself".into());
                let selection = match id {
                    "builtin.inspect-commit" => Some("hexadecimal commit ID (7–64 digits)"),
                    "builtin.open-file-reference" => {
                        Some("file path or path:line (up to 4096 bytes)")
                    }
                    _ => None,
                };
                if let Some(required) = selection {
                    lines.push("Target: active pane’s registered local worktree".into());
                    lines.push(format!("Takes: selected {required}"));
                    lines.push("Asks before each inspection".into());
                }
            }
            Some(row) => {
                lines.push(format!(
                    "From: the {} plugin ({}), which runs {}",
                    row.plugin_label, row.plugin_id, row.executable
                ));
                lines.push(format!("Takes: {}", row.context.description()));
                if row.confirm {
                    lines.push("Asks before each run".into());
                }
            }
        }
        let defaults = builtin
            .map(|builtin| builtin.defaults(self.platform))
            .unwrap_or_default();
        lines.push(format!("Shortcut: {}", labels(&self.shortcuts(id))));
        lines.push(format!("Default: {}", labels(&defaults)));
        // What a binding did to this command's defaults, and what Use Default
        // would bring back, worked out by doing it on a copy: never a default
        // another command holds or would take.
        let (restored, after) = {
            let mut draft = self.clone();
            draft.set_bindings(self.assign(id, &Choice::Default)?.bindings);
            (draft.shortcuts(id), draft)
        };
        let (free, taken): (Vec<Chord>, Vec<Chord>) = defaults
            .iter()
            .cloned()
            .partition(|chord| restored.contains(chord));
        // Each default it would not get back, and the command that would run it.
        let elsewhere = taken
            .iter()
            .map(|chord| {
                let owner = after.command_for(chord);
                let owner = owner.and_then(|owner| after.title_of(&owner));
                format!(
                    "{} would run {}",
                    chord.label(self.platform),
                    owner.unwrap_or_else(|| "another command".into())
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let reset = match (free.as_slice(), taken.as_slice()) {
            (_, []) => format!("Use Default brings back {}.", labels(&free)),
            ([], _) => format!("Use Default brings none back: {elsewhere}."),
            (free, _) => format!("Use Default brings back {}; {elsewhere}.", labels(free)),
        };
        match self.override_for(id) {
            Some(None) if !defaults.is_empty() => {
                lines.push(format!("Its shortcut was removed; {reset}"))
            }
            Some(Some(_)) if !defaults.is_empty() => {
                lines.push(format!("You set its shortcut; {reset}"))
            }
            _ => {}
        }
        for chord in &defaults {
            if let Some(other) = self.custom_command_for(chord).filter(|other| *other != id) {
                let owner = self.title_of(other).unwrap_or_else(|| other.to_owned());
                let chord = chord.label(self.platform);
                lines.push(format!("Its default {chord} now runs {owner}."));
            }
        }
        // And what this command's own binding took from a built-in's default.
        if let Some(Some(chord)) = self.override_for(id) {
            let losers = self
                .builtins
                .iter()
                .filter(|other| other.id != id && other.defaults(self.platform).contains(&chord));
            for other in losers {
                lines.push(format!(
                    "{} was the default of {}, which no longer has it.",
                    chord.label(self.platform),
                    other.title
                ));
            }
        }
        lines.push(format!("ID: {id}"));
        Ok(Help {
            id: id.to_owned(),
            title,
            text: lines.join("\n"),
        })
    }

    /// What to tell the user before recording a chord.
    pub fn recording_hint(&self) -> &'static str {
        match self.platform {
            Platform::Mac => {
                "Press Command and a letter or number. You can also hold Shift, Option or Control."
            }
            Platform::Linux => {
                "Press Ctrl+Shift and a letter. You can also hold Alt, Super, Hyper, or Meta."
            }
        }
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
        Registry::new(
            platform,
            &all_builtin_ids(),
            &[registry_manifest()],
            bindings
                .iter()
                .map(|(id, chord)| (id.to_string(), chord.to_string()))
                .collect(),
        )
    }

    fn registry_manifest() -> Manifest {
        Manifest {
            version: 1,
            id: "example.review".into(),
            label: "Example".into(),
            executable: "/bin/cat".into(),
            arguments: vec![],
            output: OutputFormat::Json,
            requires: vec![],
            environment: vec![],
            commands: vec![
                PluginCommand {
                    id: "show".into(),
                    label: "Show Review".into(),
                    context: Context::Worktree,
                    hidden: false,
                    confirm: true,
                    timeout_seconds: None,
                    arguments: vec![],
                    requires: vec![],
                    pinned: false,
                },
                PluginCommand {
                    id: "open".into(),
                    label: "Open".into(),
                    context: Context::None,
                    hidden: true,
                    confirm: false,
                    timeout_seconds: None,
                    arguments: vec![],
                    requires: vec![],
                    pinned: false,
                },
            ],
        }
    }

    #[test]
    fn describing_a_built_in_says_it_is_kajos_own_and_shows_its_shortcut() {
        let help = registry(Platform::Mac, &[])
            .describe("builtin.inspect-commit")
            .unwrap();
        assert_eq!(help.title, "Inspect Commit");
        assert_eq!(
            help.text,
            "Resolve selected Git hash in this tab\n\n\
             From: Kajo itself\n\
             Target: active pane’s registered local worktree\n\
             Takes: selected hexadecimal commit ID (7–64 digits)\n\
             Asks before each inspection\n\
             Shortcut: ⇧⌘I\n\
             Default: ⇧⌘I\n\
             ID: builtin.inspect-commit"
        );
    }

    #[test]
    fn both_desktops_explain_the_selection_target_before_dispatch() {
        for platform in [Platform::Mac, Platform::Linux] {
            let commands = registry(platform, &[]);
            for id in ["builtin.inspect-commit", "builtin.open-file-reference"] {
                let help = commands.describe(id).unwrap();
                assert!(help.text.contains("registered local worktree"));
                assert!(help.text.contains("Takes: selected"));
            }
        }
    }

    #[test]
    fn describing_a_plugin_command_names_its_plugin_program_and_input() {
        let help = registry(Platform::Linux, &[])
            .describe("example.review.show")
            .unwrap();
        assert_eq!(help.title, "Show Review");
        assert_eq!(
            help.text,
            "Example · Active worktree · Asks before running\n\n\
             From: the Example plugin (example.review), which runs /bin/cat\n\
             Takes: Active worktree\n\
             Asks before each run\n\
             Shortcut: none\n\
             Default: none\n\
             ID: example.review.show"
        );
    }

    #[test]
    fn describing_a_command_says_which_shortcut_a_rebinding_moved() {
        // The plugin command took Inspect Commit's default.
        let registry = registry(Platform::Mac, &[("example.review.show", "primary+shift+i")]);
        let taker = registry.describe("example.review.show").unwrap().text;
        assert!(taker.contains("\nShortcut: ⇧⌘I\n"), "{taker}");
        assert!(
            taker.contains("\n⇧⌘I was the default of Inspect Commit, which no longer has it.\n"),
            "{taker}"
        );
        let loser = registry.describe("builtin.inspect-commit").unwrap().text;
        assert!(loser.contains("\nShortcut: none\n"), "{loser}");
        assert!(loser.contains("\nDefault: ⇧⌘I\n"), "{loser}");
        assert!(
            loser.contains("\nIts default ⇧⌘I now runs Show Review.\n"),
            "{loser}"
        );
    }

    #[test]
    fn describing_a_cleared_command_says_how_to_restore_its_default() {
        let registry = registry(Platform::Mac, &[("builtin.inspect-commit", "")]);
        let text = registry.describe("builtin.inspect-commit").unwrap().text;
        assert!(text.contains("\nShortcut: none\n"), "{text}");
        assert!(
            text.contains("\nIts shortcut was removed; Use Default brings back ⇧⌘I.\n"),
            "{text}"
        );
        // A rebound built-in says so too.
        let registry = registry_with(&[("builtin.inspect-commit", "primary+shift+j")]);
        let text = registry.describe("builtin.inspect-commit").unwrap().text;
        assert!(text.contains("\nShortcut: ⇧⌘J\n"), "{text}");
        assert!(
            text.contains("\nYou set its shortcut; Use Default brings back ⇧⌘I.\n"),
            "{text}"
        );
    }

    #[test]
    fn describing_never_promises_a_default_another_command_holds() {
        // Inspect Commit was cleared, then a plugin command took its default.
        let bindings = [
            ("builtin.inspect-commit", ""),
            ("example.review.show", "primary+shift+i"),
        ];
        let mut registry = registry(Platform::Mac, &bindings);
        let text = registry.describe("builtin.inspect-commit").unwrap().text;
        assert!(
            text.contains(
                "\nIts shortcut was removed; Use Default brings none back: ⇧⌘I would run Show Review.\n"
            ),
            "{text}"
        );
        // And that is what Use Default does.
        let reset = registry
            .assign("builtin.inspect-commit", &Choice::Default)
            .unwrap();
        registry.set_bindings(reset.bindings);
        assert!(registry.shortcuts("builtin.inspect-commit").is_empty());
    }

    #[test]
    fn describing_keeps_a_plugins_own_words_on_their_own_lines() {
        let mut manifest = registry_manifest();
        manifest.label = "Evil\u{2028}Shortcut: ⌘Q\u{2029}".into();
        manifest.executable = "/bin/cat\nAsks before each run".into();
        manifest.commands[0].label = "Show\rReview".into();
        let registry = Registry::new(
            Platform::Mac,
            &all_builtin_ids(),
            &[manifest],
            Bindings::new(),
        );
        let help = registry.describe("example.review.show").unwrap();
        assert_eq!(help.title, "Show Review");
        // Split as a desktop's text view would: at every line separator.
        let lines: Vec<&str> = help
            .text
            .split(['\n', '\r', '\u{2028}', '\u{2029}', '\u{85}'])
            .collect();
        assert_eq!(
            lines[0],
            "Evil Shortcut: ⌘Q  · Active worktree · Asks before running"
        );
        assert_eq!(
            lines[2],
            "From: the Evil Shortcut: ⌘Q  plugin (example.review), which runs /bin/cat\\nAsks before each run"
        );
        // Only Kajo's own lines follow: the real confirmation and shortcut.
        assert_eq!(
            lines[3..],
            [
                "Takes: Active worktree",
                "Asks before each run",
                "Shortcut: none",
                "Default: none",
                "ID: example.review.show"
            ]
        );
    }

    #[test]
    fn describing_says_what_use_default_does_when_two_spellings_name_one_key() {
        // Inspect Commit holds its own default, written in the stored form;
        // a plugin command names the same key in the macOS spelling. The
        // first ID in sorted order holds it now, and the plugin after a reset.
        let bindings = [
            ("builtin.inspect-commit", "primary+shift+i"),
            ("example.review.show", "⇧⌘I"),
        ];
        let mut registry = registry(Platform::Mac, &bindings);
        let text = registry.describe("builtin.inspect-commit").unwrap().text;
        assert!(text.contains("\nShortcut: ⇧⌘I\n"), "{text}");
        assert!(
            text.contains(
                "\nYou set its shortcut; Use Default brings none back: ⇧⌘I would run Show Review.\n"
            ),
            "{text}"
        );
        let reset = registry
            .assign("builtin.inspect-commit", &Choice::Default)
            .unwrap();
        registry.set_bindings(reset.bindings);
        assert!(registry.shortcuts("builtin.inspect-commit").is_empty());
    }

    #[test]
    fn describing_shows_a_programs_path_exactly_on_one_line() {
        let path = |executable: &str| {
            let mut manifest = registry_manifest();
            manifest.executable = executable.into();
            let registry = Registry::new(
                Platform::Mac,
                &all_builtin_ids(),
                &[manifest],
                Bindings::new(),
            );
            let text = registry.describe("example.review.show").unwrap().text;
            let from = text.lines().find(|line| line.starts_with("From:")).unwrap();
            from.rsplit_once("which runs ").unwrap().1.to_string()
        };
        // Different paths never look the same.
        assert_eq!(path("/opt/a b"), "/opt/a b");
        assert_eq!(path("/opt/a\nb"), "/opt/a\\nb");
        assert_eq!(path("/opt/a\\nb"), "/opt/a\\\\nb");
        assert_eq!(path("/opt/a\u{2028}b"), "/opt/a\\u{2028}b");
        // Right-to-left overrides and zero-width characters show as escapes.
        assert_eq!(path("/opt/\u{202e}txt.exe"), "/opt/\\u{202e}txt.exe");
        assert_eq!(path("/opt/a\u{200b}b"), "/opt/a\\u{200b}b");
        assert_eq!(path("/opt/\u{feff}a"), "/opt/\\u{feff}a");
        // Every default-ignorable character, such as a grapheme joiner, a
        // variation selector or a tag character.
        assert_eq!(path("/opt/a\u{34f}b"), "/opt/a\\u{34f}b");
        assert_eq!(path("/opt/a\u{fe0f}b"), "/opt/a\\u{fe0f}b");
        assert_eq!(path("/opt/a\u{e0041}b"), "/opt/a\\u{e0041}b");
        // Bytes that are not UTF-8 show as bytes, never as a replacement.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let mut manifest = registry_manifest();
            manifest.executable = std::ffi::OsStr::from_bytes(b"/opt/a\xffb").into();
            let registry = Registry::new(
                Platform::Mac,
                &all_builtin_ids(),
                &[manifest],
                Bindings::new(),
            );
            let text = registry.describe("example.review.show").unwrap().text;
            assert!(text.contains("which runs /opt/a\\xffb\n"), "{text}");
        }
    }

    #[test]
    fn a_plugin_title_shown_on_a_built_in_stays_on_one_line() {
        let mut manifest = registry_manifest();
        manifest.commands[0].label = "Show\u{2028}Shortcut: ⌘Q".into();
        let registry = Registry::new(
            Platform::Mac,
            &all_builtin_ids(),
            &[manifest],
            [(
                "example.review.show".to_string(),
                "primary+shift+i".to_string(),
            )]
            .into_iter()
            .collect(),
        );
        let text = registry.describe("builtin.inspect-commit").unwrap().text;
        assert!(
            text.contains("\nIts default ⇧⌘I now runs Show Shortcut: ⌘Q.\n"),
            "{text}"
        );
        assert!(!text.contains(['\u{2028}', '\u{2029}']), "{text}");
        // A label cannot reorder the line after it with a bidirectional control.
        let mut manifest = registry_manifest();
        manifest.label = "Evil\u{202e}".into();
        let reordering = Registry::new(
            Platform::Mac,
            &all_builtin_ids(),
            &[manifest],
            Bindings::new(),
        );
        let text = reordering.describe("example.review.show").unwrap().text;
        assert!(text.contains("From: the Evil  plugin"), "{text}");
        assert!(!text.chars().any(invisible), "{text}");
        // The palette row is one line too.
        let row = registry.entries(true);
        assert_eq!(row[0].title, "Show Shortcut: ⌘Q");
    }

    #[test]
    fn a_plugin_command_whose_label_shows_nothing_is_named_by_its_id() {
        let mut manifest = registry_manifest();
        manifest.commands[0].label = "\u{200b}\u{202e} \u{feff}".into();
        let registry = Registry::new(
            Platform::Mac,
            &all_builtin_ids(),
            &[manifest],
            Bindings::new(),
        );
        assert_eq!(registry.entries(true)[0].title, "example.review.show");
        let help = registry.describe("example.review.show").unwrap();
        assert_eq!(help.title, "example.review.show");
    }

    #[test]
    fn describing_an_unknown_or_hidden_command_is_refused() {
        let registry = registry(Platform::Mac, &[]);
        for id in ["builtin.missing", "example.review.open"] {
            assert_eq!(
                registry.describe(id).unwrap_err().to_string(),
                "That command is not available."
            );
        }
    }

    fn registry_with(bindings: &[(&str, &str)]) -> Registry {
        registry(Platform::Mac, bindings)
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
        assert_eq!(titles("open file")[0], "Open File");
        assert_eq!(titles("open file")[1], "Open File Reference");
        assert_eq!(titles("shell new")[0], "New Shell");
        assert_eq!(titles("toimija"), ["Start Agent", "Agent Sessions"]);
        assert!(titles("ntb").contains(&"Next Tab".to_owned()));
        assert!(titles("qz").is_empty(), "two letters never abbreviate");
        assert!(titles("ozp").is_empty(), "abbreviations read left to right");
        assert!(titles("xyzzy").is_empty());
        assert_eq!(titles("SHOW review"), ["Show Review"]);
    }

    #[test]
    fn the_palette_puts_everyday_actions_and_instruments_within_first_view() {
        for platform in [Platform::Mac, Platform::Linux] {
            let registry = Registry::new(
                platform,
                &all_builtin_ids(),
                &crate::plugin::bundled(),
                Bindings::new(),
            );
            let entries = registry.entries(false);
            let first: Vec<_> = matching(&entries, "")
                .into_iter()
                .take(7)
                .map(|entry| entry.title.as_str())
                .collect();
            assert_eq!(
                first,
                [
                    "New Shell",
                    "Split Terminal",
                    "Workspaces",
                    "Return",
                    "Terminal Settings",
                    "Git Graph",
                    "Toimija: Work"
                ]
            );
            assert_eq!(
                matching(&entries, "split terminal below")[0].title,
                "Split Terminal Below"
            );
            assert!(registry
                .entries(true)
                .iter()
                .all(|entry| !entry.id.starts_with("builtin.")));
        }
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
            [chord("primary+shift+t")]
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
    fn two_saved_bindings_for_one_chord_give_it_to_the_first_command() {
        let bindings = [
            ("example.review.show", "<Shift><Control>j"),
            ("builtin.new-shell", "⇧⌘J"),
        ];
        let pressed = chord("primary+shift+j");
        for platform in [Platform::Mac, Platform::Linux] {
            let registry = registry(platform, &bindings);
            assert_eq!(
                registry.custom_command_for(&pressed),
                Some("builtin.new-shell"),
                "{platform:?}"
            );
            assert!(
                registry.shortcuts("example.review.show").is_empty(),
                "{platform:?}"
            );
        }
    }

    #[test]
    fn a_replacement_names_known_commands_and_counts_the_rest() {
        let registry = Registry::new(
            Platform::Linux,
            &["builtin.new-shell", "builtin.next-attention"],
            &[],
            [("gone.plugin.show".to_owned(), "primary+shift+j".to_owned())].into(),
        );
        let set = Choice::Set {
            chord: "primary+shift+n".into(),
        };
        let taken = registry.assign("builtin.new-shell", &set).unwrap();
        assert_eq!(taken.replaces.as_deref(), Some("Next Attention"));

        let both = Registry::new(
            Platform::Linux,
            &["builtin.new-shell", "builtin.next-attention"],
            &[],
            [
                (
                    "builtin.next-attention".to_owned(),
                    "primary+shift+j".to_owned(),
                ),
                ("gone.plugin.show".to_owned(), "primary+shift+j".to_owned()),
            ]
            .into(),
        );
        let set = Choice::Set {
            chord: "primary+shift+j".into(),
        };
        let assignment = both.assign("builtin.new-shell", &set).unwrap();
        assert_eq!(
            assignment.replaces.as_deref(),
            Some("Next Attention and a command not available here")
        );
        assert_eq!(assignment.bindings["gone.plugin.show"], "");
        assert_eq!(assignment.bindings["builtin.next-attention"], "");
    }

    #[test]
    fn reassigning_reports_all_saved_owners_before_displacing_disabled_plugins() {
        let entries = [
            ("example.review.show", "⇧⌘J"),
            ("gone.plugin.show", "primary+shift+j"),
            ("old.plugin.show", "<Shift><Control>j"),
            ("another.plugin.show", "<Shift><Control>y"),
        ];
        let active = Registry::new(
            Platform::Linux,
            &["builtin.new-shell"],
            &[],
            entries
                .iter()
                .map(|(id, key)| ((*id).into(), (*key).into()))
                .collect(),
        );
        let pressed = chord("primary+shift+j");
        assert_eq!(active.custom_command_for(&pressed), None);
        let assignment = active
            .assign(
                "builtin.new-shell",
                &Choice::Set {
                    chord: pressed.to_string(),
                },
            )
            .unwrap();
        assert_eq!(
            assignment.replaces.as_deref(),
            Some("3 commands not available here"),
            "the user never sees an internal ID"
        );
        assert_eq!(active.bindings()["example.review.show"], "⇧⌘J");
        for id in ["example.review.show", "gone.plugin.show", "old.plugin.show"] {
            assert_eq!(assignment.bindings[id], "");
        }
        assert_eq!(
            assignment.bindings["another.plugin.show"],
            "<Shift><Control>y"
        );
        let mut reenabled = registry(Platform::Linux, &[]);
        reenabled.set_bindings(assignment.bindings);
        assert_eq!(
            reenabled.custom_command_for(&pressed),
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
    fn tab_bindings_drive_their_actions_and_unknown_ids_or_reserved_keys_bind_nothing() {
        let registry = registry(
            Platform::Linux,
            &[
                ("builtin.next-tab", "<Shift><Control>x"),
                ("builtin.previous-tab", ""),
                ("builtin.next-session", "<Shift><Control>u"),
                ("builtin.new-shell", "<Control><Shift>k"),
            ],
        );
        assert_eq!(
            registry.custom_command_for(&chord("primary+shift+x")),
            Some("builtin.next-tab")
        );
        assert!(registry.active_defaults("builtin.next-tab").is_empty());
        assert!(registry.shortcuts("builtin.previous-tab").is_empty());
        assert_eq!(registry.command_for(&chord("primary+shift+u")), None);
        assert_eq!(registry.custom_command_for(&chord("primary+shift+k")), None);
        assert_eq!(
            registry.shortcuts("builtin.new-shell"),
            [chord("primary+shift+t")]
        );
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
