//! The window chrome around the terminals, drawn from the shared palette.
//!
//! `kajo::theme` resolves the terminal colours and derives the frame from
//! them; this module turns that frame into one display-wide stylesheet, so
//! the header, tabs, status line and instruments always match the terminal
//! field. Window controls and dialogs stay native; only GTK's dark-theme
//! preference follows the theme so they match its lightness.

use gtk::gdk;
use kajo::{
    preferences::Preferences,
    theme::{mix, Chrome, Palette},
};

fn hex(color: u32) -> String {
    format!("#{:06x}", color & 0xFF_FFFF)
}

/// The stylesheet for one resolved chrome. Every colour comes from `chrome`.
pub fn css(chrome: &Chrome) -> String {
    let ground = hex(chrome.ground);
    let raised = hex(chrome.raised);
    let rule = hex(chrome.rule);
    let text = hex(chrome.text);
    let detail = hex(chrome.detail);
    let focus = hex(chrome.focus);
    let attention = hex(chrome.attention);
    let (good, warn, accent) = (hex(chrome.good), hex(chrome.warn), hex(chrome.accent));
    // A selected palette row sits between the rail and the ground.
    let selected = hex(mix(chrome.raised, chrome.ground, 0.55));
    format!(
        "
window.kajo-window {{ background-color: {ground}; color: {text}; }}
window.kajo-instrument {{ background-color: {raised}; color: {text}; }}
.kajo-instrument list, .kajo-instrument textview, .kajo-instrument textview > text,
.kajo-instrument treeview {{ background-color: {raised}; color: {text}; }}
.kajo-instrument .dim-label {{ color: {detail}; opacity: 1; }}

headerbar.kajo-header {{
    background: {ground}; color: {text};
    border: none; box-shadow: none; min-height: 38px;
}}
headerbar.kajo-header.kajo-ruled {{ box-shadow: inset 0 -1px {rule}; }}
headerbar.kajo-header .kajo-heading {{ color: {text}; font-weight: 500; }}
button.kajo-action {{
    background: none; border: none; border-radius: 0; box-shadow: none;
    color: {detail}; min-height: 30px; padding: 0 8px; margin: 0 2px;
}}
button.kajo-action:hover {{ background: {raised}; color: {text}; }}
button.kajo-action.kajo-active {{ color: {text}; box-shadow: inset 0 -2px {focus}; }}
.kajo-keycap {{
    font-family: monospace; font-size: 0.85em; color: {detail};
    border: 1px solid {rule}; border-radius: 0; padding: 0 4px;
}}

notebook.kajo-tabs {{ background: {ground}; }}
notebook.kajo-tabs > header {{
    background: {ground}; border: none; padding: 0;
    box-shadow: inset 0 -1px {rule};
}}
notebook.kajo-tabs > header > tabs {{ margin: 0; }}
notebook.kajo-tabs > header tab {{
    background: none; border: none; border-radius: 0; box-shadow: none;
    color: {detail}; min-height: 30px; padding: 2px 10px 2px 12px; outline-color: {rule};
}}
notebook.kajo-tabs > header tab:hover {{ background: {raised}; color: {text}; }}
notebook.kajo-tabs > header tab:checked,
notebook.kajo-tabs > header tab:checked:hover {{
    background: none; color: {text}; box-shadow: inset 0 -2px {focus};
}}
notebook.kajo-tabs > header button {{
    background: none; border: none; box-shadow: none; border-radius: 0;
    color: {detail}; min-width: 18px; min-height: 18px; padding: 0;
}}
notebook.kajo-tabs > header button:hover {{ background: {rule}; color: {text}; }}
notebook.kajo-tabs > stack {{ background: {ground}; }}
.kajo-attention {{ background: {attention}; min-width: 6px; min-height: 6px; }}
.kajo-partial {{ color: {attention}; }}
.kajo-pane-focus {{ background: {focus}; min-height: 2px; }}
.kajo-window paned > separator {{ background: {rule}; background-image: none; }}

.kajo-window .kajo-screen {{ padding: 4px 8px; }}
.kajo-window .kajo-line {{ background: {ground}; border-top: 1px solid {rule}; }}
.kajo-window .kajo-status {{ color: {detail}; padding: 4px 12px; }}
.kajo-window .kajo-instrument {{ background: {raised}; color: {text}; padding: 12px; }}
.kajo-window .kajo-find {{
    background: {raised}; color: {text};
    border: 1px solid {rule}; border-radius: 0; padding: 4px;
}}
.kajo-window .kajo-find entry {{ background: {ground}; color: {text}; }}
.kajo-window .kajo-find button {{ background: none; color: {detail}; }}

.kajo-scrim {{ background: rgba(0, 0, 0, 0.16); }}
.kajo-palette {{
    background: {raised}; color: {text};
    border: 1px solid {rule}; box-shadow: 0 8px 18px rgba(0, 0, 0, 0.28);
}}
.kajo-palette .kajo-cursor {{ background: {focus}; min-width: 8px; min-height: 18px; }}
.kajo-palette entry {{
    background: none; border: none; box-shadow: none; outline: none;
    color: {text}; font-size: 15px; min-height: 44px; padding: 0;
}}
.kajo-palette list {{ background: none; color: {text}; }}
.kajo-palette row {{ background: none; padding: 6px 14px 6px 12px; box-shadow: none; }}
.kajo-palette row:selected {{ background: {selected}; box-shadow: inset 2px 0 {focus}; color: {text}; }}
.kajo-palette .kajo-detail, .kajo-palette .kajo-footer {{ color: {detail}; }}
.kajo-palette .kajo-detail {{ font-size: 0.9em; }}
.kajo-palette .kajo-footer {{ font-family: monospace; font-size: 0.85em; }}
.kajo-palette separator {{ background: {rule}; min-height: 1px; }}
.kajo-palette button {{ background: none; border: none; box-shadow: none; color: {detail}; }}
.kajo-palette button:hover {{ color: {text}; }}

.kajo-intro {{ color: {detail}; padding: 0 12px; }}
.kajo-intro .kajo-key {{ font-family: monospace; color: {text}; }}
.kajo-intro button {{ background: none; border: none; box-shadow: none; color: {text}; min-height: 22px; }}

/* Theme row padding would separate the graph segments at every commit. */
.kajo-plugin-row {{ padding: 0; }}
/* Marks: a plugin row's words in their tone's role colour. */
.kajo-mark {{ font-family: monospace; font-size: 0.85em; }}
.kajo-tone-plain {{ color: {text}; }}
.kajo-tone-quiet {{ color: {detail}; }}
.kajo-tone-good {{ color: {good}; }}
.kajo-tone-warn {{ color: {warn}; }}
.kajo-tone-bad {{ color: {attention}; }}
.kajo-tone-accent {{ color: {accent}; }}
"
    )
}

thread_local! {
    /// The lane colours of the chrome applied last, for widgets that draw.
    static LANES: std::cell::Cell<Option<[u32; 6]>> = const { std::cell::Cell::new(None) };
}

/// The graph lane colours of the theme applied last (the default theme's
/// before any), by tone.
pub fn lanes() -> [u32; 6] {
    LANES
        .with(|lanes| lanes.get())
        .unwrap_or_else(|| Palette::resolve(&Preferences::default()).chrome.lanes)
}

/// The display's chrome stylesheet. Apply it again whenever the terminal
/// preferences change, including while Terminal Settings previews them.
pub struct Look {
    provider: gtk::CssProvider,
    display: gdk::Display,
}

impl Look {
    pub fn install(display: &gdk::Display) -> Self {
        let provider = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        Self {
            provider,
            display: display.clone(),
        }
    }

    #[allow(deprecated)]
    pub fn apply(&self, preferences: &Preferences) {
        let chrome = Palette::resolve(preferences).chrome;
        // Native widgets (dialogs, menus, entries) follow the theme's lightness.
        gtk::Settings::for_display(&self.display)
            .set_gtk_application_prefer_dark_theme(chrome.dark);
        self.provider.load_from_data(&css(&chrome));
        LANES.with(|lanes| lanes.set(Some(chrome.lanes)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::prelude::*;
    use kajo::preferences::Theme;
    use std::{cell::RefCell, rc::Rc};

    fn rgba(color: u32) -> gdk::RGBA {
        let channel = |shift: u32| ((color >> shift) & 255) as f32 / 255.0;
        gdk::RGBA::new(channel(16), channel(8), channel(0), 1.0)
    }

    fn same(a: &gdk::RGBA, b: &gdk::RGBA) -> bool {
        [
            (a.red(), b.red()),
            (a.green(), b.green()),
            (a.blue(), b.blue()),
        ]
        .iter()
        .all(|(x, y)| (x - y).abs() < 1.0 / 255.0)
    }

    #[test]
    fn ink_and_paper_chrome_parse_cleanly_and_recolour_a_live_window() {
        gtk::test_synced(|| {
            let window = gtk::Window::new();
            window.add_css_class("kajo-window");
            let status = gtk::Label::new(Some("Status"));
            status.add_css_class("kajo-status");
            let good = gtk::Label::new(Some("proven"));
            good.add_css_class("kajo-tone-good");
            let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
            column.append(&status);
            column.append(&good);
            window.set_child(Some(&column));
            window.present();
            let look = Look::install(&WidgetExt::display(&window));
            let errors = Rc::new(RefCell::new(Vec::new()));
            look.provider.connect_parsing_error({
                let errors = errors.clone();
                move |_, section, error| {
                    errors
                        .borrow_mut()
                        .push(format!("{}: {error}", section.to_str()))
                }
            });
            let settings = gtk::Settings::for_display(&WidgetExt::display(&window));
            let mut seen = Vec::new();
            for theme in [Theme::Kajo, Theme::Light] {
                let preferences = Preferences {
                    theme,
                    ..Preferences::default()
                };
                let chrome = Palette::resolve(&preferences).chrome;
                look.apply(&preferences);
                assert!(
                    errors.borrow().is_empty(),
                    "{theme:?}: {:?}",
                    errors.borrow()
                );
                let sheet = css(&chrome);
                assert!(sheet.contains(&hex(chrome.ground)), "{theme:?} ground");
                assert!(sheet.contains(&hex(chrome.focus)), "{theme:?} focus");
                assert_eq!(settings.is_gtk_application_prefer_dark_theme(), chrome.dark);
                // The status line takes the derived detail colour, not a constant.
                #[allow(deprecated)]
                let drawn = status.style_context().color();
                assert!(
                    same(&drawn, &rgba(chrome.detail)),
                    "{theme:?}: status drawn in {drawn:?}"
                );
                // A mark takes its tone's colour, and graph lanes the theme's.
                #[allow(deprecated)]
                let marked = good.style_context().color();
                assert!(
                    same(&marked, &rgba(chrome.good)),
                    "{theme:?}: good drawn in {marked:?}"
                );
                assert_eq!(lanes(), chrome.lanes, "{theme:?} lanes");
                seen.push((chrome.ground, chrome.dark, sheet));
            }
            let (ink, paper) = (&seen[0], &seen[1]);
            assert_eq!(ink.0, 0x191816, "Kajo Ink ground");
            assert_eq!(paper.0, kajo::theme::PAPER, "Kajo Paper ground");
            assert!(ink.1 && !paper.1, "Ink is dark and Paper is light");
            assert_ne!(ink.2, paper.2);
            window.close();
        });
    }
}
