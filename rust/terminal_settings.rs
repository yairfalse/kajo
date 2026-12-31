use crate::{screen, terminal::Deck};
use gtk::{gdk, gio, glib, pango, prelude::*};
use kajo::{
    preferences::{Cursor, Preferences, Theme, FILE},
    theme::Palette,
    Error,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};
use vte::prelude::*;

/// The saved font, `scale` times its saved size.
pub fn font(preferences: &Preferences, scale: f64) -> pango::FontDescription {
    let mut font = pango::FontDescription::new();
    font.set_family(
        preferences
            .font_family
            .as_deref()
            .unwrap_or("JetBrains Mono, monospace"),
    );
    font.set_size((preferences.font_size * scale * f64::from(pango::SCALE)).round() as i32);
    font
}

#[cfg(feature = "ghostty-pane")]
pub fn look(preferences: &Preferences) -> kajo_gtk_pane::Look {
    use kajo_gtk_pane::{Look, Shape};
    let rgb = |color: u32| {
        let [_, r, g, b] = color.to_be_bytes();
        [r, g, b]
    };
    let palette = Palette::resolve(preferences);
    Look {
        ground: rgb(palette.background),
        text: rgb(palette.foreground),
        cursor: rgb(palette.cursor),
        cursor_text: rgb(palette.cursor_text),
        selected: rgb(palette.selection),
        ansi: palette.ansi.map(rgb),
        shape: match preferences.cursor {
            Cursor::System | Cursor::Block => Shape::Block,
            Cursor::Bar => Shape::Bar,
            Cursor::Underline => Shape::Underline,
        },
    }
}

pub fn apply(terminal: &vte::Terminal, preferences: &Preferences) {
    fn color(rgb: u32) -> gdk::RGBA {
        let channel = |shift| ((rgb >> shift) & 255u32) as f32 / 255.0;
        gdk::RGBA::new(channel(16), channel(8), channel(0), 1.0)
    }
    let palette = Palette::resolve(preferences);
    let (foreground, background) = (color(palette.foreground), color(palette.background));
    terminal.set_colors(
        Some(&foreground),
        Some(&background),
        &palette.ansi.map(color).each_ref(),
    );
    terminal.set_color_cursor(Some(&color(palette.cursor)));
    terminal.set_color_cursor_foreground(Some(&color(palette.cursor_text)));
    terminal.set_color_highlight(Some(&color(palette.selection)));
    terminal.set_color_highlight_foreground(Some(&foreground));
    terminal.set_cursor_shape(match preferences.cursor {
        Cursor::System | Cursor::Block => vte::CursorShape::Block,
        Cursor::Bar => vte::CursorShape::Ibeam,
        Cursor::Underline => vte::CursorShape::Underline,
    });
    // The preference picks a shape; the desktop decides whether it blinks.
    terminal.set_cursor_blink_mode(vte::CursorBlinkMode::System);
    terminal.set_font(Some(&font(preferences, 1.0)));
    terminal.set_cell_height_scale(preferences.line_spacing);
    terminal.set_scrollback_lines(preferences.scrollback_lines as _);
    terminal.set_font_scale(screen::zoomed(
        terminal.font_scale(),
        preferences.font_size,
        Some(0),
    ));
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

/// The settings form. Appearance fields preview on open panes as they change.
#[derive(Clone)]
struct Form {
    family: gtk::Entry,
    size: gtk::SpinButton,
    spacing: gtk::SpinButton,
    theme: gtk::DropDown,
    cursor: gtk::DropDown,
    scrollback: gtk::SpinButton,
    shell: gtk::Entry,
    unset: gtk::Entry,
    custom: gtk::Label,
    colors: Rc<RefCell<Option<kajo::preferences::Colors>>>,
}

impl Form {
    fn show(&self, preferences: &Preferences) {
        self.family
            .set_text(preferences.font_family.as_deref().unwrap_or_default());
        self.size.set_value(preferences.font_size);
        self.spacing.set_value(preferences.line_spacing);
        self.theme.set_selected(match preferences.theme {
            Theme::Kajo => 0,
            Theme::Light => 1,
            Theme::Dark => 2,
        });
        self.cursor.set_selected(match preferences.cursor {
            Cursor::System => 0,
            Cursor::Block => 1,
            Cursor::Bar => 2,
            Cursor::Underline => 3,
        });
        self.colors.replace(preferences.colors.clone());
        self.custom.set_visible(preferences.colors.is_some());
        self.scrollback
            .set_value(f64::from(preferences.scrollback_lines));
        self.shell
            .set_text(preferences.shell.as_deref().unwrap_or_default());
        self.unset.set_text(&preferences.lasting_unset.join(" "));
    }

    fn draft(&self) -> Preferences {
        let optional = |entry: &gtk::Entry| {
            let value = entry.text();
            (!value.trim().is_empty()).then(|| value.to_string())
        };
        Preferences {
            font_family: optional(&self.family),
            font_size: self.size.value(),
            line_spacing: self.spacing.value(),
            theme: match self.theme.selected() {
                1 => Theme::Light,
                2 => Theme::Dark,
                _ => Theme::Kajo,
            },
            cursor: match self.cursor.selected() {
                1 => Cursor::Block,
                2 => Cursor::Bar,
                3 => Cursor::Underline,
                _ => Cursor::System,
            },
            colors: self.colors.borrow().clone(),
            scrollback_lines: self.scrollback.value_as_int() as u32,
            shell: optional(&self.shell),
            lasting_unset: Preferences::names(&self.unset.text()),
        }
    }
}

#[allow(deprecated)]
pub fn open(window: &gtk::ApplicationWindow, deck: Deck, data: PathBuf) -> gtk::Dialog {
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
    let theme = gtk::DropDown::from_strings(&["Kajo Ink", "Kajo Paper", "Neutral Dark"]);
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
    let unset = gtk::Entry::builder()
        .placeholder_text("Names of variables")
        .build();
    if cfg!(feature = "ghostty-pane") {
        setting(&grid, 7, "Lasting shells lea_ve out", &unset);
    }
    let custom = gtk::Label::new(Some(
        "Custom colors from the settings file override this preset.",
    ));
    custom.set_wrap(true);
    custom.set_xalign(0.0);
    body.append(&custom);
    let hint = gtk::Label::new(Some(if cfg!(feature = "ghostty-pane") {
        "Open panes preview appearance as you change it; Cancel restores the saved look. \
         Reducing scrollback can discard older lines, but an open lasting shell keeps the \
         number it started with, which is at most 60,000. The shell executable and the \
         variables to leave out apply only to new terminals."
    } else {
        "Open panes preview appearance as you change it; Cancel restores the saved look. \
         Reducing scrollback can discard older lines; the shell executable applies only \
         to new terminals."
    }));
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.add_css_class("dim-label");
    body.append(&hint);
    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.set_selectable(true);
    body.append(&status);
    let form = Form {
        family,
        size,
        spacing,
        theme,
        cursor,
        scrollback,
        shell,
        unset,
        custom,
        colors: Rc::default(),
    };
    // What is on disk; Cancel and Esc put it back after a preview.
    let saved = Rc::new(RefCell::new(deck.preferences()));
    let quiet = Rc::new(Cell::new(true));
    let preview = {
        let (form, saved, quiet, deck) = (form.clone(), saved.clone(), quiet.clone(), deck.clone());
        move || {
            if quiet.get() {
                return;
            }
            // Scrollback and what a shell starts with wait for Save: shrinking scrollback
            // discards lines, and the rest applies only to new terminals.
            let saved = saved.borrow();
            deck.set_preferences(Preferences {
                scrollback_lines: saved.scrollback_lines,
                shell: saved.shell.clone(),
                lasting_unset: saved.lasting_unset.clone(),
                ..form.draft()
            });
        }
    };
    let preview = Rc::new(preview);
    form.family.connect_changed({
        let preview = preview.clone();
        move |_| preview()
    });
    for spin in [&form.size, &form.spacing] {
        let preview = preview.clone();
        spin.connect_value_changed(move |_| preview());
    }
    for choice in [&form.theme, &form.cursor] {
        let preview = preview.clone();
        choice.connect_selected_notify(move |_| preview());
    }
    form.show(&saved.borrow());
    quiet.set(false);
    let handle = dialog.clone();
    glib::spawn_future_local(async move {
        loop {
            let response = dialog.run_future().await;
            let path = data.clone();
            let error = match response {
                gtk::ResponseType::Accept => {
                    form.size.update();
                    form.spacing.update();
                    form.scrollback.update();
                    let preferences = form.draft();
                    match gio::spawn_blocking(move || {
                        preferences.save(&path)?;
                        Ok::<_, Error>(preferences)
                    })
                    .await
                    {
                        Ok(Ok(preferences)) => {
                            saved.replace(preferences.clone());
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
                            quiet.set(true);
                            form.show(&preferences);
                            quiet.set(false);
                            saved.replace(preferences.clone());
                            deck.set_preferences(preferences);
                            "Reloaded terminal settings.".into()
                        }
                        Ok(Err(error)) => error.to_string(),
                        Err(_) => "Could not reload terminal settings.".into(),
                    }
                }
                gtk::ResponseType::Other(3) => {
                    form.show(&Preferences::default());
                    "Open panes show the defaults. Choose Save to keep them.".into()
                }
                _ => {
                    // Cancel, Esc or closing the window: put the saved look back.
                    deck.set_preferences(saved.borrow().clone());
                    break;
                }
            };
            status.set_text(&error.replace('\0', "�"));
        }
        dialog.close();
        deck.focus();
    });
    handle
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "ghostty-pane")]
    #[test]
    fn a_ghostty_pane_takes_its_colours_from_the_shared_theme() {
        use kajo_gtk_pane::{Look, Shape};
        assert_eq!(look(&Preferences::default()), Look::default());
        let paper = Preferences {
            theme: Theme::Light,
            cursor: Cursor::Bar,
            ..Preferences::default()
        };
        let (palette, look) = (Palette::resolve(&paper), look(&paper));
        let number = |[r, g, b]: [u8; 3]| u32::from_be_bytes([0, r, g, b]);
        assert_eq!(number(look.ground), palette.background);
        assert_eq!(number(look.text), palette.foreground);
        assert_eq!(number(look.cursor), palette.cursor);
        assert_eq!(number(look.cursor_text), palette.cursor_text);
        assert_eq!(number(look.selected), palette.selection);
        assert_eq!(look.ansi.map(number), palette.ansi);
        assert_eq!(look.shape, Shape::Bar);
    }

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

    fn find<T: IsA<gtk::Widget>>(root: &gtk::Widget, found: &mut Vec<T>) {
        if let Some(widget) = root.downcast_ref::<T>() {
            found.push(widget.clone());
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            find(&widget, found);
            child = widget.next_sibling();
        }
    }

    #[test]
    #[allow(deprecated)]
    fn settings_preview_on_open_panes_and_cancel_restores_the_saved_look() {
        gtk::test_synced(|| {
            let data = std::env::temp_dir().join(format!("kajo-settings-{}", std::process::id()));
            std::fs::create_dir_all(&data).unwrap();
            let deck = Deck::new(&gtk::Label::new(None), Preferences::default());
            let window = gtk::ApplicationWindow::builder()
                .child(&deck.widget)
                .build();
            window.present();
            let applied = Rc::new(RefCell::new(Vec::new()));
            deck.on_preferences_applied({
                let applied = applied.clone();
                move |preferences: &Preferences| applied.borrow_mut().push(preferences.clone())
            });
            let dialog = open(&window, deck.clone(), data.clone());
            let context = glib::MainContext::default();
            let settle = |done: &dyn Fn() -> bool, what: &str| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while !done() {
                    assert!(std::time::Instant::now() < deadline, "{what}");
                    context.iteration(false);
                }
            };
            settle(&|| dialog.is_visible(), "the dialog did not open");
            let mut choices: Vec<gtk::DropDown> = Vec::new();
            find(dialog.upcast_ref(), &mut choices);
            let theme = choices
                .iter()
                .find(|choice| {
                    choice.model().is_some_and(|model| {
                        model.n_items() == 3
                            && model
                                .item(0)
                                .and_downcast::<gtk::StringObject>()
                                .is_some_and(|label| label.string() == "Kajo Ink")
                    })
                })
                .expect("the theme menu names Kajo Ink, Kajo Paper and Neutral Dark");
            let labels: Vec<_> = (0..3)
                .filter_map(|index| theme.model()?.item(index))
                .filter_map(|item| item.downcast::<gtk::StringObject>().ok())
                .map(|label| label.string().to_string())
                .collect();
            assert_eq!(labels, ["Kajo Ink", "Kajo Paper", "Neutral Dark"]);
            assert!(
                applied.borrow().is_empty(),
                "opening the form changed nothing"
            );

            theme.set_selected(1);
            assert_eq!(
                deck.preferences().theme,
                Theme::Light,
                "the pane previews Paper"
            );
            assert_eq!(applied.borrow().last().map(|p| p.theme), Some(Theme::Light));
            let mut sizes: Vec<gtk::SpinButton> = Vec::new();
            find(dialog.upcast_ref(), &mut sizes);
            sizes[0].set_value(17.0);
            assert_eq!(deck.preferences().font_size, 17.0, "size previews too");

            dialog.response(gtk::ResponseType::Cancel);
            settle(&|| !dialog.is_visible(), "Cancel did not close the dialog");
            assert_eq!(
                deck.preferences(),
                Preferences::default(),
                "Cancel restores"
            );
            assert!(
                !data.join(FILE).exists(),
                "previewing never writes the settings file"
            );
            window.close();
            std::fs::remove_dir_all(&data).unwrap();
        });
    }

    #[cfg(feature = "ghostty-pane")]
    #[test]
    #[allow(deprecated)]
    fn variables_to_leave_out_wait_for_save_and_are_shown_again() {
        gtk::test_synced(|| {
            let data = std::env::temp_dir().join(format!("kajo-unset-{}", std::process::id()));
            std::fs::create_dir_all(&data).unwrap();
            let deck = Deck::new(&gtk::Label::new(None), Preferences::default());
            let window = gtk::ApplicationWindow::builder()
                .child(&deck.widget)
                .build();
            window.present();
            let context = glib::MainContext::default();
            let settle = |done: &dyn Fn() -> bool, what: &str| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while !done() {
                    assert!(std::time::Instant::now() < deadline, "{what}");
                    context.iteration(false);
                }
            };
            let field = |dialog: &gtk::Dialog| {
                let mut entries: Vec<gtk::Entry> = Vec::new();
                find(dialog.upcast_ref(), &mut entries);
                let named = |entry: &gtk::Entry| {
                    entry.placeholder_text().as_deref() == Some("Names of variables")
                };
                entries.into_iter().find(named).expect("a field for them")
            };
            let dialog = open(&window, deck.clone(), data.clone());
            settle(&|| dialog.is_visible(), "the dialog did not open");
            field(&dialog).set_text("HOME");
            dialog.response(gtk::ResponseType::Accept);
            let mut labels: Vec<gtk::Label> = Vec::new();
            find(dialog.upcast_ref(), &mut labels);
            let refused = || {
                labels
                    .iter()
                    .any(|label| label.text().contains("HOME cannot be left out"))
            };
            settle(&refused, "it does not say why");
            assert!(!data.join(FILE).exists());

            field(&dialog).set_text("MY_SOCKET, OTHER");
            assert!(deck.preferences().lasting_unset.is_empty(), "before Save");
            settle(&|| !context.pending(), "it never rests");
            dialog.response(gtk::ResponseType::Accept);
            settle(&|| !dialog.is_visible(), "Save did not close the dialog");
            let names = ["MY_SOCKET", "OTHER"];
            assert_eq!(deck.preferences().lasting_unset, names);
            assert_eq!(Preferences::load(&data).unwrap().lasting_unset, names);

            let dialog = open(&window, deck.clone(), data.clone());
            settle(&|| dialog.is_visible(), "the dialog did not open again");
            assert_eq!(field(&dialog).text(), "MY_SOCKET OTHER");
            dialog.response(gtk::ResponseType::Cancel);
            settle(&|| !dialog.is_visible(), "Cancel did not close the dialog");
            window.close();
            std::fs::remove_dir_all(&data).unwrap();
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
            assert_eq!(terminal.cursor_blink_mode(), vte::CursorBlinkMode::System);
            assert_eq!(terminal.cell_height_scale(), 1.25);
            assert_eq!(terminal.scrollback_lines(), 2050);

            apply(&terminal, &Preferences::default());
            assert_eq!(terminal.cursor_shape(), vte::CursorShape::Block);
            assert_eq!(terminal.cursor_blink_mode(), vte::CursorBlinkMode::System);
            assert_eq!(terminal.cell_height_scale(), 1.0);

            for (cursor, shape) in [
                (Cursor::Block, vte::CursorShape::Block),
                (Cursor::Bar, vte::CursorShape::Ibeam),
                (Cursor::Underline, vte::CursorShape::Underline),
            ] {
                terminal.set_cursor_blink_mode(vte::CursorBlinkMode::Off);
                let preferences = Preferences {
                    cursor,
                    ..Preferences::default()
                };
                apply(&terminal, &preferences);
                assert_eq!(terminal.cursor_shape(), shape);
                assert_eq!(
                    terminal.cursor_blink_mode(),
                    vte::CursorBlinkMode::System,
                    "{cursor:?} follows the desktop blink setting"
                );
            }
        });
    }
}
