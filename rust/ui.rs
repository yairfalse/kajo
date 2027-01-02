//! Small GTK helpers the desktop shares: safe text, window styling, the
//! active-pane focus bar, title bar instruments and folder choosers.

use crate::chrome;
use crate::terminal::Deck;
use gtk::{glib, prelude::*};
use kajo::preferences::Preferences;
use std::{cell::Cell, path::PathBuf, rc::Rc};

pub(crate) fn safe(text: &str) -> String {
    text.replace('\0', "�")
}

/// Install the theme-derived chrome for this window's display.
pub(crate) fn style_window(
    window: &gtk::ApplicationWindow,
    preferences: &Preferences,
) -> Rc<chrome::Look> {
    let look = chrome::Look::install(&gtk::prelude::WidgetExt::display(window));
    look.apply(preferences);
    window.add_css_class("kajo-window");
    Rc::new(look)
}

/// When the last tab closes, a button that opens one takes its place, and the keyboard
/// unless that was outside the terminals.
pub(crate) fn offer_new_shell(surface: &gtk::Overlay, tabs: &gtk::Notebook) {
    let button = gtk::Button::with_label("New Shell");
    button.add_css_class("kajo-action");
    button.set_halign(gtk::Align::Center);
    button.set_valign(gtk::Align::Center);
    button.set_action_name(Some("win.builtin.new-shell"));
    button.set_visible(false);
    surface.add_overlay(&button);
    tabs.connect_page_added({
        let button = button.downgrade();
        move |_, _, _| {
            if let Some(button) = button.upgrade() {
                button.set_visible(false);
            }
        }
    });
    let (surface, button) = (surface.downgrade(), button.downgrade());
    tabs.connect_page_removed(move |tabs, _, _| {
        let (Some(surface), Some(button)) = (surface.upgrade(), button.upgrade()) else {
            return;
        };
        if tabs.n_pages() > 0 {
            return;
        }
        button.set_visible(true);
        let focus = tabs
            .root()
            .and_downcast::<gtk::Window>()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
        // A VTE terminal that just left the window can still be its focus.
        if focus.is_none_or(|focus| focus.root().is_none() || focus.is_ancestor(&surface)) {
            button.grab_focus();
        }
    });
}

/// When a tab is split, a 2px focus bar marks the active pane. The bar is
/// an overlay, so it never changes a terminal's grid.
pub(crate) fn mark_active_pane(surface: &gtk::Overlay, deck: &Deck) -> Rc<dyn Fn()> {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bar.add_css_class("kajo-pane-focus");
    bar.set_can_target(false);
    bar.set_visible(false);
    surface.add_overlay(&bar);
    let split_active = {
        let deck = deck.clone();
        move || {
            let terminal = deck.active()?;
            let page = terminal.parent().and_downcast::<gtk::Paned>()?;
            (page.start_child().is_some() && page.end_child().is_some()).then_some(terminal)
        }
    };
    surface.connect_get_child_position({
        let (bar, split_active) = (bar.downgrade(), split_active.clone());
        move |overlay, child| {
            if bar
                .upgrade()
                .as_ref()
                .map(|bar| bar.upcast_ref::<gtk::Widget>())
                != Some(child)
            {
                return None;
            }
            let bounds = split_active()?.compute_bounds(overlay)?;
            Some(gtk::gdk::Rectangle::new(
                bounds.x().round() as i32,
                bounds.y().round() as i32,
                bounds.width().round() as i32,
                2,
            ))
        }
    });
    let refresh: Rc<dyn Fn()> = Rc::new({
        let (bar, overlay) = (bar.downgrade(), surface.downgrade());
        move || {
            if let (Some(bar), Some(overlay)) = (bar.upgrade(), overlay.upgrade()) {
                bar.set_visible(split_active().is_some());
                overlay.queue_allocate();
            }
        }
    });
    deck.widget.connect_page_added({
        let refresh = refresh.clone();
        move |_, page, _| {
            if let Some(page) = page.downcast_ref::<gtk::Paned>() {
                for property in ["end-child", "position", "orientation"] {
                    let refresh = refresh.clone();
                    page.connect_notify_local(Some(property), move |_, _| refresh());
                }
            }
        }
    });
    for signal in ["page-removed", "switch-page"] {
        let refresh = refresh.clone();
        deck.widget.connect_local(signal, true, move |_| {
            let refresh = refresh.clone();
            glib::idle_add_local_once(move || refresh());
            None
        });
    }
    refresh
}

/// A title bar action that shows the focus bar while its instrument is open.
#[derive(Clone)]
pub(crate) struct Instrument {
    button: glib::WeakRef<gtk::Button>,
    open: Rc<Cell<u32>>,
}

impl Instrument {
    pub(crate) fn new(button: &gtk::Button) -> Self {
        Self {
            button: button.downgrade(),
            open: Rc::default(),
        }
    }

    pub(crate) fn track(&self, window: &gtk::Window) {
        self.open.set(self.open.get() + 1);
        self.show();
        let instrument = self.clone();
        window.connect_destroy(move |_| {
            instrument.open.set(instrument.open.get().saturating_sub(1));
            instrument.show();
        });
    }

    pub(crate) fn show(&self) {
        if let Some(button) = self.button.upgrade() {
            if self.open.get() > 0 {
                button.add_css_class("kajo-active");
            } else {
                button.remove_css_class("kajo-active");
            }
        }
    }
}

pub(crate) fn button(label: &str, row: &gtk::Box) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    row.append(&button);
    button
}

#[allow(deprecated)]
pub(crate) async fn choose_path(window: &impl IsA<gtk::Window>, folder: bool) -> Option<PathBuf> {
    let (title, action) = if folder {
        (
            "Choose a Local Folder",
            gtk::FileChooserAction::SelectFolder,
        )
    } else {
        ("Preview a File", gtk::FileChooserAction::Open)
    };
    let dialog = gtk::FileChooserNative::new(
        Some(title),
        Some(window),
        action,
        Some("Open"),
        Some("Cancel"),
    );
    let result = if dialog.run_future().await == gtk::ResponseType::Accept {
        dialog.file().and_then(|file| file.path())
    } else {
        None
    };
    dialog.destroy();
    result
}
