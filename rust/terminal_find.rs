use gtk::{gdk, glib, prelude::*};
use std::{cell::RefCell, rc::Rc};
use vte::prelude::*;

// VTE_REGEX_FLAGS_DEFAULT | PCRE2_MULTILINE | PCRE2_CASELESS.
const SEARCH_FLAGS: u32 = 0x4018_0408;
const QUERY_LIMIT: usize = 512;

fn install_pattern(terminal: &vte::Terminal, text: &str) -> Result<(), glib::Error> {
    let pattern = vte::Regex::for_search(&glib::Regex::escape_string(text), SEARCH_FLAGS)?;
    terminal.search_set_regex(Some(&pattern), 0);
    terminal.search_set_wrap_around(true);
    Ok(())
}

/// Searches a terminal that VTE does not draw: for a text, up or down, then
/// says what to show about it. No text ends the search.
/// False if that terminal cannot be searched.
pub type Search = dyn Fn(Option<(&str, bool)>, Box<dyn Fn(&str)>) -> bool;

pub struct FindBar {
    row: gtk::Box,
    entry: gtk::Entry,
    status: gtk::Label,
    terminal: RefCell<Option<gtk::Widget>>,
    /// Set while the terminal is not a VTE one.
    search: RefCell<Option<Box<Search>>>,
}

impl FindBar {
    pub fn install(overlay: &gtk::Overlay, notebook: &gtk::Notebook) -> Rc<Self> {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.add_css_class("kajo-find");
        row.set_halign(gtk::Align::End);
        row.set_valign(gtk::Align::Start);
        row.set_margin_top(9);
        row.set_margin_end(12);
        row.set_visible(false);
        let entry = gtk::Entry::builder()
            .placeholder_text("Find in Terminal")
            .width_chars(18)
            .max_length(512)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label("Find in Terminal")]);
        let status = gtk::Label::new(None);
        status.set_max_width_chars(22);
        status.set_wrap(true);
        row.append(&entry);
        row.append(&status);
        let bar = Rc::new(Self {
            row,
            entry,
            status,
            terminal: RefCell::new(None),
            search: RefCell::new(None),
        });
        for (label, icon, action) in [
            ("Previous Match", "go-up-symbolic", Some(false)),
            ("Next Match", "go-down-symbolic", Some(true)),
            ("Close Find", "window-close-symbolic", None),
        ] {
            let button = gtk::Button::from_icon_name(icon);
            button.add_css_class("flat");
            button.set_tooltip_text(Some(label));
            button.update_property(&[gtk::accessible::Property::Label(label)]);
            let handle = Rc::downgrade(&bar);
            button.connect_clicked(move |_| {
                if let Some(bar) = handle.upgrade() {
                    match action {
                        Some(forward) => bar.find(forward),
                        None => bar.close(true),
                    }
                }
            });
            bar.row.append(&button);
        }
        overlay.add_overlay(&bar.row);
        let handle = Rc::downgrade(&bar);
        notebook.connect_switch_page(move |_, _, _| {
            if let Some(bar) = handle.upgrade() {
                bar.close(false);
            }
        });
        // A pane can close under the bar. One that only moves within its tab is back by then.
        let handle = Rc::downgrade(&bar);
        let moved = move || {
            let handle = handle.clone();
            glib::idle_add_local_once(move || {
                if let Some(bar) = handle.upgrade() {
                    let gone = |terminal: &gtk::Widget| terminal.root().is_none();
                    if bar.terminal.borrow().as_ref().is_some_and(gone) {
                        bar.close(false);
                    }
                }
            });
        };
        notebook.connect_page_added(move |_, page, _| {
            for half in ["start-child", "end-child"] {
                let moved = moved.clone();
                page.connect_notify_local(Some(half), move |_, _| moved());
            }
        });
        let handle = Rc::downgrade(&bar);
        bar.entry.connect_changed(move |_| {
            if let Some(bar) = handle.upgrade() {
                bar.clear_match();
                bar.status.set_text("");
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let handle = Rc::downgrade(&bar);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(bar) = handle.upgrade() else {
                return glib::Propagation::Proceed;
            };
            match key {
                gdk::Key::Escape => bar.close(true),
                gdk::Key::Return | gdk::Key::KP_Enter
                    if bar.entry.has_focus() || bar.entry.focus_child().is_some() =>
                {
                    bar.find(!modifiers.contains(gdk::ModifierType::SHIFT_MASK))
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        bar.row.add_controller(keys);
        bar
    }

    pub fn open(&self, screen: &gtk::Widget, search: Option<Box<Search>>) {
        if search.is_none() && !screen.is::<vte::Terminal>() {
            return;
        }
        if self.terminal.borrow().as_ref() != Some(screen) {
            self.close(false);
            self.terminal.replace(Some(screen.clone()));
            self.search.replace(search);
        }
        self.row.set_visible(true);
        self.entry.grab_focus();
    }

    pub fn is_open(&self) -> bool {
        self.row.is_visible()
    }

    pub fn pane_focused(&self, terminal: &gtk::Widget) {
        if self
            .terminal
            .borrow()
            .as_ref()
            .is_some_and(|found| found != terminal)
        {
            self.close(false);
        }
    }

    pub fn find(&self, forward: bool) {
        let query = self.entry.text();
        if query.is_empty() {
            return;
        }
        if query.len() > QUERY_LIMIT {
            self.status.set_text("Use 512 UTF-8 bytes or fewer.");
            return;
        }
        if let Some(search) = self.search.borrow().as_ref() {
            let status = self.status.downgrade();
            let found = move |text: &str| {
                if let Some(status) = status.upgrade() {
                    status.set_text(text);
                }
            };
            if !search(Some((&query, !forward)), Box::new(found)) {
                self.status.set_text("This terminal cannot be searched.");
            }
            return;
        }
        let active = self.terminal.borrow();
        let Some(terminal) = active.and_downcast_ref::<vte::Terminal>() else {
            return;
        };
        if terminal.search_get_regex().is_none() && install_pattern(terminal, &query).is_err() {
            self.status.set_text("Could not search.");
            return;
        }
        let found = if forward {
            terminal.search_find_next()
        } else {
            terminal.search_find_previous()
        };
        self.status
            .set_text(if found { "Match" } else { "No matches" });
    }

    fn clear_match(&self) {
        if let Some(search) = self.search.borrow().as_ref() {
            search(None, Box::new(|_| ()));
        }
        let active = self.terminal.borrow();
        let Some(terminal) = active.and_downcast_ref::<vte::Terminal>() else {
            return;
        };
        if terminal.search_get_regex().is_some() {
            terminal.search_set_regex(None, 0);
            terminal.unselect_all();
        }
    }

    #[cfg(test)]
    pub(crate) fn probe_search(&self, query: &str) {
        self.entry.set_text(query);
        self.find(false);
    }

    fn close(&self, restore_focus: bool) {
        self.clear_match();
        self.search.take();
        let terminal = self.terminal.take();
        self.row.set_visible(false);
        self.entry.set_text("");
        self.status.set_text("");
        if let Some(terminal) = terminal.filter(|_| restore_focus) {
            crate::screen::focus_target(&terminal).grab_focus();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_search_is_literal_and_moves_both_ways() {
        gtk::test_synced(probe);
    }

    fn probe() {
        let terminal = vte::Terminal::new();
        let window = gtk::Window::builder().child(&terminal).build();
        window.present();
        terminal.feed(b"prefix [a+b] suffix\r\nother [a+b] marker\r\n");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let context = glib::MainContext::default();
        while !terminal
            .text_range_format(vte::Format::Text, 0, 0, 3, 50)
            .0
            .unwrap_or_default()
            .contains("suffix")
        {
            assert!(
                std::time::Instant::now() < deadline,
                "VTE did not load probe text"
            );
            context.iteration(false);
        }
        install_pattern(&terminal, "[A+B]").unwrap();
        assert!(terminal.search_find_next());
        assert_eq!(
            terminal.text_selected(vte::Format::Text).as_deref(),
            Some("[a+b]")
        );
        assert!(terminal.search_find_previous());
        install_pattern(&terminal, "a*b").unwrap();
        assert!(!terminal.search_find_next());
        window.close();
    }
}
