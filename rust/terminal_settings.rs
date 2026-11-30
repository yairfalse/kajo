use crate::terminal::Deck;
use gtk::{gdk, gio, glib, pango, prelude::*};
use kajo::{
    preferences::{rgb, Cursor, Preferences, Theme, FILE},
    Error,
};
use std::{cell::RefCell, path::PathBuf};
use vte::prelude::*;

pub fn apply(terminal: &vte::Terminal, preferences: &Preferences) {
    fn color(rgb: u32) -> gdk::RGBA {
        let channel = |shift| ((rgb >> shift) & 255u32) as f32 / 255.0;
        gdk::RGBA::new(channel(16), channel(8), channel(0), 1.0)
    }
    let dark_ansi = [
        0x1D1F21, 0xCC6666, 0xB5BD68, 0xF0C674, 0x81A2BE, 0xB294BB, 0x8ABEB7, 0xC5C8C6, 0x666666,
        0xD54E53, 0xB9CA4A, 0xE7C547, 0x7AA6DA, 0xC397D8, 0x70C0B1, 0xEAEAEA,
    ];
    let (mut foreground, mut background, mut highlight, mut ansi) = match preferences.theme {
        Theme::Kajo => (0xFFFFFF, 0x282C34, 0x4A5D78, dark_ansi),
        Theme::Dark => (0xF0F0F0, 0x171717, 0x3D5069, dark_ansi),
        Theme::Light => (
            0x171717,
            0xF2E8D5,
            0xD7C6A7,
            [
                0x171717, 0x9D231C, 0x3B5D19, 0x745000, 0x17469E, 0x81396F, 0x245E65, 0x514B41,
                0x514B41, 0xA92720, 0x426313, 0x7A5100, 0x24549A, 0x864275, 0x25616B, 0x61584A,
            ],
        ),
    };
    if let Some(overrides) = &preferences.colors {
        foreground = overrides
            .foreground
            .as_deref()
            .and_then(rgb)
            .unwrap_or(foreground);
        background = overrides
            .background
            .as_deref()
            .and_then(rgb)
            .unwrap_or(background);
        highlight = overrides
            .selection
            .as_deref()
            .and_then(rgb)
            .unwrap_or(highlight);
        if let Some(overrides) = &overrides.ansi {
            for (preset, custom) in ansi.iter_mut().zip(overrides) {
                if let Some(color) = rgb(custom) {
                    *preset = color;
                }
            }
        }
    }
    let (foreground, background) = (color(foreground), color(background));
    terminal.set_colors(
        Some(&foreground),
        Some(&background),
        &ansi.map(color).each_ref(),
    );
    terminal.set_color_cursor(Some(&foreground));
    terminal.set_color_cursor_foreground(Some(&background));
    terminal.set_color_highlight(Some(&color(highlight)));
    terminal.set_color_highlight_foreground(Some(&foreground));
    terminal.set_cursor_shape(match preferences.cursor {
        Cursor::System | Cursor::Block => vte::CursorShape::Block,
        Cursor::Bar => vte::CursorShape::Ibeam,
        Cursor::Underline => vte::CursorShape::Underline,
    });
    terminal.set_cursor_blink_mode(match preferences.cursor {
        Cursor::System => vte::CursorBlinkMode::System,
        _ => vte::CursorBlinkMode::Off,
    });
    let mut font = pango::FontDescription::new();
    font.set_family(
        preferences
            .font_family
            .as_deref()
            .unwrap_or("JetBrains Mono, monospace"),
    );
    font.set_size((preferences.font_size * f64::from(pango::SCALE)).round() as i32);
    terminal.set_font(Some(&font));
    terminal.set_cell_height_scale(preferences.line_spacing);
    terminal.set_scrollback_lines(preferences.scrollback_lines as _);
    terminal.set_font_scale(
        (terminal.font_scale() * preferences.font_size).clamp(8.0, 48.0) / preferences.font_size,
    );
}

fn setting(grid: &gtk::Grid, row: i32, text: &str, field: &impl IsA<gtk::Widget>) -> gtk::Label {
    let label = gtk::Label::with_mnemonic(text);
    label.set_xalign(0.0);
    label.set_mnemonic_widget(Some(field));
    field.set_hexpand(true);
    grid.attach(&label, 0, row, 1, 1);
    grid.attach(field, 1, row, 1, 1);
    label
}

fn font_chooser(family: &gtk::Entry) -> gtk::MenuButton {
    use glib::variant::ToVariant;

    let button = gtk::MenuButton::builder().label("Choose Font").build();
    let fonts = gio::Menu::new();
    let installed = gio::Menu::new();
    let mut families: Vec<_> = family
        .pango_context()
        .list_families()
        .into_iter()
        .filter(|face| face.is_monospace())
        .map(|face| face.name().to_string())
        .collect();
    families.sort_unstable_by_key(|name| name.to_lowercase());
    families.dedup();
    let add = |menu: &gio::Menu, label: &str, value: &str| {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("font.choose"), Some(&value.to_variant()));
        menu.append_item(&item);
    };
    add(&fonts, "Automatic", "");
    for name in &families {
        add(&installed, name, name);
    }
    if !families.is_empty() {
        fonts.append_section(None, &installed);
    }
    let actions = gio::SimpleActionGroup::new();
    let choose = gio::SimpleAction::new("choose", Some(glib::VariantTy::STRING));
    let family = family.downgrade();
    choose.connect_activate(move |_, name| {
        if let Some((family, name)) = family.upgrade().zip(name.and_then(glib::Variant::str)) {
            family.set_text(name);
        }
    });
    actions.add_action(&choose);
    button.insert_action_group("font", Some(&actions));
    button.set_menu_model(Some(&fonts));
    button
}

pub fn open(window: &gtk::ApplicationWindow, deck: Deck, data: PathBuf) {
    let dialog = gtk::Dialog::builder()
        .transient_for(window)
        .destroy_with_parent(true)
        .modal(true)
        .title("Terminal Settings")
        .default_width(450)
        .build();
    dialog.add_button("Open Preferences File", gtk::ResponseType::Other(1));
    dialog.add_button("Reload", gtk::ResponseType::Other(2));
    dialog.add_button("Reset to Defaults", gtk::ResponseType::Other(3));
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Save", gtk::ResponseType::Accept);
    let body = dialog.content_area();
    body.set_spacing(10);
    body.set_margin_top(14);
    body.set_margin_bottom(10);
    body.set_margin_start(16);
    body.set_margin_end(16);
    let grid = gtk::Grid::builder()
        .row_spacing(8)
        .column_spacing(14)
        .build();
    body.append(&grid);
    let family = gtk::Entry::builder()
        .placeholder_text("JetBrains Mono or system monospace")
        .build();
    let size = gtk::SpinButton::with_range(8.0, 48.0, 0.5);
    size.set_digits(2);
    let spacing = gtk::SpinButton::with_range(1.0, 1.5, 0.05);
    spacing.set_digits(2);
    let theme = gtk::DropDown::from_strings(&["Kajo", "Light", "Dark"]);
    let cursor = gtk::DropDown::from_strings(&["System", "Block", "Bar", "Underline"]);
    let scrollback = gtk::SpinButton::with_range(0.0, 100_000.0, 500.0);
    let shell = gtk::Entry::builder()
        .placeholder_text("Use system shell")
        .build();
    let font = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    family.set_hexpand(true);
    font.append(&family);
    font.append(&font_chooser(&family));
    setting(&grid, 0, "_Font family", &font).set_mnemonic_widget(Some(&family));
    setting(&grid, 1, "Si_ze (pt)", &size);
    setting(&grid, 2, "_Line spacing (×)", &spacing);
    setting(&grid, 3, "_Theme", &theme);
    setting(&grid, 4, "_Cursor", &cursor);
    setting(&grid, 5, "Sc_rollback (lines)", &scrollback);
    setting(&grid, 6, "_Shell executable", &shell);
    let custom = gtk::Label::new(Some(
        "Custom colors from the settings file override this preset.",
    ));
    custom.set_wrap(true);
    custom.set_xalign(0.0);
    body.append(&custom);
    let hint = gtk::Label::new(Some(
        "Appearance applies to open panes. The shell executable applies only to new terminals.",
    ));
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.add_css_class("dim-label");
    body.append(&hint);
    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.set_selectable(true);
    body.append(&status);
    glib::spawn_future_local(async move {
        let colors = RefCell::new(None);
        let show = |preferences: &Preferences| {
            family.set_text(preferences.font_family.as_deref().unwrap_or_default());
            size.set_value(preferences.font_size);
            spacing.set_value(preferences.line_spacing);
            theme.set_selected(match preferences.theme {
                Theme::Kajo => 0,
                Theme::Light => 1,
                Theme::Dark => 2,
            });
            cursor.set_selected(match preferences.cursor {
                Cursor::System => 0,
                Cursor::Block => 1,
                Cursor::Bar => 2,
                Cursor::Underline => 3,
            });
            colors.replace(preferences.colors.clone());
            custom.set_visible(preferences.colors.is_some());
            scrollback.set_value(f64::from(preferences.scrollback_lines));
            shell.set_text(preferences.shell.as_deref().unwrap_or_default());
        };
        show(&deck.preferences());
        loop {
            let response = dialog.run_future().await;
            let path = data.clone();
            let error = match response {
                gtk::ResponseType::Accept => {
                    let optional = |entry: &gtk::Entry| {
                        let value = entry.text();
                        (!value.trim().is_empty()).then(|| value.to_string())
                    };
                    size.update();
                    spacing.update();
                    scrollback.update();
                    let preferences = Preferences {
                        font_family: optional(&family),
                        font_size: size.value(),
                        line_spacing: spacing.value(),
                        theme: match theme.selected() {
                            1 => Theme::Light,
                            2 => Theme::Dark,
                            _ => Theme::Kajo,
                        },
                        cursor: match cursor.selected() {
                            1 => Cursor::Block,
                            2 => Cursor::Bar,
                            3 => Cursor::Underline,
                            _ => Cursor::System,
                        },
                        colors: colors.borrow().clone(),
                        scrollback_lines: scrollback.value_as_int() as u32,
                        shell: optional(&shell),
                    };
                    match gio::spawn_blocking(move || {
                        preferences.save(&path)?;
                        Ok::<_, Error>(preferences)
                    })
                    .await
                    {
                        Ok(Ok(preferences)) => {
                            deck.set_preferences(preferences);
                            break;
                        }
                        Ok(Err(error)) => error.to_string(),
                        Err(_) => "Could not save terminal settings.".into(),
                    }
                }
                gtk::ResponseType::Other(1) => {
                    let file = gio::File::for_path(path.join(FILE));
                    match gio::AppInfo::launch_default_for_uri(
                        &file.uri(),
                        gio::AppLaunchContext::NONE,
                    ) {
                        Ok(()) => "After editing the file, use Reload to apply it.".into(),
                        Err(error) => format!("Could not open preferences: {error}"),
                    }
                }
                gtk::ResponseType::Other(2) => {
                    match gio::spawn_blocking(move || Preferences::load(&path)).await {
                        Ok(Ok(preferences)) => {
                            show(&preferences);
                            deck.set_preferences(preferences);
                            "Reloaded terminal settings.".into()
                        }
                        Ok(Err(error)) => error.to_string(),
                        Err(_) => "Could not reload terminal settings.".into(),
                    }
                }
                gtk::ResponseType::Other(3) => {
                    show(&Preferences::default());
                    "Defaults ready. Choose Save to apply them.".into()
                }
                _ => break,
            };
            status.set_text(&error.replace('\0', "�"));
        }
        dialog.close();
        deck.focus();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choosing_an_installed_font_updates_only_the_settings_draft() {
        gtk::test_synced(|| {
            use glib::variant::ToVariant;

            let draft = gtk::Entry::new();
            let button = font_chooser(&draft);
            let installed = button
                .menu_model()
                .unwrap()
                .item_link(1, "section")
                .unwrap();
            let selected = installed.item_attribute_value(0, "target", None).unwrap();
            let name = selected.str().unwrap();
            assert!(draft
                .pango_context()
                .list_families()
                .iter()
                .any(|face| { face.name().as_str() == name && face.is_monospace() }));
            button
                .activate_action("font.choose", Some(&selected))
                .unwrap();
            assert_eq!(draft.text().as_str(), name);
            button
                .activate_action("font.choose", Some(&"".to_variant()))
                .unwrap();
            assert!(draft.text().is_empty());
        });
    }

    #[test]
    fn settings_change_cursor_spacing_and_scrollback_on_an_existing_terminal() {
        gtk::test_synced(|| {
            let terminal = vte::Terminal::new();
            apply(
                &terminal,
                &Preferences {
                    cursor: Cursor::Bar,
                    line_spacing: 1.25,
                    scrollback_lines: 2050,
                    ..Preferences::default()
                },
            );
            assert_eq!(terminal.cursor_shape(), vte::CursorShape::Ibeam);
            assert_eq!(terminal.cursor_blink_mode(), vte::CursorBlinkMode::Off);
            assert_eq!(terminal.cell_height_scale(), 1.25);
            assert_eq!(terminal.scrollback_lines(), 2050);

            apply(&terminal, &Preferences::default());
            assert_eq!(terminal.cursor_shape(), vte::CursorShape::Block);
            assert_eq!(terminal.cursor_blink_mode(), vte::CursorBlinkMode::System);
            assert_eq!(terminal.cell_height_scale(), 1.0);
        });
    }
}
