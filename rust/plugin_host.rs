//! Running plugin commands, and the repository chooser of worktree views.

use crate::palette;
use crate::plugin_ui;
use crate::terminal::Deck;
use gtk::{gio, glib, prelude::*};
use kajo::plugin::{Manifest, PluginCommand};
use kajo::repositories::{self, Repository, Source as RepositorySource};
use kajo::resolve_worktree;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

use crate::{
    hints::KeyHints,
    ui::{choose_path, safe, Instrument},
    workshop::Workshop,
};

/// What a plugin command needs from the main window.
#[derive(Clone)]
pub(crate) struct PluginHost {
    /// The window, deck, repository choice, status line and data directory
    /// come from the Workshop itself, so the two cannot drift apart.
    pub(crate) bench: Workshop,
    pub(crate) plugins: Instrument,
    pub(crate) palette: Rc<palette::Palette>,
    /// The pinned commands and their title-bar buttons, once plugins load.
    pub(crate) pinned: Rc<RefCell<Vec<Pinned>>>,
    /// Key labels that follow the registry.
    pub(crate) hints: KeyHints,
}

/// A pinned command and the title-bar button its views light.
#[derive(Clone)]
pub(crate) struct Pinned {
    pub(crate) provider: Manifest,
    pub(crate) command: PluginCommand,
    pub(crate) instrument: Instrument,
}

impl PluginHost {
    pub(crate) fn window(&self) -> Option<gtk::ApplicationWindow> {
        self.bench.window()
    }

    pub(crate) fn deck(&self) -> &Deck {
        &self.bench.deck
    }

    #[allow(deprecated)]
    pub(crate) fn repo(&self) -> &gtk::ComboBoxText {
        &self.bench.panel.repo
    }

    pub(crate) fn status(&self) -> &gtk::Label {
        &self.bench.panel.status
    }

    pub(crate) fn data(&self) -> &Path {
        self.bench.data()
    }
}

pub(crate) fn open_plugin(host: &PluginHost, provider: Manifest, command: PluginCommand) {
    open_plugin_at(host, provider, command, None);
}

/// Run a plugin command. A worktree view without a selection uses
/// `explicit` when the person chose a repository; otherwise it follows the
/// focused shell's live directory, then its registered worktree or
/// Workshop's selection, and outside a checkout offers the repositories Kajo
/// knows about.
#[allow(deprecated)]
pub(crate) fn open_plugin_at(
    host: &PluginHost,
    provider: Manifest,
    command: PluginCommand,
    explicit: Option<String>,
) {
    let Some(window) = host.window() else {
        return;
    };
    let (repo, deck, status) = (host.repo(), host.deck().clone(), host.status().clone());
    let follows = command.context.needs_worktree() && !command.context.needs_selection();
    // A pinned command's views light its own title-bar button.
    let instrument = host
        .pinned
        .borrow()
        .iter()
        .find(|pinned| pinned.provider.id == provider.id && pinned.command.id == command.id)
        .map_or_else(|| host.plugins.clone(), |pinned| pinned.instrument.clone());
    let origin = deck.active();
    if let Some(review) = kajo::git_workbench::graph_review(&provider.id, &command) {
        let graph = plugin_ui::OpenGraph {
            deck: deck.clone(),
            data: host.data().to_owned(),
            review,
        };
        let parent = window.downgrade();
        let view = plugin_ui::open(
            &window,
            provider,
            command,
            explicit,
            serde_json::Value::Null,
            move || {
                if let Some(parent) = parent.upgrade() {
                    parent.present();
                }
                deck.focus();
            },
            None,
            Some(graph),
        );
        instrument.track(&view);
        host.bench.hold_results_for(&view);
        return;
    }
    let input = if command.context.needs_selection() {
        match origin.as_ref().and_then(|pane| deck.selected_text(pane)) {
            Some(text) if !text.trim().is_empty() => serde_json::Value::String(text),
            _ => {
                status.set_text("Select text in the active terminal first.");
                deck.focus();
                return;
            }
        }
    } else {
        serde_json::Value::Null
    };
    // Use the local PTY child's directory (/proc), never an OSC report.
    let directory = if follows && explicit.is_none() {
        origin
            .as_ref()
            .and_then(|terminal| deck.child_directory(terminal))
    } else {
        None
    };
    let path = deck
        .active_worktree()
        .ok()
        .map(|(_, worktree)| PathBuf::from(worktree))
        .or_else(|| {
            if command.context.needs_selection() {
                return None;
            }
            repo.active_id()
                .map(|worktree| PathBuf::from(worktree.as_str()))
        });
    let origin = origin.map(|terminal| terminal.downgrade());
    let host = host.clone();
    let needs_worktree = command.context.needs_worktree();
    let needs_selection = command.context.needs_selection();
    glib::spawn_future_local(async move {
        let still_active = || deck.active() == origin.as_ref().and_then(|origin| origin.upgrade());
        let show = {
            let (window, deck, origin) = (window.clone(), deck.clone(), origin.clone());
            let (host, held) = (host.clone(), host.clone());
            move |worktree: Option<String>| {
                let exit = {
                    let (window, deck) = (window.downgrade(), deck.clone());
                    move || {
                        if let Some(window) = window.upgrade() {
                            window.present();
                        }
                        if !origin
                            .and_then(|origin| origin.upgrade())
                            .is_some_and(|origin| deck.activate(&origin))
                        {
                            deck.focus();
                        }
                    }
                };
                // Switching reruns the command; one that asks first is reopened instead.
                let switch = (follows && !command.confirm).then(|| repository_switch(&host));
                let view = plugin_ui::open(
                    &window, provider, command, worktree, input, exit, switch, None,
                );
                instrument.track(&view);
                held.bench.hold_results_for(&view);
            }
        };
        if let Some(root) = explicit {
            show(Some(root));
            return;
        }
        let live_root = if let Some(directory) = directory.as_ref() {
            let directory = directory.clone();
            let result = gio::spawn_blocking(move || resolve_worktree(&directory)).await;
            if !still_active() {
                return;
            }
            match result {
                Ok(result) => result.ok(),
                Err(_) => {
                    status.set_text("Could not resolve the active shell directory.");
                    return;
                }
            }
        } else {
            None
        };
        let worktree = if live_root.is_some() || !needs_worktree {
            live_root
        } else if follows && (directory.is_some() || path.is_none()) {
            // Outside a checkout: offer the repositories Kajo knows about.
            let show = RefCell::new(Some(show));
            choose_repository(
                &host.palette,
                window.upcast_ref(),
                &host,
                Rc::new(move |root| {
                    if let Some(show) = show.take() {
                        show(Some(root));
                    }
                }),
            );
            return;
        } else {
            let Some(path) = (if let Some(path) = path.filter(|_| directory.is_none()) {
                Some(path)
            } else if needs_selection {
                status.set_text("Open a terminal in the commit’s Git worktree first.");
                None
            } else {
                choose_path(&window, true).await
            }) else {
                deck.focus();
                return;
            };
            match gio::spawn_blocking(move || resolve_worktree(&path)).await {
                Ok(Ok(path)) => Some(path),
                Ok(Err(error)) => {
                    status.set_text(&safe(&error.to_string()));
                    deck.focus();
                    return;
                }
                Err(_) => {
                    status.set_text("Could not resolve the worktree.");
                    deck.focus();
                    return;
                }
            }
        };
        if follows && !still_active() {
            return;
        }
        show(worktree);
    });
}

/// A worktree view's "Repositories" button: choose again, in place.
pub(crate) fn repository_switch(host: &PluginHost) -> plugin_ui::Switch {
    let host = host.clone();
    Rc::new(move |window, palette, open| choose_repository(palette, window, &host, open))
}

/// Offer the repositories from live shells, saved and recent workspaces
/// and Workshop in `palette`, most relevant first. "Choose Folder…" is
/// last, and the only route when Kajo knows of no repository yet. The
/// palette opens at once and fills when the list is ready.
pub(crate) fn choose_repository(
    palette: &Rc<palette::Palette>,
    window: &gtk::Window,
    host: &PluginHost,
    open: Rc<dyn Fn(String)>,
) {
    let live = host.deck().live_directories();
    repository_chooser(palette, window, host.data(), live, host.status(), open);
}

pub(crate) fn repository_chooser(
    palette: &Rc<palette::Palette>,
    window: &gtk::Window,
    data: &Path,
    live: Vec<String>,
    status: &gtk::Label,
    open: Rc<dyn Fn(String)>,
) {
    let browse: Rc<dyn Fn()> = Rc::new({
        let (window, status, open) = (window.downgrade(), status.clone(), open.clone());
        move || {
            let (window, status, open) = (window.clone(), status.clone(), open.clone());
            glib::spawn_future_local(async move {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let Some(path) = choose_path(&window, true).await else {
                    return;
                };
                match gio::spawn_blocking(move || resolve_worktree(&path)).await {
                    Ok(Ok(root)) => open(root),
                    Ok(Err(error)) => status.set_text(&safe(&error.to_string())),
                    Err(_) => status.set_text("Could not resolve the worktree."),
                }
            });
        }
    });
    let choose_folder = {
        let browse = browse.clone();
        palette::Entry::new(
            "Choose Folder…",
            "Browse for another Git worktree",
            move || browse(),
        )
        .choice("repository:choose")
    };
    let token = palette.show_loading(
        palette::Mode::Repositories,
        vec![choose_folder.clone()],
        None,
        "Finding the repositories you work in…",
    );
    let (data, status, palette) = (data.to_owned(), status.clone(), palette.clone());
    glib::spawn_future_local(async move {
        let found = match gio::spawn_blocking(move || repositories::gather(&data, &live)).await {
            Ok(found) => found,
            Err(_) => {
                status.set_text("Could not list repositories.");
                Vec::new()
            }
        };
        if found.is_empty() {
            palette.dismiss();
            browse();
            return;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut choices: Vec<_> = found
            .into_iter()
            .map(|repository| repository_entry(repository, home.as_deref(), open.clone()))
            .collect();
        choices.push(choose_folder);
        palette.fill(token, choices);
    });
}

pub(crate) fn repository_entry(
    repository: Repository,
    home: Option<&Path>,
    open: Rc<dyn Fn(String)>,
) -> palette::Entry {
    let source = match repository.source {
        RepositorySource::Live => "Open in a shell",
        RepositorySource::Saved => "Saved workspace",
        RepositorySource::Recent => "Recent",
        RepositorySource::Registered => "Workshop",
        RepositorySource::Project => "Projects folder",
    };
    // Shorten the home folder for display only.
    let shown = home
        .and_then(|home| Path::new(&repository.root).strip_prefix(home).ok())
        .map(|rest| {
            if rest.as_os_str().is_empty() {
                "~".to_owned()
            } else {
                format!("~/{}", rest.display())
            }
        })
        .unwrap_or_else(|| repository.root.clone());
    let detail = format!(
        "{} · {shown} · {source}",
        repository.branch.as_deref().unwrap_or("No branch")
    );
    let id = format!("repository:{}", repository.root);
    let root = repository.root;
    palette::Entry::new(&safe(&repository.name), &safe(&detail), move || {
        open(root.clone())
    })
    .choice(&id)
}
