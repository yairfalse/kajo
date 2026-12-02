#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("Use make run to start the native macOS app.");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod actions;
#[cfg(target_os = "linux")]
mod agents;
#[cfg(target_os = "linux")]
mod chrome;
#[cfg(target_os = "linux")]
mod events;
#[cfg(target_os = "linux")]
mod hints;
#[cfg(target_os = "linux")]
mod palette;
#[cfg(target_os = "linux")]
mod plugin_host;
#[cfg(target_os = "linux")]
mod plugin_setup;
#[cfg(target_os = "linux")]
mod plugin_ui;
#[cfg(target_os = "linux")]
mod return_pane;
#[cfg(target_os = "linux")]
mod terminal;
#[cfg(target_os = "linux")]
mod terminal_find;
#[cfg(target_os = "linux")]
mod terminal_settings;
#[cfg(target_os = "linux")]
mod ui;
#[cfg(target_os = "linux")]
mod workshop_panel;
#[cfg(target_os = "linux")]
mod workspace_navigation;

#[cfg(target_os = "linux")]
mod linux {

    use super::palette;

    use super::return_pane;
    use super::terminal::Deck;
    use super::terminal_find::FindBar;
    use super::terminal_settings;
    use super::workspace_navigation::Navigator;
    use crate::{
        actions::wire_plugins,
        agents::{launch_agent, local_tool, show_sessions},
        events::{Event, EventSender},
        hints::{intro_line, intro_wanted, palette_label, KeyHints},
        plugin_host::PluginHost,
        ui::{button, choose_path, mark_active_pane, safe, style_window, Instrument},
        workshop_panel::{refresh_projects, refresh_worktrees, show_workbench, Inspector, State},
    };
    use gtk::{gio, glib, prelude::*};
    use kajo::attention::{issue_attention_token, AttentionSignal};
    use kajo::commands::{self, Platform};
    use kajo::context;

    use kajo::preferences::Preferences;

    use kajo::workbench::{preview_file, work_sessions, ToolView};
    use kajo::{
        inspect, resolve_worktree, transport::Server, worktree_changes, Error, Locations, Request,
        Selection, Workspace,
    };
    use std::{
        cell::{Cell, RefCell},
        io::Read,
        os::{fd::AsRawFd, unix::net::UnixStream},
        path::{Path, PathBuf},
        rc::Rc,
        sync::{mpsc, Arc},
        thread,
        time::Duration,
    };
    use vte::prelude::*;

    const APP_ID: &str = "app.kajo.instrument";

    pub fn run() -> glib::ExitCode {
        let _ = kajo::transport::raise_open_file_limit();
        // An explicit data directory is an isolated profile, not the default window.
        let flags = if std::env::var_os("KAJO_DATA_DIR").is_some() {
            gio::ApplicationFlags::NON_UNIQUE
        } else {
            gio::ApplicationFlags::empty()
        };
        let app = gtk::Application::new(Some(APP_ID), flags);
        let failed = Rc::new(Cell::new(false));
        app.connect_activate({
            let failed = failed.clone();
            move |app| {
                if let Some(window) = app.active_window() {
                    window.present();
                    return;
                }
                // A new window must own the profile before starting its shell.
                // A remote default activation never reaches this branch.
                match Locations::resolve().and_then(|paths| {
                    let server = Server::bind(&paths.runtime)?;
                    let workspace = paths.workspace();
                    Ok((server, workspace, paths.data))
                }) {
                    Ok((server, workspace, data)) => workshop(app, server, workspace, data),
                    Err(error) => {
                        eprintln!("kajo: Workshop unavailable: {error}");
                        failed.set(true);
                        app.quit();
                    }
                }
            }
        });
        let status = app.run_with_args(&["kajo-desktop"]);
        if failed.get() {
            glib::ExitCode::FAILURE
        } else {
            status
        }
    }

    fn workshop(app: &gtk::Application, server: Server, path: PathBuf, data: PathBuf) {
        let state = Rc::new(RefCell::new(State::default()));
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Kajo")
            .default_width(900)
            .default_height(580)
            .build();
        window.set_icon_name(Some(APP_ID));
        let layout = gtk::Box::new(gtk::Orientation::Vertical, 8);
        layout.add_css_class("kajo-instrument");

        let projects = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let project = gtk::ComboBoxText::new();
        let name = gtk::Entry::builder()
            .placeholder_text("New project name")
            .hexpand(true)
            .build();
        projects.append(&gtk::Label::new(Some("Project")));
        projects.append(&project);
        projects.append(&name);
        let add = button("Add Project", &projects);
        layout.append(&projects);

        let worktrees = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let repo = gtk::ComboBoxText::new();
        repo.set_hexpand(true);
        worktrees.append(&gtk::Label::new(Some("Worktree")));
        worktrees.append(&repo);
        let register = button("Register…", &worktrees);
        let terminal = button("Open Selected Worktree", &worktrees);
        layout.append(&worktrees);

        let inputs = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let kind = gtk::ComboBoxText::new();
        for label in ["Git commit", "Local path", "JSON"] {
            kind.append_text(label);
        }
        kind.set_active(Some(0));
        inputs.append(&kind);
        let entry = gtk::Entry::builder()
            .placeholder_text("Commit ID, path, or JSON")
            .hexpand(true)
            .build();
        inputs.append(&entry);
        let inspect_button = button("Inspect", &inputs);
        let paste_button = button("Paste & Inspect", &inputs);
        layout.append(&inputs);

        let back_to_terminal = button("Back to Terminal", &layout);
        let inspector = Rc::new(Inspector::new(&layout));
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.set_selectable(true);
        status.add_css_class("kajo-status");
        status.set_visible(false);
        status.connect_label_notify(|label| label.set_visible(!label.label().is_empty()));
        let preferences = Preferences::load(&data)
            .map(|mut preferences| {
                if preferences.validate_shell().is_err() {
                    preferences.shell = None;
                    status
                        .set_text("The configured shell is unavailable. Using the default shell.");
                }
                preferences
            })
            .unwrap_or_else(|error| {
                status.set_text(&safe(&format!("Terminal settings: {error}")));
                Preferences::default()
            });
        let look = style_window(&window, &preferences);
        let hints = KeyHints::default();
        let (
            deck,
            panel,
            inspect_here,
            agent,
            review,
            next_attention,
            controls,
            find_bar,
            return_button,
            pane_bar,
            palette,
        ) = {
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
            let inspect_here = gtk::Button::with_label("Inspect Here");
            let agent = gtk::Button::with_label("Start Agent");
            let review = gtk::Button::with_label("Review Changes");
            let next_attention = gtk::Button::with_label("Next Attention");
            let panel = gtk::Paned::new(gtk::Orientation::Horizontal);
            let surface = gtk::Overlay::new();
            surface.set_child(Some(&deck.widget));
            let find_bar = FindBar::install(&surface, &deck.widget);
            let pane_bar = mark_active_pane(&surface, &deck);
            panel.set_start_child(Some(&surface));
            panel.set_end_child(Some(&layout));
            panel.set_resize_start_child(true);
            panel.set_resize_end_child(false);
            panel.set_shrink_end_child(false);
            panel.set_vexpand(true);
            layout.set_visible(false);
            root.append(&panel);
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
                &data,
                intro_wanted(Some(&data), isolated),
                &status,
                &hints,
                {
                    let deck = deck.clone();
                    move || deck.focus()
                },
            ));
            root.append(&status);
            let shell = gtk::Overlay::new();
            shell.set_child(Some(&root));
            window.set_child(Some(&shell));
            let palette = palette::Palette::install(&shell, {
                let deck = deck.clone();
                move || deck.focus()
            });
            (
                deck,
                layout.clone(),
                inspect_here,
                agent,
                review,
                next_attention,
                [commands_button, plugins, graph],
                find_bar,
                return_button,
                pane_bar,
                palette,
            )
        };
        deck.on_pane_focus({
            let bar = Rc::downgrade(&find_bar);
            move |terminal| {
                if let Some(bar) = bar.upgrade() {
                    bar.pane_focused(terminal);
                }
                pane_bar();
            }
        });
        let navigation = Navigator::new(&window, &deck, &status, &data);
        let dismiss = {
            let (panel, inspector, deck) = (panel.downgrade(), inspector.clone(), deck.clone());
            move || {
                if let Some(panel) = panel.upgrade() {
                    inspector.dismiss(&panel, &deck);
                }
            }
        };
        let escape = gtk::EventControllerKey::new();
        escape.set_propagation_phase(gtk::PropagationPhase::Capture);
        escape.connect_key_pressed({
            let dismiss = dismiss.clone();
            move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    dismiss();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            }
        });
        layout.add_controller(escape);
        back_to_terminal.connect_clicked(move |_| dismiss());
        let (queue, receiver) = mpsc::sync_channel(8);
        let (wake_reader, wake_writer) = UnixStream::pair()
            .and_then(|(reader, writer)| {
                reader.set_nonblocking(true)?;
                Ok((Some(reader), Some(Arc::new(writer))))
            })
            .unwrap_or((None, None));
        let sender = EventSender {
            queue,
            wake: wake_writer,
        };
        deck.on_pane_exit({
            let data = data.clone();
            let status = status.downgrade();
            let queued = Rc::new(Cell::new(0));
            move |workspace, code| {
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
            }
        });
        let publisher = sender.clone();
        let publisher_data = data.clone();
        thread::spawn(move || {
            let event = match Workspace::load(&path) {
                Ok(workspace) => Event::Ready(path, workspace),
                Err(error) => Event::Status(format!("Workshop unavailable: {error}")),
            };
            if publisher.send(event).is_err() {
                return;
            }
            if let Err(error) = server.serve(|request| {
                if matches!(request.kind, Selection::Attention) {
                    let signal = AttentionSignal::read(request)?;
                    let reason = signal.reason.clone();
                    let receipt = issue_attention_token()?;
                    let (ack, applied) = mpsc::channel();
                    publisher
                        .send(Event::Attention(signal, receipt, ack))
                        .map_err(|_| Error::new("Kajo is closing."))?;
                    let (workspace, source) = applied
                        .recv()
                        .map_err(|_| Error::new("Kajo did not accept the attention request."))??;
                    if let Err(error) = context::record_attention(
                        &publisher_data,
                        &workspace,
                        &reason,
                        Some(source),
                    ) {
                        let _ = publisher.send(Event::Status(format!("Return: {error}")));
                    }
                    return Ok(());
                }
                let view = inspect(&request)?;
                let (ack, applied) = mpsc::channel();
                publisher
                    .send(Event::Present(view, request.pane, Some(ack)))
                    .map_err(|_| Error::new("Kajo is closing."))?;
                let (route, view) = applied
                    .recv()
                    .map_err(|_| Error::new("Kajo did not install the inspection."))?;
                if let Some((workspace, source)) = route {
                    if let Err(error) = context::record_publication(
                        &publisher_data,
                        &workspace,
                        &view,
                        Some(source),
                    ) {
                        let _ = publisher.send(Event::Status(format!("Return: {error}")));
                    }
                }
                Ok(())
            }) {
                let _ = publisher.send(Event::Status(error.to_string()));
            }
        });

        project.connect_changed({
            let (repo, state) = (repo.clone(), state.clone());
            move |project| {
                refresh_worktrees(&repo, &state.borrow(), project.active_id().as_deref(), None)
            }
        });
        add.connect_clicked({
            let (name, state, project, status) =
                (name.clone(), state.clone(), project.clone(), status.clone());
            move |_| {
                let mut next = state.borrow().workspace.clone();
                let result = next.add_project(&name.text()).and_then(|id| {
                    state.borrow_mut().save(next)?;
                    Ok(id)
                });
                match result {
                    Ok(id) => {
                        // Rebuilding a combo emits changed synchronously.
                        refresh_projects(&project, &state.borrow(), Some(&id));
                        name.set_text("");
                        status.set_text("Workspace saved.");
                    }
                    Err(error) => status.set_text(&safe(&error.to_string())),
                }
            }
        });
        name.connect_activate(move |_| add.emit_clicked());
        register.connect_clicked({
            let (window, project, status, sender) = (
                window.downgrade(),
                project.clone(),
                status.clone(),
                sender.clone(),
            );
            move |register| {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let Some(id) = project.active_id() else {
                    status.set_text("Create a project first.");
                    return;
                };
                let dialog = gtk::FileChooserNative::new(
                    Some("Register a Git worktree"),
                    Some(&window),
                    gtk::FileChooserAction::SelectFolder,
                    Some("Register"),
                    Some("Cancel"),
                );
                let (button, sender) = (register.clone(), sender.clone());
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
        });

        terminal.connect_clicked({
            let (repo, status, navigation) = (repo.clone(), status.clone(), navigation.clone());
            move |_| {
                let Some(path) = repo.active_id() else {
                    status.set_text("Select a registered worktree first.");
                    return;
                };
                let navigation = navigation.clone();
                glib::spawn_future_local(async move {
                    navigation.open_folder(PathBuf::from(path), true).await;
                });
            }
        });
        let new_shell = gio::SimpleAction::new("open-terminal", None);
        new_shell.connect_activate({
            let (window, deck, status) = (window.downgrade(), deck.clone(), status.clone());
            move |_, _| {
                if let Some(window) = window.upgrade() {
                    if let Err(error) = deck.open_here(&window, &status) {
                        status.set_text(&safe(&error.to_string()));
                    }
                }
            }
        });
        window.add_action(&new_shell);

        let return_instrument = Instrument::new(&return_button);
        return_button.connect_clicked({
            let (window, deck, data) = (window.downgrade(), deck.clone(), data.clone());
            let (panel, inspector, status) = (panel.clone(), inspector.clone(), status.clone());
            let opened = RefCell::new(None::<(String, glib::WeakRef<gtk::Window>)>);
            move |_| {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let Some((workspace, origin)) = deck.active_workspace().zip(deck.active()) else {
                    status.set_text("Open a terminal to review its workspace in Return.");
                    return;
                };
                if let Some((root, previous)) = opened.borrow().as_ref() {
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
                let live_deck = deck.clone();
                let live_workspace = workspace.clone();
                let live_status = status.clone();
                let dismiss_deck = deck.clone();
                let dismiss_workspace = workspace.clone();
                let (evidence_panel, evidence_inspector, evidence_status) =
                    (panel.clone(), inspector.clone(), status.clone());
                let return_window = return_pane::open(
                    &window,
                    data.clone(),
                    workspace.clone(),
                    move |view| {
                        let origin = evidence_origin
                            .upgrade()
                            .filter(|terminal| terminal.parent().is_some());
                        evidence_inspector.present(&view, origin.as_ref());
                        evidence_panel.set_visible(true);
                        evidence_status.set_text("Showing a saved tool publication.");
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
                return_instrument.track(&return_window);
                opened.replace(Some((workspace, return_window.downgrade())));
            }
        });
        agent.connect_clicked({
            let (repo, panel, status, deck, window) = (
                repo.clone(),
                panel.clone(),
                status.clone(),
                deck.clone(),
                window.downgrade(),
            );
            move |button| {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let active = || deck.active_worktree().ok().map(|(_, path)| path.into());
                let worktree = if panel.is_visible() {
                    repo.active_id().or_else(active)
                } else {
                    active().or_else(|| repo.active_id())
                };
                if !button.is_sensitive() {
                    return;
                }
                let (deck, status, button) = (deck.clone(), status.clone(), button.clone());
                button.set_sensitive(false);
                glib::spawn_future_local(async move {
                    let worktree = match worktree {
                        Some(path) => Some(path.to_string()),
                        None => choose_path(&window, true)
                            .await
                            .and_then(|path| path.into_os_string().into_string().ok()),
                    };
                    if let Some(worktree) = worktree {
                        if let Err(error) = launch_agent(&window, &deck, worktree, &status).await {
                            status.set_text(&safe(&error.to_string()));
                        }
                    }
                    deck.focus();
                    button.set_sensitive(true);
                });
            }
        });
        next_attention.connect_clicked({
            let (deck, status) = (deck.clone(), status.clone());
            move |_| {
                match deck.next_attention() {
                    Some(reason) => status.set_text(&format!("Attention: {reason}")),
                    None => status.set_text("No tabs have requested attention."),
                }
                deck.focus();
            }
        });
        review.connect_clicked({
            let (window, panel, inspector, deck, status) = (
                window.downgrade(),
                panel.clone(),
                inspector.clone(),
                deck.clone(),
                status.clone(),
            );
            move |button| {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let terminal = deck.active();
                let directory = deck
                    .active_worktree()
                    .ok()
                    .map(|(_, path)| PathBuf::from(path));
                if !button.is_sensitive() {
                    return;
                }
                let (panel, inspector, deck, status, button) = (
                    panel.clone(),
                    inspector.clone(),
                    deck.clone(),
                    status.clone(),
                    button.clone(),
                );
                button.set_sensitive(false);
                glib::spawn_future_local(async move {
                    let directory = if directory.is_some() {
                        directory
                    } else {
                        choose_path(&window, true).await
                    };
                    if let Some(directory) = directory {
                        let result =
                            gio::spawn_blocking(move || worktree_changes(&directory)).await;
                        if deck.active() == terminal {
                            show_workbench(result, &panel, &inspector, &status, terminal.as_ref());
                        }
                    }
                    deck.focus();
                    button.set_sensitive(true);
                });
            }
        });
        inspect_here.connect_clicked({
            let (window, panel, inspector, deck, status) = (
                window.downgrade(),
                panel.clone(),
                inspector.clone(),
                deck.clone(),
                status.clone(),
            );
            move |button| {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let selected = match deck.selected_commit() {
                    Ok(selected) => selected,
                    Err(error) => {
                        status.set_text(&safe(&error.to_string()));
                        return;
                    }
                };
                let (panel, inspector, deck, status, button) = (
                    panel.clone(),
                    inspector.clone(),
                    deck.clone(),
                    status.clone(),
                    button.clone(),
                );
                button.set_sensitive(false);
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
                    if confirmed && deck.is_active(&selected.terminal) {
                        let request =
                            Request::new(Selection::Commit, selected.hash, Some(selected.worktree));
                        let result = gio::spawn_blocking(move || inspect(&request)).await;
                        if deck.is_active(&selected.terminal) {
                            match result {
                                Ok(Ok(view)) => {
                                    panel.set_visible(true);
                                    inspector.present(&view, Some(&selected.terminal));
                                    status.set_text(&safe(&format!("Inspecting {}.", view.title)));
                                }
                                Ok(Err(error)) => status.set_text(&safe(&error.to_string())),
                                Err(_) => status.set_text("Inspection failed."),
                            }
                        }
                    }
                    if deck.is_active(&selected.terminal) {
                        deck.focus();
                    }
                    button.set_sensitive(true);
                });
            }
        });
        inspect_button.connect_clicked({
            let (entry, repo, status, sender, deck) = (
                entry.clone(),
                repo.clone(),
                status.clone(),
                sender.clone(),
                deck.clone(),
            );
            move |button| {
                if !button.is_sensitive() {
                    return;
                }
                let selection = match kind.active() {
                    Some(1) => Selection::Path,
                    Some(2) => Selection::Json,
                    _ => Selection::Commit,
                };
                let mut request = Request::new(
                    selection,
                    entry.text().to_string(),
                    repo.active_id().map(|id| id.to_string()),
                );
                request.pane = deck.pane_token();
                let sender = sender.clone();
                status.set_text("Inspecting…");
                button.set_sensitive(false);
                thread::spawn(move || {
                    let result = match inspect(&request) {
                        Ok(view) => Event::Present(view, request.pane, None),
                        Err(error) => Event::Status(error.to_string()),
                    };
                    let _ = sender.send(result);
                });
            }
        });
        entry.connect_activate({
            let button = inspect_button.clone();
            move |_| button.emit_clicked()
        });
        paste_button.connect_clicked({
            let (entry, inspect_button, status) =
                (entry.clone(), inspect_button.clone(), status.clone());
            move |paste| {
                let (entry, inspect_button, status) =
                    (entry.clone(), inspect_button.clone(), status.clone());
                paste
                    .clipboard()
                    .read_text_async(None::<&gio::Cancellable>, move |result| match result {
                        Ok(Some(value)) => {
                            entry.set_text(&value);
                            inspect_button.emit_clicked();
                        }
                        Ok(None) => status.set_text("The clipboard contains no text."),
                        Err(error) => status.set_text(&safe(&error.to_string())),
                    });
            }
        });
        let open_file = gtk::Button::with_label("Open File");
        open_file.connect_clicked({
            let (window, panel, inspector, deck, status) = (
                window.downgrade(),
                panel.clone(),
                inspector.clone(),
                deck.clone(),
                status.clone(),
            );
            move |_| {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let (panel, inspector, deck, status) = (
                    panel.clone(),
                    inspector.clone(),
                    deck.clone(),
                    status.clone(),
                );
                let origin = deck.active();
                glib::spawn_future_local(async move {
                    if let Some(path) = choose_path(&window, false).await {
                        let result = gio::spawn_blocking(move || preview_file(&path, None)).await;
                        show_workbench(result, &panel, &inspector, &status, origin.as_ref());
                    }
                    deck.focus();
                });
            }
        });
        let mut entries = vec![palette::Entry::new(
            "New Shell",
            "Start another shell in the current local directory when available",
            move || new_shell.activate(None),
        )];
        entries.extend(navigation.commands());
        for (title, detail, target) in [
            (
                "Open Selected Worktree",
                "Use the registered worktree selected in Workshop",
                &terminal,
            ),
            ("Start Agent", "Codex or Claude Code via Toimija", &agent),
            (
                "Next Attention",
                "Jump to a marked terminal",
                &next_attention,
            ),
            ("Review Changes", "Staged and unstaged Git diff", &review),
            ("Open File", "Preview a local UTF-8 file", &open_file),
            (
                "Inspect Commit",
                "Resolve the selected Git commit",
                &inspect_here,
            ),
        ] {
            let target = target.clone();
            entries.push(palette::Entry::new(title, detail, move || {
                target.emit_clicked()
            }));
        }
        entries.push(palette::Entry::new(
            "Return",
            "Review attention, changes, tool publications and notes for this workspace",
            move || return_button.emit_clicked(),
        ));
        entries.push(palette::Entry::new(
            "Terminal Settings",
            "Configure the font, theme, scrollback and shell",
            {
                let (window, deck, data) = (window.downgrade(), deck.clone(), data.clone());
                move || {
                    if let Some(window) = window.upgrade() {
                        terminal_settings::open(&window, deck.clone(), data.clone());
                    }
                }
            },
        ));
        entries.push(palette::Entry::new(
            "Workshop",
            "Projects and registered worktrees",
            {
                let (panel, deck, inspector) = (panel.clone(), deck.clone(), inspector.clone());
                move || {
                    if panel.is_visible() {
                        inspector.dismiss(&panel, &deck);
                    } else {
                        panel.set_visible(true);
                        deck.focus();
                    }
                }
            },
        ));
        entries.push(palette::Entry::new(
            "Back to Terminal",
            "Dismiss the inspector",
            move || back_to_terminal.emit_clicked(),
        ));
        let agent_sessions = gio::SimpleAction::new("agent-sessions", None);
        agent_sessions.connect_activate({
            let (window, deck, state, status, repo) = (
                window.downgrade(),
                deck.clone(),
                state.clone(),
                status.clone(),
                repo.clone(),
            );
            move |action, _| {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let Some(executable) = local_tool("toimija") else {
                    status.set_text("Toimija isn’t installed or isn’t on Kajo’s PATH.");
                    return;
                };
                let mut roots: Vec<String> = deck
                    .active_worktree()
                    .ok()
                    .map(|(_, path)| path)
                    .into_iter()
                    .chain(repo.active_id().map(|id| id.to_string()))
                    .collect();
                roots.extend(deck.worktree_paths());
                roots.extend(
                    state
                        .borrow()
                        .workspace
                        .projects
                        .iter()
                        .flat_map(|project| project.repositories.iter().cloned()),
                );
                let (deck, status, action) = (deck.clone(), status.clone(), action.clone());
                action.set_enabled(false);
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
                            status.set_text("Looking up Toimija sessions…");
                            let (paths, path) = (roots.clone(), executable.clone());
                            match gio::spawn_blocking(move || work_sessions(&path, &paths)).await {
                                Ok(Ok(report)) => {
                                    status.set_text("");
                                    if !show_sessions(&window, &deck, &report).await {
                                        break;
                                    }
                                }
                                Ok(Err(error)) => {
                                    status.set_text(&safe(&error.to_string()));
                                    break;
                                }
                                Err(_) => {
                                    status.set_text("The session lookup could not finish.");
                                    break;
                                }
                            }
                        }
                    }
                    deck.focus();
                    action.set_enabled(true);
                });
            }
        });
        window.add_action(&agent_sessions);
        entries.push(palette::Entry::new(
            "Agent Sessions",
            "Toimija · Who’s working, why, and where",
            move || {
                agent_sessions.activate(None);
            },
        ));
        for (title, forward) in [("Next Tab", true), ("Previous Tab", false)] {
            let deck = deck.clone();
            entries.push(palette::Entry::new(
                title,
                "Switch live terminal tabs",
                move || deck.cycle(forward),
            ));
        }
        entries.push(palette::Entry::new(
            "Rename Tab",
            "Name the active tab; leave it blank to use the shell title",
            {
                let (window, deck) = (window.downgrade(), deck.clone());
                move || {
                    if let Some(window) = window.upgrade() {
                        deck.rename_tab(&window);
                    }
                }
            },
        ));
        for (name, title, direction) in [
            ("find-terminal", "Find in Terminal", None),
            ("next-match", "Next Match", Some(true)),
            ("previous-match", "Previous Match", Some(false)),
        ] {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate({
                let (deck, bar) = (deck.clone(), find_bar.clone());
                move |_, _| match direction {
                    Some(forward) if bar.is_open() => bar.find(forward),
                    _ => {
                        if let Some(terminal) = deck.active() {
                            bar.open(terminal);
                        }
                    }
                }
            });
            window.add_action(&action);
            entries.push(palette::Entry::new(
                title,
                "Search the active tab’s scrollback",
                move || action.activate(None),
            ));
        }
        for (name, title, step) in [
            ("increase-text", "Increase Text Size", Some(1)),
            ("decrease-text", "Decrease Text Size", Some(-1)),
            ("reset-text", "Reset Text Size", None),
        ] {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate({
                let deck = deck.clone();
                move |_, _| deck.zoom(step)
            });
            window.add_action(&action);
            entries.push(palette::Entry::new(
                title,
                "Change text size in the active terminal",
                move || action.activate(None),
            ));
        }
        entries.push(palette::Entry::new(
            "Open Directory Shell",
            "Choose any local folder as the starting workspace",
            {
                let (window, deck, navigation) =
                    (window.downgrade(), deck.clone(), navigation.clone());
                move || {
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    let (deck, navigation) = (deck.clone(), navigation.clone());
                    glib::spawn_future_local(async move {
                        if let Some(path) = choose_path(&window, true).await {
                            navigation.open_folder(path, false).await;
                        } else {
                            deck.focus();
                        }
                    });
                }
            },
        ));
        entries.push(palette::Entry::new(
            "Open Worktree Shell",
            "Choose a Git worktree",
            {
                let (window, deck, navigation) =
                    (window.downgrade(), deck.clone(), navigation.clone());
                move || {
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    let (deck, navigation) = (deck.clone(), navigation.clone());
                    glib::spawn_future_local(async move {
                        if let Some(path) = choose_path(&window, true).await {
                            navigation.open_folder(path, true).await;
                        } else {
                            deck.focus();
                        }
                    });
                }
            },
        ));
        entries.push(palette::Entry::new(
            "Open File Reference",
            "Resolve selected path:line in this tab",
            {
                let (window, panel, inspector, deck, status) = (
                    window.downgrade(),
                    panel.clone(),
                    inspector.clone(),
                    deck.clone(),
                    status.clone(),
                );
                move || {
                    let Ok((terminal, root)) = deck.active_worktree() else {
                        status.set_text(
                            "Open a worktree shell before resolving a terminal reference.",
                        );
                        return;
                    };
                    let Some(reference) = terminal
                        .text_selected(vte::Format::Text)
                        .filter(|text| !text.is_empty() && text.len() <= 4096)
                    else {
                        status.set_text("Select a file path or path:line in the terminal first.");
                        return;
                    };
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    let (panel, inspector, deck, status) = (
                        panel.clone(),
                        inspector.clone(),
                        deck.clone(),
                        status.clone(),
                    );
                    let reference = reference.to_string();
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
                        if accept && deck.is_active(&terminal) {
                            let result = gio::spawn_blocking(move || {
                                preview_file(Path::new(&root), Some(&reference))
                            })
                            .await;
                            if deck.is_active(&terminal) {
                                show_workbench(
                                    result,
                                    &panel,
                                    &inspector,
                                    &status,
                                    Some(&terminal),
                                );
                            }
                        }
                        deck.focus();
                    });
                }
            },
        ));
        for (name, detail, tool) in [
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
            let (window, panel, repo, inspector, deck, status) = (
                window.downgrade(),
                panel.clone(),
                repo.clone(),
                inspector.clone(),
                deck.clone(),
                status.clone(),
            );
            entries.push(palette::Entry::new(name, detail, move || {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let (program, _) = tool.command();
                let executable = local_tool(program);
                let Some(executable) = executable else {
                    status.set_text(&format!(
                        "{program} isn’t installed or isn’t on Kajo’s PATH."
                    ));
                    return;
                };
                let path = deck
                    .active_worktree()
                    .ok()
                    .map(|(_, path)| PathBuf::from(path))
                    .or_else(|| repo.active_id().map(|id| PathBuf::from(id.as_str())));
                let (panel, inspector, deck, status) = (
                    panel.clone(),
                    inspector.clone(),
                    deck.clone(),
                    status.clone(),
                );
                let origin = deck.active();
                glib::spawn_future_local(async move {
                    let directory = if matches!(tool, ToolView::Vessa) {
                        std::env::var_os("HOME").map(PathBuf::from)
                    } else if path.is_some() {
                        path
                    } else {
                        choose_path(&window, true).await
                    };
                    if let Some(directory) = directory {
                        status.set_text("Working…");
                        let result =
                            gio::spawn_blocking(move || tool.read(&executable, &directory)).await;
                        show_workbench(result, &panel, &inspector, &status, origin.as_ref());
                    }
                    deck.focus();
                });
            }));
        }
        for (name, button) in [
            ("commands", controls[0].clone()),
            ("open-file", open_file),
            ("inspect-here", inspect_here),
            ("start-agent", agent),
            ("review-changes", review),
            ("next-attention", next_attention),
        ] {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(move |_, _| button.emit_clicked());
            window.add_action(&action);
        }
        app.set_accels_for_action(
            "win.commands",
            &[&commands::palette_chord(Platform::Linux).gtk_accelerator()],
        );
        for (name, forward) in [("next-pane", true), ("previous-pane", false)] {
            let deck = deck.clone();
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(move |_, _| deck.cycle(forward));
            window.add_action(&action);
        }
        for (name, title, detail, stacked) in [
            (
                "split-terminal",
                "Split Terminal",
                "Open a second shell alongside the active pane",
                false,
            ),
            (
                "split-terminal-below",
                "Split Terminal Below",
                "Open a second shell below the active pane",
                true,
            ),
        ] {
            let split = gio::SimpleAction::new(name, None);
            split.connect_activate({
                let (window, deck, status) = (window.downgrade(), deck.clone(), status.clone());
                move |_, _| {
                    if let Some(window) = window.upgrade() {
                        if let Err(error) = deck.split(&window, &status, stacked) {
                            status.set_text(&safe(&error.to_string()));
                        }
                    }
                }
            });
            window.add_action(&split);
            entries.push(palette::Entry::new(title, detail, move || {
                split.activate(None)
            }));
        }
        for (title, offset) in [("Move Tab Left", -1), ("Move Tab Right", 1)] {
            let deck = deck.clone();
            entries.push(palette::Entry::new(
                title,
                "Move the active tab without restarting its shells",
                move || deck.move_tab(offset),
            ));
        }
        for (name, title, run) in [
            (
                "focus-other-pane",
                "Focus Other Pane",
                Deck::focus_other as fn(&Deck),
            ),
            ("close-pane", "Close Pane", Deck::close_active as fn(&Deck)),
        ] {
            let action = gio::SimpleAction::new(name, None);
            let deck = deck.clone();
            action.connect_activate(move |_, _| run(&deck));
            window.add_action(&action);
            entries.push(palette::Entry::new(title, "In the active tab", move || {
                action.activate(None)
            }));
        }
        for (name, title, amount) in [
            ("widen-pane", "Widen Pane", 48),
            ("narrow-pane", "Narrow Pane", -48),
        ] {
            let action = gio::SimpleAction::new(name, None);
            let deck = deck.clone();
            action.connect_activate(move |_, _| deck.resize_pane(amount));
            window.add_action(&action);
            entries.push(palette::Entry::new(
                title,
                "Move the terminal divider",
                move || action.activate(None),
            ));
        }
        let host = PluginHost {
            window: window.downgrade(),
            repo: repo.clone(),
            deck: deck.clone(),
            status: status.clone(),
            plugins: Instrument::new(&controls[1]),
            graph: Instrument::new(&controls[2]),
            palette: palette.clone(),
            data: data.clone(),
            history: Rc::default(),
            hints: hints.clone(),
        };
        wire_plugins(&window, &controls, &host, entries);
        window.connect_close_request({
            let deck = deck.clone();
            let confirm = Rc::new(std::cell::Cell::new(None));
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

        let shell_status = status.clone();
        let weak_window = window.downgrade();
        let attention_deck = deck.clone();
        let dispatch = move || {
            if weak_window.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            match receiver.try_recv() {
                Ok(Event::Ready(path, workspace)) => {
                    *state.borrow_mut() = State {
                        workspace,
                        path: Some(path),
                    };
                    refresh_projects(&project, &state.borrow(), None);
                    refresh_worktrees(&repo, &state.borrow(), project.active_id().as_deref(), None);
                }
                Ok(Event::Attention(signal, receipt, ack)) => {
                    let result = attention_deck.note_attention(signal, receipt);
                    if result.is_ok() {
                        status.set_text(
                            "A terminal requested attention. Press Ctrl+Shift+N to go there.",
                        );
                    }
                    let _ = ack.send(result);
                }
                Ok(Event::Present(view, pane, ack)) => {
                    panel.set_visible(true);
                    let origin = pane
                        .as_deref()
                        .and_then(|token| attention_deck.pane(token))
                        .or_else(|| attention_deck.active());
                    inspector.present(&view, origin.as_ref());
                    status.set_text(&safe(&format!("Inspecting {}.", view.title)));
                    if let Some(ack) = ack {
                        let route = pane
                            .as_deref()
                            .and_then(|token| attention_deck.publication_source(token));
                        let _ = ack.send((route, view));
                    } else {
                        inspect_button.set_sensitive(true);
                    }
                }
                Ok(Event::Worktree(id, result)) => {
                    let result = result.and_then(|root| {
                        let mut next = state.borrow().workspace.clone();
                        next.register_worktree(&id, &root)?;
                        state.borrow_mut().save(next)?;
                        Ok(root)
                    });
                    match result {
                        Ok(root) => {
                            project.set_active_id(Some(&id));
                            refresh_worktrees(&repo, &state.borrow(), Some(&id), Some(&root));
                            status.set_text("Workspace saved.");
                        }
                        Err(error) => status.set_text(&safe(&error.to_string())),
                    }
                    register.set_sensitive(true);
                }
                Ok(Event::Status(error)) => {
                    status.set_text(&safe(&error));
                    inspect_button.set_sensitive(true);
                }
                Err(mpsc::TryRecvError::Disconnected) => return glib::ControlFlow::Break,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            glib::ControlFlow::Continue
        };
        let event_source = if let Some(mut wake) = wake_reader {
            glib::source::unix_fd_add_local(wake.as_raw_fd(), glib::IOCondition::IN, move |_, _| {
                if wake.read_exact(&mut [0]).is_ok() {
                    dispatch()
                } else {
                    glib::ControlFlow::Continue
                }
            })
        } else {
            // Still serve the terminal if a wake socket cannot be allocated.
            glib::timeout_add_local(Duration::from_millis(25), dispatch)
        };
        let event_source = Cell::new(Some(event_source));
        window.connect_destroy(move |_| {
            if let Some(source) = event_source.take() {
                source.remove();
            }
        });
        window.present();
        if let Err(error) = deck.open_initial(&window, &shell_status) {
            shell_status.set_text(&safe(&error.to_string()));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{
        actions::apply_registry,
        hints::{intro_line, intro_wanted, KeyHints, INTRO_MARKER},
        palette::{self, Palette},
        plugin_host::repository_chooser,
    };
    use gtk::{gio, glib, prelude::*};
    use kajo::commands::{Chord, Platform, Registry};
    use kajo::plugin::{Bindings, Manifest, PluginCommand};
    use std::{
        cell::{Cell, RefCell},
        collections::BTreeSet,
        fs,
        os::unix::fs::DirBuilderExt,
        path::Path,
        process::Command,
        rc::Rc,
        time::{Duration, Instant},
    };

    #[test]
    fn every_command_runs_from_its_registry_keys_and_a_rebind_frees_the_old_one() {
        use kajo::plugin::{Context, OutputFormat};
        gtk::test_synced(|| {
            let app = gtk::Application::builder().build();
            let actions = gio::SimpleActionGroup::new();
            let ran = Rc::new(Cell::new(0));
            let entries = Rc::new(RefCell::new(vec![
                palette::Entry::new("New Shell", "", || {}),
                palette::Entry::new("Next Tab", "", || {}),
                palette::Entry::new("Show Review", "", {
                    let ran = ran.clone();
                    move || ran.set(ran.get() + 1)
                })
                .plugin("example.review", "show"),
            ]));
            let review = Manifest {
                version: 1,
                id: "example.review".into(),
                label: "Example".into(),
                executable: "/bin/cat".into(),
                arguments: vec![],
                output: OutputFormat::Json,
                commands: vec![PluginCommand {
                    id: "show".into(),
                    label: "Show Review".into(),
                    context: Context::None,
                    hidden: false,
                    confirm: false,
                }],
            };
            let available = ["builtin.new-shell", "builtin.next-tab"];
            let installed = RefCell::new(BTreeSet::new());
            let hints = KeyHints::default();
            let keys = |id: &str| -> Vec<Chord> {
                app.accels_for_action(&format!("win.{id}"))
                    .iter()
                    .map(|accel| Chord::parse(accel).unwrap())
                    .collect()
            };
            let chord = |text: &str| Chord::parse(text).unwrap();

            let mut registry = Registry::new(
                Platform::Linux,
                &available,
                std::slice::from_ref(&review),
                Bindings::new(),
            );
            apply_registry(&app, &actions, &registry, &entries, &installed, &hints);
            assert_eq!(keys("builtin.new-shell"), [chord("primary+shift+t")]);
            assert_eq!(keys("builtin.next-tab"), [chord("primary+shift+page_down")]);
            assert!(keys("example.review.show").is_empty());
            assert!(actions.has_action("example.review.show"));

            registry.set_bindings(
                [
                    ("builtin.new-shell".to_owned(), "primary+shift+y".to_owned()),
                    (
                        "example.review.show".to_owned(),
                        "primary+shift+t".to_owned(),
                    ),
                ]
                .into(),
            );
            apply_registry(&app, &actions, &registry, &entries, &installed, &hints);
            assert_eq!(keys("builtin.new-shell"), [chord("primary+shift+y")]);
            assert_eq!(
                keys("example.review.show"),
                [chord("primary+shift+t")],
                "a plugin command takes the key New Shell gave up"
            );
            actions.activate_action("example.review.show", None);
            assert_eq!(ran.get(), 1, "the plugin action runs its command");

            let without_plugin = Registry::new(
                Platform::Linux,
                &available,
                &[],
                registry.bindings().clone(),
            );
            apply_registry(
                &app,
                &actions,
                &without_plugin,
                &entries,
                &installed,
                &hints,
            );
            assert!(!actions.has_action("example.review.show"));
            assert!(keys("example.review.show").is_empty());
            assert_eq!(keys("builtin.new-shell"), [chord("primary+shift+y")]);
        });
    }

    fn repository(path: &Path) {
        fs::create_dir_all(path.join("src")).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=Kajo",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "start",
            ],
        ] {
            let status = Command::new("/usr/bin/git")
                .arg("-C")
                .arg(path)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }
    }

    #[test]
    fn the_keyboard_hint_shows_once_yields_to_status_and_got_it_is_remembered() {
        gtk::test_synced(|| {
            let data = std::env::temp_dir().join(format!("kajo-intro-{}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
            assert!(!intro_wanted(None, false), "no data directory, no hint");
            assert!(
                !intro_wanted(Some(&data), true),
                "isolated profiles skip it"
            );
            assert!(intro_wanted(Some(&data), false));

            let status = gtk::Label::new(None);
            let focused = Rc::new(Cell::new(false));
            let hints = KeyHints::default();
            let line = intro_line(&data, true, &status, &hints, {
                let focused = focused.clone();
                move || focused.set(true)
            });
            let shown = |line: &gtk::Box| {
                let mut texts = Vec::new();
                let mut button = None;
                let mut child = line.first_child();
                while let Some(widget) = child {
                    if let Some(found) = widget.downcast_ref::<gtk::Button>() {
                        button = Some(found.clone());
                    } else if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                        texts.push(label.text().to_string());
                    } else if widget.is_visible() {
                        let mut part = widget.first_child();
                        let mut pair = Vec::new();
                        while let Some(label) = part.and_downcast::<gtk::Label>() {
                            pair.push(label.text().to_string());
                            part = label.next_sibling();
                        }
                        texts.push(pair.join(" "));
                    }
                    child = widget.next_sibling();
                }
                (texts.join(" · "), button)
            };
            let ids = [
                "builtin.new-shell",
                "builtin.split-terminal",
                "builtin.find-in-terminal",
            ];
            let mut registry = Registry::new(Platform::Linux, &ids, &[], Bindings::new());
            hints.show(&registry);
            let (texts, button) = shown(&line);
            assert_eq!(
                texts,
                "Ctrl+Shift+K commands · Ctrl+Shift+T new tab · Ctrl+Shift+D split · \
                 Ctrl+Shift+F find · settings in the palette"
            );
            registry.set_bindings(
                [
                    ("builtin.new-shell".to_owned(), "primary+shift+y".to_owned()),
                    ("builtin.find-in-terminal".to_owned(), String::new()),
                ]
                .into(),
            );
            hints.show(&registry);
            assert_eq!(
                shown(&line).0,
                "Ctrl+Shift+K commands · Ctrl+Shift+Y new tab · Ctrl+Shift+D split · \
                 settings in the palette",
                "hints follow a rebound key and hide a cleared one"
            );
            assert!(line.is_visible());
            status.set_text("Working…");
            assert!(!line.is_visible(), "a status message takes the line");
            status.set_text("");
            assert!(line.is_visible());

            button.expect("a Got it button").emit_clicked();
            assert!(!line.is_visible() && focused.get());
            let marker = fs::metadata(data.join(INTRO_MARKER)).unwrap();
            assert!(
                marker.is_file() && marker.len() == 0,
                "an empty marker file"
            );
            assert!(!intro_wanted(Some(&data), false), "dismissal persists");
            status.set_text("Later");
            status.set_text("");
            assert!(!line.is_visible(), "gone for good");
            fs::remove_dir_all(&data).unwrap();
        });
    }

    #[test]
    fn the_repository_chooser_lists_a_live_repo_then_a_recent_one_and_opens_the_choice() {
        gtk::test_synced(|| {
            let root = std::env::temp_dir().join(format!("kajo-chooser-{}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let (live, recent, data) = (
                root.join("live-repo"),
                root.join("recent-repo"),
                root.join("data"),
            );
            repository(&live);
            repository(&recent);
            fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
            kajo::navigation::remember(&data, recent.to_str().unwrap()).unwrap();

            let window = gtk::Window::new();
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&gtk::Label::new(None)));
            window.set_child(Some(&overlay));
            window.present();
            let palette = Palette::install(&overlay, || {});
            let opened = Rc::new(RefCell::new(Vec::new()));
            // A shell in a subdirectory still names its repository.
            let shell = live.join("src").to_str().unwrap().to_owned();
            repository_chooser(
                &palette,
                &window,
                &data,
                vec![shell],
                &gtk::Label::new(None),
                Rc::new({
                    let opened = opened.clone();
                    move |root| opened.borrow_mut().push(root)
                }),
            );
            assert!(
                palette.is_open(),
                "the chooser opens before the list is ready"
            );
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(10);
            while palette.shown().len() < 3 {
                assert!(
                    Instant::now() < deadline,
                    "repositories were not listed: {:?}",
                    palette.shown()
                );
                while context.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
            let shown = palette.shown();
            let titles: Vec<_> = shown.iter().map(|(title, _)| title.as_str()).collect();
            assert_eq!(titles, ["live-repo", "recent-repo", "Choose Folder…"]);
            assert_eq!(
                shown[0].1,
                format!("main · {} · Open in a shell", live.display())
            );
            assert_eq!(shown[1].1, format!("main · {} · Recent", recent.display()));
            palette.activate_row(1);
            assert_eq!(*opened.borrow(), [recent.to_str().unwrap()]);
            assert!(!palette.is_open());
            window.close();
            fs::remove_dir_all(&root).unwrap();
        });
    }
}

#[cfg(target_os = "linux")]
fn main() -> gtk::glib::ExitCode {
    linux::run()
}
