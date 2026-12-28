//! What the deck asks of a pane's widget. Panes are plain widgets elsewhere,
//! so this is the one place that knows which engine draws them.

use crate::terminal_settings;
use gtk::{glib, prelude::*};
use kajo::preferences::Preferences;
use vte::prelude::*;

fn vte(screen: &gtk::Widget) -> Option<&vte::Terminal> {
    screen.downcast_ref()
}

pub fn selected_text(screen: &gtk::Widget) -> Option<glib::GString> {
    vte(screen)?.text_selected(vte::Format::Text)
}

pub fn apply(screen: &gtk::Widget, preferences: &Preferences) {
    if let Some(terminal) = vte(screen) {
        terminal_settings::apply(terminal, preferences);
    }
}

/// The next zoom: `step` points up or down from the saved `size`, or back to it.
pub fn zoomed(scale: f64, size: f64, step: Option<i32>) -> f64 {
    step.map_or(1.0, |step| {
        (scale * size + f64::from(step)).clamp(8.0, 48.0) / size
    })
}

pub fn zoom(screen: &gtk::Widget, size: f64, step: Option<i32>) {
    if let Some(terminal) = vte(screen) {
        terminal.set_font_scale(zoomed(terminal.font_scale(), size, step));
    }
}

#[cfg(feature = "ghostty-pane")]
pub fn dress(pane: &kajo_gtk_pane::Pane, preferences: &Preferences, scale: f64) {
    let font = terminal_settings::font(preferences, scale);
    pane.set_font(&font, preferences.line_spacing);
    pane.set_look(terminal_settings::look(preferences));
}

/// The widget that takes typing: the pane, or one it holds.
pub fn focus_target(screen: &gtk::Widget) -> gtk::Widget {
    fn inner(screen: &gtk::Widget) -> Option<gtk::Widget> {
        if screen.is_focusable() {
            return Some(screen.clone());
        }
        std::iter::successors(screen.first_child(), |child| child.next_sibling())
            .find_map(|child| inner(&child))
    }
    inner(screen).unwrap_or_else(|| screen.clone())
}
