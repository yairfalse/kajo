use crate::palette::Palette;
use crate::terminal::Deck;
use gtk::{gio, glib, prelude::*};
use kajo::plugin::{self, Action, Manifest, PluginCommand, View};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

const CHECKOUT_RETRY: Duration = Duration::from_secs(2);

/// Offer another repository for this view: `(window, palette, open)`.
pub type Switch = Rc<dyn Fn(&gtk::Window, &Rc<Palette>, Rc<dyn Fn(String)>)>;

pub struct OpenGraph {
    pub deck: Deck,
    pub data: PathBuf,
    pub review: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Following,
    /// The shell is in no repository: what it, or the person, showed last stays.
    Last,
    Projects,
    Selected,
    Pinned,
}

struct Graph {
    source: OpenGraph,
    scope: Cell<Scope>,
    sample: RefCell<Option<GraphSample>>,
    checking: Cell<bool>,
    recheck: Cell<bool>,
    projects_request: Cell<u64>,
    context: gtk::Label,
    follow: gtk::Button,
    pin: gtk::Button,
    projects: gtk::Box,
    scroll: gtk::ScrolledWindow,
    choose: gtk::Button,
    search: gtk::SearchEntry,
    activity: gtk::Label,
    results: RefCell<Option<kajo::repositories::Projects>>,
}

struct GraphSample {
    directory: Option<PathBuf>,
    root: Option<String>,
    retry_at: Instant,
}

#[derive(Clone)]
struct Page {
    command: PluginCommand,
    input: Value,
    content: View,
}

#[derive(Clone, Copy)]
enum Mode {
    Root,
    Follow,
    Child,
    Refresh,
    Updated,
}

struct Pane {
    window: glib::WeakRef<gtk::Window>,
    provider: Manifest,
    worktree: RefCell<Option<String>>,
    /// The command and input the view opened with; a repository switch reruns it.
    root: (PluginCommand, Value),
    repositories: Option<gtk::Button>,
    back: gtk::Button,
    refresh: gtk::Button,
    close: gtk::Button,
    heading: gtk::Label,
    message: gtk::Label,
    /// A plugin's word that the view may be incomplete.
    partial: gtk::Label,
    summary: gtk::Label,
    text: gtk::TextView,
    text_scroll: gtk::ScrolledWindow,
    list_scroll: gtk::ScrolledWindow,
    rows: gtk::ListBox,
    buttons: gtk::Box,
    pages: RefCell<Vec<Page>>,
    ticket: RefCell<Option<String>>,
    revision: Cell<u64>,
    changing_rows: Cell<bool>,
    graph: Option<Graph>,
}

#[allow(clippy::too_many_arguments)]
pub fn open(
    parent: &gtk::ApplicationWindow,
    provider: Manifest,
    command: PluginCommand,
    worktree: Option<String>,
    input: Value,
    exit: impl FnOnce() + 'static,
    switch: Option<Switch>,
    graph: Option<OpenGraph>,
) -> gtk::Window {
    let window = gtk::Window::builder()
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(670)
        .default_height(540)
        .title("Kajo Workbench")
        .build();
    window.add_css_class("kajo-instrument");
    let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(18);
    root.set_margin_end(18);
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let back = gtk::Button::with_label("Back");
    let heading = gtk::Label::new(Some(&command.label));
    heading.set_hexpand(true);
    heading.set_xalign(0.0);
    heading.set_ellipsize(gtk::pango::EllipsizeMode::End);
    heading.add_css_class("title-2");
    let refresh = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh.set_tooltip_text(Some("Refresh"));
    refresh.update_property(&[gtk::accessible::Property::Label("Refresh")]);
    let close = gtk::Button::from_icon_name("window-close-symbolic");
    close.set_tooltip_text(Some("Back to terminal (Esc)"));
    close.update_property(&[gtk::accessible::Property::Label("Back to terminal")]);
    for button in [&back, &refresh, &close] {
        button.add_css_class("flat");
    }
    bar.append(&back);
    bar.append(&heading);
    // A worktree view can switch to another repository without leaving it.
    let repositories = (switch.is_some() || graph.is_some()).then(|| {
        let button = gtk::Button::with_mnemonic(if graph.is_some() {
            "_Projects"
        } else {
            "_Repositories"
        });
        button.add_css_class("flat");
        button.set_tooltip_text(Some("Show another repository you are working in"));
        bar.append(&button);
        button
    });
    bar.append(&refresh);
    bar.append(&close);
    root.append(&bar);
    let graph = graph.map(|source| {
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let context = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .wrap(true)
            .build();
        context.add_css_class("dim-label");
        let follow = gtk::Button::with_label("Follow Shell");
        let pin = gtk::Button::with_label("Pin");
        for button in [&follow, &pin] {
            button.add_css_class("flat");
        }
        controls.append(&context);
        controls.append(&pin);
        controls.append(&follow);
        root.append(&controls);
        let projects = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&projects)
            .vexpand(true)
            .build();
        let choose = gtk::Button::with_label("Choose Folder…");
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Find a repository")
            .tooltip_text("Find a repository (Ctrl+F). Shift+Enter reviews the first match.")
            .build();
        search.set_key_capture_widget(Some(&window));
        let activity = gtk::Label::builder().xalign(0.0).wrap(true).build();
        activity.add_css_class("dim-label");
        Graph {
            source,
            scope: Cell::new(if worktree.is_some() {
                Scope::Pinned
            } else {
                Scope::Following
            }),
            sample: RefCell::new(None),
            checking: Cell::new(false),
            recheck: Cell::new(false),
            projects_request: Cell::new(0),
            context,
            follow,
            pin,
            projects,
            scroll,
            choose,
            search,
            activity,
            results: RefCell::new(None),
        }
    });
    let message = gtk::Label::new(None);
    message.set_xalign(0.0);
    message.set_wrap(true);
    message.set_selectable(true);
    message
        .bind_property("label", &message, "visible")
        .transform_to(|_, value: String| Some(!value.is_empty()))
        .sync_create()
        .build();
    root.append(&message);
    let partial = gtk::Label::builder()
        .xalign(0.0)
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .visible(false)
        .build();
    partial.add_css_class("kajo-partial");
    root.append(&partial);
    let summary = gtk::Label::builder()
        .xalign(0.0)
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .max_width_chars(72)
        .build();
    summary.add_css_class("dim-label");
    root.append(&summary);
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    if let Some(graph) = &graph {
        root.append(&graph.activity);
        root.append(&graph.search);
        root.append(&graph.scroll);
        graph.choose.set_halign(gtk::Align::Start);
        root.append(&graph.choose);
    }
    let text = gtk::TextView::builder()
        .editable(false)
        .monospace(true)
        .build();
    let text_scroll = gtk::ScrolledWindow::builder().child(&text).build();
    root.append(&text_scroll);
    let rows = gtk::ListBox::new();
    rows.set_activate_on_single_click(false);
    let list_scroll = gtk::ScrolledWindow::builder()
        .child(&rows)
        .vexpand(true)
        .build();
    root.append(&list_scroll);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    root.append(&buttons);
    let layer = gtk::Overlay::new();
    layer.set_child(Some(&root));
    window.set_child(Some(&layer));
    let palette = Palette::install(&layer, {
        let rows = rows.downgrade();
        move || {
            if let Some(rows) = rows.upgrade() {
                rows.grab_focus();
            }
        }
    });

    let pane = Rc::new(Pane {
        window: window.downgrade(),
        provider,
        worktree: RefCell::new(worktree),
        root: (command.clone(), input.clone()),
        repositories,
        back,
        refresh,
        close,
        heading,
        message,
        partial,
        summary,
        text,
        text_scroll,
        list_scroll,
        rows,
        buttons,
        pages: RefCell::new(vec![]),
        ticket: RefCell::new(None),
        revision: Cell::new(0),
        changing_rows: Cell::new(false),
        graph,
    });
    let exit = RefCell::new(Some(exit));
    window.connect_close_request({
        let pane = pane.clone();
        move |_| {
            pane.stop();
            if let Some(exit) = exit.borrow_mut().take() {
                // Let GTK finish closing the transient before choosing its return focus.
                glib::idle_add_local_once(exit);
            }
            glib::Propagation::Proceed
        }
    });
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let (window, palette) = (window.downgrade(), Rc::downgrade(&palette));
        let repositories = pane.repositories.as_ref().map(|button| button.downgrade());
        let pane = Rc::downgrade(&pane);
        move |_, key, _, modifiers| {
            let shortcut = modifiers & gtk::accelerator_get_default_mod_mask();
            if let Some(pane) = pane.upgrade() {
                if let Some(graph) = pane
                    .graph
                    .as_ref()
                    .filter(|graph| graph.scope.get() == Scope::Projects)
                {
                    if matches!(key, gtk::gdk::Key::f | gtk::gdk::Key::F)
                        && shortcut == gtk::gdk::ModifierType::CONTROL_MASK
                    {
                        graph.search.grab_focus();
                        return glib::Propagation::Stop;
                    }
                    let in_search = window
                        .upgrade()
                        .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
                        .is_some_and(|focus| {
                            focus == graph.search.clone().upcast::<gtk::Widget>()
                                || focus.is_ancestor(&graph.search)
                        });
                    if in_search
                        && matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter)
                        && shortcut == gtk::gdk::ModifierType::SHIFT_MASK
                    {
                        pane.open_first_project(true);
                        return glib::Propagation::Stop;
                    }
                }
            }
            // A keyboard-activated GTK button clicks only after its pressed
            // animation; answer the Alt+R mnemonic at once so typing that
            // follows reaches the chooser.
            if matches!(key, gtk::gdk::Key::r | gtk::gdk::Key::R)
                && shortcut == gtk::gdk::ModifierType::ALT_MASK
            {
                if let Some(button) = repositories
                    .as_ref()
                    .and_then(|button| button.upgrade())
                    .filter(|button| button.is_visible() && button.is_sensitive())
                {
                    button.emit_clicked();
                    return glib::Propagation::Stop;
                }
            }
            if key != gtk::gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            // Esc leaves the repository chooser first, then the view.
            if palette.upgrade().is_some_and(|palette| palette.is_open()) {
                return glib::Propagation::Proceed;
            }
            if let Some(window) = window.upgrade() {
                window.close();
            }
            glib::Propagation::Stop
        }
    });
    window.add_controller(keys);
    pane.close.connect_clicked({
        let window = window.downgrade();
        move |_| {
            if let Some(window) = window.upgrade() {
                window.close();
            }
        }
    });
    if let (Some(button), Some(switch)) = (pane.repositories.as_ref(), switch) {
        let (weak, window, palette) = (Rc::downgrade(&pane), window.downgrade(), palette.clone());
        let choose = move |_: &gtk::Button| {
            let Some(window) = window.upgrade() else {
                return;
            };
            let weak = weak.clone();
            switch(
                &window,
                &palette,
                Rc::new(move |root| {
                    if let Some(pane) = weak.upgrade() {
                        pane.pick_repository(root, false);
                    }
                }),
            );
        };
        button.connect_clicked(choose);
    }
    if let Some(graph) = &pane.graph {
        if let Some(button) = &pane.repositories {
            button.connect_clicked(with_pane(&pane, |pane| pane.show_projects()));
        }
        graph
            .choose
            .connect_clicked(with_pane(&pane, |pane| pane.choose_project_folder()));
    }
    pane.back.connect_clicked(with_pane(&pane, |pane| {
        pane.stop();
        pane.advance_revision();
        if pane.pages.borrow().len() > 1 {
            pane.pages.borrow_mut().pop();
        }
        pane.message.set_text("");
        pane.render(true);
    }));
    pane.refresh.connect_clicked(with_pane(&pane, |pane| {
        if let Some(graph) = pane
            .graph
            .as_ref()
            .filter(|graph| graph.scope.get() == Scope::Projects)
        {
            graph.recheck.set(true);
            pane.poll_graph();
            return;
        }
        let page = pane.pages.borrow().last().cloned();
        if let Some(page) = page.filter(|page| !page.command.confirm) {
            pane.run(page.command, page.input, Mode::Refresh);
        }
    }));
    pane.rows.connect_row_selected({
        let weak = Rc::downgrade(&pane);
        move |_, row| {
            if let Some(pane) = weak.upgrade().filter(|pane| !pane.changing_rows.get()) {
                pane.actions(row.map(|row| row.index() as usize));
            }
        }
    });
    pane.rows.connect_row_activated({
        let weak = Rc::downgrade(&pane);
        move |_, row| {
            if let Some(pane) = weak.upgrade().filter(|pane| pane.ticket.borrow().is_none()) {
                let data = pane
                    .pages
                    .borrow()
                    .last()
                    .and_then(|page| page.content.rows.get(row.index() as usize))
                    .cloned();
                if let Some(data) = data {
                    if let Some(action) = data.actions.first() {
                        pane.activate(action.clone(), data.label);
                    }
                }
            }
        }
    });
    pane.render(false);
    if let Some(graph) = &pane.graph {
        let weak = Rc::downgrade(&pane);
        graph.search.connect_search_changed(move |_| {
            if let Some(pane) = weak.upgrade() {
                pane.render_projects();
            }
        });
        let weak = Rc::downgrade(&pane);
        graph.search.connect_activate(move |_| {
            if let Some(pane) = weak.upgrade() {
                pane.open_first_project(false);
            }
        });
        graph.follow.connect_clicked(with_pane(&pane, |pane| {
            let graph = pane.graph.as_ref().expect("graph controls");
            graph.scope.set(Scope::Following);
            graph.sample.replace(None);
            pane.worktree.replace(None);
            pane.clear_view();
            pane.poll_graph();
        }));
        graph.pin.connect_clicked(with_pane(&pane, |pane| {
            pane.graph
                .as_ref()
                .expect("graph controls")
                .scope
                .set(Scope::Pinned);
            pane.render_scope();
        }));
        if graph.scope.get() == Scope::Pinned {
            pane.run(command, input, Mode::Follow);
        } else {
            pane.poll_graph();
        }
        let weak = Rc::downgrade(&pane);
        glib::timeout_add_local(Duration::from_millis(300), move || {
            let Some(pane) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            pane.poll_graph();
            glib::ControlFlow::Continue
        });
    } else if command.confirm {
        let pane = pane.clone();
        glib::spawn_future_local(async move {
            if pane.confirm(&command.label, None).await {
                pane.run(command, input, Mode::Root);
            } else if let Some(window) = pane.window.upgrade() {
                window.close();
            }
        });
    } else {
        pane.run(command, input, Mode::Root);
    }
    window.present();
    window
}

fn with_pane(pane: &Rc<Pane>, f: impl Fn(&Rc<Pane>) + 'static) -> impl Fn(&gtk::Button) + 'static {
    let weak = Rc::downgrade(pane);
    move |_| {
        if let Some(pane) = weak.upgrade() {
            f(&pane);
        }
    }
}

impl Pane {
    fn advance_revision(&self) {
        self.revision.set(self.revision.get().wrapping_add(1));
    }

    fn stop(&self) {
        if let Some(ticket) = self.ticket.borrow_mut().take() {
            plugin::cancel(&ticket);
        }
    }

    fn render_scope(&self) {
        let Some(graph) = &self.graph else {
            return;
        };
        let scope = graph.scope.get();
        let project = (self.worktree.borrow().as_deref())
            .and_then(|root| Path::new(root).file_name())
            .map(|name| plain(&name.to_string_lossy()));
        let of = |words: &str| {
            (project.as_ref()).map_or_else(|| words.into(), |name| format!("{name} · {words}"))
        };
        graph.context.set_text(
            match scope {
                Scope::Following => of("Following shell"),
                Scope::Last => of("Shown last. Your shell is in no repository."),
                Scope::Projects if active_directory(&graph.source.deck).is_none() => {
                    "Shell directory unavailable. Choose a repository.".into()
                }
                Scope::Projects => "Choose a repository. Your shell stays where it is.".into(),
                Scope::Selected => of("From Projects"),
                Scope::Pinned => of("Pinned repository"),
            }
            .as_str(),
        );
        (graph.follow).set_visible(!matches!(scope, Scope::Following | Scope::Last));
        graph.pin.set_visible(
            matches!(scope, Scope::Following | Scope::Last | Scope::Selected)
                && self.worktree.borrow().is_some(),
        );
        graph.scroll.set_visible(scope == Scope::Projects);
        graph.search.set_visible(scope == Scope::Projects);
        graph.choose.set_visible(scope == Scope::Projects);
        graph
            .activity
            .set_visible(scope == Scope::Projects && graph.results.borrow().is_some());
    }

    fn clear_view(self: &Rc<Self>) {
        self.stop();
        self.advance_revision();
        self.pages.borrow_mut().clear();
        self.message.set_text("");
        self.render(false);
    }

    fn show_projects(self: &Rc<Self>) {
        let Some(graph) = &self.graph else {
            return;
        };
        graph.scope.set(Scope::Projects);
        self.worktree.replace(None);
        self.clear_view();
        graph.results.replace(None);
        graph.activity.set_visible(false);
        while let Some(child) = graph.projects.first_child() {
            graph.projects.remove(&child);
        }
        // Typing finds a repository at once, and Enter opens it.
        graph.search.grab_focus();
        self.message.set_text("Finding repositories…");
        let request = graph.projects_request.get().wrapping_add(1);
        graph.projects_request.set(request);
        let data = graph.source.data.clone();
        let directory = active_directory(&graph.source.deck);
        let live = graph.source.deck.live_directories();
        let agents = graph.source.deck.live_agent_directories();
        let sampled = glib::DateTime::now_local()
            .and_then(|now| now.format("%x %X"))
            .ok();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                kajo::repositories::projects(&data, directory.as_deref(), &live, &agents)
            })
            .await;
            let Some(pane) = weak.upgrade() else {
                return;
            };
            let Some(graph) = &pane.graph else {
                return;
            };
            if graph.scope.get() != Scope::Projects || graph.projects_request.get() != request {
                return;
            }
            match result {
                Ok(projects) => {
                    graph.results.replace(Some(projects));
                    graph.activity.set_text(&sampled.map_or_else(
                        || "Activity snapshot · Refresh to update".into(),
                        |time| format!("Activity as of {time} · Refresh to update"),
                    ));
                    graph.activity.set_visible(true);
                    pane.render_projects();
                }
                Err(_) => pane.message.set_text("Could not list repositories."),
            }
        });
    }

    fn render_projects(self: &Rc<Self>) {
        let Some(graph) = &self.graph else {
            return;
        };
        let results = graph.results.borrow();
        let Some(projects) = results.as_ref() else {
            return;
        };
        while let Some(child) = graph.projects.first_child() {
            graph.projects.remove(&child);
        }
        self.message.set_text(
            match (projects.inventory_partial, projects.attention_partial) {
                (true, true) => {
                    "Some repositories aren’t listed. Saved attention could not be fully read."
                }
                (true, false) => "Some repositories aren’t listed.",
                (false, true) => "Saved attention could not be fully read.",
                (false, false) => "",
            },
        );
        if projects.repositories.is_empty() {
            let empty = gtk::Label::builder()
                .label("No known Git repositories here yet.")
                .xalign(0.0)
                .wrap(true)
                .build();
            graph.projects.append(&empty);
            return;
        }
        let query = graph.search.text().trim().to_lowercase();
        let mut found = false;
        for item in &projects.repositories {
            let copies: Vec<_> = (item.copies.iter())
                .filter(|copy| matches_project(&copy.repository, &query))
                .collect();
            let all = matches_project(&item.repository, &query)
                || item.project.to_lowercase().contains(&query);
            if !all && copies.is_empty() {
                continue;
            }
            found = true;
            if all {
                graph
                    .projects
                    .append(&self.project_row(item, &item.project));
            }
            if all && !copies.is_empty() {
                // Git Graph shows the branches of all of them anyway.
                let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
                list.set_margin_start(18);
                for copy in &copies {
                    list.append(&self.project_row(copy, &copy.repository.name));
                }
                let more = gtk::Expander::builder()
                    .label(match copies.len() {
                        1 => "1 more working copy".into(),
                        count => format!("{count} more working copies"),
                    })
                    .child(&list)
                    .build();
                graph.projects.append(&more);
            } else {
                for copy in &copies {
                    (graph.projects).append(&self.project_row(copy, &copy.repository.name));
                }
            }
            graph
                .projects
                .append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }
        if !found {
            graph.projects.append(
                &gtk::Label::builder()
                    .label("No matching repositories.")
                    .xalign(0.0)
                    .build(),
            );
        }
    }

    fn project_row(
        self: &Rc<Self>,
        item: &kajo::repositories::ProjectRepository,
        name: &str,
    ) -> gtk::Box {
        let repo = &item.repository;
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.set_margin_top(5);
        row.set_margin_bottom(5);
        let labels = gtk::Box::new(gtk::Orientation::Vertical, 4);
        labels.set_hexpand(true);
        let open = gtk::Button::with_label(&plain(name));
        open.set_halign(gtk::Align::Start);
        open.add_css_class("flat");
        open.set_tooltip_text(Some("Show Git Graph"));
        let path = repo.root.clone();
        open.connect_clicked(with_pane(self, move |pane| {
            pane.pick_repository(path.clone(), false)
        }));
        labels.append(&open);
        let detail = gtk::Label::builder()
            .label(plain(&format!(
                "{} · {}",
                repo.branch.as_deref().unwrap_or("No branch"),
                repo.root
            )))
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .tooltip_text(plain(&repo.root))
            .build();
        detail.add_css_class("dim-label");
        labels.append(&detail);
        let marks = match (item.attention, item.live_agent) {
            (true, true) => "Needs attention · Live agent",
            (true, false) => "Needs attention",
            (false, true) => "Live agent",
            (false, false) => "",
        };
        if !marks.is_empty() {
            labels.append(&gtk::Label::builder().label(marks).xalign(0.0).build());
        }
        row.append(&labels);
        let review = gtk::Button::with_label("Review");
        review.set_valign(gtk::Align::Center);
        review.update_property(&[gtk::accessible::Property::Label(&format!(
            "Review {}",
            plain(name)
        ))]);
        let path = repo.root.clone();
        review.connect_clicked(with_pane(self, move |pane| {
            pane.pick_repository(path.clone(), true)
        }));
        row.append(&review);
        row
    }

    fn open_first_project(self: &Rc<Self>, review: bool) {
        let Some(graph) = self
            .graph
            .as_ref()
            .filter(|graph| graph.scope.get() == Scope::Projects)
        else {
            return;
        };
        let query = graph.search.text().trim().to_lowercase();
        let root = graph.results.borrow().as_ref().and_then(|projects| {
            (projects.repositories.iter())
                .find_map(|item| {
                    if item.project.to_lowercase().contains(&query) {
                        return Some(item);
                    }
                    std::iter::once(item)
                        .chain(&item.copies)
                        .find(|row| matches_project(&row.repository, &query))
                })
                .map(|item| item.repository.root.clone())
        });
        if let Some(root) = root {
            self.pick_repository(root, review);
        }
    }

    fn choose_project_folder(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let view = self.revision.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Some(directory) = crate::ui::choose_path(&window, true).await else {
                return;
            };
            let root = gio::spawn_blocking(move || kajo::resolve_worktree(&directory)).await;
            let Some(pane) = weak
                .upgrade()
                .filter(|pane| pane.revision.get() == view && window.is_visible())
            else {
                return;
            };
            match root {
                Ok(Ok(root)) => pane.pick_repository(root, false),
                Ok(Err(error)) => pane.message.set_text(&plain(&error.to_string())),
                Err(_) => pane
                    .message
                    .set_text("Could not read the selected checkout."),
            }
        });
    }

    fn poll_graph(self: &Rc<Self>) {
        let Some(graph) = &self.graph else {
            return;
        };
        if graph.scope.get() == Scope::Pinned || graph.checking.get() {
            return;
        }
        let directory = active_directory(&graph.source.deck);
        let requested = graph.recheck.replace(false);
        if !requested
            && graph.sample.borrow().as_ref().is_some_and(|sample| {
                sample.directory == directory
                    && (sample.root.is_some()
                        || directory.is_none()
                        || Instant::now() < sample.retry_at)
            })
        {
            return;
        }
        graph.checking.set(true);
        let cwd = directory.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let root = gio::spawn_blocking(move || cwd.as_deref().and_then(resolve_directory))
                .await
                .ok()
                .flatten();
            let Some(pane) = weak.upgrade() else {
                return;
            };
            let Some(graph) = &pane.graph else {
                return;
            };
            graph.checking.set(false);
            if graph.scope.get() == Scope::Pinned
                || active_directory(&graph.source.deck) != directory
            {
                return;
            }
            let previous = graph.sample.replace(Some(GraphSample {
                directory: directory.clone(),
                root: root.clone(),
                retry_at: Instant::now() + CHECKOUT_RETRY,
            }));
            let changed = previous.as_ref().is_none_or(|sample| sample.root != root);
            let directory_changed = previous
                .as_ref()
                .is_none_or(|sample| sample.directory != directory);
            match root {
                Some(root) if changed => {
                    if graph.scope.get() == Scope::Following
                        && pane.worktree.borrow().as_ref() == Some(&root)
                    {
                        return;
                    }
                    graph.scope.set(Scope::Following);
                    pane.worktree.replace(Some(root));
                    pane.clear_view();
                    pane.run(pane.root.0.clone(), pane.root.1.clone(), Mode::Follow);
                }
                // Someone who is choosing goes on choosing.
                None if changed && graph.scope.get() != Scope::Projects => pane.show_last(),
                None if changed => pane.show_projects(),
                _ if graph.scope.get() == Scope::Projects && (directory_changed || requested) => {
                    pane.show_projects();
                }
                _ => {}
            }
        });
    }

    /// Outside a repository: what is there stays, or the graph of last time comes back.
    fn show_last(self: &Rc<Self>) {
        let Some(graph) = &self.graph else {
            return;
        };
        if self.worktree.borrow().is_some() {
            graph.scope.set(Scope::Last);
            return self.render_scope();
        }
        let (data, revision) = (graph.source.data.clone(), self.revision.get());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let root = gio::spawn_blocking(move || kajo::repositories::last_graph(&data)).await;
            let Some(pane) = (weak.upgrade()).filter(|pane| pane.revision.get() == revision) else {
                return;
            };
            let (Some(graph), Ok(Some(root))) = (&pane.graph, root) else {
                return pane.show_projects();
            };
            graph.scope.set(Scope::Last);
            pane.worktree.replace(Some(root));
            pane.render_scope();
            pane.run(pane.root.0.clone(), pane.root.1.clone(), Mode::Follow);
        });
    }

    fn run(self: &Rc<Self>, command: PluginCommand, input: Value, mode: Mode) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.stop();
        self.advance_revision();
        let ticket = format!("gtk-plugin-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        self.ticket.replace(Some(ticket.clone()));
        self.message.set_text("Working…");
        self.refresh.set_sensitive(false);
        self.buttons.set_sensitive(false);
        let worktree = self.worktree.borrow().clone();
        let provider = self.provider.clone();
        let data = self.graph.as_ref().map(|graph| graph.source.data.clone());
        let original = self.pages.borrow().first().cloned();
        let weak: Weak<Self> = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let job = ticket.clone();
            let result = gio::spawn_blocking(move || {
                let content = provider.invoke_registered(
                    &command.id,
                    worktree.as_deref(),
                    input.clone(),
                    command.confirm,
                    &job,
                )?;
                // It opened, so it can be opened again. Not being able to keep that is no
                // reason to hide the graph.
                if let (Some(data), Some(root), Mode::Root | Mode::Follow) =
                    (&data, &worktree, mode)
                {
                    let _ = kajo::repositories::remember_graph(data, root);
                }
                let (command, input) = match (mode, original) {
                    (Mode::Updated, Some(page)) => (page.command, page.input),
                    _ => (command, input),
                };
                Ok::<_, kajo::Error>(Page {
                    command,
                    input,
                    content,
                })
            })
            .await;
            let Some(pane) = weak
                .upgrade()
                .filter(|pane| pane.ticket.borrow().as_deref() == Some(ticket.as_str()))
            else {
                return;
            };
            pane.ticket.replace(None);
            match result {
                Ok(Ok(page)) => {
                    {
                        let mut pages = pane.pages.borrow_mut();
                        match mode {
                            Mode::Root | Mode::Follow | Mode::Updated => pages.clear(),
                            Mode::Refresh => {
                                pages.pop();
                            }
                            Mode::Child => {
                                if pages.len() == 20 {
                                    pages.remove(1);
                                }
                            }
                        }
                        pages.push(page);
                    }
                    pane.message.set_text("");
                    pane.render(!matches!(mode, Mode::Follow));
                }
                Ok(Err(error)) => pane.message.set_text(&plain(&error.to_string())),
                Err(_) => pane.message.set_text("Plugin worker failed."),
            }
            pane.refresh.set_sensitive(
                pane.pages
                    .borrow()
                    .last()
                    .is_some_and(|page| !page.command.confirm),
            );
            pane.buttons.set_sensitive(true);
        });
    }

    /// Replace the view with the same command in another repository.
    fn pick_repository(self: &Rc<Self>, root: String, review: bool) {
        let mut command = self.root.0.clone();
        if let Some(graph) = &self.graph {
            if review {
                let Some(review) = self
                    .provider
                    .commands
                    .iter()
                    .find(|item| item.id == graph.source.review && !item.confirm)
                else {
                    return;
                };
                command = review.clone();
            }
            graph.scope.set(Scope::Selected);
            self.clear_view();
        }
        self.worktree.replace(Some(root));
        self.render_scope();
        self.run(command, self.root.1.clone(), Mode::Root);
    }

    fn render(self: &Rc<Self>, focus: bool) {
        self.render_scope();
        let pages = self.pages.borrow();
        self.back.set_visible(pages.len() > 1);
        if let Some(button) = &self.repositories {
            button.set_visible(self.graph.as_ref().map_or_else(
                || pages.len() <= 1,
                |graph| graph.scope.get() != Scope::Projects,
            ));
        }
        self.refresh
            .set_sensitive(pages.last().is_some_and(|page| !page.command.confirm));
        self.changing_rows.set(true);
        while let Some(row) = self.rows.first_child() {
            self.rows.remove(&row);
        }
        let Some(page) = pages.last() else {
            if let Some(graph) = &self.graph {
                let title = if graph.scope.get() == Scope::Projects {
                    "Projects"
                } else {
                    &self.root.0.label
                };
                self.heading.set_text(title);
                if let Some(window) = self.window.upgrade() {
                    window.set_title(Some(&format!("Kajo Workbench — {title}")));
                }
                self.refresh
                    .set_sensitive(graph.scope.get() == Scope::Projects);
            }
            while let Some(child) = self.buttons.first_child() {
                self.buttons.remove(&child);
            }
            self.changing_rows.set(false);
            self.list_scroll.set_visible(false);
            self.partial.set_visible(false);
            self.summary.set_visible(false);
            self.text_scroll.set_visible(false);
            return;
        };
        self.heading.set_text(&plain(&page.content.title));
        if let Some(window) = self.window.upgrade() {
            window.set_title(Some(&format!(
                "Kajo Workbench — {}",
                plain(&page.content.title)
            )));
        }
        let has_rows = !page.content.rows.is_empty();
        let compact = page.content.compact;
        let partial = page.content.partial.as_deref().map(plain);
        self.partial
            .set_text(partial.as_deref().unwrap_or_default());
        self.partial.set_visible(partial.is_some());
        let text = plain(&page.content.text);
        self.summary.set_text(&text);
        self.summary.set_visible(compact && !text.is_empty());
        self.text.buffer().set_text(&text);
        self.text_scroll
            .set_visible(!compact && (!text.is_empty() || !has_rows));
        self.text_scroll
            .set_min_content_height(if has_rows { 72 } else { -1 });
        self.text_scroll.set_vexpand(!has_rows);
        self.list_scroll.set_visible(has_rows);
        // Separators would cut a graph's lines between rows.
        self.rows.set_show_separators(
            !has_rows
                || page
                    .content
                    .rows
                    .iter()
                    .all(|row| row.lanes.is_empty() && row.graph.is_none()),
        );
        // A laid-out graph (`graph`) takes its widest column; ASCII lanes
        // their longest line. A view has one or the other.
        let cells = page
            .content
            .rows
            .iter()
            .filter_map(|row| row.graph.as_ref())
            .flat_map(graph_columns_of)
            .max()
            .map_or(0, |widest| widest + 1);
        let ascii = page
            .content
            .rows
            .iter()
            .flat_map(|row| row.lanes.iter())
            .map(String::len)
            .max()
            .unwrap_or(0);
        let graph_columns = if cells > 0 { cells } else { ascii };
        let mut group = "";
        for (index, row) in page.content.rows.iter().enumerate() {
            let item = gtk::Box::new(gtk::Orientation::Vertical, 2);
            item.set_margin_end(10);
            item.set_margin_start(if graph_columns == 0 { 10 } else { 0 });
            item.set_margin_top(if graph_columns == 0 { 8 } else { 5 });
            item.set_margin_bottom(if graph_columns == 0 { 8 } else { 0 });
            if graph_columns == 0 && row.group != group {
                let heading = gtk::Label::builder()
                    .label(plain(&row.group))
                    .xalign(0.0)
                    .build();
                heading.add_css_class("heading");
                heading.add_css_class("dim-label");
                heading.set_margin_bottom(4);
                item.append(&heading);
                group = &row.group;
            }
            let title = gtk::Label::builder()
                .label(plain(&row.label))
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .width_chars(if graph_columns == 0 { 1 } else { 28 })
                .build();
            title.set_tooltip_text(Some(&plain(&row.label)));
            // Rows drawn beside graph lanes read as names, not as code.
            // A row beside a graph, or with marks, reads as a name; other
            // labels are paths and code, in monospace.
            title.add_css_class(if graph_columns > 0 || !row.marks.is_empty() {
                "heading"
            } else {
                "monospace"
            });
            if row.marks.is_empty() {
                item.append(&title);
            } else {
                // Beside a graph the marks lead, as git prints a commit's
                // names before its subject; elsewhere they trail, so every
                // label starts at the same left edge.
                let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let leading = row.graph.is_some();
                if !leading {
                    heading.append(&title);
                }
                for mark in &row.marks {
                    let word = gtk::Label::new(Some(&plain(&mark.text)));
                    word.add_css_class("kajo-mark");
                    word.add_css_class(tone_class(mark.tone));
                    heading.append(&word);
                }
                if leading {
                    title.set_hexpand(true);
                    heading.append(&title);
                }
                item.append(&heading);
            }
            if !row.detail.is_empty() {
                let detail = gtk::Label::builder()
                    .label(plain(&row.detail))
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                detail.add_css_class("dim-label");
                detail.add_css_class("caption");
                detail.set_tooltip_text(Some(&plain(&row.detail)));
                item.append(&detail);
            }
            let list_row = gtk::ListBoxRow::new();
            list_row.add_css_class("kajo-plugin-row");
            if graph_columns == 0 {
                list_row.set_child(Some(&item));
            } else {
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                if cells > 0 {
                    let room = page
                        .content
                        .rows
                        .iter()
                        .any(|row| row.graph.as_ref().is_some_and(|graph| graph.more > 0));
                    line.append(&graph_cell(row.graph.clone(), cells, room));
                    item.set_valign(gtk::Align::Start);
                    item.set_hexpand(true);
                    line.append(&item);
                    list_row.set_child(Some(&line));
                    self.rows.append(&list_row);
                    continue;
                }
                let previous = index
                    .checked_sub(1)
                    .and_then(|i| page.content.rows[i].lanes.last())
                    .cloned();
                let next = page
                    .content
                    .rows
                    .get(index + 1)
                    .and_then(|row| row.lanes.first())
                    .cloned();
                line.append(&graph_lane(
                    row.lanes.clone(),
                    graph_columns,
                    previous,
                    next,
                ));
                item.set_valign(gtk::Align::Start);
                item.set_hexpand(true);
                line.append(&item);
                list_row.set_child(Some(&line));
            }
            self.rows.append(&list_row);
        }
        // The plugin may name the row to start on, such as Git Graph's HEAD.
        let start = pages
            .last()
            .and_then(|page| page.content.focus)
            .unwrap_or(0);
        drop(pages);
        self.changing_rows.set(false);
        let first = self
            .rows
            .row_at_index(i32::try_from(start).unwrap_or(0))
            .or_else(|| self.rows.row_at_index(0));
        let start = first
            .as_ref()
            .map_or(0, |row| usize::try_from(row.index()).unwrap_or(0));
        self.rows.select_row(first.as_ref());
        self.actions(first.as_ref().map(|_| start));
        if !focus {
            // Set the transient's own focus widget for when it next receives
            // the keyboard; never present it or request top-level focus here.
            if let Some(window) = self.window.upgrade() {
                gtk::prelude::GtkWindowExt::set_focus(&window, first.as_ref());
            }
            return;
        }
        if let Some(first) = first {
            first.grab_focus();
        } else if self.text_scroll.is_visible() {
            self.text.grab_focus();
        } else {
            self.close.grab_focus();
        }
    }

    fn actions(self: &Rc<Self>, index: Option<usize>) {
        while let Some(child) = self.buttons.first_child() {
            self.buttons.remove(&child);
        }
        let pages = self.pages.borrow();
        let Some(row) = pages.last().and_then(|page| page.content.rows.get(index?)) else {
            return;
        };
        for action in &row.actions {
            let button = gtk::Button::with_label(&plain(&action.label));
            let (action, row) = (action.clone(), row.label.clone());
            button.connect_clicked(with_pane(self, move |pane| {
                pane.activate(action.clone(), row.clone())
            }));
            self.buttons.append(&button);
        }
    }

    fn activate(self: &Rc<Self>, action: Action, row: String) {
        let Ok(command) = self.provider.command(&action.command).cloned() else {
            return;
        };
        let pane = self.clone();
        let revision = self.revision.get();
        glib::spawn_future_local(async move {
            if command.confirm && !pane.confirm(&action.label, Some(&row)).await {
                return;
            }
            if pane.revision.get() != revision
                || !pane
                    .window
                    .upgrade()
                    .is_some_and(|window| window.is_visible())
            {
                return;
            }
            let mode = if command.confirm {
                Mode::Updated
            } else {
                Mode::Child
            };
            pane.run(command, action.input, mode);
        });
    }

    #[allow(deprecated)]
    async fn confirm(&self, label: &str, row: Option<&str>) -> bool {
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        let text = row.map_or_else(
            || format!("Run {label}?"),
            |row| format!("{label}: {}?", plain(row)),
        );
        let dialog = gtk::MessageDialog::builder()
            .transient_for(&window)
            .destroy_with_parent(true)
            .modal(true)
            .text(&text)
            .secondary_text(
                self.worktree
                    .borrow()
                    .as_deref()
                    .unwrap_or("This plugin action requires confirmation."),
            )
            .build();
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button(label, gtk::ResponseType::Accept);
        let response = dialog.run_future().await;
        dialog.close();
        response == gtk::ResponseType::Accept
    }
}

fn active_directory(deck: &Deck) -> Option<PathBuf> {
    deck.active()
        .and_then(|terminal| deck.child_directory(&terminal))
}

fn matches_project(repo: &kajo::repositories::Repository, query: &str) -> bool {
    query.is_empty()
        || [
            repo.name.as_str(),
            &repo.root,
            repo.branch.as_deref().unwrap_or(""),
        ]
        .iter()
        .any(|value| value.to_lowercase().contains(query))
}

fn resolve_directory(directory: &Path) -> Option<String> {
    kajo::resolve_worktree(directory).ok()
}

/// Every column a graph cell's lines use.
fn graph_columns_of(graph: &kajo::plugin::Graph) -> impl Iterator<Item = usize> + '_ {
    graph
        .node
        .iter()
        .chain(&graph.up)
        .chain(&graph.down)
        .chain(&graph.pass)
        .map(|line| usize::from(line.col))
}

/// The stylesheet class of a mark's tone (`chrome::css`).
fn tone_class(tone: kajo::plugin::Tone) -> &'static str {
    use kajo::plugin::Tone;
    match tone {
        Tone::Plain => "kajo-tone-plain",
        Tone::Quiet => "kajo-tone-quiet",
        Tone::Good => "kajo-tone-good",
        Tone::Warn => "kajo-tone-warn",
        Tone::Bad => "kajo-tone-bad",
        Tone::Accent => "kajo-tone-accent",
    }
}

/// One row's laid-out graph cell: the lines that pass by in their column,
/// the lines that come down into the node and leave it for the parents,
/// and the node, each in its lane's colour (`chrome::lanes`). A graph too
/// wide to draw says how many lanes it left out.
fn graph_cell(
    graph: Option<kajo::plugin::Graph>,
    columns: usize,
    room_for_more: bool,
) -> gtk::DrawingArea {
    const WIDTH: f64 = 10.0;
    let area = gtk::DrawingArea::builder()
        .content_width((columns * 10 + if room_for_more { 34 } else { 12 }) as i32)
        .content_height(44)
        .build();
    area.set_draw_func(move |area, ctx, _, height| {
        let Some(graph) = &graph else {
            return;
        };
        let lanes = crate::chrome::lanes();
        let height = f64::from(height);
        let middle = height / 2.0;
        let x = |column: u8| f64::from(column) * WIDTH + 8.0;
        let colour = |tone: u8| {
            let rgb = lanes[usize::from(tone) % lanes.len()];
            let channel = |shift: u32| f64::from((rgb >> shift) & 255) / 255.0;
            (channel(16), channel(8), channel(0))
        };
        let pen = |tone: u8| {
            let (r, g, b) = colour(tone);
            ctx.set_source_rgb(r, g, b);
            ctx.set_line_width(2.0);
            ctx.set_line_cap(gtk::cairo::LineCap::Round);
        };
        for lane in &graph.pass {
            pen(lane.tone);
            ctx.move_to(x(lane.col), 0.0);
            ctx.line_to(x(lane.col), height);
            let _ = ctx.stroke();
        }
        if let Some(node) = graph.node {
            let (nx, ny) = (x(node.col), middle);
            for lane in &graph.up {
                pen(lane.tone);
                ctx.move_to(x(lane.col), 0.0);
                ctx.curve_to(x(lane.col), middle / 2.0, nx, middle / 2.0, nx, ny);
                let _ = ctx.stroke();
            }
            let below = middle + (height - middle) / 2.0;
            for lane in &graph.down {
                pen(lane.tone);
                ctx.move_to(nx, ny);
                ctx.curve_to(nx, below, x(lane.col), below, x(lane.col), height);
                let _ = ctx.stroke();
            }
            let (r, g, b) = colour(node.tone);
            ctx.set_source_rgb(r, g, b);
            ctx.arc(nx, ny, 4.5, 0.0, std::f64::consts::TAU);
            let _ = ctx.fill();
        }
        if graph.more > 0 {
            #[allow(deprecated)]
            let detail = area.style_context().color();
            ctx.set_source_rgba(
                detail.red().into(),
                detail.green().into(),
                detail.blue().into(),
                0.8,
            );
            ctx.set_font_size(9.0);
            ctx.move_to(x(u8::try_from(columns).unwrap_or(u8::MAX)) + 2.0, 11.0);
            let _ = ctx.show_text(&format!("+{}", graph.more));
        }
    });
    area
}

fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

#[allow(deprecated)]
fn graph_lane(
    lines: Vec<String>,
    columns: usize,
    previous: Option<String>,
    next: Option<String>,
) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width((columns * 7 + 16) as i32)
        .content_height((44 + lines.len().saturating_sub(1) * 15) as i32)
        .build();
    area.set_draw_func(move |area, ctx, _, height| {
        let width = 7.0;
        let first_height = f64::from(height) - (lines.len().saturating_sub(1) * 15) as f64;
        let fg = area.style_context().color();
        ctx.set_line_width(1.5);
        for (row, line) in lines.iter().enumerate() {
            let (top, height) = if row == 0 {
                (0.0, first_height)
            } else {
                (first_height + (row - 1) as f64 * 15.0, 15.0)
            };
            let middle = top + height / 2.0;
            let before = row
                .checked_sub(1)
                .and_then(|i| lines.get(i))
                .or(previous.as_ref());
            let after = lines.get(row + 1).or(next.as_ref());
            for (column, glyph) in line.bytes().enumerate() {
                let x = column as f64 * width + 8.0;
                ctx.set_source_rgba(fg.red().into(), fg.green().into(), fg.blue().into(), 0.55);
                let ((x1, y1), (x2, y2)) = match glyph {
                    b'*' => {
                        if line.as_bytes().get(column + 1) == Some(&b'-') {
                            ctx.move_to(x, middle);
                            ctx.line_to(x + width / 2.0, middle);
                        }
                        let start = if graph_connects(before, column, true) {
                            top
                        } else {
                            middle
                        };
                        let end = if graph_connects(after, column, false) {
                            top + height
                        } else {
                            middle
                        };
                        ((x, start), (x, end))
                    }
                    b'|' => ((x, top), (x, top + height)),
                    b'/' => ((x - width, top + height), (x + width, top)),
                    b'\\' => ((x - width, top), (x + width, top + height)),
                    b'-' => {
                        if graph_connects(after, column, false) {
                            ctx.move_to(x, middle);
                            ctx.line_to(x, top + height);
                        }
                        ((x - width / 2.0, middle), (x + width / 2.0, middle))
                    }
                    b'_' => ((x - width, top + height), (x + width, top + height)),
                    b'.' => {
                        ctx.move_to(x - width / 2.0, middle);
                        ctx.line_to(x, middle);
                        ((x, middle), (x, top + height))
                    }
                    _ => continue,
                };
                ctx.move_to(x1, y1);
                ctx.line_to(x2, y2);
                let _ = ctx.stroke();
                if glyph == b'*' {
                    ctx.set_source_rgb(fg.red().into(), fg.green().into(), fg.blue().into());
                    ctx.arc(x, middle, 3.75, 0.0, std::f64::consts::TAU);
                    let _ = ctx.fill();
                }
            }
        }
    });
    area
}

fn graph_connects(line: Option<&String>, column: usize, previous: bool) -> bool {
    let Some(line) = line.map(String::as_bytes) else {
        return false;
    };
    matches!(line.get(column), Some(b'*' | b'|'))
        || (column > 0 && line.get(column - 1) == Some(if previous { &b'\\' } else { &b'/' }))
        || line.get(column + 1) == Some(if previous { &b'/' } else { &b'\\' })
}
