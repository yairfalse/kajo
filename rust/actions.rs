//! Commands, their keys and the palette: every command is a window action
//! named by its registry ID, with the keys the registry gives it.

use crate::palette;
use crate::plugin_setup;
use gtk::{gio, glib, prelude::*};
use kajo::commands::{Choice, Chord, Platform, Registry};
use kajo::plugin::{self, Bindings, Manifest};
use kajo::Locations;
use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

use crate::{
    hints::KeyHints,
    plugin_host::{open_plugin, Pinned, PluginHost},
    ui::{safe, Instrument},
};

pub(crate) fn command_registry(
    entries: &[palette::Entry],
    manifests: &[Manifest],
    bindings: Bindings,
) -> Registry {
    let ids = entries
        .iter()
        .filter(|entry| entry.id.starts_with("builtin."))
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    Registry::new(Platform::Linux, &ids, manifests, bindings)
}

#[allow(deprecated)]
pub(crate) fn wire_plugins(
    window: &gtk::ApplicationWindow,
    controls: &[gtk::Button; 2],
    pinned_bar: &gtk::Box,
    host: &PluginHost,
    builtins: Vec<palette::Entry>,
) {
    let (deck, status, palette) = (host.deck(), host.status(), &host.palette);
    let Some(app) = window.application() else {
        return;
    };
    let app = &app;
    let registry = Rc::new(RefCell::new(command_registry(
        &builtins,
        &[],
        Bindings::new(),
    )));
    let entries = Rc::new(RefCell::new(builtins));
    let installed = Rc::new(RefCell::new(BTreeSet::new()));
    apply_registry(
        app,
        window,
        &registry.borrow(),
        &entries,
        &installed,
        &host.hints,
    );
    let refresh = {
        let (plugins_button, pinned_bar) = (controls[1].clone(), pinned_bar.clone());
        let (app, window, status, host) = (
            app.downgrade(),
            window.downgrade(),
            status.clone(),
            host.clone(),
        );
        let (entries, registry, installed) = (entries.clone(), registry.clone(), installed.clone());
        move |after: Box<dyn FnOnce()>| {
            let (app, window, status, host) =
                (app.clone(), window.clone(), status.clone(), host.clone());
            let (plugins_button, pinned_bar) = (plugins_button.clone(), pinned_bar.clone());
            let (entries, registry, installed) =
                (entries.clone(), registry.clone(), installed.clone());
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(|| {
                    (
                        plugin::load_current(),
                        Locations::resolve().and_then(|paths| plugin::load_bindings(&paths.data)),
                    )
                })
                .await;
                let (Some(app), Some(window)) = (app.upgrade(), window.upgrade()) else {
                    return;
                };
                let Ok((providers, saved)) = result else {
                    status.set_text("Could not load plugins.");
                    after();
                    return;
                };
                entries
                    .borrow_mut()
                    .retain(|item| item.id.starts_with("builtin."));
                plugins_button.set_sensitive(true);
                while let Some(button) = pinned_bar.first_child() {
                    pinned_bar.remove(&button);
                }
                host.pinned.borrow_mut().clear();
                let manifests = match providers {
                    Ok(loaded) => {
                        // A broken manifest is skipped; say so rather than hide it.
                        if !loaded.problems.is_empty() {
                            let problems = loaded.problems.join(" · ");
                            status.set_text(&format!("Plugins: {}", safe(&problems)));
                        }
                        let providers = loaded.plugins;
                        for provider in &providers {
                            // The core leaves at most a few commands pinned.
                            for command in provider
                                .commands
                                .iter()
                                .filter(|command| command.pinned && !command.hidden)
                            {
                                let button = gtk::Button::with_label(&command.label);
                                button.add_css_class("kajo-action");
                                button.set_focus_on_click(false);
                                button.set_tooltip_text(Some(&format!(
                                    "{}: {}",
                                    provider.label, command.label
                                )));
                                pinned_bar.append(&button);
                                let instrument = Instrument::new(&button);
                                button.connect_clicked({
                                    let (provider, command, host) =
                                        (provider.clone(), command.clone(), host.clone());
                                    move |_| open_plugin(&host, provider.clone(), command.clone())
                                });
                                host.pinned.borrow_mut().push(Pinned {
                                    provider: provider.clone(),
                                    command: command.clone(),
                                    instrument,
                                });
                            }
                            for command in
                                provider.commands.iter().filter(|command| !command.hidden)
                            {
                                let (id, key) = (provider.id.clone(), command.id.clone());
                                let title = command.label.clone();
                                let detail = format!(
                                    "{} · {}{}",
                                    provider.label,
                                    command.context.description(),
                                    if command.confirm {
                                        " · Asks before running"
                                    } else {
                                        ""
                                    }
                                );
                                let (provider, command, host) =
                                    (provider.clone(), command.clone(), host.clone());
                                entries.borrow_mut().push(
                                    palette::Entry::new(&title, &detail, move || {
                                        open_plugin(&host, provider.clone(), command.clone())
                                    })
                                    .plugin(&id, &key),
                                );
                            }
                        }
                        plugins_button.set_tooltip_text(Some("Browse and run plugin commands"));
                        providers
                    }
                    Err(error) => {
                        let message = format!("Plugins: {}", safe(&error.to_string()));
                        plugins_button.set_tooltip_text(Some(&message));
                        status.set_text(&message);
                        Vec::new()
                    }
                };
                let bindings = match saved {
                    Ok(saved) => saved,
                    Err(error) => {
                        status.set_text(&format!("Shortcuts: {}", safe(&error.to_string())));
                        registry.borrow().bindings().clone()
                    }
                };
                let next = command_registry(&entries.borrow(), &manifests, bindings);
                apply_registry(&app, &window, &next, &entries, &installed, &host.hints);
                registry.replace(next);
                after();
            });
        }
    };
    refresh(Box::new(|| {}));
    let commands = {
        let (entries, registry) = (entries.clone(), registry.clone());
        move |plugins_only: bool| -> Vec<palette::Entry> {
            let entries = entries.borrow();
            let rows = registry
                .borrow()
                .entries(plugins_only)
                .into_iter()
                .filter_map(|row| {
                    entries
                        .iter()
                        .find(|entry| entry.id == row.id)
                        .cloned()
                        .map(|entry| entry.describe(row))
                })
                .collect::<Vec<_>>();
            // Not in the registry, which the macOS app shares.
            #[cfg(feature = "ghostty-pane")]
            let rows = rows
                .into_iter()
                .chain(
                    entries
                        .iter()
                        .filter(|entry| {
                            !plugins_only
                                && matches!(
                                    entry.id.as_str(),
                                    "builtin.new-vte-shell"
                                        | "builtin.new-lasting-shell"
                                        | "builtin.open-lasting-shell"
                                )
                        })
                        .cloned()
                        .map(|mut entry| {
                            entry.bindable = false;
                            entry
                        }),
                )
                .collect::<Vec<_>>();
            rows
        }
    };
    let set_shortcut: palette::RowHandler = Rc::new({
        let (app, window, deck, status) = (
            app.downgrade(),
            window.downgrade(),
            deck.clone(),
            status.clone(),
        );
        let (registry, entries, installed, hints) = (
            registry.clone(),
            entries.clone(),
            installed.clone(),
            host.hints.clone(),
        );
        move |command: palette::Entry, action: palette::RowAction| {
            let (Some(app), Some(parent)) = (app.upgrade(), window.upgrade()) else {
                return;
            };
            let (registry, deck, status) = (registry.clone(), deck.clone(), status.clone());
            let (entries, installed, hints) = (entries.clone(), installed.clone(), hints.clone());
            glib::spawn_future_local(async move {
                // Describe first; its Set Shortcut button goes on to record.
                if action == palette::RowAction::Describe {
                    let help = registry.borrow().describe(&command.id);
                    let help = match help {
                        Ok(help) => help,
                        Err(error) => {
                            status.set_text(&safe(&error.to_string()));
                            deck.focus();
                            return;
                        }
                    };
                    if !palette::show_help(&parent, &help).await {
                        deck.focus();
                        return;
                    }
                }
                if let Some(choice) = palette::record(&parent, &command.title).await {
                    let choice = match choice {
                        Some(chord) if chord.is_empty() => Choice::Clear,
                        Some(chord) => Choice::Set { chord },
                        None => Choice::Default,
                    };
                    let loaded = gio::spawn_blocking(|| -> kajo::Result<_> {
                        let directory = Locations::resolve()?.data;
                        let bindings = plugin::load_bindings(&directory)?;
                        Ok((directory, bindings))
                    })
                    .await
                    .unwrap_or_else(|_| Err(kajo::Error::new("Could not load shortcuts.")));
                    let (directory, previous) = match loaded {
                        Ok(loaded) => loaded,
                        Err(error) => {
                            status.set_text(&format!("Shortcuts: {}", safe(&error.to_string())));
                            deck.focus();
                            return;
                        }
                    };
                    let assignment = {
                        let mut draft = registry.borrow().clone();
                        draft.set_bindings(previous.clone());
                        draft.assign(&command.id, &choice)
                    };
                    let assignment = match assignment {
                        Ok(assignment) => assignment,
                        Err(error) => {
                            status.set_text(&safe(&error.to_string()));
                            deck.focus();
                            return;
                        }
                    };
                    if let Some(name) = assignment.replaces {
                        let dialog = gtk::MessageDialog::builder()
                            .transient_for(&parent)
                            .modal(true)
                            .text("Replace shortcut?")
                            .secondary_text(format!(
                                "This shortcut will move from {name} to {}.",
                                command.title
                            ))
                            .build();
                        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
                        dialog.add_button("Replace", gtk::ResponseType::Accept);
                        let response = dialog.run_future().await;
                        dialog.close();
                        if response != gtk::ResponseType::Accept {
                            deck.focus();
                            return;
                        }
                    }
                    let saved = assignment.bindings.clone();
                    match gio::spawn_blocking(move || {
                        plugin::replace_bindings(&directory, &previous, &saved)
                    })
                    .await
                    {
                        Ok(Ok(())) => {
                            let mut registry = registry.borrow_mut();
                            registry.set_bindings(assignment.bindings);
                            apply_registry(&app, &parent, &registry, &entries, &installed, &hints);
                        }
                        Ok(Err(error)) => status.set_text(&safe(&error.to_string())),
                        Err(_) => status.set_text("Could not save shortcuts."),
                    }
                }
                deck.focus();
            });
        }
    });
    let setup = Rc::new({
        let (window, status, deck, button) = (
            window.downgrade(),
            status.clone(),
            deck.clone(),
            controls[1].downgrade(),
        );
        move |mode: plugin_setup::Mode| {
            let Some(window) = window.upgrade() else {
                return;
            };
            let (status, deck, button) = (status.clone(), deck.clone(), button.clone());
            glib::spawn_future_local(async move {
                match plugin_setup::open(&window, mode).await {
                    Ok(Some(message)) => {
                        status.set_text(&safe(&message));
                        if let Some(button) = button.upgrade() {
                            button.emit_clicked();
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let dialog = gtk::MessageDialog::builder()
                            .transient_for(&window)
                            .modal(true)
                            .text("Could not configure plugin")
                            .secondary_text(safe(&error.to_string()))
                            .buttons(gtk::ButtonsType::Close)
                            .build();
                        dialog.run_future().await;
                        dialog.close();
                    }
                }
                deck.focus();
            });
        }
    });
    // Plugin setup sits under the plugin commands as rows of its own.
    let setup_rows = move || -> Vec<palette::Entry> {
        plugin_setup::Mode::ALL
            .into_iter()
            .map(|mode| {
                let setup = setup.clone();
                palette::Entry::new(mode.label(), mode.detail(), move || setup(mode))
                    .choice(&format!("setup.{}", mode.label()))
            })
            .collect()
    };
    controls[0].connect_clicked({
        let (palette, commands, set_shortcut) =
            (palette.clone(), commands.clone(), set_shortcut.clone());
        move |_| {
            palette.show(
                palette::Mode::Commands,
                commands(false),
                Some(set_shortcut.clone()),
            )
        }
    });
    controls[1].connect_clicked({
        let palette = palette.clone();
        move |_| {
            // Open now and fill once providers reload, so new or removed
            // plugins show without restarting Kajo.
            let token = palette.show_loading(
                palette::Mode::Plugins,
                setup_rows(),
                Some(set_shortcut.clone()),
                "Loading plugin commands…",
            );
            let (palette, commands, setup_rows) =
                (palette.clone(), commands.clone(), setup_rows.clone());
            refresh(Box::new(move || {
                let mut entries = commands(true);
                entries.extend(setup_rows());
                palette.fill(token, entries);
            }));
        }
    });
}

/// GTK looks for a shortcut in the keyboard layout in use only. Run it also
/// where that layout has no Latin letter: Ctrl+Shift+T on a Russian keyboard.
pub(crate) fn run_shortcuts_on_every_layout(
    app: &gtk::Application,
    window: &gtk::ApplicationWindow,
) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let (app, window) = (app.downgrade(), window.downgrade());
        move |_, key, code, state| {
            let latin = palette::latin(key, code, state);
            let (Some(app), Some(window)) = (app.upgrade(), window.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            if latin == key {
                return glib::Propagation::Proceed;
            }
            let state = state & gtk::accelerator_get_default_mod_mask();
            let actions = app.actions_for_accel(&gtk::accelerator_name(latin.to_lower(), state));
            match actions
                .first()
                .map(|action| WidgetExt::activate_action(&window, action, None))
            {
                Some(Ok(())) => glib::Propagation::Stop,
                _ => glib::Propagation::Proceed,
            }
        }
    });
    window.add_controller(keys);
}

/// Give every command the registry lists a window action named by its
/// ID (`win.builtin.new-shell`, or `win.<plugin>.<command>`) with the keys the
/// registry assigns, drop the actions of commands that are gone, and
/// refresh the key hints. GTK's own accelerators then run every command,
/// plugin commands included, so there is one path from a key to a command.
pub(crate) fn apply_registry(
    app: &gtk::Application,
    actions: &impl IsA<gio::ActionMap>,
    registry: &Registry,
    entries: &Rc<RefCell<Vec<palette::Entry>>>,
    installed: &RefCell<BTreeSet<String>>,
    hints: &KeyHints,
) {
    let ids: BTreeSet<String> = registry
        .entries(false)
        .into_iter()
        .map(|row| row.id)
        .collect();
    let mut installed = installed.borrow_mut();
    for gone in installed.difference(&ids) {
        app.set_accels_for_action(&format!("win.{gone}"), &[]);
        actions.remove_action(gone);
    }
    for id in &ids {
        if !installed.contains(id) {
            let action = gio::SimpleAction::new(id, None);
            let (entries, id) = (Rc::downgrade(entries), id.clone());
            action.connect_activate(move |_, _| {
                let run = entries.upgrade().and_then(|entries| {
                    entries
                        .borrow()
                        .iter()
                        .find(|entry| entry.id == id)
                        .map(|entry| entry.action.clone())
                });
                if let Some(run) = run {
                    run();
                }
            });
            actions.add_action(&action);
        }
        let keys: Vec<String> = registry
            .shortcuts(id)
            .iter()
            .map(Chord::gtk_accelerator)
            .collect();
        app.set_accels_for_action(
            &format!("win.{id}"),
            &keys.iter().map(String::as_str).collect::<Vec<_>>(),
        );
    }
    *installed = ids;
    hints.show(registry);
}
