//! The Workshop window: a terminal deck with a title bar, the Workshop side
//! panel and the command palette. `Workshop` holds the handles every action
//! needs, and each action is one of its methods.

use crate::actions::{run_shortcuts_on_every_layout, wire_plugins};
use crate::agents::{launch_agent, local_tool, show_sessions};
use crate::events::{self, Event, EventSender};
use crate::hints::{bottom_line, intro_wanted, palette_label, KeyHints};
use crate::palette;
#[cfg(feature = "ghostty-pane")]
use crate::places::{self, Place};
use crate::plugin_host::PluginHost;
use crate::return_pane;
use crate::terminal::Deck;
use crate::terminal_find::FindBar;
use crate::terminal_settings;
use crate::ui::{choose_path, mark_active_pane, offer_new_shell, safe, style_window, Instrument};
use crate::workshop_panel::{refresh_projects, refresh_worktrees, Panel};
use crate::workspace_navigation::Navigator;
use crate::workspace_state::State;
use gtk::{gio, glib, prelude::*};
use kajo::deck::PaneId;
use kajo::preferences::Preferences;
use kajo::side::{Open, Side};
use kajo::workbench::{preview_file, work_sessions};
use kajo::{
    context, inspect, resolve_worktree, transport::Server, worktree_changes, Error, Request,
    Result, Selection, ViewData,
};
use std::{
    cell::{Cell, RefCell},
    ops::Deref,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    thread,
};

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
    side: RefCell<Side<Arc<ViewData>>>,
    /// The opening the inspector shows, so its tree stays as you left it.
    drawn: Cell<u64>,
}

/// The handles every Workshop action needs. Cloning is cheap.
#[derive(Clone)]
pub(crate) struct Workshop(Rc<Inner>);

impl Deref for Workshop {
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
    /// Commands and Plugins.
    controls: [gtk::Button; 2],
    /// The buttons of pinned plugin commands.
    pinned: gtk::Box,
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
    let surface = gtk::Overlay::new();
    surface.set_child(Some(&deck.widget));
    let find_bar = FindBar::install(&surface, &deck.widget);
    let pane_bar = mark_active_pane(&surface, &deck);
    offer_new_shell(&surface, &deck.widget);
    panel.layout.set_visible(false);
    root.append(&panel.beside(&surface));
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
    // Pinned plugin commands, filled when plugins load.
    let pinned = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    header.pack_start(&pinned);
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
    root.append(&bottom_line(
        data,
        intro_wanted(Some(data), isolated),
        &panel.status,
        hints,
        {
            let deck = deck.clone();
            move || deck.focus()
        },
    ));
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
        controls: [commands_button, plugins],
        pinned,
        return_button,
        palette,
    }
}

/// Open the Workshop window for this profile: `server` already owns its
/// publication socket, `path` is its workspace file and `data` its folder.
#[allow(deprecated)]
pub(crate) fn open(
    app: &gtk::Application,
    server: Server,
    path: PathBuf,
    data: PathBuf,
) -> PluginHost {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Kajo")
        .default_width(900)
        .default_height(580)
        .build();
    window.set_icon_name(Some(APP_ID));
    run_shortcuts_on_every_layout(app, &window);
    let panel = Panel::build();
    let preferences = preferences(&data, &panel.status);
    let hints = KeyHints::default();
    let chrome = chrome(&window, &panel, preferences, &data, &hints);
    let (sender, receiver) = events::channel();
    let navigation = Navigator::new(&window, &chrome.deck, &panel.status, &data);
    let bench = Workshop(Rc::new(Inner {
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
        side: RefCell::default(),
        drawn: Cell::default(),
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
    #[cfg(feature = "ghostty-pane")]
    bench.open_places();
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
        bench: bench.clone(),
        plugins: Instrument::new(&chrome.controls[1]),
        palette: chrome.palette.clone(),
        pinned: Rc::default(),
        hints,
    };
    wire_plugins(
        &window,
        &chrome.controls,
        &chrome.pinned,
        &host,
        bench.commands(&chrome.palette),
    );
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
    #[cfg(feature = "ghostty-pane")]
    bench.mention_lasting_shells();
    host
}

impl Workshop {
    pub(crate) fn window(&self) -> Option<gtk::ApplicationWindow> {
        self.window.upgrade()
    }

    pub(crate) fn data(&self) -> &Path {
        &self.data
    }

    fn status(&self, text: &str) {
        self.panel.status.set_text(&safe(text));
    }

    /// Show what was clicked on in the output. Nothing that it names is run.
    #[cfg(feature = "ghostty-pane")]
    fn open_places(&self) {
        let (status, bench) = (self.panel.status.downgrade(), Rc::downgrade(&self.0));
        self.deck.on_pane_open(move |pane, place| {
            let Some(bench) = bench.upgrade().map(Workshop) else {
                return;
            };
            let status = status.clone();
            glib::spawn_future_local(async move {
                let window = bench.window();
                let outside =
                    |path: &Path| gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
                let failed = match place {
                    Place::Commit { id, directory } => {
                        let request = Request::new(Selection::Commit, id, Some(directory));
                        let result = gio::spawn_blocking(move || inspect(&request)).await;
                        bench.show_result(result, Some(pane));
                        None
                    }
                    Place::Folder(path) => {
                        outside(&path).launch_future(window.as_ref()).await.err()
                    }
                    Place::File(path, at) => {
                        let file = path.clone();
                        let view = gio::spawn_blocking(move || places::preview(&file, at)).await;
                        if matches!(view, Ok(Ok(_))) {
                            bench.show_result(view, Some(pane));
                            None
                        } else {
                            // A picture, or too long to read here: show where it is.
                            let folder = outside(&path);
                            (folder.open_containing_folder_future(window.as_ref()).await).err()
                        }
                    }
                };
                if let (Some(error), Some(status)) = (failed, status.upgrade()) {
                    status.set_text(&format!("Could not open it: {error}"));
                }
            });
        });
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
    #[allow(deprecated)]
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
        let wire = |button: &gtk::Button, run: fn(&Workshop)| {
            let bench = self.clone();
            button.connect_clicked(move |_| run(&bench));
        };
        wire(&panel.back, Workshop::dismiss);
        wire(&panel.add, Workshop::add_project);
        wire(&panel.register, Workshop::register_worktree);
        wire(&panel.open_selected, Workshop::open_selected_worktree);
        wire(&panel.inspect, Workshop::inspect_input);
        wire(&panel.paste, Workshop::paste_and_inspect);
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
    #[allow(deprecated)]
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
            Event::ReviewOrigin(signal, receipt, ack) => {
                let _ = ack.send(self.deck.attention_route(&signal, &receipt));
            }
            Event::Publish(view, pane, ack) => {
                let title = view.title.clone();
                let message = self.deck.ask(|deck| {
                    let mut side = self.side.borrow_mut();
                    side.publish(deck, view, &title, pane.as_deref())
                });
                self.draw(Some(message));
                let route = pane
                    .as_deref()
                    .and_then(|token| self.deck.publication_source(token));
                let _ = ack.send(route);
            }
            Event::Show(view, pane) => {
                self.show(view, pane);
                panel.inspect.set_sensitive(true);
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

    /// Draw what is open beside the terminals. The panel holds both
    /// Workshop's controls and the last result.
    fn draw(&self, message: Option<String>) {
        let (open, result) = {
            let side = self.side.borrow();
            let new = self.drawn.replace(side.opening()) != side.opening();
            let result = match side.open() {
                Some(Open::Result { result, .. }) if new => Some(result.clone()),
                _ => None,
            };
            (side.open().is_some(), result)
        };
        if let Some(result) = result {
            self.panel.inspector.present(&result);
        }
        self.panel.layout.set_visible(open);
        if let Some(message) = message {
            self.status(&message);
        }
    }

    /// Show a view the person asked for, opened from `pane`.
    fn show(&self, view: Arc<ViewData>, pane: Option<PaneId>) {
        let title = view.title.clone();
        let message = self.side.borrow_mut().show(view, &title, pane);
        self.draw(Some(message));
    }

    /// Show a finished view, or say why there is none.
    fn show_result(&self, result: thread::Result<Result<ViewData>>, pane: Option<PaneId>) {
        match result {
            Ok(Ok(view)) => self.show(view.into(), pane),
            Ok(Err(error)) => self.status(&error.to_string()),
            Err(_) => self.status("The command could not finish."),
        }
    }

    /// Published results wait while `window`, a view in a window of its own, is open.
    pub(crate) fn hold_results_for(&self, window: &gtk::Window) {
        self.side.borrow_mut().window_opened();
        let bench = self.clone();
        window.connect_destroy(move |_| {
            let message = bench.side.borrow_mut().window_closed();
            if bench.window().is_some() {
                bench.draw(message);
            }
        });
    }

    /// Close what is open beside the terminals and go back to its pane. A
    /// result that waited takes its place.
    fn dismiss(&self) {
        let closed = self.deck.ask(|deck| self.side.borrow_mut().close(deck));
        self.draw(closed.message);
        if !closed
            .back
            .is_some_and(|pane| self.deck.activate_pane(pane))
        {
            self.deck.focus();
        }
    }

    fn toggle_workshop(&self) {
        if self.side.borrow().open().is_some() {
            self.dismiss();
        } else {
            self.side.borrow_mut().open_workshop();
            self.draw(None);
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

    #[allow(deprecated)]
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

    #[allow(deprecated)]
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

    #[cfg(feature = "ghostty-pane")]
    fn new_vte_shell(&self) {
        if let Some(window) = self.window() {
            if let Err(error) = self.deck.open_vte(&window, &self.panel.status) {
                self.status(&error.to_string());
            }
        }
    }

    /// Start a shell that goes on running when its tab or Kajo closes.
    #[cfg(feature = "ghostty-pane")]
    fn new_lasting_shell(&self) {
        use kajo::lasting;
        let (open, program) = match self
            .deck
            .here()
            .and_then(|open| Ok((open, self.deck.shell()?)))
        {
            Ok(found) => found,
            Err(error) => return self.status(&error.to_string()),
        };
        self.status("Starting a lasting shell…");
        let bench = self.clone();
        glib::spawn_future_local(async move {
            let directory = open.directory.clone();
            let name = lasting::name_for(&directory);
            // It keeps these from now on, also for other windows and devices.
            let settings = bench.deck.preferences();
            let started = {
                let name = name.clone();
                gio::spawn_blocking(move || {
                    let (lines, unset) = (settings.scrollback_lines, &settings.lasting_unset);
                    lasting::create(&lasting::host()?, &program, &name, &directory, lines, unset)
                })
                .await
                .unwrap_or_else(|_| Err(kajo::Error::new("Could not start the shell.")))
            };
            bench.open_lasting(started.map(|handle| (handle, name)), open);
        });
    }

    #[cfg(feature = "ghostty-pane")]
    fn open_lasting(&self, shell: kajo::Result<(String, String)>, open: kajo::deck::Open) {
        let Some(window) = self.window() else {
            return;
        };
        let opened = shell.and_then(|(handle, name)| {
            let status = &self.panel.status;
            self.deck
                .open_lasting(&window, status, (handle, &name), open)
        });
        self.status(&opened.map_or_else(|error| error.to_string(), |()| String::new()));
    }

    /// Choose one of the lasting shells to open in a tab.
    #[cfg(feature = "ghostty-pane")]
    fn choose_lasting_shell(&self, palette: &Rc<palette::Palette>) {
        use kajo::lasting::{self, State};
        let mode = palette::Mode::LastingShells;
        let token = palette.show_loading(mode, Vec::new(), None, "Looking for lasting shells…");
        let (bench, palette) = (self.clone(), palette.clone());
        glib::spawn_future_local(async move {
            let found = gio::spawn_blocking(|| lasting::list(&lasting::host()?))
                .await
                .unwrap_or_else(|_| Err(kajo::Error::new("Could not list lasting shells.")));
            let found = match found {
                Ok(found) if !found.shells.is_empty() => found,
                other => {
                    palette.dismiss();
                    return bench.status(&match other {
                        Err(error) => error.to_string(),
                        Ok(found) if found.unclear > 0 => {
                            "Kajo could not read its lasting shells. They may still be running."
                                .into()
                        }
                        Ok(_) => "No lasting shells are running.".into(),
                    });
                }
            };
            let entries = found.shells.into_iter().map(|shell| {
                let state = match (shell.state, shell.in_use) {
                    (State::Ended, _) => "ended",
                    (State::Running, true) => "open now",
                    (State::Running, false) => "running",
                };
                let detail = safe(&format!("{state} · {}", shell.directory));
                let (id, title) = (shell.handle.clone(), safe(&shell.name));
                let bench = bench.clone();
                palette::Entry::new(&title, &detail, move || {
                    bench.return_to_lasting(shell.clone());
                })
                .choice(&id)
            });
            palette.fill(token, entries.collect());
        });
    }

    #[cfg(feature = "ghostty-pane")]
    fn return_to_lasting(&self, shell: kajo::lasting::Shell) {
        if self.deck.show_lasting(&shell.handle) {
            return;
        }
        let bench = self.clone();
        glib::spawn_future_local(async move {
            let directory = shell.directory.clone();
            let worktree =
                gio::spawn_blocking(move || kajo::resolve_worktree(Path::new(&directory)).ok())
                    .await
                    .ok()
                    .flatten();
            let open = kajo::deck::Open {
                directory: shell.directory,
                worktree,
                ..Default::default()
            };
            bench.open_lasting(Ok((shell.handle, shell.name)), open);
        });
    }

    /// Say so when shells outlived the last window.
    #[cfg(feature = "ghostty-pane")]
    fn mention_lasting_shells(&self) {
        use kajo::lasting;
        let bench = self.clone();
        glib::spawn_future_local(async move {
            let found = gio::spawn_blocking(|| lasting::list(&lasting::host()?)).await;
            let Ok(Ok(found)) = found else {
                return;
            };
            let waiting = found.shells.iter().filter(|shell| !shell.in_use).count();
            if waiting > 0 && bench.panel.status.text().is_empty() {
                bench.status(&match waiting {
                    1 => "1 lasting shell is waiting: Open Lasting Shell.".into(),
                    count => format!("{count} lasting shells are waiting: Open Lasting Shell."),
                });
            }
        });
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
            self.deck.rename_tab(window.upcast_ref());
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
                    let search = self.deck.searcher(&terminal);
                    self.find_bar.open(&terminal, search);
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

    #[allow(deprecated)]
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
                    let pane = terminal.and_then(|terminal| bench.deck.pane_id(&terminal));
                    bench.show_result(result, pane);
                }
            }
            bench.deck.focus();
            bench.running.review.set(false);
        });
    }

    /// Inspect the Git commit selected in the focused terminal, after asking.
    #[allow(deprecated)]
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
                    bench.show_result(result, deck.pane_id(&selected.terminal));
                }
            }
            if deck.is_active(&selected.terminal) {
                deck.focus();
            }
            bench.running.commit.set(false);
        });
    }

    /// Inspect what was typed in the panel: a commit, a path or JSON.
    #[allow(deprecated)]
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
        let request = Request::new(
            selection,
            panel.entry.text().to_string(),
            panel.repo.active_id().map(|id| id.to_string()),
        );
        let pane = self
            .deck
            .active()
            .and_then(|terminal| self.deck.pane_id(&terminal));
        let sender = self.sender.clone();
        panel.status.set_text("Inspecting…");
        panel.inspect.set_sensitive(false);
        thread::spawn(move || {
            let result = match inspect(&request) {
                Ok(view) => Event::Show(view.into(), pane),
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
                let pane = origin.and_then(|terminal| bench.deck.pane_id(&terminal));
                bench.show_result(result, pane);
            }
            bench.deck.focus();
        });
    }

    /// Preview the `path:line` selected in a worktree terminal, after asking.
    #[allow(deprecated)]
    fn open_file_reference(&self) {
        let Ok((terminal, root)) = self.deck.active_worktree() else {
            self.panel
                .status
                .set_text("Open a worktree shell before resolving a terminal reference.");
            return;
        };
        let Some(reference) = (self.deck.selected_text(&terminal))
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
                    bench.show_result(result, bench.deck.pane_id(&terminal));
                }
            }
            bench.deck.focus();
        });
    }

    /// Show Toimija's sessions for every worktree Kajo knows about.
    #[allow(deprecated)]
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
        let previous = self
            .returns
            .opened
            .take()
            .and_then(|(root, window)| Some((root, window.upgrade()?)));
        if let Some((root, window)) = &previous {
            if root == &workspace {
                window.present();
                self.returns
                    .opened
                    .replace(Some((workspace, window.downgrade())));
                return;
            }
        }
        let (close_deck, close_origin) = (deck.clone(), origin.downgrade());
        let close_workspace = workspace.clone();
        let evidence_origin = deck.pane_id(&origin);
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
            move |view| evidence.show(view.into(), evidence_origin),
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
        self.hold_results_for(&return_window);
        self.returns
            .opened
            .replace(Some((workspace, return_window.downgrade())));
        // Only now, so a waiting result does not appear between the two.
        if let Some((_, previous)) = previous {
            previous.close();
        }
    }

    /// The built-in commands this desktop implements, for the palette and
    /// the registry; plugins and Git Graph join them in `wire_plugins`.
    fn commands(&self, palette: &Rc<palette::Palette>) -> Vec<palette::Entry> {
        #[cfg(not(feature = "ghostty-pane"))]
        let _ = palette;
        let mut entries: Vec<palette::Entry> = command_table()
            .into_iter()
            .map(|(id, action)| {
                let bench = self.clone();
                palette::Entry::command(id, move || action(&bench))
            })
            .collect();
        entries.extend(self.navigation.commands());
        #[cfg(feature = "ghostty-pane")]
        entries.extend(self.ghostty_commands(palette));
        entries
    }

    #[cfg(feature = "ghostty-pane")]
    fn ghostty_commands(&self, palette: &Rc<palette::Palette>) -> [palette::Entry; 3] {
        let bench = [self.clone(), self.clone(), self.clone()];
        let [vte, new, open] = bench;
        let palette = Rc::downgrade(palette);
        [
            palette::Entry::new(
                "New VTE Shell",
                "Open a shell drawn by VTE, as in the released app, in a new tab",
                move || vte.new_vte_shell(),
            ),
            palette::Entry::new(
                "New Lasting Shell",
                "Experimental: a shell that keeps running when Kajo closes",
                move || new.new_lasting_shell(),
            ),
            palette::Entry::new(
                "Open Lasting Shell",
                "Experimental: return to a shell that is still running",
                move || {
                    if let Some(palette) = palette.upgrade() {
                        open.choose_lasting_shell(&palette);
                    }
                },
            ),
        ]
    }
}

/// What a built-in command does on Linux.
type Run = Rc<dyn Fn(&Workshop)>;

/// Each built-in command this desktop runs, by registry ID. Titles,
/// details and keys come from the registry; the Workspaces and Git Graph
/// commands are added by their own modules.
fn command_table() -> Vec<(&'static str, Run)> {
    fn method(action: fn(&Workshop)) -> Run {
        Rc::new(action)
    }
    vec![
        ("builtin.new-shell", method(Workshop::new_shell)),
        (
            "builtin.close-pane",
            Rc::new(|bench: &Workshop| bench.deck.close_active()),
        ),
        ("builtin.rename-tab", method(Workshop::rename_tab)),
        (
            "builtin.move-tab-left",
            Rc::new(|bench: &Workshop| bench.deck.move_tab(-1)),
        ),
        (
            "builtin.move-tab-right",
            Rc::new(|bench: &Workshop| bench.deck.move_tab(1)),
        ),
        (
            "builtin.next-tab",
            Rc::new(|bench: &Workshop| bench.deck.cycle(true)),
        ),
        (
            "builtin.previous-tab",
            Rc::new(|bench: &Workshop| bench.deck.cycle(false)),
        ),
        (
            "builtin.split-terminal",
            Rc::new(|bench: &Workshop| bench.split(false)),
        ),
        (
            "builtin.split-terminal-below",
            Rc::new(|bench: &Workshop| bench.split(true)),
        ),
        (
            "builtin.focus-other-pane",
            Rc::new(|bench: &Workshop| bench.deck.focus_other()),
        ),
        (
            "builtin.widen-pane",
            Rc::new(|bench: &Workshop| bench.deck.resize_pane(48)),
        ),
        (
            "builtin.narrow-pane",
            Rc::new(|bench: &Workshop| bench.deck.resize_pane(-48)),
        ),
        ("builtin.back-to-terminal", method(Workshop::dismiss)),
        ("builtin.return", method(Workshop::open_return)),
        (
            "builtin.terminal-settings",
            method(Workshop::terminal_settings),
        ),
        (
            "builtin.find-in-terminal",
            Rc::new(|bench: &Workshop| bench.find(None)),
        ),
        (
            "builtin.next-match",
            Rc::new(|bench: &Workshop| bench.find(Some(true))),
        ),
        (
            "builtin.previous-match",
            Rc::new(|bench: &Workshop| bench.find(Some(false))),
        ),
        (
            "builtin.increase-text-size",
            Rc::new(|bench: &Workshop| bench.deck.zoom(Some(1))),
        ),
        (
            "builtin.decrease-text-size",
            Rc::new(|bench: &Workshop| bench.deck.zoom(Some(-1))),
        ),
        (
            "builtin.reset-text-size",
            Rc::new(|bench: &Workshop| bench.deck.zoom(None)),
        ),
        (
            "builtin.open-worktree-shell",
            Rc::new(|bench: &Workshop| bench.open_folder_shell(true)),
        ),
        (
            "builtin.open-selected-worktree",
            method(Workshop::open_selected_worktree),
        ),
        (
            "builtin.open-directory-shell",
            Rc::new(|bench: &Workshop| bench.open_folder_shell(false)),
        ),
        ("builtin.start-agent", method(Workshop::start_agent)),
        ("builtin.next-attention", method(Workshop::next_attention)),
        ("builtin.review-changes", method(Workshop::review_changes)),
        ("builtin.open-file", method(Workshop::open_file)),
        (
            "builtin.open-file-reference",
            method(Workshop::open_file_reference),
        ),
        ("builtin.inspect-commit", method(Workshop::inspect_commit)),
        ("builtin.workshop", method(Workshop::toggle_workshop)),
        ("builtin.agent-sessions", method(Workshop::agent_sessions)),
    ]
}

#[cfg(test)]
mod tests {
    use super::{command_table, open};
    use crate::plugin_host::open_plugin;
    use crate::terminal::WorkspaceLayout;
    use crate::workspace_navigation::Navigator;
    use gtk::{gio, glib, prelude::*};
    use kajo::commands::BUILTINS;
    use kajo::deck::Pane;
    use kajo::git_workbench::graph_review;
    use kajo::navigation::{Entry, Tab};
    use kajo::plugin::{bundled, text_manifest, Context, Manifest, PluginCommand};
    use kajo::transport::{self, Server};
    use kajo::workbench::preview_file;
    use kajo::{Request, Selection};
    use std::{
        collections::BTreeSet,
        fs,
        os::unix::fs::DirBuilderExt,
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn a_published_result_waits_for_a_view_you_opened_and_appears_when_it_closes() {
        const WAITS: &str = "Path received. Close the current view to see it.";
        gtk::test_synced(|| {
            let data = std::env::temp_dir().join(format!("kajo-side-{}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
            let data = data.canonicalize().unwrap();
            let app = gtk::Application::new(None::<&str>, gio::ApplicationFlags::NON_UNIQUE);
            app.register(None::<&gio::Cancellable>).unwrap();
            let server = Server::bind(&data).unwrap();
            let host = open(&app, server, data.join("workspace.json"), data.clone());
            let bench = &host.bench;
            let window = bench.window().unwrap();
            let context = glib::MainContext::default();
            let wait = |what: &str, ready: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !ready() {
                    assert!(Instant::now() < deadline, "timed out: {what}");
                    if !context.iteration(false) {
                        thread::sleep(Duration::from_millis(2));
                    }
                }
            };
            let settle = || {
                let until = Instant::now() + Duration::from_millis(150);
                wait("settling", &|| Instant::now() >= until);
            };
            // Over the real socket, which answers once the window has the result.
            let publish_from = |name: &str, pane: Option<String>| {
                fs::write(data.join(name), "").unwrap();
                let directory = data.to_str().map(str::to_owned);
                let mut request = Request::new(Selection::Path, name.into(), directory);
                request.pane = pane;
                let data = data.clone();
                let sent = thread::spawn(move || transport::publish(&data, &request));
                wait("the publication", &|| sent.is_finished());
                sent.join().unwrap().unwrap();
            };
            let publish = |name: &str| publish_from(name, None);
            let status = || bench.panel.status.text().to_string();
            let beside = || bench.panel.layout.is_visible();
            let shown = || -> String {
                let text = bench.panel.inspector.text.buffer();
                let (start, end) = text.bounds();
                text.text(&start, &end, false).into()
            };
            let views = || -> Vec<gtk::Window> {
                gtk::Window::list_toplevels()
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
                    .filter(|view| view.transient_for().as_ref() == Some(window.upcast_ref()))
                    .collect()
            };
            wait("a shell", &|| bench.deck.active_workspace().is_some());

            publish("at once");
            assert!(beside() && shown().contains("at once"), "{}", shown());
            assert_eq!(status(), "Inspecting Path.");
            bench.dismiss();
            assert!(!beside());

            // Return and plugin views are windows of their own here.
            // The plugin's program still runs when its window closes.
            let plugin = || {
                let manifest = text_manifest(
                    "probe",
                    "Probe",
                    "/bin/sleep".into(),
                    vec!["30".into()],
                    Context::None,
                    false,
                );
                let command = manifest.commands[0].clone();
                open_plugin(&host, manifest, command);
            };
            let graph = || {
                let draws_graph = |manifest: &Manifest| {
                    let graph = |run: &&PluginCommand| graph_review(&manifest.id, run).is_some();
                    manifest.commands.iter().find(graph).cloned()
                };
                let mut provided = bundled().into_iter();
                let (provider, command) = provided
                    .find_map(|manifest| draws_graph(&manifest).map(|run| (manifest, run)))
                    .unwrap();
                open_plugin(&host, provider, command);
            };
            let opens: [(&str, &dyn Fn()); 3] = [
                ("Return", &|| bench.open_return()),
                ("a plugin", &plugin),
                ("Git Graph", &graph),
            ];
            for (view, open_view) in opens {
                open_view();
                wait(view, &|| views().len() == 1);
                publish(&format!("behind {view}"));
                assert!(!beside(), "a result took over {view}");
                assert_eq!(status(), WAITS);
                views()[0].close();
                wait("the waiting result", &beside);
                assert!(shown().contains(&format!("behind {view}")), "{}", shown());
                assert_eq!(status(), "Inspecting Path.");
                bench.dismiss();
                assert!(!beside());
            }

            let active = || {
                bench
                    .deck
                    .ask(|deck| deck.active().unwrap().workspace.clone())
            };
            // It takes the place of a result that was there when it arrived.
            publish("already there");
            bench.open_return();
            publish("newer");
            assert!(beside() && shown().contains("already there"));
            views()[0].close();
            wait("the newer result", &|| shown().contains("newer"));
            // But not of one you asked for since, such as evidence from Return.
            bench.open_return();
            publish("last");
            bench.show(
                Arc::new(preview_file(&data.join("newer"), None).unwrap()),
                None,
            );
            views()[0].close();
            wait("Return to close", &|| views().is_empty());
            settle();
            assert!(!shown().contains("last"), "{}", shown());
            bench.dismiss();
            assert!(beside() && shown().contains("last"), "{}", shown());
            bench.dismiss();
            assert!(!beside());

            // Return for another workspace replaces the window, not the wait.
            bench.open_return();
            publish("behind both");
            let other = data.join("other");
            fs::create_dir(&other).unwrap();
            let entry = Entry {
                root: other.to_str().unwrap().into(),
                name: None,
                tabs: vec![Tab {
                    title: None,
                    directory: other.to_str().unwrap().into(),
                    split_directory: None,
                    stacked: false,
                }],
            };
            let layout = WorkspaceLayout::prepare(entry).unwrap();
            bench
                .deck
                .restore_workspace(&window, layout, &bench.panel.status)
                .unwrap();
            let before = views()[0].downgrade();
            assert_eq!(active(), other.to_str().unwrap());
            bench.open_return();
            wait("one Return window", &|| views().len() == 1);
            assert_ne!(Some(&views()[0]), before.upgrade().as_ref(), "same window");
            settle();
            assert!(!beside(), "the result appeared between two Return windows");
            views()[0].close();
            wait("the waiting result", &beside);
            assert!(shown().contains("behind both"), "{}", shown());
            bench.dismiss();

            // Closing a result goes back to the tab it was published from.
            // The last one named no tab: that is the tab you were in when it arrived.
            let here = active();
            assert_ne!(here, other.to_str().unwrap());
            let token = bench.deck.ask(|deck| {
                let elsewhere = |pane: &&Pane| pane.workspace != here;
                let pane = deck.panes().iter().find(elsewhere).unwrap();
                pane.pane_token.clone()
            });
            publish_from("from the other tab", Some(token));
            assert_eq!(active(), here, "a result moved you");
            // A window that closes meanwhile leaves the result as you left it.
            bench.panel.inspector.text.buffer().set_text("scrolled");
            plugin();
            wait("a plugin", &|| views().len() == 1);
            views()[0].close();
            wait("the plugin to close", &|| views().is_empty());
            settle();
            assert_eq!(shown(), "scrolled", "the open result was drawn again");
            bench.dismiss();
            assert_ne!(active(), here);

            // Workshop shares its panel with the result: it stays, and shows it.
            bench.toggle_workshop();
            publish("behind Workshop");
            assert!(beside() && !shown().contains("behind Workshop"));
            assert_eq!(status(), WAITS);
            bench.toggle_workshop();
            assert!(beside() && shown().contains("behind Workshop"));
            bench.toggle_workshop();
            assert!(!beside());

            bench.deck.stop_observing_exits();
            window.destroy();
            settle();
            fs::remove_dir_all(&data).unwrap();
        });
    }

    #[test]
    fn linux_runs_every_registry_command_once_by_its_id() {
        let ids: Vec<&str> = command_table()
            .iter()
            .map(|(id, _)| *id)
            .chain(Navigator::COMMANDS)
            .collect();
        let unique: BTreeSet<&str> = ids.iter().copied().collect();
        assert_eq!(
            unique.len(),
            ids.len(),
            "a command ID appears twice: {ids:?}"
        );
        let registry: BTreeSet<&str> = BUILTINS.iter().map(|builtin| builtin.id).collect();
        assert_eq!(
            unique, registry,
            "Linux and the registry disagree on the commands"
        );
    }
}
