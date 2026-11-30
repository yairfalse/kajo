//! The command palette: an overlay inside the window, not a dialog.
//!
//! It appears in the same frame as the key press, takes focus at once, and
//! gives focus back to whatever had it (usually the originating shell) on
//! Esc or a click outside. Choosing a row closes the palette first, then
//! runs the command, so commands that ask for the active pane see the one
//! the palette was opened from.

use gtk::{gdk, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

const WIDTH: i32 = 560;
const TOP: i32 = 12;

#[derive(Clone)]
pub struct Entry {
    pub title: String,
    detail: String,
    pub id: String,
    pub shortcut: Option<String>,
    /// Whether "Set Shortcut" applies; choices such as repositories cannot be bound.
    pub bindable: bool,
    pub action: Rc<dyn Fn()>,
}

impl Entry {
    pub fn new(title: &str, detail: &str, action: impl Fn() + 'static) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
            id: format!(
                "builtin.{}",
                title
                    .to_ascii_lowercase()
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .filter(|word| !word.is_empty())
                    .collect::<Vec<_>>()
                    .join("-")
            ),
            shortcut: None,
            bindable: true,
            action: Rc::new(action),
        }
    }

    pub fn plugin(mut self, provider: &str, command: &str) -> Self {
        self.id = format!("{provider}.{command}");
        self
    }

    /// A one-off choice: it runs, but cannot take a keyboard shortcut.
    pub fn choice(mut self, id: &str) -> Self {
        self.id = id.into();
        self.bindable = false;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Commands,
    Plugins,
    Repositories,
}

impl Mode {
    pub fn prompt(self) -> &'static str {
        match self {
            Self::Commands => "Run a command",
            Self::Plugins => "Search plugin commands",
            Self::Repositories => "Git Graph · choose a repository",
        }
    }
}

#[derive(Default)]
struct State {
    /// `None` while the palette is closed.
    mode: Option<Mode>,
    entries: Vec<Entry>,
    shown: Vec<Entry>,
    set_buttons: Vec<Option<gtk::Button>>,
    origin: Option<glib::WeakRef<gtk::Widget>>,
    set_shortcut: Option<Rc<dyn Fn(Entry)>>,
    /// The fill the palette waits for before it can run a command.
    loading: Option<u64>,
    /// Enter was pressed while loading; run the best match once filled.
    pending: bool,
}

pub struct Palette {
    me: Weak<Palette>,
    scrim: gtk::Box,
    card: gtk::Box,
    search: gtk::Entry,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    note: gtk::Label,
    state: RefCell<State>,
    tokens: Cell<u64>,
    fallback: Box<dyn Fn()>,
}

impl Palette {
    /// Add a closed palette to `overlay`. `fallback` restores focus when the
    /// widget that had it before the palette opened is gone.
    pub fn install(overlay: &gtk::Overlay, fallback: impl Fn() + 'static) -> Rc<Self> {
        let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
        scrim.add_css_class("kajo-scrim");
        scrim.set_visible(false);
        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card.add_css_class("kajo-palette");
        card.set_visible(false);
        let field = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        field.set_margin_start(14);
        field.set_margin_end(14);
        // The cursor block marks where typing goes (DESIGN.md).
        let cursor = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        cursor.add_css_class("kajo-cursor");
        cursor.set_valign(gtk::Align::Center);
        field.append(&cursor);
        let search = gtk::Entry::builder().hexpand(true).build();
        field.append(&search);
        card.append(&field);
        let note = gtk::Label::new(None);
        note.add_css_class("kajo-detail");
        note.set_xalign(0.0);
        note.set_wrap(true);
        note.set_margin_start(14);
        note.set_margin_end(14);
        note.set_margin_bottom(10);
        note.set_visible(false);
        card.append(&note);
        card.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_margin_top(4);
        list.set_margin_bottom(4);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(340)
            .build();
        card.append(&scroll);
        card.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let footer = gtk::Label::new(Some("↑↓  select     ↵  run     esc  close"));
        footer.add_css_class("kajo-footer");
        footer.set_xalign(0.0);
        footer.set_margin_start(14);
        footer.set_margin_top(6);
        footer.set_margin_bottom(6);
        card.append(&footer);
        overlay.add_overlay(&scrim);
        overlay.add_overlay(&card);
        // Centre the card and keep it inside narrow windows without a fixed minimum.
        overlay.connect_get_child_position({
            let card = card.downgrade();
            move |overlay, child| {
                let card = card.upgrade().filter(|card| child == card)?;
                let width = WIDTH.min(overlay.width() - 32).max(1);
                let (_, natural, _, _) = card.measure(gtk::Orientation::Vertical, width);
                let height = natural.min(overlay.height() - 2 * TOP).max(1);
                Some(gdk::Rectangle::new(
                    (overlay.width() - width) / 2,
                    TOP,
                    width,
                    height,
                ))
            }
        });
        let palette = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            scrim,
            card,
            search,
            list,
            scroll,
            note,
            state: RefCell::default(),
            tokens: Cell::new(0),
            fallback: Box::new(fallback),
        });
        palette.connect();
        palette
    }

    fn connect(&self) {
        let weak = self.me.clone();
        let click = gtk::GestureClick::new();
        click.connect_released({
            let weak = weak.clone();
            move |_, _, _, _| {
                if let Some(palette) = weak.upgrade() {
                    palette.dismiss();
                }
            }
        });
        self.scrim.add_controller(click);
        self.search.connect_changed({
            let weak = weak.clone();
            move |_| {
                if let Some(palette) = weak.upgrade() {
                    palette.refilter();
                }
            }
        });
        self.search.connect_activate({
            let weak = weak.clone();
            move |_| {
                if let Some(palette) = weak.upgrade() {
                    palette.activate_selected();
                }
            }
        });
        self.list.connect_row_activated({
            let weak = weak.clone();
            move |list, row| {
                list.select_row(Some(row));
                if let Some(palette) = weak.upgrade() {
                    palette.activate_selected();
                }
            }
        });
        self.list.connect_row_selected({
            let weak = weak.clone();
            move |_, row| {
                if let Some(palette) = weak.upgrade() {
                    let selected = row.map(|row| row.index() as usize);
                    for (index, button) in palette.state.borrow().set_buttons.iter().enumerate() {
                        if let Some(button) = button {
                            button.set_visible(Some(index) == selected);
                        }
                    }
                }
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(palette) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let step = match key {
                gdk::Key::Escape => {
                    palette.dismiss();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Up => -1,
                gdk::Key::Down => 1,
                _ => return glib::Propagation::Proceed,
            };
            if mods.intersects(gtk::accelerator_get_default_mod_mask()) {
                return glib::Propagation::Proceed;
            }
            palette.step(step);
            glib::Propagation::Stop
        });
        self.card.add_controller(keys);
    }

    pub fn is_open(&self) -> bool {
        self.state.borrow().mode.is_some()
    }

    /// Titles and details of the rows on screen, in order.
    #[cfg(test)]
    pub fn shown(&self) -> Vec<(String, String)> {
        self.state
            .borrow()
            .shown
            .iter()
            .map(|entry| (entry.title.clone(), entry.detail.clone()))
            .collect()
    }

    /// Activate a row the way a click or Enter on it would.
    #[cfg(test)]
    pub fn activate_row(&self, index: i32) {
        if let Some(row) = self.list.row_at_index(index) {
            row.activate();
        }
    }

    /// Open the palette, or refresh it in place when it already shows `mode`
    /// (the query is kept, so typing ahead is never lost).
    pub fn show(&self, mode: Mode, entries: Vec<Entry>, set_shortcut: Option<Rc<dyn Fn(Entry)>>) {
        let previous = {
            let mut state = self.state.borrow_mut();
            let previous = state.mode.replace(mode);
            if previous.is_none() {
                state.origin = self
                    .card
                    .root()
                    .and_then(|root| root.focus())
                    .filter(|widget| !widget.is_ancestor(&self.card))
                    .map(|widget| widget.downgrade());
                state.pending = false;
            }
            state.entries = entries;
            state.set_shortcut = set_shortcut;
            state.loading = None;
            previous
        };
        if previous != Some(mode) {
            self.search.set_placeholder_text(Some(mode.prompt()));
            self.search
                .update_property(&[gtk::accessible::Property::Label(mode.prompt())]);
            self.search.set_text("");
        }
        self.refilter();
        self.scrim.set_visible(true);
        self.card.set_visible(true);
        self.search.grab_focus_without_selecting();
        self.search.set_position(-1);
    }

    /// Open at once while the entries are still being gathered. Typing and
    /// Enter work immediately; Enter runs the best match after `fill`.
    pub fn show_loading(
        &self,
        mode: Mode,
        entries: Vec<Entry>,
        set_shortcut: Option<Rc<dyn Fn(Entry)>>,
        note: &str,
    ) -> u64 {
        self.show(mode, entries, set_shortcut);
        let token = self.tokens.get() + 1;
        self.tokens.set(token);
        self.state.borrow_mut().loading = Some(token);
        self.note.set_text(note);
        self.note.set_visible(true);
        token
    }

    /// Supply the entries a `show_loading` call was waiting for.
    pub fn fill(&self, token: u64, entries: Vec<Entry>) {
        let pending = {
            let mut state = self.state.borrow_mut();
            if state.mode.is_none() || state.loading != Some(token) {
                return;
            }
            state.entries = entries;
            state.loading = None;
            std::mem::take(&mut state.pending)
        };
        self.refilter();
        if pending {
            self.activate_selected();
        }
    }

    /// Close and give focus back to where it was.
    pub fn dismiss(&self) {
        let origin = {
            let mut state = self.state.borrow_mut();
            if state.mode.take().is_none() {
                return;
            }
            state.entries.clear();
            state.shown.clear();
            state.set_buttons.clear();
            state.set_shortcut = None;
            state.loading = None;
            state.pending = false;
            state.origin.take()
        };
        self.scrim.set_visible(false);
        self.card.set_visible(false);
        if !origin
            .and_then(|origin| origin.upgrade())
            .filter(|widget| widget.is_mapped())
            .is_some_and(|widget| widget.grab_focus())
        {
            (self.fallback)();
        }
    }

    fn refilter(&self) {
        let (shown, loading) = {
            let state = self.state.borrow();
            if state.mode.is_none() {
                return;
            }
            (
                matching(&state.entries, &self.search.text()),
                state.loading.is_some(),
            )
        };
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let mut buttons = Vec::with_capacity(shown.len());
        for entry in &shown {
            let (row, button) = self.row(entry);
            self.list.append(&row);
            buttons.push(button);
        }
        if !loading {
            let query = self.search.text();
            self.note
                .set_text(&format!("Nothing matches “{}”.", query.trim()));
            self.note.set_visible(shown.is_empty());
        }
        {
            let mut state = self.state.borrow_mut();
            state.shown = shown;
            state.set_buttons = buttons;
        }
        self.list.select_row(self.list.row_at_index(0).as_ref());
    }

    fn row(&self, entry: &Entry) -> (gtk::ListBoxRow, Option<gtk::Button>) {
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        let title = gtk::Label::new(Some(&entry.title));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.append(&title);
        if !entry.detail.is_empty() {
            let detail = gtk::Label::new(Some(&entry.detail));
            detail.add_css_class("kajo-detail");
            detail.set_xalign(0.0);
            detail.set_ellipsize(gtk::pango::EllipsizeMode::End);
            text.append(&detail);
        }
        line.append(&text);
        // "Set Shortcut" appears only on the selected row; Alt+S presses it.
        let button = entry.bindable.then(|| {
            let button = gtk::Button::with_mnemonic("_Set Shortcut");
            button.set_valign(gtk::Align::Center);
            button.set_focus_on_click(false);
            button.set_visible(false);
            let label = format!("Set shortcut for {}", entry.title);
            button.update_property(&[gtk::accessible::Property::Label(&label)]);
            button.set_tooltip_text(Some(&label));
            let (palette, entry) = (self.me.clone(), entry.clone());
            button.connect_clicked(move |_| {
                let Some(palette) = palette.upgrade() else {
                    return;
                };
                let set = palette.state.borrow().set_shortcut.clone();
                if let Some(set) = set {
                    palette.dismiss();
                    set(entry.clone());
                }
            });
            line.append(&button);
            button
        });
        if let Some(shortcut) = &entry.shortcut {
            let keycap = gtk::Label::new(Some(shortcut));
            keycap.add_css_class("kajo-keycap");
            keycap.set_valign(gtk::Align::Center);
            line.append(&keycap);
        }
        let row = gtk::ListBoxRow::new();
        row.set_child(Some(&line));
        (row, button)
    }

    fn step(&self, direction: i32) {
        let index = self.list.selected_row().map_or(-1, |row| row.index());
        if let Some(row) = self.list.row_at_index(index + direction) {
            self.list.select_row(Some(&row));
            if let Some(bounds) = row.compute_bounds(&self.list) {
                self.scroll.vadjustment().clamp_page(
                    f64::from(bounds.y()),
                    f64::from(bounds.y() + bounds.height()),
                );
            }
        }
    }

    fn activate_selected(&self) {
        let entry = {
            let mut state = self.state.borrow_mut();
            if state.mode.is_none() {
                return;
            }
            if state.loading.is_some() {
                state.pending = true;
                return;
            }
            self.list
                .selected_row()
                .and_then(|row| state.shown.get(row.index() as usize).cloned())
        };
        if let Some(entry) = entry {
            self.dismiss();
            (entry.action)();
        }
    }
}

fn matching(entries: &[Entry], query: &str) -> Vec<Entry> {
    let query = query.to_lowercase();
    let terms: Vec<_> = query.split_whitespace().collect();
    let phrase = terms.join(" ");
    let mut results: Vec<_> = entries
        .iter()
        .filter_map(|entry| {
            let title = entry.title.to_lowercase();
            let rank = if terms.is_empty() || title == phrase {
                0
            } else if terms.iter().all(|term| title.contains(term)) {
                1
            } else {
                let detail = entry.detail.to_lowercase();
                if terms
                    .iter()
                    .all(|term| title.contains(term) || detail.contains(term))
                {
                    2
                } else if terms.len() == 1
                    && phrase.chars().count() >= 3
                    && abbreviation(&phrase, &title)
                {
                    3
                } else {
                    return None;
                }
            };
            Some((rank, entry))
        })
        .collect();
    results.sort_by_key(|(rank, _)| *rank);
    results
        .into_iter()
        .map(|(_, entry)| entry.clone())
        .collect()
}

fn abbreviation(query: &str, title: &str) -> bool {
    let mut letters = title.chars();
    query
        .chars()
        .all(|wanted| letters.any(|letter| letter == wanted))
}
pub fn chord(key: gdk::Key, mods: gdk::ModifierType) -> Option<String> {
    let mods = mods & gtk::accelerator_get_default_mod_mask();
    if !mods.contains(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK) {
        return None;
    }
    let key = key.to_lower();
    if !key
        .to_unicode()
        .is_some_and(|letter| letter.is_ascii_alphabetic())
    {
        return None;
    }
    Some(gtk::accelerator_name(key, mods).into())
}

pub async fn record(window: &gtk::ApplicationWindow, title: &str) -> Option<Option<String>> {
    let dialog = gtk::MessageDialog::builder()
        .transient_for(window)
        .modal(true)
        .title("Set Shortcut")
        .text(format!("Set shortcut for {title}"))
        .secondary_text("Press Ctrl+Shift and a letter. You may also hold Alt.")
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Clear Shortcut", gtk::ResponseType::Other(1));
    dialog.add_button("Use Default", gtk::ResponseType::Other(2));
    let captured = Rc::new(RefCell::new(None));
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let (dialog, captured) = (dialog.downgrade(), captured.clone());
        move |_, key, _, mods| {
            if let (Some(value), Some(dialog)) = (chord(key, mods), dialog.upgrade()) {
                captured.replace(Some(value));
                dialog.response(gtk::ResponseType::Accept);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        }
    });
    dialog.add_controller(keys);
    let response = dialog.run_future().await;
    dialog.close();
    match response {
        gtk::ResponseType::Accept => Some(captured.take()),
        gtk::ResponseType::Other(1) => Some(Some(String::new())),
        gtk::ResponseType::Other(2) => Some(None),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_palette_returns_focus_to_the_shell_before_a_command_runs() {
        gtk::test_synced(|| {
            let window = gtk::Window::new();
            let overlay = gtk::Overlay::new();
            let shell = vte::Terminal::new();
            overlay.set_child(Some(&shell));
            window.set_child(Some(&overlay));
            window.present();
            assert!(shell.grab_focus());
            let fallbacks = Rc::new(Cell::new(0));
            let palette = Palette::install(&overlay, {
                let fallbacks = fallbacks.clone();
                move || fallbacks.set(fallbacks.get() + 1)
            });
            let focus = {
                let window = window.downgrade();
                move || {
                    window
                        .upgrade()
                        .and_then(|window| GtkWindowExt::focus(&window))
                }
            };
            let shell_widget: gtk::Widget = shell.clone().upcast();
            let typing_in_palette = || {
                focus().is_some_and(|widget| {
                    widget == palette.search || widget.is_ancestor(&palette.search)
                })
            };

            palette.show(Mode::Commands, vec![Entry::new("One", "", || {})], None);
            assert!(palette.card.is_visible() && typing_in_palette());
            palette.dismiss();
            assert!(!palette.card.is_visible());
            assert_eq!(focus(), Some(shell_widget.clone()), "Esc path");

            let seen = Rc::new(RefCell::new(None));
            let record = {
                let (seen, focus) = (seen.clone(), focus.clone());
                move || *seen.borrow_mut() = focus()
            };
            palette.show(
                Mode::Commands,
                vec![
                    Entry::new("Other", "", || {}),
                    Entry::new("Two", "", record),
                ],
                None,
            );
            palette.search.set_text("two");
            palette.search.emit_activate();
            assert!(!palette.card.is_visible());
            assert_eq!(
                *seen.borrow(),
                Some(shell_widget.clone()),
                "the command ran with the shell focused"
            );

            // Enter while loading runs the best match once the entries arrive.
            let ran = Rc::new(Cell::new(false));
            let token = palette.show_loading(Mode::Plugins, vec![], None, "Loading…");
            palette.search.set_text("three");
            palette.search.emit_activate();
            assert!(palette.card.is_visible() && !ran.get());
            palette.fill(
                token,
                vec![Entry::new("Three", "", {
                    let ran = ran.clone();
                    move || ran.set(true)
                })],
            );
            assert!(ran.get() && !palette.card.is_visible());
            assert_eq!(focus(), Some(shell_widget));
            assert_eq!(fallbacks.get(), 0, "the shell was available every time");
            window.close();
        });
    }

    #[test]
    fn exact_and_title_matches_precede_description_matches() {
        let entries = [
            Entry::new("Workshop", "Find in terminal", || {}),
            Entry::new("Terminal Find Next", "", || {}),
            Entry::new("Find in Terminal", "", || {}),
        ];
        let titles: Vec<_> = matching(&entries, "  FIND in terminal ")
            .into_iter()
            .map(|entry| entry.title)
            .collect();
        assert_eq!(
            titles,
            ["Find in Terminal", "Terminal Find Next", "Workshop"]
        );
        assert!(matching(&entries, "find unrelated").is_empty());
    }

    #[test]
    fn an_ordered_abbreviation_is_a_fallback_below_literal_matches() {
        let entries = [
            Entry::new("Open Directory Shell", "", || {}),
            Entry::new("Open File", "Example: odsh", || {}),
        ];
        let titles: Vec<_> = matching(&entries, "odsh")
            .into_iter()
            .map(|entry| entry.title)
            .collect();
        assert_eq!(titles, ["Open File", "Open Directory Shell"]);
        assert!(matching(&entries, "odhs").is_empty());
    }
}
