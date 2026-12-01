//! The Linux side of the command registry. The core (`kajo::commands`)
//! decides which commands exist, what they are called, which keys run them,
//! how the palette ranks them and how a shortcut is rebound. This module
//! makes every command a window action named by its registry ID, such as
//! `win.builtin.new-shell` or `win.kajo.git.history`, hands GTK the keys the
//! registry gives each one, builds palette rows from the registry's entries
//! and records shortcuts. `desktop.rs` only says what each built-in does.

use crate::palette;
use gtk::{gdk, gio, glib, prelude::*};
use kajo::{
    commands::{self, Choice, Chord, Platform, Snapshot, Sources},
    plugin::{self, Bindings, Manifest, PluginCommand},
    Locations,
};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

const PLATFORM: Platform = Platform::Linux;

/// What a command does. It gets its own action, which it may disable while
/// it works so a second press waits.
pub type Run = Rc<dyn Fn(&gio::SimpleAction)>;

/// What a plugin command does, made for each command the registry lists.
pub type PluginRun = Box<dyn Fn(Manifest, PluginCommand) -> Run>;

pub struct Commands {
    app: glib::WeakRef<gtk::Application>,
    window: glib::WeakRef<gtk::ApplicationWindow>,
    /// The built-ins this desktop implements, for the registry.
    builtins: Vec<&'static str>,
    plugin_run: PluginRun,
    snapshot: RefCell<Snapshot>,
    /// The plugin commands that have an action on the window now.
    plugins: RefCell<Vec<String>>,
}

fn action(id: &str, run: Run) -> gio::SimpleAction {
    let action = gio::SimpleAction::new(id, None);
    action.connect_activate(move |action, _| run(action));
    action
}

impl Commands {
    /// Give each built-in a window action named by its registry ID and bind
    /// the default keys. `apply` later brings in plugins and the user's
    /// shortcuts; until then nothing is read from disk.
    pub fn install(
        app: &gtk::Application,
        window: &gtk::ApplicationWindow,
        builtins: Vec<(&'static str, Run)>,
        plugin_run: PluginRun,
    ) -> Rc<Self> {
        for (id, run) in &builtins {
            // A desktop's ID the registry does not know would run but never
            // be listed or bound: refuse it at startup.
            builtin(id);
            window.add_action(&action(id, run.clone()));
        }
        let builtins: Vec<_> = builtins.into_iter().map(|(id, _)| id).collect();
        let defaults = Sources {
            manifests: Vec::new(),
            bindings: Bindings::new(),
            warnings: Vec::new(),
        };
        let commands = Rc::new(Self {
            app: app.downgrade(),
            window: window.downgrade(),
            snapshot: RefCell::new(defaults.snapshot(PLATFORM, &builtins)),
            builtins,
            plugin_run,
            plugins: RefCell::default(),
        });
        commands.apply(&defaults);
        commands
    }

    /// Rebuild from a fresh reading of plugins and shortcuts: every plugin
    /// command the registry lists gets an action, those that are gone lose
    /// theirs, and GTK gets each command's keys, none for a command without.
    pub fn apply(&self, sources: &Sources) {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else {
            return;
        };
        let snapshot = sources.snapshot(PLATFORM, &self.builtins);
        let mut provided: BTreeMap<String, (&Manifest, &PluginCommand)> = sources
            .manifests
            .iter()
            .flat_map(|provider| {
                provider.commands.iter().map(move |command| {
                    (commands::plugin_id(provider, command), (provider, command))
                })
            })
            .collect();
        let mut plugins = Vec::new();
        for entry in &snapshot.entries {
            if let Some((provider, command)) = provided.remove(&entry.id) {
                // Replace the action: the provider may have changed.
                window.remove_action(&entry.id);
                let run = (self.plugin_run)(provider.clone(), command.clone());
                window.add_action(&action(&entry.id, run));
                plugins.push(entry.id.clone());
            }
        }
        for gone in self.plugins.replace(plugins.clone()) {
            if !plugins.contains(&gone) {
                app.set_accels_for_action(&format!("win.{gone}"), &[]);
                window.remove_action(&gone);
            }
        }
        for entry in &snapshot.entries {
            let keys: Vec<&str> = snapshot
                .keys
                .get(&entry.id)
                .into_iter()
                .flatten()
                .map(|key| key.gtk.as_str())
                .collect();
            app.set_accels_for_action(&format!("win.{}", entry.id), &keys);
        }
        self.snapshot.replace(snapshot);
    }

    /// Palette rows in registry order, each running its window action.
    pub fn rows(&self, plugins_only: bool) -> Vec<palette::Entry> {
        let Some(window) = self.window.upgrade() else {
            return Vec::new();
        };
        self.snapshot
            .borrow()
            .entries
            .iter()
            .filter(|entry| !plugins_only || self.plugins.borrow().contains(&entry.id))
            .filter(|entry| window.lookup_action(&entry.id).is_some())
            .map(|entry| {
                let (window, id) = (window.downgrade(), entry.id.clone());
                palette::Entry::command(entry, move || {
                    if let Some(window) = window.upgrade() {
                        gio::prelude::ActionGroupExt::activate_action(&window, &id, None);
                    }
                })
            })
            .collect()
    }

    /// Run a command by registry ID. Unknown IDs do nothing.
    pub fn run(&self, id: &str) {
        if let Some(window) = self.window.upgrade() {
            if window.lookup_action(id).is_some() {
                gio::prelude::ActionGroupExt::activate_action(&window, id, None);
            }
        }
    }

    /// Whether `id` is a command this window can run now.
    pub fn has(&self, id: &str) -> bool {
        self.window
            .upgrade()
            .is_some_and(|window| window.lookup_action(id).is_some())
    }

    /// The label of the first key that runs `id`, for hints.
    pub fn label(&self, id: &str) -> Option<String> {
        let snapshot = self.snapshot.borrow();
        snapshot.keys.get(id)?.first().map(|key| key.label.clone())
    }

    /// What the last reading could not read, as lines for the status bar.
    pub fn warnings(&self) -> Vec<String> {
        self.snapshot.borrow().warnings.clone()
    }

    /// Record a chord for `row`, let the registry refuse or explain it,
    /// confirm a replacement and save what the registry decides. The
    /// assignment reads plugins and shortcuts again and refuses when either
    /// cannot be read, so an unreadable file is never overwritten. True
    /// once the bindings are saved; the caller then rebuilds.
    pub async fn set_shortcut(&self, row: &palette::Entry, status: &gtk::Label) -> bool {
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        let hint = self.snapshot.borrow().hint;
        let Some(choice) = record(&window, &row.title, hint).await else {
            return false;
        };
        let (builtins, id, asked) = (self.builtins.clone(), row.id.clone(), choice.clone());
        let assignment = match gio::spawn_blocking(move || {
            Sources::read_all()?
                .registry(PLATFORM, &builtins)
                .assign(&id, &asked)
        })
        .await
        {
            Ok(Ok(assignment)) => assignment,
            Ok(Err(error)) => {
                status.set_text(&safe(&error.to_string()));
                return false;
            }
            Err(_) => {
                status.set_text("Could not read shortcuts.");
                return false;
            }
        };
        if let (Some(holder), Choice::Set { chord }) = (&assignment.replaces, &choice) {
            if !confirm_replacement(&window, chord, holder, &row.title).await {
                return false;
            }
        }
        let bindings = assignment.bindings;
        match gio::spawn_blocking(move || {
            plugin::save_bindings(&Locations::resolve()?.data, &bindings)
        })
        .await
        {
            Ok(Ok(())) => true,
            Ok(Err(error)) => {
                status.set_text(&safe(&error.to_string()));
                false
            }
            Err(_) => {
                status.set_text("Could not save shortcuts.");
                false
            }
        }
    }
}

/// The label of the chord that opens the command palette, which the
/// registry keeps for it.
pub fn palette_label() -> String {
    commands::palette_chord(PLATFORM).label(PLATFORM)
}

/// The palette's chord as a GTK accelerator.
pub fn palette_accelerator() -> String {
    commands::palette_chord(PLATFORM).gtk_accelerator()
}

/// The registry's built-in `id`, for a button that runs it.
pub fn builtin(id: &str) -> &'static commands::Builtin {
    commands::BUILTINS
        .iter()
        .find(|builtin| builtin.id == id)
        .unwrap_or_else(|| panic!("{id} is not a registry built-in"))
}

fn safe(text: &str) -> String {
    text.replace('\0', "�")
}

/// A pressed chord as a GTK accelerator, which the registry reads: Control
/// with a letter or digit, plus whatever else is held. Whether it may be
/// bound is the registry's decision. A digit that Shift turns into a
/// symbol is the symbol here, as it is to GTK when the key is pressed later.
fn recorded(key: gdk::Key, mods: gdk::ModifierType) -> Option<String> {
    let mods = mods & gtk::accelerator_get_default_mod_mask();
    let key = key.to_lower();
    let alphanumeric = key
        .to_unicode()
        .is_some_and(|ch| ch.is_ascii_alphanumeric());
    (mods.contains(gdk::ModifierType::CONTROL_MASK) && alphanumeric)
        .then(|| gtk::accelerator_name(key, mods).into())
}

/// Ask for the chord to give `title`; `None` when the person cancels.
async fn record(window: &gtk::ApplicationWindow, title: &str, hint: &str) -> Option<Choice> {
    let dialog = gtk::MessageDialog::builder()
        .transient_for(window)
        .modal(true)
        .title("Set Shortcut")
        .text(format!("Set shortcut for {title}"))
        .secondary_text(hint)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Clear Shortcut", gtk::ResponseType::Other(1));
    dialog.add_button("Use Default", gtk::ResponseType::Other(2));
    let captured = Rc::new(RefCell::new(None));
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let (dialog, captured) = (dialog.downgrade(), captured.clone());
        move |_, key, _, mods| match (recorded(key, mods), dialog.upgrade()) {
            (Some(chord), Some(dialog)) => {
                captured.replace(Some(chord));
                dialog.response(gtk::ResponseType::Accept);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    dialog.add_controller(keys);
    let response = dialog.run_future().await;
    dialog.close();
    match response {
        gtk::ResponseType::Accept => captured.take().map(|chord| Choice::Set { chord }),
        gtk::ResponseType::Other(1) => Some(Choice::Clear),
        gtk::ResponseType::Other(2) => Some(Choice::Default),
        _ => None,
    }
}

/// Ask before taking `chord` from the command that holds it.
async fn confirm_replacement(
    window: &gtk::ApplicationWindow,
    chord: &str,
    holder: &str,
    title: &str,
) -> bool {
    let shown = Chord::parse(chord).map_or_else(|| chord.to_owned(), |chord| chord.label(PLATFORM));
    let dialog = gtk::MessageDialog::builder()
        .transient_for(window)
        .modal(true)
        .title("Replace Shortcut")
        .text(format!("Replace {shown}?"))
        .secondary_text(format!(
            "This shortcut belongs to {holder}. Replace it with {title}?"
        ))
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("_Replace", gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Accept);
    let accepted = dialog.run_future().await == gtk::ResponseType::Accept;
    dialog.close();
    accepted
}

/// A registered application for tests, as the desktop has one. Each gets
/// its own ID: GLib exports every registered application on the session
/// bus, and two under one ID in one process collide.
#[cfg(test)]
pub fn test_application() -> gtk::Application {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let id = format!("app.kajo.test{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let app = gtk::Application::new(Some(&id), gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gio::Cancellable>).unwrap();
    app
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::{Mode, Palette};
    use kajo::plugin::{Context, OutputFormat};
    use std::cell::Cell;

    /// A registered application and its window, as the desktop has them.
    fn window() -> (gtk::Application, gtk::ApplicationWindow, gtk::Overlay) {
        let app = test_application();
        let window = gtk::ApplicationWindow::new(&app);
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&gtk::Label::new(None)));
        window.set_child(Some(&overlay));
        (app, window, overlay)
    }

    /// The built-ins that ran, in order.
    type Ran = Rc<RefCell<Vec<&'static str>>>;

    /// Built-ins that note when they run.
    fn counted(ids: &[&'static str]) -> (Vec<(&'static str, Run)>, Ran) {
        let ran = Rc::new(RefCell::new(Vec::new()));
        let builtins = ids
            .iter()
            .map(|id| {
                let (id, ran) = (*id, ran.clone());
                let run: Run = Rc::new(move |_| ran.borrow_mut().push(id));
                (id, run)
            })
            .collect();
        (builtins, ran)
    }

    fn no_plugins() -> PluginRun {
        Box::new(|_, _| Rc::new(|_| panic!("no plugin should run")))
    }

    fn sources(manifests: Vec<Manifest>, bindings: &[(&str, &str)]) -> Sources {
        Sources {
            manifests,
            bindings: bindings
                .iter()
                .map(|(id, chord)| (id.to_string(), chord.to_string()))
                .collect(),
            warnings: Vec::new(),
        }
    }

    /// The keys GTK has for `id`, in the registry's spelling.
    fn accels(app: &gtk::Application, id: &str) -> Vec<String> {
        app.accels_for_action(&format!("win.{id}"))
            .iter()
            .map(|accel| Chord::parse(accel).unwrap().to_string())
            .collect()
    }

    fn holders(app: &gtk::Application, accel: &str) -> Vec<String> {
        app.actions_for_accel(accel)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn palette_rows_their_keys_and_their_rank_come_from_the_registry() {
        gtk::test_synced(|| {
            let (app, window, overlay) = window();
            let (builtins, ran) = counted(&[
                "builtin.workshop",
                "builtin.open-selected-worktree",
                "builtin.open-worktree-shell",
                "builtin.previous-workspace",
                "builtin.save-workspace",
                "builtin.workspaces",
                "builtin.new-shell",
            ]);
            let commands = Commands::install(&app, &window, builtins, no_plugins());
            let rows = commands.rows(false);
            let titles: Vec<_> = rows.iter().map(|row| row.title.as_str()).collect();
            assert_eq!(
                titles,
                [
                    "New Shell",
                    "Workspaces",
                    "Save Workspace",
                    "Previous Workspace",
                    "Open Worktree Shell",
                    "Open Selected Worktree",
                    "Workshop",
                ],
                "rows follow the registry, not the order the desktop lists them"
            );
            let new_shell = &rows[0];
            assert_eq!(new_shell.id, "builtin.new-shell");
            assert_eq!(new_shell.shortcut.as_deref(), Some("Ctrl+Shift+T"));
            assert!(new_shell.bindable);

            let palette = Palette::install(&overlay, || {});
            window.present();
            palette.show(Mode::Commands, commands.rows(false), None);
            assert_eq!(
                palette.shown()[0],
                (
                    "New Shell".to_owned(),
                    "Open another terminal in the current local directory".to_owned()
                )
            );
            // Titles that start with the query rank above titles that only
            // contain it, by the registry's rules.
            palette.search_for("work");
            let shown: Vec<_> = palette
                .shown()
                .into_iter()
                .map(|(title, _)| title)
                .collect();
            assert_eq!(
                shown,
                [
                    "Workspaces",
                    "Workshop",
                    "Save Workspace",
                    "Previous Workspace",
                    "Open Worktree Shell",
                    "Open Selected Worktree",
                ]
            );
            palette.activate_row(1);
            assert_eq!(*ran.borrow(), ["builtin.workshop"]);

            commands.apply(&sources(
                Vec::new(),
                &[("builtin.workshop", "primary+shift+y")],
            ));
            palette.show(Mode::Commands, commands.rows(false), None);
            palette.search_for("workshop");
            assert_eq!(
                palette.shown()[1].0,
                "Open Selected Worktree",
                "its detail names Workshop"
            );
            assert_eq!(
                palette.shown_shortcuts(),
                [Some("Ctrl+Shift+Y".to_owned()), None]
            );
            palette.dismiss();
            window.destroy();
        });
    }

    #[test]
    fn a_rebound_builtin_moves_its_accelerator_and_frees_the_old_one() {
        gtk::test_synced(|| {
            let (app, window, _) = window();
            let (builtins, _) = counted(&["builtin.new-shell", "builtin.split-terminal"]);
            let commands = Commands::install(&app, &window, builtins, no_plugins());
            assert_eq!(accels(&app, "builtin.new-shell"), ["primary+shift+t"]);
            assert_eq!(accels(&app, "builtin.split-terminal"), ["primary+shift+d"]);

            commands.apply(&sources(
                Vec::new(),
                &[("builtin.split-terminal", "primary+shift+t")],
            ));
            assert_eq!(accels(&app, "builtin.split-terminal"), ["primary+shift+t"]);
            assert!(
                accels(&app, "builtin.new-shell").is_empty(),
                "a claimed default steps aside"
            );
            assert_eq!(
                holders(&app, "<Control><Shift>t"),
                ["win.builtin.split-terminal"]
            );
            assert!(
                holders(&app, "<Control><Shift>d").is_empty(),
                "the old key is free"
            );
            assert_eq!(commands.label("builtin.new-shell"), None);
            assert_eq!(
                commands.label("builtin.split-terminal").as_deref(),
                Some("Ctrl+Shift+T")
            );

            commands.apply(&sources(Vec::new(), &[]));
            assert_eq!(accels(&app, "builtin.new-shell"), ["primary+shift+t"]);
            assert_eq!(accels(&app, "builtin.split-terminal"), ["primary+shift+d"]);
            window.destroy();
        });
    }

    #[test]
    fn a_plugin_command_gets_an_action_and_its_key_and_loses_both_when_it_goes() {
        gtk::test_synced(|| {
            let (app, window, _) = window();
            let ran = Rc::new(Cell::new(0));
            let commands = Commands::install(
                &app,
                &window,
                Vec::new(),
                Box::new({
                    let ran = ran.clone();
                    move |provider, command| {
                        assert_eq!(
                            (provider.id.as_str(), command.id.as_str()),
                            ("example.review-2", "show")
                        );
                        let ran = ran.clone();
                        Rc::new(move |_| ran.set(ran.get() + 1))
                    }
                }),
            );
            let provider = Manifest {
                version: 1,
                id: "example.review-2".into(),
                label: "Example".into(),
                executable: "/bin/cat".into(),
                arguments: Vec::new(),
                output: OutputFormat::Json,
                commands: vec![
                    PluginCommand {
                        id: "show".into(),
                        label: "Show Review".into(),
                        context: Context::Worktree,
                        hidden: false,
                        confirm: false,
                    },
                    PluginCommand {
                        id: "open".into(),
                        label: "Open".into(),
                        context: Context::None,
                        hidden: true,
                        confirm: false,
                    },
                ],
            };
            let id = "example.review-2.show";
            commands.apply(&sources(vec![provider], &[(id, "primary+shift+j")]));
            assert!(commands.has(id));
            assert!(
                !commands.has("example.review-2.open"),
                "a hidden command gets no action"
            );
            assert_eq!(accels(&app, id), ["primary+shift+j"]);
            assert_eq!(holders(&app, "<Control><Shift>j"), [format!("win.{id}")]);
            let rows = commands.rows(true);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].shortcut.as_deref(), Some("Ctrl+Shift+J"));
            (rows[0].action)();
            commands.run(id);
            assert_eq!(ran.get(), 2);

            commands.apply(&sources(Vec::new(), &[(id, "primary+shift+j")]));
            assert!(!commands.has(id));
            assert!(accels(&app, id).is_empty());
            assert!(holders(&app, "<Control><Shift>j").is_empty());
            assert!(commands.rows(true).is_empty());
            window.destroy();
        });
    }

    #[test]
    fn a_recorded_chord_is_control_with_a_letter_or_digit_in_the_registrys_spelling() {
        gtk::test_synced(|| {
            use gdk::ModifierType as M;
            let stored = |key, mods| {
                recorded(key, mods).map(|accel| Chord::parse(&accel).unwrap().to_string())
            };
            let held = M::CONTROL_MASK | M::SHIFT_MASK;
            assert_eq!(
                stored(gdk::Key::J, held).as_deref(),
                Some("primary+shift+j")
            );
            assert_eq!(
                stored(gdk::Key::t, held | M::ALT_MASK).as_deref(),
                Some("primary+alt+shift+t")
            );
            assert_eq!(
                stored(gdk::Key::t, M::CONTROL_MASK).as_deref(),
                Some("primary+t"),
                "the registry, not the recorder, refuses Ctrl+T"
            );
            assert_eq!(
                stored(gdk::Key::_5, M::CONTROL_MASK).as_deref(),
                Some("primary+5")
            );
            assert_eq!(
                recorded(gdk::Key::percent, held),
                None,
                "Shift turns 5 into %, which GTK would match, not 5"
            );
            assert_eq!(recorded(gdk::Key::J, M::SHIFT_MASK), None);
            assert_eq!(recorded(gdk::Key::F1, held), None);
            assert_eq!(recorded(gdk::Key::Shift_L, held), None);
        });
    }
}
