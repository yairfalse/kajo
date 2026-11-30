use crate::plugin_setup::Mode;
use gtk::{gdk, glib, prelude::*};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone)]
pub struct Entry {
    pub title: String,
    detail: String,
    pub id: String,
    pub shortcut: Option<String>,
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
            action: Rc::new(action),
        }
    }

    pub fn plugin(mut self, provider: &str, command: &str) -> Self {
        self.id = format!("{provider}.{command}");
        self
    }
}

fn populate(list: &gtk::ListBox, entries: &[Entry], query: &str) -> Vec<Entry> {
    while let Some(row) = list.row_at_index(0) {
        list.remove(&row);
    }
    let shown = matching(entries, query);
    for entry in &shown {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
        content.set_margin_start(8);
        content.set_margin_top(4);
        content.set_margin_bottom(4);
        let title = gtk::Label::new(Some(&entry.title));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        content.append(&title);
        let detail = gtk::Label::new(Some(&entry.detail));
        detail.set_xalign(0.0);
        detail.set_ellipsize(gtk::pango::EllipsizeMode::End);
        detail.add_css_class("dim-label");
        content.append(&detail);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.set_hexpand(true);
        line.append(&content);
        if let Some(shortcut) = &entry.shortcut {
            line.append(&gtk::Label::new(Some(shortcut)));
        }
        list.append(&line);
    }
    list.select_row(list.row_at_index(0).as_ref());
    shown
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

pub fn open(
    window: &gtk::ApplicationWindow,
    entries: Vec<Entry>,
    plugins_only: bool,
    set_shortcut: impl Fn(Entry) + 'static,
    setup: impl Fn(Mode) + 'static,
    cancelled: impl FnOnce() + 'static,
) {
    let dialog = gtk::Dialog::builder()
        .transient_for(window)
        .modal(true)
        .title(if plugins_only {
            "Kajo Plugins"
        } else {
            "Kajo Commands"
        })
        .default_width(500)
        .default_height(410)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    let shortcut = dialog.add_button("Set Shortcut", gtk::ResponseType::Other(1));
    dialog.add_button("Run", gtk::ResponseType::Accept);
    dialog.set_response_sensitive(gtk::ResponseType::Accept, !entries.is_empty());
    shortcut.set_sensitive(!entries.is_empty());
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_start(10);
    content.set_margin_end(10);
    content.set_margin_top(10);
    if plugins_only {
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        for (index, mode) in Mode::ALL.into_iter().enumerate() {
            let button = gtk::Button::with_label(mode.label());
            button.connect_clicked({
                let dialog = dialog.downgrade();
                move |_| {
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.response(gtk::ResponseType::Other(2 + index as u16));
                    }
                }
            });
            actions.append(&button);
        }
        content.append(&actions);
    }
    let search = gtk::Entry::builder()
        .placeholder_text(if plugins_only {
            "Search plugin commands"
        } else {
            "Search commands"
        })
        .build();
    search.update_property(&[gtk::accessible::Property::Label("Search commands")]);
    content.append(&search);
    let list = gtk::ListBox::new();
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .vexpand(true)
        .build();
    content.append(&scroll);
    let empty = gtk::Label::new(Some(if plugins_only && entries.is_empty() {
        "No plugin commands available. Add a command or import a manifest above."
    } else {
        "No matching commands."
    }));
    empty.set_wrap(true);
    empty.set_visible(entries.is_empty());
    content.append(&empty);
    let shown = Rc::new(RefCell::new(populate(&list, &entries, "")));
    search.connect_changed({
        let (list, shown) = (list.clone(), shown.clone());
        let (dialog, scroll) = (dialog.downgrade(), scroll.clone());
        move |search| {
            *shown.borrow_mut() = populate(&list, &entries, &search.text());
            empty.set_visible(shown.borrow().is_empty());
            if let Some(dialog) = dialog.upgrade() {
                dialog
                    .set_response_sensitive(gtk::ResponseType::Accept, !shown.borrow().is_empty());
                shortcut.set_sensitive(!shown.borrow().is_empty());
            }
            scroll.vadjustment().set_value(0.0);
        }
    });
    list.connect_row_activated({
        let dialog = dialog.downgrade();
        move |list, row| {
            list.select_row(Some(row));
            if let Some(dialog) = dialog.upgrade() {
                dialog.response(gtk::ResponseType::Accept);
            }
        }
    });
    search.connect_activate({
        let (list, dialog) = (list.clone(), dialog.downgrade());
        move |_| {
            if let Some(dialog) = dialog.upgrade().filter(|_| list.selected_row().is_some()) {
                dialog.response(gtk::ResponseType::Accept);
            }
        }
    });
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let (dialog, list, search) = (dialog.downgrade(), list.clone(), search.downgrade());
        move |_, key, _, mods| {
            let direction = match key {
                gdk::Key::Up => -1,
                gdk::Key::Down => 1,
                gdk::Key::Escape => {
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.response(gtk::ResponseType::Cancel);
                    }
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            };
            if !dialog
                .upgrade()
                .and_then(|dialog| GtkWindowExt::focus(&dialog))
                .zip(search.upgrade())
                .is_some_and(|(focused, search)| focused == search || focused.is_ancestor(&search))
                || mods.intersects(gtk::accelerator_get_default_mod_mask())
            {
                return glib::Propagation::Proceed;
            }
            let index = list.selected_row().map_or(0, |row| row.index());
            if let Some(row) = list.row_at_index(index + direction) {
                list.select_row(Some(&row));
                let allocation = row.allocation();
                scroll.vadjustment().clamp_page(
                    f64::from(allocation.y()),
                    f64::from(allocation.y() + allocation.height()),
                );
            }
            glib::Propagation::Stop
        }
    });
    dialog.add_controller(keys);
    gtk::prelude::GtkWindowExt::set_focus(&dialog, Some(&search));
    glib::spawn_future_local(async move {
        let result = dialog.run_future().await;
        let binding = list
            .selected_row()
            .and_then(|row| shown.borrow().get(row.index() as usize).cloned());
        dialog.close();
        if let Some(mode) = Mode::ALL.into_iter().enumerate().find_map(|(i, mode)| {
            (result == gtk::ResponseType::Other(2 + i as u16)).then_some(mode)
        }) {
            setup(mode);
        } else {
            match (result, binding) {
                (gtk::ResponseType::Other(1), Some(entry)) => set_shortcut(entry),
                (gtk::ResponseType::Accept, Some(entry)) => (entry.action)(),
                _ => cancelled(),
            }
        }
    });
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
