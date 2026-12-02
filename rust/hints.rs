//! The line under the shell: a status message or the one-line keyboard
//! hints, with keys from the registry.

use gtk::{glib, prelude::*};
use kajo::commands::{self, Platform, Registry};
use std::{
    cell::{Cell, RefCell},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    rc::Rc,
};

use crate::ui::safe;

/// Created in Kajo's data directory when the keyboard hints are dismissed.
pub(crate) const INTRO_MARKER: &str = "intro-dismissed";

/// Whether to show the one-line keyboard hints: only for a resolved data
/// directory, never for an isolated profile (KAJO_DATA_DIR, which tests
/// and probes use), and never again after "Got it".
pub(crate) fn intro_wanted(data: Option<&Path>, isolated: bool) -> bool {
    !isolated
        && data.is_some_and(|data| std::fs::symlink_metadata(data.join(INTRO_MARKER)).is_err())
}

/// Labels that show a command's current key, refreshed whenever the
/// registry changes. A hint whose command has no key is hidden.
#[derive(Clone, Default)]
pub(crate) struct KeyHints(Rc<RefCell<Vec<Hint>>>);

/// A command ID and the label that shows its first key.
pub(crate) type Hint = (&'static str, glib::WeakRef<gtk::Label>);

impl KeyHints {
    pub(crate) fn add(&self, id: &'static str, label: &gtk::Label) {
        self.0.borrow_mut().push((id, label.downgrade()));
    }

    pub(crate) fn show(&self, registry: &Registry) {
        for (id, label) in self.0.borrow().iter() {
            let Some(label) = label.upgrade() else {
                continue;
            };
            let key = registry
                .shortcuts(id)
                .first()
                .map(|chord| chord.label(Platform::Linux));
            if let Some(pair) = label.parent() {
                pair.set_visible(key.is_some());
            }
            label.set_text(key.as_deref().unwrap_or_default());
        }
    }
}

/// The palette's reserved key as the desktop shows it.
pub(crate) fn palette_label() -> String {
    commands::palette_chord(Platform::Linux).label(Platform::Linux)
}

/// The line under the shell: a status message, the keyboard hints, or
/// nothing. It keeps one height whatever it shows, so a message never
/// resizes the terminals. A message stays on one line, shortened in the
/// middle, with the whole text as its tooltip. "Got it" hides the hints
/// for good. The keys come from the registry through `hints`.
pub(crate) fn bottom_line(
    data: &Path,
    wanted: bool,
    status: &gtk::Label,
    hints: &KeyHints,
    focus: impl Fn() + 'static,
) -> gtk::Stack {
    let (intro, got_it) = intro_line(hints);
    status.set_xalign(0.0);
    status.set_wrap(false);
    status.set_single_line_mode(true);
    status.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    status.set_selectable(true);
    status.set_visible(true);
    let line = gtk::Stack::new();
    line.set_hhomogeneous(false);
    line.set_vhomogeneous(true);
    line.add_css_class("kajo-line");
    line.add_named(status, Some("status"));
    line.add_named(&intro, Some("hints"));
    line.add_named(
        &gtk::Box::new(gtk::Orientation::Horizontal, 0),
        Some("empty"),
    );
    let wanted = Rc::new(Cell::new(wanted));
    let update = {
        let (line, wanted) = (line.downgrade(), wanted.clone());
        move |status: &gtk::Label| {
            let text = status.label();
            status.set_tooltip_text((!text.is_empty()).then_some(text.as_str()));
            let page = if !text.is_empty() {
                "status"
            } else if wanted.get() {
                "hints"
            } else {
                "empty"
            };
            if let Some(line) = line.upgrade() {
                line.set_visible_child_name(page);
            }
        }
    };
    update(status);
    status.connect_label_notify(update.clone());
    got_it.connect_clicked({
        let (data, status) = (data.to_owned(), status.downgrade());
        move |_| {
            wanted.set(false);
            let remembered = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(data.join(INTRO_MARKER));
            if let Some(status) = status.upgrade() {
                if let Err(error) = remembered {
                    status.set_text(&safe(&format!(
                        "The hints are hidden for now; Kajo could not remember that: {error}"
                    )));
                }
                update(&status);
            }
            focus();
        }
    });
    line
}

/// The keyboard hints and their "Got it" button.
fn intro_line(hints: &KeyHints) -> (gtk::Box, gtk::Button) {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    line.add_css_class("kajo-intro");
    line.update_property(&[gtk::accessible::Property::Label("Keyboard hints")]);
    for (id, label) in [
        (None, "commands"),
        (Some("builtin.new-shell"), "new tab"),
        (Some("builtin.split-terminal"), "split"),
        (Some("builtin.find-in-terminal"), "find"),
    ] {
        let pair = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let key = gtk::Label::new(None);
        match id {
            None => key.set_text(&palette_label()),
            Some(id) => hints.add(id, &key),
        }
        key.add_css_class("kajo-key");
        pair.append(&key);
        pair.append(&gtk::Label::new(Some(label)));
        line.append(&pair);
    }
    let settings = gtk::Label::new(Some("settings in the palette"));
    settings.set_hexpand(true);
    settings.set_xalign(0.0);
    line.append(&settings);
    let got_it = gtk::Button::with_label("Got it");
    got_it.set_focus_on_click(false);
    got_it.set_tooltip_text(Some(
        "Hide these hints. The command palette lists everything.",
    ));
    line.append(&got_it);
    (line, got_it)
}
