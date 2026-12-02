//! The Workshop window: a terminal deck with a title bar, the Workshop side
//! panel and the command palette. `Workbench` holds the handles every action
//! needs, and each action is one of its methods.

use crate::actions::wire_plugins;
use crate::agents::{launch_agent, local_tool, show_sessions};
use crate::events::{self, Event, EventSender};
use crate::hints::{intro_line, intro_wanted, palette_label, KeyHints};
use crate::palette;
use crate::plugin_host::PluginHost;
use crate::return_pane;
use crate::terminal::Deck;
use crate::terminal_find::FindBar;
use crate::terminal_settings;
use crate::ui::{choose_path, mark_active_pane, safe, style_window, Instrument};
use crate::workshop_panel::{refresh_projects, refresh_worktrees, Panel, State};
use crate::workspace_navigation::Navigator;
use gtk::{gio, glib, prelude::*};
use kajo::preferences::Preferences;
use kajo::workbench::{preview_file, work_sessions, ToolView};
use kajo::{
    context, inspect, resolve_worktree, transport::Server, worktree_changes, Error, Request,
    Selection,
};
use std::{
    cell::{Cell, RefCell},
    ops::Deref,
    path::{Path, PathBuf},
    rc::Rc,
    thread,
};
use vte::prelude::*;

pub(crate) const APP_ID: &str = "app.kajo.instrument";

/// Actions that work in the background and must not start twice.
#[derive(Default)]
struct Running {
    agent: Cell<bool>,
    review: Cell<bool>,
    commit: Cell<bool>,
    sessions: Cell<bool>,
}

/// The Return window that is open, and the title bar button that shows it.
struct Returns {
    instrument: Instrument,
    opened: RefCell<Option<(String, glib::WeakRef<gtk::Window>)>>,
}

pub(crate) struct Inner {
    window: glib::WeakRef<gtk::ApplicationWindow>,
    pub(crate) deck: Deck,
    pub(crate) panel: Panel,
    state: RefCell<State>,
    data: PathBuf,
    navigation: Navigator,
    find_bar: Rc<FindBar>,
    sender: EventSender,
    running: Running,
    returns: Returns,
}

/// The handles every Workshop action needs. Cloning is cheap.
#[derive(Clone)]
pub(crate) struct Workbench(Rc<Inner>);

impl Deref for Workbench {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

/// The title bar, the deck and what is drawn over it.
struct Chrome {
    deck: Deck,
    find_bar: Rc<FindBar>,
    pane_bar: Rc<dyn Fn()>,
    /// Commands, Plugins and Git Graph.
    controls: [gtk::Button; 3],
    return_button: gtk::Button,
    palette: Rc<palette::Palette>,
}

/// Load the terminal preferences, reporting a problem in the status line.
fn preferences(data: &Path, status: &gtk::Label) -> Preferences {
    Preferences::load(data)
        .map(|mut preferences| {
            if preferences.validate_shell().is_err() {
                preferences.shell = None;
                status.set_text("The configured shell is unavailable. Using the default shell.");
            }
            preferences
        })
        .unwrap_or_else(|error| {
            status.set_text(&safe(&format!("Terminal settings: {error}")));
            Preferences::default()
        })
}

/// Build the title bar, the terminal deck beside the Workshop panel, the
/// keyboard hints and the palette, and put them in `window`.
fn chrome(
    window: &gtk::ApplicationWindow,
    panel: &Panel,
    preferences: Preferences,
    data: &Path,
    hints: &KeyHints,
) -> Chrome {
    let look = style_window(window, &preferences);
    let heading = gtk::Label::new(None);
    heading.add_css_class("kajo-heading");
    heading.set_ellipsize(gtk::pango::EllipsizeMode::End);
    heading.set_max_width_chars(52);
    heading.connect_label_notify({
        let window = window.downgrade();
        move |label| {
            if let Some(window) = window.upgrade() {
                let heading = label.text();
                let title = if heading.is_empty() {
                    "Kajo".into()
                } else {
                    format!("Kajo — {heading}")
                };
                window.set_title(Some(&title));
            }
        }
    });
    let deck = Deck::new(&heading, preferences);
    deck.on_preferences_applied(move |preferences| look.apply(preferences));
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let split = gtk::Paned::new(gtk::Orientation::Horizontal);
    let surface = gtk::Overlay::new();
    surface.set_child(Some(&deck.widget));
    let find_bar = FindBar::install(&surface, &deck.widget);
    let pane_bar = mark_active_pane(&surface, &deck);
    split.set_start_child(Some(&surface));
    split.set_end_child(Some(&panel.layout));
    split.set_resize_start_child(true);
    split.set_resize_end_child(false);
    split.set_shrink_end_child(false);
    split.set_vexpand(true);
    panel.layout.set_visible(false);
    root.append(&split);
    let header = gtk::HeaderBar::new();
    header.add_css_class("kajo-header");
    header.set_title_widget(Some(&heading));
    // Without a tab strip, a hairline separates the title bar from the shell.
    let ruled = {
        let header = header.downgrade();
        move |heading: &gtk::Label| {
            if let Some(header) = header.upgrade() {
                if heading.is_visible() {
                    header.add_css_class("kajo-ruled");
                } else {
                    header.remove_css_class("kajo-ruled");
                }
            }
        }
    };
    ruled(&heading);
    heading.connect_visible_notify(ruled);
    // Title bar actions, spaced and labelled; the active instrument's
    // button carries the focus bar.
    let action = |label: &str, tooltip: &str| {
        let button = gtk::Button::with_label(label);
        button.add_css_class("kajo-action");
        button.set_focus_on_click(false);
        button.set_tooltip_text(Some(tooltip));
        header.pack_start(&button);
        button
    };
    let plugins = action("Plugins", "Loading plugins…");
    plugins.set_sensitive(false);
    let return_button = action(
        "Return",
        "What changed in this workspace since you last looked",
    );
    let graph = action("Git Graph", "Loading plugins…");
    graph.set_sensitive(false);
    let commands_button = gtk::Button::new();
    let commands = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    commands.append(&gtk::Label::new(Some("Commands")));
    let keycap = gtk::Label::new(Some(&palette_label()));
    keycap.add_css_class("kajo-keycap");
    keycap.set_valign(gtk::Align::Center);
    commands.append(&keycap);
    commands_button.set_child(Some(&commands));
    commands_button.add_css_class("kajo-action");
    commands_button.set_focus_on_click(false);
    commands_button.set_tooltip_text(Some(&format!(
        "Open the command palette ({})",
        palette_label()
    )));
    commands_button.update_property(&[gtk::accessible::Property::Label("Commands")]);
    header.pack_end(&commands_button);
    window.set_titlebar(Some(&header));
    let isolated = std::env::var_os("KAJO_DATA_DIR").is_some();
    root.append(&intro_line(
        data,
        intro_wanted(Some(data), isolated),
        &panel.status,
        hints,
        {
            let deck = deck.clone();
            move || deck.focus()
        },
    ));
    root.append(&panel.status);
    let shell = gtk::Overlay::new();
    shell.set_child(Some(&root));
    window.set_child(Some(&shell));
    let palette = palette::Palette::install(&shell, {
        let deck = deck.clone();
        move || deck.focus()
    });
    Chrome {
        deck,
        find_bar,
        pane_bar,
        controls: [commands_button, plugins, graph],
        return_button,
        palette,
    }
}

/// Open the Workshop window for this profile: `server` already owns its
/// publication socket, `path` is its workspace file and `data` its folder.
pub(crate) fn open(app: &gtk::Application, server: Server, path: PathBuf, data: PathBuf) {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Kajo")
        .default_width(900)
        .default_height(580)
        .build();
    window.set_icon_name(Some(APP_ID));
    let panel = Panel::build();
    let preferences = preferences(&data, &panel.status);
    let hints = KeyHints::default();
    let chrome = chrome(&window, &panel, preferences, &data, &hints);
    let (sender, receiver) = events::channel();
    let navigation = Navigator::new(&window, &chrome.deck, &panel.status, &data);
    let bench = Workbench(Rc::new(Inner {
        window: window.downgrade(),
        deck: chrome.deck.clone(),
        panel,
        state: RefCell::default(),
        data: data.clone(),
        navigation,
        find_bar: chrome.find_bar.clone(),
        sender: sender.clone(),
        running: Running::default(),
        returns: Returns {
            instrument: Instrument::new(&chrome.return_button),
            opened: RefCell::default(),
        },
    }));
    bench.deck.on_pane_focus({
        let (bar, pane_bar) = (Rc::downgrade(&chrome.find_bar), chrome.pane_bar.clone());
        move |terminal| {
            if let Some(bar) = bar.upgrade() {
                bar.pane_focused(terminal);
            }
            pane_bar();
        }
    });
    bench.record_exits();
    bench.wire_panel();
    events::serve_publications(server, path, data.clone(), sender);
    chrome.return_button.connect_clicked({
        let bench = bench.clone();
        move |_| bench.open_return()
    });
    let commands = gio::SimpleAction::new("commands", None);
    commands.connect_activate({
        let button = chrome.controls[0].clone();
        move |_, _| button.emit_clicked()
    });
    window.add_action(&commands);
    app.set_accels_for_action(
        "win.commands",
        &[&kajo::commands::palette_chord(kajo::commands::Platform::Linux).gtk_accelerator()],
    );
    let host = PluginHost {
        window: window.downgrade(),
        repo: bench.panel.repo.clone(),
        deck: bench.deck.clone(),
        status: bench.panel.status.clone(),
        plugins: Instrument::new(&chrome.controls[1]),
        graph: Instrument::new(&chrome.controls[2]),
        palette: chrome.palette.clone(),
        data,
        history: Rc::default(),
        hints,
    };
    wire_plugins(&window, &chrome.controls, &host, bench.commands());
    window.connect_close_request({
        let deck = bench.deck.clone();
        let confirm = Rc::new(Cell::new(None));
        move |window| {
            if confirm.get() == Some(true) || !deck.has_live_sessions() {
                deck.stop_observing_exits();
                return glib::Propagation::Proceed;
            }
            if confirm.replace(Some(false)).is_none() {
                let confirm = confirm.clone();
                let window = window.clone();
                glib::spawn_future_local(async move {
                    let dialog = gtk::MessageDialog::builder()
                        .transient_for(&window)
                        .modal(true)
                        .text("Close Kajo and its local terminal sessions?")
                        .buttons(gtk::ButtonsType::OkCancel)
                        .build();
                    let accepted = dialog.run_future().await == gtk::ResponseType::Ok;
                    dialog.close();
                    confirm.set(accepted.then_some(true));
                    if accepted {
                        window.close();
                    }
                });
            }
            glib::Propagation::Stop
        }
    });
    events::listen(&window, receiver, {
        let bench = bench.clone();
        move |event| bench.handle(event)
    });
    window.present();
    if let Err(error) = bench.deck.open_initial(&window, &bench.panel.status) {
        bench.panel.status.set_text(&safe(&error.to_string()));
    }
}

impl Workbench {
    fn window(&self) -> Option<gtk::ApplicationWindow> {
        self.window.upgrade()
    }

    fn status(&self, text: &str) {
        self.panel.status.set_text(&safe(text));
    }

    /// The worktree an action should use: the focused shell's, or the one
    /// selected in Workshop.
    fn worktree(&self) -> Option<String> {
        self.deck
            .active_worktree()
            .ok()
            .map(|(_, path)| path)
            .or_else(|| self.panel.repo.active_id().map(|id| id.to_string()))
    }

    /// Save each natural terminal exit in Return, a few at a time.
    fn record_exits(&self) {
        let data = self.data.clone();
        let status = self.panel.status.downgrade();
        let queued = Rc::new(Cell::new(0));
        self.deck.on_pane_exit(move |workspace, code| {
            if queued.get() >= 16 {
                if let Some(status) = status.upgrade() {
                    status.set_text("A terminal exit was not saved because Return is busy.");
                }
                return;
            }
            queued.set(queued.get() + 1);
            let (data, workspace, status, queued) = (
                data.clone(),
                workspace.to_owned(),
                status.clone(),
                queued.clone(),
            );
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || {
                    context::record_terminal_exit(&data, &workspace, code)
                })
                .await;
                queued.set(queued.get() - 1);
                if !matches!(result, Ok(Ok(()))) {
                    if let Some(status) = status.upgrade() {
                        status.set_text("A terminal exit could not be saved in Return.");
                    }
                }
            });
        });
    }

    /// Connect the Workshop panel's own controls.
    fn wire_panel(&self) {
        let panel = &self.panel;
        let escape = gtk::EventControllerKey::new();
        escape.set_propagation_phase(gtk::PropagationPhase::Capture);
        escape.connect_key_pressed({
            let bench = self.clone();
            move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    bench.dismiss();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            }
        });
        panel.layout.add_controller(escape);
        let wire = |button: &gtk::Button, run: fn(&Workbench)| {
            let bench = self.clone();
            button.connect_clicked(move |_| run(&bench));
        };
        wire(&panel.back, Workbench::dismiss);
        wire(&panel.add, Workbench::add_project);
        wire(&panel.register, Workbench::register_worktree);
        wire(&panel.open_selected, Workbench::open_selected_worktree);
        wire(&panel.inspect, Workbench::inspect_input);
        wire(&panel.paste, Workbench::paste_and_inspect);
        panel.name.connect_activate({
            let add = panel.add.clone();
            move |_| add.emit_clicked()
        });
        panel.entry.connect_activate({
            let inspect = panel.inspect.clone();
            move |_| inspect.emit_clicked()
        });
        panel.project.connect_changed({
            let bench = self.clone();
            move |project| {
                refresh_worktrees(
                    &bench.panel.repo,
                    &bench.state.borrow(),
                    project.active_id().as_deref(),
                    None,
                )
            }
        });
    }

    /// An event from the publication thread or background work.
    fn handle(&self, event: Event) {
        let panel = &self.panel;
        match event {
            Event::Ready(path, workspace) => {
                *self.state.borrow_mut() = State {
                    workspace,
                    path: Some(path),
                };
                refresh_projects(&panel.project, &self.state.borrow(), None);
                refresh_worktrees(
                    &panel.repo,
                    &self.state.borrow(),
                    panel.project.active_id().as_deref(),
                    None,
                );
            }
            Event::Attention(signal, receipt, ack) => {
                let result = self.deck.note_attention(signal, receipt);
                if result.is_ok() {
                    panel.status.set_text(
                        "A terminal requested attention. Press Ctrl+Shift+N to go there.",
                    );
                }
                let _ = ack.send(result);
            }
            Event::Present(view, pane, ack) => {
                panel.layout.set_visible(true);
                let origin = pane
                    .as_deref()
                    .and_then(|token| self.deck.pane(token))
                    .or_else(|| self.deck.active());
                panel.inspector.present(&view, origin.as_ref());
                self.status(&format!("Inspecting {}.", view.title));
                if let Some(ack) = ack {
                    let route = pane
                        .as_deref()
                        .and_then(|token| self.deck.publication_source(token));
                    let _ = ack.send((route, view));
                } else {
                    panel.inspect.set_sensitive(true);
                }
            }
            Event::Worktree(id, result) => {
                let result = result.and_then(|root| {
                    let mut next = self.state.borrow().workspace.clone();
                    next.register_worktree(&id, &root)?;
                    self.state.borrow_mut().save(next)?;
                    Ok(root)
                });
                match result {
                    Ok(root) => {
                        panel.project.set_active_id(Some(&id));
                        refresh_worktrees(
                            &panel.repo,
                            &self.state.borrow(),
                            Some(&id),
                            Some(&root),
                        );
                        panel.status.set_text("Workspace saved.");
                    }
                    Err(error) => self.status(&error.to_string()),
                }
                panel.register.set_sensitive(true);
            }
            Event::Status(error) => {
                self.status(&error);
                panel.inspect.set_sensitive(true);
            }
        }
    }

    fn dismiss(&self) {
        self.panel.dismiss(&self.deck);
    }

    fn toggle_workshop(&self) {
        if self.panel.layout.is_visible() {
            self.dismiss();
        } else {
            self.panel.layout.set_visible(true);
            self.deck.focus();
        }
    }

    fn add_project(&self) {
        let panel = &self.panel;
        let mut next = self.state.borrow().workspace.clone();
        let result = next.add_project(&panel.name.text()).and_then(|id| {
            self.state.borrow_mut().save(next)?;
            Ok(id)
        });
        match result {
            Ok(id) => {
                // Rebuilding a combo emits changed synchronously.
                refresh_projects(&panel.project, &self.state.borrow(), Some(&id));
                panel.name.set_text("");
                panel.status.set_text("Workspace saved.");
            }
            Err(error) => self.status(&error.to_string()),
        }
    }

    fn register_worktree(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let Some(id) = self.panel.project.active_id() else {
            self.panel.status.set_text("Create a project first.");
            return;
        };
        let dialog = gtk::FileChooserNative::new(
            Some("Register a Git worktree"),
            Some(&window),
            gtk::FileChooserAction::SelectFolder,
            Some("Register"),
            Some("Cancel"),
        );
        let (button, sender) = (self.panel.register.clone(), self.sender.clone());
        button.set_sensitive(false);
        glib::spawn_future_local(async move {
            if dialog.run_future().await == gtk::ResponseType::Accept {
                let path = dialog.file().and_then(|file| file.path());
                let id = id.to_string();
                thread::spawn(move || {
                    let result = path
                        .ok_or_else(|| Error::new("Select a local worktree."))
                        .and_then(|path| resolve_worktree(&path));
                    let _ = sender.send(Event::Worktree(id, result));
                });
            } else {
                button.set_sensitive(true);
            }
            dialog.destroy();
        });
    }

    fn open_selected_worktree(&self) {
        let Some(path) = self.panel.repo.active_id() else {
            self.panel
                .status
                .set_text("Select a registered worktree first.");
            return;
        };
        let navigation = self.navigation.clone();
        glib::spawn_future_local(async move {
            navigation.open_folder(PathBuf::from(path), true).await;
        });
    }

    /// Choose a folder and open a shell there; `worktree` requires a Git worktree.
    fn open_folder_shell(&self, worktree: bool) {
        let Some(window) = self.window() else {
            return;
        };
        let bench = self.clone();
        glib::spawn_future_local(async move {
            if let Some(path) = choose_path(&window, true).await {
                bench.navigation.open_folder(path, worktree).await;
            } else {
                bench.deck.focus();
            }
        });
    }

    fn new_shell(&self) {
        if let Some(window) = self.window() {
            if let Err(error) = self.deck.open_here(&window, &self.panel.status) {
                self.status(&error.to_string());
            }
        }
    }

    fn split(&self, stacked: bool) {
        if let Some(window) = self.window() {
            if let Err(error) = self.deck.split(&window, &self.panel.status, stacked) {
                self.status(&error.to_string());
            }
        }
    }

    fn rename_tab(&self) {
        if let Some(window) = self.window() {
            self.deck.rename_tab(&window);
        }
    }

    fn terminal_settings(&self) {
        if let Some(window) = self.window() {
            terminal_settings::open(&window, self.deck.clone(), self.data.clone());
        }
    }

    /// Open the find bar, or with a direction step to the next match.
    fn find(&self, direction: Option<bool>) {
        match direction {
            Some(forward) if self.find_bar.is_open() => self.find_bar.find(forward),
            _ => {
                if let Some(terminal) = self.deck.active() {
                    self.find_bar.open(terminal);
                }
            }
        }
    }

    fn next_attention(&self) {
        match self.deck.next_attention() {
            Some(reason) => self.status(&format!("Attention: {reason}")),
            None => self
                .panel
                .status
                .set_text("No tabs have requested attention."),
        }
        self.deck.focus();
    }

    fn start_agent(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let active = || self.deck.active_worktree().ok().map(|(_, path)| path);
        let worktree = if self.panel.layout.is_visible() {
            self.panel
                .repo
                .active_id()
                .map(|id| id.to_string())
                .or_else(active)
        } else {
            active().or_else(|| self.panel.repo.active_id().map(|id| id.to_string()))
        };
        if self.running.agent.replace(true) {
            return;
        }
        let bench = self.clone();
        glib::spawn_future_local(async move {
            let worktree = match worktree {
                Some(path) => Some(path),
                None => choose_path(&window, true)
                    .await
                    .and_then(|path| path.into_os_string().into_string().ok()),
            };
            if let Some(worktree) = worktree {
                if let Err(error) =
                    launch_agent(&window, &bench.deck, worktree, &bench.panel.status).await
                {
                    bench.status(&error.to_string());
                }
            }
            bench.deck.focus();
            bench.running.agent.set(false);
        });
    }

    fn review_changes(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let terminal = self.deck.active();
        let directory = self
            .deck
            .active_worktree()
            .ok()
            .map(|(_, path)| PathBuf::from(path));
        if self.running.review.replace(true) {
            return;
        }
        let bench = self.clone();
        glib::spawn_future_local(async move {
            let directory = if directory.is_some() {
                directory
            } else {
                choose_path(&window, true).await
            };
            if let Some(directory) = directory {
                let result = gio::spawn_blocking(move || worktree_changes(&directory)).await;
                if bench.deck.active() == terminal {
                    bench.panel.show(result, terminal.as_ref());
                }
            }
            bench.deck.focus();
            bench.running.review.set(false);
        });
    }

    /// Inspect the Git commit selected in the focused terminal, after asking.
    fn inspect_commit(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let selected = match self.deck.selected_commit() {
            Ok(selected) => selected,
            Err(error) => {
                self.status(&error.to_string());
                return;
            }
        };
        if self.running.commit.replace(true) {
            return;
        }
        let bench = self.clone();
        glib::spawn_future_local(async move {
            let dialog = gtk::MessageDialog::builder()
                .transient_for(&window)
                .modal(true)
                .text(format!("Inspect commit {} locally?", selected.hash))
                .secondary_text(format!(
                    "Worktree: {}\nNo terminal command will be run.",
                    selected.worktree
                ))
                .buttons(gtk::ButtonsType::OkCancel)
                .build();
            let confirmed = dialog.run_future().await == gtk::ResponseType::Ok;
            dialog.close();
            let deck = &bench.deck;
            if confirmed && deck.is_active(&selected.terminal) {
                let request =
                    Request::new(Selection::Commit, selected.hash, Some(selected.worktree));
                let result = gio::spawn_blocking(move || inspect(&request)).await;
                if deck.is_active(&selected.terminal) {
                    match result {
                        Ok(Ok(view)) => {
                            bench.panel.layout.set_visible(true);
                            bench
                                .panel
                                .inspector
                                .present(&view, Some(&selected.terminal));
                            bench.status(&format!("Inspecting {}.", view.title));
                        }
                        Ok(Err(error)) => bench.status(&error.to_string()),
                        Err(_) => bench.panel.status.set_text("Inspection failed."),
                    }
                }
            }
            if deck.is_active(&selected.terminal) {
                deck.focus();
            }
            bench.running.commit.set(false);
        });
    }

    /// Inspect what was typed in the panel: a commit, a path or JSON.
    fn inspect_input(&self) {
        let panel = &self.panel;
        if !panel.inspect.is_sensitive() {
            return;
        }
        let selection = match panel.kind.active() {
            Some(1) => Selection::Path,
            Some(2) => Selection::Json,
            _ => Selection::Commit,
        };
        let mut request = Request::new(
            selection,
            panel.entry.text().to_string(),
            panel.repo.active_id().map(|id| id.to_string()),
        );
        request.pane = self.deck.pane_token();
        let sender = self.sender.clone();
        panel.status.set_text("Inspecting…");
        panel.inspect.set_sensitive(false);
        thread::spawn(move || {
            let result = match inspect(&request) {
                Ok(view) => Event::Present(view, request.pane, None),
                Err(error) => Event::Status(error.to_string()),
            };
            let _ = sender.send(result);
        });
    }

    fn paste_and_inspect(&self) {
        let bench = self.clone();
        self.panel
            .paste
            .clipboard()
            .read_text_async(None::<&gio::Cancellable>, move |result| match result {
                Ok(Some(value)) => {
                    bench.panel.entry.set_text(&value);
                    bench.panel.inspect.emit_clicked();
                }
                Ok(None) => bench
                    .panel
                    .status
                    .set_text("The clipboard contains no text."),
                Err(error) => bench.status(&error.to_string()),
            });
    }

    fn open_file(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let origin = self.deck.active();
        let bench = self.clone();
        glib::spawn_future_local(async move {
            if let Some(path) = choose_path(&window, false).await {
                let result = gio::spawn_blocking(move || preview_file(&path, None)).await;
                bench.panel.show(result, origin.as_ref());
            }
            bench.deck.focus();
        });
    }

    /// Preview the `path:line` selected in a worktree terminal, after asking.
    fn open_file_reference(&self) {
        let Ok((terminal, root)) = self.deck.active_worktree() else {
            self.panel
                .status
                .set_text("Open a worktree shell before resolving a terminal reference.");
            return;
        };
        let Some(reference) = terminal
            .text_selected(vte::Format::Text)
            .filter(|text| !text.is_empty() && text.len() <= 4096)
        else {
            self.panel
                .status
                .set_text("Select a file path or path:line in the terminal first.");
            return;
        };
        let Some(window) = self.window() else {
            return;
        };
        let reference = reference.to_string();
        let bench = self.clone();
        glib::spawn_future_local(async move {
            let dialog = gtk::MessageDialog::builder()
                .transient_for(&window)
                .modal(true)
                .text("Open a local file reference?")
                .secondary_text(format!("{reference}\n\nResolve inside: {root}"))
                .buttons(gtk::ButtonsType::OkCancel)
                .build();
            let accept = dialog.run_future().await == gtk::ResponseType::Ok;
            dialog.close();
            if accept && bench.deck.is_active(&terminal) {
                let result =
                    gio::spawn_blocking(move || preview_file(Path::new(&root), Some(&reference)))
                        .await;
                if bench.deck.is_active(&terminal) {
                    bench.panel.show(result, Some(&terminal));
                }
            }
            bench.deck.focus();
        });
    }

    /// Show what Ohjaa, Vessa or Sykli reports for the current worktree.
    fn run_tool(&self, tool: ToolView) {
        let Some(window) = self.window() else {
            return;
        };
        let (program, _) = tool.command();
        let Some(executable) = local_tool(program) else {
            self.status(&format!(
                "{program} isn’t installed or isn’t on Kajo’s PATH."
            ));
            return;
        };
        let path = self.worktree().map(PathBuf::from);
        let origin = self.deck.active();
        let bench = self.clone();
        glib::spawn_future_local(async move {
            let directory = if matches!(tool, ToolView::Vessa) {
                std::env::var_os("HOME").map(PathBuf::from)
            } else if path.is_some() {
                path
            } else {
                choose_path(&window, true).await
            };
            if let Some(directory) = directory {
                bench.panel.status.set_text("Working…");
                let result = gio::spawn_blocking(move || tool.read(&executable, &directory)).await;
                bench.panel.show(result, origin.as_ref());
            }
            bench.deck.focus();
        });
    }

    /// Show Toimija's sessions for every worktree Kajo knows about.
    fn agent_sessions(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let Some(executable) = local_tool("toimija") else {
            self.panel
                .status
                .set_text("Toimija isn’t installed or isn’t on Kajo’s PATH.");
            return;
        };
        let mut roots: Vec<String> = self
            .deck
            .active_worktree()
            .ok()
            .map(|(_, path)| path)
            .into_iter()
            .chain(self.panel.repo.active_id().map(|id| id.to_string()))
            .collect();
        roots.extend(self.deck.worktree_paths());
        roots.extend(
            self.state
                .borrow()
                .workspace
                .projects
                .iter()
                .flat_map(|project| project.repositories.iter().cloned()),
        );
        if self.running.sessions.replace(true) {
            return;
        }
        let bench = self.clone();
        glib::spawn_future_local(async move {
            if roots.is_empty() {
                roots.extend(
                    choose_path(&window, true)
                        .await
                        .and_then(|path| path.into_os_string().into_string().ok()),
                );
            }
            if !roots.is_empty() {
                loop {
                    bench.panel.status.set_text("Looking up Toimija sessions…");
                    let (paths, path) = (roots.clone(), executable.clone());
                    match gio::spawn_blocking(move || work_sessions(&path, &paths)).await {
                        Ok(Ok(report)) => {
                            bench.panel.status.set_text("");
                            if !show_sessions(&window, &bench.deck, &report).await {
                                break;
                            }
                        }
                        Ok(Err(error)) => {
                            bench.status(&error.to_string());
                            break;
                        }
                        Err(_) => {
                            bench
                                .panel
                                .status
                                .set_text("The session lookup could not finish.");
                            break;
                        }
                    }
                }
            }
            bench.deck.focus();
            bench.running.sessions.set(false);
        });
    }

    /// Open Return for the focused shell's workspace, or bring it forward.
    fn open_return(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let deck = &self.deck;
        let Some((workspace, origin)) = deck.active_workspace().zip(deck.active()) else {
            self.panel
                .status
                .set_text("Open a terminal to review its workspace in Return.");
            return;
        };
        if let Some((root, previous)) = self.returns.opened.borrow().as_ref() {
            if let Some(previous) = previous.upgrade() {
                if root == &workspace {
                    previous.present();
                    return;
                }
                previous.close();
            }
        }
        let (close_deck, close_origin) = (deck.clone(), origin.downgrade());
        let close_workspace = workspace.clone();
        let evidence_origin = origin.downgrade();
        let evidence = self.clone();
        let live_deck = deck.clone();
        let live_workspace = workspace.clone();
        let live_status = self.panel.status.clone();
        let dismiss_deck = deck.clone();
        let dismiss_workspace = workspace.clone();
        let return_window = return_pane::open(
            &window,
            self.data.clone(),
            workspace.clone(),
            move |view| {
                let origin = evidence_origin
                    .upgrade()
                    .filter(|terminal| terminal.parent().is_some());
                evidence.panel.inspector.present(&view, origin.as_ref());
                evidence.panel.layout.set_visible(true);
                evidence
                    .panel
                    .status
                    .set_text("Showing a saved tool publication.");
            },
            move || {
                live_deck
                    .live_workspace_panes(&live_workspace)
                    .into_iter()
                    .map(|(terminal, source_id, title)| {
                        let terminal = terminal.downgrade();
                        let (deck, workspace, status) = (
                            live_deck.clone(),
                            live_workspace.clone(),
                            live_status.clone(),
                        );
                        return_pane::LiveShell {
                            title,
                            source_id,
                            focus: Rc::new(move || {
                                if terminal.upgrade().is_some_and(|terminal| {
                                    deck.focus_live_workspace_pane(&terminal, &workspace)
                                }) {
                                    true
                                } else {
                                    status.set_text("That terminal is no longer live.");
                                    false
                                }
                            }),
                        }
                    })
                    .collect()
            },
            move |source| dismiss_deck.dismiss_attention(&dismiss_workspace, source),
            move || {
                if close_deck.active_workspace().as_deref() != Some(&close_workspace) {
                    return;
                }
                if !close_origin
                    .upgrade()
                    .is_some_and(|origin| close_deck.activate(&origin))
                {
                    close_deck.focus();
                }
            },
        );
        return_window.add_css_class("kajo-instrument");
        self.returns.instrument.track(&return_window);
        self.returns
            .opened
            .replace(Some((workspace, return_window.downgrade())));
    }

    /// The built-in commands this desktop implements, for the palette and
    /// the registry; plugins join them in `wire_plugins`.
    fn commands(&self) -> Vec<palette::Entry> {
        let run = |title: &str, detail: &str, action: fn(&Workbench)| {
            let bench = self.clone();
            palette::Entry::new(title, detail, move || action(&bench))
        };
        let with = |title: &str, detail: &str, action: Rc<dyn Fn(&Workbench)>| {
            let bench = self.clone();
            palette::Entry::new(title, detail, move || action(&bench))
        };
        let mut entries = vec![run(
            "New Shell",
            "Start another shell in the current local directory when available",
            Workbench::new_shell,
        )];
        entries.extend(self.navigation.commands());
        entries.extend([
            run(
                "Open Selected Worktree",
                "Use the registered worktree selected in Workshop",
                Workbench::open_selected_worktree,
            ),
            run(
                "Start Agent",
                "Codex or Claude Code via Toimija",
                Workbench::start_agent,
            ),
            run(
                "Next Attention",
                "Jump to a marked terminal",
                Workbench::next_attention,
            ),
            run(
                "Review Changes",
                "Staged and unstaged Git diff",
                Workbench::review_changes,
            ),
            run(
                "Open File",
                "Preview a local UTF-8 file",
                Workbench::open_file,
            ),
            run(
                "Inspect Commit",
                "Resolve the selected Git commit",
                Workbench::inspect_commit,
            ),
        ]);
        entries.extend([
            run(
                "Return",
                "Review attention, changes, tool publications and notes for this workspace",
                Workbench::open_return,
            ),
            run(
                "Terminal Settings",
                "Configure the font, theme, scrollback and shell",
                Workbench::terminal_settings,
            ),
            run(
                "Workshop",
                "Projects and registered worktrees",
                Workbench::toggle_workshop,
            ),
            run(
                "Back to Terminal",
                "Dismiss the inspector",
                Workbench::dismiss,
            ),
            run(
                "Agent Sessions",
                "Toimija · Who’s working, why, and where",
                Workbench::agent_sessions,
            ),
        ]);
        for (title, forward) in [("Next Tab", true), ("Previous Tab", false)] {
            entries.push(with(
                title,
                "Switch live terminal tabs",
                Rc::new(move |bench| bench.deck.cycle(forward)),
            ));
        }
        entries.push(run(
            "Rename Tab",
            "Name the active tab; leave it blank to use the shell title",
            Workbench::rename_tab,
        ));
        for (title, direction) in [
            ("Find in Terminal", None),
            ("Next Match", Some(true)),
            ("Previous Match", Some(false)),
        ] {
            entries.push(with(
                title,
                "Search the active tab’s scrollback",
                Rc::new(move |bench| bench.find(direction)),
            ));
        }
        for (title, step) in [
            ("Increase Text Size", Some(1)),
            ("Decrease Text Size", Some(-1)),
            ("Reset Text Size", None),
        ] {
            entries.push(with(
                title,
                "Change text size in the active terminal",
                Rc::new(move |bench| bench.deck.zoom(step)),
            ));
        }
        for (title, detail, worktree) in [
            (
                "Open Directory Shell",
                "Choose any local folder as the starting workspace",
                false,
            ),
            ("Open Worktree Shell", "Choose a Git worktree", true),
        ] {
            entries.push(with(
                title,
                detail,
                Rc::new(move |bench| bench.open_folder_shell(worktree)),
            ));
        }
        entries.push(run(
            "Open File Reference",
            "Resolve selected path:line in this tab",
            Workbench::open_file_reference,
        ));
        for (title, detail, tool) in [
            (
                "Ohjaa · Briefing",
                "Accepted knowledge for a worktree",
                ToolView::Ohjaa,
            ),
            (
                "Vessa · Token Usage",
                "Local recorded usage by UTC day",
                ToolView::Vessa,
            ),
            (
                "Sykli · Proof Status",
                "Read local proof and review status",
                ToolView::Sykli,
            ),
        ] {
            entries.push(with(
                title,
                detail,
                Rc::new(move |bench| bench.run_tool(tool)),
            ));
        }
        for (title, detail, stacked) in [
            (
                "Split Terminal",
                "Open a second shell alongside the active pane",
                false,
            ),
            (
                "Split Terminal Below",
                "Open a second shell below the active pane",
                true,
            ),
        ] {
            entries.push(with(
                title,
                detail,
                Rc::new(move |bench| bench.split(stacked)),
            ));
        }
        for (title, offset) in [("Move Tab Left", -1), ("Move Tab Right", 1)] {
            entries.push(with(
                title,
                "Move the active tab without restarting its shells",
                Rc::new(move |bench| bench.deck.move_tab(offset)),
            ));
        }
        for (title, run) in [
            ("Focus Other Pane", Deck::focus_other as fn(&Deck)),
            ("Close Pane", Deck::close_active as fn(&Deck)),
        ] {
            entries.push(with(
                title,
                "In the active tab",
                Rc::new(move |bench| run(&bench.deck)),
            ));
        }
        for (title, amount) in [("Widen Pane", 48), ("Narrow Pane", -48)] {
            entries.push(with(
                title,
                "Move the terminal divider",
                Rc::new(move |bench| bench.deck.resize_pane(amount)),
            ));
        }
        entries
    }
}
