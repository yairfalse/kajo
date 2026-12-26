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

/// Grow or shrink the text from the saved `size`, or return to it.
pub fn zoom(screen: &gtk::Widget, size: f64, step: Option<i32>) {
    if let Some(terminal) = vte(screen) {
        let scale = step.map_or(1.0, |step| {
            (terminal.font_scale() * size + f64::from(step)).clamp(8.0, 48.0) / size
        });
        terminal.set_font_scale(scale);
    }
}

/// The widget that takes typing: the pane, or one it holds.
pub fn focus_target(screen: &gtk::Widget) -> gtk::Widget {
    let inner = std::iter::successors(screen.first_child(), |child| child.next_sibling())
        .find(|child| child.is_focusable());
    match inner {
        Some(inner) if !screen.is_focusable() => inner,
        _ => screen.clone(),
    }
}
